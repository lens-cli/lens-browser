use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use url::Url;

use crate::cdp::CdpClient;
use crate::error::{EXIT_FAILURE, EXIT_UNSUPPORTED, EXIT_USAGE, LensError};
use crate::fs_utils::{ensure_private_dir, now_rfc3339, read_json_if_exists, remove_path, write_json_atomic};
use crate::paths::{chromatin_home, vault_root};
use crate::vault::{OsKeychainProvider, Vault};

pub const READ_ONLY_COMMANDS: &[&str] = &[
    "Browser.getVersion",
    "Target.getTargets",
    "Target.attachToTarget",
    "Target.closeTarget",
    "Page.enable",
    "Runtime.evaluate",
];

pub fn adapters_root() -> PathBuf {
    chromatin_home().join("engines")
}

fn validate_engine_name(name: &str) -> Result<(), LensError> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
        || name.contains("..")
    {
        return Err(LensError::new(
            "invalid_engine",
            "Engine name must be 1-64 letters, digits, dot, dash, or underscore.",
            EXIT_USAGE,
        ));
    }
    Ok(())
}

fn blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => blocked_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return blocked_v4(v4);
            }
            v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() || is_unique_local(v6) || is_link_local_v6(v6)
        }
    }
}

fn is_unique_local(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xfe00) == 0xfc00
}

fn is_link_local_v6(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xffc0) == 0xfe80
}

fn blocked_v4(v4: Ipv4Addr) -> bool {
    let [a, b, c, _] = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_multicast()
        || v4.is_broadcast()
        || a == 0
        || (a == 100 && (b & 0xc0) == 64)
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 198 && (b == 18 || b == 19))
        || a >= 240
}

pub fn validate_endpoint(endpoint: &str, allowlist: &[String]) -> Result<Url, LensError> {
    let parsed = Url::parse(endpoint).map_err(|err| {
        LensError::new("invalid_endpoint", format!("Invalid engine endpoint: {err}"), EXIT_USAGE)
    })?;
    let scheme = parsed.scheme();
    if scheme != "ws" && scheme != "wss" {
        return Err(LensError::new(
            "insecure_endpoint",
            "External engine endpoints must use wss:// (TLS certificate verification); plain http/https is rejected.",
            EXIT_UNSUPPORTED,
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| LensError::new("invalid_endpoint", "Endpoint requires a host.", EXIT_USAGE))?
        .trim_matches(|ch| ch == '[' || ch == ']')
        .to_string();
    let port = parsed
        .port_or_known_default()
        .unwrap_or(if scheme == "wss" { 443 } else { 80 });
    let allowlisted = allowlist.iter().any(|entry| entry.eq_ignore_ascii_case(endpoint));
    let addresses: Vec<SocketAddr> = match parsed.host() {
        Some(url::Host::Ipv4(ip)) => vec![SocketAddr::new(IpAddr::V4(ip), port)],
        Some(url::Host::Ipv6(ip)) => vec![SocketAddr::new(IpAddr::V6(ip), port)],
        _ => (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|err| LensError::new("endpoint_dns_failed", format!("Cannot resolve endpoint host {host}: {err}"), EXIT_FAILURE))?
            .collect(),
    };
    if addresses.is_empty() {
        return Err(LensError::new("endpoint_dns_failed", "Endpoint resolved to no addresses.", EXIT_FAILURE));
    }
    let private = addresses.iter().any(|address| blocked_ip(address.ip()));
    if private && !allowlisted {
        return Err(LensError::new(
            "blocked_private_endpoint",
            "Endpoint resolves to a private, loopback, or metadata address; add the exact endpoint to the operator allowlist to permit it.",
            EXIT_UNSUPPORTED,
        )
        .with_details(json!({ "endpoint": endpoint })));
    }
    if !allowlisted {
        return Err(LensError::new(
            "endpoint_not_allowlisted",
            "Endpoint is not in the operator-configured allowlist.",
            EXIT_UNSUPPORTED,
        )
        .with_details(json!({ "endpoint": endpoint })));
    }
    if scheme == "ws" {
        let loopback_only = addresses.iter().all(|address| address.ip().is_loopback());
        if !loopback_only {
            return Err(LensError::new(
                "insecure_endpoint",
                "Plaintext ws:// is only allowed for loopback endpoints; remote endpoints require wss:// with certificate verification.",
                EXIT_UNSUPPORTED,
            )
            .with_details(json!({ "endpoint": endpoint })));
        }
    }
    Ok(parsed)
}

fn validate_config(config: &Value) -> Result<Value, LensError> {
    let object = config
        .as_object()
        .ok_or_else(|| LensError::new("invalid_adapter", "Adapter config must be a JSON object.", EXIT_USAGE))?;
    for key in ["token", "password", "secret", "credential", "authorization", "apiKey", "api_key"] {
        if object.contains_key(key) {
            return Err(LensError::new(
                "inline_credential_rejected",
                format!("Adapter config must not contain inline credentials ({key}); store them in the vault and reference credentialKey."),
                EXIT_USAGE,
            ));
        }
    }
    let name = config
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| LensError::new("invalid_adapter", "Adapter config requires name.", EXIT_USAGE))?;
    validate_engine_name(name)?;
    let provider = config
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or("external-cdp")
        .to_string();
    if provider != "external-cdp" && provider != "cloud" {
        return Err(LensError::new("invalid_adapter", "Adapters are external-cdp or cloud.", EXIT_USAGE));
    }
    let endpoint = config
        .get("endpoint")
        .and_then(Value::as_str)
        .ok_or_else(|| LensError::new("invalid_adapter", "Adapter config requires endpoint.", EXIT_USAGE))?
        .to_string();
    let allowlist: Vec<String> = config
        .get("allowlist")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let trust_level = config
        .get("trustLevel")
        .and_then(Value::as_str)
        .unwrap_or("read-only")
        .to_string();
    if trust_level != "read-only" && trust_level != "full" {
        return Err(LensError::new("invalid_adapter", "trustLevel must be read-only or full.", EXIT_USAGE));
    }
    let mut allowed_commands: Vec<String> = config
        .get("allowedCommands")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    if allowed_commands.is_empty() {
        if trust_level == "read-only" {
            allowed_commands = READ_ONLY_COMMANDS.iter().map(|value| value.to_string()).collect();
        } else {
            return Err(LensError::new("invalid_adapter", "Full-trust adapters require an explicit allowedCommands list.", EXIT_USAGE));
        }
    }
    if trust_level == "read-only" {
        for command in &allowed_commands {
            if !READ_ONLY_COMMANDS.contains(&command.as_str()) {
                return Err(LensError::new(
                    "invalid_trust_scope",
                    format!("Command \"{command}\" is outside the read-only trust scope; set trustLevel full to allow it explicitly."),
                    EXIT_UNSUPPORTED,
                ));
            }
        }
    }
    let credential_key = config.get("credentialKey").and_then(Value::as_str).map(str::to_string);
    if let Some(key) = &credential_key {
        if key.is_empty() || key.len() > 64 {
            return Err(LensError::new("invalid_adapter", "credentialKey must be a vault entry name.", EXIT_USAGE));
        }
    }
    Ok(json!({
        "name": name,
        "provider": provider,
        "endpoint": endpoint,
        "allowlist": allowlist,
        "trustLevel": trust_level,
        "allowedCommands": allowed_commands,
        "credentialKey": credential_key,
    }))
}

pub fn load_adapter(path: &Path) -> Result<Value, LensError> {
    let text = fs::read_to_string(path)
        .map_err(|err| LensError::new("adapter_read_failed", format!("Cannot read adapter config: {err}"), EXIT_USAGE))?;
    let raw: Value = serde_json::from_str(&text)
        .map_err(|err| LensError::new("invalid_adapter", format!("Adapter config is not valid JSON: {err}"), EXIT_USAGE))?;
    let config = validate_config(&raw)?;
    let name = config["name"].as_str().unwrap().to_string();
    let root = adapters_root();
    ensure_private_dir(&root)?;
    ensure_private_dir(&root)?;
    let destination = root.join(format!("{name}.json"));
    write_json_atomic(
        &destination,
        &json!({
            "schemaVersion": 1,
            "loadedAt": now_rfc3339(),
            "source": path.display().to_string(),
            "config": config,
        }),
    )?;
    Ok(json!({
        "name": name,
        "loaded": true,
        "provider": config["provider"],
        "endpoint": config["endpoint"],
        "trustLevel": config["trustLevel"],
        "allowedCommands": config["allowedCommands"],
        "credentialKey": config["credentialKey"],
        "hasCredential": config["credentialKey"].is_string(),
        "configFile": destination.display().to_string(),
    }))
}

pub fn load_adapter_record(name: &str) -> Result<Value, LensError> {
    validate_engine_name(name)?;
    let path = adapters_root().join(format!("{name}.json"));
    let record = read_json_if_exists::<Value>(&path)?.ok_or_else(|| {
        LensError::new("adapter_not_found", format!("No adapter named \"{name}\" is loaded."), EXIT_USAGE)
    })?;
    let config = record.get("config").cloned().unwrap_or(Value::Null);
    validate_config(&config)
}

pub fn list_adapters() -> Result<Value, LensError> {
    let root = adapters_root();
    let mut adapters = Vec::new();
    if root.is_dir() {
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            if let Some(record) = read_json_if_exists::<Value>(&path)? {
                let config = record.get("config").cloned().unwrap_or(Value::Null);
                adapters.push(json!({
                    "name": config.get("name").cloned().unwrap_or(Value::Null),
                    "provider": config.get("provider").cloned().unwrap_or(Value::Null),
                    "endpoint": config.get("endpoint").cloned().unwrap_or(Value::Null),
                    "trustLevel": config.get("trustLevel").cloned().unwrap_or(Value::Null),
                    "allowedCommands": config.get("allowedCommands").cloned().unwrap_or(json!([])),
                    "hasCredential": config.get("credentialKey").map(Value::is_string).unwrap_or(false),
                    "loadedAt": record.get("loadedAt").cloned().unwrap_or(Value::Null),
                }));
            }
        }
    }
    Ok(Value::Array(adapters))
}

pub fn remove_adapter(name: &str) -> Result<Value, LensError> {
    validate_engine_name(name)?;
    let path = adapters_root().join(format!("{name}.json"));
    let existed = path.exists();
    if existed {
        remove_path(&path)?;
    }
    Ok(json!({ "name": name, "removed": existed }))
}

fn provider_bearer(config: &Value) -> Result<Option<String>, LensError> {
    let Some(key) = config.get("credentialKey").and_then(Value::as_str) else {
        return Ok(None);
    };
    let vault = Vault::new("providers", vault_root(), Box::new(OsKeychainProvider::new("chromatin-provider")), None)?;
    let credential = vault.get_credential(key)?;
    match credential {
        Some(entry) => {
            let password = entry.get("password").and_then(Value::as_str).unwrap_or("").to_string();
            if password.is_empty() {
                return Err(LensError::new(
                    "provider_credential_invalid",
                    "Provider vault credential has no password/token value.",
                    EXIT_FAILURE,
                ));
            }
            Ok(Some(password))
        }
        None => Err(LensError::new(
            "provider_credential_missing",
            format!("No vault credential stored for provider key \"{key}\"."),
            EXIT_FAILURE,
        )),
    }
}

fn connect_adapter(config: &Value) -> Result<CdpClient, LensError> {
    let endpoint = config["endpoint"].as_str().unwrap_or("");
    let allowlist: Vec<String> = config["allowlist"]
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    validate_endpoint(endpoint, &allowlist)?;
    let bearer = provider_bearer(config)?;
    CdpClient::connect_with_auth(endpoint, bearer.as_deref()).map_err(|err| {
        LensError::new(
            "adapter_connection_failed",
            format!("External engine connection failed: {}", err.message),
            EXIT_FAILURE,
        )
    })
}

pub fn smoke_adapter(name: &str) -> Result<Value, LensError> {
    let config = load_adapter_record(name)?;
    let allowed: Vec<String> = config["allowedCommands"]
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let mut cdp = connect_adapter(&config)?;
    let mut results = serde_json::Map::new();
    if allowed.iter().any(|command| command == "Browser.getVersion") {
        let version = cdp.send("Browser.getVersion", json!({}), None)?;
        results.insert("version".to_string(), version);
    }
    if allowed.iter().any(|command| command == "Target.getTargets") {
        let targets = cdp.send("Target.getTargets", json!({}), None)?;
        results.insert(
            "targetCount".to_string(),
            json!(targets.get("targetInfos").and_then(Value::as_array).map(|items| items.len()).unwrap_or(0)),
        );
    }
    cdp.close();
    if results.is_empty() {
        return Err(LensError::new(
            "adapter_smoke_unsupported",
            "Adapter does not allow any smoke commands (Browser.getVersion, Target.getTargets).",
            EXIT_UNSUPPORTED,
        ));
    }
    Ok(json!({
        "engine": name,
        "connected": true,
        "provider": config["provider"],
        "endpoint": config["endpoint"],
        "trustLevel": config["trustLevel"],
        "smoke": results,
    }))
}

pub fn call_adapter(name: &str, command: &str, params: &Value, session_id: Option<&str>) -> Result<Value, LensError> {
    let config = load_adapter_record(name)?;
    let allowed: Vec<String> = config["allowedCommands"]
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    if !allowed.iter().any(|item| item == command) {
        return Err(LensError::new(
            "command_not_allowed",
            format!(
                "Command \"{command}\" is outside adapter \"{name}\" trust scope ({}).",
                config["trustLevel"].as_str().unwrap_or("read-only")
            ),
            EXIT_UNSUPPORTED,
        )
        .with_details(json!({ "engine": name, "command": command, "allowedCommands": allowed })));
    }
    let mut cdp = connect_adapter(&config)?;
    let result = cdp.send(command, params.clone(), session_id).map_err(|err| {
        LensError::new(
            "adapter_engine_error",
            format!("External engine command failed: {}", err.message),
            EXIT_FAILURE,
        )
    });
    cdp.close();
    result
}

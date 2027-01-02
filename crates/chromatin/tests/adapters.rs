use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use chromatin_core::daemon::wait_for_daemon;
use chromatin_core::vault::{KeychainProvider, Vault};
use serde_json::{Value, json};

fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_chromatin")
}

fn lite_binary() -> PathBuf {
    let path = Path::new(exe()).with_file_name(if cfg!(windows) { "chromatin-lite.exe" } else { "chromatin-lite" });
    assert!(path.is_file(), "chromatin-lite missing at {}", path.display());
    path
}

fn temp_root(label: &str) -> PathBuf {
    let base = if cfg!(unix) { PathBuf::from("/tmp") } else { std::env::temp_dir() };
    let root = base.join(format!("lbr-{label}-{:016x}", rand::random::<u64>()));
    fs::create_dir_all(&root).unwrap();
    root
}

fn run_cli(root: &Path, args: &[&str]) -> (i32, Value) {
    let output = Command::new(exe())
        .args(args)
        .env("CHROMATIN_HOME", root)
        .env("CHROMATIN_VAULT_PASSPHRASE", "provider-pass")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    (output.status.code().unwrap_or(-1), parsed)
}

struct UnavailableKeychain;
impl KeychainProvider for UnavailableKeychain {
    fn available(&self) -> bool {
        false
    }
    fn get(&self, _profile: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn set(&self, _profile: &str, _secret: &str) -> Result<(), String> {
        Err("unavailable".to_string())
    }
}

fn write_config(root: &Path, filename: &str, config: Value) -> PathBuf {
    let path = root.join(filename);
    fs::write(&path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
    path
}

#[test]
fn external_and_cloud_adapters_validate_trust_and_load_vault_credentials() {
    let root = temp_root("adapters");
    unsafe {
        std::env::set_var("CHROMATIN_HOME", &root);
        std::env::set_var("CHROMATIN_VAULT_PASSPHRASE", "provider-pass");
    }
    let vault = Vault::new(
        "providers",
        root.join("vault"),
        Box::new(UnavailableKeychain),
        Some("provider-pass".to_string()),
    )
    .unwrap();
    vault
        .store_credential("cloud-provider", "cloud", "SECRET_PROVIDER_TOKEN_123", None, None)
        .unwrap();

    let mut lite = Command::new(lite_binary())
        .args(["serve", "--port", "0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = lite.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(line.trim()).unwrap();
    let endpoint = ready["endpoint"].as_str().unwrap().to_string();

    let mut daemon: Child = Command::new(exe())
        .arg("__daemon")
        .env("CHROMATIN_HOME", &root)
        .env("CHROMATIN_VAULT_PASSPHRASE", "provider-pass")
        .env("CHROMATIN_IDLE_TIMEOUT_MS", "60000")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _client = wait_for_daemon(15_000).unwrap();

    // External read-only adapter with loopback endpoint explicitly allowlisted.
    let external_path = write_config(
        &root,
        "external.json",
        json!({
            "name": "remote-cdp",
            "provider": "external-cdp",
            "endpoint": endpoint,
            "allowlist": [endpoint],
            "trustLevel": "read-only"
        }),
    );
    let (code, loaded) = run_cli(&root, &["adapter.load", external_path.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "adapter.load failed: {loaded}");
    assert_eq!(loaded["loaded"], true);
    assert_eq!(loaded["trustLevel"], "read-only");
    let (_, listed) = run_cli(&root, &["adapter.list", "--json"]);
    assert!(listed["adapters"].as_array().unwrap().iter().any(|a| a["name"] == "remote-cdp"));
    let (_, engines) = run_cli(&root, &["engine.list", "--json"]);
    assert!(engines["adapters"].as_array().unwrap().iter().any(|a| a["name"] == "remote-cdp"), "{engines}");

    let (code, smoke) = run_cli(&root, &["adapter.smoke", "remote-cdp", "--json"]);
    assert_eq!(code, 0, "external smoke failed: {smoke}");
    assert_eq!(smoke["connected"], true, "{smoke}");
    assert!(smoke["smoke"]["version"]["product"].as_str().unwrap().starts_with("ChromatinLite/"), "{smoke}");
    assert_eq!(smoke["smoke"]["targetCount"], 0, "{smoke}");
    let (code, targets) = run_cli(&root, &["adapter.call", "remote-cdp", "Target.getTargets", "--json"]);
    assert_eq!(code, 0, "adapter.call failed: {targets}");
    assert!(targets["targetInfos"].is_array(), "{targets}");
    let (code, denied) = run_cli(&root, &["adapter.call", "remote-cdp", "Page.navigate", "{\"url\":\"about:blank\"}", "--json"]);
    assert_eq!(code, 3, "read-only adapter should deny navigation: {denied}");
    assert_eq!(denied["error"]["code"], "command_not_allowed", "{denied}");

    // Cloud provider adapter with vault credential and full trust scope.
    let cloud_path = write_config(
        &root,
        "cloud.json",
        json!({
            "name": "cloud-cdp",
            "provider": "cloud",
            "endpoint": endpoint,
            "allowlist": [endpoint],
            "trustLevel": "full",
            "allowedCommands": [
                "Browser.getVersion",
                "Target.getTargets",
                "Target.createTarget",
                "Target.closeTarget",
                "Target.attachToTarget",
                "Page.enable",
                "Page.navigate",
                "Runtime.evaluate"
            ],
            "credentialKey": "cloud-provider"
        }),
    );
    let (code, cloud) = run_cli(&root, &["adapter.load", cloud_path.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "cloud adapter load failed: {cloud}");
    assert_eq!(cloud["hasCredential"], true);
    assert!(!cloud.to_string().contains("SECRET_PROVIDER_TOKEN_123"), "credential leaked in load output");
    let (_, listed) = run_cli(&root, &["adapter.list", "--json"]);
    assert!(!listed.to_string().contains("SECRET_PROVIDER_TOKEN_123"), "credential leaked in list output");
    let config_text = fs::read_to_string(root.join("engines/cloud-cdp.json")).unwrap();
    assert!(!config_text.contains("SECRET_PROVIDER_TOKEN_123"), "credential written to config file");
    let (code, cloud_smoke) = run_cli(&root, &["adapter.smoke", "cloud-cdp", "--json"]);
    assert_eq!(code, 0, "cloud smoke failed: {cloud_smoke}");
    assert_eq!(cloud_smoke["provider"], "cloud");
    let (code, created) = run_cli(&root, &["adapter.call", "cloud-cdp", "Target.createTarget", "{\"url\":\"about:blank\"}", "--json"]);
    assert_eq!(code, 0, "cloud createTarget failed: {created}");
    let target_id = created["targetId"].as_str().unwrap().to_string();
    let session_id = format!("S_{target_id}");
    let (code, navigated) = run_cli(
        &root,
        &["adapter.call", "cloud-cdp", "Page.navigate", "{\"url\":\"about:blank\"}", "--session", &session_id, "--json"],
    );
    assert_eq!(code, 0, "cloud navigate failed: {navigated}");
    assert!(navigated["frameId"].as_str().unwrap().starts_with('F'), "{navigated}");

    // Policy rejections.
    let inline_path = write_config(
        &root,
        "inline.json",
        json!({"name": "bad-inline", "endpoint": endpoint, "allowlist": [endpoint], "token": "SECRET_INLINE"}),
    );
    let (code, inline_err) = run_cli(&root, &["adapter.load", inline_path.to_str().unwrap(), "--json"]);
    assert_eq!(code, 2);
    assert_eq!(inline_err["error"]["code"], "inline_credential_rejected", "{inline_err}");

    let plaintext_path = write_config(
        &root,
        "plaintext.json",
        json!({"name": "plain", "endpoint": "ws://example.com:9222/devtools/browser", "allowlist": ["ws://example.com:9222/devtools/browser"]}),
    );
    let (code, plain_load) = run_cli(&root, &["adapter.load", plaintext_path.to_str().unwrap(), "--json"]);
    // Validation happens at connection time; load succeeds, smoke rejects insecure endpoint.
    assert_eq!(code, 0, "{plain_load}");
    let (code, insecure) = run_cli(&root, &["adapter.smoke", "plain", "--json"]);
    assert_eq!(code, 3, "plaintext remote endpoint must be refused: {insecure}");
    assert_eq!(insecure["error"]["code"], "insecure_endpoint", "{insecure}");

    let private_path = write_config(
        &root,
        "private.json",
        json!({"name": "private-unlisted", "endpoint": "ws://10.0.0.5:9222/devtools/browser", "allowlist": []}),
    );
    assert_eq!(run_cli(&root, &["adapter.load", private_path.to_str().unwrap(), "--json"]).0, 0);
    let (code, private_err) = run_cli(&root, &["adapter.smoke", "private-unlisted", "--json"]);
    assert_eq!(code, 3, "{private_err}");
    assert_eq!(private_err["error"]["code"], "blocked_private_endpoint", "{private_err}");

    let metadata_path = write_config(
        &root,
        "metadata.json",
        json!({"name": "metadata", "endpoint": "ws://169.254.169.254/latest", "allowlist": []}),
    );
    assert_eq!(run_cli(&root, &["adapter.load", metadata_path.to_str().unwrap(), "--json"]).0, 0);
    let (_, metadata_err) = run_cli(&root, &["adapter.smoke", "metadata", "--json"]);
    assert_eq!(metadata_err["error"]["code"], "blocked_private_endpoint", "{metadata_err}");

    let unlisted_path = write_config(
        &root,
        "unlisted.json",
        json!({"name": "unlisted", "endpoint": "wss://example.com/devtools/browser", "allowlist": ["wss://other.example/devtools/browser"]}),
    );
    assert_eq!(run_cli(&root, &["adapter.load", unlisted_path.to_str().unwrap(), "--json"]).0, 0);
    let (_, unlisted_err) = run_cli(&root, &["adapter.smoke", "unlisted", "--json"]);
    assert_eq!(unlisted_err["error"]["code"], "endpoint_not_allowlisted", "{unlisted_err}");

    let scope_path = write_config(
        &root,
        "scope.json",
        json!({"name": "bad-scope", "endpoint": endpoint, "allowlist": [endpoint], "trustLevel": "read-only", "allowedCommands": ["Page.navigate"]}),
    );
    let (code, scope_err) = run_cli(&root, &["adapter.load", scope_path.to_str().unwrap(), "--json"]);
    assert_eq!(code, 3, "{scope_err}");
    assert_eq!(scope_err["error"]["code"], "invalid_trust_scope", "{scope_err}");

    let missing_cred_path = write_config(
        &root,
        "missing-cred.json",
        json!({"name": "missing-cred", "endpoint": endpoint, "allowlist": [endpoint], "trustLevel": "full", "allowedCommands": ["Browser.getVersion"], "credentialKey": "no-such-credential"}),
    );
    assert_eq!(run_cli(&root, &["adapter.load", missing_cred_path.to_str().unwrap(), "--json"]).0, 0);
    let (code, missing_cred) = run_cli(&root, &["adapter.smoke", "missing-cred", "--json"]);
    assert_ne!(code, 0);
    assert_eq!(missing_cred["error"]["code"], "provider_credential_missing", "{missing_cred}");

    // wss to a plaintext endpoint fails cleanly with a TLS/connection error and no crash.
    let tls_path = write_config(
        &root,
        "tls.json",
        json!({"name": "bad-tls", "endpoint": endpoint.replacen("ws://", "wss://", 1), "allowlist": [endpoint.replacen("ws://", "wss://", 1)]}),
    );
    assert_eq!(run_cli(&root, &["adapter.load", tls_path.to_str().unwrap(), "--json"]).0, 0);
    let (code, tls_err) = run_cli(&root, &["adapter.smoke", "bad-tls", "--json"]);
    assert_ne!(code, 0);
    assert_eq!(tls_err["error"]["code"], "adapter_connection_failed", "{tls_err}");
    let (_, after) = run_cli(&root, &["adapter.list", "--json"]);
    assert!(after["adapters"].as_array().unwrap().len() >= 6, "daemon died after TLS failure: {after}");

    let (code, removed) = run_cli(&root, &["adapter.remove", "bad-tls", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(removed["removed"], true);

    let _ = run_cli(&root, &["daemon.close", "--json"]);
    let _ = lite.kill();
    let _ = lite.wait();
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    let _ = fs::remove_dir_all(&root);
}

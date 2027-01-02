use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::error::{EXIT_TIMEOUT, EXIT_UNSUPPORTED, EXIT_USAGE, LensError};
use crate::fs_utils::{ensure_private_dir, now_rfc3339, read_json_if_exists, write_json_atomic};
use crate::paths::chromatin_home;

pub fn plugins_root() -> PathBuf {
    chromatin_home().join("plugins")
}

pub fn plugins_log_path() -> PathBuf {
    chromatin_home().join("logs").join("plugins.log")
}

fn validate_plugin_name(name: &str) -> Result<(), LensError> {
    if name.is_empty() || name.len() > 64 || !name.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-')) {
        return Err(LensError::new(
            "invalid_plugin",
            "Plugin name may only contain letters, digits, dash, and underscore.",
            EXIT_USAGE,
        ));
    }
    Ok(())
}

fn validate_manifest(manifest: &Value) -> Result<(String, Vec<String>, Vec<Value>), LensError> {
    let name = manifest
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| LensError::new("invalid_plugin", "Plugin manifest requires name.", EXIT_USAGE))?
        .to_string();
    validate_plugin_name(&name)?;
    if manifest.get("version").and_then(Value::as_str).unwrap_or("").is_empty() {
        return Err(LensError::new("invalid_plugin", "Plugin manifest requires version.", EXIT_USAGE));
    }
    let permissions: Vec<String> = manifest
        .get("permissions")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let commands = manifest
        .get("commands")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| LensError::new("invalid_plugin", "Plugin manifest requires commands array.", EXIT_USAGE))?;
    for command in &commands {
        if command.get("name").and_then(Value::as_str).unwrap_or("").is_empty() {
            return Err(LensError::new("invalid_plugin", "Each plugin command requires a name.", EXIT_USAGE));
        }
        let action = command
            .get("action")
            .ok_or_else(|| LensError::new("invalid_plugin", "Each plugin command requires an action.", EXIT_USAGE))?;
        if action.get("program").and_then(Value::as_str).unwrap_or("").is_empty() {
            return Err(LensError::new("invalid_plugin", "Plugin action requires program.", EXIT_USAGE));
        }
    }
    Ok((name, permissions, commands))
}

fn append_log(line: &str) -> Result<(), LensError> {
    let path = plugins_log_path();
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    use std::io::Write;
    let mut file = fs::OpenOptions::new().create(true).append(true).open(&path)?;
    writeln!(file, "{}", line)?;
    Ok(())
}

pub fn load_plugin(path: &Path) -> Result<Value, LensError> {
    let text = fs::read_to_string(path)
        .map_err(|err| LensError::new("plugin_read_failed", format!("Cannot read plugin manifest: {err}"), EXIT_USAGE))?;
    let manifest: Value = serde_json::from_str(&text)
        .map_err(|err| LensError::new("invalid_plugin", format!("Plugin manifest is not valid JSON: {err}"), EXIT_USAGE))?;
    let (name, permissions, _commands) = validate_manifest(&manifest)?;
    let root = plugins_root();
    ensure_private_dir(&root)?;
    ensure_private_dir(&root)?;
    let destination = root.join(format!("{name}.json"));
    write_json_atomic(
        &destination,
        &json!({
            "schemaVersion": 1,
            "name": name,
            "loadedAt": now_rfc3339(),
            "source": path.display().to_string(),
            "manifest": manifest,
        }),
    )?;
    append_log(&format!(
        "[{}] plugin loaded name={} source={} permissions={}",
        now_rfc3339(),
        name,
        path.display(),
        permissions.join(",")
    ))?;
    Ok(json!({
        "name": name,
        "loaded": true,
        "permissions": permissions,
        "manifestFile": destination.display().to_string(),
        "logFile": plugins_log_path().display().to_string(),
    }))
}

pub fn list_plugins() -> Result<Value, LensError> {
    let root = plugins_root();
    let mut plugins = Vec::new();
    if root.is_dir() {
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            if let Some(record) = read_json_if_exists::<Value>(&path)? {
                let manifest = record.get("manifest").cloned().unwrap_or(Value::Null);
                plugins.push(json!({
                    "name": record.get("name").cloned().unwrap_or(Value::Null),
                    "loadedAt": record.get("loadedAt").cloned().unwrap_or(Value::Null),
                    "version": manifest.get("version").cloned().unwrap_or(Value::Null),
                    "description": manifest.get("description").cloned().unwrap_or(Value::Null),
                    "permissions": manifest.get("permissions").cloned().unwrap_or(json!([])),
                    "commands": manifest
                        .get("commands")
                        .and_then(Value::as_array)
                        .map(|items| items.iter().filter_map(|item| item.get("name").cloned()).collect::<Vec<_>>())
                        .unwrap_or_default(),
                }));
            }
        }
    }
    Ok(Value::Array(plugins))
}

fn read_stream(mut stream: impl Read + Send + 'static) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stream.read_to_end(&mut buffer);
        String::from_utf8_lossy(&buffer).to_string()
    })
}

pub fn run_plugin_command(
    plugin_name: &str,
    command_name: &str,
    input: &Value,
    timeout_ms: u64,
) -> Result<Value, LensError> {
    validate_plugin_name(plugin_name)?;
    let path = plugins_root().join(format!("{plugin_name}.json"));
    let record = read_json_if_exists::<Value>(&path)?.ok_or_else(|| {
        LensError::new(
            "plugin_not_loaded",
            format!("Plugin \"{plugin_name}\" is not loaded. Load it explicitly with plugin.load."),
            EXIT_USAGE,
        )
    })?;
    let manifest = record.get("manifest").cloned().unwrap_or(Value::Null);
    let (_, declared_permissions, commands) = validate_manifest(&manifest)?;
    let command = commands
        .iter()
        .find(|command| command.get("name").and_then(Value::as_str) == Some(command_name))
        .cloned()
        .ok_or_else(|| {
            LensError::new(
                "plugin_command_not_found",
                format!("Plugin \"{plugin_name}\" does not declare command \"{command_name}\"."),
                EXIT_USAGE,
            )
        })?;
    let required: Vec<String> = command
        .get("permissions")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    for permission in &required {
        if !declared_permissions.contains(permission) {
            return Err(LensError::new(
                "plugin_permission_denied",
                format!(
                    "Plugin \"{plugin_name}\" command \"{command_name}\" requires permission \"{permission}\" that the manifest did not declare."
                ),
                EXIT_UNSUPPORTED,
            ));
        }
    }
    let action = command.get("action").cloned().unwrap_or(Value::Null);
    let program = action.get("program").and_then(Value::as_str).unwrap_or("");
    let mut args: Vec<String> = action
        .get("args")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    if !input.is_null() {
        args.push(input.to_string());
    }
    let mut child = std::process::Command::new(program)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            LensError::new(
                "plugin_exec_failed",
                format!("Plugin \"{plugin_name}\" command \"{command_name}\" failed to launch: {err}"),
                EXIT_FAILURE_CODE,
            )
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(input.to_string().as_bytes());
    }
    let stdout_handle = child.stdout.take().map(read_stream);
    let stderr_handle = child.stderr.take().map(read_stream);
    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if started.elapsed() >= Duration::from_millis(timeout_ms.max(1)) {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let stdout = stdout_handle.map(|handle| handle.join().unwrap_or_default()).unwrap_or_default();
    let stderr = stderr_handle.map(|handle| handle.join().unwrap_or_default()).unwrap_or_default();
    append_log(&format!(
        "[{}] plugin run name={} command={} status={} timeout={}",
        now_rfc3339(),
        plugin_name,
        command_name,
        status.map(|s| s.code().unwrap_or(-1).to_string()).unwrap_or_else(|| "killed".to_string()),
        timed_out
    ))?;
    if timed_out {
        return Err(LensError::new(
            "plugin_timeout",
            format!("Plugin \"{plugin_name}\" command \"{command_name}\" exceeded {timeout_ms} ms and was killed."),
            EXIT_TIMEOUT,
        )
        .with_details(json!({ "plugin": plugin_name, "command": command_name, "timeoutMs": timeout_ms })));
    }
    let status = status.unwrap();
    let exit_code = status.code().unwrap_or(-1);
    if !status.success() {
        return Err(LensError::new(
            "plugin_failed",
            format!("Plugin \"{plugin_name}\" command \"{command_name}\" exited with status {exit_code}."),
            EXIT_FAILURE_CODE,
        )
        .with_details(json!({
            "plugin": plugin_name,
            "command": command_name,
            "exitCode": exit_code,
            "stdout": stdout,
            "stderr": stderr,
        })));
    }
    Ok(json!({
        "plugin": plugin_name,
        "command": command_name,
        "exitCode": exit_code,
        "stdout": stdout,
        "stderr": stderr,
        "durationMs": started.elapsed().as_secs_f64() * 1000.0,
    }))
}

const EXIT_FAILURE_CODE: i32 = 1;

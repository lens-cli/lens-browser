use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::error::{EXIT_USAGE, LensError};
use crate::fs_utils::{ensure_private_dir, now_rfc3339, read_json_if_exists, remove_path, write_json_atomic};
use crate::paths::chromatin_home;

pub fn flows_root() -> PathBuf {
    chromatin_home().join("flows")
}

fn validate_flow_name(name: &str) -> Result<(), LensError> {
    if name.is_empty() || name.len() > 64 {
        return Err(LensError::new("invalid_flow", "Flow name must be 1-64 characters.", EXIT_USAGE));
    }
    if !name.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.')) || name.contains("..") {
        return Err(LensError::new(
            "invalid_flow",
            "Flow name may only contain letters, digits, dot, dash, and underscore.",
            EXIT_USAGE,
        ));
    }
    Ok(())
}

fn flow_path(name: &str) -> Result<PathBuf, LensError> {
    validate_flow_name(name)?;
    Ok(flows_root().join(format!("{name}.json")))
}

pub fn save_flow(name: &str, steps: Value) -> Result<Value, LensError> {
    let root = flows_root();
    ensure_private_dir(&root)?;
    ensure_private_dir(&root)?;
    let record = json!({
        "schemaVersion": 1,
        "name": name,
        "createdAt": now_rfc3339(),
        "steps": steps,
    });
    write_json_atomic(&flow_path(name)?, &record)?;
    Ok(record)
}

pub fn load_flow(name: &str) -> Result<Value, LensError> {
    let path = flow_path(name)?;
    read_json_if_exists::<Value>(&path)?.ok_or_else(|| {
        LensError::new("flow_not_found", format!("No flow named \"{name}\"."), EXIT_USAGE)
    })
}

pub fn list_flows() -> Result<Value, LensError> {
    let root = flows_root();
    let mut flows = Vec::new();
    if root.is_dir() {
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            if let Ok(Some(record)) = read_json_if_exists::<Value>(&path) {
                flows.push(json!({
                    "name": record.get("name").cloned().unwrap_or(Value::Null),
                    "steps": record.get("steps").and_then(Value::as_array).map(|items| items.len()).unwrap_or(0),
                    "createdAt": record.get("createdAt").cloned().unwrap_or(Value::Null),
                }));
            }
        }
    }
    Ok(Value::Array(flows))
}

pub fn delete_flow(name: &str) -> Result<Value, LensError> {
    let path = flow_path(name)?;
    let existed = path.exists();
    if existed {
        remove_path(&path)?;
    }
    Ok(json!({ "name": name, "deleted": existed }))
}

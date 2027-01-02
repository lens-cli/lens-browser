use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::io::{BufRead, BufReader};
use std::thread;
use std::time::Instant;

use chromatin_core::browser::launch_browser;
use chromatin_core::cdp::CdpClient;
use chromatin_core::setup::find_chromium_binary;
use chromatin_core::fs_utils::now_rfc3339;
use serde_json::{Value, json};

fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_chromatin-lite")
}

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../conformance/cdp-target-lifecycle.json")
}

fn resolve_params(value: &Value, variables: &BTreeMap<String, Value>) -> Value {
    match value {
        Value::String(text) => {
            if let Some(name) = text.strip_prefix('$') {
                variables.get(name).cloned().unwrap_or(Value::Null)
            } else {
                value.clone()
            }
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), resolve_params(item, variables)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(|item| resolve_params(item, variables)).collect()),
        other => other.clone(),
    }
}

fn eval_vectors(endpoint: &str, vectors: &Value) -> Vec<Value> {
    let mut cdp = CdpClient::connect(endpoint).unwrap();
    let mut results = Vec::new();
    for vector in vectors.as_array().unwrap() {
        let id = vector["id"].as_str().unwrap().to_string();
        let mut variables: BTreeMap<String, Value> = BTreeMap::new();
        let started = Instant::now();
        let mut failure: Option<String> = None;
        for step in vector["steps"].as_array().unwrap() {
            let method = step["call"].as_str().unwrap();
            let raw_params = step.get("params").cloned().unwrap_or(json!({}));
            let params = resolve_params(&raw_params, &variables);
            let session = step
                .get("session")
                .and_then(Value::as_str)
                .map(|value| {
                    if let Some(name) = value.strip_prefix('$') {
                        variables.get(name).and_then(Value::as_str).map(str::to_string)
                    } else {
                        Some(value.to_string())
                    }
                })
                .flatten();
            let retry_ms = step.get("retryMs").and_then(Value::as_u64).unwrap_or(0);
            let retry_started = Instant::now();
            let result = loop {
                match cdp.send(method, params.clone(), session.as_deref()) {
                    Ok(value) => {
                        if retry_ms > 0 {
                            if let Some(expected_target) = step
                                .get("expect")
                                .and_then(|expect| expect.get("targetMissing"))
                                .and_then(Value::as_str)
                            {
                                let resolved = resolve_params(&json!(expected_target), &variables);
                                let wanted = resolved.as_str().unwrap();
                                let still_present = value["targetInfos"]
                                    .as_array()
                                    .map(|items| items.iter().any(|item| item["targetId"] == wanted))
                                    .unwrap_or(false);
                                if still_present && retry_started.elapsed().as_millis() < retry_ms as u128 {
                                    thread::sleep(std::time::Duration::from_millis(25));
                                    continue;
                                }
                            }
                        }
                        break Ok(value);
                    }
                    Err(err) => break Err(format!("{method}: {}", err.message)),
                }
            };
            let result = match result {
                Ok(value) => value,
                Err(message) => {
                    failure = Some(message);
                    break;
                }
            };
            if let Some(expected) = step.get("expect") {
                if let Some(keys) = expected.get("keys").and_then(Value::as_array) {
                    for key in keys {
                        let key = key.as_str().unwrap();
                        if result.get(key).is_none() {
                            failure = Some(format!("{method}: missing key {key}"));
                        }
                    }
                }
                if let Some(version) = expected.get("protocolVersion").and_then(Value::as_str) {
                    if result.get("protocolVersion").and_then(Value::as_str) != Some(version) {
                        failure = Some(format!("{method}: protocolVersion mismatch"));
                    }
                }
                if let Some(keys) = expected.get("stringKeys").and_then(Value::as_array) {
                    for key in keys {
                        let key = key.as_str().unwrap();
                        if result.get(key).and_then(Value::as_str).map(str::is_empty).unwrap_or(true) {
                            failure = Some(format!("{method}: missing string key {key}"));
                        }
                    }
                }
                if let Some(true) = expected.get("object").and_then(Value::as_bool) {
                    if !result.is_object() {
                        failure = Some(format!("{method}: result is not an object"));
                    }
                }
                if let Some(true) = expected.get("success").and_then(Value::as_bool) {
                    if result.get("success").and_then(Value::as_bool) != Some(true) {
                        failure = Some(format!("{method}: success not true"));
                    }
                }
                if let Some(expected_target) = expected.get("targetContains").and_then(Value::as_str) {
                    let resolved = resolve_params(&json!(expected_target), &variables);
                    let wanted = resolved.as_str().unwrap();
                    let found = result["targetInfos"]
                        .as_array()
                        .map(|items| items.iter().any(|item| item["targetId"] == wanted))
                        .unwrap_or(false);
                    if !found {
                        failure = Some(format!("{method}: target {wanted} missing"));
                    }
                }
                if let Some(expected_target) = expected.get("targetMissing").and_then(Value::as_str) {
                    let resolved = resolve_params(&json!(expected_target), &variables);
                    let wanted = resolved.as_str().unwrap();
                    let found = result["targetInfos"]
                        .as_array()
                        .map(|items| items.iter().any(|item| item["targetId"] == wanted))
                        .unwrap_or(false);
                    if found {
                        failure = Some(format!("{method}: target {wanted} still listed"));
                    }
                }
            }
            if failure.is_some() {
                break;
            }
            if let Some(save) = step.get("save").and_then(Value::as_object) {
                for (variable, key) in save {
                    if let Some(value) = result.get(key.as_str().unwrap()) {
                        variables.insert(variable.clone(), value.clone());
                    }
                }
            }
        }
        results.push(json!({
            "id": id,
            "pass": failure.is_none(),
            "reason": failure,
            "durationMs": started.elapsed().as_secs_f64() * 1000.0,
        }));
    }
    cdp.close();
    results
}

fn lite_endpoint() -> (Child, String) {
    let mut child = Command::new(exe())
        .args(["serve", "--port", "0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(line.trim()).unwrap();
    (child, ready["endpoint"].as_str().unwrap().to_string())
}

#[test]
fn target_lifecycle_vectors_pass_against_lite_and_chromium_baseline() {
    let vectors: Value = serde_json::from_str(&fs::read_to_string(vectors_path()).unwrap()).unwrap();
    let (mut lite_child, lite_endpoint) = lite_endpoint();
    let lite_results = eval_vectors(&lite_endpoint, &vectors["vectors"]);
    for result in &lite_results {
        assert_eq!(result["pass"], true, "lite conformance failed: {result}");
    }
    let _ = CdpClient::connect(&lite_endpoint).map(|mut cdp| {
        let _ = cdp.send("Browser.close", json!({}), None);
    });
    assert!(lite_child.wait().unwrap().success());

    let mut chromium_results = Value::Null;
    if let Some(_path) = find_chromium_binary() {
        let root = std::env::temp_dir().join(format!("lbr-conformance-{:016x}", rand::random::<u64>()));
        fs::create_dir_all(&root).unwrap();
        let browser = launch_browser(&root, "headless", &[], 20_000).unwrap();
        let results = eval_vectors(&browser.endpoint, &vectors["vectors"]);
        for result in &results {
            assert_eq!(result["pass"], true, "chromium baseline conformance failed: {result}");
        }
        chromium_results = Value::Array(results);
        drop(browser);
        let _ = fs::remove_dir_all(&root);
    }

    if let Ok(out) = std::env::var("CHROMATIN_CDP_BASELINE_OUT") {
        let report = json!({
            "generatedAt": now_rfc3339(),
            "upstreamRevision": vectors["upstreamRevision"],
            "protocol": vectors["protocol"],
            "subset": vectors["subset"],
            "engines": {
                "lite": { "vectors": lite_results },
                "chromium": { "vectors": chromium_results },
            }
        });
        fs::write(out, serde_json::to_string_pretty(&report).unwrap()).unwrap();
    }
}

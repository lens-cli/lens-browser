use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use lens_core::cdp::CdpClient;
use serde_json::{Value, json};

fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_lens-lite")
}

#[test]
fn manifest_command_reports_lite_capabilities() {
    let output = Command::new(exe()).arg("manifest").output().unwrap();
    assert!(output.status.success());
    let manifest: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(manifest["manifestVersion"], 1);
    assert_eq!(manifest["engine"], "lite");
    assert_eq!(manifest["protocol"]["upstreamRevision"], "devtools-protocol-1.3");
    assert!(manifest["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .any(|cap| cap["name"] == "dom"));
}

#[test]
fn serve_exposes_target_lifecycle_over_cdp() {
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
    let endpoint = ready["endpoint"].as_str().unwrap().to_string();
    assert!(endpoint.starts_with("ws://127.0.0.1:"));

    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let version = cdp.send("Browser.getVersion", json!({}), None).unwrap();
    assert!(version["product"].as_str().unwrap().starts_with("LensLite/"));

    let created = cdp
        .send("Target.createTarget", json!({ "url": "https://example.com" }), None)
        .unwrap();
    let target_id = created["targetId"].as_str().unwrap().to_string();
    let attached = cdp
        .send("Target.attachToTarget", json!({ "targetId": target_id, "flatten": true }), None)
        .unwrap();
    let session = attached["sessionId"].as_str().unwrap().to_string();

    let targets = cdp.send("Target.getTargets", json!({}), None).unwrap();
    assert!(targets["targetInfos"]
        .as_array()
        .unwrap()
        .iter()
        .any(|info| info["targetId"] == target_id && info["url"] == "https://example.com"));

    cdp.send("Page.enable", json!({}), Some(&session)).unwrap();
    let navigated = cdp
        .send("Page.navigate", json!({ "url": "https://example.org" }), Some(&session))
        .unwrap();
    assert!(navigated["frameId"].as_str().unwrap().starts_with('F'));

    let title = cdp
        .send("Runtime.evaluate", json!({ "expression": "document.title" }), Some(&session))
        .unwrap();
    assert_eq!(title["result"]["value"], "LensLite");

    let unknown = cdp.send("Page.neverImplemented", json!({}), Some(&session)).unwrap_err();
    assert_eq!(unknown.code, "cdp_error");

    let closed = cdp
        .send("Target.closeTarget", json!({ "targetId": target_id }), None)
        .unwrap();
    assert_eq!(closed["success"], true);

    let _ = cdp.send("Browser.close", json!({}), None);
    let status = child.wait().unwrap();
    assert!(status.success());
}

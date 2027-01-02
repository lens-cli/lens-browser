use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use chromatin_core::daemon::wait_for_daemon;
use chromatin_core::setup::find_chromium_binary;
use serde_json::Value;

fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_chromatin")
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
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    (output.status.code().unwrap_or(-1), parsed)
}

#[test]
fn semantic_locators_refs_and_element_state_checks() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("locators-is");
    unsafe {
        std::env::set_var("CHROMATIN_HOME", &root);
    }
    let mut daemon: Child = Command::new(exe())
        .arg("__daemon")
        .env("CHROMATIN_HOME", &root)
        .env("CHROMATIN_IDLE_TIMEOUT_MS", "30000")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _client = wait_for_daemon(15_000).unwrap();
    assert_eq!(run_cli(&root, &["profile.create", "work", "--json"]).0, 0);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || {
                let mut stream = stream;
                let mut buffer = [0u8; 4096];
                let read = stream.read(&mut buffer).unwrap_or(0);
                if read == 0 {
                    return;
                }
                let body = r#"<!doctype html><html><head><title>Locators</title></head><body>
<button id="go" onclick="document.getElementById('out').textContent='LOCATED_CLICK'">Save Changes</button>
<label for="email">Email Address</label>
<input id="email" oninput="document.getElementById('echo').textContent='ECHO:'+this.value" />
<label for="agree">Agree Terms</label><input id="agree" type="checkbox" />
<button id="disabled" disabled>Disabled Action</button>
<p id="out">IDLE</p><p id="echo">EMPTY</p>
<div id="hidden" style="display:none">Hidden Content</div>
</body></html>"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            });
        }
    });
    assert_eq!(run_cli(&root, &["page.open", &format!("http://127.0.0.1:{port}/"), "--profile", "work", "--json"]).0, 0);

    let (code, role) = run_cli(&root, &["page.locate", "role", "button", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "role locate failed: {role}");
    let matches = role["matches"].as_array().unwrap();
    let save = matches.iter().find(|m| m["name"] == "Save Changes").expect("role button Save Changes");
    assert_eq!(save["selector"], "#go");
    let save_ref = save["ref"].as_str().unwrap().to_string();
    let disabled_ref = matches.iter().find(|m| m["name"] == "Disabled Action").unwrap()["ref"].as_str().unwrap().to_string();
    let (code, clicked) = run_cli(&root, &["page.click", &save_ref, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "click locator ref failed: {clicked}");
    let (_, text) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    assert!(text["text"].as_str().unwrap().contains("LOCATED_CLICK"));

    let (_, by_text) = run_cli(&root, &["page.locate", "text", "Save Changes", "--profile", "work", "--json"]);
    assert!(by_text["matches"].as_array().unwrap().iter().any(|m| m["selector"] == "#go"), "{by_text}");

    let (code, by_label) = run_cli(&root, &["page.locate", "label", "Email Address", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "{by_label}");
    let email_match = by_label["matches"].as_array().unwrap().iter().find(|m| m["selector"] == "#email").expect("label control");
    let email_ref = email_match["ref"].as_str().unwrap().to_string();
    assert_eq!(run_cli(&root, &["page.fill", &email_ref, "ada@example.com", "--profile", "work", "--json"]).0, 0);
    let (_, text) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    assert!(text["text"].as_str().unwrap().contains("ECHO:ada@example.com"), "{text}");

    let (code, by_css) = run_cli(&root, &["page.locate", "css", "#agree", "--profile", "work", "--json"]);
    assert_eq!(code, 0);
    let agree_ref = by_css["matches"][0]["ref"].as_str().unwrap().to_string();
    assert_eq!(run_cli(&root, &["page.check", &agree_ref, "--profile", "work", "--json"]).0, 0);
    let (_, checked) = run_cli(&root, &["page.is", &agree_ref, "checked", "--profile", "work", "--json"]);
    assert_eq!(checked["value"], true, "{checked}");
    let (_, enabled) = run_cli(&root, &["page.is", &agree_ref, "enabled", "--profile", "work", "--json"]);
    assert_eq!(enabled["value"], true, "{enabled}");

    let (code, by_xpath) = run_cli(&root, &["page.locate", "xpath", "//button[starts-with(normalize-space(.),'Save')]", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "xpath locate failed: {by_xpath}");
    assert_eq!(by_xpath["matches"][0]["selector"], "#go", "{by_xpath}");

    let (_, disabled_state) = run_cli(&root, &["page.is", &disabled_ref, "disabled", "--profile", "work", "--json"]);
    assert_eq!(disabled_state["value"], true, "{disabled_state}");
    let (_, hidden_state) = run_cli(&root, &["page.locate", "css", "#hidden", "--profile", "work", "--json"]);
    let hidden_ref = hidden_state["matches"][0]["ref"].as_str().unwrap().to_string();
    let (_, is_hidden) = run_cli(&root, &["page.is", &hidden_ref, "hidden", "--profile", "work", "--json"]);
    assert_eq!(is_hidden["value"], true, "{is_hidden}");
    let (_, is_visible) = run_cli(&root, &["page.is", &hidden_ref, "visible", "--profile", "work", "--json"]);
    assert_eq!(is_visible["value"], false, "{is_visible}");
    let (code, click_hidden) = run_cli(&root, &["page.click", &hidden_ref, "--profile", "work", "--json"]);
    assert_ne!(code, 0);
    assert_eq!(click_hidden["error"]["code"], "element_hidden", "{click_hidden}");
    let (_, editable) = run_cli(&root, &["page.is", &email_ref, "editable", "--profile", "work", "--json"]);
    assert_eq!(editable["value"], true, "{editable}");

    let (code, bad_kind) = run_cli(&root, &["page.locate", "magic", "x", "--profile", "work", "--json"]);
    assert_eq!(code, 2);
    assert_eq!(bad_kind["error"]["code"], "usage");
    let (code, bad_state) = run_cli(&root, &["page.is", &save_ref, "spinning", "--profile", "work", "--json"]);
    assert_eq!(code, 2);
    assert_eq!(bad_state["error"]["code"], "usage");

    let _ = run_cli(&root, &["browser.stop", "--profile", "work", "--json"]);
    let _ = run_cli(&root, &["daemon.close", "--json"]);
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    let _ = fs::remove_dir_all(&root);
}

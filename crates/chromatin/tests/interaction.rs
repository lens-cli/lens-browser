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

fn spawn_daemon(root: &Path) -> Child {
    Command::new(exe())
        .arg("__daemon")
        .env("CHROMATIN_HOME", root)
        .env("CHROMATIN_IDLE_TIMEOUT_MS", "20000")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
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
fn click_fill_press_scroll_and_stale_refs() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("interact");
    unsafe {
        std::env::set_var("CHROMATIN_HOME", &root);
    }
    let mut daemon = spawn_daemon(&root);
    let _client = wait_for_daemon(15_000).unwrap();
    assert_eq!(run_cli(&root, &["profile.create", "work", "--json"]).0, 0);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let line = String::from_utf8_lossy(&buffer).lines().next().unwrap_or("").to_string();
            let body = if line.contains("/second") {
                "<!doctype html><html><head><title>Second</title></head><body><p>SECOND</p></body></html>"
            } else {
                "<!doctype html><html><head><title>Interact</title></head><body><h1>Interact</h1><button id=\"btn\" onclick=\"document.getElementById('count').textContent='CLICKED_1'\">Click Me</button><p id=\"count\">IDLE</p><label for=\"name\">Name</label><input id=\"name\" oninput=\"document.getElementById('echo').textContent='ECHO:'+this.value\" /><p id=\"echo\">EMPTY</p><p id=\"key\">NO_KEY</p><script>window.addEventListener('keydown', function(e){ document.getElementById('key').textContent='KEY:'+e.key; });</script><div style=\"height:2200px\"></div></body></html>"
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    let base = format!("http://127.0.0.1:{port}");
    let (code, opened) = run_cli(&root, &["page.open", &format!("{base}/"), "--profile", "work", "--json"]);
    assert_eq!(code, 0, "open failed: {opened}");
    let (code, inspect) = run_cli(&root, &["page.inspect", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "inspect failed: {inspect}");
    let refs = inspect["refs"].as_object().unwrap();
    let find_ref = |role: &str, name: &str| -> String {
        refs.iter()
            .find(|(_, v)| v["role"] == role && v["name"] == name)
            .map(|(k, _)| k.clone())
            .unwrap_or_else(|| panic!("missing ref {role} {name} in {inspect}"))
    };
    let button_ref = find_ref("button", "Click Me");
    let input_ref = find_ref("textbox", "Name");

    let (code, clicked) = run_cli(&root, &["page.click", &button_ref, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "click failed: {clicked}");
    let (_, text) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    assert!(text["text"].as_str().unwrap().contains("CLICKED_1"), "text: {text}");

    let (code, filled) = run_cli(&root, &["page.fill", &input_ref, "hello", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "fill failed: {filled}");
    let (_, text2) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    assert!(text2["text"].as_str().unwrap().contains("ECHO:hello"), "text: {text2}");

    let (code, pressed) = run_cli(&root, &["page.press", "Enter", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "press failed: {pressed}");
    let (_, text3) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    assert!(text3["text"].as_str().unwrap().contains("KEY:Enter"), "text: {text3}");

    let (code, scrolled) = run_cli(&root, &["page.scroll", "down", "600", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "scroll failed: {scrolled}");
    let y = scrolled["y"].as_f64().unwrap_or(0.0);
    assert!(y >= 500.0, "expected scrollY >= 500, got {y}");
    let (_, scroll_get) = run_cli(&root, &["page.get", "scrollY", "--profile", "work", "--json"]);
    assert!(scroll_get["value"].as_f64().unwrap_or(0.0) >= 500.0);

    let (code, second) = run_cli(&root, &["page.open", &format!("{base}/second"), "--profile", "work", "--json"]);
    assert_eq!(code, 0, "second open failed: {second}");
    let (code, stale) = run_cli(&root, &["page.click", &button_ref, "--profile", "work", "--json"]);
    assert_ne!(code, 0, "stale ref click should fail");
    assert_eq!(stale["error"]["code"], "stale_ref");
    assert!(stale["error"]["message"]
        .as_str()
        .unwrap_or("")
        .to_lowercase()
        .contains("page.inspect"));

    let (code, unknown) = run_cli(&root, &["page.click", "e9999", "--profile", "work", "--json"]);
    assert_ne!(code, 0);
    assert_eq!(unknown["error"]["code"], "unknown_ref");

    let _ = run_cli(&root, &["browser.stop", "--profile", "work", "--json"]);
    let _ = run_cli(&root, &["daemon.close", "--json"]);
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    fs::remove_dir_all(&root).unwrap();
}

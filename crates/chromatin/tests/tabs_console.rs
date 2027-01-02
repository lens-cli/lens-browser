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
fn tabs_and_console_capture() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("tabs");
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
            let body = if line.contains("/b") {
                "<!doctype html><html><head><title>B</title></head><body><p>B_TOKEN</p></body></html>"
            } else if line.contains("/console") {
                "<!doctype html><html><head><title>Console</title></head><body><script>console.log('HELLO_CONSOLE');console.error('ERR_1');</script><p>CONSOLE_PAGE</p></body></html>"
            } else {
                "<!doctype html><html><head><title>A</title></head><body><p>A_TOKEN</p></body></html>"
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

    let (code, opened) = run_cli(&root, &["page.open", &format!("{base}/a"), "--profile", "work", "--json"]);
    assert_eq!(code, 0, "open a failed: {opened}");
    let (code, list1) = run_cli(&root, &["tab.list", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "tab.list failed: {list1}");
    let tabs1 = list1["tabs"].as_array().unwrap();
    let tab_a = tabs1
        .iter()
        .find(|tab| tab["url"].as_str().unwrap_or("").ends_with("/a"))
        .expect("tab a missing")
        .clone();
    assert_eq!(tab_a["current"], true);
    let tab_a_id = tab_a["targetId"].as_str().unwrap().to_string();

    let (code, created) = run_cli(&root, &["tab.new", &format!("{base}/b"), "--profile", "work", "--json"]);
    assert_eq!(code, 0, "tab.new failed: {created}");
    let tab_b_id = created["targetId"].as_str().unwrap().to_string();
    let (_, text_b) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    assert!(text_b["text"].as_str().unwrap().contains("B_TOKEN"), "text_b: {text_b}");
    let (_, list2) = run_cli(&root, &["tab.list", "--profile", "work", "--json"]);
    let tabs2 = list2["tabs"].as_array().unwrap();
    assert_eq!(tabs2.len(), 2, "tabs2: {tabs2:?}");
    assert!(tabs2.iter().any(|tab| tab["targetId"] == tab_b_id.as_str() && tab["current"] == true));

    let (code, switched) = run_cli(&root, &["tab.switch", &tab_a_id, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "tab.switch failed: {switched}");
    let (_, text_a) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    assert!(text_a["text"].as_str().unwrap().contains("A_TOKEN"), "text_a: {text_a}");

    let (code, closed) = run_cli(&root, &["tab.close", &tab_b_id, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "tab.close failed: {closed}");
    let (_, list3) = run_cli(&root, &["tab.list", "--profile", "work", "--json"]);
    assert_eq!(list3["tabs"].as_array().unwrap().len(), 1);

    let (code, opened_console) = run_cli(&root, &["page.open", &format!("{base}/console"), "--profile", "work", "--json"]);
    assert_eq!(code, 0, "open console failed: {opened_console}");
    let (code, console) = run_cli(&root, &["page.console", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "page.console failed: {console}");
    let messages = console["messages"].as_array().unwrap();
    assert!(
        messages.iter().any(|m| m["text"].as_str().unwrap_or("").contains("HELLO_CONSOLE")),
        "messages: {messages:?}"
    );
    assert!(
        messages.iter().any(|m| m["level"] == "error" && m["text"].as_str().unwrap_or("").contains("ERR_1")),
        "messages: {messages:?}"
    );
    let errors = console["errors"].as_array().unwrap();
    assert!(errors.iter().any(|m| m["text"].as_str().unwrap_or("").contains("ERR_1")), "errors: {errors:?}");

    let _ = run_cli(&root, &["browser.stop", "--profile", "work", "--json"]);
    let _ = run_cli(&root, &["daemon.close", "--json"]);
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    fs::remove_dir_all(&root).unwrap();
}

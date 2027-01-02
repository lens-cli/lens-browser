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
fn page_commands_open_read_inspect_find_and_history() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("pages");
    unsafe {
        std::env::set_var("CHROMATIN_HOME", &root);
    }
    let mut daemon = spawn_daemon(&root);
    let _client = wait_for_daemon(15_000).unwrap();
    let (code, created) = run_cli(&root, &["profile.create", "work", "--json"]);
    assert_eq!(code, 0, "profile.create failed: {created}");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let request_line = String::from_utf8_lossy(&buffer).lines().next().unwrap_or("").to_string();
            let body = if request_line.contains("/second") {
                "<!doctype html><html><head><title>Second</title></head><body><p>SECOND_TOKEN_1</p></body></html>"
            } else {
                "<!doctype html><html><head><title>Home</title></head><body><h1>Page Title</h1><p>PAGE_TOKEN_1</p><a href=\"/second\">Next</a><button id=\"b\">Submit Button</button><label for=\"name\">Your Name</label><input id=\"name\" placeholder=\"name\" /><div style=\"display:none\"><button>Hidden Button</button></div></body></html>"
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
    let home = format!("{base}/");

    let (code, opened) = run_cli(&root, &["page.open", &home, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "page.open failed: {opened}");
    assert_eq!(opened["title"], "Home");

    let (code, text) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    assert_eq!(code, 0);
    let body = text["text"].as_str().unwrap();
    assert!(body.contains("PAGE_TOKEN_1"), "text missing token: {body}");
    assert!(!body.contains("Hidden Button"), "hidden content leaked into text");

    let (code, inspect) = run_cli(&root, &["page.inspect", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "page.inspect failed: {inspect}");
    let tree = inspect["tree"].as_str().unwrap();
    assert!(tree.contains("heading \"Page Title\""), "tree: {tree}");
    assert!(tree.contains("link \"Next\""), "tree: {tree}");
    assert!(tree.contains("button \"Submit Button\""), "tree: {tree}");
    assert!(tree.contains("textbox \"Your Name\""), "tree: {tree}");
    assert!(!tree.contains("Hidden Button"));
    let refs = inspect["refs"].as_object().unwrap();
    assert!(refs.len() >= 4);
    let button_ref = refs
        .iter()
        .find(|(_, value)| value["role"] == "button" && value["name"] == "Submit Button")
        .map(|(key, _)| key.clone())
        .unwrap();
    assert!(button_ref.starts_with('e'));
    let (_, inspect2) = run_cli(&root, &["page.inspect", "--profile", "work", "--json"]);
    assert_eq!(inspect2["tree"], inspect["tree"], "snapshot should be deterministic");

    let (code, found) = run_cli(&root, &["page.find", "Submit", "--profile", "work", "--json"]);
    assert_eq!(code, 0);
    let matches = found["matches"].as_array().unwrap();
    assert!(matches.iter().any(|item| item["ref"] == button_ref.as_str()));

    let (_, url) = run_cli(&root, &["page.get", "url", "--profile", "work", "--json"]);
    assert_eq!(url["value"], format!("{base}/"));
    let (_, title) = run_cli(&root, &["page.get", "title", "--profile", "work", "--json"]);
    assert_eq!(title["value"], "Home");

    let second = format!("{base}/second");
    let (code, moved) = run_cli(&root, &["page.open", &second, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "second page.open failed: {moved}");
    assert_eq!(moved["title"], "Second");
    let (_, text2) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    assert!(text2["text"].as_str().unwrap().contains("SECOND_TOKEN_1"));

    let (code, back) = run_cli(&root, &["page.back", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "page.back failed: {back}");
    assert_eq!(back["title"], "Home");
    let (code, forward) = run_cli(&root, &["page.forward", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "page.forward failed: {forward}");
    assert_eq!(forward["title"], "Second");
    let (code, reloaded) = run_cli(&root, &["page.reload", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "page.reload failed: {reloaded}");
    assert_eq!(reloaded["title"], "Second");

    let (code, _) = run_cli(&root, &["browser.stop", "--profile", "work", "--json"]);
    assert_eq!(code, 0);
    let _ = run_cli(&root, &["daemon.close", "--json"]);
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    fs::remove_dir_all(&root).unwrap();
}

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use chromatin_core::daemon::wait_for_daemon;
use chromatin_core::setup::find_chromium_binary;
use chromatin_core::ProfileLock;
use chromatin_core::ProfileStore;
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
        .env("CHROMATIN_IDLE_TIMEOUT_MS", "25000")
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
fn handoff_swaps_browser_keeps_lock_and_preserves_profile_state() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("handoff");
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
            let request_line = String::from_utf8_lossy(&buffer).lines().next().unwrap_or("").to_string();
            let setter = if request_line.contains("?check=1") {
                ""
            } else {
                "<script>localStorage.setItem('handoff-test','kept');document.cookie='sid=abc; path=/; max-age=3600';</script>"
            };
            let body = format!("<!doctype html><html><head><title>Handoff</title></head><body>{setter}<p>HANDOFF_TOKEN</p></body></html>");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    let home = format!("http://127.0.0.1:{port}/");

    let (code, opened) = run_cli(&root, &["page.open", &home, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "open failed: {opened}");
    let (_, stored) = run_cli(&root, &["page.eval", "localStorage.getItem('handoff-test')", "--profile", "work", "--json"]);
    assert_eq!(stored["value"], "kept");

    let (code, handoff) = run_cli(&root, &["browser.handoff", "--profile", "work", "--mode", "headless", "--detach", "--json"]);
    assert_eq!(code, 0, "handoff failed: {handoff}");
    assert_eq!(handoff["handoff"], true);
    assert_eq!(handoff["mode"], "headless");
    assert_eq!(handoff["state"], "running_headed");
    assert!(handoff["handoffId"].as_str().unwrap().starts_with("h_"));
    assert!(handoff["cdpEndpoint"].as_str().unwrap().starts_with("ws://"));

    let profiles = ProfileStore::with_roots(root.join("profiles"), root.join("vault"));
    let lock_err = ProfileLock::acquire(&profiles.dir_for("work").unwrap(), serde_json::json!({"probe": true})).unwrap_err();
    assert_eq!(lock_err.code, "profile_locked", "lock must stay held through handoff");
    assert!(profiles.dir_for("work").unwrap().join("handoff.json").exists());

    let (code, status) = run_cli(&root, &["handoff.status", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "status failed: {status}");
    assert_eq!(status["handoff"], true);

    let (code, completed) = run_cli(&root, &["handoff.complete", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "complete failed: {completed}");
    assert_eq!(completed["resumed"], true);
    assert_eq!(completed["mode"], "headless");
    assert!(!profiles.dir_for("work").unwrap().join("handoff.json").exists());
    let (_, status2) = run_cli(&root, &["handoff.status", "--profile", "work", "--json"]);
    assert_eq!(status2["handoff"], false);

    let (code, reopened) = run_cli(&root, &["page.open", &format!("{home}?check=1"), "--profile", "work", "--json"]);
    assert_eq!(code, 0, "reopen failed: {reopened}");
    let (_, local) = run_cli(&root, &["page.eval", "localStorage.getItem('handoff-test')", "--profile", "work", "--json"]);
    assert_eq!(local["value"], "kept", "localStorage lost across handoff");
    let (_, cookie) = run_cli(&root, &["page.eval", "document.cookie", "--profile", "work", "--json"]);
    assert!(cookie["value"].as_str().unwrap_or("").contains("sid=abc"), "cookie lost across handoff: {cookie}");

    let _ = run_cli(&root, &["browser.stop", "--profile", "work", "--json"]);
    let (_, error) = run_cli(&root, &["browser.handoff", "--profile", "work", "--mode", "headless", "--detach", "--json"]);
    assert_eq!(error["error"]["code"], "browser_not_running");
    let _ = run_cli(&root, &["daemon.close", "--json"]);
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    fs::remove_dir_all(&root).unwrap();
}

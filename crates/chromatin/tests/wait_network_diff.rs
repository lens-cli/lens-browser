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
fn wait_network_capture_and_visual_diff() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("wn");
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
            if line.contains("/api/data") {
                let body = "{\"ok\":true}";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                continue;
            }
            let body = r#"<!doctype html><html><head><title>Wait</title><style>body{background:#eef;font-family:sans-serif}</style></head><body><h1>Wait Page</h1><p id="base">BASE</p><script>fetch('/api/data');setTimeout(() => { const p = document.createElement('p'); p.id = 'late'; p.textContent = 'LATE_TOKEN'; document.body.appendChild(p); }, 300);</script></body></html>"#;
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

    let (code, waited) = run_cli(&root, &["page.wait", "#late", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "wait failed: {waited}");
    assert_eq!(waited["found"], true);
    let (code, waited_text) = run_cli(&root, &["page.wait-text", "LATE_TOKEN", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "wait-text failed: {waited_text}");
    let (code, timeout) = run_cli(&root, &["page.wait", "#never", "--timeout", "250", "--profile", "work", "--json"]);
    assert_ne!(code, 0);
    assert_eq!(timeout["error"]["code"], "wait_timeout");

    let (code, network) = run_cli(&root, &["page.network", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "network failed: {network}");
    let urls: Vec<String> = network["requests"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["url"].as_str().map(str::to_string))
        .collect();
    assert!(urls.iter().any(|url| url.contains("/api/data")), "requests: {urls:?}");

    let shot_a = root.join("a.png");
    let shot_b = root.join("b.png");
    let (code, _) = run_cli(&root, &["page.screenshot", shot_a.to_str().unwrap(), "--profile", "work", "--json"]);
    assert_eq!(code, 0);
    let (code, _) = run_cli(&root, &["page.eval", "document.body.style.background='#f00'; true", "--profile", "work", "--json"]);
    assert_eq!(code, 0);
    let (code, _) = run_cli(&root, &["page.screenshot", shot_b.to_str().unwrap(), "--profile", "work", "--json"]);
    assert_eq!(code, 0);
    let (code, diff) = run_cli(&root, &["page.diff", shot_a.to_str().unwrap(), shot_b.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "diff failed: {diff}");
    assert_eq!(diff["changed"], true);
    assert!(diff["diffPixels"].as_u64().unwrap() > 0);
    let (code, same) = run_cli(&root, &["page.diff", shot_a.to_str().unwrap(), shot_a.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0);
    assert_eq!(same["changed"], false);
    assert_eq!(same["diffPixels"], 0);

    let _ = run_cli(&root, &["browser.stop", "--profile", "work", "--json"]);
    let _ = run_cli(&root, &["daemon.close", "--json"]);
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    fs::remove_dir_all(&root).unwrap();
}

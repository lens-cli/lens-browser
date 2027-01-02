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
fn screenshot_pdf_eval_storage_cookies() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("capture");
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
            let body = "<!doctype html><html><head><title>Capture</title><style>body{background:#eef;font-family:sans-serif}h1{color:#123}</style></head><body><h1>Capture Page</h1><p>Some text</p></body></html>";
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

    let shot = root.join("shot.png");
    let (code, screenshot) = run_cli(&root, &["page.screenshot", shot.to_str().unwrap(), "--profile", "work", "--json"]);
    assert_eq!(code, 0, "screenshot failed: {screenshot}");
    let bytes = fs::read(&shot).unwrap();
    assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G']), "not a PNG");
    assert_eq!(screenshot["bytes"].as_u64().unwrap() as usize, bytes.len());

    let pdf_path = root.join("page.pdf");
    let (code, pdf) = run_cli(&root, &["page.pdf", pdf_path.to_str().unwrap(), "--profile", "work", "--json"]);
    assert_eq!(code, 0, "pdf failed: {pdf}");
    let pdf_bytes = fs::read(&pdf_path).unwrap();
    assert!(pdf_bytes.starts_with(b"%PDF"), "not a PDF");

    let (code, evaluated) = run_cli(&root, &["page.eval", "1 + 2", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "eval failed: {evaluated}");
    assert_eq!(evaluated["value"], 3);

    let (code, stored) = run_cli(&root, &["page.storage.set", "k1", "value-1", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "storage set failed: {stored}");
    let (code, got) = run_cli(&root, &["page.storage.get", "k1", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "storage get failed: {got}");
    assert_eq!(got["value"], "value-1");

    let (code, cookies) = run_cli(&root, &["page.cookies.set", "sid=xyz; path=/", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "cookie set failed: {cookies}");
    let (code, got_cookies) = run_cli(&root, &["page.cookies.get", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "cookie get failed: {got_cookies}");
    assert!(got_cookies["cookies"].as_str().unwrap_or("").contains("sid=xyz"));

    let _ = run_cli(&root, &["browser.stop", "--profile", "work", "--json"]);
    let _ = run_cli(&root, &["daemon.close", "--json"]);
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    fs::remove_dir_all(&root).unwrap();
}

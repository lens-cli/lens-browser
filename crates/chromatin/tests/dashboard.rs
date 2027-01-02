use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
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

fn request(port: u16, method: &str, path: &str, headers: &[(&str, &str)]) -> (u16, String) {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let mut raw = format!("{method} {path} HTTP/1.1\r\n");
    for (name, value) in headers {
        raw.push_str(&format!("{name}: {value}\r\n"));
    }
    raw.push_str("Content-Length: 0\r\nConnection: close\r\n\r\n");
    stream.write_all(raw.as_bytes()).unwrap();
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    let status = response
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let body = response.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    (status, body)
}

#[test]
fn dashboard_lists_sessions_streams_frames_and_completes_handoff() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("dashboard");
    unsafe {
        std::env::set_var("CHROMATIN_HOME", &root);
    }
    let mut daemon: Child = Command::new(exe())
        .arg("__daemon")
        .env("CHROMATIN_HOME", &root)
        .env("CHROMATIN_IDLE_TIMEOUT_MS", "60000")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _client = wait_for_daemon(15_000).unwrap();
    assert_eq!(run_cli(&root, &["profile.create", "work", "--json"]).0, 0);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let page_port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || {
                let mut stream = stream;
                let mut buffer = [0u8; 4096];
                let read = stream.read(&mut buffer).unwrap_or(0);
                if read == 0 {
                    return;
                }
                let raw = String::from_utf8_lossy(&buffer[..read]).to_string();
                let path = raw.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("/");
                let (title, color, token) = if path.starts_with("/two") {
                    ("Two", "#0000ff", "PAGE_TWO")
                } else {
                    ("One", "#ff0000", "PAGE_ONE")
                };
                let body = format!("<!doctype html><html><head><title>{title}</title></head><body style=\"margin:0;background:{color};height:100vh\"><p style=\"color:#fff;font-size:48px\">{token}</p></body></html>");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            });
        }
    });
    let base = format!("http://127.0.0.1:{page_port}");
    assert_eq!(run_cli(&root, &["page.open", &format!("{base}/one?token=SECRET_DASH_QUERY"), "--profile", "work", "--json"]).0, 0);

    let mut dashboard: Child = Command::new(exe())
        .args(["dashboard", "--port", "0"])
        .env("CHROMATIN_HOME", &root)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = dashboard.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(line.trim()).unwrap();
    let port = ready["port"].as_u64().unwrap() as u16;
    assert_eq!(ready["bind"], "127.0.0.1");
    let host = format!("127.0.0.1:{port}");

    let (status, html) = request(port, "GET", "/", &[("Host", &host)]);
    assert_eq!(status, 200, "{html}");
    assert!(html.contains("Live session view") && html.contains("handoff") && html.contains("/api/frame/"));
    let (status, _) = request(port, "GET", "/", &[("Host", "evil.example")]);
    assert_eq!(status, 403);
    let (status, _) = request(port, "GET", "/api/status", &[("Host", &host), ("Origin", "http://evil.example")]);
    assert_eq!(status, 403);

    let (status, body) = request(port, "GET", "/api/status", &[("Host", &host)]);
    assert_eq!(status, 200, "{body}");
    let status_json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(status_json["ok"], true);
    assert_eq!(status_json["profiles"]["work"]["running"], true, "{status_json}");
    assert_eq!(status_json["profiles"]["work"]["mode"], "headless");
    assert_eq!(status_json["profiles"]["work"]["engine"], "chromium");
    assert!(status_json["sessions"].as_array().unwrap().iter().any(|s| s["profile"] == "work" && s["running"] == true));
    assert!(status_json["engines"].is_array());

    let (status, frame1_body) = request(port, "GET", "/api/frame/work", &[("Host", &host)]);
    assert_eq!(status, 200, "{frame1_body}");
    let frame1: Value = serde_json::from_str(&frame1_body).unwrap();
    assert_eq!(frame1["ok"], true);
    assert_eq!(frame1["mime"], "image/jpeg");
    assert_eq!(frame1["title"], "One");
    assert!(!frame1["url"].as_str().unwrap().contains("SECRET_DASH_QUERY"), "dashboard frame leaked url token: {frame1}");
    let shot1 = frame1["imageBase64"].as_str().unwrap().to_string();
    assert!(shot1.len() > 500, "frame too small: {}", shot1.len());
    assert!(!shot1.contains("SECRET_DASH_QUERY"));

    // Live view reflects navigation in real time.
    assert_eq!(run_cli(&root, &["page.open", &format!("{base}/two"), "--profile", "work", "--json"]).0, 0);
    let (status, frame2_body) = request(port, "GET", "/api/frame/work", &[("Host", &host)]);
    assert_eq!(status, 200, "{frame2_body}");
    let frame2: Value = serde_json::from_str(&frame2_body).unwrap();
    assert_eq!(frame2["title"], "Two");
    assert_ne!(frame2["imageBase64"], shot1, "live frame did not change after navigation");

    // Handoff is visible and actionable from the dashboard.
    let (code, handoff) = run_cli(&root, &["browser.handoff", "--profile", "work", "--mode", "headless", "--detach", "--timeout", "15000", "--json"]);
    assert_eq!(code, 0, "handoff start failed: {handoff}");
    let (_, status_body) = request(port, "GET", "/api/status", &[("Host", &host)]);
    let status_json: Value = serde_json::from_str(&status_body).unwrap();
    assert_eq!(status_json["profiles"]["work"]["handoff"]["handoff"], true, "{status_json}");
    assert_eq!(status_json["profiles"]["work"]["handoff"]["state"]["state"], "running_headed", "{status_json}");
    let (status, missing_header) = request(port, "POST", "/api/handoff/work/complete", &[("Host", &host)]);
    assert_eq!(status, 403, "{missing_header}");
    let (status, completed_body) = request(
        port,
        "POST",
        "/api/handoff/work/complete",
        &[("Host", &host), ("X-Chromatin-Dashboard", "1")],
    );
    assert_eq!(status, 200, "{completed_body}");
    let completed: Value = serde_json::from_str(&completed_body).unwrap();
    assert_eq!(completed["ok"], true);
    assert_eq!(completed["resumed"], true, "{completed}");
    assert_eq!(completed["mode"], "headless");
    let (_, status_body) = request(port, "GET", "/api/status", &[("Host", &host)]);
    let status_json: Value = serde_json::from_str(&status_body).unwrap();
    assert_eq!(status_json["profiles"]["work"]["handoff"]["handoff"], false, "{status_json}");
    let (status, frame3_body) = request(port, "GET", "/api/frame/work", &[("Host", &host)]);
    assert_eq!(status, 200, "frame after handoff resume failed: {frame3_body}");

    // Non-loopback bind refused.
    let refused = Command::new(exe())
        .args(["dashboard", "--bind", "0.0.0.0", "--port", "0"])
        .env("CHROMATIN_HOME", &root)
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2));
    let refused_json: Value = serde_json::from_slice(&refused.stdout).unwrap_or(Value::Null);
    assert_eq!(refused_json["error"]["code"], "non_loopback_bind_refused");

    let _ = run_cli(&root, &["browser.stop", "--profile", "work", "--json"]);
    let _ = run_cli(&root, &["daemon.close", "--json"]);
    let _ = dashboard.kill();
    let _ = dashboard.wait();
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    let _ = fs::remove_dir_all(&root);
}

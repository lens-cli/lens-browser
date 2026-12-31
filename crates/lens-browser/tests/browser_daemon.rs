use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use lens_core::cdp::CdpClient;
use lens_core::daemon::{daemon_registry_path, wait_for_daemon};
use lens_core::setup::find_chromium_binary;
use lens_core::ProfileLock;
use lens_core::ProfileStore;
use serde_json::Value;

fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_lens-browser")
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
        .env("LENS_HOME", root)
        .env("LENS_IDLE_TIMEOUT_MS", "15000")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn run_cli(root: &Path, args: &[&str]) -> (i32, Value) {
    let output = Command::new(exe())
        .args(args)
        .env("LENS_HOME", root)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    (output.status.code().unwrap_or(-1), parsed)
}

fn wait_until<F: FnMut() -> bool>(timeout_ms: u64, mut predicate: F) -> bool {
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(timeout_ms) {
        if predicate() {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    false
}

#[test]
fn browser_start_stop_persists_profile_state_across_relaunch() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("browser-daemon");
    unsafe {
        std::env::set_var("LENS_HOME", &root);
    }
    let mut daemon = spawn_daemon(&root);
    let _client = wait_for_daemon(5000).unwrap();
    let profiles = ProfileStore::with_roots(root.join("profiles"), root.join("vault"));
    profiles.create("work").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_server = hits.clone();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let index = hits_server.fetch_add(1, Ordering::SeqCst);
            let setter = if index == 0 {
                "<script>if(!localStorage.getItem('lens-test'))localStorage.setItem('lens-test','persisted');if(!document.cookie.includes('sid=abc'))document.cookie='sid=abc; path=/; max-age=3600';</script>"
            } else {
                ""
            };
            let body = format!("<!doctype html><html><head><title>Fixture</title></head><body>{setter}<p id=\"t\">HELLO_TOKEN</p></body></html>");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    let url = format!("http://127.0.0.1:{port}/");

    let (code, started) = run_cli(&root, &["browser.start", "--profile", "work", "--mode", "headless", "--json"]);
    assert_eq!(code, 0, "browser.start failed: {started}");
    let endpoint = started["cdpEndpoint"].as_str().unwrap().to_string();
    assert!(endpoint.starts_with("ws://127.0.0.1:"));

    let profile_dir = profiles.dir_for("work").unwrap();
    let lock_err = ProfileLock::acquire(&profile_dir, serde_json::json!({"probe": true})).unwrap_err();
    assert_eq!(lock_err.code, "profile_locked");

    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (_target, session) = cdp.new_page("about:blank").unwrap();
    cdp.navigate(&session, &url).unwrap();
    assert!(wait_until(10_000, || {
        cdp.evaluate(&session, "document.getElementById('t')?.innerText || ''")
            .map(|value| value == "HELLO_TOKEN")
            .unwrap_or(false)
    }));
    assert_eq!(cdp.evaluate(&session, "localStorage.getItem('lens-test')").unwrap(), "persisted");
    cdp.close();

    let (code, stopped) = run_cli(&root, &["browser.stop", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "browser.stop failed: {stopped}");
    assert_eq!(stopped["stopped"], true);
    let released = wait_until(5000, || {
        match ProfileLock::acquire(&profile_dir, serde_json::json!({"probe": true})) {
            Ok(lock) => {
                drop(lock);
                true
            }
            Err(_) => false,
        }
    });
    assert!(released, "profile lock was not released after browser.stop");

    let (code, restarted) = run_cli(&root, &["browser.start", "--profile", "work", "--mode", "headless", "--json"]);
    assert_eq!(code, 0, "second browser.start failed: {restarted}");
    let endpoint2 = restarted["cdpEndpoint"].as_str().unwrap().to_string();
    let mut cdp2 = CdpClient::connect(&endpoint2).unwrap();
    let (_t2, session2) = cdp2.new_page("about:blank").unwrap();
    cdp2.navigate(&session2, &url).unwrap();
    assert!(wait_until(10_000, || {
        cdp2.evaluate(&session2, "document.getElementById('t')?.innerText || ''")
            .map(|value| value == "HELLO_TOKEN")
            .unwrap_or(false)
    }));
    assert_eq!(
        cdp2.evaluate(&session2, "localStorage.getItem('lens-test')").unwrap(),
        "persisted",
        "localStorage did not persist"
    );
    assert!(cdp2
        .evaluate(&session2, "document.cookie")
        .unwrap()
        .as_str()
        .unwrap()
        .contains("sid=abc"), "cookie did not persist");
    cdp2.close();

    let (code, _) = run_cli(&root, &["browser.stop", "--profile", "work", "--json"]);
    assert_eq!(code, 0);
    let _ = run_cli(&root, &["daemon.close", "--json"]);
    let _ = daemon.kill();
    let registry_exists = daemon_registry_path().exists();
    let _ = registry_exists;
    fs::remove_dir_all(&root).unwrap();
}

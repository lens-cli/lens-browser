use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use chromatin_core::daemon::wait_for_daemon;
use chromatin_core::setup::find_chromium_binary;
use chromatin_core::{ProfileLock, ProfileStore};
use serde_json::{Value, json};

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
        .env("CHROMATIN_IDLE_TIMEOUT_MS", "60000")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn cli(root: &Path, args: &[&str]) -> (i32, Value, String) {
    let output = Command::new(exe())
        .args(args)
        .env("CHROMATIN_HOME", root)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    (
        output.status.code().unwrap_or(-1),
        parsed,
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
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

fn lock_is_free(root: &Path, profile: &str) -> bool {
    let profiles = ProfileStore::with_roots(root.join("profiles"), root.join("vault"));
    let dir = profiles.dir_for(profile).unwrap();
    match ProfileLock::acquire(&dir, json!({ "probe": true })) {
        Ok(lock) => {
            drop(lock);
            true
        }
        Err(_) => false,
    }
}

fn wait_lock_free(root: &Path, profile: &str, timeout_ms: u64) -> bool {
    wait_until(timeout_ms, || {
        if !lock_is_free(root, profile) {
            return false;
        }
        true
    })
}

#[test]
fn handoff_blocks_progresses_times_out_cancels_and_recovers_from_journal() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("handoff-life");
    unsafe {
        std::env::set_var("CHROMATIN_HOME", &root);
    }
    let mut daemon = spawn_daemon(&root);
    let _client = wait_for_daemon(15_000).unwrap();
    assert_eq!(cli(&root, &["profile.create", "work", "--json"]).0, 0);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let body = "<!doctype html><html><head><title>Handoff Life</title></head><body><p>HANDOFF_LIFE_TOKEN</p></body></html>";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    let home = format!("http://127.0.0.1:{port}/");
    let profile_dir = {
        let profiles = ProfileStore::with_roots(root.join("profiles"), root.join("vault"));
        profiles.dir_for("work").unwrap()
    };
    let journal_path = profile_dir.join("handoff.json");

    // Scenario 1: blocking CLI, stderr progress, competing start refused, explicit complete resumes.
    let (code, opened, _) = cli(&root, &["page.open", &home, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "open failed: {opened}");
    let blocking = Command::new(exe())
        .args(["browser.handoff", "--profile", "work", "--mode", "headless", "--timeout", "15000", "--json"])
        .env("CHROMATIN_HOME", &root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    assert!(
        wait_until(10_000, || {
            fs::read_to_string(&journal_path)
                .ok()
                .map(|text| text.contains("running_headed"))
                .unwrap_or(false)
        }),
        "blocking handoff never reached running_headed"
    );
    let (code, competing, _) = cli(&root, &["browser.start", "--profile", "work", "--json"]);
    assert_ne!(code, 0, "competing start should be refused during handoff: {competing}");
    assert!(
        competing["error"]["code"] == "handoff_in_progress"
            || competing["error"]["code"] == "session_mode_conflict",
        "unexpected competing error: {competing}"
    );
    assert!(!lock_is_free(&root, "work"), "kernel lock must stay held during handoff");
    let (code, completed, _) = cli(&root, &["handoff.complete", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "complete failed: {completed}");
    let output = blocking.wait_with_output().unwrap();
    let blocking_json: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    assert_eq!(output.status.code(), Some(0), "blocking handoff output: {blocking_json}");
    assert_eq!(blocking_json["resumed"], true);
    assert_eq!(blocking_json["mode"], "headless");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("handoff") && stderr.contains("completed"), "stderr progress missing: {stderr}");
    assert!(!journal_path.exists(), "journal must be removed after complete");
    let (code, after, _) = cli(&root, &["page.get", "title", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "resumed page failed: {after}");

    // Scenario 2: timeout closes the headed window, checkpoints, leaves stopped and recoverable.
    let (code, started, _) = cli(&root, &["browser.handoff", "--profile", "work", "--mode", "headless", "--detach", "--timeout", "300", "--json"]);
    assert_eq!(code, 0, "detached handoff failed: {started}");
    assert_eq!(started["state"], "running_headed");
    assert!(
        wait_until(5_000, || {
            fs::read_to_string(&journal_path)
                .ok()
                .map(|text| text.contains("handoff_timeout"))
                .unwrap_or(false)
        }),
        "handoff did not time out"
    );
    let (code, status, _) = cli(&root, &["handoff.status", "--profile", "work", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(status["terminal"], true);
    assert_eq!(status["recoverable"], true);
    assert_eq!(status["state"]["state"], "handoff_timeout");
    assert!(wait_lock_free(&root, "work", 5000), "profile lock should be released after timeout stop");
    let (code, restarted, _) = cli(&root, &["browser.start", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "recovery start after timeout failed: {restarted}");
    assert!(!journal_path.exists(), "journal should be cleared after recovery start");
    assert_eq!(cli(&root, &["page.get", "title", "--profile", "work", "--json"]).0, 0);

    // Scenario 3: cancellation interrupts a blocking waiter and leaves recoverable journal.
    let blocking_cancel = Command::new(exe())
        .args(["browser.handoff", "--profile", "work", "--mode", "headless", "--timeout", "15000", "--json"])
        .env("CHROMATIN_HOME", &root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    assert!(
        wait_until(10_000, || {
            fs::read_to_string(&journal_path)
                .ok()
                .map(|text| text.contains("running_headed"))
                .unwrap_or(false)
        }),
        "handoff for cancel never reached running_headed"
    );
    let (code, cancelled, _) = cli(&root, &["handoff.cancel", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "cancel failed: {cancelled}");
    assert_eq!(cancelled["state"], "handoff_cancelled");
    assert_eq!(cancelled["stopped"], true);
    let output = blocking_cancel.wait_with_output().unwrap();
    let cancel_json: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(cancel_json["error"]["code"], "handoff_cancelled");
    assert_eq!(
        fs::read_to_string(&journal_path).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok()).map(|v| v["state"].as_str().unwrap_or("").to_string()),
        Some("handoff_cancelled".to_string())
    );
    assert!(wait_lock_free(&root, "work", 5000), "profile lock should be released after cancel");
    let (code, restarted, _) = cli(&root, &["browser.start", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "recovery start after cancel failed: {restarted}");
    assert!(!journal_path.exists());

    // Scenario 4: daemon crash mid-handoff is recovered from journal without two browsers.
    let (code, started, _) = cli(&root, &["browser.handoff", "--profile", "work", "--mode", "headless", "--detach", "--timeout", "15000", "--json"]);
    assert_eq!(code, 0, "crash-scenario handoff failed: {started}");
    assert!(wait_until(5000, || journal_path.exists()));
    let _ = daemon.kill();
    let _ = daemon.wait();
    assert!(wait_lock_free(&root, "work", 8000), "orphaned supervisor did not release profile lock");
    assert!(journal_path.exists(), "journal should survive daemon crash");
    let mut daemon2 = spawn_daemon(&root);
    let _client2 = wait_for_daemon(15_000).unwrap();
    let (code, status, _) = cli(&root, &["handoff.status", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "status after crash failed: {status}");
    assert_eq!(status["handoff"], true);
    assert_eq!(status["state"]["state"], "running_headed");
    let (code, recovered, _) = cli(&root, &["browser.start", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "recovery start after crash failed: {recovered}");
    assert!(!journal_path.exists(), "journal cleared after crash recovery start");
    let (code, page, _) = cli(&root, &["page.open", &home, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "page open after crash recovery failed: {page}");

    let _ = cli(&root, &["daemon.close", "--json"]);
    for _ in 0..80 {
        if matches!(daemon2.try_wait(), Ok(Some(_))) {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    if matches!(daemon2.try_wait(), Ok(None)) {
        let _ = daemon2.kill();
    }
    let _ = daemon2.wait();
    let _ = fs::remove_dir_all(&root);
}

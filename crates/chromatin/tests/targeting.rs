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

fn run_cli(root: &Path, args: &[&str], envs: &[(&str, &str)]) -> (i32, Value) {
    let mut command = Command::new(exe());
    command.args(args).env("CHROMATIN_HOME", root);
    for (name, value) in envs {
        command.env(name, value);
    }
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    (output.status.code().unwrap_or(-1), parsed)
}

#[test]
fn targeting_resolution_rule_and_help_contract() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("targeting");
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
    assert_eq!(run_cli(&root, &["profile.create", "work", "--json"], &[]).0, 0);
    assert_eq!(run_cli(&root, &["profile.create", "work2", "--json"], &[]).0, 0);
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
                let raw = String::from_utf8_lossy(&buffer[..read]).to_string();
                let path = raw.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("/");
                let body = if path.starts_with("/two") {
                    "<!doctype html><html><head><title>Two</title></head><body><p>TWO_TOKEN</p></body></html>"
                } else {
                    "<!doctype html><html><head><title>One</title></head><body><p>ONE_TOKEN</p></body></html>"
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            });
        }
    });
    let base = format!("http://127.0.0.1:{port}");

    // No active sessions -> no_active_session.
    let (code, none) = run_cli(&root, &["page.text", "--json"], &[]);
    assert_eq!(code, 2, "{none}");
    assert_eq!(none["error"]["code"], "no_active_session", "{none}");

    // One active session -> implicit targeting.
    assert_eq!(run_cli(&root, &["page.open", &format!("{base}/one"), "--profile", "work", "--json"], &[]).0, 0);
    let (code, text) = run_cli(&root, &["page.text", "--json"], &[]);
    assert_eq!(code, 0, "single active session resolution failed: {text}");
    assert!(text["text"].as_str().unwrap().contains("ONE_TOKEN"), "{text}");

    // Two active sessions -> ambiguous_target with candidates.
    assert_eq!(run_cli(&root, &["page.open", &format!("{base}/two"), "--profile", "work2", "--json"], &[]).0, 0);
    let (code, ambiguous) = run_cli(&root, &["page.text", "--json"], &[]);
    assert_eq!(code, 2, "{ambiguous}");
    assert_eq!(ambiguous["error"]["code"], "ambiguous_target", "{ambiguous}");
    let candidates = ambiguous["error"]["details"]["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 2, "{ambiguous}");
    assert!(candidates.iter().any(|c| c["profile"] == "work"));
    assert!(candidates.iter().any(|c| c["profile"] == "work2"));

    let (_, sessions_json) = run_cli(&root, &["session.list", "--json"], &[]);
    let sessions = sessions_json["sessions"].as_array().unwrap();
    let work2_session = sessions
        .iter()
        .find(|s| s["profile"] == "work2" && s["running"] == true)
        .unwrap_or_else(|| panic!("no running work2 session in {sessions_json}"))["id"]
        .as_str()
        .unwrap()
        .to_string();

    // CHROMATIN_SESSION env resolves explicitly.
    let (code, env_text) = run_cli(&root, &["page.text", "--json"], &[("CHROMATIN_SESSION", &work2_session)]);
    assert_eq!(code, 0, "CHROMATIN_SESSION resolution failed: {env_text}");
    assert!(env_text["text"].as_str().unwrap().contains("TWO_TOKEN"), "{env_text}");

    // CHROMATIN_PROFILE env resolves explicitly.
    let (code, env_profile) = run_cli(&root, &["page.text", "--json"], &[("CHROMATIN_PROFILE", "work")]);
    assert_eq!(code, 0, "CHROMATIN_PROFILE resolution failed: {env_profile}");
    assert!(env_profile["text"].as_str().unwrap().contains("ONE_TOKEN"), "{env_profile}");

    // Explicit flag beats env.
    let (code, explicit) = run_cli(
        &root,
        &["page.text", "--profile", "work2", "--json"],
        &[("CHROMATIN_PROFILE", "work"), ("CHROMATIN_SESSION", &work2_session)],
    );
    assert_eq!(code, 0, "{explicit}");
    assert!(explicit["text"].as_str().unwrap().contains("TWO_TOKEN"), "{explicit}");

    // Every command accepts --help (sample across families) and JSON contract holds.
    for command in ["page.open", "page.click", "flow.run", "mcp.http", "dashboard", "batch.text", "adapter.load", "plugin.run", "challenge.handle"] {
        let output = Command::new(exe())
            .args([command, "--help"])
            .env("CHROMATIN_HOME", &root)
            .output()
            .unwrap();
        assert!(output.status.success(), "{command} --help failed");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("Usage: chromatin"), "{command} --help output: {text}");
    }

    let _ = run_cli(&root, &["browser.stop", "--profile", "work", "--json"], &[]);
    let _ = run_cli(&root, &["browser.stop", "--profile", "work2", "--json"], &[]);
    let _ = run_cli(&root, &["daemon.close", "--json"], &[]);
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    let _ = fs::remove_dir_all(&root);
}

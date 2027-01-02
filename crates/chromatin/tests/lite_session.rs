use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;

use chromatin_core::daemon::wait_for_daemon;
use serde_json::Value;

fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_chromatin")
}

fn lite_binary() -> PathBuf {
    let path = Path::new(exe()).with_file_name(if cfg!(windows) { "chromatin-lite.exe" } else { "chromatin-lite" });
    assert!(path.is_file(), "chromatin-lite binary missing at {}", path.display());
    path
}

fn temp_root(label: &str) -> PathBuf {
    let base = if cfg!(unix) { PathBuf::from("/tmp") } else { std::env::temp_dir() };
    let root = base.join(format!("lbr-{label}-{:016x}", rand::random::<u64>()));
    fs::create_dir_all(&root).unwrap();
    root
}

fn cli(root: &Path, args: &[&str]) -> (i32, Value) {
    let output = Command::new(exe())
        .args(args)
        .env("CHROMATIN_HOME", root)
        .env("CHROMATIN_LITE_BIN", lite_binary())
        .env("CHROMATIN_LITE_ALLOW_PRIVATE_NETWORK", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    (output.status.code().unwrap_or(-1), parsed)
}

#[test]
fn ephemeral_lite_session_routes_read_commands_through_lite_engine() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let body = "<!doctype html><html><head><title>Lite Route</title></head><body><main><h1>Heading</h1><p>ROUTED_LITE_TOKEN</p><a href=\"/next\">Next</a></main></body></html>";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    let root = temp_root("lite-session");
    unsafe {
        std::env::set_var("CHROMATIN_HOME", &root);
        std::env::set_var("CHROMATIN_LITE_BIN", lite_binary());
        std::env::set_var("CHROMATIN_LITE_ALLOW_PRIVATE_NETWORK", "1");
    }
    let mut daemon: Child = Command::new(exe())
        .arg("__daemon")
        .env("CHROMATIN_HOME", &root)
        .env("CHROMATIN_IDLE_TIMEOUT_MS", "60000")
        .env("CHROMATIN_LITE_BIN", lite_binary())
        .env("CHROMATIN_LITE_ALLOW_PRIVATE_NETWORK", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for_daemon(15_000).expect("daemon ready");

    let (code, created) = cli(&root, &["session.create", "--ephemeral", "--engine", "lite", "--json"]);
    assert_eq!(code, 0, "session.create failed: {created}");
    assert_eq!(created["session"]["engine"], "lite");
    let session_id = created["session"]["id"].as_str().unwrap().to_string();

    let (code, started) = cli(&root, &["session.start", &session_id, "--json"]);
    assert_eq!(code, 0, "session.start failed: {started}");
    assert_eq!(started["engine"], "lite");
    assert_eq!(started["running"], true);
    assert!(started["cdpEndpoint"].as_str().unwrap().starts_with("ws://127.0.0.1:"));

    let url = format!("http://127.0.0.1:{port}/page");
    let (code, opened) = cli(&root, &["page.open", &url, "--session", &session_id, "--json"]);
    assert_eq!(code, 0, "page.open failed: {opened}");
    assert_eq!(opened["engine"], "lite");
    assert_eq!(opened["title"], "Lite Route");
    assert_eq!(opened["url"], url);

    let (code, text) = cli(&root, &["page.text", "--session", &session_id, "--json"]);
    assert_eq!(code, 0, "page.text failed: {text}");
    assert_eq!(text["engine"], "lite");
    assert!(text["text"].as_str().unwrap().contains("ROUTED_LITE_TOKEN"));

    let (code, inspected) = cli(&root, &["page.inspect", "--session", &session_id, "--json"]);
    assert_eq!(code, 0, "page.inspect failed: {inspected}");
    assert!(inspected["tree"].as_str().unwrap().contains("link \"Next\""));

    let (code, title) = cli(&root, &["page.get", "title", "--session", &session_id, "--json"]);
    assert_eq!(code, 0);
    assert_eq!(title["value"], "Lite Route");

    let (code, evaluated) = cli(&root, &["page.eval", "document.title", "--session", &session_id, "--json"]);
    assert_eq!(code, 0);
    assert_eq!(evaluated["value"], "Lite Route");

    let (code, reloaded) = cli(&root, &["page.reload", "--session", &session_id, "--json"]);
    assert_eq!(code, 0);
    assert_eq!(reloaded["title"], "Lite Route");

    let (code, back) = cli(&root, &["page.back", "--session", &session_id, "--json"]);
    assert_eq!(code, 3, "unsupported lite history should exit 3: {back}");
    assert_eq!(back["error"]["code"], "unsupported_capability");

    let (code, stopped) = cli(&root, &["session.stop", &session_id, "--json"]);
    assert_eq!(code, 0);
    assert_eq!(stopped["running"], false);

    let (code, engine) = cli(&root, &["engine.stop", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(engine["stopped"], true);

    let _ = cli(&root, &["daemon.close", "--json"]);
    for _ in 0..80 {
        if matches!(daemon.try_wait(), Ok(Some(_))) {
            break;
        }
        thread::sleep(std::time::Duration::from_millis(50));
    }
    if matches!(daemon.try_wait(), Ok(None)) {
        let _ = daemon.kill();
    }
    let _ = daemon.wait();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn session_engine_validation_rejects_lite_on_profile_and_unknown_engines() {
    let root = temp_root("lite-validation");
    let (code, _) = cli(&root, &["profile.create", "p1", "--json"]);
    assert_eq!(code, 0);
    let (code, rejected) = cli(&root, &["session.create", "--profile", "p1", "--engine", "lite", "--json"]);
    assert_ne!(code, 0);
    assert_eq!(rejected["error"]["code"], "invalid_session");
    let (code, unknown) = cli(&root, &["session.create", "--ephemeral", "--engine", "bogus", "--json"]);
    assert_ne!(code, 0);
    assert_eq!(unknown["error"]["code"], "unsupported_engine");
    let (code, ok) = cli(&root, &["session.create", "--ephemeral", "--engine", "lite", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(ok["session"]["engine"], "lite");
    let _ = fs::remove_dir_all(&root);
}

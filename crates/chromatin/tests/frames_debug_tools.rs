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
fn frames_waits_console_redaction_and_debug_tools() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("debugtools");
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
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 8192];
            let read = stream.read(&mut buffer).unwrap_or(0);
            let raw = String::from_utf8_lossy(&buffer[..read]).to_string();
            let path = raw.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("/").to_string();
            let body = if path.starts_with("/frame") {
                "<!doctype html><html><head><title>Child Frame</title></head><body><p>FRAME_TOKEN_1</p><button id=\"frame-btn\">Frame Button</button></body></html>".to_string()
            } else if path.starts_with("/api/delayed") {
                "{\"ok\":true}".to_string()
            } else {
                format!(r#"<!doctype html><html><head><title>Debug Fixture</title></head><body>
<h1 id="heading">Main Heading</h1>
<p>MAIN_TOKEN_1</p>
<iframe name="childframe" title="Child" src="/frame"></iframe>
<button id="noname"></button>
<img src="/missing.png?token=SECRET_NET_123" />
<p id="secret">API_TOKEN=SECRET_PAGE_999</p>
<script>
console.log('LEAK https://127.0.0.1:{port}/x?token=SECRET_CONSOLE_123');
console.error('Authorization: Bearer SECRET_BEARER_456');

</script>
</body></html>"#)
            };
            let content_type = if path.starts_with("/api/") { "application/json" } else { "text/html; charset=utf-8" };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                content_type,
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    let base = format!("http://127.0.0.1:{port}");
    let (code, opened) = run_cli(&root, &["page.open", &format!("{base}/main?token=SECRET_PAGE_QUERY"), "--profile", "work", "--json"]);
    assert_eq!(code, 0, "open failed: {opened}");

    let (code, frames) = run_cli(&root, &["page.frames", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "frames failed: {frames}");
    let list = frames["frames"].as_array().unwrap();
    assert!(list.len() >= 2, "expected root + iframe: {frames}");
    assert!(list.iter().any(|f| f["url"].as_str().unwrap_or("").contains("/frame")), "{frames}");
    assert!(!frames.to_string().contains("SECRET_PAGE_QUERY"), "frame url leaked: {frames}");

    let (code, frame_text) = run_cli(&root, &["page.frame-text", "childframe", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "frame-text failed: {frame_text}");
    assert!(frame_text["text"].as_str().unwrap().contains("FRAME_TOKEN_1"), "{frame_text}");
    let (code, frame_eval) = run_cli(&root, &["page.frame-eval", "childframe", "document.getElementById('frame-btn').textContent='FRAME_MUTATED'; document.title", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "frame-eval failed: {frame_eval}");
    assert_eq!(frame_eval["value"], "Child Frame");
    let (_, frame_text2) = run_cli(&root, &["page.frame-text", "childframe", "--profile", "work", "--json"]);
    assert!(frame_text2["text"].as_str().unwrap().contains("FRAME_MUTATED"), "{frame_text2}");
    let (_, main_text) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    assert!(main_text["text"].as_str().unwrap().contains("MAIN_TOKEN_1"));
    let (code, missing_frame) = run_cli(&root, &["page.frame-text", "nope", "--profile", "work", "--json"]);
    assert_ne!(code, 0);
    assert_eq!(missing_frame["error"]["code"], "frame_not_found", "{missing_frame}");

    let (code, waited) = run_cli(&root, &["page.wait-network", "/missing.png", "--timeout", "4000", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "wait-network failed: {waited}");
    assert_eq!(waited["matched"], true);
    assert!(!waited["url"].as_str().unwrap().contains("SECRET_NET_123"), "waited url leaked: {waited}");
    let (code, timeout) = run_cli(&root, &["page.wait-network", "/never-requested", "--timeout", "200", "--profile", "work", "--json"]);
    assert_eq!(code, 4, "expected timeout exit 4: {timeout}");
    assert_eq!(timeout["error"]["code"], "wait_timeout", "{timeout}");

    let (code, console) = run_cli(&root, &["page.console", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "console failed: {console}");
    let console_text = console.to_string();
    assert!(!console_text.contains("SECRET_CONSOLE_123"), "console leaked URL token: {console}");
    assert!(!console_text.contains("SECRET_BEARER_456"), "console leaked bearer token: {console}");
    assert!(console_text.contains("[REDACTED]"), "console missing redaction marker: {console}");
    let (code, errors) = run_cli(&root, &["page.errors", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "errors failed: {errors}");
    assert!(errors["errors"].as_array().unwrap().len() >= 1);
    assert!(!errors.to_string().contains("SECRET_BEARER_456"), "errors leaked bearer token: {errors}");

    let trace_path = root.join("trace.json");
    let (code, trace) = run_cli(&root, &["page.trace", trace_path.to_str().unwrap(), "--profile", "work", "--json"]);
    assert_eq!(code, 0, "trace failed: {trace}");
    let trace_text = fs::read_to_string(&trace_path).unwrap();
    let trace_json: Value = serde_json::from_str(&trace_text).expect("trace must be valid JSON");
    assert!(trace_json["traceEvents"].as_array().map(|items| !items.is_empty()).unwrap_or(false), "trace has no events");
    assert!(!trace_text.contains("SECRET_PAGE_QUERY"), "trace leaked page query token");
    assert_eq!(trace["redacted"], true);

    let profile_path = root.join("profile.cpuprofile");
    let (code, profiler) = run_cli(&root, &["page.profiler", profile_path.to_str().unwrap(), "200", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "profiler failed: {profiler}");
    let profile_json: Value = serde_json::from_str(&fs::read_to_string(&profile_path).unwrap()).expect("profile must be valid JSON");
    assert!(profile_json["nodes"].as_array().map(|items| !items.is_empty()).unwrap_or(false));
    assert!(profiler["samples"].as_u64().unwrap_or(0) > 0, "{profiler}");

    let (code, vitals) = run_cli(&root, &["page.vitals", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "vitals failed: {vitals}");
    assert_eq!(vitals["vitals"]["title"], "Debug Fixture");
    assert!(vitals["vitals"]["loadMs"].is_number(), "{vitals}");
    assert!(vitals["vitals"]["resourceCount"].as_u64().unwrap_or(0) >= 1, "{vitals}");
    assert!(!vitals.to_string().contains("SECRET_PAGE_QUERY"), "vitals leaked url token: {vitals}");

    let (code, a11y) = run_cli(&root, &["page.a11y", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "a11y failed: {a11y}");
    assert!(a11y["nodeCount"].as_u64().unwrap_or(0) > 0);
    assert!(a11y["issues"].as_array().map(|items| !items.is_empty()).unwrap_or(false), "expected missing-name issues: {a11y}");
    assert!(!a11y.to_string().contains("SECRET_PAGE_999"), "a11y leaked page secret: {a11y}");

    let (_, inspect) = run_cli(&root, &["page.inspect", "--profile", "work", "--json"]);
    let heading_ref = inspect["refs"]
        .as_object()
        .unwrap()
        .iter()
        .find(|(_, value)| value["name"] == "Main Heading")
        .map(|(key, _)| key.clone())
        .unwrap();
    let (code, highlight) = run_cli(&root, &["page.highlight", &heading_ref, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "highlight failed: {highlight}");
    assert_eq!(highlight["highlighted"], true);
    assert!(highlight["nodeId"].as_i64().unwrap_or(0) > 0);

    let (code, injected) = run_cli(
        &root,
        &[
            "page.eval",
            "(() => { const app = document.createElement('div'); app.id = 'app'; app.__reactContainer$test = { type: { displayName: 'App' }, memoizedProps: {}, child: { type: 'div', memoizedProps: { id: 'root', token: 'REACT_SECRET_TOKEN' }, child: null, sibling: null }, sibling: null }; document.body.appendChild(app); return true; })()",
            "--profile",
            "work",
            "--json",
        ],
    );
    assert_eq!(code, 0, "react injection failed: {injected}");
    let (code, react) = run_cli(&root, &["page.react", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "react failed: {react}");
    assert_eq!(react["react"]["available"], true, "react tree not detected: {react}");
    assert_eq!(react["react"]["tree"][0]["name"], "App", "{react}");
    assert!(!react.to_string().contains("REACT_SECRET_TOKEN"), "react tree leaked token: {react}");
    assert!(react.to_string().contains("[REDACTED]"), "react tree missing redaction: {react}");

    let _ = run_cli(&root, &["browser.stop", "--profile", "work", "--json"]);
    let _ = run_cli(&root, &["daemon.close", "--json"]);
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    let _ = fs::remove_dir_all(&root);
}

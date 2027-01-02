use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use chromatin_core::daemon::wait_for_daemon;
use serde_json::Value;

fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_chromatin")
}

fn lite_binary() -> PathBuf {
    let path = Path::new(exe()).with_file_name(if cfg!(windows) { "chromatin-lite.exe" } else { "chromatin-lite" });
    assert!(path.is_file(), "chromatin-lite missing at {}", path.display());
    path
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
        .env("CHROMATIN_LITE_BIN", lite_binary())
        .env("CHROMATIN_LITE_ALLOW_PRIVATE_NETWORK", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    (output.status.code().unwrap_or(-1), parsed)
}

#[test]
fn flow_record_replay_and_batch_isolation_policies() {
    let root = temp_root("flows-batch");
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
    let _client = wait_for_daemon(15_000).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || {
                let mut stream = stream;
                let mut buffer = [0u8; 8192];
                let read = stream.read(&mut buffer).unwrap_or(0);
                if read == 0 {
                    return;
                }
                let raw = String::from_utf8_lossy(&buffer[..read]).to_string();
                let path = raw.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("/").to_string();
                let cookie_present = raw.lines().any(|line| line.to_lowercase().starts_with("cookie:") && line.contains("sid=shared"));
                let (body, extra) = if path.starts_with("/form") {
                    (r#"<!doctype html><html><head><title>Form Flow</title></head><body>
<label for="name">Name</label><input id="name" oninput="document.getElementById('echo').textContent='ECHO:'+this.value" />
<button id="go" onclick="document.getElementById('result').textContent='RESULT:'+document.getElementById('name').value">Go</button>
<p id="echo">EMPTY</p><p id="result">WAIT</p></body></html>"#.to_string(), String::new())
                } else if path.starts_with("/batch1") {
                    (format!("<!doctype html><html><head><title>Batch One</title></head><body><p>BATCH_ONE_TOKEN</p><p>COOKIE:{}</p></body></html>", if cookie_present { "present" } else { "none" }), "Set-Cookie: sid=shared; Path=/\r\n".to_string())
                } else if path.starts_with("/batch2") {
                    (format!("<!doctype html><html><head><title>Batch Two</title></head><body><p>BATCH_TWO_TOKEN</p><p>COOKIE:{}</p></body></html>", if cookie_present { "present" } else { "none" }), String::new())
                } else {
                    ("<!doctype html><html><body>OTHER</body></html>".to_string(), String::new())
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n{}Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                    extra,
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            });
        }
    });
    let base = format!("http://127.0.0.1:{port}");
    assert_eq!(run_cli(&root, &["profile.create", "work", "--json"]).0, 0);
    assert_eq!(run_cli(&root, &["page.open", &format!("{base}/form"), "--profile", "work", "--json"]).0, 0);
    let (_, inspect) = run_cli(&root, &["page.inspect", "--profile", "work", "--json"]);
    let refs = inspect["refs"].as_object().unwrap();
    let field = refs.iter().find(|(_, v)| v["selector"] == "#name").map(|(k, _)| k.clone()).unwrap();
    let go = refs.iter().find(|(_, v)| v["selector"] == "#go").map(|(k, _)| k.clone()).unwrap();

    let (code, started) = run_cli(&root, &["flow.record", "signup", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "flow.record failed: {started}");
    assert_eq!(started["recording"], true);
    assert_eq!(run_cli(&root, &["page.fill", &field, "Ada", "--profile", "work", "--json"]).0, 0);
    assert_eq!(run_cli(&root, &["page.click", &go, "--profile", "work", "--json"]).0, 0);
    assert_eq!(run_cli(&root, &["page.text", "--profile", "work", "--json"]).0, 0);
    let (code, stopped) = run_cli(&root, &["flow.stop", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "flow.stop failed: {stopped}");
    assert_eq!(stopped["name"], "signup");
    assert_eq!(stopped["stepCount"], 3, "recorded steps: {stopped}");
    assert!(root.join("flows/signup.json").is_file(), "flow file not saved");
    let (code, list) = run_cli(&root, &["flow.list", "--json"]);
    assert_eq!(code, 0);
    assert!(list["flows"].as_array().unwrap().iter().any(|flow| flow["name"] == "signup"));

    assert_eq!(run_cli(&root, &["page.open", &format!("{base}/form"), "--profile", "work", "--json"]).0, 0);
    let (code, replay) = run_cli(&root, &["flow.run", "signup", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "flow.run failed: {replay}");
    assert_eq!(replay["passed"], 3, "replay results: {replay}");
    assert_eq!(replay["failed"], 0);
    assert_eq!(replay["stoppedEarly"], false);
    let (_, text) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    assert!(text["text"].as_str().unwrap().contains("RESULT:Ada"), "replay did not reproduce result: {text}");

    // Fail-fast vs continue flow policy.
    assert_eq!(run_cli(&root, &["flow.record", "flaky", "--profile", "work", "--json"]).0, 0);
    assert_ne!(run_cli(&root, &["page.click", "e9999", "--profile", "work", "--json"]).0, 0);
    assert_eq!(run_cli(&root, &["page.text", "--profile", "work", "--json"]).0, 0);
    assert_eq!(run_cli(&root, &["flow.stop", "--profile", "work", "--json"]).0, 0);
    let (code, fail_fast) = run_cli(&root, &["flow.run", "flaky", "--profile", "work", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(fail_fast["failed"], 1);
    assert_eq!(fail_fast["passed"], 0);
    assert_eq!(fail_fast["stoppedEarly"], true);
    assert_eq!(fail_fast["results"].as_array().unwrap().len(), 1);
    let (code, continued) = run_cli(&root, &["flow.run", "flaky", "--profile", "work", "--continue", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(continued["failed"], 1);
    assert_eq!(continued["passed"], 1);
    assert_eq!(continued["stoppedEarly"], false);
    assert_eq!(continued["results"].as_array().unwrap().len(), 2);
    let (code, deleted) = run_cli(&root, &["flow.delete", "flaky", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(deleted["deleted"], true);

    // Batch: isolation between items and failure policies.
    let good1 = format!("{base}/batch1?token=BATCH_SECRET_1");
    let good2 = format!("{base}/batch2");
    let bad = "http://127.0.0.1:1/unreachable".to_string();
    let (code, batch) = run_cli(&root, &["batch.text", &good1, &bad, &good2, "--json"]);
    assert_eq!(code, 0, "batch failed: {batch}");
    assert_eq!(batch["total"], 3);
    assert_eq!(batch["passed"], 2, "{batch}");
    assert_eq!(batch["failed"], 1, "{batch}");
    assert_eq!(batch["isolated"], true);
    let results = batch["results"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["ok"], true);
    let text0 = results[0]["text"].as_str().unwrap();
    assert!(text0.contains("BATCH_ONE_TOKEN"), "{text0}");
    assert!(text0.contains("COOKIE:none"), "batch items shared cookies: {text0}");
    assert!(!results[0]["url"].as_str().unwrap().contains("BATCH_SECRET_1"), "batch url not redacted: {}", results[0]);
    assert_eq!(results[1]["ok"], false);
    assert!(results[1]["error"]["code"].is_string());
    assert_eq!(results[2]["ok"], true);
    let text2 = results[2]["text"].as_str().unwrap();
    assert!(text2.contains("BATCH_TWO_TOKEN"), "{text2}");
    assert!(text2.contains("COOKIE:none"), "batch items shared cookies: {text2}");

    let (code, fast) = run_cli(&root, &["batch.text", &bad, &good1, "--fail-fast", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(fast["processed"], 1, "fail-fast did not stop: {fast}");
    assert_eq!(fast["failed"], 1);
    assert_eq!(fast["results"].as_array().unwrap().len(), 1);

    let _ = run_cli(&root, &["daemon.close", "--json"]);
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    let _ = fs::remove_dir_all(&root);
}

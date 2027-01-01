use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use lens_core::daemon::wait_for_daemon;
use lens_core::setup::find_chromium_binary;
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

#[test]
fn routes_dialogs_clipboard_download_and_redacted_capture() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("netcap");
    unsafe {
        std::env::set_var("LENS_HOME", &root);
    }
    let mut daemon: Child = Command::new(exe())
        .arg("__daemon")
        .env("LENS_HOME", &root)
        .env("LENS_IDLE_TIMEOUT_MS", "60000")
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
            if path.starts_with("/file") {
                let body = b"DOWNLOAD_OK".to_vec();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Disposition: attachment; filename=\"report.txt\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.write_all(&body);
                continue;
            }
            if path.starts_with("/blocked.js") {
                let body = b"document.getElementById('blocked').textContent='BLOCKED_JS_TOKEN';";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.write_all(body);
                continue;
            }
            let body = r#"<!doctype html><html><head><title>Net Features</title></head><body>
<h1>Features</h1>
<a id="dl" href="/file" download>Download</a>
<button id="alertbtn" onclick="document.getElementById('alertout').textContent = confirm('Proceed?') ? 'CONFIRMED' : 'DISMISSED'">Ask</button>
<button id="promptbtn" onclick="document.getElementById('promptout').textContent = prompt('Name?','def') || 'EMPTY'">Prompt</button>
<p id="alertout">NO_ALERT</p><p id="promptout">NO_PROMPT</p>
<p id="secret">API_TOKEN=SECRET_PAGE_123</p>
<input id="pw" type="password" value="PASSWORD_SECRET_123" />
<span data-sensitive>DATA_PRIVATE_123</span>
<p>VISIBLE_OK</p>
<p id="blocked">NOT_BLOCKED</p>
<script src="/blocked.js"></script>
</body></html>"#;
            let headers = "X-Api-Key: SECRET_HEADER_123\r\nSet-Cookie: sid=SECRET_COOKIE_123; Path=/\r\n";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n{}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                headers,
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    let base = format!("http://127.0.0.1:{port}");
    let leaked_url = format!("{base}/page?token=SECRET_QUERY_123&x=1");

    assert_eq!(run_cli(&root, &["page.open", &leaked_url, "--profile", "work", "--json"]).0, 0);
    let (_, inspect) = run_cli(&root, &["page.inspect", "--profile", "work", "--json"]);
    let refs = inspect["refs"].as_object().unwrap();
    let by_name = |name: &str| -> String {
        refs.iter()
            .find(|(_, value)| value["name"] == name)
            .map(|(key, _)| key.clone())
            .unwrap_or_else(|| panic!("missing ref {name} in {inspect}"))
    };
    let download_ref = by_name("Download");
    let ask_ref = by_name("Ask");
    let prompt_ref = by_name("Prompt");

    // Network capture redacts query tokens, cookies, and sensitive response headers.
    let (code, network) = run_cli(&root, &["page.network", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "network capture failed: {network}");
    let requests = network["requests"].as_array().unwrap();
    let page_request = requests
        .iter()
        .find(|request| request["url"].as_str().unwrap_or("").contains("/page"))
        .expect("page request captured");
    let page_url = page_request["url"].as_str().unwrap();
    assert!(!page_url.contains("SECRET_QUERY_123"), "query token leaked: {page_url}");
    assert!(page_url.contains("REDACTED"), "expected redacted marker: {page_url}");
    let headers = &page_request["response"]["headers"];
    assert_eq!(headers["x-api-key"], "[REDACTED]", "header not redacted: {headers}");
    let request_headers = &page_request["requestHeaders"];
    assert_eq!(request_headers["cookie"], "[REDACTED]", "cookie request header not redacted: {request_headers}");
    assert_eq!(page_request["response"]["status"], 200);

    // Route: block subresource script.
    let (code, routed) = run_cli(&root, &["page.route", "/blocked.js", "block", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "route failed: {routed}");
    assert_eq!(routed["routes"].as_array().unwrap().len(), 1);
    let (code, reopened) = run_cli(&root, &["page.open", &format!("{base}/page"), "--profile", "work", "--json"]);
    assert_eq!(code, 0, "reopen failed: {reopened}");
    let (_, text) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    assert!(!text["text"].as_str().unwrap().contains("BLOCKED_JS_TOKEN"), "blocked script executed: {text}");

    // Route: mock a document response.
    let (code, mocked) = run_cli(
        &root,
        &["page.route", "*/mock-page*", "mock", "200", "<html><head><title>Mocked</title></head><body><p>MOCK_DOCUMENT_TOKEN</p></body></html>", "--profile", "work", "--json"],
    );
    assert_eq!(code, 0, "mock route failed: {mocked}");
    let (code, open_mock) = run_cli(&root, &["page.open", &format!("{base}/mock-page?token=SECRET_QUERY_123"), "--profile", "work", "--json"]);
    assert_eq!(code, 0, "mocked open failed: {open_mock}");
    let (_, mock_text) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    assert!(mock_text["text"].as_str().unwrap().contains("MOCK_DOCUMENT_TOKEN"), "mock body not served: {mock_text}");
    let (code, unrouted) = run_cli(&root, &["page.unroute", "--profile", "work", "--json"]);
    assert_eq!(code, 0);
    assert!(unrouted["routes"].as_array().unwrap().is_empty());

    // Restore normal page, then dialogs accept/dismiss/prompt.
    assert_eq!(run_cli(&root, &["page.open", &format!("{base}/page"), "--profile", "work", "--json"]).0, 0);
    let (_, inspect) = run_cli(&root, &["page.inspect", "--profile", "work", "--json"]);
    let refs = inspect["refs"].as_object().unwrap();
    let ask_ref = refs.iter().find(|(_, v)| v["name"] == "Ask").map(|(k, _)| k.clone()).unwrap_or(ask_ref);
    let prompt_ref = refs.iter().find(|(_, v)| v["name"] == "Prompt").map(|(k, _)| k.clone()).unwrap_or(prompt_ref);
    let download_ref = refs.iter().find(|(_, v)| v["name"] == "Download").map(|(k, _)| k.clone()).unwrap_or(download_ref);

    let (code, _) = run_cli(&root, &["page.dialog-policy", "accept", "--profile", "work", "--json"]);
    assert_eq!(code, 0);
    let (code, clicked) = run_cli(&root, &["page.click", &ask_ref, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "click with accepted dialog failed: {clicked}");
    let (_, text) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    assert!(text["text"].as_str().unwrap().contains("CONFIRMED"), "accepted confirm not observed: {text}");
    let (_, dialogs) = run_cli(&root, &["page.dialogs", "--profile", "work", "--json"]);
    let dialog_list = dialogs["dialogs"].as_array().unwrap();
    assert!(dialog_list.iter().any(|d| d["type"] == "confirm" && d["message"] == "Proceed?"), "dialogs: {dialogs}");

    let (code, _) = run_cli(&root, &["page.dialog-policy", "dismiss", "--profile", "work", "--json"]);
    assert_eq!(code, 0);
    let (code, clicked) = run_cli(&root, &["page.click", &ask_ref, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "click with dismissed dialog failed: {clicked}");
    let (_, text) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    assert!(text["text"].as_str().unwrap().contains("DISMISSED"), "dismissed confirm not observed: {text}");

    let (code, _) = run_cli(&root, &["page.dialog-policy", "accept", "Ada", "--profile", "work", "--json"]);
    assert_eq!(code, 0);
    let (code, clicked) = run_cli(&root, &["page.click", &prompt_ref, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "click with prompt failed: {clicked}");
    let (_, text) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    assert!(text["text"].as_str().unwrap().contains("Ada"), "prompt result not observed: {text}");
    let (_, _) = run_cli(&root, &["page.dialog-policy", "clear", "--profile", "work", "--json"]);

    // Clipboard write/read.
    let (code, wrote) = run_cli(&root, &["page.clipboard-write", "CLIPBOARD_SECRET_123", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "clipboard write failed: {wrote}");
    let (code, read) = run_cli(&root, &["page.clipboard-read", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "clipboard read failed: {read}");
    assert_eq!(read["text"], "CLIPBOARD_SECRET_123", "clipboard mismatch: {read}");

    // pushState updates location without reload.
    let (code, pushed) = run_cli(&root, &["page.pushstate", "/pushed?x=1", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "pushstate failed: {pushed}");
    assert!(pushed["url"].as_str().unwrap().ends_with("/pushed?x=1"), "{pushed}");
    let (_, current) = run_cli(&root, &["page.get", "url", "--profile", "work", "--json"]);
    assert!(current["value"].as_str().unwrap().ends_with("/pushed?x=1"), "{current}");

    // Download fixture.
    assert_eq!(run_cli(&root, &["page.open", &format!("{base}/page"), "--profile", "work", "--json"]).0, 0);
    let (_, inspect) = run_cli(&root, &["page.inspect", "--profile", "work", "--json"]);
    let refs = inspect["refs"].as_object().unwrap();
    let download_ref = refs
        .iter()
        .find(|(_, v)| v["name"] == "Download")
        .map(|(k, _)| k.clone())
        .expect("download ref");
    let download_dir = root.join("downloads");
    let (code, downloaded) = run_cli(
        &root,
        &["page.download", &download_ref, download_dir.to_str().unwrap(), "--profile", "work", "--json"],
    );
    assert_eq!(code, 0, "download failed: {downloaded}");
    let file_path = PathBuf::from(downloaded["file"].as_str().unwrap());
    assert_eq!(fs::read_to_string(&file_path).unwrap(), "DOWNLOAD_OK");
    assert_eq!(downloaded["name"], "report.txt");

    // Screenshot/PDF capture redacts sensitive page content; changing a secret changes no pixels.
    let (code, shot1) = run_cli(&root, &["page.screenshot", root.join("shot1.png").to_str().unwrap(), "--profile", "work", "--json"]);
    assert_eq!(code, 0, "screenshot failed: {shot1}");
    assert!(shot1["redacted"].as_u64().unwrap_or(0) >= 3, "expected redaction overlays: {shot1}");
    let (code, _) = run_cli(&root, &["page.eval", "document.getElementById('secret').textContent='API_TOKEN=SECRET_PAGE_456'; true", "--profile", "work", "--json"]);
    assert_eq!(code, 0);
    let (code, shot2) = run_cli(&root, &["page.screenshot", root.join("shot2.png").to_str().unwrap(), "--profile", "work", "--json"]);
    assert_eq!(code, 0, "second screenshot failed: {shot2}");
    let (code, diff) = run_cli(&root, &["page.diff", root.join("shot1.png").to_str().unwrap(), root.join("shot2.png").to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "diff failed: {diff}");
    assert_eq!(diff["changed"], false, "redacted secret leaked into screenshot pixels: {diff}");
    let (code, pdf) = run_cli(&root, &["page.pdf", root.join("capture.pdf").to_str().unwrap(), "--profile", "work", "--json"]);
    assert_eq!(code, 0, "pdf failed: {pdf}");
    assert!(pdf["redacted"].as_u64().unwrap_or(0) >= 3, "pdf redaction overlays missing: {pdf}");
    assert!(fs::metadata(root.join("capture.pdf")).unwrap().len() > 500);

    let _ = run_cli(&root, &["browser.stop", "--profile", "work", "--json"]);
    let _ = run_cli(&root, &["daemon.close", "--json"]);
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    let _ = fs::remove_dir_all(&root);
}

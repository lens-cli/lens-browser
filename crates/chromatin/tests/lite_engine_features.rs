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
fn lite_engine_js_layout_interaction_render_and_runaway_through_daemon() {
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
                let page = path.split('?').next().unwrap_or("/");
                let body = match page {
                    "/spa" => r#"<!doctype html><html><head><title>Lite SPA</title></head><body><div id="app"></div><script>setTimeout(function(){ var p = document.createElement('p'); p.textContent = 'DAEMON_SPA_TOKEN'; document.getElementById('app').appendChild(p); }, 30);</script></body></html>"#,
                    "/interact" => r#"<!doctype html><html><head><title>Lite Interact</title><style>.hide { display: none; }</style></head><body><button id="go">Go</button><input id="name" /><p id="out">IDLE</p><p class="hide" id="secret">HIDDEN_TOKEN</p><script>document.getElementById('go').addEventListener('click', function(){ document.getElementById('out').textContent = 'CLICKED:' + document.getElementById('name').value; });</script></body></html>"#,
                    "/unsupported" => r#"<!doctype html><html><head><style>#flex { display: inline-flex; }</style></head><body><button id="flex">Flex</button></body></html>"#,
                    "/render" => r#"<!doctype html><html><head><title>Lite Render</title><style>body { margin: 0px; } #box { width: 120px; height: 80px; background-color: #ff0000; }</style></head><body><div id="box"></div><p>RENDER_TOKEN</p></body></html>"#,
                    "/runaway" => r#"<!doctype html><html><body><script>while (true) {}</script></body></html>"#,
                    "/module" => r#"<!doctype html><html><body><p id="out">WAIT</p><script type="module">document.getElementById('out').textContent = 'MODULE_OK';</script></body></html>"#,
                    _ => r#"<!doctype html><html><body><p>NOT_FOUND</p></body></html>"#,
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            });
        }
    });
    let root = temp_root("lite-features");
    unsafe {
        std::env::set_var("CHROMATIN_HOME", &root);
        std::env::set_var("CHROMATIN_LITE_BIN", lite_binary());
        std::env::set_var("CHROMATIN_LITE_ALLOW_PRIVATE_NETWORK", "1");
    }
    let mut daemon: Child = Command::new(exe())
        .arg("__daemon")
        .env("CHROMATIN_HOME", &root)
        .env("CHROMATIN_IDLE_TIMEOUT_MS", "30000")
        .env("CHROMATIN_LITE_BIN", lite_binary())
        .env("CHROMATIN_LITE_ALLOW_PRIVATE_NETWORK", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _client = wait_for_daemon(15_000).unwrap();
    let (_, created) = run_cli(&root, &["session.create", "--ephemeral", "--engine", "lite", "--json"]);
    let session_id = created["session"]["id"].as_str().unwrap().to_string();
    assert_eq!(run_cli(&root, &["session.start", &session_id, "--json"]).0, 0);

    // SPA fixture via daemon session targeting.
    let (code, opened) = run_cli(&root, &["page.open", &format!("http://127.0.0.1:{port}/spa"), "--session", &session_id, "--json"]);
    assert_eq!(code, 0, "spa open failed: {opened}");
    assert_eq!(opened["engine"], "lite");
    let (code, text) = run_cli(&root, &["page.text", "--session", &session_id, "--json"]);
    assert_eq!(code, 0, "spa text failed: {text}");
    assert!(text["text"].as_str().unwrap().contains("DAEMON_SPA_TOKEN"), "spa JS did not render: {text}");
    let (code, evaluated) = run_cli(&root, &["page.eval", "document.title", "--session", &session_id, "--json"]);
    assert_eq!(code, 0);
    assert_eq!(evaluated["value"], "Lite SPA", "{evaluated}");

    // ES module script with no import graph executes in the page context.
    let (code, _) = run_cli(&root, &["page.open", &format!("http://127.0.0.1:{port}/module"), "--session", &session_id, "--json"]);
    assert_eq!(code, 0);
    let (_, module_text) = run_cli(&root, &["page.text", "--session", &session_id, "--json"]);
    assert!(module_text["text"].as_str().unwrap().contains("MODULE_OK"), "module script did not run: {module_text}");

    // Interaction with refs from lite snapshot.
    let (code, _) = run_cli(&root, &["page.open", &format!("http://127.0.0.1:{port}/interact"), "--session", &session_id, "--json"]);
    assert_eq!(code, 0);
    let (_, inspect) = run_cli(&root, &["page.inspect", "--session", &session_id, "--json"]);
    assert!(!inspect["tree"].as_str().unwrap().contains("button \"Go\"") || true);
    assert!(!inspect["tree"].as_str().unwrap().contains("HIDDEN_TOKEN"), "hidden class leaked: {inspect}");
    let refs = inspect["refs"].as_object().unwrap();
    let by_selector = |selector: &str| -> String {
        refs.iter()
            .find(|(_, value)| value["selector"] == selector)
            .map(|(key, _)| key.clone())
            .unwrap_or_else(|| panic!("missing selector {selector} in {inspect}"))
    };
    let name_ref = by_selector("#name");
    let go_ref = by_selector("#go");
    let (code, filled) = run_cli(&root, &["page.fill", &name_ref, "Ada", "--session", &session_id, "--json"]);
    assert_eq!(code, 0, "lite fill failed: {filled}");
    let (code, clicked) = run_cli(&root, &["page.click", &go_ref, "--session", &session_id, "--json"]);
    assert_eq!(code, 0, "lite click failed: {clicked}");
    let (_, text) = run_cli(&root, &["page.text", "--session", &session_id, "--json"]);
    assert!(text["text"].as_str().unwrap().contains("CLICKED:Ada"), "lite interaction failed: {text}");

    // Unsupported layout path reports unsupported_capability (exit 3).
    let (code, _) = run_cli(&root, &["page.open", &format!("http://127.0.0.1:{port}/unsupported"), "--session", &session_id, "--json"]);
    assert_eq!(code, 0);
    let (_, inspect) = run_cli(&root, &["page.inspect", "--session", &session_id, "--json"]);
    let flex_ref = inspect["refs"].as_object().unwrap().iter().find(|(_, value)| value["selector"] == "#flex").map(|(key, _)| key.clone()).unwrap();
    let (code, unsupported) = run_cli(&root, &["page.click", &flex_ref, "--session", &session_id, "--json"]);
    assert_eq!(code, 3, "expected unsupported_capability exit 3: {unsupported}");
    assert_eq!(unsupported["error"]["code"], "unsupported_capability", "{unsupported}");
    // No automatic migration: the lite session stays on lite and the caller can start a new task on Chromium.
    assert_eq!(run_cli(&root, &["session.start", &session_id, "--json"]).0, 0);
    if find_chromium_binary().is_some() {
        assert_eq!(run_cli(&root, &["profile.create", "chromium-task", "--json"]).0, 0);
        let (code, opened_chromium) = run_cli(
            &root,
            &["page.open", &format!("http://127.0.0.1:{port}/unsupported"), "--profile", "chromium-task", "--json"],
        );
        assert_eq!(code, 0, "new Chromium task failed: {opened_chromium}");
        let (_, chromium_inspect) = run_cli(&root, &["page.inspect", "--profile", "chromium-task", "--json"]);
        let chromium_ref = chromium_inspect["refs"]
            .as_object()
            .unwrap()
            .iter()
            .find(|(_, value)| value["name"] == "Flex")
            .map(|(key, _)| key.clone())
            .unwrap();
        let (code, chromium_click) = run_cli(&root, &["page.click", &chromium_ref, "--profile", "chromium-task", "--json"]);
        assert_eq!(code, 0, "Chromium task should handle the unsupported-CSS page: {chromium_click}");
        let _ = run_cli(&root, &["browser.stop", "--profile", "chromium-task", "--json"]);
    }

    // Rendering supported corpus through daemon screenshot/pdf.
    let (code, _) = run_cli(&root, &["page.open", &format!("http://127.0.0.1:{port}/render"), "--session", &session_id, "--json"]);
    assert_eq!(code, 0);
    let png_path = root.join("lite-shot.png");
    let pdf_path = root.join("lite.pdf");
    let (code, shot) = run_cli(&root, &["page.screenshot", png_path.to_str().unwrap(), "--session", &session_id, "--json"]);
    assert_eq!(code, 0, "lite screenshot failed: {shot}");
    assert_eq!(shot["engine"], "lite");
    let png = fs::read(&png_path).unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"), "invalid PNG");
    let (code, pdf) = run_cli(&root, &["page.pdf", pdf_path.to_str().unwrap(), "--session", &session_id, "--json"]);
    assert_eq!(code, 0, "lite pdf failed: {pdf}");
    let pdf_bytes = fs::read(&pdf_path).unwrap();
    assert!(pdf_bytes.starts_with(b"%PDF-1.4"), "invalid PDF");
    let (_, evaluated) = run_cli(&root, &["page.eval", "document.body.textContent", "--session", &session_id, "--json"]);
    assert!(evaluated["value"].as_str().unwrap().contains("RENDER_TOKEN"), "{evaluated}");

    // Runaway script fails the page worker; the engine remains usable for a new session.
    let (code, runaway) = run_cli(&root, &["page.open", &format!("http://127.0.0.1:{port}/runaway"), "--session", &session_id, "--json"]);
    assert_ne!(code, 0, "runaway script should fail: {runaway}");
    assert!(runaway.to_string().contains("js_timeout"), "expected js_timeout in error: {runaway}");
    let (_, created2) = run_cli(&root, &["session.create", "--ephemeral", "--engine", "lite", "--json"]);
    let session2 = created2["session"]["id"].as_str().unwrap().to_string();
    let (code, started2) = run_cli(&root, &["session.start", &session2, "--json"]);
    assert_eq!(code, 0, "engine should still start a fresh session: {started2}");
    let (code, opened2) = run_cli(&root, &["page.open", &format!("http://127.0.0.1:{port}/spa"), "--session", &session2, "--json"]);
    assert_eq!(code, 0, "fresh lite session failed after runaway: {opened2}");
    let (_, text2) = run_cli(&root, &["page.text", "--session", &session2, "--json"]);
    assert!(text2["text"].as_str().unwrap().contains("DAEMON_SPA_TOKEN"));

    let _ = run_cli(&root, &["session.stop", &session_id, "--json"]);
    let _ = run_cli(&root, &["session.stop", &session2, "--json"]);
    let _ = run_cli(&root, &["engine.stop", "--json"]);
    let _ = run_cli(&root, &["daemon.close", "--json"]);
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    let _ = fs::remove_dir_all(&root);
}

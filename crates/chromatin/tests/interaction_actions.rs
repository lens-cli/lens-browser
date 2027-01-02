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
fn actionable_interaction_failures_and_keyboard_primitives() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("interact-actions");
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
    assert_eq!(run_cli(&root, &["profile.create", "work", "--json"]).0, 0);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let body = r#"<!doctype html><html><head><title>Actions</title><style>#covered{position:relative}#overlay{position:absolute;left:0;top:0;width:100%;height:100%;background:#ccc}</style></head><body>
<button id="target" onclick="document.getElementById('out').textContent='CLICKED'">Target</button>
<button id="dbl" ondblclick="document.getElementById('out').textContent='DBL:2'">Double</button>
<input id="field" oninput="document.getElementById('echo').textContent='ECHO:'+this.value" />
<p id="out">IDLE</p><p id="echo">EMPTY</p><p id="keys">NO_KEYS</p>
<div id="wrap"><button id="covered">Covered</button><div id="overlay"></div></div>
<script>window.addEventListener('keydown', e => { document.getElementById('keys').textContent = (e.ctrlKey ? 'CTRL:' : '') + e.key; });</script>
</body></html>"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    let (code, opened) = run_cli(&root, &["page.open", &format!("http://127.0.0.1:{port}/"), "--profile", "work", "--json"]);
    assert_eq!(code, 0, "open failed: {opened}");
    let (_, inspect) = run_cli(&root, &["page.inspect", "--profile", "work", "--json"]);
    let refs = inspect["refs"].as_object().unwrap();
    let find_ref = |name: &str| -> String {
        refs.iter()
            .find(|(_, value)| value["name"] == name)
            .map(|(key, _)| key.clone())
            .unwrap_or_else(|| panic!("missing ref {name} in {inspect}"))
    };
    let find_selector = |selector: &str| -> String {
        refs.iter()
            .find(|(_, value)| value["selector"] == selector)
            .map(|(key, _)| key.clone())
            .unwrap_or_else(|| panic!("missing selector {selector} in {inspect}"))
    };
    let target = find_ref("Target");
    let dbl = find_ref("Double");
    let field = find_selector("#field");
    let covered = find_ref("Covered");

    let eval = |expr: &str| {
        let (code, value) = run_cli(&root, &["page.eval", expr, "--profile", "work", "--json"]);
        assert_eq!(code, 0, "eval {expr} failed: {value}");
        value
    };

    eval("document.getElementById('target').style.display='none'; true");
    let (code, hidden) = run_cli(&root, &["page.click", &target, "--profile", "work", "--json"]);
    assert_ne!(code, 0);
    assert_eq!(hidden["error"]["code"], "element_hidden", "{hidden}");
    assert!(hidden["error"]["message"].as_str().unwrap().contains("hidden"));

    eval("document.getElementById('target').style.display=''; document.getElementById('target').disabled=true; true");
    let (code, disabled) = run_cli(&root, &["page.click", &target, "--profile", "work", "--json"]);
    assert_ne!(code, 0);
    assert_eq!(disabled["error"]["code"], "element_disabled", "{disabled}");
    eval("document.getElementById('target').disabled=false; true");

    let (code, cover_err) = run_cli(&root, &["page.click", &covered, "--profile", "work", "--json"]);
    assert_ne!(code, 0);
    assert_eq!(cover_err["error"]["code"], "element_covered", "{cover_err}");
    assert!(cover_err["error"]["message"].as_str().unwrap().contains("overlay"), "{cover_err}");
    eval("document.getElementById('overlay').style.display='none'; true");

    eval("document.getElementById('target').style.position='fixed'; document.getElementById('target').style.top='200vh'; true");
    let (code, offscreen) = run_cli(&root, &["page.click", &target, "--profile", "work", "--json"]);
    assert_ne!(code, 0);
    assert_eq!(offscreen["error"]["code"], "element_offscreen", "{offscreen}");
    eval("document.getElementById('target').style.position=''; document.getElementById('target').style.top=''; true");

    let (code, dbl_res) = run_cli(&root, &["page.dblclick", &dbl, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "dblclick failed: {dbl_res}");
    let (_, text) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    assert!(text["text"].as_str().unwrap().contains("DBL:2"), "text: {text}");

    let (code, typed) = run_cli(&root, &["page.type", &field, "typed", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "type failed: {typed}");
    let (_, text2) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    assert!(text2["text"].as_str().unwrap().contains("ECHO:typed"), "text: {text2}");

    let (code, focused) = run_cli(&root, &["page.focus", &field, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "focus failed: {focused}");
    assert_eq!(focused["focused"], true);
    assert_eq!(focused["active"], "field");

    let (code, combo) = run_cli(&root, &["page.keyboard", "Control+A", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "keyboard failed: {combo}");
    let (_, text3) = run_cli(&root, &["page.text", "--profile", "work", "--json"]);
    let body3 = text3["text"].as_str().unwrap();
    assert!(body3.contains("CTRL:A") || body3.contains("CTRL:a"), "text: {text3}");

    let _ = run_cli(&root, &["browser.stop", "--profile", "work", "--json"]);
    let _ = run_cli(&root, &["daemon.close", "--json"]);
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    let _ = fs::remove_dir_all(&root);
}

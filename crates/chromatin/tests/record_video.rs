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
fn record_produces_playable_animated_gif() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("record");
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
            thread::spawn(move || {
                let mut stream = stream;
                let mut buffer = [0u8; 4096];
                let read = stream.read(&mut buffer).unwrap_or(0);
                if read == 0 {
                    return;
                }
                let body = r#"<!doctype html><html><head><title>Record Fixture</title></head><body>
<div id="box" style="width:200px;height:120px;background:#ff0000"></div>
<script>
let on = false;
setInterval(() => { on = !on; document.getElementById('box').style.background = on ? '#00ff00' : '#ff0000'; }, 80);
</script>
</body></html>"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            });
        }
    });
    assert_eq!(run_cli(&root, &["page.open", &format!("http://127.0.0.1:{port}/"), "--profile", "work", "--json"]).0, 0);
    let gif_path = root.join("recording.gif");
    let (code, recorded) = run_cli(&root, &["page.record", gif_path.to_str().unwrap(), "700", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "record failed: {recorded}");
    assert_eq!(recorded["format"], "gif");
    assert_eq!(recorded["playable"], true);
    assert!(recorded["frames"].as_u64().unwrap() >= 1, "{recorded}");
    assert!(recorded["width"].as_u64().unwrap() > 0 && recorded["height"].as_u64().unwrap() > 0);
    let bytes = fs::read(&gif_path).unwrap();
    assert!(bytes.starts_with(b"GIF89a"), "missing GIF89a header");
    assert!(bytes.windows(b"NETSCAPE2.0".len()).any(|window| window == b"NETSCAPE2.0"), "missing loop extension");
    assert_eq!(*bytes.last().unwrap(), 0x3B, "missing GIF trailer");
    assert!(bytes.len() > 500, "GIF suspiciously small: {}", bytes.len());
    // Count image descriptors by scanning for GCE+separator structure our encoder emits.
    let mut frames = 0;
    for index in 0..bytes.len().saturating_sub(2) {
        if bytes[index] == 0x21 && bytes[index + 1] == 0xF9 && bytes[index + 2] == 0x04 {
            frames += 1;
        }
    }
    assert!(frames >= 1, "no encoded frames found");
    assert_eq!(frames as u64, recorded["frames"].as_u64().unwrap());

    let _ = run_cli(&root, &["browser.stop", "--profile", "work", "--json"]);
    let _ = run_cli(&root, &["daemon.close", "--json"]);
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    let _ = fs::remove_dir_all(&root);
}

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

fn spawn_daemon(root: &Path) -> Child {
    Command::new(exe())
        .arg("__daemon")
        .env("CHROMATIN_HOME", root)
        .env("CHROMATIN_IDLE_TIMEOUT_MS", "20000")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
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

fn page_text(root: &Path) -> String {
    let (code, text) = run_cli(root, &["page.text", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "page.text failed: {text}");
    text["text"].as_str().unwrap_or("").to_string()
}

#[test]
fn hover_select_check_drag_mouse_upload() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("extra");
    unsafe {
        std::env::set_var("CHROMATIN_HOME", &root);
    }
    let mut daemon = spawn_daemon(&root);
    let _client = wait_for_daemon(15_000).unwrap();
    assert_eq!(run_cli(&root, &["profile.create", "work", "--json"]).0, 0);

    let upload_file = root.join("upload.txt");
    fs::write(&upload_file, "hello upload").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let body = r#"<!doctype html><html><head><title>Extra</title></head><body>
<div id="hover" role="hover-target" onmouseover="document.getElementById('hover-out').textContent='HOVERED'" style="width:140px;height:40px;background:#eee">Hover Target</div>
<p id="hover-out">NO_HOVER</p>
<label for="sel">Choice</label>
<select id="sel" onchange="document.getElementById('sel-out').textContent='SELECTED:'+this.value"><option value="a">Alpha</option><option value="b">Beta</option></select>
<p id="sel-out">NO_SELECT</p>
<label for="chk">Agree</label>
<input id="chk" type="checkbox" onchange="document.getElementById('chk-out').textContent='CHECKED:'+this.checked" />
<p id="chk-out">NO_CHECK</p>
<div id="drag" role="drag-source" onmousedown="document.getElementById('drag-out').textContent='DRAG_STARTED'" style="width:80px;height:60px;background:#ccc">Drag Source</div>
<div id="drop" role="drop-zone" onmouseup="document.getElementById('drag-out').textContent='DROPPED'" style="width:120px;height:60px;background:#ddd;margin-top:10px">Drop Zone</div>
<p id="drag-out">NO_DRAG</p>
<label for="file">File</label><input id="file" type="file" onchange="document.getElementById('file-out').textContent='FILE:'+this.files[0].name" />
<p id="file-out">NO_FILE</p>
<div id="coord" onclick="document.getElementById('coord-out').textContent='COORD_CLICKED'" style="position:fixed;left:0;top:0;width:70px;height:70px;background:#aaf;z-index:10"></div>
<p id="coord-out">NO_COORD</p>
</body></html>"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    let home = format!("http://127.0.0.1:{port}/");
    let (code, opened) = run_cli(&root, &["page.open", &home, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "open failed: {opened}");
    let (code, inspect) = run_cli(&root, &["page.inspect", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "inspect failed: {inspect}");
    let refs = inspect["refs"].as_object().unwrap();
    let ref_by_name = |name: &str| -> String {
        refs.iter()
            .find(|(_, v)| v["name"] == name)
            .map(|(k, _)| k.clone())
            .unwrap_or_else(|| panic!("missing ref {name} in {inspect}"))
    };
    let hover_ref = ref_by_name("Hover Target");
    let select_ref = ref_by_name("Choice");
    let check_ref = ref_by_name("Agree");
    let drag_ref = ref_by_name("Drag Source");
    let drop_ref = ref_by_name("Drop Zone");
    let file_ref = ref_by_name("File");

    let (code, _) = run_cli(&root, &["page.hover", &hover_ref, "--profile", "work", "--json"]);
    assert_eq!(code, 0);
    assert!(page_text(&root).contains("HOVERED"), "hover did not fire");

    let (code, selected) = run_cli(&root, &["page.select", &select_ref, "b", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "select failed: {selected}");
    assert_eq!(selected["selected"], "b");
    assert!(page_text(&root).contains("SELECTED:b"));

    let (code, checked) = run_cli(&root, &["page.check", &check_ref, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "check failed: {checked}");
    assert_eq!(checked["checked"], true);
    assert!(page_text(&root).contains("CHECKED:true"));
    let (code, unchecked) = run_cli(&root, &["page.uncheck", &check_ref, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "uncheck failed: {unchecked}");
    assert_eq!(unchecked["checked"], false);
    assert!(page_text(&root).contains("CHECKED:false"));

    let (code, dragged) = run_cli(&root, &["page.drag", &drag_ref, &drop_ref, "--profile", "work", "--json"]);
    assert_eq!(code, 0, "drag failed: {dragged}");
    assert!(page_text(&root).contains("DROPPED"), "drag did not complete: {}", page_text(&root));

    let (code, mouse) = run_cli(&root, &["page.mouse", "20", "20", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "mouse failed: {mouse}");
    assert!(page_text(&root).contains("COORD_CLICKED"), "coordinate click did not fire");

    let (code, uploaded) = run_cli(
        &root,
        &["page.upload", &file_ref, upload_file.to_str().unwrap(), "--profile", "work", "--json"],
    );
    assert_eq!(code, 0, "upload failed: {uploaded}");
    assert!(page_text(&root).contains("FILE:upload.txt"), "upload did not fire: {}", page_text(&root));

    let _ = run_cli(&root, &["browser.stop", "--profile", "work", "--json"]);
    let _ = run_cli(&root, &["daemon.close", "--json"]);
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    fs::remove_dir_all(&root).unwrap();
}

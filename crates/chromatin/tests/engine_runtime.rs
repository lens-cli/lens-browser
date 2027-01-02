use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use chromatin_core::daemon::{daemon_registry_path, wait_for_daemon};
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

fn lite_binary() -> PathBuf {
    let path = Path::new(exe()).with_file_name(if cfg!(windows) { "chromatin-lite.exe" } else { "chromatin-lite" });
    assert!(
        path.is_file(),
        "chromatin-lite binary missing at {}; cargo test --workspace builds it",
        path.display()
    );
    path
}

fn spawn_daemon(root: &Path) -> Child {
    Command::new(exe())
        .arg("__daemon")
        .env("CHROMATIN_HOME", root)
        .env("CHROMATIN_IDLE_TIMEOUT_MS", "60000")
        .env("CHROMATIN_LITE_BIN", lite_binary())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn cli(root: &Path, args: &[&str]) -> (i32, Value) {
    let output = Command::new(exe())
        .args(args)
        .env("CHROMATIN_HOME", root)
        .env("CHROMATIN_LITE_BIN", lite_binary())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    (output.status.code().unwrap_or(-1), parsed)
}

#[test]
fn daemon_starts_lite_binary_handshakes_manifest_and_stops_cleanly() {
    let root = temp_root("engine-runtime");
    unsafe {
        std::env::set_var("CHROMATIN_HOME", &root);
        std::env::set_var("CHROMATIN_LITE_BIN", lite_binary());
    }
    let mut daemon = spawn_daemon(&root);
    let _ready = wait_for_daemon(15_000).expect("daemon did not become ready");

    let (code, started) = cli(&root, &["engine.start", "--json"]);
    assert_eq!(code, 0, "engine.start failed: {started}");
    assert_eq!(started["engine"], "lite");
    assert_eq!(started["alreadyRunning"], false);
    assert!(started["endpoint"].as_str().unwrap().starts_with("ws://127.0.0.1:"));
    let pid = started["pid"].as_u64().unwrap() as u32;
    assert!(process_alive(pid), "lite process should be running");

    let (code, list) = cli(&root, &["engine.list", "--json"]);
    assert_eq!(code, 0);
    let entry = list["engines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "lite")
        .expect("lite engine registered");
    assert!(entry["operations"].as_array().unwrap().iter().any(|op| op == "dom.extract.text"));
    assert_eq!(entry["protocol"]["upstreamRevision"], "devtools-protocol-1.3");

    let (code, again) = cli(&root, &["engine.start", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(again["alreadyRunning"], true);
    assert_eq!(again["pid"].as_u64().unwrap() as u32, pid);

    let (code, stopped) = cli(&root, &["engine.stop", "--json"]);
    assert_eq!(code, 0, "engine.stop failed: {stopped}");
    assert_eq!(stopped["stopped"], true);
    assert_eq!(stopped["forced"], false);
    assert!(!process_alive(pid), "lite process should have exited");

    let (code, list) = cli(&root, &["engine.list", "--json"]);
    assert_eq!(code, 0);
    assert!(list["engines"].as_array().unwrap().is_empty());

    let (code, second_stop) = cli(&root, &["engine.stop", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(second_stop["alreadyStopped"], true);

    let _ = chromatin_core::daemon::connect_daemon(1000).and_then(|mut client| client.request("shutdown", json!({})));
    for _ in 0..80 {
        if matches!(daemon.try_wait(), Ok(Some(_))) {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    if matches!(daemon.try_wait(), Ok(None)) {
        let _ = daemon.kill();
    }
    let _ = daemon.wait();
    let _ = daemon_registry_path();
    let _ = fs::remove_dir_all(&root);
}

fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }
    #[cfg(windows)]
    {
        Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}")])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).contains(&pid.to_string()))
            .unwrap_or(false)
    }
}

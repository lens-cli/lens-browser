use std::fs;
#[cfg(unix)]
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use chromatin_core::daemon::{daemon_endpoint_path, daemon_token_path};
use chromatin_core::daemon::{daemon_registry_path, wait_for_daemon};
#[cfg(unix)]
use chromatin_core::fs_utils::verify_private_permissions;
use chromatin_core::ProfileLock;
use chromatin_core::ProfileStore;
use chromatin_core::SessionStore;
use serde_json::{json, Value};

fn temp_root(label: &str) -> PathBuf {
    let base = if cfg!(unix) { PathBuf::from("/tmp") } else { std::env::temp_dir() };
    let root = base.join(format!(
        "lbr-{label}-{:016x}",
        rand::random::<u64>()
    ));
    fs::create_dir_all(&root).unwrap();
    root
}

fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_chromatin")
}

fn spawn_daemon(root: &Path, idle_ms: u64) -> Child {
    Command::new(exe())
        .arg("__daemon")
        .env("CHROMATIN_HOME", root)
        .env("CHROMATIN_IDLE_TIMEOUT_MS", idle_ms.to_string())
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

fn wait_until<F: FnMut() -> bool>(timeout_ms: u64, mut predicate: F) -> bool {
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(timeout_ms) {
        if predicate() {
            return true;
        }
        thread::sleep(Duration::from_millis(40));
    }
    false
}

fn pid_alive(pid: u32) -> bool {
    if cfg!(windows) {
        Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}")])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).contains(&pid.to_string()))
            .unwrap_or(false)
    } else {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }
}

#[test]
fn daemon_end_to_end_endpoint_sessions_idle_crash_cli() {
    let root = temp_root("e2e");
    unsafe {
        std::env::set_var("CHROMATIN_HOME", &root);
    }
    let mut daemon = spawn_daemon(&root, 300);
    let mut client = wait_for_daemon(15_000).unwrap();
    let info = client.request("status", json!({})).unwrap();
    let daemon_id = info["daemonId"].as_str().unwrap().to_string();
    let daemon_pid = info["pid"].as_u64().unwrap() as u32;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert!(verify_private_permissions(&root.join("run")).unwrap());
        assert_eq!(
            fs::metadata(daemon_token_path()).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(daemon_endpoint_path()).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    // Wrong token is rejected.
    #[cfg(unix)]
    {
        use std::os::unix::net::UnixStream;
        let mut stream = UnixStream::connect(daemon_endpoint_path()).unwrap();
        stream
            .write_all(b"{\"id\":0,\"type\":\"hello\",\"token\":\"wrong-token\"}\n")
            .unwrap();
        let mut buffer = [0u8; 2048];
        let read = stream.read(&mut buffer).unwrap();
        let response: Value =
            serde_json::from_str(String::from_utf8_lossy(&buffer[..read]).trim()).unwrap();
        assert_eq!(response["ok"], false);
        assert_eq!(response["error"]["code"], "unauthenticated");
    }

    // Simultaneous start: second daemon exits non-zero and registry stays the same.
    let second = spawn_daemon(&root, 300);
    let second_output = second.wait_with_output().unwrap();
    assert!(!second_output.status.success());
    let registry: Value =
        serde_json::from_str(&fs::read_to_string(daemon_registry_path()).unwrap()).unwrap();
    assert_eq!(registry["daemonId"], daemon_id);

    // Session concurrency and locking.
    let profiles = ProfileStore::with_roots(root.join("profiles"), root.join("vault"));
    profiles.create("work").unwrap();
    profiles.create("play").unwrap();
    let sessions = SessionStore::with_store(root.join("sessions"), profiles.clone());
    let a = sessions.create(Some("work"), false, "headless").unwrap();
    let b = sessions.create(Some("work"), false, "headless").unwrap();
    let c = sessions.create(Some("play"), false, "headless").unwrap();
    let e = sessions.create(None, true, "headless").unwrap();

    let started_a = client
        .request("session.start", json!({ "sessionId": a.id }))
        .unwrap();
    assert_eq!(started_a["running"], true);
    let child_pid = started_a["childPid"].as_u64().unwrap() as u32;
    assert!(started_a["supervisorPid"].as_u64().unwrap() > 0);
    let err = client
        .request("session.start", json!({ "sessionId": b.id }))
        .unwrap_err();
    assert_eq!(err.code, "profile_locked");
    client
        .request("session.start", json!({ "sessionId": c.id }))
        .unwrap();
    client
        .request("session.start", json!({ "sessionId": e.id }))
        .unwrap();
    let status = client
        .request("session.status", json!({ "sessionId": a.id }))
        .unwrap();
    assert_eq!(status["running"], true);

    // Idle timeout saves state, stops supervisor, releases profile lock; restart restores state.
    client
        .request(
            "session.setState",
            json!({ "sessionId": a.id, "state": { "cookies": [{ "name": "sid", "value": "abc" }] } }),
        )
        .unwrap();
    let stopped = wait_until(5000, || {
        let status = client
            .request("session.status", json!({ "sessionId": a.id }))
            .unwrap();
        status["running"] == false
    });
    assert!(stopped, "session did not idle-stop");
    let lock = ProfileLock::acquire(&profiles.dir_for("work").unwrap(), json!({"test": true})).unwrap();
    drop(lock);
    let saved = sessions.load_state(&a.id).unwrap();
    assert_eq!(saved.unwrap()["cookies"][0]["value"], "abc");
    let restarted = client
        .request("session.start", json!({ "sessionId": a.id }))
        .unwrap();
    assert_eq!(restarted["restoredState"]["cookies"][0]["value"], "abc");
    let active_child = restarted["childPid"].as_u64().unwrap() as u32;
    let _ = child_pid;

    // Crash supervision: kill daemon, supervisor kills child and releases lock.
    let _ = daemon.kill();
    let _ = daemon.wait();
    let released = wait_until(6000, || {
        match ProfileLock::acquire(&profiles.dir_for("work").unwrap(), json!({"probe": true})) {
            Ok(lock) => {
                drop(lock);
                true
            }
            Err(_) => false,
        }
    });
    assert!(released, "profile lock was not released after daemon death");
    let child_gone = wait_until(3000, || !pid_alive(active_child));
    assert!(child_gone, "supervisor child survived daemon death");

    // Stale endpoint files are cleaned and a new daemon starts.
    let mut daemon2 = spawn_daemon(&root, 15000);
    let mut client2 = wait_for_daemon(15_000).unwrap();
    let info2 = client2.request("status", json!({})).unwrap();
    assert_ne!(info2["pid"].as_u64().unwrap() as u32, daemon_pid);
    assert_ne!(info2["daemonId"], daemon_id.as_str());

    // CLI connect/close.
    let (code, connected) = run_cli(&root, &["daemon.connect", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(connected["connected"], true);
    assert_eq!(connected["daemon"]["daemonId"], info2["daemonId"]);
    let (code, closed) = run_cli(&root, &["daemon.close", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(closed["stopping"], true);
    assert!(wait_until(5000, || {
        let _ = daemon2.try_wait().unwrap();
        !pid_alive(info2["pid"].as_u64().unwrap() as u32)
    }));
    fs::remove_dir_all(&root).unwrap();
}

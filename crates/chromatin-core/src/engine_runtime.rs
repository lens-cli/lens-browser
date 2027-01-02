use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::cdp::CdpClient;
use crate::error::{EXIT_FAILURE, EXIT_TIMEOUT, LensError};
use crate::fs_utils::now_rfc3339;
use crate::manifest::{NormalizedManifest, normalize_manifest};

pub struct StartedEngine {
    pub name: String,
    pub endpoint: String,
    pub manifest: Value,
    pub normalized: NormalizedManifest,
    pub child: Child,
    pub pid: u32,
    pub started_at: String,
    _stdin: Option<ChildStdin>,
}

pub fn find_lite_binary() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("CHROMATIN_LITE_BIN") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let sibling = exe.with_file_name(if cfg!(windows) { "chromatin-lite.exe" } else { "chromatin-lite" });
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    None
}

pub fn start_lite_engine(allow_private_network: bool) -> Result<StartedEngine, LensError> {
    let binary = find_lite_binary().ok_or_else(|| {
        LensError::new(
            "lite_binary_not_found",
            "Could not locate the chromatin-lite binary. Build it or set CHROMATIN_LITE_BIN.",
            EXIT_FAILURE,
        )
    })?;
    let mut command = Command::new(&binary);
    command.arg("serve").arg("--port").arg("0").arg("--exit-on-stdin-eof");
    if allow_private_network {
        command.arg("--allow-private-network");
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(if std::env::var_os("CHROMATIN_LITE_WORKER_STDERR").is_some() {
            Stdio::inherit()
        } else {
            Stdio::null()
        });
    let mut child = command.spawn().map_err(|err| {
        LensError::new(
            "lite_start_failed",
            format!("Failed to start chromatin-lite at {}: {err}", binary.display()),
            EXIT_FAILURE,
        )
    })?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| LensError::new("lite_start_failed", "chromatin-lite did not expose stdout.", EXIT_FAILURE))?;
    let stdin = child.stdin.take();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let result = reader.read_line(&mut line).map(|_| line);
        let _ = tx.send(result);
    });
    let line = match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(line)) => line,
        Ok(Err(err)) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(LensError::new(
                "lite_start_failed",
                format!("Failed to read chromatin-lite handshake: {err}"),
                EXIT_FAILURE,
            ));
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(LensError::new(
                "lite_start_timeout",
                "chromatin-lite did not report readiness in time.",
                EXIT_TIMEOUT,
            ));
        }
    };
    let ready: Value = serde_json::from_str(line.trim()).map_err(|err| {
        let _ = child.kill();
        LensError::new("lite_start_failed", format!("Invalid chromatin-lite readiness handshake: {err}"), EXIT_FAILURE)
    })?;
    let endpoint = ready
        .get("endpoint")
        .and_then(Value::as_str)
        .ok_or_else(|| LensError::new("lite_start_failed", "chromatin-lite readiness missing endpoint.", EXIT_FAILURE))?
        .to_string();
    let pid = child.id();
    let mut cdp = match CdpClient::connect(&endpoint) {
        Ok(client) => client,
        Err(err) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
    };
    let manifest = match cdp.send("Lens.getManifest", json!({}), None) {
        Ok(value) => value,
        Err(err) => {
            let _ = cdp.send("Browser.close", json!({}), None);
            let _ = child.kill();
            let _ = child.wait();
            return Err(LensError::new(
                "manifest_handshake_failed",
                format!("chromatin-lite manifest handshake failed: {}", err.message),
                EXIT_FAILURE,
            ));
        }
    };
    cdp.close();
    let normalized = match normalize_manifest(&manifest) {
        Ok(normalized) => normalized,
        Err(err) => {
            if let Ok(mut cleanup) = CdpClient::connect(&endpoint) {
                let _ = cleanup.send("Browser.close", json!({}), None);
            }
            let started = Instant::now();
            while started.elapsed() < Duration::from_millis(1000) {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
    };
    let name = normalized.manifest.engine.clone();
    if name != "lite" {
        let _ = CdpClient::connect(&endpoint).map(|mut client| {
            let _ = client.send("Browser.close", json!({}), None);
        });
        let _ = child.kill();
        let _ = child.wait();
        return Err(LensError::new(
            "manifest_handshake_failed",
            format!("Expected lite engine manifest, received \"{name}\"."),
            EXIT_FAILURE,
        ));
    }
    Ok(StartedEngine {
        name,
        endpoint,
        manifest,
        normalized,
        child,
        pid,
        started_at: now_rfc3339(),
        _stdin: stdin,
    })
}

impl StartedEngine {
    pub fn summary(&self) -> Value {
        json!({
            "name": self.name,
            "engine": self.name,
            "endpoint": self.endpoint,
            "pid": self.pid,
            "startedAt": self.started_at,
            "manifest": self.manifest,
        })
    }

    pub fn stop(mut self) -> Result<Value, LensError> {
        if let Ok(mut cdp) = CdpClient::connect(&self.endpoint) {
            let _ = cdp.send("Browser.close", json!({}), None);
        }
        let started = Instant::now();
        let mut exited = false;
        while started.elapsed() < Duration::from_millis(3000) {
            match self.child.try_wait() {
                Ok(Some(_)) => {
                    exited = true;
                    break;
                }
                _ => thread::sleep(Duration::from_millis(25)),
            }
        }
        if !exited {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        Ok(json!({
            "name": self.name,
            "stopped": true,
            "forced": !exited,
            "pid": self.pid,
        }))
    }
}

impl Drop for StartedEngine {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

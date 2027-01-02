use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(windows)]
use crate::win_pipe::{connect_pipe, PipeListener};

use serde_json::{Value, json};

use crate::error::{EXIT_FAILURE, LensError};
use crate::fs_utils::{
    ensure_private_dir, now_rfc3339, read_json_if_exists, remove_path, write_json_atomic,
};
use crate::profile_store::ProfileStore;
use crate::runtime_paths::runtime_dir;
use crate::session_store::SessionStore;

const REGISTRY_SCHEMA_VERSION: u32 = 1;

pub trait ReadWrite: Read + Write + Send {}
impl<T: Read + Write + Send> ReadWrite for T {}

pub fn daemon_token_path() -> PathBuf {
    runtime_dir().join("daemon.token")
}

pub fn daemon_registry_path() -> PathBuf {
    runtime_dir().join("daemon.json")
}

pub fn daemon_endpoint_path() -> PathBuf {
    #[cfg(windows)]
    {
        let user = std::env::var("USERNAME")
            .or_else(|_| std::env::var("USER"))
            .unwrap_or_else(|_| "user".to_string());
        let safe: String = user
            .chars()
            .map(|ch| if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') { ch } else { '_' })
            .collect();
        let scope = {
            use sha2::{Digest, Sha256};
            let digest = Sha256::digest(runtime_dir().to_string_lossy().as_bytes());
            digest.iter().take(6).map(|byte| format!("{byte:02x}")).collect::<String>()
        };
        return PathBuf::from(format!("\\\\.\\pipe\\lens-daemon-{safe}-{scope}"));
    }
    #[cfg(not(windows))]
    {
        runtime_dir().join("daemon.sock")
    }
}

fn epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn random_token() -> String {
    let bytes: [u8; 32] = rand::random();
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    if cfg!(unix) {
        let output = Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output();
        match output {
            Ok(value) => {
                let status = String::from_utf8_lossy(&value.stdout).trim().to_string();
                !status.is_empty() && !status.starts_with('Z')
            }
            Err(_) => false,
        }
    } else {
        let output = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}")])
            .output();
        matches!(output, Ok(value) if String::from_utf8_lossy(&value.stdout).contains(&pid.to_string()))
    }
}

fn own_uid() -> Option<u32> {
    if cfg!(unix) {
        let output = Command::new("id").arg("-u").output().ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8_lossy(&output.stdout).trim().parse().ok()
    } else {
        None
    }
}

fn claimed_peer_uid(pid: u32) -> Option<u32> {
    if !cfg!(unix) || pid == 0 {
        return None;
    }
    let output = Command::new("ps")
        .args(["-o", "uid=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout).trim().lines().next()?.trim().parse().ok()
}

fn bind_listener() -> Result<Box<dyn ReadWriteListener>, LensError> {
    let dir = runtime_dir();
    ensure_private_dir(&dir)?;
    let endpoint = daemon_endpoint_path();
    #[cfg(unix)]
    {
        for attempt in 0..2 {
            match UnixListener::bind(&endpoint) {
                Ok(listener) => {
                    fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600))?;
                    listener.set_nonblocking(true)?;
                    return Ok(Box::new(UnixWrapper(listener)));
                }
                Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => {
                    if probe_endpoint() {
                        return Err(LensError::new(
                            "daemon_running",
                            "A Chromatin daemon is already running on this endpoint.",
                            EXIT_FAILURE,
                        ));
                    }
                    let registry = read_json_if_exists::<Value>(&daemon_registry_path())?;
                    if let Some(pid) = registry
                        .as_ref()
                        .and_then(|value| value.get("pid"))
                        .and_then(Value::as_u64)
                    {
                        if process_alive(pid as u32) {
                            return Err(LensError::new(
                                "daemon_running",
                                format!("Daemon pid {pid} still holds the endpoint lease."),
                                EXIT_FAILURE,
                            ));
                        }
                    }
                    if attempt > 0 {
                        return Err(LensError::new(
                            "daemon_running",
                            "Could not claim the daemon endpoint after stale cleanup.",
                            EXIT_FAILURE,
                        ));
                    }
                    let _ = remove_path(&endpoint);
                    let _ = remove_path(&daemon_registry_path());
                    let _ = remove_path(&daemon_token_path());
                }
                Err(err) => return Err(err.into()),
            }
        }
        unreachable!()
    }
    #[cfg(windows)]
    {
        let endpoint_name = endpoint.to_string_lossy().to_string();
        for attempt in 0..2 {
            match PipeListener::bind(&endpoint_name) {
                Ok(listener) => return Ok(Box::new(WindowsPipeListener(listener))),
                Err(code) => {
                    if probe_endpoint() {
                        return Err(LensError::new(
                            "daemon_running",
                            "A Chromatin daemon is already running on this endpoint.",
                            EXIT_FAILURE,
                        ));
                    }
                    if attempt > 0 {
                        return Err(LensError::new(
                            "daemon_running",
                            format!("Could not claim the named pipe endpoint (error {code})."),
                            EXIT_FAILURE,
                        ));
                    }
                    let _ = remove_path(&daemon_registry_path());
                    let _ = remove_path(&daemon_token_path());
                }
            }
        }
        unreachable!()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = endpoint;
        Err(LensError::failure(
            "unsupported_platform",
            "Daemon endpoint is not supported on this platform.",
        ))
    }
}

trait ReadWriteListener: Send + Sync {
    fn accept_connection(&self) -> std::io::Result<Option<Box<dyn ReadWrite>>>;
}

#[cfg(unix)]
struct UnixWrapper(UnixListener);
#[cfg(unix)]
impl ReadWriteListener for UnixWrapper {
    fn accept_connection(&self) -> std::io::Result<Option<Box<dyn ReadWrite>>> {
        match self.0.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false)?;
                Ok(Some(Box::new(stream)))
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            Err(err) => Err(err),
        }
    }
}

#[cfg(windows)]
struct WindowsPipeListener(PipeListener);
#[cfg(windows)]
impl ReadWriteListener for WindowsPipeListener {
    fn accept_connection(&self) -> std::io::Result<Option<Box<dyn ReadWrite>>> {
        let stream = self.0.accept()?;
        Ok(Some(Box::new(stream)))
    }
}

pub fn probe_endpoint() -> bool {
    if let Ok(stream) = connect_stream(500) {
        drop(stream);
        true
    } else {
        false
    }
}

fn connect_stream(timeout_ms: u64) -> std::io::Result<Box<dyn ReadWrite>> {
    let timeout = Duration::from_millis(timeout_ms);
    #[cfg(unix)]
    {
        let path = daemon_endpoint_path();
        let start = Instant::now();
        loop {
            match UnixStream::connect(&path) {
                Ok(stream) => return Ok(Box::new(stream)),
                Err(err) if start.elapsed() < timeout => {
                    let _ = err;
                    thread::sleep(Duration::from_millis(25));
                    continue;
                }
                Err(err) => return Err(err),
            }
        }
    }
    #[cfg(windows)]
    {
        let _ = timeout;
        let name = daemon_endpoint_path().to_string_lossy().to_string();
        let stream = connect_pipe(&name, timeout_ms)?;
        return Ok(Box::new(stream));
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = timeout_ms;
        Err(std::io::Error::other("unsupported"))
    }
}

struct ActiveSession {
    mode: String,
    engine: String,
    supervisor: Option<Child>,
    state: Option<Value>,
    started_at: String,
    last_activity: u64,
    supervisor_pid: Option<u32>,
    child_pid: Option<u32>,
    cdp_endpoint: Option<String>,
    page_target_id: Option<String>,
    refs: Value,
    handoff: Option<Value>,
    network_rules: Vec<Value>,
    dialog_policy: Option<Value>,
    dialogs: Vec<Value>,
    recording_flow: Option<String>,
    recorded_steps: Vec<Value>,
}

struct DaemonState {
    profiles: ProfileStore,
    sessions: SessionStore,
    active: HashMap<String, ActiveSession>,
    shutting_down: bool,
    idle_timeout_ms: u64,
    token: String,
    daemon_id: String,
    started_at: String,
    engines: crate::engine_registry::EngineRegistry,
    lite_engine: Option<crate::engine_runtime::StartedEngine>,
    last_handoff: Option<Value>,
}

fn read_line(stream: &mut dyn ReadWrite, buffer: &mut Vec<u8>) -> std::io::Result<Option<String>> {
    loop {
        if let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = buffer.drain(..=position).collect();
            let text = String::from_utf8_lossy(&line[..line.len().saturating_sub(1)]).trim().to_string();
            if text.is_empty() {
                continue;
            }
            return Ok(Some(text));
        }
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            if buffer.is_empty() {
                return Ok(None);
            }
            let text = String::from_utf8_lossy(buffer).trim().to_string();
            buffer.clear();
            if text.is_empty() {
                return Ok(None);
            }
            return Ok(Some(text));
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

fn write_json_line(stream: &mut dyn ReadWrite, value: &Value) {
    if let Ok(mut text) = serde_json::to_string(value) {
        text.push('\n');
        let _ = stream.write_all(text.as_bytes());
        let _ = stream.flush();
    }
}

fn error_response(id: Value, err: &LensError) -> Value {
    json!({
        "id": id,
        "ok": false,
        "error": { "code": err.code, "message": err.message, "details": err.details, "exitCode": err.exit_code }
    })
}

fn state_info(state: &DaemonState) -> Value {
    json!({
        "daemonId": state.daemon_id,
        "pid": std::process::id(),
        "startedAt": state.started_at,
        "endpoint": daemon_endpoint_path().display().to_string(),
        "idleTimeoutMs": state.idle_timeout_ms,
        "activeSessions": state.active.keys().cloned().collect::<Vec<_>>(),
    })
}

fn spawn_supervisor(
    lock_dir: &std::path::Path,
    session_id: &str,
    mode: &str,
    profile: Option<&str>,
    browser: Option<(&str, &[String])>,
) -> Result<(Child, Option<u32>, Option<u32>), LensError> {
    let exe = std::env::current_exe()?;
    let mut config = json!({
        "lockDir": lock_dir.display().to_string(),
        "sessionId": session_id,
        "mode": mode,
        "profile": profile,
    });
    if let Some((command, args)) = browser {
        config["childCommand"] = json!(command);
        config["childArgs"] = json!(args);
    }
    let mut child = Command::new(exe)
        .arg("__supervisor")
        .env("CHROMATIN_SUPERVISOR_CONFIG", config.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take().ok_or_else(|| LensError::failure("supervisor_error", "No supervisor stdout."))?;
    let mut reader = std::io::BufReader::new(stdout);
    let mut line = String::new();
    let read = std::io::BufRead::read_line(&mut reader, &mut line)?;
    if read == 0 {
        let _ = child.kill();
        return Err(LensError::failure("supervisor_exit", "Supervisor exited before becoming ready."));
    }
    let message: Value = serde_json::from_str(line.trim())
        .map_err(|_| LensError::failure("supervisor_error", "Invalid supervisor handshake."))?;
    match message.get("type").and_then(Value::as_str) {
        Some("ready") => {
            let supervisor_pid = message.get("pid").and_then(Value::as_u64).map(|value| value as u32);
            let child_pid = message.get("childPid").and_then(Value::as_u64).map(|value| value as u32);
            Ok((child, supervisor_pid, child_pid))
        }
        Some("error") => {
            let _ = child.kill();
            Err(LensError::failure(
                message.get("code").and_then(Value::as_str).unwrap_or("supervisor_error"),
                message.get("message").and_then(Value::as_str).unwrap_or("Supervisor failed."),
            ))
        }
        _ => {
            let _ = child.kill();
            Err(LensError::failure("supervisor_error", "Unexpected supervisor handshake."))
        }
    }
}

fn stop_session(state: &Arc<Mutex<DaemonState>>, session_id: &str, save: bool) -> Result<Value, LensError> {
    let mut guard = state.lock().unwrap();
    let active = guard.active.remove(session_id);
    let Some(mut active) = active else {
        return Ok(json!({ "sessionId": session_id, "running": false, "alreadyStopped": true }));
    };
    if save {
        if let Some(value) = &active.state {
            let _ = guard.sessions.save_state(session_id, value);
        }
    }
    if let Ok(mut record) = guard.sessions.get(session_id) {
        record.last_used_at = Some(now_rfc3339());
        let _ = write_json_atomic(&guard.sessions.file_for(session_id)?, &record);
    }
    if active.engine == "lite" {
        if let (Some(endpoint), Some(target_id)) = (&active.cdp_endpoint, &active.page_target_id) {
            if let Ok(mut cdp) = crate::cdp::CdpClient::connect(endpoint) {
                let _ = cdp.send("Target.closeTarget", json!({ "targetId": target_id }), None);
            }
        }
    } else {
        if let Some(endpoint) = &active.cdp_endpoint {
            if let Ok(mut cdp) = crate::cdp::CdpClient::connect(endpoint) {
                let _ = cdp.send("Browser.close", json!({}), None);
            }
            if let Some(pid) = active.child_pid {
                let started = Instant::now();
                while started.elapsed() < Duration::from_millis(3000) && process_alive(pid) {
                    thread::sleep(Duration::from_millis(50));
                }
            }
            thread::sleep(Duration::from_millis(150));
        }
        if let Some(mut child) = active.supervisor.take() {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(b"stop\n");
                let _ = stdin.flush();
            }
            let _ = child.wait();
        }
    }
    if let Ok(profile) = guard.sessions.get(session_id) {
        if let Some(name) = profile.profile {
            if let Ok(dir) = guard.profiles.dir_for(&name) {
                let _ = remove_path(&dir.join("handoff.json"));
            }
        }
    }
    drop(guard);
    Ok(json!({ "sessionId": session_id, "running": false, "alreadyStopped": false }))
}

fn ensure_lite_engine_endpoint(state: &Arc<Mutex<DaemonState>>) -> Result<String, LensError> {
    let existing = {
        let guard = state.lock().unwrap();
        guard.lite_engine.as_ref().map(|engine| engine.endpoint.clone())
    };
    if let Some(endpoint) = existing {
        return Ok(endpoint);
    }
    let allow_private = std::env::var("CHROMATIN_LITE_ALLOW_PRIVATE_NETWORK")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let engine = crate::engine_runtime::start_lite_engine(allow_private)?;
    let endpoint = engine.endpoint.clone();
    let mut guard = state.lock().unwrap();
    if let Some(existing) = guard.lite_engine.as_ref() {
        let endpoint = existing.endpoint.clone();
        drop(guard);
        let _ = engine.stop();
        return Ok(endpoint);
    }
    guard.engines.register(&engine.manifest)?;
    guard.lite_engine = Some(engine);
    Ok(endpoint)
}

fn start_lite_session(
    state: &Arc<Mutex<DaemonState>>,
    session_id: &str,
    mode: &str,
) -> Result<Value, LensError> {
    let endpoint = ensure_lite_engine_endpoint(state)?;
    let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
    let created = cdp.send(
        "Target.createTarget",
        json!({ "url": "about:blank", "tenant": session_id, "timeoutMs": 5000 }),
        None,
    )?;
    let target_id = created
        .get("targetId")
        .and_then(Value::as_str)
        .ok_or_else(|| LensError::failure("engine_error", "Lite engine did not return a targetId."))?
        .to_string();
    cdp.close();
    let started_at = now_rfc3339();
    let restored = {
        let guard = state.lock().unwrap();
        guard.sessions.load_state(session_id)?
    };
    let mut record = {
        let guard = state.lock().unwrap();
        guard.sessions.get(session_id)?
    };
    record.last_started_at = Some(started_at.clone());
    record.last_used_at = Some(started_at.clone());
    {
        let guard = state.lock().unwrap();
        write_json_atomic(&guard.sessions.file_for(session_id)?, &record)?;
        let mut guard = guard;
        guard.active.insert(
            session_id.to_string(),
            ActiveSession {
                mode: mode.to_string(),
                engine: "lite".to_string(),
                supervisor: None,
                state: restored.clone(),
                started_at: started_at.clone(),
                last_activity: epoch_ms(),
                supervisor_pid: None,
                child_pid: None,
                cdp_endpoint: Some(endpoint.clone()),
                page_target_id: Some(target_id.clone()),
                refs: Value::Null,
                handoff: None,
                network_rules: Vec::new(),
                dialog_policy: None,
                dialogs: Vec::new(),
                recording_flow: None,
                recorded_steps: Vec::new(),
            },
        );
    }
    Ok(json!({
        "sessionId": session_id,
        "mode": mode,
        "engine": "lite",
        "running": true,
        "alreadyRunning": false,
        "supervisorPid": Value::Null,
        "childPid": Value::Null,
        "restoredState": restored,
        "cdpEndpoint": endpoint,
        "targetId": target_id,
    }))
}

fn handle_start(
    state: &Arc<Mutex<DaemonState>>,
    session_id: &str,
    mode_override: Option<&str>,
    launch_browser: bool,
) -> Result<Value, LensError> {
    let (record, chosen, lock_dir, chrome_dir) = {
        let guard = state.lock().unwrap();
        let mut record = guard.sessions.get(session_id)?;
        let chosen = match mode_override {
            Some(value) => {
                if value != "headless" && value != "headed" {
                    return Err(LensError::usage("invalid_mode", "Mode must be \"headless\" or \"headed\"."));
                }
                value.to_string()
            }
            None => record.mode.clone(),
        };
        if let Some(existing) = guard.active.get(session_id) {
            if let Some(handoff) = &existing.handoff {
                return Err(LensError::failure(
                    "handoff_in_progress",
                    format!(
                        "Session \"{session_id}\" is in human handoff state \"{}\"; complete or cancel it before starting.",
                        handoff.get("state").and_then(Value::as_str).unwrap_or("unknown")
                    ),
                )
                .with_details(handoff.clone()));
            }
            if existing.mode != chosen {
                return Err(LensError::failure(
                    "session_mode_conflict",
                    format!("Session \"{session_id}\" is already running in {} mode.", existing.mode),
                ));
            }
            return Ok(json!({
                "sessionId": session_id,
                "mode": existing.mode,
                "running": true,
                "alreadyRunning": true,
                "supervisorPid": existing.supervisor_pid,
                "childPid": existing.child_pid,
                "restoredState": existing.state,
                "cdpEndpoint": existing.cdp_endpoint,
            }));
        }
        let lock_dir = if record.ephemeral {
            guard.sessions.dir_for(session_id)?
        } else {
            guard.profiles.dir_for(record.profile.as_deref().unwrap_or_default())?
        };
        let chrome_dir = if launch_browser {
            if record.ephemeral {
                return Err(LensError::usage(
                    "invalid_session",
                    "Browser launch requires a profile-bound session.",
                ));
            }
            Some(guard.profiles.dir_for(record.profile.as_deref().unwrap_or_default())?.join("chrome"))
        } else {
            None
        };
        record.last_used_at = Some(now_rfc3339());
        (record, chosen, lock_dir, chrome_dir)
    };
    let profile_name = record.profile.clone();
    if record.engine.as_deref() == Some("lite") {
        return start_lite_session(state, session_id, &chosen);
    }
    if let Some(profile_name) = &profile_name {
        recover_handoff_journal(state, profile_name)?;
    }
    let browser_config = if let Some(chrome_dir) = &chrome_dir {
        let binary = crate::setup::find_chromium_binary().ok_or_else(|| {
            LensError::failure(
                "chromium_not_found",
                "No Chromium/Chrome binary found. Set CHROMIUM_PATH or CHROME_PATH.",
            )
        })?;
        ensure_private_dir(chrome_dir)?;
        let _ = fs::remove_file(chrome_dir.join("DevToolsActivePort"));
        let args = crate::browser::chromium_launch_args(chrome_dir, &chosen, &[]);
        Some((binary.to_string_lossy().to_string(), args))
    } else {
        None
    };
    let browser_ref = browser_config
        .as_ref()
        .map(|(command, args)| (command.as_str(), args.as_slice()));
    let (child, supervisor_pid, child_pid) =
        spawn_supervisor(&lock_dir, session_id, &chosen, profile_name.as_deref(), browser_ref)?;
    let cdp_endpoint = if let Some(chrome_dir) = &chrome_dir {
        match crate::browser::read_devtools_endpoint(chrome_dir, 15_000) {
            Ok(endpoint) => Some(endpoint),
            Err(err) => {
                let mut child = child;
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(b"stop\n");
                }
                let _ = child.wait();
                return Err(err);
            }
        }
    } else {
        None
    };
    let started_at = now_rfc3339();
    let restored = {
        let guard = state.lock().unwrap();
        guard.sessions.load_state(session_id)?
    };
    let mut record = record;
    record.last_started_at = Some(started_at.clone());
    record.last_used_at = Some(started_at.clone());
    {
        let guard = state.lock().unwrap();
        write_json_atomic(&guard.sessions.file_for(session_id)?, &record)?;
        let mut guard = guard;
        guard.active.insert(
            session_id.to_string(),
            ActiveSession {
                mode: chosen.clone(),
                engine: "chromium".to_string(),
                supervisor: Some(child),
                state: restored.clone(),
                started_at,
                last_activity: epoch_ms(),
                supervisor_pid,
                child_pid,
                cdp_endpoint: cdp_endpoint.clone(),
                page_target_id: None,
                refs: Value::Null,
                handoff: None,
                network_rules: Vec::new(),
                dialog_policy: None,
                dialogs: Vec::new(),
                recording_flow: None,
                recorded_steps: Vec::new(),
            },
        );
    }
    Ok(json!({
        "sessionId": session_id,
        "mode": chosen,
        "running": true,
        "alreadyRunning": false,
        "supervisorPid": supervisor_pid,
        "childPid": child_pid,
        "restoredState": restored,
        "cdpEndpoint": cdp_endpoint,
    }))
}

fn find_profile_session_id(state: &Arc<Mutex<DaemonState>>, profile: &str) -> Result<Option<String>, LensError> {
    let guard = state.lock().unwrap();
    guard.profiles.get(profile)?;
    Ok(guard
        .sessions
        .list()?
        .into_iter()
        .find(|record| !record.ephemeral && record.profile.as_deref() == Some(profile))
        .map(|record| record.id))
}

fn ensure_browser_for_profile(
    state: &Arc<Mutex<DaemonState>>,
    profile: &str,
    mode: &str,
) -> Result<(String, String), LensError> {
    let session_id = match find_profile_session_id(state, profile)? {
        Some(id) => id,
        None => {
            let guard = state.lock().unwrap();
            guard.sessions.create_with_owner(Some(profile), false, mode, None)?.id
        }
    };
    let existing = {
        let guard = state.lock().unwrap();
        guard.active.get(&session_id).and_then(|active| active.cdp_endpoint.clone())
    };
    if let Some(endpoint) = existing {
        return Ok((session_id, endpoint));
    }
    let result = handle_start(state, &session_id, Some(mode), true)?;
    let endpoint = result
        .get("cdpEndpoint")
        .and_then(Value::as_str)
        .ok_or_else(|| LensError::failure("browser_start_failed", "Browser did not report a CDP endpoint."))?
        .to_string();
    Ok((session_id, endpoint))
}

fn attach_page(cdp: &mut crate::cdp::CdpClient, target_id: &str) -> Result<String, LensError> {
    let attached = cdp.send(
        "Target.attachToTarget",
        json!({ "targetId": target_id, "flatten": true }),
        None,
    )?;
    attached
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| LensError::failure("cdp_error", "No sessionId returned when attaching to target."))
}

fn ensure_page_target(
    state: &Arc<Mutex<DaemonState>>,
    session_id: &str,
    endpoint: &str,
) -> Result<String, LensError> {
    let existing = {
        let guard = state.lock().unwrap();
        guard.active.get(session_id).and_then(|active| active.page_target_id.clone())
    };
    if let Some(target_id) = existing {
        return Ok(target_id);
    }
    let mut cdp = crate::cdp::CdpClient::connect(endpoint)?;
    let existing_page = cdp
        .send("Target.getTargets", json!({}), None)
        .ok()
        .and_then(|result| {
            result
                .get("targetInfos")
                .and_then(Value::as_array)
                .and_then(|infos| {
                    infos
                        .iter()
                        .find(|info| info.get("type").and_then(Value::as_str) == Some("page"))
                        .and_then(|info| info.get("targetId").and_then(Value::as_str))
                        .map(str::to_string)
                })
        });
    let target_id = match existing_page {
        Some(target) => target,
        None => {
            let (target, _session) = cdp.new_page("about:blank")?;
            target
        }
    };
    cdp.close();
    {
        let mut guard = state.lock().unwrap();
        if let Some(active) = guard.active.get_mut(session_id) {
            active.page_target_id = Some(target_id.clone());
        }
    }
    Ok(target_id)
}

fn active_page_for_profile(
    state: &Arc<Mutex<DaemonState>>,
    profile: &str,
) -> Result<(String, String, String), LensError> {
    let session_id = find_profile_session_id(state, profile)?
        .ok_or_else(|| LensError::failure("browser_not_running", "No browser session for this profile."))?;
    let (endpoint, target_id) = {
        let guard = state.lock().unwrap();
        let active = guard
            .active
            .get(&session_id)
            .ok_or_else(|| LensError::failure("browser_not_running", "Browser is not running for this profile."))?;
        let endpoint = active
            .cdp_endpoint
            .clone()
            .ok_or_else(|| LensError::failure("browser_not_running", "Browser is not running for this profile."))?;
        (endpoint, active.page_target_id.clone())
    };
    let target_id = match target_id {
        Some(target) => target,
        None => ensure_page_target(state, &session_id, &endpoint)?,
    };
    Ok((session_id, endpoint, target_id))
}

fn active_page_for_session(
    state: &Arc<Mutex<DaemonState>>,
    session_id: &str,
) -> Result<(String, String, String, String), LensError> {
    let (endpoint, target_id, engine) = {
        let guard = state.lock().unwrap();
        let active = guard
            .active
            .get(session_id)
            .ok_or_else(|| LensError::failure("session_not_running", "Session is not running. Start it first."))?;
        let endpoint = active
            .cdp_endpoint
            .clone()
            .ok_or_else(|| LensError::failure("browser_not_running", "Session has no engine endpoint."))?;
        (endpoint, active.page_target_id.clone(), active.engine.clone())
    };
    let target_id = match target_id {
        Some(target) => target,
        None if engine == "lite" => {
            return Err(LensError::failure("browser_not_running", "Lite session has no page target."));
        }
        None => ensure_page_target(state, session_id, &endpoint)?,
    };
    Ok((session_id.to_string(), endpoint, target_id, engine))
}

fn active_page_for_target(
    state: &Arc<Mutex<DaemonState>>,
    params: &Value,
) -> Result<(String, String, String, String), LensError> {
    if let Some(session_id) = params.get("sessionId").and_then(Value::as_str).filter(|value| !value.is_empty()) {
        return active_page_for_session(state, session_id);
    }
    let profile = params.get("profile").and_then(Value::as_str).unwrap_or("");
    if profile.is_empty() {
        return Err(LensError::usage("usage", "Command requires --profile <name> or --session <id>."));
    }
    let (session_id, endpoint, target_id) = active_page_for_profile(state, profile)?;
    let engine = {
        let guard = state.lock().unwrap();
        guard
            .active
            .get(&session_id)
            .map(|active| active.engine.clone())
            .unwrap_or_else(|| "chromium".to_string())
    };
    Ok((session_id, endpoint, target_id, engine))
}

fn chromium_page_for_target(
    state: &Arc<Mutex<DaemonState>>,
    params: &Value,
    operation: &str,
) -> Result<(String, String, String), LensError> {
    let (session_id, endpoint, target_id, engine) = active_page_for_target(state, params)?;
    if engine != "chromium" {
        return Err(LensError::new(
            "unsupported_capability",
            format!("Engine \"{engine}\" does not support {operation}; start a Chromium profile session for this action."),
            crate::error::EXIT_UNSUPPORTED,
        )
        .with_details(json!({ "engine": engine, "operation": operation, "pinned": true })));
    }
    Ok((session_id, endpoint, target_id))
}

fn session_cdp_options(
    state: &Arc<Mutex<DaemonState>>,
    session_id: &str,
) -> (Vec<Value>, Option<Value>) {
    let guard = state.lock().unwrap();
    match guard.active.get(session_id) {
        Some(active) => (active.network_rules.clone(), active.dialog_policy.clone()),
        None => (Vec::new(), None),
    }
}

fn apply_session_cdp_options(
    cdp: &mut crate::cdp::CdpClient,
    page_session: &str,
    rules: &[Value],
    dialog_policy: &Option<Value>,
) -> Result<(), LensError> {
    cdp.route_rules = rules.to_vec();
    cdp.dialog_policy = dialog_policy.clone();
    if !rules.is_empty() {
        cdp.send(
            "Fetch.enable",
            json!({ "patterns": [{ "urlPattern": "*", "requestStage": "Request" }] }),
            Some(page_session),
        )?;
    }
    if dialog_policy.is_some() {
        let _ = cdp.send("Page.enable", json!({}), Some(page_session));
    }
    Ok(())
}

const CHALLENGE_DETECT_SCRIPT: &str = r#"(() => {
  const html = document.documentElement ? document.documentElement.outerHTML : '';
  const lower = html.toLowerCase();
  const text = document.body ? document.body.innerText : '';
  const iframeSources = Array.from(document.querySelectorAll('iframe')).map(frame => (frame.getAttribute('src') || '').toLowerCase());
  const has = (pattern) => lower.includes(pattern) || iframeSources.some(src => src.includes(pattern));
  let type = null;
  if (document.querySelector('.cf-turnstile, [class*="cf-turnstile"], iframe[src*="challenges.cloudflare.com"]')) {
    type = 'turnstile';
  } else if (has('recaptcha') || document.querySelector('.g-recaptcha')) {
    type = 'recaptcha';
  } else if (has('hcaptcha') || document.querySelector('.h-captcha')) {
    type = 'hcaptcha';
  } else if (has('arkoselabs') || has('funcaptcha') || document.querySelector('#FunCaptcha')) {
    type = 'arkose';
  } else if (/just a moment|checking your browser|attention required/i.test(text) && (lower.includes('cf-challenge') || lower.includes('challenge-platform') || lower.includes('cloudflare'))) {
    type = 'cloudflare_interstitial';
  } else if (/verify you are human|are you a robot|human verification|complete the security check|confirm you are human/i.test(text)) {
    type = 'generic_human';
  }
  return JSON.stringify(type ? { detected: true, type, origin: location.origin } : { detected: false, type: null, origin: location.origin });
})()"#;

fn detect_challenge(cdp: &mut crate::cdp::CdpClient, page_session: &str) -> Result<Value, LensError> {
    let raw = cdp.evaluate(page_session, CHALLENGE_DETECT_SCRIPT)?;
    let parsed: Value = serde_json::from_str(raw.as_str().unwrap_or("{}")).unwrap_or(json!({ "detected": false, "type": null, "origin": "" }));
    Ok(json!({
        "detected": parsed.get("detected").and_then(Value::as_bool).unwrap_or(false),
        "type": parsed.get("type").cloned().unwrap_or(Value::Null),
        "origin": parsed.get("origin").cloned().unwrap_or(Value::Null),
    }))
}

fn profile_for_session(state: &Arc<Mutex<DaemonState>>, session_id: &str) -> Option<String> {
    let guard = state.lock().unwrap();
    guard
        .sessions
        .get(session_id)
        .ok()
        .and_then(|record| record.profile)
}

fn challenge_events_path(state: &Arc<Mutex<DaemonState>>, profile: &str) -> Result<std::path::PathBuf, LensError> {
    let guard = state.lock().unwrap();
    Ok(guard.profiles.dir_for(profile)?.join("challenges.json"))
}

fn record_challenge_event(
    state: &Arc<Mutex<DaemonState>>,
    session_id: &str,
    event: Value,
) -> Result<Value, LensError> {
    let Some(profile) = profile_for_session(state, session_id) else {
        return Ok(event);
    };
    let path = challenge_events_path(state, &profile)?;
    let mut events = read_json_if_exists::<Value>(&path)?
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    events.push(event.clone());
    if events.len() > 100 {
        let overflow = events.len() - 100;
        events.drain(0..overflow);
    }
    write_json_atomic(&path, &Value::Array(events))?;
    Ok(event)
}

fn new_challenge_event_id() -> String {
    let bytes: [u8; 6] = rand::random();
    format!("c_{}", bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>())
}

fn record_dialog_events(
    state: &Arc<Mutex<DaemonState>>,
    session_id: &str,
    cdp: &mut crate::cdp::CdpClient,
) {
    let events = cdp.take_events();
    let mut dialogs = Vec::new();
    for event in events {
        if event.get("method").and_then(Value::as_str) == Some("Page.javascriptDialogOpening") {
            let params = event.get("params").cloned().unwrap_or(json!({}));
            dialogs.push(json!({
                "type": params.get("type").cloned().unwrap_or(Value::Null),
                "message": params.get("message").cloned().unwrap_or(Value::Null),
                "defaultPrompt": params.get("defaultPrompt").cloned().unwrap_or(Value::Null),
                "url": params.get("url").cloned().map(|value| Value::String(crate::redaction::redact_url(value.as_str().unwrap_or("")))).unwrap_or(Value::Null),
            }));
        }
    }
    if !dialogs.is_empty() {
        let mut guard = state.lock().unwrap();
        if let Some(active) = guard.active.get_mut(session_id) {
            active.dialogs.extend(dialogs);
        }
    }
}

fn map_lite_action_error(err: LensError, operation: &str) -> LensError {
    let codes = [
        "unsupported_capability",
        "element_hidden",
        "element_disabled",
        "element_covered",
        "element_offscreen",
        "element_not_found",
        "element_detached",
        "not_editable",
        "stale_ref",
    ];
    for code in codes {
        if err.message.contains(&format!("{code}:")) || err.message.contains(&format!("\"{code}\"")) {
            let exit = if code == "unsupported_capability" {
                crate::error::EXIT_UNSUPPORTED
            } else {
                crate::error::EXIT_FAILURE
            };
            return LensError::new(code, format!("Lite engine {operation}: {}", err.message), exit)
                .with_details(json!({ "engine": "lite", "operation": operation, "cause": code }));
        }
    }
    err
}

fn resolve_ref_selector(
    state: &Arc<Mutex<DaemonState>>,
    session_id: &str,
    reference: &str,
) -> Result<String, LensError> {
    let guard = state.lock().unwrap();
    let active = guard
        .active
        .get(session_id)
        .ok_or_else(|| LensError::failure("browser_not_running", "Browser is not running for this profile."))?;
    active
        .refs
        .get(reference)
        .and_then(|value| value.get("selector"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| {
            LensError::failure(
                "unknown_ref",
                format!("Unknown reference \"{reference}\". Take a fresh page.inspect snapshot."),
            )
        })
}

fn active_browser_session(state: &Arc<Mutex<DaemonState>>, profile: &str) -> Result<String, LensError> {
    let session_id = find_profile_session_id(state, profile)?
        .ok_or_else(|| LensError::failure("browser_not_running", "No browser session for this profile."))?;
    let has_browser = {
        let guard = state.lock().unwrap();
        guard
            .active
            .get(&session_id)
            .and_then(|active| active.cdp_endpoint.as_ref())
            .is_some()
    };
    if !has_browser {
        return Err(LensError::failure(
            "browser_not_running",
            "Browser is not running for this profile.",
        ));
    }
    Ok(session_id)
}

fn swap_browser_mode(
    state: &Arc<Mutex<DaemonState>>,
    session_id: &str,
    profile: &str,
    target_mode: &str,
) -> Result<String, LensError> {
    let (endpoint, child_pid, chrome_dir) = {
        let guard = state.lock().unwrap();
        let active = guard
            .active
            .get(session_id)
            .ok_or_else(|| LensError::failure("browser_not_running", "Browser is not running for this profile."))?;
        let endpoint = active
            .cdp_endpoint
            .clone()
            .ok_or_else(|| LensError::failure("browser_not_running", "Browser is not running for this profile."))?;
        let chrome_dir = guard.profiles.dir_for(profile)?.join("chrome");
        (endpoint, active.child_pid, chrome_dir)
    };
    if let Ok(mut cdp) = crate::cdp::CdpClient::connect(&endpoint) {
        let _ = cdp.send("Browser.close", json!({}), None);
    }
    if let Some(pid) = child_pid {
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(3000) && process_alive(pid) {
            thread::sleep(Duration::from_millis(50));
        }
    } else {
        thread::sleep(Duration::from_millis(250));
    }
    ensure_private_dir(&chrome_dir)?;
    let _ = fs::remove_file(chrome_dir.join("DevToolsActivePort"));
    let args = crate::browser::chromium_launch_args(&chrome_dir, target_mode, &[]);
    {
        let mut guard = state.lock().unwrap();
        let active = guard
            .active
            .get_mut(session_id)
            .ok_or_else(|| LensError::failure("browser_not_running", "Browser is not running for this profile."))?;
        let message = json!({ "cmd": "spawn", "args": args }).to_string();
        if let Some(child) = active.supervisor.as_mut() {
            if let Some(stdin) = child.stdin.as_mut() {
                writeln!(stdin, "{message}")?;
                stdin.flush()?;
            }
        }
    }
    let new_endpoint = crate::browser::read_devtools_endpoint(&chrome_dir, 15_000)?;
    let profile_dir = {
        let guard = state.lock().unwrap();
        guard.profiles.dir_for(profile)?
    };
    let new_child_pid = read_child_pid(&profile_dir);
    {
        let mut guard = state.lock().unwrap();
        if let Some(active) = guard.active.get_mut(session_id) {
            active.cdp_endpoint = Some(new_endpoint.clone());
            active.mode = target_mode.to_string();
            active.child_pid = new_child_pid;
            active.page_target_id = None;
            active.refs = Value::Null;
            active.last_activity = epoch_ms();
        }
    }
    Ok(new_endpoint)
}

fn write_journal(profile_dir: &std::path::Path, journal: &Value) -> Result<(), LensError> {
    write_json_atomic(&profile_dir.join("handoff.json"), journal)
}

fn set_active_handoff(
    state: &Arc<Mutex<DaemonState>>,
    session_id: &str,
    journal: &Value,
) -> Result<(), LensError> {
    let profile = journal.get("profile").and_then(Value::as_str).unwrap_or("");
    let profile_dir = {
        let guard = state.lock().unwrap();
        guard.profiles.dir_for(profile)?
    };
    write_journal(&profile_dir, journal)?;
    let mut guard = state.lock().unwrap();
    let checkpoint = guard
        .active
        .get(session_id)
        .and_then(|active| active.state.clone());
    if let Some(value) = checkpoint {
        let _ = guard.sessions.save_state(session_id, &value);
    }
    if let Some(active) = guard.active.get_mut(session_id) {
        active.handoff = Some(journal.clone());
        active.last_activity = epoch_ms();
    }
    Ok(())
}

fn new_handoff_id() -> String {
    let bytes: [u8; 8] = rand::random();
    format!("h_{}", bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>())
}

fn start_handoff(
    state: &Arc<Mutex<DaemonState>>,
    profile: &str,
    target_mode: &str,
    timeout_ms: u64,
) -> Result<Value, LensError> {
    if target_mode != "headed" && target_mode != "headless" {
        return Err(LensError::usage("invalid_mode", "Mode must be \"headed\" or \"headless\"."));
    }
    let session_id = active_browser_session(state, profile)?;
    let already = {
        let guard = state.lock().unwrap();
        guard
            .active
            .get(&session_id)
            .and_then(|active| active.handoff.clone())
    };
    if let Some(handoff) = already {
        return Err(LensError::failure(
            "handoff_in_progress",
            format!(
                "A handoff is already active for profile \"{profile}\" in state \"{}\".",
                handoff.get("state").and_then(Value::as_str).unwrap_or("unknown")
            ),
        )
        .with_details(handoff));
    }
    let handoff_id = new_handoff_id();
    let started_at = now_rfc3339();
    let expires_at_ms = epoch_ms() + timeout_ms;
    let base = json!({
        "schemaVersion": 1,
        "handoffId": handoff_id,
        "profile": profile,
        "sessionId": session_id,
        "mode": target_mode,
        "startedAt": started_at,
        "updatedAt": started_at,
        "timeoutMs": timeout_ms,
        "expiresAtMs": expires_at_ms,
        "state": "stopping",
    });
    set_active_handoff(state, &session_id, &base)?;
    let mut starting = base.clone();
    starting["state"] = json!("starting_headed");
    starting["updatedAt"] = json!(now_rfc3339());
    set_active_handoff(state, &session_id, &starting)?;
    let endpoint = match swap_browser_mode(state, &session_id, profile, target_mode) {
        Ok(endpoint) => endpoint,
        Err(err) => {
            let mut failed = starting.clone();
            failed["state"] = json!("handoff_failed");
            failed["updatedAt"] = json!(now_rfc3339());
            failed["error"] = json!(err.message);
            let _ = set_active_handoff(state, &session_id, &failed);
            let _ = stop_session(state, &session_id, true);
            return Err(err);
        }
    };
    let mut running = starting.clone();
    running["state"] = json!("running_headed");
    running["updatedAt"] = json!(now_rfc3339());
    set_active_handoff(state, &session_id, &running)?;
    let monitor_state = state.clone();
    let monitor_session = session_id.clone();
    let monitor_profile = profile.to_string();
    let monitor_id = handoff_id.clone();
    thread::spawn(move || loop {
        thread::sleep(Duration::from_millis(50));
        let next = {
            let guard = monitor_state.lock().unwrap();
            let active = guard.active.get(&monitor_session);
            let current = active.and_then(|item| item.handoff.as_ref());
            match current {
                Some(handoff)
                    if handoff.get("handoffId").and_then(Value::as_str) == Some(monitor_id.as_str())
                        && handoff.get("state").and_then(Value::as_str) == Some("running_headed") =>
                {
                    handoff.get("expiresAtMs").and_then(Value::as_u64)
                }
                _ => return,
            }
        };
        let Some(expires_at_ms) = next else { return };
        if epoch_ms() >= expires_at_ms {
            let _ = expire_handoff(&monitor_state, &monitor_session, &monitor_profile, &monitor_id);
            return;
        }
    });
    Ok(json!({
        "profile": profile,
        "handoff": true,
        "handoffId": handoff_id,
        "state": "running_headed",
        "mode": target_mode,
        "cdpEndpoint": endpoint,
        "startedAt": started_at,
        "expiresAtMs": expires_at_ms,
        "timeoutMs": timeout_ms,
    }))
}

fn finalize_handoff_stop(
    state: &Arc<Mutex<DaemonState>>,
    session_id: &str,
    profile: &str,
    journal: Value,
    terminal_state: &str,
) -> Result<Value, LensError> {
    let _ = stop_session(state, session_id, true);
    let updated_at = now_rfc3339();
    let mut final_journal = journal;
    final_journal["state"] = json!(terminal_state);
    final_journal["updatedAt"] = json!(updated_at);
    let profile_dir = {
        let guard = state.lock().unwrap();
        guard.profiles.dir_for(profile)?
    };
    write_journal(&profile_dir, &final_journal)?;
    let mut guard = state.lock().unwrap();
    guard.last_handoff = Some(final_journal.clone());
    Ok(final_journal)
}

fn expire_handoff(
    state: &Arc<Mutex<DaemonState>>,
    session_id: &str,
    profile: &str,
    handoff_id: &str,
) -> Result<Value, LensError> {
    let journal = {
        let guard = state.lock().unwrap();
        let current = guard
            .active
            .get(session_id)
            .and_then(|active| active.handoff.clone());
        match current {
            Some(value)
                if value.get("handoffId").and_then(Value::as_str) == Some(handoff_id)
                    && value.get("state").and_then(Value::as_str) == Some("running_headed") =>
            {
                value
            }
            _ => return Ok(json!({ "profile": profile, "handoff": false, "state": "not_active" })),
        }
    };
    finalize_handoff_stop(state, session_id, profile, journal, "handoff_timeout")
}

fn cancel_handoff(state: &Arc<Mutex<DaemonState>>, profile: &str) -> Result<Value, LensError> {
    let session_id = find_profile_session_id(state, profile)?
        .ok_or_else(|| LensError::failure("handoff_not_active", "No active session for this profile."))?;
    let journal = {
        let guard = state.lock().unwrap();
        let active = guard
            .active
            .get(&session_id)
            .ok_or_else(|| LensError::failure("handoff_not_active", "Profile browser is not running."))?;
        active.handoff.clone().ok_or_else(|| {
            LensError::failure("handoff_not_active", "No handoff is active for this profile.")
        })?
    };
    let handoff_state = journal.get("state").and_then(Value::as_str).unwrap_or("");
    if handoff_state != "running_headed" && handoff_state != "starting_headed" && handoff_state != "stopping" {
        return Err(LensError::failure(
            "handoff_not_active",
            format!("Handoff is already in terminal state \"{handoff_state}\"."),
        ));
    }
    let final_journal = finalize_handoff_stop(state, &session_id, profile, journal, "handoff_cancelled")?;
    Ok(json!({
        "profile": profile,
        "handoffId": final_journal["handoffId"],
        "handoff": false,
        "state": "handoff_cancelled",
        "stopped": true,
        "journal": final_journal,
    }))
}

fn complete_handoff(state: &Arc<Mutex<DaemonState>>, profile: &str) -> Result<Value, LensError> {
    let session_id = active_browser_session(state, profile)?;
    let journal = {
        let guard = state.lock().unwrap();
        let handoff = guard
            .active
            .get(&session_id)
            .and_then(|active| active.handoff.clone())
            .ok_or_else(|| LensError::failure("handoff_not_active", "No handoff is active for this profile."))?;
        let state_name = handoff.get("state").and_then(Value::as_str).unwrap_or("");
        if state_name != "running_headed" {
            return Err(LensError::failure(
                "handoff_not_active",
                format!("Handoff is in state \"{state_name}\"; only running_headed can complete."),
            ));
        }
        handoff
    };
    let mut resuming = journal.clone();
    resuming["state"] = json!("resuming");
    resuming["updatedAt"] = json!(now_rfc3339());
    set_active_handoff(state, &session_id, &resuming)?;
    let endpoint = match swap_browser_mode(state, &session_id, profile, "headless") {
        Ok(endpoint) => endpoint,
        Err(err) => {
            let mut failed = resuming.clone();
            failed["state"] = json!("handoff_failed");
            failed["error"] = json!(err.message);
            let _ = set_active_handoff(state, &session_id, &failed);
            return Err(err);
        }
    };
    let profile_dir = {
        let guard = state.lock().unwrap();
        guard.profiles.dir_for(profile)?
    };
    let _ = remove_path(&profile_dir.join("handoff.json"));
    let completed = json!({
        "schemaVersion": 1,
        "handoffId": journal["handoffId"],
        "profile": profile,
        "sessionId": session_id,
        "mode": "headless",
        "state": "completed",
        "updatedAt": now_rfc3339(),
        "cdpEndpoint": endpoint,
    });
    {
        let mut guard = state.lock().unwrap();
        if let Some(active) = guard.active.get_mut(&session_id) {
            active.handoff = None;
            active.last_activity = epoch_ms();
        }
        guard.last_handoff = Some(completed.clone());
    }
    Ok(json!({
        "profile": profile,
        "handoff": true,
        "handoffId": completed["handoffId"],
        "resumed": true,
        "state": "completed",
        "mode": "headless",
        "cdpEndpoint": endpoint,
    }))
}

fn handoff_status(state: &Arc<Mutex<DaemonState>>, profile: &str) -> Result<Value, LensError> {
    let session_id = find_profile_session_id(state, profile)?;
    let active_handoff = session_id.and_then(|id| {
        let guard = state.lock().unwrap();
        guard.active.get(&id).and_then(|active| active.handoff.clone())
    });
    if let Some(value) = active_handoff {
        return Ok(json!({ "profile": profile, "handoff": true, "state": value }));
    }
    let profile_dir = {
        let guard = state.lock().unwrap();
        guard.profiles.dir_for(profile)?
    };
    if let Some(journal) = read_json_if_exists::<Value>(&profile_dir.join("handoff.json"))? {
        let terminal = matches!(
            journal.get("state").and_then(Value::as_str),
            Some("handoff_timeout") | Some("handoff_cancelled")
        );
        return Ok(json!({
            "profile": profile,
            "handoff": !terminal,
            "state": journal,
            "terminal": terminal,
            "recoverable": terminal,
        }));
    }
    let last = {
        let guard = state.lock().unwrap();
        guard
            .last_handoff
            .clone()
            .filter(|value| value.get("profile").and_then(Value::as_str) == Some(profile))
    };
    match last {
        Some(value) => Ok(json!({ "profile": profile, "handoff": false, "state": value })),
        None => Ok(json!({ "profile": profile, "handoff": false, "state": Value::Null })),
    }
}

fn recover_handoff_journal(state: &Arc<Mutex<DaemonState>>, profile: &str) -> Result<(), LensError> {
    let profile_dir = {
        let guard = state.lock().unwrap();
        guard.profiles.dir_for(profile)?
    };
    let journal_path = profile_dir.join("handoff.json");
    let Some(journal) = read_json_if_exists::<Value>(&journal_path)? else {
        return Ok(());
    };
    let state_name = journal
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let recovery_lock = crate::profile_lock::ProfileLock::acquire(
        &profile_dir,
        json!({ "pid": std::process::id(), "recovery": true, "profile": profile }),
    );
    match recovery_lock {
        Ok(lock) => {
            drop(lock);
        }
        Err(err) => {
            return Err(LensError::failure(
                "handoff_recovery_blocked",
                format!(
                    "Cannot recover profile \"{profile}\" from handoff journal state \"{state_name}\": previous browser lock is still held ({}).",
                    err.message
                ),
            )
            .with_details(json!({ "state": state_name, "journal": journal })));
        }
    }
    let _ = remove_path(&journal_path);
    let recovered = json!({
        "schemaVersion": 1,
        "handoffId": journal["handoffId"],
        "profile": profile,
        "state": "recovered",
        "previousState": state_name,
        "updatedAt": now_rfc3339(),
    });
    let mut guard = state.lock().unwrap();
    guard.last_handoff = Some(recovered);
    Ok(())
}

fn record_page_step(state: &Arc<Mutex<DaemonState>>, method: &str, params: &Value) {
    let session_id = if let Some(session) = params.get("sessionId").and_then(Value::as_str).filter(|value| !value.is_empty()) {
        Some(session.to_string())
    } else if let Some(profile) = params.get("profile").and_then(Value::as_str).filter(|value| !value.is_empty()) {
        find_profile_session_id(state, profile).ok().flatten()
    } else {
        None
    };
    let Some(session_id) = session_id else { return };
    let mut guard = state.lock().unwrap();
    if let Some(active) = guard.active.get_mut(&session_id) {
        if active.recording_flow.is_some() {
            active
                .recorded_steps
                .push(json!({ "method": method, "params": params }));
        }
    }
}

fn handle_method(
    state: &Arc<Mutex<DaemonState>>,
    method: &str,
    params: &Value,
) -> Result<Value, LensError> {
    let session_id = params.get("sessionId").and_then(Value::as_str).unwrap_or("");
    if method.starts_with("page.") && params.get("noRecord").and_then(Value::as_bool) != Some(true) {
        record_page_step(state, method, params);
    }
    match method {
        "flow.record" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            if name.is_empty() {
                return Err(LensError::usage("usage", "flow.record requires a name."));
            }
            let (target_session_id, _endpoint, _target_id, _engine) = active_page_for_target(state, params)?;
            let mut guard = state.lock().unwrap();
            let active = guard
                .active
                .get_mut(&target_session_id)
                .ok_or_else(|| LensError::failure("browser_not_running", "Session is not running."))?;
            active.recording_flow = Some(name.to_string());
            active.recorded_steps.clear();
            Ok(json!({ "name": name, "recording": true }))
        }
        "flow.stop" => {
            let (target_session_id, _endpoint, _target_id, _engine) = active_page_for_target(state, params)?;
            let (name, steps) = {
                let mut guard = state.lock().unwrap();
                let active = guard
                    .active
                    .get_mut(&target_session_id)
                    .ok_or_else(|| LensError::failure("browser_not_running", "Session is not running."))?;
                let name = active.recording_flow.take().ok_or_else(|| {
                    LensError::failure("flow_not_recording", "No flow is being recorded for this session.")
                })?;
                let steps = std::mem::take(&mut active.recorded_steps);
                (name, steps)
            };
            let record = crate::flows::save_flow(&name, Value::Array(steps))?;
            Ok(json!({
                "name": name,
                "recording": false,
                "steps": record["steps"],
                "stepCount": record["steps"].as_array().map(|items| items.len()).unwrap_or(0),
            }))
        }
        "flow.list" => Ok(json!({ "flows": crate::flows::list_flows()? })),
        "flow.show" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            Ok(json!({ "flow": crate::flows::load_flow(name)? }))
        }
        "flow.delete" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            crate::flows::delete_flow(name)
        }
        "flow.run" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let continue_on_error = params.get("continue").and_then(Value::as_bool).unwrap_or(false);
            let flow = crate::flows::load_flow(name)?;
            let steps = flow
                .get("steps")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let override_profile = params.get("profile").and_then(Value::as_str);
            let override_session = params.get("sessionId").and_then(Value::as_str);
            let mut results = Vec::new();
            let mut passed = 0u64;
            let mut failed = 0u64;
            for (index, step) in steps.iter().enumerate() {
                let step_method = step.get("method").and_then(Value::as_str).unwrap_or("");
                let mut step_params = step.get("params").cloned().unwrap_or(json!({}));
                if let Some(object) = step_params.as_object_mut() {
                    if override_profile.is_some() || override_session.is_some() {
                        object.remove("profile");
                        object.remove("sessionId");
                        if let Some(session) = override_session {
                            object.insert("sessionId".to_string(), json!(session));
                        } else if let Some(profile) = override_profile {
                            object.insert("profile".to_string(), json!(profile));
                        }
                    }
                    object.insert("noRecord".to_string(), json!(true));
                }
                match handle_method(state, step_method, &step_params) {
                    Ok(value) => {
                        passed += 1;
                        results.push(json!({
                            "index": index,
                            "method": step_method,
                            "ok": true,
                            "result": value,
                        }));
                    }
                    Err(err) => {
                        failed += 1;
                        results.push(json!({
                            "index": index,
                            "method": step_method,
                            "ok": false,
                            "error": { "code": err.code, "message": err.message, "details": err.details },
                        }));
                        if !continue_on_error {
                            break;
                        }
                    }
                }
            }
            Ok(json!({
                "name": name,
                "total": steps.len(),
                "passed": passed,
                "failed": failed,
                "stoppedEarly": results.len() < steps.len(),
                "results": results,
            }))
        }
        "batch.text" => {
            let urls: Vec<String> = params
                .get("urls")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            let fail_fast = params.get("failFast").and_then(Value::as_bool).unwrap_or(false);
            let endpoint = ensure_lite_engine_endpoint(state)?;
            let mut results = Vec::new();
            let mut passed = 0u64;
            let mut failed = 0u64;
            for (index, url) in urls.iter().enumerate() {
                let item: Result<(String, String), LensError> = (|| {
                    let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
                    let created = cdp.send(
                        "Target.createTarget",
                        json!({ "url": "about:blank", "tenant": "batch", "timeoutMs": 5000 }),
                        None,
                    )?;
                    let target_id = created
                        .get("targetId")
                        .and_then(Value::as_str)
                        .ok_or_else(|| LensError::failure("engine_error", "Lite engine did not return targetId."))?
                        .to_string();
                    let attached = cdp.send(
                        "Target.attachToTarget",
                        json!({ "targetId": target_id, "flatten": true }),
                        None,
                    )?;
                    let page_session = attached
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .ok_or_else(|| LensError::failure("engine_error", "Lite engine did not return sessionId."))?
                        .to_string();
                    let outcome = (|| -> Result<(String, String), LensError> {
                        let _ = cdp.send("Page.enable", json!({}), Some(&page_session));
                        cdp.send("Page.navigate", json!({ "url": url }), Some(&page_session))?;
                        let text = cdp.send("LP.getText", json!({}), Some(&page_session))?["text"]
                            .as_str()
                            .unwrap_or("")
                            .to_string();
                        let info = cdp.send("LP.getPageInfo", json!({}), Some(&page_session))?;
                        let title = info["title"].as_str().unwrap_or("").to_string();
                        Ok((title, text))
                    })();
                    let _ = cdp.send("Target.closeTarget", json!({ "targetId": target_id }), None);
                    cdp.close();
                    outcome
                })();
                match item {
                    Ok((title, text)) => {
                        passed += 1;
                        results.push(json!({
                            "index": index,
                            "url": crate::redaction::redact_url(url),
                            "ok": true,
                            "engine": "lite",
                            "title": title,
                            "text": text,
                        }));
                    }
                    Err(err) => {
                        failed += 1;
                        results.push(json!({
                            "index": index,
                            "url": crate::redaction::redact_url(url),
                            "ok": false,
                            "engine": "lite",
                            "error": { "code": err.code, "message": err.message },
                        }));
                        if fail_fast {
                            break;
                        }
                    }
                }
            }
            Ok(json!({
                "total": urls.len(),
                "processed": results.len(),
                "passed": passed,
                "failed": failed,
                "failFast": fail_fast,
                "isolated": true,
                "results": results,
            }))
        }
        "adapter.load" => {
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            if path.is_empty() {
                return Err(LensError::usage("usage", "adapter.load requires a config file path."));
            }
            crate::adapters::load_adapter(std::path::Path::new(path))
        }
        "adapter.list" => Ok(json!({ "adapters": crate::adapters::list_adapters()? })),
        "adapter.remove" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            crate::adapters::remove_adapter(name)
        }
        "adapter.smoke" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            crate::adapters::smoke_adapter(name)
        }
        "adapter.call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let command = params.get("command").and_then(Value::as_str).unwrap_or("");
            if command.is_empty() {
                return Err(LensError::usage("usage", "adapter.call requires a command."));
            }
            let call_params = params.get("params").cloned().unwrap_or(json!({}));
            let session_id = params.get("sessionId").and_then(Value::as_str);
            crate::adapters::call_adapter(name, command, &call_params, session_id)
        }
        "page.challenge" => {
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.challenge")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let challenge = detect_challenge(&mut cdp, &page_session)?;
            cdp.close();
            if challenge["detected"].as_bool() == Some(true) {
                let event = json!({
                    "id": new_challenge_event_id(),
                    "type": challenge["type"],
                    "origin": challenge["origin"],
                    "strategy": "detect",
                    "outcome": "detected",
                    "attempts": 0,
                    "timestamp": now_rfc3339(),
                });
                let _ = record_challenge_event(state, &session_id, event);
            }
            Ok(json!({
                "sessionId": session_id,
                "challenge": challenge,
                "handoffRequired": challenge["detected"].as_bool() == Some(true),
            }))
        }
        "challenge.events" => {
            let profile = params.get("profile").and_then(Value::as_str).unwrap_or("");
            if profile.is_empty() {
                return Err(LensError::usage("usage", "challenge.events requires a profile."));
            }
            let path = challenge_events_path(state, profile)?;
            let events = read_json_if_exists::<Value>(&path)?.unwrap_or(json!([]));
            Ok(json!({ "profile": profile, "events": events }))
        }
        "challenge.handle" => {
            let profile = params.get("profile").and_then(Value::as_str).unwrap_or("");
            if profile.is_empty() {
                return Err(LensError::usage("usage", "challenge.handle requires a profile."));
            }
            let max_attempts = params.get("maxAttempts").and_then(Value::as_u64).unwrap_or(2).clamp(1, 5);
            let auto_pass_ms = params.get("autoPassMs").and_then(Value::as_u64).unwrap_or(800).min(10_000);
            let handoff_mode = params.get("mode").and_then(Value::as_str).unwrap_or("headed");
            let handoff_timeout_ms = params.get("timeoutMs").and_then(Value::as_u64).unwrap_or(600_000);
            let agent_eval = params.get("agentEval").and_then(Value::as_str);
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "challenge.handle")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let initial = detect_challenge(&mut cdp, &page_session)?;
            if initial["detected"].as_bool() != Some(true) {
                cdp.close();
                return Ok(json!({ "sessionId": session_id, "challenge": initial, "outcome": "no_challenge", "attempts": 0 }));
            }
            let origin = initial["origin"].clone();
            let challenge_type = initial["type"].clone();
            let auto_started = Instant::now();
            let mut resolved = false;
            while auto_started.elapsed() < Duration::from_millis(auto_pass_ms) {
                thread::sleep(Duration::from_millis(100));
                let check = detect_challenge(&mut cdp, &page_session)?;
                if check["detected"].as_bool() != Some(true) {
                    resolved = true;
                    break;
                }
            }
            if resolved {
                cdp.close();
                let event = record_challenge_event(
                    state,
                    &session_id,
                    json!({
                        "id": new_challenge_event_id(),
                        "type": challenge_type,
                        "origin": origin,
                        "strategy": "real_browser_auto_pass",
                        "outcome": "auto_passed",
                        "attempts": 0,
                        "timestamp": now_rfc3339(),
                    }),
                )?;
                return Ok(json!({
                    "sessionId": session_id,
                    "challenge": initial,
                    "outcome": "auto_passed",
                    "strategy": "real_browser_auto_pass",
                    "attempts": 0,
                    "event": event,
                }));
            }
            let mut attempts = 0u64;
            for attempt in 1..=max_attempts {
                attempts = attempt;
                if let Some(expression) = agent_eval {
                    let _ = cdp.evaluate(&page_session, expression);
                }
                thread::sleep(Duration::from_millis(150));
                let check = detect_challenge(&mut cdp, &page_session)?;
                if check["detected"].as_bool() != Some(true) {
                    cdp.close();
                    let event = record_challenge_event(
                        state,
                        &session_id,
                        json!({
                            "id": new_challenge_event_id(),
                            "type": challenge_type,
                            "origin": origin,
                            "strategy": "bounded_agent_attempt",
                            "outcome": "agent_resolved",
                            "attempts": attempts,
                            "maxAttempts": max_attempts,
                            "timestamp": now_rfc3339(),
                        }),
                    )?;
                    return Ok(json!({
                        "sessionId": session_id,
                        "challenge": initial,
                        "outcome": "agent_resolved",
                        "strategy": "bounded_agent_attempt",
                        "attempts": attempts,
                        "event": event,
                    }));
                }
            }
            cdp.close();
            let handoff = match start_handoff(state, profile, handoff_mode, handoff_timeout_ms) {
                Ok(handoff) => handoff,
                Err(err) => {
                    let event = record_challenge_event(
                        state,
                        &session_id,
                        json!({
                            "id": new_challenge_event_id(),
                            "type": challenge_type,
                            "origin": origin,
                            "strategy": "human_handoff",
                            "outcome": "handoff_failed",
                            "attempts": attempts,
                            "maxAttempts": max_attempts,
                            "timestamp": now_rfc3339(),
                        }),
                    )?;
                    return Err(LensError::new(
                        err.code,
                        format!("Challenge requires human handoff but handoff could not start: {}", err.message),
                        err.exit_code,
                    )
                    .with_details(json!({ "challenge": initial, "attempts": attempts, "event": event })));
                }
            };
            let event = record_challenge_event(
                state,
                &session_id,
                json!({
                    "id": new_challenge_event_id(),
                    "type": challenge_type,
                    "origin": origin,
                    "strategy": "human_handoff",
                    "outcome": "handoff_started",
                    "attempts": attempts,
                    "maxAttempts": max_attempts,
                    "handoffId": handoff["handoffId"],
                    "timestamp": now_rfc3339(),
                }),
            )?;
            Ok(json!({
                "sessionId": session_id,
                "challenge": initial,
                "outcome": "handoff_started",
                "strategy": "human_handoff",
                "attempts": attempts,
                "maxAttempts": max_attempts,
                "handoff": handoff,
                "handoffId": handoff["handoffId"],
                "event": event,
            }))
        }
        "plugin.load" => {
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            if path.is_empty() {
                return Err(LensError::usage("usage", "plugin.load requires a path."));
            }
            crate::plugins::load_plugin(std::path::Path::new(path))
        }
        "plugin.list" => Ok(json!({ "plugins": crate::plugins::list_plugins()? })),
        "plugin.run" => {
            let plugin = params.get("plugin").and_then(Value::as_str).unwrap_or("");
            let command = params.get("command").and_then(Value::as_str).unwrap_or("");
            let input = params.get("input").cloned().unwrap_or(Value::Null);
            let timeout_ms = params.get("timeoutMs").and_then(Value::as_u64).unwrap_or(5000);
            crate::plugins::run_plugin_command(plugin, command, &input, timeout_ms)
        }
        "webmcp.tools" => {
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "webmcp.tools")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let script = r#"(() => {
  const context = window.__lensWebMcpContext || {};
  const tools = Array.isArray(context.tools) ? context.tools.map(tool => ({
    name: tool.name,
    description: tool.description || '',
    inputSchema: tool.inputSchema || { type: 'object', properties: {} },
    permissions: Array.isArray(tool.permissions) ? tool.permissions : [],
  })) : [];
  return JSON.stringify({ available: tools.length > 0, tools });
})()"#;
            let raw = cdp.evaluate(&page_session, script)?;
            cdp.close();
            let value: Value = serde_json::from_str(raw.as_str().unwrap_or("{}")).unwrap_or(json!({ "available": false, "tools": [] }));
            Ok(json!({
                "sessionId": session_id,
                "protocol": "webmcp-0.1",
                "available": value["available"],
                "tools": crate::redaction::redact_json(&value["tools"]),
            }))
        }
        "webmcp.call" => {
            let tool_name = params.get("tool").and_then(Value::as_str).unwrap_or("");
            if tool_name.is_empty() {
                return Err(LensError::usage("usage", "webmcp.call requires a tool name."));
            }
            let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "webmcp.call")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let script = format!(
                r#"(async () => {{
  const context = window.__lensWebMcpContext || {{}};
  const tools = Array.isArray(context.tools) ? context.tools : [];
  const tool = tools.find(item => item && item.name === {});
  if (!tool) return JSON.stringify({{ ok: false, reason: 'tool_not_found' }});
  if (typeof tool.execute !== 'function') return JSON.stringify({{ ok: false, reason: 'tool_not_callable' }});
  try {{
    const result = await tool.execute({});
    return JSON.stringify({{ ok: true, result: result === undefined ? null : result }});
  }} catch (error) {{
    return JSON.stringify({{ ok: false, reason: 'tool_error', message: String(error && error.message ? error.message : error) }});
  }}
}})()"#,
                serde_json::to_string(tool_name).unwrap_or_else(|_| "\"\"".to_string()),
                arguments
            );
            let raw = cdp.evaluate(&page_session, &script)?;
            cdp.close();
            let value: Value = serde_json::from_str(raw.as_str().unwrap_or("{}")).unwrap_or(json!({ "ok": false, "reason": "invalid_response" }));
            if value.get("ok").and_then(Value::as_bool) != Some(true) {
                let reason = value.get("reason").and_then(Value::as_str).unwrap_or("tool_error");
                let code = match reason {
                    "tool_not_found" => "tool_not_found",
                    "tool_not_callable" => "tool_not_callable",
                    _ => "tool_error",
                };
                return Err(LensError::new(
                    code,
                    format!(
                        "WebMCP tool \"{tool_name}\" failed: {}",
                        value.get("message").and_then(Value::as_str).unwrap_or(reason)
                    ),
                    EXIT_FAILURE,
                )
                .with_details(value));
            }
            Ok(json!({
                "sessionId": session_id,
                "tool": tool_name,
                "result": crate::redaction::redact_json(&value["result"]),
                "redacted": true,
            }))
        }
        "status" => {
            let guard = state.lock().unwrap();
            Ok(state_info(&guard))
        }
        "session.list" => {
            let guard = state.lock().unwrap();
            let records = guard.sessions.list()?;
            let sessions: Vec<Value> = records
                .iter()
                .map(|record| {
                    let mut value = json!(record);
                    if let Some(object) = value.as_object_mut() {
                        object.insert("running".to_string(), Value::Bool(guard.active.contains_key(&record.id)));
                    }
                    value
                })
                .collect();
            Ok(json!({ "sessions": sessions }))
        }
        "session.status" => {
            let guard = state.lock().unwrap();
            let active = guard.active.get(session_id);
            Ok(json!({
                "sessionId": session_id,
                "running": active.is_some(),
                "active": active.map(|item| json!({
                    "mode": item.mode,
                    "engine": item.engine,
                    "startedAt": item.started_at,
                    "supervisorPid": item.supervisor_pid,
                    "childPid": item.child_pid,
                    "cdpEndpoint": item.cdp_endpoint,
                })),
            }))
        }
        "session.start" => handle_start(state, session_id, params.get("mode").and_then(Value::as_str), false),
        "session.stop" => stop_session(state, session_id, params.get("save").and_then(Value::as_bool).unwrap_or(true)),
        "browser.start" => {
            let profile = params.get("profile").and_then(Value::as_str).unwrap_or("");
            if profile.is_empty() {
                return Err(LensError::usage("usage", "browser.start requires a profile."));
            }
            let mode = params.get("mode").and_then(Value::as_str).unwrap_or("headless");
            let session_id = {
                let guard = state.lock().unwrap();
                guard.profiles.get(profile)?;
                let existing = guard
                    .sessions
                    .list()?
                    .into_iter()
                    .find(|record| !record.ephemeral && record.profile.as_deref() == Some(profile));
                match existing {
                    Some(record) => record.id,
                    None => guard.sessions.create_with_owner(Some(profile), false, mode, None)?.id,
                }
            };
            let mut result = handle_start(state, &session_id, Some(mode), true)?;
            if let Some(object) = result.as_object_mut() {
                object.insert("profile".to_string(), json!(profile));
            }
            Ok(result)
        }
        "engine.start" => {
            let allow_private = params.get("allowPrivateNetwork").and_then(Value::as_bool).unwrap_or(false);
            let already = {
                let guard = state.lock().unwrap();
                guard.lite_engine.as_ref().map(|engine| engine.summary())
            };
            if let Some(summary) = already {
                let mut value = summary;
                if let Some(object) = value.as_object_mut() {
                    object.insert("alreadyRunning".to_string(), Value::Bool(true));
                }
                return Ok(value);
            }
            let engine = crate::engine_runtime::start_lite_engine(allow_private)?;
            let summary = engine.summary();
            let mut guard = state.lock().unwrap();
            if let Some(existing) = guard.lite_engine.as_ref() {
                let mut value = existing.summary();
                if let Some(object) = value.as_object_mut() {
                    object.insert("alreadyRunning".to_string(), Value::Bool(true));
                }
                drop(guard);
                let _ = engine.stop();
                return Ok(value);
            }
            guard.engines.register(&engine.manifest)?;
            guard.lite_engine = Some(engine);
            let mut value = summary;
            if let Some(object) = value.as_object_mut() {
                object.insert("alreadyRunning".to_string(), Value::Bool(false));
                object.insert("manifestVersion".to_string(), json!(1));
            }
            Ok(value)
        }
        "engine.stop" => {
            let engine = {
                let mut guard = state.lock().unwrap();
                guard.engines.remove("lite");
                guard.lite_engine.take()
            };
            match engine {
                Some(engine) => {
                    let mut value = engine.stop()?;
                    if let Some(object) = value.as_object_mut() {
                        object.insert("alreadyStopped".to_string(), Value::Bool(false));
                    }
                    Ok(value)
                }
                None => Ok(json!({ "name": "lite", "stopped": true, "alreadyStopped": true })),
            }
        }
        "engine.list" => {
            let guard = state.lock().unwrap();
            let running: Option<Value> = guard.lite_engine.as_ref().map(|engine| engine.summary());
            let mut engines = guard.engines.list();
            if let (Some(list), Some(running)) = (engines.as_array_mut(), running) {
                for entry in list.iter_mut() {
                    if entry.get("name").and_then(Value::as_str) == Some("lite") {
                        if let Some(object) = entry.as_object_mut() {
                            object.insert("endpoint".to_string(), running["endpoint"].clone());
                            object.insert("pid".to_string(), running["pid"].clone());
                            object.insert("startedAt".to_string(), running["startedAt"].clone());
                            object.insert("manifest".to_string(), running["manifest"].clone());
                        }
                    }
                }
            }
            let adapters = crate::adapters::list_adapters().unwrap_or_default();
            Ok(json!({ "engines": engines, "adapters": adapters }))
        }
        "page.open" => {
            let url = params.get("url").and_then(Value::as_str).unwrap_or("");
            if url.is_empty() {
                return Err(LensError::usage("usage", "page.open requires url."));
            }
            if let Some(session_id) = params.get("sessionId").and_then(Value::as_str).filter(|value| !value.is_empty()) {
                let (session_id, endpoint, target_id, engine) = active_page_for_session(state, session_id)?;
                let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
                let page_session = attach_page(&mut cdp, &target_id)?;
                if engine == "lite" {
                    cdp.send("Page.navigate", json!({ "url": url }), Some(&page_session))?;
                    let info = cdp.send("LP.getPageInfo", json!({}), Some(&page_session))?;
                    cdp.close();
                    return Ok(json!({
                        "sessionId": session_id,
                        "engine": engine,
                        "url": info["url"],
                        "title": info["title"],
                    }));
                }
                let (rules, dialog_policy) = session_cdp_options(state, &session_id);
                apply_session_cdp_options(&mut cdp, &page_session, &rules, &dialog_policy)?;
                cdp.send("Page.enable", json!({}), Some(&page_session))?;
                cdp.send(
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": crate::page::WEBMCP_SHIM }),
                    Some(&page_session),
                )?;
                let info = crate::page::open_url(&mut cdp, &page_session, url, 15_000)?;
                record_dialog_events(state, &session_id, &mut cdp);
                cdp.close();
                return Ok(json!({
                    "sessionId": session_id,
                    "engine": engine,
                    "url": info["url"],
                    "title": info["title"],
                }));
            }
            let profile = params.get("profile").and_then(Value::as_str).unwrap_or("");
            if profile.is_empty() {
                return Err(LensError::usage("usage", "page.open requires --profile <name> or --session <id>."));
            }
            let (session_id, endpoint) = ensure_browser_for_profile(state, profile, "headless")?;
            let target_id = ensure_page_target(state, &session_id, &endpoint)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let (rules, dialog_policy) = session_cdp_options(state, &session_id);
            apply_session_cdp_options(&mut cdp, &page_session, &rules, &dialog_policy)?;
            cdp.send("Page.enable", json!({}), Some(&page_session))?;
            cdp.send(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": crate::page::WEBMCP_SHIM }),
                Some(&page_session),
            )?;
            let info = crate::page::open_url(&mut cdp, &page_session, url, 15_000)?;
            record_dialog_events(state, &session_id, &mut cdp);
            cdp.close();
            Ok(json!({ "profile": profile, "sessionId": session_id, "engine": "chromium", "url": info["url"], "title": info["title"] }))
        }
        "page.click" => {
            let reference = params.get("ref").and_then(Value::as_str).unwrap_or("");
            if reference.is_empty() {
                return Err(LensError::usage("usage", "page.click requires a ref."));
            }
            let (session_id, endpoint, target_id, engine) = active_page_for_target(state, params)?;
            let selector = resolve_ref_selector(state, &session_id, reference)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            if engine == "lite" {
                let result = cdp
                    .send("LP.click", json!({ "selector": selector }), Some(&page_session))
                    .map_err(|err| map_lite_action_error(err, "page.click"))?;
                cdp.close();
                return Ok(json!({ "sessionId": session_id, "engine": "lite", "ref": reference, "clicked": result["clicked"] }));
            }
            let (rules, dialog_policy) = session_cdp_options(state, &session_id);
            apply_session_cdp_options(&mut cdp, &page_session, &rules, &dialog_policy)?;
            let result = crate::page::click_selector(&mut cdp, &page_session, &selector)?;
            record_dialog_events(state, &session_id, &mut cdp);
            cdp.close();
            Ok(json!({ "sessionId": session_id, "ref": reference, "clicked": result["clicked"] }))
        }
        "page.dblclick" => {
            let reference = params.get("ref").and_then(Value::as_str).unwrap_or("");
            if reference.is_empty() {
                return Err(LensError::usage("usage", "page.dblclick requires a ref."));
            }
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.dblclick")?;
            let selector = resolve_ref_selector(state, &session_id, reference)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let result = crate::page::dblclick_selector(&mut cdp, &page_session, &selector)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "ref": reference, "doubleClicked": result["doubleClicked"] }))
        }
        "page.fill" => {
            let reference = params.get("ref").and_then(Value::as_str).unwrap_or("");
            let value = params.get("value").and_then(Value::as_str).unwrap_or("");
            if reference.is_empty() {
                return Err(LensError::usage("usage", "page.fill requires a ref."));
            }
            let (session_id, endpoint, target_id, engine) = active_page_for_target(state, params)?;
            let selector = resolve_ref_selector(state, &session_id, reference)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            if engine == "lite" {
                cdp.send("LP.fill", json!({ "selector": selector, "value": value }), Some(&page_session))
                    .map_err(|err| map_lite_action_error(err, "page.fill"))?;
                cdp.close();
                return Ok(json!({ "sessionId": session_id, "engine": "lite", "ref": reference, "filled": true }));
            }
            crate::page::fill_selector(&mut cdp, &page_session, &selector, value)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "ref": reference, "filled": true }))
        }
        "page.type" => {
            let reference = params.get("ref").and_then(Value::as_str).unwrap_or("");
            let text = params.get("text").and_then(Value::as_str).unwrap_or("");
            if reference.is_empty() {
                return Err(LensError::usage("usage", "page.type requires a ref."));
            }
            let (session_id, endpoint, target_id, engine) = active_page_for_target(state, params)?;
            let selector = resolve_ref_selector(state, &session_id, reference)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            if engine == "lite" {
                let result = cdp
                    .send("LP.type", json!({ "selector": selector, "text": text }), Some(&page_session))
                    .map_err(|err| map_lite_action_error(err, "page.type"))?;
                cdp.close();
                return Ok(json!({ "sessionId": session_id, "engine": "lite", "ref": reference, "typed": result["value"] }));
            }
            let result = crate::page::type_selector(&mut cdp, &page_session, &selector, text)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "ref": reference, "typed": result["typed"] }))
        }
        "page.focus" => {
            let reference = params.get("ref").and_then(Value::as_str).unwrap_or("");
            if reference.is_empty() {
                return Err(LensError::usage("usage", "page.focus requires a ref."));
            }
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.focus")?;
            let selector = resolve_ref_selector(state, &session_id, reference)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let result = crate::page::focus_selector(&mut cdp, &page_session, &selector)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "ref": reference, "focused": result["focused"], "active": result["active"] }))
        }
        "page.press" => {
            let key = params.get("key").and_then(Value::as_str).unwrap_or("");
            if key.is_empty() {
                return Err(LensError::usage("usage", "page.press requires a key."));
            }
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.press")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            crate::page::press_key(&mut cdp, &page_session, key)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "pressed": key }))
        }
        "page.keyboard" => {
            let combo = params.get("combo").and_then(Value::as_str).unwrap_or("");
            if combo.is_empty() {
                return Err(LensError::usage("usage", "page.keyboard requires a key or chord."));
            }
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.keyboard")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let result = crate::page::keyboard_combo(&mut cdp, &page_session, combo)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "keyboard": result["keyboard"], "key": result["key"], "modifiers": result["modifiers"] }))
        }
        "page.scroll" => {
            let direction = params.get("direction").and_then(Value::as_str).unwrap_or("down");
            let amount = params.get("amount").and_then(Value::as_f64);
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.scroll")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let result = crate::page::scroll(&mut cdp, &page_session, direction, amount)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "direction": direction, "y": result["y"] }))
        }
        "page.hover" => {
            let reference = params.get("ref").and_then(Value::as_str).unwrap_or("");
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.hover")?;
            let selector = resolve_ref_selector(state, &session_id, reference)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            crate::page::hover_selector(&mut cdp, &page_session, &selector)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "ref": reference, "hovered": true }))
        }
        "page.select" => {
            let reference = params.get("ref").and_then(Value::as_str).unwrap_or("");
            let value = params.get("value").and_then(Value::as_str).unwrap_or("");
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.select")?;
            let selector = resolve_ref_selector(state, &session_id, reference)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let result = crate::page::select_option(&mut cdp, &page_session, &selector, value)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "ref": reference, "selected": result["selected"] }))
        }
        "page.check" | "page.uncheck" => {
            let reference = params.get("ref").and_then(Value::as_str).unwrap_or("");
            let checked = method == "page.check";
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, method)?;
            let selector = resolve_ref_selector(state, &session_id, reference)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let result = crate::page::set_checked(&mut cdp, &page_session, &selector, checked)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "ref": reference, "checked": result["checked"] }))
        }
        "page.drag" => {
            let from_ref = params.get("from").and_then(Value::as_str).unwrap_or("");
            let to_ref = params.get("to").and_then(Value::as_str).unwrap_or("");
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.drag")?;
            let from_selector = resolve_ref_selector(state, &session_id, from_ref)?;
            let to_selector = resolve_ref_selector(state, &session_id, to_ref)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            crate::page::drag_selectors(&mut cdp, &page_session, &from_selector, &to_selector)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "from": from_ref, "to": to_ref, "dragged": true }))
        }
        "page.mouse" => {
            let x = params.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y = params.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.mouse")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            crate::page::click_coords(&mut cdp, &page_session, x, y)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "clicked": true, "x": x, "y": y }))
        }
        "page.upload" => {
            let reference = params.get("ref").and_then(Value::as_str).unwrap_or("");
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.upload")?;
            let selector = resolve_ref_selector(state, &session_id, reference)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            crate::page::upload_file(&mut cdp, &page_session, &selector, path)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "ref": reference, "uploaded": true }))
        }
        "page.screenshot" | "page.pdf" => {
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            if path.is_empty() {
                return Err(LensError::usage("usage", format!("{method} requires a path.")));
            }
            let (session_id, endpoint, target_id, engine) = active_page_for_target(state, params)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            if engine == "lite" {
                let method_name = if method == "page.screenshot" { "Page.captureScreenshot" } else { "Page.printToPDF" };
                let result = cdp
                    .send(method_name, json!({ "format": "png" }), Some(&page_session))
                    .map_err(|err| map_lite_action_error(err, method))?;
                cdp.close();
                let data = result.get("data").and_then(Value::as_str).unwrap_or("");
                let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data)
                    .map_err(|err| LensError::failure("capture_failed", format!("Invalid capture data: {err}")))?;
                let target_path = std::path::Path::new(path);
                if let Some(parent) = target_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        std::fs::create_dir_all(parent)?;
                    }
                }
                std::fs::write(target_path, &bytes)?;
                return Ok(json!({
                    "sessionId": session_id,
                    "engine": "lite",
                    "file": path,
                    "bytes": bytes.len(),
                    "redacted": result.get("redacted").and_then(Value::as_u64).unwrap_or(0),
                }));
            }
            if engine != "chromium" {
                return Err(LensError::new(
                    "unsupported_capability",
                    format!("Engine \"{engine}\" does not support {method}."),
                    crate::error::EXIT_UNSUPPORTED,
                ));
            }
            let redacted = crate::page::apply_capture_redaction(&mut cdp, &page_session).unwrap_or(0);
            let result = if method == "page.screenshot" {
                crate::page::screenshot(&mut cdp, &page_session, path)
            } else {
                crate::page::pdf(&mut cdp, &page_session, path)
            };
            crate::page::clear_capture_redaction(&mut cdp, &page_session);
            let result = result?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "file": result["file"], "bytes": result["bytes"], "redacted": redacted }))
        }
        "page.route" => {
            let pattern = params.get("pattern").and_then(Value::as_str).unwrap_or("*").to_string();
            let action = params.get("action").and_then(Value::as_str).unwrap_or("block").to_string();
            if action != "block" && action != "mock" && action != "continue" {
                return Err(LensError::usage("usage", "Route action must be block, mock, or continue."));
            }
            let (session_id, _endpoint, _target_id) = chromium_page_for_target(state, params, "page.route")?;
            let mut rule = json!({ "pattern": pattern, "action": action });
            if action == "mock" {
                rule["status"] = json!(params.get("status").and_then(Value::as_u64).unwrap_or(200));
                rule["body"] = json!(params.get("body").and_then(Value::as_str).unwrap_or(""));
                if let Some(headers) = params.get("headers") {
                    rule["headers"] = headers.clone();
                }
            }
            let mut guard = state.lock().unwrap();
            let active = guard
                .active
                .get_mut(&session_id)
                .ok_or_else(|| LensError::failure("browser_not_running", "Session is not running."))?;
            if let Some(existing) = active
                .network_rules
                .iter_mut()
                .find(|item| item.get("pattern").and_then(Value::as_str) == rule["pattern"].as_str())
            {
                *existing = rule;
            } else {
                active.network_rules.push(rule);
            }
            Ok(json!({ "sessionId": session_id, "routes": active.network_rules }))
        }
        "page.unroute" => {
            let pattern = params.get("pattern").and_then(Value::as_str);
            let (session_id, _endpoint, _target_id) = chromium_page_for_target(state, params, "page.unroute")?;
            let mut guard = state.lock().unwrap();
            let active = guard
                .active
                .get_mut(&session_id)
                .ok_or_else(|| LensError::failure("browser_not_running", "Session is not running."))?;
            match pattern {
                Some(pattern) => active
                    .network_rules
                    .retain(|item| item.get("pattern").and_then(Value::as_str) != Some(pattern)),
                None => active.network_rules.clear(),
            }
            Ok(json!({ "sessionId": session_id, "routes": active.network_rules }))
        }
        "page.routes" => {
            let (session_id, _endpoint, _target_id) = chromium_page_for_target(state, params, "page.routes")?;
            let guard = state.lock().unwrap();
            let routes = guard
                .active
                .get(&session_id)
                .map(|active| active.network_rules.clone())
                .unwrap_or_default();
            Ok(json!({ "sessionId": session_id, "routes": routes }))
        }
        "page.dialog-policy" => {
            let action = params.get("action").and_then(Value::as_str).unwrap_or("");
            let policy = match action {
                "accept" => Some(json!({ "accept": true, "promptText": params.get("promptText").cloned().unwrap_or(Value::Null) })),
                "dismiss" => Some(json!({ "accept": false })),
                "clear" => None,
                _ => return Err(LensError::usage("usage", "Dialog policy action must be accept, dismiss, or clear.")),
            };
            let (session_id, _endpoint, _target_id) = chromium_page_for_target(state, params, "page.dialog-policy")?;
            let mut guard = state.lock().unwrap();
            if let Some(active) = guard.active.get_mut(&session_id) {
                active.dialog_policy = policy.clone();
            }
            Ok(json!({ "sessionId": session_id, "policy": policy }))
        }
        "page.dialogs" => {
            let (session_id, _endpoint, _target_id) = chromium_page_for_target(state, params, "page.dialogs")?;
            let mut guard = state.lock().unwrap();
            let active = guard
                .active
                .get_mut(&session_id)
                .ok_or_else(|| LensError::failure("browser_not_running", "Session is not running."))?;
            let dialogs = std::mem::take(&mut active.dialogs);
            Ok(json!({ "sessionId": session_id, "dialogs": dialogs }))
        }
        "page.locate" => {
            let kind = params.get("kind").and_then(Value::as_str).unwrap_or("").to_lowercase();
            let value = params.get("value").and_then(Value::as_str).unwrap_or("");
            if !matches!(kind.as_str(), "role" | "text" | "label" | "css" | "xpath") {
                return Err(LensError::usage("usage", "Locator kind must be role, text, label, css, or xpath."));
            }
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.locate")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let script = r#"(() => {
  const kind = __KIND__;
  const value = __VALUE__;
  const roleOf = (el) => {
    const explicit = el.getAttribute('role');
    if (explicit) return explicit.trim().toLowerCase();
    const tag = el.tagName;
    if (tag === 'BUTTON') return 'button';
    if (tag === 'A' && el.hasAttribute('href')) return 'link';
    if (tag === 'TEXTAREA') return 'textbox';
    if (tag === 'SELECT') return 'combobox';
    if (tag === 'INPUT') {
      const type = (el.getAttribute('type') || 'text').toLowerCase();
      if (type === 'checkbox') return 'checkbox';
      if (type === 'radio') return 'radio';
      if (type === 'submit' || type === 'button') return 'button';
      if (type === 'hidden') return '';
      return 'textbox';
    }
    if (/^H[1-6]$/.test(tag)) return 'heading';
    if (tag === 'IMG' && el.hasAttribute('alt')) return 'img';
    return '';
  };
  const labelOf = (el) => (el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.innerText || el.textContent || el.value || '').trim().replace(/\s+/g, ' ');
  const isVisible = (el) => {
    const style = getComputedStyle(el);
    const rect = el.getBoundingClientRect();
    return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 0 && rect.height > 0;
  };
  const selectorFor = (el) => {
    if (el.id) return '#' + CSS.escape(el.id);
    const path = [];
    let node = el;
    while (node && node.nodeType === 1 && node !== document.documentElement) {
      const tag = node.tagName.toLowerCase();
      const parent = node.parentElement;
      if (!parent) break;
      if (parent.id) { path.unshift('#' + CSS.escape(parent.id)); break; }
      const siblings = Array.from(parent.children).filter(child => child.tagName === node.tagName);
      path.unshift(tag + ':nth-of-type(' + (siblings.indexOf(node) + 1) + ')');
      node = parent;
    }
    return path.join(' > ') || el.tagName.toLowerCase();
  };
  let elements = [];
  if (kind === 'css') elements = Array.from(document.querySelectorAll(value));
  else if (kind === 'xpath') {
    const result = document.evaluate(value, document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
    for (let index = 0; index < result.snapshotLength; index += 1) {
      const node = result.snapshotItem(index);
      if (node && node.nodeType === 1) elements.push(node);
    }
  } else if (kind === 'role') {
    const wanted = value.trim().toLowerCase();
    elements = Array.from(document.querySelectorAll('*')).filter(el => roleOf(el) === wanted && isVisible(el));
  } else if (kind === 'text') {
    const wanted = value.trim().toLowerCase();
    elements = Array.from(document.querySelectorAll('body *')).filter(el => {
      if (!isVisible(el)) return false;
      const name = labelOf(el).toLowerCase();
      if (!name.includes(wanted)) return false;
      return !Array.from(el.children).some(child => isVisible(child) && labelOf(child).toLowerCase().includes(wanted));
    });
  } else if (kind === 'label') {
    const wanted = value.trim().toLowerCase();
    elements = Array.from(document.querySelectorAll('label'))
      .filter(label => labelOf(label).toLowerCase().includes(wanted))
      .map(label => label.control)
      .filter(Boolean);
  }
  return JSON.stringify(elements.slice(0, 50).map(el => ({
    selector: selectorFor(el),
    tag: el.tagName.toLowerCase(),
    role: roleOf(el),
    name: labelOf(el).slice(0, 160),
  })));
})()"#;
            let script = script
                .replace("__KIND__", &serde_json::to_string(&kind).unwrap_or_else(|_| String::from("\"\"")))
                .replace("__VALUE__", &serde_json::to_string(value).unwrap_or_else(|_| String::from("\"\"")));
            let raw = cdp.evaluate(&page_session, &script)?;
            cdp.close();
            let matches: Vec<Value> = serde_json::from_str(raw.as_str().unwrap_or("[]")).unwrap_or_default();
            let mut guard = state.lock().unwrap();
            let active = guard
                .active
                .get_mut(&session_id)
                .ok_or_else(|| LensError::failure("browser_not_running", "Session is not running."))?;
            if !active.refs.is_object() {
                active.refs = json!({});
            }
            let mut indexed = Vec::new();
            let mut next_index = 1u64;
            for matched in matches.into_iter() {
                let reference = loop {
                    let candidate = format!("l{next_index}");
                    next_index += 1;
                    let exists = active
                        .refs
                        .as_object()
                        .map(|object| object.contains_key(&candidate))
                        .unwrap_or(false);
                    if !exists {
                        break candidate;
                    }
                };
                if let Some(object) = active.refs.as_object_mut() {
                    object.insert(reference.clone(), matched.clone());
                }
                let mut item = matched;
                item["ref"] = json!(reference);
                indexed.push(item);
            }
            Ok(json!({
                "sessionId": session_id,
                "kind": kind,
                "value": crate::redaction::redact_text(value),
                "count": indexed.len(),
                "matches": indexed,
            }))
        }
        "page.is" => {
            let reference = params.get("ref").and_then(Value::as_str).unwrap_or("");
            let state_name = params.get("state").and_then(Value::as_str).unwrap_or("visible").to_lowercase();
            if reference.is_empty() {
                return Err(LensError::usage("usage", "page.is requires a ref."));
            }
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.is")?;
            let selector = resolve_ref_selector(state, &session_id, reference)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let script = format!(
                r#"(() => {{
  const el = document.querySelector({selector});
  if (!el) return JSON.stringify({{ ok: false, reason: 'missing' }});
  const state = {state_name};
  const style = getComputedStyle(el);
  const rect = el.getBoundingClientRect();
  const visible = style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 0 && rect.height > 0;
  const enabled = !el.disabled && el.getAttribute('aria-disabled') !== 'true';
  const checked = Boolean(el.checked) || el.getAttribute('aria-checked') === 'true';
  const editable = !el.disabled && !el.readOnly && (['INPUT','TEXTAREA','SELECT'].includes(el.tagName) || el.isContentEditable);
  const states = {{
    visible,
    hidden: !visible,
    enabled,
    disabled: !enabled,
    checked,
    focused: document.activeElement === el,
    attached: el.isConnected,
    editable,
  }};
  if (!(state in states)) return JSON.stringify({{ ok: false, reason: 'unknown_state', states: Object.keys(states) }});
  return JSON.stringify({{ ok: true, value: states[state] }});
}})()"#,
                selector = serde_json::to_string(&selector).unwrap_or_else(|_| String::from("\"\"")),
                state_name = serde_json::to_string(&state_name).unwrap_or_else(|_| String::from("\"\""))
            );
            let raw = cdp.evaluate(&page_session, &script)?;
            cdp.close();
            let parsed: Value = serde_json::from_str(raw.as_str().unwrap_or("{}")).unwrap_or(json!({ "ok": false, "reason": "invalid" }));
            if parsed.get("ok").and_then(Value::as_bool) != Some(true) {
                let reason = parsed.get("reason").and_then(Value::as_str).unwrap_or("unknown");
                let code = match reason {
                    "missing" => "stale_ref",
                    "unknown_state" => "usage",
                    _ => "is_failed",
                };
                let message = if reason == "unknown_state" {
                    "Unknown state. Use visible, hidden, enabled, disabled, checked, focused, attached, or editable.".to_string()
                } else if reason == "missing" {
                    "Reference is stale or missing. Take a fresh page.inspect snapshot.".to_string()
                } else {
                    format!("Cannot read element state: {reason}")
                };
                return Err(LensError::new(code, message, if code == "usage" { crate::error::EXIT_USAGE } else { EXIT_FAILURE }));
            }
            Ok(json!({
                "sessionId": session_id,
                "ref": reference,
                "state": state_name,
                "value": parsed["value"],
            }))
        }
        "page.clipboard.write" => {
            let text = params.get("text").and_then(Value::as_str).unwrap_or("");
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.clipboard.write")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let _ = cdp.send(
                "Browser.grantPermissions",
                json!({ "permissions": ["clipboardReadWrite", "clipboardSanitizedWrite"] }),
                None,
            );
            let expression = format!(
                "(async () => {{ await navigator.clipboard.writeText({}); return true; }})()",
                serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string())
            );
            let written = cdp.evaluate(&page_session, &expression)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "written": written }))
        }
        "page.clipboard.read" => {
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.clipboard.read")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let _ = cdp.send(
                "Browser.grantPermissions",
                json!({ "permissions": ["clipboardReadWrite", "clipboardSanitizedWrite"] }),
                None,
            );
            let text = cdp.evaluate(&page_session, "(async () => await navigator.clipboard.readText())()")?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "text": text }))
        }
        "page.pushstate" => {
            let url = params.get("url").and_then(Value::as_str).unwrap_or("");
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.pushstate")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let expression = format!(
                "(() => {{ history.pushState({{}}, '', {}); return location.href; }})()",
                serde_json::to_string(url).unwrap_or_else(|_| "\"\"".to_string())
            );
            let href = cdp.evaluate(&page_session, &expression)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "url": href }))
        }
        "page.download" => {
            let reference = params.get("ref").and_then(Value::as_str).unwrap_or("");
            let dir = params.get("dir").and_then(Value::as_str).unwrap_or("");
            let timeout_ms = params.get("timeoutMs").and_then(Value::as_u64).unwrap_or(8000);
            if reference.is_empty() || dir.is_empty() {
                return Err(LensError::usage("usage", "page.download requires ref and dir."));
            }
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.download")?;
            let selector = resolve_ref_selector(state, &session_id, reference)?;
            std::fs::create_dir_all(dir)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            cdp.send(
                "Page.setDownloadBehavior",
                json!({ "behavior": "allow", "downloadPath": dir }),
                Some(&page_session),
            )
            .or_else(|_| {
                cdp.send("Browser.setDownloadBehavior", json!({ "behavior": "allow", "downloadPath": dir }), None)
            })?;
            crate::page::click_selector(&mut cdp, &page_session, &selector)?;
            let started = Instant::now();
            let mut found: Option<(std::path::PathBuf, u64)> = None;
            while started.elapsed() < Duration::from_millis(timeout_ms) {
                if let Ok(entries) = std::fs::read_dir(dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        let name = path.file_name().and_then(|value| value.to_str()).unwrap_or("").to_string();
                        if name.ends_with(".crdownload") || name == ".DS_Store" {
                            continue;
                        }
                        if path.is_file() {
                            let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
                            if size > 0 {
                                found = Some((path, size));
                                break;
                            }
                        }
                    }
                }
                if found.is_some() {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
            cdp.close();
            match found {
                Some((path, bytes)) => Ok(json!({
                    "sessionId": session_id,
                    "file": path.display().to_string(),
                    "name": path.file_name().and_then(|value| value.to_str()).unwrap_or(""),
                    "bytes": bytes,
                    "downloaded": true,
                })),
                None => Err(LensError::new(
                    "download_timeout",
                    "Timed out waiting for the download file to appear.",
                    crate::error::EXIT_TIMEOUT,
                )),
            }
        }
        "page.frames" => {
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.frames")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let frames = crate::page::list_frames(&mut cdp, &page_session)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "frames": frames }))
        }
        "page.frame-text" => {
            let frame_ref = params.get("frame").and_then(Value::as_str).unwrap_or("");
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.frame-text")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let text = crate::page::frame_evaluate(&mut cdp, &page_session, frame_ref, "document.body ? document.body.innerText : ''")?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "frame": frame_ref, "text": text }))
        }
        "page.frame-eval" => {
            let frame_ref = params.get("frame").and_then(Value::as_str).unwrap_or("");
            let expression = params.get("expression").and_then(Value::as_str).unwrap_or("");
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.frame-eval")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let value = crate::page::frame_evaluate(&mut cdp, &page_session, frame_ref, expression)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "frame": frame_ref, "value": value }))
        }
        "page.wait-network" => {
            let pattern = params.get("pattern").and_then(Value::as_str).unwrap_or("*");
            let timeout_ms = params.get("timeoutMs").and_then(Value::as_u64).unwrap_or(10_000);
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.wait-network")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let result = crate::page::wait_for_network(&mut cdp, &page_session, pattern, timeout_ms)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "pattern": pattern, "matched": result["matched"], "url": result["url"], "waitedMs": result["waitedMs"] }))
        }
        "page.record" => {
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            if path.is_empty() {
                return Err(LensError::usage("usage", "page.record requires a file path."));
            }
            let duration_ms = params.get("durationMs").and_then(Value::as_u64).unwrap_or(800).clamp(100, 10_000);
            let max_width = params.get("maxWidth").and_then(Value::as_u64).unwrap_or(480).clamp(160, 1280) as u32;
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.record")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let _ = cdp.take_events();
            cdp.send(
                "Page.startScreencast",
                json!({ "format": "png", "maxWidth": max_width, "everyNthFrame": 1 }),
                Some(&page_session),
            )?;
            let mut frames: Vec<Vec<u8>> = Vec::new();
            let started = Instant::now();
            let drain = |cdp: &mut crate::cdp::CdpClient, frames: &mut Vec<Vec<u8>>| {
                let events = cdp.take_events();
                for event in events {
                    if event.get("method").and_then(Value::as_str) == Some("Page.screencastFrame") {
                        let params = event.get("params").cloned().unwrap_or(Value::Null);
                        if let Some(data) = params.get("data").and_then(Value::as_str) {
                            if let Ok(bytes) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data) {
                                frames.push(bytes);
                            }
                        }
                        if let Some(frame_session) = params.get("sessionId").cloned() {
                            let _ = cdp.send(
                                "Page.screencastFrameAck",
                                json!({ "sessionId": frame_session }),
                                Some(&page_session),
                            );
                        }
                    }
                }
            };
            while started.elapsed() < Duration::from_millis(duration_ms) {
                let _ = cdp.evaluate(&page_session, "0");
                drain(&mut cdp, &mut frames);
                thread::sleep(Duration::from_millis(40));
            }
            let _ = cdp.send("Page.stopScreencast", json!({}), Some(&page_session));
            let _ = cdp.evaluate(&page_session, "0");
            drain(&mut cdp, &mut frames);
            if frames.is_empty() {
                let shot = cdp.send("Page.captureScreenshot", json!({ "format": "png" }), Some(&page_session))?;
                if let Some(data) = shot.get("data").and_then(Value::as_str) {
                    if let Ok(bytes) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data) {
                        frames.push(bytes);
                    }
                }
            }
            cdp.close();
            let delay_ms = if frames.len() > 1 {
                ((duration_ms as usize / frames.len()).clamp(20, 2000)) as u16
            } else {
                duration_ms as u16
            };
            let (bytes, encoded_frames, width, height) = crate::gif::encode_animated_gif(&frames, delay_ms, max_width)?;
            if let Some(parent) = std::path::Path::new(path).parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            std::fs::write(path, &bytes)?;
            Ok(json!({
                "sessionId": session_id,
                "file": path,
                "bytes": bytes.len(),
                "frames": encoded_frames,
                "capturedFrames": frames.len(),
                "width": width,
                "height": height,
                "durationMs": duration_ms,
                "format": "gif",
                "playable": true,
            }))
        }
        "page.frame" => {
            let quality = params.get("quality").and_then(Value::as_u64).unwrap_or(60).clamp(20, 100);
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.frame")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let shot = cdp.send(
                "Page.captureScreenshot",
                json!({ "format": "jpeg", "quality": quality }),
                Some(&page_session),
            )?;
            let data = shot.get("data").and_then(Value::as_str).unwrap_or("");
            let title = cdp.evaluate(&page_session, "document.title")?;
            let url = cdp.evaluate(&page_session, "location.href")?;
            cdp.close();
            if data.is_empty() {
                return Err(LensError::failure("capture_failed", "Frame capture returned no data."));
            }
            Ok(json!({
                "sessionId": session_id,
                "mime": "image/jpeg",
                "imageBase64": data,
                "title": crate::redaction::redact_text(title.as_str().unwrap_or("")),
                "url": crate::redaction::redact_url(url.as_str().unwrap_or("")),
                "capturedAt": now_rfc3339(),
            }))
        }
        "page.trace" => {
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            if path.is_empty() {
                return Err(LensError::usage("usage", "page.trace requires a file path."));
            }
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.trace")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let _ = cdp.take_events();
            cdp.send(
                "Tracing.start",
                json!({
                    "categories": "devtools.timeline,blink.user_timing,loading,network",
                    "transferMode": "ReportEvents"
                }),
                None,
            )?;
            let _ = cdp.evaluate(&page_session, "performance.now(); new Promise(resolve => setTimeout(() => resolve(performance.now()), 150))")?;
            let end_result = cdp.send("Tracing.end", json!({}), None)?;
            let mut trace_events: Vec<Value> = Vec::new();
            if let Some(items) = end_result.get("traceEvents").and_then(Value::as_array) {
                trace_events.extend(items.iter().cloned());
            }
            let started = Instant::now();
            let mut completed = false;
            while started.elapsed() < Duration::from_millis(2500) {
                let _ = cdp.evaluate(&page_session, "0");
                let events = cdp.take_events();
                for event in events {
                    match event.get("method").and_then(Value::as_str) {
                        Some("Tracing.dataCollected") => {
                            if let Some(items) = event.get("params").and_then(|p| p.get("value")).and_then(Value::as_array) {
                                trace_events.extend(items.iter().cloned());
                            }
                        }
                        Some("Tracing.tracingComplete") => completed = true,
                        _ => {}
                    }
                }
                if completed || (!trace_events.is_empty() && started.elapsed() > Duration::from_millis(300)) {
                    break;
                }
                thread::sleep(Duration::from_millis(40));
            }
            let redacted: Vec<Value> = trace_events.iter().map(crate::redaction::redact_json).collect();
            let document = json!({ "traceEvents": redacted });
            let bytes = serde_json::to_vec_pretty(&document).map_err(|err| LensError::failure("trace_error", err.to_string()))?;
            if let Some(parent) = std::path::Path::new(path).parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            std::fs::write(path, &bytes)?;
            cdp.close();
            Ok(json!({
                "sessionId": session_id,
                "file": path,
                "bytes": bytes.len(),
                "events": redacted.len(),
                "redacted": true,
            }))
        }
        "page.profiler" => {
            let path = params.get("path").and_then(Value::as_str).unwrap_or("");
            if path.is_empty() {
                return Err(LensError::usage("usage", "page.profiler requires a file path."));
            }
            let duration_ms = params.get("durationMs").and_then(Value::as_u64).unwrap_or(400).clamp(50, 5000);
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.profiler")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            cdp.send("Profiler.enable", json!({}), Some(&page_session))?;
            cdp.send("Profiler.start", json!({}), Some(&page_session))?;
            let expression = format!(
                "(() => {{ const end = performance.now() + {duration_ms}; let x = 0; while (performance.now() < end) {{ x += Math.sqrt(x + 1); }} return x; }})()"
            );
            let _ = cdp.evaluate(&page_session, &expression)?;
            let stopped = cdp.send("Profiler.stop", json!({}), Some(&page_session))?;
            let raw_profile = stopped.get("profile").cloned().unwrap_or(Value::Null);
            let profile = crate::redaction::redact_json(&raw_profile);
            let nodes = profile.get("nodes").and_then(Value::as_array).map(|items| items.len()).unwrap_or(0);
            let samples = profile.get("samples").and_then(Value::as_array).map(|items| items.len()).unwrap_or(0);
            let bytes = serde_json::to_vec_pretty(&profile).map_err(|err| LensError::failure("profiler_error", err.to_string()))?;
            if let Some(parent) = std::path::Path::new(path).parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            std::fs::write(path, &bytes)?;
            cdp.close();
            Ok(json!({
                "sessionId": session_id,
                "file": path,
                "bytes": bytes.len(),
                "nodes": nodes,
                "samples": samples,
                "redacted": true,
            }))
        }
        "page.vitals" => {
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.vitals")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let expression = r#"JSON.stringify((() => {
  const nav = performance.getEntriesByType('navigation')[0] || {};
  const paint = performance.getEntriesByType('paint');
  const fp = paint.find(entry => entry.name === 'first-paint');
  const fcp = paint.find(entry => entry.name === 'first-contentful-paint');
  return {
    url: location.href,
    title: document.title,
    responseStartMs: nav.responseStart ?? null,
    domContentLoadedMs: nav.domContentLoadedEventEnd ?? null,
    loadMs: nav.loadEventEnd ?? null,
    firstPaintMs: fp ? fp.startTime : null,
    firstContentfulPaintMs: fcp ? fcp.startTime : null,
    resourceCount: performance.getEntriesByType('resource').length,
  };
})())"#;
            let raw = cdp.evaluate(&page_session, expression)?;
            let mut vitals: Value = serde_json::from_str(raw.as_str().unwrap_or("{}")).unwrap_or(json!({}));
            if let Some(url) = vitals.get("url").and_then(Value::as_str) {
                vitals["url"] = json!(crate::redaction::redact_url(url));
            }
            let _ = cdp.send("Performance.enable", json!({}), Some(&page_session));
            let mut metrics = serde_json::Map::new();
            if let Ok(value) = cdp.send("Performance.getMetrics", json!({}), Some(&page_session)) {
                if let Some(items) = value.get("metrics").and_then(Value::as_array) {
                    for metric in items {
                        if let (Some(name), Some(metric_value)) = (metric.get("name").and_then(Value::as_str), metric.get("value")) {
                            if matches!(name, "JSHeapUsedSize" | "JSHeapTotalSize" | "Nodes" | "Documents" | "LayoutCount" | "TaskDuration") {
                                metrics.insert(name.to_string(), metric_value.clone());
                            }
                        }
                    }
                }
            }
            cdp.close();
            Ok(json!({ "sessionId": session_id, "vitals": vitals, "metrics": metrics, "redacted": true }))
        }
        "page.a11y" => {
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.a11y")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let _ = cdp.send("Accessibility.enable", json!({}), Some(&page_session));
            let tree = cdp.send("Accessibility.getFullAXTree", json!({}), Some(&page_session))?;
            let mut role_counts = serde_json::Map::new();
            let mut issues = Vec::new();
            let nodes = tree.get("nodes").and_then(Value::as_array).cloned().unwrap_or_default();
            for node in &nodes {
                if node.get("ignored").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                let role = node
                    .get("role")
                    .and_then(|role| role.get("value"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                let name = node
                    .get("name")
                    .and_then(|name| name.get("value"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let count = role_counts.get(&role).and_then(Value::as_u64).unwrap_or(0) + 1;
                role_counts.insert(role.clone(), json!(count));
                if name.trim().is_empty() && matches!(role.as_str(), "button" | "link" | "image" | "img" | "textbox" | "checkbox" | "radio" | "combobox") {
                    issues.push(json!({
                        "nodeId": node.get("nodeId").cloned().unwrap_or(Value::Null),
                        "role": role,
                        "reason": "missing-accessible-name",
                    }));
                }
            }
            cdp.close();
            Ok(json!({
                "sessionId": session_id,
                "nodeCount": nodes.len(),
                "roles": role_counts,
                "issues": issues,
                "redacted": true,
            }))
        }
        "page.highlight" => {
            let reference = params.get("ref").and_then(Value::as_str).unwrap_or("");
            if reference.is_empty() {
                return Err(LensError::usage("usage", "page.highlight requires a ref."));
            }
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.highlight")?;
            let selector = resolve_ref_selector(state, &session_id, reference)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let _ = cdp.send("DOM.enable", json!({}), Some(&page_session));
            cdp.send("Overlay.enable", json!({}), Some(&page_session))?;
            let document = cdp.send("DOM.getDocument", json!({ "depth": 0 }), Some(&page_session))?;
            let root_id = document
                .get("root")
                .and_then(|root| root.get("nodeId"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let queried = cdp.send(
                "DOM.querySelector",
                json!({ "nodeId": root_id, "selector": selector }),
                Some(&page_session),
            )?;
            let node_id = queried.get("nodeId").and_then(Value::as_i64).unwrap_or(0);
            if node_id == 0 {
                cdp.close();
                return Err(LensError::failure("highlight_failed", "Could not locate element to highlight."));
            }
            cdp.send(
                "Overlay.highlightNode",
                json!({
                    "nodeId": node_id,
                    "highlightConfig": {
                        "showInfo": true,
                        "contentColor": { "r": 111, "g": 168, "b": 220, "a": 0.66 },
                        "borderColor": { "r": 255, "g": 0, "b": 0, "a": 0.8 },
                    }
                }),
                Some(&page_session),
            )?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "ref": reference, "highlighted": true, "nodeId": node_id }))
        }
        "page.react" => {
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.react")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let script = r#"(() => {
  const roots = [];
  const seen = new Set();
  const summarize = (fiber, depth) => {
    if (!fiber || depth > 12 || seen.has(fiber)) return null;
    seen.add(fiber);
    let type = fiber.type;
    let name = typeof type === 'string' ? type : (type && (type.displayName || type.name)) || (fiber.tag === 3 ? 'Text' : fiber.tag === 5 ? 'HostComponent' : 'Unknown');
    let props = '';
    if (fiber.memoizedProps && typeof fiber.memoizedProps === 'object') {
      for (const key of ['id', 'className', 'children', 'text', 'title', 'name', 'value', 'token', 'secret', 'password']) {
        const value = fiber.memoizedProps[key];
        if (typeof value === 'string' || typeof value === 'number') props += (props ? ' ' : '') + key + '=' + value;
      }
    }
    const children = [];
    let child = fiber.child;
    while (child) {
      const summary = summarize(child, depth + 1);
      if (summary) children.push(summary);
      child = child.sibling;
    }
    return { name: String(name), props, children };
  };
  for (const el of document.querySelectorAll('*')) {
    for (const key of Object.keys(el)) {
      if (key.startsWith('__reactContainer$') || key.startsWith('__reactFiber$')) {
        let fiber = el[key];
        if (key.startsWith('__reactContainer$') && fiber && fiber.current) fiber = fiber.current;
        let top = fiber;
        while (top && top.return) top = top.return;
        if (top && !seen.has(top)) {
          const summary = summarize(top, 0);
          if (summary) roots.push(summary);
        }
      }
    }
  }
  return JSON.stringify({ available: roots.length > 0, rootCount: roots.length, tree: roots });
})()"#;
            let raw = cdp.evaluate(&page_session, script)?;
            let tree: Value = serde_json::from_str(raw.as_str().unwrap_or("{}")).unwrap_or(json!({ "available": false, "rootCount": 0, "tree": [] }));
            cdp.close();
            Ok(json!({ "sessionId": session_id, "react": crate::redaction::redact_json(&tree) }))
        }
        "page.errors" => {
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.errors")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let captured = crate::page::console_messages(&mut cdp, &page_session)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "errors": captured["errors"], "redacted": true }))
        }
        "page.eval" => {
            let expression = params.get("expression").and_then(Value::as_str).unwrap_or("");
            let (session_id, endpoint, target_id, engine) = active_page_for_target(state, params)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let value = if engine == "lite" {
                cdp.evaluate(&page_session, expression)?
            } else {
                let (_rules, dialog_policy) = session_cdp_options(state, &session_id);
                if dialog_policy.is_some() {
                    let _ = cdp.send("Page.enable", json!({}), Some(&page_session));
                }
                cdp.dialog_policy = dialog_policy;
                let value = crate::page::eval_json(&mut cdp, &page_session, expression)?;
                record_dialog_events(state, &session_id, &mut cdp);
                value
            };
            cdp.close();
            Ok(json!({ "sessionId": session_id, "engine": engine, "value": value }))
        }
        "page.storage.get" => {
            let key = params.get("key").and_then(Value::as_str).unwrap_or("");
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.storage.get")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let value = crate::page::storage_get(&mut cdp, &page_session, key)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "key": key, "value": value }))
        }
        "page.storage.set" => {
            let key = params.get("key").and_then(Value::as_str).unwrap_or("");
            let value = params.get("value").and_then(Value::as_str).unwrap_or("");
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.storage.set")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            crate::page::storage_set(&mut cdp, &page_session, key, value)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "key": key, "set": true }))
        }
        "page.cookies.get" => {
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.cookies.get")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let result = crate::page::cookies_get(&mut cdp, &page_session)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "cookies": result["cookies"] }))
        }
        "page.cookies.set" => {
            let cookie = params.get("cookie").and_then(Value::as_str).unwrap_or("");
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.cookies.set")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let result = crate::page::cookies_set(&mut cdp, &page_session, cookie)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "cookies": result["cookies"] }))
        }
        "page.wait" => {
            let selector = params.get("selector").and_then(Value::as_str).unwrap_or("");
            let timeout_ms = params.get("timeoutMs").and_then(Value::as_u64).unwrap_or(5000);
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.wait")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let result = crate::page::wait_for_selector(&mut cdp, &page_session, selector, timeout_ms)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "found": result["found"], "selector": selector }))
        }
        "page.wait-text" => {
            let text = params.get("text").and_then(Value::as_str).unwrap_or("");
            let timeout_ms = params.get("timeoutMs").and_then(Value::as_u64).unwrap_or(5000);
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.wait-text")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let result = crate::page::wait_for_text(&mut cdp, &page_session, text, timeout_ms)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "found": result["found"], "text": text }))
        }
        "page.network" => {
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.network")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let result = crate::page::network_requests(&mut cdp, &page_session)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "requests": result["requests"] }))
        }
        "page.diff" => {
            let path_a = params.get("a").and_then(Value::as_str).unwrap_or("");
            let path_b = params.get("b").and_then(Value::as_str).unwrap_or("");
            crate::page::image_diff(path_a, path_b)
        }
        "tab.list" => {
            let (session_id, endpoint, engine) = {
                let (session_id, endpoint, _target, engine) = active_page_for_target(state, params)?;
                (session_id, endpoint, engine)
            };
            let current = {
                let guard = state.lock().unwrap();
                guard.active.get(&session_id).and_then(|active| active.page_target_id.clone())
            };
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let result = cdp.send("Target.getTargets", json!({}), None)?;
            cdp.close();
            let mut tabs = Vec::new();
            if let Some(infos) = result.get("targetInfos").and_then(Value::as_array) {
                for info in infos {
                    if info.get("type").and_then(Value::as_str) == Some("page") {
                        let target_id = info.get("targetId").and_then(Value::as_str).unwrap_or("").to_string();
                        tabs.push(json!({
                            "targetId": target_id,
                            "url": info.get("url"),
                            "title": info.get("title"),
                            "current": current.as_deref() == Some(target_id.as_str()),
                        }));
                    }
                }
            }
            Ok(json!({ "sessionId": session_id, "engine": engine, "tabs": tabs }))
        }
        "tab.new" => {
            let url = params.get("url").and_then(Value::as_str).unwrap_or("about:blank");
            let (session_id, endpoint, engine) = {
                let (session_id, endpoint, _target, engine) = active_page_for_target(state, params)?;
                (session_id, endpoint, engine)
            };
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let created = cdp.send("Target.createTarget", json!({ "url": url }), None)?;
            cdp.close();
            let target_id = created
                .get("targetId")
                .and_then(Value::as_str)
                .ok_or_else(|| LensError::failure("cdp_error", "No targetId returned."))?
                .to_string();
            {
                let mut guard = state.lock().unwrap();
                if let Some(active) = guard.active.get_mut(&session_id) {
                    active.page_target_id = Some(target_id.clone());
                }
            }
            Ok(json!({ "sessionId": session_id, "engine": engine, "targetId": target_id, "url": url }))
        }
        "tab.switch" => {
            let target_id = params.get("targetId").and_then(Value::as_str).unwrap_or("");
            if target_id.is_empty() {
                return Err(LensError::usage("usage", "tab.switch requires a targetId."));
            }
            let (session_id, endpoint, engine) = {
                let (session_id, endpoint, _target, engine) = active_page_for_target(state, params)?;
                (session_id, endpoint, engine)
            };
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let targets = cdp.send("Target.getTargets", json!({}), None)?;
            cdp.close();
            let exists = targets
                .get("targetInfos")
                .and_then(Value::as_array)
                .map(|infos| {
                    infos.iter().any(|info| {
                        info.get("type").and_then(Value::as_str) == Some("page")
                            && info.get("targetId").and_then(Value::as_str) == Some(target_id)
                    })
                })
                .unwrap_or(false);
            if !exists {
                return Err(LensError::failure(
                    "tab_not_found",
                    format!("No page target with id {target_id}."),
                ));
            }
            {
                let mut guard = state.lock().unwrap();
                if let Some(active) = guard.active.get_mut(&session_id) {
                    active.page_target_id = Some(target_id.to_string());
                    active.refs = Value::Null;
                }
            }
            Ok(json!({ "sessionId": session_id, "engine": engine, "targetId": target_id, "current": true }))
        }
        "tab.close" => {
            let (session_id, endpoint, engine, current) = {
                let (session_id, endpoint, target, engine) = active_page_for_target(state, params)?;
                (session_id, endpoint, engine, target)
            };
            let target_id = params
                .get("targetId")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or(current);
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let closed = cdp.send("Target.closeTarget", json!({ "targetId": target_id }), None)?;
            cdp.close();
            let is_current = {
                let guard = state.lock().unwrap();
                guard
                    .active
                    .get(&session_id)
                    .and_then(|active| active.page_target_id.clone())
                    .as_deref()
                    == Some(target_id.as_str())
            };
            if is_current {
                let mut guard = state.lock().unwrap();
                if let Some(active) = guard.active.get_mut(&session_id) {
                    active.page_target_id = None;
                }
            }
            Ok(json!({ "sessionId": session_id, "engine": engine, "targetId": target_id, "closed": closed["success"] != false }))
        }
        "page.console" => {
            let (session_id, endpoint, target_id) = chromium_page_for_target(state, params, "page.console")?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let result = crate::page::console_messages(&mut cdp, &page_session)?;
            cdp.close();
            Ok(json!({ "sessionId": session_id, "messages": result["messages"], "errors": result["errors"] }))
        }
        "browser.handoff" => {
            let profile = params.get("profile").and_then(Value::as_str).unwrap_or("");
            let mode = params.get("mode").and_then(Value::as_str).unwrap_or("headed");
            let timeout_ms = params.get("timeoutMs").and_then(Value::as_u64).unwrap_or(600_000);
            start_handoff(state, profile, mode, timeout_ms)
        }
        "handoff.cancel" => {
            let profile = params.get("profile").and_then(Value::as_str).unwrap_or("");
            cancel_handoff(state, profile)
        }
        "handoff.complete" => {
            let profile = params.get("profile").and_then(Value::as_str).unwrap_or("");
            complete_handoff(state, profile)
        }
        "handoff.status" => {
            let profile = params.get("profile").and_then(Value::as_str).unwrap_or("");
            handoff_status(state, profile)
        }
        "page.text" => {
            let (session_id, endpoint, target_id, engine) = active_page_for_target(state, params)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let text = if engine == "lite" {
                cdp.send("LP.getText", json!({}), Some(&page_session))?["text"]
                    .as_str()
                    .unwrap_or("")
                    .to_string()
            } else {
                crate::page::page_text(&mut cdp, &page_session)?
            };
            cdp.close();
            Ok(json!({ "sessionId": session_id, "engine": engine, "text": text }))
        }
        "page.inspect" => {
            let (session_id, endpoint, target_id, engine) = active_page_for_target(state, params)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let snap = if engine == "lite" {
                cdp.send("LP.getSnapshot", json!({}), Some(&page_session))?
            } else {
                crate::page::snapshot(&mut cdp, &page_session)?
            };
            cdp.close();
            {
                let mut guard = state.lock().unwrap();
                if let Some(active) = guard.active.get_mut(&session_id) {
                    active.refs = snap.get("refs").cloned().unwrap_or(Value::Null);
                    active.last_activity = epoch_ms();
                }
            }
            Ok(json!({ "sessionId": session_id, "engine": engine, "tree": snap["tree"], "refs": snap["refs"] }))
        }
        "page.get" => {
            let what = params.get("what").and_then(Value::as_str).unwrap_or("url");
            let (session_id, endpoint, target_id, engine) = active_page_for_target(state, params)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let value = if engine == "lite" {
                match what {
                    "url" => cdp.evaluate(&page_session, "location.href")?,
                    "title" => cdp.evaluate(&page_session, "document.title")?,
                    "ready" | "state" => Value::String("complete".to_string()),
                    "scrollY" => json!(0),
                    other => return Err(LensError::usage("usage", format!("Unknown get target: {other}"))),
                }
            } else {
                crate::page::get_value(&mut cdp, &page_session, what)?
            };
            cdp.close();
            Ok(json!({ "sessionId": session_id, "engine": engine, "what": what, "value": value }))
        }
        "page.find" => {
            let query = params.get("query").and_then(Value::as_str).unwrap_or("");
            let (session_id, endpoint, target_id, engine) = active_page_for_target(state, params)?;
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let snap = if engine == "lite" {
                cdp.send("LP.getSnapshot", json!({}), Some(&page_session))?
            } else {
                crate::page::snapshot(&mut cdp, &page_session)?
            };
            cdp.close();
            let needle = query.to_lowercase();
            let mut matches = Vec::new();
            if let Some(refs) = snap.get("refs").and_then(Value::as_object) {
                for (reference, info) in refs {
                    let role = info.get("role").and_then(Value::as_str).unwrap_or("");
                    let name = info.get("name").and_then(Value::as_str).unwrap_or("");
                    if role.to_lowercase().contains(&needle) || name.to_lowercase().contains(&needle) {
                        matches.push(json!({ "ref": reference, "role": role, "name": name }));
                    }
                }
            }
            Ok(json!({ "sessionId": session_id, "engine": engine, "matches": matches }))
        }
        "page.back" | "page.forward" | "page.reload" => {
            let (session_id, endpoint, target_id, engine) = active_page_for_target(state, params)?;
            if engine == "lite" {
                if method != "page.reload" {
                    return Err(LensError::new(
                        "unsupported_capability",
                        format!("Engine \"lite\" does not support {method}; start a Chromium session for history navigation."),
                        crate::error::EXIT_UNSUPPORTED,
                    )
                    .with_details(json!({ "engine": "lite", "operation": method })));
                }
                let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
                let page_session = attach_page(&mut cdp, &target_id)?;
                let url = cdp.evaluate(&page_session, "location.href")?;
                if let Some(url) = url.as_str() {
                    cdp.send("Page.navigate", json!({ "url": url }), Some(&page_session))?;
                }
                let title = cdp.evaluate(&page_session, "document.title")?;
                cdp.close();
                return Ok(json!({ "sessionId": session_id, "engine": "lite", "url": url, "title": title }));
            }
            let profile = params.get("profile").and_then(Value::as_str).unwrap_or("");
            let mut cdp = crate::cdp::CdpClient::connect(&endpoint)?;
            let page_session = attach_page(&mut cdp, &target_id)?;
            let (rules, dialog_policy) = session_cdp_options(state, &session_id);
            apply_session_cdp_options(&mut cdp, &page_session, &rules, &dialog_policy)?;
            match method {
                "page.reload" => {
                    cdp.send("Page.reload", json!({}), Some(&page_session))?;
                }
                "page.back" => {
                    cdp.evaluate(&page_session, "history.back(); true")?;
                }
                _ => {
                    cdp.evaluate(&page_session, "history.forward(); true")?;
                }
            }
            thread::sleep(Duration::from_millis(250));
            crate::page::wait_ready(&mut cdp, &page_session, 10_000)?;
            let info = cdp.evaluate(&page_session, "JSON.stringify({ url: location.href, title: document.title })")?;
            let parsed: Value = serde_json::from_str(info.as_str().unwrap_or("{}")).unwrap_or(Value::Null);
            cdp.close();
            Ok(json!({ "profile": profile, "sessionId": session_id, "engine": "chromium", "url": parsed["url"], "title": parsed["title"] }))
        }
        "browser.stop" => {
            let profile = params.get("profile").and_then(Value::as_str).unwrap_or("");
            if profile.is_empty() {
                return Err(LensError::usage("usage", "browser.stop requires a profile."));
            }
            let session_id = {
                let guard = state.lock().unwrap();
                guard
                    .sessions
                    .list()?
                    .into_iter()
                    .find(|record| !record.ephemeral && record.profile.as_deref() == Some(profile))
                    .map(|record| record.id)
            };
            match session_id {
                Some(id) => {
                    let result = stop_session(state, &id, true)?;
                    Ok(json!({ "profile": profile, "stopped": result["alreadyStopped"] != true, "session": result }))
                }
                None => Ok(json!({ "profile": profile, "stopped": false })),
            }
        }
        "session.setState" => {
            let mut guard = state.lock().unwrap();
            let Some(active) = guard.active.get_mut(session_id) else {
                return Err(LensError::failure(
                    "session_not_running",
                    format!("Session \"{session_id}\" is not running in this daemon."),
                ));
            };
            active.state = params.get("state").cloned();
            active.last_activity = epoch_ms();
            Ok(json!({ "sessionId": session_id, "updated": true }))
        }
        "session.loadState" => {
            let guard = state.lock().unwrap();
            let state_value = guard.sessions.load_state(session_id)?;
            Ok(json!({ "sessionId": session_id, "state": state_value }))
        }
        "shutdown" => {
            let mut guard = state.lock().unwrap();
            guard.shutting_down = true;
            Ok(json!({ "stopping": true }))
        }
        other => Err(LensError::usage("unknown_method", format!("Unknown daemon method: {other}"))),
    }
}

fn handle_connection(
    state: Arc<Mutex<DaemonState>>,
    mut stream: Box<dyn ReadWrite>,
) {
    let mut buffer: Vec<u8> = Vec::new();
    let first = match read_line(&mut stream, &mut buffer) {
        Ok(Some(line)) => line,
        _ => return,
    };
    let hello: Value = match serde_json::from_str(&first) {
        Ok(value) => value,
        Err(_) => {
            write_json_line(&mut stream, &json!({"id": null, "ok": false, "error": {"code": "bad_json", "message": "Invalid JSON."}}));
            return;
        }
    };
    let id = hello.get("id").cloned().unwrap_or(json!(0));
    if hello.get("type").and_then(Value::as_str) != Some("hello") {
        write_json_line(&mut stream, &json!({"id": id, "ok": false, "error": {"code": "unauthenticated", "message": "Expected hello."}}));
        return;
    }
    let expected_token = { state.lock().unwrap().token.clone() };
    let presented = hello.get("token").and_then(Value::as_str).unwrap_or("");
    if !constant_time_eq(&expected_token, presented) {
        write_json_line(&mut stream, &json!({"id": id, "ok": false, "error": {"code": "unauthenticated", "message": "Invalid daemon token."}}));
        return;
    }
    if cfg!(unix) {
        if let Some(uid) = own_uid() {
            if let Some(claimed) = hello.get("uid").and_then(Value::as_u64) {
                if claimed as u32 != uid {
                    write_json_line(&mut stream, &json!({"id": id, "ok": false, "error": {"code": "peer_uid_mismatch", "message": "Peer uid does not match daemon uid."}}));
                    return;
                }
            }
            if let Some(pid) = hello.get("pid").and_then(Value::as_u64) {
                if let Some(peer_uid) = claimed_peer_uid(pid as u32) {
                    if peer_uid != uid {
                        write_json_line(&mut stream, &json!({"id": id, "ok": false, "error": {"code": "peer_uid_mismatch", "message": "Peer process uid does not match daemon uid."}}));
                        return;
                    }
                }
            }
        }
    }
    let info = { let guard = state.lock().unwrap(); state_info(&guard) };
    write_json_line(&mut stream, &json!({"id": id, "ok": true, "result": info}));

    loop {
        let line = match read_line(&mut stream, &mut buffer) {
            Ok(Some(line)) => line,
            _ => break,
        };
        let message: Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(_) => {
                write_json_line(&mut stream, &json!({"id": null, "ok": false, "error": {"code": "bad_json", "message": "Invalid JSON."}}));
                continue;
            }
        };
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let params = message.get("params").cloned().unwrap_or(json!({}));
        match handle_method(&state, method, &params) {
            Ok(result) => write_json_line(&mut stream, &json!({"id": id, "ok": true, "result": result})),
            Err(err) => write_json_line(&mut stream, &error_response(id, &err)),
        }
    }
}

pub fn run_daemon() -> Result<(), LensError> {
    let idle_timeout_ms: u64 = std::env::var("CHROMATIN_IDLE_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(30 * 60 * 1000);
    let listener = Arc::new(bind_listener()?);
    let token = random_token();
    write_json_atomic(&daemon_token_path(), &json!({ "schemaVersion": 1, "token": token }))?;
    let daemon_id_bytes: [u8; 8] = rand::random();
    let daemon_id = format!(
        "d_{}",
        daemon_id_bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>()
    );
    let started_at = now_rfc3339();
    write_json_atomic(
        &daemon_registry_path(),
        &json!({
            "schemaVersion": REGISTRY_SCHEMA_VERSION,
            "daemonId": daemon_id,
            "pid": std::process::id(),
            "startedAt": started_at,
            "endpoint": daemon_endpoint_path().display().to_string(),
        }),
    )?;
    let profiles = ProfileStore::new();
    let sessions = SessionStore::with_store(crate::paths::sessions_root(), profiles.clone());
    let state = Arc::new(Mutex::new(DaemonState {
        profiles,
        sessions,
        active: HashMap::new(),
        shutting_down: false,
        idle_timeout_ms,
        token,
        daemon_id,
        started_at,
        engines: crate::engine_registry::EngineRegistry::new(),
        lite_engine: None,
        last_handoff: None,
    }));

    {
        let reaper_state = state.clone();
        thread::spawn(move || loop {
            thread::sleep(Duration::from_millis((idle_timeout_ms / 8).clamp(25, 250)));
            let now = epoch_ms();
            let expired: Vec<String> = {
                let guard = reaper_state.lock().unwrap();
                guard
                    .active
                    .iter()
                    .filter(|(_, active)| now.saturating_sub(active.last_activity) >= idle_timeout_ms)
                    .map(|(id, _)| id.clone())
                    .collect()
            };
            for id in expired {
                let _ = stop_session(&reaper_state, &id, true);
            }
        });
    }

    let (sender, receiver) = std::sync::mpsc::channel::<Box<dyn ReadWrite>>();
    {
        let listener = listener.clone();
        thread::spawn(move || loop {
            match listener.accept_connection() {
                Ok(Some(stream)) => {
                    if sender.send(stream).is_err() {
                        break;
                    }
                }
                Ok(None) => thread::sleep(Duration::from_millis(20)),
                Err(_) => thread::sleep(Duration::from_millis(20)),
            }
        });
    }
    loop {
        let shutting_down = { state.lock().unwrap().shutting_down };
        if shutting_down {
            thread::sleep(Duration::from_millis(60));
            break;
        }
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(stream) => {
                let state_clone = state.clone();
                thread::spawn(move || handle_connection(state_clone, stream));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let active_ids: Vec<String> = {
        let guard = state.lock().unwrap();
        guard.active.keys().cloned().collect()
    };
    for id in active_ids {
        let _ = stop_session(&state, &id, true);
    }
    let engine = {
        let mut guard = state.lock().unwrap();
        guard.engines.remove("lite");
        guard.lite_engine.take()
    };
    if let Some(engine) = engine {
        let _ = engine.stop();
    }
    let _ = remove_path(&daemon_endpoint_path());
    let _ = remove_path(&daemon_token_path());
    let _ = remove_path(&daemon_registry_path());
    Ok(())
}

fn record_child_pid(lock_dir: &std::path::Path, pid: u32) {
    let _ = write_json_atomic(
        &lock_dir.join("child.pid"),
        &json!({ "pid": pid, "recordedAt": now_rfc3339() }),
    );
}

fn read_child_pid(lock_dir: &std::path::Path) -> Option<u32> {
    let value = read_json_if_exists::<Value>(&lock_dir.join("child.pid")).ok()??;
    value.get("pid").and_then(Value::as_u64).map(|value| value as u32)
}

pub fn run_supervisor() -> i32 {
    let config_text = std::env::var("CHROMATIN_SUPERVISOR_CONFIG").unwrap_or_else(|_| "{}".to_string());
    let config: Value = serde_json::from_str(&config_text).unwrap_or_else(|_| json!({}));
    let lock_dir = PathBuf::from(config.get("lockDir").and_then(Value::as_str).unwrap_or("."));
    let session_id = config.get("sessionId").and_then(Value::as_str).unwrap_or("");
    let mode = config.get("mode").and_then(Value::as_str).unwrap_or("headless");
    let profile = config.get("profile").and_then(Value::as_str);
    let holder = json!({
        "pid": std::process::id(),
        "sessionId": session_id,
        "mode": mode,
        "profile": profile,
        "startedAt": now_rfc3339(),
        "supervisor": true,
    });
    let _lock = match crate::profile_lock::ProfileLock::acquire(&lock_dir, holder) {
        Ok(lock) => lock,
        Err(err) => {
            println!("{}", json!({"type": "error", "code": err.code, "message": err.message}));
            return 1;
        }
    };
    let child_program = config
        .get("childCommand")
        .and_then(Value::as_str)
        .map(str::to_string);
    let spawn_child = |args: &[String]| -> Result<Child, std::io::Error> {
        let mut command = match &child_program {
            Some(program) => {
                let mut cmd = Command::new(program);
                cmd.args(args);
                cmd
            }
            None => {
                let mut cmd = Command::new(std::env::current_exe()?);
                cmd.arg("__hold");
                cmd
            }
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    };
    let initial_args: Vec<String> = config
        .get("childArgs")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let mut child = match spawn_child(&initial_args) {
        Ok(child) => child,
        Err(err) => {
            println!("{}", json!({"type": "error", "code": "supervisor_error", "message": err.to_string()}));
            return 1;
        }
    };
    record_child_pid(&lock_dir, child.id());
    println!(
        "{}",
        json!({"type": "ready", "pid": std::process::id(), "childPid": child.id()})
    );
    let _ = std::io::stdout().flush();
    let mut input = String::new();
    loop {
        input.clear();
        match std::io::stdin().read_line(&mut input) {
            Ok(0) => break,
            Ok(_) => {
                let line = input.trim();
                if line == "stop" {
                    break;
                }
                if let Ok(value) = serde_json::from_str::<Value>(line) {
                    if value.get("cmd").and_then(Value::as_str) == Some("spawn") {
                        let args: Vec<String> = value
                            .get("args")
                            .and_then(Value::as_array)
                            .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
                            .unwrap_or_default();
                        let _ = child.kill();
                        let _ = child.wait();
                        match spawn_child(&args) {
                            Ok(new_child) => {
                                record_child_pid(&lock_dir, new_child.id());
                                child = new_child;
                            }
                            Err(_) => {
                                // Leave no stale child; a failed swap keeps the lock owned.
                                child = Command::new(std::env::current_exe().unwrap_or_else(|_| "false".into()))
                                    .arg("__hold")
                                    .stdin(Stdio::null())
                                    .stdout(Stdio::null())
                                    .stderr(Stdio::null())
                                    .spawn()
                                    .unwrap_or_else(|_| {
                                        Command::new("false").spawn().expect("spawn false")
                                    });
                            }
                        }
                    }
                }
            }
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    let _ = remove_path(&lock_dir.join("child.pid"));
    drop(_lock);
    0
}

pub struct DaemonClient {
    stream: Box<dyn ReadWrite>,
    buffer: Vec<u8>,
    next_id: u64,
    pub info: Value,
}

impl DaemonClient {
    pub fn request(&mut self, method: &str, params: Value) -> Result<Value, LensError> {
        let id = self.next_id;
        self.next_id += 1;
        let message = json!({ "id": id, "method": method, "params": params });
        write_json_line(self.stream.as_mut(), &message);
        let line = read_line(self.stream.as_mut(), &mut self.buffer)
            .map_err(|err| LensError::failure("daemon_connection", err.to_string()))?
            .ok_or_else(|| LensError::failure("daemon_connection", "Daemon connection closed."))?;
        let response: Value = serde_json::from_str(&line)
            .map_err(|err| LensError::failure("daemon_connection", err.to_string()))?;
        if response.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(response.get("result").cloned().unwrap_or(Value::Null))
        } else {
            let error = response.get("error").cloned().unwrap_or(json!({}));
            Err(LensError::new(
                error.get("code").and_then(Value::as_str).unwrap_or("daemon_error"),
                error.get("message").and_then(Value::as_str).unwrap_or("Daemon request failed."),
                error
                    .get("exitCode")
                    .and_then(Value::as_i64)
                    .map(|value| value as i32)
                    .unwrap_or(EXIT_FAILURE),
            )
            .with_details(error.get("details").cloned().unwrap_or(Value::Null)))
        }
    }
}

pub fn connect_daemon(timeout_ms: u64) -> Result<DaemonClient, LensError> {
    let token_record = read_json_if_exists::<Value>(&daemon_token_path())?
        .ok_or_else(|| LensError::failure("daemon_not_running", "Daemon token not found."))?;
    let token = token_record
        .get("token")
        .and_then(Value::as_str)
        .ok_or_else(|| LensError::failure("daemon_not_running", "Daemon token is malformed."))?;
    let mut stream = connect_stream(timeout_ms)?;
    let hello = json!({
        "id": 0,
        "type": "hello",
        "token": token,
        "pid": std::process::id(),
        "uid": own_uid(),
    });
    write_json_line(stream.as_mut(), &hello);
    let mut buffer = Vec::new();
    let line = read_line(stream.as_mut(), &mut buffer)
        .map_err(|err| LensError::failure("daemon_not_running", err.to_string()))?
        .ok_or_else(|| LensError::failure("unauthenticated", "Daemon closed the connection."))?;
    let response: Value = serde_json::from_str(&line)
        .map_err(|err| LensError::failure("daemon_connection", err.to_string()))?;
    if response.get("ok").and_then(Value::as_bool) != Some(true) {
        let error = response.get("error").cloned().unwrap_or(json!({}));
        return Err(LensError::new(
            error.get("code").and_then(Value::as_str).unwrap_or("unauthenticated"),
            error.get("message").and_then(Value::as_str).unwrap_or("Daemon authentication failed."),
            EXIT_FAILURE,
        ));
    }
    Ok(DaemonClient {
        stream,
        buffer,
        next_id: 1,
        info: response.get("result").cloned().unwrap_or(Value::Null),
    })
}

pub fn wait_for_daemon(timeout_ms: u64) -> Result<DaemonClient, LensError> {
    let started = Instant::now();
    let mut last_error = None;
    while started.elapsed() < Duration::from_millis(timeout_ms) {
        match connect_daemon(400) {
            Ok(client) => return Ok(client),
            Err(err) => last_error = Some(err),
        }
        thread::sleep(Duration::from_millis(50));
    }
    Err(last_error.unwrap_or_else(|| LensError::failure("daemon_not_running", "Daemon did not start in time.")))
}

pub fn ensure_daemon() -> Result<DaemonClient, LensError> {
    if let Ok(client) = connect_daemon(400) {
        return Ok(client);
    }
    let exe = std::env::current_exe()?;
    Command::new(exe)
        .arg("__daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    wait_for_daemon(15_000)
}



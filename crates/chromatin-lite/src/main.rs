use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use chromatin_lite::admission::Admission;
use serde_json::{Value, json};
use tungstenite::Message;

const PROTOCOL_NAME: &str = "cdp-subset";
const PROTOCOL_VERSION: &str = "0.1";
const UPSTREAM_REVISION: &str = "devtools-protocol-1.3";
const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");

const DEFAULT_MAX_WORKERS: usize = 4;
const DEFAULT_MAX_WORKERS_PER_TENANT: usize = 2;
const DEFAULT_MAX_QUEUE: usize = 16;
const DEFAULT_AGGREGATE_RSS_BYTES: u64 = 512 * 1024 * 1024;
const DEFAULT_AGGREGATE_CPU_MS: u64 = 60_000;
const DEFAULT_WORKER_TIME_MS: u64 = 30_000;
const DEFAULT_WORKER_SCRIPT_TIME_MS: u64 = 1_000;
const DEFAULT_WORKER_RSS_BYTES: u64 = 128 * 1024 * 1024;
const DEFAULT_WORKER_HEAP_BYTES: u64 = 256 * 1024 * 1024;

static LIVE_ALLOCATED: AtomicUsize = AtomicUsize::new(0);
static HEAP_LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);

struct CappedAllocator;

impl CappedAllocator {
    fn reserve(bytes: usize) {
        let current = LIVE_ALLOCATED.fetch_add(bytes, Ordering::SeqCst);
        if current.saturating_add(bytes) > HEAP_LIMIT.load(Ordering::SeqCst) {
            LIVE_ALLOCATED.fetch_sub(bytes, Ordering::SeqCst);
            std::process::abort();
        }
    }
}

unsafe impl GlobalAlloc for CappedAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        Self::reserve(layout.size());
        let ptr = unsafe { System.alloc(layout) };
        if ptr.is_null() {
            LIVE_ALLOCATED.fetch_sub(layout.size(), Ordering::SeqCst);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        LIVE_ALLOCATED.fetch_sub(layout.size(), Ordering::SeqCst);
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        Self::reserve(layout.size());
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if ptr.is_null() {
            LIVE_ALLOCATED.fetch_sub(layout.size(), Ordering::SeqCst);
        }
        ptr
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size >= layout.size() {
            Self::reserve(new_size - layout.size());
            let out = unsafe { System.realloc(ptr, layout, new_size) };
            if out.is_null() {
                LIVE_ALLOCATED.fetch_sub(new_size - layout.size(), Ordering::SeqCst);
            }
            out
        } else {
            let out = unsafe { System.realloc(ptr, layout, new_size) };
            if !out.is_null() {
                LIVE_ALLOCATED.fetch_sub(layout.size() - new_size, Ordering::SeqCst);
            }
            out
        }
    }
}

#[global_allocator]
static ALLOCATOR: CappedAllocator = CappedAllocator;

fn manifest() -> Value {
    json!({
        "manifestVersion": 1,
        "engine": "lite",
        "engineVersion": ENGINE_VERSION,
        "protocol": {
            "name": PROTOCOL_NAME,
            "version": PROTOCOL_VERSION,
            "upstreamRevision": UPSTREAM_REVISION,
        },
        "capabilities": [
            { "name": "fetch", "operations": ["navigate", "request"], "scope": "http-https" },
            { "name": "dom", "operations": ["parse", "extract.text", "extract.links", "extract.forms", "a11y.tree"], "constraints": { "stylesheets": "same-origin link rel=stylesheet, max 8, <=128KiB each, bounded fetch; cached parsed/computed styles invalidated on DOM mutation" } },
            { "name": "cookies", "operations": ["read", "write"] },
            { "name": "js", "operations": ["execute"], "scope": "classic-scripts-and-static-module-graphs", "constraints": { "modules": "static-imports-same-origin", "dynamicImport": "unsupported", "topLevelAwait": "unsupported", "webApis": ["dom-events", "dom-geometry", "matching", "element-from-point", "mutation-observer", "fetch", "formdata", "multipart-bodies", "xhr", "storage", "cookies", "url", "urlsearchparams", "event-customevent", "requestanimationframe", "performance", "history-pushstate"], "webgl": "unsupported", "media": "unsupported" } },
            { "name": "layout", "operations": ["compute", "hitTest", "visibility"], "scope": "supported-css-subset", "constraints": { "unsupported": ["display:inline-table", "position:sticky", "transform", "float"], "unsupportedFlex": ["flex-wrap:wrap with column-reverse"], "supportedGrid": "template columns/rows/areas, minmax()/fit-content() tracks, auto-flow row/column/dense, auto rows/columns, item line/span/area placement, gaps, alignment", "unsupportedElements": ["canvas", "video", "audio", "iframe", "object", "embed"], "imageRendering": "img/picture/svg placeholder-box-not-decoded", "tableSupport": "rows, row groups, cells, colspan, auto/grid widths; rowspan and border-collapse not modeled" } },
            { "name": "input", "operations": ["click", "type", "fill"] },
            { "name": "screenshots", "operations": ["capture"], "scope": "supported-css-subset" },
            { "name": "pdf", "operations": ["render"], "scope": "supported-css-subset" },
        ],
        "limits": {
            "heapMiB": DEFAULT_WORKER_HEAP_BYTES / (1024 * 1024),
            "rssMiB": DEFAULT_WORKER_RSS_BYTES / (1024 * 1024),
            "timeMs": DEFAULT_WORKER_TIME_MS,
            "concurrency": DEFAULT_MAX_WORKERS,
        },
    })
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({ "id": id, "error": { "code": code, "message": message } })
}

struct WorkerConfig {
    allow_private_network: bool,
    time_ms: u64,
    script_time_ms: u64,
    rss_bytes: u64,
    heap_bytes: u64,
}

struct WorkerHandle {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Value>,
    pid: u32,
    dead: Option<String>,
    time_ms: u64,
    rss_bytes: u64,
    _job: chromatin_lite::sandbox::WorkerJob,
}

impl WorkerHandle {
    fn spawn(config: &WorkerConfig) -> std::io::Result<Self> {
        let exe = std::env::current_exe()?;
        let mut command = Command::new(exe);
        command.arg("__worker");
        if config.allow_private_network {
            command.arg("--allow-private-network");
        }
        command
            .arg("--heap-bytes")
            .arg(config.heap_bytes.to_string())
            .arg("--time-ms")
            .arg(config.time_ms.to_string())
            .arg("--rss-bytes")
            .arg(config.rss_bytes.to_string())
            .arg("--script-time-ms")
            .arg(config.script_time_ms.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if std::env::var_os("CHROMATIN_LITE_WORKER_STDERR").is_some() {
                Stdio::inherit()
            } else {
                Stdio::null()
            });
        let mut child = command.spawn()?;
        let job = chromatin_lite::sandbox::WorkerJob::attach(&child, config.rss_bytes, config.time_ms)
            .map_err(|message| std::io::Error::new(std::io::ErrorKind::PermissionDenied, message))?;
        let stdin = child.stdin.take().expect("worker stdin");
        let stdout = child.stdout.take().expect("worker stdout");
        let pid = child.id();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<Value>(&line) {
                    Ok(value) => {
                        if tx.send(value).is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        let _ = tx.send(json!({ "ok": false, "code": -32000, "message": "worker_invalid_json" }));
                        break;
                    }
                }
            }
        });
        Ok(Self {
            child,
            stdin,
            rx,
            pid,
            dead: None,
            time_ms: config.time_ms,
            rss_bytes: config.rss_bytes,
            _job: job,
        })
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn shutdown(&mut self) {
        if self.dead.is_some() {
            return;
        }
        let _ = writeln!(self.stdin, "{{\"id\":0,\"cmd\":\"close\"}}");
        let _ = self.stdin.flush();
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(300) {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                self.dead = Some("closed".to_string());
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.dead = Some("closed".to_string());
    }

    fn exit_reason(&mut self) -> String {
        let mut waited = None;
        let started = Instant::now();
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    waited = Some(status);
                    break;
                }
                Ok(None) if started.elapsed() < Duration::from_millis(250) => {
                    thread::sleep(Duration::from_millis(10));
                }
                _ => break,
            }
        }
        match waited {
            Some(status) => {
                #[cfg(unix)]
                {
                    use std::os::unix::process::ExitStatusExt;
                    if let Some(signal) = status.signal() {
                        if signal == 6 {
                            return "resource_limit_exceeded: worker aborted under heap cap".to_string();
                        }
                        return format!("worker_crashed: signal {signal}");
                    }
                }
                if status.code() == Some(134)
                    || status.code() == Some(3)
                    || status.code() == Some(0xC000_0409u32 as i32)
                {
                    return "resource_limit_exceeded: worker aborted under heap cap".to_string();
                }
                format!("worker_crashed: exit status {status}")
            }
            _ => "worker_crashed: worker exited".to_string(),
        }
    }

    fn handle_response(&mut self, response: Value) -> Result<Value, (i64, String)> {
        if response.get("ok").and_then(Value::as_bool) == Some(false) {
            let code = response.get("code").and_then(Value::as_i64).unwrap_or(-32000);
            let message = response
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("worker_error")
                .to_string();
            if code == -32002 {
                self.dead = Some(message.clone());
                let started = Instant::now();
                while started.elapsed() < Duration::from_millis(300) {
                    if matches!(self.child.try_wait(), Ok(Some(_))) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                if matches!(self.child.try_wait(), Ok(None)) {
                    let _ = self.child.kill();
                }
                let _ = self.child.wait();
            }
            return Err((code, message));
        }
        self.check_rss_after()?;
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }

    fn call(&mut self, command: Value) -> Result<Value, (i64, String)> {
        if let Some(reason) = &self.dead {
            return Err((-32001, reason.clone()));
        }
        let line = serde_json::to_string(&command)
            .map_err(|err| (-32000, format!("bad_command: {err}")))?;
        if let Err(err) = writeln!(self.stdin, "{line}").and_then(|_| self.stdin.flush()) {
            let reason = format!("worker_crashed: {err}");
            self.dead = Some(reason.clone());
            let _ = self.child.wait();
            return Err((-32001, reason));
        }
        let deadline = Instant::now() + Duration::from_millis(self.time_ms);
        let mut last_rss_check = Instant::now();
        loop {
            let now = Instant::now();
            if now >= deadline {
                let reason = format!("timeout: worker exceeded {} ms cap", self.time_ms);
                self.dead = Some(reason.clone());
                self.kill();
                return Err((-32001, reason));
            }
            let wait = (deadline - now).min(Duration::from_millis(20));
            match self.rx.recv_timeout(wait) {
                Ok(response) => return self.handle_response(response),
                Err(RecvTimeoutError::Timeout) => {
                    if let Ok(response) = self.rx.try_recv() {
                        return self.handle_response(response);
                    }
                    if last_rss_check.elapsed() >= Duration::from_millis(50) {
                        last_rss_check = Instant::now();
                        if let Some(rss) = process_rss_bytes(self.pid) {
                            if rss > self.rss_bytes {
                                let reason = format!(
                                    "resource_limit_exceeded: worker RSS {} exceeded cap {}",
                                    rss, self.rss_bytes
                                );
                                self.dead = Some(reason.clone());
                                self.kill();
                                return Err((-32001, reason));
                            }
                        }
                    }
                    if let Ok(Some(_)) = self.child.try_wait() {
                        if let Ok(response) = self.rx.recv_timeout(Duration::from_millis(150)) {
                            return self.handle_response(response);
                        }
                        let reason = self.exit_reason();
                        self.dead = Some(reason.clone());
                        return Err((-32001, reason));
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    if let Ok(response) = self.rx.try_recv() {
                        return self.handle_response(response);
                    }
                    let reason = self.exit_reason();
                    self.dead = Some(reason.clone());
                    if let Ok(Some(_)) = self.child.try_wait() {
                        return Err((-32001, reason));
                    }
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return Err((-32001, reason));
                }
            }
        }
    }

    fn check_rss_after(&mut self) -> Result<(), (i64, String)> {
        if let Some(rss) = process_rss_bytes(self.pid) {
            if rss > self.rss_bytes {
                let reason = format!(
                    "resource_limit_exceeded: worker RSS {} exceeded cap {}",
                    rss, self.rss_bytes
                );
                self.dead = Some(reason.clone());
                self.kill();
                return Err((-32001, reason));
            }
        }
        Ok(())
    }
}

fn process_rss_bytes(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let statm = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
        let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
        Some(pages * 4096)
    }
    #[cfg(target_os = "macos")]
    {
        let output = Command::new("ps")
            .args(["-o", "rss=", "-p", &pid.to_string()])
            .output()
            .ok()?;
        let kb: u64 = String::from_utf8_lossy(&output.stdout).trim().parse().ok()?;
        Some(kb * 1024)
    }
    #[cfg(windows)]
    {
        let output = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&output.stdout).to_string();
        let line = text.lines().next()?;
        let mut fields = Vec::new();
        let mut current = String::new();
        let mut quoted = false;
        for ch in line.chars() {
            match ch {
                '"' => quoted = !quoted,
                ',' if !quoted => {
                    fields.push(std::mem::take(&mut current));
                }
                _ => current.push(ch),
            }
        }
        fields.push(current);
        let field = fields.last()?;
        let digits: String = field.chars().filter(|ch| ch.is_ascii_digit()).collect();
        let kb: u64 = digits.parse().ok()?;
        Some(kb * 1024)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = pid;
        None
    }
}

struct TargetMeta {
    url: String,
    title: String,
    alive: bool,
    worker_pid: u32,
    dead_reason: Option<String>,
}

struct TargetHandle {
    target_id: String,
    tenant: String,
    meta: Mutex<TargetMeta>,
    worker: Mutex<WorkerHandle>,
    admission: Arc<Admission>,
}

impl TargetHandle {
    fn call(&self, command: Value) -> Result<Value, (i64, String)> {
        {
            let meta = self.meta.lock().unwrap();
            if !meta.alive {
                if let Some(reason) = &meta.dead_reason {
                    return Err((-32001, reason.clone()));
                }
            }
        }
        let mut worker = self.worker.lock().unwrap();
        let result = worker.call(command);
        if let Some(reason) = worker.dead.clone() {
            let mut meta = self.meta.lock().unwrap();
            if meta.alive {
                meta.alive = false;
                meta.dead_reason = Some(reason);
            }
            drop(meta);
            self.admission.release(&self.target_id);
        }
        result
    }

    fn kill_for_ceiling(&self, reason: String, pid: u32) {
        {
            let mut meta = self.meta.lock().unwrap();
            if !meta.alive {
                return;
            }
            meta.alive = false;
            meta.dead_reason = Some(reason);
        }
        self.admission.release(&self.target_id);
        kill_pid(pid);
    }

    fn shutdown(&self) {
        let mut worker = self.worker.lock().unwrap();
        worker.shutdown();
    }
}

struct LiteState {
    targets: HashMap<String, Arc<TargetHandle>>,
    next_target: u64,
    next_frame: u64,
    config: WorkerConfig,
    admission: Arc<Admission>,
}

fn spawn_target(
    config: &WorkerConfig,
    url: &str,
    target_id: &str,
    tenant: &str,
    admission: &Arc<Admission>,
) -> Result<TargetHandle, (i64, String)> {
    let worker = WorkerHandle::spawn(config).map_err(|err| (-32000, format!("worker_spawn_failed: {err}")))?;
    let worker_pid = worker.pid;
    Ok(TargetHandle {
        target_id: target_id.to_string(),
        tenant: tenant.to_string(),
        meta: Mutex::new(TargetMeta {
            url: url.to_string(),
            title: if url == "about:blank" { String::new() } else { "ChromatinLite".to_string() },
            alive: true,
            worker_pid,
            dead_reason: None,
        }),
        worker: Mutex::new(worker),
        admission: admission.clone(),
    })
}

fn session_target(
    state: &Arc<Mutex<LiteState>>,
    session_id: &str,
) -> Result<Arc<TargetHandle>, (i64, String)> {
    let target_id = session_id.trim_start_matches("S_");
    state
        .lock()
        .unwrap()
        .targets
        .get(target_id)
        .cloned()
        .ok_or_else(|| (-32000, format!("No target for session {session_id}")))
}

fn handle_command(state: &Arc<Mutex<LiteState>>, shutdown: &Arc<AtomicBool>, message: &Value) -> Value {
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    let params = message.get("params").cloned().unwrap_or(json!({}));
    let session = message.get("sessionId").and_then(Value::as_str);
    let result = (|| -> Result<Value, (i64, String)> {
        match method {
            "Browser.getVersion" => Ok(json!({
                "protocolVersion": "1.3",
                "product": format!("ChromatinLite/{ENGINE_VERSION}"),
                "revision": UPSTREAM_REVISION,
                "userAgent": format!("ChromatinLite/{ENGINE_VERSION}"),
            })),
            "Lens.getManifest" => Ok(manifest()),
            "Lens.getAdmission" => Ok(state.lock().unwrap().admission.snapshot()),
            "Browser.close" => {
                shutdown.store(true, Ordering::SeqCst);
                Ok(json!({}))
            }
            "Target.createTarget" => {
                let url = params.get("url").and_then(Value::as_str).unwrap_or("about:blank").to_string();
                let tenant = params
                    .get("tenant")
                    .and_then(Value::as_str)
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or("default")
                    .to_string();
                let timeout_ms = params.get("timeoutMs").and_then(Value::as_u64).unwrap_or(5000);
                let (target_id, config, admission, live_pids) = {
                    let mut guard = state.lock().unwrap();
                    let pids: Vec<(String, u32)> = guard
                        .targets
                        .iter()
                        .filter_map(|(id, handle)| {
                            let meta = handle.meta.lock().unwrap();
                            if meta.alive {
                                Some((id.clone(), meta.worker_pid))
                            } else {
                                None
                            }
                        })
                        .collect();
                    guard.next_target += 1;
                    let target_id = format!("T{}", guard.next_target);
                    let config = WorkerConfig {
                        allow_private_network: guard.config.allow_private_network,
                        time_ms: guard.config.time_ms,
                        script_time_ms: guard.config.script_time_ms,
                        rss_bytes: guard.config.rss_bytes,
                        heap_bytes: guard.config.heap_bytes,
                    };
                    (target_id, config, guard.admission.clone(), pids)
                };
                if admission.aggregate_rss_limit > 0 {
                    let current: u64 = live_pids
                        .iter()
                        .filter_map(|(_, pid)| process_rss_bytes(*pid))
                        .sum();
                    admission.set_aggregate_rss(current);
                    if current >= admission.aggregate_rss_limit {
                        return Err((
                            -32000,
                            format!(
                                "overloaded: aggregate RSS {} exceeds ceiling {}",
                                current, admission.aggregate_rss_limit
                            ),
                        ));
                    }
                }
                admission.acquire(&target_id, &tenant, timeout_ms)?;
                let handle = match spawn_target(&config, &url, &target_id, &tenant, &admission) {
                    Ok(handle) => handle,
                    Err(err) => {
                        admission.release(&target_id);
                        return Err(err);
                    }
                };
                state.lock().unwrap().targets.insert(target_id.clone(), Arc::new(handle));
                Ok(json!({ "targetId": target_id }))
            }
            "Target.closeTarget" => {
                let target_id = params.get("targetId").and_then(Value::as_str).unwrap_or("").to_string();
                let (removed, admission) = {
                    let mut guard = state.lock().unwrap();
                    let removed = guard.targets.remove(&target_id);
                    let admission = guard.admission.clone();
                    (removed, admission)
                };
                let found = removed.is_some();
                admission.release(&target_id);
                if let Some(handle) = removed {
                    handle.shutdown();
                }
                Ok(json!({ "success": found }))
            }
            "Target.getTargets" => {
                let handles: Vec<(String, Arc<TargetHandle>)> = state
                    .lock()
                    .unwrap()
                    .targets
                    .iter()
                    .map(|(id, handle)| (id.clone(), handle.clone()))
                    .collect();
                let infos: Vec<Value> = handles
                    .into_iter()
                    .map(|(id, handle)| {
                        let meta = handle.meta.lock().unwrap();
                        json!({
                            "targetId": id,
                            "type": "page",
                            "title": meta.title,
                            "url": meta.url,
                            "attached": false,
                            "workerPid": meta.worker_pid,
                            "workerAlive": meta.alive,
                            "workerError": meta.dead_reason,
                            "tenant": handle.tenant,
                        })
                    })
                    .collect();
                Ok(json!({ "targetInfos": infos }))
            }
            "Target.attachToTarget" => {
                let target_id = params.get("targetId").and_then(Value::as_str).unwrap_or("");
                if !state.lock().unwrap().targets.contains_key(target_id) {
                    return Err((-32000, format!("No target with id {target_id}")));
                }
                Ok(json!({ "sessionId": format!("S_{target_id}") }))
            }
            "Page.enable" => Ok(json!({})),
            "Page.captureScreenshot" => {
                let Some(session_id) = session else {
                    return Err((-32000, "Page.captureScreenshot requires a session".to_string()));
                };
                let handle = session_target(state, session_id)?;
                handle.call(json!({ "id": 1, "cmd": "screenshot" }))
            }
            "Page.printToPDF" => {
                let Some(session_id) = session else {
                    return Err((-32000, "Page.printToPDF requires a session".to_string()));
                };
                let handle = session_target(state, session_id)?;
                handle.call(json!({ "id": 1, "cmd": "pdf" }))
            }
            "LP.click" => {
                let Some(session_id) = session else {
                    return Err((-32000, "LP.click requires a session".to_string()));
                };
                let handle = session_target(state, session_id)?;
                let selector = params.get("selector").and_then(Value::as_str).unwrap_or("");
                handle.call(json!({ "id": 1, "cmd": "click", "selector": selector }))
            }
            "LP.fill" => {
                let Some(session_id) = session else {
                    return Err((-32000, "LP.fill requires a session".to_string()));
                };
                let handle = session_target(state, session_id)?;
                let selector = params.get("selector").and_then(Value::as_str).unwrap_or("");
                let value = params.get("value").and_then(Value::as_str).unwrap_or("");
                handle.call(json!({ "id": 1, "cmd": "fill", "selector": selector, "value": value }))
            }
            "LP.type" => {
                let Some(session_id) = session else {
                    return Err((-32000, "LP.type requires a session".to_string()));
                };
                let handle = session_target(state, session_id)?;
                let selector = params.get("selector").and_then(Value::as_str).unwrap_or("");
                let text = params.get("text").and_then(Value::as_str).unwrap_or("");
                handle.call(json!({ "id": 1, "cmd": "type", "selector": selector, "text": text }))
            }
            "LP.layout" => {
                let Some(session_id) = session else {
                    return Err((-32000, "LP.layout requires a session".to_string()));
                };
                let handle = session_target(state, session_id)?;
                handle.call(json!({ "id": 1, "cmd": "layout" }))
            }
            "LP.getComputedStyle" => {
                let Some(session_id) = session else {
                    return Err((-32000, "LP.getComputedStyle requires a session".to_string()));
                };
                let handle = session_target(state, session_id)?;
                let selector = params.get("selector").and_then(Value::as_str).unwrap_or("");
                handle.call(json!({ "id": 1, "cmd": "computedStyle", "selector": selector }))
            }
            "Page.navigate" => {
                let Some(session_id) = session else {
                    return Err((-32000, "Page.navigate requires a session".to_string()));
                };
                let handle = session_target(state, session_id)?;
                let url = params.get("url").and_then(Value::as_str).unwrap_or("about:blank").to_string();
                let mut final_url = url.clone();
                let mut title = String::new();
                if url.starts_with("http://") || url.starts_with("https://") {
                    let navigated = handle.call(json!({ "id": 1, "cmd": "navigate", "url": url }))?;
                    final_url = navigated.get("url").and_then(Value::as_str).unwrap_or(&url).to_string();
                    title = navigated.get("title").and_then(Value::as_str).unwrap_or("").to_string();
                    if title.is_empty() {
                        title = "ChromatinLite".to_string();
                    }
                } else {
                    handle.call(json!({ "id": 1, "cmd": "reset" }))?;
                }
                {
                    let mut meta = handle.meta.lock().unwrap();
                    meta.url = final_url;
                    meta.title = title;
                }
                let mut guard = state.lock().unwrap();
                guard.next_frame += 1;
                Ok(json!({ "frameId": format!("F{}", guard.next_frame) }))
            }
            "LP.getText" | "LP.getMarkdown" | "LP.getLinks" | "LP.getForms" | "LP.getSnapshot" => {
                let Some(session_id) = session else {
                    return Err((-32000, format!("{method} requires a session")));
                };
                let handle = session_target(state, session_id)?;
                match method {
                    "LP.getText" => Ok(json!({ "text": handle.call(json!({ "id": 1, "cmd": "text" }))? })),
                    "LP.getMarkdown" => Ok(json!({ "markdown": handle.call(json!({ "id": 1, "cmd": "markdown" }))? })),
                    "LP.getLinks" => Ok(json!({ "links": handle.call(json!({ "id": 1, "cmd": "links" }))? })),
                    "LP.getForms" => Ok(json!({ "forms": handle.call(json!({ "id": 1, "cmd": "forms" }))? })),
                    _ => Ok(handle.call(json!({ "id": 1, "cmd": "snapshot" }))?),
                }
            }
            "LP.getPageInfo" => {
                let Some(session_id) = session else {
                    return Err((-32000, "LP.getPageInfo requires a session".to_string()));
                };
                let handle = session_target(state, session_id)?;
                handle.call(json!({ "id": 1, "cmd": "pageInfo" }))
            }
            "Runtime.evaluate" => {
                let Some(session_id) = session else {
                    return Err((-32000, "Runtime.evaluate requires a session".to_string()));
                };
                let handle = session_target(state, session_id)?;
                let expression = params.get("expression").and_then(Value::as_str).unwrap_or("");
                let value = handle.call(json!({ "id": 1, "cmd": "evaluate", "expression": expression }))?;
                Ok(json!({ "result": value }))
            }
            other => Err((-32601, format!("Method not found: {other}"))),
        }
    })();
    match result {
        Ok(value) => json!({ "id": id, "result": value }),
        Err((code, message)) => error_response(id, code, &message),
    }
}

fn handle_connection(
    state: Arc<Mutex<LiteState>>,
    shutdown: Arc<AtomicBool>,
    stream: std::net::TcpStream,
) {
    let mut socket = match tungstenite::accept(stream) {
        Ok(socket) => socket,
        Err(_) => return,
    };
    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        match socket.read() {
            Ok(Message::Text(text)) => {
                let response = match serde_json::from_str::<Value>(text.as_str()) {
                    Ok(message) => handle_command(&state, &shutdown, &message),
                    Err(_) => error_response(Value::Null, -32700, "Parse error"),
                };
                if socket.send(Message::Text(response.to_string().into())).is_err() {
                    break;
                }
            }
            Ok(Message::Close(_)) | Err(_) => break,
            Ok(_) => {}
        }
    }
}

fn shutdown_all(state: &Arc<Mutex<LiteState>>) {
    let handles: Vec<Arc<TargetHandle>> = {
        let mut guard = state.lock().unwrap();
        guard.targets.drain().map(|(_, handle)| handle).collect()
    };
    for handle in handles {
        handle.shutdown();
    }
}

struct ServerOptions {
    port: u16,
    allow_private_network: bool,
    exit_on_stdin_eof: bool,
    max_workers: usize,
    max_workers_per_tenant: usize,
    max_queue: usize,
    aggregate_rss_bytes: u64,
    aggregate_cpu_ms: u64,
    worker_time_ms: u64,
    worker_script_time_ms: u64,
    worker_rss_bytes: u64,
    worker_heap_bytes: u64,
}

fn run_server(options: ServerOptions) -> std::io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", options.port))?;
    let actual_port = listener.local_addr()?.port();
    let admission = Arc::new(Admission::new(
        options.max_workers,
        options.max_workers_per_tenant,
        options.max_queue,
        options.aggregate_rss_bytes,
        options.aggregate_cpu_ms,
    ));
    let state = Arc::new(Mutex::new(LiteState {
        targets: HashMap::new(),
        next_target: 0,
        next_frame: 0,
        config: WorkerConfig {
            allow_private_network: options.allow_private_network,
            time_ms: options.worker_time_ms,
            script_time_ms: options.worker_script_time_ms,
            rss_bytes: options.worker_rss_bytes,
            heap_bytes: options.worker_heap_bytes,
        },
        admission: admission.clone(),
    }));
    let shutdown = Arc::new(AtomicBool::new(false));
    if options.exit_on_stdin_eof {
        let watchdog_shutdown = shutdown.clone();
        thread::spawn(move || {
            let mut line = String::new();
            let reader = std::io::stdin();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            watchdog_shutdown.store(true, Ordering::SeqCst);
        });
    }
    {
        let monitor_state = state.clone();
        let monitor_shutdown = shutdown.clone();
        let monitor_admission = admission.clone();
        thread::spawn(move || {
            let mut tick: u64 = 0;
            while !monitor_shutdown.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(100));
                tick += 1;
                let handles: Vec<(String, Arc<TargetHandle>)> = {
                    let guard = monitor_state.lock().unwrap();
                    guard
                        .targets
                        .iter()
                        .map(|(id, handle)| (id.clone(), handle.clone()))
                        .collect()
                };
                let mut total_rss = 0u64;
                let mut rss_by_pid: Vec<(String, Arc<TargetHandle>, u32, u64)> = Vec::new();
                for (id, handle) in &handles {
                    let meta = handle.meta.lock().unwrap();
                    if !meta.alive {
                        continue;
                    }
                    let pid = meta.worker_pid;
                    drop(meta);
                    if let Some(rss) = process_rss_bytes(pid) {
                        total_rss = total_rss.saturating_add(rss);
                        rss_by_pid.push((id.clone(), handle.clone(), pid, rss));
                    }
                }
                monitor_admission.set_aggregate_rss(total_rss);
                if monitor_admission.aggregate_rss_limit > 0 && total_rss > monitor_admission.aggregate_rss_limit {
                    if let Some((_, handle, pid, _)) = rss_by_pid.iter().max_by_key(|(_, _, _, rss)| *rss) {
                        handle.kill_for_ceiling(
                            format!(
                                "resource_limit_exceeded: aggregate RSS {} exceeded ceiling {}",
                                total_rss, monitor_admission.aggregate_rss_limit
                            ),
                            *pid,
                        );
                    }
                }
                if tick % 5 == 0 {
                    let mut total_cpu = 0u64;
                    let mut cpu_by_pid: Vec<(String, Arc<TargetHandle>, u32, u64)> = Vec::new();
                    for (id, handle) in &handles {
                        let meta = handle.meta.lock().unwrap();
                        if !meta.alive {
                            continue;
                        }
                        let pid = meta.worker_pid;
                        drop(meta);
                        if let Some(cpu) = process_cpu_ms(pid) {
                            total_cpu = total_cpu.saturating_add(cpu);
                            cpu_by_pid.push((id.clone(), handle.clone(), pid, cpu));
                        }
                    }
                    monitor_admission.set_aggregate_cpu(total_cpu);
                    if monitor_admission.aggregate_cpu_limit_ms > 0
                        && total_cpu > monitor_admission.aggregate_cpu_limit_ms
                    {
                        if let Some((_, handle, pid, _)) = cpu_by_pid.iter().max_by_key(|(_, _, _, cpu)| *cpu) {
                            handle.kill_for_ceiling(
                                format!(
                                    "resource_limit_exceeded: aggregate CPU {} ms exceeded ceiling {} ms",
                                    total_cpu, monitor_admission.aggregate_cpu_limit_ms
                                ),
                                *pid,
                            );
                        }
                    }
                }
            }
        });
    }
    println!(
        "{}",
        json!({
            "endpoint": format!("ws://127.0.0.1:{actual_port}/devtools/browser"),
            "engine": "lite",
            "version": ENGINE_VERSION,
            "protocol": { "name": PROTOCOL_NAME, "version": PROTOCOL_VERSION, "upstreamRevision": UPSTREAM_REVISION },
            "maxWorkers": options.max_workers,
        })
    );
    let _ = std::io::stdout().flush();
    listener.set_nonblocking(true)?;
    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let state_clone = state.clone();
                let shutdown_clone = shutdown.clone();
                thread::spawn(move || {
                    let _ = stream.set_nonblocking(false);
                    handle_connection(state_clone, shutdown_clone, stream);
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(25));
            }
            Err(_) => thread::sleep(Duration::from_millis(25)),
        }
    }
    shutdown_all(&state);
    thread::sleep(Duration::from_millis(60));
    Ok(())
}

struct WorkerState {
    shared: Rc<RefCell<chromatin_lite::js::PageState>>,
    js: Option<chromatin_lite::js::JsRuntime>,
    script_time_ms: u64,
    js_heap_bytes: u64,
    title: String,
}

type WorkerOutcome = Result<Value, (i64, String, bool)>;

fn page_needs_js(doc: &chromatin_lite::dom_arena::DomDocument) -> bool {
    let mut needed = false;
    doc.walk_elements(doc.root, &mut |id| {
        if needed {
            return;
        }
        if doc.tag_name(id) == Some("script") {
            needed = true;
            return;
        }
        if let Some(node) = doc.node(id) {
            if let chromatin_lite::dom_arena::NodeKind::Element { attrs, .. } = &node.kind {
                if attrs.iter().any(|(name, value)| name.starts_with("on") && !value.trim().is_empty()) {
                    needed = true;
                }
            }
        }
    });
    needed
}

impl WorkerState {
    fn new(allow_private_network: bool, heap_bytes: u64, script_time_ms: u64) -> Self {
        let http = chromatin_lite::http::HttpClient::new(chromatin_lite::http::FetchConfig {
            allow_private_network,
            ..Default::default()
        });
        let dom = chromatin_lite::dom_arena::DomDocument::empty(1);
        let shared = Rc::new(RefCell::new(chromatin_lite::js::PageState::new(
            dom,
            http,
            "about:blank".to_string(),
        )));
        let js_heap_bytes = (heap_bytes / 2).clamp(8 * 1024 * 1024, 128 * 1024 * 1024);
        Self {
            shared,
            js: None,
            script_time_ms,
            js_heap_bytes,
            title: String::new(),
        }
    }

    fn load_external_stylesheets(&mut self) {
        let (base_url, links) = {
            let state = self.shared.borrow();
            let mut links = Vec::new();
            state.dom.walk_elements(state.dom.root, &mut |id| {
                if state.dom.tag_name(id) == Some("link") {
                    let rel = state.dom.attr(id, "rel").unwrap_or("").to_ascii_lowercase();
                    if rel.split_whitespace().any(|part| part == "stylesheet") {
                        if let Some(href) = state.dom.attr(id, "href") {
                            let media = state.dom.attr(id, "media").unwrap_or("").to_ascii_lowercase();
                            if !media.contains("print") {
                                links.push(href.to_string());
                            }
                        }
                    }
                }
            });
            (state.url.clone(), links)
        };
        let Ok(base) = url::Url::parse(&base_url) else { return };
        let started = Instant::now();
        let mut added = false;
        for href in links.into_iter().take(8) {
            if started.elapsed() >= Duration::from_millis(4000) {
                break;
            }
            let Ok(resolved) = base.join(href.trim()) else { continue };
            if resolved.origin() != base.origin() || (resolved.scheme() != "http" && resolved.scheme() != "https") {
                continue;
            }
            let fetched = {
                let mut state = self.shared.borrow_mut();
                let previous_timeout = state.http.config.timeout_ms;
                state.http.config.timeout_ms = previous_timeout.min(2500);
                let result = state.http.request("GET", resolved.as_str(), &[], None, true, true);
                state.http.config.timeout_ms = previous_timeout;
                result
            };
            match fetched {
                Ok(response) => {
                    let css = response.text();
                    if css.len() <= 128 * 1024 {
                        let mut state = self.shared.borrow_mut();
                        state.dom.external_stylesheets.push(css);
                        added = true;
                    }
                }
                Err(err) => {
                    let mut state = self.shared.borrow_mut();
                    state.log_console("error", &format!("stylesheet {}: {}", resolved, err.message));
                }
            }
        }
        if added {
            let mut state = self.shared.borrow_mut();
            state.dom.touch_styles();
        }
    }

    fn collect_module_graph(&self, entry_url: &str, entry_code: &str, document_url: &str) -> Vec<chromatin_lite::js::ModuleSource> {
        const MAX_MODULES: usize = 64;
        let allowed_origin = url::Url::parse(document_url)
            .ok()
            .map(|url| url.origin())
            .or_else(|| url::Url::parse(entry_url).ok().map(|url| url.origin()));
        let allowed_origin_lock = allowed_origin.as_ref().map(|origin| origin.ascii_serialization());
        let mut graph = Vec::new();
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        visited.insert(entry_url.to_string());
        queue.push_back((entry_url.to_string(), entry_code.to_string()));
        while let Some((url, code)) = queue.pop_front() {
            graph.push(chromatin_lite::js::ModuleSource {
                url: url.clone(),
                code: code.clone(),
            });
            if graph.len() >= MAX_MODULES {
                let mut state = self.shared.borrow_mut();
                state.log_console("error", "module graph: module limit reached");
                break;
            }
            let Ok(base) = url::Url::parse(&url) else { continue };
            for specifier in chromatin_lite::js::extract_module_specifiers(&code) {
                let resolved = match base.join(&specifier) {
                    Ok(resolved) => resolved,
                    Err(_) => {
                        let mut state = self.shared.borrow_mut();
                        state.log_console("error", &format!("module {url}: invalid import specifier {specifier}"));
                        continue;
                    }
                };
                if resolved.scheme() != "http" && resolved.scheme() != "https" {
                    let mut state = self.shared.borrow_mut();
                    state.log_console("error", &format!("module {url}: unsupported import scheme for {specifier}"));
                    continue;
                }
                if allowed_origin.as_ref().map(|origin| origin != &resolved.origin()).unwrap_or(true) {
                    let mut state = self.shared.borrow_mut();
                    state.log_console("error", &format!("module {url}: cross-origin import blocked: {specifier}"));
                    continue;
                }
                if !visited.insert(resolved.to_string()) {
                    continue;
                }
                let fetched = {
                    let mut state = self.shared.borrow_mut();
                    let previous_lock = state.http.redirect_origin_lock.replace(allowed_origin_lock.clone().unwrap_or_default());
                    let result = state.http.request("GET", resolved.as_str(), &[], None, true, true);
                    state.http.redirect_origin_lock = previous_lock;
                    result
                };
                match fetched {
                    Ok(response) => queue.push_back((resolved.to_string(), response.text())),
                    Err(err) => {
                        let mut state = self.shared.borrow_mut();
                        state.log_console("error", &format!("module {}: {}", resolved, err.message));
                    }
                }
            }
        }
        graph
    }

    fn collect_scripts(&self) -> Vec<chromatin_lite::js::ScriptSource> {
        let script_nodes = {
            let state = self.shared.borrow();
            let mut nodes = Vec::new();
            state.dom.walk_elements(state.dom.root, &mut |id| {
                if state.dom.tag_name(id) == Some("script") {
                    nodes.push(id);
                }
            });
            nodes
        };
        let mut sources = Vec::new();
        for node in script_nodes {
            let (kind, src, inline_code, base_url) = {
                let state = self.shared.borrow();
                (
                    state.dom.attr(node, "type").unwrap_or("").to_ascii_lowercase(),
                    state.dom.attr(node, "src").map(str::to_string),
                    state.dom.text_content(node),
                    state.url.clone(),
                )
            };
            if !kind.is_empty()
                && !kind.contains("javascript")
                && !kind.contains("ecmascript")
                && kind != "module"
            {
                continue;
            }
            let is_module = kind == "module";
            if let Some(src) = src.filter(|value| !value.trim().is_empty()) {
                let resolved = match url::Url::parse(&base_url).and_then(|base| base.join(src.trim())) {
                    Ok(url) => url,
                    Err(_) => {
                        let mut state = self.shared.borrow_mut();
                        state.log_console("error", "script: invalid src URL");
                        continue;
                    }
                };
                let same_origin = url::Url::parse(&base_url)
                    .map(|base| base.origin() == resolved.origin())
                    .unwrap_or(false);
                if is_module && !same_origin {
                    let mut state = self.shared.borrow_mut();
                    state.log_console("error", &format!("module {}: cross-origin script blocked", resolved));
                    continue;
                }
                let fetched = {
                    let mut state = self.shared.borrow_mut();
                    let previous_lock = if is_module {
                        state.http.redirect_origin_lock.replace(resolved.origin().ascii_serialization())
                    } else {
                        None
                    };
                    let result = state.http.request(
                        "GET",
                        resolved.as_str(),
                        &[],
                        None,
                        same_origin,
                        same_origin,
                    );
                    if is_module {
                        state.http.redirect_origin_lock = previous_lock;
                    }
                    result
                };
                match fetched {
                    Ok(response) => {
                        let code = response.text();
                        let name = resolved.to_string();
                        let modules = if is_module {
                            self.collect_module_graph(&name, &code, &base_url)
                        } else {
                            Vec::new()
                        };
                        sources.push(chromatin_lite::js::ScriptSource {
                            code,
                            name,
                            module: is_module,
                            modules,
                        });
                    }
                    Err(err) => {
                        let mut state = self.shared.borrow_mut();
                        state.log_console("error", &format!("script {}: {}", resolved, err.message));
                    }
                }
            } else if is_module {
                let name = format!("{base_url}#inline-module-{node}");
                let modules = self.collect_module_graph(&name, &inline_code, &base_url);
                sources.push(chromatin_lite::js::ScriptSource {
                    code: inline_code,
                    name,
                    module: true,
                    modules,
                });
            } else {
                sources.push(chromatin_lite::js::ScriptSource {
                    code: inline_code,
                    name: "inline-script".to_string(),
                    module: false,
                    modules: Vec::new(),
                });
            }
        }
        sources
    }

    fn load_document(&mut self, html: String, url: String) -> WorkerOutcome {
        let epoch = self.shared.borrow().dom.epoch + 1;
        {
            let mut state = self.shared.borrow_mut();
            state.dom = chromatin_lite::dom_arena::DomDocument::parse(&html, epoch);
            state.url = url;
        }
        self.js = None;
        self.load_external_stylesheets();
        let needs_js = {
            let state = self.shared.borrow();
            page_needs_js(&state.dom)
        };
        if needs_js {
            let scripts = self.collect_scripts();
            let mut runtime = match chromatin_lite::js::JsRuntime::new(
                self.shared.clone(),
                self.script_time_ms,
                self.js_heap_bytes,
            ) {
                Ok(runtime) => runtime,
                Err(err) => {
                    return Err((-32002, format!("js_init_failed: {err}"), true));
                }
            };
            if let Err(err) = runtime.load_document_scripts(&scripts) {
                if err.starts_with("js_timeout") {
                    return Err((-32002, err, true));
                }
                return Err((-32002, format!("js_error: {err}"), true));
            }
            if let Err(err) = runtime.run_event_loop(800, 500) {
                if err.starts_with("js_timeout") {
                    return Err((-32002, err, true));
                }
                return Err((-32002, format!("js_error: {err}"), true));
            }
            self.js = Some(runtime);
        }
        let (final_url, title) = {
            let state = self.shared.borrow();
            let title = chromatin_lite::dom::extract_title_doc(&state.dom);
            (state.url.clone(), if title.is_empty() { "ChromatinLite".to_string() } else { title })
        };
        self.title = title.clone();
        Ok(json!({ "url": final_url, "title": title }))
    }

    fn ensure_js(&mut self) -> Result<(), (i64, String, bool)> {
        if self.js.is_none() {
            match chromatin_lite::js::JsRuntime::new(self.shared.clone(), self.script_time_ms, self.js_heap_bytes) {
                Ok(runtime) => self.js = Some(runtime),
                Err(err) => return Err((-32002, format!("js_init_failed: {err}"), true)),
            }
        }
        Ok(())
    }

    fn evaluate(&mut self, expression: &str) -> WorkerOutcome {
        self.ensure_js()?;
        let Some(runtime) = self.js.as_mut() else {
            return Err((-32002, "js_init_failed: runtime unavailable".to_string(), true));
        };
        match runtime.evaluate_awaitable(expression) {
            Ok(value) => Ok(value),
            Err(err) if err.starts_with("js_timeout") => Err((-32002, err, true)),
            Err(err) => Err((-32000, format!("JS error: {err}"), false)),
        }
    }

    fn dispatch_js_event(&mut self, node: usize, event_type: &str) -> Result<(), (i64, String, bool)> {
        if let Some(runtime) = self.js.as_mut() {
            if let Err(err) = runtime.dispatch_event(node, event_type) {
                if err.starts_with("js_timeout") {
                    return Err((-32002, err, true));
                }
                return Err((-32000, format!("JS error: {err}"), false));
            }
        }
        Ok(())
    }

    fn resolve_node(&self, selector: &str) -> Result<usize, (i64, String, bool)> {
        let state = self.shared.borrow();
        state
            .dom
            .query_selector(state.dom.root, selector)
            .ok_or_else(|| (-32000, format!("element_not_found: no element matches selector {selector}"), false))
    }

    fn validate_interactive(&self, node: usize) -> Result<(), (i64, String, bool)> {
        let state = self.shared.borrow();
        let styles = chromatin_lite::layout::compute_styles(&state.dom);
        let (code, message) = chromatin_lite::layout::check_visibility(&state.dom, node, &styles);
        if code != "ok" {
            return Err((-32000, format!("{code}: {message}"), false));
        }
        Ok(())
    }

    fn click(&mut self, selector: &str) -> WorkerOutcome {
        let node = self.resolve_node(selector)?;
        self.validate_interactive(node)?;
        let (tag, kind, layout_unsupported) = {
            let state = self.shared.borrow();
            let layout = match chromatin_lite::layout::compute_layout(&state.dom, 800.0) {
                Ok(layout) => layout,
                Err(err) => return Err((-32000, format!("{}: {}", err.code, err.message), false)),
            };
            let Some(item) = layout.box_for(node) else {
                return Err((-32000, "element_offscreen: element has no layout box".to_string(), false));
            };
            let x = item.x + item.width / 2.0;
            let y = item.y + item.height / 2.0;
            if x < 0.0 || y < 0.0 || x > layout.viewport_width || y > layout.viewport_height {
                return Err((-32000, "element_offscreen: element center is outside the viewport".to_string(), false));
            }
            if let Some(hit) = layout.hit_test(x, y) {
                let hit_is_self_or_descendant = {
                    let mut current = Some(hit);
                    let mut found = false;
                    while let Some(id) = current {
                        if id == node {
                            found = true;
                            break;
                        }
                        current = state.dom.node(id).and_then(|item| item.parent);
                    }
                    found
                };
                if !hit_is_self_or_descendant {
                    return Err((
                        -32000,
                        "element_covered: element is covered by another element at its click point".to_string(),
                        false,
                    ));
                }
            }
            let tag = state.dom.tag_name(node).unwrap_or("").to_string();
            let kind = state
                .dom
                .attr(node, "type")
                .unwrap_or("")
                .to_ascii_lowercase();
            (tag, kind, false)
        };
        let _ = layout_unsupported;
        if tag == "input" && (kind == "checkbox" || kind == "radio") {
            let mut state = self.shared.borrow_mut();
            let checked = state.dom.has_attr(node, "checked");
            if checked {
                let _ = state.dom.remove_attr(node, "checked");
            } else {
                let _ = state.dom.set_attr(node, "checked", "");
            }
        }
        self.dispatch_js_event(node, "click")?;
        Ok(json!({ "clicked": true, "nodeId": node as u64, "tag": tag }))
    }

    fn fill_or_type(&mut self, selector: &str, text: &str, append: bool) -> WorkerOutcome {
        let node = self.resolve_node(selector)?;
        self.validate_interactive(node)?;
        let (tag, new_value) = {
            let mut state = self.shared.borrow_mut();
            let tag = state.dom.tag_name(node).unwrap_or("").to_string();
            let editable = matches!(tag.as_str(), "input" | "textarea")
                || state
                    .dom
                    .attr(node, "contenteditable")
                    .map(|value| value != "false")
                    .unwrap_or(false);
            if !editable {
                return Err((
                    -32000,
                    format!("not_editable: element <{tag}> does not accept text input"),
                    false,
                ));
            }
            if tag == "input" {
                let kind = state.dom.attr(node, "type").unwrap_or("text").to_ascii_lowercase();
                if matches!(kind.as_str(), "checkbox" | "radio" | "file" | "hidden" | "submit" | "button") {
                    return Err((-32000, format!("not_editable: input type {kind} does not accept text"), false));
                }
            }
            let current = state.dom.attr(node, "value").unwrap_or("").to_string();
            let new_value = if append { format!("{current}{text}") } else { text.to_string() };
            if matches!(tag.as_str(), "input" | "textarea") {
                let _ = state.dom.set_attr(node, "value", &new_value);
            } else {
                let _ = state.dom.set_text_content(node, &new_value);
            }
            (tag, new_value)
        };
        let _ = tag;
        self.dispatch_js_event(node, "input")?;
        self.dispatch_js_event(node, "change")?;
        Ok(json!({ "filled": true, "value": new_value, "nodeId": node as u64 }))
    }

    fn layout_json(&self) -> WorkerOutcome {
        let state = self.shared.borrow();
        let layout = match chromatin_lite::layout::compute_layout(&state.dom, 800.0) {
            Ok(layout) => layout,
            Err(err) => return Err((-32000, format!("{}: {}", err.code, err.message), false)),
        };
        let items: Vec<Value> = layout
            .items
            .iter()
            .map(|item| {
                json!({
                    "node": item.node as u64,
                    "parent": item.parent_node.map(|id| id as u64),
                    "tag": item.tag,
                    "text": item.text,
                    "x": item.x,
                    "y": item.y,
                    "width": item.width,
                    "height": item.height,
                    "visible": item.visible,
                })
            })
            .collect();
        Ok(json!({ "viewportWidth": layout.viewport_width, "viewportHeight": layout.viewport_height, "items": items }))
    }

    fn screenshot_base64(&self) -> WorkerOutcome {
        let state = self.shared.borrow();
        let (png, redacted) = match chromatin_lite::render::render_png(&state.dom, 800.0) {
            Ok(result) => result,
            Err(err) => return Err((-32000, format!("{}: {}", err.code, err.message), false)),
        };
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &png);
        Ok(json!({ "data": encoded, "bytes": png.len(), "mime": "image/png", "redacted": redacted }))
    }

    fn pdf_base64(&self) -> WorkerOutcome {
        let state = self.shared.borrow();
        let (pdf, redacted) = match chromatin_lite::render::render_pdf(&state.dom, 800.0) {
            Ok(result) => result,
            Err(err) => return Err((-32000, format!("{}: {}", err.code, err.message), false)),
        };
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &pdf);
        Ok(json!({ "data": encoded, "bytes": pdf.len(), "mime": "application/pdf", "redacted": redacted }))
    }
}

fn run_worker(allow_private_network: bool, heap_bytes: u64, time_ms: u64, rss_bytes: u64, script_time_ms: u64) {
    HEAP_LIMIT.store(heap_bytes as usize, Ordering::SeqCst);
    if let Err(message) = chromatin_lite::sandbox::apply_worker_sandbox(heap_bytes, time_ms, rss_bytes) {
        eprintln!("worker sandbox failed: {message}");
        std::process::exit(4);
    }
    let mut state = WorkerState::new(allow_private_network, heap_bytes, script_time_ms);
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(err) => {
                let _ = writeln!(stdout, "{}", json!({ "ok": false, "code": -32700, "message": format!("parse_error: {err}") }));
                let _ = stdout.flush();
                continue;
            }
        };
        let id = message.get("id").cloned().unwrap_or(json!(0));
        let cmd = message.get("cmd").and_then(Value::as_str).unwrap_or("");
        let mut stop_after = false;
        let outcome: WorkerOutcome = match cmd {
            "close" => {
                stop_after = true;
                Ok(json!({}))
            }
            "reset" => {
                let epoch = state.shared.borrow().dom.epoch + 1;
                {
                    let mut shared = state.shared.borrow_mut();
                    shared.dom = chromatin_lite::dom_arena::DomDocument::empty(epoch);
                    shared.url = "about:blank".to_string();
                }
                state.js = None;
                state.title.clear();
                Ok(json!({}))
            }
            "navigate" => {
                let url = message.get("url").and_then(Value::as_str).unwrap_or("about:blank").to_string();
                let fetched = {
                    let mut shared = state.shared.borrow_mut();
                    shared.http.fetch(&url)
                };
                match fetched {
                    Ok(response) => {
                        let html = response.text();
                        let final_url = response.url.clone();
                        state.load_document(html, final_url)
                    }
                    Err(err) => Err((-32000, format!("{}: {}", err.code, err.message), false)),
                }
            }
            "text" => Ok(json!(chromatin_lite::dom::extract_text_doc(&state.shared.borrow().dom))),
            "markdown" => Ok(json!(chromatin_lite::dom::extract_markdown_doc(&state.shared.borrow().dom))),
            "links" => Ok(json!(chromatin_lite::dom::extract_links_doc(&state.shared.borrow().dom))),
            "forms" => Ok(json!(chromatin_lite::dom::extract_forms_doc(&state.shared.borrow().dom))),
            "snapshot" => Ok(chromatin_lite::dom::accessibility_snapshot_doc(&state.shared.borrow().dom)),
            "evaluate" => {
                let expression = message.get("expression").and_then(Value::as_str).unwrap_or("");
                state.evaluate(expression)
            }
            "pageInfo" => {
                let shared = state.shared.borrow();
                Ok(json!({ "url": shared.url, "title": chromatin_lite::dom::extract_title_doc(&shared.dom) }))
            }
            "click" => {
                let selector = message.get("selector").and_then(Value::as_str).unwrap_or("");
                state.click(selector)
            }
            "fill" => {
                let selector = message.get("selector").and_then(Value::as_str).unwrap_or("");
                let value = message.get("value").and_then(Value::as_str).unwrap_or("");
                state.fill_or_type(selector, value, false)
            }
            "type" => {
                let selector = message.get("selector").and_then(Value::as_str).unwrap_or("");
                let text = message.get("text").and_then(Value::as_str).unwrap_or("");
                state.fill_or_type(selector, text, true)
            }
            "layout" => state.layout_json(),
            "screenshot" => state.screenshot_base64(),
            "pdf" => state.pdf_base64(),
            "computedStyle" => {
                let selector = message.get("selector").and_then(Value::as_str).unwrap_or("");
                let node = match state.resolve_node(selector) {
                    Ok(node) => node,
                    Err(err) => {
                        let response = json!({ "id": id, "ok": false, "code": err.0, "message": err.1 });
                        let _ = writeln!(stdout, "{response}");
                        let _ = stdout.flush();
                        continue;
                    }
                };
                let style = state.shared.borrow().dom.node(node).map(|_| {
                    chromatin_lite::cmd_computed_style(&state.shared.borrow().dom, node)
                });
                Ok(style.unwrap_or(Value::Null))
            }
            other => Err((-32601, format!("Unknown worker command: {other}"), false)),
        };
        let response = match outcome {
            Ok(result) => json!({ "id": id, "ok": true, "result": result }),
            Err((code, msg, fatal)) => {
                if fatal {
                    stop_after = true;
                }
                json!({ "id": id, "ok": false, "code": code, "message": msg })
            }
        };
        if writeln!(stdout, "{response}").is_err() || stdout.flush().is_err() {
            break;
        }
        if stop_after {
            break;
        }
    }
}

fn kill_pid(pid: u32) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).status();
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
    }
}

fn process_cpu_ms(pid: u32) -> Option<u64> {
    #[cfg(unix)]
    {
        let output = Command::new("ps").args(["-o", "cputime=", "-p", &pid.to_string()]).output().ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let parts: Vec<&str> = text.split(':').collect();
        let ms = match parts.as_slice() {
            [m, s] => m.parse::<f64>().ok()? * 60_000.0 + s.parse::<f64>().ok()? * 1000.0,
            [h, m, s] => {
                h.parse::<f64>().ok()? * 3_600_000.0
                    + m.parse::<f64>().ok()? * 60_000.0
                    + s.parse::<f64>().ok()? * 1000.0
            }
            _ => return None,
        };
        Some(ms.round() as u64)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        None
    }
}

fn parse_u64_arg(args: &[String], name: &str, default: u64) -> u64 {
    args.iter()
        .position(|arg| arg == name)
        .and_then(|index| args.get(index + 1))
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("manifest") => {
            println!("{}", manifest());
        }
        Some("__worker") => {
            let allow_private = args.iter().any(|arg| arg == "--allow-private-network");
            let heap_bytes = parse_u64_arg(&args, "--heap-bytes", DEFAULT_WORKER_HEAP_BYTES);
            let time_ms = parse_u64_arg(&args, "--time-ms", DEFAULT_WORKER_TIME_MS);
            let rss_bytes = parse_u64_arg(&args, "--rss-bytes", DEFAULT_WORKER_RSS_BYTES);
            let script_time_ms = parse_u64_arg(&args, "--script-time-ms", DEFAULT_WORKER_SCRIPT_TIME_MS);
            run_worker(allow_private, heap_bytes, time_ms, rss_bytes, script_time_ms);
        }
        Some("serve") => {
            let options = ServerOptions {
                port: parse_u64_arg(&args, "--port", 0) as u16,
                allow_private_network: args.iter().any(|arg| arg == "--allow-private-network"),
                exit_on_stdin_eof: args.iter().any(|arg| arg == "--exit-on-stdin-eof"),
                max_workers: parse_u64_arg(&args, "--max-workers", DEFAULT_MAX_WORKERS as u64) as usize,
                max_workers_per_tenant: parse_u64_arg(
                    &args,
                    "--max-workers-per-tenant",
                    DEFAULT_MAX_WORKERS_PER_TENANT as u64,
                ) as usize,
                max_queue: parse_u64_arg(&args, "--max-queue", DEFAULT_MAX_QUEUE as u64) as usize,
                aggregate_rss_bytes: parse_u64_arg(&args, "--aggregate-rss-bytes", DEFAULT_AGGREGATE_RSS_BYTES),
                aggregate_cpu_ms: parse_u64_arg(&args, "--aggregate-cpu-ms", DEFAULT_AGGREGATE_CPU_MS),
                worker_time_ms: parse_u64_arg(&args, "--worker-time-ms", DEFAULT_WORKER_TIME_MS),
                worker_script_time_ms: parse_u64_arg(&args, "--worker-script-time-ms", DEFAULT_WORKER_SCRIPT_TIME_MS),
                worker_rss_bytes: parse_u64_arg(&args, "--worker-rss-bytes", DEFAULT_WORKER_RSS_BYTES),
                worker_heap_bytes: parse_u64_arg(&args, "--worker-heap-bytes", DEFAULT_WORKER_HEAP_BYTES),
            };
            if let Err(err) = run_server(options) {
                eprintln!("chromatin-lite serve failed: {err}");
                std::process::exit(1);
            }
        }
        _ => {
            println!("{}", manifest());
        }
    }
}

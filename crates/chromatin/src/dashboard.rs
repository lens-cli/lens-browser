use std::io::{Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::time::Duration;

use chromatin_core::daemon::ensure_daemon;
use chromatin_core::error::{EXIT_FAILURE, EXIT_USAGE, LensError};
use chromatin_core::{ProfileStore, SessionStore};
use serde_json::{Value, json};

const DASHBOARD_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>Chromatin Dashboard</title>
<style>
  :root { color-scheme: dark; --bg:#0d1117; --panel:#161b22; --line:#30363d; --text:#e6edf3; --muted:#8b949e; --accent:#58a6ff; --danger:#f85149; --ok:#3fb950; }
  * { box-sizing: border-box; }
  body { margin:0; font-family: ui-sans-serif, system-ui, sans-serif; background:var(--bg); color:var(--text); }
  header { padding:16px 24px; border-bottom:1px solid var(--line); display:flex; justify-content:space-between; align-items:center; }
  h1 { font-size:18px; margin:0; }
  main { display:grid; grid-template-columns: minmax(280px, 1fr) minmax(320px, 1.4fr); gap:16px; padding:16px 24px; }
  section { background:var(--panel); border:1px solid var(--line); border-radius:8px; padding:16px; }
  h2 { font-size:14px; margin:0 0 12px; color:var(--muted); text-transform:uppercase; letter-spacing:.05em; }
  table { width:100%; border-collapse:collapse; font-size:13px; }
  th, td { text-align:left; padding:6px 8px; border-bottom:1px solid var(--line); }
  .badge { padding:2px 6px; border-radius:10px; font-size:11px; border:1px solid var(--line); }
  .badge.running { color:var(--ok); border-color:var(--ok); }
  .badge.handoff { color:var(--danger); border-color:var(--danger); }
  button { background:var(--panel); color:var(--text); border:1px solid var(--line); border-radius:6px; padding:6px 10px; cursor:pointer; font-size:12px; }
  button.primary { border-color:var(--accent); color:var(--accent); }
  #live { width:100%; border:1px solid var(--line); border-radius:6px; background:#000; min-height:180px; display:block; }
  .meta { color:var(--muted); font-size:12px; margin-top:8px; display:flex; gap:12px; flex-wrap:wrap; }
  .handoff-box { margin-top:12px; padding:10px; border:1px solid var(--danger); border-radius:6px; }
  .row { display:flex; gap:8px; align-items:center; flex-wrap:wrap; }
</style>
</head>
<body>
<header>
  <h1>Chromatin</h1>
  <span id="daemon" class="badge">connecting…</span>
</header>
<main>
  <section>
    <h2>Profiles and sessions</h2>
    <table>
      <thead><tr><th>Name / ID</th><th>Mode</th><th>Engine</th><th>State</th><th></th></tr></thead>
      <tbody id="profiles"></tbody>
    </table>
    <div id="handoff-panel"></div>
  </section>
  <section>
    <h2>Live session view</h2>
    <img id="live" alt="Live browser session" />
    <div class="meta">
      <span id="live-title">No running session selected</span>
      <span id="live-url"></span>
    </div>
  </section>
</main>
<script>
const state = { selectedProfile: null, handoff: null };
async function api(path, options) {
  const response = await fetch(path, Object.assign({ headers: { 'X-Chromatin-Dashboard': '1' } }, options || {}));
  const text = await response.text();
  try { return JSON.parse(text); } catch (_) { return { error: { message: text || ('HTTP ' + response.status) } }; }
}
function escapeHtml(value) {
  return String(value ?? '').replace(/[&<>"']/g, ch => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[ch]));
}
async function refreshStatus() {
  const data = await api('/api/status');
  if (!data.ok) { document.getElementById('daemon').textContent = data.error ? data.error.message : 'unavailable'; return; }
  document.getElementById('daemon').textContent = 'daemon ' + (data.daemon && data.daemon.daemonId ? data.daemon.daemonId.slice(0, 10) : 'online');
  const rows = [];
  const sessions = data.sessions || [];
  const profileStates = data.profiles || {};
  const names = new Set([...Object.keys(profileStates), ...sessions.map(s => s.profile).filter(Boolean)]);
  for (const name of names) {
    const active = profileStates[name] || {};
    const handoffState = active.handoff && active.handoff.state && active.handoff.state.state;
    const session = sessions.find(s => s.profile === name);
    const running = Boolean(active.running);
    const engine = active.engine || (session && session.engine) || (session && session.ephemeral ? 'lite' : 'chromium');
    const mode = active.mode || (session && session.mode) || 'headless';
    const badge = handoffState ? '<span class="badge handoff">' + escapeHtml(handoffState) + '</span>' : '<span class="badge ' + (running ? 'running' : '') + '">' + (running ? 'running' : 'stopped') + '</span>';
    rows.push('<tr><td>' + escapeHtml(name) + '</td><td>' + escapeHtml(mode) + '</td><td>' + escapeHtml(engine) + '</td><td>' + badge + '</td><td><button class="primary" data-profile="' + escapeHtml(name) + '">View</button></td></tr>');
    if (handoffState && !state.selectedProfile) state.selectedProfile = name;
  }
  for (const session of sessions) {
    if (session.profile) continue;
    const engine = session.engine || (session.ephemeral ? 'lite' : 'chromium');
    rows.push('<tr><td>' + escapeHtml(session.id) + '</td><td>' + escapeHtml(session.mode) + '</td><td>' + escapeHtml(engine) + '</td><td><span class="badge ' + (session.running ? 'running' : '') + '">' + (session.running ? 'running' : 'stopped') + '</span></td><td></td></tr>');
  }
  if (!rows.length) rows.push('<tr><td colspan="5">No profiles yet. Create one with profile.create.</td></tr>');
  document.getElementById('profiles').innerHTML = rows.join('');
  for (const button of document.querySelectorAll('#profiles button[data-profile]')) {
    button.addEventListener('click', () => { state.selectedProfile = button.dataset.profile; refreshStatus(); });
  }
  const active = state.selectedProfile ? profileStates[state.selectedProfile] : null;
  const handoff = active && active.handoff && active.handoff.state;
  if (handoff) {
    document.getElementById('handoff-panel').innerHTML = '<div class="handoff-box"><strong>Handoff: ' + escapeHtml(handoff.state) + '</strong> for ' + escapeHtml(state.selectedProfile) + '<div class="row" style="margin-top:8px"><button class="primary" id="complete-handoff">Complete &amp; resume headless</button><button id="cancel-handoff">Cancel handoff</button></div></div>';
    document.getElementById('complete-handoff').addEventListener('click', () => act('complete'));
    document.getElementById('cancel-handoff').addEventListener('click', () => act('cancel'));
  } else {
    document.getElementById('handoff-panel').innerHTML = '';
  }
}
async function act(action) {
  const profile = state.selectedProfile;
  if (!profile) return;
  await api('/api/handoff/' + encodeURIComponent(profile) + '/' + action, { method: 'POST' });
  refreshStatus();
}
async function refreshFrame() {
  if (!state.selectedProfile) return;
  const response = await fetch('/api/frame/' + encodeURIComponent(state.selectedProfile));
  if (!response.ok) {
    document.getElementById('live').removeAttribute('src');
    document.getElementById('live-title').textContent = 'No running Chromium session for ' + state.selectedProfile;
    document.getElementById('live-url').textContent = '';
    return;
  }
  const data = await response.json();
  if (!data.ok) return;
  document.getElementById('live').src = 'data:' + data.mime + ';base64,' + data.imageBase64;
  document.getElementById('live-title').textContent = data.title || '';
  document.getElementById('live-url').textContent = data.url || '';
  state.selectedProfile = state.selectedProfile || data.profile;
}
refreshStatus().then(refreshFrame);
setInterval(refreshStatus, 1200);
setInterval(refreshFrame, 600);
</script>
</body>
</html>
"##;

fn daemon_call(method: &str, params: Value) -> Result<Value, LensError> {
    let mut client = ensure_daemon()?;
    client.request(method, params)
}

fn status_response(code: u16, reason: &str, body: &str, content_type: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn read_request(stream: &mut TcpStream) -> Result<(String, String, Vec<(String, String)>), (u16, &'static str)> {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        let read = stream.read(&mut chunk).map_err(|err| {
            if matches!(err.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) {
                (408, "Request Timeout")
            } else {
                (400, "Bad Request")
            }
        })?;
        if read == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..read]);
        if raw.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if raw.len() > 32_768 {
            return Err((431, "Request Header Fields Too Large"));
        }
    }
    let text = String::from_utf8_lossy(&raw);
    let header_text = text.split("\r\n\r\n").next().unwrap_or("");
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return Err((400, "Bad Request"));
    }
    let method = parts[0].to_string();
    let path = parts[1].split('?').next().unwrap_or("/").to_string();
    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    Ok((method, path, headers))
}

fn dashboard_status() -> Result<Value, LensError> {
    let profiles = ProfileStore::new();
    let sessions_store = SessionStore::new();
    let daemon_info = daemon_call("status", json!({})).unwrap_or(Value::Null);
    let sessions = daemon_call("session.list", json!({}))
        .ok()
        .and_then(|value| value.get("sessions").cloned())
        .or_else(|| sessions_store.list().ok().map(|items| json!(items)))
        .unwrap_or(json!([]));
    let engines = daemon_call("engine.list", json!({}))
        .ok()
        .and_then(|value| value.get("engines").cloned())
        .unwrap_or(json!([]));
    let mut profile_states = serde_json::Map::new();
    for record in profiles.list().unwrap_or_default() {
        let name = record.name.clone();
        let handoff = daemon_call("handoff.status", json!({ "profile": name })).unwrap_or(Value::Null);
        let session = sessions
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item.get("profile").and_then(Value::as_str) == Some(name.as_str()))
            })
            .cloned();
        let session_id = session.as_ref().and_then(|item| item.get("id").and_then(Value::as_str));
        let active = match session_id {
            Some(id) => daemon_call("session.status", json!({ "sessionId": id }))
                .ok()
                .and_then(|value| value.get("active").cloned())
                .unwrap_or(Value::Null),
            None => Value::Null,
        };
        let running = !active.is_null() && active.as_object().map(|object| !object.is_empty()).unwrap_or(false);
        profile_states.insert(
            name,
            json!({
                "running": running,
                "mode": active.get("mode").cloned().unwrap_or_else(|| session.as_ref().and_then(|item| item.get("mode").cloned()).unwrap_or(json!("headless"))),
                "engine": active.get("engine").cloned().unwrap_or_else(|| json!(if session.as_ref().and_then(|item| item.get("ephemeral")).and_then(Value::as_bool).unwrap_or(false) { "lite" } else { "chromium" })),
                "handoff": handoff,
                "session": session,
            }),
        );
    }
    Ok(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "daemon": daemon_info,
        "profiles": profile_states,
        "sessions": sessions,
        "engines": engines,
    }))
}

fn handle_connection(mut stream: TcpStream, port: u16) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let (method, path, headers) = match read_request(&mut stream) {
        Ok(value) => value,
        Err((code, reason)) => {
            let _ = stream.write_all(&status_response(code, reason, &json!({"ok":false,"error":reason}).to_string(), "application/json"));
            return;
        }
    };
    let header = |name: &str| -> Option<&str> {
        headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    };
    let allowed_hosts = [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ];
    let host = header("host").unwrap_or("");
    if !allowed_hosts.iter().any(|allowed| allowed.eq_ignore_ascii_case(host)) {
        let _ = stream.write_all(&status_response(403, "Forbidden", &json!({"ok":false,"error":"host_not_allowed"}).to_string(), "application/json"));
        return;
    }
    if let Some(origin) = header("origin") {
        let allowed_origins: Vec<String> = allowed_hosts.iter().map(|value| format!("http://{value}")).collect();
        if !allowed_origins.iter().any(|allowed| allowed.eq_ignore_ascii_case(origin)) {
            let _ = stream.write_all(&status_response(403, "Forbidden", &json!({"ok":false,"error":"origin_not_allowed"}).to_string(), "application/json"));
            return;
        }
    }
    if method == "GET" && (path == "/" || path == "/index.html") {
        let _ = stream.write_all(&status_response(200, "OK", DASHBOARD_HTML, "text/html; charset=utf-8"));
        return;
    }
    if method == "GET" && path == "/api/status" {
        match dashboard_status() {
            Ok(value) => {
                let _ = stream.write_all(&status_response(200, "OK", &value.to_string(), "application/json"));
            }
            Err(err) => {
                let _ = stream.write_all(&status_response(500, "Internal Server Error", &json!({"ok":false,"error":{"code":err.code,"message":err.message}}).to_string(), "application/json"));
            }
        }
        return;
    }
    if method == "GET" && path == "/api/frame" {
        // Profile query is parsed from raw request line in read_request? we stripped query; accept session via ? is not available.
        // Use referer-free polling with profile header supplied by client fallback: callers pass /api/frame?profile= so read again from raw is needed.
        let _ = stream.write_all(&status_response(400, "Bad Request", &json!({"ok":false,"error":"profile_query_required"}).to_string(), "application/json"));
        return;
    }
    if path.starts_with("/api/frame/") && method == "GET" {
        let profile = path.trim_start_matches("/api/frame/").to_string();
        match daemon_call("page.frame", json!({ "profile": profile })) {
            Ok(mut value) => {
                if let Some(object) = value.as_object_mut() {
                    object.insert("ok".to_string(), Value::Bool(true));
                    object.insert("profile".to_string(), json!(profile));
                }
                let _ = stream.write_all(&status_response(200, "OK", &value.to_string(), "application/json"));
            }
            Err(err) => {
                let _ = stream.write_all(&status_response(404, "Not Found", &json!({"ok":false,"error":{"code":err.code,"message":err.message}}).to_string(), "application/json"));
            }
        }
        return;
    }
    if method == "POST" && path.starts_with("/api/handoff/") {
        if header("x-chromatin-dashboard").unwrap_or("") != "1" {
            let _ = stream.write_all(&status_response(403, "Forbidden", &json!({"ok":false,"error":"missing_dashboard_header"}).to_string(), "application/json"));
            return;
        }
        let rest = path.trim_start_matches("/api/handoff/");
        if let Some((profile, action)) = rest.rsplit_once('/') {
            let method_name = match action {
                "complete" => Some("handoff.complete"),
                "cancel" => Some("handoff.cancel"),
                _ => None,
            };
            if let Some(method_name) = method_name {
                match daemon_call(method_name, json!({ "profile": profile })) {
                    Ok(value) => {
                        let mut response = value;
                        if let Some(object) = response.as_object_mut() {
                            object.insert("ok".to_string(), Value::Bool(true));
                        }
                        let _ = stream.write_all(&status_response(200, "OK", &response.to_string(), "application/json"));
                    }
                    Err(err) => {
                        let code = if err.code == "handoff_not_active" { 409 } else { 500 };
                        let reason = if code == 409 { "Conflict" } else { "Internal Server Error" };
                        let _ = stream.write_all(&status_response(code, reason, &json!({"ok":false,"error":{"code":err.code,"message":err.message}}).to_string(), "application/json"));
                    }
                }
                return;
            }
        }
        let _ = stream.write_all(&status_response(404, "Not Found", &json!({"ok":false,"error":"not_found"}).to_string(), "application/json"));
        return;
    }
    let _ = stream.write_all(&status_response(404, "Not Found", &json!({"ok":false,"error":"not_found"}).to_string(), "application/json"));
}

pub fn run(args: &[String]) -> Result<(), LensError> {
    let mut bind = "127.0.0.1".to_string();
    let mut port: u16 = 8766;
    let mut allow_non_loopback = false;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--bind" => {
                bind = args.get(index + 1).cloned().ok_or_else(|| LensError::usage("usage", "--bind requires a value."))?;
                index += 2;
            }
            "--port" => {
                port = args
                    .get(index + 1)
                    .and_then(|value| value.parse().ok())
                    .ok_or_else(|| LensError::usage("usage", "--port requires a number."))?;
                index += 2;
            }
            "--allow-non-loopback" => {
                allow_non_loopback = true;
                index += 1;
            }
            other => return Err(LensError::usage("usage", format!("Unknown dashboard flag: {other}"))),
        }
    }
    let bind_ip: IpAddr = if bind == "localhost" {
        "127.0.0.1".parse().unwrap()
    } else {
        bind.parse()
            .map_err(|_| LensError::usage("usage", format!("--bind must be an IP address or localhost, got {bind}")))?
    };
    if !bind_ip.is_loopback() && !allow_non_loopback {
        return Err(LensError::new(
            "non_loopback_bind_refused",
            "Dashboard only binds loopback by default; pass --allow-non-loopback explicitly to override.",
            EXIT_USAGE,
        ));
    }
    let listener = TcpListener::bind((bind_ip, port)).map_err(|err| LensError::new("bind_failed", err.to_string(), EXIT_FAILURE))?;
    let actual_port = listener.local_addr()?.port();
    println!(
        "{}",
        json!({
            "listening": true,
            "bind": bind_ip.to_string(),
            "port": actual_port,
            "url": format!("http://{}:{}/", if bind_ip.is_ipv6() { format!("[{}]", bind_ip) } else { bind_ip.to_string() }, actual_port),
            "version": env!("CARGO_PKG_VERSION"),
        })
    );
    let _ = std::io::stdout().flush();
    for stream in listener.incoming().flatten() {
        std::thread::spawn(move || handle_connection(stream, actual_port));
    }
    Ok(())
}

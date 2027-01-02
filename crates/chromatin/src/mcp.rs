use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::time::Duration;

use chromatin_core::daemon::ensure_daemon;
use chromatin_core::error::{EXIT_FAILURE, EXIT_USAGE, LensError};
use serde_json::{Value, json};

pub const SKILL_MARKDOWN: &str = include_str!("../../../skills/chromatin/SKILL.md");
pub const SKILL_NAME: &str = "chromatin";

fn tool_list() -> Value {
    let tool = |name: &str, description: &str, properties: Value, required: Vec<&str>| {
        json!({
            "name": name,
            "description": description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required,
            }
        })
    };
    let profile_or_session = json!({
        "profile": {"type": "string"},
        "session": {"type": "string"},
    });
    let props = |extra: Value| -> Value {
        let mut base = profile_or_session.clone();
        if let (Some(base_map), Some(extra_map)) = (base.as_object_mut(), extra.as_object()) {
            for (key, value) in extra_map {
                base_map.insert(key.clone(), value.clone());
            }
        }
        base
    };
    json!({
        "tools": [
            tool("chromatin_profile_create", "Create a persistent browser profile", json!({"name": {"type": "string"}}), vec!["name"]),
            tool("chromatin_open", "Open a URL in the profile's browser or lite session", props(json!({"url": {"type": "string"}})), vec!["url"]),
            tool("chromatin_text", "Read the visible text of the current page", props(json!({})), vec![]),
            tool("chromatin_inspect", "Return the semantic page snapshot with stable element refs", props(json!({})), vec![]),
            tool("chromatin_find", "Find refs by role or accessible name", props(json!({"query": {"type": "string"}})), vec!["query"]),
            tool("chromatin_get", "Get url, title, ready, or scrollY", props(json!({"what": {"type": "string"}})), vec!["what"]),
            tool("chromatin_click", "Click an element by ref from chromatin_inspect", props(json!({"ref": {"type": "string"}})), vec!["ref"]),
            tool("chromatin_dblclick", "Double-click an element by ref", props(json!({"ref": {"type": "string"}})), vec!["ref"]),
            tool("chromatin_fill", "Fill an input by ref with a value", props(json!({"ref": {"type": "string"}, "value": {"type": "string"}})), vec!["ref", "value"]),
            tool("chromatin_type", "Type text into an element by ref", props(json!({"ref": {"type": "string"}, "text": {"type": "string"}})), vec!["ref", "text"]),
            tool("chromatin_focus", "Focus an element by ref", props(json!({"ref": {"type": "string"}})), vec!["ref"]),
            tool("chromatin_press", "Press a keyboard key in the page", props(json!({"key": {"type": "string"}})), vec!["key"]),
            tool("chromatin_keyboard", "Send a keyboard chord such as Control+A", props(json!({"combo": {"type": "string"}})), vec!["combo"]),
            tool("chromatin_hover", "Hover an element by ref", props(json!({"ref": {"type": "string"}})), vec!["ref"]),
            tool("chromatin_select", "Select an option by ref and value", props(json!({"ref": {"type": "string"}, "value": {"type": "string"}})), vec!["ref", "value"]),
            tool("chromatin_check", "Check a checkbox by ref", props(json!({"ref": {"type": "string"}})), vec!["ref"]),
            tool("chromatin_uncheck", "Uncheck a checkbox by ref", props(json!({"ref": {"type": "string"}})), vec!["ref"]),
            tool("chromatin_scroll", "Scroll the page up, down, top, or bottom", props(json!({"direction": {"type": "string"}, "amount": {"type": "number"}})), vec!["direction"]),
            tool("chromatin_wait", "Wait for a selector to appear", props(json!({"selector": {"type": "string"}, "timeoutMs": {"type": "integer"}})), vec!["selector"]),
            tool("chromatin_wait_text", "Wait for page text to appear", props(json!({"text": {"type": "string"}, "timeoutMs": {"type": "integer"}})), vec!["text"]),
            tool("chromatin_wait_network", "Wait for a matching resource timing entry", props(json!({"pattern": {"type": "string"}, "timeoutMs": {"type": "integer"}})), vec!["pattern"]),
            tool("chromatin_eval", "Evaluate JavaScript in the page", props(json!({"expression": {"type": "string"}})), vec!["expression"]),
            tool("chromatin_screenshot", "Save a redacted PNG screenshot to a path", props(json!({"path": {"type": "string"}})), vec!["path"]),
            tool("chromatin_pdf", "Save a redacted PDF to a path", props(json!({"path": {"type": "string"}})), vec!["path"]),
            tool("chromatin_network", "Capture a redacted network request/response list (reloads page)", props(json!({})), vec![]),
            tool("chromatin_route", "Block or mock requests matching a pattern", props(json!({"pattern": {"type": "string"}, "action": {"type": "string"}, "status": {"type": "integer"}, "body": {"type": "string"}})), vec!["pattern", "action"]),
            tool("chromatin_console", "Capture console messages and page errors", props(json!({})), vec![]),
            tool("chromatin_errors", "Capture redacted errors", props(json!({})), vec![]),
            tool("chromatin_frames", "List frames", props(json!({})), vec![]),
            tool("chromatin_frame_text", "Read visible text from a frame", props(json!({"frame": {"type": "string"}})), vec!["frame"]),
            tool("chromatin_dialog_policy", "Set dialog handling policy (accept/dismiss/clear)", props(json!({"action": {"type": "string"}, "promptText": {"type": "string"}})), vec!["action"]),
            tool("chromatin_dialogs", "Read captured dialog events", props(json!({})), vec![]),
            tool("chromatin_storage_get", "Read localStorage key", props(json!({"key": {"type": "string"}})), vec!["key"]),
            tool("chromatin_storage_set", "Write localStorage key", props(json!({"key": {"type": "string"}, "value": {"type": "string"}})), vec!["key", "value"]),
            tool("chromatin_cookies_get", "Read document cookies", props(json!({})), vec![]),
            tool("chromatin_cookies_set", "Set a document cookie", props(json!({"cookie": {"type": "string"}})), vec!["cookie"]),
            tool("chromatin_clipboard_write", "Write text to clipboard", props(json!({"text": {"type": "string"}})), vec!["text"]),
            tool("chromatin_clipboard_read", "Read clipboard text", props(json!({})), vec![]),
            tool("chromatin_vitals", "Read performance vitals and metrics", props(json!({})), vec![]),
            tool("chromatin_a11y", "Run accessibility report", props(json!({})), vec![]),
            tool("chromatin_trace", "Record a redacted Chrome trace to a file", props(json!({"path": {"type": "string"}})), vec!["path"]),
            tool("chromatin_profiler", "Record a redacted CPU profile to a file", props(json!({"path": {"type": "string"}, "durationMs": {"type": "integer"}})), vec!["path"]),
            tool("chromatin_handoff", "Start or complete a human handoff", props(json!({"action": {"type": "string"}, "mode": {"type": "string"}})), vec!["action"]),
            tool("chromatin_tabs", "List browser tabs for a profile", props(json!({})), vec![]),
            tool("chromatin_browser_start", "Start the profile browser (headless or headed)", props(json!({"mode": {"type": "string"}})), vec![]),
            tool("chromatin_browser_stop", "Stop the profile browser", props(json!({})), vec![]),
            tool("chromatin_batch_text", "Read text across URLs using isolated lite workers", json!({"urls": {"type": "array", "items": {"type": "string"}}, "failFast": {"type": "boolean"}}), vec!["urls"]),
            tool("chromatin_webmcp_list", "Discover WebMCP tools exposed by the current page", props(json!({})), vec![]),
            tool("chromatin_webmcp_call", "Call a WebMCP page tool with JSON arguments", props(json!({"tool": {"type": "string"}, "arguments": {"type": "object"}})), vec!["tool"]),
        ]
    })
}

fn daemon_call(method: &str, params: Value) -> Result<Value, LensError> {
    let mut client = ensure_daemon()?;
    client.request(method, params)
}

fn call_tool(name: &str, args: &Value) -> Result<Value, LensError> {
    let text_arg = |key: &str| -> Result<String, LensError> {
        args.get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| LensError::usage("usage", format!("Missing argument: {key}")))
    };
    let target = || -> Result<serde_json::Map<String, Value>, LensError> {
        let mut map = serde_json::Map::new();
        if let Some(session) = args.get("session").and_then(Value::as_str) {
            map.insert("sessionId".to_string(), json!(session));
        } else if let Some(profile) = args.get("profile").and_then(Value::as_str) {
            map.insert("profile".to_string(), json!(profile));
        } else {
            return Err(LensError::usage("usage", "Missing argument: profile or session"));
        }
        Ok(map)
    };
    let with = |pairs: &[(&str, Value)]| -> Result<Value, LensError> {
        let mut map = target()?;
        for (key, value) in pairs {
            map.insert((*key).to_string(), value.clone());
        }
        Ok(Value::Object(map))
    };
    match name {
        "chromatin_profile_create" => {
            let name = text_arg("name")?;
            let store = chromatin_core::ProfileStore::new();
            Ok(json!({ "profile": store.create(&name)? }))
        }
        "chromatin_open" => {
            let url = text_arg("url")?;
            daemon_call("page.open", with(&[("url", json!(url))])?)
        }
        "chromatin_text" => daemon_call("page.text", with(&[])?),
        "chromatin_inspect" => daemon_call("page.inspect", with(&[])?),
        "chromatin_find" => daemon_call("page.find", with(&[("query", json!(text_arg("query")?))])?),
        "chromatin_get" => daemon_call("page.get", with(&[("what", json!(text_arg("what")?))])?),
        "chromatin_click" => daemon_call("page.click", with(&[("ref", json!(text_arg("ref")?))])?),
        "chromatin_dblclick" => daemon_call("page.dblclick", with(&[("ref", json!(text_arg("ref")?))])?),
        "chromatin_fill" => daemon_call("page.fill", with(&[("ref", json!(text_arg("ref")?)), ("value", json!(text_arg("value")?))])?),
        "chromatin_type" => daemon_call("page.type", with(&[("ref", json!(text_arg("ref")?)), ("text", json!(text_arg("text")?))])?),
        "chromatin_focus" => daemon_call("page.focus", with(&[("ref", json!(text_arg("ref")?))])?),
        "chromatin_press" => daemon_call("page.press", with(&[("key", json!(text_arg("key")?))])?),
        "chromatin_keyboard" => daemon_call("page.keyboard", with(&[("combo", json!(text_arg("combo")?))])?),
        "chromatin_hover" => daemon_call("page.hover", with(&[("ref", json!(text_arg("ref")?))])?),
        "chromatin_select" => daemon_call("page.select", with(&[("ref", json!(text_arg("ref")?)), ("value", json!(text_arg("value")?))])?),
        "chromatin_check" => daemon_call("page.check", with(&[("ref", json!(text_arg("ref")?))])?),
        "chromatin_uncheck" => daemon_call("page.uncheck", with(&[("ref", json!(text_arg("ref")?))])?),
        "chromatin_scroll" => {
            let mut map = target()?;
            map.insert("direction".to_string(), json!(text_arg("direction")?));
            if let Some(amount) = args.get("amount") {
                map.insert("amount".to_string(), amount.clone());
            }
            daemon_call("page.scroll", Value::Object(map))
        }
        "chromatin_wait" => {
            let mut map = target()?;
            map.insert("selector".to_string(), json!(text_arg("selector")?));
            if let Some(timeout) = args.get("timeoutMs") {
                map.insert("timeoutMs".to_string(), timeout.clone());
            }
            daemon_call("page.wait", Value::Object(map))
        }
        "chromatin_wait_text" => {
            let mut map = target()?;
            map.insert("text".to_string(), json!(text_arg("text")?));
            if let Some(timeout) = args.get("timeoutMs") {
                map.insert("timeoutMs".to_string(), timeout.clone());
            }
            daemon_call("page.wait-text", Value::Object(map))
        }
        "chromatin_wait_network" => {
            let mut map = target()?;
            map.insert("pattern".to_string(), json!(text_arg("pattern")?));
            if let Some(timeout) = args.get("timeoutMs") {
                map.insert("timeoutMs".to_string(), timeout.clone());
            }
            daemon_call("page.wait-network", Value::Object(map))
        }
        "chromatin_eval" => daemon_call("page.eval", with(&[("expression", json!(text_arg("expression")?))])?),
        "chromatin_screenshot" => daemon_call("page.screenshot", with(&[("path", json!(text_arg("path")?))])?),
        "chromatin_pdf" => daemon_call("page.pdf", with(&[("path", json!(text_arg("path")?))])?),
        "chromatin_network" => daemon_call("page.network", with(&[])?),
        "chromatin_route" => {
            let mut map = target()?;
            map.insert("pattern".to_string(), json!(text_arg("pattern")?));
            map.insert("action".to_string(), json!(text_arg("action")?));
            if let Some(status) = args.get("status") {
                map.insert("status".to_string(), status.clone());
            }
            if let Some(body) = args.get("body") {
                map.insert("body".to_string(), body.clone());
            }
            daemon_call("page.route", Value::Object(map))
        }
        "chromatin_console" => daemon_call("page.console", with(&[])?),
        "chromatin_errors" => daemon_call("page.errors", with(&[])?),
        "chromatin_frames" => daemon_call("page.frames", with(&[])?),
        "chromatin_frame_text" => daemon_call("page.frame-text", with(&[("frame", json!(text_arg("frame")?))])?),
        "chromatin_dialog_policy" => {
            let mut map = target()?;
            map.insert("action".to_string(), json!(text_arg("action")?));
            if let Some(text) = args.get("promptText") {
                map.insert("promptText".to_string(), text.clone());
            }
            daemon_call("page.dialog-policy", Value::Object(map))
        }
        "chromatin_dialogs" => daemon_call("page.dialogs", with(&[])?),
        "chromatin_storage_get" => daemon_call("page.storage.get", with(&[("key", json!(text_arg("key")?))])?),
        "chromatin_storage_set" => daemon_call("page.storage.set", with(&[("key", json!(text_arg("key")?)), ("value", json!(text_arg("value")?))])?),
        "chromatin_cookies_get" => daemon_call("page.cookies.get", with(&[])?),
        "chromatin_cookies_set" => daemon_call("page.cookies.set", with(&[("cookie", json!(text_arg("cookie")?))])?),
        "chromatin_clipboard_write" => daemon_call("page.clipboard.write", with(&[("text", json!(text_arg("text")?))])?),
        "chromatin_clipboard_read" => daemon_call("page.clipboard.read", with(&[])?),
        "chromatin_vitals" => daemon_call("page.vitals", with(&[])?),
        "chromatin_a11y" => daemon_call("page.a11y", with(&[])?),
        "chromatin_trace" => daemon_call("page.trace", with(&[("path", json!(text_arg("path")?))])?),
        "chromatin_profiler" => {
            let mut map = target()?;
            map.insert("path".to_string(), json!(text_arg("path")?));
            if let Some(duration) = args.get("durationMs") {
                map.insert("durationMs".to_string(), duration.clone());
            }
            daemon_call("page.profiler", Value::Object(map))
        }
        "chromatin_handoff" => {
            let action = text_arg("action")?;
            let mut map = target()?;
            match action.as_str() {
                "start" => {
                    map.insert("mode".to_string(), json!(args.get("mode").and_then(Value::as_str).unwrap_or("headed")));
                    daemon_call("browser.handoff", Value::Object(map))
                }
                "complete" => daemon_call("handoff.complete", Value::Object(map)),
                "status" => daemon_call("handoff.status", Value::Object(map)),
                "cancel" => daemon_call("handoff.cancel", Value::Object(map)),
                other => Err(LensError::usage("usage", format!("Unknown handoff action: {other}"))),
            }
        }
        "chromatin_tabs" => daemon_call("tab.list", with(&[])?),
        "chromatin_browser_start" => {
            let mut map = target()?;
            map.insert("mode".to_string(), json!(args.get("mode").and_then(Value::as_str).unwrap_or("headless")));
            daemon_call("browser.start", Value::Object(map))
        }
        "chromatin_browser_stop" => daemon_call("browser.stop", with(&[])?),
        "chromatin_batch_text" => {
            let urls = args.get("urls").cloned().unwrap_or(json!([]));
            let fail_fast = args.get("failFast").and_then(Value::as_bool).unwrap_or(false);
            daemon_call("batch.text", json!({ "urls": urls, "failFast": fail_fast }))
        }
        "chromatin_webmcp_list" => daemon_call("webmcp.tools", with(&[])?),
        "chromatin_webmcp_call" => {
            let mut map = target()?;
            map.insert("tool".to_string(), json!(text_arg("tool")?));
            if let Some(arguments) = args.get("arguments") {
                map.insert("arguments".to_string(), arguments.clone());
            }
            daemon_call("webmcp.call", Value::Object(map))
        }
        other => Err(LensError::usage("unknown_tool", format!("Unknown tool: {other}"))),
    }
}

#[derive(Clone)]
struct AuthContext {
    operator: bool,
    agent_id: Option<String>,
}

fn authorize_tool(auth: &AuthContext, name: &str, args: &Value) -> Result<(), LensError> {
    if auth.operator {
        return Ok(());
    }
    let agent_id = auth
        .agent_id
        .clone()
        .ok_or_else(|| LensError::new("unauthorized_agent", "Agent identity is required.", EXIT_FAILURE))?;
    if name == "chromatin_profile_create" {
        return Ok(());
    }
    if let Some(profile) = args.get("profile").and_then(Value::as_str) {
        let store = chromatin_core::ProfileStore::new();
        let record = store.get(profile)?;
        if record.owner_agent_id.as_deref() != Some(agent_id.as_str()) {
            return Err(LensError::new(
                "unauthorized_agent",
                format!("Agent \"{agent_id}\" is not authorized for profile \"{profile}\"."),
                EXIT_FAILURE,
            ));
        }
        return Ok(());
    }
    if name == "chromatin_batch_text" {
        return Ok(());
    }
    Err(LensError::new(
        "unauthorized_agent",
        format!("Agent \"{agent_id}\" is not authorized to call {name} without an owned profile."),
        EXIT_FAILURE,
    ))
}

fn handle_message(message: &Value, auth: Option<&AuthContext>) -> Option<Value> {
    let id = message.get("id").cloned();
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    let params = message.get("params").cloned().unwrap_or(json!({}));
    if id.is_none() {
        return None;
    }
    let id = id.unwrap_or(Value::Null);
    let respond = |result: Value| Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    let error = |code: i64, message: String| Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }));
    let default_auth = AuthContext { operator: true, agent_id: None };
    let auth = auth.unwrap_or(&default_auth);
    match method {
        "initialize" => respond(json!({
            "protocolVersion": "2025-03-26",
            "capabilities": { "tools": {}, "resources": {} },
            "serverInfo": { "name": "chromatin", "version": env!("CARGO_PKG_VERSION") },
        })),
        "ping" => respond(json!({})),
        "tools/list" => respond(tool_list()),
        "resources/list" => respond(json!({
            "resources": [{
                "uri": "chromatin://skills/chromatin",
                "name": SKILL_NAME,
                "description": "Chromatin agent skill bundle",
                "mimeType": "text/markdown",
                "version": env!("CARGO_PKG_VERSION"),
            }]
        })),
        "resources/read" => {
            let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
            if uri != "chromatin://skills/chromatin" {
                return error(-32602, format!("Unknown resource: {uri}"));
            }
            respond(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "text/markdown",
                    "text": SKILL_MARKDOWN,
                }]
            }))
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            let outcome = authorize_tool(auth, name, &args).and_then(|_| call_tool(name, &args));
            Some(match outcome {
                Ok(result) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": serde_json::to_string(&result).unwrap_or_default() }],
                        "isError": false,
                    }
                }),
                Err(err) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": format!("{}: {}", err.code, err.message) }],
                        "isError": true,
                    }
                }),
            })
        }
        other => error(-32601, format!("Method not found: {other}")),
    }
}

fn status_response(code: u16, reason: &str, body: &str, content_type: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn read_http_request(stream: &mut TcpStream) -> Result<(String, String, Vec<(String, String)>, Vec<u8>), (u16, &'static str)> {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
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
        if let Some(position) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
            let header_text = String::from_utf8_lossy(&raw[..position]).to_string();
            let mut lines = header_text.split("\r\n");
            let request_line = lines.next().unwrap_or("");
            let parts: Vec<&str> = request_line.split_whitespace().collect();
            if parts.len() < 2 {
                return Err((400, "Bad Request"));
            }
            let method = parts[0].to_string();
            let path = parts[1].to_string();
            let mut headers = Vec::new();
            for line in lines {
                if let Some((name, value)) = line.split_once(':') {
                    headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
                }
            }
            let content_length: usize = headers
                .iter()
                .find(|(name, _)| name == "content-length")
                .and_then(|(_, value)| value.parse().ok())
                .unwrap_or(0);
            if content_length > 1_048_576 {
                return Err((413, "Payload Too Large"));
            }
            let body_start = position + 4;
            let mut body = raw[body_start..].to_vec();
            while body.len() < content_length {
                let read = stream.read(&mut chunk).map_err(|_| (408, "Request Timeout"))?;
                if read == 0 {
                    break;
                }
                body.extend_from_slice(&chunk[..read]);
                if body.len() > 1_048_576 {
                    return Err((413, "Payload Too Large"));
                }
            }
            body.truncate(content_length);
            if raw.len() > 65_536 && body_start > 65_536 {
                return Err((431, "Request Header Fields Too Large"));
            }
            return Ok((method, path, headers, body));
        }
        if raw.len() > 65_536 {
            return Err((431, "Request Header Fields Too Large"));
        }
    }
    Err((400, "Bad Request"))
}

fn handle_http_connection(mut stream: TcpStream, token: &str, port: u16) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let (method, path, headers, body) = match read_http_request(&mut stream) {
        Ok(value) => value,
        Err((code, reason)) => {
            let _ = stream.write_all(&status_response(code, reason, &json!({"error": reason}).to_string(), "application/json"));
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
        let _ = stream.write_all(&status_response(403, "Forbidden", &json!({"error":"host_not_allowed"}).to_string(), "application/json"));
        return;
    }
    if let Some(origin) = header("origin") {
        let allowed_origins: Vec<String> = allowed_hosts.iter().map(|value| format!("http://{value}")).collect();
        if !allowed_origins.iter().any(|allowed| allowed.eq_ignore_ascii_case(origin)) {
            let _ = stream.write_all(&status_response(403, "Forbidden", &json!({"error":"origin_not_allowed"}).to_string(), "application/json"));
            return;
        }
    }
    if method == "GET" && (path == "/health" || path == "/") {
        let _ = stream.write_all(&status_response(200, "OK", &json!({"ok":true,"server":"chromatin"}).to_string(), "application/json"));
        return;
    }
    if method != "POST" || path != "/mcp" {
        let _ = stream.write_all(&status_response(404, "Not Found", &json!({"error":"not_found"}).to_string(), "application/json"));
        return;
    }
    let authorization = header("authorization").unwrap_or("");
    let bearer = authorization.strip_prefix("Bearer ").unwrap_or("");
    if bearer.is_empty() {
        let _ = stream.write_all(&status_response(401, "Unauthorized", &json!({"error":"missing_token"}).to_string(), "application/json"));
        return;
    }
    let auth = if bearer == token {
        AuthContext { operator: true, agent_id: None }
    } else if bearer.starts_with("agt_") {
        let store = chromatin_core::AgentIdentityStore::new();
        match store.authenticate(bearer) {
            Ok(Some(identity)) => AuthContext { operator: false, agent_id: Some(identity.agent_id) },
            _ => {
                let _ = stream.write_all(&status_response(403, "Forbidden", &json!({"error":"invalid_agent_token"}).to_string(), "application/json"));
                return;
            }
        }
    } else {
        let _ = stream.write_all(&status_response(403, "Forbidden", &json!({"error":"invalid_token"}).to_string(), "application/json"));
        return;
    };
    let message: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            let _ = stream.write_all(&status_response(400, "Bad Request", &json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}).to_string(), "application/json"));
            return;
        }
    };
    if let Some(array) = message.as_array() {
        let responses: Vec<Value> = array.iter().filter_map(|item| handle_message(item, Some(&auth))).collect();
        let response_body = if responses.is_empty() {
            String::new()
        } else {
            Value::Array(responses).to_string()
        };
        let code = if response_body.is_empty() { 202 } else { 200 };
        let reason = if code == 202 { "Accepted" } else { "OK" };
        let _ = stream.write_all(&status_response(code, reason, &response_body, "application/json"));
        return;
    }
    match handle_message(&message, Some(&auth)) {
        Some(response) => {
            let _ = stream.write_all(&status_response(200, "OK", &response.to_string(), "application/json"));
        }
        None => {
            let _ = stream.write_all(&status_response(202, "Accepted", "", "application/json"));
        }
    }
}

pub fn run_http(args: &[String]) -> Result<(), LensError> {
    let mut bind = "127.0.0.1".to_string();
    let mut port: u16 = 8765;
    let mut token = std::env::var("CHROMATIN_MCP_TOKEN").ok();
    let mut token_file: Option<String> = None;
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
            "--token" => {
                token = args.get(index + 1).cloned();
                index += 2;
            }
            "--token-file" => {
                token_file = args.get(index + 1).cloned();
                index += 2;
            }
            "--allow-non-loopback" => {
                allow_non_loopback = true;
                index += 1;
            }
            other => {
                return Err(LensError::usage("usage", format!("Unknown mcp.http flag: {other}")));
            }
        }
    }
    if let Some(path) = token_file {
        token = Some(
            std::fs::read_to_string(&path)
                .map_err(|err| LensError::failure("token_file_error", err.to_string()))?
                .trim()
                .to_string(),
        );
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
            "HTTP MCP only binds loopback by default; pass --allow-non-loopback explicitly to override.",
            EXIT_USAGE,
        ));
    }
    let token = match token {
        Some(value) if !value.is_empty() => value,
        _ => {
            let bytes: [u8; 24] = rand::random();
            let generated = bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
            let root = chromatin_core::paths::runtime_dir();
            chromatin_core::fs_utils::ensure_private_dir(&root)?;
            let path = root.join("mcp-http-token");
            std::fs::write(&path, &generated)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            }
            eprintln!("generated MCP HTTP bearer token at {}", path.display());
            generated
        }
    };
    let listener = TcpListener::bind((bind_ip, port)).map_err(|err| LensError::failure("bind_failed", err.to_string()))?;
    let actual_port = listener.local_addr()?.port();
    println!(
        "{}",
        json!({
            "listening": true,
            "bind": bind_ip.to_string(),
            "port": actual_port,
            "endpoint": format!("http://{}:{}/mcp", if bind_ip.is_ipv6() { format!("[{}]", bind_ip) } else { bind_ip.to_string() }, actual_port),
            "protocolVersion": "2025-03-26",
            "version": env!("CARGO_PKG_VERSION"),
        })
    );
    let _ = std::io::stdout().flush();
    for stream in listener.incoming().flatten() {
        let token = token.clone();
        std::thread::spawn(move || handle_http_connection(stream, &token, actual_port));
    }
    Ok(())
}

pub fn run() -> Result<(), LensError> {
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader.read_line(&mut line).map_err(|err| LensError::new("mcp_read", err.to_string(), EXIT_FAILURE))?;
        if read == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(_) => {
                let response = json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "Parse error" } });
                writeln!(output, "{response}").ok();
                output.flush().ok();
                continue;
            }
        };
        if let Some(response) = handle_message(&message, None) {
            writeln!(output, "{response}").ok();
            output.flush().ok();
        }
    }
    Ok(())
}

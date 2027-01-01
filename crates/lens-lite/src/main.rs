use std::collections::HashMap;
use std::io::Write;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use tungstenite::Message;

const PROTOCOL_NAME: &str = "cdp-subset";
const PROTOCOL_VERSION: &str = "0.1";
const UPSTREAM_REVISION: &str = "devtools-protocol-1.3";
const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");

struct Target {
    url: String,
    title: String,
    html: String,
    http: lens_lite::http::HttpClient,
}

struct LiteState {
    targets: HashMap<String, Target>,
    next_target: u64,
    next_frame: u64,
    allow_private_network: bool,
}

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
            { "name": "fetch", "operations": ["navigate", "request"], "scope": "static" },
            { "name": "dom", "operations": ["parse", "extract.text", "extract.links", "extract.forms", "a11y.tree"] },
            { "name": "cookies", "operations": ["read", "write"] },
        ],
        "limits": { "heapMiB": 256, "rssMiB": 128, "timeMs": 30000, "concurrency": 4 },
    })
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({ "id": id, "error": { "code": code, "message": message } })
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
                "product": format!("LensLite/{ENGINE_VERSION}"),
                "revision": UPSTREAM_REVISION,
                "userAgent": format!("LensLite/{ENGINE_VERSION}"),
            })),
            "Browser.close" => {
                shutdown.store(true, Ordering::SeqCst);
                Ok(json!({}))
            }
            "Target.createTarget" => {
                let url = params.get("url").and_then(Value::as_str).unwrap_or("about:blank").to_string();
                let allow_private = state.lock().unwrap().allow_private_network;
                let mut guard = state.lock().unwrap();
                guard.next_target += 1;
                let target_id = format!("T{}", guard.next_target);
                let title = if url == "about:blank" { String::new() } else { "LensLite".to_string() };
                guard.targets.insert(
                    target_id.clone(),
                    Target {
                        url,
                        title,
                        html: String::new(),
                        http: lens_lite::http::HttpClient::new(lens_lite::http::FetchConfig {
                            allow_private_network: allow_private,
                            ..Default::default()
                        }),
                    },
                );
                Ok(json!({ "targetId": target_id }))
            }
            "Target.closeTarget" => {
                let target_id = params.get("targetId").and_then(Value::as_str).unwrap_or("");
                let removed = state.lock().unwrap().targets.remove(target_id).is_some();
                Ok(json!({ "success": removed }))
            }
            "Target.getTargets" => {
                let guard = state.lock().unwrap();
                let infos: Vec<Value> = guard
                    .targets
                    .iter()
                    .map(|(id, target)| {
                        json!({
                            "targetId": id,
                            "type": "page",
                            "title": target.title,
                            "url": target.url,
                            "attached": false,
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
            "Page.navigate" => {
                let Some(session_id) = session else {
                    return Err((-32000, "Page.navigate requires a session".to_string()));
                };
                let target_id = session_id.trim_start_matches("S_").to_string();
                let url = params.get("url").and_then(Value::as_str).unwrap_or("about:blank").to_string();
                let mut title = String::new();
                let mut html = String::new();
                if url.starts_with("http://") || url.starts_with("https://") {
                    let fetched = {
                        let mut guard = state.lock().unwrap();
                        let Some(target) = guard.targets.get_mut(&target_id) else {
                            return Err((-32000, format!("No target for session {session_id}")));
                        };
                        let client = &mut target.http;
                        client.fetch(&url)
                    };
                    match fetched {
                        Ok(response) => {
                            html = response.text();
                            title = lens_lite::dom::extract_title(&html);
                            if title.is_empty() {
                                title = "LensLite".to_string();
                            }
                        }
                        Err(err) => {
                            return Err((-32000, format!("{}: {}", err.code, err.message)));
                        }
                    }
                }
                let mut guard = state.lock().unwrap();
                guard.next_frame += 1;
                let frame_id = format!("F{}", guard.next_frame);
                match guard.targets.get_mut(&target_id) {
                    Some(target) => {
                        target.url = url;
                        target.title = title;
                        target.html = html;
                        Ok(json!({ "frameId": frame_id }))
                    }
                    None => Err((-32000, format!("No target for session {session_id}"))),
                }
            }
            "LP.getText" | "LP.getMarkdown" | "LP.getLinks" | "LP.getForms" | "LP.getSnapshot" => {
                let Some(session_id) = session else {
                    return Err((-32000, format!("{method} requires a session")));
                };
                let target_id = session_id.trim_start_matches("S_").to_string();
                let html = state
                    .lock()
                    .unwrap()
                    .targets
                    .get(&target_id)
                    .map(|target| target.html.clone())
                    .ok_or_else(|| (-32000, format!("No target for session {session_id}")))?;
                match method {
                    "LP.getText" => Ok(json!({ "text": lens_lite::dom::extract_text(&html) })),
                    "LP.getMarkdown" => Ok(json!({ "markdown": lens_lite::dom::extract_markdown(&html) })),
                    "LP.getLinks" => Ok(json!({ "links": lens_lite::dom::extract_links(&html) })),
                    "LP.getForms" => Ok(json!({ "forms": lens_lite::dom::extract_forms(&html) })),
                    _ => Ok(lens_lite::dom::accessibility_snapshot(&html)),
                }
            }
            "Runtime.evaluate" => {
                let expression = params.get("expression").and_then(Value::as_str).unwrap_or("");
                if expression.trim() == "document.title" {
                    let title = session
                        .and_then(|session_id| {
                            let target_id = session_id.trim_start_matches("S_");
                            state.lock().unwrap().targets.get(target_id).map(|target| target.title.clone())
                        })
                        .unwrap_or_default();
                    Ok(json!({ "result": { "type": "string", "value": title } }))
                } else if expression.contains("innerText") {
                    let text = session
                        .and_then(|session_id| {
                            let target_id = session_id.trim_start_matches("S_");
                            state.lock().unwrap().targets.get(target_id).map(|target| lens_lite::dom::extract_text(&target.html))
                        })
                        .unwrap_or_default();
                    Ok(json!({ "result": { "type": "string", "value": text } }))
                } else {
                    Ok(json!({ "result": { "type": "undefined" } }))
                }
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

fn run_server(port: u16, allow_private_network: bool) -> std::io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let actual_port = listener.local_addr()?.port();
    let state = Arc::new(Mutex::new(LiteState {
        targets: HashMap::new(),
        next_target: 0,
        next_frame: 0,
        allow_private_network,
    }));
    let shutdown = Arc::new(AtomicBool::new(false));
    println!(
        "{}",
        json!({
            "endpoint": format!("ws://127.0.0.1:{actual_port}/devtools/browser"),
            "engine": "lite",
            "version": ENGINE_VERSION,
            "protocol": { "name": PROTOCOL_NAME, "version": PROTOCOL_VERSION, "upstreamRevision": UPSTREAM_REVISION },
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
    thread::sleep(Duration::from_millis(60));
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("manifest") => {
            println!("{}", manifest());
        }
        Some("serve") => {
            let mut port: u16 = 0;
            let mut allow_private = false;
            let mut index = 1;
            while index < args.len() {
                if args[index] == "--port" {
                    port = args.get(index + 1).and_then(|value| value.parse().ok()).unwrap_or(0);
                    index += 2;
                } else if args[index] == "--allow-private-network" {
                    allow_private = true;
                    index += 1;
                } else {
                    index += 1;
                }
            }
            if let Err(err) = run_server(port, allow_private) {
                eprintln!("lens-lite serve failed: {err}");
                std::process::exit(1);
            }
        }
        _ => {
            println!("{}", manifest());
        }
    }
}

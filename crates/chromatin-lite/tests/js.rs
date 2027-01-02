use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::thread;

use chromatin_core::cdp::CdpClient;
use serde_json::{Value, json};

fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_chromatin-lite")
}

fn start_server(extra: &[&str]) -> (Child, String) {
    let mut args = vec!["serve", "--port", "0", "--allow-private-network"];
    args.extend_from_slice(extra);
    let mut child = Command::new(exe())
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(line.trim()).unwrap();
    (child, ready["endpoint"].as_str().unwrap().to_string())
}

fn create_page(cdp: &mut CdpClient) -> (String, String) {
    let target = cdp
        .send("Target.createTarget", json!({ "url": "about:blank" }), None)
        .unwrap()["targetId"]
        .as_str()
        .unwrap()
        .to_string();
    let session = cdp
        .send("Target.attachToTarget", json!({ "targetId": target, "flatten": true }), None)
        .unwrap()["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    cdp.send("Page.enable", json!({}), Some(&session)).unwrap();
    (target, session)
}

fn serve(handler: impl Fn(&str, &[(&str, String)]) -> (u16, Vec<(String, String)>, String) + Send + Sync + 'static) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handler = std::sync::Arc::new(handler);
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let handler = handler.clone();
            thread::spawn(move || {
                let mut stream = stream;
                let mut raw_bytes = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut header_end = None;
                let mut content_length = 0usize;
                loop {
                    let read = stream.read(&mut chunk).unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    raw_bytes.extend_from_slice(&chunk[..read]);
                    if header_end.is_none() {
                        if let Some(pos) = raw_bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let head = String::from_utf8_lossy(&raw_bytes[..pos]);
                            for line in head.split("\r\n").skip(1) {
                                if let Some((name, value)) = line.split_once(':') {
                                    if name.trim().eq_ignore_ascii_case("content-length") {
                                        content_length = value.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if raw_bytes.len() >= end + content_length {
                            break;
                        }
                    }
                    if raw_bytes.len() >= 65536 {
                        break;
                    }
                }
                if raw_bytes.is_empty() {
                    return;
                }
                let raw = String::from_utf8_lossy(&raw_bytes).to_string();
                let mut lines = raw.split("\r\n");
                let request_line = lines.next().unwrap_or("");
                let parts: Vec<&str> = request_line.split_whitespace().collect();
                let method = parts.first().copied().unwrap_or("GET");
                let path = parts.get(1).copied().unwrap_or("/");
                let mut headers = Vec::new();
                for line in lines {
                    if line.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
                    }
                }
                let borrowed: Vec<(&str, String)> = headers.iter().map(|(name, value)| (name.as_str(), value.clone())).collect();
                let (status, response_headers, body) = handler(&format!("{method} {path}"), &borrowed);
                let reason = match status {
                    200 => "OK",
                    204 => "No Content",
                    403 => "Forbidden",
                    404 => "Not Found",
                    _ => "Status",
                };
                let mut response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (name, value) in response_headers {
                    response.push_str(&format!("{name}: {value}\r\n"));
                }
                response.push_str("\r\n");
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.write_all(body.as_bytes());
            });
        }
    });
    port
}

fn header<'a>(headers: &'a [(&str, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

#[test]
fn corpus_xhr_spa_and_interaction_fixtures_run_under_v8() {
    let corpus = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../corpus");
    let root = corpus.clone();
    let port = serve(move |request, _| {
        let path = request.split_whitespace().nth(1).unwrap_or("/").split('?').next().unwrap_or("/");
        if path == "/api/data.json" {
            return (200, vec![("Content-Type".to_string(), "application/json".to_string())], "{\"token\":\"XHR_TOKEN_1\"}".to_string());
        }
        let file = root.join(path.trim_start_matches('/'));
        match fs::read_to_string(&file) {
            Ok(body) => (200, vec![("Content-Type".to_string(), "text/html; charset=utf-8".to_string())], body),
            Err(_) => (404, vec![], "missing".to_string()),
        }
    });
    let (mut _child, endpoint) = start_server(&[]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (_target, session) = create_page(&mut cdp);

    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/js-xhr.html") }), Some(&session)).unwrap();
    let text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    let text = text["text"].as_str().unwrap().to_string();
    assert!(text.contains("XHR_TOKEN_1"), "js-xhr text: {text}");
    assert!(!text.contains("loading"), "js-xhr script did not mutate DOM: {text}");

    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/spa.html") }), Some(&session)).unwrap();
    let text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    let text = text["text"].as_str().unwrap().to_string();
    assert!(text.contains("SPA_TOKEN_1"), "spa text: {text}");

    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/interaction.html") }), Some(&session)).unwrap();
    let snapshot = cdp.send("LP.getSnapshot", json!({}), Some(&session)).unwrap();
    let refs = snapshot["refs"].as_object().unwrap();
    let go = refs
        .iter()
        .find(|(_, value)| value["selector"] == "#go")
        .map(|(key, _)| key.clone())
        .expect("go ref");
    let selector = snapshot["refs"][&go]["selector"].as_str().unwrap().to_string();
    let clicked = cdp.send("LP.click", json!({ "selector": selector }), Some(&session)).unwrap();
    assert_eq!(clicked["clicked"], true, "{clicked}");
    let text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    assert!(text["text"].as_str().unwrap().contains("INTERACTION_TOKEN_1"), "interaction text: {text}");

    let _ = cdp.send("Browser.close", json!({}), None);
    let _ = _child.wait_with_output();
}

#[test]
fn ownership_lifetime_mutation_document_replacement_and_teardown() {
    let port = serve(|request, _| {
        let path = request.split_whitespace().nth(1).unwrap_or("/");
        let body = if path.starts_with("/page") {
            r#"<!doctype html><html><body><p id="a">ORIGINAL</p><script>window.oldRef = document.getElementById('a'); document.getElementById('a').textContent = 'MUTATED';</script></body></html>"#
        } else {
            r#"<!doctype html><html><body><p id="x">PAGE_TWO</p><script>window.pageTwoVar = 'PAGE_TWO_ONLY';</script></body></html>"#
        };
        (200, vec![("Content-Type".to_string(), "text/html".to_string())], body.to_string())
    });
    let (mut child, endpoint) = start_server(&[]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (target, session) = create_page(&mut cdp);
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/page") }), Some(&session)).unwrap();
    let text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    assert!(text["text"].as_str().unwrap().contains("MUTATED"), "{text}");
    assert!(!text["text"].as_str().unwrap().contains("ORIGINAL"), "{text}");
    let value = cdp.send("Runtime.evaluate", json!({ "expression": "window.oldRef.textContent" }), Some(&session)).unwrap();
    assert_eq!(value["result"]["value"], "MUTATED", "{value}");

    // JS-driven document replacement invalidates old wrappers safely.
    let evaluated = cdp.send(
        "Runtime.evaluate",
        json!({ "expression": "(function(){ document.open(); document.write('<p id=\"b\">NEW_DOC</p>'); document.close(); return 'REPLACED'; })()" }),
        Some(&session),
    ).unwrap();
    assert_eq!(evaluated["result"]["value"], "REPLACED", "{evaluated}");
    let text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    assert_eq!(text["text"].as_str().unwrap().trim(), "NEW_DOC", "{text}");
    let stale = cdp.send("Runtime.evaluate", json!({ "expression": "window.oldRef.textContent" }), Some(&session)).unwrap_err();
    assert!(stale.message.contains("stale") || stale.message.contains("DOM handle"), "stale handle error: {}", stale.message);

    let fresh = cdp.send(
        "Runtime.evaluate",
        json!({ "expression": "(function(){ var el = document.createElement('span'); el.textContent = 'APPENDED_AFTER_REPLACE'; document.body.appendChild(el); return document.body.textContent; })()" }),
        Some(&session),
    ).unwrap();
    assert!(fresh["result"]["value"].as_str().unwrap().contains("APPENDED_AFTER_REPLACE"), "{fresh}");

    // Navigation creates a fresh JS context and drops old handles.
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/two") }), Some(&session)).unwrap();
    let leakage = cdp.send(
        "Runtime.evaluate",
        json!({ "expression": "JSON.stringify({ oldRef: typeof window.oldRef, pageTwo: window.pageTwoVar, text: document.body.textContent })" }),
        Some(&session),
    ).unwrap();
    let parsed: Value = serde_json::from_str(leakage["result"]["value"].as_str().unwrap()).unwrap();
    assert_eq!(parsed["oldRef"], "undefined");
    assert_eq!(parsed["pageTwo"], "PAGE_TWO_ONLY");
    assert!(parsed["text"].as_str().unwrap().contains("PAGE_TWO"), "{leakage}");

    // Page JS has no Node/filesystem APIs and file:// fetch is refused without file contents.
    let isolated = cdp.send(
        "Runtime.evaluate",
        json!({ "expression": "JSON.stringify({ process: typeof process, require: typeof require, module: typeof module })" }),
        Some(&session),
    ).unwrap();
    let globals: Value = serde_json::from_str(isolated["result"]["value"].as_str().unwrap()).unwrap();
    assert_eq!(globals["process"], "undefined");
    assert_eq!(globals["require"], "undefined");
    assert_eq!(globals["module"], "undefined");
    let file_fetch = cdp.send(
        "Runtime.evaluate",
        json!({ "expression": "fetch('file:///etc/passwd').then(function(r){ return 'LEAK:' + r.text(); }).catch(function(e){ return 'REJECTED:' + e.message; })" }),
        Some(&session),
    ).unwrap();
    let file_value = file_fetch["result"]["value"].as_str().unwrap();
    assert!(file_value.contains("REJECTED"), "file:// fetch should reject: {file_value}");
    assert!(!file_value.contains("root:"), "file:// content leaked: {file_value}");

    // Teardown leaves no dangling runtime and the server exits cleanly.
    let closed = cdp.send("Target.closeTarget", json!({ "targetId": target }), None).unwrap();
    assert_eq!(closed["success"], true);
    let _ = cdp.send("Browser.close", json!({}), None);
    assert!(child.wait().unwrap().success());
}

#[test]
fn runaway_script_stops_worker_without_affecting_sibling() {
    let port = serve(|request, _| {
        let path = request.split_whitespace().nth(1).unwrap_or("/");
        let body = if path.starts_with("/runaway") {
            "<!doctype html><html><body><script>while (true) {}</script></body></html>"
        } else {
            "<!doctype html><html><body><p>SIBLING_OK</p><script>document.body.setAttribute('data-js','ok');</script></body></html>"
        };
        (200, vec![("Content-Type".to_string(), "text/html".to_string())], body.to_string())
    });
    let (mut child, endpoint) = start_server(&["--max-workers", "2", "--worker-script-time-ms", "200"]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (sibling_target, sibling_session) = create_page(&mut cdp);
    let (runaway_target, runaway_session) = create_page(&mut cdp);
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/ok") }), Some(&sibling_session)).unwrap();
    let err = cdp
        .send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/runaway") }), Some(&runaway_session))
        .unwrap_err();
    assert!(err.message.contains("js_timeout"), "unexpected runaway error: {}", err.message);
    let sibling = cdp.send("LP.getText", json!({}), Some(&sibling_session)).unwrap();
    assert!(sibling["text"].as_str().unwrap().contains("SIBLING_OK"), "sibling affected: {sibling}");
    let targets = cdp.send("Target.getTargets", json!({}), None).unwrap();
    let infos = targets["targetInfos"].as_array().unwrap();
    let runaway = infos.iter().find(|info| info["targetId"] == runaway_target.as_str()).unwrap();
    assert_eq!(runaway["workerAlive"], false, "{runaway}");
    let sibling_info = infos.iter().find(|info| info["targetId"] == sibling_target.as_str()).unwrap();
    assert_eq!(sibling_info["workerAlive"], true, "{sibling_info}");
    let _ = cdp.send("Browser.close", json!({}), None);
    assert!(child.wait().unwrap().success());
}

#[test]
fn memory_limit_breach_kills_worker_without_affecting_sibling() {
    let port = serve(|request, _| {
        let path = request.split_whitespace().nth(1).unwrap_or("/");
        let body = if path.starts_with("/alloc") {
            "<!doctype html><html><body><script>var a = []; while (true) { a.push(new Array(200000).fill(1)); }</script></body></html>"
        } else {
            "<!doctype html><html><body><p>SIBLING_SURVIVES</p></body></html>"
        };
        (200, vec![("Content-Type".to_string(), "text/html".to_string())], body.to_string())
    });
    let (mut child, endpoint) = start_server(&[
        "--max-workers",
        "2",
        "--worker-heap-bytes",
        "67108864",
        "--worker-script-time-ms",
        "5000",
        "--worker-time-ms",
        "8000",
    ]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (_sibling_target, sibling_session) = create_page(&mut cdp);
    let (alloc_target, alloc_session) = create_page(&mut cdp);
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/ok") }), Some(&sibling_session)).unwrap();
    let err = cdp
        .send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/alloc") }), Some(&alloc_session))
        .unwrap_err();
    assert!(
        err.message.contains("resource_limit_exceeded") || err.message.contains("worker_crashed") || err.message.contains("heap") || err.message.contains("js_timeout"),
        "unexpected memory breach error: {}",
        err.message
    );
    let sibling = cdp.send("LP.getText", json!({}), Some(&sibling_session)).unwrap();
    assert!(sibling["text"].as_str().unwrap().contains("SIBLING_SURVIVES"), "sibling affected: {sibling}");
    let targets = cdp.send("Target.getTargets", json!({}), None).unwrap();
    let infos = targets["targetInfos"].as_array().unwrap();
    let alloc = infos.iter().find(|info| info["targetId"] == alloc_target.as_str()).unwrap();
    assert_eq!(alloc["workerAlive"], false, "{alloc}");
    let _ = cdp.send("Browser.close", json!({}), None);
    assert!(child.wait().unwrap().success());
}

#[test]
fn cors_cookie_origin_and_xhr_contract_on_fixtures() {
    use std::sync::atomic::{AtomicU16, Ordering};
    use std::sync::Arc;
    let b_port = Arc::new(AtomicU16::new(0));
    let b_port_a = b_port.clone();
    let port_a = serve(move |request, headers| {
        let method = request.split_whitespace().next().unwrap_or("GET");
        let path = request.split_whitespace().nth(1).unwrap_or("/");
        match path {
            "/api/set-cookie" => (
                200,
                vec![
                    ("Set-Cookie".to_string(), "sid=abc; Path=/".to_string()),
                    ("Content-Type".to_string(), "text/plain".to_string()),
                ],
                "SET".to_string(),
            ),
            "/api/echo-cookie" => {
                let cookie = header(headers, "cookie").unwrap_or("none").to_string();
                (200, vec![("Content-Type".to_string(), "text/plain".to_string())], format!("cookie={cookie}"))
            }
            "/api/data" => (200, vec![("Content-Type".to_string(), "application/json".to_string())], "{\"xhr\":\"XHR_OK\"}".to_string()),
            _ if method == "GET" && path == "/cors.html" => {
                let origin = format!("http://127.0.0.1:{port_a_placeholder}", port_a_placeholder = 0);
                let _ = origin;
                let body = format!(
                    r#"<!doctype html><html><head><title>CORS Fixture</title></head><body>
<p id="same">init</p><p id="doc-cookie">init</p><p id="cors">init</p><p id="star">init</p><p id="cred">init</p><p id="pre">init</p><p id="bad">init</p><p id="xhr">init</p>
<script>
var B = 'http://127.0.0.1:{}/';
fetch('/api/set-cookie')
  .then(function(r) {{ return fetch('/api/echo-cookie'); }})
  .then(function(r) {{ return r.text(); }})
  .then(function(t) {{ document.getElementById('same').textContent = 'SAME:' + t; document.getElementById('doc-cookie').textContent = 'DOCCOOKIE:' + document.cookie; }})
  .catch(function(e) {{ document.getElementById('same').textContent = 'SAMEERR:' + e.message; }});
fetch(B + 'api/no-cors').then(function(r) {{ return r.text(); }}).then(function(t) {{ document.getElementById('cors').textContent = 'UNEXPECTED:' + t; }}).catch(function(e) {{ document.getElementById('cors').textContent = 'BLOCKED:' + e.message; }});
fetch(B + 'api/star').then(function(r) {{ return r.text(); }}).then(function(t) {{ document.getElementById('star').textContent = 'STAR:' + t; }}).catch(function(e) {{ document.getElementById('star').textContent = 'STARERR:' + e.message; }});
fetch(B + 'api/cred-set', {{ credentials: 'include' }}).then(function(r) {{ return r.text(); }}).then(function() {{ return fetch(B + 'api/cred-echo', {{ credentials: 'include' }}); }}).then(function(r) {{ return r.text(); }}).then(function(t) {{ document.getElementById('cred').textContent = 'CRED:' + t; }}).catch(function(e) {{ document.getElementById('cred').textContent = 'CREDERR:' + e.message; }});
fetch(B + 'api/preflight', {{ method: 'PUT', headers: {{ 'X-Custom': '1', 'Content-Type': 'text/plain' }}, body: 'ping' }}).then(function(r) {{ return r.text(); }}).then(function(t) {{ document.getElementById('pre').textContent = 'PRE:' + t; }}).catch(function(e) {{ document.getElementById('pre').textContent = 'PREERR:' + e.message; }});
fetch(B + 'api/preflight-denied', {{ method: 'PUT', headers: {{ 'X-Custom': '1' }} }}).then(function(r) {{ return r.text(); }}).then(function(t) {{ document.getElementById('bad').textContent = 'UNEXPECTED:' + t; }}).catch(function(e) {{ document.getElementById('bad').textContent = 'BLOCKED:' + e.message; }});
var xhr = new XMLHttpRequest();
xhr.open('GET', '/api/data', true);
xhr.onload = function() {{ document.getElementById('xhr').textContent = 'XHR:' + JSON.parse(xhr.responseText).xhr; }};
xhr.send();
</script>
</body></html>"#,
                    b_port_a.load(Ordering::SeqCst)
                );
                (200, vec![("Content-Type".to_string(), "text/html".to_string())], body)
            }
            _ => (404, vec![], "missing".to_string()),
        }
    });
    let origin_a = format!("http://127.0.0.1:{port_a}");
    let origin_a_b = origin_a.clone();
    let port_b = serve(move |request, headers| {
        let method = request.split_whitespace().next().unwrap_or("GET");
        let path = request.split_whitespace().nth(1).unwrap_or("/");
        let origin = header(headers, "origin").unwrap_or("");
        let cookie = header(headers, "cookie").unwrap_or("");
        match (method, path) {
            ("GET", "/api/no-cors") => (200, vec![("Content-Type".to_string(), "text/plain".to_string())], "NO_CORS".to_string()),
            ("GET", "/api/star") => (
                200,
                vec![
                    ("Access-Control-Allow-Origin".to_string(), "*".to_string()),
                    ("Content-Type".to_string(), "text/plain".to_string()),
                ],
                "STAR_OK".to_string(),
            ),
            ("GET", "/api/cred-set") => (
                200,
                vec![
                    ("Access-Control-Allow-Origin".to_string(), origin_a_b.clone()),
                    ("Access-Control-Allow-Credentials".to_string(), "true".to_string()),
                    ("Set-Cookie".to_string(), "cred=yes; Path=/".to_string()),
                    ("Content-Type".to_string(), "text/plain".to_string()),
                ],
                "SET".to_string(),
            ),
            ("GET", "/api/cred-echo") => {
                let see = if cookie.contains("cred=yes") { "cred=yes" } else { "none" };
                (
                    200,
                    vec![
                        ("Access-Control-Allow-Origin".to_string(), origin_a_b.clone()),
                        ("Access-Control-Allow-Credentials".to_string(), "true".to_string()),
                        ("Content-Type".to_string(), "text/plain".to_string()),
                    ],
                    format!("cookie={see};origin={origin}"),
                )
            }
            ("OPTIONS", "/api/preflight") => {
                let ok = origin == origin_a_b.as_str()
                    && header(headers, "access-control-request-method") == Some("PUT")
                    && header(headers, "access-control-request-headers").unwrap_or("").contains("x-custom");
                let status = if ok { 204 } else { 403 };
                (
                    status,
                    vec![
                        ("Access-Control-Allow-Origin".to_string(), origin_a_b.clone()),
                        ("Access-Control-Allow-Methods".to_string(), "PUT".to_string()),
                        ("Access-Control-Allow-Headers".to_string(), "x-custom, content-type".to_string()),
                    ],
                    String::new(),
                )
            }
            ("PUT", "/api/preflight") => (
                200,
                vec![
                    ("Access-Control-Allow-Origin".to_string(), origin_a_b.clone()),
                    ("Content-Type".to_string(), "text/plain".to_string()),
                ],
                "PREFLIGHT_OK".to_string(),
            ),
            ("OPTIONS", "/api/preflight-denied") => (
                204,
                vec![
                    ("Access-Control-Allow-Origin".to_string(), origin_a_b.clone()),
                    ("Access-Control-Allow-Methods".to_string(), "POST".to_string()),
                    ("Access-Control-Allow-Headers".to_string(), "x-other".to_string()),
                ],
                String::new(),
            ),
            _ => (404, vec![], "missing".to_string()),
        }
    });
    b_port.store(port_b, Ordering::SeqCst);
    let (mut _child, endpoint) = start_server(&[]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (_target, session) = create_page(&mut cdp);
    cdp.send("Page.navigate", json!({ "url": format!("{origin_a}/cors.html") }), Some(&session)).unwrap();
    let text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    let text = text["text"].as_str().unwrap().to_string();
    assert!(text.contains("SAME:cookie="), "same-origin cookie fetch missing: {text}");
    assert!(text.contains("sid=abc"), "same-origin cookie not sent/stored: {text}");
    assert!(text.contains("DOCCOOKIE:") && text.contains("sid=abc"), "document.cookie mismatch: {text}");
    assert!(text.contains("BLOCKED:"), "missing CORS block: {text}");
    assert!(text.contains("STAR:STAR_OK"), "CORS * fetch failed: {text}");
    assert!(text.contains("CRED:cookie=cred=yes"), "credentialed CORS failed: {text}");
    assert!(text.contains("PRE:PREFLIGHT_OK"), "preflight PUT failed: {text}");
    assert!(text.contains("XHR:XHR_OK"), "XHR fixture failed: {text}");
    assert!(!text.contains("UNEXPECTED"), "CORS should have blocked request: {text}");
    let _ = cdp.send("Browser.close", json!({}), None);
    let _ = _child.wait();
}

#[test]
fn layout_visibility_interaction_and_supported_css_render() {
    let port = serve(|request, _| {
        let path = request.split_whitespace().nth(1).unwrap_or("/");
        let body = if path.starts_with("/interact") {
            r#"<!doctype html><html><head><title>Lite Interact</title><style>.hide { display: none; } #box { width: 200px; height: 100px; background-color: #ff0000; padding: 10px; margin: 5px; } body { margin: 0px; }</style></head><body>
<button id="go">Go</button>
<input id="name" />
<p id="out" data-input="">IDLE</p>
<p id="hidden" class="hide">HIDDEN_CLASS_TOKEN</p>
<div id="box">Box Text</div>
<button id="disabled" disabled>Disabled</button>
<script>
document.getElementById('go').addEventListener('click', function () {
  document.getElementById('out').textContent = 'CLICKED:' + document.getElementById('name').value;
});
document.getElementById('name').addEventListener('input', function (event) {
  document.getElementById('out').setAttribute('data-input', event.target.value);
});
</script>
</body></html>"#
        } else if path.starts_with("/unsupported") {
            r#"<!doctype html><html><head><style>#flex { display: table-cell; }</style></head><body><button id="flex">Flex</button><p>UNSUPPORTED_PAGE_TEXT</p></body></html>"#
        } else if path.starts_with("/media") {
            r#"<!doctype html><html><head><title>Media</title></head><body><canvas id="c" width="32" height="32"></canvas><video id="v"></video><p>MEDIA_PAGE_TEXT</p></body></html>"#
        } else {
            r#"<!doctype html><html><head><title>Render</title><style>body { margin: 0px; } #red { width: 100px; height: 80px; background-color: #ff0000; } #blue { width: 100px; height: 40px; background-color: #0000ff; color: #ffffff; }</style></head><body><div id="red"></div><div id="blue">RENDER_OK</div></body></html>"#
        };
        (200, vec![("Content-Type".to_string(), "text/html".to_string())], body.to_string())
    });
    let (mut child, endpoint) = start_server(&[]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (_target, session) = create_page(&mut cdp);

    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/interact") }), Some(&session)).unwrap();
    let snapshot = cdp.send("LP.getSnapshot", json!({}), Some(&session)).unwrap();
    assert!(!snapshot["tree"].as_str().unwrap().contains("HIDDEN_CLASS_TOKEN"), "hidden class element leaked into tree: {snapshot}");
    assert!(!snapshot["tree"].as_str().unwrap().contains("hidden\""), "{snapshot}");
    cdp.send("LP.fill", json!({ "selector": "#name", "value": "Ada" }), Some(&session)).unwrap();
    let layout = cdp.send("LP.layout", json!({}), Some(&session)).unwrap();
    assert!(layout["items"].as_array().map(|items| !items.is_empty()).unwrap_or(false), "{layout}");
    let clicked = cdp.send("LP.click", json!({ "selector": "#go" }), Some(&session)).unwrap();
    assert_eq!(clicked["clicked"], true, "{clicked}");
    let text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    assert!(text["text"].as_str().unwrap().contains("CLICKED:Ada"), "click/fill interaction failed: {text}");
    let disabled = cdp.send("LP.click", json!({ "selector": "#disabled" }), Some(&session)).unwrap_err();
    assert!(disabled.message.contains("element_disabled"), "{}", disabled.message);
    let hidden = cdp.send("LP.click", json!({ "selector": "#hidden" }), Some(&session)).unwrap_err();
    assert!(hidden.message.contains("element_hidden"), "{}", hidden.message);
    let style = cdp.send("LP.getComputedStyle", json!({ "selector": "#box" }), Some(&session)).unwrap();
    assert_eq!(style["display"], "block", "{style}");
    assert_eq!(style["backgroundColor"], "#ff0000", "{style}");
    assert_eq!(style["width"], "200px", "{style}");

    // Unsupported CSS paths fail with unsupported_capability; extraction still works.
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/unsupported") }), Some(&session)).unwrap();
    let unsupported = cdp.send("LP.click", json!({ "selector": "#flex" }), Some(&session)).unwrap_err();
    assert!(unsupported.message.contains("unsupported_capability"), "{}", unsupported.message);
    let layout_err = cdp.send("LP.layout", json!({}), Some(&session)).unwrap_err();
    assert!(layout_err.message.contains("unsupported_capability"), "{}", layout_err.message);
    let screenshot_err = cdp.send("Page.captureScreenshot", json!({ "format": "png" }), Some(&session)).unwrap_err();
    assert!(screenshot_err.message.contains("unsupported_capability"), "{}", screenshot_err.message);
    let text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    assert!(text["text"].as_str().unwrap().contains("UNSUPPORTED_PAGE_TEXT"));

    // WebGL/media elements are explicitly unsupported for layout/rendering but readable.
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/media") }), Some(&session)).unwrap();
    let media_layout = cdp.send("LP.layout", json!({}), Some(&session)).unwrap_err();
    assert!(media_layout.message.contains("unsupported_capability"), "{}", media_layout.message);
    let media_shot = cdp.send("Page.captureScreenshot", json!({ "format": "png" }), Some(&session)).unwrap_err();
    assert!(media_shot.message.contains("unsupported_capability"), "{}", media_shot.message);
    let media_pdf = cdp.send("Page.printToPDF", json!({}), Some(&session)).unwrap_err();
    assert!(media_pdf.message.contains("unsupported_capability"), "{}", media_pdf.message);
    let media_click = cdp.send("LP.click", json!({ "selector": "#c" }), Some(&session)).unwrap_err();
    assert!(media_click.message.contains("unsupported_capability"), "{}", media_click.message);
    let media_text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    assert!(media_text["text"].as_str().unwrap().contains("MEDIA_PAGE_TEXT"), "{media_text}");

    // Rendering supported corpus: PNG pixels match box background; PDF is valid.
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/render") }), Some(&session)).unwrap();
    let screenshot = cdp.send("Page.captureScreenshot", json!({ "format": "png" }), Some(&session)).unwrap();
    let png_bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, shot_data(&screenshot)).unwrap();
    assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    let decoder = png::Decoder::new(std::io::Cursor::new(&png_bytes));
    let mut reader = decoder.read_info().unwrap();
    let mut buffer = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buffer).unwrap();
    let channels = info.color_type.samples();
    let pixel = |x: u32, y: u32| -> (u8, u8, u8) {
        let offset = ((y * info.width + x) as usize) * channels;
        (buffer[offset], buffer[offset + 1], buffer[offset + 2])
    };
    assert_eq!(pixel(50, 40), (255, 0, 0), "red box background not rendered");
    assert_eq!(pixel(50, 100), (0, 0, 255), "blue box background not rendered");
    let pdf = cdp.send("Page.printToPDF", json!({}), Some(&session)).unwrap();
    let pdf_bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, shot_data(&pdf)).unwrap();
    let pdf_text = String::from_utf8_lossy(&pdf_bytes);
    assert!(pdf_text.starts_with("%PDF-1.4"), "{}", &pdf_text[..pdf_text.len().min(40)]);
    assert!(pdf_text.contains("Helvetica") && pdf_text.contains("RENDER_OK"), "pdf content missing text");
    assert!(pdf_text.trim_end().ends_with("%%EOF"));

    let _ = cdp.send("Browser.close", json!({}), None);
    assert!(child.wait().unwrap().success());
}

#[test]
fn es_module_import_graph_executes_relative_imports_and_singletons() {
    let port = serve(|request, _| {
        let path = request.split_whitespace().nth(1).unwrap_or("/");
        let content_type = if path.ends_with(".js") { "text/javascript" } else { "text/html" };
        let body = match path {
            "/app.html" => r#"<!doctype html><html><head><title>Modules</title></head><body><p id="out">WAITING</p><script type="module" src="/js/app.js"></script></body></html>"#,
            "/inline.html" => r#"<!doctype html><html><head><title>Inline Module</title></head><body><p id="out">WAITING</p><script type="module">import { base } from './js/lib/base.js'; document.getElementById('out').textContent = 'INLINE_' + base;</script></body></html>"#,
            "/js/app.js" => r#"import { label } from './lib/util.js'; import './side.js'; import { count, bump } from './lib/counter.js'; bump(); bump(); document.getElementById('out').textContent = label + ':' + globalThis.SIDE + ':C' + count + ':L' + globalThis.BASE_LOADS;"#,
            "/js/lib/util.js" => r#"import { base } from './base.js'; export const label = base + '_GRAPH_OK'; export const ignored = "import './fake.js'";"#,
            "/js/lib/base.js" => r#"globalThis.BASE_LOADS = (globalThis.BASE_LOADS || 0) + 1; export const base = 'MODULE';"#,
            "/js/side.js" => r#"globalThis.SIDE = 'SIDE_OK';"#,
            "/js/lib/counter.js" => r#"export let count = 0; export function bump() { count += 1; }"#,
            _ => "<p>NOT_FOUND</p>",
        };
        (200, vec![("Content-Type".to_string(), content_type.to_string())], body.to_string())
    });
    let (mut child, endpoint) = start_server(&[]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (_target, session) = create_page(&mut cdp);

    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/app.html") }), Some(&session)).unwrap();
    let text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    let text = text["text"].as_str().unwrap().to_string();
    assert!(text.contains("MODULE_GRAPH_OK:SIDE_OK:C2:L1"), "module graph failed: {text}");

    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/inline.html") }), Some(&session)).unwrap();
    let inline = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    let inline = inline["text"].as_str().unwrap().to_string();
    assert!(inline.contains("INLINE_MODULE"), "inline module import failed: {inline}");

    let _ = cdp.send("Browser.close", json!({}), None);
    let _ = child.wait();
}

#[test]
fn module_loader_rejects_file_cross_origin_and_dynamic_imports() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    let hit = Arc::new(AtomicBool::new(false));
    let hit_b = hit.clone();
    let port_b = serve(move |_, _| {
        hit_b.store(true, Ordering::SeqCst);
        (
            200,
            vec![("Content-Type".to_string(), "text/javascript".to_string())],
            "export default 'LEAK'; globalThis.CROSS_EXECUTED = true;".to_string(),
        )
    });
    let port_a = serve(move |request, _| {
        let path = request.split_whitespace().nth(1).unwrap_or("/");
        let body = match path {
            "/file.html" => r#"<!doctype html><html><body><p id="out">SAFE</p><script type="module">import 'file:///etc/passwd'; document.getElementById('out').textContent = 'LEAK';</script></body></html>"#.to_string(),
            "/cross.html" => format!(r#"<!doctype html><html><body><p id="out">SAFE</p><script type="module">import value from 'http://127.0.0.1:{port_b}/evil.js'; document.getElementById('out').textContent = 'LEAK:' + value;</script></body></html>"#),
            "/dynamic.html" => r#"<!doctype html><html><body><p id="out">SAFE</p><script type="module">import('file:///etc/passwd').then(function(){ document.getElementById('out').textContent = 'DYN_OK'; }).catch(function(e){ document.getElementById('out').textContent = 'DYN_REJECTED'; });</script></body></html>"#.to_string(),
            "/redirect.html" => r#"<!doctype html><html><body><p id="out">SAFE</p><script type="module" src="/redirect-module.js"></script></body></html>"#.to_string(),
            "/redirect-module.js" => String::new(),
            _ => "<p>NOT_FOUND</p>".to_string(),
        };
        if path == "/redirect-module.js" {
            return (
                302,
                vec![("Location".to_string(), format!("http://127.0.0.1:{port_b}/evil.js"))],
                String::new(),
            );
        }
        (200, vec![("Content-Type".to_string(), "text/html".to_string())], body)
    });
    let (mut child, endpoint) = start_server(&[]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (_target, session) = create_page(&mut cdp);

    for path in ["/file.html", "/cross.html", "/redirect.html"] {
        cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port_a}{path}") }), Some(&session)).unwrap();
        let text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
        let text = text["text"].as_str().unwrap().to_string();
        assert!(text.contains("SAFE"), "module failure should leave safe page body: {path}: {text}");
        assert!(!text.contains("root:x") && !text.contains("LEAK"), "module escape via {path}: {text}");
    }
    assert!(!hit.load(Ordering::SeqCst), "cross-origin module was fetched and executed");

    let (mut child2, endpoint2) = start_server(&[]);
    let mut cdp2 = CdpClient::connect(&endpoint2).unwrap();
    let (_target2, session2) = create_page(&mut cdp2);
    cdp2.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port_a}/dynamic.html") }), Some(&session2)).unwrap();
    let dynamic = cdp2.send("LP.getText", json!({}), Some(&session2)).unwrap();
    let dynamic = dynamic["text"].as_str().unwrap().to_string();
    assert!(dynamic.contains("DYN_REJECTED"), "dynamic import should reject cleanly: {dynamic}");
    assert!(!dynamic.contains("root:x") && !dynamic.contains("DYN_OK"), "dynamic import leaked or executed: {dynamic}");
    let sibling = cdp2.send("LP.getText", json!({}), Some(&session2)).unwrap();
    assert!(sibling["text"].is_string(), "session should remain usable after dynamic import attempt: {sibling}");
    let _ = cdp2.send("Browser.close", json!({}), None);
    let _ = child2.wait();

    let _ = cdp.send("Browser.close", json!({}), None);
    let _ = child.wait();
}

#[test]
fn module_loader_enforces_top_level_await_and_graph_limit() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    let chain_hits = Arc::new(AtomicUsize::new(0));
    let chain_hits_handler = chain_hits.clone();
    let port = serve(move |request, _| {
        let path = request.split_whitespace().nth(1).unwrap_or("/");
        let body = if path == "/tla.html" {
            r#"<!doctype html><html><body><p id="out">SAFE</p><script type="module">await Promise.resolve(); document.getElementById('out').textContent = 'TLA_OK';</script></body></html>"#.to_string()
        } else if path == "/cap.html" {
            r#"<!doctype html><html><body><p id="out">SAFE</p><script type="module" src="/chain/0.js"></script></body></html>"#.to_string()
        } else if let Some(rest) = path.strip_prefix("/chain/") {
            chain_hits_handler.fetch_add(1, Ordering::SeqCst);
            let index: usize = rest.trim_end_matches(".js").parse().unwrap_or(999);
            if index < 80 {
                format!("import './{}.js';", index + 1)
            } else {
                "document.getElementById('out').textContent = 'CAP_OK';".to_string()
            }
        } else {
            "<p>NOT_FOUND</p>".to_string()
        };
        (200, vec![("Content-Type".to_string(), "text/html".to_string())], body)
    });
    let (mut child, endpoint) = start_server(&[]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (_target, session) = create_page(&mut cdp);

    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/tla.html") }), Some(&session)).unwrap();
    let tla = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    let tla = tla["text"].as_str().unwrap().to_string();
    assert!(tla.contains("SAFE") && !tla.contains("TLA_OK"), "top-level await should be rejected: {tla}");

    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/cap.html") }), Some(&session)).unwrap();
    let cap = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    let cap = cap["text"].as_str().unwrap().to_string();
    assert!(cap.contains("SAFE") && !cap.contains("CAP_OK"), "module graph cap should stop execution: {cap}");
    let hits = chain_hits.load(Ordering::SeqCst);
    assert!(hits > 0 && hits <= 64, "module graph fetched {hits} chain modules, expected <= 64");

    let _ = cdp.send("Browser.close", json!({}), None);
    let _ = child.wait();
}

#[test]
fn cookies_respect_httponly_domain_path_and_credentials_omit() {
    let port_a = serve(|request, headers| {
        let path = request.split_whitespace().nth(1).unwrap_or("/");
        let cookie = header(headers, "cookie").unwrap_or("none").to_string();
        match path {
            "/set" => (
                200,
                vec![
                    ("Set-Cookie".to_string(), "sid=visible; Path=/".to_string()),
                    ("Set-Cookie".to_string(), "secret=hidden; Path=/; HttpOnly".to_string()),
                    ("Set-Cookie".to_string(), "evil=bad; Path=/; Domain=example.com".to_string()),
                    ("Set-Cookie".to_string(), "scoped=yes; Path=/foo".to_string()),
                    ("Content-Type".to_string(), "text/plain".to_string()),
                ],
                "SET".to_string(),
            ),
            "/cookies.html" => (
                200,
                vec![("Content-Type".to_string(), "text/html".to_string())],
                r#"<!doctype html><html><body>
<p id="doc">init</p><p id="net">init</p><p id="omit">init</p><p id="foo">init</p><p id="foobar">init</p>
<script>
fetch('/set').then(function(){ return fetch('/set'); }).then(function () {
  document.cookie = 'jsc=ok; Path=/';
  document.cookie = 'secret=evil; Path=/';
  document.getElementById('doc').textContent = 'DOC:' + document.cookie;
  return fetch('/echo');
}).then(function (r) { return r.text(); }).then(function (t) {
  document.getElementById('net').textContent = 'NET:' + t;
  return fetch('/echo', { credentials: 'omit' });
}).then(function (r) { return r.text(); }).then(function (t) {
  document.getElementById('omit').textContent = 'OMIT:' + t;
  return fetch('/foo/echo');
}).then(function (r) { return r.text(); }).then(function (t) {
  document.getElementById('foo').textContent = 'FOO:' + t;
  return fetch('/foobar/echo');
}).then(function (r) { return r.text(); }).then(function (t) {
  document.getElementById('foobar').textContent = 'FOOBAR:' + t;
});
</script></body></html>"#.to_string(),
            ),
            "/echo" | "/foo/echo" | "/foobar/echo" => (200, vec![("Content-Type".to_string(), "text/plain".to_string())], format!("cookie={cookie}")),
            _ => (404, vec![], "missing".to_string()),
        }
    });
    let (mut child, endpoint) = start_server(&[]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (_target, session) = create_page(&mut cdp);
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port_a}/cookies.html") }), Some(&session)).unwrap();
    let text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    let text = text["text"].as_str().unwrap().to_string();
    let line = |prefix: &str| -> String {
        text.lines()
            .find(|line| line.starts_with(prefix))
            .unwrap_or_else(|| panic!("missing {prefix} in {text}"))
            .to_string()
    };
    let doc = line("DOC:");
    assert!(doc.contains("sid=visible") && doc.contains("jsc=ok"), "document.cookie missing visible cookies: {doc}");
    assert!(!doc.contains("secret=hidden") && !doc.contains("evil=bad") && !doc.contains("scoped=yes"), "document.cookie leaked protected cookies: {doc}");
    let net = line("NET:");
    assert!(net.contains("sid=visible") && net.contains("secret=hidden") && net.contains("jsc=ok"), "network request missing allowed cookies: {net}");
    assert!(!net.contains("secret=evil"), "script overwrote HttpOnly cookie: {net}");
    assert!(!net.contains("evil=bad") && !net.contains("scoped=yes"), "invalid-domain or path-mismatched cookie sent: {net}");
    let omit = line("OMIT:");
    assert!(omit.contains("cookie=none"), "credentials omit should send no cookies: {omit}");
    let foo = line("FOO:");
    assert!(foo.contains("scoped=yes"), "path-matching cookie missing: {foo}");
    let foobar = line("FOOBAR:");
    assert!(!foobar.contains("scoped=yes"), "path-boundary cookie leaked to sibling path: {foobar}");

    let _ = cdp.send("Browser.close", json!({}), None);
    let _ = child.wait();
}

#[test]
fn web_api_url_events_raf_and_history_work_in_lite() {
    let port = serve(|_, _| {
        (
            200,
            vec![("Content-Type".to_string(), "text/html".to_string())],
            r#"<!doctype html><html><head><title>API</title></head><body>
<p id="out">WAIT</p><p id="raf">PENDING</p>
<script>
var out = [];
try {
  var u = new URL('/path?x=1&y=hello+world#part', location.origin);
  out.push('URL:' + u.pathname + u.search + u.hash + '|' + u.searchParams.get('y') + '|' + u.hostname);
  var sp = new URLSearchParams('a=1&b=two+words');
  sp.append('c', '3');
  sp.set('a', '9');
  sp.delete('b');
  out.push('SP:' + sp.toString() + '|' + sp.get('a') + '|' + sp.getAll('a').length + '|' + sp.has('c') + '|' + sp.size + '|' + Array.from(sp.keys()).join(','));
  var details = [];
  var ce = new CustomEvent('lens-ping', { detail: { n: 7 } });
  document.addEventListener('lens-ping', function (e) {
    details.push((e instanceof CustomEvent) + ':' + (e instanceof Event) + ':' + e.detail.n + ':' + e.type);
  });
  var dispatched = document.dispatchEvent(ce);
  out.push('EV:' + details.join(',') + ':' + (ce.target === document) + ':' + dispatched);
  var click = new Event('click', { cancelable: true });
  document.addEventListener('click', function (e) { e.preventDefault(); });
  var clickResult = document.dispatchEvent(click);
  out.push('CANCEL:' + click.defaultPrevented + ':' + clickResult);
  history.pushState({ k: 1 }, '', '/changed?q=2');
  out.push('HIST:' + location.pathname + '|' + location.search + '|' + history.state.k + '|' + history.length);
  try { history.pushState({}, '', 'http://example.com/other'); out.push('XORIGIN:BAD'); } catch (e) { out.push('XORIGIN:OK'); }
  requestAnimationFrame(function (ts) {
    document.getElementById('raf').textContent = 'RAF:' + (typeof ts) + ':' + (ts > 0);
  });
  out.push('PERF:' + (typeof performance.now() === 'number'));
} catch (e) {
  out.push('ERR:' + (e && e.message));
}
document.getElementById('out').textContent = out.join(';');
</script></body></html>"#.to_string(),
        )
    });
    let (mut child, endpoint) = start_server(&[]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (_target, session) = create_page(&mut cdp);
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/api.html") }), Some(&session)).unwrap();
    let text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    let text = text["text"].as_str().unwrap().to_string();
    assert!(text.contains("URL:/path?x=1&y=hello+world#part|hello world|127.0.0.1"), "URL API failed: {text}");
    assert!(text.contains("SP:a=9&c=3|9|1|true|2|a,c"), "URLSearchParams failed: {text}");
    assert!(text.contains("EV:true:true:7:lens-ping:true:true"), "CustomEvent failed: {text}");
    assert!(text.contains("CANCEL:true:false"), "preventDefault/dispatchEvent failed: {text}");
    assert!(text.contains("HIST:/changed|?q=2|1|2"), "history.pushState failed: {text}");
    assert!(text.contains("XORIGIN:OK"), "cross-origin history.pushState should reject: {text}");
    assert!(text.contains("PERF:true"), "performance.now missing: {text}");
    assert!(text.contains("RAF:number:true"), "requestAnimationFrame did not run: {text}");
    assert!(!text.contains("ERR:"), "unexpected script error: {text}");
    let _ = cdp.send("Browser.close", json!({}), None);
    let _ = child.wait();
}

#[test]
fn dom_geometry_matching_and_element_from_point_work() {
    let port = serve(|request, _| {
        let path = request.split_whitespace().nth(1).unwrap_or("/");
        let body = if path == "/geometry" {
            r#"<!doctype html><html><head><style>
                body { margin: 0px; }
                #box { width: 120px; height: 40px; padding: 5px; border: 2px solid #000000; margin-top: 10px; }
            </style></head><body><div id="box"><span id="inner" class="item">X</span><span id="next">N</span></div></body></html>"#.to_string()
        } else {
            "<p>NOT_FOUND</p>".to_string()
        };
        (200, vec![("Content-Type".to_string(), "text/html".to_string())], body)
    });
    let (mut child, endpoint) = start_server(&[]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (_target, session) = create_page(&mut cdp);
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/geometry") }), Some(&session)).unwrap();
    let evaluated = cdp
        .send(
            "Runtime.evaluate",
            json!({
                "expression": "JSON.stringify((function(){ var box = document.getElementById('box'); var inner = document.getElementById('inner'); var next = document.getElementById('next'); var rect = box.getBoundingClientRect(); var innerRect = inner.getBoundingClientRect(); return { rect: [rect.x, rect.y, rect.width, rect.height, rect.right, rect.bottom], offset: [box.offsetWidth, box.offsetHeight, box.offsetLeft, box.offsetTop], client: [box.clientWidth, box.clientHeight, box.scrollWidth, box.scrollHeight], inner: [innerRect.x, innerRect.y], matches: box.matches('#box') && inner.matches('.item') && !inner.matches('.nope'), closest: inner.closest('#box') === box && inner.closest('.missing') === null, siblings: box.firstElementChild === inner && box.lastElementChild === next && inner.nextElementSibling === next && next.previousElementSibling === inner, point: document.elementFromPoint(50, 30) === box, none: document.elementFromPoint(999, 999) === null, win: [window.innerWidth, window.innerHeight, window.devicePixelRatio] }; })())"
            }),
            Some(&session),
        )
        .unwrap();
    let value = evaluated["result"]["value"].as_str().unwrap_or("");
    let parsed: Value = serde_json::from_str(value).unwrap_or_else(|_| panic!("invalid geometry JSON: {evaluated}"));
    assert_eq!(parsed["rect"], json!([0, 10, 134, 54, 134, 64]), "{parsed}");
    assert_eq!(parsed["offset"], json!([134, 54, 0, 10]), "{parsed}");
    assert_eq!(parsed["client"], json!([130, 50, 130, 50]), "{parsed}");
    assert_eq!(parsed["inner"], json!([7, 17]), "{parsed}");
    assert_eq!(parsed["matches"], json!(true), "{parsed}");
    assert_eq!(parsed["closest"], json!(true), "{parsed}");
    assert_eq!(parsed["siblings"], json!(true), "{parsed}");
    assert_eq!(parsed["point"], json!(true), "{parsed}");
    assert_eq!(parsed["none"], json!(true), "{parsed}");
    assert_eq!(parsed["win"], json!([800, 600, 1]), "{parsed}");
    let _ = cdp.send("Browser.close", json!({}), None);
    let _ = child.wait();
}

#[test]
fn formdata_and_request_body_serialization_work() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || {
                let mut stream = stream;
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut header_end: Option<usize> = None;
                let mut content_length = 0usize;
                let mut content_type = String::new();
                loop {
                    let read = stream.read(&mut chunk).unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..read]);
                    if header_end.is_none() {
                        if let Some(pos) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
                            let end = pos + 4;
                            header_end = Some(end);
                            let head = String::from_utf8_lossy(&raw[..pos]);
                            for line in head.lines().skip(1) {
                                if let Some((name, value)) = line.split_once(':') {
                                    if name.trim().eq_ignore_ascii_case("content-length") {
                                        content_length = value.trim().parse().unwrap_or(0);
                                    } else if name.trim().eq_ignore_ascii_case("content-type") {
                                        content_type = value.trim().to_string();
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if raw.len() >= end + content_length {
                            break;
                        }
                    }
                }
                let request_line = String::from_utf8_lossy(&raw).lines().next().unwrap_or("").to_string();
                let path = request_line.split_whitespace().nth(1).unwrap_or("/");
                let (content_type_response, body) = if path == "/submit" {
                    let end = header_end.unwrap_or(raw.len());
                    let body_bytes = if end <= raw.len() { &raw[end..] } else { &[] };
                    let response = json!({
                        "status": "ok",
                        "contentType": content_type,
                        "body": String::from_utf8_lossy(body_bytes).to_string(),
                    });
                    ("application/json", response.to_string())
                } else {
                    (
                        "text/html; charset=utf-8",
                        r#"<!doctype html><html><body>
<p id="out">WAIT</p>
<form id="f"><input name="name" value="Ada"><input type="checkbox" name="agree" checked><input type="checkbox" name="skip"><input name="disabled" value="no" disabled></form>
<script>
var fd = new FormData(document.getElementById('f'));
fd.append('extra', 'hi there');
fd.set('name', 'Grace');
var direct = new FormData();
direct.append('a', '1'); direct.append('a', '2'); direct.set('a', '3');
var info = { direct: direct.getAll('a'), keys: Array.from(direct.keys()) };
fetch('/submit', { method: 'POST', body: fd })
  .then(function (r) { return r.json(); })
  .then(function (data) {
    info.status = data.status; info.contentType = data.contentType; info.body = data.body;
    return fetch('/submit', { method: 'POST', headers: { 'Content-Type': 'application/x-www-form-urlencoded' }, body: new URLSearchParams({ x: '1', y: 'two' }) });
  })
  .then(function (r) { return r.json(); })
  .then(function (data) {
    info.formStatus = data.status; info.formType = data.contentType; info.formBody = data.body;
    document.getElementById('out').textContent = JSON.stringify(info);
  })
  .catch(function (e) { document.getElementById('out').textContent = 'ERR:' + e.message; });
</script></body></html>"#.to_string(),
                    )
                };
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type_response}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(body.as_bytes());
            });
        }
    });
    let (mut child, endpoint) = start_server(&[]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (_target, session) = create_page(&mut cdp);
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/formdata") }), Some(&session)).unwrap();
    let text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    let text = text["text"].as_str().unwrap().to_string();
    assert!(!text.contains("WAIT") && !text.contains("ERR:"), "fetch/FormData did not settle: {text}");
    assert!(text.contains("\"direct\":[\"3\"]"), "FormData set/getAll failed: {text}");
    assert!(text.contains("multipart/form-data; boundary="), "multipart content type missing: {text}");
    assert!(text.contains("Grace"), "FormData form field missing: {text}");
    assert!(text.contains("hi there"), "FormData appended field missing: {text}");
    assert!(text.contains("\"status\":\"ok\""), "multipart request body missing: {text}");
    assert!(text.contains("agree"), "checked checkbox missing: {text}");
    assert!(!text.contains("skip"), "unchecked checkbox should be omitted: {text}");
    assert!(!text.contains("disabled"), "disabled control should be omitted: {text}");
    assert!(text.contains("\"formBody\":\"x=1&y=two\""), "URLSearchParams body encoding failed: {text}");
    let _ = cdp.send("Browser.close", json!({}), None);
    let _ = child.wait();
}

#[test]
fn mutation_observer_reports_child_attributes_and_subtree() {
    let port = serve(|_, _| {
        (
            200,
            vec![("Content-Type".to_string(), "text/html".to_string())],
            r#"<!doctype html><html><body>
<div id="root"><span id="child">old</span></div><p id="out">WAIT</p>
<script>
var callbackRecords = [];
var mo = new MutationObserver(function (list) { callbackRecords = callbackRecords.concat(list); });
var root = document.getElementById('root');
var child = document.getElementById('child');
mo.observe(root, { childList: true, subtree: true, attributes: true, attributeOldValue: true });
root.setAttribute('data-x', '1');
root.setAttribute('data-x', '2');
child.textContent = 'new';
var added = document.createElement('b');
added.id = 'added';
root.appendChild(added);
added.remove();
var records = mo.takeRecords();
var summary = records.map(function (r) {
  return r.type + ':' + (r.attributeName || '') + ':' + (r.oldValue === null ? 'null' : r.oldValue) + ':' + r.target.id + ':' + r.addedNodes.length + ':' + r.removedNodes.length;
});
var added2 = document.createElement('i');
root.appendChild(added2);
Promise.resolve().then(function () {
  return new Promise(function (resolve) { setTimeout(resolve, 0); });
}).then(function () {
  document.getElementById('out').textContent = JSON.stringify({ summary: summary, callbackCount: callbackRecords.length, callbackType: callbackRecords[0] && callbackRecords[0].type });
});
</script></body></html>"#.to_string(),
        )
    });
    let (mut child, endpoint) = start_server(&[]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (_target, session) = create_page(&mut cdp);
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/mutations") }), Some(&session)).unwrap();
    let text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    let text = text["text"].as_str().unwrap().to_string();
    assert!(!text.contains("WAIT"), "observer test did not finish: {text}");
    assert!(text.contains("attributes:data-x:null:root:0:0"), "first attribute record missing: {text}");
    assert!(text.contains("attributes:data-x:1:root:0:0"), "attribute oldValue missing: {text}");
    assert!(text.contains("childList::null:child:1:1"), "subtree childList record missing: {text}");
    assert!(text.contains("childList::null:root:1:0"), "append child record missing: {text}");
    assert!(text.contains("childList::null:root:0:1"), "remove child record missing: {text}");
    assert!(text.contains("\"callbackCount\":1"), "async observer callback not delivered once: {text}");
    assert!(text.contains("\"callbackType\":\"childList\""), "async callback record type wrong: {text}");
    let _ = cdp.send("Browser.close", json!({}), None);
    let _ = child.wait();
}

fn shot_data(value: &Value) -> &str {
    value["data"].as_str().expect("capture data")
}

#[test]
fn external_stylesheets_apply_to_extraction_and_layout() {
    let port = serve(|request, _| {
        let path = request.split_whitespace().nth(1).unwrap_or("/");
        let (content_type, body) = if path == "/styles.css" {
            ("text/css", "#secret { display: none; } #box { width: 120px; height: 40px; background-color: #00ff00; }".to_string())
        } else if path == "/page.html" {
            ("text/html", r#"<!doctype html><html><head><title>External CSS</title><link rel="stylesheet" href="/styles.css"></head><body><p id="secret">SECRET_TEXT</p><div id="box">BOX_TEXT</div></body></html>"#.to_string())
        } else {
            ("text/plain", "missing".to_string())
        };
        (200, vec![("Content-Type".to_string(), content_type.to_string())], body)
    });
    let (mut child, endpoint) = start_server(&[]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (_target, session) = create_page(&mut cdp);
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/page.html") }), Some(&session)).unwrap();
    let text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    let text = text["text"].as_str().unwrap().to_string();
    assert!(text.contains("BOX_TEXT"), "visible text missing: {text}");
    assert!(!text.contains("SECRET_TEXT"), "external stylesheet display:none was not applied: {text}");
    let _layout = cdp.send("LP.layout", json!({}), Some(&session)).unwrap();
    let box_node = cdp.send("Runtime.evaluate", json!({ "expression": "JSON.stringify(document.getElementById('box').getBoundingClientRect())" }), Some(&session)).unwrap();
    let rect: Value = serde_json::from_str(box_node["result"]["value"].as_str().unwrap()).unwrap();
    assert_eq!(rect["x"], 8, "external CSS rect x: {rect}");
    assert_eq!(rect["y"], 8, "external CSS rect y: {rect}");
    assert_eq!(rect["width"], 120, "external CSS width not applied: {rect}");
    assert_eq!(rect["height"], 40, "external CSS height not applied: {rect}");
    let resized = cdp
        .send(
            "Runtime.evaluate",
            json!({ "expression": "document.getElementById('box').style.width = '60px'; document.getElementById('box').getBoundingClientRect().width" }),
            Some(&session),
        )
        .unwrap();
    assert_eq!(resized["result"]["value"], 60, "style cache not invalidated by DOM mutation: {resized}");
    let _ = cdp.send("Browser.close", json!({}), None);
    let _ = child.wait();
}

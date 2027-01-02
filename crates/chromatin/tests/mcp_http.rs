use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use chromatin_core::daemon::wait_for_daemon;
use chromatin_core::identity::AgentIdentityStore;
use chromatin_core::setup::find_chromium_binary;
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

fn http(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> (u16, Value, String) {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let mut request = format!("{method} {path} HTTP/1.1\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    if method == "POST" {
        request.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
    }
    request.push_str("Connection: close\r\n\r\n");
    request.push_str(body);
    stream.write_all(request.as_bytes()).unwrap();
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    let status: u16 = response
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let body_text = response.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    let parsed = serde_json::from_str(&body_text).unwrap_or(Value::Null);
    (status, parsed, body_text)
}

fn rpc(port: u16, token: &str, payload: Value) -> (u16, Value) {
    let host = format!("127.0.0.1:{port}");
    let (status, json, _) = http(
        port,
        "POST",
        "/mcp",
        &[
            ("Host", &host),
            ("Authorization", &format!("Bearer {token}")),
            ("Origin", &format!("http://{host}")),
        ],
        &payload.to_string(),
    );
    (status, json)
}

fn tool_call(port: u16, token: &str, name: &str, args: Value) -> (bool, Value) {
    let (status, response) = rpc(
        port,
        token,
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":name,"arguments":args}}),
    );
    assert_eq!(status, 200, "tool call HTTP status {status}: {response}");
    let result = &response["result"];
    let is_error = result["isError"].as_bool().unwrap_or(true);
    let text = result["content"][0]["text"].as_str().unwrap_or("");
    let parsed = serde_json::from_str(text).unwrap_or(Value::String(text.to_string()));
    (is_error, parsed)
}

#[test]
fn mcp_http_trust_limits_agent_policy_and_snapshot_loop() {
    let root = temp_root("mcp-http");
    unsafe {
        std::env::set_var("CHROMATIN_HOME", &root);
    }
    let token = "test-bearer-token-123";
    let mut server: Child = Command::new(exe())
        .args(["mcp.http", "--port", "0", "--token", token])
        .env("CHROMATIN_HOME", &root)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = server.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(line.trim()).unwrap();
    let port = ready["port"].as_u64().unwrap() as u16;
    assert_eq!(ready["bind"], "127.0.0.1");
    assert!(ready["endpoint"].as_str().unwrap().starts_with("http://127.0.0.1:"));
    let host = format!("127.0.0.1:{port}");

    // Host/Origin/token/size guards.
    let (status, _, _) = http(port, "POST", "/mcp", &[("Host", "evil.example"), ("Authorization", &format!("Bearer {token}"))], "{}");
    assert_eq!(status, 403);
    let (status, body, _) = http(port, "POST", "/mcp", &[("Host", &host)], "{}");
    assert_eq!(status, 401, "{body}");
    let (status, body, _) = http(port, "POST", "/mcp", &[("Host", &host), ("Authorization", "Bearer wrong")], "{}");
    assert_eq!(status, 403, "{body}");
    let (status, body, _) = http(
        port,
        "POST",
        "/mcp",
        &[("Host", &host), ("Origin", "http://evil.example"), ("Authorization", &format!("Bearer {token}"))],
        "{}",
    );
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["error"], "origin_not_allowed");
    let (status, _, _) = http(port, "GET", "/health", &[("Host", &host)], "");
    assert_eq!(status, 200);
    {
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let big = "x".repeat(1_100_000);
        let request = format!(
            "POST /mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            big.len()
        );
        let _ = stream.write_all(request.as_bytes());
        let mut response = String::new();
        let _ = stream.read_to_string(&mut response);
        assert!(response.starts_with("HTTP/1.1 413"), "oversized body response: {}", &response[..response.len().min(80)]);
    }

    // Initialize, resources/skills bundle, tools/list.
    let (status, init) = rpc(port, token, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}));
    assert_eq!(status, 200);
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init["result"]["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
    assert!(init["result"]["capabilities"]["resources"].is_object());
    let (_, resources) = rpc(port, token, json!({"jsonrpc":"2.0","id":2,"method":"resources/list","params":{}}));
    assert_eq!(resources["result"]["resources"][0]["uri"], "chromatin://skills/chromatin");
    assert_eq!(resources["result"]["resources"][0]["version"], env!("CARGO_PKG_VERSION"));
    let (_, skill) = rpc(port, token, json!({"jsonrpc":"2.0","id":3,"method":"resources/read","params":{"uri":"chromatin://skills/chromatin"}}));
    let skill_text = skill["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(skill_text.contains("page.open") && skill_text.contains("page.inspect") && skill_text.contains("mcp.http"));
    assert!(skill_text.contains(&format!("version: {}", env!("CARGO_PKG_VERSION"))));
    let (_, tools) = rpc(port, token, json!({"jsonrpc":"2.0","id":4,"method":"tools/list","params":{}}));
    let tool_names: Vec<String> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_string))
        .collect();
    assert!(tool_names.contains(&"chromatin_inspect".to_string()));
    assert!(tool_names.contains(&"chromatin_wait_network".to_string()));
    assert!(tool_names.contains(&"chromatin_batch_text".to_string()));

    // Agent identity policy: unauthorized agent cannot touch operator profile.
    let identities = AgentIdentityStore::with_root(root.join("agents"));
    let issued = identities.issue("mcp-agent").unwrap();
    let (services, created) = tool_call(port, token, "chromatin_profile_create", json!({"name": "owned-by-operator"}));
    assert!(!services, "operator profile create failed: {created}");
    let (is_error, denied) = tool_call(port, &issued.token, "chromatin_open", json!({"profile": "owned-by-operator", "url": "about:blank"}));
    assert!(is_error, "agent should be denied operator profile: {denied}");
    assert!(denied.as_str().unwrap_or("").contains("unauthorized_agent"), "{denied}");

    // Snapshot -> act -> verify loop over HTTP MCP (Chromium).
    if find_chromium_binary().is_some() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let page_port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                thread::spawn(move || {
                    let mut stream = stream;
                    let mut buffer = [0u8; 4096];
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    if read == 0 {
                        return;
                    }
                    let body = "<!doctype html><html><head><title>MCP Fixture</title></head><body><button id=\"go\" onclick=\"document.getElementById('out').textContent='MCP_CLICKED'\">Press Me</button><p id=\"out\">WAITING</p></body></html>";
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes());
                });
            }
        });
        let (is_error, _) = tool_call(port, token, "chromatin_profile_create", json!({"name": "mcp-work"}));
        assert!(!is_error);
        let (is_error, opened) = tool_call(port, token, "chromatin_open", json!({"profile": "mcp-work", "url": format!("http://127.0.0.1:{page_port}/")}));
        assert!(!is_error, "chromatin_open failed: {opened}");
        let (is_error, inspect) = tool_call(port, token, "chromatin_inspect", json!({"profile": "mcp-work"}));
        assert!(!is_error, "chromatin_inspect failed: {inspect}");
        let reference = inspect["refs"]
            .as_object()
            .unwrap()
            .iter()
            .find(|(_, value)| value["name"] == "Press Me")
            .map(|(key, _)| key.clone())
            .expect("inspect ref for Press Me");
        let (is_error, clicked) = tool_call(port, token, "chromatin_click", json!({"profile": "mcp-work", "ref": reference}));
        assert!(!is_error, "chromatin_click failed: {clicked}");
        let (is_error, text) = tool_call(port, token, "chromatin_text", json!({"profile": "mcp-work"}));
        assert!(!is_error, "chromatin_text failed: {text}");
        assert!(text["text"].as_str().unwrap().contains("MCP_CLICKED"), "verify loop failed: {text}");
        let (is_error, stopped) = tool_call(port, token, "chromatin_browser_stop", json!({"profile": "mcp-work"}));
        assert!(!is_error, "browser stop failed: {stopped}");
    }

    // Skills CLI matches server version.
    let skills_out = root.join("installed-skill.md");
    let output = Command::new(exe())
        .args(["skills", "--out", skills_out.to_str().unwrap(), "--json"])
        .env("CHROMATIN_HOME", &root)
        .output()
        .unwrap();
    assert!(output.status.success());
    let skills_json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(skills_json["version"], env!("CARGO_PKG_VERSION"));
    assert!(skills_out.is_file());

    // Non-loopback bind refused without explicit override.
    let refused = Command::new(exe())
        .args(["mcp.http", "--bind", "0.0.0.0", "--port", "0", "--token", "x"])
        .env("CHROMATIN_HOME", &root)
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2), "bind refusal output: {}", String::from_utf8_lossy(&refused.stdout));
    let refused_json: Value = serde_json::from_slice(&refused.stdout).unwrap_or(Value::Null);
    assert_eq!(refused_json["error"]["code"], "non_loopback_bind_refused");

    if let Ok(mut client) = chromatin_core::daemon::connect_daemon(1000) {
        let _ = client.request("shutdown", json!({}));
    }
    let _ = wait_for_daemon(200);
    let _ = server.kill();
    let _ = server.wait();
    let _ = fs::remove_dir_all(&root);
}

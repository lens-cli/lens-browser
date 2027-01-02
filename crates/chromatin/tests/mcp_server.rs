use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};
use std::thread;
use std::time::Duration;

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

fn run_cli(root: &Path, args: &[&str]) {
    let _ = Command::new(exe())
        .args(args)
        .env("CHROMATIN_HOME", root)
        .output()
        .unwrap();
}

#[test]
fn mcp_initialize_list_tools_and_call() {
    let root = temp_root("mcp");
    unsafe {
        std::env::set_var("CHROMATIN_HOME", &root);
    }
    let listener = TcpListener::bind("127.0.0.1:0").ok();
    let has_listener = listener.is_some();
    let mut port = 0u16;
    if let Some(listener) = listener {
        port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let body = "<!doctype html><html><head><title>MCP Page</title></head><body><p>MCP_TOKEN_1</p><button>Go</button></body></html>";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
    }

    let mut child = Command::new(exe())
        .arg("mcp")
        .env("CHROMATIN_HOME", &root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let rpc = |stdin: &mut ChildStdin, reader: &mut BufReader<ChildStdout>, message: Value| -> Value {
        writeln!(stdin, "{}", serde_json::to_string(&message).unwrap()).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(line.trim()).unwrap()
    };

    let init = rpc(&mut stdin, &mut reader, json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}}));
    assert_eq!(init["result"]["serverInfo"]["name"], "chromatin");
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");

    // notification (no id) gets no response; send initialized next and test tools/list directly.
    writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).unwrap();
    let list = rpc(&mut stdin, &mut reader, json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    let tools = list["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "chromatin_open"));
    assert!(tools.iter().any(|tool| tool["name"] == "chromatin_text"));
    assert!(tools.len() >= 10);

    let created = rpc(&mut stdin, &mut reader, json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "chromatin_profile_create", "arguments": {"name": "work"}}}));
    assert_eq!(created["result"]["isError"], false, "create: {created}");

    let unknown = rpc(&mut stdin, &mut reader, json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "nope", "arguments": {}}}));
    assert_eq!(unknown["result"]["isError"], true);

    if find_chromium_binary().is_some() && has_listener {
        let opened = rpc(&mut stdin, &mut reader, json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "chromatin_open", "arguments": {"profile": "work", "url": format!("http://127.0.0.1:{port}/")}}}));
        assert_eq!(opened["result"]["isError"], false, "open: {opened}");
        let opened_text = opened["result"]["content"][0]["text"].as_str().unwrap();
        assert!(opened_text.contains("MCP Page"), "open text: {opened_text}");

        let text = rpc(&mut stdin, &mut reader, json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "chromatin_text", "arguments": {"profile": "work"}}}));
        assert_eq!(text["result"]["isError"], false, "text: {text}");
        let text_inner = text["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text_inner.contains("MCP_TOKEN_1"), "text: {text_inner}");

        let inspect = rpc(&mut stdin, &mut reader, json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "chromatin_inspect", "arguments": {"profile": "work"}}}));
        assert_eq!(inspect["result"]["isError"], false, "inspect: {inspect}");
        let inspect_inner = inspect["result"]["content"][0]["text"].as_str().unwrap();
        assert!(inspect_inner.contains("button"), "inspect: {inspect_inner}");

        let stopped = rpc(&mut stdin, &mut reader, json!({"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {"name": "chromatin_browser_stop", "arguments": {"profile": "work"}}}));
        assert_eq!(stopped["result"]["isError"], false, "stop: {stopped}");
    }
    drop(stdin);
    let _ = child.wait();
    run_cli(&root, &["daemon.close", "--json"]);
    thread::sleep(Duration::from_millis(100));
    fs::remove_dir_all(&root).unwrap();
}

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use chromatin_core::daemon::wait_for_daemon;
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

#[test]
fn plugins_are_opt_in_permission_checked_and_contained() {
    let root = temp_root("plugins");
    unsafe {
        std::env::set_var("CHROMATIN_HOME", &root);
    }
    let mut daemon: Child = Command::new(exe())
        .arg("__daemon")
        .env("CHROMATIN_HOME", &root)
        .env("CHROMATIN_IDLE_TIMEOUT_MS", "30000")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _client = wait_for_daemon(15_000).unwrap();

    let (_, empty) = run_cli(&root, &["plugin.list", "--json"]);
    assert!(empty["plugins"].as_array().unwrap().is_empty(), "plugins must be opt-in: {empty}");
    let manifest_path = root.join("demo-plugin.json");
    let manifest = json!({
        "name": "demo",
        "version": "0.1.0",
        "description": "Demo plugin fixture",
        "permissions": ["process.exec", "browser.read"],
        "commands": [
            {"name": "version", "description": "Print skill bundle", "action": {"program": exe(), "args": ["skills", "--json"]}, "permissions": ["process.exec"]},
            {"name": "denied", "description": "Requires undeclared permission", "action": {"program": exe(), "args": ["skills"]}, "permissions": ["browser.write"]},
            {"name": "hang", "description": "Never exits", "action": {"program": exe(), "args": ["__hold"]}, "permissions": ["process.exec"]},
            {"name": "fail", "description": "Exits with usage error", "action": {"program": exe(), "args": ["no.such.command"]}, "permissions": ["process.exec"]}
        ]
    });
    fs::write(&manifest_path, serde_json::to_string_pretty(&manifest).unwrap()).unwrap();

    let (code, loaded) = run_cli(&root, &["plugin.load", manifest_path.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "plugin.load failed: {loaded}");
    assert_eq!(loaded["loaded"], true);
    assert_eq!(loaded["name"], "demo");
    let log_path = PathBuf::from(loaded["logFile"].as_str().unwrap());
    let log_text = fs::read_to_string(&log_path).expect("plugin load log missing");
    assert!(log_text.contains("plugin loaded name=demo"), "load not logged: {log_text}");

    let (_, listed) = run_cli(&root, &["plugin.list", "--json"]);
    let plugins = listed["plugins"].as_array().unwrap();
    assert_eq!(plugins.len(), 1);
    assert_eq!(plugins[0]["name"], "demo");
    assert_eq!(plugins[0]["permissions"], json!(["process.exec", "browser.read"]));

    let (code, ran) = run_cli(&root, &["plugin.run", "demo", "version", "--json"]);
    assert_eq!(code, 0, "plugin run failed: {ran}");
    assert_eq!(ran["exitCode"], 0);
    assert!(ran["stdout"].as_str().unwrap().contains("chromatin"), "plugin stdout: {ran}");

    let (code, denied) = run_cli(&root, &["plugin.run", "demo", "denied", "--json"]);
    assert_ne!(code, 0);
    assert_eq!(denied["error"]["code"], "plugin_permission_denied", "{denied}");
    let (code, unknown) = run_cli(&root, &["plugin.run", "demo", "nope", "--json"]);
    assert_ne!(code, 0);
    assert_eq!(unknown["error"]["code"], "plugin_command_not_found", "{unknown}");

    let (code, failed) = run_cli(&root, &["plugin.run", "demo", "fail", "--json"]);
    assert_ne!(code, 0);
    assert_eq!(failed["error"]["code"], "plugin_failed", "{failed}");
    let (code, alive) = run_cli(&root, &["plugin.run", "demo", "version", "--json"]);
    assert_eq!(code, 0, "runtime did not survive failing plugin: {alive}");

    let started = Instant::now();
    let (code, timeout) = run_cli(&root, &["plugin.run", "demo", "hang", "--timeout", "200", "--json"]);
    assert_eq!(code, 4, "expected timeout exit 4: {timeout}");
    assert_eq!(timeout["error"]["code"], "plugin_timeout", "{timeout}");
    assert!(started.elapsed() < Duration::from_secs(5), "timeout took too long: {:?}", started.elapsed());
    let (code, after) = run_cli(&root, &["plugin.run", "demo", "version", "--json"]);
    assert_eq!(code, 0, "runtime did not survive timed-out plugin: {after}");

    let bad_path = root.join("bad-plugin.json");
    fs::write(&bad_path, "{not json").unwrap();
    let (code, bad) = run_cli(&root, &["plugin.load", bad_path.to_str().unwrap(), "--json"]);
    assert_eq!(code, 2);
    assert_eq!(bad["error"]["code"], "invalid_plugin", "{bad}");

    let _ = run_cli(&root, &["daemon.close", "--json"]);
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn webmcp_page_tools_are_discovered_and_called_on_fixture() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("webmcp");
    unsafe {
        std::env::set_var("CHROMATIN_HOME", &root);
    }
    let mut daemon: Child = Command::new(exe())
        .arg("__daemon")
        .env("CHROMATIN_HOME", &root)
        .env("CHROMATIN_IDLE_TIMEOUT_MS", "30000")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _client = wait_for_daemon(15_000).unwrap();
    assert_eq!(run_cli(&root, &["profile.create", "work", "--json"]).0, 0);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || {
                let mut stream = stream;
                let mut buffer = [0u8; 4096];
                let read = stream.read(&mut buffer).unwrap_or(0);
                if read == 0 {
                    return;
                }
                let body = r#"<!doctype html><html><head><title>WebMCP Fixture</title></head><body><p>WEBMCP_PAGE</p>
<script>
navigator.modelContext.provideContext({
  tools: [{
    name: 'lookup',
    description: 'Look up a value',
    inputSchema: { type: 'object', properties: { key: { type: 'string' } }, required: ['key'] },
    permissions: ['page.data'],
    execute: async (args) => ({ key: args.key, value: 'WEBMCP_RESULT:' + args.key, token: 'SECRET_WEBMCP_TOKEN' })
  }]
});
</script>
</body></html>"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            });
        }
    });
    let (code, opened) = run_cli(&root, &["page.open", &format!("http://127.0.0.1:{port}/"), "--profile", "work", "--json"]);
    assert_eq!(code, 0, "open failed: {opened}");

    let (code, tools) = run_cli(&root, &["webmcp.tools", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "webmcp.tools failed: {tools}");
    assert_eq!(tools["protocol"], "webmcp-0.1");
    assert_eq!(tools["available"], true, "{tools}");
    let list = tools["tools"].as_array().unwrap();
    assert_eq!(list.len(), 1, "{tools}");
    assert_eq!(list[0]["name"], "lookup");
    assert_eq!(list[0]["description"], "Look up a value");
    assert_eq!(list[0]["inputSchema"]["properties"]["key"]["type"], "string");
    assert!(list[0].get("execute").is_none(), "execute leaked into discovery: {tools}");

    let (code, called) = run_cli(&root, &["webmcp.call", "lookup", "{\"key\":\"ada\"}", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "webmcp.call failed: {called}");
    assert_eq!(called["result"]["value"], "WEBMCP_RESULT:ada", "{called}");
    assert_eq!(called["result"]["token"], "[REDACTED]", "{called}");
    assert!(!called.to_string().contains("SECRET_WEBMCP_TOKEN"), "webmcp result leaked token: {called}");

    let (code, missing) = run_cli(&root, &["webmcp.call", "missing", "{}", "--profile", "work", "--json"]);
    assert_ne!(code, 0);
    assert_eq!(missing["error"]["code"], "tool_not_found", "{missing}");

    let _ = run_cli(&root, &["browser.stop", "--profile", "work", "--json"]);
    let _ = run_cli(&root, &["daemon.close", "--json"]);
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    let _ = fs::remove_dir_all(&root);
}

use std::io::{BufRead, BufReader, Write};

use lens_core::daemon::ensure_daemon;
use lens_core::error::{EXIT_FAILURE, LensError};
use serde_json::{Value, json};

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
    json!({
        "tools": [
            tool("lens_profile_create", "Create a persistent browser profile", json!({"name": {"type": "string"}}), vec!["name"]),
            tool("lens_open", "Open a URL in the profile's browser", json!({"url": {"type": "string"}, "profile": {"type": "string"}}), vec!["url", "profile"]),
            tool("lens_text", "Read the visible text of the current page", json!({"profile": {"type": "string"}}), vec!["profile"]),
            tool("lens_inspect", "Return the semantic page snapshot with stable element refs", json!({"profile": {"type": "string"}}), vec!["profile"]),
            tool("lens_click", "Click an element by ref from lens_inspect", json!({"profile": {"type": "string"}, "ref": {"type": "string"}}), vec!["profile", "ref"]),
            tool("lens_fill", "Fill an input by ref with a value", json!({"profile": {"type": "string"}, "ref": {"type": "string"}, "value": {"type": "string"}}), vec!["profile", "ref", "value"]),
            tool("lens_press", "Press a keyboard key in the page", json!({"profile": {"type": "string"}, "key": {"type": "string"}}), vec!["profile", "key"]),
            tool("lens_screenshot", "Save a PNG screenshot to a path", json!({"profile": {"type": "string"}, "path": {"type": "string"}}), vec!["profile", "path"]),
            tool("lens_console", "Capture console messages and page errors", json!({"profile": {"type": "string"}}), vec!["profile"]),
            tool("lens_tabs", "List browser tabs for a profile", json!({"profile": {"type": "string"}}), vec!["profile"]),
            tool("lens_browser_start", "Start the profile browser (headless or headed)", json!({"profile": {"type": "string"}, "mode": {"type": "string"}}), vec!["profile"]),
            tool("lens_browser_stop", "Stop the profile browser", json!({"profile": {"type": "string"}}), vec!["profile"]),
        ]
    })
}

fn daemon_call(method: &str, params: Value) -> Result<Value, LensError> {
    let mut client = ensure_daemon()?;
    client.request(method, params)
}

fn call_tool(name: &str, args: &Value) -> Result<Value, LensError> {
    let profile = args.get("profile").and_then(Value::as_str);
    let text_arg = |key: &str| -> Result<String, LensError> {
        args.get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| LensError::usage("usage", format!("Missing argument: {key}")))
    };
    let profile_required = || -> Result<String, LensError> {
        profile
            .map(str::to_string)
            .ok_or_else(|| LensError::usage("usage", "Missing argument: profile"))
    };
    match name {
        "lens_profile_create" => {
            let name = text_arg("name")?;
            let store = lens_core::ProfileStore::new();
            Ok(json!({ "profile": store.create(&name)? }))
        }
        "lens_open" => {
            let url = text_arg("url")?;
            let profile = profile_required()?;
            daemon_call("page.open", json!({ "profile": profile, "url": url }))
        }
        "lens_text" => daemon_call("page.text", json!({ "profile": profile_required()? })),
        "lens_inspect" => daemon_call("page.inspect", json!({ "profile": profile_required()? })),
        "lens_click" => {
            let reference = text_arg("ref")?;
            daemon_call("page.click", json!({ "profile": profile_required()?, "ref": reference }))
        }
        "lens_fill" => {
            let reference = text_arg("ref")?;
            let value = text_arg("value")?;
            daemon_call("page.fill", json!({ "profile": profile_required()?, "ref": reference, "value": value }))
        }
        "lens_press" => {
            let key = text_arg("key")?;
            daemon_call("page.press", json!({ "profile": profile_required()?, "key": key }))
        }
        "lens_screenshot" => {
            let path = text_arg("path")?;
            daemon_call("page.screenshot", json!({ "profile": profile_required()?, "path": path }))
        }
        "lens_console" => daemon_call("page.console", json!({ "profile": profile_required()? })),
        "lens_tabs" => daemon_call("tab.list", json!({ "profile": profile_required()? })),
        "lens_browser_start" => {
            let mode = args.get("mode").and_then(Value::as_str).unwrap_or("headless");
            daemon_call("browser.start", json!({ "profile": profile_required()?, "mode": mode }))
        }
        "lens_browser_stop" => daemon_call("browser.stop", json!({ "profile": profile_required()? })),
        other => Err(LensError::usage("unknown_tool", format!("Unknown tool: {other}"))),
    }
}

fn handle_message(message: &Value) -> Option<Value> {
    let id = message.get("id").cloned();
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    let params = message.get("params").cloned().unwrap_or(json!({}));
    if id.is_none() {
        return None;
    }
    let id = id.unwrap_or(Value::Null);
    let respond = |result: Value| Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    let error = |code: i64, message: String| Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }));
    match method {
        "initialize" => respond(json!({
            "protocolVersion": "2025-03-26",
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "lens-browser", "version": env!("CARGO_PKG_VERSION") },
        })),
        "ping" => respond(json!({})),
        "tools/list" => respond(tool_list()),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            Some(match call_tool(name, &args) {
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
        if let Some(response) = handle_message(&message) {
            writeln!(output, "{response}").ok();
            output.flush().ok();
        }
    }
    Ok(())
}

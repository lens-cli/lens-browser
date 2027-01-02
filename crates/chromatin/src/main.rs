use std::env;
use std::process::ExitCode;

mod dashboard;
mod mcp;
use chromatin_core::daemon::{connect_daemon, ensure_daemon, run_daemon, run_supervisor};
use chromatin_core::setup::{install_engine_version, run_doctor, InstallOptions};
use chromatin_core::{LensError, ProfileStore, SessionStore, EXIT_FAILURE, EXIT_OK, EXIT_TIMEOUT, EXIT_USAGE};
use serde_json::json;

fn usage() -> &'static str {
    "Chromatin (chromatin CLI) — agent-first browser runtime\n\nUsage: chromatin <command> [args] [flags]\n\nProfile commands:\n  profile.create <name>\n  profile.list\n  profile.show <name>\n  profile.delete <name> --yes\n\nSession commands:\n  session.create --profile <name> [--mode headless|headed]\n  session.create --ephemeral [--mode headless|headed]\n  session.list\n  session.show <id>\n  session.delete <id> --yes\n\nSetup commands:\n  engine.install --source <path> --version <v> [--engine lite] [--sha256 <hex>] [--api-version 1]\n  engine.upgrade --source <path> --version <v> [--engine lite] [--sha256 <hex>] [--api-version 1]\n  doctor\n  daemon.connect\n  daemon.close\n\nMCP and skills:
  mcp                       Start the MCP server on stdio
  mcp.http [--bind 127.0.0.1] [--port 8765] [--token-file path] [--allow-non-loopback]
  dashboard [--bind 127.0.0.1] [--port 8766] [--allow-non-loopback]
  skills [--out <path>]     Print/install the versioned agent skill bundle

Global flags:\n  --json    Machine-readable JSON on stdout\n  --yes     Confirm destructive operations\n  --help    Show this help"
}

fn run(args: &[String]) -> Result<serde_json::Value, LensError> {
    let mut positional = Vec::new();
    let mut yes = false;
    let mut value_flags: Vec<(String, String)> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--json" => {}
            "--yes" | "-y" => yes = true,
            "--help" | "-h" => {
                return Ok(json!({ "help": usage() }));
            }
            "--ephemeral" => {
                value_flags.push(("ephemeral".to_string(), "true".to_string()));
            }
            "--allow-private-network" => {
                value_flags.push(("allow-private-network".to_string(), "true".to_string()));
            }
            "--detach" => {
                value_flags.push(("detach".to_string(), "true".to_string()));
            }
            "--continue" => {
                value_flags.push(("continue".to_string(), "true".to_string()));
            }
            "--fail-fast" => {
                value_flags.push(("fail-fast".to_string(), "true".to_string()));
            }
            "--profile" | "--session" | "--mode" | "--source" | "--version" | "--sha256" | "--api-version" | "--engine" | "--timeout" | "--out" | "--max-attempts" | "--agent-eval" | "--auto-pass-ms" => {
                let Some(value) = args.get(i + 1) else {
                    return Err(LensError::usage("usage", format!("Flag {arg} requires a value.")));
                };
                value_flags.push((arg.trim_start_matches("--").to_string(), value.clone()));
                i += 1;
            }
            other if other.starts_with("--") => {
                return Err(LensError::usage("usage", format!("Unknown flag: {arg}")));
            }
            other => positional.push(other.to_string()),
        }
        i += 1;
    }
    let Some(command) = positional.first() else {
        return Ok(json!({ "help": usage() }));
    };
    let flag = |name: &str| {
        value_flags
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    let require = |index: usize, name: &str| -> Result<String, LensError> {
        positional
            .get(index)
            .cloned()
            .ok_or_else(|| LensError::usage("usage", format!("Missing argument: {name}")))
    };
    let base_target = |command: &str| -> Result<serde_json::Map<String, serde_json::Value>, LensError> {
        if let Some(session) = flag("session") {
            let mut map = serde_json::Map::new();
            map.insert("sessionId".to_string(), json!(session));
            return Ok(map);
        }
        if let Some(profile) = flag("profile") {
            let mut map = serde_json::Map::new();
            map.insert("profile".to_string(), json!(profile));
            return Ok(map);
        }
        if let Ok(session) = env::var("CHROMATIN_SESSION") {
            if !session.trim().is_empty() {
                let mut map = serde_json::Map::new();
                map.insert("sessionId".to_string(), json!(session.trim()));
                return Ok(map);
            }
        }
        if let Ok(profile) = env::var("CHROMATIN_PROFILE") {
            if !profile.trim().is_empty() {
                let mut map = serde_json::Map::new();
                map.insert("profile".to_string(), json!(profile.trim()));
                return Ok(map);
            }
        }
        let mut client = ensure_daemon()?;
        let sessions = client
            .request("session.list", json!({}))?
            .get("sessions")
            .and_then(|value| value.as_array())
            .cloned()
            .unwrap_or_default();
        let active: Vec<serde_json::Value> = sessions
            .into_iter()
            .filter(|session| session.get("running").and_then(|value| value.as_bool()) == Some(true))
            .collect();
        match active.len() {
            1 => {
                let id = active[0].get("id").and_then(|value| value.as_str()).unwrap_or("").to_string();
                let mut map = serde_json::Map::new();
                map.insert("sessionId".to_string(), json!(id));
                Ok(map)
            }
            0 => Err(LensError::new(
                "no_active_session",
                format!("{command} requires --profile <name>, --session <id>, CHROMATIN_SESSION, or exactly one active session (none are running)."),
                EXIT_USAGE,
            )),
            _ => {
                let candidates: Vec<serde_json::Value> = active
                    .iter()
                    .map(|session| json!({
                        "sessionId": session.get("id").cloned().unwrap_or(serde_json::Value::Null),
                        "profile": session.get("profile").cloned().unwrap_or(serde_json::Value::Null),
                        "mode": session.get("mode").cloned().unwrap_or(serde_json::Value::Null),
                        "engine": session.get("engine").cloned().unwrap_or(serde_json::Value::Null),
                    }))
                    .collect();
                Err(LensError::new(
                    "ambiguous_target",
                    format!("{command} found {} active sessions; specify --profile, --session, or CHROMATIN_SESSION.", candidates.len()),
                    EXIT_USAGE,
                )
                .with_details(json!({ "candidates": candidates })))
            }
        }
    };
    let profiles = ProfileStore::new();
    let sessions = SessionStore::with_store(chromatin_core::paths::sessions_root(), profiles.clone());
    match command.as_str() {
        "version" | "--version" => Ok(json!({ "name": "chromatin", "version": env!("CARGO_PKG_VERSION") })),
        "profile.create" => {
            let name = require(1, "name")?;
            Ok(json!({ "profile": profiles.create(&name)? }))
        }
        "profile.list" => Ok(json!({ "profiles": profiles.list()? })),
        "profile.show" => {
            let name = require(1, "name")?;
            profiles.show(&name)
        }
        "profile.delete" => {
            let name = require(1, "name")?;
            profiles.delete(&name, yes)
        }
        "session.create" => {
            let ephemeral = flag("ephemeral").is_some();
            let profile = flag("profile");
            let mode = flag("mode").unwrap_or("headless");
            let record = sessions.create_with_engine(profile, ephemeral, mode, None, flag("engine"))?;
            Ok(json!({ "session": record }))
        }
        "session.list" => {
            let mut client = ensure_daemon()?;
            client.request("session.list", json!({}))
        }
        "session.show" => {
            let id = require(1, "id")?;
            sessions.show(&id)
        }
        "session.start" => {
            let id = require(1, "id")?;
            let mut client = ensure_daemon()?;
            let mut params = json!({ "sessionId": id });
            if let Some(mode) = flag("mode") {
                params["mode"] = json!(mode);
            }
            client.request("session.start", params)
        }
        "session.stop" => {
            let id = require(1, "id")?;
            let mut client = ensure_daemon()?;
            client.request("session.stop", json!({ "sessionId": id }))
        }
        "session.delete" => {
            let id = require(1, "id")?;
            sessions.delete(&id, yes)
        }
        "engine.start" => {
            let mut client = ensure_daemon()?;
            client.request(
                "engine.start",
                json!({ "allowPrivateNetwork": flag("allow-private-network").is_some() }),
            )
        }
        "engine.stop" => {
            let mut client = ensure_daemon()?;
            client.request("engine.stop", json!({}))
        }
        "engine.list" => {
            let mut client = ensure_daemon()?;
            client.request("engine.list", json!({}))
        }
        "engine.install" | "engine.upgrade" => {
            let source = flag("source")
                .ok_or_else(|| LensError::usage("usage", format!("{command} requires --source <path>.")))?;
            let version = flag("version")
                .ok_or_else(|| LensError::usage("usage", format!("{command} requires --version <v>.")))?;
            let api_version: u32 = match flag("api-version") {
                Some(value) => value
                    .parse()
                    .map_err(|_| LensError::usage("usage", "--api-version must be a number."))?,
                None => 1,
            };
            let mut options = InstallOptions::new(flag("engine").unwrap_or("lite"), version, std::path::Path::new(source));
            options.expected_sha256 = flag("sha256");
            options.api_version = api_version;
            install_engine_version(options)
        }
        "doctor" => run_doctor(&profiles),
        "skills" => {
            let content = mcp::SKILL_MARKDOWN.to_string();
            if let Some(path) = flag("out") {
                if let Some(parent) = std::path::Path::new(path).parent() {
                    if !parent.as_os_str().is_empty() {
                        std::fs::create_dir_all(parent).map_err(|err| LensError::failure("skills_write_failed", err.to_string()))?;
                    }
                }
                std::fs::write(path, &content).map_err(|err| LensError::failure("skills_write_failed", err.to_string()))?;
                Ok(json!({ "name": mcp::SKILL_NAME, "version": env!("CARGO_PKG_VERSION"), "file": path, "installed": true }))
            } else {
                Ok(json!({ "name": mcp::SKILL_NAME, "version": env!("CARGO_PKG_VERSION"), "content": content }))
            }
        }
        "page.open" => {
            let url = require(1, "url")?;
            let mut params = base_target("page.open")?;
            params.insert("url".to_string(), json!(url));
            let mut client = ensure_daemon()?;
            client.request("page.open", serde_json::Value::Object(params))
        }
        "page.text" | "page.inspect" | "page.back" | "page.forward" | "page.reload" => {
            let params = base_target(command)?;
            let mut client = ensure_daemon()?;
            client.request(command, serde_json::Value::Object(params))
        }
        "page.click" => {
            let reference = require(1, "ref")?;
            let mut params = base_target("page.click")?;
            params.insert("ref".to_string(), json!(reference));
            let mut client = ensure_daemon()?;
            client.request("page.click", serde_json::Value::Object(params))
        }
        "page.dblclick" => {
            let reference = require(1, "ref")?;
            let mut params = base_target("page.dblclick")?;
            params.insert("ref".to_string(), json!(reference));
            let mut client = ensure_daemon()?;
            client.request("page.dblclick", serde_json::Value::Object(params))
        }
        "page.type" => {
            let reference = require(1, "ref")?;
            let text = positional.get(2).cloned().unwrap_or_default();
            let mut params = base_target("page.type")?;
            params.insert("ref".to_string(), json!(reference));
            params.insert("text".to_string(), json!(text));
            let mut client = ensure_daemon()?;
            client.request("page.type", serde_json::Value::Object(params))
        }
        "page.focus" => {
            let reference = require(1, "ref")?;
            let mut params = base_target("page.focus")?;
            params.insert("ref".to_string(), json!(reference));
            let mut client = ensure_daemon()?;
            client.request("page.focus", serde_json::Value::Object(params))
        }
        "page.keyboard" => {
            let combo = require(1, "combo")?;
            let mut params = base_target("page.keyboard")?;
            params.insert("combo".to_string(), json!(combo));
            let mut client = ensure_daemon()?;
            client.request("page.keyboard", serde_json::Value::Object(params))
        }
        "page.route" => {
            let pattern = require(1, "pattern")?;
            let action = require(2, "action")?;
            let mut params = base_target("page.route")?;
            params.insert("pattern".to_string(), json!(pattern));
            params.insert("action".to_string(), json!(action));
            if let Some(status) = positional.get(3).and_then(|value| value.parse::<u64>().ok()) {
                params.insert("status".to_string(), json!(status));
            }
            if let Some(body) = positional.get(4) {
                params.insert("body".to_string(), json!(body));
            }
            let mut client = ensure_daemon()?;
            client.request("page.route", serde_json::Value::Object(params))
        }
        "page.unroute" => {
            let mut params = base_target("page.unroute")?;
            if let Some(pattern) = positional.get(1) {
                params.insert("pattern".to_string(), json!(pattern));
            }
            let mut client = ensure_daemon()?;
            client.request("page.unroute", serde_json::Value::Object(params))
        }
        "page.routes" => {
            let params = base_target("page.routes")?;
            let mut client = ensure_daemon()?;
            client.request("page.routes", serde_json::Value::Object(params))
        }
        "page.dialog-policy" => {
            let action = require(1, "action")?;
            let mut params = base_target("page.dialog-policy")?;
            params.insert("action".to_string(), json!(action));
            if let Some(text) = positional.get(2) {
                params.insert("promptText".to_string(), json!(text));
            }
            let mut client = ensure_daemon()?;
            client.request("page.dialog-policy", serde_json::Value::Object(params))
        }
        "page.dialogs" => {
            let params = base_target("page.dialogs")?;
            let mut client = ensure_daemon()?;
            client.request("page.dialogs", serde_json::Value::Object(params))
        }
        "page.clipboard-write" => {
            let text = require(1, "text")?;
            let mut params = base_target("page.clipboard-write")?;
            params.insert("text".to_string(), json!(text));
            let mut client = ensure_daemon()?;
            client.request("page.clipboard.write", serde_json::Value::Object(params))
        }
        "page.clipboard-read" => {
            let params = base_target("page.clipboard-read")?;
            let mut client = ensure_daemon()?;
            client.request("page.clipboard.read", serde_json::Value::Object(params))
        }
        "page.pushstate" => {
            let url = require(1, "url")?;
            let mut params = base_target("page.pushstate")?;
            params.insert("url".to_string(), json!(url));
            let mut client = ensure_daemon()?;
            client.request("page.pushstate", serde_json::Value::Object(params))
        }
        "page.download" => {
            let reference = require(1, "ref")?;
            let dir = require(2, "dir")?;
            let mut params = base_target("page.download")?;
            params.insert("ref".to_string(), json!(reference));
            params.insert("dir".to_string(), json!(dir));
            if let Some(timeout) = flag("timeout").and_then(|value| value.parse::<u64>().ok()) {
                params.insert("timeoutMs".to_string(), json!(timeout));
            }
            let mut client = ensure_daemon()?;
            client.request("page.download", serde_json::Value::Object(params))
        }
        "page.frames" => {
            let params = base_target("page.frames")?;
            let mut client = ensure_daemon()?;
            client.request("page.frames", serde_json::Value::Object(params))
        }
        "page.frame-text" => {
            let frame = require(1, "frame")?;
            let mut params = base_target("page.frame-text")?;
            params.insert("frame".to_string(), json!(frame));
            let mut client = ensure_daemon()?;
            client.request("page.frame-text", serde_json::Value::Object(params))
        }
        "page.frame-eval" => {
            let frame = require(1, "frame")?;
            let expression = require(2, "expr")?;
            let mut params = base_target("page.frame-eval")?;
            params.insert("frame".to_string(), json!(frame));
            params.insert("expression".to_string(), json!(expression));
            let mut client = ensure_daemon()?;
            client.request("page.frame-eval", serde_json::Value::Object(params))
        }
        "page.wait-network" => {
            let pattern = require(1, "pattern")?;
            let timeout_ms: u64 = flag("timeout").and_then(|value| value.parse().ok()).unwrap_or(10_000);
            let mut params = base_target("page.wait-network")?;
            params.insert("pattern".to_string(), json!(pattern));
            params.insert("timeoutMs".to_string(), json!(timeout_ms));
            let mut client = ensure_daemon()?;
            client.request("page.wait-network", serde_json::Value::Object(params))
        }
        "page.trace" => {
            let path = require(1, "file")?;
            let mut params = base_target("page.trace")?;
            params.insert("path".to_string(), json!(path));
            let mut client = ensure_daemon()?;
            client.request("page.trace", serde_json::Value::Object(params))
        }
        "page.profiler" => {
            let path = require(1, "file")?;
            let mut params = base_target("page.profiler")?;
            params.insert("path".to_string(), json!(path));
            if let Some(duration) = positional.get(2).and_then(|value| value.parse::<u64>().ok()) {
                params.insert("durationMs".to_string(), json!(duration));
            }
            let mut client = ensure_daemon()?;
            client.request("page.profiler", serde_json::Value::Object(params))
        }
        "page.vitals" => {
            let params = base_target("page.vitals")?;
            let mut client = ensure_daemon()?;
            client.request("page.vitals", serde_json::Value::Object(params))
        }
        "page.a11y" => {
            let params = base_target("page.a11y")?;
            let mut client = ensure_daemon()?;
            client.request("page.a11y", serde_json::Value::Object(params))
        }
        "page.highlight" => {
            let reference = require(1, "ref")?;
            let mut params = base_target("page.highlight")?;
            params.insert("ref".to_string(), json!(reference));
            let mut client = ensure_daemon()?;
            client.request("page.highlight", serde_json::Value::Object(params))
        }
        "page.react" => {
            let params = base_target("page.react")?;
            let mut client = ensure_daemon()?;
            client.request("page.react", serde_json::Value::Object(params))
        }
        "page.errors" => {
            let params = base_target("page.errors")?;
            let mut client = ensure_daemon()?;
            client.request("page.errors", serde_json::Value::Object(params))
        }
        "flow.record" => {
            let name = require(1, "name")?;
            let mut params = base_target("flow.record")?;
            params.insert("name".to_string(), json!(name));
            let mut client = ensure_daemon()?;
            client.request("flow.record", serde_json::Value::Object(params))
        }
        "flow.stop" => {
            let params = base_target("flow.stop")?;
            let mut client = ensure_daemon()?;
            client.request("flow.stop", serde_json::Value::Object(params))
        }
        "flow.list" => {
            let mut client = ensure_daemon()?;
            client.request("flow.list", json!({}))
        }
        "flow.show" => {
            let name = require(1, "name")?;
            let mut client = ensure_daemon()?;
            client.request("flow.show", json!({ "name": name }))
        }
        "flow.delete" => {
            let name = require(1, "name")?;
            let mut client = ensure_daemon()?;
            client.request("flow.delete", json!({ "name": name }))
        }
        "flow.run" => {
            let name = require(1, "name")?;
            let mut params = serde_json::Map::new();
            params.insert("name".to_string(), json!(name));
            if let Some(profile) = flag("profile") {
                params.insert("profile".to_string(), json!(profile));
            }
            if let Some(session) = flag("session") {
                params.insert("sessionId".to_string(), json!(session));
            }
            params.insert("continue".to_string(), json!(flag("continue").is_some()));
            let mut client = ensure_daemon()?;
            client.request("flow.run", serde_json::Value::Object(params))
        }
        "batch.text" => {
            let urls: Vec<String> = positional.iter().skip(1).cloned().collect();
            if urls.is_empty() {
                return Err(LensError::usage("usage", "batch.text requires at least one URL."));
            }
            let mut client = ensure_daemon()?;
            client.request(
                "batch.text",
                json!({ "urls": urls, "failFast": flag("fail-fast").is_some() }),
            )
        }
        "webmcp.tools" => {
            let params = base_target("webmcp.tools")?;
            let mut client = ensure_daemon()?;
            client.request("webmcp.tools", serde_json::Value::Object(params))
        }
        "webmcp.call" => {
            let tool = require(1, "tool")?;
            let mut params = base_target("webmcp.call")?;
            params.insert("tool".to_string(), json!(tool));
            if let Some(raw) = positional.get(2) {
                let parsed: serde_json::Value = serde_json::from_str(raw)
                    .map_err(|_| LensError::usage("usage", "webmcp.call arguments must be valid JSON."))?;
                params.insert("arguments".to_string(), parsed);
            }
            let mut client = ensure_daemon()?;
            client.request("webmcp.call", serde_json::Value::Object(params))
        }
        "adapter.load" => {
            let path = require(1, "config")?;
            let mut client = ensure_daemon()?;
            client.request("adapter.load", json!({ "path": path }))
        }
        "adapter.list" => {
            let mut client = ensure_daemon()?;
            client.request("adapter.list", json!({}))
        }
        "adapter.remove" => {
            let name = require(1, "name")?;
            let mut client = ensure_daemon()?;
            client.request("adapter.remove", json!({ "name": name }))
        }
        "adapter.smoke" => {
            let name = require(1, "name")?;
            let mut client = ensure_daemon()?;
            client.request("adapter.smoke", json!({ "name": name }))
        }
        "adapter.call" => {
            let name = require(1, "name")?;
            let command = require(2, "method")?;
            let params_value = positional
                .get(3)
                .map(|raw| serde_json::from_str(raw).unwrap_or_else(|_| json!(raw)))
                .unwrap_or_else(|| json!({}));
            let mut client = ensure_daemon()?;
            client.request(
                "adapter.call",
                json!({
                    "name": name,
                    "command": command,
                    "params": params_value,
                    "sessionId": flag("session"),
                }),
            )
        }
        "plugin.load" => {
            let path = require(1, "manifest")?;
            let mut client = ensure_daemon()?;
            client.request("plugin.load", json!({ "path": path }))
        }
        "plugin.list" => {
            let mut client = ensure_daemon()?;
            client.request("plugin.list", json!({}))
        }
        "plugin.run" => {
            let plugin = require(1, "plugin")?;
            let command = require(2, "command")?;
            let timeout_ms: u64 = flag("timeout").and_then(|value| value.parse().ok()).unwrap_or(5000);
            let input = positional
                .get(3)
                .map(|raw| serde_json::from_str(raw).unwrap_or_else(|_| json!(raw)))
                .unwrap_or(serde_json::Value::Null);
            let mut client = ensure_daemon()?;
            client.request(
                "plugin.run",
                json!({ "plugin": plugin, "command": command, "input": input, "timeoutMs": timeout_ms }),
            )
        }
        "page.locate" => {
            let kind = require(1, "kind")?;
            let value = require(2, "value")?;
            let mut params = base_target("page.locate")?;
            params.insert("kind".to_string(), json!(kind));
            params.insert("value".to_string(), json!(value));
            let mut client = ensure_daemon()?;
            client.request("page.locate", serde_json::Value::Object(params))
        }
        "page.is" => {
            let reference = require(1, "ref")?;
            let state_name = require(2, "state")?;
            let mut params = base_target("page.is")?;
            params.insert("ref".to_string(), json!(reference));
            params.insert("state".to_string(), json!(state_name));
            let mut client = ensure_daemon()?;
            client.request("page.is", serde_json::Value::Object(params))
        }
        "page.record" => {
            let path = require(1, "file")?;
            let mut params = base_target("page.record")?;
            params.insert("path".to_string(), json!(path));
            if let Some(duration) = positional.get(2).and_then(|value| value.parse::<u64>().ok()) {
                params.insert("durationMs".to_string(), json!(duration));
            }
            let mut client = ensure_daemon()?;
            client.request("page.record", serde_json::Value::Object(params))
        }
        "page.challenge" => {
            let params = base_target("page.challenge")?;
            let mut client = ensure_daemon()?;
            client.request("page.challenge", serde_json::Value::Object(params))
        }
        "challenge.events" => {
            let profile = flag("profile")
                .ok_or_else(|| LensError::usage("usage", "challenge.events requires --profile <name>."))?;
            let mut client = ensure_daemon()?;
            client.request("challenge.events", json!({ "profile": profile }))
        }
        "challenge.handle" => {
            let profile = flag("profile")
                .ok_or_else(|| LensError::usage("usage", "challenge.handle requires --profile <name>."))?;
            let mode = flag("mode").unwrap_or("headed");
            let timeout_ms: u64 = flag("timeout").and_then(|value| value.parse().ok()).unwrap_or(600_000);
            let max_attempts: u64 = flag("max-attempts").and_then(|value| value.parse().ok()).unwrap_or(2);
            let auto_pass_ms: u64 = flag("auto-pass-ms").and_then(|value| value.parse().ok()).unwrap_or(800);
            let mut request = json!({
                "profile": profile,
                "mode": mode,
                "timeoutMs": timeout_ms,
                "maxAttempts": max_attempts,
                "autoPassMs": auto_pass_ms,
            });
            if let Some(expression) = flag("agent-eval") {
                request["agentEval"] = json!(expression);
            }
            let mut client = ensure_daemon()?;
            client.request("challenge.handle", request)
        }
        "page.fill" => {
            let reference = require(1, "ref")?;
            let value = positional.get(2).cloned().unwrap_or_default();
            let mut params = base_target("page.fill")?;
            params.insert("ref".to_string(), json!(reference));
            params.insert("value".to_string(), json!(value));
            let mut client = ensure_daemon()?;
            client.request("page.fill", serde_json::Value::Object(params))
        }
        "page.press" => {
            let key = require(1, "key")?;
            let mut params = base_target("page.press")?;
            params.insert("key".to_string(), json!(key));
            let mut client = ensure_daemon()?;
            client.request("page.press", serde_json::Value::Object(params))
        }
        "page.scroll" => {
            let direction = require(1, "direction")?;
            let amount: Option<f64> = positional.get(2).and_then(|value| value.parse().ok());
            let mut params = base_target("page.scroll")?;
            params.insert("direction".to_string(), json!(direction));
            if let Some(amount) = amount {
                params.insert("amount".to_string(), json!(amount));
            }
            let mut client = ensure_daemon()?;
            client.request("page.scroll", serde_json::Value::Object(params))
        }
        "page.hover" => {
            let reference = require(1, "ref")?;
            let mut params = base_target("page.hover")?;
            params.insert("ref".to_string(), json!(reference));
            let mut client = ensure_daemon()?;
            client.request("page.hover", serde_json::Value::Object(params))
        }
        "page.select" => {
            let reference = require(1, "ref")?;
            let value = require(2, "value")?;
            let mut params = base_target("page.select")?;
            params.insert("ref".to_string(), json!(reference));
            params.insert("value".to_string(), json!(value));
            let mut client = ensure_daemon()?;
            client.request("page.select", serde_json::Value::Object(params))
        }
        "page.check" | "page.uncheck" => {
            let reference = require(1, "ref")?;
            let mut params = base_target(command)?;
            params.insert("ref".to_string(), json!(reference));
            let mut client = ensure_daemon()?;
            client.request(command, serde_json::Value::Object(params))
        }
        "page.drag" => {
            let from = require(1, "from-ref")?;
            let to = require(2, "to-ref")?;
            let mut params = base_target("page.drag")?;
            params.insert("from".to_string(), json!(from));
            params.insert("to".to_string(), json!(to));
            let mut client = ensure_daemon()?;
            client.request("page.drag", serde_json::Value::Object(params))
        }
        "page.mouse" => {
            let x: f64 = require(1, "x")?.parse().map_err(|_| LensError::usage("usage", "x must be a number."))?;
            let y: f64 = require(2, "y")?.parse().map_err(|_| LensError::usage("usage", "y must be a number."))?;
            let mut params = base_target("page.mouse")?;
            params.insert("x".to_string(), json!(x));
            params.insert("y".to_string(), json!(y));
            let mut client = ensure_daemon()?;
            client.request("page.mouse", serde_json::Value::Object(params))
        }
        "page.upload" => {
            let reference = require(1, "ref")?;
            let path = require(2, "file")?;
            let mut params = base_target("page.upload")?;
            params.insert("ref".to_string(), json!(reference));
            params.insert("path".to_string(), json!(path));
            let mut client = ensure_daemon()?;
            client.request("page.upload", serde_json::Value::Object(params))
        }
        "page.screenshot" | "page.pdf" => {
            let path = require(1, "file")?;
            let mut params = base_target(command)?;
            params.insert("path".to_string(), json!(path));
            let mut client = ensure_daemon()?;
            client.request(command, serde_json::Value::Object(params))
        }
        "page.eval" => {
            let expression = require(1, "expr")?;
            let mut params = base_target("page.eval")?;
            params.insert("expression".to_string(), json!(expression));
            let mut client = ensure_daemon()?;
            client.request("page.eval", serde_json::Value::Object(params))
        }
        "page.storage.get" => {
            let key = require(1, "key")?;
            let mut params = base_target("page.storage.get")?;
            params.insert("key".to_string(), json!(key));
            let mut client = ensure_daemon()?;
            client.request("page.storage.get", serde_json::Value::Object(params))
        }
        "page.storage.set" => {
            let key = require(1, "key")?;
            let value = require(2, "value")?;
            let mut params = base_target("page.storage.set")?;
            params.insert("key".to_string(), json!(key));
            params.insert("value".to_string(), json!(value));
            let mut client = ensure_daemon()?;
            client.request("page.storage.set", serde_json::Value::Object(params))
        }
        "page.cookies.get" => {
            let params = base_target("page.cookies.get")?;
            let mut client = ensure_daemon()?;
            client.request("page.cookies.get", serde_json::Value::Object(params))
        }
        "page.cookies.set" => {
            let cookie = require(1, "cookie")?;
            let mut params = base_target("page.cookies.set")?;
            params.insert("cookie".to_string(), json!(cookie));
            let mut client = ensure_daemon()?;
            client.request("page.cookies.set", serde_json::Value::Object(params))
        }
        "page.wait" | "page.wait-text" => {
            let target = require(1, if command == "page.wait" { "selector" } else { "text" })?;
            let mut params = base_target(command)?;
            let timeout_ms: u64 = flag("timeout").and_then(|value| value.parse().ok()).unwrap_or(5000);
            let key = if command == "page.wait" { "selector" } else { "text" };
            params.insert(key.to_string(), json!(target));
            params.insert("timeoutMs".to_string(), json!(timeout_ms));
            let mut client = ensure_daemon()?;
            client.request(command, serde_json::Value::Object(params))
        }
        "page.network" => {
            let params = base_target("page.network")?;
            let mut client = ensure_daemon()?;
            client.request("page.network", serde_json::Value::Object(params))
        }
        "page.diff" => {
            let a = require(1, "file-a")?;
            let b = require(2, "file-b")?;
            let mut client = ensure_daemon()?;
            client.request("page.diff", json!({ "a": a, "b": b }))
        }
        "page.console" => {
            let params = base_target("page.console")?;
            let mut client = ensure_daemon()?;
            client.request("page.console", serde_json::Value::Object(params))
        }
        "tab.list" => {
            let params = base_target("tab.list")?;
            let mut client = ensure_daemon()?;
            client.request("tab.list", serde_json::Value::Object(params))
        }
        "tab.new" => {
            let url = positional.get(1).cloned().unwrap_or_else(|| "about:blank".to_string());
            let mut params = base_target("tab.new")?;
            params.insert("url".to_string(), json!(url));
            let mut client = ensure_daemon()?;
            client.request("tab.new", serde_json::Value::Object(params))
        }
        "tab.switch" => {
            let target_id = require(1, "targetId")?;
            let mut params = base_target("tab.switch")?;
            params.insert("targetId".to_string(), json!(target_id));
            let mut client = ensure_daemon()?;
            client.request("tab.switch", serde_json::Value::Object(params))
        }
        "tab.close" => {
            let target_id = positional.get(1).cloned();
            let mut params = base_target("tab.close")?;
            if let Some(target_id) = target_id {
                params.insert("targetId".to_string(), json!(target_id));
            }
            let mut client = ensure_daemon()?;
            client.request("tab.close", serde_json::Value::Object(params))
        }
        "page.get" => {
            let what = require(1, "what")?;
            let mut params = base_target("page.get")?;
            params.insert("what".to_string(), json!(what));
            let mut client = ensure_daemon()?;
            client.request("page.get", serde_json::Value::Object(params))
        }
        "page.find" => {
            let query = require(1, "query")?;
            let mut params = base_target("page.find")?;
            params.insert("query".to_string(), json!(query));
            let mut client = ensure_daemon()?;
            client.request("page.find", serde_json::Value::Object(params))
        }
        "browser.start" => {
            let profile = flag("profile")
                .ok_or_else(|| LensError::usage("usage", "browser.start requires --profile <name>."))?;
            let mode = flag("mode").unwrap_or("headless");
            let mut client = ensure_daemon()?;
            client.request("browser.start", json!({ "profile": profile, "mode": mode }))
        }
        "browser.handoff" => {
            let profile = flag("profile")
                .ok_or_else(|| LensError::usage("usage", "browser.handoff requires --profile <name>."))?;
            let mode = flag("mode").unwrap_or("headed");
            let timeout_ms: u64 = flag("timeout").and_then(|value| value.parse().ok()).unwrap_or(600_000);
            let detached = flag("detach").is_some();
            let mut client = ensure_daemon()?;
            let started = client.request(
                "browser.handoff",
                json!({ "profile": profile, "mode": mode, "timeoutMs": timeout_ms, "detach": detached }),
            )?;
            if detached {
                return Ok(started);
            }
            let handoff_id = started["handoffId"].as_str().unwrap_or("").to_string();
            eprintln!("handoff {handoff_id}: {}", started["state"].as_str().unwrap_or("starting_headed"));
            let mut last_state = String::new();
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms + 10_000);
            loop {
                if std::time::Instant::now() >= deadline {
                    return Err(LensError::new(
                        "handoff_timeout",
                        "Timed out waiting for human handoff completion.",
                        EXIT_TIMEOUT,
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(150));
                let status = client.request("handoff.status", json!({ "profile": profile }))?;
                let state_name = status["state"]["state"].as_str().unwrap_or("").to_string();
                if !state_name.is_empty() && state_name != last_state {
                    eprintln!("handoff {handoff_id}: {state_name}");
                    last_state = state_name.clone();
                }
                match state_name.as_str() {
                    "completed" => {
                        return Ok(json!({
                            "profile": profile,
                            "handoff": true,
                            "handoffId": handoff_id,
                            "resumed": true,
                            "state": "completed",
                            "mode": "headless",
                            "cdpEndpoint": status["state"]["cdpEndpoint"],
                        }));
                    }
                    "handoff_timeout" => {
                        return Err(LensError::new(
                            "handoff_timeout",
                            "Human handoff timed out; the headed window was closed and the profile is stopped and recoverable from the journal.",
                            EXIT_TIMEOUT,
                        ));
                    }
                    "handoff_cancelled" => {
                        return Err(LensError::new(
                            "handoff_cancelled",
                            "Human handoff was cancelled; the headed window was closed and the profile is stopped and recoverable from the journal.",
                            EXIT_FAILURE,
                        ));
                    }
                    "handoff_failed" => {
                        return Err(LensError::failure(
                            "handoff_failed",
                            status["state"]["error"].as_str().unwrap_or("Handoff failed."),
                        ));
                    }
                    _ => {}
                }
            }
        }
        "handoff.complete" => {
            let profile = flag("profile")
                .ok_or_else(|| LensError::usage("usage", "handoff.complete requires --profile <name>."))?;
            let mut client = ensure_daemon()?;
            client.request("handoff.complete", json!({ "profile": profile }))
        }
        "handoff.status" => {
            let profile = flag("profile")
                .ok_or_else(|| LensError::usage("usage", "handoff.status requires --profile <name>."))?;
            let mut client = ensure_daemon()?;
            client.request("handoff.status", json!({ "profile": profile }))
        }
        "handoff.cancel" => {
            let profile = flag("profile")
                .ok_or_else(|| LensError::usage("usage", "handoff.cancel requires --profile <name>."))?;
            let mut client = ensure_daemon()?;
            client.request("handoff.cancel", json!({ "profile": profile }))
        }
        "browser.stop" => {
            let profile = flag("profile")
                .ok_or_else(|| LensError::usage("usage", "browser.stop requires --profile <name>."))?;
            let mut client = connect_daemon(1000)?;
            client.request("browser.stop", json!({ "profile": profile }))
        }
        "daemon.connect" => {
            let mut client = ensure_daemon()?;
            let info = client.request("status", json!({}))?;
            Ok(json!({ "connected": true, "daemon": info }))
        }
        "daemon.close" => {
            let mut client = connect_daemon(1000)?;
            client.request("shutdown", json!({}))
        }
        other => Err(LensError::usage(
            "unknown_command",
            format!("Unknown command: {other}"),
        )),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("__daemon") {
        return match run_daemon() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("{}", err.message);
                ExitCode::from(err.exit_code.clamp(1, 255) as u8)
            }
        };
    }
    if args.first().map(String::as_str) == Some("__supervisor") {
        return ExitCode::from(run_supervisor().clamp(0, 255) as u8);
    }
    if matches!(args.first().map(String::as_str), Some("dashboard") | Some("mcp.http") | Some("mcp"))
        && args.iter().skip(1).any(|arg| arg == "--help" || arg == "-h")
    {
        println!("{}", usage());
        return ExitCode::SUCCESS;
    }
    if args.first().map(String::as_str) == Some("dashboard") {
        return match dashboard::run(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                println!(
                    "{}",
                    json!({
                        "ok": false,
                        "error": {
                            "code": err.code,
                            "message": err.message,
                            "exitCode": err.exit_code,
                            "details": err.details,
                        }
                    })
                );
                eprintln!("{}", err.message);
                ExitCode::from(err.exit_code.clamp(1, 255) as u8)
            }
        };
    }
    if args.first().map(String::as_str) == Some("mcp.http") {
        return match mcp::run_http(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                println!(
                    "{}",
                    json!({
                        "ok": false,
                        "error": {
                            "code": err.code,
                            "message": err.message,
                            "exitCode": err.exit_code,
                            "details": err.details,
                        }
                    })
                );
                eprintln!("{}", err.message);
                ExitCode::from(err.exit_code.clamp(1, 255) as u8)
            }
        };
    }
    if args.first().map(String::as_str) == Some("mcp") {
        return match mcp::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("{}", err.message);
                ExitCode::from(err.exit_code.clamp(1, 255) as u8)
            }
        };
    }
    if args.first().map(String::as_str) == Some("__hold") {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    }
    if args.len() == 1 && (args[0] == "--version" || args[0] == "-V") {
        println!("{}", json!({ "ok": true, "name": "chromatin", "version": env!("CARGO_PKG_VERSION") }));
        return ExitCode::SUCCESS;
    }
    match run(&args) {
        Ok(value) => {
            if let Some(help) = value.get("help").and_then(|item| item.as_str()) {
                println!("{help}");
            } else {
                let output = match value {
                    serde_json::Value::Object(map) => {
                        let mut object = serde_json::Map::new();
                        object.insert("ok".to_string(), serde_json::Value::Bool(true));
                        for (key, item) in map {
                            object.insert(key, item);
                        }
                        serde_json::Value::Object(object)
                    }
                    other => json!({ "ok": true, "data": other }),
                };
                println!("{}", serde_json::to_string(&output).unwrap_or_default());
            }
            ExitCode::from(EXIT_OK as u8)
        }
        Err(err) => {
            let code = if err.exit_code == 0 { 1 } else { err.exit_code };
            println!(
                "{}",
                serde_json::to_string(&json!({
                    "ok": false,
                    "error": {
                        "code": err.code,
                        "message": err.message,
                        "details": err.details,
                    }
                }))
                .unwrap_or_default()
            );
            ExitCode::from(code as u8)
        }
    }
}

#[allow(dead_code)]
const _USAGE_EXIT: i32 = EXIT_USAGE;

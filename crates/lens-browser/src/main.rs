use std::env;
use std::process::ExitCode;

use lens_core::setup::{install_engine_version, run_doctor, InstallOptions};
use lens_core::{LensError, ProfileStore, SessionStore, EXIT_OK, EXIT_USAGE};
use serde_json::json;

fn usage() -> &'static str {
    "lens-browser — agent-first browser runtime\n\nUsage: lens-browser <command> [args] [flags]\n\nProfile commands:\n  profile.create <name>\n  profile.list\n  profile.show <name>\n  profile.delete <name> --yes\n\nSession commands:\n  session.create --profile <name> [--mode headless|headed]\n  session.create --ephemeral [--mode headless|headed]\n  session.list\n  session.show <id>\n  session.delete <id> --yes\n\nSetup commands:\n  engine.install --source <path> --version <v> [--engine lite] [--sha256 <hex>] [--api-version 1]\n  engine.upgrade --source <path> --version <v> [--engine lite] [--sha256 <hex>] [--api-version 1]\n  doctor\n\nGlobal flags:\n  --json    Machine-readable JSON on stdout\n  --yes     Confirm destructive operations\n  --help    Show this help"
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
            "--profile" | "--mode" | "--source" | "--version" | "--sha256" | "--api-version" | "--engine" => {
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
    let profiles = ProfileStore::new();
    let sessions = SessionStore::with_store(lens_core::paths::sessions_root(), profiles.clone());
    match command.as_str() {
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
            let record = sessions.create_with_owner(profile, ephemeral, mode, None)?;
            Ok(json!({ "session": record }))
        }
        "session.list" => Ok(json!({ "sessions": sessions.list()? })),
        "session.show" => {
            let id = require(1, "id")?;
            sessions.show(&id)
        }
        "session.delete" => {
            let id = require(1, "id")?;
            sessions.delete(&id, yes)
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
        other => Err(LensError::usage(
            "unknown_command",
            format!("Unknown command: {other}"),
        )),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(value) => {
            if let Some(help) = value.get("help").and_then(|item| item.as_str()) {
                println!("{help}");
            } else {
                println!(
                    "{}",
                    serde_json::to_string(&json!({ "ok": true, "data": value })).unwrap_or_default()
                );
            }
            ExitCode::from(EXIT_OK as u8)
        }
        Err(err) => {
            let code = if err.exit_code == 0 { 1 } else { err.exit_code };
            println!(
                "{}",
                serde_json::to_string(&json!({
                    "ok": false,
                    "error": { "code": err.code, "message": err.message }
                }))
                .unwrap_or_default()
            );
            ExitCode::from(code as u8)
        }
    }
}

#[allow(dead_code)]
const _USAGE_EXIT: i32 = EXIT_USAGE;

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use chromatin_core::daemon::wait_for_daemon;
use chromatin_core::setup::find_chromium_binary;
use serde_json::Value;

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
fn challenge_detection_events_auto_pass_bounded_attempts_and_handoff() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("challenge");
    unsafe {
        std::env::set_var("CHROMATIN_HOME", &root);
    }
    let mut daemon: Child = Command::new(exe())
        .arg("__daemon")
        .env("CHROMATIN_HOME", &root)
        .env("CHROMATIN_IDLE_TIMEOUT_MS", "60000")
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
                let body = String::from_utf8_lossy(&buffer[..read]).to_string();
                let path = body.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("/");
                let html = match path.split('?').next().unwrap_or("/") {
                    "/turnstile" => "<!doctype html><html><head><title>Challenge</title></head><body><div class=\"cf-turnstile\"></div></body></html>",
                    "/recaptcha" => "<!doctype html><html><head><title>Challenge</title></head><body><div class=\"g-recaptcha\"></div></body></html>",
                    "/hcaptcha" => "<!doctype html><html><head><title>Challenge</title></head><body><div class=\"h-captcha\"></div></body></html>",
                    "/arkose" => "<!doctype html><html><head><title>Challenge</title></head><body><div id=\"FunCaptcha\"></div></body></html>",
                    "/cf" => "<!doctype html><html><head><title>Just a moment...</title></head><body><div class=\"cf-challenge\">Checking your browser before accessing</div></body></html>",
                    "/generic" => "<!doctype html><html><head><title>Verify</title></head><body><p>Verify you are human to continue</p></body></html>",
                    "/autopass" => "<!doctype html><html><head><title>AutoPass</title></head><body><div class=\"cf-turnstile\"></div><script>setTimeout(() => document.querySelector('.cf-turnstile').remove(), 250);</script></body></html>",
                    "/agentresolve" => "<!doctype html><html><head><title>Agent</title></head><body><div id=\"cap\" class=\"g-recaptcha\"></div></body></html>",
                    _ => "<!doctype html><html><head><title>Clean</title></head><body><p>Nothing here</p></body></html>",
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                    html.len(),
                    html
                );
                let _ = stream.write_all(response.as_bytes());
            });
        }
    });
    let base = format!("http://127.0.0.1:{port}");
    let cases = [
        ("turnstile", "turnstile"),
        ("recaptcha", "recaptcha"),
        ("hcaptcha", "hcaptcha"),
        ("arkose", "arkose"),
        ("cf", "cloudflare_interstitial"),
        ("generic", "generic_human"),
    ];
    for (route, expected_type) in cases {
        let url = format!("{base}/{route}?token=SECRET_CHALLENGE_QUERY&session=SECRET_SESSION");
        assert_eq!(run_cli(&root, &["page.open", &url, "--profile", "work", "--json"]).0, 0, "open {route}");
        let (code, detected) = run_cli(&root, &["page.challenge", "--profile", "work", "--json"]);
        assert_eq!(code, 0, "challenge failed on {route}: {detected}");
        assert_eq!(detected["challenge"]["detected"], true, "{route}: {detected}");
        assert_eq!(detected["challenge"]["type"], expected_type, "{route}: {detected}");
        assert_eq!(detected["challenge"]["origin"], base, "{route}: origin must be normalized: {detected}");
        assert!(!detected.to_string().contains("SECRET_CHALLENGE_QUERY"), "challenge leaked query: {detected}");
        assert!(!detected.to_string().contains("SECRET_SESSION"), "challenge leaked query: {detected}");
    }
    let (code, events) = run_cli(&root, &["challenge.events", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "{events}");
    let log = events["events"].as_array().unwrap();
    for (_, expected_type) in cases {
        let event = log
            .iter()
            .find(|event| event["type"] == expected_type)
            .unwrap_or_else(|| panic!("missing challenge event {expected_type} in {events}"));
        assert_eq!(event["origin"], base, "{event}");
        assert_eq!(event["strategy"], "detect");
        assert_eq!(event["outcome"], "detected");
        assert!(event.get("url").is_none(), "event must not include full URL: {event}");
    }
    let events_text = events.to_string();
    assert!(!events_text.contains("SECRET_CHALLENGE_QUERY") && !events_text.contains("SECRET_SESSION"));
    assert!(!events_text.contains("cookie"), "events must not contain cookies: {events}");

    // Clean page.
    assert_eq!(run_cli(&root, &["page.open", &format!("{base}/clean"), "--profile", "work", "--json"]).0, 0);
    let (_, clean) = run_cli(&root, &["page.challenge", "--profile", "work", "--json"]);
    assert_eq!(clean["challenge"]["detected"], false, "{clean}");
    let (_, clean_handle) = run_cli(&root, &["challenge.handle", "--profile", "work", "--max-attempts", "2", "--mode", "headless", "--auto-pass-ms", "100", "--json"]);
    assert_eq!(clean_handle["outcome"], "no_challenge", "{clean_handle}");

    // Auto-passing challenge proceeds without handoff.
    assert_eq!(run_cli(&root, &["page.open", &format!("{base}/autopass"), "--profile", "work", "--json"]).0, 0);
    let (code, auto) = run_cli(&root, &["challenge.handle", "--profile", "work", "--max-attempts", "2", "--auto-pass-ms", "1500", "--mode", "headless", "--json"]);
    assert_eq!(code, 0, "challenge.handle auto-pass failed: {auto}");
    assert_eq!(auto["outcome"], "auto_passed", "{auto}");
    assert_eq!(auto["strategy"], "real_browser_auto_pass", "{auto}");
    assert_eq!(auto["attempts"], 0, "{auto}");
    let profile_dir = root.join("profiles/work");
    assert!(!profile_dir.join("handoff.json").exists(), "auto-passed challenge should not start handoff");

    // Bounded agent attempt resolves the challenge without handoff.
    assert_eq!(run_cli(&root, &["page.open", &format!("{base}/agentresolve"), "--profile", "work", "--json"]).0, 0);
    let (code, agent) = run_cli(
        &root,
        &[
            "challenge.handle",
            "--profile",
            "work",
            "--max-attempts",
            "2",
            "--auto-pass-ms",
            "50",
            "--mode",
            "headless",
            "--agent-eval",
            "document.getElementById('cap').remove()",
            "--json",
        ],
    );
    assert_eq!(code, 0, "challenge.handle agent failed: {agent}");
    assert_eq!(agent["outcome"], "agent_resolved", "{agent}");
    assert_eq!(agent["strategy"], "bounded_agent_attempt", "{agent}");
    assert_eq!(agent["attempts"], 1, "{agent}");

    // Stuck challenge: bounded attempts then human handoff, never exceeds cap.
    assert_eq!(run_cli(&root, &["page.open", &format!("{base}/recaptcha?token=SECRET_CHALLENGE_QUERY"), "--profile", "work", "--json"]).0, 0);
    let (code, stuck) = run_cli(&root, &["challenge.handle", "--profile", "work", "--max-attempts", "2", "--auto-pass-ms", "100", "--mode", "headless", "--timeout", "8000", "--json"]);
    assert_eq!(code, 0, "challenge.handle stuck failed: {stuck}");
    assert_eq!(stuck["outcome"], "handoff_started", "{stuck}");
    assert_eq!(stuck["strategy"], "human_handoff", "{stuck}");
    assert_eq!(stuck["attempts"], 2, "{stuck}");
    assert_eq!(stuck["maxAttempts"], 2, "{stuck}");
    assert!(stuck["handoffId"].as_str().unwrap().starts_with("h_"), "{stuck}");
    assert_eq!(stuck["handoff"]["state"], "running_headed", "{stuck}");
    assert!(profile_dir.join("handoff.json").exists(), "handoff journal missing");
    let events_text = run_cli(&root, &["challenge.events", "--profile", "work", "--json"]).1.to_string();
    assert!(events_text.contains("handoff_started"), "{events_text}");
    assert!(!events_text.contains("SECRET_CHALLENGE_QUERY"), "challenge log leaked query token: {events_text}");

    let (code, completed) = run_cli(&root, &["handoff.complete", "--profile", "work", "--json"]);
    assert_eq!(code, 0, "handoff.complete after challenge failed: {completed}");
    assert_eq!(completed["resumed"], true, "{completed}");

    let _ = run_cli(&root, &["browser.stop", "--profile", "work", "--json"]);
    let _ = run_cli(&root, &["daemon.close", "--json"]);
    thread::sleep(Duration::from_millis(100));
    let _ = daemon.kill();
    let _ = daemon.wait();
    let _ = fs::remove_dir_all(&root);
}

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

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

fn create_page(cdp: &mut CdpClient, url: &str) -> (String, String) {
    let target_id = cdp
        .send("Target.createTarget", json!({ "url": url }), None)
        .unwrap()["targetId"]
        .as_str()
        .unwrap()
        .to_string();
    let session = cdp
        .send("Target.attachToTarget", json!({ "targetId": target_id, "flatten": true }), None)
        .unwrap()["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    cdp.send("Page.enable", json!({}), Some(&session)).unwrap();
    (target_id, session)
}

fn serve_html(handler: impl Fn(&str) -> Option<(String, Duration)> + Send + Sync + 'static) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 4096];
            let read = stream.read(&mut buffer).unwrap_or(0);
            let raw = String::from_utf8_lossy(&buffer[..read]).to_string();
            let path = raw.split_whitespace().nth(1).unwrap_or("/").to_string();
            match handler(&path) {
                Some((body, delay)) => {
                    thread::sleep(delay);
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes());
                }
                None => {
                    let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
            }
        }
    });
    port
}

#[test]
fn worker_crash_is_contained_and_sibling_page_keeps_working() {
    let port = serve_html(|path| {
        let token = if path.contains("one") { "PAGE_ONE" } else { "PAGE_TWO" };
        Some((format!("<html><head><title>{token}</title></head><body><p>{token}</p></body></html>"), Duration::ZERO))
    });
    let (mut child, endpoint) = start_server(&["--max-workers", "2"]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (target_one, session_one) = create_page(&mut cdp, "about:blank");
    let (_target_two, session_two) = create_page(&mut cdp, "about:blank");
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/one") }), Some(&session_one)).unwrap();
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/two") }), Some(&session_two)).unwrap();
    let targets = cdp.send("Target.getTargets", json!({}), None).unwrap();
    let target_one_pid = targets["targetInfos"]
        .as_array()
        .unwrap()
        .iter()
        .find(|info| info["targetId"] == target_one)
        .and_then(|info| info["workerPid"].as_u64())
        .unwrap();
    #[cfg(unix)]
    {
        let _ = Command::new("kill").args(["-9", &target_one_pid.to_string()]).status();
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill").args(["/F", "/PID", &target_one_pid.to_string()]).status();
    }
    thread::sleep(Duration::from_millis(150));
    let crashed = cdp.send("LP.getText", json!({}), Some(&session_one)).unwrap_err();
    assert!(
        crashed.message.contains("worker_crashed") || crashed.message.contains("resource_limit_exceeded"),
        "unexpected error: {}",
        crashed.message
    );
    let sibling = cdp.send("LP.getText", json!({}), Some(&session_two)).unwrap();
    assert!(sibling["text"].as_str().unwrap().contains("PAGE_TWO"));
    let targets = cdp.send("Target.getTargets", json!({}), None).unwrap();
    let info = targets["targetInfos"]
        .as_array()
        .unwrap()
        .iter()
        .find(|info| info["targetId"] == target_one)
        .unwrap();
    assert_eq!(info["workerAlive"], false);
    assert!(info["workerError"].as_str().unwrap().len() > 0);
    let _ = cdp.send("Browser.close", json!({}), None);
    assert!(child.wait().unwrap().success());
}

#[test]
fn worker_timeout_kills_only_the_hung_page_worker() {
    let port = serve_html(|path| {
        if path.contains("slow") {
            Some(("<html><head><title>Slow</title></head><body><p>SLOW_PAGE</p></body></html>".to_string(), Duration::from_secs(2)))
        } else {
            Some(("<html><head><title>Fast</title></head><body><p>FAST_PAGE</p></body></html>".to_string(), Duration::ZERO))
        }
    });
    let (mut child, endpoint) = start_server(&["--max-workers", "2", "--worker-time-ms", "250"]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (_target_slow, session_slow) = create_page(&mut cdp, "about:blank");
    let (_target_fast, session_fast) = create_page(&mut cdp, "about:blank");
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/fast") }), Some(&session_fast)).unwrap();
    let err = cdp
        .send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/slow") }), Some(&session_slow))
        .unwrap_err();
    assert!(err.message.contains("timeout"), "unexpected error: {}", err.message);
    let fast = cdp.send("LP.getText", json!({}), Some(&session_fast)).unwrap();
    assert!(fast["text"].as_str().unwrap().contains("FAST_PAGE"));
    let slow_again = cdp.send("LP.getText", json!({}), Some(&session_slow)).unwrap_err();
    assert!(slow_again.message.contains("timeout"));
    let _ = cdp.send("Browser.close", json!({}), None);
    assert!(child.wait().unwrap().success());
}

#[test]
fn admission_limit_rejects_overload_and_frees_capacity() {
    let (mut child, endpoint) = start_server(&["--max-workers", "2"]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (first, _) = create_page(&mut cdp, "about:blank");
    let (_, _) = create_page(&mut cdp, "about:blank");
    let err = cdp
        .send("Target.createTarget", json!({ "url": "about:blank", "timeoutMs": 100 }), None)
        .unwrap_err();
    assert!(err.message.contains("overloaded"), "unexpected error: {}", err.message);
    let closed = cdp.send("Target.closeTarget", json!({ "targetId": first }), None).unwrap();
    assert_eq!(closed["success"], true);
    cdp.send("Target.createTarget", json!({ "url": "about:blank", "timeoutMs": 100 }), None).unwrap();
    let _ = cdp.send("Browser.close", json!({}), None);
    assert!(child.wait().unwrap().success());
}

#[test]
fn worker_heap_cap_aborts_oversized_parse_without_harming_sibling() {
    let body = format!("<html><head><title>Huge</title></head><body>{}</body></html>", "<div><span>chunk</span></div>".repeat(30_000));
    let port = serve_html(move |path| {
        if path.contains("huge") {
            Some((body.clone(), Duration::ZERO))
        } else {
            Some(("<html><head><title>Small</title></head><body><p>SMALL_OK</p></body></html>".to_string(), Duration::ZERO))
        }
    });
    let (mut child, endpoint) = start_server(&["--max-workers", "2", "--worker-heap-bytes", "2500000"]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (_target_huge, session_huge) = create_page(&mut cdp, "about:blank");
    let (_target_small, session_small) = create_page(&mut cdp, "about:blank");
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/small") }), Some(&session_small)).unwrap();
    let huge = cdp
        .send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/huge") }), Some(&session_huge));
    let err = huge.unwrap_err();
    assert!(
        err.message.contains("resource_limit_exceeded"),
        "unexpected error: {}",
        err.message
    );
    let small = cdp.send("LP.getText", json!({}), Some(&session_small)).unwrap();
    assert!(small["text"].as_str().unwrap().contains("SMALL_OK"));
    let _ = cdp.send("Browser.close", json!({}), None);
    assert!(child.wait().unwrap().success());
}

#[test]
fn worker_rss_cap_kills_page_worker_over_budget() {
    let body = format!(
        "<html><head><title>Heavy</title></head><body>{}</body></html>",
        "<section><article><p>chunk</p></article></section>".repeat(30_000)
    );
    let port = serve_html(move |_| Some((body.clone(), Duration::ZERO)));
    let (mut child, endpoint) = start_server(&["--max-workers", "1", "--worker-rss-bytes", "30000000"]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (_target, session) = create_page(&mut cdp, "about:blank");
    let err = cdp
        .send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/heavy") }), Some(&session))
        .unwrap_err();
    assert!(
        err.message.contains("RSS") && err.message.contains("resource_limit_exceeded"),
        "unexpected error: {}",
        err.message
    );
    let targets = cdp.send("Target.getTargets", json!({}), None).unwrap();
    assert_eq!(targets["targetInfos"][0]["workerAlive"], false);
    let _ = cdp.send("Browser.close", json!({}), None);
    assert!(child.wait().unwrap().success());
}


#[test]
fn admission_queue_is_bounded_and_deadline_cancels_waiters() {
    let (mut child, endpoint) = start_server(&[
        "--max-workers",
        "1",
        "--max-workers-per-tenant",
        "1",
        "--max-queue",
        "1",
    ]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (first_target, _first_session) = create_page(&mut cdp, "about:blank");

    let queued_endpoint = endpoint.clone();
    let queued = thread::spawn(move || {
        let mut waiter = CdpClient::connect(&queued_endpoint).unwrap();
        let result = waiter.send(
            "Target.createTarget",
            json!({ "url": "about:blank", "timeoutMs": 3000, "tenant": "alpha" }),
            None,
        );
        (waiter, result)
    });
    let mut queued_ready = false;
    for _ in 0..100 {
        let snapshot = cdp.send("Lens.getAdmission", json!({}), None).unwrap();
        if snapshot["queued"]
            .as_array()
            .map(|queue| queue.iter().any(|waiter| waiter["tenant"] == "alpha"))
            .unwrap_or(false)
        {
            queued_ready = true;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(queued_ready, "queued waiter did not enter admission queue before saturation check");
    let full = cdp
        .send("Target.createTarget", json!({ "url": "about:blank", "timeoutMs": 500, "tenant": "beta" }), None)
        .unwrap_err();
    assert!(full.message.contains("queue full") || full.message.contains("overloaded"), "{}", full.message);
    cdp.send("Target.closeTarget", json!({ "targetId": first_target }), None).unwrap();
    let (mut waiter, result) = queued.join().unwrap();
    let admitted = result.expect("queued waiter should be admitted after slot frees");
    assert!(admitted["targetId"].as_str().unwrap().starts_with('T'));

    let started = Instant::now();
    let cancelled = waiter
        .send("Target.createTarget", json!({ "url": "about:blank", "timeoutMs": 120, "tenant": "alpha" }), None)
        .unwrap_err();
    assert!(cancelled.message.contains("admission timeout"), "{}", cancelled.message);
    assert!(started.elapsed() >= Duration::from_millis(100));
    let _ = cdp.send("Browser.close", json!({}), None);
    let _ = waiter.send("Browser.close", json!({}), None);
    assert!(child.wait().unwrap().success());
}

#[test]
fn per_tenant_limit_rotates_fairly_under_saturation() {
    let (mut child, endpoint) = start_server(&[
        "--max-workers",
        "1",
        "--max-workers-per-tenant",
        "1",
        "--max-queue",
        "4",
    ]);
    let mut control = CdpClient::connect(&endpoint).unwrap();
    let first = control
        .send("Target.createTarget", json!({ "url": "about:blank", "tenant": "alpha" }), None)
        .unwrap()["targetId"]
        .as_str()
        .unwrap()
        .to_string();

    let (alpha_tx, alpha_rx) = std::sync::mpsc::channel();
    let alpha_endpoint = endpoint.clone();
    thread::spawn(move || {
        let mut cdp = CdpClient::connect(&alpha_endpoint).unwrap();
        let result = cdp.send(
            "Target.createTarget",
            json!({ "url": "about:blank", "tenant": "alpha", "timeoutMs": 3000 }),
            None,
        );
        let _ = alpha_tx.send(result.map(|value| value["targetId"].as_str().unwrap().to_string()));
    });
    wait_queued(&endpoint, &["alpha"]);
    let (beta_tx, beta_rx) = std::sync::mpsc::channel();
    let beta_endpoint = endpoint.clone();
    thread::spawn(move || {
        let mut cdp = CdpClient::connect(&beta_endpoint).unwrap();
        let result = cdp.send(
            "Target.createTarget",
            json!({ "url": "about:blank", "tenant": "beta", "timeoutMs": 3000 }),
            None,
        );
        let _ = beta_tx.send(result.map(|value| value["targetId"].as_str().unwrap().to_string()));
    });
    wait_queued(&endpoint, &["alpha", "beta"]);
    assert!(alpha_rx.try_recv().is_err());
    assert!(beta_rx.try_recv().is_err());

    control.send("Target.closeTarget", json!({ "targetId": first }), None).unwrap();
    let beta_target = beta_rx
        .recv_timeout(Duration::from_millis(800))
        .expect("beta should win the rotated slot ahead of alpha")
        .unwrap();
    assert!(alpha_rx.try_recv().is_err(), "alpha waiter should still be queued");
    control.send("Target.closeTarget", json!({ "targetId": beta_target }), None).unwrap();
    let alpha_target = alpha_rx
        .recv_timeout(Duration::from_millis(800))
        .expect("alpha should be admitted once beta releases")
        .unwrap();
    assert!(alpha_target.starts_with('T'));
    let _ = control.send("Browser.close", json!({}), None);
    assert!(child.wait().unwrap().success());
}

#[test]
fn aggregate_rss_ceiling_kills_heavy_worker_and_releases_slot() {
    let body = format!(
        "<html><head><title>Heavy</title></head><body>{}</body></html>",
        "<section><article><p>chunk</p></article></section>".repeat(30_000)
    );
    let port = serve_html(move |path| {
        if path.contains("heavy") {
            Some((body.clone(), Duration::ZERO))
        } else {
            Some(("<html><head><title>Light</title></head><body><p>LIGHT_OK</p></body></html>".to_string(), Duration::ZERO))
        }
    });
    let (mut child, endpoint) = start_server(&[
        "--max-workers",
        "1",
        "--aggregate-rss-bytes",
        "15000000",
    ]);
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let (target, session) = create_page(&mut cdp, "about:blank");
    let _ = cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/heavy") }), Some(&session));
    let started = Instant::now();
    let mut killed = false;
    while started.elapsed() < Duration::from_secs(3) {
        let targets = cdp.send("Target.getTargets", json!({}), None).unwrap();
        let info = targets["targetInfos"]
            .as_array()
            .unwrap()
            .iter()
            .find(|info| info["targetId"] == target.as_str())
            .cloned()
            .unwrap();
        if info["workerAlive"] == false {
            assert!(
                info["workerError"].as_str().unwrap_or("").contains("aggregate RSS"),
                "unexpected worker error: {info}"
            );
            killed = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(killed, "aggregate RSS monitor did not kill the heavy worker");
    let closed = cdp.send("Target.closeTarget", json!({ "targetId": target }), None).unwrap();
    assert_eq!(closed["success"], true);
    let next = cdp
        .send("Target.createTarget", json!({ "url": "about:blank", "timeoutMs": 1000 }), None)
        .unwrap();
    assert!(next["targetId"].as_str().unwrap().starts_with('T'));
    let _ = cdp.send("Browser.close", json!({}), None);
    assert!(child.wait().unwrap().success());
}

fn wait_queued(endpoint: &str, expected: &[&str]) {
    let mut cdp = CdpClient::connect(endpoint).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let snapshot = cdp.send("Lens.getAdmission", json!({}), None).unwrap();
        let queued: Vec<String> = snapshot["queued"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["tenant"].as_str().map(str::to_string))
            .collect();
        if expected.iter().all(|tenant| queued.iter().any(|item| item == tenant)) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "waiters never queued: expected {expected:?}, got {queued:?}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

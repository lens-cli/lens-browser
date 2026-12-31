use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use lens_core::browser::launch_browser;
use lens_core::cdp::CdpClient;
use lens_core::setup::find_chromium_binary;

fn temp_root(label: &str) -> PathBuf {
    let base = if cfg!(unix) { PathBuf::from("/tmp") } else { std::env::temp_dir() };
    let root = base.join(format!("lbr-{label}-{:016x}", rand::random::<u64>()));
    fs::create_dir_all(&root).unwrap();
    root
}

fn wait_until<F: FnMut() -> bool>(timeout_ms: u64, mut predicate: F) -> bool {
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(timeout_ms) {
        if predicate() {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    false
}

#[test]
fn launch_args_distinguish_headed_and_headless() {
    let dir = PathBuf::from("/tmp/example-profile/chrome");
    let headless = lens_core::browser::chromium_launch_args(&dir, "headless", &[]);
    let headed = lens_core::browser::chromium_launch_args(&dir, "headed", &[]);
    assert!(headless.iter().any(|arg| arg == "--headless=new"));
    assert!(!headed.iter().any(|arg| arg == "--headless=new"));
    assert!(headless.iter().any(|arg| arg.starts_with("--remote-debugging-port=")));
    assert!(headless.iter().any(|arg| arg.contains("--user-data-dir=")));
}

#[test]
fn headless_profile_persists_storage_and_cookies_across_launches() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("browser");
    let profile_dir = root.join("profile");
    fs::create_dir_all(&profile_dir).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_server = hits.clone();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let index = hits_server.fetch_add(1, Ordering::SeqCst);
            let setter = if index == 0 {
                "<script>if(!localStorage.getItem('lens-test'))localStorage.setItem('lens-test','persisted');if(!document.cookie.includes('sid=abc'))document.cookie='sid=abc; path=/; max-age=3600';</script>"
            } else {
                ""
            };
            let body = format!("<!doctype html><html><head><title>Fixture</title></head><body>{setter}<p id=\"t\">HELLO_TOKEN</p></body></html>");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    let url = format!("http://127.0.0.1:{port}/");

    let mut browser = launch_browser(&profile_dir, "headless", &[], 20_000).unwrap();
    let mut cdp = CdpClient::connect(&browser.endpoint).unwrap();
    let (_target, session) = cdp.new_page("about:blank").unwrap();
    cdp.navigate(&session, &url).unwrap();
    let loaded = wait_until(10_000, || {
        cdp.evaluate(&session, "document.getElementById('t')?.innerText || ''")
            .map(|value| value == "HELLO_TOKEN")
            .unwrap_or(false)
    });
    assert!(loaded, "first page did not load");
    assert_eq!(
        cdp.evaluate(&session, "localStorage.getItem('lens-test')").unwrap(),
        "persisted"
    );
    assert!(cdp
        .evaluate(&session, "document.cookie")
        .unwrap()
        .as_str()
        .unwrap()
        .contains("sid=abc"));
    cdp.close();
    browser.shutdown();
    drop(browser);

    let mut browser2 = launch_browser(&profile_dir, "headless", &[], 20_000).unwrap();
    let mut cdp2 = CdpClient::connect(&browser2.endpoint).unwrap();
    let (_target2, session2) = cdp2.new_page("about:blank").unwrap();
    cdp2.navigate(&session2, &url).unwrap();
    let loaded2 = wait_until(10_000, || {
        cdp2.evaluate(&session2, "document.getElementById('t')?.innerText || ''")
            .map(|value| value == "HELLO_TOKEN")
            .unwrap_or(false)
    });
    assert!(loaded2, "second page did not load");
    assert_eq!(
        cdp2.evaluate(&session2, "localStorage.getItem('lens-test')").unwrap(),
        "persisted",
        "localStorage did not persist across headless relaunch"
    );
    assert!(cdp2
        .evaluate(&session2, "document.cookie")
        .unwrap()
        .as_str()
        .unwrap()
        .contains("sid=abc"), "cookie did not persist across headless relaunch");
    cdp2.close();
    browser2.shutdown();
    fs::remove_dir_all(&root).unwrap();
}

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use chromatin_core::browser::launch_browser;
use chromatin_core::cdp::CdpClient;
use chromatin_core::setup::find_chromium_binary;
use serde_json::{Value, json};

fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_chromatin-lite")
}

fn corpus_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../corpus")
}

fn normalize_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn serve_corpus() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let root = corpus_root();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 8192];
            let read = stream.read(&mut buffer).unwrap_or(0);
            let raw = String::from_utf8_lossy(&buffer[..read]).to_string();
            let path = raw.split_whitespace().nth(1).unwrap_or("/").split('?').next().unwrap_or("/");
            let file = root.join(path.trim_start_matches('/'));
            let body = if path.contains("..") {
                None
            } else {
                fs::read_to_string(&file).ok()
            };
            match body {
                Some(body) => {
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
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

struct Lite {
    child: std::process::Child,
    endpoint: String,
}

impl Lite {
    fn start() -> Self {
        let mut child = Command::new(exe())
            .args(["serve", "--port", "0", "--allow-private-network"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let ready: Value = serde_json::from_str(line.trim()).unwrap();
        Self {
            child,
            endpoint: ready["endpoint"].as_str().unwrap().to_string(),
        }
    }

    fn stop(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn lite_extract(endpoint: &str, url: &str) -> (String, String, Value, Value, f64, u64) {
    let mut cdp = CdpClient::connect(endpoint).unwrap();
    let (target, session) = cdp.new_page("about:blank").unwrap();
    let started = Instant::now();
    cdp.navigate(&session, url).unwrap();
    let text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap()["text"].as_str().unwrap().to_string();
    let wall_ms = started.elapsed().as_secs_f64() * 1000.0;
    let links = cdp.send("LP.getLinks", json!({}), Some(&session)).unwrap()["links"].clone();
    let forms = cdp.send("LP.getForms", json!({}), Some(&session)).unwrap()["forms"].clone();
    let markdown = cdp.send("LP.getMarkdown", json!({}), Some(&session)).unwrap()["markdown"].as_str().unwrap().to_string();
    let snapshot = cdp.send("LP.getSnapshot", json!({}), Some(&session)).unwrap();
    assert!(snapshot["refs"].as_object().map(|map| !map.is_empty()).unwrap_or(false));
    let targets = cdp.send("Target.getTargets", json!({}), None).unwrap();
    let worker_pid = targets["targetInfos"]
        .as_array()
        .unwrap()
        .iter()
        .find(|info| info["targetId"] == target.as_str())
        .and_then(|info| info["workerPid"].as_u64())
        .unwrap_or(0);
    let _ = cdp.send("Target.closeTarget", json!({ "targetId": target }), None);
    cdp.close();
    (text, markdown, links, forms, wall_ms, worker_pid)
}

fn rss_bytes(pid: u32) -> u64 {
    #[cfg(target_os = "linux")]
    {
        fs::read_to_string(format!("/proc/{pid}/statm"))
            .ok()
            .and_then(|s| s.split_whitespace().nth(1).and_then(|v| v.parse::<u64>().ok()))
            .map(|pages| pages * 4096)
            .unwrap_or(0)
    }
    #[cfg(target_os = "macos")]
    {
        let out = Command::new("ps").args(["-o", "rss=", "-p", &pid.to_string()]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().parse::<u64>().unwrap_or(0) * 1024
    }
    #[cfg(windows)]
    {
        let out = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        text.trim()
            .rsplit(',')
            .next()
            .map(|field| field.trim().trim_matches('"').chars().filter(|ch| ch.is_ascii_digit()).collect::<String>())
            .and_then(|digits| digits.parse::<u64>().ok())
            .unwrap_or(0)
            * 1024
    }
}

fn cpu_ms(pid: u32) -> f64 {
    #[cfg(unix)]
    {
        let out = Command::new("ps").args(["-o", "cputime=", "-p", &pid.to_string()]).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let parts: Vec<&str> = text.split(':').collect();
        match parts.as_slice() {
            [m, s] => m.parse::<f64>().unwrap_or(0.0) * 60_000.0 + s.parse::<f64>().unwrap_or(0.0) * 1000.0,
            [h, m, s] => {
                h.parse::<f64>().unwrap_or(0.0) * 3_600_000.0
                    + m.parse::<f64>().unwrap_or(0.0) * 60_000.0
                    + s.parse::<f64>().unwrap_or(0.0) * 1000.0
            }
            _ => 0.0,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        0.0
    }
}

fn chromium_extract(endpoint: &str, url: &str) -> (String, String, Value, Value) {
    let mut cdp = CdpClient::connect(endpoint).unwrap();
    let (_target, session) = cdp.new_page("about:blank").unwrap();
    cdp.navigate(&session, url).unwrap();
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(10) {
        let ready = cdp
            .evaluate(&session, "document.readyState === 'complete' && document.body !== null")
            .unwrap_or(Value::Bool(false));
        if ready == Value::Bool(true) {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    let text = cdp.evaluate(&session, "document.body.innerText").unwrap().as_str().unwrap_or("").to_string();
    let markdown = String::new();
    let links = cdp
        .evaluate(
            &session,
            r#"JSON.stringify(Array.from(document.querySelectorAll('a[href]')).filter(a => {
                let node = a;
                while (node) { const style = getComputedStyle(node); if (style.display === 'none' || style.visibility === 'hidden' || node.hidden) return false; node = node.parentElement; }
                return true;
            }).map(a => ({ text: a.innerText.split(/\s+/).filter(Boolean).join(' '), href: a.getAttribute('href') })))"#,
        )
        .unwrap();
    let links: Value = serde_json::from_str(links.as_str().unwrap_or("[]")).unwrap();
    let forms = cdp
        .evaluate(
            &session,
            r#"JSON.stringify(Array.from(document.querySelectorAll('input,textarea,select,button')).filter(el => {
                let node = el;
                while (node) { const style = getComputedStyle(node); if (style.display === 'none' || style.visibility === 'hidden' || node.hidden) return false; node = node.parentElement; }
                return true;
            }).map(el => {
                const tag = el.tagName.toLowerCase();
                const id = el.getAttribute('id');
                const label = id ? Array.from(document.querySelectorAll('label[for]')).find(l => l.getAttribute('for') === id) : null;
                return {
                    role: tag,
                    type: el.getAttribute('type') || (tag === 'input' ? 'text' : tag),
                    name: el.getAttribute('name'),
                    id,
                    placeholder: el.getAttribute('placeholder'),
                    label: label ? label.innerText.split(/\s+/).filter(Boolean).join(' ') : null,
                    value: el.getAttribute('value'),
                    text: tag === 'button' ? el.innerText.split(/\s+/).filter(Boolean).join(' ') : null,
                };
            }))"#,
        )
        .unwrap();
    let forms: Value = serde_json::from_str(forms.as_str().unwrap_or("[]")).unwrap();
    let _ = cdp.send("Target.closeTarget", json!({ "targetId": _target }), None);
    cdp.close();
    (text, markdown, links, forms)
}

#[test]
fn static_corpus_passes_and_matches_chromium_extraction() {
    let port = serve_corpus();
    let lite = Lite::start();
    let static_pages = [
        ("static", "/static.html", "STATIC_TOKEN_1"),
        ("static-form", "/static-form.html", "FORM_TOKEN_1"),
    ];
    let mut lite_results = BTreeMap::new();
    let mut metrics = Vec::new();
    let server_pid = lite.child.id();
    for (id, path, token) in static_pages {
        let url = format!("http://127.0.0.1:{port}{path}");
        let cpu_start = cpu_ms(server_pid);
        let (text, markdown, links, forms, wall_ms, worker_pid) = lite_extract(&lite.endpoint, &url);
        let cpu_delta = (cpu_ms(server_pid) - cpu_start).max(0.0);
        assert!(text.contains(token), "{id}: text missing token: {text}");
        assert!(markdown.contains(token), "{id}: markdown missing token: {markdown}");
        let rss = rss_bytes(server_pid) + rss_bytes(worker_pid as u32);
        metrics.push(json!({
            "id": id,
            "path": path,
            "pass": true,
            "wallMs": wall_ms,
            "rssBytes": rss,
            "cpuMs": cpu_delta,
        }));
        lite_results.insert(id, (text, links, forms));
    }

    let endpoint = lite.endpoint.clone();
    let concurrent: Vec<(String, f64, u64, bool)> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for index in 0..4usize {
            let endpoint = endpoint.clone();
            let (id, path, token) = static_pages[index % static_pages.len()];
            let url = format!("http://127.0.0.1:{port}{path}");
            handles.push(scope.spawn(move || {
                let mut cdp = CdpClient::connect(&endpoint).unwrap();
                let (target, session) = cdp.new_page("about:blank").unwrap();
                let started = Instant::now();
                cdp.navigate(&session, &url).unwrap();
                let text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap()["text"]
                    .as_str()
                    .unwrap()
                    .to_string();
                let wall_ms = started.elapsed().as_secs_f64() * 1000.0;
                let targets = cdp.send("Target.getTargets", json!({}), None).unwrap();
                let worker_pid = targets["targetInfos"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|info| info["targetId"] == target.as_str())
                    .and_then(|info| info["workerPid"].as_u64())
                    .unwrap_or(0) as u32;
                let rss = rss_bytes(worker_pid);
                let ok = text.contains(token);
                let _ = cdp.send("Target.closeTarget", json!({ "targetId": target }), None);
                cdp.close();
                (id.to_string(), wall_ms, rss, ok)
            }));
        }
        handles.into_iter().map(|handle| handle.join().unwrap()).collect()
    });
    assert!(concurrent.iter().all(|(_, _, _, ok)| *ok));
    let pool_rss = rss_bytes(server_pid) + concurrent.iter().map(|(_, _, rss, _)| *rss).sum::<u64>();
    let mut wall_values: Vec<f64> = concurrent.iter().map(|(_, wall, _, _)| *wall).collect();
    let mut rss_values: Vec<f64> = concurrent.iter().map(|(_, _, rss, _)| *rss as f64).collect();
    let wall_p50 = percentile(&mut wall_values, 0.50);
    let wall_p95 = percentile(&mut wall_values, 0.95);
    let wall_max = wall_values.iter().cloned().fold(0.0_f64, f64::max);
    let rss_p50 = percentile(&mut rss_values, 0.50);
    let rss_p95 = percentile(&mut rss_values, 0.95);
    let rss_max = rss_values.iter().cloned().fold(0.0_f64, f64::max);
    lite.stop();

    let mut chromium_parity = false;
    if let Some(_path) = find_chromium_binary() {
        let root = std::env::temp_dir().join(format!("lbr-lite-parity-{:016x}", rand::random::<u64>()));
        fs::create_dir_all(&root).unwrap();
        let browser = launch_browser(&root, "headless", &[], 20_000).unwrap();
        for (id, path, token) in static_pages {
            let url = format!("http://127.0.0.1:{port}{path}");
            let (chrome_text, _md, chrome_links, chrome_forms) = chromium_extract(&browser.endpoint, &url);
            assert!(chrome_text.contains(token), "{id}: chromium baseline missing token");
            let (lite_text, lite_links, lite_forms) = lite_results.get(id).unwrap();
            assert_eq!(
                normalize_text(lite_text),
                normalize_text(&chrome_text),
                "{id}: text mismatch lite={lite_text:?} chromium={chrome_text:?}"
            );
            assert_eq!(lite_links, &chrome_links, "{id}: link extraction mismatch");
            assert_eq!(lite_forms, &chrome_forms, "{id}: form extraction mismatch");
        }
        drop(browser);
        let _ = fs::remove_dir_all(&root);
        chromium_parity = true;
    }

    let baseline_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../benchmarks/chromium-headless-baseline.json");
    let chromium_baseline: Value = fs::read_to_string(&baseline_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    let chromium_medians = &chromium_baseline["engines"]["chromium-headless"]["medians"];
    let chromium_wall = chromium_medians["wallMs"].as_f64();
    let chromium_rss = chromium_medians["rssBytes"].as_f64();
    let wall_ratio = chromium_wall.map(|base| wall_p50 / base);
    let rss_ratio = chromium_rss.map(|base| rss_p50 / base);
    let g1_wall_pass = wall_ratio.map(|ratio| ratio <= 1.5);
    let g1_rss_pass = rss_ratio.map(|ratio| ratio <= 0.25);
    if let Some(pass) = g1_wall_pass {
        assert!(pass, "G1 wall p50 {wall_p50} ms exceeds 1.5x chromium {chromium_wall:?}");
    }
    if let Some(pass) = g1_rss_pass {
        assert!(pass, "G1 lite RSS p50 {rss_p50} bytes exceeds 25% chromium {chromium_rss:?}");
    }

    if let Ok(out) = std::env::var("CHROMATIN_BENCH_LITE_OUT") {
        let report = json!({
            "generatedAt": chromatin_core::fs_utils::now_rfc3339(),
            "corpus": static_pages.iter().map(|(id, path, _)| json!({ "id": id, "path": path })).collect::<Vec<_>>(),
            "chromiumParityVerified": chromium_parity,
            "chromiumBaseline": { "medians": chromium_medians },
            "engines": {
                "lite": {
                    "pages": metrics,
                    "concurrency": {
                        "n": 4,
                        "pages": concurrent.iter().map(|(id, wall_ms, rss_bytes, ok)| json!({
                            "id": id,
                            "pass": ok,
                            "wallMs": wall_ms,
                            "rssBytes": rss_bytes,
                        })).collect::<Vec<_>>(),
                        "poolRssBytes": pool_rss,
                        "wallMs": { "p50": wall_p50, "p95": wall_p95, "max": wall_max },
                        "rssBytes": { "p50": rss_p50, "p95": rss_p95, "max": rss_max },
                    },
                    "g1": {
                        "wallP50Ratio": wall_ratio,
                        "rssP50Ratio": rss_ratio,
                        "wallPass": g1_wall_pass,
                        "rssPass": g1_rss_pass,
                        "wallThreshold": 1.5,
                        "rssThreshold": 0.25,
                    }
                }
            }
        });
        fs::write(out, serde_json::to_string_pretty(&report).unwrap()).unwrap();
    }
    assert!(metrics.iter().all(|page| page["wallMs"].as_f64().unwrap() > 0.0));
    assert!(metrics.iter().all(|page| page["rssBytes"].as_u64().unwrap() > 0));
    assert!(rss_p50 > 0.0 && pool_rss > 0);
}


fn percentile(values: &mut [f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let index = ((values.len() - 1) as f64 * p).round() as usize;
    values[index]
}

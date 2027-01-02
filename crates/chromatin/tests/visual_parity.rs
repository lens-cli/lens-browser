use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use chromatin_core::browser::launch_browser;
use chromatin_core::cdp::CdpClient;
use chromatin_core::setup::find_chromium_binary;
use serde_json::{Value, json};

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn temp_root(label: &str) -> PathBuf {
    let base = if cfg!(unix) { PathBuf::from("/tmp") } else { std::env::temp_dir() };
    let root = base.join(format!("chromatin-{label}-{:016x}", rand::random::<u64>()));
    fs::create_dir_all(&root).unwrap();
    root
}

fn lite_binary() -> PathBuf {
    let path = Path::new(env!("CARGO_BIN_EXE_chromatin")).with_file_name(if cfg!(windows) { "chromatin-lite.exe" } else { "chromatin-lite" });
    assert!(path.is_file(), "chromatin-lite missing at {}", path.display());
    path
}

fn serve_corpus() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus");
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let corpus = corpus.clone();
            thread::spawn(move || {
                let mut stream = stream;
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let read = stream.read(&mut chunk).unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..read]);
                    if raw.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&raw);
                let path = request.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("/");
                let path = path.split('?').next().unwrap_or("/");
                let (content_type, body) = if path == "/api/data.json" {
                    ("application/json", br#"{"token":"XHR_TOKEN_1"}"#.to_vec())
                } else {
                    let name = path.trim_start_matches('/');
                    let file = corpus.join(name);
                    let content_type = match Path::new(name).extension().and_then(|ext| ext.to_str()) {
                        Some("js") => "text/javascript",
                        Some("css") => "text/css",
                        Some("json") => "application/json",
                        Some("webm") => "video/webm",
                        _ => "text/html; charset=utf-8",
                    };
                    (content_type, fs::read(&file).unwrap_or_else(|_| b"<p>NOT_FOUND</p>".to_vec()))
                };
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
            });
        }
    });
    port
}

fn decode_png(bytes: &[u8]) -> (u32, u32, Vec<[u8; 3]>) {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().unwrap();
    let mut buffer = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buffer).unwrap();
    let channels = info.color_type.samples();
    let width = info.width;
    let height = info.height;
    let mut pixels = Vec::with_capacity((width * height) as usize);
    let stride = info.line_size;
    for y in 0..height as usize {
        for x in 0..width as usize {
            let offset = y * stride + x * channels;
            let (r, g, b) = match info.color_type {
                png::ColorType::Rgba => (buffer[offset], buffer[offset + 1], buffer[offset + 2]),
                png::ColorType::Rgb => (buffer[offset], buffer[offset + 1], buffer[offset + 2]),
                png::ColorType::GrayscaleAlpha => (buffer[offset], buffer[offset], buffer[offset]),
                png::ColorType::Grayscale => (buffer[offset], buffer[offset], buffer[offset]),
                png::ColorType::Indexed => unreachable!("indexed PNG not produced by engines"),
            };
            pixels.push([r, g, b]);
        }
    }
    (width, height, pixels)
}

fn screenshot_data(value: &Value) -> &str {
    value["data"].as_str().expect("capture data")
}

fn compare_pixels(lite: &[u8], chromium: &[u8]) -> Value {
    let (lw, lh, lp) = decode_png(lite);
    let (cw, ch, cp) = decode_png(chromium);
    let width = lw.min(cw);
    let height = lh.min(ch);
    let total = (width as u64 * height as u64).max(1);
    let mut differing = 0u64;
    let mut abs_sum = 0u64;
    for y in 0..height {
        for x in 0..width {
            let a = lp[(y * lw + x) as usize];
            let b = cp[(y * cw + x) as usize];
            let dr = (a[0] as i32 - b[0] as i32).abs() as u64;
            let dg = (a[1] as i32 - b[1] as i32).abs() as u64;
            let db = (a[2] as i32 - b[2] as i32).abs() as u64;
            abs_sum += dr + dg + db;
            if dr.max(dg).max(db) > 16 {
                differing += 1;
            }
        }
    }
    json!({
        "liteSize": [lw, lh],
        "chromiumSize": [cw, ch],
        "comparedPixels": total,
        "pixelDiffRatio": (differing as f64 / total as f64 * 10000.0).round() / 10000.0,
        "meanAbsDiff": (abs_sum as f64 / (total as f64 * 3.0) * 100.0).round() / 100.0,
    })
}

fn wait_for_text(cdp: &mut CdpClient, session: &str, token: &str, timeout_ms: u64) -> bool {
    let started = Instant::now();
    let expression = format!("document.body.innerText.includes({})", serde_json::to_string(token).unwrap());
    while started.elapsed() < Duration::from_millis(timeout_ms) {
        if let Ok(value) = cdp.evaluate(session, &expression) {
            if value.as_bool() == Some(true) {
                return true;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    false
}

#[test]
#[ignore]
fn generate_visual_parity_report() {
    if find_chromium_binary().is_none() {
        eprintln!("Chromium unavailable; skipping visual parity report");
        return;
    }
    let root = temp_root("visual-parity");
    let profile = root.join("profile");
    fs::create_dir_all(&profile).unwrap();
    let port = serve_corpus();
    let base = format!("http://127.0.0.1:{port}");

    let mut lite_child = ChildGuard(
        Command::new(lite_binary())
            .args(["serve", "--port", "0", "--allow-private-network"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start chromatin-lite"),
    );
    let stdout = lite_child.0.stdout.take().unwrap();
    let mut line = String::new();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(line.trim()).expect("lite ready line");
    let lite_endpoint = ready["endpoint"].as_str().unwrap().to_string();
    let mut lite_cdp = CdpClient::connect(&lite_endpoint).unwrap();
    let lite_target = lite_cdp.send("Target.createTarget", json!({ "url": "about:blank" }), None).unwrap()["targetId"].as_str().unwrap().to_string();
    let lite_session = lite_cdp.send("Target.attachToTarget", json!({ "targetId": lite_target, "flatten": true }), None).unwrap()["sessionId"].as_str().unwrap().to_string();
    lite_cdp.send("Page.enable", json!({}), Some(&lite_session)).unwrap();

    let mut browser = launch_browser(&profile, "headless", &[], 15_000).expect("Chromium launch failed");
    let mut chromium_cdp = CdpClient::connect(&browser.endpoint).unwrap();
    let (_target, chromium_session) = chromium_cdp.new_page("about:blank").unwrap();
    chromium_cdp
        .send(
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": 800, "height": 600, "deviceScaleFactor": 1, "mobile": false }),
            Some(&chromium_session),
        )
        .unwrap();

    let pages: Vec<(&str, &str, &str, bool)> = vec![
        ("static", "/static.html", "STATIC_TOKEN_1", true),
        ("static-form", "/static-form.html", "FORM_TOKEN_1", true),
        ("auth", "/auth.html", "AUTH_TOKEN_1", true),
        ("interaction", "/interaction.html", "INTERACTION_READY_1", true),
        ("js-xhr", "/js-xhr.html", "XHR_TOKEN_1", true),
        ("spa", "/spa.html", "SPA_TOKEN_1", true),
        ("render-basic", "/render-basic.html", "RENDER_OK", true),
        ("render-unsupported", "/render-unsupported.html", "UNSUPPORTED_PAGE_TEXT", false),
    ];
    let mut reports = Vec::new();
    for (id, path, token, lite_supported) in pages {
        let url = format!("{base}{path}");
        chromium_cdp.navigate(&chromium_session, &url).unwrap();
        assert!(wait_for_text(&mut chromium_cdp, &chromium_session, token, 10_000), "Chromium did not render {path}");
        let chromium_png = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            screenshot_data(&chromium_cdp.send("Page.captureScreenshot", json!({ "format": "png" }), Some(&chromium_session)).unwrap()),
        )
        .unwrap();

        lite_cdp.send("Page.navigate", json!({ "url": url }), Some(&lite_session)).unwrap();
        let lite_text = lite_cdp.send("LP.getText", json!({}), Some(&lite_session)).unwrap()["text"].as_str().unwrap_or("").to_string();
        if !lite_supported {
            reports.push(json!({
                "id": id,
                "path": path,
                "extractionParity": lite_text.contains(token),
                "liteRender": "unsupported-capability",
                "chromiumRender": "supported",
                "visualParity": "chromium-only",
            }));
            continue;
        }
        let lite_png = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            screenshot_data(&lite_cdp.send("Page.captureScreenshot", json!({ "format": "png" }), Some(&lite_session)).unwrap()),
        )
        .unwrap();
        let mut entry = compare_pixels(&lite_png, &chromium_png);
        entry["id"] = json!(id);
        entry["path"] = json!(path);
        entry["extractionParity"] = json!(lite_text.contains(token));
        entry["liteRender"] = json!("supported-static");
        entry["chromiumRender"] = json!("supported");
        entry["visualParity"] = json!("pixel-diff-tracked-bitmap-font");
        entry["litePngBytes"] = json!(lite_png.len());
        entry["chromiumPngBytes"] = json!(chromium_png.len());
        reports.push(entry);
    }

    let report = json!({
        "schemaVersion": 2,
        "generatedAt": "2027-01-02",
        "generator": "cargo test -p chromatin --test visual_parity -- --ignored --test-threads=1",
        "baseline": "benchmarks/chromium-headless-baseline.json",
        "note": "Pixel diff ratios compare lite PNG rendering against Chromium headless at 800x600 (deviceScaleFactor 1) per corpus page. Lite PNG uses the built-in bitmap font, so text pixels differ from Chromium's antialiased system fonts; ratios track structural/layout fidelity and regressions, not glyph-exact parity. Unsupported lite pages route to Chromium and are reported without a pixel ratio.",
        "pages": reports,
    });
    if let Ok(out) = std::env::var("CHROMATIN_VISUAL_PARITY_OUT") {
        fs::write(out, serde_json::to_string_pretty(&report).unwrap() + "\n").unwrap();
    }
    eprintln!("{}", serde_json::to_string(&report).unwrap());

    let _ = lite_cdp.send("Browser.close", json!({}), None);
    let _ = lite_cdp.send("Target.closeTarget", json!({ "targetId": lite_target }), None);
    browser.shutdown();
    drop(lite_child);
    let _ = fs::remove_dir_all(&root);
}

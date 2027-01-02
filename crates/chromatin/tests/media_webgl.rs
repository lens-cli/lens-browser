use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use chromatin_core::browser::launch_browser;
use chromatin_core::cdp::CdpClient;
use chromatin_core::setup::find_chromium_binary;
use serde_json::Value;

fn temp_root(label: &str) -> PathBuf {
    let base = if cfg!(unix) { PathBuf::from("/tmp") } else { std::env::temp_dir() };
    let root = base.join(format!("chromatin-{label}-{:016x}", rand::random::<u64>()));
    fs::create_dir_all(&root).unwrap();
    root
}

fn serve_fixtures() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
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
                let (content_type, body): (&str, Vec<u8>) = match path {
                    "/webgl.html" => (
                        "text/html; charset=utf-8",
                        r#"<!doctype html><html><head><title>WebGL Fixture</title></head><body>
<canvas id="c" width="64" height="64"></canvas><p id="status">INIT</p>
<script>
(function () {
  var status = document.getElementById('status');
  var canvas = document.getElementById('c');
  var gl = null;
  try { gl = canvas.getContext('webgl2') || canvas.getContext('webgl') || canvas.getContext('experimental-webgl'); } catch (error) {}
  if (!gl) { status.textContent = 'WEBGL_UNAVAILABLE'; return; }
  gl.clearColor(0, 1, 0, 1);
  gl.clear(gl.COLOR_BUFFER_BIT);
  var pixel = new Uint8Array(4);
  gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel);
  status.textContent = 'WEBGL_OK:' + gl.getError() + ':' + Array.prototype.join.call(pixel, ',') + ':' + gl.getParameter(gl.VERSION);
})();
</script></body></html>"#
                            .as_bytes()
                            .to_vec(),
                    ),
                    "/media.html" => (
                        "text/html; charset=utf-8",
                        r#"<!doctype html><html><head><title>Media Fixture</title></head><body>
<video id="v" muted playsinline width="64" height="64" src="/media.webm"></video><p id="status">INIT</p>
<script>
var video = document.getElementById('v');
var statusEl = document.getElementById('status');
var started = false;
function onReady() {
  if (started) return;
  started = true;
  statusEl.textContent = 'MEDIA_METADATA:' + video.videoWidth + 'x' + video.videoHeight;
  video.play().then(function () {
    setTimeout(function () {
      statusEl.textContent += ':PLAYED_' + (video.currentTime > 0 ? 'YES' : 'NO') + ':D' + video.duration.toFixed(2);
    }, 400);
  }).catch(function (error) {
    statusEl.textContent = 'PLAY_ERR:' + error.message;
  });
}
video.addEventListener('loadeddata', onReady);
video.addEventListener('error', function () {
  statusEl.textContent = 'MEDIA_ERR:' + (video.error && video.error.code);
});
if (video.readyState >= 2) onReady();
</script></body></html>"#
                            .as_bytes()
                            .to_vec(),
                    ),
                    "/media.webm" => ("video/webm", include_bytes!("../../../corpus/media.webm").to_vec()),
                    _ => ("text/plain", b"not found".to_vec()),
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

fn wait_for_text(cdp: &mut CdpClient, session: &str, predicate: impl Fn(&str) -> bool, timeout_ms: u64) -> String {
    let started = Instant::now();
    let mut last = String::new();
    while started.elapsed() < Duration::from_millis(timeout_ms) {
        if let Ok(value) = cdp.evaluate(session, "document.getElementById('status').textContent || ''") {
            last = value.as_str().unwrap_or("").to_string();
            if predicate(&last) {
                return last;
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    last
}

#[test]
fn webgl_and_media_fixtures_pass_on_chromium() {
    if find_chromium_binary().is_none() {
        return;
    }
    let root = temp_root("media-webgl");
    let profile = root.join("profile");
    fs::create_dir_all(&profile).unwrap();
    let port = serve_fixtures();
    let mut browser = launch_browser(&profile, "headless", &[], 15_000).expect("Chromium launch failed");
    let mut cdp = CdpClient::connect(&browser.endpoint).expect("CDP connect failed");
    let (_target, session) = cdp.new_page("about:blank").unwrap();

    cdp.navigate(&session, &format!("http://127.0.0.1:{port}/webgl.html")).unwrap();
    let webgl = wait_for_text(&mut cdp, &session, |text| text.contains("WEBGL_OK") || text.contains("WEBGL_UNAVAILABLE"), 10_000);
    assert!(webgl.starts_with("WEBGL_OK:0:0,255,0,255:"), "WebGL fixture failed: {webgl}");

    cdp.navigate(&session, &format!("http://127.0.0.1:{port}/media.html")).unwrap();
    let media = wait_for_text(
        &mut cdp,
        &session,
        |text| text.contains("PLAYED_YES") || text.contains("PLAY_ERR") || text.contains("MEDIA_ERR"),
        10_000,
    );
    let diag = cdp.evaluate(&session, "JSON.stringify({ready: document.getElementById('v').readyState, network: document.getElementById('v').networkState, error: document.getElementById('v').error && document.getElementById('v').error.code, code: document.getElementById('v').error && document.getElementById('v').error.message, src: document.getElementById('v').currentSrc, scripts: document.scripts.length, body: document.body.innerText.slice(0,200), hasFn: typeof window.onReady})").unwrap_or(Value::Null);
    assert!(media.starts_with("MEDIA_METADATA:64x64:PLAYED_YES:"), "media fixture failed: {media} diagnostic: {diag:?}");

    browser.shutdown();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn lite_advertises_webgl_and_media_as_unsupported() {
    let lite = Path::new(env!("CARGO_BIN_EXE_chromatin")).with_file_name(if cfg!(windows) { "chromatin-lite.exe" } else { "chromatin-lite" });
    let output = std::process::Command::new(lite)
        .arg("manifest")
        .output()
        .unwrap();
    assert!(output.status.success());
    let manifest: Value = serde_json::from_slice(&output.stdout).unwrap();
    let js = manifest["capabilities"].as_array().unwrap().iter().find(|cap| cap["name"] == "js").unwrap();
    assert_eq!(js["constraints"]["webgl"], "unsupported");
    assert_eq!(js["constraints"]["media"], "unsupported");
    let layout = manifest["capabilities"].as_array().unwrap().iter().find(|cap| cap["name"] == "layout").unwrap();
    let elements: Vec<&str> = layout["constraints"]["unsupportedElements"].as_array().unwrap().iter().map(|value| value.as_str().unwrap()).collect();
    assert!(elements.contains(&"canvas") && elements.contains(&"video") && elements.contains(&"audio"));
}

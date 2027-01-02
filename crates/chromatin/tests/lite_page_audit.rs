use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader};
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

fn normalize_words(text: &str) -> HashSet<String> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| word.to_ascii_lowercase())
        .collect()
}

fn head(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(240).collect()
}

fn jaccard(a: &str, b: &str) -> f64 {
    let left = normalize_words(a);
    let right = normalize_words(b);
    if left.is_empty() && right.is_empty() {
        return 1.0;
    }
    let union = left.union(&right).count() as f64;
    let intersection = left.intersection(&right).count() as f64;
    if union == 0.0 { 1.0 } else { (intersection / union * 10000.0).round() / 10000.0 }
}

fn wait_chromium_ready(cdp: &mut CdpClient, session: &str, timeout_ms: u64) -> bool {
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(timeout_ms) {
        if let Ok(value) = cdp.evaluate(session, "document.readyState") {
            if value.as_str() == Some("complete") {
                return true;
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    false
}

fn lite_target(cdp: &mut CdpClient) -> Result<(String, String), String> {
    let target = cdp
        .send("Target.createTarget", json!({ "url": "about:blank" }), None)
        .map_err(|err| err.message)?["targetId"]
        .as_str()
        .ok_or_else(|| "missing target id".to_string())?
        .to_string();
    let session = cdp
        .send("Target.attachToTarget", json!({ "targetId": target, "flatten": true }), None)
        .map_err(|err| err.message)?["sessionId"]
        .as_str()
        .ok_or_else(|| "missing session id".to_string())?
        .to_string();
    cdp.send("Page.enable", json!({}), Some(&session)).map_err(|err| err.message)?;
    Ok((target, session))
}

#[test]
#[ignore]
fn audit_lite_against_chromium_on_real_pages() {
    let default_urls = "https://example.com,https://www.iana.org/help/example-domains,https://developer.mozilla.org/en-US/,https://news.ycombinator.com/,https://www.python.org/";
    let urls: Vec<String> = std::env::var("CHROMATIN_AUDIT_URLS")
        .unwrap_or_else(|_| default_urls.to_string())
        .split(',')
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .collect();
    let chromium_available = find_chromium_binary().is_some();
    let root = temp_root("page-audit");
    let profile = root.join("profile");
    fs::create_dir_all(&profile).unwrap();

    let mut lite_command = Command::new(lite_binary());
    lite_command.args(["serve", "--port", "0"]);
    if let Some(ms) = std::env::var("CHROMATIN_AUDIT_SCRIPT_TIME_MS").ok().and_then(|value| value.parse::<u64>().ok()) {
        lite_command.args(["--worker-script-time-ms", &ms.to_string()]);
    }
    let mut lite_child = ChildGuard(
        lite_command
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

    let mut browser = chromium_available.then(|| launch_browser(&profile, "headless", &[], 15_000).expect("Chromium launch failed"));

    let mut pages = Vec::new();
    let mut counts = json!({ "urls": urls.len(), "liteOpenOk": 0, "liteOpenFailed": 0, "chromiumOpenOk": 0, "chromiumOpenFailed": 0, "layoutOk": 0, "layoutUnsupported": 0, "layoutError": 0, "titleMatches": 0, "textCompared": 0 });
    let mut similarity_sum = 0.0;
    for url in &urls {
        let mut entry = json!({ "url": url });
        let mut lite_text = String::new();
        let lite_target_result = lite_target(&mut lite_cdp);
        if let Ok((target, session)) = lite_target_result {
            match lite_cdp.send("Page.navigate", json!({ "url": url }), Some(&session)) {
                Ok(_) => {
                    counts["liteOpenOk"] = json!(counts["liteOpenOk"].as_u64().unwrap_or(0) + 1);
                    entry["liteOpen"] = json!("ok");
                    match lite_cdp.send("LP.getPageInfo", json!({}), Some(&session)) {
                        Ok(info) => {
                            entry["liteTitle"] = info.get("title").cloned().unwrap_or(Value::Null);
                        }
                        Err(err) => entry["liteInfoError"] = json!(err.message),
                    }
                    match lite_cdp.send("LP.getText", json!({}), Some(&session)) {
                        Ok(text) => {
                            lite_text = text["text"].as_str().unwrap_or("").to_string();
                            entry["liteTextLength"] = json!(lite_text.len());
                            entry["liteTextHead"] = json!(head(&lite_text));
                        }
                        Err(err) => entry["liteTextError"] = json!(err.message),
                    }
                    match lite_cdp.send("LP.layout", json!({}), Some(&session)) {
                        Ok(_) => {
                            counts["layoutOk"] = json!(counts["layoutOk"].as_u64().unwrap_or(0) + 1);
                            entry["liteLayout"] = json!("ok");
                        }
                        Err(err) => {
                            if err.message.contains("unsupported_capability") {
                                counts["layoutUnsupported"] = json!(counts["layoutUnsupported"].as_u64().unwrap_or(0) + 1);
                                entry["liteLayout"] = json!("unsupported");
                            } else {
                                counts["layoutError"] = json!(counts["layoutError"].as_u64().unwrap_or(0) + 1);
                                entry["liteLayout"] = json!("error");
                            }
                            entry["liteLayoutError"] = json!(err.message.chars().take(300).collect::<String>());
                        }
                    }
                }
                Err(err) => {
                    counts["liteOpenFailed"] = json!(counts["liteOpenFailed"].as_u64().unwrap_or(0) + 1);
                    entry["liteOpen"] = json!("error");
                    entry["liteOpenError"] = json!(err.message.chars().take(300).collect::<String>());
                }
            }
            let _ = lite_cdp.send("Target.closeTarget", json!({ "targetId": target }), None);
        } else if let Err(err) = lite_target_result {
            entry["liteOpen"] = json!("error");
            entry["liteOpenError"] = json!(err);
        }

        if let Some(browser) = browser.as_mut() {
            let chromium_cdp = CdpClient::connect(&browser.endpoint);
            if let Ok(mut cdp) = chromium_cdp {
                match cdp.new_page("about:blank") {
                    Ok((target, session)) => {
                        let navigation = cdp.navigate(&session, url);
                        let ready = navigation.is_ok() && wait_chromium_ready(&mut cdp, &session, 15_000);
                        if ready {
                            counts["chromiumOpenOk"] = json!(counts["chromiumOpenOk"].as_u64().unwrap_or(0) + 1);
                            entry["chromiumOpen"] = json!("ok");
                            let chromium_text = cdp.evaluate(&session, "document.body ? document.body.innerText : ''").ok().and_then(|value| value.as_str().map(str::to_string)).unwrap_or_default();
                            let chromium_title = cdp.evaluate(&session, "document.title").ok().and_then(|value| value.as_str().map(str::to_string)).unwrap_or_default();
                            entry["chromiumTitle"] = json!(chromium_title);
                            entry["chromiumTextLength"] = json!(chromium_text.len());
                            entry["chromiumTextHead"] = json!(head(&chromium_text));
                            if entry.get("liteTitle").and_then(Value::as_str) == Some(chromium_title.as_str()) {
                                counts["titleMatches"] = json!(counts["titleMatches"].as_u64().unwrap_or(0) + 1);
                            }
                            if entry["liteOpen"] == json!("ok") {
                                let similarity = jaccard(&lite_text, &chromium_text);
                                similarity_sum += similarity;
                                counts["textCompared"] = json!(counts["textCompared"].as_u64().unwrap_or(0) + 1);
                                entry["textJaccard"] = json!(similarity);
                            }
                        } else {
                            counts["chromiumOpenFailed"] = json!(counts["chromiumOpenFailed"].as_u64().unwrap_or(0) + 1);
                            entry["chromiumOpen"] = json!("error");
                            if let Err(err) = navigation {
                                entry["chromiumError"] = json!(err.message.chars().take(300).collect::<String>());
                            }
                        }
                        let _ = cdp.send("Target.closeTarget", json!({ "targetId": target }), None);
                    }
                    Err(err) => {
                        counts["chromiumOpenFailed"] = json!(counts["chromiumOpenFailed"].as_u64().unwrap_or(0) + 1);
                        entry["chromiumOpen"] = json!("error");
                        entry["chromiumError"] = json!(err.message);
                    }
                }
            }
        } else {
            entry["chromiumOpen"] = json!("unavailable");
        }
        pages.push(entry);
    }

    let compared = counts["textCompared"].as_u64().unwrap_or(0).max(1) as f64;
    counts["meanTextJaccard"] = json!((similarity_sum / compared * 10000.0).round() / 10000.0);
    counts["chromiumAvailable"] = json!(chromium_available);
    let report = json!({
        "schemaVersion": 1,
        "generatedAt": "2027-01-02",
        "generator": "CHROMATIN_AUDIT_OUT=benchmarks/lite-page-audit.json cargo test -p chromatin --test lite_page_audit -- --ignored --test-threads=1",
        "note": "Audits lite against Chromium on real pages: lite open/text extraction/layout, Chromium open+innerText, title match, and word-set Jaccard similarity of lite vs Chromium visible text. Layout failures record lite unsupported_capability or errors.",
        "summary": counts,
        "pages": pages,
    });
    if let Ok(out) = std::env::var("CHROMATIN_AUDIT_OUT") {
        fs::write(out, serde_json::to_string_pretty(&report).unwrap() + "\n").unwrap();
    }
    eprintln!("{}", serde_json::to_string(&report).unwrap());

    if let Some(browser) = browser.as_mut() {
        browser.shutdown();
    }
    drop(lite_child);
    let _ = fs::remove_dir_all(&root);
}

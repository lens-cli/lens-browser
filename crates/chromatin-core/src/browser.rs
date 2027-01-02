use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::error::{EXIT_FAILURE, LensError};
use crate::fs_utils::ensure_private_dir;
use crate::setup::find_chromium_binary;

pub fn chromium_launch_args(chrome_dir: &Path, mode: &str, extra_args: &[String]) -> Vec<String> {
    let mut args = vec![
        "--remote-debugging-port=0".to_string(),
        format!("--user-data-dir={}", chrome_dir.display()),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--disable-background-networking".to_string(),
        "--disable-sync".to_string(),
        "--disable-translate".to_string(),
        "--metrics-recording-only".to_string(),
        "--mute-audio".to_string(),
        "--no-sandbox".to_string(),
        "--disable-gpu".to_string(),
        "--enable-unsafe-swiftshader".to_string(),
    ];
    if mode != "headed" {
        args.push("--headless=new".to_string());
    }
    args.extend(extra_args.iter().cloned());
    args.push("about:blank".to_string());
    args
}

pub struct BrowserProcess {
    pub child: Child,
    pub endpoint: String,
    pub chrome_dir: PathBuf,
}

impl BrowserProcess {
    pub fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    pub fn shutdown(&mut self) {
        if let Ok(mut cdp) = crate::cdp::CdpClient::connect(&self.endpoint) {
            let _ = cdp.send("Browser.close", serde_json::json!({}), None);
        }
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(3000) {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for BrowserProcess {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

pub fn read_devtools_endpoint(chrome_dir: &Path, timeout_ms: u64) -> Result<String, LensError> {
    let port_file = chrome_dir.join("DevToolsActivePort");
    let started = Instant::now();
    loop {
        if let Ok(raw) = fs::read_to_string(&port_file) {
            let mut lines = raw.lines().map(str::trim).filter(|line| !line.is_empty());
            if let (Some(port), Some(path)) = (lines.next(), lines.next()) {
                if port.chars().all(|ch| ch.is_ascii_digit()) && path.starts_with("/devtools/") {
                    return Ok(format!("ws://127.0.0.1:{port}{path}"));
                }
            }
        }
        if started.elapsed() >= Duration::from_millis(timeout_ms) {
            return Err(LensError::new(
                "browser_start_timeout",
                "Chromium did not publish a DevTools endpoint in time.",
                EXIT_FAILURE,
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

pub fn launch_browser(
    profile_dir: &Path,
    mode: &str,
    extra_args: &[String],
    timeout_ms: u64,
) -> Result<BrowserProcess, LensError> {
    let binary = find_chromium_binary().ok_or_else(|| {
        LensError::new(
            "chromium_not_found",
            "No Chromium/Chrome binary found. Set CHROMIUM_PATH or CHROME_PATH.",
            EXIT_FAILURE,
        )
    })?;
    let chrome_dir = profile_dir.join("chrome");
    ensure_private_dir(&chrome_dir)?;
    let _ = fs::remove_file(chrome_dir.join("DevToolsActivePort"));
    let args = chromium_launch_args(&chrome_dir, mode, extra_args);
    let child = Command::new(&binary)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| LensError::new("browser_launch_failed", format!("Could not launch Chromium: {err}"), EXIT_FAILURE))?;
    let endpoint = match read_devtools_endpoint(&chrome_dir, timeout_ms) {
        Ok(endpoint) => endpoint,
        Err(err) => {
            let mut child = child;
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
    };
    Ok(BrowserProcess {
        child,
        endpoint,
        chrome_dir,
    })
}

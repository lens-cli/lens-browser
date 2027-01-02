use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::error::{EXIT_FAILURE, EXIT_TIMEOUT, EXIT_USAGE, LensError};
use crate::fs_utils::now_rfc3339;
use crate::origins::{assert_code_submission_origin, canonical_origin, validate_verification_link, VerifiedLink};
use crate::profile_store::ProfileStore;

pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;

#[derive(Debug, Clone)]
pub struct Message {
    pub id: String,
    pub from: String,
    pub subject: String,
    pub text: String,
    pub links: Vec<String>,
    pub code: Option<String>,
}

impl Message {
    pub fn from_value(raw: &Value, fallback_id: &str) -> Self {
        let id = raw
            .get("id")
            .or_else(|| raw.get("messageId"))
            .and_then(Value::as_str)
            .unwrap_or(fallback_id)
            .to_string();
        let from = raw.get("from").and_then(Value::as_str).unwrap_or("").to_string();
        let subject = raw.get("subject").and_then(Value::as_str).unwrap_or("").to_string();
        let text = raw
            .get("text")
            .or_else(|| raw.get("body"))
            .or_else(|| raw.get("snippet"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let links: Vec<String> = match raw.get("links").and_then(Value::as_array) {
            Some(items) => items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            None => extract_urls(&text),
        };
        let code = raw.get("code").and_then(Value::as_str).map(str::to_string);
        Self {
            id,
            from,
            subject,
            text,
            links,
            code,
        }
    }
}

pub fn extract_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let rest = &text[index..];
        let found = if rest.starts_with("http://") {
            Some(0)
        } else if rest.starts_with("https://") {
            Some(0)
        } else if let Some(pos) = rest.find("http") {
            let after = &rest[pos..];
            if after.starts_with("http://") || after.starts_with("https://") {
                Some(pos)
            } else {
                None
            }
        } else {
            None
        };
        let Some(offset) = found else {
            break;
        };
        if offset > 0 {
            index += offset;
            continue;
        }
        let mut end = 0;
        for (pos, ch) in rest.char_indices() {
            if ch.is_whitespace() || matches!(ch, '"' | '\'' | '<' | '>' | ')' | ']') {
                break;
            }
            end = pos + ch.len_utf8();
        }
        let mut candidate = rest[..end].trim_end_matches(['.', ',', ';']).to_string();
        if candidate.len() > 8 {
            urls.push(std::mem::take(&mut candidate));
        }
        index += end.max(1);
    }
    urls
}

pub fn extract_code_from_text(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index + 6 <= bytes.len() {
        if bytes[index..index + 6].iter().all(u8::is_ascii_digit) {
            let before_ok = index == 0 || !bytes[index - 1].is_ascii_digit();
            let after_ok = index + 6 == bytes.len() || !bytes[index + 6].is_ascii_digit();
            if before_ok && after_ok {
                return Some(text[index..index + 6].to_string());
            }
        }
        index += 1;
    }
    None
}

pub trait MailboxProvider: Send + Sync {
    fn name(&self) -> &str;
    fn address(&self) -> Option<String>;
    fn wait_for_message(
        &self,
        from: Option<&str>,
        subject: Option<&str>,
        timeout_ms: u64,
    ) -> Result<Message, LensError>;
    fn extract_code(&self, message: &Message) -> Option<String> {
        message.code.clone().or_else(|| extract_code_from_text(&message.text))
    }
}

fn timeout_error(provider: &str, address: Option<String>, message: &str) -> LensError {
    LensError::new("mailbox_timeout", message, EXIT_TIMEOUT).with_details(json!({
        "provider": provider,
        "address": address,
        "state": { "checkedAt": now_rfc3339(), "messageCount": 0 },
    }))
}

fn flatten_message_list(parsed: &Value) -> Vec<Value> {
    if let Some(items) = parsed.as_array() {
        return items.clone();
    }
    if let Some(items) = parsed.get("messages").and_then(Value::as_array) {
        return items.clone();
    }
    if let Some(items) = parsed.get("data").and_then(Value::as_array) {
        return items.clone();
    }
    if let Some(message) = parsed.get("message") {
        if message.is_object() {
            return vec![message.clone()];
        }
    }
    if parsed.get("id").is_some() || parsed.get("text").is_some() || parsed.get("body").is_some() {
        return vec![parsed.clone()];
    }
    Vec::new()
}

pub struct LensMailCliProvider {
    pub profile: Option<String>,
    pub prefix: String,
    pub ttl: String,
    pub address: Option<String>,
    pub runner: Option<Box<dyn Fn(&[String]) -> Result<String, String> + Send + Sync>>,
}

impl LensMailCliProvider {
    pub fn new(profile: Option<String>, prefix: &str, ttl: &str, address: Option<String>) -> Self {
        Self {
            profile,
            prefix: prefix.to_string(),
            ttl: ttl.to_string(),
            address,
            runner: None,
        }
    }

    pub fn with_runner(
        address: Option<String>,
        runner: Box<dyn Fn(&[String]) -> Result<String, String> + Send + Sync>,
    ) -> Self {
        Self {
            profile: None,
            prefix: "agent".to_string(),
            ttl: "15m".to_string(),
            address,
            runner: Some(runner),
        }
    }

    fn run(&self, args: &[String]) -> Result<Value, LensError> {
        let stdout = if let Some(runner) = &self.runner {
            runner(args).map_err(|err| LensError::new("mailbox_provider_error", err, EXIT_FAILURE))?
        } else {
            let mut command = Command::new("lens-mail");
            command.arg("--json");
            if let Some(profile) = &self.profile {
                command.args(["--as", profile]);
            }
            command.args(args);
            let output = command
                .output()
                .map_err(|err| LensError::new("mailbox_provider_error", format!("lens-mail failed: {err}"), EXIT_FAILURE))?;
            if !output.status.success() {
                return Err(LensError::new(
                    "mailbox_provider_error",
                    format!("lens-mail exited with {}: {}", output.status, String::from_utf8_lossy(&output.stderr).trim()),
                    EXIT_FAILURE,
                ));
            }
            String::from_utf8_lossy(&output.stdout).to_string()
        };
        serde_json::from_str(stdout.trim())
            .map_err(|err| LensError::new("mailbox_provider_error", format!("Invalid lens-mail JSON: {err}"), EXIT_FAILURE))
    }

    pub fn provision(&mut self) -> Result<String, LensError> {
        if let Some(address) = &self.address {
            return Ok(address.clone());
        }
        let parsed = self.run(&[
            "temp".to_string(),
            "--name".to_string(),
            self.prefix.clone(),
            "--ttl".to_string(),
            self.ttl.clone(),
        ])?;
        let address = parsed
            .get("address")
            .or_else(|| parsed.get("mailbox"))
            .or_else(|| parsed.get("data").and_then(|data| data.get("address")))
            .and_then(Value::as_str)
            .ok_or_else(|| LensError::new("mailbox_provision_failed", "Lens Mail did not return a mailbox address.", EXIT_FAILURE))?
            .to_string();
        self.address = Some(address.clone());
        Ok(address)
    }
}

impl MailboxProvider for LensMailCliProvider {
    fn name(&self) -> &str {
        "lens-mail"
    }

    fn address(&self) -> Option<String> {
        self.address.clone()
    }

    fn wait_for_message(
        &self,
        from: Option<&str>,
        subject: Option<&str>,
        timeout_ms: u64,
    ) -> Result<Message, LensError> {
        let timeout_secs = timeout_ms.div_ceil(1000).max(1).to_string();
        let mut args = vec!["wait".to_string()];
        if let Some(value) = from {
            args.push("--from".to_string());
            args.push(value.to_string());
        }
        if let Some(value) = subject {
            args.push("--subject".to_string());
            args.push(value.to_string());
        }
        args.push("--timeout".to_string());
        args.push(timeout_secs);
        let parsed = self.run(&args)?;
        let list = flatten_message_list(&parsed);
        match list.first() {
            Some(item) => Ok(Message::from_value(item, "lens-mail-message")),
            None => Err(timeout_error(
                self.name(),
                self.address.clone(),
                "No verification message arrived before the timeout.",
            )),
        }
    }
}

pub struct DirectoryMailboxProvider {
    pub dir: PathBuf,
    pub address: String,
    pub poll_interval_ms: u64,
}

impl DirectoryMailboxProvider {
    pub fn new(dir: PathBuf, address: &str, poll_interval_ms: u64) -> Self {
        Self {
            dir,
            address: address.to_string(),
            poll_interval_ms,
        }
    }

    fn list_messages(&self) -> Vec<Message> {
        let mut messages = Vec::new();
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return messages;
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
            .collect();
        paths.sort();
        for path in paths {
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let id = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("message");
            messages.push(Message::from_value(&parsed, id));
        }
        messages
    }
}

impl MailboxProvider for DirectoryMailboxProvider {
    fn name(&self) -> &str {
        "directory-forwarding"
    }

    fn address(&self) -> Option<String> {
        Some(self.address.clone())
    }

    fn wait_for_message(
        &self,
        from: Option<&str>,
        subject: Option<&str>,
        timeout_ms: u64,
    ) -> Result<Message, LensError> {
        let started = Instant::now();
        loop {
            let messages = self.list_messages();
            let matched = messages.into_iter().find(|message| {
                let from_ok = from.map(|value| message.from.contains(value)).unwrap_or(true);
                let subject_ok = subject
                    .map(|value| message.subject.to_lowercase().contains(&value.to_lowercase()))
                    .unwrap_or(true);
                from_ok && subject_ok
            });
            if let Some(message) = matched {
                return Ok(message);
            }
            if started.elapsed() >= Duration::from_millis(timeout_ms) {
                return Err(timeout_error(
                    self.name(),
                    Some(self.address.clone()),
                    "No verification message arrived before the timeout.",
                ));
            }
            let sleep_ms = self.poll_interval_ms.min(timeout_ms.max(1));
            std::thread::sleep(Duration::from_millis(sleep_ms.max(1)));
        }
    }
}

pub struct ManualMailboxProvider<F> {
    pub address: String,
    pub fetch_message: F,
}

impl<F> ManualMailboxProvider<F>
where
    F: Fn(u64) -> Result<Value, String> + Send + Sync,
{
    pub fn new(address: &str, fetch_message: F) -> Self {
        Self {
            address: address.to_string(),
            fetch_message,
        }
    }
}

impl<F> MailboxProvider for ManualMailboxProvider<F>
where
    F: Fn(u64) -> Result<Value, String> + Send + Sync,
{
    fn name(&self) -> &str {
        "manual-handoff"
    }

    fn address(&self) -> Option<String> {
        Some(self.address.clone())
    }

    fn wait_for_message(
        &self,
        _from: Option<&str>,
        _subject: Option<&str>,
        timeout_ms: u64,
    ) -> Result<Message, LensError> {
        match (self.fetch_message)(timeout_ms) {
            Ok(value) => Ok(Message::from_value(&value, "manual-message")),
            Err(message) => Err(timeout_error(
                self.name(),
                Some(self.address.clone()),
                &format!("Manual handoff failed: {message}"),
            )),
        }
    }
}

pub fn pair_mailbox(
    store: &ProfileStore,
    profile_name: &str,
    provider_name: &str,
    address: Option<&str>,
) -> Result<Value, LensError> {
    let mut profile = store.get(profile_name)?;
    let Some(address) = address else {
        return Err(LensError::new(
            "invalid_mailbox",
            "Mailbox pairing requires a provider address.",
            EXIT_USAGE,
        ));
    };
    if address.is_empty() {
        return Err(LensError::new(
            "invalid_mailbox",
            "Mailbox pairing requires a provider address.",
            EXIT_USAGE,
        ));
    }
    profile.mailbox = Some(json!({ "provider": provider_name, "address": address }));
    crate::fs_utils::write_json_atomic(&store.file_for(profile_name)?, &profile)?;
    Ok(json!({
        "profile": profile_name,
        "mailbox": { "provider": provider_name, "address": address },
    }))
}

pub fn verification_code_from_message(
    provider: &dyn MailboxProvider,
    message: &Message,
) -> Result<String, LensError> {
    provider.extract_code(message).ok_or_else(|| {
        LensError::new(
            "verification_code_missing",
            "No verification code was found in the message.",
            EXIT_FAILURE,
        )
        .with_details(json!({ "messageId": message.id }))
    })
}

pub fn verification_link_from_message<F>(
    message: &Message,
    expected_origin: &str,
    follow_redirect: F,
) -> Result<VerifiedLink, LensError>
where
    F: Fn(&str) -> Option<String> + Copy,
{
    let candidates: Vec<String> = if !message.links.is_empty() {
        message.links.clone()
    } else {
        extract_urls(&message.text)
    };
    if candidates.is_empty() {
        return Err(LensError::new(
            "verification_link_missing",
            "No link was found in the message.",
            EXIT_FAILURE,
        )
        .with_details(json!({ "messageId": message.id })));
    }
    let mut failures = Vec::new();
    for candidate in &candidates {
        match validate_verification_link(candidate, expected_origin, follow_redirect, 5) {
            Ok(link) => return Ok(link),
            Err(err) => {
                failures.push(json!({
                    "url": candidate,
                    "reason": err.details.as_ref().and_then(|value| value.get("reason")).and_then(Value::as_str).unwrap_or(&err.code),
                }));
            }
        }
    }
    Err(LensError::new(
        "untrusted_verification_link",
        "No verification link in the message passed origin validation.",
        EXIT_FAILURE,
    )
    .with_details(json!({
        "failures": failures,
        "expectedOrigin": canonical_origin(expected_origin)?,
    })))
}

pub fn complete_email_verification<F>(
    provider: &dyn MailboxProvider,
    expected_origin: &str,
    from: Option<&str>,
    subject: Option<&str>,
    timeout_ms: u64,
    page_url: &str,
    submit: F,
) -> Result<Value, LensError>
where
    F: FnOnce(&str, &str) -> Result<(), LensError>,
{
    let message = provider.wait_for_message(from, subject, timeout_ms).map_err(|err| {
        if err.code == "mailbox_timeout" {
            err
        } else {
            timeout_error(provider.name(), provider.address(), &format!("Mailbox wait failed: {}", err.message))
        }
    })?;
    let code = verification_code_from_message(provider, &message)?;
    let origin = assert_code_submission_origin(page_url, expected_origin)?;
    submit(&code, page_url)?;
    Ok(json!({
        "messageId": message.id,
        "code": code,
        "origin": origin,
    }))
}

pub fn mailbox_dir_for_test(root: &Path) -> PathBuf {
    root.join("drops")
}

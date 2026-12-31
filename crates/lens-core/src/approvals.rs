use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use url::Url;

use crate::error::{EXIT_FAILURE, LensError};
use crate::fs_utils::now_rfc3339;

const HOST_CHANNELS: &[&str] = &["host_cli", "host_dashboard", "operator_tty"];
const DEFAULT_TTL_MS: u64 = 60_000;

fn epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn normalize_action(action: &str) -> Result<String, LensError> {
    let trimmed = action.trim();
    if trimmed.is_empty() {
        return Err(LensError::usage("invalid_approval", "Approval action is required."));
    }
    Ok(trimmed.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" "))
}

fn normalize_origin(origin: &str) -> Result<String, LensError> {
    let url = Url::parse(origin)
        .map_err(|_| LensError::usage("invalid_approval", format!("Invalid origin: {origin}")))?;
    if url.scheme() != "https" && url.scheme() != "http" {
        return Err(LensError::usage(
            "invalid_approval",
            "Origin must be http(s).",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(LensError::usage(
            "invalid_approval",
            "Origin must not include credentials.",
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| LensError::usage("invalid_approval", "Origin host is required."))?
        .to_lowercase();
    let default_port = if url.scheme() == "https" { 443 } else { 80 };
    let port = match url.port() {
        Some(value) if value != default_port => format!(":{value}"),
        _ => String::new(),
    };
    Ok(format!("{}://{host}{port}", url.scheme()))
}

fn normalize_text(value: &str, field: &str) -> Result<String, LensError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(LensError::usage(
            "invalid_approval",
            format!("Approval {field} is required."),
        ));
    }
    Ok(trimmed.to_string())
}

#[derive(Debug, Clone)]
struct Descriptor {
    action: String,
    origin: String,
    session_id: String,
    resource: Option<String>,
}

fn normalize_descriptor(
    action: &str,
    origin: &str,
    session_id: &str,
    resource: Option<&str>,
) -> Result<Descriptor, LensError> {
    Ok(Descriptor {
        action: normalize_action(action)?,
        origin: normalize_origin(origin)?,
        session_id: normalize_text(session_id, "sessionId")?,
        resource: match resource {
            Some(value) => Some(normalize_text(value, "resource")?),
            None => None,
        },
    })
}

#[derive(Debug, Clone)]
struct ApprovalRecord {
    descriptor: Descriptor,
    expires_at_ms: u64,
    used_at_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct IssuedApproval {
    pub token: String,
    pub action: String,
    pub origin: String,
    pub session_id: String,
    pub resource: Option<String>,
    pub issued_at: String,
    pub expires_at: String,
}

#[derive(Debug, Clone)]
pub struct ApprovalDecision {
    pub allowed: bool,
    pub reason: String,
}

pub struct ApprovalManager {
    pub ttl_ms: u64,
    pub max_ttl_ms: u64,
    pub now_ms_override: Option<u64>,
    tokens: HashMap<String, ApprovalRecord>,
    pub decisions: Vec<Value>,
}

impl Default for ApprovalManager {
    fn default() -> Self {
        Self::new(DEFAULT_TTL_MS)
    }
}

impl ApprovalManager {
    pub fn new(ttl_ms: u64) -> Self {
        Self {
            ttl_ms: ttl_ms.min(DEFAULT_TTL_MS),
            max_ttl_ms: DEFAULT_TTL_MS,
            now_ms_override: None,
            tokens: HashMap::new(),
            decisions: Vec::new(),
        }
    }

    fn now(&self) -> u64 {
        self.now_ms_override.unwrap_or_else(epoch_ms)
    }

    pub fn issue(
        &mut self,
        host_channel: Option<&str>,
        action: &str,
        origin: &str,
        session_id: &str,
        resource: Option<&str>,
        ttl_ms: Option<u64>,
    ) -> Result<IssuedApproval, LensError> {
        let Some(channel) = host_channel else {
            return Err(LensError::new(
                "approval_source_forbidden",
                "Approval tokens may only be minted by a host-mediated operator channel.",
                EXIT_FAILURE,
            ));
        };
        if !HOST_CHANNELS.contains(&channel) {
            return Err(LensError::new(
                "approval_source_forbidden",
                "Approval tokens may only be minted by a host-mediated operator channel.",
                EXIT_FAILURE,
            ));
        }
        let descriptor = normalize_descriptor(action, origin, session_id, resource)?;
        let ttl = ttl_ms.unwrap_or(self.ttl_ms).min(self.max_ttl_ms);
        let bytes: [u8; 24] = rand::random();
        let token = format!(
            "apr_{}",
            bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>()
        );
        let now = self.now();
        let issued_at = now_rfc3339();
        let expires_ts = time::OffsetDateTime::from_unix_timestamp_nanos(
            ((now + ttl) as i128) * 1_000_000,
        )
        .ok()
        .and_then(|value| {
            value
                .format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_else(|| issued_at.clone());
        let record = ApprovalRecord {
            descriptor: descriptor.clone(),
            expires_at_ms: now + ttl,
            used_at_ms: None,
        };
        self.tokens.insert(token.clone(), record);
        Ok(IssuedApproval {
            token,
            action: descriptor.action,
            origin: descriptor.origin,
            session_id: descriptor.session_id,
            resource: descriptor.resource,
            issued_at,
            expires_at: expires_ts,
        })
    }

    fn decide(&mut self, allowed: bool, reason: &str, action: Option<&str>, session_id: Option<&str>) -> ApprovalDecision {
        self.decisions.push(json!({
            "allowed": allowed,
            "reason": reason,
            "action": action,
            "sessionId": session_id,
            "timestamp": now_rfc3339(),
        }));
        ApprovalDecision {
            allowed,
            reason: reason.to_string(),
        }
    }

    pub fn verify(
        &mut self,
        token: Option<&str>,
        action: &str,
        origin: &str,
        session_id: &str,
        resource: Option<&str>,
    ) -> ApprovalDecision {
        let now = self.now();
        let token = token.unwrap_or("");
        if !token.starts_with("apr_") {
            return self.decide(false, "invalid_token", Some(action), Some(session_id));
        }
        let Some(record) = self.tokens.get(token).cloned() else {
            return self.decide(false, "unknown_token", Some(action), Some(session_id));
        };
        if record.used_at_ms.is_some() {
            return self.decide(false, "already_used", Some(action), Some(session_id));
        }
        if record.expires_at_ms <= now {
            return self.decide(false, "expired", Some(action), Some(session_id));
        }
        let presented = match normalize_descriptor(action, origin, session_id, resource) {
            Ok(value) => value,
            Err(_) => return self.decide(false, "invalid_descriptor", Some(action), Some(session_id)),
        };
        if presented.action != record.descriptor.action
            || presented.origin != record.descriptor.origin
            || presented.session_id != record.descriptor.session_id
            || presented.resource != record.descriptor.resource
        {
            return self.decide(false, "descriptor_mismatch", Some(action), Some(session_id));
        }
        if let Some(stored) = self.tokens.get_mut(token) {
            stored.used_at_ms = Some(now);
        }
        self.decide(true, "approved", Some(action), Some(session_id))
    }
}

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::error::{EXIT_FAILURE, LensError};
use crate::fs_utils::now_rfc3339;

pub const ACTIONS: &[&str] = &[
    "profile.select",
    "profile.create",
    "profile.delete",
    "profile.export",
    "session.control",
    "vault.read",
    "vault.write",
    "mailbox.read",
    "mailbox.pair",
    "handoff",
    "plugin.load",
];

fn is_valid_action(action: &str) -> bool {
    ACTIONS.contains(&action)
}

fn epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
pub struct Grant {
    pub id: String,
    pub agent_id: String,
    pub action: String,
    pub resource_type: String,
    pub resource_id: String,
    pub granted_by: String,
    pub created_at_ms: u64,
    pub expires_at_ms: Option<u64>,
    pub revoked_at_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct Resource {
    pub resource_type: String,
    pub id: String,
    pub owner_agent_id: Option<String>,
    pub profile_id: Option<String>,
}

impl Resource {
    pub fn new(resource_type: &str, id: &str, owner_agent_id: Option<&str>) -> Self {
        Self {
            resource_type: resource_type.to_string(),
            id: id.to_string(),
            owner_agent_id: owner_agent_id.map(str::to_string),
            profile_id: None,
        }
    }

    pub fn with_profile(mut self, profile_id: &str) -> Self {
        self.profile_id = Some(profile_id.to_string());
        self
    }
}

#[derive(Debug, Clone)]
pub struct Decision {
    pub allowed: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct AuthorizationPolicy {
    pub grants: HashMap<String, Grant>,
    pub decisions: Vec<Value>,
    pub now_ms_override: Option<u64>,
}

impl AuthorizationPolicy {
    pub fn new() -> Self {
        Self::default()
    }

    fn now(&self) -> u64 {
        self.now_ms_override.unwrap_or_else(epoch_ms)
    }

    pub fn grant(
        &mut self,
        agent_id: &str,
        action: &str,
        resource_type: &str,
        resource_id: &str,
        granted_by: Option<&str>,
        ttl_ms: Option<u64>,
    ) -> Result<Grant, LensError> {
        if agent_id.is_empty() {
            return Err(LensError::usage("invalid_grant", "Grant requires an agentId."));
        }
        if !is_valid_action(action) {
            return Err(LensError::usage(
                "invalid_grant",
                format!("Unknown action: {action}"),
            ));
        }
        if resource_type.is_empty() || resource_id.is_empty() {
            return Err(LensError::usage(
                "invalid_grant",
                "Grant requires resourceType and resourceId.",
            ));
        }
        let bytes: [u8; 8] = rand::random();
        let id = format!(
            "gr_{}",
            bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>()
        );
        let now = self.now();
        let grant = Grant {
            id: id.clone(),
            agent_id: agent_id.to_string(),
            action: action.to_string(),
            resource_type: resource_type.to_string(),
            resource_id: resource_id.to_string(),
            granted_by: granted_by.unwrap_or("operator").to_string(),
            created_at_ms: now,
            expires_at_ms: ttl_ms.map(|ttl| now + ttl),
            revoked_at_ms: None,
        };
        self.grants.insert(id, grant.clone());
        Ok(grant)
    }

    pub fn revoke(&mut self, grant_id: &str) -> Result<Grant, LensError> {
        let now = self.now();
        let grant = self.grants.get_mut(grant_id).ok_or_else(|| {
            LensError::new("grant_not_found", format!("Grant \"{grant_id}\" not found."), EXIT_FAILURE)
        })?;
        grant.revoked_at_ms = Some(now);
        Ok(grant.clone())
    }

    fn grant_active(&self, grant: &Grant, now: u64) -> bool {
        if grant.revoked_at_ms.is_some() {
            return false;
        }
        if let Some(expires) = grant.expires_at_ms {
            if expires <= now {
                return false;
            }
        }
        true
    }

    fn log(&mut self, decision: &Decision, agent_id: Option<&str>, action: &str, resource: Option<&Resource>, now: u64) {
        self.decisions.push(json!({
            "agentId": agent_id,
            "action": action,
            "resourceType": resource.map(|item| item.resource_type.clone()),
            "resourceId": resource.map(|item| item.id.clone()),
            "allowed": decision.allowed,
            "reason": decision.reason,
            "grantId": Value::Null,
            "timestamp": now_rfc3339(),
            "timestampMs": now,
        }));
    }

    pub fn authorize(
        &mut self,
        agent_id: Option<&str>,
        action: &str,
        resource: Option<&Resource>,
    ) -> Decision {
        let now = self.now();
        let mut decision = Decision {
            allowed: false,
            reason: "no_grant".to_string(),
        };
        let Some(agent_id) = agent_id else {
            decision.reason = "missing_identity".to_string();
            self.log(&decision, None, action, resource, now);
            return decision;
        };
        if !is_valid_action(action) {
            decision.reason = "unknown_action".to_string();
            self.log(&decision, Some(agent_id), action, resource, now);
            return decision;
        }
        let Some(resource) = resource else {
            decision.reason = "invalid_resource".to_string();
            self.log(&decision, Some(agent_id), action, None, now);
            return decision;
        };
        if resource.resource_type.is_empty() || resource.id.is_empty() {
            decision.reason = "invalid_resource".to_string();
            self.log(&decision, Some(agent_id), action, Some(resource), now);
            return decision;
        }
        if resource.owner_agent_id.as_deref() == Some(agent_id) {
            decision.allowed = true;
            decision.reason = "owner".to_string();
            self.log(&decision, Some(agent_id), action, Some(resource), now);
            return decision;
        }
        let mut keys = vec![(resource.resource_type.as_str(), resource.id.as_str())];
        if resource.resource_type == "session" {
            if let Some(profile_id) = &resource.profile_id {
                keys.push(("profile", profile_id.as_str()));
            }
        }
        for grant in self.grants.values() {
            if !self.grant_active(grant, now) {
                continue;
            }
            if grant.agent_id != agent_id || grant.action != action {
                continue;
            }
            if keys
                .iter()
                .any(|(kind, id)| grant.resource_type == *kind && grant.resource_id == *id)
            {
                decision.allowed = true;
                decision.reason = "grant".to_string();
                self.log(&decision, Some(agent_id), action, Some(resource), now);
                return decision;
            }
        }
        self.log(&decision, Some(agent_id), action, Some(resource), now);
        decision
    }

    pub fn require(
        &mut self,
        agent_id: Option<&str>,
        action: &str,
        resource: &Resource,
    ) -> Result<Decision, LensError> {
        let decision = self.authorize(agent_id, action, Some(resource));
        if !decision.allowed {
            return Err(LensError::new(
                "unauthorized",
                format!(
                    "Agent is not authorized for {action} on {} \"{}\".",
                    resource.resource_type, resource.id
                ),
                EXIT_FAILURE,
            )
            .with_details(json!({
                "action": action,
                "resourceType": resource.resource_type,
                "resourceId": resource.id,
                "reason": decision.reason,
            })));
        }
        Ok(decision)
    }
}

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{EXIT_FAILURE, LensError};
use crate::fs_utils::{ensure_private_dir, now_rfc3339, read_json_if_exists, write_json_atomic};
use crate::paths::chromatin_home;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn token_hash(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentIdentity {
    pub agent_id: String,
    pub label: String,
    #[serde(default)]
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssuedAgent {
    pub agent_id: String,
    pub token: String,
    pub label: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredIdentity {
    #[serde(default = "default_schema")]
    schema_version: u32,
    agent_id: String,
    label: String,
    token_hash: String,
    created_at: String,
}

fn default_schema() -> u32 {
    1
}

#[derive(Debug, Clone)]
pub struct AgentIdentityStore {
    pub root: PathBuf,
}

impl Default for AgentIdentityStore {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentIdentityStore {
    pub fn new() -> Self {
        Self::with_root(chromatin_home().join("agents"))
    }

    pub fn with_root(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn file_for(&self, agent_id: &str) -> PathBuf {
        self.root.join(format!("{agent_id}.json"))
    }

    pub fn issue(&self, label: &str) -> Result<IssuedAgent, LensError> {
        let agent_bytes: [u8; 8] = rand::random();
        let token_bytes: [u8; 32] = rand::random();
        let agent_id = format!("ag_{}", hex(&agent_bytes));
        let token = format!("agt_{}", hex(&token_bytes));
        ensure_private_dir(&self.root)?;
        let created_at = now_rfc3339();
        let record = StoredIdentity {
            schema_version: 1,
            agent_id: agent_id.clone(),
            label: label.to_string(),
            token_hash: token_hash(&token),
            created_at: created_at.clone(),
        };
        write_json_atomic(&self.file_for(&agent_id), &record)?;
        Ok(IssuedAgent {
            agent_id,
            token,
            label: label.to_string(),
            created_at,
        })
    }

    pub fn authenticate(&self, token: &str) -> Result<Option<AgentIdentity>, LensError> {
        if !token.starts_with("agt_") {
            return Ok(None);
        }
        let expected = token_hash(token);
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Some(record) = read_json_if_exists::<StoredIdentity>(&path)? else {
                continue;
            };
            if constant_time_eq(expected.as_bytes(), record.token_hash.as_bytes()) {
                return Ok(Some(AgentIdentity {
                    agent_id: record.agent_id,
                    label: record.label,
                    created_at: record.created_at,
                }));
            }
        }
        Ok(None)
    }

    pub fn list(&self) -> Result<Vec<AgentIdentity>, LensError> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };
        let mut agents = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            if let Some(record) = read_json_if_exists::<StoredIdentity>(&path)? {
                agents.push(AgentIdentity {
                    agent_id: record.agent_id,
                    label: record.label,
                    created_at: record.created_at,
                });
            }
        }
        Ok(agents)
    }

    pub fn require_token(&self, token: Option<&str>) -> Result<AgentIdentity, LensError> {
        let Some(token) = token else {
            return Err(LensError::new(
                "unauthenticated",
                "Agent identity token is required.",
                EXIT_FAILURE,
            ));
        };
        match self.authenticate(token)? {
            Some(identity) => Ok(identity),
            None => Err(LensError::new(
                "unauthenticated",
                "Unknown agent identity token.",
                EXIT_FAILURE,
            )),
        }
    }
}

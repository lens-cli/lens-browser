use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::LensError;
use crate::fs_utils::{
    ensure_private_dir, now_rfc3339, path_exists, read_json_if_exists, remove_path, write_json_atomic,
};
use crate::names::validate_session_id;
use crate::paths::sessions_root;
use crate::profile_lock::ProfileLock;
use crate::profile_store::ProfileStore;

pub const SESSION_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRecord {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub id: String,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub ephemeral: bool,
    #[serde(default)]
    pub owner_agent_id: Option<String>,
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub last_used_at: Option<String>,
    #[serde(default)]
    pub last_started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
}

fn default_schema_version() -> u32 {
    SESSION_SCHEMA_VERSION
}

fn default_mode() -> String {
    "headless".to_string()
}

fn validate_mode(mode: &str) -> Result<String, LensError> {
    if mode == "headless" || mode == "headed" {
        Ok(mode.to_string())
    } else {
        Err(LensError::usage(
            "invalid_mode",
            "Mode must be \"headless\" or \"headed\".",
        ))
    }
}

fn new_session_id() -> String {
    let bytes: [u8; 6] = rand::random();
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("s_{hex}")
}

struct ActiveSession {
    _lock: ProfileLock,
    mode: String,
    started_at: String,
}

pub struct SessionStore {
    pub root: PathBuf,
    pub profiles: ProfileStore,
    active: Mutex<HashMap<String, ActiveSession>>,
}

impl SessionStore {
    pub fn new() -> Self {
        Self::with_store(sessions_root(), ProfileStore::new())
    }

    pub fn with_store(root: PathBuf, profiles: ProfileStore) -> Self {
        Self {
            root,
            profiles,
            active: Mutex::new(HashMap::new()),
        }
    }

    pub fn dir_for(&self, id: &str) -> Result<PathBuf, LensError> {
        validate_session_id(id)?;
        Ok(self.root.join(id))
    }

    pub fn file_for(&self, id: &str) -> Result<PathBuf, LensError> {
        Ok(self.dir_for(id)?.join("session.json"))
    }

    pub fn state_file_for(&self, id: &str) -> Result<PathBuf, LensError> {
        Ok(self.dir_for(id)?.join("state.json"))
    }

    pub fn create_with_owner(
        &self,
        profile: Option<&str>,
        ephemeral: bool,
        mode: &str,
        owner_agent_id: Option<&str>,
    ) -> Result<SessionRecord, LensError> {
        self.create_with_engine(profile, ephemeral, mode, owner_agent_id, None)
    }

    pub fn create_with_engine(
        &self,
        profile: Option<&str>,
        ephemeral: bool,
        mode: &str,
        owner_agent_id: Option<&str>,
        engine: Option<&str>,
    ) -> Result<SessionRecord, LensError> {
        let mode = validate_mode(mode)?;
        let engine = match engine {
            None | Some("auto") => None,
            Some("lite") => {
                if !ephemeral {
                    return Err(LensError::usage(
                        "invalid_session",
                        "The lite engine is anonymous; use --ephemeral with --engine lite.",
                    ));
                }
                Some("lite".to_string())
            }
            Some("chromium") => Some("chromium".to_string()),
            Some(other) => {
                return Err(LensError::usage(
                    "unsupported_engine",
                    format!("Unknown engine \"{other}\". Use auto, lite, or chromium."),
                ));
            }
        };
        if ephemeral && profile.is_some() {
            return Err(LensError::usage(
                "invalid_session",
                "An ephemeral session cannot be bound to a profile.",
            ));
        }
        if !ephemeral && profile.is_none() {
            return Err(LensError::usage(
                "invalid_session",
                "session.create needs --profile <name> or --ephemeral.",
            ));
        }
        if let Some(profile_name) = profile {
            self.profiles.get(profile_name)?;
        }
        let id = new_session_id();
        let dir = self.dir_for(&id)?;
        ensure_private_dir(&self.root)?;
        fs::create_dir(&dir)?;
        ensure_private_dir(&dir)?;
        if ephemeral {
            ensure_private_dir(&dir.join("ephemeral"))?;
        }
        let record = SessionRecord {
            schema_version: SESSION_SCHEMA_VERSION,
            id: id.clone(),
            profile: if ephemeral {
                None
            } else {
                profile.map(str::to_string)
            },
            ephemeral,
            owner_agent_id: owner_agent_id.map(str::to_string),
            mode,
            created_at: now_rfc3339(),
            last_used_at: None,
            last_started_at: None,
            engine,
        };
        write_json_atomic(&self.file_for(&id)?, &record)?;
        Ok(record)
    }

    pub fn create(
        &self,
        profile: Option<&str>,
        ephemeral: bool,
        mode: &str,
    ) -> Result<SessionRecord, LensError> {
        self.create_with_owner(profile, ephemeral, mode, None)
    }

    pub fn get(&self, id: &str) -> Result<SessionRecord, LensError> {
        validate_session_id(id)?;
        match read_json_if_exists::<SessionRecord>(&self.file_for(id)?)? {
            Some(record) => Ok(record),
            None => Err(LensError::failure(
                "session_not_found",
                format!("Session \"{id}\" not found."),
            )),
        }
    }

    pub fn list(&self) -> Result<Vec<SessionRecord>, LensError> {
        let mut ids = Vec::new();
        match fs::read_dir(&self.root) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                        if let Some(name) = entry.file_name().to_str() {
                            if validate_session_id(name).is_ok() {
                                ids.push(name.to_string());
                            }
                        }
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        let mut sessions = Vec::new();
        for id in ids {
            if let Some(record) = read_json_if_exists::<SessionRecord>(&self.file_for(&id)?)? {
                sessions.push(record);
            }
        }
        sessions.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        Ok(sessions)
    }

    pub fn show(&self, id: &str) -> Result<Value, LensError> {
        let record = self.get(id)?;
        let active = self.active.lock().unwrap();
        let entry = active.get(id);
        Ok(json!({
            "session": record,
            "running": entry.is_some(),
            "active": entry.map(|item| json!({ "mode": item.mode, "startedAt": item.started_at })),
        }))
    }

    pub fn storage_dir_for(&self, id: &str) -> Result<PathBuf, LensError> {
        let record = self.get(id)?;
        if record.ephemeral {
            Ok(self.dir_for(id)?.join("ephemeral"))
        } else {
            let profile = record.profile.clone().unwrap_or_default();
            self.profiles.dir_for(&profile)
        }
    }

    fn lock_target_for(&self, record: &SessionRecord) -> Result<PathBuf, LensError> {
        if record.ephemeral {
            self.dir_for(&record.id)
        } else {
            self.profiles.dir_for(record.profile.as_deref().unwrap_or_default())
        }
    }

    pub fn start(&self, id: &str, mode: Option<&str>) -> Result<Value, LensError> {
        let mut record = self.get(id)?;
        let chosen = match mode {
            Some(value) => validate_mode(value)?,
            None => record.mode.clone(),
        };
        let mut active = self.active.lock().unwrap();
        if let Some(existing) = active.get(id) {
            if existing.mode != chosen {
                return Err(LensError::failure(
                    "session_mode_conflict",
                    format!("Session \"{id}\" is already running in {} mode.", existing.mode),
                ));
            }
            let existing_mode = existing.mode.clone();
            let started_at = existing.started_at.clone();
            drop(active);
            return Ok(json!({
                "sessionId": id,
                "mode": existing_mode,
                "running": true,
                "alreadyRunning": true,
                "startedAt": started_at,
            }));
        }
        let lock_target = self.lock_target_for(&record)?;
        let holder = json!({
            "pid": std::process::id(),
            "sessionId": id,
            "mode": chosen,
            "profile": record.profile,
            "startedAt": now_rfc3339(),
        });
        let lock = ProfileLock::acquire(&lock_target, holder)?;
        let started_at = now_rfc3339();
        active.insert(
            id.to_string(),
            ActiveSession {
                _lock: lock,
                mode: chosen.clone(),
                started_at: started_at.clone(),
            },
        );
        drop(active);
        record.last_started_at = Some(started_at.clone());
        record.last_used_at = Some(started_at);
        write_json_atomic(&self.file_for(id)?, &record)?;
        Ok(json!({
            "sessionId": id,
            "mode": chosen,
            "running": true,
            "alreadyRunning": false,
        }))
    }

    pub fn stop(&self, id: &str, save_state: Option<Value>) -> Result<Value, LensError> {
        let mut record = self.get(id)?;
        let removed = {
            let mut active = self.active.lock().unwrap();
            active.remove(id)
        };
        let Some(active) = removed else {
            return Ok(json!({ "sessionId": id, "running": false, "alreadyStopped": true }));
        };
        if let Some(state) = save_state {
            self.save_state(id, &state)?;
        }
        drop(active);
        record.last_used_at = Some(now_rfc3339());
        write_json_atomic(&self.file_for(id)?, &record)?;
        Ok(json!({ "sessionId": id, "running": false, "alreadyStopped": false }))
    }

    pub fn save_state(&self, id: &str, state: &Value) -> Result<Value, LensError> {
        self.get(id)?;
        let file = self.state_file_for(id)?;
        write_json_atomic(&file, state)?;
        Ok(json!({ "sessionId": id, "stateFile": file.display().to_string() }))
    }

    pub fn load_state(&self, id: &str) -> Result<Option<Value>, LensError> {
        self.get(id)?;
        read_json_if_exists::<Value>(&self.state_file_for(id)?)
    }

    pub fn delete(&self, id: &str, confirm: bool) -> Result<Value, LensError> {
        self.get(id)?;
        if !confirm {
            return Err(LensError::usage(
                "confirmation_required",
                format!("Deleting session \"{id}\" removes its session directory. Re-run with --yes to confirm."),
            ));
        }
        {
            let active = self.active.lock().unwrap();
            if active.contains_key(id) {
                return Err(LensError::failure(
                    "session_active",
                    format!("Session \"{id}\" is running and cannot be deleted."),
                ));
            }
        }
        let dir = self.dir_for(id)?;
        if !path_exists(&dir) {
            return Err(LensError::failure(
                "session_not_found",
                format!("Session \"{id}\" not found."),
            ));
        }
        remove_path(&dir)?;
        Ok(json!({ "deleted": id }))
    }

    pub fn is_running(&self, id: &str) -> bool {
        self.active.lock().unwrap().contains_key(id)
    }
}

impl Default for SessionStore {
    fn default() -> Self {
        Self::new()
    }
}

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::LensError;
use crate::fs_utils::{
    assert_profile_path, ensure_private_dir, now_rfc3339, path_exists, read_json_if_exists,
    remove_path, write_json_atomic,
};
use crate::names::{profile_key, validate_profile_name};
use crate::paths::{profiles_root, vault_root};
use crate::profile_lock::ProfileLock;

pub const PROFILE_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub name: String,
    #[serde(default)]
    pub owner_agent_id: Option<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub last_used_at: Option<String>,
    #[serde(default = "default_mode")]
    pub default_mode: String,
    #[serde(default)]
    pub mailbox: Option<Value>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

fn default_schema_version() -> u32 {
    PROFILE_SCHEMA_VERSION
}

fn default_mode() -> String {
    "headless".to_string()
}

#[derive(Debug, Clone)]
pub struct ProfileStore {
    pub root: PathBuf,
    pub vault: PathBuf,
}

impl Default for ProfileStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ProfileStore {
    pub fn new() -> Self {
        Self::with_roots(profiles_root(), vault_root())
    }

    pub fn with_roots(root: PathBuf, vault: PathBuf) -> Self {
        Self { root, vault }
    }

    pub fn dir_for(&self, name: &str) -> Result<PathBuf, LensError> {
        validate_profile_name(name)?;
        Ok(self.root.join(name))
    }

    pub fn file_for(&self, name: &str) -> Result<PathBuf, LensError> {
        Ok(self.dir_for(name)?.join("profile.json"))
    }

    fn names(&self) -> Result<Vec<String>, LensError> {
        match fs::read_dir(&self.root) {
            Ok(entries) => {
                let mut names = Vec::new();
                for entry in entries.flatten() {
                    if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                        if let Some(name) = entry.file_name().to_str() {
                            names.push(name.to_string());
                        }
                    }
                }
                Ok(names)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(err) => Err(err.into()),
        }
    }

    pub fn create_with_owner(
        &self,
        name: &str,
        owner_agent_id: Option<&str>,
    ) -> Result<Profile, LensError> {
        validate_profile_name(name)?;
        ensure_private_dir(&self.root)?;
        let existing = self.names()?;
        if existing
            .iter()
            .any(|entry| profile_key(entry) == profile_key(name))
        {
            return Err(LensError::failure(
                "duplicate_profile",
                format!("Profile \"{name}\" already exists."),
            ));
        }
        let dir = self.dir_for(name)?;
        if path_exists(&dir) {
            return Err(LensError::failure(
                "duplicate_profile",
                format!("Profile \"{name}\" already exists."),
            ));
        }
        fs::create_dir(&dir)?;
        ensure_private_dir(&dir)?;
        let profile = Profile {
            schema_version: PROFILE_SCHEMA_VERSION,
            name: name.to_string(),
            owner_agent_id: owner_agent_id.map(str::to_string),
            created_at: now_rfc3339(),
            last_used_at: None,
            default_mode: default_mode(),
            mailbox: None,
            extra: serde_json::Map::new(),
        };
        write_json_atomic(&self.file_for(name)?, &profile)?;
        Ok(profile)
    }

    pub fn create(&self, name: &str) -> Result<Profile, LensError> {
        self.create_with_owner(name, None)
    }

    pub fn exists(&self, name: &str) -> Result<bool, LensError> {
        validate_profile_name(name)?;
        Ok(read_json_if_exists::<Profile>(&self.file_for(name)?)?.is_some())
    }

    pub fn get(&self, name: &str) -> Result<Profile, LensError> {
        validate_profile_name(name)?;
        let dir = self.dir_for(name)?;
        assert_profile_path(&self.root, &dir)?;
        match read_json_if_exists::<Profile>(&self.file_for(name)?)? {
            Some(profile) => Ok(profile),
            None => Err(LensError::failure(
                "profile_not_found",
                format!("Profile \"{name}\" not found."),
            )),
        }
    }

    pub fn list(&self) -> Result<Vec<Profile>, LensError> {
        let mut names = self.names()?;
        names.sort();
        let mut profiles = Vec::new();
        for name in names {
            if validate_profile_name(&name).is_err() {
                continue;
            }
            if let Some(profile) = read_json_if_exists::<Profile>(&self.file_for(&name)?)? {
                profiles.push(profile);
            }
        }
        Ok(profiles)
    }

    pub fn show(&self, name: &str) -> Result<Value, LensError> {
        let profile = self.get(name)?;
        let dir = self.dir_for(name)?;
        let holder = ProfileLock::read_holder(&dir)?;
        Ok(json!({
            "profile": profile,
            "active": holder.is_some(),
            "lock": holder,
        }))
    }

    pub fn touch(&self, name: &str) -> Result<Profile, LensError> {
        let mut profile = self.get(name)?;
        profile.last_used_at = Some(now_rfc3339());
        write_json_atomic(&self.file_for(name)?, &profile)?;
        Ok(profile)
    }

    pub fn acquire_lock(&self, name: &str, holder: Value) -> Result<ProfileLock, LensError> {
        self.get(name)?;
        let dir = self.dir_for(name)?;
        assert_profile_path(&self.root, &dir)?;
        ProfileLock::acquire(&dir, holder)
    }

    pub fn delete(&self, name: &str, confirm: bool) -> Result<Value, LensError> {
        self.get(name)?;
        if !confirm {
            return Err(LensError::usage(
                "confirmation_required",
                format!(
                    "Deleting profile \"{name}\" removes its directory and vault entry. Re-run with --yes to confirm."
                ),
            ));
        }
        let dir = self.dir_for(name)?;
        if let Some(holder) = ProfileLock::read_holder(&dir)? {
            return Err(LensError::failure(
                "profile_locked",
                format!("Profile \"{name}\" is active and cannot be deleted."),
            )
            .with_details(json!({ "holder": holder })));
        }
        assert_profile_path(&self.root, &dir)?;
        remove_path(&dir)?;
        let mut removed = Vec::new();
        for candidate in [name.to_string(), format!("{name}.json"), format!("{name}.enc")] {
            let target = self.vault.join(candidate);
            if remove_path(&target)? {
                removed.push(target.display().to_string());
            }
        }
        Ok(json!({ "deleted": name, "removedVault": removed }))
    }

    pub fn resolve_dir(&self, name: &str) -> Result<PathBuf, LensError> {
        let _ = self.get(name)?;
        self.dir_for(name)
    }
}

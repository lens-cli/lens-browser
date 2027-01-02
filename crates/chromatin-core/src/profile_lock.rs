use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::error::LensError;

#[derive(Debug)]
pub struct ProfileLock {
    file: File,
    _path: PathBuf,
    holder: Value,
}

impl ProfileLock {
    pub fn lock_file(profile_dir: &Path) -> PathBuf {
        profile_dir.join("lock")
    }

    pub fn meta_file(profile_dir: &Path) -> PathBuf {
        profile_dir.join("lock.meta")
    }

    fn read_holder_from(profile_dir: &Path) -> Option<Value> {
        let mut raw = String::new();
        File::open(Self::meta_file(profile_dir)).ok()?.read_to_string(&mut raw).ok()?;
        serde_json::from_str(&raw).ok()
    }

    pub fn acquire(profile_dir: &Path, holder: Value) -> Result<Self, LensError> {
        let path = Self::lock_file(profile_dir);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        }
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let holder = Self::read_holder_from(profile_dir).unwrap_or(Value::Null);
                return Err(
                    LensError::failure("profile_locked", "Profile is already active.")
                        .with_details(json!({ "holder": holder })),
                );
            }
            Err(TryLockError::Error(err)) => {
                return Err(LensError::failure(
                    "profile_lock_error",
                    format!("Could not acquire profile lock: {err}"),
                ));
            }
        }
        let payload = serde_json::to_string(&holder)
            .map_err(|err| LensError::failure("json_error", err.to_string()))?;
        // Holder metadata lives beside the lock file: Windows file locks are
        // mandatory, so another handle cannot read the locked file's contents.
        let meta_path = Self::meta_file(profile_dir);
        let mut meta = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&meta_path)?;
        meta.write_all(payload.as_bytes())?;
        meta.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&meta_path, fs::Permissions::from_mode(0o600))?;
        }
        Ok(Self {
            file,
            _path: path,
            holder,
        })
    }

    pub fn holder(&self) -> &Value {
        &self.holder
    }

    pub fn read_holder(profile_dir: &Path) -> Result<Option<Value>, LensError> {
        let path = Self::lock_file(profile_dir);
        if !path.exists() {
            return Ok(None);
        }
        let file = OpenOptions::new().read(true).write(true).open(&path)?;
        match file.try_lock() {
            Ok(()) => {
                let _ = file.unlock();
                Ok(None)
            }
            Err(TryLockError::WouldBlock) => Ok(Some(Self::read_holder_from(profile_dir).unwrap_or(Value::Null))),
            Err(TryLockError::Error(_)) => Ok(None),
        }
    }

    pub fn release(&mut self) {
        let _ = self.file.unlock();
    }
}

impl Drop for ProfileLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

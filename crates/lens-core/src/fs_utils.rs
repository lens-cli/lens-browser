use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::error::LensError;
use crate::paths::is_inside;

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

pub fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

pub fn ensure_private_dir(dir: &Path) -> Result<(), LensError> {
    fs::create_dir_all(dir)?;
    let md = fs::symlink_metadata(dir)?;
    if md.file_type().is_symlink() {
        return Err(LensError::failure(
            "invalid_profile_path",
            format!("Refusing symlinked directory: {}", dir.display()),
        ));
    }
    if !md.is_dir() {
        return Err(LensError::failure(
            "invalid_profile_path",
            format!("Not a directory: {}", dir.display()),
        ));
    }
    #[cfg(unix)]
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

pub fn write_json_atomic<T: Serialize>(file: &Path, value: &T) -> Result<(), LensError> {
    let parent = file.parent().ok_or_else(|| {
        LensError::failure("invalid_path", format!("Path has no parent: {}", file.display()))
    })?;
    ensure_private_dir(parent)?;
    let filename = file
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let tmp = parent.join(format!(".{filename}.{:016x}.tmp", rand::random::<u64>()));
    let data = serde_json::to_string_pretty(value)
        .map_err(|err| LensError::failure("json_error", err.to_string()))?;
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut handle = opts.open(&tmp)?;
    handle.write_all(data.as_bytes())?;
    handle.write_all(b"\n")?;
    handle.sync_all()?;
    drop(handle);
    #[cfg(unix)]
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    fs::rename(&tmp, file)?;
    Ok(())
}

pub fn read_json<T: DeserializeOwned>(file: &Path) -> Result<T, LensError> {
    let raw = fs::read_to_string(file)?;
    serde_json::from_str(&raw).map_err(|err| LensError::failure("json_error", err.to_string()))
}

pub fn read_json_if_exists<T: DeserializeOwned>(file: &Path) -> Result<Option<T>, LensError> {
    match fs::read_to_string(file) {
        Ok(raw) => serde_json::from_str(&raw)
            .map(Some)
            .map_err(|err| LensError::failure("json_error", err.to_string())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

pub fn path_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

pub fn remove_path(path: &Path) -> Result<bool, LensError> {
    let md = match fs::symlink_metadata(path) {
        Ok(md) => md,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err.into()),
    };
    if md.is_dir() && !md.file_type().is_symlink() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(true)
}

pub fn assert_profile_path(profiles_root: &Path, dir: &Path) -> Result<(), LensError> {
    if !path_exists(profiles_root) {
        return Ok(());
    }
    let root_real = fs::canonicalize(profiles_root)?;
    let md = match fs::symlink_metadata(dir) {
        Ok(md) => md,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    if md.file_type().is_symlink() {
        return Err(LensError::failure(
            "invalid_profile_path",
            "Profile path is a symlink.",
        ));
    }
    if !md.is_dir() {
        return Err(LensError::failure(
            "invalid_profile_path",
            "Profile path is not a directory.",
        ));
    }
    let dir_real = fs::canonicalize(dir)?;
    if !is_inside(&root_real, &dir_real) {
        return Err(LensError::failure(
            "invalid_profile_path",
            "Profile path escapes the profiles root.",
        ));
    }
    Ok(())
}

pub fn verify_private_permissions(path: &Path) -> Result<bool, LensError> {
    #[cfg(unix)]
    {
        let md = fs::symlink_metadata(path)?;
        let mode = md.permissions().mode() & 0o777;
        Ok(if md.is_dir() { mode == 0o700 } else { mode == 0o600 })
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(true)
    }
}

pub fn verify_private_tree(root: &Path) -> serde_json::Value {
    let mut issues: Vec<serde_json::Value> = Vec::new();
    fn walk(path: &Path, issues: &mut Vec<serde_json::Value>) {
        let md = match fs::symlink_metadata(path) {
            Ok(md) => md,
            Err(err) => {
                issues.push(serde_json::json!({
                    "path": path.display().to_string(),
                    "reason": err.to_string(),
                }));
                return;
            }
        };
        if md.file_type().is_symlink() {
            issues.push(serde_json::json!({
                "path": path.display().to_string(),
                "symlink": true,
                "reason": "Refusing symlinked path in profile tree.",
            }));
            return;
        }
        #[cfg(unix)]
        {
            let expected = if md.is_dir() { 0o700 } else { 0o600 };
            let actual = md.permissions().mode() & 0o777;
            if actual != expected {
                issues.push(serde_json::json!({
                    "path": path.display().to_string(),
                    "mode": actual,
                    "expected": expected,
                }));
            }
        }
        if md.is_dir() {
            if let Ok(entries) = fs::read_dir(path) {
                let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
                paths.sort();
                for entry in paths {
                    walk(&entry, issues);
                }
            }
        }
    }
    walk(root, &mut issues);
    serde_json::json!({ "ok": issues.is_empty(), "issues": issues })
}

pub fn ensure_private_tree(root: &Path) -> Result<(), LensError> {
    let md = fs::symlink_metadata(root)?;
    if md.file_type().is_symlink() {
        return Err(LensError::failure(
            "invalid_profile_path",
            "Refusing symlinked path in profile tree.",
        ));
    }
    #[cfg(unix)]
    if md.is_dir() {
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    } else {
        fs::set_permissions(root, fs::Permissions::from_mode(0o600))?;
    }
    if md.is_dir() {
        let mut entries: Vec<PathBuf> = fs::read_dir(root)?
            .filter_map(|entry| entry.ok().map(|item| item.path()))
            .collect();
        entries.sort();
        for entry in entries {
            ensure_private_tree(&entry)?;
        }
    }
    Ok(())
}

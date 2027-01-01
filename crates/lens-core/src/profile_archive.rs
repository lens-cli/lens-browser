use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::{Value, json};

use crate::error::LensError;
use crate::fs_utils::{
    ensure_private_dir, ensure_private_tree, now_rfc3339, verify_private_tree, write_json_atomic,
};
use crate::names::{profile_key, validate_profile_name};
use crate::profile_lock::ProfileLock;
use crate::profile_store::{PROFILE_SCHEMA_VERSION, Profile, ProfileStore};

pub const EXPORT_FORMAT: &str = "lens-profile";
pub const EXPORT_FORMAT_VERSION: u32 = 1;
const TRANSIENT_FILES: &[&str] = &["lock", "lock.meta", "lock.sock", "child.pid"];

fn safe_relative_path(raw: &str) -> Result<PathBuf, LensError> {
    if raw.is_empty() || Path::new(raw).is_absolute() || raw.contains('\0') {
        return Err(LensError::usage(
            "invalid_export_format",
            format!("Export contains an invalid file path: {raw}"),
        ));
    }
    let mut result = PathBuf::new();
    for component in Path::new(&raw.replace('\\', "/")).components() {
        match component {
            Component::Normal(part) => result.push(part),
            _ => {
                return Err(LensError::usage(
                    "invalid_export_format",
                    format!("Export path escapes profile root: {raw}"),
                ));
            }
        }
    }
    if result.as_os_str().is_empty() {
        return Err(LensError::usage(
            "invalid_export_format",
            format!("Export contains an invalid file path: {raw}"),
        ));
    }
    Ok(result)
}

fn collect_files(root: &Path) -> Result<BTreeMap<String, Vec<u8>>, LensError> {
    fn walk(root: &Path, current: &Path, files: &mut BTreeMap<String, Vec<u8>>) -> Result<(), LensError> {
        let md = fs::symlink_metadata(current)?;
        if md.file_type().is_symlink() {
            return Err(LensError::failure(
                "invalid_profile_path",
                "Refusing symlinked path in profile tree.",
            ));
        }
        if md.is_dir() {
            let mut entries: Vec<PathBuf> = fs::read_dir(current)?
                .filter_map(|entry| entry.ok().map(|item| item.path()))
                .collect();
            entries.sort();
            for entry in entries {
                walk(root, &entry, files)?;
            }
            return Ok(());
        }
        let rel = current
            .strip_prefix(root)
            .map_err(|_| LensError::failure("invalid_profile_path", "Path escapes profile root."))?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if TRANSIENT_FILES.contains(&rel_str.as_str()) {
            return Ok(());
        }
        files.insert(rel_str, fs::read(current)?);
        Ok(())
    }
    let mut files = BTreeMap::new();
    walk(root, root, &mut files)?;
    Ok(files)
}

fn sensitive_contents(store: &ProfileStore, name: &str) -> Result<Vec<String>, LensError> {
    let dir = store.dir_for(name)?;
    let mut categories: Vec<String> = vec!["profile metadata".to_string()];
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(_) => return Ok(Vec::new()),
    };
    for entry in entries.flatten() {
        let entry_name = entry.file_name();
        let text = entry_name.to_string_lossy();
        let label = match text.as_ref() {
            "chrome" => "cookies, storage, and login state",
            "state" => "saved session state",
            "export" => "previous profile exports",
            _ => continue,
        };
        if !categories.iter().any(|item| item == label) {
            categories.push(label.to_string());
        }
    }
    Ok(categories)
}

pub fn export_profile_bundle(
    store: &ProfileStore,
    name: &str,
    out_path: &Path,
    confirm: bool,
) -> Result<Value, LensError> {
    let profile = store.get(name)?;
    let sensitive = sensitive_contents(store, name)?;
    if !confirm {
        return Err(LensError::usage(
            "confirmation_required",
            format!(
                "Exporting profile \"{name}\" copies sensitive contents ({}). Re-run with --yes to confirm.",
                sensitive.join(", ")
            ),
        )
        .with_details(json!({ "sensitive": sensitive })));
    }
    let dir = store.dir_for(name)?;
    ensure_private_tree(&dir)?;
    let files = collect_files(&dir)?;
    let encoded: BTreeMap<String, String> = files
        .iter()
        .map(|(key, bytes)| (key.clone(), B64.encode(bytes)))
        .collect();
    let bundle = json!({
        "format": EXPORT_FORMAT,
        "formatVersion": EXPORT_FORMAT_VERSION,
        "exportedAt": now_rfc3339(),
        "profile": profile,
        "sensitive": sensitive,
        "files": encoded,
    });
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let data = format!("{}\n", serde_json::to_string(&bundle).map_err(|err| LensError::failure("json_error", err.to_string()))?);
    fs::write(out_path, data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(out_path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(json!({
        "file": out_path.display().to_string(),
        "format": EXPORT_FORMAT,
        "formatVersion": EXPORT_FORMAT_VERSION,
        "profile": name,
        "fileCount": files.len(),
        "sensitive": sensitive,
    }))
}

pub fn import_profile_bundle(store: &ProfileStore, bundle_path: &Path) -> Result<Value, LensError> {
    let raw = match fs::read_to_string(bundle_path) {
        Ok(raw) => raw,
        Err(err) => {
            return Err(LensError::usage(
                "invalid_export_format",
                format!("Could not read export bundle: {err}"),
            )
            .with_details(json!({
                "missingFormats": ["lens-profile"],
                "supportedFormat": EXPORT_FORMAT,
                "supportedVersion": EXPORT_FORMAT_VERSION,
            })));
        }
    };
    let bundle: Value = match serde_json::from_str(&raw) {
        Ok(value) => value,
        Err(err) => {
            return Err(LensError::usage(
                "invalid_export_format",
                format!("Could not parse export bundle: {err}"),
            )
            .with_details(json!({
                "missingFormats": ["lens-profile"],
                "supportedFormat": EXPORT_FORMAT,
                "supportedVersion": EXPORT_FORMAT_VERSION,
            })));
        }
    };
    if bundle.get("format").and_then(Value::as_str) != Some(EXPORT_FORMAT) {
        return Err(LensError::usage(
            "invalid_export_format",
            "Export bundle is missing the lens-profile format marker.",
        )
        .with_details(json!({
            "missingFormats": ["lens-profile"],
            "found": bundle.get("format"),
            "supportedFormat": EXPORT_FORMAT,
            "supportedVersion": EXPORT_FORMAT_VERSION,
        })));
    }
    if bundle.get("formatVersion").and_then(Value::as_u64) != Some(EXPORT_FORMAT_VERSION as u64) {
        return Err(LensError::usage(
            "unsupported_export_format",
            format!(
                "Export format version {} is not supported (supported: {}).",
                bundle.get("formatVersion").cloned().unwrap_or(Value::Null),
                EXPORT_FORMAT_VERSION
            ),
        )
        .with_details(json!({
            "supportedVersion": EXPORT_FORMAT_VERSION,
            "foundVersion": bundle.get("formatVersion"),
        })));
    }
    let Some(files_map) = bundle.get("files").and_then(Value::as_object) else {
        return Err(LensError::usage(
            "invalid_export_format",
            "Export bundle has no files map.",
        )
        .with_details(json!({
            "missingFormats": ["files"],
            "supportedFormat": EXPORT_FORMAT,
        })));
    };
    let missing_files: Vec<&str> = ["profile.json"]
        .into_iter()
        .filter(|required| !files_map.contains_key(*required))
        .collect();
    if !missing_files.is_empty() {
        return Err(LensError::usage(
            "export_missing_file",
            format!("Export bundle is missing required files: {}", missing_files.join(", ")),
        )
        .with_details(json!({ "missingFiles": missing_files })));
    }
    let profile_value = bundle.get("profile").cloned().unwrap_or(Value::Null);
    let raw_name = profile_value.get("name").and_then(Value::as_str).unwrap_or("");
    let name = validate_profile_name(raw_name)?;
    ensure_private_dir(&store.root)?;
    let existing = store.list()?;
    if existing
        .iter()
        .any(|profile| profile_key(&profile.name) == profile_key(&name))
    {
        return Err(LensError::failure(
            "duplicate_profile",
            format!("Profile \"{name}\" already exists."),
        ));
    }
    let dir = store.dir_for(&name)?;
    ensure_private_dir(&dir)?;
    for (raw_rel, encoded) in files_map {
        let rel = safe_relative_path(raw_rel)?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if TRANSIENT_FILES.contains(&rel_str.as_str()) {
            continue;
        }
        let target = dir.join(&rel);
        if let Some(parent) = target.parent() {
            ensure_private_dir(parent)?;
        }
        let bytes = B64
            .decode(encoded.as_str().unwrap_or(""))
            .map_err(|_| LensError::usage("invalid_export_format", format!("Invalid base64 content for {raw_rel}")))?;
        fs::write(&target, bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
        }
    }
    let mut profile: Profile = serde_json::from_value(profile_value)
        .map_err(|err| LensError::usage("invalid_export_format", format!("Invalid profile metadata: {err}")))?;
    profile.name = name.clone();
    profile.schema_version = PROFILE_SCHEMA_VERSION;
    profile.extra.insert("importedAt".to_string(), Value::String(now_rfc3339()));
    write_json_atomic(&store.file_for(&name)?, &profile)?;
    ensure_private_tree(&dir)?;
    let verified = verify_private_tree(&dir);
    Ok(json!({
        "profile": store.get(&name)?,
        "fileCount": files_map.len(),
        "verified": verified,
    }))
}

pub fn clone_profile(store: &ProfileStore, source_name: &str, target_name: &str) -> Result<Profile, LensError> {
    validate_profile_name(source_name)?;
    validate_profile_name(target_name)?;
    store.get(source_name)?;
    let source_dir = store.dir_for(source_name)?;
    if ProfileLock::read_holder(&source_dir)?.is_some() {
        return Err(LensError::failure(
            "profile_locked",
            format!("Profile \"{source_name}\" is active and cannot be cloned."),
        ));
    }
    ensure_private_dir(&store.root)?;
    let existing = store.list()?;
    if existing
        .iter()
        .any(|profile| profile_key(&profile.name) == profile_key(target_name))
    {
        return Err(LensError::failure(
            "duplicate_profile",
            format!("Profile \"{target_name}\" already exists."),
        ));
    }
    let files = collect_files(&source_dir)?;
    let target_dir = store.dir_for(target_name)?;
    ensure_private_dir(&target_dir)?;
    for (rel, bytes) in &files {
        let target = target_dir.join(safe_relative_path(rel)?);
        if let Some(parent) = target.parent() {
            ensure_private_dir(parent)?;
        }
        fs::write(&target, bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
        }
    }
    let mut profile = store.get(source_name)?;
    let now = now_rfc3339();
    profile.name = target_name.to_string();
    profile.created_at = now;
    profile.last_used_at = None;
    profile
        .extra
        .insert("clonedFrom".to_string(), Value::String(source_name.to_string()));
    write_json_atomic(&store.file_for(target_name)?, &profile)?;
    ensure_private_tree(&target_dir)?;
    Ok(profile)
}

pub fn verify_profile_permissions(store: &ProfileStore, name: &str) -> Result<Value, LensError> {
    store.get(name)?;
    Ok(verify_private_tree(&store.dir_for(name)?))
}

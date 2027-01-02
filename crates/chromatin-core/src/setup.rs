use std::fs;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::error::{EXIT_UNSUPPORTED, LensError};
use crate::fs_utils::{
    ensure_private_dir, now_rfc3339, path_exists, read_json_if_exists, verify_private_permissions,
    write_json_atomic,
};
use crate::paths::{chromatin_home, runtime_dir};
use crate::profile_archive::verify_profile_permissions;
use crate::profile_store::ProfileStore;
use crate::vault::OsKeychainProvider;
use crate::vault::KeychainProvider;

pub const ENGINE_API_VERSIONS: &[u32] = &[1];
pub const SUPPORTED_ARTIFACTS: &[&str] = &[
    "darwin-arm64",
    "darwin-x64",
    "linux-x64-glibc",
    "linux-arm64-glibc",
    "linux-x64-musl",
    "linux-arm64-musl",
    "win32-x64",
];

pub fn engines_root() -> PathBuf {
    chromatin_home().join("engines")
}

pub fn engine_registry_path() -> PathBuf {
    engine_registry_path_at(&engines_root())
}

fn engine_registry_path_at(root: &Path) -> PathBuf {
    root.join("registry.json")
}

pub fn current_platform_artifact() -> String {
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "win32"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    if os == "linux" {
        format!("{os}-{arch}-glibc")
    } else {
        format!("{os}-{arch}")
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn read_engine_registry_at(root: &Path) -> Result<Value, LensError> {
    Ok(read_json_if_exists::<Value>(&engine_registry_path_at(root))?.unwrap_or_else(|| {
        json!({ "schemaVersion": 1, "engines": {} })
    }))
}

pub fn resolve_current_engine_at(root: &Path, engine: &str) -> Result<Option<Value>, LensError> {
    let registry = read_engine_registry_at(root)?;
    Ok(registry
        .get("engines")
        .and_then(|engines| engines.get(engine))
        .and_then(|entry| entry.get("current"))
        .cloned())
}

pub fn resolve_current_engine(engine: &str) -> Result<Option<Value>, LensError> {
    resolve_current_engine_at(&engines_root(), engine)
}

pub struct InstallOptions<'a> {
    pub engine: &'a str,
    pub version: &'a str,
    pub source_path: &'a Path,
    pub expected_sha256: Option<&'a str>,
    pub public_key: Option<&'a str>,
    pub signature: Option<&'a str>,
    pub api_version: u32,
}

impl<'a> InstallOptions<'a> {
    pub fn new(engine: &'a str, version: &'a str, source_path: &'a Path) -> Self {
        Self {
            engine,
            version,
            source_path,
            expected_sha256: None,
            public_key: None,
            signature: None,
            api_version: 1,
        }
    }
}

pub fn install_engine_version(options: InstallOptions<'_>) -> Result<Value, LensError> {
    install_engine_version_at(&engines_root(), options)
}

pub fn install_engine_version_at(root: &Path, options: InstallOptions<'_>) -> Result<Value, LensError> {
    if options.engine.is_empty() {
        return Err(LensError::usage("invalid_engine", "Engine name is required."));
    }
    if options.version.is_empty() {
        return Err(LensError::usage("invalid_engine", "Engine version is required."));
    }
    if !ENGINE_API_VERSIONS.contains(&options.api_version) {
        return Err(LensError::new(
            "engine_api_incompatible",
            format!(
                "Engine API version {} is incompatible with this runtime (supported: {}).",
                options.api_version,
                ENGINE_API_VERSIONS
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            EXIT_UNSUPPORTED,
        )
        .with_details(json!({
            "supportedApiVersions": ENGINE_API_VERSIONS,
            "engineApiVersion": options.api_version,
        })));
    }
    let bytes = fs::read(options.source_path).map_err(|err| {
        LensError::failure(
            "engine_source_missing",
            format!("Cannot read engine source: {err}"),
        )
    })?;
    let digest = sha256_hex(&bytes);
    if let Some(expected) = options.expected_sha256 {
        let expected = expected.to_lowercase();
        if digest != expected {
            return Err(LensError::failure(
                "checksum_mismatch",
                "Engine artifact checksum does not match the expected SHA-256.",
            )
            .with_details(json!({
                "expectedSha256": expected,
                "actualSha256": digest,
            })));
        }
    }
    if let Some(signature_b64) = options.signature {
        let Some(public_key_b64) = options.public_key else {
            return Err(LensError::failure(
                "signature_invalid",
                "Signature verification requires a public key.",
            ));
        };
        let key_bytes = B64
            .decode(public_key_b64)
            .map_err(|_| LensError::failure("signature_invalid", "Invalid public key encoding."))?;
        let sig_bytes = B64
            .decode(signature_b64)
            .map_err(|_| LensError::failure("signature_invalid", "Invalid signature encoding."))?;
        let key_array: [u8; 32] = key_bytes
            .try_into()
            .map_err(|_| LensError::failure("signature_invalid", "Invalid public key length."))?;
        let sig_array: [u8; 64] = sig_bytes
            .try_into()
            .map_err(|_| LensError::failure("signature_invalid", "Invalid signature length."))?;
        let verifying_key = VerifyingKey::from_bytes(&key_array)
            .map_err(|_| LensError::failure("signature_invalid", "Invalid public key."))?;
        let signature = Signature::from_bytes(&sig_array);
        if verifying_key.verify_strict(&bytes, &signature).is_err() {
            return Err(LensError::failure(
                "signature_invalid",
                "Engine artifact signature verification failed.",
            ));
        }
    }
    ensure_private_dir(root)?;
    let engine_root = root.join(options.engine);
    ensure_private_dir(&engine_root)?;
    let version_dir = engine_root.join(options.version);
    let binary_path = version_dir.join("engine.bin");
    let record_path = version_dir.join("record.json");
    if let Some(existing) = read_json_if_exists::<Value>(&record_path)? {
        if existing.get("sha256").and_then(Value::as_str) == Some(digest.as_str())
            && existing.get("apiVersion").and_then(Value::as_u64) == Some(options.api_version as u64)
        {
            return Ok(json!({
                "engine": options.engine,
                "version": options.version,
                "path": binary_path.display().to_string(),
                "sha256": digest,
                "apiVersion": options.api_version,
                "alreadyInstalled": true,
            }));
        }
        return Err(LensError::failure(
            "engine_version_conflict",
            format!(
                "Engine \"{}\" version {} already exists with different contents.",
                options.engine, options.version
            ),
        ));
    }
    let suffix: u64 = rand::random();
    let stage_dir = engine_root.join(format!(".staging-{}-{suffix:016x}", options.version));
    let mut version_dir_created = false;
    let result = (|| -> Result<Value, LensError> {
        ensure_private_dir(&stage_dir)?;
        let stage_bin = stage_dir.join("engine.bin");
        fs::write(&stage_bin, &bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&stage_bin, fs::Permissions::from_mode(0o700))?;
        }
        let installed_at = now_rfc3339();
        let record = json!({
            "schemaVersion": 1,
            "engine": options.engine,
            "version": options.version,
            "sha256": digest,
            "apiVersion": options.api_version,
            "installedAt": installed_at,
        });
        let record_text = format!(
            "{}\n",
            serde_json::to_string_pretty(&record).map_err(|err| LensError::failure("json_error", err.to_string()))?
        );
        fs::write(stage_dir.join("record.json"), record_text)?;
        fs::rename(&stage_dir, &version_dir)?;
        version_dir_created = true;
        let mut registry = read_engine_registry_at(root)?;
        let engines = registry
            .get_mut("engines")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| LensError::failure("engine_registry_corrupt", "Engine registry is malformed."))?;
        let entry = engines
            .entry(options.engine.to_string())
            .or_insert_with(|| json!({ "versions": [], "current": null }));
        if let Some(versions) = entry.get_mut("versions").and_then(Value::as_array_mut) {
            let version_value = Value::String(options.version.to_string());
            if !versions.contains(&version_value) {
                versions.push(version_value);
            }
        }
        entry["current"] = json!({
            "version": options.version,
            "path": binary_path.display().to_string(),
            "sha256": digest,
            "apiVersion": options.api_version,
            "installedAt": installed_at,
        });
        write_json_atomic(&engine_registry_path_at(root), &registry)?;
        Ok(json!({
            "engine": options.engine,
            "version": options.version,
            "path": binary_path.display().to_string(),
            "sha256": digest,
            "apiVersion": options.api_version,
            "installedAt": installed_at,
            "alreadyInstalled": false,
        }))
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&stage_dir);
        if version_dir_created {
            let _ = fs::remove_dir_all(&version_dir);
        }
    }
    result
}

pub fn find_chromium_binary() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for var in ["CHROMIUM_PATH", "CHROME_PATH"] {
        if let Ok(value) = std::env::var(var) {
            candidates.push(PathBuf::from(value));
        }
    }
    if cfg!(target_os = "macos") {
        for path in [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
        ] {
            candidates.push(PathBuf::from(path));
        }
    } else if cfg!(target_os = "windows") {
        let program_files = std::env::var("PROGRAMFILES").unwrap_or_else(|_| "C:\\Program Files".to_string());
        candidates.push(PathBuf::from(&program_files).join("Google/Chrome/Application/chrome.exe"));
        candidates.push(PathBuf::from(&program_files).join("Chromium/Application/chrome.exe"));
    } else {
        for path in [
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
        ] {
            candidates.push(PathBuf::from(path));
        }
    }
    candidates.into_iter().find(|path| path.exists())
}

fn sandbox_status() -> (bool, String) {
    if cfg!(target_os = "macos") {
        let ok = Path::new("/usr/bin/sandbox-exec").exists();
        (
            ok,
            if ok {
                "macOS sandbox-exec available".to_string()
            } else {
                "sandbox-exec not found".to_string()
            },
        )
    } else if cfg!(target_os = "windows") {
        (true, "Windows Job Objects supported".to_string())
    } else {
        let ok = Path::new("/sys/fs/cgroup/cgroup.controllers").exists();
        (
            ok,
            if ok {
                "cgroups v2 available (seccomp/namespaces expected)".to_string()
            } else {
                "cgroups v2 not detected".to_string()
            },
        )
    }
}

pub fn run_doctor(profiles: &ProfileStore) -> Result<Value, LensError> {
    let mut checks: Vec<Value> = Vec::new();
    let mut add = |id: &str, ok: bool, detail: String, severity: &str| {
        checks.push(json!({
            "id": id,
            "ok": ok,
            "detail": detail,
            "severity": severity,
        }));
    };
    add(
        "runtime.rust",
        true,
        format!("chromatin-core {}", env!("CARGO_PKG_VERSION")),
        "info",
    );
    let artifact = current_platform_artifact();
    let platform_ok = SUPPORTED_ARTIFACTS.contains(&artifact.as_str());
    add(
        "runtime.platform",
        platform_ok,
        format!("{} ({artifact})", std::env::consts::OS),
        if platform_ok { "info" } else { "error" },
    );
    let run_dir = runtime_dir();
    if path_exists(&run_dir) {
        let ok = verify_private_permissions(&run_dir).unwrap_or(false);
        add("endpoint.permissions", ok, format!("runtime directory {}", run_dir.display()), "error");
    } else {
        add("endpoint.permissions", true, "runtime directory not created yet".to_string(), "info");
    }
    let stale = path_exists(&run_dir.join("daemon.json")) || path_exists(&run_dir.join("daemon.token"));
    if stale {
        add("endpoint.daemon", false, "daemon endpoint files present (Rust daemon port pending)".to_string(), "warn");
    } else {
        add("endpoint.daemon", true, "daemon not running (starts on demand)".to_string(), "info");
    }
    match find_chromium_binary() {
        Some(path) => add("engine.chromium", true, path.display().to_string(), "info"),
        None => add(
            "engine.chromium",
            false,
            "not found (set CHROMIUM_PATH or CHROME_PATH)".to_string(),
            "warn",
        ),
    }
    match resolve_current_engine("lite") {
        Ok(Some(current)) => {
            let path = current.get("path").and_then(Value::as_str).unwrap_or("");
            let exists = !path.is_empty() && Path::new(path).exists();
            add(
                "engine.lite",
                exists,
                if exists {
                    format!("{} at {path}", current.get("version").and_then(Value::as_str).unwrap_or("?"))
                } else {
                    format!("registered engine missing at {path}")
                },
                "error",
            );
        }
        Ok(None) => add("engine.lite", true, "lite engine not installed (optional until M1)".to_string(), "warn"),
        Err(err) => add("engine.lite", false, err.message, "error"),
    }
    let profile_list = profiles.list()?;
    let mut profiles_ok = true;
    for profile in &profile_list {
        let report = verify_profile_permissions(profiles, &profile.name)?;
        if report["ok"] != Value::Bool(true) {
            profiles_ok = false;
            add(
                &format!("profile.{}", profile.name),
                false,
                format!("permission/path issues: {}", report["issues"]),
                "error",
            );
        }
    }
    if profiles_ok {
        add(
            "profiles.permissions",
            true,
            format!("{} profile(s) verified", profile_list.len()),
            "info",
        );
    }
    if path_exists(&profiles.root) {
        let ok = verify_private_permissions(&profiles.root).unwrap_or(false);
        add(
            "permissions.profiles-root",
            ok,
            format!("profiles root {}", profiles.root.display()),
            "error",
        );
    } else {
        add("permissions.profiles-root", true, "profiles root not created yet".to_string(), "info");
    }
    let keychain = OsKeychainProvider::default();
    let has_passphrase = std::env::var("CHROMATIN_VAULT_PASSPHRASE").is_ok();
    if keychain.available() {
        add("keychain", true, "OS keychain provider available".to_string(), "info");
    } else if has_passphrase {
        add("keychain", true, "no OS keychain; CHROMATIN_VAULT_PASSPHRASE fallback configured".to_string(), "warn");
    } else {
        add(
            "keychain",
            false,
            "no OS keychain and CHROMATIN_VAULT_PASSPHRASE is unset; vault is fail-closed".to_string(),
            "warn",
        );
    }
    let (sandbox_ok, sandbox_detail) = sandbox_status();
    add("sandbox", sandbox_ok, sandbox_detail, if sandbox_ok { "info" } else { "warn" });
    let ok = checks.iter().all(|check| {
        check["ok"] == Value::Bool(true) || check["severity"].as_str() != Some("error")
    });
    Ok(json!({ "ok": ok, "checks": checks }))
}

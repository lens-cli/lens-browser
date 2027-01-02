use std::fs;
use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signer, SigningKey};
use chromatin_core::setup::{install_engine_version_at, resolve_current_engine_at, InstallOptions};
use sha2::{Digest, Sha256};

fn temp_root(label: &str) -> PathBuf {
    let mut root = std::env::temp_dir();
    root.push(format!(
        "lens-setup-{label}-{}-{:016x}",
        std::process::id(),
        rand::random::<u64>()
    ));
    fs::create_dir_all(&root).unwrap();
    root
}

#[test]
fn install_upgrade_checksum_signature_and_rollback() {
    let root = temp_root("install");
    let engines = root.join("engines");
    let v1_path = root.join("v1.bin");
    fs::write(&v1_path, "engine-binary-v1").unwrap();
    let v1_sha = Sha256::digest(b"engine-binary-v1")
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let mut opts = InstallOptions::new("lite", "1.0.0", &v1_path);
    opts.expected_sha256 = Some(&v1_sha);
    let installed = install_engine_version_at(&engines, opts).unwrap();
    assert_eq!(installed["alreadyInstalled"], false);
    assert_eq!(installed["sha256"], v1_sha);
    let v1_bin = PathBuf::from(installed["path"].as_str().unwrap());
    assert_eq!(fs::read_to_string(v1_bin).unwrap(), "engine-binary-v1");
    assert_eq!(
        resolve_current_engine_at(&engines, "lite").unwrap().unwrap()["version"],
        "1.0.0"
    );

    let mut again = InstallOptions::new("lite", "1.0.0", &v1_path);
    again.expected_sha256 = Some(&v1_sha);
    assert_eq!(
        install_engine_version_at(&engines, again).unwrap()["alreadyInstalled"],
        true
    );

    let v2_path = root.join("v2.bin");
    fs::write(&v2_path, "engine-binary-v2").unwrap();
    let v2_sha = Sha256::digest(b"engine-binary-v2")
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let mut bad = InstallOptions::new("lite", "2.0.0", &v2_path);
    let wrong = "0".repeat(64);
    bad.expected_sha256 = Some(&wrong);
    assert_eq!(
        install_engine_version_at(&engines, bad).unwrap_err().code,
        "checksum_mismatch"
    );
    let mut incompatible = InstallOptions::new("lite", "2.0.0", &v2_path);
    incompatible.expected_sha256 = Some(&v2_sha);
    incompatible.api_version = 99;
    assert_eq!(
        install_engine_version_at(&engines, incompatible).unwrap_err().code,
        "engine_api_incompatible"
    );
    assert_eq!(
        resolve_current_engine_at(&engines, "lite").unwrap().unwrap()["version"],
        "1.0.0"
    );
    let engine_root = engines.join("lite");
    let entries: Vec<String> = fs::read_dir(&engine_root)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    assert!(!entries.iter().any(|name| name.contains("2.0.0") || name.starts_with(".staging-")));

    let signing_key = SigningKey::generate(&mut rand::rngs::OsRng);
    let public_b64 = B64.encode(signing_key.verifying_key().to_bytes());
    let good_sig = B64.encode(signing_key.sign(b"engine-binary-v2").to_bytes());
    let bad_sig = B64.encode([0u8; 64]);
    let mut rejected = InstallOptions::new("lite", "2.0.0", &v2_path);
    rejected.expected_sha256 = Some(&v2_sha);
    rejected.public_key = Some(&public_b64);
    rejected.signature = Some(&bad_sig);
    assert_eq!(
        install_engine_version_at(&engines, rejected).unwrap_err().code,
        "signature_invalid"
    );
    let mut upgraded = InstallOptions::new("lite", "2.0.0", &v2_path);
    upgraded.expected_sha256 = Some(&v2_sha);
    upgraded.public_key = Some(&public_b64);
    upgraded.signature = Some(&good_sig);
    let result = install_engine_version_at(&engines, upgraded).unwrap();
    assert_eq!(result["version"], "2.0.0");
    let current = resolve_current_engine_at(&engines, "lite").unwrap().unwrap();
    assert_eq!(current["version"], "2.0.0");
    assert_eq!(current["path"], result["path"]);
    let registry: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(engines.join("registry.json")).unwrap()).unwrap();
    let versions = registry["engines"]["lite"]["versions"].as_array().unwrap();
    assert!(versions.contains(&serde_json::json!("1.0.0")));
    assert!(versions.contains(&serde_json::json!("2.0.0")));
    fs::remove_dir_all(&root).unwrap();
}

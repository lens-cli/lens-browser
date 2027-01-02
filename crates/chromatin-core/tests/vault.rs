use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use chromatin_core::vault::{KeychainProvider, Vault};

#[derive(Clone, Default)]
struct FakeKeychain {
    available: bool,
    store: Arc<Mutex<HashMap<String, String>>>,
}

impl FakeKeychain {
    fn available() -> Self {
        Self {
            available: true,
            store: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn unavailable() -> Self {
        Self {
            available: false,
            store: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl KeychainProvider for FakeKeychain {
    fn available(&self) -> bool {
        self.available
    }

    fn get(&self, profile: &str) -> Result<Option<String>, String> {
        Ok(self.store.lock().unwrap().get(profile).cloned())
    }

    fn set(&self, profile: &str, secret: &str) -> Result<(), String> {
        self.store
            .lock()
            .unwrap()
            .insert(profile.to_string(), secret.to_string());
        Ok(())
    }
}

fn temp_root(label: &str) -> PathBuf {
    let mut root = std::env::temp_dir();
    root.push(format!(
        "lens-vault-{label}-{}-{:016x}",
        std::process::id(),
        rand::random::<u64>()
    ));
    fs::create_dir_all(&root).unwrap();
    root
}

#[test]
fn fail_closed_without_keychain_or_passphrase() {
    let root = temp_root("closed");
    let vault = Vault::new("work", root.clone(), Box::new(FakeKeychain::unavailable()), None).unwrap();
    let err = vault
        .store_note("k", "v")
        .unwrap_err();
    assert_eq!(err.code, "vault_locked");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn passphrase_vault_round_trips_without_leaking_secrets() {
    let root = temp_root("pass");
    let passphrase = "correct horse battery staple";
    let vault = Vault::new(
        "work",
        root.clone(),
        Box::new(FakeKeychain::unavailable()),
        Some(passphrase.to_string()),
    )
    .unwrap();
    let stored = vault
        .store_credential(
            "https://example.com",
            "agent@example.com",
            "SUPER_SECRET_PASSWORD_1",
            Some("JBSWY3DPEHPK3PXP"),
            Some("RECOVERY_SECRET_1"),
        )
        .unwrap();
    assert!(!stored.to_string().contains("SUPER_SECRET_PASSWORD_1"));
    vault.store_note("recovery", "NOTE_SECRET_1").unwrap();

    let cred = vault.get_credential("https://example.com").unwrap().unwrap();
    assert_eq!(cred["password"], "SUPER_SECRET_PASSWORD_1");
    assert_eq!(cred["totp"], "JBSWY3DPEHPK3PXP");
    assert_eq!(vault.get_note("recovery").unwrap().unwrap(), "NOTE_SECRET_1");
    let listed = vault.list_credentials().unwrap();
    assert_eq!(listed.len(), 1);
    assert!(!serde_json::to_string(&listed).unwrap().contains("SUPER_SECRET_PASSWORD_1"));

    let raw = fs::read_to_string(vault.file_path()).unwrap();
    for secret in [
        "SUPER_SECRET_PASSWORD_1",
        "NOTE_SECRET_1",
        "RECOVERY_SECRET_1",
        "JBSWY3DPEHPK3PXP",
        passphrase,
    ] {
        assert!(!raw.contains(secret), "vault file leaked {secret}");
    }
    let record: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(record["kdf"], "scrypt");
    assert_eq!(record["cipher"], "aes-256-gcm");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(vault.file_path()).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    let reopened = Vault::new(
        "work",
        root.clone(),
        Box::new(FakeKeychain::unavailable()),
        Some(passphrase.to_string()),
    )
    .unwrap();
    assert_eq!(
        reopened.get_credential("https://example.com").unwrap().unwrap()["password"],
        "SUPER_SECRET_PASSWORD_1"
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn wrong_passphrase_and_tampering_fail_as_vault_corrupt() {
    let root = temp_root("tamper");
    let vault = Vault::new(
        "work",
        root.clone(),
        Box::new(FakeKeychain::unavailable()),
        Some("right-passphrase".to_string()),
    )
    .unwrap();
    vault
        .store_credential("https://example.com", "me", "pw", None, None)
        .unwrap();

    let wrong = Vault::new(
        "work",
        root.clone(),
        Box::new(FakeKeychain::unavailable()),
        Some("wrong-passphrase".to_string()),
    )
    .unwrap();
    let err = wrong.get_credential("https://example.com").unwrap_err();
    assert_eq!(err.code, "vault_corrupt");
    assert!(!err.message.contains("pw"));

    let file = vault.file_path();
    let mut record: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    let mut ciphertext = record["ciphertext"].as_str().unwrap().to_string();
    ciphertext.replace_range(0..1, "A");
    if ciphertext == record["ciphertext"].as_str().unwrap() {
        ciphertext.replace_range(0..1, "B");
    }
    record["ciphertext"] = serde_json::Value::String(ciphertext);
    fs::write(&file, serde_json::to_string(&record).unwrap()).unwrap();
    let err = vault.get_credential("https://example.com").unwrap_err();
    assert_eq!(err.code, "vault_corrupt");

    fs::write(&file, "{not json").unwrap();
    let err = vault.get_credential("https://example.com").unwrap_err();
    assert_eq!(err.code, "vault_corrupt");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn keychain_vault_round_trips_and_fails_closed_when_key_missing() {
    let root = temp_root("keychain");
    let keychain = FakeKeychain::available();
    let vault = Vault::new("work", root.clone(), Box::new(keychain.clone()), None).unwrap();
    vault
        .store_credential("https://example.com", "me", "KEYCHAIN_SECRET_1", None, None)
        .unwrap();
    assert!(keychain.store.lock().unwrap().contains_key("work"));
    let raw = fs::read_to_string(vault.file_path()).unwrap();
    let record: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(record["kdf"], "os-keychain");
    assert!(!raw.contains("KEYCHAIN_SECRET_1"));
    assert!(!raw.contains(keychain.store.lock().unwrap().get("work").unwrap()));

    let reopened = Vault::new("work", root.clone(), Box::new(keychain.clone()), None).unwrap();
    assert_eq!(
        reopened.get_credential("https://example.com").unwrap().unwrap()["password"],
        "KEYCHAIN_SECRET_1"
    );

    let empty = FakeKeychain::available();
    let missing = Vault::new("work", root.clone(), Box::new(empty), None).unwrap();
    let err = missing.get_credential("https://example.com").unwrap_err();
    assert_eq!(err.code, "vault_key_unavailable");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn vault_copied_to_another_profile_fails_authentication() {
    let root = temp_root("copy");
    let keychain = FakeKeychain::available();
    let work = Vault::new("work", root.clone(), Box::new(keychain.clone()), None).unwrap();
    work.store_note("k", "v").unwrap();
    let raw = fs::read_to_string(work.file_path()).unwrap();
    let record = raw.replace("\"profile\": \"work\"", "\"profile\": \"play\"");
    fs::write(root.join("play.vault"), record).unwrap();
    let play_keychain = FakeKeychain::available();
    play_keychain
        .store
        .lock()
        .unwrap()
        .insert("play".to_string(), keychain.store.lock().unwrap()["work"].clone());
    let play = Vault::new("play", root.clone(), Box::new(play_keychain), None).unwrap();
    assert_eq!(play.get_note("k").unwrap_err().code, "vault_corrupt");
    fs::remove_dir_all(&root).unwrap();
}

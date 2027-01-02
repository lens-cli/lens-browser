use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{EXIT_FAILURE, LensError};
use crate::fs_utils::{ensure_private_dir, now_rfc3339, read_json_if_exists, write_json_atomic};
use crate::names::validate_profile_name;
use crate::paths::vault_root;

const VAULT_SCHEMA_VERSION: u32 = 1;
const VAULT_CIPHER: &str = "aes-256-gcm";
const KEYCHAIN_SERVICE: &str = "chromatin-vault";
const DEFAULT_KDF_N: u32 = 1 << 14;
const DEFAULT_KDF_R: u32 = 8;
const DEFAULT_KDF_P: u32 = 1;

pub trait KeychainProvider: Send + Sync {
    fn available(&self) -> bool;
    fn get(&self, profile: &str) -> Result<Option<String>, String>;
    fn set(&self, profile: &str, secret: &str) -> Result<(), String>;
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(value: &str) -> Option<Vec<u8>> {
    if value.len() % 2 != 0 {
        return None;
    }
    (0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).ok())
        .collect()
}

pub struct OsKeychainProvider {
    pub service: String,
}

impl Default for OsKeychainProvider {
    fn default() -> Self {
        Self::new(KEYCHAIN_SERVICE)
    }
}

impl OsKeychainProvider {
    pub fn new(service: &str) -> Self {
        Self {
            service: service.to_string(),
        }
    }
}

impl KeychainProvider for OsKeychainProvider {
    fn available(&self) -> bool {
        cfg!(any(target_os = "macos", target_os = "linux", target_os = "windows"))
    }

    fn get(&self, profile: &str) -> Result<Option<String>, String> {
        #[cfg(target_os = "macos")]
        {
            let output = Command::new("security")
                .args(["find-generic-password", "-s", &self.service, "-a", profile, "-w"])
                .output()
                .map_err(|err| err.to_string())?;
            if !output.status.success() {
                return Ok(None);
            }
            let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
            return Ok(if value.is_empty() { None } else { Some(value) });
        }
        #[cfg(target_os = "linux")]
        {
            let output = Command::new("secret-tool")
                .args(["lookup", "service", &self.service, "account", profile])
                .output()
                .map_err(|err| err.to_string())?;
            if !output.status.success() {
                return Ok(None);
            }
            let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
            return Ok(if value.is_empty() { None } else { Some(value) });
        }
        #[cfg(target_os = "windows")]
        {
            let script = format!(
                "$v = New-Object Windows.Security.Credentials.PasswordVault; try {{ $c = $v.Retrieve('{}', $env:CHROMATIN_VAULT_ACCOUNT); Write-Output $c.Password }} catch {{ }}",
                self.service
            );
            let output = Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .env("CHROMATIN_VAULT_ACCOUNT", profile)
                .output()
                .map_err(|err| err.to_string())?;
            if !output.status.success() {
                return Ok(None);
            }
            let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
            return Ok(if value.is_empty() { None } else { Some(value) });
        }
        #[allow(unreachable_code)]
        let _ = profile;
        Ok(None)
    }

    fn set(&self, profile: &str, secret: &str) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            // Passing -w last makes security read the password from stdin, keeping it out of argv.
            let mut child = Command::new("security")
                .args(["add-generic-password", "-U", "-s", &self.service, "-a", profile, "-w"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|err| err.to_string())?;
            if let Some(mut stdin) = child.stdin.take() {
                writeln!(stdin, "{secret}\n{secret}").map_err(|err| err.to_string())?;
            }
            let output = child.wait_with_output().map_err(|err| err.to_string())?;
            if !output.status.success() {
                return Err(format!(
                    "security add-generic-password failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        {
            let mut child = Command::new("secret-tool")
                .args([
                    "store",
                    "--label",
                    &format!("Chromatin vault ({profile})"),
                    "service",
                    &self.service,
                    "account",
                    profile,
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|err| err.to_string())?;
            if let Some(mut stdin) = child.stdin.take() {
                writeln!(stdin, "{secret}").map_err(|err| err.to_string())?;
            }
            let output = child.wait_with_output().map_err(|err| err.to_string())?;
            if !output.status.success() {
                return Err(format!(
                    "secret-tool store failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            return Ok(());
        }
        #[cfg(target_os = "windows")]
        {
            let script = format!(
                "$v = New-Object Windows.Security.Credentials.PasswordVault; try {{ $v.Remove($v.Retrieve('{}', $env:CHROMATIN_VAULT_ACCOUNT)) }} catch {{ }}; $pw = [Console]::In.ReadLine(); $v.Add((New-Object Windows.Security.Credentials.PasswordCredential('{}', $env:CHROMATIN_VAULT_ACCOUNT, $pw)))",
                self.service, self.service
            );
            let mut child = Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .env("CHROMATIN_VAULT_ACCOUNT", profile)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|err| err.to_string())?;
            if let Some(mut stdin) = child.stdin.take() {
                writeln!(stdin, "{secret}").map_err(|err| err.to_string())?;
            }
            let output = child.wait_with_output().map_err(|err| err.to_string())?;
            if !output.status.success() {
                return Err("Windows Credential Manager write failed.".to_string());
            }
            return Ok(());
        }
        #[allow(unreachable_code)]
        {
            let _ = (profile, secret);
            Err("No OS keychain provider on this platform.".to_string())
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Credential {
    username: String,
    password: String,
    #[serde(default)]
    totp: Option<String>,
    #[serde(default)]
    recovery_notes: Option<String>,
    #[serde(default)]
    updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Note {
    value: String,
    #[serde(default)]
    updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VaultData {
    #[serde(default = "default_schema")]
    schema_version: u32,
    #[serde(default)]
    credentials: BTreeMap<String, Credential>,
    #[serde(default)]
    notes: BTreeMap<String, Note>,
}

fn default_schema() -> u32 {
    VAULT_SCHEMA_VERSION
}

impl Default for VaultData {
    fn default() -> Self {
        Self {
            schema_version: VAULT_SCHEMA_VERSION,
            credentials: BTreeMap::new(),
            notes: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KdfParams {
    salt: String,
    #[serde(rename = "N")]
    n: u32,
    r: u32,
    p: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VaultRecord {
    schema_version: u32,
    profile: String,
    kdf: String,
    #[serde(default)]
    kdf_params: Option<KdfParams>,
    cipher: String,
    iv: String,
    tag: String,
    ciphertext: String,
}

fn corrupt(message: impl Into<String>) -> LensError {
    LensError::new("vault_corrupt", message, EXIT_FAILURE)
}

fn derive_scrypt(passphrase: &str, salt: &[u8], params: &KdfParams) -> Result<[u8; 32], LensError> {
    let log_n = (params.n as f64).log2().round() as u8;
    let scrypt_params = scrypt::Params::new(log_n, params.r, params.p, 32)
        .map_err(|err| corrupt(format!("Invalid scrypt parameters: {err}")))?;
    let mut key = [0u8; 32];
    scrypt::scrypt(passphrase.as_bytes(), salt, &scrypt_params, &mut key)
        .map_err(|err| corrupt(format!("scrypt derivation failed: {err}")))?;
    Ok(key)
}

pub struct Vault {
    pub profile: String,
    pub root: PathBuf,
    pub keychain: Box<dyn KeychainProvider>,
    pub passphrase: Option<String>,
    kdf_n: u32,
    kdf_r: u32,
    kdf_p: u32,
}

struct LoadedVault {
    data: VaultData,
    key: [u8; 32],
    kdf: String,
    kdf_params: Option<KdfParams>,
}

impl Vault {
    pub fn new(
        profile: &str,
        root: PathBuf,
        keychain: Box<dyn KeychainProvider>,
        passphrase: Option<String>,
    ) -> Result<Self, LensError> {
        let profile = validate_profile_name(profile)?;
        let passphrase = passphrase.or_else(|| std::env::var("CHROMATIN_VAULT_PASSPHRASE").ok());
        Ok(Self {
            profile,
            root,
            keychain,
            passphrase,
            kdf_n: DEFAULT_KDF_N,
            kdf_r: DEFAULT_KDF_R,
            kdf_p: DEFAULT_KDF_P,
        })
    }

    pub fn file_path(&self) -> PathBuf {
        self.root.join(format!("{}.vault", self.profile))
    }

    fn resolve_key(&self, record: &VaultRecord) -> Result<[u8; 32], LensError> {
        match record.kdf.as_str() {
            "os-keychain" => {
                let value = if self.keychain.available() {
                    self.keychain.get(&self.profile).map_err(|err| corrupt(err))?
                } else {
                    None
                };
                let Some(key_hex) = value else {
                    return Err(LensError::new(
                        "vault_key_unavailable",
                        "Vault key is not available in the OS keychain; refusing to open the vault.",
                        EXIT_FAILURE,
                    ));
                };
                let bytes = unhex(&key_hex).ok_or_else(|| corrupt("Vault key in keychain is malformed."))?;
                if bytes.len() != 32 {
                    return Err(corrupt("Vault key in keychain is malformed."));
                }
                let mut key = [0u8; 32];
                key.copy_from_slice(&bytes);
                Ok(key)
            }
            "scrypt" => {
                let Some(passphrase) = &self.passphrase else {
                    return Err(LensError::new(
                        "vault_locked",
                        "This vault requires CHROMATIN_VAULT_PASSPHRASE; failing closed.",
                        EXIT_FAILURE,
                    ));
                };
                let Some(params) = &record.kdf_params else {
                    return Err(corrupt("Missing scrypt parameters."));
                };
                let salt = B64
                    .decode(&params.salt)
                    .map_err(|_| corrupt("Malformed scrypt salt."))?;
                derive_scrypt(passphrase, &salt, params)
            }
            _ => Err(corrupt("Unknown vault key derivation mode.")),
        }
    }

    fn new_key(&self) -> Result<([u8; 32], String, Option<KdfParams>), LensError> {
        if self.keychain.available() {
            let bytes: [u8; 32] = rand::random();
            if self.keychain.set(&self.profile, &hex(&bytes)).is_ok() {
                return Ok((bytes, "os-keychain".to_string(), None));
            }
        }
        if let Some(passphrase) = &self.passphrase {
            let salt_bytes: [u8; 16] = rand::random();
            let params = KdfParams {
                salt: B64.encode(salt_bytes),
                n: self.kdf_n,
                r: self.kdf_r,
                p: self.kdf_p,
            };
            let key = derive_scrypt(passphrase, &salt_bytes, &params)?;
            return Ok((key, "scrypt".to_string(), Some(params)));
        }
        Err(LensError::new(
            "vault_locked",
            "No OS keychain and no CHROMATIN_VAULT_PASSPHRASE configured; vault is fail-closed.",
            EXIT_FAILURE,
        ))
    }

    fn read_record(&self) -> Result<Option<VaultRecord>, LensError> {
        let file = self.file_path();
        let raw = read_json_if_exists::<VaultRecord>(&file).map_err(|_| corrupt("Vault file is unreadable or corrupted."))?;
        if let Some(record) = &raw {
            if record.profile != self.profile || record.cipher != VAULT_CIPHER {
                return Err(corrupt("Vault failed authentication; refusing to decrypt."));
            }
        }
        Ok(raw)
    }

    fn load(&self) -> Result<LoadedVault, LensError> {
        let Some(record) = self.read_record()? else {
            let (key, kdf, kdf_params) = self.new_key()?;
            return Ok(LoadedVault {
                data: VaultData::default(),
                key,
                kdf,
                kdf_params,
            });
        };
        let key = self.resolve_key(&record)?;
        let iv = B64
            .decode(&record.iv)
            .map_err(|_| corrupt("Vault failed authentication; refusing to decrypt."))?;
        let tag = B64
            .decode(&record.tag)
            .map_err(|_| corrupt("Vault failed authentication; refusing to decrypt."))?;
        let ciphertext = B64
            .decode(&record.ciphertext)
            .map_err(|_| corrupt("Vault failed authentication; refusing to decrypt."))?;
        if iv.len() != 12 || tag.len() != 16 {
            return Err(corrupt("Vault failed authentication; refusing to decrypt."));
        }
        let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key));
        let aad = format!("lens-vault:{}", self.profile);
        let mut combined = ciphertext;
        combined.extend_from_slice(&tag);
        let plaintext = cipher
            .decrypt(
                Nonce::from_slice(&iv),
                Payload {
                    msg: &combined,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| corrupt("Vault failed authentication; refusing to decrypt."))?;
        let data: VaultData = serde_json::from_slice(&plaintext)
            .map_err(|_| corrupt("Vault failed authentication; refusing to decrypt."))?;
        Ok(LoadedVault {
            data,
            key,
            kdf: record.kdf,
            kdf_params: record.kdf_params,
        })
    }

    fn save(&self, data: &VaultData, key: &[u8; 32], kdf: &str, kdf_params: Option<KdfParams>) -> Result<(), LensError> {
        ensure_private_dir(&self.root)?;
        let iv_bytes: [u8; 12] = rand::random();
        let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
        let aad = format!("lens-vault:{}", self.profile);
        let plaintext = serde_json::to_vec(data)
            .map_err(|err| corrupt(format!("Vault encoding failed: {err}")))?;
        let mut encrypted = cipher
            .encrypt(
                Nonce::from_slice(&iv_bytes),
                Payload {
                    msg: &plaintext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| corrupt("Vault encryption failed."))?;
        if encrypted.len() < 16 {
            return Err(corrupt("Vault encryption failed."));
        }
        let tag = encrypted.split_off(encrypted.len() - 16);
        let record = VaultRecord {
            schema_version: VAULT_SCHEMA_VERSION,
            profile: self.profile.clone(),
            kdf: kdf.to_string(),
            kdf_params,
            cipher: VAULT_CIPHER.to_string(),
            iv: B64.encode(iv_bytes),
            tag: B64.encode(tag),
            ciphertext: B64.encode(encrypted),
        };
        write_json_atomic(&self.file_path(), &record)
    }

    pub fn store_credential(
        &self,
        origin: &str,
        username: &str,
        password: &str,
        totp: Option<&str>,
        recovery_notes: Option<&str>,
    ) -> Result<Value, LensError> {
        if origin.trim().is_empty() {
            return Err(LensError::usage("invalid_vault_entry", "Credential origin is required."));
        }
        let mut loaded = self.load()?;
        let updated_at = now_rfc3339();
        loaded.data.credentials.insert(
            origin.to_string(),
            Credential {
                username: username.to_string(),
                password: password.to_string(),
                totp: totp.map(str::to_string),
                recovery_notes: recovery_notes.map(str::to_string),
                updated_at: updated_at.clone(),
            },
        );
        self.save(&loaded.data, &loaded.key, &loaded.kdf, loaded.kdf_params)?;
        Ok(json!({
            "profile": self.profile,
            "origin": origin,
            "username": username,
            "updatedAt": updated_at,
        }))
    }

    pub fn get_credential(&self, origin: &str) -> Result<Option<Value>, LensError> {
        let loaded = self.load()?;
        Ok(loaded.data.credentials.get(origin).map(|entry| {
            json!({
                "username": entry.username,
                "password": entry.password,
                "totp": entry.totp,
                "recoveryNotes": entry.recovery_notes,
                "updatedAt": entry.updated_at,
            })
        }))
    }

    pub fn list_credentials(&self) -> Result<Vec<Value>, LensError> {
        let loaded = self.load()?;
        Ok(loaded
            .data
            .credentials
            .iter()
            .map(|(origin, entry)| {
                json!({
                    "origin": origin,
                    "username": entry.username,
                    "hasTotp": entry.totp.is_some(),
                    "hasRecoveryNotes": entry.recovery_notes.is_some(),
                    "updatedAt": entry.updated_at,
                })
            })
            .collect())
    }

    pub fn delete_credential(&self, origin: &str) -> Result<Value, LensError> {
        let mut loaded = self.load()?;
        let deleted = loaded.data.credentials.remove(origin).is_some();
        if deleted {
            self.save(&loaded.data, &loaded.key, &loaded.kdf, loaded.kdf_params)?;
        }
        Ok(json!({ "deleted": deleted }))
    }

    pub fn store_note(&self, name: &str, value: &str) -> Result<Value, LensError> {
        if name.is_empty() {
            return Err(LensError::usage("invalid_vault_entry", "Note name is required."));
        }
        let mut loaded = self.load()?;
        loaded.data.notes.insert(
            name.to_string(),
            Note {
                value: value.to_string(),
                updated_at: now_rfc3339(),
            },
        );
        self.save(&loaded.data, &loaded.key, &loaded.kdf, loaded.kdf_params)?;
        Ok(json!({ "profile": self.profile, "name": name }))
    }

    pub fn get_note(&self, name: &str) -> Result<Option<String>, LensError> {
        let loaded = self.load()?;
        Ok(loaded.data.notes.get(name).map(|note| note.value.clone()))
    }

    pub fn list_notes(&self) -> Result<Vec<String>, LensError> {
        let loaded = self.load()?;
        Ok(loaded.data.notes.keys().cloned().collect())
    }
}

pub fn default_vault_root() -> PathBuf {
    vault_root()
}

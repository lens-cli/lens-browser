use std::fs;
use std::path::PathBuf;

use chromatin_core::profile_lock::ProfileLock;
use chromatin_core::{LensError, ProfileStore, SessionStore};
use serde_json::json;

fn temp_root(label: &str) -> PathBuf {
    let mut root = std::env::temp_dir();
    root.push(format!(
        "lens-rs-{label}-{}-{:016x}",
        std::process::id(),
        rand::random::<u64>()
    ));
    fs::create_dir_all(&root).unwrap();
    root
}

fn stores(root: &PathBuf) -> (ProfileStore, SessionStore) {
    let profiles = ProfileStore::with_roots(root.join("profiles"), root.join("vault"));
    let sessions = SessionStore::with_store(root.join("sessions"), profiles.clone());
    (profiles, sessions)
}

#[test]
fn profile_crud_and_validation() {
    let root = temp_root("profile");
    let (profiles, _) = stores(&root);

    let profile = profiles.create_with_owner("work", Some("ag_owner")).unwrap();
    assert_eq!(profile.name, "work");
    assert_eq!(profile.owner_agent_id.as_deref(), Some("ag_owner"));
    assert!(profiles.create("WORK").is_err());
    let err: LensError = profiles.create("../evil").unwrap_err();
    assert_eq!(err.code, "invalid_profile_name");
    let err = profiles.create("con").unwrap_err();
    assert_eq!(err.code, "invalid_profile_name");
    let err = profiles.get("missing").unwrap_err();
    assert_eq!(err.code, "profile_not_found");

    let list = profiles.list().unwrap();
    assert_eq!(list.len(), 1);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = profiles.dir_for("work").unwrap();
        assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        let file = profiles.file_for("work").unwrap();
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    }

    let vault_file = root.join("vault").join("work.enc");
    fs::create_dir_all(vault_file.parent().unwrap()).unwrap();
    fs::write(&vault_file, "secret").unwrap();
    let err = profiles.delete("work", false).unwrap_err();
    assert_eq!(err.code, "confirmation_required");
    let result = profiles.delete("work", true).unwrap();
    assert_eq!(result["deleted"], "work");
    assert_eq!(fs::exists(&vault_file).unwrap(), false);

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn profile_lock_is_exclusive_and_released_on_drop() {
    let root = temp_root("lock");
    let (profiles, _) = stores(&root);
    profiles.create("work").unwrap();
    let dir = profiles.dir_for("work").unwrap();

    let lock = ProfileLock::acquire(&dir, json!({"sessionId": "s_aaaaaaaaaaaa"})).unwrap();
    let err = ProfileLock::acquire(&dir, json!({"sessionId": "s_bbbbbbbbbbbb"})).unwrap_err();
    assert_eq!(err.code, "profile_locked");
    let holder = ProfileLock::read_holder(&dir).unwrap().unwrap();
    assert_eq!(holder["sessionId"], "s_aaaaaaaaaaaa");

    let err = profiles.delete("work", true).unwrap_err();
    assert_eq!(err.code, "profile_locked");

    drop(lock);
    assert!(ProfileLock::read_holder(&dir).unwrap().is_none());
    let _again = ProfileLock::acquire(&dir, json!({"sessionId": "s_bbbbbbbbbbbb"})).unwrap();
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn sessions_serialize_by_profile_and_isolate_state() {
    let root = temp_root("session");
    let (profiles, sessions) = stores(&root);
    profiles.create("work").unwrap();
    profiles.create("play").unwrap();

    let a = sessions.create(Some("work"), false, "headless").unwrap();
    let b = sessions.create(Some("work"), false, "headless").unwrap();
    let c = sessions.create(Some("play"), false, "headless").unwrap();
    let e1 = sessions.create(None, true, "headed").unwrap();
    let e2 = sessions.create(None, true, "headless").unwrap();

    assert_eq!(sessions.storage_dir_for(&a.id).unwrap(), profiles.dir_for("work").unwrap());
    assert_eq!(sessions.storage_dir_for(&b.id).unwrap(), profiles.dir_for("work").unwrap());
    assert_ne!(sessions.storage_dir_for(&a.id).unwrap(), sessions.storage_dir_for(&c.id).unwrap());
    assert_ne!(sessions.storage_dir_for(&a.id).unwrap(), sessions.storage_dir_for(&e1.id).unwrap());

    let started = sessions.start(&a.id, None).unwrap();
    assert_eq!(started["alreadyRunning"], false);
    let again = sessions.start(&a.id, None).unwrap();
    assert_eq!(again["alreadyRunning"], true);
    let err = sessions.start(&a.id, Some("headed")).unwrap_err();
    assert_eq!(err.code, "session_mode_conflict");
    let err = sessions.start(&b.id, None).unwrap_err();
    assert_eq!(err.code, "profile_locked");
    sessions.start(&c.id, None).unwrap();
    sessions.start(&e1.id, None).unwrap();
    sessions.start(&e2.id, None).unwrap();

    sessions.save_state(&a.id, &json!({"sid": "abc"})).unwrap();
    let reopened = SessionStore::with_store(root.join("sessions"), ProfileStore::with_roots(root.join("profiles"), root.join("vault")));
    assert_eq!(reopened.load_state(&a.id).unwrap().unwrap()["sid"], "abc");
    assert!(reopened.load_state(&b.id).unwrap().is_none());

    sessions.stop(&a.id, Some(json!({"saved": true}))).unwrap();
    assert_eq!(sessions.load_state(&a.id).unwrap().unwrap()["saved"], true);
    sessions.start(&b.id, None).unwrap();

    let err = sessions.delete(&a.id, false).unwrap_err();
    assert_eq!(err.code, "confirmation_required");
    let err = sessions.delete(&b.id, true).unwrap_err();
    assert_eq!(err.code, "session_active");
    sessions.stop(&b.id, None).unwrap();
    sessions.delete(&b.id, true).unwrap();
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn session_validation_errors() {
    let root = temp_root("session-err");
    let (profiles, sessions) = stores(&root);
    profiles.create("work").unwrap();
    assert_eq!(sessions.create(None, false, "headless").unwrap_err().code, "invalid_session");
    assert_eq!(sessions.create(Some("work"), true, "headless").unwrap_err().code, "invalid_session");
    assert_eq!(sessions.create(Some("ghost"), false, "headless").unwrap_err().code, "profile_not_found");
    assert_eq!(sessions.create(Some("work"), false, "sideways").unwrap_err().code, "invalid_mode");
    fs::remove_dir_all(&root).unwrap();
}

use std::fs;
use std::path::PathBuf;

use chromatin_core::profile_archive::{
    clone_profile, export_profile_bundle, import_profile_bundle, verify_profile_permissions,
};
use chromatin_core::ProfileStore;
use serde_json::json;

fn temp_root(label: &str) -> PathBuf {
    let mut root = std::env::temp_dir();
    root.push(format!(
        "lens-archive-{label}-{}-{:016x}",
        std::process::id(),
        rand::random::<u64>()
    ));
    fs::create_dir_all(&root).unwrap();
    root
}

fn seed(store: &ProfileStore, name: &str) -> PathBuf {
    store.create(name).unwrap();
    let dir = store.dir_for(name).unwrap();
    fs::create_dir_all(dir.join("chrome")).unwrap();
    fs::write(dir.join("chrome").join("Cookies"), "cookie-data").unwrap();
    fs::create_dir_all(dir.join("state")).unwrap();
    fs::write(dir.join("state").join("session.json"), "{\"sid\":\"abc\"}").unwrap();
    chromatin_core::fs_utils::ensure_private_tree(&dir).unwrap();
    dir
}

#[test]
fn export_requires_confirm_and_import_round_trips() {
    let root = temp_root("roundtrip");
    let store = ProfileStore::with_roots(root.join("profiles"), root.join("vault"));
    seed(&store, "work");
    let out = root.join("exports").join("work.lensprofile");
    let err = export_profile_bundle(&store, "work", &out, false).unwrap_err();
    assert_eq!(err.code, "confirmation_required");
    let result = export_profile_bundle(&store, "work", &out, true).unwrap();
    assert_eq!(result["profile"], "work");
    assert!(result["fileCount"].as_u64().unwrap() >= 3);
    assert!(result["sensitive"]
        .as_array()
        .unwrap()
        .contains(&json!("cookies, storage, and login state")));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&out).unwrap().permissions().mode() & 0o777, 0o600);
    }

    let other_root = temp_root("imported");
    let other = ProfileStore::with_roots(other_root.join("profiles"), other_root.join("vault"));
    let imported = import_profile_bundle(&other, &out).unwrap();
    assert_eq!(imported["profile"]["name"], "work");
    assert_eq!(imported["verified"]["ok"], true);
    let imported_dir = other.dir_for("work").unwrap();
    assert_eq!(
        fs::read_to_string(imported_dir.join("chrome").join("Cookies")).unwrap(),
        "cookie-data"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&imported_dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(
            fs::metadata(imported_dir.join("chrome").join("Cookies"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    fs::remove_dir_all(&root).unwrap();
    fs::remove_dir_all(&other_root).unwrap();
}

#[test]
fn import_reports_missing_and_unsupported_formats() {
    let root = temp_root("formats");
    let store = ProfileStore::with_roots(root.join("profiles"), root.join("vault"));
    let bad = root.join("bad.json");
    fs::write(&bad, "{\"files\":{}}").unwrap();
    let err = import_profile_bundle(&store, &bad).unwrap_err();
    assert_eq!(err.code, "invalid_export_format");
    assert_eq!(err.details.unwrap()["missingFormats"][0], "lens-profile");

    let bad_version = root.join("v99.json");
    fs::write(&bad_version, "{\"format\":\"lens-profile\",\"formatVersion\":99,\"files\":{}}").unwrap();
    let err = import_profile_bundle(&store, &bad_version).unwrap_err();
    assert_eq!(err.code, "unsupported_export_format");

    let missing = root.join("missing.json");
    fs::write(
        &missing,
        "{\"format\":\"lens-profile\",\"formatVersion\":1,\"profile\":{\"name\":\"work\"},\"files\":{}}",
    )
    .unwrap();
    let err = import_profile_bundle(&store, &missing).unwrap_err();
    assert_eq!(err.code, "export_missing_file");
    assert_eq!(err.details.unwrap()["missingFiles"][0], "profile.json");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn clone_is_independent_and_respects_locks_and_names() {
    let root = temp_root("clone");
    let store = ProfileStore::with_roots(root.join("profiles"), root.join("vault"));
    seed(&store, "work");
    let cloned = clone_profile(&store, "work", "work-clone").unwrap();
    assert_eq!(cloned.name, "work-clone");
    let clone_dir = store.dir_for("work-clone").unwrap();
    assert!(!clone_dir.join("lock").exists());
    fs::write(store.dir_for("work").unwrap().join("chrome").join("Cookies"), "mutated").unwrap();
    assert_eq!(
        fs::read_to_string(clone_dir.join("chrome").join("Cookies")).unwrap(),
        "cookie-data"
    );
    assert_eq!(verify_profile_permissions(&store, "work-clone").unwrap()["ok"], true);

    assert_eq!(
        clone_profile(&store, "work", "bad/name").unwrap_err().code,
        "invalid_profile_name"
    );
    assert_eq!(
        clone_profile(&store, "work", "WORK").unwrap_err().code,
        "duplicate_profile"
    );
    let lock = store.acquire_lock("work", json!({"sessionId": "s_aaaaaaaaaaaa"})).unwrap();
    assert_eq!(
        clone_profile(&store, "work", "clone2").unwrap_err().code,
        "profile_locked"
    );
    drop(lock);
    clone_profile(&store, "work", "clone2").unwrap();
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn verify_reports_loose_permissions_and_symlinks() {
    let root = temp_root("verify");
    let store = ProfileStore::with_roots(root.join("profiles"), root.join("vault"));
    let dir = seed(&store, "work");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir.join("chrome").join("Cookies"), fs::Permissions::from_mode(0o644)).unwrap();
        let report = verify_profile_permissions(&store, "work").unwrap();
        assert_eq!(report["ok"], false);
        assert!(report["issues"].as_array().unwrap().len() >= 1);
        chromatin_core::fs_utils::ensure_private_tree(&dir).unwrap();
        assert_eq!(verify_profile_permissions(&store, "work").unwrap()["ok"], true);

        std::os::unix::fs::symlink("/etc/hosts", dir.join("escape")).unwrap();
        let report = verify_profile_permissions(&store, "work").unwrap();
        assert_eq!(report["ok"], false);
        assert!(report["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["symlink"] == true));
        let out = root.join("work.lensprofile");
        assert_eq!(
            export_profile_bundle(&store, "work", &out, true).unwrap_err().code,
            "invalid_profile_path"
        );
        assert_eq!(
            clone_profile(&store, "work", "clone").unwrap_err().code,
            "invalid_profile_path"
        );
    }
    #[cfg(not(unix))]
    let _ = dir;
    fs::remove_dir_all(&root).unwrap();
}

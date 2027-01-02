use std::fs;
use std::path::PathBuf;

use chromatin_core::setup::run_doctor;
use chromatin_core::ProfileStore;

fn temp_root(label: &str) -> PathBuf {
    let mut root = std::env::temp_dir();
    root.push(format!(
        "lens-doctor-{label}-{}-{:016x}",
        std::process::id(),
        rand::random::<u64>()
    ));
    fs::create_dir_all(&root).unwrap();
    root
}

#[test]
fn doctor_reports_all_expected_checks() {
    let root = temp_root("checks");
    unsafe {
        std::env::set_var("CHROMATIN_HOME", &root);
    }
    let profiles = ProfileStore::with_roots(root.join("profiles"), root.join("vault"));
    profiles.create("work").unwrap();
    let report = run_doctor(&profiles).unwrap();
    let ids: Vec<&str> = report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|check| check["id"].as_str())
        .collect();
    for expected in [
        "runtime.rust",
        "runtime.platform",
        "endpoint.permissions",
        "endpoint.daemon",
        "engine.chromium",
        "engine.lite",
        "profiles.permissions",
        "keychain",
        "sandbox",
    ] {
        assert!(ids.contains(&expected), "missing check {expected}");
    }
    assert_eq!(report["ok"], true);
    fs::remove_dir_all(&root).unwrap();
}

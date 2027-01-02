use std::fs;
use std::path::PathBuf;

use chromatin_core::approvals::ApprovalManager;
use chromatin_core::authorization::{ACTIONS, AuthorizationPolicy, Resource};
use chromatin_core::authorized_runtime::AuthorizedRuntime;
use chromatin_core::identity::AgentIdentityStore;
use chromatin_core::{ProfileStore, SessionStore};
use serde_json::json;

fn temp_root(label: &str) -> PathBuf {
    let mut root = std::env::temp_dir();
    root.push(format!(
        "lens-auth-{label}-{}-{:016x}",
        std::process::id(),
        rand::random::<u64>()
    ));
    fs::create_dir_all(&root).unwrap();
    root
}

fn runtime_for(root: &PathBuf) -> AuthorizedRuntime {
    let identities = AgentIdentityStore::with_root(root.join("agents"));
    let profiles = ProfileStore::with_roots(root.join("profiles"), root.join("vault"));
    let sessions = SessionStore::with_store(root.join("sessions"), profiles.clone());
    AuthorizedRuntime::with_parts(
        identities,
        AuthorizationPolicy::new(),
        profiles,
        sessions,
    )
}

#[test]
fn identity_issue_authenticate_and_no_plaintext_token_on_disk() {
    let root = temp_root("identity");
    let store = AgentIdentityStore::with_root(root.join("agents"));
    let issued = store.issue("harness-1").unwrap();
    assert!(issued.agent_id.starts_with("ag_"));
    assert!(issued.token.starts_with("agt_"));
    assert_eq!(store.authenticate(&issued.token).unwrap().unwrap().agent_id, issued.agent_id);
    assert!(store.authenticate("agt_bogus").unwrap().is_none());
    let raw = fs::read_to_string(store.file_for(&issued.agent_id)).unwrap();
    assert!(!raw.contains(&issued.token));
    let listed = store.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert!(!serde_json::to_string(&listed).unwrap().contains("token"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(store.file_for(&issued.agent_id)).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn authorization_default_deny_matrix_and_scoped_revocable_grants() {
    let mut policy = AuthorizationPolicy::new();
    let resource = Resource::new("profile", "work", Some("ag_owner"));
    for action in ACTIONS {
        let decision = policy.authorize(Some("ag_other"), action, Some(&resource));
        assert!(!decision.allowed, "{action} should deny");
        assert_eq!(decision.reason, "no_grant");
    }

    let grant = policy
        .grant("ag_other", "vault.read", "vault", "work", None, None)
        .unwrap();
    let vault = Resource::new("vault", "work", Some("ag_owner"));
    assert!(policy.authorize(Some("ag_other"), "vault.read", Some(&vault)).allowed);
    assert!(!policy.authorize(Some("ag_other"), "vault.write", Some(&vault)).allowed);
    policy.revoke(&grant.id).unwrap();
    assert!(!policy.authorize(Some("ag_other"), "vault.read", Some(&vault)).allowed);

    assert_eq!(
        policy.authorize(Some("ag_other"), "root.everything", Some(&resource)).reason,
        "unknown_action"
    );
    assert_eq!(
        policy.authorize(Some("ag_other"), "profile.select", None).reason,
        "invalid_resource"
    );
    assert_eq!(
        policy.authorize(None, "profile.select", Some(&resource)).reason,
        "missing_identity"
    );
}

#[test]
fn grants_expire() {
    let mut policy = AuthorizationPolicy::new();
    policy.now_ms_override = Some(1000);
    let resource = Resource::new("mailbox", "work", Some("ag_owner"));
    policy
        .grant("ag_other", "mailbox.read", "mailbox", "work", None, Some(500))
        .unwrap();
    assert!(policy.authorize(Some("ag_other"), "mailbox.read", Some(&resource)).allowed);
    policy.now_ms_override = Some(1600);
    assert!(!policy.authorize(Some("ag_other"), "mailbox.read", Some(&resource)).allowed);
}

#[test]
fn authorized_runtime_enforces_identity_and_ownership() {
    let root = temp_root("runtime");
    let mut runtime = runtime_for(&root);
    let agent_a = runtime.issue_agent("agent-a").unwrap();
    let agent_b = runtime.issue_agent("agent-b").unwrap();

    let err = runtime.create_profile(None, "work").unwrap_err();
    assert_eq!(err.code, "unauthenticated");
    runtime
        .create_profile(Some(&agent_a.token), "work")
        .unwrap();
    assert_eq!(
        runtime
            .select_profile(Some(&agent_a.token), "work")
            .unwrap()
            .name,
        "work"
    );
    let err = runtime.select_profile(Some(&agent_b.token), "work").unwrap_err();
    assert_eq!(err.code, "unauthorized");
    let err = runtime
        .delete_profile(Some(&agent_b.token), "work", true)
        .unwrap_err();
    assert_eq!(err.code, "unauthorized");
    let err = runtime
        .create_session(Some(&agent_b.token), Some("work"), false, "headless")
        .unwrap_err();
    assert_eq!(err.code, "unauthorized");

    let session = runtime
        .create_session(Some(&agent_a.token), Some("work"), false, "headless")
        .unwrap();
    runtime
        .start_session(Some(&agent_a.token), &session.id, None)
        .unwrap();
    assert_eq!(
        runtime
            .start_session(Some(&agent_b.token), &session.id, None)
            .unwrap_err()
            .code,
        "unauthorized"
    );
    runtime
        .stop_session(Some(&agent_a.token), &session.id, Some(json!({"saved": true})))
        .unwrap();
    runtime
        .save_session_state(Some(&agent_a.token), &session.id, &json!({"a": 1}))
        .unwrap();
    assert_eq!(
        runtime
            .load_session_state(Some(&agent_a.token), &session.id)
            .unwrap()
            .unwrap()["a"],
        1
    );
    let decisions = serde_json::to_string(&runtime.policy.decisions).unwrap();
    assert!(!decisions.contains(&agent_a.token));
    assert!(!decisions.contains(&agent_b.token));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn profile_grants_apply_to_sessions_and_revoke_immediately() {
    let root = temp_root("profile-grant");
    let mut runtime = runtime_for(&root);
    let a = runtime.issue_agent("owner").unwrap();
    let b = runtime.issue_agent("helper").unwrap();
    runtime.create_profile(Some(&a.token), "work").unwrap();
    let session = runtime
        .create_session(Some(&a.token), Some("work"), false, "headless")
        .unwrap();
    assert_eq!(
        runtime
            .start_session(Some(&b.token), &session.id, None)
            .unwrap_err()
            .code,
        "unauthorized"
    );
    let grant = runtime
        .policy
        .grant(&b.agent_id, "session.control", "profile", "work", None, None)
        .unwrap();
    assert_eq!(
        runtime
            .start_session(Some(&b.token), &session.id, None)
            .unwrap()["running"],
        true
    );
    runtime.stop_session(Some(&b.token), &session.id, None).unwrap();
    runtime.policy.revoke(&grant.id).unwrap();
    assert_eq!(
        runtime
            .start_session(Some(&b.token), &session.id, None)
            .unwrap_err()
            .code,
        "unauthorized"
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn approvals_host_mediated_single_use_and_bound() {
    let mut approvals = ApprovalManager::new(60_000);
    for channel in [None, Some("page"), Some("page_js"), Some("mailbox"), Some("agent")] {
        let err = approvals
            .issue(channel, "click", "https://example.com", "s_aaaaaaaaaaaa", None, None)
            .unwrap_err();
        assert_eq!(err.code, "approval_source_forbidden");
    }
    let issued = approvals
        .issue(
            Some("host_cli"),
            "  Click   Submit ",
            "https://Example.com:443/path?q=1",
            "s_aaaaaaaaaaaa",
            Some("button#submit"),
            None,
        )
        .unwrap();
    assert_eq!(issued.action, "click submit");
    assert_eq!(issued.origin, "https://example.com");
    let good = approvals.verify(
        Some(&issued.token),
        "click submit",
        "https://example.com",
        "s_aaaaaaaaaaaa",
        Some("button#submit"),
    );
    assert!(good.allowed);
    assert_eq!(good.reason, "approved");
    let replay = approvals.verify(
        Some(&issued.token),
        "click submit",
        "https://example.com",
        "s_aaaaaaaaaaaa",
        Some("button#submit"),
    );
    assert_eq!(replay.reason, "already_used");

    approvals.now_ms_override = Some(10_000);
    let issued2 = approvals
        .issue(
            Some("host_dashboard"),
            "delete profile",
            "https://example.com",
            "s_aaaaaaaaaaaa",
            None,
            Some(1000),
        )
        .unwrap();
    assert_eq!(
        approvals
            .verify(Some(&issued2.token), "delete profile", "https://evil.test", "s_aaaaaaaaaaaa", None)
            .reason,
        "descriptor_mismatch"
    );
    assert_eq!(
        approvals
            .verify(Some(&issued2.token), "delete profile", "https://example.com", "s_bbbbbbbbbbbb", None)
            .reason,
        "descriptor_mismatch"
    );
    approvals.now_ms_override = Some(11_001);
    assert_eq!(
        approvals
            .verify(Some(&issued2.token), "delete profile", "https://example.com", "s_aaaaaaaaaaaa", None)
            .reason,
        "expired"
    );
    let log = serde_json::to_string(&approvals.decisions).unwrap();
    assert!(!log.contains(&issued.token));
    assert!(!log.contains("apr_"));
}

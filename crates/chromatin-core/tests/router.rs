use std::cell::RefCell;
use std::rc::Rc;

use chromatin_core::engine_registry::EngineRegistry;
use chromatin_core::error::EXIT_UNSUPPORTED;
use chromatin_core::operations::Effect;
use chromatin_core::router::{EngineFailure, ExecuteOptions, FailurePhase, Router, TaskOptions};
use chromatin_core::{LensError, OperationRegistry};
use serde_json::{Value, json};

fn manifest(name: &str, caps: &[(&str, &[&str])]) -> Value {
    let capabilities: Vec<Value> = caps
        .iter()
        .map(|(cap, ops)| {
            json!({
                "name": cap,
                "operations": ops,
            })
        })
        .collect();
    json!({
        "manifestVersion": 1,
        "engine": name,
        "engineVersion": "0.0.0",
        "protocol": { "name": "test", "version": "1", "upstreamRevision": "test" },
        "capabilities": capabilities,
        "limits": {},
    })
}

fn chromium_manifest() -> Value {
    manifest(
        "chromium",
        &[
            ("fetch", &["navigate", "request"]),
            ("dom", &["parse", "extract.text", "extract.links", "extract.forms", "a11y.tree"]),
            ("js", &["execute", "spa"]),
            ("layout", &["compute", "hitTest", "visibility"]),
            ("input", &["click", "type", "fill", "key", "hover", "scroll"]),
            ("network-capture", &["request"]),
            ("cookies", &["read", "write"]),
            ("profile", &["identity", "lock"]),
            ("passkeys", &["webauthn"]),
            ("screenshots", &["capture"]),
            ("pdf", &["render"]),
        ],
    )
}

fn lite_manifest() -> Value {
    manifest(
        "lite",
        &[
            ("fetch", &["navigate", "request"]),
            ("dom", &["parse", "extract.text", "extract.links", "extract.forms", "a11y.tree"]),
            ("cookies", &["read", "write"]),
        ],
    )
}

fn make_router(manifests: Vec<Value>, preferences: &[&str]) -> Router {
    let mut registry = EngineRegistry::new();
    for item in manifests {
        registry.register(&item).unwrap();
    }
    Router::new(
        registry,
        OperationRegistry::new(),
        preferences.iter().map(|value| value.to_string()).collect(),
    )
}

fn default_router() -> Router {
    make_router(vec![chromium_manifest(), lite_manifest()], &[])
}

fn task(router: &mut Router, options: TaskOptions) -> chromatin_core::router::RouteTask {
    router.create_task(options)
}

#[test]
fn manifest_validation_and_version_negotiation() {
    assert!(chromatin_core::manifest::normalize_manifest(&json!({"manifestVersion": 1})).is_err());
    let future = manifest("future", &[("dom", &["extract.text"])]);
    let mut future = future;
    future["manifestVersion"] = json!(99);
    let err = chromatin_core::manifest::normalize_manifest(&future).unwrap_err();
    assert_eq!(err.code, "unsupported_engine_version");
    assert_eq!(err.exit_code, EXIT_UNSUPPORTED);

    let mut registry = EngineRegistry::new();
    assert!(registry.register(&future).is_err());

    let weird = manifest("weird", &[("fetch", &["navigate"]), ("teleport", &["warp"])]);
    let normalized = registry.register(&weird).unwrap();
    assert!(normalized.operations.contains("teleport.warp"));
    assert!(registry.list()[0]["operations"]
        .as_array()
        .unwrap()
        .contains(&json!("fetch.navigate")));
    assert!(registry.get("missing").is_err());
}

#[test]
fn duplicate_engine_names_are_refused() {
    let mut registry = EngineRegistry::new();
    registry.register(&chromium_manifest()).unwrap();
    let err = registry.register(&chromium_manifest()).unwrap_err();
    assert_eq!(err.code, "duplicate_engine");
}

#[test]
fn screenshot_routes_to_whichever_engine_advertises_capability() {
    let alpha = manifest(
        "alpha",
        &[("screenshots", &["capture"]), ("dom", &["extract.text"])],
    );
    let chromium_without_shots = manifest("chromium", &[("dom", &["extract.text"])]);
    let mut router = make_router(vec![chromium_without_shots, alpha], &["alpha", "chromium"]);
    let mut t = task(&mut router, TaskOptions::default());
    let result = router
        .execute(
            &mut t,
            "screenshot",
            |inv| Ok(inv.engine.clone()),
            ExecuteOptions::default(),
        )
        .unwrap();
    assert_eq!(result, "alpha");
    assert_eq!(router.decisions.last().unwrap()["engine"], "alpha");
}

#[test]
fn unavailable_capability_fails_unsupported() {
    let mut router = make_router(vec![lite_manifest()], &[]);
    let mut t = task(&mut router, TaskOptions::default());
    let err = router
        .execute(
            &mut t,
            "screenshot",
            |_| Ok("never"),
            ExecuteOptions::default(),
        )
        .unwrap_err();
    assert_eq!(err.code, "unsupported_capability");
    assert_eq!(err.exit_code, EXIT_UNSUPPORTED);
}

#[test]
fn identity_tasks_select_only_profile_identity_engines() {
    let mut router = make_router(vec![chromium_manifest(), lite_manifest()], &["lite", "chromium"]);
    let mut t = task(
        &mut router,
        TaskOptions {
            identity: true,
            ..Default::default()
        },
    );
    let result = router
        .execute(
            &mut t,
            "page.text",
            |inv| Ok(inv.engine.clone()),
            ExecuteOptions::default(),
        )
        .unwrap();
    assert_eq!(result, "chromium");
}

#[test]
fn effect_classes_default_to_mutate() {
    let mut router = default_router();
    assert_eq!(router.operations.get("page.text").effect, Effect::Observe);
    assert_eq!(router.operations.get("click").effect, Effect::Mutate);
    assert_eq!(router.operations.get("open").effect, Effect::Navigate);
    router
        .operations
        .register("custom.weird", vec!["dom.extract.text".to_string()], None, false)
        .unwrap();
    assert_eq!(router.operations.get("custom.weird").effect, Effect::Mutate);
    assert_eq!(router.operations.get("never.registered").effect, Effect::Mutate);
}

#[test]
fn undeclared_effect_is_treated_as_mutate_and_not_replayed() {
    let mut router = make_router(vec![chromium_manifest(), lite_manifest()], &["lite", "chromium"]);
    router
        .operations
        .register("mystery", vec![], None, false)
        .unwrap();
    let mut t = task(&mut router, TaskOptions::default());
    let calls = Rc::new(RefCell::new(Vec::new()));
    let calls_ref = calls.clone();
    let err = router
        .execute(
            &mut t,
            "mystery",
            move |inv| -> Result<&str, EngineFailure> {
                calls_ref.borrow_mut().push(inv.engine.clone());
                Err(EngineFailure::new("timeout", FailurePhase::AfterDispatch))
            },
            ExecuteOptions::default(),
        )
        .unwrap_err();
    assert_eq!(err.code, "unknown_outcome");
    assert_eq!(calls.borrow().len(), 1);
}

#[test]
fn pre_mutation_reselect_and_post_state_pinning() {
    let mut router = make_router(vec![chromium_manifest(), lite_manifest()], &["lite", "chromium"]);
    let mut t = task(&mut router, TaskOptions::default());
    let first = router
        .execute(&mut t, "page.text", |inv| Ok(inv.engine.clone()), ExecuteOptions::default())
        .unwrap();
    assert_eq!(first, "lite");
    assert!(t.pinned_engine.is_none());
    let shot = router
        .execute(&mut t, "screenshot", |inv| Ok(inv.engine.clone()), ExecuteOptions::default())
        .unwrap();
    assert_eq!(shot, "chromium");
    assert_eq!(router.decisions.last().unwrap()["reason"], "pre_dispatch_reselect");

    let mut pinned = task(&mut router, TaskOptions::default());
    let opened = router
        .execute(&mut pinned, "open", |inv| Ok(inv.engine.clone()), ExecuteOptions::default())
        .unwrap();
    assert_eq!(opened, "lite");
    assert_eq!(pinned.pinned_engine.as_deref(), Some("lite"));
    let called = Rc::new(RefCell::new(0));
    let called_ref = called.clone();
    let err = router
        .execute(
            &mut pinned,
            "click",
            move |_| {
                *called_ref.borrow_mut() += 1;
                Ok("never")
            },
            ExecuteOptions::default(),
        )
        .unwrap_err();
    assert_eq!(err.code, "unsupported_capability");
    assert_eq!(*called.borrow(), 0);
    assert_eq!(pinned.pinned_engine.as_deref(), Some("lite"));

    let err = router
        .execute(
            &mut pinned,
            "page.text",
            |_| Ok("x"),
            ExecuteOptions {
                engine: Some("chromium".to_string()),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert_eq!(err.code, "engine_affinity_violation");
}

#[test]
fn pre_dispatch_timeout_retries_other_engine() {
    let mut router = make_router(vec![chromium_manifest(), lite_manifest()], &["lite", "chromium"]);
    let mut t = task(&mut router, TaskOptions::default());
    let calls = Rc::new(RefCell::new(Vec::new()));
    let calls_ref = calls.clone();
    let result = router
        .execute(
            &mut t,
            "page.text",
            move |inv| {
                calls_ref.borrow_mut().push(inv.engine.clone());
                if inv.engine == "lite" {
                    Err(EngineFailure::new("timeout", FailurePhase::PreDispatch))
                } else {
                    Ok("ok-from-chromium")
                }
            },
            ExecuteOptions::default(),
        )
        .unwrap();
    assert_eq!(result, "ok-from-chromium");
    assert_eq!(*calls.borrow(), vec!["lite", "chromium"]);
    assert_eq!(router.decisions[0]["routeAction"], "retried_other_engine");
}

#[test]
fn post_dispatch_failures_never_replay_mutations() {
    let mut router = make_router(vec![chromium_manifest(), lite_manifest()], &["lite", "chromium"]);
    for (op, failure) in [
        ("open", EngineFailure::new("timeout", FailurePhase::AfterDispatch)),
        ("click", EngineFailure::new("engine_error", FailurePhase::AfterDispatch)),
        ("open", EngineFailure::new("crash", FailurePhase::AfterDispatch)),
    ] {
        let mut t = task(&mut router, TaskOptions::default());
        let calls = Rc::new(RefCell::new(Vec::new()));
        let calls_ref = calls.clone();
        let err = router
            .execute(
                &mut t,
                op,
                move |inv| -> Result<&str, EngineFailure> {
                    calls_ref.borrow_mut().push(inv.engine.clone());
                    Err(failure.clone())
                },
                ExecuteOptions::default(),
            )
            .unwrap_err();
        assert_eq!(err.code, "unknown_outcome", "op {op}");
        assert_eq!(calls.borrow().len(), 1);
    }
}

#[test]
fn observe_timeout_retries_within_deadline() {
    let mut router = make_router(vec![chromium_manifest(), lite_manifest()], &["lite", "chromium"]);
    let mut t = task(&mut router, TaskOptions::default());
    let calls = Rc::new(RefCell::new(Vec::new()));
    let calls_ref = calls.clone();
    let result = router
        .execute(
            &mut t,
            "page.text",
            move |inv| {
                calls_ref.borrow_mut().push(inv.engine.clone());
                if inv.engine == "lite" {
                    Err(EngineFailure::new("timeout", FailurePhase::AfterDispatch))
                } else {
                    Ok("text-from-chromium")
                }
            },
            ExecuteOptions {
                deadline_ms: Some(1000),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(result, "text-from-chromium");
    assert_eq!(*calls.borrow(), vec!["lite", "chromium"]);
}

#[test]
fn explicit_engine_does_not_retry_and_pinned_observe_fails() {
    let mut router = make_router(vec![chromium_manifest(), lite_manifest()], &["chromium", "lite"]);
    let mut t = task(
        &mut router,
        TaskOptions {
            engine: Some("chromium".to_string()),
            ..Default::default()
        },
    );
    let calls = Rc::new(RefCell::new(Vec::new()));
    let calls_ref = calls.clone();
    let err = router
        .execute(
            &mut t,
            "page.text",
            move |inv| -> Result<&str, EngineFailure> {
                calls_ref.borrow_mut().push(inv.engine.clone());
                Err(EngineFailure::new("pre_dispatch_error", FailurePhase::PreDispatch))
            },
            ExecuteOptions::default(),
        )
        .unwrap_err();
    assert_eq!(err.code, "pre_dispatch_error");
    assert_eq!(calls.borrow().len(), 1);

    let mut pinned = task(&mut router, TaskOptions::default());
    router
        .execute(&mut pinned, "open", |inv| Ok(inv.engine.clone()), ExecuteOptions::default())
        .unwrap();
    let called = Rc::new(RefCell::new(0));
    let called_ref = called.clone();
    let err = router
        .execute(
            &mut pinned,
            "page.text",
            move |_| -> Result<&str, EngineFailure> {
                *called_ref.borrow_mut() += 1;
                Err(EngineFailure::new("engine_error", FailurePhase::AfterDispatch))
            },
            ExecuteOptions::default(),
        )
        .unwrap_err();
    assert_eq!(err.code, "engine_error");
    assert_eq!(*called.borrow(), 1);
}

#[test]
fn decisions_record_engine_reason_state_effect_duration() {
    let mut router = default_router();
    let mut t = task(&mut router, TaskOptions::default());
    router
        .execute(
            &mut t,
            "open",
            |_| Ok("ok"),
            ExecuteOptions {
                engine: Some("lite".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    let _ = router
        .plan(&mut t, "page.text", Some("chromium"))
        .unwrap_err();
    assert!(router.decisions.len() >= 2);
    for decision in &router.decisions {
        assert!(decision["engine"].is_string() || decision["engine"].is_null());
        assert!(decision["reason"].is_string());
        let state = decision["dispatchState"].as_str().unwrap();
        assert!(state == "pre_dispatch" || state == "dispatched");
        let effect = decision["effect"].as_str().unwrap();
        assert!(effect == "observe" || effect == "navigate" || effect == "mutate");
        assert!(decision["durationMs"].is_number());
    }
}

#[test]
fn lens_error_supports_details() {
    let err = LensError::new("x", "y", 1).with_details(json!({"a": 1}));
    assert_eq!(err.details.unwrap()["a"], 1);
}

#[test]
fn hit_rate_report_counts_routed_reselected_pinned_and_unknown() {
    let lite = json!({
        "manifestVersion": 1,
        "engine": "lite",
        "engineVersion": "0.0.0",
        "protocol": {"name": "cdp-subset", "version": "0.1", "upstreamRevision": "devtools-protocol-1.3"},
        "capabilities": [{"name": "dom", "operations": ["extract.text"]}, {"name": "fetch", "operations": ["navigate"]}],
        "limits": {}
    });
    let chromium = json!({
        "manifestVersion": 1,
        "engine": "chromium",
        "engineVersion": "0.0.0",
        "protocol": {"name": "cdp", "version": "1.3", "upstreamRevision": "devtools-protocol-1.3"},
        "capabilities": [{"name": "dom", "operations": ["extract.text"]}, {"name": "js", "operations": ["execute"]}, {"name": "fetch", "operations": ["navigate"]}],
        "limits": {}
    });
    let mut registry = EngineRegistry::new();
    registry.register(&lite).unwrap();
    registry.register(&chromium).unwrap();
    let mut router = Router::new(registry, OperationRegistry::new(), vec!["lite".into(), "chromium".into()]);
    let mut task = router.create_task(TaskOptions::default());
    let result = router.execute(
        &mut task,
        "page.text",
        |invocation| {
            assert_eq!(invocation.engine, "lite");
            Ok(json!({"text": "hello"}))
        },
        ExecuteOptions::default(),
    );
    assert!(result.is_ok());

    let mut pinned = router.create_task(TaskOptions::default());
    pinned.pinned_engine = Some("lite".into());
    pinned.has_state = true;
    let missing = router.execute(
        &mut pinned,
        "eval",
        |_| Ok(json!({"unexpected": true})),
        ExecuteOptions::default(),
    );
    assert!(missing.is_err());

    let mut unknown = router.create_task(TaskOptions::default());
    let failed: Result<Value, LensError> = router.execute(
        &mut unknown,
        "open",
        |_invocation| Err(EngineFailure::new("engine_error", FailurePhase::AfterDispatch).with_message("crash")),
        ExecuteOptions::default(),
    );
    assert!(failed.is_err());

    let report = router.hit_rate_report();
    assert_eq!(report["routed"].as_u64().unwrap(), 1, "{report}");
    assert_eq!(report["pinnedFailures"].as_u64().unwrap(), 1, "{report}");
    assert_eq!(report["unknownOutcomes"].as_u64().unwrap(), 1, "{report}");
    assert_eq!(report["totalTasks"].as_u64().unwrap(), 3, "{report}");
    assert!(report["reasons"].as_object().map(|r| r.contains_key("capability_match")).unwrap_or(false), "{report}");
    assert!(report["outcomes"].as_object().map(|r| r.contains_key("unsupported_capability") || r.contains_key("unknown_outcome")).unwrap_or(false), "{report}");
    assert!(report["preDispatchReselected"].is_number());
}

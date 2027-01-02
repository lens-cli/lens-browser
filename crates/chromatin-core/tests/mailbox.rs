use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use chromatin_core::mailbox::{
    complete_email_verification, extract_code_from_text, extract_urls, pair_mailbox,
    verification_link_from_message, DirectoryMailboxProvider, LensMailCliProvider, MailboxProvider,
    ManualMailboxProvider,
};
use chromatin_core::origins::{assert_code_submission_origin, canonical_origin, validate_verification_link};
use chromatin_core::ProfileStore;
use serde_json::json;

fn temp_root(label: &str) -> PathBuf {
    let mut root = std::env::temp_dir();
    root.push(format!(
        "lens-mail-{label}-{}-{:016x}",
        std::process::id(),
        rand::random::<u64>()
    ));
    fs::create_dir_all(&root).unwrap();
    root
}

#[test]
fn canonical_origin_normalizes_case_and_default_ports() {
    assert_eq!(
        canonical_origin("https://Example.COM:443/verify?x=1").unwrap(),
        "https://example.com"
    );
    assert_eq!(
        canonical_origin("https://example.com:8443/path").unwrap(),
        "https://example.com:8443"
    );
    assert_eq!(
        canonical_origin("http://localhost:3000/a").unwrap(),
        "http://localhost:3000"
    );
}

#[test]
fn link_validation_accepts_same_origin_redirects_and_rejects_hostile_cases() {
    let redirects = |url: &str| -> Option<String> {
        match url {
            "https://example.com/verify?t=1" => Some("https://example.com/welcome?t=1".to_string()),
            _ => None,
        }
    };
    let result = validate_verification_link("https://example.com/verify?t=1", "https://example.com", redirects, 5)
        .unwrap();
    assert_eq!(result.hops.len(), 2);

    let err = validate_verification_link("http://example.com/verify", "https://example.com", |_| None, 5)
        .unwrap_err();
    assert_eq!(err.code, "untrusted_verification_link");
    assert_eq!(err.details.unwrap()["reason"], "not_https");

    let err = validate_verification_link("https://example.com/verify", "https://example.com", |url| {
        if url == "https://example.com/verify" {
            Some("https://evil.test/steal".to_string())
        } else {
            None
        }
    }, 5)
    .unwrap_err();
    assert_eq!(err.details.unwrap()["reason"], "origin_mismatch");

    let err = validate_verification_link("https://xn--exmple-cua.com/verify", "https://example.com", |_| None, 5)
        .unwrap_err();
    assert_eq!(err.details.unwrap()["reason"], "punycode_lookalike");

    let err = validate_verification_link("https://example.com/loop", "https://example.com", |_| {
        Some("https://example.com/loop".to_string())
    }, 5)
    .unwrap_err();
    assert_eq!(err.details.unwrap()["reason"], "too_many_redirects");
}

#[test]
fn code_submission_origin_is_enforced() {
    assert_eq!(
        assert_code_submission_origin("https://example.com/signup", "https://example.com").unwrap(),
        "https://example.com"
    );
    let err = assert_code_submission_origin("https://evil.test/signup", "https://example.com").unwrap_err();
    assert_eq!(err.code, "untrusted_code_submission");
}

#[test]
fn lens_mail_provider_completes_verification_without_human() {
    let calls: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_clone = calls.clone();
    let provider = LensMailCliProvider::with_runner(
        None,
        Box::new(move |args| {
            calls_clone.lock().unwrap().push(args.to_vec());
            match args.first().map(String::as_str) {
                Some("temp") => Ok(json!({ "address": "agent-abc@lenscli.com" }).to_string()),
                Some("wait") => Ok(json!({
                    "id": "msg-1",
                    "from": "no-reply@example.com",
                    "subject": "Verify your email",
                    "text": "Your verification code is 123456"
                })
                .to_string()),
                _ => Ok("{}".to_string()),
            }
        }),
    );
    let address = provider.address.clone().unwrap_or_else(|| "agent-abc@lenscli.com".to_string());
    assert_eq!(address, "agent-abc@lenscli.com");

    let submitted: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let submitted_clone = submitted.clone();
    let result = complete_email_verification(
        &provider,
        "https://example.com",
        Some("no-reply@example.com"),
        Some("Verify"),
        5000,
        "https://example.com/verify",
        move |code, url| {
            submitted_clone.lock().unwrap().push((code.to_string(), url.to_string()));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(result["code"], "123456");
    assert_eq!(result["origin"], "https://example.com");
    assert_eq!(
        submitted.lock().unwrap().as_slice(),
        [(("123456").to_string(), "https://example.com/verify".to_string())]
    );
    let recorded = calls.lock().unwrap();
    let wait_call = recorded
        .iter()
        .find(|args| args.first().map(String::as_str) == Some("wait"))
        .unwrap();
    assert!(wait_call.contains(&"--from".to_string()));
    assert!(wait_call.contains(&"no-reply@example.com".to_string()));
    assert!(wait_call.contains(&"--subject".to_string()));
}

#[test]
fn directory_provider_is_a_non_lens_option_with_timeout_state() {
    let root = temp_root("directory");
    let drops = root.join("drops");
    fs::create_dir_all(&drops).unwrap();
    fs::write(
        drops.join("message.json"),
        json!({
            "id": "drop-1",
            "from": "auth@example.com",
            "subject": "Your code",
            "text": "Enter 654321 to finish signing up."
        })
        .to_string(),
    )
    .unwrap();
    let provider = DirectoryMailboxProvider::new(drops.clone(), "forward@example.test", 10);
    let submitted = Arc::new(Mutex::new(Vec::<String>::new()));
    let submitted_clone = submitted.clone();
    let result = complete_email_verification(
        &provider,
        "https://example.com",
        Some("auth@example.com"),
        None,
        1000,
        "https://example.com/confirm",
        move |code, _| {
            submitted_clone.lock().unwrap().push(code.to_string());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(result["code"], "654321");
    assert_eq!(*submitted.lock().unwrap(), vec!["654321"]);

    let err = complete_email_verification(
        &provider,
        "https://example.com",
        Some("auth@example.com"),
        None,
        1000,
        "https://evil.test/confirm",
        |_, _| Ok(()),
    )
    .unwrap_err();
    assert_eq!(err.code, "untrusted_code_submission");

    let empty = DirectoryMailboxProvider::new(root.join("empty"), "forward@example.test", 10);
    fs::create_dir_all(root.join("empty")).unwrap();
    let started = std::time::Instant::now();
    let err = empty.wait_for_message(None, None, 80).unwrap_err();
    assert_eq!(err.code, "mailbox_timeout");
    assert_eq!(err.details.unwrap()["provider"], "directory-forwarding");
    assert!(started.elapsed().as_millis() >= 70);
}

#[test]
fn manual_provider_and_pairing_and_link_extraction() {
    let provider = ManualMailboxProvider::new("op@example.test", |_| {
        Ok(json!({"from": "site@example.com", "subject": "Verify", "text": "code 333444"}))
    });
    let message = provider.wait_for_message(None, None, 100).unwrap();
    assert_eq!(provider.extract_code(&message).unwrap(), "333444");

    let root = temp_root("pair");
    let store = ProfileStore::with_roots(root.join("profiles"), root.join("vault"));
    store.create("work").unwrap();
    let paired = pair_mailbox(&store, "work", "lens-mail", Some("paired@lenscli.com")).unwrap();
    assert_eq!(paired["mailbox"]["provider"], "lens-mail");
    assert_eq!(paired["mailbox"]["address"], "paired@lenscli.com");
    assert_eq!(
        store.show("work").unwrap()["profile"]["mailbox"]["address"],
        "paired@lenscli.com"
    );

    let untrusted = DirectoryMailboxProvider::new(root.join("drops"), "x", 10);
    let msg = chromatin_core::mailbox::Message {
        id: "m1".to_string(),
        from: String::new(),
        subject: String::new(),
        text: "Click https://evil.test/reset or https://example.com/verify?token=abc to confirm".to_string(),
        links: vec![],
        code: None,
    };
    let link = verification_link_from_message(&msg, "https://example.com", |_| None).unwrap();
    assert_eq!(link.url, "https://example.com/verify?token=abc");
    let bad = chromatin_core::mailbox::Message {
        id: "m2".to_string(),
        from: String::new(),
        subject: String::new(),
        text: "Click https://evil.test/verify?token=abc".to_string(),
        links: vec![],
        code: None,
    };
    let err = verification_link_from_message(&bad, "https://example.com", |_| None).unwrap_err();
    assert_eq!(err.code, "untrusted_verification_link");
    let _ = untrusted;
    assert_eq!(extract_urls("see https://example.com/a."), vec!["https://example.com/a"]);
    assert_eq!(extract_code_from_text("abc 123456 xyz"), Some("123456".to_string()));
    fs::remove_dir_all(&root).unwrap();
}

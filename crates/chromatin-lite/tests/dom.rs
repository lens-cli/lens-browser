use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::thread;

use chromatin_core::cdp::CdpClient;
use chromatin_lite::dom::{
    accessibility_snapshot, extract_forms, extract_links, extract_markdown, extract_text,
    extract_title,
};
use serde_json::{Value, json};

fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_chromatin-lite")
}

const FIXTURE: &str = r#"<!doctype html><html><head><title>DOM Fixture</title><style>.hidden{display:none}</style></head><body>
<h1>Fixture Heading</h1>
<p>VISIBLE_TEXT_1</p>
<div style="display:none"><p>HIDDEN_STYLE_TOKEN</p></div>
<div hidden><p>HIDDEN_ATTR_TOKEN</p></div>
<div aria-hidden="true"><p>ARIA_HIDDEN_TOKEN</p></div>
<script>const HIDDEN_SCRIPT_TOKEN = "SCRIPT_TOKEN_1";</script>
<a href="/next">Next Link</a>
<label for="name">Your Name</label><input id="name" name="name" placeholder="name" />
<label for="choice">Pick</label><select id="choice" name="choice"><option value="a">Alpha</option></select>
<textarea name="notes" placeholder="notes"></textarea>
<button type="submit">Submit Button</button>
<img alt="Sample image" src="/x.png" />
</body></html>"#;

#[test]
fn extracts_visible_text_title_links_and_markdown() {
    assert_eq!(extract_title(FIXTURE), "DOM Fixture");
    let text = extract_text(FIXTURE);
    assert!(text.contains("VISIBLE_TEXT_1"), "text: {text}");
    assert!(text.contains("Fixture Heading"));
    for hidden in ["HIDDEN_STYLE_TOKEN", "HIDDEN_ATTR_TOKEN", "ARIA_HIDDEN_TOKEN", "SCRIPT_TOKEN_1"] {
        assert!(!text.contains(hidden), "text leaked hidden content {hidden}: {text}");
    }
    let links = extract_links(FIXTURE);
    assert_eq!(links[0]["href"], "/next");
    assert_eq!(links[0]["text"], "Next Link");
    let markdown = extract_markdown(FIXTURE);
    assert!(markdown.contains("# Fixture Heading"), "md: {markdown}");
    assert!(markdown.contains("[Next Link](/next)"), "md: {markdown}");
}

#[test]
fn extracts_forms_with_labels_and_roles() {
    let forms = extract_forms(FIXTURE);
    let fields = forms.as_array().unwrap();
    let input = fields.iter().find(|field| field["id"] == "name").unwrap();
    assert_eq!(input["label"], "Your Name");
    assert_eq!(input["role"], "input");
    let select = fields.iter().find(|field| field["id"] == "choice").unwrap();
    assert_eq!(select["label"], "Pick");
    assert!(fields.iter().any(|field| field["role"] == "button" && field["text"] == "Submit Button"));
    assert!(fields.iter().any(|field| field["role"] == "textarea"));
}

#[test]
fn snapshot_is_deterministic_with_refs_and_hides_hidden_nodes() {
    let first = accessibility_snapshot(FIXTURE);
    let second = accessibility_snapshot(FIXTURE);
    assert_eq!(first["tree"], second["tree"]);
    let tree = first["tree"].as_str().unwrap();
    assert!(tree.contains("heading \"Fixture Heading\""), "tree: {tree}");
    assert!(tree.contains("link \"Next Link\""), "tree: {tree}");
    assert!(tree.contains("textbox \"name\""), "tree: {tree}");
    assert!(tree.contains("button \"Submit Button\""), "tree: {tree}");
    assert!(tree.contains("img \"Sample image\""), "tree: {tree}");
    assert!(!tree.contains("HIDDEN"));
    let refs = first["refs"].as_object().unwrap();
    assert!(refs.contains_key("e1"));
    assert!(refs.values().any(|value| value["role"] == "button" && value["name"] == "Submit Button"));
}

#[test]
fn serve_fetches_static_pages_and_answers_lp_extraction() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let line = String::from_utf8_lossy(&buffer).lines().next().unwrap_or("").to_string();
            let body = if line.contains("/second") {
                "<!doctype html><html><head><title>Second</title></head><body><p>SECOND_LITE_TOKEN</p></body></html>"
            } else {
                FIXTURE
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });

    let mut child = Command::new(exe())
        .args(["serve", "--port", "0", "--allow-private-network"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(line.trim()).unwrap();
    let endpoint = ready["endpoint"].as_str().unwrap().to_string();

    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let created = cdp
        .send("Target.createTarget", json!({ "url": "about:blank" }), None)
        .unwrap();
    let target_id = created["targetId"].as_str().unwrap().to_string();
    let session = cdp
        .send("Target.attachToTarget", json!({ "targetId": target_id, "flatten": true }), None)
        .unwrap()["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    cdp.send("Page.enable", json!({}), Some(&session)).unwrap();
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/page") }), Some(&session))
        .unwrap();

    let text = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    assert!(text["text"].as_str().unwrap().contains("VISIBLE_TEXT_1"));
    let title = cdp
        .send("Runtime.evaluate", json!({ "expression": "document.title" }), Some(&session))
        .unwrap();
    assert_eq!(title["result"]["value"], "DOM Fixture");
    let snapshot = cdp.send("LP.getSnapshot", json!({}), Some(&session)).unwrap();
    assert!(snapshot["refs"]
        .as_object()
        .unwrap()
        .values()
        .any(|value| value["role"] == "button"));
    let links = cdp.send("LP.getLinks", json!({}), Some(&session)).unwrap();
    assert_eq!(links["links"][0]["href"], "/next");
    let forms = cdp.send("LP.getForms", json!({}), Some(&session)).unwrap();
    assert!(forms["forms"].as_array().unwrap().len() >= 4);

    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/second") }), Some(&session))
        .unwrap();
    let text2 = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    assert!(text2["text"].as_str().unwrap().contains("SECOND_LITE_TOKEN"));
    let title2 = cdp
        .send("Runtime.evaluate", json!({ "expression": "document.title" }), Some(&session))
        .unwrap();
    assert_eq!(title2["result"]["value"], "Second");

    let _ = cdp.send("Browser.close", json!({}), None);
    assert!(child.wait().unwrap().success());
}

#[test]
fn serve_persists_cookies_across_navigations_in_one_target() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let raw = String::from_utf8_lossy(&buffer).to_string();
            let line = raw.lines().next().unwrap_or("").to_string();
            let cookie_header = raw
                .lines()
                .find(|line| line.to_lowercase().starts_with("cookie:"))
                .unwrap_or("")
                .to_string();
            let (body, extra) = if line.contains("/set") {
                (
                    "<html><head><title>Set</title></head><body><p>SET_DONE</p></body></html>".to_string(),
                    "Set-Cookie: sid=persisted; Path=/\r\n".to_string(),
                )
            } else if cookie_header.contains("sid=persisted") {
                ("<html><head><title>Check</title></head><body><p>COOKIE_SEEN</p></body></html>".to_string(), String::new())
            } else {
                ("<html><head><title>Check</title></head><body><p>COOKIE_MISSING</p></body></html>".to_string(), String::new())
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n{}Connection: close\r\n\r\n{}",
                body.len(),
                extra,
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    let mut child = Command::new(exe())
        .args(["serve", "--port", "0", "--allow-private-network"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(line.trim()).unwrap();
    let endpoint = ready["endpoint"].as_str().unwrap().to_string();
    let mut cdp = CdpClient::connect(&endpoint).unwrap();
    let target_id = cdp
        .send("Target.createTarget", json!({ "url": "about:blank" }), None)
        .unwrap()["targetId"]
        .as_str()
        .unwrap()
        .to_string();
    let session = cdp
        .send("Target.attachToTarget", json!({ "targetId": target_id, "flatten": true }), None)
        .unwrap()["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    cdp.send("Page.enable", json!({}), Some(&session)).unwrap();
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/set") }), Some(&session)).unwrap();
    let text_set = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    assert!(text_set["text"].as_str().unwrap().contains("SET_DONE"));
    cdp.send("Page.navigate", json!({ "url": format!("http://127.0.0.1:{port}/check") }), Some(&session)).unwrap();
    let text_check = cdp.send("LP.getText", json!({}), Some(&session)).unwrap();
    assert!(
        text_check["text"].as_str().unwrap().contains("COOKIE_SEEN"),
        "cookie not sent on second navigation: {text_check}"
    );
    let _ = cdp.send("Browser.close", json!({}), None);
    assert!(child.wait().unwrap().success());
}

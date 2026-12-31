use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::cdp::CdpClient;
use crate::error::{EXIT_FAILURE, LensError};

pub const SNAPSHOT_SCRIPT: &str = r#"(() => {
  const refs = {};
  const lines = [];
  let counter = 0;
  if (!document.body) return JSON.stringify({ tree: '', refs });
  const roleFor = (el) => {
    const tag = el.tagName.toLowerCase();
    const explicit = el.getAttribute('role');
    if (explicit) return explicit;
    switch (tag) {
      case 'a': return el.hasAttribute('href') ? 'link' : null;
      case 'button': return 'button';
      case 'input': {
        const t = (el.getAttribute('type') || 'text').toLowerCase();
        if (t === 'hidden') return null;
        if (t === 'checkbox') return 'checkbox';
        if (t === 'radio') return 'radio';
        if (t === 'submit' || t === 'button') return 'button';
        return 'textbox';
      }
      case 'textarea': return 'textbox';
      case 'select': return 'combobox';
      case 'h1': case 'h2': case 'h3': case 'h4': case 'h5': case 'h6': return 'heading';
      case 'img': return el.hasAttribute('alt') ? 'img' : null;
      default: return null;
    }
  };
  const nameFor = (el, role) => {
    const aria = el.getAttribute('aria-label');
    if (aria) return aria.trim();
    if (role === 'textbox' || role === 'checkbox' || role === 'radio' || role === 'combobox') {
      if (el.id) {
        const lab = document.querySelector('label[for="' + CSS.escape(el.id) + '"]');
        if (lab) return (lab.innerText || '').trim();
      }
      return (el.getAttribute('placeholder') || el.getAttribute('name') || '').trim();
    }
    return (el.innerText || el.value || el.getAttribute('title') || el.getAttribute('placeholder') || '').trim().replace(/\s+/g, ' ').slice(0, 120);
  };
  const visible = (el) => {
    const r = el.getBoundingClientRect();
    const s = getComputedStyle(el);
    return r.width > 0 && r.height > 0 && s.visibility !== 'hidden' && s.display !== 'none';
  };
  const selectorFor = (el) => {
    if (el.id) return '#' + CSS.escape(el.id);
    const parts = [];
    let cur = el;
    while (cur && cur.nodeType === 1 && cur !== document.body) {
      const parent = cur.parentElement;
      if (!parent) break;
      const idx = Array.prototype.indexOf.call(parent.children, cur);
      parts.unshift(cur.tagName.toLowerCase() + ':nth-child(' + (idx + 1) + ')');
      cur = parent;
    }
    return parts.join(' > ');
  };
  const walk = (root) => {
    for (const el of root.children) {
      const role = roleFor(el);
      if (role && visible(el)) {
        counter += 1;
        const ref = 'e' + counter;
        const name = nameFor(el, role);
        refs[ref] = { selector: selectorFor(el), tag: el.tagName.toLowerCase(), role, name };
        lines.push('- ' + ref + ' ' + role + (name ? ' "' + name + '"' : ''));
      }
      walk(el);
    }
  };
  walk(document.body);
  return JSON.stringify({ tree: lines.join('\n'), refs });
})()"#;

fn evaluate_string(cdp: &mut CdpClient, session: &str, expression: &str) -> Result<String, LensError> {
    let value = cdp.evaluate(session, expression)?;
    Ok(value.as_str().unwrap_or("").to_string())
}

pub fn wait_ready(cdp: &mut CdpClient, session: &str, timeout_ms: u64) -> Result<(), LensError> {
    let started = Instant::now();
    loop {
        let ready = cdp
            .evaluate(session, "document.readyState === 'complete'")
            .map(|value| value == Value::Bool(true))
            .unwrap_or(false);
        if ready {
            return Ok(());
        }
        if started.elapsed() >= Duration::from_millis(timeout_ms) {
            return Err(LensError::new(
                "page_timeout",
                "Page did not reach readyState=complete before timeout.",
                EXIT_FAILURE,
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

pub fn open_url(cdp: &mut CdpClient, session: &str, url: &str, timeout_ms: u64) -> Result<Value, LensError> {
    cdp.navigate(session, url)?;
    wait_ready(cdp, session, timeout_ms)?;
    let info = cdp.evaluate(
        session,
        "JSON.stringify({ url: location.href, title: document.title })",
    )?;
    let parsed: Value = serde_json::from_str(info.as_str().unwrap_or("{}"))
        .map_err(|err| LensError::failure("page_error", err.to_string()))?;
    Ok(parsed)
}

pub fn page_text(cdp: &mut CdpClient, session: &str) -> Result<String, LensError> {
    evaluate_string(cdp, session, "document.body ? document.body.innerText : ''")
}

pub fn snapshot(cdp: &mut CdpClient, session: &str) -> Result<Value, LensError> {
    let raw = evaluate_string(cdp, session, SNAPSHOT_SCRIPT)?;
    serde_json::from_str(&raw).map_err(|err| LensError::failure("page_error", format!("Invalid snapshot: {err}")))
}

pub fn get_value(cdp: &mut CdpClient, session: &str, what: &str) -> Result<Value, LensError> {
    match what {
        "url" => Ok(cdp.evaluate(session, "location.href")?),
        "title" => Ok(cdp.evaluate(session, "document.title")?),
        "ready" | "state" => Ok(cdp.evaluate(session, "document.readyState")?),
        other => Err(LensError::usage("usage", format!("Unknown get target: {other}"))),
    }
}

pub fn find(cdp: &mut CdpClient, session: &str, query: &str) -> Result<Value, LensError> {
    let snap = snapshot(cdp, session)?;
    let needle = query.to_lowercase();
    let mut matches = Vec::new();
    if let Some(refs) = snap.get("refs").and_then(Value::as_object) {
        for (reference, info) in refs {
            let role = info.get("role").and_then(Value::as_str).unwrap_or("");
            let name = info.get("name").and_then(Value::as_str).unwrap_or("");
            if role.to_lowercase().contains(&needle) || name.to_lowercase().contains(&needle) {
                matches.push(json!({ "ref": reference, "role": role, "name": name }));
            }
        }
    }
    Ok(json!({ "matches": matches }))
}

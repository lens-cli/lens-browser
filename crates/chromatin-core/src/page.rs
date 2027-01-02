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
        "scrollY" => Ok(cdp.evaluate(session, "window.scrollY")?),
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

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

fn resolve_element(cdp: &mut CdpClient, session: &str, selector: &str, action: &str) -> Result<Value, LensError> {
    let expr = format!(
        r#"(() => {{
  const el = document.querySelector({selector});
  if (!el) return JSON.stringify({{ok:false, reason:'missing'}});
  if (!el.isConnected) return JSON.stringify({{ok:false, reason:'detached'}});
  const style = getComputedStyle(el);
  if (style.display === 'none' || style.visibility === 'hidden' || style.visibility === 'collapse') return JSON.stringify({{ok:false, reason:'hidden'}});
  if (el.disabled === true || el.getAttribute('aria-disabled') === 'true') return JSON.stringify({{ok:false, reason:'disabled'}});
  el.scrollIntoView({{block:'center', inline:'center'}});
  const r = el.getBoundingClientRect();
  if (r.width === 0 && r.height === 0) return JSON.stringify({{ok:false, reason:'hidden'}});
  const x = r.left + r.width / 2;
  const y = r.top + r.height / 2;
  if (x < 0 || y < 0 || x > window.innerWidth || y > window.innerHeight) return JSON.stringify({{ok:false, reason:'offscreen', x, y}});
  const hit = document.elementFromPoint(x, y);
  if (hit && hit !== el && !el.contains(hit) && !hit.contains(el)) {{
    const covering = hit.tagName.toLowerCase() + (hit.id ? '#' + hit.id : '');
    return JSON.stringify({{ok:false, reason:'covered', covering}});
  }}
  return JSON.stringify({{ok:true, x, y}});
}})()"#,
        selector = json_string(selector),
    );
    let raw = evaluate_string(cdp, session, &expr)?;
    let parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    if parsed.get("ok").and_then(Value::as_bool) == Some(true) {
        return Ok(parsed);
    }
    let reason = parsed.get("reason").and_then(Value::as_str).unwrap_or("missing");
    let (code, message) = match reason {
        "hidden" => (
            "element_hidden",
            format!("Cannot {action}: element is hidden (display:none, visibility:hidden, or zero-sized). Show it before acting."),
        ),
        "disabled" => (
            "element_disabled",
            format!("Cannot {action}: element is disabled. Wait for it to become enabled or choose another target."),
        ),
        "covered" => (
            "element_covered",
            format!(
                "Cannot {action}: element is covered by {} at its click point. Dismiss the overlay or target the covering element.",
                parsed.get("covering").and_then(Value::as_str).unwrap_or("another element")
            ),
        ),
        "offscreen" => (
            "element_offscreen",
            format!("Cannot {action}: element is outside the viewport even after scrollIntoView. Reposition or scroll it into view."),
        ),
        _ => (
            "stale_ref",
            format!("Cannot {action}: reference is stale or unavailable ({reason}). Take a fresh page.inspect snapshot."),
        ),
    };
    Err(LensError::new(code, message, EXIT_FAILURE)
        .with_details(json!({ "selector": selector, "reason": reason, "covering": parsed.get("covering") })))
}

pub fn click_selector(cdp: &mut CdpClient, session: &str, selector: &str) -> Result<Value, LensError> {
    let point = resolve_element(cdp, session, selector, "click")?;
    let x = point["x"].as_f64().unwrap_or(0.0);
    let y = point["y"].as_f64().unwrap_or(0.0);
    cdp.send(
        "Input.dispatchMouseEvent",
        json!({ "type": "mouseMoved", "x": x, "y": y }),
        Some(session),
    )?;
    cdp.send(
        "Input.dispatchMouseEvent",
        json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1 }),
        Some(session),
    )?;
    cdp.send(
        "Input.dispatchMouseEvent",
        json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1 }),
        Some(session),
    )?;
    thread::sleep(Duration::from_millis(80));
    Ok(json!({ "clicked": true, "x": x, "y": y }))
}

pub fn dblclick_selector(cdp: &mut CdpClient, session: &str, selector: &str) -> Result<Value, LensError> {
    let point = resolve_element(cdp, session, selector, "double-click")?;
    let x = point["x"].as_f64().unwrap_or(0.0);
    let y = point["y"].as_f64().unwrap_or(0.0);
    cdp.send("Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": x, "y": y }), Some(session))?;
    for click_count in 1..=2 {
        cdp.send(
            "Input.dispatchMouseEvent",
            json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": click_count }),
            Some(session),
        )?;
        cdp.send(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": click_count }),
            Some(session),
        )?;
    }
    thread::sleep(Duration::from_millis(80));
    Ok(json!({ "doubleClicked": true, "x": x, "y": y }))
}

pub fn type_selector(cdp: &mut CdpClient, session: &str, selector: &str, text: &str) -> Result<Value, LensError> {
    let _ = resolve_element(cdp, session, selector, "type")?;
    let focus_expr = format!(
        "(() => {{ const el = document.querySelector({selector}); if (!el) return false; el.focus(); return document.activeElement === el; }})()",
        selector = json_string(selector),
    );
    if cdp.evaluate(session, &focus_expr)? != Value::Bool(true) {
        return Err(LensError::failure("focus_failed", "Could not focus target element for typing."));
    }
    cdp.send("Input.insertText", json!({ "text": text }), Some(session))?;
    thread::sleep(Duration::from_millis(60));
    Ok(json!({ "typed": text }))
}

pub fn focus_selector(cdp: &mut CdpClient, session: &str, selector: &str) -> Result<Value, LensError> {
    let _ = resolve_element(cdp, session, selector, "focus")?;
    let expr = format!(
        "(() => {{ const el = document.querySelector({selector}); if (!el) return JSON.stringify({{ok:false}}); el.focus(); return JSON.stringify({{ok: document.activeElement === el, active: document.activeElement ? (document.activeElement.id || document.activeElement.tagName.toLowerCase()) : ''}}); }})()",
        selector = json_string(selector),
    );
    let raw = evaluate_string(cdp, session, &expr)?;
    let parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    if parsed.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(LensError::failure("focus_failed", "Element could not receive focus (may be hidden or inert)."));
    }
    Ok(json!({ "focused": true, "active": parsed["active"] }))
}

fn combo_key(key: &str) -> (String, String, i64, Option<String>) {
    match key {
        "Enter" => ("Enter".into(), "Enter".into(), 13, Some("\r".into())),
        "Tab" => ("Tab".into(), "Tab".into(), 9, None),
        "Escape" | "Esc" => ("Escape".into(), "Escape".into(), 27, None),
        "Backspace" => ("Backspace".into(), "Backspace".into(), 8, None),
        "Delete" => ("Delete".into(), "Delete".into(), 46, None),
        "ArrowUp" => ("ArrowUp".into(), "ArrowUp".into(), 38, None),
        "ArrowDown" => ("ArrowDown".into(), "ArrowDown".into(), 40, None),
        "ArrowLeft" => ("ArrowLeft".into(), "ArrowLeft".into(), 37, None),
        "ArrowRight" => ("ArrowRight".into(), "ArrowRight".into(), 39, None),
        "Space" | " " => (" ".into(), "Space".into(), 32, Some(" ".into())),
        other if other.chars().count() == 1 => {
            let ch = other.chars().next().unwrap();
            if ch.is_ascii_alphabetic() {
                let upper = ch.to_ascii_uppercase();
                (ch.to_string(), format!("Key{upper}"), upper as i64, Some(ch.to_string()))
            } else if ch.is_ascii_digit() {
                (ch.to_string(), format!("Digit{ch}"), ch as i64, Some(ch.to_string()))
            } else {
                (other.to_string(), "Unidentified".into(), 0, Some(other.to_string()))
            }
        }
        other => (other.to_string(), other.to_string(), 0, None),
    }
}

pub fn keyboard_combo(cdp: &mut CdpClient, session: &str, combo: &str) -> Result<Value, LensError> {
    let parts: Vec<String> = combo
        .split('+')
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(LensError::usage("usage", "keyboard requires a key or chord such as Control+A."));
    }
    let mut modifiers = 0u32;
    let mut modifier_keys: Vec<(String, String, i64)> = Vec::new();
    let mut main_key = String::new();
    for part in &parts {
        match part.to_lowercase().as_str() {
            "alt" | "option" => {
                modifiers |= 1;
                modifier_keys.push(("Alt".into(), "AltLeft".into(), 18));
                main_key.clear();
            }
            "control" | "ctrl" => {
                modifiers |= 2;
                modifier_keys.push(("Control".into(), "ControlLeft".into(), 17));
                main_key.clear();
            }
            "meta" | "cmd" | "command" | "super" => {
                modifiers |= 4;
                modifier_keys.push(("Meta".into(), "MetaLeft".into(), 91));
                main_key.clear();
            }
            "shift" => {
                modifiers |= 8;
                modifier_keys.push(("Shift".into(), "ShiftLeft".into(), 16));
                main_key.clear();
            }
            _ => main_key = part.clone(),
        }
    }
    if main_key.is_empty() {
        return Err(LensError::usage("usage", "keyboard chord missing its main key."));
    }
    let (key, code, vk, text) = combo_key(&main_key);
    let mut current_modifiers = 0u32;
    for (key, code, vk) in &modifier_keys {
        current_modifiers |= match key.as_str() {
            "Alt" => 1,
            "Control" => 2,
            "Meta" => 4,
            "Shift" => 8,
            _ => 0,
        };
        cdp.send(
            "Input.dispatchKeyEvent",
            json!({
                "type": "rawKeyDown",
                "key": key,
                "code": code,
                "windowsVirtualKeyCode": vk,
                "nativeVirtualKeyCode": vk,
                "modifiers": current_modifiers,
            }),
            Some(session),
        )?;
    }
    let mut down = json!({
        "type": "keyDown",
        "key": key,
        "code": code,
        "windowsVirtualKeyCode": vk,
        "nativeVirtualKeyCode": vk,
        "modifiers": modifiers,
    });
    if let Some(text) = text {
        if modifiers & (2 | 4) == 0 {
            down["text"] = json!(text);
        }
    }
    cdp.send("Input.dispatchKeyEvent", down, Some(session))?;
    cdp.send(
        "Input.dispatchKeyEvent",
        json!({
            "type": "keyUp",
            "key": key,
            "code": code,
            "windowsVirtualKeyCode": vk,
            "nativeVirtualKeyCode": vk,
            "modifiers": modifiers,
        }),
        Some(session),
    )?;
    for (key, code, vk) in modifier_keys.iter().rev() {
        current_modifiers &= match key.as_str() {
            "Alt" => !1,
            "Control" => !2,
            "Meta" => !4,
            "Shift" => !8,
            _ => !0,
        };
        cdp.send(
            "Input.dispatchKeyEvent",
            json!({
                "type": "keyUp",
                "key": key,
                "code": code,
                "windowsVirtualKeyCode": vk,
                "nativeVirtualKeyCode": vk,
                "modifiers": current_modifiers,
            }),
            Some(session),
        )?;
    }
    thread::sleep(Duration::from_millis(60));
    Ok(json!({ "keyboard": combo, "key": key, "modifiers": modifiers }))
}

pub fn fill_selector(cdp: &mut CdpClient, session: &str, selector: &str, value: &str) -> Result<Value, LensError> {
    let _ = resolve_element(cdp, session, selector, "fill")?;
    let expr = format!(
        "(() => {{ const el = document.querySelector({selector}); if (!el) return JSON.stringify({{ok:false}}); el.focus(); const value = {value}; if (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT') {{ const proto = el.tagName === 'SELECT' ? HTMLSelectElement.prototype : (el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype); const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set; if (setter) setter.call(el, value); else el.value = value; }} else if (el.isContentEditable) {{ el.textContent = value; }} else {{ return JSON.stringify({{ok:false, reason:'not_editable'}}); }} el.dispatchEvent(new Event('input', {{bubbles:true}})); el.dispatchEvent(new Event('change', {{bubbles:true}})); return JSON.stringify({{ok:true}}); }})()",
        selector = json_string(selector),
        value = json_string(value),
    );
    let raw = evaluate_string(cdp, session, &expr)?;
    let parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    if parsed.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(LensError::failure(
            "fill_failed",
            format!("Cannot fill target element: {}", parsed.get("reason").and_then(Value::as_str).unwrap_or("unknown")),
        ));
    }
    Ok(json!({ "filled": true }))
}

pub fn press_key(cdp: &mut CdpClient, session: &str, key: &str) -> Result<Value, LensError> {
    let (code, vk, text) = match key {
        "Enter" => ("Enter", 13, Some("\r")),
        "Tab" => ("Tab", 9, None),
        "Escape" | "Esc" => ("Escape", 27, None),
        "Backspace" => ("Backspace", 8, None),
        "ArrowUp" => ("ArrowUp", 38, None),
        "ArrowDown" => ("ArrowDown", 40, None),
        "ArrowLeft" => ("ArrowLeft", 37, None),
        "ArrowRight" => ("ArrowRight", 39, None),
        "Space" | " " => ("Space", 32, Some(" ")),
        other => (other, 0, None),
    };
    let mut down = json!({
        "type": "keyDown",
        "key": key,
        "code": code,
        "windowsVirtualKeyCode": vk,
        "nativeVirtualKeyCode": vk,
    });
    if let Some(text) = text {
        down["text"] = json!(text);
    }
    cdp.send("Input.dispatchKeyEvent", down, Some(session))?;
    cdp.send(
        "Input.dispatchKeyEvent",
        json!({
            "type": "keyUp",
            "key": key,
            "code": code,
            "windowsVirtualKeyCode": vk,
            "nativeVirtualKeyCode": vk,
        }),
        Some(session),
    )?;
    thread::sleep(Duration::from_millis(60));
    Ok(json!({ "pressed": key }))
}

pub fn scroll(cdp: &mut CdpClient, session: &str, direction: &str, amount: Option<f64>) -> Result<Value, LensError> {
    let delta = match direction {
        "down" => amount.unwrap_or(400.0),
        "up" => -amount.unwrap_or(400.0),
        "top" => {
            let _ = cdp.evaluate(session, "window.scrollTo(0, 0); true")?;
            return Ok(json!({ "direction": "top", "y": 0 }));
        }
        "bottom" => {
            let _ = cdp.evaluate(session, "window.scrollTo(0, document.body.scrollHeight); true")?;
            return Ok(json!({ "direction": "bottom" }));
        }
        other => return Err(LensError::usage("usage", format!("Unknown scroll direction: {other}"))),
    };
    cdp.evaluate(session, &format!("window.scrollBy(0, {delta}); true"))?;
    let y = cdp.evaluate(session, "window.scrollY")?;
    Ok(json!({ "direction": direction, "y": y }))
}


pub fn hover_selector(cdp: &mut CdpClient, session: &str, selector: &str) -> Result<Value, LensError> {
    let point = resolve_element(cdp, session, selector, "hover")?;
    let x = point["x"].as_f64().unwrap_or(0.0);
    let y = point["y"].as_f64().unwrap_or(0.0);
    cdp.send(
        "Input.dispatchMouseEvent",
        json!({ "type": "mouseMoved", "x": x, "y": y }),
        Some(session),
    )?;
    thread::sleep(Duration::from_millis(60));
    Ok(json!({ "hovered": true, "x": x, "y": y }))
}

pub fn select_option(cdp: &mut CdpClient, session: &str, selector: &str, value: &str) -> Result<Value, LensError> {
    let _ = resolve_element(cdp, session, selector, "select")?;
    let expr = format!(
        "(() => {{ const el = document.querySelector({selector}); if (!el || el.tagName !== 'SELECT') return JSON.stringify({{ok:false, reason:'not_select'}}); const wanted = {value}; const options = Array.from(el.options); const option = options.find(o => o.value === wanted) || options.find(o => (o.textContent || '').trim() === wanted); if (!option) return JSON.stringify({{ok:false, reason:'option_not_found'}}); el.value = option.value; el.dispatchEvent(new Event('input', {{bubbles:true}})); el.dispatchEvent(new Event('change', {{bubbles:true}})); return JSON.stringify({{ok:true, value: option.value}}); }})()",
        selector = json_string(selector),
        value = json_string(value),
    );
    let raw = evaluate_string(cdp, session, &expr)?;
    let parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    if parsed.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(LensError::failure(
            "select_failed",
            format!("Cannot select option: {}", parsed.get("reason").and_then(Value::as_str).unwrap_or("unknown")),
        ));
    }
    Ok(json!({ "selected": parsed["value"] }))
}

pub fn set_checked(cdp: &mut CdpClient, session: &str, selector: &str, checked: bool) -> Result<Value, LensError> {
    let _ = resolve_element(cdp, session, selector, "check")?;
    let expr = format!(
        "(() => {{ const el = document.querySelector({selector}); if (!el || (el.tagName !== 'INPUT' || (el.type !== 'checkbox' && el.type !== 'radio'))) return JSON.stringify({{ok:false, reason:'not_checkable'}}); const target = {checked}; if (el.checked !== target) {{ el.click(); }} if (el.checked !== target) {{ el.checked = target; el.dispatchEvent(new Event('input', {{bubbles:true}})); el.dispatchEvent(new Event('change', {{bubbles:true}})); }} return JSON.stringify({{ok:true, checked: el.checked}}); }})()",
        selector = json_string(selector),
        checked = if checked { "true" } else { "false" },
    );
    let raw = evaluate_string(cdp, session, &expr)?;
    let parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    if parsed.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(LensError::failure(
            "check_failed",
            format!("Cannot set checked state: {}", parsed.get("reason").and_then(Value::as_str).unwrap_or("unknown")),
        ));
    }
    Ok(json!({ "checked": parsed["checked"] }))
}

pub fn drag_selectors(cdp: &mut CdpClient, session: &str, from_selector: &str, to_selector: &str) -> Result<Value, LensError> {
    let from = resolve_element(cdp, session, from_selector, "drag")?;
    let to = resolve_element(cdp, session, to_selector, "drag")?;
    let fx = from["x"].as_f64().unwrap_or(0.0);
    let fy = from["y"].as_f64().unwrap_or(0.0);
    let tx = to["x"].as_f64().unwrap_or(0.0);
    let ty = to["y"].as_f64().unwrap_or(0.0);
    cdp.send("Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": fx, "y": fy }), Some(session))?;
    cdp.send(
        "Input.dispatchMouseEvent",
        json!({ "type": "mousePressed", "x": fx, "y": fy, "button": "left", "clickCount": 1 }),
        Some(session),
    )?;
    for step in 1..=5 {
        let ratio = step as f64 / 5.0;
        let x = fx + (tx - fx) * ratio;
        let y = fy + (ty - fy) * ratio;
        cdp.send(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseMoved", "x": x, "y": y, "buttons": 1 }),
            Some(session),
        )?;
        thread::sleep(Duration::from_millis(20));
    }
    cdp.send(
        "Input.dispatchMouseEvent",
        json!({ "type": "mouseReleased", "x": tx, "y": ty, "button": "left", "clickCount": 1 }),
        Some(session),
    )?;
    thread::sleep(Duration::from_millis(60));
    Ok(json!({ "dragged": true, "from": { "x": fx, "y": fy }, "to": { "x": tx, "y": ty } }))
}

pub fn click_coords(cdp: &mut CdpClient, session: &str, x: f64, y: f64) -> Result<Value, LensError> {
    cdp.send("Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": x, "y": y }), Some(session))?;
    cdp.send(
        "Input.dispatchMouseEvent",
        json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1 }),
        Some(session),
    )?;
    cdp.send(
        "Input.dispatchMouseEvent",
        json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1 }),
        Some(session),
    )?;
    thread::sleep(Duration::from_millis(60));
    Ok(json!({ "clicked": true, "x": x, "y": y }))
}

pub fn upload_file(cdp: &mut CdpClient, session: &str, selector: &str, path: &str) -> Result<Value, LensError> {
    if !std::path::Path::new(path).exists() {
        return Err(LensError::failure("file_not_found", format!("Upload file not found: {path}")));
    }
    let _ = resolve_element(cdp, session, selector, "upload")?;
    let expr = format!("document.querySelector({})", json_string(selector));
    let object_id = cdp.evaluate_remote_object(session, &expr)?;
    let Some(object_id) = object_id else {
        return Err(LensError::failure(
            "stale_ref",
            "Cannot upload: reference is stale. Take a fresh page.inspect snapshot.",
        ));
    };
    cdp.send(
        "DOM.setFileInputFiles",
        json!({ "files": [path], "objectId": object_id }),
        Some(session),
    )?;
    thread::sleep(Duration::from_millis(100));
    Ok(json!({ "uploaded": true, "file": path }))
}

pub fn apply_capture_redaction(cdp: &mut CdpClient, session: &str) -> Result<u32, LensError> {
    let script = r#"(() => {
  document.querySelectorAll('.__chromatin_redaction').forEach(el => el.remove());
  const secretPattern = /(token|secret|password|passwd|api[_-]?key|authorization)\s*[:=]\s*\S+/i;
  const targets = [];
  for (const el of Array.from(document.querySelectorAll('body *'))) {
    if (['SCRIPT', 'STYLE', 'NOSCRIPT'].includes(el.tagName)) continue;
    if (el.classList && el.classList.contains('__chromatin_redaction')) continue;
    let sensitive = el.matches('input[type="password"], [data-sensitive], [data-private]');
    if (!sensitive) {
      const own = Array.from(el.childNodes).filter(n => n.nodeType === 3).map(n => n.textContent).join(' ');
      sensitive = secretPattern.test(own);
    }
    if (sensitive) targets.push(el);
  }
  let count = 0;
  for (const el of targets) {
    const r = el.getBoundingClientRect();
    if (r.width === 0 && r.height === 0) continue;
    const overlay = document.createElement('div');
    overlay.className = '__chromatin_redaction';
    overlay.style.position = 'absolute';
    overlay.style.left = (r.left + window.scrollX) + 'px';
    overlay.style.top = (r.top + window.scrollY) + 'px';
    overlay.style.width = r.width + 'px';
    overlay.style.height = r.height + 'px';
    overlay.style.background = '#000';
    overlay.style.zIndex = '2147483647';
    overlay.style.pointerEvents = 'none';
    overlay.style.printColorAdjust = 'exact';
    overlay.style.webkitPrintColorAdjust = 'exact';
    document.documentElement.appendChild(overlay);
    count += 1;
  }
  return count;
})()"#;
    let value = cdp.evaluate(session, script)?;
    Ok(value.as_u64().unwrap_or(0) as u32)
}

pub fn clear_capture_redaction(cdp: &mut CdpClient, session: &str) {
    let _ = cdp.evaluate(session, "document.querySelectorAll('.__chromatin_redaction').forEach(el => el.remove()); true");
}

pub fn screenshot(cdp: &mut CdpClient, session: &str, path: &str) -> Result<Value, LensError> {
    let result = cdp.send("Page.captureScreenshot", json!({ "format": "png" }), Some(session))?;
    let data = result
        .get("data")
        .and_then(Value::as_str)
        .ok_or_else(|| LensError::failure("capture_failed", "Screenshot returned no data."))?;
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data)
        .map_err(|err| LensError::failure("capture_failed", format!("Invalid screenshot data: {err}")))?;
    let target = std::path::Path::new(path);
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(target, &bytes)?;
    Ok(json!({ "file": path, "bytes": bytes.len() }))
}

pub fn pdf(cdp: &mut CdpClient, session: &str, path: &str) -> Result<Value, LensError> {
    let result = cdp.send(
        "Page.printToPDF",
        json!({ "printBackground": true }),
        Some(session),
    )?;
    let data = result
        .get("data")
        .and_then(Value::as_str)
        .ok_or_else(|| LensError::failure("capture_failed", "PDF returned no data."))?;
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data)
        .map_err(|err| LensError::failure("capture_failed", format!("Invalid PDF data: {err}")))?;
    let target = std::path::Path::new(path);
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(target, &bytes)?;
    Ok(json!({ "file": path, "bytes": bytes.len() }))
}

pub fn eval_json(cdp: &mut CdpClient, session: &str, expression: &str) -> Result<Value, LensError> {
    cdp.evaluate(session, expression)
}

pub fn storage_get(cdp: &mut CdpClient, session: &str, key: &str) -> Result<Value, LensError> {
    let expr = format!("localStorage.getItem({})", json_string(key));
    Ok(cdp.evaluate(session, &expr)?)
}

pub fn storage_set(cdp: &mut CdpClient, session: &str, key: &str, value: &str) -> Result<Value, LensError> {
    let expr = format!("(() => {{ localStorage.setItem({}, {}); return true; }})()", json_string(key), json_string(value));
    cdp.evaluate(session, &expr)?;
    Ok(json!({ "key": key, "set": true }))
}

pub fn cookies_get(cdp: &mut CdpClient, session: &str) -> Result<Value, LensError> {
    let cookie = cdp.evaluate(session, "document.cookie")?;
    Ok(json!({ "cookies": cookie }))
}

pub fn cookies_set(cdp: &mut CdpClient, session: &str, cookie: &str) -> Result<Value, LensError> {
    let expr = format!("(() => {{ document.cookie = {}; return document.cookie; }})()", json_string(cookie));
    let result = cdp.evaluate(session, &expr)?;
    Ok(json!({ "cookies": result }))
}


pub fn wait_for_selector(cdp: &mut CdpClient, session: &str, selector: &str, timeout_ms: u64) -> Result<Value, LensError> {
    let expr = format!("Boolean(document.querySelector({}))", json_string(selector));
    let started = Instant::now();
    loop {
        let found = cdp
            .evaluate(session, &expr)
            .map(|value| value == Value::Bool(true))
            .unwrap_or(false);
        if found {
            return Ok(json!({ "found": true, "selector": selector }));
        }
        if started.elapsed() >= Duration::from_millis(timeout_ms) {
            return Err(LensError::new(
                "wait_timeout",
                format!("Selector did not appear before timeout: {selector}"),
                EXIT_FAILURE,
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

pub fn wait_for_text(cdp: &mut CdpClient, session: &str, text: &str, timeout_ms: u64) -> Result<Value, LensError> {
    let expr = format!(
        "(document.body ? document.body.innerText : '').includes({})",
        json_string(text)
    );
    let started = Instant::now();
    loop {
        let found = cdp
            .evaluate(session, &expr)
            .map(|value| value == Value::Bool(true))
            .unwrap_or(false);
        if found {
            return Ok(json!({ "found": true, "text": text }));
        }
        if started.elapsed() >= Duration::from_millis(timeout_ms) {
            return Err(LensError::new(
                "wait_timeout",
                format!("Text did not appear before timeout: {text}"),
                EXIT_FAILURE,
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

pub fn network_requests(cdp: &mut CdpClient, session: &str) -> Result<Value, LensError> {
    let _ = cdp.take_events();
    cdp.send("Network.enable", json!({}), Some(session))?;
    cdp.send("Page.reload", json!({}), Some(session))?;
    thread::sleep(Duration::from_millis(500));
    let _ = cdp.evaluate(session, "document.readyState");
    thread::sleep(Duration::from_millis(150));
    let _ = cdp.evaluate(session, "document.readyState");
    let events = cdp.take_events();
    let mut requests: Vec<Value> = Vec::new();
    let mut responses: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    let mut request_extra: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    let mut response_extra: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    for event in events {
        match event.get("method").and_then(Value::as_str) {
            Some("Network.requestWillBeSent") => {
                let params = event.get("params").cloned().unwrap_or(Value::Null);
                let request = params.get("request").cloned().unwrap_or(Value::Null);
                let request_id = params.get("requestId").and_then(Value::as_str).unwrap_or("").to_string();
                let url = request.get("url").and_then(Value::as_str).unwrap_or("");
                let headers = request
                    .get("headers")
                    .map(crate::redaction::redacted_headers)
                    .unwrap_or_else(|| json!({}));
                requests.push(json!({
                    "requestId": request_id,
                    "url": crate::redaction::redact_url(url),
                    "method": request.get("method").cloned().unwrap_or(Value::Null),
                    "type": params.get("type").cloned().unwrap_or(Value::Null),
                    "requestHeaders": headers,
                }));
            }
            Some("Network.requestWillBeSentExtraInfo") => {
                let params = event.get("params").cloned().unwrap_or(Value::Null);
                let request_id = params.get("requestId").and_then(Value::as_str).unwrap_or("").to_string();
                let headers = params
                    .get("headers")
                    .map(crate::redaction::redacted_headers)
                    .unwrap_or_else(|| json!({}));
                request_extra.insert(request_id, headers);
            }
            Some("Network.responseReceived") => {
                let params = event.get("params").cloned().unwrap_or(Value::Null);
                let response = params.get("response").cloned().unwrap_or(Value::Null);
                let request_id = params.get("requestId").and_then(Value::as_str).unwrap_or("").to_string();
                let headers = response
                    .get("headers")
                    .map(crate::redaction::redacted_headers)
                    .unwrap_or(Value::Null);
                responses.insert(
                    request_id,
                    json!({
                        "status": response.get("status").cloned().unwrap_or(Value::Null),
                        "headers": headers,
                    }),
                );
            }
            Some("Network.responseReceivedExtraInfo") => {
                let params = event.get("params").cloned().unwrap_or(Value::Null);
                let request_id = params.get("requestId").and_then(Value::as_str).unwrap_or("").to_string();
                let headers = params
                    .get("headers")
                    .map(crate::redaction::redacted_headers)
                    .unwrap_or_else(|| json!({}));
                response_extra.insert(
                    request_id,
                    json!({
                        "status": params.get("statusCode").cloned().unwrap_or(Value::Null),
                        "headers": headers,
                    }),
                );
            }
            _ => {}
        }
    }
    for request in &mut requests {
        if let Some(object) = request.as_object_mut() {
            let id = object
                .get("requestId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if let (Some(Value::Object(base)), Some(Value::Object(extra))) = (
                object.get_mut("requestHeaders"),
                request_extra.get(&id),
            ) {
                for (key, value) in extra {
                    base.insert(key.clone(), value.clone());
                }
            }
            let mut response = responses.get(&id).cloned().unwrap_or(Value::Null);
            if let (Some(Value::Object(base)), Some(extra)) = (
                response.get_mut("headers"),
                response_extra.get(&id),
            ) {
                if let Some(extra_headers) = extra.get("headers").and_then(Value::as_object) {
                    for (key, value) in extra_headers {
                        base.insert(key.clone(), value.clone());
                    }
                }
                if let Some(status) = extra.get("status").filter(|value| !value.is_null()) {
                    response["status"] = status.clone();
                }
            }
            object.insert("response".to_string(), response);
            object.remove("requestId");
        }
    }
    Ok(json!({ "requests": requests, "redacted": true }))
}

pub fn image_diff(path_a: &str, path_b: &str) -> Result<Value, LensError> {
    fn decode(path: &str) -> Result<(u32, u32, Vec<u8>), LensError> {
        let file = std::fs::File::open(path)
            .map_err(|err| LensError::failure("image_read_failed", format!("Cannot open {path}: {err}")))?;
        let decoder = png::Decoder::new(std::io::BufReader::new(file));
        let mut reader = decoder
            .read_info()
            .map_err(|err| LensError::failure("image_read_failed", format!("Invalid PNG {path}: {err}")))?;
        let mut buffer = vec![0u8; reader.output_buffer_size()];
        let info = reader
            .next_frame(&mut buffer)
            .map_err(|err| LensError::failure("image_read_failed", format!("Cannot decode {path}: {err}")))?;
        let bytes = buffer[..info.buffer_size()].to_vec();
        Ok((info.width, info.height, bytes))
    }
    let (wa, ha, da) = decode(path_a)?;
    let (wb, hb, db) = decode(path_b)?;
    if wa != wb || ha != hb {
        return Ok(json!({
            "sameSize": false,
            "width": [wa, wb],
            "height": [ha, hb],
            "changed": true,
        }));
    }
    let channels = if da.len() == (wa as usize * ha as usize * 4) { 4 } else { 3 };
    let total = (wa as usize * ha as usize) as u64;
    let mut diff_pixels: u64 = 0;
    let max = da.len().min(db.len());
    let mut index = 0;
    while index + channels <= max {
        if da[index..index + channels] != db[index..index + channels] {
            diff_pixels += 1;
        }
        index += channels;
    }
    Ok(json!({
        "sameSize": true,
        "width": wa,
        "height": ha,
        "totalPixels": total,
        "diffPixels": diff_pixels,
        "ratio": if total == 0 { 0.0 } else { diff_pixels as f64 / total as f64 },
        "changed": diff_pixels > 0,
    }))
}

pub fn console_messages(cdp: &mut CdpClient, session: &str) -> Result<Value, LensError> {
    let _ = cdp.take_events();
    cdp.send("Runtime.enable", json!({}), Some(session))?;
    cdp.send("Log.enable", json!({}), Some(session))?;
    cdp.send("Page.reload", json!({}), Some(session))?;
    thread::sleep(Duration::from_millis(500));
    let _ = cdp.evaluate(session, "document.readyState");
    thread::sleep(Duration::from_millis(150));
    let _ = cdp.evaluate(session, "document.readyState");
    let events = cdp.take_events();
    let mut messages = Vec::new();
    let mut errors = Vec::new();
    for event in events {
        match event.get("method").and_then(Value::as_str) {
            Some("Runtime.consoleAPICalled") => {
                let params = event.get("params").cloned().unwrap_or(Value::Null);
                let kind = params.get("type").and_then(Value::as_str).unwrap_or("log").to_string();
                let text = params
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|args| {
                        args.iter()
                            .map(|arg| {
                                arg.get("value")
                                    .map(|value| match value {
                                        Value::String(text) => text.clone(),
                                        other => other.to_string(),
                                    })
                                    .or_else(|| arg.get("description").and_then(Value::as_str).map(str::to_string))
                                    .unwrap_or_default()
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                let text = crate::redaction::redact_text(&text);
                messages.push(json!({ "level": kind, "text": text }));
                if kind == "error" || kind == "assert" {
                    errors.push(json!({ "level": kind, "text": messages.last().unwrap()["text"].clone() }));
                }
            }
            Some("Runtime.exceptionThrown") => {
                let text = event
                    .get("params")
                    .and_then(|params| params.get("exceptionDetails"))
                    .and_then(|details| details.get("exception"))
                    .and_then(|exception| exception.get("description"))
                    .and_then(Value::as_str)
                    .unwrap_or("Uncaught exception")
                    .to_string();
                let text = crate::redaction::redact_text(&text);
                errors.push(json!({ "level": "exception", "text": text }));
            }
            Some("Log.entryAdded") => {
                let entry = event.get("params").and_then(|params| params.get("entry")).cloned().unwrap_or(Value::Null);
                let level = entry.get("level").and_then(Value::as_str).unwrap_or("info").to_string();
                let text = crate::redaction::redact_text(entry.get("text").and_then(Value::as_str).unwrap_or(""));
                messages.push(json!({ "level": level, "text": text }));
                if level == "error" {
                    errors.push(json!({ "level": "error", "text": text }));
                }
            }
            _ => {}
        }
    }
    Ok(json!({ "messages": messages, "errors": errors }))
}


pub fn list_frames(cdp: &mut CdpClient, session: &str) -> Result<Value, LensError> {
    let tree = cdp.send("Page.getFrameTree", json!({}), Some(session))?;
    fn flatten(frame: &Value, parent: Option<&str>, out: &mut Vec<Value>) {
        let node = frame.get("frame").cloned().unwrap_or(Value::Null);
        let id = node.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        let mut item = json!({
            "id": id,
            "parentId": parent,
            "name": node.get("name").cloned().unwrap_or(Value::Null),
            "url": crate::redaction::redact_url(node.get("url").and_then(Value::as_str).unwrap_or("")),
            "mimeType": node.get("mimeType").cloned().unwrap_or(Value::Null),
        });
        if let Some(origin) = node.get("securityOrigin") {
            item["securityOrigin"] = json!(crate::redaction::redact_url(origin.as_str().unwrap_or("")));
        }
        out.push(item);
        if let Some(children) = frame.get("childFrames").and_then(Value::as_array) {
            for child in children {
                flatten(child, Some(id.as_str()), out);
            }
        }
    }
    let mut frames = Vec::new();
    if let Some(root) = tree.get("frameTree") {
        flatten(root, None, &mut frames);
    }
    Ok(Value::Array(frames))
}

pub fn frame_evaluate(
    cdp: &mut CdpClient,
    session: &str,
    frame_ref: &str,
    expression: &str,
) -> Result<Value, LensError> {
    let frames = list_frames(cdp, session)?;
    let frame = frames
        .as_array()
        .and_then(|items| {
            items.iter().find(|frame| {
                let id = frame.get("id").and_then(Value::as_str).unwrap_or("");
                let name = frame.get("name").and_then(Value::as_str).unwrap_or("");
                let url = frame.get("url").and_then(Value::as_str).unwrap_or("");
                id == frame_ref || (!name.is_empty() && name == frame_ref) || (!url.is_empty() && (url == frame_ref || url.contains(frame_ref)))
            })
        })
        .cloned()
        .ok_or_else(|| {
            LensError::failure(
                "frame_not_found",
                format!("No frame matches \"{frame_ref}\". Use page.frames to list frames."),
            )
            .with_details(json!({ "frames": frames }))
        })?;
    let frame_id = frame.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    let world = cdp.send(
        "Page.createIsolatedWorld",
        json!({ "frameId": frame_id, "worldName": "lens", "grantUniveralAccess": true }),
        Some(session),
    )?;
    let context_id = world
        .get("executionContextId")
        .and_then(Value::as_i64)
        .ok_or_else(|| LensError::failure("frame_error", "Frame execution context was not created."))?;
    let result = cdp.send(
        "Runtime.evaluate",
        json!({
            "expression": expression,
            "contextId": context_id,
            "returnByValue": true,
            "awaitPromise": true,
        }),
        Some(session),
    )?;
    if let Some(exception) = result.get("exceptionDetails") {
        return Err(LensError::failure(
            "frame_evaluate",
            format!("Frame evaluation failed: {exception}"),
        ));
    }
    Ok(result
        .get("result")
        .and_then(|value| value.get("value"))
        .cloned()
        .unwrap_or(Value::Null))
}

fn network_pattern_match(pattern: &str, url: &str) -> bool {
    if pattern == "*" || pattern.is_empty() {
        return true;
    }
    if !pattern.contains('*') {
        return url.contains(pattern);
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    let mut position = 0usize;
    for (index, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        match url[position..].find(part) {
            Some(found) => {
                if index == 0 && found != 0 {
                    return false;
                }
                position += found + part.len();
            }
            None => return false,
        }
    }
    parts.last().map(|last| last.is_empty() || url.ends_with(last)).unwrap_or(true)
}

pub fn wait_for_network(
    cdp: &mut CdpClient,
    session: &str,
    pattern: &str,
    timeout_ms: u64,
) -> Result<Value, LensError> {
    let started = Instant::now();
    loop {
        let raw = evaluate_string(
            cdp,
            session,
            "JSON.stringify(performance.getEntriesByType('resource').map(entry => entry.name))",
        )?;
        let entries: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
        if let Some(matched) = entries.iter().find(|url| network_pattern_match(pattern, url)) {
            return Ok(json!({
                "matched": true,
                "url": crate::redaction::redact_url(matched),
                "waitedMs": started.elapsed().as_secs_f64() * 1000.0,
            }));
        }
        if started.elapsed() >= Duration::from_millis(timeout_ms) {
            return Err(LensError::new(
                "wait_timeout",
                format!("Timed out waiting for network request matching \"{pattern}\" after {timeout_ms} ms."),
                crate::error::EXIT_TIMEOUT,
            )
            .with_details(json!({ "pattern": pattern, "resources": entries.len() })));
        }
        thread::sleep(Duration::from_millis(80));
    }
}

pub const WEBMCP_SHIM: &str = r#"(() => {
  const record = (context) => { window.__lensWebMcpContext = context || { tools: [] }; };
  const holder = {
    tools: [],
    provideContext(context) { this.tools = Array.isArray(context && context.tools) ? context.tools : []; record(context); },
    registerTool(tool) { if (tool && tool.name) { this.tools = this.tools.filter(existing => existing.name !== tool.name); this.tools.push(tool); } record({ tools: this.tools }); },
    unregisterTool(name) { this.tools = this.tools.filter(existing => existing.name !== name); record({ tools: this.tools }); }
  };
  let target = null;
  try { target = navigator.modelContext; } catch (_) {}
  if (!target) {
    try { Object.defineProperty(navigator, 'modelContext', { value: holder, configurable: true }); target = holder; } catch (_) {}
    if (!target) {
      try { Object.defineProperty(Navigator.prototype, 'modelContext', { get() { return holder; }, configurable: true }); target = holder; } catch (_) {}
    }
  }
  if (target) {
    const original = typeof target.provideContext === 'function' ? target.provideContext.bind(target) : null;
    const wrapped = function(context) { record(context); if (original) { try { return original(context); } catch (_) { return undefined; } } return undefined; };
    let patched = false;
    try { Object.defineProperty(target, 'provideContext', { value: wrapped, configurable: true, writable: true }); patched = true; } catch (_) {}
    if (!patched) { try { target.provideContext = wrapped; patched = true; } catch (_) {} }
    let proto = Object.getPrototypeOf(target);
    while (proto && !patched) {
      if (Object.prototype.hasOwnProperty.call(proto, 'provideContext')) {
        try { Object.defineProperty(proto, 'provideContext', { value: wrapped, configurable: true, writable: true }); patched = true; } catch (_) {}
      }
      proto = Object.getPrototypeOf(proto);
    }
  }
})();"#;

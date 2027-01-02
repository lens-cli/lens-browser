use serde_json::{Map, Value};

fn sensitive_key(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "authorization"
            | "proxy-authorization"
            | "cookie"
            | "set-cookie"
            | "x-api-key"
            | "api-key"
            | "apikey"
            | "x-auth-token"
            | "x-session-token"
            | "x-csrf-token"
            | "x-xsrf-token"
            | "password"
            | "passwd"
            | "token"
            | "secret"
            | "access_token"
            | "refresh_token"
            | "id_token"
            | "session"
            | "auth"
    ) || lower.ends_with("_token")
        || lower.ends_with("_secret")
        || lower.ends_with("_password")
        || lower.ends_with("-token")
        || lower.ends_with("-secret")
        || lower.ends_with("-key")
        || lower.contains("api_key")
        || lower.contains("apikey")
}

pub fn redact_url(input: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(input) else {
        return redact_urls_in_text(input);
    };
    if !parsed.username().is_empty() {
        let _ = parsed.set_username("[REDACTED]");
    }
    if parsed.password().is_some() {
        let _ = parsed.set_password(Some("[REDACTED]"));
    }
    let pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(key, value)| {
            if sensitive_key(&key) {
                (key.into_owned(), "[REDACTED]".to_string())
            } else {
                (key.into_owned(), value.into_owned())
            }
        })
        .collect();
    if !pairs.is_empty() {
        parsed.query_pairs_mut().clear();
        for (key, value) in pairs {
            parsed.query_pairs_mut().append_pair(&key, &value);
        }
    }
    if let Some(fragment) = parsed.fragment() {
        if fragment.to_ascii_lowercase().contains("token=") || fragment.to_ascii_lowercase().contains("secret=") {
            parsed.set_fragment(Some("[REDACTED]"));
        }
    }
    parsed.to_string()
}

pub fn redact_urls_in_text(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let http = rest.find("http://");
        let https = rest.find("https://");
        let start = match (http, https) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let Some(start) = start else {
            output.push_str(rest);
            break;
        };
        output.push_str(&rest[..start]);
        let tail = &rest[start..];
        let end = tail
            .char_indices()
            .find(|(_, ch)| ch.is_whitespace() || matches!(ch, '"' | '\'' | ')' | ']' | '}' | ',' | ';'))
            .map(|(index, _)| index)
            .unwrap_or(tail.len());
        let token = &tail[..end];
        output.push_str(&redact_url(token));
        rest = &tail[end..];
    }
    output
}

pub fn redacted_headers(headers: &Value) -> Value {
    let Some(map) = headers.as_object() else {
        return headers.clone();
    };
    let mut out = Map::new();
    for (name, value) in map {
        let key = name.to_ascii_lowercase();
        if sensitive_key(&key) {
            out.insert(key, Value::String("[REDACTED]".to_string()));
        } else {
            let redacted = match value {
                Value::String(text) => Value::String(redact_text(text)),
                other => redact_json(other),
            };
            out.insert(key, redacted);
        }
    }
    Value::Object(out)
}

pub fn redact_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, item) in map {
                if sensitive_key(key) && !matches!(item, Value::Object(_) | Value::Array(_)) {
                    out.insert(key.clone(), Value::String("[REDACTED]".to_string()));
                } else if key.eq_ignore_ascii_case("url") || key.eq_ignore_ascii_case("requestUrl") || key.eq_ignore_ascii_case("documentURL") {
                    out.insert(
                        key.clone(),
                        match item {
                            Value::String(text) => Value::String(redact_url(text)),
                            other => redact_json(other),
                        },
                    );
                } else if key.eq_ignore_ascii_case("headers") || key.eq_ignore_ascii_case("requestHeaders") || key.eq_ignore_ascii_case("responseHeaders") {
                    out.insert(key.clone(), redacted_headers(item));
                } else {
                    out.insert(key.clone(), redact_json(item));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_json).collect()),
        Value::String(text) => Value::String(redact_text(text)),
        other => other.clone(),
    }
}


pub fn redact_text(text: &str) -> String {
    let with_urls = redact_urls_in_text(text);
    let parts: Vec<&str> = with_urls.split_whitespace().collect();
    let mut out: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < parts.len() {
        let raw = parts[index];
        let cleaned = raw.trim_matches(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_' && ch != '-' && ch != ':' && ch != '=');
        if let Some((key, _)) = cleaned.split_once('=') {
            let key = key.trim_end_matches(':');
            if sensitive_key(key) {
                out.push("[REDACTED]".to_string());
                index += 1;
                continue;
            }
        }
        if let Some(key) = cleaned.strip_suffix(':') {
            if sensitive_key(key) {
                out.push(raw.to_string());
                index += 1;
                if index < parts.len() && parts[index].eq_ignore_ascii_case("bearer") {
                    out.push(parts[index].to_string());
                    index += 1;
                }
                if index < parts.len() {
                    out.push("[REDACTED]".to_string());
                    index += 1;
                }
                continue;
            }
        }
        if raw.eq_ignore_ascii_case("bearer") && index + 1 < parts.len() {
            out.push(raw.to_string());
            out.push("[REDACTED]".to_string());
            index += 2;
            continue;
        }
        out.push(raw.to_string());
        index += 1;
    }
    out.join(" ")
}

use std::net::TcpStream;

use serde_json::{Value, json};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message, WebSocket, connect};

use crate::error::{EXIT_FAILURE, LensError};

pub struct CdpClient {
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    pub events: Vec<Value>,
    pub route_rules: Vec<Value>,
    pub dialog_policy: Option<Value>,
}

impl CdpClient {
    pub fn connect(ws_url: &str) -> Result<Self, LensError> {
        let request = ws_url
            .into_client_request()
            .map_err(|err| LensError::new("cdp_connect", format!("Invalid CDP endpoint URL: {err}"), EXIT_FAILURE))?;
        let (socket, _) = connect(request)
            .map_err(|err| LensError::new("cdp_connect", format!("CDP connect failed: {err}"), EXIT_FAILURE))?;
        Ok(Self {
            socket,
            next_id: 1,
            events: Vec::new(),
            route_rules: Vec::new(),
            dialog_policy: None,
        })
    }

    pub fn connect_with_auth(ws_url: &str, bearer: Option<&str>) -> Result<Self, LensError> {
        let mut request = ws_url
            .into_client_request()
            .map_err(|err| LensError::new("cdp_connect", format!("Invalid CDP endpoint URL: {err}"), EXIT_FAILURE))?;
        if let Some(token) = bearer {
            let value = tungstenite::http::HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| LensError::new("cdp_connect", "Provider credential contains invalid header characters.", EXIT_FAILURE))?;
            request.headers_mut().insert("authorization", value);
        }
        let (socket, _) = connect(request)
            .map_err(|err| LensError::new("cdp_connect", format!("CDP connect failed: {err}"), EXIT_FAILURE))?;
        Ok(Self {
            socket,
            next_id: 1,
            events: Vec::new(),
            route_rules: Vec::new(),
            dialog_policy: None,
        })
    }

    pub fn send(&mut self, method: &str, params: Value, session_id: Option<&str>) -> Result<Value, LensError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session_id {
            message["sessionId"] = json!(session);
        }
        self.socket
            .send(Message::Text(message.to_string().into()))
            .map_err(|err| LensError::new("cdp_send", format!("CDP send failed: {err}"), EXIT_FAILURE))?;
        loop {
            let incoming = self
                .socket
                .read()
                .map_err(|err| LensError::new("cdp_read", format!("CDP read failed: {err}"), EXIT_FAILURE))?;
            match incoming {
                Message::Text(text) => {
                    let value: Value = serde_json::from_str(text.as_str())
                        .map_err(|err| LensError::new("cdp_json", err.to_string(), EXIT_FAILURE))?;
                    if value.get("id").is_none() {
                        if self.handle_cdp_event(&value).is_err() {
                            self.events.push(value);
                        } else {
                            self.events.push(value.clone());
                        }
                        continue;
                    }
                    if value.get("id").and_then(Value::as_u64) == Some(id) {
                        if let Some(error) = value.get("error") {
                            return Err(LensError::new(
                                "cdp_error",
                                format!("CDP {method} failed: {error}"),
                                EXIT_FAILURE,
                            ));
                        }
                        return Ok(value.get("result").cloned().unwrap_or(Value::Null));
                    }
                    self.events.push(value);
                }
                Message::Close(_) => {
                    return Err(LensError::new("cdp_closed", "CDP connection closed.", EXIT_FAILURE));
                }
                _ => {}
            }
        }
    }

    pub fn new_page(&mut self, url: &str) -> Result<(String, String), LensError> {
        let target = self.send("Target.createTarget", json!({ "url": url }), None)?;
        let target_id = target
            .get("targetId")
            .and_then(Value::as_str)
            .ok_or_else(|| LensError::new("cdp_error", "No targetId returned.", EXIT_FAILURE))?
            .to_string();
        let attached = self.send(
            "Target.attachToTarget",
            json!({ "targetId": target_id, "flatten": true }),
            None,
        )?;
        let session_id = attached
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| LensError::new("cdp_error", "No sessionId returned.", EXIT_FAILURE))?
            .to_string();
        self.send("Page.enable", json!({}), Some(&session_id))?;
        Ok((target_id, session_id))
    }

    pub fn navigate(&mut self, session_id: &str, url: &str) -> Result<Value, LensError> {
        self.send("Page.navigate", json!({ "url": url }), Some(session_id))
    }

    pub fn evaluate(&mut self, session_id: &str, expression: &str) -> Result<Value, LensError> {
        let result = self.send(
            "Runtime.evaluate",
            json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }),
            Some(session_id),
        )?;
        if let Some(exception) = result.get("exceptionDetails") {
            return Err(LensError::new(
                "cdp_evaluate",
                format!("Page evaluation failed: {exception}"),
                EXIT_FAILURE,
            ));
        }
        Ok(result
            .get("result")
            .and_then(|value| value.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }

    pub fn evaluate_remote_object(&mut self, session_id: &str, expression: &str) -> Result<Option<String>, LensError> {
        let result = self.send(
            "Runtime.evaluate",
            json!({ "expression": expression, "returnByValue": false }),
            Some(session_id),
        )?;
        Ok(result
            .get("result")
            .and_then(|value| value.get("objectId"))
            .and_then(Value::as_str)
            .map(str::to_string))
    }

    fn send_raw(&mut self, method: &str, params: Value, session_id: Option<&str>) -> Result<(), LensError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session_id {
            message["sessionId"] = json!(session);
        }
        self.socket
            .send(Message::Text(message.to_string().into()))
            .map_err(|err| LensError::new("cdp_send", format!("CDP send failed: {err}"), EXIT_FAILURE))
    }

    fn handle_cdp_event(&mut self, event: &Value) -> Result<(), LensError> {
        let method = event.get("method").and_then(Value::as_str).unwrap_or("");
        let params = event.get("params").cloned().unwrap_or(json!({}));
        if method == "Fetch.requestPaused" {
            if self.route_rules.is_empty() {
                return Ok(());
            }
            let event_session = event.get("sessionId").and_then(Value::as_str);
            let request_id = params.get("requestId").and_then(Value::as_str).unwrap_or("");
            if request_id.is_empty() {
                return Ok(());
            }
            let url = params.get("request").and_then(|request| request.get("url")).and_then(Value::as_str).unwrap_or("");
            let rule = self
                .route_rules
                .iter()
                .find(|rule| {
                    let pattern = rule.get("pattern").and_then(Value::as_str).unwrap_or("*");
                    glob_match(pattern, url)
                })
                .cloned();
            match rule {
                Some(rule) if rule.get("action").and_then(Value::as_str) == Some("block") => {
                    self.send_raw(
                        "Fetch.failRequest",
                        json!({ "requestId": request_id, "errorReason": "BlockedByClient" }),
                        event_session,
                    )?;
                }
                Some(rule) if rule.get("action").and_then(Value::as_str) == Some("mock") => {
                    let status = rule.get("status").and_then(Value::as_u64).unwrap_or(200);
                    let body = rule.get("body").and_then(Value::as_str).unwrap_or("");
                    let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, body.as_bytes());
                    let mut headers: Vec<Value> = rule
                        .get("headers")
                        .and_then(Value::as_object)
                        .map(|map| {
                            map.iter()
                                .map(|(name, value)| json!({ "name": name, "value": value.as_str().unwrap_or("") }))
                                .collect()
                        })
                        .unwrap_or_default();
                    if !headers.iter().any(|header| header["name"].as_str().map(|name| name.eq_ignore_ascii_case("content-type")).unwrap_or(false)) {
                        headers.push(json!({ "name": "Content-Type", "value": "text/html; charset=utf-8" }));
                    }
                    self.send_raw(
                        "Fetch.fulfillRequest",
                        json!({
                            "requestId": request_id,
                            "responseCode": status,
                            "responseHeaders": headers,
                            "body": encoded,
                        }),
                        event_session,
                    )?;
                }
                _ => {
                    self.send_raw(
                        "Fetch.continueRequest",
                        json!({ "requestId": request_id }),
                        event_session,
                    )?;
                }
            }
            return Ok(());
        }
        if method == "Page.javascriptDialogOpening" {
            if let Some(policy) = &self.dialog_policy {
                let accept = policy.get("accept").and_then(Value::as_bool).unwrap_or(false);
                let mut params = json!({ "accept": accept });
                if let Some(text) = policy.get("promptText").and_then(Value::as_str) {
                    params["promptText"] = json!(text);
                }
                self.send_raw("Page.handleJavaScriptDialog", params, event.get("sessionId").and_then(Value::as_str))?;
                return Ok(());
            }
        }
        Ok(())
    }

    pub fn take_events(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.events)
    }

    pub fn close(mut self) {
        let _ = self.socket.close(None);
        let _ = self.socket.flush();
    }
}


fn glob_match(pattern: &str, text: &str) -> bool {
    if pattern == "*" || pattern.is_empty() {
        return true;
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return text.contains(pattern);
    }
    let mut position = 0usize;
    for (index, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        match text[position..].find(part) {
            Some(found) => {
                if index == 0 && found != 0 {
                    return false;
                }
                position += found + part.len();
            }
            None => return false,
        }
    }
    if let Some(last) = parts.last() {
        if !last.is_empty() && !text.ends_with(last) {
            return false;
        }
    }
    true
}

use std::net::TcpStream;

use serde_json::{Value, json};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket, connect};

use crate::error::{EXIT_FAILURE, LensError};

pub struct CdpClient {
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    pub events: Vec<Value>,
}

impl CdpClient {
    pub fn connect(ws_url: &str) -> Result<Self, LensError> {
        let (socket, _) = connect(ws_url)
            .map_err(|err| LensError::new("cdp_connect", format!("CDP connect failed: {err}"), EXIT_FAILURE))?;
        Ok(Self {
            socket,
            next_id: 1,
            events: Vec::new(),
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

    pub fn take_events(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.events)
    }

    pub fn close(mut self) {
        let _ = self.socket.close(None);
        let _ = self.socket.flush();
    }
}

pub mod stdio;
pub mod tools;

use serde_json::{json, Value};

use crate::db::models::MissionSlot;
use crate::db::Db;
use crate::mission::AppState;

/// Resolved MCP caller identity. A per-slot token (or the pane-identity
/// fallback after a herdr restore) wins; otherwise explicit tool args / the
/// QOO_MISSION_ID / QOO_SLOT_NAME env supply the mission and slot.
#[derive(Debug, Clone, Default)]
pub struct Identity {
    pub slot: Option<MissionSlot>,
    pub mission_id: Option<String>,
    pub slot_name: Option<String>,
}

impl Identity {
    pub fn from_env(db: &Db) -> Self {
        if let Ok(token) = std::env::var("QOO_TOKEN") {
            let token = token.trim();
            if !token.is_empty() {
                if let Some(slot) = db.slot_by_token(token) {
                    return Self {
                        slot: Some(slot),
                        ..Default::default()
                    };
                }
            }
        }
        // Fallback when a restore dropped the pane env: (socket, pane id).
        if let (Ok(socket), Ok(pane)) = (
            std::env::var("HERDR_SOCKET_PATH"),
            std::env::var("HERDR_PANE_ID"),
        ) {
            if !socket.is_empty() && !pane.is_empty() {
                if let Some(slot) = db.slot_by_pane(&socket, &pane) {
                    return Self {
                        slot: Some(slot),
                        ..Default::default()
                    };
                }
            }
        }
        Self {
            slot: None,
            mission_id: std::env::var("QOO_MISSION_ID")
                .ok()
                .filter(|s| !s.is_empty()),
            slot_name: std::env::var("QOO_SLOT_NAME")
                .ok()
                .filter(|s| !s.is_empty()),
        }
    }
}

fn ok(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn err(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Handle one JSON-RPC 2.0 request in-process. Returns `None` for
/// notifications (no response body).
pub fn handle_rpc(state: &AppState, identity: &Identity, body: &Value) -> Option<Value> {
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    let is_notification = id.is_null();
    let Some(method) = body.get("method").and_then(|m| m.as_str()) else {
        if is_notification {
            return None;
        }
        return Some(err(id, -32600, "invalid request: missing method"));
    };
    let params = body.get("params").cloned().unwrap_or_else(|| json!({}));

    let result = match method {
        "initialize" => {
            let protocol = params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or("2024-11-05");
            Ok(json!({
                "protocolVersion": protocol,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "qoo", "version": env!("CARGO_PKG_VERSION") },
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools::list() })),
        "tools/call" => {
            let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match tools::call(state, identity, name, &arguments) {
                Ok(value) => Ok(json!({
                    "content": [{ "type": "text", "text": serde_json::to_string_pretty(&value).unwrap() }],
                    "isError": false,
                })),
                Err(e) => Ok(json!({
                    "content": [{ "type": "text", "text": e.to_string() }],
                    "isError": true,
                })),
            }
        }
        m if m.starts_with("notifications/") => return None,
        other => Err((-32601, format!("method not found: {other}"))),
    };

    if is_notification {
        return None;
    }
    Some(match result {
        Ok(value) => ok(id, value),
        Err((code, message)) => err(id, code, &message),
    })
}

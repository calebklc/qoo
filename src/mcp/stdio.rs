use std::io::{BufRead, Write};

use serde_json::{json, Value};

use crate::config::AppConfig;
use crate::db::Db;
use crate::mcp::{self, Identity};
use crate::mission::AppState;

/// `qoo mcp-stdio`: newline-delimited JSON-RPC on stdin/stdout, served
/// in-process against SQLite (no daemon, no HTTP). Logs go to stderr only.
pub fn run() -> anyhow::Result<()> {
    let config = AppConfig::from_env();
    let db = Db::open(&config.db_path())?;
    let state = AppState::new(config, db)?;
    let identity = Identity::from_env(&state.db);
    if identity.slot.is_none() && identity.mission_id.is_none() {
        eprintln!(
            "qoo mcp-stdio: no slot identity (QOO_TOKEN / pane / QOO_MISSION_ID); \
             tools will require explicit mission_id"
        );
    }

    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let resp = json!({
                    "jsonrpc": "2.0", "id": null,
                    "error": { "code": -32700, "message": format!("parse error: {e}") }
                });
                writeln!(out, "{resp}")?;
                out.flush()?;
                continue;
            }
        };
        if let Some(resp) = mcp::handle_rpc(&state, &identity, &request) {
            writeln!(out, "{resp}")?;
            out.flush()?;
        }
    }
    Ok(())
}

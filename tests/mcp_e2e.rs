//! End-to-end MCP over stdio against the real `qoo mcp-stdio` binary:
//! initialize -> tools/list -> the six mission tools, with identity via slot
//! token, via the (socket, pane) fallback, and rejection of a mismatched
//! mission. Uses the fake herdr for nudge delivery.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Mutex, MutexGuard};

use qoo::config::AppConfig;
use qoo::db::models::SlotState;
use qoo::db::Db;
use qoo::mission::{self, AppState, CreateMissionReq};
use serde_json::{json, Value};

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn fake_herdr_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_herdr.py")
}

struct Setup {
    _guard: MutexGuard<'static, ()>,
    dir: tempfile::TempDir,
    config: AppConfig,
    mission_id: String,
    coder_token: String,
    coder_pane: String,
}

fn setup() -> Setup {
    let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let config_dir = dir.path().join("config");
    let config = AppConfig {
        data_dir: data,
        config_dir,
        extra_path: None,
    };
    // A two-slot custom crew; no real agents needed.
    std::fs::create_dir_all(config.roles_dir()).unwrap();
    std::fs::write(
        config.roles_dir().join("echo.toml"),
        "name = \"Echo\"\nadapter = \"custom\"\nextra_args = [\"cat\"]\n",
    )
    .unwrap();
    std::fs::create_dir_all(config.crews_dir()).unwrap();
    std::fs::write(
        config.crews_dir().join("pair.toml"),
        "name = \"Pair\"\nconventions = \"Be terse.\"\n[[slots]]\nname = \"coder\"\nrole = \"echo\"\nlead = true\n[[slots]]\nname = \"reviewer\"\nrole = \"echo\"\n",
    )
    .unwrap();

    std::env::set_var("QOO_DATA_DIR", &config.data_dir);
    std::env::set_var("QOO_CONFIG_DIR", &config.config_dir);
    std::env::set_var("HERDR_SOCKET_PATH", "/tmp/fake-mcp.sock");
    std::env::set_var("HERDR_BIN_PATH", fake_herdr_path());
    std::env::set_var("FAKE_HERDR_LOG", dir.path().join("herdr.log"));
    std::env::set_var("FAKE_HERDR_STATE", dir.path().join("herdr-state.json"));
    std::fs::write(
        dir.path().join("herdr-state.json"),
        r#"{"panes":{},"blocked":[],"fail":[],"next_pane":100,"next_tab":100}"#,
    )
    .unwrap();

    let db = Db::open(&config.db_path()).unwrap();
    let state = AppState::new(config.clone(), db).unwrap();
    let summary = mission::create_mission(
        &state,
        CreateMissionReq {
            crew: "pair".into(),
            title: "Ship it".into(),
            goal: "Echo everything.".into(),
            cwd: dir.path().display().to_string(),
            workspace_id: None, // DB rows only; no herdr panes
            auto_nudge: Some(true),
            auto_start: Some(false),
            slot_overrides: vec![],
        },
    )
    .unwrap();
    let mission_id = summary.mission.id.clone();
    let coder = state.db.get_slot_by_name(&mission_id, "coder").unwrap();
    let reviewer = state.db.get_slot_by_name(&mission_id, "reviewer").unwrap();
    // Mark both running with panes so handoff nudges deliver via fake herdr.
    state
        .db
        .set_slot_pane(&coder.id, Some("w1:p10"), Some("qcoder"))
        .unwrap();
    state
        .db
        .set_slot_state(&coder.id, SlotState::Running)
        .unwrap();
    state
        .db
        .set_slot_pane(&reviewer.id, Some("w1:p11"), Some("qreviewer"))
        .unwrap();
    state
        .db
        .set_slot_state(&reviewer.id, SlotState::Running)
        .unwrap();

    Setup {
        _guard: guard,
        dir,
        config,
        mission_id,
        coder_token: coder.slot_token,
        coder_pane: "w1:p10".into(),
    }
}

struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl McpClient {
    fn spawn(setup: &Setup, extra_env: &[(&str, &str)], remove_env: &[&str]) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_qoo"));
        cmd.arg("mcp-stdio")
            .env("QOO_DATA_DIR", &setup.config.data_dir)
            .env("QOO_CONFIG_DIR", &setup.config.config_dir)
            .env("HERDR_SOCKET_PATH", "/tmp/fake-mcp.sock")
            .env("HERDR_BIN_PATH", fake_herdr_path())
            .env("FAKE_HERDR_LOG", setup.dir.path().join("herdr.log"))
            .env(
                "FAKE_HERDR_STATE",
                setup.dir.path().join("herdr-state.json"),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for k in remove_env {
            cmd.env_remove(k);
        }
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn qoo mcp-stdio");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        McpClient {
            child,
            stdin,
            stdout,
        }
    }

    fn request(&mut self, id: i64, method: &str, params: Value) -> Value {
        let req = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        writeln!(self.stdin, "{req}").unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("bad response {line:?}: {e}"))
    }

    fn notify(&mut self, method: &str) {
        let req = json!({"jsonrpc":"2.0","method":method});
        writeln!(self.stdin, "{req}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn tool(&mut self, id: i64, name: &str, args: Value) -> Value {
        let resp = self.request(id, "tools/call", json!({"name":name,"arguments":args}));
        assert_eq!(
            resp["result"]["isError"],
            json!(false),
            "tool error: {resp}"
        );
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str(text).unwrap()
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn full_mcp_flow_via_slot_token() {
    let setup = setup();
    let mut c = McpClient::spawn(
        &setup,
        &[("QOO_TOKEN", &setup.coder_token)],
        &["HERDR_PANE_ID", "QOO_MISSION_ID", "QOO_SLOT_NAME"],
    );

    let resp = c.request(1, "initialize", json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"0"}}));
    assert_eq!(resp["result"]["serverInfo"]["name"], "qoo");
    c.notify("notifications/initialized");
    let resp = c.request(2, "ping", json!({}));
    assert_eq!(resp["result"], json!({}));

    let resp = c.request(3, "tools/list", json!({}));
    assert_eq!(resp["result"]["tools"].as_array().unwrap().len(), 6);

    // get_context resolves the coder via its token.
    let ctx = c.tool(4, "mission_get_context", json!({}));
    assert_eq!(ctx["mission"]["title"], "Ship it");
    assert_eq!(ctx["caller"]["slot_name"], "coder");
    assert_eq!(ctx["roster"].as_array().unwrap().len(), 2);

    let out = c.tool(
        5,
        "mission_post_update",
        json!({"summary":"implemented","details":"green"}),
    );
    let update_id = out["event_id"].as_i64().unwrap();
    assert!(update_id > 0);

    let feed = c.tool(6, "mission_read_feed", json!({"since_id":0}));
    assert!(feed["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["id"] == update_id));

    // handoff coder -> reviewer delivers a nudge via fake herdr.
    let out = c.tool(
        7,
        "mission_handoff",
        json!({"to_slot":"reviewer","summary":"ready","details":"diff"}),
    );
    assert_eq!(out["nudged"], json!(true));

    // ask_human -> check_reply (unresolved), then reply via the mission layer.
    let out = c.tool(
        8,
        "mission_ask_human",
        json!({"question":"which db?","context":"sqlite vs pg"}),
    );
    let qid = out["question_id"].as_i64().unwrap();
    let out = c.tool(9, "mission_check_reply", json!({"question_id":qid}));
    assert_eq!(out["resolved"], json!(false));

    let db = Db::open(&setup.config.db_path()).unwrap();
    let state = AppState::new(setup.config.clone(), db).unwrap();
    mission::human_reply(&state, &setup.mission_id, qid, "postgres").unwrap();
    let out = c.tool(10, "mission_check_reply", json!({"question_id":qid}));
    assert_eq!(out["resolved"], json!(true));
    assert_eq!(out["reply"]["summary"], "postgres");

    // Mismatched mission is rejected even with a valid token.
    let resp = c.request(
        11,
        "tools/call",
        json!({"name":"mission_get_context","arguments":{"mission_id":"other-mission"}}),
    );
    assert_eq!(resp["result"]["isError"], json!(true));

    // Unknown method -> -32601.
    let resp = c.request(12, "no/such/method", json!({}));
    assert_eq!(resp["error"]["code"], -32601);
}

#[test]
fn identity_via_pane_fallback() {
    let setup = setup();
    // No token; identity comes from (socket, pane id) — the restore fallback.
    let mut c = McpClient::spawn(
        &setup,
        &[("HERDR_PANE_ID", &setup.coder_pane)],
        &["QOO_TOKEN", "QOO_MISSION_ID", "QOO_SLOT_NAME"],
    );
    let ctx = c.tool(1, "mission_get_context", json!({}));
    assert_eq!(ctx["caller"]["slot_name"], "coder");
    assert_eq!(ctx["mission"]["id"], setup.mission_id);
}

#[test]
fn explicit_mission_identity_without_token() {
    let setup = setup();
    let mut c = McpClient::spawn(
        &setup,
        &[],
        &[
            "QOO_TOKEN",
            "HERDR_PANE_ID",
            "QOO_MISSION_ID",
            "QOO_SLOT_NAME",
        ],
    );
    // No env identity: explicit mission_id/from_slot args work.
    let out = c.tool(
        1,
        "mission_post_update",
        json!({"mission_id":setup.mission_id,"from_slot":"reviewer","summary":"approved"}),
    );
    assert!(out["event_id"].as_i64().unwrap() > 0);
    // Missing identity entirely -> tool error.
    let resp = c.request(
        2,
        "tools/call",
        json!({"name":"mission_get_context","arguments":{}}),
    );
    assert_eq!(resp["result"]["isError"], json!(true));
}

#[test]
fn mcp_stdio_survives_broken_crew_toml() {
    let setup = setup();
    // A syntax error in any crew file must not crash running MCP servers:
    // they never parse the catalog (Fix 3.6).
    std::fs::write(
        setup.config.crews_dir().join("broken.toml"),
        "this is = = not valid toml [[[",
    )
    .unwrap();
    let mut c = McpClient::spawn(
        &setup,
        &[("QOO_TOKEN", &setup.coder_token)],
        &["HERDR_PANE_ID", "QOO_MISSION_ID", "QOO_SLOT_NAME"],
    );
    let ctx = c.tool(1, "mission_get_context", json!({}));
    assert_eq!(ctx["caller"]["slot_name"], "coder");
    let out = c.tool(
        2,
        "mission_post_update",
        json!({"summary":"still alive","details":""}),
    );
    assert!(out["event_id"].as_i64().unwrap() > 0);
}

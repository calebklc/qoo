//! Mission lifecycle against a fake herdr CLI (tests/fixtures/fake_herdr.py).
//! Env vars are process-global, so every test serializes on ENV_LOCK and
//! installs its own temp data/config dirs + fake-herdr log/state files.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use qoo::config::AppConfig;
use qoo::db::models::*;
use qoo::db::Db;
use qoo::mission::{self, AppState, CreateMissionReq};
use serde_json::{json, Value};

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct TestEnv {
    _guard: MutexGuard<'static, ()>,
    dir: tempfile::TempDir,
    log: PathBuf,
    state: PathBuf,
    config: AppConfig,
}

fn fake_herdr_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_herdr.py")
}

fn setup() -> TestEnv {
    let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("herdr.log");
    let state = dir.path().join("herdr-state.json");
    let data = dir.path().join("data");
    let config_dir = dir.path().join("config");
    std::env::set_var("QOO_DATA_DIR", &data);
    std::env::set_var("QOO_CONFIG_DIR", &config_dir);
    std::env::set_var("HERDR_BIN_PATH", fake_herdr_path());
    std::env::set_var("HERDR_SOCKET_PATH", "/tmp/fake-herdr.sock");
    std::env::set_var("HERDR_SESSION", "fake");
    std::env::set_var("FAKE_HERDR_LOG", &log);
    std::env::set_var("FAKE_HERDR_STATE", &state);
    std::fs::write(
        &state,
        r#"{"panes":{},"blocked":[],"fail":[],"next_pane":100,"next_tab":100}"#,
    )
    .unwrap();
    let config = AppConfig {
        data_dir: data,
        config_dir,
        extra_path: None,
    };
    TestEnv {
        _guard: guard,
        dir,
        log,
        state,
        config,
    }
}

impl TestEnv {
    fn state(&self) -> AppState {
        let db = Db::open(&self.config.db_path()).unwrap();
        AppState::new(self.config.clone(), db).unwrap()
    }

    fn log(&self) -> Vec<Vec<String>> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Vec<String>>(l).ok())
            .collect()
    }

    fn read_state(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(&self.state).unwrap()).unwrap()
    }

    fn write_state(&self, v: Value) {
        std::fs::write(&self.state, serde_json::to_string(&v).unwrap()).unwrap();
    }

    fn count_cmd(&self, cmd: &[&str]) -> usize {
        self.log()
            .iter()
            .filter(|argv| {
                argv.iter()
                    .take(cmd.len())
                    .map(String::as_str)
                    .eq(cmd.iter().copied())
            })
            .count()
    }

    /// A crew of `custom`-adapter slots (command `cat`): no real agent, so
    /// start_slot returns immediately without a detection wait.
    fn write_echo_crew(&self, slug: &str, slots: &[&str]) {
        let roles = self.config.roles_dir();
        std::fs::create_dir_all(&roles).unwrap();
        std::fs::write(
            roles.join("echo.toml"),
            "name = \"Echo\"\nadapter = \"custom\"\nextra_args = [\"cat\"]\nsystem_prompt = \"You echo.\"\n",
        )
        .unwrap();
        let crews = self.config.crews_dir();
        std::fs::create_dir_all(&crews).unwrap();
        let mut toml = format!("name = \"{slug}\"\nconventions = \"Be terse.\"\n");
        for (i, s) in slots.iter().enumerate() {
            toml += &format!(
                "\n[[slots]]\nname = \"{s}\"\nrole = \"echo\"\nlead = {}\nworktree = false\n",
                if i == 0 { "true" } else { "false" }
            );
        }
        std::fs::write(crews.join(format!("{slug}.toml")), toml).unwrap();
    }

    fn create(&self, crew: &str, slots: &[&str], auto_start: bool) -> (AppState, MissionSummary) {
        self.write_echo_crew(crew, slots);
        let state = self.state();
        let summary = mission::create_mission(
            &state,
            CreateMissionReq {
                crew: crew.into(),
                title: "Ship it".into(),
                goal: "Echo everything.".into(),
                cwd: self.dir.path().display().to_string(),
                workspace_id: Some("w1".into()),
                auto_nudge: Some(true),
                auto_start: Some(auto_start),
                slot_overrides: vec![],
            },
        )
        .unwrap();
        (state, summary)
    }
}

#[test]
fn layout_spills_into_tabs() {
    let env = setup();
    // max_panes_per_tab defaults to 4: tab 1 = feed + 3 slots, overflow tabs
    // hold 4 slots each (root pane hosts the first slot of the tab).
    for (n, want_tabs, want_splits) in [(1, 0, 1), (3, 0, 3), (5, 1, 4), (8, 2, 6)] {
        let slots: Vec<String> = (0..n).map(|i| format!("s{i}")).collect();
        let refs: Vec<&str> = slots.iter().map(String::as_str).collect();
        let crew = format!("crew{n}");
        env.write_echo_crew(&crew, &refs);
        // Fresh log per case.
        std::fs::write(&env.log, "").unwrap();
        let state = env.state();
        mission::create_mission(
            &state,
            CreateMissionReq {
                crew: crew.clone(),
                title: "T".into(),
                goal: "g".into(),
                cwd: env.dir.path().display().to_string(),
                workspace_id: Some("w1".into()),
                auto_nudge: Some(true),
                auto_start: Some(false),
                slot_overrides: vec![],
            },
        )
        .unwrap();
        assert_eq!(env.count_cmd(&["tab", "create"]), want_tabs, "n={n} tabs");
        assert_eq!(
            env.count_cmd(&["pane", "split"]),
            want_splits,
            "n={n} splits"
        );
        assert_eq!(env.count_cmd(&["plugin", "pane", "open"]), 1, "n={n} feed");
        // Every slot got a pane.
        let summary = state
            .db
            .mission_summary(&state.db.list_missions(None).unwrap()[0].id)
            .unwrap();
        assert!(summary.slots.iter().all(|s| s.herdr_pane_id.is_some()));
    }
}

#[test]
fn handoff_blocked_queues_then_flushes_on_idle() {
    let env = setup();
    let (state, summary) = env.create("pair", &["coder", "reviewer"], true);
    let mid = summary.mission.id.clone();
    let reviewer = state.db.get_slot_by_name(&mid, "reviewer").unwrap();
    let reviewer_pane = reviewer.herdr_pane_id.clone().unwrap();

    // Block the reviewer, then hand off: the nudge must queue, not send.
    let mut st = env.read_state();
    st["blocked"] = json!([reviewer_pane]);
    env.write_state(st);
    let (ev, nudged) =
        mission::handoff(&state, &mid, Some("coder"), "reviewer", "ready", "diff").unwrap();
    assert!(nudged);
    assert_eq!(state.db.pending_nudge_count(&reviewer.id).unwrap(), 1);
    assert!(ev.id > 0);

    // Unblock and deliver an idle status event: the queue flushes.
    let mut st = env.read_state();
    st["blocked"] = json!([]);
    env.write_state(st);
    mission::on_pane_event(
        &state,
        "/tmp/fake-herdr.sock",
        "pane.agent_status_changed",
        &json!({"pane_id": reviewer_pane, "agent_status": "idle"}),
    );
    assert_eq!(state.db.pending_nudge_count(&reviewer.id).unwrap(), 0);
    // A prompt actually went out after the flush.
    assert!(env.count_cmd(&["agent", "prompt"]) >= 1);
}

#[test]
fn queued_nudge_dropped_after_max_attempts() {
    let env = setup();
    let (state, summary) = env.create("pair", &["coder", "reviewer"], true);
    let mid = summary.mission.id.clone();
    let reviewer = state.db.get_slot_by_name(&mid, "reviewer").unwrap();
    let pane = reviewer.herdr_pane_id.clone().unwrap();
    let mut st = env.read_state();
    st["blocked"] = json!([pane]);
    env.write_state(st);

    state.db.queue_nudge(&reviewer.id, "wake up").unwrap();
    // Default nudge_max_attempts = 5; the 6th flush drops it.
    for _ in 0..5 {
        mission::flush_pending_nudges(&state, "/tmp/fake-herdr.sock", &pane).unwrap();
        assert_eq!(state.db.pending_nudge_count(&reviewer.id).unwrap(), 1);
    }
    mission::flush_pending_nudges(&state, "/tmp/fake-herdr.sock", &pane).unwrap();
    assert_eq!(state.db.pending_nudge_count(&reviewer.id).unwrap(), 0);
    let feed = state.db.list_feed(&mid, 0, 100).unwrap();
    assert!(feed
        .iter()
        .any(|e| e.summary.contains("dropped queued nudge")));
}

#[test]
fn pane_exited_and_closed_update_state() {
    let env = setup();
    let (state, summary) = env.create("solo", &["coder"], true);
    let mid = summary.mission.id.clone();
    let slot = state.db.get_slot_by_name(&mid, "coder").unwrap();
    let pane = slot.herdr_pane_id.clone().unwrap();
    assert_eq!(slot.state, SlotState::Running);

    mission::on_pane_event(
        &state,
        "/tmp/fake-herdr.sock",
        "pane.exited",
        &json!({"pane_id": pane}),
    );
    assert_eq!(
        state.db.get_slot(&slot.id).unwrap().state,
        SlotState::Exited
    );

    mission::on_pane_event(
        &state,
        "/tmp/fake-herdr.sock",
        "pane.closed",
        &json!({"pane_id": pane}),
    );
    let after = state.db.get_slot(&slot.id).unwrap();
    assert_eq!(after.state, SlotState::Stopped);
    assert!(after.herdr_pane_id.is_none());
}

#[test]
fn foreign_socket_is_ignored() {
    let env = setup();
    let (state, summary) = env.create("solo", &["coder"], true);
    let mid = summary.mission.id.clone();
    let slot = state.db.get_slot_by_name(&mid, "coder").unwrap();
    let pane = slot.herdr_pane_id.clone().unwrap();
    // Same pane id, different server: must not resolve or mutate.
    mission::on_pane_event(
        &state,
        "/other.sock",
        "pane.exited",
        &json!({"pane_id": pane}),
    );
    assert_eq!(
        state.db.get_slot(&slot.id).unwrap().state,
        SlotState::Running
    );
    assert!(state.db.slot_by_pane("/other.sock", &pane).is_none());
}

#[test]
fn ask_human_sets_title_and_reply_clears() {
    let env = setup();
    let (state, summary) = env.create("solo", &["coder"], true);
    let mid = summary.mission.id.clone();
    let slot = state.db.get_slot_by_name(&mid, "coder").unwrap();

    let ev =
        mission::ask_human(&state, &mid, Some("coder"), "which database?", "ctx", &[]).unwrap();
    assert_eq!(
        state.db.get_slot(&slot.id).unwrap().state,
        SlotState::WaitingHuman
    );
    // A ❓ metadata title and a notification were emitted.
    let log = env.log();
    assert!(log.iter().any(|a| a.iter().any(|s| s.starts_with("❓"))));
    assert!(env.count_cmd(&["notification", "show"]) >= 1);

    mission::human_reply(&state, &mid, ev.id, "postgres").unwrap();
    assert_eq!(
        state.db.get_slot(&slot.id).unwrap().state,
        SlotState::Running
    );
    assert!(env
        .log()
        .iter()
        .any(|a| a.iter().any(|s| s == "--clear-title")));
}

#[test]
fn create_rolls_back_when_feed_open_fails() {
    let env = setup();
    let mut st = env.read_state();
    st["fail"] = json!(["plugin.pane.open"]);
    env.write_state(st);
    let state = env.state();
    env.write_echo_crew("doomed", &["coder"]);
    let result = mission::create_mission(
        &state,
        CreateMissionReq {
            crew: "doomed".into(),
            title: "T".into(),
            goal: "g".into(),
            cwd: env.dir.path().display().to_string(),
            workspace_id: Some("w1".into()),
            auto_nudge: Some(true),
            auto_start: Some(true),
            slot_overrides: vec![],
        },
    );
    assert!(result.is_err());
    assert!(state.db.list_missions(None).unwrap().is_empty());
}

#[test]
fn reconcile_marks_gone_panes_stopped() {
    let env = setup();
    let (state, summary) = env.create("solo", &["coder"], true);
    let mid = summary.mission.id.clone();
    let slot = state.db.get_slot_by_name(&mid, "coder").unwrap();
    let pane = slot.herdr_pane_id.clone().unwrap();
    // Remove the pane from the fake inventory (as after a restart that lost it).
    let mut st = env.read_state();
    st["panes"].as_object_mut().unwrap().remove(&pane);
    env.write_state(st);

    mission::reconcile_startup(&state, "/tmp/fake-herdr.sock").unwrap();
    let after = state.db.get_slot(&slot.id).unwrap();
    assert_eq!(after.state, SlotState::Stopped);
    assert!(after.herdr_pane_id.is_none());
}

#[test]
fn hook_lookup_is_fast_for_foreign_pane() {
    let env = setup();
    let (_state, _summary) = env.create("solo", &["coder"], true);
    // Read-only lookup of a pane that is not a slot must be a cheap no-op.
    let db = Db::open_readonly(&env.config.db_path()).unwrap();
    let start = std::time::Instant::now();
    for _ in 0..20 {
        assert!(db.slot_by_pane("/tmp/fake-herdr.sock", "w9:p999").is_none());
    }
    let per = start.elapsed() / 20;
    assert!(per.as_millis() < 50, "hook lookup too slow: {per:?}");
}

#[test]
fn stop_slot_sends_ctrl_c_and_marks_stopped() {
    let env = setup();
    let (state, summary) = env.create("solo", &["coder"], true);
    let mid = summary.mission.id.clone();
    mission::stop_slot(&state, &mid, "coder").unwrap();
    assert_eq!(
        state.db.get_slot_by_name(&mid, "coder").unwrap().state,
        SlotState::Stopped
    );
    assert!(env.count_cmd(&["pane", "send-keys"]) >= 2);
}

#[test]
fn delete_mission_closes_panes_and_removes_rows() {
    let env = setup();
    let (state, summary) = env.create("pair", &["coder", "reviewer"], true);
    let mid = summary.mission.id.clone();
    mission::delete_mission_full(&state, &mid).unwrap();
    assert!(state.db.get_mission(&mid).is_err());
    assert!(state.db.list_feed(&mid, 0, 10).unwrap().is_empty());
    assert!(env.count_cmd(&["pane", "close"]) >= 2);
}

/// Write a one-slot crew whose role uses `adapter` (and optional effort).
fn write_adapter_crew(config: &AppConfig, crew: &str, adapter: &str, effort: &str) {
    let roles = config.roles_dir();
    std::fs::create_dir_all(&roles).unwrap();
    std::fs::write(
        roles.join("agent.toml"),
        format!("name = \"Agent\"\nadapter = \"{adapter}\"\neffort = \"{effort}\"\nsystem_prompt = \"You are the agent.\"\n"),
    )
    .unwrap();
    let crews = config.crews_dir();
    std::fs::create_dir_all(&crews).unwrap();
    std::fs::write(
        crews.join(format!("{crew}.toml")),
        format!("name = \"{crew}\"\n[[slots]]\nname = \"worker\"\nrole = \"agent\"\nlead = true\n"),
    )
    .unwrap();
}

#[test]
fn agy_uses_agent_start_and_gets_initial_nudge() {
    let env = setup();
    write_adapter_crew(&env.config, "agycrew", "agy", "");
    let state = env.state();
    let summary = mission::create_mission(
        &state,
        CreateMissionReq {
            crew: "agycrew".into(),
            title: "T".into(),
            goal: "g".into(),
            cwd: env.dir.path().display().to_string(),
            workspace_id: Some("w1".into()),
            auto_nudge: Some(true),
            auto_start: Some(true),
            slot_overrides: vec![],
        },
    )
    .unwrap();
    // agy has no multi-line args → AgentStart, then the briefing nudge.
    assert!(env.count_cmd(&["agent", "start"]) >= 1);
    let prompts: Vec<Vec<String>> = env
        .log()
        .into_iter()
        .filter(|a| a.starts_with(&["agent".to_string(), "prompt".to_string()]))
        .collect();
    assert!(prompts
        .iter()
        .any(|a| a.iter().any(|s| s.contains("mission_get_context"))));
    let slot = state
        .db
        .get_slot_by_name(&summary.mission.id, "worker")
        .unwrap();
    assert_eq!(slot.state, SlotState::Running);
}

#[test]
fn qwen_pane_gets_node_options_and_uses_pane_run() {
    let env = setup();
    // The fake registers an agent on `pane run` so detection is immediate.
    let mut st = env.read_state();
    st["pane_run_agent"] = json!("qwen");
    env.write_state(st);
    write_adapter_crew(&env.config, "qwencrew", "qwen-code", "high");
    let state = env.state();
    let summary = mission::create_mission(
        &state,
        CreateMissionReq {
            crew: "qwencrew".into(),
            title: "T".into(),
            goal: "g".into(),
            cwd: env.dir.path().display().to_string(),
            workspace_id: Some("w1".into()),
            auto_nudge: Some(true),
            auto_start: Some(true),
            slot_overrides: vec![],
        },
    )
    .unwrap();
    // Multi-line system prompt → PaneRun (not agent start).
    assert!(env.count_cmd(&["pane", "run"]) >= 1);
    assert_eq!(env.count_cmd(&["agent", "start"]), 0);
    // The slot pane was created with the NODE_OPTIONS title preload.
    let splits: Vec<Vec<String>> = env
        .log()
        .into_iter()
        .filter(|a| a.starts_with(&["pane".to_string(), "split".to_string()]))
        .collect();
    assert!(splits
        .iter()
        .any(|a| a.iter().any(|s| s.starts_with("NODE_OPTIONS=--require"))));
    // The qwen MCP config carries the slot token + pane id.
    let slot = state
        .db
        .get_slot_by_name(&summary.mission.id, "worker")
        .unwrap();
    let mcp = env
        .config
        .runtime_dir()
        .join(format!("mcp-{}.json", slot.id));
    let v: Value = serde_json::from_str(&std::fs::read_to_string(mcp).unwrap()).unwrap();
    assert_eq!(v["mcpServers"]["qoo"]["env"]["QOO_SLOT_NAME"], "worker");
    assert!(v["mcpServers"]["qoo"]["env"]["HERDR_PANE_ID"]
        .as_str()
        .is_some());
}

#[test]
fn omp_multiline_prompt_uses_pane_run_and_renames() {
    let env = setup();
    let mut st = env.read_state();
    st["pane_run_agent"] = json!("omp");
    env.write_state(st);
    write_adapter_crew(&env.config, "ompcrew", "oh-my-pi", "");
    let state = env.state();
    let summary = mission::create_mission(
        &state,
        CreateMissionReq {
            crew: "ompcrew".into(),
            title: "T".into(),
            goal: "g".into(),
            cwd: env.dir.path().display().to_string(),
            workspace_id: Some("w1".into()),
            auto_nudge: Some(true),
            auto_start: Some(true),
            slot_overrides: vec![],
        },
    )
    .unwrap();
    // Multi-line orientation prompt → PaneRun, then detection + rename.
    assert!(env.count_cmd(&["pane", "run"]) >= 1);
    assert_eq!(env.count_cmd(&["agent", "start"]), 0);
    assert!(env.count_cmd(&["agent", "rename"]) >= 1);
    // omp does not need the qwen NODE_OPTIONS preload.
    let splits: Vec<Vec<String>> = env
        .log()
        .into_iter()
        .filter(|a| a.starts_with(&["pane".to_string(), "split".to_string()]))
        .collect();
    assert!(!splits
        .iter()
        .any(|a| a.iter().any(|s| s.starts_with("NODE_OPTIONS"))));
    let slot = state
        .db
        .get_slot_by_name(&summary.mission.id, "worker")
        .unwrap();
    assert_eq!(slot.state, SlotState::Running);
    assert!(slot.agent_name.is_some());
}

// ---- Fix 1.2: worktree slots launch in their own checkout ----

fn init_git_repo(dir: &std::path::Path) {
    let run = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap()
    };
    assert!(run(&["init", "-q", "-b", "main"]).status.success());
    std::fs::write(dir.join("f.txt"), "hi").unwrap();
    assert!(run(&["add", "."]).status.success());
    assert!(run(&["commit", "-qm", "init"]).status.success());
}

#[test]
fn worktree_slot_pane_uses_worktree_cwd() {
    let env = setup();
    let repo = env.dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);
    let roles = env.config.roles_dir();
    std::fs::create_dir_all(&roles).unwrap();
    std::fs::write(
        roles.join("echo.toml"),
        "name = \"Echo\"\nadapter = \"custom\"\nextra_args = [\"cat\"]\n",
    )
    .unwrap();
    let crews = env.config.crews_dir();
    std::fs::create_dir_all(&crews).unwrap();
    std::fs::write(
        crews.join("wt.toml"),
        "name = \"WT\"\n[[slots]]\nname = \"coder\"\nrole = \"echo\"\nlead = true\nworktree = true\n",
    )
    .unwrap();
    let state = env.state();
    let summary = mission::create_mission(
        &state,
        CreateMissionReq {
            crew: "wt".into(),
            title: "T".into(),
            goal: "g".into(),
            cwd: repo.display().to_string(),
            workspace_id: Some("w1".into()),
            auto_nudge: Some(true),
            auto_start: Some(false),
            slot_overrides: vec![],
        },
    )
    .unwrap();
    let slot = state
        .db
        .get_slot_by_name(&summary.mission.id, "coder")
        .unwrap();
    let wt = slot.worktree_path.clone().expect("worktree created");
    assert_ne!(wt, repo.display().to_string());
    let pane_cmds: Vec<Vec<String>> = env
        .log()
        .into_iter()
        .filter(|a| {
            a.starts_with(&["pane".to_string(), "split".to_string()])
                || a.starts_with(&["tab".to_string(), "create".to_string()])
        })
        .collect();
    assert!(
        pane_cmds
            .iter()
            .any(|a| a.windows(2).any(|w| w[0] == "--cwd" && w[1] == wt)),
        "expected a pane created with --cwd {wt}"
    );
    assert!(
        !pane_cmds.iter().any(|a| a
            .windows(2)
            .any(|w| w[0] == "--cwd" && w[1] == repo.display().to_string())),
        "worktree slot must not launch in the main repo"
    );
}

// ---- Fix 3.1: restart actually re-launches after the agent exits ----

#[test]
fn restart_slot_relaunches_after_agent_exits() {
    let env = setup();
    let mut st = env.read_state();
    st["pane_run_agent"] = json!("omp");
    env.write_state(st);
    write_adapter_crew(&env.config, "rcrew", "oh-my-pi", "");
    let state = env.state();
    let summary = mission::create_mission(
        &state,
        CreateMissionReq {
            crew: "rcrew".into(),
            title: "T".into(),
            goal: "g".into(),
            cwd: env.dir.path().display().to_string(),
            workspace_id: Some("w1".into()),
            auto_nudge: Some(true),
            auto_start: Some(true),
            slot_overrides: vec![],
        },
    )
    .unwrap();
    let mid = summary.mission.id.clone();
    assert_eq!(
        state.db.get_slot_by_name(&mid, "worker").unwrap().state,
        SlotState::Running
    );
    let runs_before = env.count_cmd(&["pane", "run"]);
    mission::restart_slot(&state, &mid, "worker").unwrap();
    // Pane-level Ctrl+C (fake clears the agent), then a fresh pane run.
    assert!(env.count_cmd(&["pane", "send-keys"]) >= 2);
    assert!(env.count_cmd(&["pane", "run"]) > runs_before);
    assert_eq!(
        state.db.get_slot_by_name(&mid, "worker").unwrap().state,
        SlotState::Running
    );
}

// ---- Fix 3.2: qwen env survives reuse of a post-restart pane ----

#[test]
fn qwen_reused_pane_run_includes_env() {
    let env = setup();
    let mut st = env.read_state();
    st["pane_run_agent"] = json!("qwen");
    env.write_state(st);
    write_adapter_crew(&env.config, "qcrew", "qwen-code", "high");
    let state = env.state();
    let summary = mission::create_mission(
        &state,
        CreateMissionReq {
            crew: "qcrew".into(),
            title: "T".into(),
            goal: "g".into(),
            cwd: env.dir.path().display().to_string(),
            workspace_id: Some("w1".into()),
            auto_nudge: Some(true),
            auto_start: Some(true),
            slot_overrides: vec![],
        },
    )
    .unwrap();
    let mid = summary.mission.id.clone();
    let slot = state.db.get_slot_by_name(&mid, "worker").unwrap();
    let pane = slot.herdr_pane_id.clone().unwrap();
    // Simulate a herdr restart: the pane survives as a plain shell (no agent,
    // no creation-time env).
    let mut st = env.read_state();
    st["panes"][&pane]["agent"] = json!(null);
    st["panes"][&pane]["agent_status"] = json!("unknown");
    env.write_state(st);
    state
        .db
        .set_slot_state(&slot.id, SlotState::Stopped)
        .unwrap();

    mission::start_slot(&state, &mid, "worker").unwrap();
    let runs: Vec<Vec<String>> = env
        .log()
        .into_iter()
        .filter(|a| a.starts_with(&["pane".to_string(), "run".to_string()]))
        .collect();
    let last = runs.last().expect("a pane run on reuse");
    assert!(
        last.iter()
            .any(|s| s.contains("NODE_OPTIONS=") && s.contains("QWEN_CODE_SYSTEM_SETTINGS_PATH=")),
        "reused pane run must inject qwen env: {last:?}"
    );
}

// ---- Fix 3.5: multi-question reply, archived isolation, pane targeting ----

#[test]
fn multi_question_reply_keeps_waiting_and_title() {
    let env = setup();
    let (state, summary) = env.create("solo", &["coder"], false);
    let mid = summary.mission.id.clone();
    let q1 = mission::ask_human(&state, &mid, Some("coder"), "Q1?", "", &[]).unwrap();
    mission::ask_human(&state, &mid, Some("coder"), "Q2?", "", &[]).unwrap();
    mission::human_reply(&state, &mid, q1.id, "a1").unwrap();
    let slot = state.db.get_slot_by_name(&mid, "coder").unwrap();
    assert_eq!(slot.state, SlotState::WaitingHuman);
    let titles: Vec<Vec<String>> = env
        .log()
        .into_iter()
        .filter(|a| a.starts_with(&["pane".to_string(), "report-metadata".to_string()]))
        .collect();
    assert!(
        titles.iter().any(|a| a.iter().any(|s| s.contains("Q2"))),
        "pane title should point at the remaining question Q2"
    );
}

#[test]
fn archived_mission_ignores_pane_events() {
    let env = setup();
    let (state, summary) = env.create("solo", &["coder"], true);
    let mid = summary.mission.id.clone();
    let slot = state.db.get_slot_by_name(&mid, "coder").unwrap();
    let pane = slot.herdr_pane_id.clone().unwrap();
    mission::archive_mission(&state, &mid).unwrap();
    assert!(state
        .db
        .slot_by_pane("/tmp/fake-herdr.sock", &pane)
        .is_none());
    assert_eq!(
        mission::flush_pending_nudges(&state, "/tmp/fake-herdr.sock", &pane).unwrap(),
        0
    );
    let slot = state.db.get_slot_by_name(&mid, "coder").unwrap();
    assert!(slot.herdr_pane_id.is_none());
}

#[test]
fn nudge_targets_pane_id_not_agent_name() {
    let env = setup();
    let (state, summary) = env.create("solo", &["coder"], true);
    let mid = summary.mission.id.clone();
    let slot = state.db.get_slot_by_name(&mid, "coder").unwrap();
    let pane = slot.herdr_pane_id.clone().unwrap();
    mission::handoff(&state, &mid, None, "coder", "do it", "").unwrap();
    let prompts: Vec<Vec<String>> = env
        .log()
        .into_iter()
        .filter(|a| a.starts_with(&["agent".to_string(), "prompt".to_string()]))
        .collect();
    assert!(
        prompts.iter().any(|a| a.get(2) == Some(&pane)),
        "nudge must target the pane id {pane}, not an agent name"
    );
}

#[test]
fn archive_from_inside_feed_pane_commits_db_and_does_not_self_close() {
    let env = setup();
    let (state, summary) = env.create("solo", &["coder"], true);
    let mid = summary.mission.id.clone();
    let feed_pane = state.db.get_mission(&mid).unwrap().feed_pane_id.unwrap();
    let slot_pane = state
        .db
        .get_slot_by_name(&mid, "coder")
        .unwrap()
        .herdr_pane_id
        .unwrap();

    // Simulate archiving from inside the feed TUI pane itself.
    std::env::set_var("HERDR_PANE_ID", &feed_pane);
    let res = mission::archive_mission(&state, &mid);
    std::env::remove_var("HERDR_PANE_ID");
    res.unwrap();

    assert_eq!(
        state.db.get_mission(&mid).unwrap().status,
        MissionStatus::Archived
    );
    let closes: Vec<Vec<String>> = env
        .log()
        .into_iter()
        .filter(|a| a.starts_with(&["pane".to_string(), "close".to_string()]))
        .collect();
    assert!(
        closes.iter().any(|a| a.get(2) == Some(&slot_pane)),
        "slot pane must be closed"
    );
    assert!(
        !closes.iter().any(|a| a.get(2) == Some(&feed_pane)),
        "archive must not self-close the feed pane running the TUI"
    );
}

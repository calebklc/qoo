//! End-to-end CLI tests against the real `qoo` binary: human-readable output
//! is ANSI-free on a pipe, `--json` keeps the legacy shapes, mission
//! resolution by prefix/title works, destructive ops need `--yes`, and the
//! wait/timeout/completions/help contracts hold. Seeding uses the lib with
//! temp dirs; every child gets an explicit env (no process-global mutation).

use std::process::{Command, Output};

use qoo::config::AppConfig;
use qoo::db::models::{now, Mission, MissionStatus, SlotState};
use qoo::db::Db;

const A: &str = "1a2b3c4d-0000-0000-0000-000000000001";
const B: &str = "1a2b9999-0000-0000-0000-000000000002";
const C: &str = "77c0ffee-0000-0000-0000-000000000003";

struct Seed {
    _dir: tempfile::TempDir,
    config: AppConfig,
    db: Db,
}

fn mission(id: &str, title: &str, status: MissionStatus) -> Mission {
    Mission {
        id: id.into(),
        title: title.into(),
        goal: "the goal".into(),
        conventions: String::new(),
        crew_name: Some("pair".into()),
        cwd: "/tmp".into(),
        herdr_socket: None,
        herdr_session: None,
        herdr_workspace_id: None,
        feed_pane_id: None,
        auto_nudge: true,
        status,
        created_at: now(),
        updated_at: now(),
    }
}

fn seed() -> Seed {
    let dir = tempfile::tempdir().unwrap();
    let config = AppConfig {
        data_dir: dir.path().join("data"),
        config_dir: dir.path().join("config"),
        extra_path: None,
    };
    let db = Db::open(&config.db_path()).unwrap();
    db.restore_mission(
        &mission(A, "Refactor auth", MissionStatus::Active),
        &[],
        &[],
        false,
    )
    .unwrap();
    db.restore_mission(
        &mission(B, "API docs", MissionStatus::Active),
        &[],
        &[],
        false,
    )
    .unwrap();
    db.restore_mission(
        &mission(C, "Docs pass", MissionStatus::Active),
        &[],
        &[],
        false,
    )
    .unwrap();
    // Slots on A for identity / ask tests.
    for (i, (name, token)) in [("coder", "tok-coder"), ("qa", "tok-qa")]
        .iter()
        .enumerate()
    {
        let s = db
            .insert_mission_slot(
                A,
                name,
                "Role",
                "",
                "oh-my-pi",
                None,
                None,
                &[],
                i == 0,
                false,
                None,
                None,
                "/tmp",
                token,
                i as i64,
            )
            .unwrap();
        db.set_slot_state(&s.id, SlotState::Running).unwrap();
    }
    Seed {
        _dir: dir,
        config,
        db,
    }
}

fn run(seed: &Seed, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
    let fake =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_herdr.py");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_qoo"));
    cmd.args(args)
        .env("QOO_DATA_DIR", &seed.config.data_dir)
        .env("QOO_CONFIG_DIR", &seed.config.config_dir)
        // Route every herdr call to the fake so tests never touch a real server.
        .env("HERDR_BIN_PATH", &fake)
        .env("FAKE_HERDR_LOG", seed._dir.path().join("herdr.log"))
        .env(
            "FAKE_HERDR_STATE",
            seed._dir.path().join("herdr-state.json"),
        )
        .env_remove("QOO_TOKEN")
        .env_remove("QOO_MISSION_ID")
        .env_remove("QOO_SLOT_NAME")
        .env_remove("HERDR_SOCKET_PATH")
        .env_remove("HERDR_WORKSPACE_ID")
        .env_remove("HERDR_PANE_ID")
        .env_remove("NO_COLOR")
        .env_remove("CI");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}
fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

#[test]
fn list_json_keeps_legacy_shape() {
    let s = seed();
    let o = run(&s, &["mission", "list", "--json"], &[]);
    assert!(o.status.success(), "{}", stderr(&o));
    let v: serde_json::Value = serde_json::from_str(&stdout(&o)).unwrap();
    let arr = v.as_array().unwrap();
    assert_eq!(arr.len(), 3);
    for row in arr {
        for key in ["id", "title", "status", "cwd", "created_at"] {
            assert!(row.get(key).is_some(), "missing {key}: {row}");
        }
        // Only the legacy keys, no extra fields.
        assert_eq!(row.as_object().unwrap().len(), 5);
    }
}

#[test]
fn list_human_has_no_ansi_and_short_id() {
    let s = seed();
    let o = run(&s, &["mission", "list"], &[]);
    assert!(o.status.success());
    let out = stdout(&o);
    assert!(!out.contains('\x1b'), "ANSI on a pipe: {out:?}");
    assert!(out.contains("1a2b3c4d"));
    assert!(out.contains("Refactor auth"));
    assert!(out.contains("● active"));
}

#[test]
fn delete_prefix_needs_yes_then_works() {
    let s = seed();
    // Without --yes on a pipe: exit 1, mentions --yes, mission still there.
    let o = run(&s, &["mission", "delete", "77c0"], &[]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("--yes"), "{}", stderr(&o));
    assert!(s.db.get_mission(C).is_ok());
    // With --yes: gone.
    let o = run(&s, &["mission", "delete", "77c0", "--yes"], &[]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(s.db.get_mission(C).is_err());
}

#[test]
fn delete_ambiguous_prefix_lists_candidates() {
    let s = seed();
    let o = run(&s, &["mission", "delete", "1a2b", "--yes"], &[]);
    assert_eq!(o.status.code(), Some(1));
    let err = stderr(&o);
    assert!(err.contains("1a2b3c4d"), "{err}");
    assert!(err.contains("1a2b9999"), "{err}");
    // Both missions survive.
    assert!(s.db.get_mission(A).is_ok());
    assert!(s.db.get_mission(B).is_ok());
}

#[test]
fn post_resolves_by_title() {
    let s = seed();
    let o = run(
        &s,
        &["mission", "post", "x", "--mission", "Refactor auth"],
        &[],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("Posted update"));
    let feed = s.db.list_feed(A, 0, 50).unwrap();
    assert!(feed.iter().any(|e| e.summary == "x"));
}

#[test]
fn ask_options_recommended_and_feed_json() {
    let s = seed();
    let o = run(
        &s,
        &[
            "mission",
            "ask",
            "q",
            "--option",
            "A=Yes",
            "--option",
            "B=No",
            "--recommended",
            "A",
            "--mission",
            A,
            "--from",
            "coder",
        ],
        &[],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    let o = run(&s, &["mission", "feed", A, "--json"], &[]);
    assert!(o.status.success());
    let v: serde_json::Value = serde_json::from_str(&stdout(&o)).unwrap();
    let ask = v["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["event_type"] == "ask_human")
        .expect("ask event");
    let opts = ask["options"].as_array().unwrap();
    assert_eq!(opts.len(), 2);
    assert_eq!(opts[0]["key"], "A");
    assert_eq!(opts[0]["recommended"], true);
    // recommended=false is serde-skipped on the wire.
    assert_eq!(opts[1]["recommended"].as_bool(), None);
}

#[test]
fn check_reply_wait_timeout_exits_124() {
    let s = seed();
    // Create a pending question.
    let q =
        s.db.insert_event(
            A,
            qoo::db::models::EventType::AskHuman,
            Some("coder"),
            None,
            "q?",
            "",
            None,
            &[],
        )
        .unwrap();
    let o = run(
        &s,
        &[
            "mission",
            "check-reply",
            &q.id.to_string(),
            "--wait",
            "--timeout",
            "1",
            "--mission",
            A,
        ],
        &[],
    );
    assert_eq!(o.status.code(), Some(124), "{}", stderr(&o));
}

#[test]
fn slot_token_identity_no_ansi_and_context_works() {
    let s = seed();
    let o = run(&s, &["mission", "context"], &[("QOO_TOKEN", "tok-coder")]);
    assert!(o.status.success(), "{}", stderr(&o));
    let out = stdout(&o);
    assert!(!out.contains('\x1b'), "ANSI inside a slot: {out:?}");
    assert!(out.contains("Refactor auth"));
    assert!(out.contains("You are @coder"));
    // list also stays ANSI-free with a slot token even if color is forced off.
    let o = run(&s, &["mission", "list"], &[("QOO_TOKEN", "tok-coder")]);
    assert!(!stdout(&o).contains('\x1b'));
}

#[test]
fn doctor_json_keeps_agents_herdr_keys() {
    let s = seed();
    let fake =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_herdr.py");
    // Minimal PATH + empty HOME so no agent binaries are found/spawned; the
    // fake herdr answers the herdr-side checks. Fast and deterministic.
    let o = run(
        &s,
        &["doctor", "--json"],
        &[
            ("HERDR_BIN_PATH", fake.to_str().unwrap()),
            ("PATH", "/nonexistent"),
            ("HOME", s._dir.path().to_str().unwrap()),
            (
                "FAKE_HERDR_LOG",
                s._dir.path().join("h.log").to_str().unwrap(),
            ),
            (
                "FAKE_HERDR_STATE",
                s._dir.path().join("h.json").to_str().unwrap(),
            ),
        ],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    let v: serde_json::Value = serde_json::from_str(&stdout(&o)).unwrap();
    assert!(v.get("agents").is_some());
    assert!(v.get("herdr").is_some());
}

#[test]
fn completions_bash_mentions_qoo() {
    let s = seed();
    let o = run(&s, &["completions", "bash"], &[]);
    assert!(o.status.success());
    assert!(stdout(&o).contains("qoo"));
}

#[test]
fn help_hides_internals_and_hook_event_is_fast_noop() {
    let s = seed();
    let o = run(&s, &["--help"], &[]);
    assert!(o.status.success());
    let help = stdout(&o);
    assert!(!help.contains("mcp-stdio"), "{help}");
    // `hook` and `action` are hidden subcommands (not listed).
    assert!(!help.contains("\n  hook"), "{help}");
    assert!(!help.contains("\n  action"), "{help}");
    // hook event with no herdr env exits 0 quickly.
    let start = std::time::Instant::now();
    let o = run(&s, &["hook", "event"], &[]);
    assert!(o.status.success());
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn crew_rm_rejects_path_traversal_and_preserves_config() {
    let s = seed();
    std::fs::create_dir_all(&s.config.config_dir).unwrap();
    let cfg = s.config.config_path();
    std::fs::write(&cfg, "language = \"en\"\n").unwrap();
    let o = run(&s, &["crew", "rm", "../config", "-y"], &[]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("invalid slug"), "{}", stderr(&o));
    assert!(cfg.exists(), "config.toml must never be deleted");
}

#[test]
fn role_rm_can_delete_broken_toml_file() {
    let s = seed();
    let roles_dir = s.config.roles_dir();
    std::fs::create_dir_all(&roles_dir).unwrap();
    let broken = roles_dir.join("broken.toml");
    std::fs::write(&broken, "name = [invalid toml").unwrap();
    let o = run(&s, &["role", "rm", "broken", "-y"], &[]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(!broken.exists());
}

#[test]
fn doctor_strict_json_exits_1_on_failure() {
    let s = seed();
    let o = run(
        &s,
        &["doctor", "--strict", "--json"],
        &[
            ("PATH", "/nonexistent"),
            ("HOME", s._dir.path().to_str().unwrap()),
        ],
    );
    assert_eq!(o.status.code(), Some(1), "stderr: {}", stderr(&o));
    let v: serde_json::Value = serde_json::from_str(&stdout(&o)).unwrap();
    assert!(v.get("agents").is_some());
    assert!(v.get("herdr").is_some());
}

#[test]
fn from_flag_strips_leading_at_on_post_and_check_reply() {
    let s = seed();
    let o = run(
        &s,
        &[
            "mission",
            "post",
            "hello",
            "--mission",
            A,
            "--from",
            "@coder",
        ],
        &[],
    );
    assert!(o.status.success(), "{}", stderr(&o));

    // Ask and then check-reply without question_id using --from @coder.
    let o = run(
        &s,
        &[
            "mission",
            "ask",
            "proceed?",
            "--mission",
            A,
            "--from",
            "@coder",
        ],
        &[],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    let o = run(
        &s,
        &["mission", "check-reply", "--mission", A, "--from", "@coder"],
        &[],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("still waiting"), "{}", stdout(&o));
}

#[test]
fn nudge_stopped_slot_reports_not_running_and_exits_1() {
    let s = seed();
    let qa = s.db.get_slot_by_name(A, "qa").unwrap();
    s.db.set_slot_state(&qa.id, SlotState::Stopped).unwrap();
    let o = run(&s, &["mission", "nudge", "qa", "go", "--mission", A], &[]);
    assert_eq!(o.status.code(), Some(1));
    let err = stderr(&o);
    assert!(err.contains("not running"), "{err}");
    assert!(err.contains("qoo mission start qa"), "{err}");

    let o = run(
        &s,
        &["mission", "nudge", "qa", "go", "--mission", A, "--json"],
        &[],
    );
    assert_eq!(o.status.code(), Some(1));
    let v: serde_json::Value = serde_json::from_str(&stdout(&o)).unwrap();
    assert_eq!(v["outcome"], "NotRunning");
}

#[test]
fn open_feed_action_does_not_steal_foreign_session_mission() {
    let s = seed();
    // Attach mission A to socket /s1.sock workspace w1 with a feed pane.
    let mut m = s.db.get_mission(A).unwrap();
    m.herdr_socket = Some("/s1.sock".into());
    m.herdr_workspace_id = Some("w1".into());
    m.feed_pane_id = Some("p1".into());
    s.db.restore_mission(&m, &[], &[], true).unwrap();

    // Run `qoo action open-feed` from a DIFFERENT session /s2.sock workspace w1.
    let o = run(
        &s,
        &["action", "open-feed"],
        &[
            ("HERDR_SOCKET_PATH", "/s2.sock"),
            ("HERDR_WORKSPACE_ID", "w1"),
            ("HERDR_PANE_ID", "p9"),
        ],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    let log = std::fs::read_to_string(s._dir.path().join("herdr.log")).unwrap_or_default();
    assert!(
        log.contains("notification"),
        "expected notification in log: {log}"
    );
    assert!(
        !log.contains("plugin") && !log.contains("pane"),
        "must not focus or open foreign session pane: {log}"
    );
}

#[test]
fn config_get_rejects_bogus_adapter_and_skills_source_allows_empty() {
    let s = seed();
    let o = run(&s, &["config", "get", "agents.bogus.default_model"], &[]);
    assert_eq!(o.status.code(), Some(1));

    let o = run(
        &s,
        &[
            "config",
            "set",
            "runtime.default_auto_nudge",
            "false",
            "--json",
        ],
        &[],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    let v: serde_json::Value = serde_json::from_str(&stdout(&o)).unwrap();
    assert_eq!(v["key"], "runtime.default_auto_nudge");
    assert_eq!(v["value"], false);

    // Valid source with 0 skills installed must not error as unknown source.
    let o = run(
        &s,
        &["skills", "list", "--source", "agy"],
        &[("HOME", s._dir.path().to_str().unwrap())],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("No skills found."));
}

#[test]
fn config_editor_setting_is_used_by_edit_without_env_editor() {
    let s = seed();
    // Create a tiny fake editor script that appends a comment to the edited file.
    let script = s._dir.path().join("fake-editor.sh");
    std::fs::write(&script, "#!/bin/sh\necho '# edited-by-custom' >> \"$1\"\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let o = run(
        &s,
        &["config", "set", "editor", script.to_str().unwrap()],
        &[],
    );
    assert!(o.status.success(), "{}", stderr(&o));

    // Unset EDITOR/VISUAL so only config.toml's `editor` can supply it.
    let o = run(&s, &["config", "edit"], &[("EDITOR", ""), ("VISUAL", "")]);
    assert!(o.status.success(), "{}", stderr(&o));
    let text = std::fs::read_to_string(s.config.config_path()).unwrap();
    assert!(text.contains("# edited-by-custom"), "{text}");
}

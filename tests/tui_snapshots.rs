//! TUI snapshot tests against ratatui's TestBackend, in English and zh-TW.
//! Locale is process-global, so tests serialize on ENV_LOCK.

use std::sync::{Mutex, MutexGuard};

use qoo::config::AppConfig;
use qoo::db::models::{FeedOption, SlotState};
use qoo::db::Db;
use qoo::mission::{self, AppState, CreateMissionReq};
use qoo::tui::feed::FeedScreen;
use qoo::tui::launch::LaunchScreen;
use ratatui::backend::TestBackend;
use ratatui::Terminal;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct Env {
    _guard: MutexGuard<'static, ()>,
    dir: tempfile::TempDir,
    config: AppConfig,
}

fn setup() -> Env {
    let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let config = AppConfig {
        data_dir: dir.path().join("data"),
        config_dir: dir.path().join("config"),
        extra_path: None,
    };
    std::env::set_var("QOO_DATA_DIR", &config.data_dir);
    std::env::set_var("QOO_CONFIG_DIR", &config.config_dir);
    std::env::set_var("HERDR_SOCKET_PATH", "/tmp/fake-tui.sock");
    std::env::set_var(
        "HERDR_BIN_PATH",
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_herdr.py"),
    );
    std::env::set_var("FAKE_HERDR_LOG", dir.path().join("herdr.log"));
    std::env::set_var("FAKE_HERDR_STATE", dir.path().join("herdr-state.json"));
    std::fs::write(
        dir.path().join("herdr-state.json"),
        r#"{"panes":{},"blocked":[],"fail":[],"next_pane":100,"next_tab":100}"#,
    )
    .unwrap();
    // A two-slot crew.
    std::fs::create_dir_all(config.roles_dir()).unwrap();
    std::fs::write(
        config.roles_dir().join("echo.toml"),
        "name = \"Echo\"\nadapter = \"custom\"\nextra_args = [\"cat\"]\n",
    )
    .unwrap();
    std::fs::create_dir_all(config.crews_dir()).unwrap();
    std::fs::write(
        config.crews_dir().join("pair.toml"),
        "name = \"Pair Coding\"\nconventions = \"Be terse.\"\n[[slots]]\nname = \"coder\"\nrole = \"echo\"\nlead = true\n[[slots]]\nname = \"reviewer\"\nrole = \"echo\"\n",
    )
    .unwrap();
    Env {
        _guard: guard,
        dir,
        config,
    }
}

fn make_state(env: &Env) -> AppState {
    let db = Db::open(&env.config.db_path()).unwrap();
    AppState::new(env.config.clone(), db).unwrap()
}

fn seed_mission(state: &AppState, env: &Env) -> String {
    let summary = mission::create_mission(
        state,
        CreateMissionReq {
            crew: "pair".into(),
            title: "Ship the login flow".into(),
            goal: "Implement login.".into(),
            cwd: env.dir.path().display().to_string(),
            workspace_id: None,
            auto_nudge: Some(true),
            auto_start: Some(false),
            slot_overrides: vec![],
        },
    )
    .unwrap();
    let mid = summary.mission.id.clone();
    let coder = state.db.get_slot_by_name(&mid, "coder").unwrap();
    state
        .db
        .set_slot_state(&coder.id, SlotState::Running)
        .unwrap();
    // An unresolved ask_human with selectable options.
    mission::ask_human(
        state,
        &mid,
        Some("coder"),
        "Which database should we use?",
        "sqlite vs postgres",
        &[
            FeedOption {
                key: "A".into(),
                label: "SQLite".into(),
                description: "single file".into(),
                recommended: true,
                group: String::new(),
                group_title: String::new(),
            },
            FeedOption {
                key: "B".into(),
                label: "PostgreSQL".into(),
                description: "server".into(),
                recommended: false,
                group: String::new(),
                group_title: String::new(),
            },
        ],
    )
    .unwrap();
    mid
}

fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
    use unicode_width::UnicodeWidthStr;
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        let mut x = 0;
        while x < buf.area.width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            // A wide (CJK) grapheme occupies the next cell too; skip it.
            let w = sym.width().max(1) as u16;
            x += w;
        }
        out.push('\n');
    }
    out
}

#[test]
fn feed_snapshot_en() {
    let env = setup();
    rust_i18n::set_locale("en");
    let state = make_state(&env);
    let mid = seed_mission(&state, &env);
    let mut screen = FeedScreen::new(&state, mid);
    let mut terminal = Terminal::new(TestBackend::new(90, 26)).unwrap();
    terminal
        .draw(|f| screen.render(f, f.area(), &state))
        .unwrap();
    let text = buffer_text(&terminal);
    assert!(text.contains("Ship the login flow"), "{text}");
    assert!(text.contains("@coder"), "{text}");
    assert!(text.contains("@reviewer"), "{text}");
    assert!(text.contains("Which database should we use?"), "{text}");
    assert!(text.contains("SQLite"), "{text}");
    assert!(text.contains("recommended"), "{text}");
    assert!(
        text.contains("Mission Feed") || text.contains("Feed"),
        "{text}"
    );
}

#[test]
fn feed_snapshot_zh_tw() {
    let env = setup();
    rust_i18n::set_locale("zh-TW");
    let state = make_state(&env);
    let mid = seed_mission(&state, &env);
    let mut screen = FeedScreen::new(&state, mid);
    let mut terminal = Terminal::new(TestBackend::new(90, 26)).unwrap();
    terminal
        .draw(|f| screen.render(f, f.area(), &state))
        .unwrap();
    let text = buffer_text(&terminal);
    // Localized chrome appears; wire values / mission content stay literal.
    assert!(text.contains("任務動態") || text.contains("動態"), "{text}");
    assert!(text.contains("推薦"), "{text}");
    assert!(text.contains("@coder"), "{text}");
    assert!(text.contains("Which database should we use?"), "{text}");
    rust_i18n::set_locale("en");
}

#[test]
fn launch_picker_snapshot_en() {
    let env = setup();
    rust_i18n::set_locale("en");
    let state = make_state(&env);
    let mut screen = LaunchScreen::new(&state);
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    terminal
        .draw(|f| screen.render(f, f.area(), &state))
        .unwrap();
    let text = buffer_text(&terminal);
    assert!(text.contains("Pair Coding"), "{text}");
    assert!(text.contains("Crew"), "{text}");
}

#[test]
fn option_selection_state_machine() {
    let env = setup();
    rust_i18n::set_locale("en");
    let state = make_state(&env);
    let mid = seed_mission(&state, &env);
    let mut screen = FeedScreen::new(&state, mid.clone());
    // Enter reply mode on the unresolved ask_human (focus_or_reply).
    use crossterm::event::{KeyCode, KeyEvent};
    let enter = KeyEvent::from(KeyCode::Enter);
    screen.handle_key(enter, &state);
    // Toggle the second option and submit.
    screen.handle_key(KeyEvent::from(KeyCode::Down), &state);
    screen.handle_key(KeyEvent::from(KeyCode::Char(' ')), &state);
    screen.handle_key(KeyEvent::from(KeyCode::Enter), &state);
    // The question is now resolved and a human_reply event exists.
    let events = state.db.list_feed(&mid, 0, 100).unwrap();
    assert!(events
        .iter()
        .any(|e| e.event_type == qoo::db::models::EventType::HumanReply));
    let q = events
        .iter()
        .find(|e| e.event_type == qoo::db::models::EventType::AskHuman)
        .unwrap();
    assert!(q.resolved);
}

// ---- Shared key helpers ----

fn ch(c: char) -> crossterm::event::KeyEvent {
    crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char(c))
}
fn kc(code: crossterm::event::KeyCode) -> crossterm::event::KeyEvent {
    crossterm::event::KeyEvent::from(code)
}

// ---- Fix 1.1: global key interception must not break text input / modal Esc ----

#[test]
fn launch_form_typing_not_intercepted() {
    use qoo::tui::app::{App, Screen};
    let env = setup();
    rust_i18n::set_locale("en");
    let state = make_state(&env);
    let screen = LaunchScreen::new(&state);
    let mut app = App::new(state, Screen::Launch(screen));
    // CrewPicker -> Form (title field).
    app.handle_key(kc(crossterm::event::KeyCode::Enter));
    for c in "Fix SQL query?".chars() {
        app.handle_key(ch(c));
    }
    assert!(!app.quit, "typing 'q' must not quit");
    assert!(!app.show_help, "typing '?' must not open help");
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    {
        let App { state, screen, .. } = &mut app;
        terminal
            .draw(|f| match screen {
                Screen::Launch(s) => s.render(f, f.area(), state),
                _ => unreachable!(),
            })
            .unwrap();
    }
    let text = buffer_text(&terminal);
    assert!(text.contains("Fix SQL query?"), "{text}");
    // Esc returns to the crew picker, not quit.
    app.handle_key(kc(crossterm::event::KeyCode::Esc));
    assert!(!app.quit);
    assert!(!app.screen.captures_text());
}

#[test]
fn feed_reply_esc_closes_not_quits() {
    use qoo::tui::app::{App, Screen};
    let env = setup();
    rust_i18n::set_locale("en");
    let state = make_state(&env);
    let mid = seed_mission(&state, &env);
    let screen = FeedScreen::new(&state, mid);
    let mut app = App::new(state, Screen::Feed(screen));
    // Enter opens the option-card reply (question has options).
    app.handle_key(kc(crossterm::event::KeyCode::Enter));
    assert!(app.screen.has_overlay());
    app.handle_key(kc(crossterm::event::KeyCode::Esc));
    assert!(!app.quit, "Esc in reply mode must not quit");
    assert!(!app.screen.has_overlay());
}

#[test]
fn settings_add_form_typing_not_intercepted() {
    use qoo::tui::app::{App, Screen};
    use qoo::tui::settings::SettingsScreen;
    let env = setup();
    rust_i18n::set_locale("en");
    let state = make_state(&env);
    let screen = SettingsScreen::new(env.config.config_path());
    let mut app = App::new(state, Screen::Settings(screen));
    app.handle_key(ch('a')); // open add-MCP-server form
    assert!(app.screen.captures_text());
    app.handle_key(kc(crossterm::event::KeyCode::Tab)); // agent selector -> name
    for c in "qoo".chars() {
        app.handle_key(ch(c));
    }
    assert!(!app.quit, "typing 'qoo' must not quit");
    assert!(!app.show_help);
    app.handle_key(kc(crossterm::event::KeyCode::Esc));
    assert!(!app.quit);
    assert!(!app.screen.captures_text(), "Esc must close the form");
}

// ---- Fix 2.2: workspace id from plugin context fallback ----

#[test]
fn launch_workspace_id_from_context_json() {
    let _env = setup();
    std::env::remove_var("HERDR_WORKSPACE_ID");
    std::env::set_var(
        "HERDR_PLUGIN_CONTEXT_JSON",
        r#"{"workspace_id":"w9","workspace_cwd":"/tmp"}"#,
    );
    assert_eq!(
        qoo::tui::launch::context_workspace_id().as_deref(),
        Some("w9")
    );
    // Explicit env wins over the context fallback.
    std::env::set_var("HERDR_WORKSPACE_ID", "w1");
    assert_eq!(
        qoo::tui::launch::context_workspace_id().as_deref(),
        Some("w1")
    );
    std::env::remove_var("HERDR_PLUGIN_CONTEXT_JSON");
    std::env::remove_var("HERDR_WORKSPACE_ID");
}

// ---- Fix 3.4: feed interactive flows ----

#[test]
fn feed_free_text_reply_resolves_question() {
    use qoo::db::models::EventType;
    use qoo::tui::app::{App, Screen};
    let env = setup();
    rust_i18n::set_locale("en");
    let state = make_state(&env);
    let mid = seed_mission(&state, &env);
    // A plain (no-options) question becomes the latest unresolved one.
    mission::ask_human(&state, &mid, Some("coder"), "Plain question?", "", &[]).unwrap();
    let screen = FeedScreen::new(&state, mid.clone());
    let mut app = App::new(state, Screen::Feed(screen));
    app.handle_key(kc(crossterm::event::KeyCode::Enter)); // free-text reply mode
    assert!(app.screen.captures_text());
    for c in "Use SQLite".chars() {
        app.handle_key(ch(c));
    }
    app.handle_key(kc(crossterm::event::KeyCode::Enter)); // submit human_reply
    let events = app.state.db.list_feed(&mid, 0, 100).unwrap();
    let q = events
        .iter()
        .find(|e| e.event_type == EventType::AskHuman && e.summary == "Plain question?")
        .unwrap();
    assert!(q.resolved, "free-text reply must resolve the question");
    assert!(events.iter().any(|e| e.event_type == EventType::HumanReply));
}

#[test]
fn feed_grouped_options_render_headers() {
    let env = setup();
    rust_i18n::set_locale("en");
    let state = make_state(&env);
    let mid = seed_mission(&state, &env);
    mission::ask_human(
        &state,
        &mid,
        Some("coder"),
        "Grouped question?",
        "",
        &[
            FeedOption {
                key: "A".into(),
                label: "Opt A".into(),
                description: String::new(),
                recommended: false,
                group: "g1".into(),
                group_title: "Group One".into(),
            },
            FeedOption {
                key: "B".into(),
                label: "Opt B".into(),
                description: String::new(),
                recommended: false,
                group: "g2".into(),
                group_title: "Group Two".into(),
            },
        ],
    )
    .unwrap();
    let mut screen = FeedScreen::new(&state, mid);
    let mut terminal = Terminal::new(TestBackend::new(90, 30)).unwrap();
    terminal
        .draw(|f| screen.render(f, f.area(), &state))
        .unwrap();
    let text = buffer_text(&terminal);
    assert!(text.contains("Group One"), "{text}");
    assert!(text.contains("Group Two"), "{text}");
}

#[test]
fn feed_empty_target_message_guard() {
    use qoo::db::models::EventType;
    use qoo::tui::app::{App, Screen};
    let env = setup();
    rust_i18n::set_locale("en");
    let state = make_state(&env);
    let mid = seed_mission(&state, &env);
    let screen = FeedScreen::new(&state, mid.clone());
    let mut app = App::new(state, Screen::Feed(screen));
    app.handle_key(ch('i')); // focus composer
    for c in "@all".chars() {
        app.handle_key(ch(c));
    }
    app.handle_key(kc(crossterm::event::KeyCode::Enter)); // no trailing text
    let events = app.state.db.list_feed(&mid, 0, 100).unwrap();
    assert!(
        !events
            .iter()
            .any(|e| e.event_type == EventType::UserMessage),
        "empty @all must not send a message"
    );
}

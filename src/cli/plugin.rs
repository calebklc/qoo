//! herdr plugin entrypoints: TUI screens, plugin actions and event hooks.
//! Moved verbatim from the former monolithic `main.rs`.

use crate::config::AppConfig;
use crate::db::Db;
use crate::herdr::Herdr;
use crate::mission;

use super::{ActionCmd, TuiCmd};

pub fn run_tui(
    config: &AppConfig,
    scope: &super::context::EnvScope,
    cmd: TuiCmd,
) -> anyhow::Result<()> {
    use crate::tui::{
        app, doctor::DoctorScreen, feed::FeedScreen, launch::LaunchScreen, settings::SettingsScreen,
    };
    let db = Db::open(&config.db_path())?;
    let state = mission::AppState::new(config.clone(), db)?;
    let screen = match cmd {
        TuiCmd::Feed { sel } => {
            // Explicit MISSION (id/prefix/title) may refer to an archived
            // mission for review; implicit lookup picks active missions.
            let status = if sel.needle().is_some() {
                super::resolve::Scope::Any
            } else {
                super::resolve::Scope::Active
            };
            match super::resolve::resolve_mission(&state.db, scope, sel.needle(), status)? {
                super::resolve::Resolution::One(m) => {
                    app::Screen::Feed(FeedScreen::new(&state, m.id))
                }
                super::resolve::Resolution::Many(ms) => {
                    app::Screen::Picker(crate::tui::picker::PickerScreen::new(ms))
                }
                super::resolve::Resolution::NotFound => anyhow::bail!(
                    "no mission found; pass --mission or create one with `qoo tui launch`"
                ),
            }
        }
        TuiCmd::Launch => app::Screen::Launch(LaunchScreen::new(&state)),
        TuiCmd::Doctor => app::Screen::Doctor(DoctorScreen::new(&state)),
        TuiCmd::Settings => app::Screen::Settings(SettingsScreen::new(config.config_path())),
    };
    app::run(state, screen)?;
    Ok(())
}

pub fn run_action(
    config: &AppConfig,
    scope: &super::context::EnvScope,
    cmd: ActionCmd,
) -> anyhow::Result<()> {
    let herdr = Herdr::from_env();
    let ws = scope.workspace.as_deref();
    let current_pane = scope.pane.as_deref();
    match cmd {
        ActionCmd::NewMission => {
            // Popup placement comes from the manifest; popups target the active pane.
            herdr.plugin_pane_open("launch", None, None, None, &[], true)?;
        }
        ActionCmd::Doctor => {
            herdr.plugin_pane_open("doctor", None, None, None, &[], true)?;
        }
        ActionCmd::Settings => {
            // zoomed requires a target pane; fall back to a new tab otherwise.
            let (placement, target) = if current_pane.is_some() {
                (Some("zoomed"), current_pane)
            } else {
                (Some("tab"), None)
            };
            herdr.plugin_pane_open("settings", placement, ws, target, &[], true)?;
        }
        ActionCmd::OpenFeed => {
            let db = Db::open(&config.db_path())?;
            // Strictly scope by BOTH socket and workspace: ids like w1/p1
            // collide across named herdr sessions, so never fall back to
            // missions from another workspace or session.
            let in_ws = super::resolve::strict_missions_in_scope(
                &db,
                scope,
                super::resolve::Scope::Active,
            )?;
            if in_ws.is_empty() {
                herdr.notify(
                    "Qoo",
                    "No active missions — press prefix+m to launch one",
                    crate::herdr::Sound::None,
                )?;
                return Ok(());
            }
            // Focus an existing feed pane when one survived.
            for m in &in_ws {
                if let Some(feed) = &m.feed_pane_id {
                    if herdr.pane_get(feed)?.is_some() {
                        herdr.plugin_pane_focus(feed)?;
                        return Ok(());
                    }
                }
            }
            // Pin a mission only when there is exactly one; with several, let
            // the feed TUI render its picker instead of forcing the first.
            let env: Vec<(String, String)> = if in_ws.len() == 1 {
                vec![("QOO_MISSION_ID".into(), in_ws[0].id.clone())]
            } else {
                Vec::new()
            };
            let (placement, target) = if current_pane.is_some() {
                (Some("split"), current_pane)
            } else {
                (Some("tab"), None)
            };
            let pane = herdr.plugin_pane_open("feed", placement, ws, target, &env, true)?;
            if in_ws.len() == 1 {
                if let Some(p) = pane {
                    db.set_feed_pane(&in_ws[0].id, Some(&p))?;
                }
            }
        }
    }
    Ok(())
}

/// herdr event hook. The hot path must stay cheap: plugins are global, so this
/// fires for every pane in every session. Open the DB read-only, run one
/// indexed lookup, and exit immediately when the pane is not a qoo slot of
/// this socket. Only known slots pay for a full AppState.
pub fn hook_event() -> anyhow::Result<()> {
    let Some(socket) = std::env::var("HERDR_SOCKET_PATH")
        .ok()
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };
    let event = std::env::var("HERDR_PLUGIN_EVENT").unwrap_or_default();
    let payload: serde_json::Value = std::env::var("HERDR_PLUGIN_EVENT_JSON")
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    let data = payload.get("data").cloned().unwrap_or(payload);
    let Some(pane_id) = data.get("pane_id").and_then(|v| v.as_str()) else {
        return Ok(());
    };
    let config = AppConfig::from_env();
    let Ok(db) = Db::open_readonly(&config.db_path()) else {
        return Ok(());
    };
    if db.slot_by_pane(&socket, pane_id).is_none() {
        return Ok(());
    }
    drop(db);
    let db = Db::open(&config.db_path())?;
    let state = mission::AppState::new(config, db)?;
    mission::on_pane_event(&state, &socket, &event, &data);
    Ok(())
}

pub fn hook_startup() -> anyhow::Result<()> {
    let Some(socket) = std::env::var("HERDR_SOCKET_PATH")
        .ok()
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };
    let config = AppConfig::from_env();
    if !config.db_path().exists() {
        return Ok(());
    }
    let db = Db::open(&config.db_path())?;
    let state = mission::AppState::new(config, db)?;
    mission::reconcile_startup(&state, &socket)?;
    Ok(())
}

pub fn open_editor(config_path: &std::path::Path, path: &std::path::Path) -> anyhow::Result<()> {
    // Best-effort load so a malformed config.toml still lets `qoo config edit`
    // fall back to $EDITOR / $VISUAL / vi.
    let configured = crate::settings::QooConfig::load(config_path)
        .map(|c| c.editor)
        .unwrap_or_default();
    crate::settings::open_editor(&configured, path).map_err(|e| anyhow::anyhow!(e))
}

pub mod briefing;

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

use crate::adapters::{self, LaunchOptions, LaunchPlan};
use crate::catalog::{self, Catalog};
use crate::config::AppConfig;
use crate::db::models::*;
use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::herdr::{Dir, Herdr, HerdrError, Sound};
use crate::settings::QooConfig;
use crate::worktree;

/// Shared state for every qoo surface (CLI, TUI, MCP). Processes coordinate
/// through SQLite; there is no daemon. The tokio runtime serves the async
/// adapter utilities (worktrees, model discovery, doctor).
pub struct AppState {
    pub config: AppConfig,
    pub db: Db,
    pub settings: QooConfig,
    /// Lazily loaded so MCP servers and hooks never parse crew/role TOML.
    catalog: std::sync::OnceLock<Catalog>,
    pub herdr: Herdr,
    /// Lazily built so short-lived MCP/hook processes spawn no tokio threads.
    rt: std::sync::LazyLock<tokio::runtime::Runtime>,
}

impl AppState {
    pub fn new(config: AppConfig, db: Db) -> AppResult<Self> {
        std::fs::create_dir_all(&config.data_dir)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("data dir: {e}")))?;
        let settings = QooConfig::load(&config.config_path())?;
        Ok(Self {
            config,
            db,
            settings,
            catalog: std::sync::OnceLock::new(),
            herdr: Herdr::from_env(),
            rt: std::sync::LazyLock::new(|| {
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("tokio runtime")
            }),
        })
    }

    /// Load (and seed) the crew/role catalog on first use. A malformed TOML
    /// file only affects surfaces that actually need the catalog (launch,
    /// create, crew/role, export) — never MCP servers or pane hooks.
    pub fn catalog(&self) -> AppResult<&Catalog> {
        if let Some(c) = self.catalog.get() {
            return Ok(c);
        }
        Catalog::seed_if_empty(&self.config)?;
        let loaded = Catalog::load(&self.config)?;
        let _ = self.catalog.set(loaded);
        Ok(self.catalog.get().expect("catalog just set"))
    }

    /// The shared tokio runtime for async adapter utilities, built on demand.
    pub fn rt(&self) -> &tokio::runtime::Runtime {
        &self.rt
    }

    /// Reload config + catalog (after `$EDITOR` sessions or file changes).
    pub fn reload(&mut self) -> AppResult<()> {
        self.settings = QooConfig::load(&self.config.config_path())?;
        let loaded = Catalog::load(&self.config)?;
        self.catalog.take();
        let _ = self.catalog.set(loaded);
        Ok(())
    }

    fn notify(&self, title: &str, body: &str, sound: Sound, gate: bool) {
        if self.settings.notifications.enabled && gate {
            let _ = self.herdr.notify(title, body, sound);
        }
    }

    fn system_event(&self, mission_id: &str, to_slot: Option<&str>, summary: &str) {
        let _ = self.db.insert_event(
            mission_id,
            EventType::System,
            None,
            to_slot,
            summary,
            "",
            None,
            &[],
        );
    }
}

pub fn random_hex_secret() -> String {
    // Two UUIDv4 simple forms = 64 hex chars, no extra RNG dependency.
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// Agent name: `q<first 4 hex of mission id>-<slot>`, sanitized to the herdr
/// name grammar `[a-z][a-z0-9_-]{0,31}`.
pub fn agent_name_for(mission_id: &str, slot_name: &str) -> String {
    let prefix: String = mission_id
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(4)
        .collect::<String>()
        .to_lowercase();
    let slot: String = slot_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let mut name = format!("q{prefix}-{slot}");
    name.truncate(32);
    while name.ends_with('-') {
        name.pop();
    }
    name
}

// ---- Mission creation ----

#[derive(Debug, Clone, Deserialize)]
pub struct CreateMissionReq {
    /// Crew slug from the TOML catalog.
    pub crew: String,
    pub title: String,
    pub goal: String,
    pub cwd: String,
    /// herdr workspace receiving the mission tab; `None` creates DB rows only.
    pub workspace_id: Option<String>,
    pub auto_nudge: Option<bool>,
    pub auto_start: Option<bool>,
    #[serde(default)]
    pub slot_overrides: Vec<SlotOverride>,
}

pub fn create_mission(state: &AppState, req: CreateMissionReq) -> AppResult<MissionSummary> {
    let crew = state.catalog()?.crew(&req.crew)?.clone();
    if crew.slots.is_empty() {
        return Err(AppError::BadRequest("crew has no slots".into()));
    }
    if req.title.trim().is_empty() || req.goal.trim().is_empty() {
        return Err(AppError::BadRequest("title and goal are required".into()));
    }
    let cwd = Path::new(req.cwd.trim());
    if !cwd.is_absolute() || !cwd.is_dir() {
        return Err(AppError::BadRequest(format!(
            "cwd must be an existing absolute directory: {}",
            req.cwd
        )));
    }
    let overrides: HashMap<String, SlotOverride> = req
        .slot_overrides
        .iter()
        .map(|o| (o.slot_name.clone(), o.clone()))
        .collect();
    for o in &req.slot_overrides {
        validate_slot_name(&o.slot_name)?;
        if let Some(a) = &o.adapter {
            adapters::validate_adapter(a)?;
        }
        if let Some(e) = &o.effort {
            if !e.trim().is_empty() {
                adapters::models::validate_effort(e.trim())?;
            }
        }
    }

    let auto_nudge = req
        .auto_nudge
        .unwrap_or(state.settings.runtime.default_auto_nudge);
    let mission = state.db.create_mission(
        req.title.trim(),
        req.goal.trim(),
        &crew.conventions,
        Some(&crew.name),
        &cwd.display().to_string(),
        auto_nudge,
        state.herdr.socket().as_deref(),
        state.herdr.session().as_deref(),
        req.workspace_id.as_deref(),
    )?;

    // Instantiate slots (worktrees included); roll back everything on failure.
    let result = instantiate_slots(state, &mission, &crew, &overrides);
    if let Err(e) = result {
        for slot in state.db.mission_slots(&mission.id).unwrap_or_default() {
            if let Some(wt) = &slot.worktree_path {
                let _ = state
                    .rt()
                    .block_on(worktree::remove(&state.config, cwd, wt));
            }
        }
        let _ = state.db.delete_mission(&mission.id);
        return Err(e);
    }

    let roster = state.db.mission_slots(&mission.id)?;
    for slot in &roster {
        briefing::write_briefing(&state.config, &mission, slot, &roster)?;
    }

    state.system_event(
        &mission.id,
        None,
        &format!(
            "Mission \"{}\" created with crew \"{}\" ({} slots).",
            mission.title,
            crew.name,
            roster.len()
        ),
    );

    // Open the mission tab + slot panes inside the invoking workspace.
    if let Some(ws) = &req.workspace_id {
        if let Err(e) = open_mission_panes(state, &mission, ws) {
            // Panes may partially exist; close what we created, then roll back.
            let _ = close_mission_panes(state, &mission.id);
            for slot in state.db.mission_slots(&mission.id).unwrap_or_default() {
                if let Some(wt) = &slot.worktree_path {
                    let _ = state
                        .rt()
                        .block_on(worktree::remove(&state.config, cwd, wt));
                }
            }
            let _ = state.db.delete_mission(&mission.id);
            return Err(e);
        }
    }

    let auto_start = req
        .auto_start
        .unwrap_or(state.settings.runtime.default_auto_start);
    if auto_start && req.workspace_id.is_some() {
        let roster = state.db.mission_slots(&mission.id)?;
        for slot in &roster {
            if let Err(e) = start_slot(state, &mission.id, &slot.slot_name) {
                let _ = state.db.set_slot_state(&slot.id, SlotState::Stopped);
                state.system_event(
                    &mission.id,
                    Some(&slot.slot_name),
                    &format!("Failed to start @{}: {e}", slot.slot_name),
                );
                state.notify(
                    &format!("Qoo: @{} failed to start", slot.slot_name),
                    &e.to_string(),
                    Sound::Done,
                    state.settings.notifications.on_error,
                );
            }
        }
    }

    state.db.mission_summary(&mission.id)
}

fn instantiate_slots(
    state: &AppState,
    mission: &Mission,
    crew: &catalog::CrewDef,
    overrides: &HashMap<String, SlotOverride>,
) -> AppResult<()> {
    for (i, cs) in crew.slots.iter().enumerate() {
        let role = state.catalog()?.role(&cs.role)?;
        let resolved = catalog::resolve_slot(role, cs, overrides.get(&cs.name))?;
        let (worktree_path, worktree_branch, cwd) = if resolved.use_worktree {
            let (path, branch) = state.rt().block_on(worktree::create(
                &state.config,
                Path::new(&mission.cwd),
                &mission.id,
                &cs.name,
            ))?;
            (Some(path.clone()), Some(branch), path)
        } else {
            (None, None, mission.cwd.clone())
        };
        state.db.insert_mission_slot(
            &mission.id,
            &cs.name,
            &role.name,
            &role.system_prompt,
            &resolved.adapter,
            resolved.model.as_deref(),
            resolved.effort.as_deref(),
            &role.extra_args,
            cs.lead,
            resolved.use_worktree,
            worktree_path.as_deref(),
            worktree_branch.as_deref(),
            &cwd,
            &random_hex_secret(),
            i as i64,
        )?;
    }
    Ok(())
}

/// Slot pane env: identity + briefing. herdr injects HERDR_* itself.
fn slot_env(state: &AppState, slot: &MissionSlot) -> Vec<(String, String)> {
    let briefing_file = briefing::briefing_path(&state.config, &slot.mission_id, &slot.slot_name);
    vec![
        ("QOO_MISSION_ID".into(), slot.mission_id.clone()),
        ("QOO_SLOT_ID".into(), slot.id.clone()),
        ("QOO_SLOT_NAME".into(), slot.slot_name.clone()),
        ("QOO_ROLE".into(), slot.role_name.clone()),
        ("QOO_TOKEN".into(), slot.slot_token.clone()),
        (
            "QOO_BRIEFING_FILE".into(),
            briefing_file.display().to_string(),
        ),
    ]
}

/// Full pane env for a slot: identity plus adapter-specific additions. For
/// qwen-code this writes the process-title preload and effort-settings file
/// and injects `NODE_OPTIONS` / `QWEN_CODE_SYSTEM_SETTINGS_PATH`. Applied at
/// pane creation (herdr cannot set env on an existing pane), so both the
/// layout pass and `start_slot` use it.
fn slot_pane_env(state: &AppState, slot: &MissionSlot) -> AppResult<Vec<(String, String)>> {
    let mut env = slot_env(state, slot);
    if slot.adapter == "qwen-code" {
        let eff = catalog::effective_spawn(
            &state.settings,
            &slot.adapter,
            slot.model.as_deref(),
            slot.effort.as_deref(),
            &slot.extra_args,
        );
        let title = briefing::write_qwen_title_script(&state.config)?;
        env.push(("NODE_OPTIONS".into(), node_options_require(&title)));
        if let Some(effort) = eff.effort.as_deref() {
            let path = briefing::write_qwen_settings(
                &state.config,
                &slot.id,
                eff.model.as_deref(),
                effort,
            )?;
            env.push((
                "QWEN_CODE_SYSTEM_SETTINGS_PATH".into(),
                path.display().to_string(),
            ));
        } else {
            briefing::remove_qwen_settings(&state.config, &slot.id);
        }
    }
    Ok(env)
}

/// Layout per plan §4.1: tab 1 = feed + up to max-1 slots; overflow tabs hold
/// up to max slots each (root pane hosts the first slot of the tab). Within a
/// tab, pane i splits from pane (i-1)/2, alternating right/down (2×2 grid at
/// the default max of 4).
fn open_mission_panes(state: &AppState, mission: &Mission, ws: &str) -> AppResult<()> {
    let max = state.settings.layout.max_panes_per_tab.max(1) as usize;
    let roster = state.db.mission_slots(&mission.id)?;

    let feed_env = vec![("QOO_MISSION_ID".into(), mission.id.clone())];
    let feed_pane = state
        .herdr
        .plugin_pane_open("feed", Some("tab"), Some(ws), None, &feed_env, false)?
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("feed pane open returned no pane")))?;
    state.db.set_feed_pane(&mission.id, Some(&feed_pane))?;
    let feed_info = state
        .herdr
        .pane_get(&feed_pane)?
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("feed pane vanished")))?;
    let tab_label = format!("⚑ {}", mission.title);
    let _ = state.herdr.tab_rename(&feed_info.tab_id, &tab_label);

    let mut tab_index = 1usize;
    let mut panes: Vec<String> = vec![feed_pane];
    let mut in_tab = 1usize; // feed occupies one slot of tab 1

    for slot in &roster {
        // Worktree slots run in their own checkout, not the main repo (Fix 1.2).
        let slot_cwd = Path::new(&slot.cwd);
        if in_tab >= max {
            // Spill into a new tab; its root pane hosts this slot.
            tab_index += 1;
            let label = format!("⚑ {} ({tab_index})", mission.title);
            let env = slot_pane_env(state, slot)?;
            let (_tab, root) = state.herdr.tab_create(ws, slot_cwd, &label, &env)?;
            state.db.set_slot_pane(&slot.id, Some(&root), None)?;
            panes = vec![root];
            in_tab = 1;
            continue;
        }
        // Pane i (1-based) splits from pane (i-1)/2, alternating right/down:
        // a balanced 2×2 grid at the default max of 4 panes per tab.
        let env = slot_pane_env(state, slot)?;
        let i = in_tab;
        let parent = panes[(i - 1) / 2].clone();
        let dir = if i % 2 == 1 { Dir::Right } else { Dir::Down };
        let pane = state.herdr.pane_split(&parent, dir, None, slot_cwd, &env)?;
        state.db.set_slot_pane(&slot.id, Some(&pane), None)?;
        panes.push(pane);
        in_tab += 1;
    }
    Ok(())
}

fn close_mission_panes(state: &AppState, mission_id: &str) -> AppResult<()> {
    let mission = state.db.get_mission(mission_id).ok();
    for slot in state.db.mission_slots(mission_id).unwrap_or_default() {
        if let Some(pane) = &slot.herdr_pane_id {
            let _ = state.herdr.pane_close(pane);
        }
    }
    if let Some(m) = mission {
        if let Some(feed) = &m.feed_pane_id {
            let _ = state.herdr.pane_close(feed);
        }
    }
    Ok(())
}

// ---- Slot lifecycle ----

/// Prompt-carrying adapters get the role prompt + mission orientation;
/// agy/shell/custom rely on the briefing file (+ initial nudge for agy).
fn orientation_prompt(mission: &Mission, slot: &MissionSlot, briefing_file: &Path) -> String {
    if !matches!(slot.adapter.as_str(), "oh-my-pi" | "qwen-code") {
        return String::new();
    }
    let mut parts = Vec::new();
    if !slot.system_prompt.is_empty() {
        parts.push(slot.system_prompt.clone());
    }
    parts.push(format!(
        "Mission \"{}\" (id {}): {}\nYou are @{} ({}). Read {} for your full briefing, then call mission_get_context before starting work.",
        mission.title, mission.id, mission.goal, slot.slot_name, slot.role_name,
        briefing_file.display()
    ));
    parts.join("\n\n")
}

pub fn start_slot(state: &AppState, mission_id: &str, slot_name: &str) -> AppResult<MissionSlot> {
    let mut slot = state.db.get_slot_by_name(mission_id, slot_name)?;
    let mission = state.db.get_mission(mission_id)?;

    // Already hosting a live agent? Adopt it as running and no-op.
    if let Some(pane) = &slot.herdr_pane_id {
        if let Ok(Some(info)) = state.herdr.pane_get(pane) {
            if info.has_agent() {
                if !slot.state.is_live() {
                    state.db.set_slot_state(&slot.id, SlotState::Running)?;
                    slot.state = SlotState::Running;
                }
                return Ok(slot);
            }
        }
    }

    let roster = state.db.mission_slots(mission_id)?;
    let briefing_file = briefing::briefing_path(&state.config, mission_id, slot_name);
    if !briefing_file.exists() {
        briefing::write_briefing(&state.config, &mission, &slot, &roster)?;
    }
    let system_prompt = orientation_prompt(&mission, &slot, &briefing_file);

    let eff = catalog::effective_spawn(
        &state.settings,
        &slot.adapter,
        slot.model.as_deref(),
        slot.effort.as_deref(),
        &slot.extra_args,
    );

    // Pane env (identity + qwen NODE_OPTIONS / effort settings) is applied at
    // pane creation. The qwen MCP config needs the pane id, so it is written
    // after the pane exists, just before launch.
    let pane_env = slot_pane_env(state, &slot)?;

    // Ensure a pane exists (reuse the slot's pane when it survived).
    let pane = match slot.herdr_pane_id.clone() {
        Some(p) if state.herdr.pane_get(&p)?.is_some() => p,
        _ => {
            let anchor = mission.feed_pane_id.clone().or_else(|| {
                roster
                    .iter()
                    .find(|s| s.id != slot.id && s.herdr_pane_id.is_some())
                    .and_then(|s| s.herdr_pane_id.clone())
            });
            let cwd = Path::new(&slot.cwd);
            match anchor {
                Some(a) => state
                    .herdr
                    .pane_split(&a, Dir::Right, None, cwd, &pane_env)?,
                None => {
                    let ws = mission.herdr_workspace_id.as_deref().ok_or_else(|| {
                        AppError::BadRequest("mission has no herdr workspace".into())
                    })?;
                    let (_tab, root) = state.herdr.tab_create(
                        ws,
                        cwd,
                        &format!("⚑ {} (@{})", mission.title, slot.slot_name),
                        &pane_env,
                    )?;
                    root
                }
            }
        }
    };
    let agent_name = agent_name_for(mission_id, slot_name);
    state
        .db
        .set_slot_pane(&slot.id, Some(&pane), Some(&agent_name))?;
    slot.herdr_pane_id = Some(pane.clone());
    slot.agent_name = Some(agent_name.clone());

    // qwen MCP config (carries the pane id) and the launch plan.
    let mcp_config_path = if slot.adapter == "qwen-code" {
        Some(briefing::write_qwen_mcp_config(
            &state.config,
            &mission,
            &slot,
        )?)
    } else {
        None
    };
    let qwen_settings_path = if slot.adapter == "qwen-code" && eff.effort.is_some() {
        Some(briefing::qwen_settings_path(&state.config, &slot.id))
    } else {
        None
    };
    let launch = adapters::build_launch(&LaunchOptions {
        adapter: &slot.adapter,
        model: eff.model.as_deref(),
        extra_args: &eff.extra_args,
        system_prompt: &system_prompt,
        mcp_config_path,
        binary_override: eff.binary.as_deref(),
        shell_override: eff.shell.as_deref(),
        effort: eff.effort.as_deref(),
        qwen_settings_path,
    })?;

    let expects_agent = matches!(slot.adapter.as_str(), "oh-my-pi" | "agy" | "qwen-code");
    match launch.plan {
        LaunchPlan::AgentStart { kind, args } => {
            match state
                .herdr
                .agent_start(&agent_name, kind, &pane, &args, 60_000)
            {
                Ok(()) => {
                    state.db.set_slot_state(&slot.id, SlotState::Running)?;
                }
                Err(HerdrError::NotReady(_)) => {
                    // Blocked during startup (e.g. agy folder-trust prompt):
                    // the agent exists; surface it and queue the first nudge.
                    let info = state.herdr.pane_get(&pane)?;
                    if info.map(|i| i.has_agent()).unwrap_or(false) {
                        state.db.set_slot_state(&slot.id, SlotState::Running)?;
                        state.system_event(
                            mission_id,
                            Some(slot_name),
                            &format!(
                                "@{slot_name} is blocked at startup (trust or approval prompt?) — answer it in the pane."
                            ),
                        );
                    } else {
                        state.db.set_slot_state(&slot.id, SlotState::Stopped)?;
                        return Err(AppError::Internal(anyhow::anyhow!(
                            "agent start: not ready and no agent detected"
                        )));
                    }
                }
                Err(e) => {
                    state.db.set_slot_state(&slot.id, SlotState::Stopped)?;
                    return Err(e.into());
                }
            }
        }
        LaunchPlan::PaneRun { command_line } => {
            // A reused post-restart pane never got the creation-time env, so
            // inject NODE_OPTIONS / effort settings into the command line.
            let command_line = if slot.adapter == "qwen-code" {
                let mut parts: Vec<String> = vec!["env".into()];
                for (k, v) in pane_env.iter().filter(|(k, _)| k == "NODE_OPTIONS") {
                    parts.push(format!("{k}={}", shell_words::quote(v)));
                }
                for (k, v) in &launch.env {
                    parts.push(format!("{k}={}", shell_words::quote(v)));
                }
                if parts.len() > 1 {
                    format!("{} {}", parts.join(" "), command_line)
                } else {
                    command_line
                }
            } else {
                command_line
            };
            state.herdr.pane_run(&pane, &command_line)?;
            state.db.set_slot_state(&slot.id, SlotState::Running)?;
            if expects_agent {
                // Wait for herdr detection, then name the agent.
                let deadline = Instant::now() + Duration::from_secs(60);
                let mut detected = false;
                while Instant::now() < deadline {
                    if let Ok(Some(info)) = state.herdr.pane_get(&pane) {
                        if info.has_agent() {
                            detected = true;
                            break;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(400));
                }
                if detected {
                    let _ = state.herdr.agent_rename(&pane, &agent_name);
                } else {
                    state.system_event(
                        mission_id,
                        Some(slot_name),
                        &format!("@{slot_name}: agent not detected yet; check the pane."),
                    );
                }
            }
        }
        LaunchPlan::ShellOnly => {
            state.db.set_slot_state(&slot.id, SlotState::Running)?;
        }
    }

    // agy carries its briefing via an initial nudge once ready.
    if slot.adapter == "agy" {
        // Re-read so the nudge sees the Running state just written.
        let fresh = state.db.get_slot_by_name(mission_id, slot_name)?;
        let text = adapters::agy::initial_nudge(&briefing_file.display().to_string());
        let _ = deliver_nudge(state, &mission, &fresh, &text);
    }

    state.db.get_slot_by_name(mission_id, slot_name)
}

pub fn stop_slot(state: &AppState, mission_id: &str, slot_name: &str) -> AppResult<MissionSlot> {
    let slot = state.db.get_slot_by_name(mission_id, slot_name)?;
    if let Some(pane) = &slot.herdr_pane_id {
        if let Some(info) = state.herdr.pane_get(pane)? {
            let had_agent = info.has_agent();
            // Pane-level keys reach shell/custom panes too (agent send-keys
            // errors when no agent is detected). Two presses: interrupt the
            // turn, then exit the CLI.
            let _ = state.herdr.send_keys(pane, &["ctrl+c"]);
            std::thread::sleep(Duration::from_millis(150));
            let _ = state.herdr.send_keys(pane, &["ctrl+c"]);
            // Wait for the agent to exit so an immediate restart does not
            // adopt the still-dying agent as "already running".
            if had_agent {
                let deadline = Instant::now() + Duration::from_secs(3);
                while Instant::now() < deadline {
                    match state.herdr.pane_get(pane)? {
                        Some(info) if !info.has_agent() => break,
                        None => break,
                        _ => std::thread::sleep(Duration::from_millis(150)),
                    }
                }
            }
        }
    }
    state.db.set_slot_state(&slot.id, SlotState::Stopped)?;
    state.db.get_slot_by_name(mission_id, slot_name)
}

pub fn restart_slot(state: &AppState, mission_id: &str, slot_name: &str) -> AppResult<MissionSlot> {
    let slot = stop_slot(state, mission_id, slot_name)?;
    // If the agent refused to exit, do not silently adopt it as running.
    if let Some(pane) = &slot.herdr_pane_id {
        if let Ok(Some(info)) = state.herdr.pane_get(pane) {
            if info.has_agent() {
                return Err(AppError::Conflict(format!(
                    "@{slot_name} is still shutting down; try Restart again in a moment"
                )));
            }
        }
    }
    start_slot(state, mission_id, slot_name)
}

// ---- Nudge delivery (D6) ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NudgeOutcome {
    Sent,
    Queued,
    NotRunning,
    Failed,
}

fn nudge_target(slot: &MissionSlot) -> Option<String> {
    if !slot.state.is_live() {
        return None;
    }
    // Target the pane, not the stored agent name: after a restart the name
    // may be stale while the pane id is authoritative.
    slot.herdr_pane_id.clone()
}

/// Deliver one nudge; queue it when the agent is blocked. Callers own the
/// feed event semantics; this only adds the muted "queued" marker.
fn deliver_nudge(
    state: &AppState,
    mission: &Mission,
    slot: &MissionSlot,
    text: &str,
) -> AppResult<NudgeOutcome> {
    let Some(target) = nudge_target(slot) else {
        return Ok(NudgeOutcome::NotRunning);
    };
    // A shell slot has no agent; typing the nudge would run it as a command.
    if slot.adapter == "shell" {
        return Ok(NudgeOutcome::NotRunning);
    }
    match state.herdr.agent_prompt(&target, text) {
        Ok(()) => Ok(NudgeOutcome::Sent),
        Err(HerdrError::Blocked) => {
            state.db.queue_nudge(&slot.id, text)?;
            state.system_event(
                &mission.id,
                Some(&slot.slot_name),
                &format!("queued for @{} (blocked)", slot.slot_name),
            );
            Ok(NudgeOutcome::Queued)
        }
        Err(HerdrError::NotFound(_)) => Ok(NudgeOutcome::NotRunning),
        Err(e) => {
            state.system_event(
                &mission.id,
                Some(&slot.slot_name),
                &format!("nudge to @{} failed: {e}", slot.slot_name),
            );
            Ok(NudgeOutcome::Failed)
        }
    }
}

/// Format `--require <path>` for `NODE_OPTIONS`. Node's `NODE_OPTIONS` parser
/// recognizes double quotes (with `\"` / `\\` escapes), not single quotes.
fn node_options_require(path: &Path) -> String {
    let raw = path.display().to_string();
    if raw
        .chars()
        .any(|c| c.is_whitespace() || c == '"' || c == '\\')
    {
        let escaped = raw.replace('\\', "\\\\").replace('"', "\\\"");
        format!("--require \"{escaped}\"")
    } else {
        format!("--require {raw}")
    }
}

/// Cross-process non-blocking exclusive lock for a slot's nudge queue.
/// Returns `Ok(None)` when another hook process is already flushing this slot.
fn try_lock_slot_flush(config: &AppConfig, slot_id: &str) -> AppResult<Option<std::fs::File>> {
    let dir = config.runtime_dir();
    std::fs::create_dir_all(&dir)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("runtime dir: {e}")))?;
    let path = dir.join(format!("flush-{slot_id}.lock"));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("open flush lock: {e}")))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => {
            Err(AppError::Internal(anyhow::anyhow!("lock flush file: {e}")))
        }
    }
}

/// Flush a slot's queue in FIFO order. Stops at the first blocked delivery;
/// drops nudges past `nudge_max_attempts` with a system event.
pub fn flush_pending_nudges(state: &AppState, socket: &str, pane_id: &str) -> AppResult<usize> {
    let Some(slot) = state.db.slot_by_pane(socket, pane_id) else {
        return Ok(0);
    };
    if !slot.state.is_live() {
        return Ok(0);
    }
    // Cross-process per-slot lock: concurrent hook processes must not double-deliver.
    let Some(_guard) = try_lock_slot_flush(&state.config, &slot.id)? else {
        return Ok(0);
    };
    flush_slot_queue(state, &slot)
}

fn flush_slot_queue(state: &AppState, slot: &MissionSlot) -> AppResult<usize> {
    let mission = state.db.get_mission(&slot.mission_id)?;
    let max = state.settings.runtime.nudge_max_attempts as i64;
    let Some(target) = nudge_target(slot) else {
        return Ok(0);
    };
    let mut flushed = 0;
    for nudge in state.db.pending_nudges(&slot.id)? {
        state.db.bump_nudge_attempts(nudge.id)?;
        if nudge.attempts + 1 > max {
            state.db.delete_nudge(nudge.id)?;
            state.system_event(
                &mission.id,
                Some(&slot.slot_name),
                &format!(
                    "dropped queued nudge for @{} after {} attempts",
                    slot.slot_name, max
                ),
            );
            continue;
        }
        match state.herdr.agent_prompt(&target, &nudge.text) {
            Ok(()) => {
                state.db.delete_nudge(nudge.id)?;
                flushed += 1;
            }
            Err(HerdrError::Blocked) => break,
            Err(HerdrError::NotFound(_)) => {
                state.db.delete_nudge(nudge.id)?;
                state.system_event(
                    &mission.id,
                    Some(&slot.slot_name),
                    &format!(
                        "@{} is not running; queued message not delivered",
                        slot.slot_name
                    ),
                );
            }
            Err(_) => break,
        }
    }
    Ok(flushed)
}

// ---- Feed & collaboration ----

pub fn post_update(
    state: &AppState,
    mission_id: &str,
    from_slot: Option<&str>,
    summary: &str,
    details: &str,
) -> AppResult<FeedEvent> {
    state.db.get_mission(mission_id)?;
    state.db.insert_event(
        mission_id,
        EventType::Update,
        from_slot,
        None,
        summary,
        details,
        None,
        &[],
    )
}

pub fn handoff(
    state: &AppState,
    mission_id: &str,
    from_slot: Option<&str>,
    to_slot: &str,
    summary: &str,
    details: &str,
) -> AppResult<(FeedEvent, bool)> {
    let mission = state.db.get_mission(mission_id)?;
    let target = state.db.get_slot_by_name(mission_id, to_slot)?;
    if let Some(from) = from_slot {
        state.db.get_slot_by_name(mission_id, from)?;
    }
    let ev = state.db.insert_event(
        mission_id,
        EventType::Handoff,
        from_slot,
        Some(to_slot),
        summary,
        details,
        None,
        &[],
    )?;

    let mut nudged = false;
    if mission.auto_nudge {
        let text = format!(
            "[qoo handoff from @{} (#{})]: {} — Call mission_read_feed(since_id={}) for full details.",
            from_slot.unwrap_or("human"),
            ev.id,
            summary,
            ev.id - 1
        );
        match deliver_nudge(state, &mission, &target, &text)? {
            NudgeOutcome::Sent | NudgeOutcome::Queued => nudged = true,
            NudgeOutcome::NotRunning => {
                state.system_event(
                    mission_id,
                    Some(to_slot),
                    &format!("@{to_slot} is not running; message not delivered"),
                );
            }
            NudgeOutcome::Failed => {}
        }
        if nudged {
            state.notify(
                &format!("Qoo: handoff to @{to_slot}"),
                summary,
                Sound::Done,
                state.settings.notifications.on_handoff,
            );
        }
    }
    Ok((ev, nudged))
}

pub fn ask_human(
    state: &AppState,
    mission_id: &str,
    from_slot: Option<&str>,
    question: &str,
    context: &str,
    options: &[FeedOption],
) -> AppResult<FeedEvent> {
    state.db.get_mission(mission_id)?;
    let ev = state.db.insert_event(
        mission_id,
        EventType::AskHuman,
        from_slot,
        None,
        question,
        context,
        None,
        options,
    )?;
    if let Some(from) = from_slot {
        if let Ok(slot) = state.db.get_slot_by_name(mission_id, from) {
            state.db.set_slot_state(&slot.id, SlotState::WaitingHuman)?;
            if let Some(pane) = &slot.herdr_pane_id {
                let title = format!("❓ {}", truncate_chars(question, 77));
                let _ = state.herdr.report_title(pane, Some(&title));
            }
            state.notify(
                &format!("Qoo: @{from} asks"),
                question,
                Sound::Request,
                state.settings.notifications.on_ask_human,
            );
        }
    }
    Ok(ev)
}

pub fn human_reply(
    state: &AppState,
    mission_id: &str,
    event_id: i64,
    message: &str,
) -> AppResult<FeedEvent> {
    let mission = state.db.get_mission(mission_id)?;
    let question = state.db.get_event(event_id)?;
    if question.mission_id != mission_id {
        return Err(AppError::NotFound(format!(
            "event {event_id} in mission {mission_id}"
        )));
    }
    if question.event_type != EventType::AskHuman {
        return Err(AppError::BadRequest(
            "event is not an ask_human question".into(),
        ));
    }
    state.db.resolve_event(event_id)?;
    let reply = state.db.insert_event(
        mission_id,
        EventType::HumanReply,
        None,
        question.from_slot.as_deref(),
        message,
        "",
        Some(event_id),
        &[],
    )?;

    if let Some(from) = &question.from_slot {
        if let Ok(slot) = state.db.get_slot_by_name(mission_id, from) {
            if mission.auto_nudge {
                let text = format!(
                    "[qoo human reply (#{})]: {} — Call mission_check_reply(question_id={}) for full details.",
                    reply.id, message, event_id
                );
                let _ = deliver_nudge(state, &mission, &slot, &text)?;
            }
            // If the slot still has another unresolved question, keep it
            // WaitingHuman and point the title at that question; only clear
            // the title and resume when none remain.
            let next = state
                .db
                .latest_unresolved_question(mission_id, from)
                .ok()
                .flatten();
            match next {
                Some(q) => {
                    if let Some(pane) = &slot.herdr_pane_id {
                        let title = format!("❓ {}", truncate_chars(&q.summary, 77));
                        let _ = state.herdr.report_title(pane, Some(&title));
                    }
                    if slot.state != SlotState::WaitingHuman {
                        state.db.set_slot_state(&slot.id, SlotState::WaitingHuman)?;
                    }
                }
                None => {
                    if let Some(pane) = &slot.herdr_pane_id {
                        let _ = state.herdr.report_title(pane, None);
                    }
                    if slot.state == SlotState::WaitingHuman {
                        state.db.set_slot_state(&slot.id, SlotState::Running)?;
                    }
                }
            }
        }
    }
    Ok(reply)
}

pub fn user_message(
    state: &AppState,
    mission_id: &str,
    to_slot: Option<&str>,
    message: &str,
    nudge: bool,
) -> AppResult<FeedEvent> {
    let mission = state.db.get_mission(mission_id)?;
    if let Some(to) = to_slot {
        state.db.get_slot_by_name(mission_id, to)?;
    }
    let ev = state.db.insert_event(
        mission_id,
        EventType::UserMessage,
        None,
        to_slot,
        message,
        "",
        None,
        &[],
    )?;
    if !nudge {
        return Ok(ev);
    }
    let text = format!("[qoo message from human (#{}]): {}", ev.id, message);
    match to_slot {
        Some(to) => {
            let slot = state.db.get_slot_by_name(mission_id, to)?;
            if let NudgeOutcome::NotRunning = deliver_nudge(state, &mission, &slot, &text)? {
                state.system_event(
                    mission_id,
                    Some(to),
                    &format!("@{to} is not running; message not delivered"),
                );
            }
        }
        // @all: broadcast into every live slot.
        None => {
            for slot in state.db.mission_slots(mission_id)? {
                let _ = deliver_nudge(state, &mission, &slot, &text)?;
            }
        }
    }
    Ok(ev)
}

pub fn nudge_slot(
    state: &AppState,
    mission_id: &str,
    slot_name: &str,
    message: &str,
) -> AppResult<NudgeOutcome> {
    let mission = state.db.get_mission(mission_id)?;
    let slot = state.db.get_slot_by_name(mission_id, slot_name)?;
    if !slot.state.is_live() {
        return Err(AppError::BadRequest(format!("@{slot_name} is not running")));
    }
    deliver_nudge(state, &mission, &slot, message)
}

// ---- Hooks & restart reconciliation ----

/// `pane.agent_status_changed` / `pane.exited` / `pane.closed` for a known
/// slot of this socket. The cheap no-op path lives in the CLI hook handler.
pub fn on_pane_event(state: &AppState, socket: &str, event: &str, payload: &Value) {
    let Some(pane_id) = payload.get("pane_id").and_then(Value::as_str) else {
        return;
    };
    let Some(slot) = state.db.slot_by_pane(socket, pane_id) else {
        return;
    };
    let Ok(mission) = state.db.get_mission(&slot.mission_id) else {
        return;
    };
    match event {
        "pane.agent_status_changed" | "pane_agent_status_changed" => {
            let status = payload
                .get("agent_status")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            if matches!(status, "idle" | "done") {
                let _ = flush_pending_nudges(state, socket, pane_id);
                if status == "idle" {
                    state.notify(
                        &format!("Qoo: @{} idle", slot.slot_name),
                        &mission.title,
                        Sound::Done,
                        state.settings.notifications.on_idle,
                    );
                }
            }
        }
        "pane.exited" | "pane_exited" => {
            let _ = state.db.set_slot_state(&slot.id, SlotState::Exited);
            state.system_event(
                &mission.id,
                Some(&slot.slot_name),
                &format!("@{} exited", slot.slot_name),
            );
        }
        "pane.closed" | "pane_closed" => {
            let _ = state.db.set_slot_state(&slot.id, SlotState::Stopped);
            let _ = state.db.set_slot_pane(&slot.id, None, None);
            state.system_event(
                &mission.id,
                Some(&slot.slot_name),
                &format!("@{} pane closed", slot.slot_name),
            );
        }
        _ => {}
    }
}

/// Startup reconciliation for every active mission of this herdr server.
/// Never opens feed panes automatically.
pub fn reconcile_startup(state: &AppState, socket: &str) -> AppResult<()> {
    for mission in state.db.active_missions_for_socket(socket)? {
        if let Some(feed) = mission.feed_pane_id.clone() {
            if state.herdr.pane_get(&feed)?.is_none() {
                let _ = state.db.set_feed_pane(&mission.id, None);
            }
        }
        for slot in state.db.mission_slots(&mission.id)? {
            let Some(pane) = slot.herdr_pane_id.clone() else {
                continue;
            };
            match state.herdr.pane_get(&pane)? {
                None => {
                    let _ = state.db.set_slot_state(&slot.id, SlotState::Stopped);
                    let _ = state.db.set_slot_pane(&slot.id, None, None);
                    state.system_event(
                        &mission.id,
                        Some(&slot.slot_name),
                        &format!("@{} pane is gone after restart", slot.slot_name),
                    );
                }
                Some(info) if info.has_agent() => {
                    // Names assigned via rename are lost across restarts.
                    if let Some(name) = &slot.agent_name {
                        let _ = state.herdr.agent_rename(&pane, name);
                    }
                    if slot.state == SlotState::WaitingHuman {
                        if let Ok(question) =
                            latest_unresolved_question(state, &mission.id, &slot.slot_name)
                        {
                            let title = format!("❓ {}", truncate_chars(&question.summary, 80));
                            let _ = state.herdr.report_title(&pane, Some(&title));
                        }
                    }
                    if info.is_ready() {
                        let _ = flush_pending_nudges(state, socket, &pane);
                    }
                }
                Some(_) => {
                    if state.settings.restore.auto_restart_slots {
                        if let Err(e) = start_slot(state, &mission.id, &slot.slot_name) {
                            state.system_event(
                                &mission.id,
                                Some(&slot.slot_name),
                                &format!("Failed to restart @{}: {e}", slot.slot_name),
                            );
                        }
                    } else {
                        state.system_event(
                            &mission.id,
                            Some(&slot.slot_name),
                            &format!(
                                "@{} needs restart after herdr restart (press r in the feed)",
                                slot.slot_name
                            ),
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

fn latest_unresolved_question(
    state: &AppState,
    mission_id: &str,
    slot_name: &str,
) -> AppResult<FeedEvent> {
    state
        .db
        .latest_unresolved_question(mission_id, slot_name)?
        .ok_or_else(|| AppError::NotFound("no unresolved question".into()))
}

// ---- Archive / delete / cleanup ----

pub fn archive_mission(state: &AppState, mission_id: &str) -> AppResult<()> {
    let mission = state.db.get_mission(mission_id)?;
    let slots = state.db.mission_slots(mission_id)?;
    for slot in &slots {
        if slot.state.is_live() {
            let _ = stop_slot(state, mission_id, &slot.slot_name);
        }
    }
    // Commit all DB transitions before closing panes so archiving from inside
    // the feed TUI cannot be killed mid-update before the mission is archived.
    for slot in &slots {
        state.db.set_slot_pane(&slot.id, None, None)?;
        state.db.delete_slot_nudges(&slot.id)?;
        let _ = std::fs::remove_file(
            state
                .config
                .runtime_dir()
                .join(format!("flush-{}.lock", slot.id)),
        );
    }
    state.db.set_feed_pane(mission_id, None)?;
    state
        .db
        .set_mission_status(mission_id, MissionStatus::Archived)?;
    state.system_event(mission_id, None, "Mission archived.");

    for slot in &slots {
        if let Some(pane) = &slot.herdr_pane_id {
            let _ = state.herdr.pane_close(pane);
        }
    }
    if let Some(feed) = &mission.feed_pane_id {
        let current_pane = std::env::var("HERDR_PANE_ID").ok();
        // When invoked from inside the feed pane itself, let the TUI exit
        // cleanly instead of sending SIGHUP to our own process.
        if current_pane.as_deref() != Some(feed.as_str()) {
            let _ = state.herdr.pane_close(feed);
        }
    }
    Ok(())
}

pub fn delete_mission_full(state: &AppState, mission_id: &str) -> AppResult<()> {
    let mission = state.db.get_mission(mission_id)?;
    let _ = close_mission_panes(state, mission_id);
    for slot in state.db.mission_slots(mission_id)? {
        if let Some(wt) = &slot.worktree_path {
            // Best-effort: keep the branch, drop the checkout.
            let _ =
                state
                    .rt()
                    .block_on(worktree::remove(&state.config, Path::new(&mission.cwd), wt));
        }
        let _ = std::fs::remove_file(
            state
                .config
                .runtime_dir()
                .join(format!("mcp-{}.json", slot.id)),
        );
        let _ = std::fs::remove_file(
            state
                .config
                .runtime_dir()
                .join(format!("flush-{}.lock", slot.id)),
        );
        briefing::remove_qwen_settings(&state.config, &slot.id);
    }
    let _ = std::fs::remove_dir_all(state.config.briefings_dir().join(mission_id));
    state.db.delete_mission(mission_id)?;
    Ok(())
}

pub fn cleanup_worktrees(state: &AppState, mission_id: &str) -> AppResult<Vec<String>> {
    let mission = state.db.get_mission(mission_id)?;
    let mut removed = Vec::new();
    let mut errors = Vec::new();
    for slot in state.db.mission_slots(mission_id)? {
        let Some(wt) = slot.worktree_path.clone() else {
            continue;
        };
        if slot.state.is_live() {
            let _ = stop_slot(state, mission_id, &slot.slot_name);
        }
        match state.rt().block_on(worktree::remove(
            &state.config,
            Path::new(&mission.cwd),
            &wt,
        )) {
            Ok(()) => {
                state.db.clear_slot_worktree(&slot.id)?;
                removed.push(wt);
            }
            Err(e) => errors.push(e.to_string()),
        }
    }
    if !errors.is_empty() {
        return Err(AppError::Conflict(errors.join("; ")));
    }
    Ok(removed)
}

pub fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    s.chars().take(max).collect::<String>() + "…"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_name_grammar() {
        let name = agent_name_for("abcd1234-ef56-7890-abcd-ef1234567890", "coder");
        assert_eq!(name, "qabcd-coder");
        assert!(name.len() <= 32);
        let long = agent_name_for("abcd1234", &"x".repeat(40));
        assert!(long.len() <= 32);
        assert!(long.starts_with("qabcd-"));
        assert!(long
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'));
        // Underscores in slot names normalize to hyphens.
        assert_eq!(agent_name_for("ffff0000", "my_slot"), "qffff-my-slot");
    }

    #[test]
    fn truncate_is_char_safe() {
        assert_eq!(truncate_chars("abc", 5), "abc");
        assert_eq!(truncate_chars("abcdef", 3), "abc…");
        let cjk = "中文問題".repeat(30);
        let t = truncate_chars(&cjk, 80);
        assert_eq!(t.chars().count(), 81); // 80 + ellipsis
    }

    #[test]
    fn secret_is_64_hex() {
        let s = random_hex_secret();
        assert_eq!(s.len(), 64);
        assert!(s.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(s, random_hex_secret());
    }

    #[test]
    fn node_options_require_double_quotes_spaces() {
        assert_eq!(
            node_options_require(Path::new("/home/u/.local/share/qoo/runtime/qwen-title.js")),
            "--require /home/u/.local/share/qoo/runtime/qwen-title.js"
        );
        assert_eq!(
            node_options_require(Path::new("/tmp/my data/qwen-title.js")),
            "--require \"/tmp/my data/qwen-title.js\""
        );
    }

    #[test]
    fn slot_flush_lock_is_mutually_exclusive_across_handles() {
        let dir = tempfile::tempdir().unwrap();
        let config = AppConfig {
            data_dir: dir.path().to_path_buf(),
            config_dir: dir.path().join("config"),
            extra_path: None,
        };
        let first = try_lock_slot_flush(&config, "slot-1").unwrap();
        assert!(first.is_some());
        // A second independent handle (as in a second hook process) must see
        // the lock held and back off.
        let second = try_lock_slot_flush(&config, "slot-1").unwrap();
        assert!(second.is_none());
        // Dropping the guard releases the lock for the next caller.
        drop(first);
        assert!(try_lock_slot_flush(&config, "slot-1").unwrap().is_some());
    }
}

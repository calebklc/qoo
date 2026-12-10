use std::path::{Path, PathBuf};

use crate::config::AppConfig;
use crate::db::models::{Mission, MissionSlot};
use crate::error::{AppError, AppResult};

pub fn briefing_path(config: &AppConfig, mission_id: &str, slot_name: &str) -> PathBuf {
    config
        .briefings_dir()
        .join(mission_id)
        .join(format!("{slot_name}.md"))
}

/// Per-slot BRIEFING.md: mission goal, conventions, role, roster, and the
/// collaboration protocol (MCP tools with CLI fallback).
pub fn render(mission: &Mission, slot: &MissionSlot, roster: &[MissionSlot]) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "# Mission Briefing — @{} ({})\n\n",
        slot.slot_name, slot.role_name
    ));
    s.push_str(&format!(
        "**Mission:** {}  \n**Mission ID:** `{}`\n\n",
        mission.title, mission.id
    ));
    s.push_str(&format!("## Goal\n\n{}\n\n", mission.goal));
    if !mission.conventions.is_empty() {
        s.push_str(&format!(
            "## Team Conventions\n\n{}\n\n",
            mission.conventions
        ));
    }
    if !slot.system_prompt.is_empty() {
        s.push_str(&format!("## Your Role\n\n{}\n\n", slot.system_prompt));
    }
    s.push_str("## Crew Roster\n\n");
    for r in roster {
        s.push_str(&format!(
            "- `@{}` — {} (adapter: {}){}\n",
            r.slot_name,
            r.role_name,
            r.adapter,
            if r.is_lead { " **[lead]**" } else { "" }
        ));
    }
    s.push_str(&format!(
        "\n## Collaboration Protocol\n\n\
         You are slot `@{slot}` in mission `{mid}`. Coordinate through the Qoo mission feed:\n\n\
         - `mission_get_context` — mission goal, conventions, roster, live statuses. Call this first.\n\
         - `mission_read_feed` — read what the team has posted (use `since_id` to poll).\n\
         - `mission_post_update` — post a concise progress update after each meaningful chunk.\n\
         - `mission_handoff` — pass work to another slot (`to_slot`, `summary`, `details`).\n\
         - `mission_ask_human` — ask the human a blocking question; returns `question_id`. Pass `options` \
         (array of {{key, label, description?, recommended?, group?, group_title?}}) to render selectable answer cards.\n\
         - `mission_check_reply` — poll for the human's answer to your question.\n\n\
         When another slot hands off to you, you will receive a wake-up message in this terminal; \
         read the feed for details before acting.\n\n\
         ### CLI fallback (if MCP tools are unavailable)\n\n\
         Inside this slot pane the `qoo mission …` commands work without flags: identity comes \
         from `QOO_TOKEN` / `QOO_MISSION_ID` / `QOO_SLOT_NAME` in your environment (or the pane \
         identity after a restart). If those are absent (e.g. shared MCP process), pass identity \
         explicitly:\n\n\
         ```bash\n\
         qoo mission context --mission {mid}\n\
         qoo mission feed --mission {mid} --since 0\n\
         qoo mission post \"<summary>\" --details \"<details>\" --mission {mid} --from {slot}\n\
         qoo mission handoff <to_slot> \"<summary>\" --details \"<details>\" --mission {mid} --from {slot}\n\
         qoo mission ask \"<question>\" --context \"<context>\" --options '<json array>' --mission {mid} --from {slot}\n\
         qoo mission check-reply <question_id> --mission {mid}\n\
         ```\n\n\
         Output is plain text by default (add `--json` for machine-readable JSON). \
         `qoo mission ask` also accepts `--option 'A=Label'` (repeatable) with `--recommended A`, \
         and `qoo mission check-reply --wait` blocks until the human answers \
         (`--timeout <secs>`, exit 124 on timeout).\n",
        slot = slot.slot_name,
        mid = mission.id,
    ));
    s
}

pub fn write_briefing(
    config: &AppConfig,
    mission: &Mission,
    slot: &MissionSlot,
    roster: &[MissionSlot],
) -> AppResult<PathBuf> {
    let path = briefing_path(config, &mission.id, &slot.slot_name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("briefing dir: {e}")))?;
    }
    let content = render(mission, slot, roster);
    std::fs::write(&path, content)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("write briefing: {e}")))?;
    Ok(path)
}

/// Per-slot qwen-code MCP config with an explicit env block, so the bridge
/// works even when qwen spawns MCP servers with a sanitized environment, and
/// identity survives herdr restores (the file persists; pane env does not).
pub fn write_qwen_mcp_config(
    config: &AppConfig,
    mission: &Mission,
    slot: &MissionSlot,
) -> AppResult<PathBuf> {
    let exe = std::env::current_exe()
        .map_err(|e| AppError::Internal(anyhow::anyhow!("current_exe: {e}")))?;
    let path = config.runtime_dir().join(format!("mcp-{}.json", slot.id));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("runtime dir: {e}")))?;
    }
    let mut env = serde_json::json!({
        "QOO_TOKEN": slot.slot_token,
        "QOO_MISSION_ID": slot.mission_id,
        "QOO_SLOT_ID": slot.id,
        "QOO_SLOT_NAME": slot.slot_name,
        "QOO_ROLE": slot.role_name,
    });
    if let Some(socket) = &mission.herdr_socket {
        env["HERDR_SOCKET_PATH"] = serde_json::Value::String(socket.clone());
    }
    if let Some(session) = &mission.herdr_session {
        env["HERDR_SESSION"] = serde_json::Value::String(session.clone());
    }
    if let Some(pane) = &slot.herdr_pane_id {
        env["HERDR_PANE_ID"] = serde_json::Value::String(pane.clone());
    }
    let content = serde_json::json!({
        "mcpServers": {
            "qoo": {
                "command": exe.display().to_string(),
                "args": ["mcp-stdio"],
                "env": env,
            }
        }
    });
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&content).unwrap() + "\n",
    )
    .map_err(|e| AppError::Internal(anyhow::anyhow!("write mcp config: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Contains the slot bearer secret.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| AppError::Internal(anyhow::anyhow!("chmod mcp config: {e}")))?;
    }
    Ok(path)
}

// ---- qwen-code process title ----

/// herdr detects agents by argv[0]; node-based qwen installs run as `node`
/// and stay invisible (P0 spike). This preload renames the process before
/// the CLI boots; injected as `NODE_OPTIONS=--require <path>` pane env.
pub fn qwen_title_path(config: &AppConfig) -> PathBuf {
    config.runtime_dir().join("qwen-title.js")
}

pub fn write_qwen_title_script(config: &AppConfig) -> AppResult<PathBuf> {
    let path = qwen_title_path(config);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("runtime dir: {e}")))?;
    }
    std::fs::write(&path, "process.title = 'qwen';\n")
        .map_err(|e| AppError::Internal(anyhow::anyhow!("write qwen title script: {e}")))?;
    Ok(path)
}

// ---- qwen-code effort settings ----

pub fn qwen_settings_path(config: &AppConfig, runtime_id: &str) -> PathBuf {
    config
        .runtime_dir()
        .join(format!("qwen-settings-{runtime_id}.json"))
}

/// Per-slot qwen-code system settings file injecting the reasoning effort.
/// qwen merges `QWEN_CODE_SYSTEM_SETTINGS_PATH` last, so this overrides
/// user-saved preferences without touching `~/.qwen/settings.json`.
pub fn write_qwen_settings(
    config: &AppConfig,
    runtime_id: &str,
    model: Option<&str>,
    effort: &str,
) -> AppResult<PathBuf> {
    let host_path = std::env::var("QWEN_CODE_SYSTEM_SETTINGS_PATH")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/etc/qwen-code/settings.json"));
    write_qwen_settings_with_paths(
        config,
        runtime_id,
        model,
        effort,
        &host_path,
        crate::adapters::models::qwen_settings_path().as_deref(),
    )
}

/// Path-injectable core so tests never mutate process-global env vars.
fn write_qwen_settings_with_paths(
    config: &AppConfig,
    runtime_id: &str,
    model: Option<&str>,
    effort: &str,
    host_path: &Path,
    user_settings_path: Option<&Path>,
) -> AppResult<PathBuf> {
    let eff = if effort == "off" { "none" } else { effort };
    let mut root: serde_json::Value = std::fs::read_to_string(host_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    if !root["model"].is_object() {
        root["model"] = serde_json::json!({});
    }
    root["model"]["reasoningEffort"] = serde_json::Value::String(eff.to_string());
    let pref_key = user_settings_path
        .and_then(|p| crate::adapters::models::resolve_qwen_model_pref_key_from(p, model));
    if let Some(pref_key) = pref_key {
        if !root["model"]["preferences"].is_object() {
            root["model"]["preferences"] = serde_json::json!({});
        }
        root["model"]["preferences"][pref_key]["reasoning"] = if eff == "none" {
            serde_json::json!({ "enabled": false })
        } else {
            serde_json::json!({ "enabled": true, "effort": eff })
        };
    }
    let path = qwen_settings_path(config, runtime_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("runtime dir: {e}")))?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(&root).unwrap() + "\n")
        .map_err(|e| AppError::Internal(anyhow::anyhow!("write qwen settings: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| AppError::Internal(anyhow::anyhow!("chmod qwen settings: {e}")))?;
    }
    Ok(path)
}

pub fn remove_qwen_settings(config: &AppConfig, runtime_id: &str) {
    let _ = std::fs::remove_file(qwen_settings_path(config, runtime_id));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::models::SlotState;

    fn test_config(dir: &std::path::Path) -> AppConfig {
        AppConfig {
            data_dir: dir.to_path_buf(),
            config_dir: dir.join("config"),
            extra_path: None,
        }
    }

    fn mission() -> Mission {
        Mission {
            id: "m1".into(),
            title: "Ship it".into(),
            goal: "the goal".into(),
            conventions: "be terse".into(),
            crew_name: Some("Pair".into()),
            cwd: "/tmp/p".into(),
            herdr_socket: Some("/tmp/herdr.sock".into()),
            herdr_session: Some("default".into()),
            herdr_workspace_id: Some("w1".into()),
            feed_pane_id: None,
            auto_nudge: true,
            status: crate::db::models::MissionStatus::Active,
            created_at: "t".into(),
            updated_at: "t".into(),
        }
    }

    fn slot(name: &str) -> MissionSlot {
        MissionSlot {
            id: format!("s-{name}"),
            mission_id: "m1".into(),
            slot_name: name.into(),
            role_name: "Role".into(),
            system_prompt: "role prompt".into(),
            adapter: "oh-my-pi".into(),
            model: None,
            effort: None,
            extra_args: vec![],
            is_lead: false,
            use_worktree: false,
            worktree_path: None,
            worktree_branch: None,
            cwd: "/tmp/p".into(),
            herdr_pane_id: Some("w1:p2".into()),
            agent_name: None,
            state: SlotState::Stopped,
            slot_token: "tok".into(),
            sort_order: 0,
        }
    }

    #[test]
    fn briefing_has_no_api_url_and_mentions_cli() {
        let m = mission();
        let s = slot("coder");
        let text = render(&m, &s, &[s.clone(), slot("reviewer")]);
        assert!(text.contains("Ship it"));
        assert!(text.contains("@reviewer"));
        assert!(text.contains("m1"));
        assert!(text.contains("qoo mission context --mission m1"));
        assert!(text.contains("qoo mission check-reply --wait"));
        assert!(text.contains("--option 'A=Label'"));
        assert!(text.contains("--json"));
        assert!(!text.contains("QOO_API_URL"));
        assert!(!text.contains("http://"));
    }

    #[test]
    fn qwen_mcp_config_carries_identity_and_herdr_context() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        let m = mission();
        let s = slot("coder");
        let path = write_qwen_mcp_config(&config, &m, &s).unwrap();
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let env = &v["mcpServers"]["qoo"]["env"];
        assert_eq!(env["QOO_TOKEN"], "tok");
        assert_eq!(env["QOO_MISSION_ID"], "m1");
        assert_eq!(env["HERDR_SOCKET_PATH"], "/tmp/herdr.sock");
        assert_eq!(env["HERDR_SESSION"], "default");
        assert_eq!(env["HERDR_PANE_ID"], "w1:p2");
        assert_eq!(v["mcpServers"]["qoo"]["args"][0], "mcp-stdio");
    }

    #[test]
    fn qwen_title_script_sets_process_title() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        let path = write_qwen_title_script(&config).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "process.title = 'qwen';\n"
        );
    }

    #[test]
    fn write_qwen_settings_injects_effort_and_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());

        // Deterministic qwen user settings for preference-key resolution.
        let qwen_home = dir.path().join("qwen-home");
        std::fs::create_dir_all(&qwen_home).unwrap();
        std::fs::write(
            qwen_home.join("settings.json"),
            r#"{"security":{"auth":{"selectedType":"openai"}},"model":{"name":"active"},
                "modelProviders":{"openai":[{"id":"qwen3.8-flash","baseUrl":"https://example.test/v1"}]}}"#,
        )
        .unwrap();

        // Host system settings base keys are preserved.
        let host = dir.path().join("host-settings.json");
        std::fs::write(&host, r#"{"theme":"dark","model":{"name":"base-model"}}"#).unwrap();

        let user_settings = qwen_home.join("settings.json");
        let path = write_qwen_settings_with_paths(
            &config,
            "slot-1",
            Some("qwen3.8-flash"),
            "high",
            &host,
            Some(&user_settings),
        )
        .unwrap();
        assert_eq!(path, qwen_settings_path(&config, "slot-1"));
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["model"]["name"], "base-model");
        assert_eq!(v["model"]["reasoningEffort"], "high");
        let prefs = v["model"]["preferences"].as_object().unwrap();
        let (key, pref) = prefs
            .iter()
            .find(|(k, _)| k.starts_with("openai/qwen3.8-flash#"))
            .expect("preference key for the requested model");
        assert_eq!(key.len(), "openai/qwen3.8-flash#".len() + 64);
        assert_eq!(pref["reasoning"]["enabled"], true);
        assert_eq!(pref["reasoning"]["effort"], "high");

        // "off" normalizes to "none" and disables reasoning.
        let path = write_qwen_settings_with_paths(
            &config,
            "slot-1",
            Some("qwen3.8-flash"),
            "off",
            &host,
            Some(&user_settings),
        )
        .unwrap();
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["model"]["reasoningEffort"], "none");
        let pref = v["model"]["preferences"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap();
        assert_eq!(pref["reasoning"]["enabled"], false);
        assert!(pref["reasoning"].get("effort").is_none());

        remove_qwen_settings(&config, "slot-1");
        assert!(!qwen_settings_path(&config, "slot-1").exists());
    }
}

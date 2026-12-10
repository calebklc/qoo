//! Central MCP server management across `oh-my-pi`, `agy`, and `qwen-code`,
//! plus discovery/preview of global `SKILL.md` skills.
//!
//! Security invariants:
//! - Never expose secret values: only per-server `env` *key names* are returned.
//! - Preserve every unrelated top-level key (`modelProviders`, `env`, `ui`, …)
//!   and existing per-server `env` values when toggling/editing.
//! - Back up non-empty config files before writing.
//! - Skills preview is confined to the allowed global skill roots (403 otherwise).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::error::{AppError, AppResult};

pub const MCP_AGENTS: [&str; 3] = ["oh-my-pi", "agy", "qwen-code"];

#[derive(Debug, Clone, Serialize)]
pub struct McpServerView {
    pub name: String,
    /// "stdio" | "http"
    pub transport: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    pub enabled: bool,
    /// Key names only — NEVER raw env values.
    pub env_keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentMcpGroup {
    pub agent: String,
    pub config_path: String,
    pub exists: bool,
    pub parse_error: Option<String>,
    pub servers: Vec<McpServerView>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertMcpServerReq {
    pub name: String,
    /// "stdio" | "http"
    pub transport: String,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub url: Option<String>,
    /// Supplied keys are merged over the existing per-server env; `None`
    /// preserves the existing env untouched.
    pub env: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ToggleMcpServerReq {
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkillEntry {
    pub id: String,
    pub source: String,
    pub name: String,
    pub description: String,
    pub path: String,
}

// ---- Config paths & loading ----

fn config_path_for(home: &Path, agent: &str) -> AppResult<PathBuf> {
    match agent {
        "oh-my-pi" => Ok(home.join(".omp/agent/mcp.json")),
        "agy" => Ok(home.join(".gemini/config/mcp_config.json")),
        "qwen-code" => Ok(home.join(".qwen/settings.json")),
        other => Err(AppError::BadRequest(format!(
            "unknown MCP agent '{other}' (expected one of: {})",
            MCP_AGENTS.join(", ")
        ))),
    }
}

/// Load a config file as a JSON object. Missing / 0-byte / whitespace-only
/// files are treated as `{}` (consistent with `adapters::setup_mcp`). The bool
/// reports whether the file had non-empty content (so callers can back it up).
fn load_root(path: &Path) -> AppResult<(Value, bool)> {
    if !path.exists() {
        return Ok((json!({}), false));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("read {}: {e}", path.display())))?;
    if text.trim().is_empty() {
        return Ok((json!({}), false));
    }
    let v: Value = serde_json::from_str(&text)
        .map_err(|e| AppError::BadRequest(format!("{} is not valid JSON: {e}", path.display())))?;
    if !v.is_object() {
        return Err(AppError::BadRequest(format!(
            "{} must contain a JSON object",
            path.display()
        )));
    }
    Ok((v, true))
}

fn write_config(path: &Path, root: &Value, had_non_empty: bool) -> AppResult<()> {
    if had_non_empty {
        let bak = path.with_extension(format!("bak.{}", chrono::Utc::now().format("%Y%m%d%H%M%S")));
        std::fs::copy(path, &bak)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("backup: {e}")))?;
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("create config dir: {e}")))?;
    }
    std::fs::write(path, serde_json::to_string_pretty(root).unwrap() + "\n")
        .map_err(|e| AppError::Internal(anyhow::anyhow!("write config: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| AppError::Internal(anyhow::anyhow!("chmod config: {e}")))?;
    }
    Ok(())
}

fn str_array(v: Option<&Value>) -> Vec<String> {
    v.and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Add/remove `name` from a string-array field, creating the array if absent.
fn set_list_membership(obj: &mut Map<String, Value>, key: &str, name: &str, member: bool) {
    let list = obj.entry(key).or_insert_with(|| json!([]));
    if !list.is_array() {
        *list = json!([]);
    }
    let arr = list.as_array_mut().unwrap();
    let present = arr.iter().any(|v| v.as_str() == Some(name));
    if member && !present {
        arr.push(json!(name));
    } else if !member && present {
        arr.retain(|v| v.as_str() != Some(name));
    }
}

// ---- Reading (GET) ----

fn parse_servers(agent: &str, root: &Value) -> Vec<McpServerView> {
    let Some(servers) = root.get("mcpServers").and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    let disabled: Vec<String> = match agent {
        "oh-my-pi" => str_array(root.get("disabledServers")),
        "qwen-code" => str_array(root.pointer("/mcp/excluded")),
        _ => Vec::new(),
    };
    let mut out = Vec::new();
    for (name, entry) in servers {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let url = entry
            .get("url")
            .or_else(|| entry.get("serverUrl"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let transport = if url.is_some() { "http" } else { "stdio" };
        let command = entry
            .get("command")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let args = str_array(entry.get("args"));
        let mut env_keys: Vec<String> = entry
            .get("env")
            .and_then(|v| v.as_object())
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default();
        env_keys.sort();
        let enabled = match agent {
            "agy" => !entry
                .get("disabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            _ => !disabled.contains(name),
        };
        out.push(McpServerView {
            name: name.clone(),
            transport: transport.into(),
            command,
            args,
            url,
            enabled,
            env_keys,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn group_at(home: &Path, agent: &str) -> AgentMcpGroup {
    let path = config_path_for(home, agent).expect("validated agent");
    let exists = path.exists();
    match load_root(&path) {
        Ok((root, _)) => AgentMcpGroup {
            agent: agent.into(),
            config_path: path.display().to_string(),
            exists,
            parse_error: None,
            servers: parse_servers(agent, &root),
        },
        Err(e) => AgentMcpGroup {
            agent: agent.into(),
            config_path: path.display().to_string(),
            exists,
            parse_error: Some(e.to_string()),
            servers: Vec::new(),
        },
    }
}

// ---- Mutations ----

fn validate_server_name(name: &str) -> AppResult<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.contains('/')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
    if ok {
        Ok(())
    } else {
        Err(AppError::BadRequest(format!(
            "invalid MCP server name '{name}': 1-64 chars of [a-zA-Z0-9._-], no '/'"
        )))
    }
}

fn servers_mut(root: &mut Value) -> AppResult<&mut Map<String, Value>> {
    let servers = root
        .as_object_mut()
        .unwrap()
        .entry("mcpServers")
        .or_insert_with(|| json!({}));
    if !servers.is_object() {
        return Err(AppError::BadRequest(
            "existing mcpServers is not an object".into(),
        ));
    }
    Ok(servers.as_object_mut().unwrap())
}

fn upsert_at(home: &Path, agent: &str, req: &UpsertMcpServerReq) -> AppResult<AgentMcpGroup> {
    validate_server_name(&req.name)?;
    let path = config_path_for(home, agent)?;
    let (mut root, had_non_empty) = load_root(&path)?;

    // Start from the existing entry so unknown per-server fields (and the agy
    // `disabled` flag) survive an edit.
    let existing = root
        .get("mcpServers")
        .and_then(|v| v.get(&req.name))
        .and_then(|v| v.as_object())
        .cloned();
    let mut entry = existing.unwrap_or_default();

    match req.transport.as_str() {
        "stdio" => {
            let command = req
                .command
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AppError::BadRequest("stdio transport requires a non-empty command".into())
                })?;
            entry.remove("url");
            entry.remove("type");
            entry.remove("serverUrl");
            entry.insert("command".into(), json!(command));
            entry.insert("args".into(), json!(req.args.clone().unwrap_or_default()));
        }
        "http" => {
            let url = req
                .url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AppError::BadRequest("http transport requires a non-empty url".into())
                })?;
            if !url.starts_with("http://") && !url.starts_with("https://") {
                return Err(AppError::BadRequest(
                    "http url must start with http:// or https://".into(),
                ));
            }
            entry.remove("command");
            entry.remove("args");
            entry.remove("serverUrl");
            entry.insert("url".into(), json!(url));
            if agent == "oh-my-pi" {
                entry.insert("type".into(), json!("http"));
            } else {
                entry.remove("type");
            }
        }
        other => {
            return Err(AppError::BadRequest(format!(
                "unknown transport '{other}' (stdio | http)"
            )))
        }
    }

    // Merge supplied env keys over the existing env; None preserves it.
    if let Some(env) = &req.env {
        let mut merged = entry
            .get("env")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        for (k, v) in env {
            merged.insert(k.clone(), json!(v));
        }
        if merged.is_empty() {
            entry.remove("env");
        } else {
            entry.insert("env".into(), Value::Object(merged));
        }
    }

    servers_mut(&mut root)?.insert(req.name.clone(), Value::Object(entry));
    write_config(&path, &root, had_non_empty)?;
    Ok(group_at(home, agent))
}

fn toggle_at(home: &Path, agent: &str, name: &str, enabled: bool) -> AppResult<AgentMcpGroup> {
    let path = config_path_for(home, agent)?;
    let (mut root, had_non_empty) = load_root(&path)?;
    let exists = root
        .get("mcpServers")
        .and_then(|v| v.as_object())
        .map(|o| o.contains_key(name))
        .unwrap_or(false);
    if !exists {
        return Err(AppError::NotFound(format!(
            "MCP server '{name}' in {agent}"
        )));
    }
    match agent {
        "oh-my-pi" => {
            set_list_membership(
                root.as_object_mut().unwrap(),
                "disabledServers",
                name,
                !enabled,
            );
        }
        "qwen-code" => {
            let mcp = root
                .as_object_mut()
                .unwrap()
                .entry("mcp")
                .or_insert_with(|| json!({}));
            if !mcp.is_object() {
                return Err(AppError::BadRequest("existing mcp is not an object".into()));
            }
            set_list_membership(mcp.as_object_mut().unwrap(), "excluded", name, !enabled);
        }
        "agy" => {
            let entry = root
                .get_mut("mcpServers")
                .and_then(|v| v.as_object_mut())
                .and_then(|o| o.get_mut(name))
                .and_then(|v| v.as_object_mut())
                .ok_or_else(|| AppError::NotFound(format!("MCP server '{name}' in {agent}")))?;
            if enabled {
                entry.remove("disabled");
            } else {
                entry.insert("disabled".into(), json!(true));
            }
        }
        _ => unreachable!("agent validated by config_path_for"),
    }
    write_config(&path, &root, had_non_empty)?;
    Ok(group_at(home, agent))
}

fn delete_at(home: &Path, agent: &str, name: &str) -> AppResult<()> {
    let path = config_path_for(home, agent)?;
    let (mut root, had_non_empty) = load_root(&path)?;
    let removed = root
        .get_mut("mcpServers")
        .and_then(|v| v.as_object_mut())
        .map(|o| o.remove(name).is_some())
        .unwrap_or(false);
    if !removed {
        return Err(AppError::NotFound(format!(
            "MCP server '{name}' in {agent}"
        )));
    }
    // Clean up any disable-list membership so a re-add starts enabled.
    match agent {
        "oh-my-pi" => {
            set_list_membership(
                root.as_object_mut().unwrap(),
                "disabledServers",
                name,
                false,
            );
        }
        "qwen-code" => {
            if let Some(mcp) = root.get_mut("mcp").and_then(|v| v.as_object_mut()) {
                set_list_membership(mcp, "excluded", name, false);
            }
        }
        _ => {}
    }
    write_config(&path, &root, had_non_empty)?;
    Ok(())
}

// ---- Skills ----

pub const SKILL_SOURCES: [&str; 5] = ["oh-my-pi", "oh-my-pi-managed", "agy", "qwen-code", "shared"];

fn skill_roots(home: &Path) -> [(&'static str, PathBuf); 5] {
    [
        (SKILL_SOURCES[0], home.join(".omp/agent/skills")),
        (SKILL_SOURCES[1], home.join(".omp/agent/managed-skills")),
        (SKILL_SOURCES[2], home.join(".gemini/config/skills")),
        (SKILL_SOURCES[3], home.join(".qwen/skills")),
        (SKILL_SOURCES[4], home.join(".agents/skills")),
    ]
}

/// Extract `name:` / `description:` from a leading `---` frontmatter block.
fn parse_frontmatter(path: &Path) -> Option<(String, String)> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut lines = text.lines().peekable();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut name = String::new();
    let mut description = String::new();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed == "---" {
            break;
        }
        let (key, rest) = if let Some(rest) = trimmed.strip_prefix("name:") {
            ("name", rest.trim())
        } else if let Some(rest) = trimmed.strip_prefix("description:") {
            ("description", rest.trim())
        } else {
            continue;
        };
        let value = match rest {
            ">" | ">-" | ">+" => collect_block(&mut lines, true),
            "|" | "|-" | "|+" => collect_block(&mut lines, false),
            _ => rest.trim_matches(['"', '\'']).to_string(),
        };
        if key == "name" {
            name = value;
        } else {
            description = value;
        }
    }
    Some((name, description))
}

/// Collect indented continuation lines of a YAML block scalar until dedent or
/// the closing `---`. Folded (`>`) joins with spaces, literal (`|`) with newlines.
fn collect_block(lines: &mut std::iter::Peekable<std::str::Lines<'_>>, folded: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    while let Some(next) = lines.peek() {
        if next.trim() == "---" {
            break;
        }
        if next.trim().is_empty() {
            parts.push(String::new());
            lines.next();
            continue;
        }
        if !next.starts_with(' ') && !next.starts_with('\t') {
            break; // dedent: block ended
        }
        parts.push(next.trim().to_string());
        lines.next();
    }
    while parts.last().map(|s| s.is_empty()).unwrap_or(false) {
        parts.pop();
    }
    if folded {
        parts.join(" ")
    } else {
        parts.join("\n")
    }
}

fn list_skills_at(home: &Path) -> Vec<SkillEntry> {
    let mut out = Vec::new();
    for (source, root) in skill_roots(home) {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let skill_file = dir.join("SKILL.md");
            if !skill_file.is_file() {
                continue;
            }
            let dir_name = entry.file_name().to_string_lossy().to_string();
            let (fm_name, description) =
                parse_frontmatter(&skill_file).unwrap_or_else(|| (String::new(), String::new()));
            let name = if fm_name.is_empty() {
                dir_name.clone()
            } else {
                fm_name
            };
            out.push(SkillEntry {
                id: format!("{source}/{dir_name}"),
                source: source.into(),
                name,
                description,
                path: skill_file.display().to_string(),
            });
        }
    }
    out.sort_by(|a, b| a.source.cmp(&b.source).then_with(|| a.name.cmp(&b.name)));
    out
}

fn read_skill_content_at(home: &Path, path: &str) -> AppResult<String> {
    let canonical = std::fs::canonicalize(Path::new(path))
        .map_err(|_| AppError::Forbidden("skill path does not exist".into()))?;
    if canonical.file_name().and_then(|n| n.to_str()) != Some("SKILL.md") {
        return Err(AppError::Forbidden(
            "only SKILL.md files can be previewed".into(),
        ));
    }
    let allowed = skill_roots(home).iter().any(|(_, root)| {
        std::fs::canonicalize(root)
            .map(|cr| canonical.starts_with(cr))
            .unwrap_or(false)
    });
    if !allowed {
        return Err(AppError::Forbidden(
            "skill path is outside the allowed skill directories".into(),
        ));
    }
    std::fs::read_to_string(&canonical)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("read skill: {e}")))
}

// ---- Public API (uses the real home directory) ----

fn home() -> AppResult<PathBuf> {
    dirs::home_dir().ok_or_else(|| AppError::Internal(anyhow::anyhow!("no home directory")))
}

pub fn list_mcp_groups() -> AppResult<Vec<AgentMcpGroup>> {
    let home = home()?;
    Ok(MCP_AGENTS.iter().map(|a| group_at(&home, a)).collect())
}

pub fn upsert_mcp_server(agent: &str, req: &UpsertMcpServerReq) -> AppResult<AgentMcpGroup> {
    upsert_at(&home()?, agent, req)
}

pub fn toggle_mcp_server(agent: &str, name: &str, enabled: bool) -> AppResult<AgentMcpGroup> {
    toggle_at(&home()?, agent, name, enabled)
}

pub fn delete_mcp_server(agent: &str, name: &str) -> AppResult<()> {
    delete_at(&home()?, agent, name)
}

pub fn list_skills() -> AppResult<Vec<SkillEntry>> {
    Ok(list_skills_at(&home()?))
}

/// Skills whose id, name or description contains `query` (case-insensitive).
/// An empty query returns all skills.
pub fn find_skills(query: &str) -> AppResult<Vec<SkillEntry>> {
    let q = query.trim().to_ascii_lowercase();
    let all = list_skills()?;
    if q.is_empty() {
        return Ok(all);
    }
    Ok(all
        .into_iter()
        .filter(|s| {
            s.id.to_ascii_lowercase().contains(&q)
                || s.name.to_ascii_lowercase().contains(&q)
                || s.description.to_ascii_lowercase().contains(&q)
        })
        .collect())
}

pub fn read_skill_content(path: &str) -> AppResult<String> {
    read_skill_content_at(&home()?, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn stdio_req(name: &str, command: &str) -> UpsertMcpServerReq {
        UpsertMcpServerReq {
            name: name.into(),
            transport: "stdio".into(),
            command: Some(command.into()),
            args: Some(vec!["mcp-stdio".into()]),
            url: None,
            env: None,
        }
    }

    #[test]
    fn oh_my_pi_disabled_servers_semantics() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let path = home.join(".omp/agent/mcp.json");
        write(
            &path,
            r#"{"mcpServers":{"a":{"command":"x","args":[]},"b":{"command":"y","args":[]}},"disabledServers":["b"],"theme":"dark"}"#,
        );
        let groups = list_mcp_groups_at(home);
        let g = groups.iter().find(|g| g.agent == "oh-my-pi").unwrap();
        let a = g.servers.iter().find(|s| s.name == "a").unwrap();
        let b = g.servers.iter().find(|s| s.name == "b").unwrap();
        assert!(a.enabled);
        assert!(!b.enabled);

        // Enable b -> removed from disabledServers; other keys preserved.
        toggle_at(home, "oh-my-pi", "b", true).unwrap();
        let root = read_json(&path);
        assert_eq!(root["disabledServers"], json!([]));
        assert_eq!(root["theme"], "dark");
        assert!(root.pointer("/mcpServers/a").is_some());

        // Disable a -> added to disabledServers.
        toggle_at(home, "oh-my-pi", "a", false).unwrap();
        let root = read_json(&path);
        assert_eq!(root["disabledServers"], json!(["a"]));
    }

    fn list_mcp_groups_at(home: &Path) -> Vec<AgentMcpGroup> {
        MCP_AGENTS.iter().map(|a| group_at(home, a)).collect()
    }

    #[test]
    fn agy_disabled_flag_semantics() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let path = home.join(".gemini/config/mcp_config.json");
        write(
            &path,
            r#"{"mcpServers":{"a":{"command":"x","args":[],"disabled":true}}}"#,
        );
        let g = group_at(home, "agy");
        assert!(!g.servers[0].enabled);

        toggle_at(home, "agy", "a", true).unwrap();
        let root = read_json(&path);
        assert!(root.pointer("/mcpServers/a/disabled").is_none());
        assert!(group_at(home, "agy").servers[0].enabled);

        toggle_at(home, "agy", "a", false).unwrap();
        assert_eq!(read_json(&path)["mcpServers"]["a"]["disabled"], json!(true));
    }

    #[test]
    fn qwen_excluded_preserves_secrets_and_redacts_env() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let path = home.join(".qwen/settings.json");
        write(
            &path,
            r#"{
                "mcpServers":{"srv":{"command":"x","args":[],"env":{"API_KEY":"super-secret","OTHER":"v"}}},
                "mcp":{"excluded":["srv"]},
                "modelProviders":{"p":{"apiKey":"provider-secret"}},
                "env":{"TOP_LEVEL":"top-secret"},
                "ui":{"theme":"dark"}
            }"#,
        );
        let g = group_at(home, "qwen-code");
        let s = &g.servers[0];
        assert!(!s.enabled);
        // Only key names exposed, never values.
        assert_eq!(s.env_keys, vec!["API_KEY", "OTHER"]);
        let serialized = serde_json::to_string(&g).unwrap();
        assert!(!serialized.contains("super-secret"));
        assert!(!serialized.contains("provider-secret"));
        assert!(!serialized.contains("top-secret"));

        // Enable -> removed from mcp.excluded; unrelated keys untouched.
        toggle_at(home, "qwen-code", "srv", true).unwrap();
        let root = read_json(&path);
        assert_eq!(root["mcp"]["excluded"], json!([]));
        assert_eq!(root["modelProviders"]["p"]["apiKey"], "provider-secret");
        assert_eq!(root["env"]["TOP_LEVEL"], "top-secret");
        assert_eq!(root["ui"]["theme"], "dark");
        // Per-server env values preserved.
        assert_eq!(root["mcpServers"]["srv"]["env"]["API_KEY"], "super-secret");
    }

    #[test]
    fn upsert_preserves_env_and_unrelated_keys_and_backs_up() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let path = home.join(".omp/agent/mcp.json");
        write(
            &path,
            r#"{"mcpServers":{"srv":{"command":"old","args":["--old"],"env":{"SECRET":"keep-me"}}},"otherTop":123}"#,
        );
        // Edit command/args without supplying env -> existing env preserved.
        let req = UpsertMcpServerReq {
            name: "srv".into(),
            transport: "stdio".into(),
            command: Some("new".into()),
            args: Some(vec!["--new".into()]),
            url: None,
            env: None,
        };
        upsert_at(home, "oh-my-pi", &req).unwrap();
        let root = read_json(&path);
        assert_eq!(root["mcpServers"]["srv"]["command"], "new");
        assert_eq!(root["mcpServers"]["srv"]["args"], json!(["--new"]));
        assert_eq!(root["mcpServers"]["srv"]["env"]["SECRET"], "keep-me");
        assert_eq!(root["otherTop"], 123);
        // Backup created for the non-empty file.
        let backups: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".bak."))
            .collect();
        assert_eq!(backups.len(), 1);

        // Supplying env merges over existing (does not drop SECRET).
        let mut env = HashMap::new();
        env.insert("NEW_KEY".to_string(), "new-val".to_string());
        let req = UpsertMcpServerReq {
            name: "srv".into(),
            transport: "stdio".into(),
            command: Some("new".into()),
            args: Some(vec![]),
            url: None,
            env: Some(env),
        };
        upsert_at(home, "oh-my-pi", &req).unwrap();
        let root = read_json(&path);
        assert_eq!(root["mcpServers"]["srv"]["env"]["SECRET"], "keep-me");
        assert_eq!(root["mcpServers"]["srv"]["env"]["NEW_KEY"], "new-val");
    }

    #[test]
    fn upsert_http_and_validation() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        // http for oh-my-pi sets type:http.
        let req = UpsertMcpServerReq {
            name: "web".into(),
            transport: "http".into(),
            command: None,
            args: None,
            url: Some("https://example.com/mcp".into()),
            env: None,
        };
        let g = upsert_at(home, "oh-my-pi", &req).unwrap();
        let s = g.servers.iter().find(|s| s.name == "web").unwrap();
        assert_eq!(s.transport, "http");
        assert_eq!(s.url.as_deref(), Some("https://example.com/mcp"));
        let root = read_json(&home.join(".omp/agent/mcp.json"));
        assert_eq!(root["mcpServers"]["web"]["type"], "http");

        // Validation failures.
        let bad_name = UpsertMcpServerReq {
            name: "bad/name".into(),
            transport: "stdio".into(),
            command: Some("x".into()),
            args: None,
            url: None,
            env: None,
        };
        assert!(upsert_at(home, "oh-my-pi", &bad_name).is_err());
        let no_cmd = UpsertMcpServerReq {
            name: "ok".into(),
            transport: "stdio".into(),
            command: Some("  ".into()),
            args: None,
            url: None,
            env: None,
        };
        assert!(upsert_at(home, "oh-my-pi", &no_cmd).is_err());
        let bad_url = UpsertMcpServerReq {
            name: "ok".into(),
            transport: "http".into(),
            command: None,
            args: None,
            url: Some("ftp://example.com".into()),
            env: None,
        };
        assert!(upsert_at(home, "oh-my-pi", &bad_url).is_err());
    }

    #[test]
    fn empty_missing_and_corrupt_configs() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        // Missing config -> empty group, exists=false, no error.
        let g = group_at(home, "oh-my-pi");
        assert!(!g.exists);
        assert!(g.parse_error.is_none());
        assert!(g.servers.is_empty());

        // Whitespace-only file treated as {} (no backup on first write).
        let path = home.join(".gemini/config/mcp_config.json");
        write(&path, "   \n");
        let g = group_at(home, "agy");
        assert!(g.exists);
        assert!(g.servers.is_empty());
        upsert_at(home, "agy", &stdio_req("qoo", "/usr/bin/qoo")).unwrap();
        let backups: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".bak."))
            .collect();
        assert!(
            backups.is_empty(),
            "whitespace-only file must not be backed up"
        );

        // Corrupt non-empty JSON -> parse_error in GET, BadRequest on mutation.
        let bad = home.join(".qwen/settings.json");
        write(&bad, "{not json");
        let g = group_at(home, "qwen-code");
        assert!(g.parse_error.is_some());
        assert!(upsert_at(home, "qwen-code", &stdio_req("x", "y")).is_err());
    }

    #[test]
    fn delete_removes_server_and_disable_membership() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let path = home.join(".omp/agent/mcp.json");
        write(
            &path,
            r#"{"mcpServers":{"a":{"command":"x"},"b":{"command":"y"}},"disabledServers":["a"]}"#,
        );
        delete_at(home, "oh-my-pi", "a").unwrap();
        let root = read_json(&path);
        assert!(root.pointer("/mcpServers/a").is_none());
        assert!(root.pointer("/mcpServers/b").is_some());
        assert_eq!(root["disabledServers"], json!([]));
        // Deleting a missing server -> NotFound.
        assert!(matches!(
            delete_at(home, "oh-my-pi", "a"),
            Err(AppError::NotFound(_))
        ));
    }

    #[test]
    fn skills_discovery_frontmatter_and_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let omp = home.join(".omp/agent/skills");
        write(
            &omp.join("alpha/SKILL.md"),
            "---\nname: Alpha Skill\ndescription: Does alpha things.\n---\n\n# Body\n",
        );
        // No frontmatter -> name falls back to directory basename.
        write(&omp.join("beta/SKILL.md"), "# Beta\nNo frontmatter here.\n");
        // A directory without SKILL.md is ignored.
        write(&omp.join("gamma/README.md"), "not a skill");
        // Shared root skill.
        write(
            &home.join(".agents/skills/shared-one/SKILL.md"),
            "---\nname: Shared\ndescription: Shared skill.\n---\n",
        );

        let skills = list_skills_at(home);
        let alpha = skills.iter().find(|s| s.id == "oh-my-pi/alpha").unwrap();
        assert_eq!(alpha.name, "Alpha Skill");
        assert_eq!(alpha.description, "Does alpha things.");
        let beta = skills.iter().find(|s| s.id == "oh-my-pi/beta").unwrap();
        assert_eq!(beta.name, "beta");
        assert!(beta.description.is_empty());
        assert!(skills.iter().any(|s| s.id == "shared/shared-one"));
        assert!(!skills.iter().any(|s| s.id == "oh-my-pi/gamma"));
    }

    #[test]
    fn skill_content_traversal_guard() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let skill = home.join(".omp/agent/skills/alpha/SKILL.md");
        write(&skill, "---\nname: Alpha\n---\nbody\n");

        // Allowed: canonical path inside a skill root, filename SKILL.md.
        let content = read_skill_content_at(home, skill.to_str().unwrap()).unwrap();
        assert!(content.contains("body"));

        // A SKILL.md outside the allowed roots -> 403.
        let outside = home.join("elsewhere/SKILL.md");
        write(&outside, "secret");
        assert!(matches!(
            read_skill_content_at(home, outside.to_str().unwrap()),
            Err(AppError::Forbidden(_))
        ));

        // Non-SKILL.md filename inside a root -> 403.
        let other = home.join(".omp/agent/skills/alpha/SECRET.md");
        write(&other, "secret");
        assert!(matches!(
            read_skill_content_at(home, other.to_str().unwrap()),
            Err(AppError::Forbidden(_))
        ));

        // Traversal via .. that escapes the root -> 403.
        let traversal = home.join(".omp/agent/skills/alpha/../../../elsewhere/SKILL.md");
        assert!(matches!(
            read_skill_content_at(home, traversal.to_str().unwrap()),
            Err(AppError::Forbidden(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn write_config_sets_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        upsert_at(home, "oh-my-pi", &stdio_req("qoo", "/usr/bin/qoo")).unwrap();
        let path = home.join(".omp/agent/mcp.json");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn agy_legacy_server_url_is_http_and_normalized() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let path = home.join(".gemini/config/mcp_config.json");
        write(
            &path,
            r#"{"mcpServers":{"web":{"serverUrl":"https://example.com/mcp"}}}"#,
        );
        let g = group_at(home, "agy");
        let s = &g.servers[0];
        assert_eq!(s.transport, "http");
        assert_eq!(s.url.as_deref(), Some("https://example.com/mcp"));

        // Editing normalizes to `url` and drops the stale `serverUrl`.
        let req = UpsertMcpServerReq {
            name: "web".into(),
            transport: "http".into(),
            command: None,
            args: None,
            url: Some("https://example.com/mcp".into()),
            env: None,
        };
        upsert_at(home, "agy", &req).unwrap();
        let root = read_json(&path);
        assert!(root["mcpServers"]["web"].get("serverUrl").is_none());
        assert_eq!(root["mcpServers"]["web"]["url"], "https://example.com/mcp");
    }

    #[test]
    fn frontmatter_block_scalars() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("SKILL.md");
        write(
            &p,
            "---\nname: Folded\ndescription: >-\n  line one\n  line two\n---\nbody\n",
        );
        let (name, desc) = parse_frontmatter(&p).unwrap();
        assert_eq!(name, "Folded");
        assert_eq!(desc, "line one line two");

        write(
            &p,
            "---\nname: Literal\ndescription: |\n  line one\n  line two\n---\nbody\n",
        );
        let (_, desc) = parse_frontmatter(&p).unwrap();
        assert_eq!(desc, "line one\nline two");
    }
}

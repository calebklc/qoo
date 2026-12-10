//! Per-adapter model discovery: `omp models --json`, `agy models`, and
//! `~/.qwen/settings.json`. Parsers are pure so unit tests run offline.
//! Discovery never fails hard: a missing/broken CLI yields an empty catalog
//! with a descriptive `error` (HTTP 200), and such responses are not cached.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::which_in;
use crate::config::AppConfig;
use crate::error::{AppError, AppResult};

pub const VALID_EFFORTS: [&str; 9] = [
    "off", "none", "minimal", "low", "medium", "high", "xhigh", "max", "auto",
];

pub fn validate_effort(effort: &str) -> AppResult<()> {
    if VALID_EFFORTS.contains(&effort) {
        Ok(())
    } else {
        Err(AppError::BadRequest(format!(
            "unknown effort '{effort}' (expected one of: {})",
            VALID_EFFORTS.join(", ")
        )))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelInfo {
    pub id: String,
    pub label: String,
    pub provider: Option<String>,
    pub efforts: Vec<String>,
    pub default_effort: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AdapterModelCatalog {
    pub adapter: String,
    pub supports_model: bool,
    pub supports_effort: bool,
    pub default_efforts: Vec<String>,
    pub models: Vec<ModelInfo>,
    /// "cli" | "config" | "none"
    pub source: String,
    pub error: Option<String>,
    pub fetched_at: String,
}

/// Canonical ordering across adapters: off < none < minimal < low < … < max < auto.
pub fn effort_rank(e: &str) -> usize {
    match e {
        "off" => 0,
        "none" => 1,
        "minimal" => 2,
        "low" => 3,
        "medium" => 4,
        "high" => 5,
        "xhigh" => 6,
        "max" => 7,
        "auto" => 8,
        _ => 99,
    }
}

pub fn sort_and_dedup_efforts(list: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out: Vec<String> = list
        .into_iter()
        .filter(|e| VALID_EFFORTS.contains(&e.as_str()) && seen.insert(e.clone()))
        .collect();
    out.sort_by_key(|e| effort_rank(e));
    out
}

/// Strip a trailing agy effort suffix. `-xhigh` must be checked before `-high`.
pub fn strip_agy_effort_suffix(model: &str) -> &str {
    for suffix in ["-xhigh", "-medium", "-high", "-low", "-max"] {
        if let Some(prefix) = model.strip_suffix(suffix) {
            if !prefix.is_empty() {
                return prefix;
            }
        }
    }
    model
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Parse `omp models --json`: chat models only, thinking tiers normalized to
/// `off, minimal…max, auto`.
pub fn parse_omp_models_json(stdout: &str) -> Result<Vec<ModelInfo>, String> {
    let root: Value = serde_json::from_str(stdout).map_err(|e| format!("invalid JSON: {e}"))?;
    let arr = root
        .get("models")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing 'models' array".to_string())?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in arr {
        if let Some(kind) = item.get("kind").and_then(Value::as_str) {
            if kind != "chat" {
                continue;
            }
        }
        let raw_id = str_field(item, "id").unwrap_or("");
        let provider = str_field(item, "provider");
        let id = str_field(item, "selector")
            .map(str::to_string)
            .unwrap_or_else(|| match provider {
                Some(p) if !raw_id.is_empty() => format!("{p}/{raw_id}"),
                _ => raw_id.to_string(),
            });
        if id.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        let label = str_field(item, "name").unwrap_or(raw_id).to_string();
        let mut efforts = Vec::new();
        if item.get("reasoning").and_then(Value::as_bool) == Some(true) {
            if let Some(thinking) = item.get("thinking").and_then(Value::as_array) {
                let tiers: Vec<String> = thinking
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                let sorted = sort_and_dedup_efforts(tiers);
                if !sorted.is_empty() {
                    efforts.push("off".to_string());
                    efforts.extend(sorted);
                    efforts.push("auto".to_string());
                    let mut dedup = HashSet::new();
                    efforts.retain(|e| dedup.insert(e.clone()));
                }
            }
        }
        out.push(ModelInfo {
            id,
            label,
            provider: provider.map(str::to_string),
            efforts,
            default_effort: None,
        });
    }
    Ok(out)
}

/// Parse `agy models` plain-text lines, merging `-low/-medium/-high/-xhigh/-max`
/// variants into one entry per base model. Models without a known suffix stay
/// standalone with no adjustable efforts.
pub fn parse_agy_models_output(stdout: &str) -> Vec<ModelInfo> {
    const SUFFIXES: [(&str, &str, &str); 5] = [
        ("-xhigh", "(xhigh)", "xhigh"),
        ("-medium", "(medium)", "medium"),
        ("-high", "(high)", "high"),
        ("-low", "(low)", "low"),
        ("-max", "(max)", "max"),
    ];
    let mut entries: Vec<(String, String, Vec<String>)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (raw_id, raw_label) = match line.find(char::is_whitespace) {
            Some(i) => (&line[..i], line[i..].trim()),
            None => (line, ""),
        };
        let mut matched: Option<(String, String, &str)> = None;
        for (id_suffix, label_suffix, tier) in SUFFIXES {
            if raw_id.len() > id_suffix.len()
                && raw_id.ends_with(id_suffix)
                && (raw_label.is_empty() || raw_label.to_ascii_lowercase().ends_with(label_suffix))
            {
                let base_id = &raw_id[..raw_id.len() - id_suffix.len()];
                let base_label = if raw_label.is_empty() {
                    base_id.to_string()
                } else {
                    let stripped = raw_label[..raw_label.len() - label_suffix.len()].trim();
                    if stripped.is_empty() {
                        base_id.to_string()
                    } else {
                        stripped.to_string()
                    }
                };
                matched = Some((base_id.to_string(), base_label, tier));
                break;
            }
        }
        let (base_id, base_label, effort) = match matched {
            Some((id, label, tier)) => (id, label, Some(tier.to_string())),
            None => (
                raw_id.to_string(),
                if raw_label.is_empty() {
                    raw_id.to_string()
                } else {
                    raw_label.to_string()
                },
                None,
            ),
        };
        let idx = match index.get(&base_id) {
            Some(&i) => i,
            None => {
                entries.push((base_id.clone(), base_label, Vec::new()));
                let i = entries.len() - 1;
                index.insert(base_id, i);
                i
            }
        };
        if let Some(e) = effort {
            entries[idx].2.push(e);
        }
    }
    entries
        .into_iter()
        .map(|(id, label, efforts)| ModelInfo {
            id,
            label,
            provider: None,
            efforts: sort_and_dedup_efforts(efforts),
            default_effort: None,
        })
        .collect()
}

pub fn qwen_settings_path() -> Option<PathBuf> {
    if let Ok(home) = std::env::var("QWEN_HOME") {
        if !home.trim().is_empty() {
            return Some(PathBuf::from(home).join("settings.json"));
        }
    }
    dirs::home_dir().map(|h| h.join(".qwen/settings.json"))
}

/// Parse `~/.qwen/settings.json` `modelProviders`. Only id/label/provider/
/// effort metadata is emitted — never `env`, `envKey`, `apiKey`, or `baseUrl`.
pub fn parse_qwen_settings_json(text: &str) -> Result<Vec<ModelInfo>, String> {
    let root: Value = serde_json::from_str(text).map_err(|e| format!("invalid JSON: {e}"))?;
    let selected_type = root
        .pointer("/security/auth/selectedType")
        .and_then(Value::as_str);
    let providers = root.get("modelProviders").and_then(Value::as_object);

    // selectedType first, then remaining auth types alphabetically.
    let mut keys: Vec<&str> = Vec::new();
    if let Some(map) = providers {
        if let Some(st) = selected_type {
            if map.contains_key(st) {
                keys.push(st);
            }
        }
        let mut rest: Vec<&str> = map
            .keys()
            .map(String::as_str)
            .filter(|k| Some(*k) != selected_type)
            .collect();
        rest.sort_unstable();
        keys.extend(rest);
    }

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for auth_type in keys {
        let Some(arr) = providers
            .and_then(|m| m.get(auth_type))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for entry in arr {
            let Some(id) = str_field(entry, "id") else {
                continue;
            };
            if !seen.insert(id.to_string()) {
                continue;
            }
            let label = str_field(entry, "name").unwrap_or(id).to_string();
            let reasoning = entry.pointer("/capabilities/reasoning");
            let bool_field = |key: &str, default: bool| {
                reasoning
                    .and_then(|r| r.get(key))
                    .and_then(Value::as_bool)
                    .unwrap_or(default)
            };
            let toggle_only = bool_field("toggleOnly", false);
            let thinking = bool_field("thinking", false);
            let can_disable = bool_field("canDisable", true);
            let mandatory = bool_field("thinkingMandatory", false);
            let efforts_arr = reasoning
                .and_then(|r| r.get("efforts"))
                .and_then(Value::as_array)
                .filter(|a| !a.is_empty());
            let efforts = if let Some(arr) = efforts_arr {
                let tiers: Vec<String> = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                let mut sorted = sort_and_dedup_efforts(tiers);
                if can_disable && !mandatory && !sorted.iter().any(|e| e == "none") {
                    sorted.insert(0, "none".to_string());
                }
                sorted
            } else if thinking && toggle_only {
                vec!["none".to_string()]
            } else {
                Vec::new()
            };
            let default_effort = reasoning
                .and_then(|r| r.get("defaultEffort"))
                .and_then(Value::as_str)
                .filter(|s| VALID_EFFORTS.contains(s))
                .map(str::to_string);
            out.push(ModelInfo {
                id: id.to_string(),
                label,
                provider: Some(auth_type.to_string()),
                efforts,
                default_effort,
            });
        }
    }

    // The active top-level model, when not already listed by a provider.
    if let Some(name) = root
        .pointer("/model/name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if seen.insert(name.to_string()) {
            out.push(ModelInfo {
                id: name.to_string(),
                label: name.to_string(),
                provider: selected_type.map(str::to_string),
                efforts: Vec::new(),
                default_effort: None,
            });
        }
    }
    Ok(out)
}

/// JS `encodeURIComponent`: unreserved ASCII stays, every other UTF-8 byte
/// becomes `%XX` (uppercase hex).
pub fn encode_uri_component(input: &str) -> String {
    let mut out = String::new();
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// qwen-code's `model.preferences` key: `<authType>/<encodeURIComponent(id)>`
/// plus `#<sha256(baseUrl)>` when a baseUrl is configured.
pub fn qwen_model_preference_key(
    auth_type: &str,
    model_id: &str,
    base_url: Option<&str>,
) -> String {
    let mut key = format!("{auth_type}/{}", encode_uri_component(model_id));
    if let Some(url) = base_url.filter(|u| !u.is_empty()) {
        key.push('#');
        key.push_str(&hex::encode(Sha256::digest(url.as_bytes())));
    }
    key
}

/// Resolve the preference key for the effective model from the user's qwen
/// settings (falling back to `model.name` when no model is requested).
pub fn resolve_qwen_model_pref_key(requested_model: Option<&str>) -> Option<String> {
    resolve_qwen_model_pref_key_from(&qwen_settings_path()?, requested_model)
}

/// Path-injectable variant so tests never mutate process-global env vars.
pub fn resolve_qwen_model_pref_key_from(
    settings_path: &Path,
    requested_model: Option<&str>,
) -> Option<String> {
    let text = std::fs::read_to_string(settings_path).ok()?;
    let root: Value = serde_json::from_str(&text).ok()?;
    let target = requested_model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            root.pointer("/model/name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })?;
    let selected_type = root
        .pointer("/security/auth/selectedType")
        .and_then(Value::as_str)
        .unwrap_or("openai");
    let providers = root.get("modelProviders").and_then(Value::as_object);
    let mut keys: Vec<&str> = vec![selected_type];
    if let Some(map) = providers {
        let mut rest: Vec<&str> = map
            .keys()
            .map(String::as_str)
            .filter(|k| *k != selected_type)
            .collect();
        rest.sort_unstable();
        keys.extend(rest);
    }
    for auth_type in keys {
        if let Some(arr) = providers
            .and_then(|m| m.get(auth_type))
            .and_then(Value::as_array)
        {
            for entry in arr {
                if str_field(entry, "id") == Some(target.as_str()) {
                    let base_url = entry.get("baseUrl").and_then(Value::as_str);
                    return Some(qwen_model_preference_key(auth_type, &target, base_url));
                }
            }
        }
    }
    let base_url = root.pointer("/model/baseUrl").and_then(Value::as_str);
    Some(qwen_model_preference_key(selected_type, &target, base_url))
}

fn efforts_list(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// Discover the model catalog for one adapter. Never returns an error: CLI
/// failures surface as `catalog.error` with an empty model list.
pub async fn discover_models(
    config: &AppConfig,
    adapter: &str,
    binary_override: Option<&str>,
) -> AdapterModelCatalog {
    let mut catalog = AdapterModelCatalog {
        adapter: adapter.to_string(),
        supports_model: true,
        supports_effort: true,
        default_efforts: Vec::new(),
        models: Vec::new(),
        source: "none".into(),
        error: None,
        fetched_at: crate::db::models::now(),
    };
    match adapter {
        "shell" | "custom" => {
            catalog.supports_model = false;
            catalog.supports_effort = false;
            return catalog;
        }
        "qwen-code" => {
            catalog.source = "config".into();
            catalog.default_efforts =
                efforts_list(&["none", "low", "medium", "high", "xhigh", "max"]);
            let Some(path) = qwen_settings_path() else {
                catalog.error = Some("no home directory for ~/.qwen/settings.json".into());
                return catalog;
            };
            match std::fs::read_to_string(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    catalog.error = Some(format!("{} not found", path.display()));
                }
                Err(e) => {
                    catalog.error = Some(format!("read {}: {e}", path.display()));
                }
                Ok(text) => match parse_qwen_settings_json(&text) {
                    Ok(models) => catalog.models = models,
                    Err(e) => catalog.error = Some(format!("{}: {e}", path.display())),
                },
            }
            return catalog;
        }
        _ => {}
    }

    // CLI-backed adapters: oh-my-pi and agy.
    let default_bin = if adapter == "oh-my-pi" { "omp" } else { "agy" };
    let binary = binary_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_bin);
    let exe = if binary.contains('/') {
        let p = Path::new(binary);
        p.is_file().then(|| p.to_path_buf())
    } else {
        which_in(binary, &config.effective_path())
    };
    let Some(exe) = exe else {
        catalog.error = Some(format!("binary '{binary}' not found in PATH"));
        return catalog;
    };
    catalog.source = "cli".into();
    catalog.default_efforts = if adapter == "oh-my-pi" {
        efforts_list(&[
            "off", "minimal", "low", "medium", "high", "xhigh", "max", "auto",
        ])
    } else {
        efforts_list(&["low", "medium", "high", "xhigh", "max"])
    };
    let args: &[&str] = if adapter == "oh-my-pi" {
        &["models", "--json"]
    } else {
        &["models"]
    };
    let result = tokio::time::timeout(
        Duration::from_secs(15),
        tokio::process::Command::new(&exe)
            .args(args)
            .env("PATH", config.effective_path())
            .kill_on_drop(true)
            .output(),
    )
    .await;
    match result {
        Err(_) => {
            catalog.error = Some(format!("'{binary} models' timed out after 15s"));
        }
        Ok(Err(e)) => {
            catalog.error = Some(format!("failed to run '{binary}': {e}"));
        }
        Ok(Ok(out)) => {
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let msg = stderr.lines().next().unwrap_or("").trim();
                catalog.error = Some(format!(
                    "'{binary} models' exited with {}: {}",
                    out.status,
                    if msg.is_empty() {
                        "no error output"
                    } else {
                        msg
                    }
                ));
            } else {
                let stdout = String::from_utf8_lossy(&out.stdout);
                if adapter == "oh-my-pi" {
                    match parse_omp_models_json(&stdout) {
                        Ok(models) => catalog.models = models,
                        Err(e) => catalog.error = Some(format!("omp models --json: {e}")),
                    }
                } else {
                    catalog.models = parse_agy_models_output(&stdout);
                }
            }
        }
    }
    catalog
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn omp_json_parses_chat_models_and_thinking_efforts() {
        let stdout = json!({
            "models": [
                {
                    "provider": "alibaba-token-plan",
                    "kind": "chat",
                    "id": "auto",
                    "selector": "alibaba-token-plan/auto",
                    "name": "auto",
                    "reasoning": true,
                    "thinking": ["max", "low", "medium", "high", "minimal", "xhigh"]
                },
                {
                    "provider": "openai",
                    "id": "gpt-oss-120b-medium",
                    "name": "GPT OSS 120B",
                    "reasoning": false,
                    "thinking": ["low", "high"]
                },
                {
                    "provider": "openai",
                    "kind": "embedding",
                    "id": "embed-1",
                    "name": "Embedding"
                },
                {
                    "provider": "anthropic",
                    "id": "claude",
                    "reasoning": true,
                    "thinking": []
                }
            ]
        })
        .to_string();
        let models = parse_omp_models_json(&stdout).unwrap();
        assert_eq!(models.len(), 3);
        assert_eq!(models[0].id, "alibaba-token-plan/auto");
        assert_eq!(models[0].label, "auto");
        assert_eq!(models[0].provider.as_deref(), Some("alibaba-token-plan"));
        assert_eq!(
            models[0].efforts,
            vec!["off", "minimal", "low", "medium", "high", "xhigh", "max", "auto"]
        );
        // reasoning: false -> no efforts even with thinking tiers present.
        assert_eq!(models[1].id, "openai/gpt-oss-120b-medium");
        assert!(models[1].efforts.is_empty());
        // kind != chat skipped; empty thinking -> no efforts.
        assert_eq!(models[2].id, "anthropic/claude");
        assert!(models[2].efforts.is_empty());
        assert!(parse_omp_models_json("{bad").is_err());
        assert!(parse_omp_models_json("{}").is_err());
    }

    #[test]
    fn agy_models_groups_variants_and_keeps_fixed_models() {
        let stdout = "\
gemini-4-neon-low  Gemini 4 Neon (Low)
gemini-4-neon-medium  Gemini 4 Neon (Medium)
gemini-4-neon-high  Gemini 4 Neon (High)
gemini-4-neon-xhigh  Gemini 4 Neon (XHigh)
gemini-pro-orchestrator-neon  Orchestrator (Neon)
gpt-oss-120b-medium  GPT OSS 120B
";
        let models = parse_agy_models_output(stdout);
        assert_eq!(models.len(), 3);
        assert_eq!(models[0].id, "gemini-4-neon");
        assert_eq!(models[0].label, "Gemini 4 Neon");
        assert_eq!(models[0].efforts, vec!["low", "medium", "high", "xhigh"]);
        assert_eq!(models[1].id, "gemini-pro-orchestrator-neon");
        assert_eq!(models[1].label, "Orchestrator (Neon)");
        assert!(models[1].efforts.is_empty());
        // No matching "(Medium)" label -> standalone, not merged.
        assert_eq!(models[2].id, "gpt-oss-120b-medium");
        assert!(models[2].efforts.is_empty());

        // Label-less lines still merge by id suffix; first-seen order kept.
        let models = parse_agy_models_output("m-max\nm-low\nplain-model  Plain\n");
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "m");
        assert_eq!(models[0].efforts, vec!["low", "max"]);
        assert_eq!(models[1].id, "plain-model");
    }

    #[test]
    fn agy_suffix_stripping_handles_xhigh_before_high() {
        assert_eq!(
            strip_agy_effort_suffix("gemini-4-neon-xhigh"),
            "gemini-4-neon"
        );
        assert_eq!(
            strip_agy_effort_suffix("gemini-4-neon-high"),
            "gemini-4-neon"
        );
        assert_eq!(strip_agy_effort_suffix("gemini-4-neon"), "gemini-4-neon");
        assert_eq!(
            strip_agy_effort_suffix("gemini-pro-orchestrator-neon"),
            "gemini-pro-orchestrator-neon"
        );
        assert_eq!(strip_agy_effort_suffix("-high"), "-high");
    }

    #[test]
    fn qwen_settings_parses_efforts_toggle_and_active_model() {
        let text = json!({
            "security": { "auth": { "selectedType": "openai" } },
            "model": { "name": "active-model" },
            "modelProviders": {
                "anthropic": [
                    { "id": "claude-x", "name": "Claude X", "capabilities": { "reasoning": {
                        "thinking": true, "toggleOnly": true
                    } } }
                ],
                "openai": [
                    { "id": "qwen3.8-flash", "name": "Qwen3.8 Flash", "baseUrl": "https://secret.example/v1",
                      "envKey": "SECRET", "capabilities": { "reasoning": {
                        "efforts": ["high", "low", "medium", "xhigh", "max"],
                        "canDisable": true, "defaultEffort": "medium"
                      } } },
                    { "id": "mandatory-model", "capabilities": { "reasoning": {
                        "efforts": ["low", "high"], "thinkingMandatory": true
                      } } },
                    { "id": "none-listed", "capabilities": { "reasoning": { "efforts": ["none", "low", "high"] } } },
                    { "id": "plain-model", "name": "Plain" },
                    { "id": "qwen3.8-flash", "name": "Duplicate" }
                ]
            }
        })
        .to_string();
        let models = parse_qwen_settings_json(&text).unwrap();
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        // selectedType (openai) first, then anthropic, then model.name fallback.
        assert_eq!(
            ids,
            vec![
                "qwen3.8-flash",
                "mandatory-model",
                "none-listed",
                "plain-model",
                "claude-x",
                "active-model"
            ]
        );
        assert_eq!(
            models[0].efforts,
            vec!["none", "low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(models[0].default_effort.as_deref(), Some("medium"));
        assert_eq!(models[0].provider.as_deref(), Some("openai"));
        // Mandatory thinking -> no "none".
        assert_eq!(models[1].efforts, vec!["low", "high"]);
        // "none" already listed in efforts -> not duplicated.
        assert_eq!(models[2].efforts, vec!["none", "low", "high"]);
        // Non-reasoning model -> no efforts.
        assert!(models[3].efforts.is_empty());
        // toggleOnly -> just "none".
        assert_eq!(models[4].efforts, vec!["none"]);
        assert_eq!(models[4].provider.as_deref(), Some("anthropic"));
        // Active model fallback carries selectedType.
        assert_eq!(models[5].provider.as_deref(), Some("openai"));
        // No secrets in the serialized output.
        let serialized = serde_json::to_string(&models).unwrap();
        assert!(!serialized.contains("secret.example"));
        assert!(!serialized.contains("SECRET"));
        assert!(!serialized.contains("envKey"));
        assert!(!serialized.contains("baseUrl"));
    }

    #[test]
    fn qwen_pref_key_matches_cli_sha256_format() {
        assert_eq!(encode_uri_component("qwen3.8-flash"), "qwen3.8-flash");
        assert_eq!(encode_uri_component("a b/c"), "a%20b%2Fc");
        assert_eq!(encode_uri_component("ü"), "%C3%BC");
        assert_eq!(
            qwen_model_preference_key(
                "openai",
                "qwen3.8-flash",
                Some("https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1")
            ),
            "openai/qwen3.8-flash#989d350344b33e3a7c818093f34c3e6643ba6d99b84b0fbe7d266515f04ce810"
        );
        assert_eq!(qwen_model_preference_key("openai", "m", None), "openai/m");
        assert_eq!(
            qwen_model_preference_key("openai", "m", Some("")),
            "openai/m"
        );
    }

    #[test]
    fn validate_effort_accepts_valid_and_rejects_invalid() {
        for e in VALID_EFFORTS {
            assert!(validate_effort(e).is_ok(), "effort {e} rejected");
        }
        for e in ["", "HIGH", "turbo", "none ", "off "] {
            assert!(matches!(validate_effort(e), Err(AppError::BadRequest(_))));
        }
    }
}

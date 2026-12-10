//! User configuration (`~/.config/qoo/config.toml`). Missing file ⇒ defaults;
//! unknown keys ⇒ warning, never an error. Every field carries a serde default
//! so partial files deserialize cleanly.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::adapters::{self, ADAPTER_IDS};
use crate::error::{AppError, AppResult};

pub const VALID_LANGUAGES: [&str; 4] = ["auto", "en", "zh-CN", "zh-TW"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct QooConfig {
    /// auto | en | zh-CN | zh-TW. `auto` follows LANG / LC_ALL.
    pub language: String,
    /// Editor command (e.g. `nano`, `nvim`, `code --wait`). Empty falls back
    /// to `$EDITOR`, `$VISUAL`, then `vi`.
    pub editor: String,
    /// Per-adapter overrides keyed by adapter id (oh-my-pi, agy, qwen-code,
    /// shell, custom).
    pub agents: HashMap<String, AgentConfig>,
    pub runtime: RuntimeConfig,
    pub layout: LayoutConfig,
    pub restore: RestoreConfig,
    pub notifications: NotificationConfig,
}

impl Default for QooConfig {
    fn default() -> Self {
        Self {
            language: "auto".into(),
            editor: String::new(),
            agents: HashMap::new(),
            runtime: RuntimeConfig::default(),
            layout: LayoutConfig::default(),
            restore: RestoreConfig::default(),
            notifications: NotificationConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AgentConfig {
    /// Non-empty ⇒ launch via `pane run` instead of `herdr agent start`.
    pub binary: String,
    pub default_model: String,
    pub default_effort: String,
    pub default_extra_args: Vec<String>,
    /// Only meaningful for the `shell` adapter: login shell program override.
    pub shell: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RuntimeConfig {
    pub default_auto_nudge: bool,
    pub default_auto_start: bool,
    /// Queued nudges are dropped after this many failed delivery attempts.
    pub nudge_max_attempts: u32,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            default_auto_nudge: true,
            default_auto_start: true,
            nudge_max_attempts: 5,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LayoutConfig {
    /// Mission tab 1 hosts the feed + up to max-1 slot panes; overflow tabs
    /// host up to max slot panes each.
    pub max_panes_per_tab: u32,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            max_panes_per_tab: 4,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RestoreConfig {
    /// Re-launch slot agents found without a live agent after a herdr restart.
    pub auto_restart_slots: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct NotificationConfig {
    pub enabled: bool,
    pub on_ask_human: bool,
    pub on_handoff: bool,
    pub on_error: bool,
    pub on_idle: bool,
}

impl Default for NotificationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            on_ask_human: true,
            on_handoff: false,
            on_error: true,
            on_idle: false,
        }
    }
}

impl QooConfig {
    /// Load `config.toml`; a missing file yields defaults. Unknown keys are
    /// reported as warnings on stderr and otherwise ignored.
    pub fn load(path: &Path) -> AppResult<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => {
                return Err(AppError::Internal(anyhow::anyhow!(
                    "read {}: {e}",
                    path.display()
                )))
            }
        };
        let mut cfg: Self = toml::from_str(&text)
            .map_err(|e| AppError::BadRequest(format!("{}: {e}", path.display())))?;
        for key in unknown_keys(&text) {
            eprintln!(
                "qoo: warning: unknown config key '{key}' in {}",
                path.display()
            );
        }
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&mut self) -> AppResult<()> {
        if !VALID_LANGUAGES.contains(&self.language.as_str()) {
            return Err(AppError::BadRequest(format!(
                "unknown language '{}' (expected one of: {})",
                self.language,
                VALID_LANGUAGES.join(", ")
            )));
        }
        self.editor = self.editor.trim().to_string();
        if !self.editor.is_empty() {
            let parts = shell_words::split(&self.editor).map_err(|e| {
                AppError::BadRequest(format!("invalid editor '{}': {e}", self.editor))
            })?;
            if parts.is_empty() {
                self.editor.clear();
            }
        }
        for (key, ov) in &mut self.agents {
            adapters::validate_adapter(key)?;
            ov.binary = ov.binary.trim().to_string();
            ov.default_model = ov.default_model.trim().to_string();
            ov.default_effort = ov.default_effort.trim().to_string();
            ov.shell = ov.shell.trim().to_string();
            if !ov.default_effort.is_empty() {
                adapters::models::validate_effort(&ov.default_effort)?;
            }
        }
        self.runtime.nudge_max_attempts = self.runtime.nudge_max_attempts.clamp(1, 100);
        self.layout.max_panes_per_tab = self.layout.max_panes_per_tab.clamp(1, 16);
        Ok(())
    }

    /// Adapter override lookup with a default fallback.
    pub fn agent(&self, adapter: &str) -> AgentConfig {
        self.agents.get(adapter).cloned().unwrap_or_default()
    }

    pub fn to_toml(&self) -> AppResult<String> {
        toml::to_string_pretty(self)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("serialize config: {e}")))
    }

    /// Effective value at a dotted leaf key path (defaults included). Absent
    /// `agents.<adapter>.*` entries fall back to the adapter defaults for valid
    /// adapter ids only.
    pub fn get(&self, path: &str) -> AppResult<toml::Value> {
        if key_type(path).is_none() {
            return Err(AppError::NotFound(format!("config key '{path}'")));
        }
        let segs: Vec<&str> = path.split('.').collect();
        let root = toml::Value::try_from(self.clone())
            .map_err(|e| AppError::Internal(anyhow::anyhow!("serialize config: {e}")))?;
        if let Some(v) = lookup_path(&root, &segs) {
            return Ok(v.clone());
        }
        if segs.first() == Some(&"agents") && segs.len() == 3 {
            let def = toml::Value::try_from(AgentConfig::default())
                .map_err(|e| AppError::Internal(anyhow::anyhow!("serialize defaults: {e}")))?;
            if let Some(v) = lookup_path(&def, &segs[2..]) {
                return Ok(v.clone());
            }
        }
        Err(AppError::NotFound(format!("config key '{path}'")))
    }
}

/// Top-level and per-section keys accepted by the config schema.
pub fn known_keys() -> Vec<(&'static str, Vec<&'static str>)> {
    vec![
        ("language", vec![]),
        ("editor", vec![]),
        (
            "agents",
            vec![
                "binary",
                "default_model",
                "default_effort",
                "default_extra_args",
                "shell",
            ],
        ),
        (
            "runtime",
            vec![
                "default_auto_nudge",
                "default_auto_start",
                "nudge_max_attempts",
            ],
        ),
        ("layout", vec!["max_panes_per_tab"]),
        ("restore", vec!["auto_restart_slots"]),
        (
            "notifications",
            vec![
                "enabled",
                "on_ask_human",
                "on_handoff",
                "on_error",
                "on_idle",
            ],
        ),
    ]
}

/// Schema value type of a dotted config key (for `config get/set`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyType {
    Bool,
    Int,
    String,
    StringArray,
}

impl KeyType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::Int => "int",
            Self::String => "string",
            Self::StringArray => "string[]",
        }
    }
}

fn lookup_path<'a>(root: &'a toml::Value, segs: &[&str]) -> Option<&'a toml::Value> {
    let mut cur = root;
    for seg in segs {
        cur = cur.get(seg)?;
    }
    Some(cur)
}

fn type_of(v: &toml::Value) -> Option<KeyType> {
    match v {
        toml::Value::Boolean(_) => Some(KeyType::Bool),
        toml::Value::Integer(_) => Some(KeyType::Int),
        toml::Value::String(_) => Some(KeyType::String),
        toml::Value::Array(a) if a.iter().all(|x| x.is_str()) => Some(KeyType::StringArray),
        _ => None,
    }
}

/// Schema type of a dotted key, derived by serializing the defaults (no
/// hand-maintained type table). `agents.<adapter>.<field>` requires a known
/// adapter id and uses the `AgentConfig` defaults.
pub fn key_type(path: &str) -> Option<KeyType> {
    let segs: Vec<&str> = path.split('.').collect();
    if segs.first() == Some(&"agents") {
        if segs.len() != 3 || !ADAPTER_IDS.contains(&segs[1]) {
            return None;
        }
        let def = toml::Value::try_from(AgentConfig::default()).ok()?;
        return type_of(lookup_path(&def, &segs[2..])?);
    }
    let def = toml::Value::try_from(QooConfig::default()).ok()?;
    type_of(lookup_path(&def, &segs)?)
}

/// Every dotted leaf key in the schema (agents expanded over all adapters).
pub fn known_key_paths() -> Vec<String> {
    let mut out = Vec::new();
    for (key, fields) in known_keys() {
        if fields.is_empty() {
            out.push(key.to_string());
        } else if key == "agents" {
            for adapter in ADAPTER_IDS {
                for f in &fields {
                    out.push(format!("agents.{adapter}.{f}"));
                }
            }
        } else {
            for f in fields {
                out.push(format!("{key}.{f}"));
            }
        }
    }
    out.sort();
    out
}

/// Collect dotted key paths present in the TOML document but absent from the
/// schema. Adapter ids under `[agents.*]` are validated separately.
fn unknown_keys(text: &str) -> Vec<String> {
    let Ok(value) = text.parse::<toml::Value>() else {
        return Vec::new(); // parse errors are reported by load()
    };
    let Some(root) = value.as_table() else {
        return Vec::new();
    };
    let known = known_keys();
    let mut out = Vec::new();
    for (key, val) in root {
        let Some((_, fields)) = known.iter().find(|(k, _)| k == key) else {
            out.push(key.clone());
            continue;
        };
        if fields.is_empty() {
            continue;
        }
        if key == "agents" {
            if let Some(agents) = val.as_table() {
                for (adapter, aval) in agents {
                    if !ADAPTER_IDS.contains(&adapter.as_str()) {
                        out.push(format!("agents.{adapter}"));
                    }
                    if let Some(table) = aval.as_table() {
                        for field in table.keys() {
                            if !fields.contains(&field.as_str()) {
                                out.push(format!("agents.{adapter}.{field}"));
                            }
                        }
                    }
                }
            }
        } else if let Some(table) = val.as_table() {
            for field in table.keys() {
                if !fields.contains(&field.as_str()) {
                    out.push(format!("{key}.{field}"));
                }
            }
        }
    }
    out.sort();
    out
}

/// Resolve the editor command: `config.editor` → `$EDITOR` → `$VISUAL` → `vi`,
/// ignoring empty or whitespace-only values.
pub fn resolve_editor_with(
    configured: &str,
    env_editor: Option<&str>,
    env_visual: Option<&str>,
) -> String {
    fn pick(s: Option<&str>) -> Option<&str> {
        s.map(str::trim).filter(|s| !s.is_empty())
    }
    pick(Some(configured))
        .or_else(|| pick(env_editor))
        .or_else(|| pick(env_visual))
        .unwrap_or("vi")
        .to_string()
}

/// Resolve the effective editor command from config + environment.
pub fn resolve_editor(configured: &str) -> String {
    let env_editor = std::env::var("EDITOR").ok();
    let env_visual = std::env::var("VISUAL").ok();
    resolve_editor_with(configured, env_editor.as_deref(), env_visual.as_deref())
}

/// Run the resolved editor on `path`. Supports multi-word commands like
/// `code --wait` via shell-words splitting.
pub fn open_editor(configured: &str, path: &Path) -> Result<(), String> {
    let editor = resolve_editor(configured);
    let mut parts =
        shell_words::split(&editor).map_err(|e| format!("bad editor '{editor}': {e}"))?;
    if parts.is_empty() {
        return Err("empty editor".into());
    }
    let program = parts.remove(0);
    let status = std::process::Command::new(&program)
        .args(parts)
        .arg(path)
        .status()
        .map_err(|e| format!("editor '{program}' failed to start: {e}"))?;
    if !status.success() {
        return Err(format!("editor exited with {status}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        let mut c = QooConfig::default();
        assert!(c.validate().is_ok());
        assert_eq!(c.language, "auto");
        assert!(c.runtime.default_auto_nudge);
        assert!(c.runtime.default_auto_start);
        assert_eq!(c.runtime.nudge_max_attempts, 5);
        assert_eq!(c.layout.max_panes_per_tab, 4);
        assert!(!c.restore.auto_restart_slots);
        assert!(c.notifications.enabled);
        assert!(c.notifications.on_ask_human);
        assert!(!c.notifications.on_handoff);
    }

    #[test]
    fn partial_toml_deserializes_with_defaults() {
        let c: QooConfig =
            toml::from_str("language = \"zh-TW\"\n[runtime]\ndefault_auto_nudge = false\n")
                .unwrap();
        assert_eq!(c.language, "zh-TW");
        assert!(!c.runtime.default_auto_nudge);
        assert!(c.runtime.default_auto_start);
        assert_eq!(c.layout.max_panes_per_tab, 4);
    }

    #[test]
    fn load_missing_file_yields_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let c = QooConfig::load(&dir.path().join("config.toml")).unwrap();
        assert_eq!(c, QooConfig::default());
    }

    #[test]
    fn load_round_trip_and_unknown_key_warning() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut c = QooConfig {
            language: "en".into(),
            ..Default::default()
        };
        c.agents.insert(
            "oh-my-pi".into(),
            AgentConfig {
                binary: "/custom/omp".into(),
                default_model: "m1".into(),
                default_effort: "high".into(),
                default_extra_args: vec!["--foo".into()],
                shell: String::new(),
            },
        );
        c.agents.insert(
            "shell".into(),
            AgentConfig {
                shell: "/bin/zsh".into(),
                ..Default::default()
            },
        );
        c.layout.max_panes_per_tab = 6;
        std::fs::write(&path, c.to_toml().unwrap()).unwrap();
        let loaded = QooConfig::load(&path).unwrap();
        assert_eq!(loaded, c);

        // Unknown keys are tolerated (warning only).
        std::fs::write(
            &path,
            "language = \"en\"\nbogus = 1\n[runtime]\ndefault_auto_nudge = true\nnope = 2\n[agents.oh-my-pi]\nwat = 3\n",
        )
        .unwrap();
        let loaded = QooConfig::load(&path).unwrap();
        assert_eq!(loaded.language, "en");
        let mut keys = unknown_keys(
            "bogus = 1\n[runtime]\nnope = 2\n[agents.oh-my-pi]\nwat = 3\n[agents.nope]\nx = 1\n",
        );
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "agents.nope",
                "agents.nope.x",
                "agents.oh-my-pi.wat",
                "bogus",
                "runtime.nope"
            ]
        );
    }

    #[test]
    fn rejects_bad_language_adapter_effort() {
        let mut c = QooConfig {
            language: "fr".into(),
            ..Default::default()
        };
        assert!(c.validate().is_err());
        c.language = "auto".into();
        c.agents.insert("nope".into(), AgentConfig::default());
        assert!(c.validate().is_err());
        c.agents.clear();
        c.agents.insert(
            "agy".into(),
            AgentConfig {
                default_effort: "turbo".into(),
                ..Default::default()
            },
        );
        assert!(c.validate().is_err());
    }

    #[test]
    fn clamps_numeric_ranges_and_trims() {
        let mut c = QooConfig::default();
        c.layout.max_panes_per_tab = 999;
        c.runtime.nudge_max_attempts = 0;
        c.agents.insert(
            "oh-my-pi".into(),
            AgentConfig {
                binary: "  /x  ".into(),
                default_model: "  ".into(),
                ..Default::default()
            },
        );
        c.validate().unwrap();
        assert_eq!(c.layout.max_panes_per_tab, 16);
        assert_eq!(c.runtime.nudge_max_attempts, 1);
        assert_eq!(c.agents["oh-my-pi"].binary, "/x");
        assert!(c.agents["oh-my-pi"].default_model.is_empty());
    }

    #[test]
    fn key_type_covers_every_known_path() {
        let paths = known_key_paths();
        assert!(paths.contains(&"language".to_string()));
        assert!(paths.contains(&"runtime.default_auto_nudge".to_string()));
        assert!(paths.contains(&"agents.agy.default_model".to_string()));
        assert!(paths.contains(&"agents.oh-my-pi.default_extra_args".to_string()));
        for p in &paths {
            assert!(key_type(p).is_some(), "no type for {p}");
        }
        assert_eq!(key_type("runtime.default_auto_nudge"), Some(KeyType::Bool));
        assert_eq!(key_type("runtime.nudge_max_attempts"), Some(KeyType::Int));
        assert_eq!(key_type("language"), Some(KeyType::String));
        assert_eq!(
            key_type("agents.agy.default_extra_args"),
            Some(KeyType::StringArray)
        );
        assert_eq!(key_type("runtime.nope"), None);
        assert_eq!(key_type("agents.agy"), None);
        assert_eq!(key_type("agents.bogus.default_model"), None);
        assert_eq!(key_type("runtime"), None);
        assert_eq!(key_type("nope"), None);
    }

    #[test]
    fn get_returns_effective_values_with_defaults() {
        let c = QooConfig::default();
        assert_eq!(c.get("language").unwrap().as_str(), Some("auto"));
        assert_eq!(
            c.get("runtime.default_auto_nudge").unwrap().as_bool(),
            Some(true)
        );
        // Absent adapter override falls back to the adapter default.
        assert_eq!(
            c.get("agents.agy.default_model").unwrap().as_str(),
            Some("")
        );
        assert!(c.get("runtime.nope").is_err());
        assert!(c.get("agents.bogus.default_model").is_err());
        assert!(c.get("runtime").is_err());
        let mut c2 = QooConfig::default();
        c2.runtime.default_auto_nudge = false;
        assert_eq!(
            c2.get("runtime.default_auto_nudge").unwrap().as_bool(),
            Some(false)
        );
    }

    #[test]
    fn editor_resolution_and_validation() {
        assert_eq!(
            resolve_editor_with("nano", Some("vim"), Some("emacs")),
            "nano"
        );
        assert_eq!(
            resolve_editor_with("  ", Some("nvim"), Some("emacs")),
            "nvim"
        );
        assert_eq!(resolve_editor_with("", Some(""), Some("nano")), "nano");
        assert_eq!(resolve_editor_with("", None, Some("   ")), "vi");

        let mut c = QooConfig {
            editor: "  code --wait  ".into(),
            ..Default::default()
        };
        assert!(c.validate().is_ok());
        assert_eq!(c.editor, "code --wait");

        c.editor = "nano 'unclosed".into();
        assert!(c.validate().is_err());

        assert_eq!(key_type("editor"), Some(KeyType::String));
    }
}

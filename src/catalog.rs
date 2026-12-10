//! Roles & crews as TOML files under `~/.config/qoo/{roles,crews}/`.
//! Git-able, edited with `$EDITOR`; the TUI only picks & launches.
//!
//! Override precedence (identical to the former DB `instantiate_slots`):
//! launch override → crew slot override → role; model/effort inherit **only
//! from layers targeting the same adapter**. `effective_spawn` then applies
//! `config.toml` adapter defaults (model/effort fallback, extra args prepend,
//! binary/shell overrides).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::adapters::{self, models::validate_effort};
use crate::config::AppConfig;
use crate::db::models::{validate_slot_name, SlotOverride};
use crate::error::{AppError, AppResult};
use crate::settings::QooConfig;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RoleDef {
    pub name: String,
    pub description: String,
    pub adapter: String,
    /// Empty string in TOML = unset.
    pub model: String,
    pub effort: String,
    pub extra_args: Vec<String>,
    pub system_prompt: String,
}

impl Default for RoleDef {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            adapter: "oh-my-pi".into(),
            model: String::new(),
            effort: String::new(),
            extra_args: Vec::new(),
            system_prompt: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CrewSlotDef {
    pub name: String,
    /// Slug of `roles/<slug>.toml`.
    pub role: String,
    pub lead: bool,
    pub worktree: bool,
    /// Optional overrides; empty string = unset.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub adapter: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub effort: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CrewDef {
    pub name: String,
    pub description: String,
    pub conventions: String,
    pub slots: Vec<CrewSlotDef>,
}

#[derive(Debug, Clone, Default)]
pub struct Catalog {
    /// slug → definition, ordered by slug.
    pub roles: BTreeMap<String, RoleDef>,
    pub crews: BTreeMap<String, CrewDef>,
}

/// Filesystem-safe slug derived from a display name.
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else if !out.is_empty() && !dash {
            out.push('-');
            dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        out.push_str("item");
    }
    out
}

fn opt(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn parse_toml<T: for<'de> Deserialize<'de>>(path: &Path) -> AppResult<T> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("read {}: {e}", path.display())))?;
    toml::from_str(&text).map_err(|e| AppError::BadRequest(format!("{}: {e}", path.display())))
}

impl Catalog {
    /// Load and validate every role/crew file. Errors name the file and field.
    pub fn load(config: &AppConfig) -> AppResult<Self> {
        let mut cat = Self::default();
        let roles_dir = config.roles_dir();
        if roles_dir.is_dir() {
            for path in toml_files(&roles_dir)? {
                let slug = file_slug(&path);
                let role: RoleDef = parse_toml(&path)?;
                validate_role(&path, &role)?;
                cat.roles.insert(slug, role);
            }
        }
        let crews_dir = config.crews_dir();
        if crews_dir.is_dir() {
            for path in toml_files(&crews_dir)? {
                let slug = file_slug(&path);
                let crew: CrewDef = parse_toml(&path)?;
                validate_crew(&path, &crew, &cat.roles)?;
                cat.crews.insert(slug, crew);
            }
        }
        Ok(cat)
    }

    pub fn role(&self, slug: &str) -> AppResult<&RoleDef> {
        self.roles
            .get(slug)
            .ok_or_else(|| AppError::NotFound(format!("role '{slug}'")))
    }

    pub fn crew(&self, slug: &str) -> AppResult<&CrewDef> {
        self.crews
            .get(slug)
            .ok_or_else(|| AppError::NotFound(format!("crew '{slug}'")))
    }

    /// Write the bundled presets on first run (when `crews/` has no TOML
    /// files). Existing files are never overwritten.
    pub fn seed_if_empty(config: &AppConfig) -> AppResult<Vec<PathBuf>> {
        let crews_dir = config.crews_dir();
        let has_crews = crews_dir.is_dir() && !toml_files(&crews_dir)?.is_empty();
        if has_crews {
            return Ok(Vec::new());
        }
        let mut written = Vec::new();
        for (rel, content) in BUNDLED_PRESETS {
            let path = config.config_dir.join(rel);
            if path.exists() {
                continue;
            }
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| AppError::Internal(anyhow::anyhow!("preset dir: {e}")))?;
            }
            std::fs::write(&path, content)
                .map_err(|e| AppError::Internal(anyhow::anyhow!("write preset: {e}")))?;
            written.push(path);
        }
        Ok(written)
    }

    pub fn role_path(config: &AppConfig, slug: &str) -> PathBuf {
        config.roles_dir().join(format!("{slug}.toml"))
    }

    pub fn crew_path(config: &AppConfig, slug: &str) -> PathBuf {
        config.crews_dir().join(format!("{slug}.toml"))
    }

    /// Crew slugs whose slots reference `role_slug` (role rm guard).
    pub fn role_references(&self, role_slug: &str) -> Vec<String> {
        self.crews
            .iter()
            .filter(|(_, crew)| crew.slots.iter().any(|s| s.role == role_slug))
            .map(|(slug, _)| slug.clone())
            .collect()
    }
}

/// One file's parse+validate outcome for the per-file `validate` report.
#[derive(Debug, Clone)]
pub struct FileReport {
    pub path: PathBuf,
    pub kind: &'static str,
    pub slug: String,
    pub result: Result<(), String>,
}

/// Parse and validate every role then every crew WITHOUT short-circuiting:
/// crews are validated against the roles that parsed OK. Unlike `load`, a
/// broken file never hides the others.
pub fn validate_files(config: &AppConfig) -> Vec<FileReport> {
    let mut reports = Vec::new();
    let mut ok_roles: BTreeMap<String, RoleDef> = BTreeMap::new();
    let roles_dir = config.roles_dir();
    if roles_dir.is_dir() {
        for path in toml_files(&roles_dir).unwrap_or_default() {
            let slug = file_slug(&path);
            let result = parse_toml::<RoleDef>(&path)
                .and_then(|role| {
                    validate_role(&path, &role)?;
                    ok_roles.insert(slug.clone(), role);
                    Ok(())
                })
                .map_err(|e| report_err(e, &path));
            reports.push(FileReport {
                path,
                kind: "role",
                slug,
                result,
            });
        }
    }
    let crews_dir = config.crews_dir();
    if crews_dir.is_dir() {
        for path in toml_files(&crews_dir).unwrap_or_default() {
            let slug = file_slug(&path);
            let result = parse_toml::<CrewDef>(&path)
                .and_then(|crew| validate_crew(&path, &crew, &ok_roles))
                .map_err(|e| report_err(e, &path));
            reports.push(FileReport {
                path,
                kind: "crew",
                slug,
                result,
            });
        }
    }
    reports
}

/// Inner error message without the `bad request:` / path prefix noise (the
/// report already names the file).
fn report_err(e: AppError, path: &Path) -> String {
    let s = match e {
        AppError::NotFound(s)
        | AppError::BadRequest(s)
        | AppError::Forbidden(s)
        | AppError::Conflict(s) => s,
        AppError::Internal(a) => a.to_string(),
    };
    s.strip_prefix(&format!("{}: ", path.display()))
        .unwrap_or(&s)
        .to_string()
}

fn toml_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Commented TOML template for a new role (English, every field explained).
pub fn scaffold_role(name: &str) -> String {
    let name = toml_escape(name);
    format!(
        r#"# Role definition. Crews reference this file by its slug (the file name).

# Display name (required).
name = "{name}"
# One-line summary shown in listings.
description = ""
# Agent adapter: oh-my-pi | agy | qwen-code | shell | custom.
adapter = "oh-my-pi"
# Optional model id; empty = the adapter default.
model = ""
# Optional reasoning effort (e.g. low | medium | high); empty = adapter default.
effort = ""
# Extra CLI args appended at launch.
extra_args = []
# System prompt prepended to the agent's instructions.
system_prompt = ""
"#
    )
}

/// Commented TOML template for a new crew (references the bundled `coder`
/// role, which seeding guarantees exists on a fresh config).
pub fn scaffold_crew(name: &str) -> String {
    let name = toml_escape(name);
    format!(
        r#"# Crew definition: a launchable team of slots.

# Display name (required).
name = "{name}"
# One-line summary shown in listings.
description = ""
# Team conventions injected into every slot briefing.
conventions = ""

# One [[slots]] entry per agent pane.
[[slots]]
# Slot name: 1-32 chars of [a-zA-Z0-9_-], starting alphanumeric.
name = "coder"
# Slug of roles/<slug>.toml (must exist).
role = "coder"
# The lead slot gets the star marker in rosters.
lead = true
# Run this slot in a git worktree (branch qoo/<mission>/<slot>).
worktree = false
# Optional per-slot overrides; empty = inherit from the role.
# adapter = ""
# model = ""
# effort = ""
"#
    )
}

fn toml_files(dir: &Path) -> AppResult<Vec<PathBuf>> {
    let mut out = Vec::new();
    let entries = std::fs::read_dir(dir)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("read {}: {e}", dir.display())))?;
    for entry in entries {
        let entry =
            entry.map_err(|e| AppError::Internal(anyhow::anyhow!("read dir entry: {e}")))?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) == Some("toml") && path.is_file() {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}

fn file_slug(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("item")
        .to_string()
}

fn validate_role(path: &Path, role: &RoleDef) -> AppResult<()> {
    let err = |msg: String| AppError::BadRequest(format!("{}: {msg}", path.display()));
    if role.name.trim().is_empty() {
        return Err(err("field 'name' must not be empty".into()));
    }
    adapters::validate_adapter(&role.adapter).map_err(|e| err(format!("field 'adapter': {e}")))?;
    if let Some(effort) = opt(&role.effort) {
        validate_effort(&effort).map_err(|e| err(format!("field 'effort': {e}")))?;
    }
    Ok(())
}

fn validate_crew(path: &Path, crew: &CrewDef, roles: &BTreeMap<String, RoleDef>) -> AppResult<()> {
    let err = |msg: String| AppError::BadRequest(format!("{}: {msg}", path.display()));
    if crew.name.trim().is_empty() {
        return Err(err("field 'name' must not be empty".into()));
    }
    let mut seen = std::collections::HashSet::new();
    for (i, slot) in crew.slots.iter().enumerate() {
        let at = format!("slots[{}] ({})", i + 1, slot.name);
        validate_slot_name(&slot.name).map_err(|e| err(format!("{at}: {e}")))?;
        if !seen.insert(&slot.name) {
            return Err(err(format!("{at}: duplicate slot name '{}'", slot.name)));
        }
        if !roles.contains_key(&slot.role) {
            return Err(err(format!(
                "{at}: field 'role' references unknown role '{}' (roles/{}.toml missing)",
                slot.role, slot.role
            )));
        }
        if !slot.adapter.is_empty() {
            adapters::validate_adapter(&slot.adapter)
                .map_err(|e| err(format!("{at}: field 'adapter': {e}")))?;
        }
        if let Some(effort) = opt(&slot.effort) {
            validate_effort(&effort).map_err(|e| err(format!("{at}: field 'effort': {e}")))?;
        }
    }
    Ok(())
}

/// Slot parameters after launch override → crew slot override → role, with
/// same-adapter-only model/effort inheritance.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedSlot {
    pub adapter: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub use_worktree: bool,
}

pub fn resolve_slot(
    role: &RoleDef,
    cs: &CrewSlotDef,
    ov: Option<&SlotOverride>,
) -> AppResult<ResolvedSlot> {
    let crew_adapter = if cs.adapter.is_empty() {
        role.adapter.clone()
    } else {
        cs.adapter.clone()
    };
    let adapter = ov
        .and_then(|o| o.adapter.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| crew_adapter.clone());
    adapters::validate_adapter(&adapter)?;
    // Model/effort only inherit from layers targeting the same adapter;
    // switching adapters must not bleed another agent's model or effort.
    let same_crew_adapter = adapter == crew_adapter;
    let same_role_adapter = adapter == role.adapter;
    let model = ov
        .and_then(|o| o.model.clone())
        .and_then(|s| opt(&s))
        .or_else(|| same_crew_adapter.then(|| opt(&cs.model)).flatten())
        .or_else(|| same_role_adapter.then(|| opt(&role.model)).flatten());
    let effort = ov
        .and_then(|o| o.effort.clone())
        .and_then(|s| opt(&s))
        .or_else(|| same_crew_adapter.then(|| opt(&cs.effort)).flatten())
        .or_else(|| same_role_adapter.then(|| opt(&role.effort)).flatten());
    if let Some(e) = &effort {
        validate_effort(e)?;
    }
    let use_worktree = ov.and_then(|o| o.use_worktree).unwrap_or(cs.worktree);
    Ok(ResolvedSlot {
        adapter,
        model,
        effort,
        use_worktree,
    })
}

/// Resolved spawn parameters after applying `config.toml` adapter defaults.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectiveSpawn {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub extra_args: Vec<String>,
    pub binary: Option<String>,
    pub shell: Option<String>,
}

pub fn effective_spawn(
    config: &QooConfig,
    adapter: &str,
    model: Option<&str>,
    effort: Option<&str>,
    extra_args: &[String],
) -> EffectiveSpawn {
    let ov = config.agents.get(adapter);
    let model = model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| ov.and_then(|o| opt(&o.default_model)));
    let effort = effort
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| ov.and_then(|o| opt(&o.default_effort)));
    let mut args = ov.map(|o| o.default_extra_args.clone()).unwrap_or_default();
    args.extend(extra_args.iter().cloned());
    let binary = ov.and_then(|o| opt(&o.binary));
    let shell = ov.and_then(|o| opt(&o.shell));
    EffectiveSpawn {
        model,
        effort,
        extra_args: args,
        binary,
        shell,
    }
}

// ---- Bundled presets (written on first run) ----

const BUNDLED_PRESETS: &[(&str, &str)] = &[
    (
        "roles/coder.toml",
        include_str!("../presets/roles/coder.toml"),
    ),
    (
        "roles/reviewer.toml",
        include_str!("../presets/roles/reviewer.toml"),
    ),
    ("roles/qa.toml", include_str!("../presets/roles/qa.toml")),
    (
        "roles/tech-lead.toml",
        include_str!("../presets/roles/tech-lead.toml"),
    ),
    (
        "roles/card-implementer.toml",
        include_str!("../presets/roles/card-implementer.toml"),
    ),
    (
        "roles/independent-reviewer.toml",
        include_str!("../presets/roles/independent-reviewer.toml"),
    ),
    (
        "roles/probe-verifier.toml",
        include_str!("../presets/roles/probe-verifier.toml"),
    ),
    (
        "roles/standing-assistant.toml",
        include_str!("../presets/roles/standing-assistant.toml"),
    ),
    (
        "roles/task-planner.toml",
        include_str!("../presets/roles/task-planner.toml"),
    ),
    (
        "crews/pair-coding.toml",
        include_str!("../presets/crews/pair-coding.toml"),
    ),
    (
        "crews/full-squad.toml",
        include_str!("../presets/crews/full-squad.toml"),
    ),
    (
        "crews/team-lead-core.toml",
        include_str!("../presets/crews/team-lead-core.toml"),
    ),
    (
        "crews/team-lead-full.toml",
        include_str!("../presets/crews/team-lead-full.toml"),
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::AgentConfig;

    fn test_config(dir: &Path) -> AppConfig {
        AppConfig {
            data_dir: dir.join("data"),
            config_dir: dir.join("config"),
            extra_path: None,
        }
    }

    fn write(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn slugify_names() {
        assert_eq!(slugify("Pair Coding"), "pair-coding");
        assert_eq!(slugify("Team Lead · Core"), "team-lead-core");
        assert_eq!(slugify("  Spaces  &  Symbols!! "), "spaces-symbols");
        assert_eq!(slugify("???"), "item");
        assert_eq!(slugify("QA"), "qa");
    }

    #[test]
    fn load_validates_with_file_and_field() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        write(
            &Catalog::role_path(&config, "coder"),
            "name = \"Coder\"\nadapter = \"oh-my-pi\"\nsystem_prompt = \"be nice\"\n",
        );
        write(
            &Catalog::crew_path(&config, "pair"),
            "name = \"Pair\"\n[[slots]]\nname = \"coder\"\nrole = \"coder\"\nlead = true\n",
        );
        let cat = Catalog::load(&config).unwrap();
        assert_eq!(cat.roles.len(), 1);
        assert_eq!(cat.crews.len(), 1);
        assert!(cat.crews["pair"].slots[0].lead);

        // Unknown role reference names file + field.
        write(
            &Catalog::crew_path(&config, "pair"),
            "name = \"Pair\"\n[[slots]]\nname = \"coder\"\nrole = \"ghost\"\n",
        );
        let err = Catalog::load(&config).unwrap_err().to_string();
        assert!(err.contains("pair.toml"), "{err}");
        assert!(err.contains("role"), "{err}");
        assert!(err.contains("ghost"), "{err}");

        // Bad adapter names the field.
        write(
            &Catalog::role_path(&config, "coder"),
            "name = \"Coder\"\nadapter = \"nope\"\n",
        );
        write(
            &Catalog::crew_path(&config, "pair"),
            "name = \"Pair\"\n[[slots]]\nname = \"coder\"\nrole = \"coder\"\n",
        );
        let err = Catalog::load(&config).unwrap_err().to_string();
        assert!(err.contains("coder.toml"), "{err}");
        assert!(err.contains("adapter"), "{err}");

        // Invalid slot name and duplicates are rejected.
        write(
            &Catalog::role_path(&config, "coder"),
            "name = \"Coder\"\nadapter = \"oh-my-pi\"\n",
        );
        write(
            &Catalog::crew_path(&config, "pair"),
            "name = \"Pair\"\n[[slots]]\nname = \"-bad\"\nrole = \"coder\"\n",
        );
        assert!(Catalog::load(&config).is_err());
        write(
            &Catalog::crew_path(&config, "pair"),
            "name = \"Pair\"\n[[slots]]\nname = \"a\"\nrole = \"coder\"\n[[slots]]\nname = \"a\"\nrole = \"coder\"\n",
        );
        let err = Catalog::load(&config).unwrap_err().to_string();
        assert!(err.contains("duplicate"), "{err}");

        // Malformed TOML names the file.
        write(&Catalog::crew_path(&config, "pair"), "name = [broken");
        let err = Catalog::load(&config).unwrap_err().to_string();
        assert!(err.contains("pair.toml"), "{err}");
    }

    #[test]
    fn seed_writes_presets_once_and_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        let written = Catalog::seed_if_empty(&config).unwrap();
        assert_eq!(written.len(), BUNDLED_PRESETS.len());
        let cat = Catalog::load(&config).unwrap();
        assert_eq!(cat.roles.len(), 9);
        assert_eq!(cat.crews.len(), 4);
        assert!(cat.crews.contains_key("pair-coding"));
        assert!(cat.crews.contains_key("team-lead-full"));
        assert_eq!(cat.crews["team-lead-full"].slots.len(), 5);
        assert!(cat.crews["team-lead-core"].slots.iter().any(|s| s.worktree));

        // User edits survive a second seed call.
        let coder_path = Catalog::role_path(&config, "coder");
        write(&coder_path, "name = \"My Coder\"\nadapter = \"agy\"\n");
        let again = Catalog::seed_if_empty(&config).unwrap();
        assert!(again.is_empty());
        let cat = Catalog::load(&config).unwrap();
        assert_eq!(cat.roles["coder"].name, "My Coder");
    }

    fn role(adapter: &str, model: &str, effort: &str) -> RoleDef {
        RoleDef {
            name: "R".into(),
            adapter: adapter.into(),
            model: model.into(),
            effort: effort.into(),
            ..Default::default()
        }
    }

    #[test]
    fn override_precedence_and_same_adapter_inheritance() {
        let r = role("oh-my-pi", "role-model", "high");
        let cs = CrewSlotDef {
            name: "coder".into(),
            role: "coder".into(),
            adapter: "agy".into(),
            model: "crew-model".into(),
            effort: "low".into(),
            ..Default::default()
        };
        // Crew switches adapter: role model/effort must NOT bleed across.
        let res = resolve_slot(&r, &cs, None).unwrap();
        assert_eq!(res.adapter, "agy");
        assert_eq!(res.model.as_deref(), Some("crew-model"));
        assert_eq!(res.effort.as_deref(), Some("low"));

        // Crew keeps the role adapter: role values inherit when crew empty.
        let cs_same = CrewSlotDef {
            adapter: String::new(),
            model: String::new(),
            effort: String::new(),
            ..cs.clone()
        };
        let res = resolve_slot(&r, &cs_same, None).unwrap();
        assert_eq!(res.adapter, "oh-my-pi");
        assert_eq!(res.model.as_deref(), Some("role-model"));
        assert_eq!(res.effort.as_deref(), Some("high"));

        // Launch override wins over everything.
        let ov = SlotOverride {
            slot_name: "coder".into(),
            adapter: Some("qwen-code".into()),
            model: Some("ov-model".into()),
            effort: Some("max".into()),
            use_worktree: Some(true),
        };
        let res = resolve_slot(&r, &cs, Some(&ov)).unwrap();
        assert_eq!(res.adapter, "qwen-code");
        assert_eq!(res.model.as_deref(), Some("ov-model"));
        assert_eq!(res.effort.as_deref(), Some("max"));
        assert!(res.use_worktree);

        // Override adapter back to the role's: crew layer (different adapter)
        // still must not bleed; role layer inherits.
        let ov2 = SlotOverride {
            adapter: Some("oh-my-pi".into()),
            ..Default::default()
        };
        let res = resolve_slot(&r, &cs, Some(&ov2)).unwrap();
        assert_eq!(res.model.as_deref(), Some("role-model"));
        assert_eq!(res.effort.as_deref(), Some("high"));

        // Whitespace-only override values fall through.
        let ov3 = SlotOverride {
            model: Some("   ".into()),
            effort: Some("".into()),
            ..Default::default()
        };
        let res = resolve_slot(&r, &cs_same, Some(&ov3)).unwrap();
        assert_eq!(res.model.as_deref(), Some("role-model"));
        assert_eq!(res.effort.as_deref(), Some("high"));

        // Invalid effort rejected.
        let bad = SlotOverride {
            effort: Some("turbo".into()),
            ..Default::default()
        };
        assert!(resolve_slot(&r, &cs_same, Some(&bad)).is_err());
    }

    #[test]
    fn effective_spawn_model_fallback_and_args_prepend() {
        let mut config = QooConfig::default();
        config.agents.insert(
            "oh-my-pi".into(),
            AgentConfig {
                binary: "/custom/omp".into(),
                default_model: "default-model".into(),
                default_effort: "default-effort".into(),
                default_extra_args: vec!["--base".into()],
                shell: String::new(),
            },
        );
        config.agents.insert(
            "shell".into(),
            AgentConfig {
                shell: "/bin/zsh".into(),
                ..Default::default()
            },
        );

        // Slot model wins over the override default; override args prepended.
        let eff = effective_spawn(
            &config,
            "oh-my-pi",
            Some("slot-model"),
            Some("high"),
            &["--slot".into()],
        );
        assert_eq!(eff.model.as_deref(), Some("slot-model"));
        assert_eq!(eff.effort.as_deref(), Some("high"));
        assert_eq!(eff.extra_args, vec!["--base", "--slot"]);
        assert_eq!(eff.binary.as_deref(), Some("/custom/omp"));

        // No slot model -> override default model.
        let eff = effective_spawn(&config, "oh-my-pi", None, None, &[]);
        assert_eq!(eff.model.as_deref(), Some("default-model"));
        assert_eq!(eff.effort.as_deref(), Some("default-effort"));
        assert_eq!(eff.extra_args, vec!["--base"]);

        // Adapter without an override -> no binary/model, args unchanged.
        let eff = effective_spawn(&config, "agy", None, Some("low"), &["--x".into()]);
        assert!(eff.model.is_none());
        assert_eq!(eff.effort.as_deref(), Some("low"));
        assert!(eff.binary.is_none());
        assert_eq!(eff.extra_args, vec!["--x"]);

        // shell adapter picks up the shell override.
        let eff = effective_spawn(&config, "shell", None, None, &[]);
        assert_eq!(eff.shell.as_deref(), Some("/bin/zsh"));
        // Empty shell -> None.
        config.agents.get_mut("shell").unwrap().shell = String::new();
        assert!(effective_spawn(&config, "shell", None, None, &[])
            .shell
            .is_none());

        // Empty/whitespace effort and model fall back to adapter defaults.
        assert_eq!(
            effective_spawn(&config, "oh-my-pi", None, Some(""), &[])
                .effort
                .as_deref(),
            Some("default-effort")
        );
        let eff = effective_spawn(&config, "oh-my-pi", Some("   "), Some("   "), &[]);
        assert_eq!(eff.model.as_deref(), Some("default-model"));
        assert_eq!(eff.effort.as_deref(), Some("default-effort"));
        // Padded values are trimmed.
        let eff = effective_spawn(&config, "oh-my-pi", Some("  m  "), Some(" high "), &[]);
        assert_eq!(eff.model.as_deref(), Some("m"));
        assert_eq!(eff.effort.as_deref(), Some("high"));
    }

    #[test]
    fn validate_files_reports_all_broken_without_short_circuit() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        write(
            &Catalog::role_path(&config, "good"),
            "name = \"Good\"\nadapter = \"oh-my-pi\"\n",
        );
        write(
            &Catalog::role_path(&config, "badadapter"),
            "name = \"Bad\"\nadapter = \"nope\"\n",
        );
        write(&Catalog::role_path(&config, "badtoml"), "name = [broken");
        write(
            &Catalog::crew_path(&config, "badref"),
            "name = \"C\"\n[[slots]]\nname = \"coder\"\nrole = \"ghost\"\n",
        );
        let reports = validate_files(&config);
        assert_eq!(reports.len(), 4);
        let bad: Vec<_> = reports.iter().filter(|r| r.result.is_err()).collect();
        assert_eq!(bad.len(), 3, "all three broken files reported: {reports:?}");
        assert!(reports.iter().any(|r| r.slug == "good" && r.result.is_ok()));
        // The crew referencing a missing role is reported even though a role
        // file earlier in the list is also broken.
        assert!(reports
            .iter()
            .any(|r| r.slug == "badref" && r.result.as_ref().unwrap_err().contains("ghost")));
    }

    #[test]
    fn role_references_lists_crews() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        write(
            &Catalog::role_path(&config, "coder"),
            "name = \"Coder\"\nadapter = \"oh-my-pi\"\n",
        );
        write(
            &Catalog::crew_path(&config, "pair"),
            "name = \"Pair\"\n[[slots]]\nname = \"coder\"\nrole = \"coder\"\n",
        );
        write(
            &Catalog::crew_path(&config, "solo"),
            "name = \"Solo\"\n[[slots]]\nname = \"dev\"\nrole = \"coder\"\n",
        );
        let cat = Catalog::load(&config).unwrap();
        let mut refs = cat.role_references("coder");
        refs.sort();
        assert_eq!(refs, vec!["pair", "solo"]);
        assert!(cat.role_references("ghost").is_empty());
    }

    #[test]
    fn scaffolds_parse_and_validate() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        Catalog::seed_if_empty(&config).unwrap();
        // Role scaffold with a filled name validates.
        write(
            &Catalog::role_path(&config, "newrole"),
            &scaffold_role("New Role"),
        );
        // Crew scaffold references the seeded `coder` role.
        write(
            &Catalog::crew_path(&config, "newcrew"),
            &scaffold_crew("New Crew"),
        );
        let cat = Catalog::load(&config).unwrap();
        assert_eq!(cat.roles["newrole"].name, "New Role");
        assert_eq!(cat.crews["newcrew"].name, "New Crew");
        assert!(validate_files(&config).iter().all(|r| r.result.is_ok()));
        // Quotes in the name are escaped, not injected.
        let s = scaffold_role("A \"quoted\" name");
        let parsed: RoleDef = toml::from_str(&s).unwrap();
        assert_eq!(parsed.name, "A \"quoted\" name");
    }
}

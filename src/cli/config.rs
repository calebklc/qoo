//! `qoo config`: path/show/get/set/unset/edit. `set`/`unset` edit with
//! `toml_edit` (comments and ordering preserved), validate the resulting
//! text against the schema, then write atomically (tmp + rename).

use std::path::Path;

use serde_json::{json, Value};

use crate::settings::{self, KeyType, QooConfig};

use super::context::Ctx;
use super::error::CliError;
use super::output::{self, tilde};
use super::resolve::suggest;
use super::{prompt, ConfigCmd};

pub fn run(ctx: &Ctx, cmd: ConfigCmd) -> Result<(), CliError> {
    match cmd {
        ConfigCmd::Path => {
            let path = ctx.config.config_path().display().to_string();
            if ctx.json {
                return ctx.print_json(&json!({"path": path}));
            }
            ctx.out_line(&path);
            Ok(())
        }
        ConfigCmd::Show => show(ctx),
        ConfigCmd::Get { key, list } => get(ctx, key.as_deref(), list),
        ConfigCmd::Set { key, value } => set(ctx, &key, &value),
        ConfigCmd::Unset { key } => unset(ctx, &key),
        ConfigCmd::Edit => edit(ctx),
    }
}

fn unknown_key_error(key: &str) -> CliError {
    let paths = settings::known_key_paths();
    let mut err = CliError::new(format!("unknown config key '{key}'"));
    if let Some(s) = suggest(key, &paths) {
        err = err.hint(format!("did you mean '{s}'?"));
    }
    err.hint("list keys with `qoo config get --list`")
}

fn ensure_file(path: &Path) -> Result<(), CliError> {
    if !path.exists() {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| CliError::new(format!("create config dir: {e}")))?;
        }
        let text = QooConfig::default().to_toml()?;
        std::fs::write(path, text)
            .map_err(|e| CliError::new(format!("write {}: {e}", path.display())))?;
    }
    Ok(())
}

fn atomic_write(path: &Path, text: &str) -> Result<(), CliError> {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.toml");
    let tmp = path.with_file_name(format!("{file_name}.{}.tmp", std::process::id()));
    if let Err(e) = std::fs::write(&tmp, text) {
        let _ = std::fs::remove_file(&tmp);
        return Err(CliError::new(format!("write {}: {e}", tmp.display())));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(CliError::new(format!(
            "rename into {}: {e}",
            path.display()
        )));
    }
    Ok(())
}

/// Validate the full resulting text before anything is written.
fn validate_text(text: &str) -> Result<(), CliError> {
    let mut cfg: QooConfig =
        toml::from_str(text).map_err(|e| CliError::new(format!("invalid config: {e}")))?;
    cfg.validate()?;
    Ok(())
}

// ---- show ----

fn show(ctx: &Ctx) -> Result<(), CliError> {
    let cfg = QooConfig::load(&ctx.config.config_path())?;
    if ctx.json {
        return ctx
            .print_json(&serde_json::to_value(&cfg).map_err(|e| CliError::new(e.to_string()))?);
    }
    let text = cfg.to_toml()?;
    if !ctx.styles.enabled {
        ctx.out_line(text.trim_end());
        return Ok(());
    }
    // Color [section] headers and keys on a color TTY.
    let mut out = String::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') {
            out.push_str(&ctx.styles.paint(ctx.styles.bold, line));
        } else if let Some((key, rest)) = line.split_once('=') {
            if !key.trim().is_empty()
                && key
                    .trim()
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
            {
                out.push_str(&ctx.styles.paint(ctx.styles.info, key));
                out.push('=');
                out.push_str(rest);
            } else {
                out.push_str(line);
            }
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    ctx.out_line(out.trim_end());
    Ok(())
}

// ---- get ----

fn value_display(v: &toml::Value) -> String {
    match v {
        toml::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn get(ctx: &Ctx, key: Option<&str>, list: bool) -> Result<(), CliError> {
    let cfg = QooConfig::load(&ctx.config.config_path())?;
    if list {
        let paths = settings::known_key_paths();
        if ctx.json {
            let rows: Vec<Value> = paths
                .iter()
                .map(|p| {
                    let v = cfg.get(p).ok();
                    json!({
                        "key": p,
                        "type": settings::key_type(p).map(|t| t.as_str()),
                        "value": v.as_ref().map(|v| serde_json::to_value(v).unwrap_or(Value::Null)),
                    })
                })
                .collect();
            return ctx.print_json(&Value::Array(rows));
        }
        let mut t = output::table(&["KEY", "TYPE", "VALUE"], output::term_width(), &ctx.styles);
        for p in &paths {
            let ty = settings::key_type(p).map(|t| t.as_str()).unwrap_or("?");
            let val = cfg
                .get(p)
                .map(|v| value_display(&v))
                .unwrap_or_else(|_| "?".into());
            t.add_row([p.as_str(), ty, &val]);
        }
        ctx.out_line(&t.to_string());
        return Ok(());
    }
    let Some(key) = key else {
        return Err(CliError::new("no key given").hint("qoo config get --list"));
    };
    match cfg.get(key) {
        Ok(v) => {
            if ctx.json {
                ctx.print_json(&serde_json::to_value(&v).map_err(|e| CliError::new(e.to_string()))?)
            } else {
                ctx.out_line(&value_display(&v));
                Ok(())
            }
        }
        Err(_) => Err(unknown_key_error(key)),
    }
}

// ---- set / unset ----

fn parse_value(value: &str, ty: KeyType) -> Result<toml_edit::Item, CliError> {
    let bad = || CliError::new(format!("invalid value '{value}' for a {} key", ty.as_str()));
    match ty {
        KeyType::Bool => {
            let b = match value.trim().to_ascii_lowercase().as_str() {
                "true" | "yes" | "on" => true,
                "false" | "no" | "off" => false,
                _ => return Err(bad().hint("use true/false (yes/no, on/off)")),
            };
            Ok(toml_edit::value(b))
        }
        KeyType::Int => {
            let n: i64 = value.trim().parse().map_err(|_| bad())?;
            Ok(toml_edit::value(n))
        }
        KeyType::String => Ok(toml_edit::value(value)),
        KeyType::StringArray => {
            let items: Vec<String> = if value.trim_start().starts_with('[') {
                // A bare array is not a TOML document; wrap it as a key value.
                let doc: toml::Value = format!("v = {value}")
                    .parse()
                    .map_err(|_| bad().hint("use a TOML array like [\"a\", \"b\"]"))?;
                let arr = doc.get("v").and_then(|v| v.as_array()).ok_or_else(bad)?;
                arr.iter()
                    .map(|x| x.as_str().map(str::to_string).ok_or_else(bad))
                    .collect::<Result<_, _>>()?
            } else if value.trim().is_empty() {
                Vec::new()
            } else {
                value.split(',').map(|s| s.trim().to_string()).collect()
            };
            let mut arr = toml_edit::Array::new();
            for item in items {
                arr.push(item);
            }
            Ok(toml_edit::Item::Value(toml_edit::Value::Array(arr)))
        }
    }
}

fn set(ctx: &Ctx, key: &str, value: &str) -> Result<(), CliError> {
    let ty = settings::key_type(key).ok_or_else(|| unknown_key_error(key))?;
    let segs: Vec<&str> = key.split('.').collect();
    if segs.first() == Some(&"agents") {
        crate::adapters::validate_adapter(segs[1])?;
    }
    let item = parse_value(value, ty)?;
    let path = ctx.config.config_path();
    ensure_file(&path)?;
    let text = std::fs::read_to_string(&path)
        .map_err(|e| CliError::new(format!("read {}: {e}", path.display())))?;
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|e| CliError::new(format!("{}: {e}", path.display())))?;
    let mut table = doc.as_table_mut();
    for seg in &segs[..segs.len() - 1] {
        let entry = table
            .entry(seg)
            .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()));
        if !entry.is_table() {
            return Err(CliError::new(format!(
                "config key '{key}' conflicts with a non-table value at '{seg}'"
            )));
        }
        table = entry.as_table_mut().unwrap();
    }
    table[segs[segs.len() - 1]] = item;
    let new_text = doc.to_string();
    validate_text(&new_text)?;
    atomic_write(&path, &new_text)?;
    let parsed_val = new_text.parse::<toml::Value>().ok().and_then(|root| {
        let mut cur = &root;
        for seg in &segs {
            cur = cur.get(seg)?;
        }
        Some(cur.clone())
    });
    if ctx.json {
        return ctx.print_json(&json!({
            "key": key,
            "value": parsed_val.as_ref().and_then(|v| serde_json::to_value(v).ok()),
            "path": path.display().to_string(),
        }));
    }
    let shown = match ty {
        KeyType::String => value.to_string(),
        _ => parsed_val
            .as_ref()
            .map(value_display)
            .unwrap_or_else(|| value.to_string()),
    };
    ctx.out_line(&output::success(
        &ctx.styles,
        &format!("{key} = {shown}  ({})", tilde(&path.display().to_string())),
    ));
    Ok(())
}

/// Remove the key; drop parent tables that become empty. Returns whether
/// `table` itself is empty afterwards.
fn unset_path(table: &mut toml_edit::Table, segs: &[&str]) -> bool {
    if segs.len() == 1 {
        table.remove(segs[0]);
        return table.is_empty();
    }
    if let Some(item) = table.get_mut(segs[0]) {
        if let Some(t) = item.as_table_mut() {
            if unset_path(t, &segs[1..]) {
                table.remove(segs[0]);
            }
        }
    }
    table.is_empty()
}

fn unset(ctx: &Ctx, key: &str) -> Result<(), CliError> {
    if settings::key_type(key).is_none() {
        return Err(unknown_key_error(key));
    }
    let path = ctx.config.config_path();
    if !path.exists() {
        return Err(CliError::new(format!(
            "config key '{key}' is not set (no config file)"
        )));
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|e| CliError::new(format!("read {}: {e}", path.display())))?;
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|e| CliError::new(format!("{}: {e}", path.display())))?;
    let segs: Vec<&str> = key.split('.').collect();
    // The key must actually be present in the file.
    let mut probe = doc.as_table();
    let mut present = true;
    for seg in &segs[..segs.len() - 1] {
        match probe.get(seg).and_then(|i| i.as_table()) {
            Some(t) => probe = t,
            None => {
                present = false;
                break;
            }
        }
    }
    if !present || probe.get(segs[segs.len() - 1]).is_none() {
        return Err(CliError::new(format!("config key '{key}' is not set"))
            .hint("it already has its default value"));
    }
    unset_path(doc.as_table_mut(), &segs);
    let new_text = doc.to_string();
    validate_text(&new_text)?;
    atomic_write(&path, &new_text)?;
    if ctx.json {
        return ctx.print_json(&json!({
            "unset": key,
            "path": path.display().to_string(),
        }));
    }
    ctx.out_line(&output::success(
        &ctx.styles,
        &format!("Unset {key}  ({})", tilde(&path.display().to_string())),
    ));
    Ok(())
}

// ---- edit ----

fn edit(ctx: &Ctx) -> Result<(), CliError> {
    let path = ctx.config.config_path();
    ensure_file(&path)?;
    loop {
        super::plugin::open_editor(&path, &path)?;
        match QooConfig::load(&path) {
            Ok(_) => {
                ctx.out_line(&output::success(
                    &ctx.styles,
                    &format!("Validated {}", tilde(&path.display().to_string())),
                ));
                return Ok(());
            }
            Err(e) => {
                ctx.err_line(&format!("{} {e}", ctx.styles.paint(ctx.styles.err, "✕")));
                if !ctx.interactive {
                    return Err(CliError::new(format!(
                        "{} failed validation",
                        tilde(&path.display().to_string())
                    )));
                }
                if !prompt::confirm(ctx, "Re-open the editor?", true)? {
                    return Err(CliError::new("validation failed").hint("fix the file and re-run"));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_ctx(dir: &Path) -> Ctx {
        // A non-interactive, plain Ctx over temp dirs (no env mutation).
        let mut ctx = Ctx::new(&super::super::GlobalOpts {
            json: false,
            color: super::super::ColorChoice::Never,
            no_input: true,
        });
        ctx.config.data_dir = dir.join("data");
        ctx.config.config_dir = dir.join("config");
        ctx.quiet = true;
        ctx
    }

    #[test]
    fn set_preserves_comments_and_order() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = temp_ctx(dir.path());
        let path = ctx.config.config_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "# top comment\nlanguage = \"en\"  # inline\n\n[runtime]\n# keep me\ndefault_auto_nudge = true\n",
        )
        .unwrap();
        set(&ctx, "runtime.default_auto_nudge", "false").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# top comment"));
        assert!(text.contains("# inline"));
        assert!(text.contains("# keep me"));
        assert!(text.contains("default_auto_nudge = false"));
        // The effective value changed.
        let cfg = QooConfig::load(&path).unwrap();
        assert!(!cfg.runtime.default_auto_nudge);
    }

    #[test]
    fn set_rejects_invalid_values_and_leaves_file_intact() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = temp_ctx(dir.path());
        let path = ctx.config.config_path();
        ensure_file(&path).unwrap();
        let before = std::fs::read_to_string(&path).unwrap();
        // Bad language fails schema validation; file must be untouched.
        assert!(set(&ctx, "language", "fr").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        // Unknown adapter rejected.
        assert!(set(&ctx, "agents.nope.default_model", "m").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        // Bad bool for a bool key.
        assert!(set(&ctx, "runtime.default_auto_nudge", "maybe").is_err());
        // Unknown key.
        assert!(set(&ctx, "runtime.bogus", "1").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        assert!(!path.with_extension("toml.tmp").exists());
    }

    #[test]
    fn set_parses_typed_values() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = temp_ctx(dir.path());
        set(&ctx, "runtime.nudge_max_attempts", "7").unwrap();
        set(&ctx, "agents.agy.default_extra_args", "--a,--b").unwrap();
        set(&ctx, "agents.agy.default_model", "gemini-x").unwrap();
        set(&ctx, "restore.auto_restart_slots", "yes").unwrap();
        let cfg = QooConfig::load(&ctx.config.config_path()).unwrap();
        assert_eq!(cfg.runtime.nudge_max_attempts, 7);
        assert_eq!(cfg.agents["agy"].default_extra_args, vec!["--a", "--b"]);
        assert_eq!(cfg.agents["agy"].default_model, "gemini-x");
        assert!(cfg.restore.auto_restart_slots);
        // TOML-literal array form.
        set(&ctx, "agents.agy.default_extra_args", "[\"--c\"]").unwrap();
        let cfg = QooConfig::load(&ctx.config.config_path()).unwrap();
        assert_eq!(cfg.agents["agy"].default_extra_args, vec!["--c"]);
    }

    #[test]
    fn unset_restores_defaults_and_removes_empty_tables() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = temp_ctx(dir.path());
        set(&ctx, "agents.agy.default_model", "m1").unwrap();
        let path = ctx.config.config_path();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[agents.agy]"));
        unset(&ctx, "agents.agy.default_model").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        // The now-empty [agents.agy] table is gone.
        assert!(!text.contains("[agents.agy]"));
        let cfg = QooConfig::load(&path).unwrap();
        assert_eq!(
            cfg.get("agents.agy.default_model").unwrap().as_str(),
            Some("")
        );
        // Unsetting an absent key errors.
        assert!(unset(&ctx, "agents.agy.default_model").is_err());
        assert!(unset(&ctx, "runtime.bogus").is_err());
    }
}

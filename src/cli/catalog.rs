//! `qoo crew` / `qoo role`: tables, pretty show, editor re-edit loops,
//! scaffolds (`new`), guarded deletes (`rm`) and a per-file validate report.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::catalog::{self, Catalog, CrewDef, RoleDef};

use super::context::Ctx;
use super::error::CliError;
use super::output::{self, tilde, wrap_indent};
use super::resolve::suggest;
use super::{prompt, CatalogCmd};

pub fn run(ctx: &Ctx, is_crew: bool, cmd: CatalogCmd) -> Result<(), CliError> {
    match cmd {
        CatalogCmd::List => list(ctx, is_crew),
        CatalogCmd::Show { slug, toml } => show(ctx, is_crew, slug.as_deref(), toml),
        CatalogCmd::Edit { slug } => edit(ctx, is_crew, slug.as_deref()),
        CatalogCmd::New { slug, from } => new(ctx, is_crew, &slug, from.as_deref()),
        CatalogCmd::Rm { slug, force, yes } => rm(ctx, is_crew, &slug, force, yes),
        CatalogCmd::Validate { slug } => validate(ctx, is_crew, slug.as_deref()),
    }
}

fn kind(is_crew: bool) -> &'static str {
    if is_crew {
        "crew"
    } else {
        "role"
    }
}

fn validate_slug(slug: &str) -> Result<(), CliError> {
    if slug.is_empty()
        || slug.len() > 64
        || slug.contains('/')
        || slug.contains('\\')
        || slug.contains("..")
        || !slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(CliError::new(format!("invalid slug '{slug}'"))
            .hint("use 1-64 characters of [a-zA-Z0-9_-]"));
    }
    Ok(())
}

fn path_for(ctx: &Ctx, is_crew: bool, slug: &str) -> Result<PathBuf, CliError> {
    validate_slug(slug)?;
    Ok(if is_crew {
        Catalog::crew_path(&ctx.config, slug)
    } else {
        Catalog::role_path(&ctx.config, slug)
    })
}

/// Crew slugs on disk whose slots reference `role_slug`. Tolerates broken
/// role or crew files so `qoo role rm` can still delete a malformed role.
fn crews_referencing_role(ctx: &Ctx, role_slug: &str) -> Vec<String> {
    let dir = ctx.config.crews_dir();
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.extension().and_then(|s| s.to_str()) != Some("toml") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&p) else {
            continue;
        };
        let Ok(crew) = toml::from_str::<CrewDef>(&text) else {
            continue;
        };
        if crew.slots.iter().any(|s| s.role == role_slug) {
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                out.push(stem.to_string());
            }
        }
    }
    out.sort();
    out
}

fn seed(ctx: &Ctx) -> Result<(), CliError> {
    let seeded = Catalog::seed_if_empty(&ctx.config)?;
    if !seeded.is_empty() {
        ctx.err_line(&format!(
            "qoo: seeded {} bundled preset files",
            seeded.len()
        ));
    }
    Ok(())
}

fn load(ctx: &Ctx) -> Result<Catalog, CliError> {
    seed(ctx)?;
    Ok(Catalog::load(&ctx.config)?)
}

/// Slugs present on disk (no parsing — works with broken files).
fn file_slugs(ctx: &Ctx, is_crew: bool) -> Vec<String> {
    let dir = if is_crew {
        ctx.config.crews_dir()
    } else {
        ctx.config.roles_dir()
    };
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| {
                    let p = e.path();
                    (p.extension().and_then(|s| s.to_str()) == Some("toml")).then(|| {
                        p.file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("")
                            .to_string()
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

fn missing_error(kind: &str, slug: &str, available: &[String]) -> CliError {
    let mut err = CliError::new(format!("{kind} '{slug}' does not exist"));
    if let Some(s) = suggest(slug, available) {
        err = err.hint(format!("did you mean '{s}'?"));
    }
    err.hint(format!("list {kind}s with `qoo {kind} list`"))
}

fn pick_slug(
    ctx: &Ctx,
    kind: &str,
    available: &[String],
    action: &str,
) -> Result<String, CliError> {
    if available.is_empty() {
        return Err(CliError::new(format!("no {kind}s defined"))
            .hint(format!("create one with `qoo {kind} new <slug>`")));
    }
    if ctx.interactive {
        let i = prompt::select(ctx, &format!("Select a {kind} to {action}"), available)?;
        Ok(available[i].clone())
    } else {
        Err(CliError::new(format!("no {kind} slug given"))
            .hint(format!("{kind}s: {}", available.join(", "))))
    }
}

fn dash(s: &str) -> &str {
    if s.trim().is_empty() {
        "-"
    } else {
        s
    }
}

// ---- list ----

fn list(ctx: &Ctx, is_crew: bool) -> Result<(), CliError> {
    let cat = load(ctx)?;
    let width = output::term_width();
    if is_crew {
        if ctx.json {
            let rows: Vec<Value> = cat
                .crews
                .iter()
                .map(|(slug, c)| {
                    json!({"slug": slug, "name": c.name, "description": c.description, "slots": c.slots.len()})
                })
                .collect();
            return ctx.print_json(&Value::Array(rows));
        }
        if cat.crews.is_empty() {
            ctx.out_line("No crews defined. Create one with `qoo crew new <slug>`.");
            return Ok(());
        }
        let mut t = output::table(
            &["SLUG", "NAME", "SLOTS", "DESCRIPTION"],
            width,
            &ctx.styles,
        );
        for (slug, c) in &cat.crews {
            let slots = c
                .slots
                .iter()
                .map(|s| format!("{}{}", s.name, if s.lead { "★" } else { "" }))
                .collect::<Vec<_>>()
                .join(", ");
            t.add_row([slug.as_str(), &c.name, &slots, &c.description]);
        }
        ctx.out_line(&t.to_string());
    } else {
        if ctx.json {
            let rows: Vec<Value> = cat
                .roles
                .iter()
                .map(|(slug, r)| {
                    json!({"slug": slug, "name": r.name, "adapter": r.adapter, "model": r.model, "effort": r.effort, "description": r.description})
                })
                .collect();
            return ctx.print_json(&Value::Array(rows));
        }
        if cat.roles.is_empty() {
            ctx.out_line("No roles defined. Create one with `qoo role new <slug>`.");
            return Ok(());
        }
        let mut t = output::table(
            &["SLUG", "NAME", "ADAPTER", "MODEL", "EFFORT", "DESCRIPTION"],
            width,
            &ctx.styles,
        );
        for (slug, r) in &cat.roles {
            t.add_row([
                slug.as_str(),
                &r.name,
                &r.adapter,
                dash(&r.model),
                dash(&r.effort),
                &r.description,
            ]);
        }
        ctx.out_line(&t.to_string());
    }
    Ok(())
}

// ---- show ----

fn show(ctx: &Ctx, is_crew: bool, slug: Option<&str>, raw_toml: bool) -> Result<(), CliError> {
    if raw_toml {
        seed(ctx)?;
        let available = file_slugs(ctx, is_crew);
        let slug = match slug {
            Some(s) => s.to_string(),
            None => pick_slug(ctx, kind(is_crew), &available, "show")?,
        };
        let path = path_for(ctx, is_crew, &slug)?;
        if !path.exists() {
            return Err(missing_error(kind(is_crew), &slug, &available));
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|e| CliError::new(format!("read {}: {e}", path.display())))?;
        ctx.out_line(text.trim_end());
        return Ok(());
    }
    let cat = load(ctx)?;
    let available: Vec<String> = if is_crew {
        cat.crews.keys().cloned().collect()
    } else {
        cat.roles.keys().cloned().collect()
    };
    let slug = match slug {
        Some(s) => s.to_string(),
        None => pick_slug(ctx, kind(is_crew), &available, "show")?,
    };
    validate_slug(&slug)?;
    let width = output::term_width() as usize;
    if is_crew {
        let def = cat
            .crew(&slug)
            .map_err(|_| missing_error(kind(is_crew), &slug, &available))?;
        if ctx.json {
            return ctx
                .print_json(&serde_json::to_value(def).map_err(|e| CliError::new(e.to_string()))?);
        }
        let mut out = format!(
            "{}  ({})",
            ctx.styles.paint(ctx.styles.bold, &def.name),
            slug
        );
        if !def.description.is_empty() {
            out.push_str(&format!("\n{}", def.description));
        }
        if !def.conventions.is_empty() {
            out.push_str(&format!(
                "\n\nConventions\n{}",
                wrap_indent(&def.conventions, 2, width)
            ));
        }
        let mut t = output::table(
            &[
                "SLOT", "ROLE", "LEAD", "WORKTREE", "ADAPTER", "MODEL", "EFFORT",
            ],
            output::term_width(),
            &ctx.styles,
        );
        for s in &def.slots {
            t.add_row([
                s.name.as_str(),
                s.role.as_str(),
                if s.lead { "★" } else { "" },
                if s.worktree { "yes" } else { "no" },
                dash(&s.adapter),
                dash(&s.model),
                dash(&s.effort),
            ]);
        }
        out.push_str("\n\n");
        for line in t.to_string().lines() {
            out.push_str(&format!("  {line}\n"));
        }
        ctx.out_line(out.trim_end());
    } else {
        let def = cat
            .role(&slug)
            .map_err(|_| missing_error(kind(is_crew), &slug, &available))?;
        if ctx.json {
            return ctx
                .print_json(&serde_json::to_value(def).map_err(|e| CliError::new(e.to_string()))?);
        }
        let mut out = format!(
            "{}  ({})",
            ctx.styles.paint(ctx.styles.bold, &def.name),
            slug
        );
        if !def.description.is_empty() {
            out.push_str(&format!("\n{}", def.description));
        }
        out.push_str(&format!(
            "\n\nAdapter     {}\nModel       {}\nEffort      {}\nExtra args  {}",
            def.adapter,
            dash(&def.model),
            dash(&def.effort),
            if def.extra_args.is_empty() {
                "-".to_string()
            } else {
                def.extra_args.join(" ")
            }
        ));
        if !def.system_prompt.is_empty() {
            out.push_str(&format!(
                "\n\nSystem prompt\n{}",
                wrap_indent(&def.system_prompt, 2, width)
            ));
        }
        ctx.out_line(&out);
    }
    Ok(())
}

// ---- edit / new ----

fn validate_one(ctx: &Ctx, path: &Path) -> Result<(), String> {
    catalog::validate_files(&ctx.config)
        .into_iter()
        .find(|r| r.path == path)
        .map(|r| r.result)
        .unwrap_or_else(|| Err("file no longer exists".into()))
}

/// Open `$EDITOR`, validate, and offer to re-open on failure. In
/// non-interactive mode a validation failure exits 1 immediately.
fn edit_loop(
    ctx: &Ctx,
    path: &Path,
    validate: impl Fn() -> Result<(), String>,
) -> Result<(), CliError> {
    let config_path = ctx.config.config_path();
    loop {
        super::plugin::open_editor(&config_path, path)?;
        match validate() {
            Ok(()) => return Ok(()),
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

fn edit(ctx: &Ctx, is_crew: bool, slug: Option<&str>) -> Result<(), CliError> {
    seed(ctx)?;
    let available = file_slugs(ctx, is_crew);
    let slug = match slug {
        Some(s) => s.to_string(),
        None => pick_slug(ctx, kind(is_crew), &available, "edit")?,
    };
    let path = path_for(ctx, is_crew, &slug)?;
    if !path.exists() {
        let err = missing_error(kind(is_crew), &slug, &available);
        if ctx.interactive {
            err.render(ctx);
            if prompt::confirm(ctx, &format!("Create {} '{slug}'?", kind(is_crew)), true)? {
                return new(ctx, is_crew, &slug, None);
            }
            return Err(CliError::cancelled());
        }
        return Err(err.hint(format!("create it with `qoo {} new {slug}`", kind(is_crew))));
    }
    edit_loop(ctx, &path, || validate_one(ctx, &path))?;
    ctx.out_line(&output::success(
        &ctx.styles,
        &format!("Validated {}", tilde(&path.display().to_string())),
    ));
    Ok(())
}

fn new(ctx: &Ctx, is_crew: bool, slug_raw: &str, from: Option<&str>) -> Result<(), CliError> {
    seed(ctx)?;
    let slug = catalog::slugify(slug_raw);
    let k = kind(is_crew);
    let path = path_for(ctx, is_crew, &slug)?;
    if path.exists() {
        return Err(CliError::new(format!("{k} '{slug}' already exists"))
            .hint(format!("edit it with `qoo {k} edit {slug}`")));
    }
    let content = match from {
        Some(f) => {
            let src = path_for(ctx, is_crew, f)?;
            if !src.exists() {
                return Err(missing_error(k, f, &file_slugs(ctx, is_crew)));
            }
            let text = std::fs::read_to_string(&src)
                .map_err(|e| CliError::new(format!("read {}: {e}", src.display())))?;
            if is_crew {
                let mut def: CrewDef = toml::from_str(&text)
                    .map_err(|e| CliError::new(format!("{}: {e}", src.display())))?;
                def.name = slug.clone();
                toml::to_string_pretty(&def).map_err(|e| CliError::new(e.to_string()))?
            } else {
                let mut def: RoleDef = toml::from_str(&text)
                    .map_err(|e| CliError::new(format!("{}: {e}", src.display())))?;
                def.name = slug.clone();
                toml::to_string_pretty(&def).map_err(|e| CliError::new(e.to_string()))?
            }
        }
        None => {
            if is_crew {
                catalog::scaffold_crew(&slug)
            } else {
                catalog::scaffold_role(&slug)
            }
        }
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| CliError::new(format!("create dir: {e}")))?;
    }
    std::fs::write(&path, content)
        .map_err(|e| CliError::new(format!("write {}: {e}", path.display())))?;
    let result = edit_loop(ctx, &path, || validate_one(ctx, &path));
    if result.is_err() {
        // On abort with an invalid file, offer to delete the leftover.
        if ctx.interactive && validate_one(ctx, &path).is_err() {
            let delete = prompt::confirm(
                ctx,
                &format!(
                    "Delete the invalid file {}?",
                    tilde(&path.display().to_string())
                ),
                true,
            )
            .unwrap_or(false);
            if delete {
                let _ = std::fs::remove_file(&path);
            }
        }
        return result;
    }
    ctx.out_line(&output::success(
        &ctx.styles,
        &format!(
            "Created {k} '{slug}' ({})",
            tilde(&path.display().to_string())
        ),
    ));
    Ok(())
}

// ---- rm ----

fn rm(ctx: &Ctx, is_crew: bool, slug: &str, force: bool, yes: bool) -> Result<(), CliError> {
    let k = kind(is_crew);
    let path = path_for(ctx, is_crew, slug)?;
    if !path.exists() {
        return Err(missing_error(k, slug, &file_slugs(ctx, is_crew)));
    }
    if !is_crew && !force {
        let refs = crews_referencing_role(ctx, slug);
        if !refs.is_empty() {
            return Err(CliError::new(format!(
                "role '{slug}' is referenced by crews: {}",
                refs.join(", ")
            ))
            .hint("pass --force to delete anyway"));
        }
    }
    prompt::confirm_yes(
        ctx,
        yes,
        &format!(
            "Delete {k} '{slug}' ({})?",
            tilde(&path.display().to_string())
        ),
    )?;
    std::fs::remove_file(&path)
        .map_err(|e| CliError::new(format!("delete {}: {e}", path.display())))?;
    if ctx.json {
        return ctx.print_json(&json!({"deleted": slug, "kind": k}));
    }
    ctx.out_line(&output::success(
        &ctx.styles,
        &format!("Deleted {k} '{slug}'"),
    ));
    Ok(())
}

// ---- validate ----

fn validate(ctx: &Ctx, is_crew: bool, slug: Option<&str>) -> Result<(), CliError> {
    seed(ctx)?;
    let k = kind(is_crew);
    let mut reports = catalog::validate_files(&ctx.config);
    reports.retain(|r| r.kind == k);
    if let Some(slug) = slug {
        reports.retain(|r| r.slug == slug);
        if reports.is_empty() {
            return Err(missing_error(k, slug, &file_slugs(ctx, is_crew)));
        }
    }
    if ctx.json {
        let rows: Vec<Value> = reports
            .iter()
            .map(|r| {
                json!({
                    "path": r.path.display().to_string(),
                    "kind": r.kind,
                    "slug": r.slug,
                    "ok": r.result.is_ok(),
                    "error": r.result.as_ref().err(),
                })
            })
            .collect();
        ctx.print_json(&Value::Array(rows))?;
    } else {
        for r in &reports {
            match &r.result {
                Ok(()) => ctx.out_line(&output::success(
                    &ctx.styles,
                    &format!("{} ({})", r.slug, r.kind),
                )),
                Err(e) => ctx.out_line(&format!(
                    "{} {}: {e}",
                    ctx.styles.paint(ctx.styles.err, "✕"),
                    r.slug
                )),
            }
        }
        let ok = reports.iter().filter(|r| r.result.is_ok()).count();
        let bad = reports.len() - ok;
        ctx.out_line(&format!("{ok} ok · {bad} failing"));
    }
    if reports.iter().any(|r| r.result.is_err()) {
        return Err(CliError::batch_failed());
    }
    Ok(())
}

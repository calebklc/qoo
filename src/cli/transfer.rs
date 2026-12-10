//! `qoo export` / `qoo import`: bundle JSON unchanged on stdout; file output
//! gets overwrite protection and a counts summary; import gets a summary
//! table and `--dry-run`.

use std::path::PathBuf;

use crate::db::Db;

use super::context::Ctx;
use super::error::CliError;
use super::output::{self, tilde};
use super::prompt;
use super::render;

pub fn export(
    ctx: &Ctx,
    with_missions: bool,
    output_path: Option<PathBuf>,
    force: bool,
) -> Result<(), CliError> {
    let db = Db::open(&ctx.config.db_path())?;
    let bundle = crate::export::export(&ctx.config, &db, with_missions)?;
    let text = serde_json::to_string_pretty(&crate::export::bundle_to_json(&bundle)?)
        .map_err(|e| CliError::new(e.to_string()))?;
    let Some(path) = output_path else {
        // Without -o the JSON bundle IS the data format: stdout, unchanged.
        ctx.out_line(&text);
        return Ok(());
    };
    if path.exists() && !force {
        if ctx.interactive {
            if !prompt::confirm(
                ctx,
                &format!("Overwrite {}?", tilde(&path.display().to_string())),
                false,
            )? {
                return Err(CliError::cancelled());
            }
        } else {
            return Err(CliError::new(format!(
                "{} already exists",
                tilde(&path.display().to_string())
            ))
            .hint("pass --force to overwrite"));
        }
    }
    std::fs::write(&path, text)
        .map_err(|e| CliError::new(format!("write {}: {e}", path.display())))?;
    if ctx.json {
        return ctx.print_json(&serde_json::json!({
            "path": path.display().to_string(),
            "roles": bundle.roles.len(),
            "crews": bundle.crews.len(),
            "missions": bundle.missions.len(),
        }));
    }
    let missions = if with_missions {
        format!(", {} missions", bundle.missions.len())
    } else {
        String::new()
    };
    ctx.out_line(&output::success(
        &ctx.styles,
        &format!(
            "Exported {} roles, {} crews, config{missions} → {}",
            bundle.roles.len(),
            bundle.crews.len(),
            tilde(&path.display().to_string())
        ),
    ));
    Ok(())
}

pub fn import(ctx: &Ctx, file: PathBuf, overwrite: bool, dry_run: bool) -> Result<(), CliError> {
    let text = std::fs::read_to_string(&file)
        .map_err(|e| CliError::new(format!("read {}: {e}", file.display())))?;
    let bundle = crate::export::parse_bundle(&text)?;
    let db = Db::open(&ctx.config.db_path())?;
    let report = crate::export::import(&ctx.config, &db, &bundle, overwrite, dry_run)?;
    if ctx.json {
        return ctx
            .print_json(&serde_json::to_value(&report).map_err(|e| CliError::new(e.to_string()))?);
    }
    ctx.out_line(&render::import_report(&report, &ctx.styles, dry_run));
    let skipped = report.roles_skipped + report.crews_skipped + report.missions_skipped;
    if skipped > 0 && !overwrite {
        ctx.err_line(&output::hint(
            &ctx.styles,
            &format!("re-run with --overwrite to replace {skipped} skipped entries"),
        ));
    }
    Ok(())
}

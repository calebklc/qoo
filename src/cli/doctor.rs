//! `qoo doctor`: sectioned ✔/✕ report, `--fix` (TUI fixes after confirm),
//! `--strict` (exit 1 on any failure), `--json` (legacy report).

use crate::doctor::{self, Fix};

use super::context::Ctx;
use super::error::CliError;
use super::output;
use super::render;

pub fn run(ctx: &Ctx, fix: bool, strict: bool, yes: bool) -> Result<(), CliError> {
    let state = super::build_state(&ctx.config)?;
    let collect_raw = |state: &crate::mission::AppState| {
        let agents = state
            .rt()
            .block_on(crate::adapters::run_doctor(&state.config));
        let herdr = crate::adapters::run_herdr_doctor(&crate::herdr::Herdr::from_env());
        (agents, herdr)
    };
    let (mut agents, mut herdr) = collect_raw(&state);
    let mut checks = doctor::from_parts(&agents, &herdr);
    if fix {
        let fixable: Vec<Fix> = checks.iter().filter_map(|c| c.fix.clone()).collect();
        if fixable.is_empty() {
            if !ctx.json {
                ctx.out_line("Nothing to fix.");
            }
        } else {
            if !ctx.json {
                for f in &fixable {
                    ctx.out_line(&format!("  • {}", doctor::fix_label(f)));
                }
            }
            super::prompt::confirm_yes(
                ctx,
                yes,
                &format!(
                    "Apply {} fix{}?",
                    fixable.len(),
                    if fixable.len() == 1 { "" } else { "es" }
                ),
            )?;
            for f in &fixable {
                match doctor::apply(f) {
                    Ok(msg) => {
                        if ctx.json {
                            ctx.err_line(&output::success(&ctx.styles, &msg));
                        } else {
                            ctx.out_line(&output::success(&ctx.styles, &msg));
                        }
                    }
                    Err(e) => ctx.err_line(&format!(
                        "{} fix failed: {e}",
                        ctx.styles.paint(ctx.styles.err, "✕")
                    )),
                }
            }
            (agents, herdr) = collect_raw(&state);
            checks = doctor::from_parts(&agents, &herdr);
        }
    }
    if ctx.json {
        // Legacy shape: the raw adapter/herdr reports.
        ctx.print_json(&serde_json::json!({
            "agents": agents,
            "herdr": herdr,
        }))?;
    } else {
        ctx.out_line(&render::doctor(&checks, &ctx.styles));
    }
    if strict && checks.iter().any(|c| !c.ok) {
        return Err(CliError::batch_failed());
    }
    Ok(())
}

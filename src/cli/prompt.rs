//! Interactive prompts (dialoguer, rendered on stderr). Every wrapper
//! refuses to prompt when `ctx.interactive` is false (D5): callers turn the
//! refusal into a candidates list or require `--yes`.

use dialoguer::console::Term;
use dialoguer::theme::{ColorfulTheme, SimpleTheme, Theme};
use dialoguer::{Confirm, FuzzySelect, MultiSelect};

use super::context::Ctx;
use super::error::CliError;

fn theme(ctx: &Ctx) -> Box<dyn Theme> {
    if ctx.styles.enabled {
        Box::new(ColorfulTheme::default())
    } else {
        Box::new(SimpleTheme)
    }
}

fn map_err(e: dialoguer::Error) -> CliError {
    match &e {
        dialoguer::Error::IO(io) if io.kind() == std::io::ErrorKind::Interrupted => {
            CliError::cancelled()
        }
        _ => CliError::new(e.to_string()),
    }
}

/// Yes/no confirmation. Non-interactive mode refuses (destructive callers
/// check `--yes` before asking).
pub fn confirm(ctx: &Ctx, question: &str, default: bool) -> Result<bool, CliError> {
    if !ctx.interactive {
        return Err(CliError::needs_yes(question));
    }
    Confirm::with_theme(theme(ctx).as_ref())
        .with_prompt(question)
        .default(default)
        .interact_on(&Term::stderr())
        .map_err(map_err)
}

/// Fuzzy single-select. Returns the chosen index; Esc/Ctrl+C → exit 130.
pub fn select(ctx: &Ctx, prompt: &str, items: &[String]) -> Result<usize, CliError> {
    if !ctx.interactive {
        return Err(
            CliError::new(format!("{prompt} — cannot prompt in non-interactive mode"))
                .hint("pass an explicit argument"),
        );
    }
    match FuzzySelect::with_theme(theme(ctx).as_ref())
        .with_prompt(prompt)
        .items(items)
        .default(0)
        .interact_on_opt(&Term::stderr())
        .map_err(map_err)?
    {
        Some(i) => Ok(i),
        None => Err(CliError::cancelled()),
    }
}

/// Fuzzy multi-select with pre-selected defaults. Esc/Ctrl+C → exit 130.
pub fn multi_select(
    ctx: &Ctx,
    prompt: &str,
    items: &[String],
    defaults: &[bool],
) -> Result<Vec<usize>, CliError> {
    if !ctx.interactive {
        return Err(
            CliError::new(format!("{prompt} — cannot prompt in non-interactive mode"))
                .hint("pass explicit arguments or --all"),
        );
    }
    match MultiSelect::with_theme(theme(ctx).as_ref())
        .with_prompt(prompt)
        .items(items)
        .defaults(defaults)
        .interact_on_opt(&Term::stderr())
        .map_err(map_err)?
    {
        Some(v) => Ok(v),
        None => Err(CliError::cancelled()),
    }
}

/// Confirm a destructive action: `--yes` skips the prompt; a "no" answer or
/// Esc cancels (exit 130); non-interactive mode refuses without `--yes`.
pub fn confirm_yes(ctx: &Ctx, yes: bool, question: &str) -> Result<(), CliError> {
    if yes {
        return Ok(());
    }
    if confirm(ctx, question, false)? {
        Ok(())
    } else {
        Err(CliError::cancelled())
    }
}

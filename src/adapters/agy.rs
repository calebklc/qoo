use super::LaunchOptions;
use crate::error::AppResult;

/// `agy` — Antigravity CLI. Interactive TUI has no system-prompt flag:
/// the mission briefing file + an initial auto-nudge carry the instructions.
pub fn args(opts: &LaunchOptions<'_>) -> AppResult<Vec<String>> {
    let mut args = Vec::new();
    let effort = opts.effort.map(str::trim).filter(|s| !s.is_empty());
    if let Some(model) = opts.model.map(str::trim).filter(|s| !s.is_empty()) {
        // agy rejects `--model <base>-<tier>` combined with a different
        // `--effort`; strip the variant suffix when an effort is given.
        let effective_model = if effort.is_some() {
            super::models::strip_agy_effort_suffix(model)
        } else {
            model
        };
        args.push("--model".into());
        args.push(effective_model.to_string());
    }
    if let Some(effort) = effort {
        args.push("--effort".into());
        args.push(effort.to_string());
    }
    args.extend(opts.extra_args.iter().cloned());
    Ok(args)
}

/// Initial prompt nudged into the TUI once `agent start` reports readiness.
pub fn initial_nudge(briefing_file: &str) -> String {
    format!(
        "Read {briefing_file} for your mission role and instructions, then call mission_get_context."
    )
}

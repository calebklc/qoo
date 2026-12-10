use super::LaunchOptions;
use crate::error::AppResult;

/// `omp` — oh-my-pi coding agent.
/// Supports `--append-system-prompt` and `--model`; MCP servers are inherited
/// from `~/.omp/agent/mcp.json` plus the QOO_* environment.
pub fn args(opts: &LaunchOptions<'_>) -> AppResult<Vec<String>> {
    let mut args = Vec::new();
    if !opts.system_prompt.is_empty() {
        args.push("--append-system-prompt".into());
        args.push(opts.system_prompt.to_string());
    }
    if let Some(model) = opts.model {
        if !model.is_empty() {
            args.push("--model".into());
            args.push(model.to_string());
        }
    }
    if let Some(effort) = opts.effort.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--thinking".into());
        args.push(effort.to_string());
    }
    args.extend(opts.extra_args.iter().cloned());
    Ok(args)
}

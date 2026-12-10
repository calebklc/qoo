use super::LaunchOptions;
use crate::error::AppResult;

/// `qwen` — qwen-code CLI. Like omp it accepts `--append-system-prompt` and
/// `--model`; MCP servers are passed explicitly via a per-slot config file.
/// The reasoning effort travels through a generated system-settings file
/// (`QWEN_CODE_SYSTEM_SETTINGS_PATH` pane env).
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
    if let Some(path) = &opts.mcp_config_path {
        args.push("--mcp-config".into());
        args.push(path.display().to_string());
    }
    args.extend(opts.extra_args.iter().cloned());
    Ok(args)
}

/// Pane-level env additions for qwen-code.
pub fn env(opts: &LaunchOptions<'_>) -> Vec<(String, String)> {
    let mut env = Vec::new();
    if let Some(path) = &opts.qwen_settings_path {
        env.push((
            "QWEN_CODE_SYSTEM_SETTINGS_PATH".into(),
            path.display().to_string(),
        ));
    }
    env
}

use super::{Launch, LaunchOptions, LaunchPlan};
use crate::error::{AppError, AppResult};

/// `shell` — interactive login shell; `custom` — user command in extra_args[0].
pub fn build(opts: &LaunchOptions<'_>) -> AppResult<Launch> {
    match opts.adapter {
        "shell" => {
            let shell = opts
                .shell_override
                .map(str::to_string)
                .filter(|s| !s.trim().is_empty())
                .or_else(|| std::env::var("SHELL").ok())
                .unwrap_or_else(|| "/bin/bash".into());
            if opts.shell_override.is_some() {
                Ok(Launch {
                    plan: LaunchPlan::PaneRun {
                        command_line: shell_words::join([shell.as_str(), "-l"]),
                    },
                    env: Vec::new(),
                })
            } else {
                // The pane already runs the user's login shell.
                Ok(Launch {
                    plan: LaunchPlan::ShellOnly,
                    env: Vec::new(),
                })
            }
        }
        "custom" => {
            if opts.extra_args.is_empty() {
                return Err(AppError::BadRequest(
                    "custom adapter requires the command in extra_args[0]".into(),
                ));
            }
            Ok(Launch {
                plan: LaunchPlan::PaneRun {
                    command_line: shell_words::join(opts.extra_args.iter().map(String::as_str)),
                },
                env: Vec::new(),
            })
        }
        other => Err(AppError::BadRequest(format!(
            "not a generic adapter: {other}"
        ))),
    }
}

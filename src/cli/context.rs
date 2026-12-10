//! Process context: config, output mode, interactivity and the herdr env
//! scope. Built once per invocation — after the cheap hook/mcp-stdio
//! dispatch, never before it.

use std::io::IsTerminal;

use crate::config::AppConfig;
use crate::db::Db;

use super::output::Styles;
use super::{ColorChoice, GlobalOpts};

/// herdr / qoo identity environment, captured once.
#[derive(Debug, Clone, Default)]
pub struct EnvScope {
    /// `HERDR_SOCKET_PATH`
    pub socket: Option<String>,
    /// `HERDR_WORKSPACE_ID`
    pub workspace: Option<String>,
    /// `HERDR_PANE_ID`
    pub pane: Option<String>,
    /// `QOO_MISSION_ID`
    pub env_mission: Option<String>,
    /// `QOO_TOKEN` (per-slot MCP bearer secret)
    pub token: Option<String>,
    /// `QOO_SLOT_NAME`
    pub slot_name: Option<String>,
    /// A slot identity is present: token set, or the pane resolves to a qoo
    /// slot of this socket. Prompts and colors are disabled inside slots.
    pub in_slot: bool,
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|s| !s.is_empty())
}

impl EnvScope {
    pub fn from_env() -> Self {
        Self::from_env_with(&AppConfig::from_env())
    }

    pub fn from_env_with(config: &AppConfig) -> Self {
        let mut s = Self {
            socket: env_nonempty("HERDR_SOCKET_PATH"),
            workspace: env_nonempty("HERDR_WORKSPACE_ID"),
            pane: env_nonempty("HERDR_PANE_ID"),
            env_mission: env_nonempty("QOO_MISSION_ID"),
            token: env_nonempty("QOO_TOKEN"),
            slot_name: env_nonempty("QOO_SLOT_NAME"),
            in_slot: false,
        };
        s.in_slot = s.token.is_some();
        if !s.in_slot {
            if let (Some(socket), Some(pane)) = (&s.socket, &s.pane) {
                // Cheap read-only probe; a missing DB simply means no slot.
                if let Ok(db) = Db::open_readonly(&config.db_path()) {
                    s.in_slot = db.slot_by_pane(socket, pane).is_some();
                }
            }
        }
        s
    }
}

pub struct Ctx {
    pub config: AppConfig,
    pub json: bool,
    pub styles: Styles,
    /// D5: prompts only when a human is plausibly at the terminal.
    pub interactive: bool,
    pub scope: EnvScope,
    out_stream_choice: anstream::ColorChoice,
    err_stream_choice: anstream::ColorChoice,
    #[cfg(test)]
    pub(crate) quiet: bool,
}

impl Ctx {
    pub fn new(global: &GlobalOpts) -> Self {
        let config = AppConfig::from_env();
        let scope = EnvScope::from_env_with(&config);
        let stdout_tty = std::io::stdout().is_terminal();
        let stderr_tty = std::io::stderr().is_terminal();
        let no_color = std::env::var_os("NO_COLOR").is_some();
        let color_enabled = match global.color {
            ColorChoice::Always => true,
            ColorChoice::Never => false,
            ColorChoice::Auto => stdout_tty && !no_color && !scope.in_slot && !global.json,
        };
        let err_color_enabled = match global.color {
            ColorChoice::Always => true,
            ColorChoice::Never => false,
            ColorChoice::Auto => stderr_tty && !no_color && !scope.in_slot && !global.json,
        };
        let styles = if color_enabled {
            Styles::colored()
        } else {
            Styles::plain()
        };
        let interactive = !global.json
            && !global.no_input
            && std::io::stdin().is_terminal()
            && stderr_tty
            && std::env::var_os("CI").is_none()
            && !scope.in_slot;
        // Styles already encode the final stdout color decision; stderr
        // strips ANSI independently when redirected (e.g. `2>err.log`).
        let out_stream_choice = if color_enabled {
            anstream::ColorChoice::Always
        } else {
            anstream::ColorChoice::Never
        };
        let err_stream_choice = if err_color_enabled {
            anstream::ColorChoice::Always
        } else {
            anstream::ColorChoice::Never
        };
        Self {
            config,
            json: global.json,
            styles,
            interactive,
            scope,
            out_stream_choice,
            err_stream_choice,
            #[cfg(test)]
            quiet: false,
        }
    }

    /// One line to stdout (data / result lines).
    pub fn out_line(&self, s: &str) {
        #[cfg(test)]
        if self.quiet {
            return;
        }
        use std::io::Write;
        let mut stream = anstream::AutoStream::new(std::io::stdout(), self.out_stream_choice);
        let _ = writeln!(stream, "{s}");
    }

    /// One line to stderr (prompts, progress, warnings, hints).
    pub fn err_line(&self, s: &str) {
        #[cfg(test)]
        if self.quiet {
            return;
        }
        use std::io::Write;
        let mut stream = anstream::AutoStream::new(std::io::stderr(), self.err_stream_choice);
        let _ = writeln!(stream, "{s}");
    }

    /// Pretty-print a JSON value to stdout (legacy `--json` output).
    pub fn print_json(&self, v: &serde_json::Value) -> Result<(), super::error::CliError> {
        let text = serde_json::to_string_pretty(v)
            .map_err(|e| super::error::CliError::new(e.to_string()))?;
        self.out_line(&text);
        Ok(())
    }
}

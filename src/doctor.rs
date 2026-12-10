//! Shared doctor checks and fixes for the TUI popup and the CLI. The check
//! aggregation and fix actions live here so both surfaces stay identical.

use crate::adapters::{self, DoctorCheck, HerdrCheck};
use crate::herdr::Herdr;
use crate::mission::AppState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fix {
    SetupMcp(String),
    InstallIntegration(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Agents,
    Herdr,
}

#[derive(Debug, Clone)]
pub struct Check {
    pub group: Group,
    pub title: String,
    pub ok: bool,
    pub detail: String,
    pub fix: Option<Fix>,
}

/// Build the display checks from the raw adapter/herdr reports (the CLI also
/// serializes the raw reports for `--json`).
pub fn from_parts(agent_checks: &[DoctorCheck], herdr_checks: &[HerdrCheck]) -> Vec<Check> {
    let mut out = Vec::new();
    for c in agent_checks {
        let ok = c.found
            && (c.mcp_status == "configured" || c.mcp_status == "auto" || c.mcp_status == "n/a");
        let fix = if c.mcp_status == "missing" && (c.id == "oh-my-pi" || c.id == "agy") {
            Some(Fix::SetupMcp(c.id.clone()))
        } else {
            None
        };
        out.push(Check {
            group: Group::Agents,
            title: format!("{} ({})", c.id, c.binary),
            ok,
            detail: format!(
                "{} · MCP: {}{}",
                c.version.clone().unwrap_or_else(|| "not found".into()),
                c.mcp_status,
                if c.mcp_note.is_empty() {
                    String::new()
                } else {
                    format!(" — {}", c.mcp_note)
                }
            ),
            fix,
        });
    }
    for c in herdr_checks {
        let fix = if !c.ok {
            if c.id.starts_with("integration-") {
                Some(Fix::InstallIntegration(
                    c.id.trim_start_matches("integration-").to_string(),
                ))
            } else {
                None
            }
        } else {
            None
        };
        out.push(Check {
            group: Group::Herdr,
            title: c.title.clone(),
            ok: c.ok,
            detail: c.detail.clone(),
            fix,
        });
    }
    out
}

pub fn collect(state: &AppState) -> Vec<Check> {
    let agent_checks = state.rt().block_on(adapters::run_doctor(&state.config));
    let herdr_checks = adapters::run_herdr_doctor(&Herdr::from_env());
    from_parts(&agent_checks, &herdr_checks)
}

pub fn apply(fix: &Fix) -> Result<String, String> {
    match fix {
        Fix::SetupMcp(adapter) => adapters::setup_mcp(adapter)
            .map(|r| format!("configured MCP: {}", r.path))
            .map_err(|e| e.to_string()),
        Fix::InstallIntegration(name) => Herdr::from_env()
            .integration_install(name)
            .map(|_| format!("installed integration: {name}"))
            .map_err(|e| e.to_string()),
    }
}

/// Human label for a fix (CLI preview lines).
pub fn fix_label(fix: &Fix) -> String {
    match fix {
        Fix::SetupMcp(adapter) => format!("configure MCP for {adapter}"),
        Fix::InstallIntegration(name) => format!("install herdr integration {name}"),
    }
}

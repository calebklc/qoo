//! CLI error type: message + hints + exit code, rendered for humans or JSON.
//!
//! Exit codes: 0 success · 1 error · 2 usage (clap) · 124 wait timeout ·
//! 130 prompt cancelled.

use crate::error::AppError;

use super::context::Ctx;
use super::output;

#[derive(Debug, Clone)]
pub struct CliError {
    pub message: String,
    pub hints: Vec<String>,
    pub code: u8,
    pub kind: &'static str,
}

impl CliError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            hints: Vec::new(),
            code: 1,
            kind: "error",
        }
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hints.push(hint.into());
        self
    }

    /// Non-interactive refusal of a destructive action without `--yes`.
    pub fn needs_yes(question: &str) -> Self {
        Self {
            message: format!("{question} — refusing without --yes in non-interactive mode"),
            hints: vec!["pass --yes (-y) to confirm".into()],
            code: 1,
            kind: "usage",
        }
    }

    pub fn cancelled() -> Self {
        Self {
            message: "cancelled".into(),
            hints: Vec::new(),
            code: 130,
            kind: "cancelled",
        }
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            hints: Vec::new(),
            code: 124,
            kind: "timeout",
        }
    }

    /// Exit 1 without an extra message (per-item errors already rendered).
    pub fn batch_failed() -> Self {
        Self {
            message: String::new(),
            hints: Vec::new(),
            code: 1,
            kind: "error",
        }
    }

    /// Render to stderr: human-readable or `{"error":…,"code":…}` JSON.
    pub fn render(&self, ctx: &Ctx) {
        if self.message.is_empty() && self.hints.is_empty() {
            return;
        }
        if ctx.json {
            let v = serde_json::json!({ "error": self.message, "code": self.kind });
            ctx.err_line(&v.to_string());
            return;
        }
        let label = ctx.styles.paint(ctx.styles.err.bold(), "error:");
        ctx.err_line(&format!("{label} {}", self.message));
        for h in &self.hints {
            ctx.err_line(&output::hint(&ctx.styles, h));
        }
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

impl From<AppError> for CliError {
    fn from(e: AppError) -> Self {
        let kind = e.code();
        // Strip the "not found: " / "bad request: " prefix noise; the kind
        // carries the category in JSON mode.
        let message = match &e {
            AppError::NotFound(s)
            | AppError::BadRequest(s)
            | AppError::Forbidden(s)
            | AppError::Conflict(s) => s.clone(),
            AppError::Internal(a) => a.to_string(),
        };
        Self {
            message,
            hints: Vec::new(),
            code: 1,
            kind,
        }
    }
}

impl From<anyhow::Error> for CliError {
    fn from(e: anyhow::Error) -> Self {
        if let Some(cli) = e.downcast_ref::<CliError>() {
            return cli.clone();
        }
        match e.downcast_ref::<AppError>() {
            Some(app) => Self {
                message: match app {
                    AppError::NotFound(s)
                    | AppError::BadRequest(s)
                    | AppError::Forbidden(s)
                    | AppError::Conflict(s) => s.clone(),
                    AppError::Internal(a) => a.to_string(),
                },
                hints: Vec::new(),
                code: 1,
                kind: app.code(),
            },
            None => Self {
                message: e.to_string(),
                hints: Vec::new(),
                code: 1,
                kind: "internal",
            },
        }
    }
}

impl From<crate::herdr::HerdrError> for CliError {
    fn from(e: crate::herdr::HerdrError) -> Self {
        Self::from(anyhow::anyhow!(e.to_string()))
    }
}

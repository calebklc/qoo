//! Thin wrapper around the herdr CLI — the only place qoo talks to herdr.
//! Every call is an argv invocation of `$HERDR_BIN_PATH` (fallback `herdr`),
//! resolving the session through the inherited `HERDR_SOCKET_PATH` /
//! `HERDR_SESSION` environment. JSON envelopes are parsed into typed results;
//! error codes map to `HerdrError` variants.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use crate::error::AppError;

pub const PLUGIN_ID: &str = "calebklc.qoo";
pub const MIN_HERDR_VERSION: &str = "0.9.5";

#[derive(Debug, thiserror::Error)]
pub enum HerdrError {
    /// The target agent sits at an approval/question dialog; nothing was sent.
    #[error("agent is blocked")]
    Blocked,
    #[error("not found: {0}")]
    NotFound(String),
    #[error("agent not ready: {0}")]
    NotReady(String),
    #[error("busy: {0}")]
    Busy(String),
    #[error("timed out")]
    Timeout,
    #[error("invalid: {0}")]
    Invalid(String),
    #[error("herdr error {code}: {message}")]
    Other { code: String, message: String },
    #[error("herdr io: {0}")]
    Io(String),
}

impl HerdrError {
    fn from_code(code: &str, message: &str) -> Self {
        match code {
            "agent_blocked" => Self::Blocked,
            "pane_not_found"
            | "agent_not_found"
            | "not_found"
            | "workspace_not_found"
            | "tab_not_found" => Self::NotFound(message.to_string()),
            "agent_not_ready" => Self::NotReady(message.to_string()),
            "agent_pane_busy" | "ui_busy" => Self::Busy(message.to_string()),
            "timeout" => Self::Timeout,
            "invalid_params" | "invalid_agent_argument" | "invalid_resume_argv" => {
                Self::Invalid(message.to_string())
            }
            _ => Self::Other {
                code: code.to_string(),
                message: message.to_string(),
            },
        }
    }

    pub fn is_blocked(&self) -> bool {
        matches!(self, Self::Blocked)
    }

    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound(_))
    }
}

impl From<HerdrError> for AppError {
    fn from(err: HerdrError) -> Self {
        match err {
            HerdrError::NotFound(m) => AppError::NotFound(m),
            HerdrError::Blocked => AppError::Conflict("agent is blocked".into()),
            other => AppError::Internal(anyhow::anyhow!("{other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Right,
    Down,
}

impl Dir {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Right => "right",
            Self::Down => "down",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Sound {
    None,
    Done,
    Request,
}

impl Sound {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Done => "done",
            Self::Request => "request",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PaneInfo {
    pub pane_id: String,
    pub tab_id: String,
    pub workspace_id: String,
    pub agent: Option<String>,
    pub agent_status: String,
    pub cwd: String,
    /// Display metadata title set via `report-metadata` (e.g. ❓ questions).
    pub title: Option<String>,
    pub terminal_title: Option<String>,
    pub agent_session: Option<Value>,
}

impl PaneInfo {
    fn from_value(v: &Value) -> Option<Self> {
        Some(Self {
            pane_id: v.get("pane_id")?.as_str()?.to_string(),
            tab_id: v
                .get("tab_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            workspace_id: v
                .get("workspace_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            agent: v.get("agent").and_then(Value::as_str).map(str::to_string),
            agent_status: v
                .get("agent_status")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
            cwd: v
                .get("cwd")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            title: v.get("title").and_then(Value::as_str).map(str::to_string),
            terminal_title: v
                .get("terminal_title_stripped")
                .and_then(Value::as_str)
                .map(str::to_string),
            agent_session: v.get("agent_session").cloned(),
        })
    }

    pub fn has_agent(&self) -> bool {
        self.agent.is_some()
    }

    pub fn is_ready(&self) -> bool {
        self.has_agent() && matches!(self.agent_status.as_str(), "idle" | "done")
    }
}

#[derive(Debug, Clone)]
pub struct WorkspaceInfo {
    pub workspace_id: String,
    pub label: String,
    pub tab_count: i64,
    pub pane_count: i64,
}

#[derive(Debug, Clone)]
pub struct IntegrationStatus {
    pub name: String,
    /// "current" | "outdated" | "not installed"
    pub state: String,
    pub version: Option<String>,
    pub path: String,
}

impl IntegrationStatus {
    pub fn installed(&self) -> bool {
        self.state != "not installed"
    }
}

#[derive(Debug, Clone)]
pub struct Herdr {
    bin: PathBuf,
}

fn env_args(env: &[(String, String)], out: &mut Vec<String>) {
    for (k, v) in env {
        out.push("--env".into());
        out.push(format!("{k}={v}"));
    }
}

impl Herdr {
    pub fn from_env() -> Self {
        let bin = std::env::var("HERDR_BIN_PATH")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("herdr"));
        Self { bin }
    }

    pub fn with_bin(bin: PathBuf) -> Self {
        Self { bin }
    }

    pub fn bin(&self) -> &Path {
        &self.bin
    }

    /// Socket path of the herdr server this process talks to.
    pub fn socket(&self) -> Option<String> {
        std::env::var("HERDR_SOCKET_PATH")
            .ok()
            .filter(|s| !s.is_empty())
    }

    pub fn session(&self) -> Option<String> {
        std::env::var("HERDR_SESSION")
            .ok()
            .filter(|s| !s.is_empty())
    }

    /// Run one CLI command and return the `result` payload. Server errors
    /// (JSON on stderr, exit 1) map to typed `HerdrError`s.
    pub fn call(&self, args: &[&str]) -> Result<Value, HerdrError> {
        self.call_timeout(args, Duration::from_secs(30))
    }

    pub fn call_timeout(&self, args: &[&str], timeout: Duration) -> Result<Value, HerdrError> {
        let mut child = Command::new(&self.bin)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| HerdrError::Io(format!("spawn {}: {e}", self.bin.display())))?;
        // Drain both pipes on reader threads so a large response (> OS pipe
        // capacity) cannot deadlock the child against our try_wait loop.
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let stdout_reader = std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = stdout_pipe {
                use std::io::Read;
                let _ = p.read_to_end(&mut buf);
            }
            buf
        });
        let stderr_reader = std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = stderr_pipe {
                use std::io::Read;
                let _ = p.read_to_end(&mut buf);
            }
            buf
        });
        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = stdout_reader.join();
                        let _ = stderr_reader.join();
                        return Err(HerdrError::Timeout);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => return Err(HerdrError::Io(format!("wait: {e}"))),
            }
        };
        let stdout_bytes = stdout_reader.join().unwrap_or_default();
        let stderr_bytes = stderr_reader.join().unwrap_or_default();
        let stdout = String::from_utf8_lossy(&stdout_bytes);
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        // Pick the body that carries the JSON envelope. On failure prefer a
        // stderr error envelope over noisy stdout; on success prefer stdout.
        let stdout_error = serde_json::from_str::<Value>(stdout.trim())
            .ok()
            .map(|v| v.get("error").is_some())
            .unwrap_or(false);
        let body: &str = if status.success() {
            if stdout.trim().is_empty() {
                &stderr
            } else {
                &stdout
            }
        } else if stdout_error {
            &stdout
        } else if !stderr.trim().is_empty() {
            &stderr
        } else {
            &stdout
        };
        // Some commands (`pane run`, `send-keys`, …) acknowledge with empty
        // stdout and exit 0; treat that as a null result.
        if body.trim().is_empty() {
            if status.success() {
                return Ok(Value::Null);
            }
            return Err(HerdrError::Io(format!(
                "herdr exited with {status} and no output"
            )));
        }
        let parsed: Value = serde_json::from_str(body.trim()).map_err(|_| {
            HerdrError::Io(format!(
                "unparsable herdr output (exit {}): {}",
                status,
                body.trim().chars().take(200).collect::<String>()
            ))
        })?;
        if let Some(err) = parsed.get("error") {
            let code = err.get("code").and_then(Value::as_str).unwrap_or("unknown");
            let message = err.get("message").and_then(Value::as_str).unwrap_or("");
            return Err(HerdrError::from_code(code, message));
        }
        if !status.success() {
            return Err(HerdrError::Io(format!(
                "herdr exited with {}: {}",
                status,
                body.trim().chars().take(200).collect::<String>()
            )));
        }
        Ok(parsed.get("result").cloned().unwrap_or(Value::Null))
    }

    /// Send one JSON request over the herdr unix socket and return `result`.
    /// Used where the CLI flag mapping is unreliable (targeted plugin panes).
    fn socket_request(&self, method: &str, params: Value) -> Result<Value, HerdrError> {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;
        let path = self
            .socket()
            .ok_or_else(|| HerdrError::Io("HERDR_SOCKET_PATH not set".into()))?;
        let stream = UnixStream::connect(&path)
            .map_err(|e| HerdrError::Io(format!("connect {path}: {e}")))?;
        let timeout = Some(Duration::from_secs(30));
        stream
            .set_read_timeout(timeout)
            .map_err(|e| HerdrError::Io(format!("read timeout: {e}")))?;
        stream
            .set_write_timeout(timeout)
            .map_err(|e| HerdrError::Io(format!("write timeout: {e}")))?;
        let mut writer = stream
            .try_clone()
            .map_err(|e| HerdrError::Io(format!("clone: {e}")))?;
        let req = serde_json::json!({"id": "qoo", "method": method, "params": params});
        writeln!(writer, "{req}").map_err(|e| HerdrError::Io(format!("write: {e}")))?;
        writer
            .flush()
            .map_err(|e| HerdrError::Io(format!("flush: {e}")))?;
        let mut line = String::new();
        BufReader::new(stream)
            .read_line(&mut line)
            .map_err(|e| HerdrError::Io(format!("read: {e}")))?;
        let parsed: Value = serde_json::from_str(line.trim()).map_err(|_| {
            HerdrError::Io(format!(
                "unparsable socket response: {}",
                line.trim().chars().take(200).collect::<String>()
            ))
        })?;
        if let Some(err) = parsed.get("error") {
            let code = err.get("code").and_then(Value::as_str).unwrap_or("unknown");
            let message = err.get("message").and_then(Value::as_str).unwrap_or("");
            return Err(HerdrError::from_code(code, message));
        }
        Ok(parsed.get("result").cloned().unwrap_or(Value::Null))
    }

    // ---- Discovery ----

    pub fn version(&self) -> Result<String, HerdrError> {
        let out = Command::new(&self.bin)
            .arg("--version")
            .output()
            .map_err(|e| HerdrError::Io(format!("spawn: {e}")))?;
        if !out.status.success() {
            return Err(HerdrError::Io(format!(
                "herdr --version exited with {}",
                out.status
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    pub fn workspace_get(&self, ws: &str) -> Result<WorkspaceInfo, HerdrError> {
        let result = self.call(&["workspace", "get", ws])?;
        let w = result.get("workspace").unwrap_or(&result);
        Ok(WorkspaceInfo {
            workspace_id: w
                .get("workspace_id")
                .and_then(Value::as_str)
                .unwrap_or(ws)
                .to_string(),
            label: w
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            tab_count: w.get("tab_count").and_then(Value::as_i64).unwrap_or(0),
            pane_count: w.get("pane_count").and_then(Value::as_i64).unwrap_or(0),
        })
    }

    pub fn integration_status(&self) -> Result<Vec<IntegrationStatus>, HerdrError> {
        // Text output: `name: current (vN) (path)` / `name: not installed (path)`.
        let out = Command::new(&self.bin)
            .args(["integration", "status"])
            .output()
            .map_err(|e| HerdrError::Io(format!("spawn: {e}")))?;
        if !out.status.success() {
            return Err(HerdrError::Io(format!(
                "herdr integration status exited with {}",
                out.status
            )));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut rows = Vec::new();
        for line in text.lines() {
            let Some((name, rest)) = line.split_once(':') else {
                continue;
            };
            let rest = rest.trim();
            let (state, version) = if let Some(v) = rest.strip_prefix("current") {
                ("current".to_string(), paren_value(v))
            } else if let Some(v) = rest.strip_prefix("outdated") {
                ("outdated".to_string(), paren_value(v))
            } else if rest.starts_with("not installed") {
                ("not installed".to_string(), None)
            } else {
                (
                    rest.split('(').next().unwrap_or(rest).trim().to_string(),
                    None,
                )
            };
            let path = rest
                .rsplit_once('(')
                .map(|(_, p)| p.trim_end_matches(')').trim().to_string())
                .unwrap_or_default();
            rows.push(IntegrationStatus {
                name: name.trim().to_string(),
                state,
                version,
                path,
            });
        }
        Ok(rows)
    }

    /// Raw `plugin list --json` result for doctor checks.
    pub fn plugin_list(&self) -> Result<Value, HerdrError> {
        self.call(&["plugin", "list", "--json"])
    }

    // ---- Layout ----

    pub fn tab_create(
        &self,
        ws: &str,
        cwd: &Path,
        label: &str,
        env: &[(String, String)],
    ) -> Result<(String, String), HerdrError> {
        let mut args = vec![
            "tab".to_string(),
            "create".into(),
            "--workspace".into(),
            ws.into(),
            "--cwd".into(),
            cwd.display().to_string(),
            "--label".into(),
            label.into(),
            "--no-focus".into(),
        ];
        env_args(env, &mut args);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let result = self.call(&refs)?;
        let tab = result
            .pointer("/tab/tab_id")
            .and_then(Value::as_str)
            .ok_or_else(|| HerdrError::Io("tab create: missing tab_id".into()))?;
        let pane = result
            .pointer("/root_pane/pane_id")
            .and_then(Value::as_str)
            .ok_or_else(|| HerdrError::Io("tab create: missing root_pane".into()))?;
        Ok((tab.to_string(), pane.to_string()))
    }

    pub fn tab_rename(&self, tab: &str, label: &str) -> Result<(), HerdrError> {
        self.call(&["tab", "rename", tab, label])?;
        Ok(())
    }

    pub fn pane_split(
        &self,
        target: &str,
        dir: Dir,
        ratio: Option<f32>,
        cwd: &Path,
        env: &[(String, String)],
    ) -> Result<String, HerdrError> {
        let mut args = vec![
            "pane".to_string(),
            "split".into(),
            target.into(),
            "--direction".into(),
            dir.as_str().into(),
            "--cwd".into(),
            cwd.display().to_string(),
            "--no-focus".into(),
        ];
        if let Some(r) = ratio {
            args.push("--ratio".into());
            args.push(format!("{r}"));
        }
        env_args(env, &mut args);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let result = self.call(&refs)?;
        result
            .pointer("/pane/pane_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| HerdrError::Io("pane split: missing pane_id".into()))
    }

    /// Open a plugin-owned pane. Popup placements return no pane id.
    #[allow(clippy::too_many_arguments)]
    pub fn plugin_pane_open(
        &self,
        entry: &str,
        placement: Option<&str>,
        ws: Option<&str>,
        target: Option<&str>,
        env: &[(String, String)],
        focus: bool,
    ) -> Result<Option<String>, HerdrError> {
        // herdr 0.9.5's CLI `--target-pane` flag does not forward the target to
        // the API, so split/zoomed opens go straight over the socket instead.
        if let Some(t) = target {
            let mut params = serde_json::json!({
                "plugin_id": PLUGIN_ID,
                "entrypoint": entry,
                "target_pane_id": t,
                "focus": focus,
            });
            if let Some(p) = placement {
                params["placement"] = serde_json::json!(p);
            }
            // NB: no workspace_id — the target pane implies its workspace, and
            // sending both makes herdr 0.9.5 drop the target.
            if !env.is_empty() {
                let map: serde_json::Map<String, Value> = env
                    .iter()
                    .map(|(k, v)| (k.clone(), serde_json::json!(v)))
                    .collect();
                params["env"] = Value::Object(map);
            }
            let result = self.socket_request("plugin.pane.open", params)?;
            return Ok(result
                .pointer("/plugin_pane/pane/pane_id")
                .and_then(Value::as_str)
                .map(str::to_string));
        }
        let mut args = vec![
            "plugin".to_string(),
            "pane".into(),
            "open".into(),
            "--plugin".into(),
            PLUGIN_ID.into(),
            "--entrypoint".into(),
            entry.into(),
        ];
        if let Some(p) = placement {
            args.push("--placement".into());
            args.push(p.into());
        }
        if let Some(w) = ws {
            args.push("--workspace".into());
            args.push(w.into());
        }
        args.push(if focus { "--focus" } else { "--no-focus" }.into());
        env_args(env, &mut args);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let result = self.call(&refs)?;
        Ok(result
            .pointer("/plugin_pane/pane/pane_id")
            .and_then(Value::as_str)
            .map(str::to_string))
    }

    // ---- Agents & panes ----

    pub fn agent_start(
        &self,
        name: &str,
        kind: &str,
        pane: &str,
        args: &[String],
        timeout_ms: u64,
    ) -> Result<(), HerdrError> {
        let mut argv = vec![
            "agent".to_string(),
            "start".into(),
            name.into(),
            "--kind".into(),
            kind.into(),
            "--pane".into(),
            pane.into(),
            "--timeout".into(),
            timeout_ms.to_string(),
        ];
        if !args.is_empty() {
            argv.push("--".into());
            argv.extend(args.iter().cloned());
        }
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        // Client deadline slightly above the server-side readiness timeout.
        self.call_timeout(&refs, Duration::from_millis(timeout_ms + 15_000))?;
        Ok(())
    }

    pub fn agent_rename(&self, target: &str, name: &str) -> Result<(), HerdrError> {
        self.call(&["agent", "rename", target, name])?;
        Ok(())
    }

    pub fn pane_run(&self, pane: &str, command_line: &str) -> Result<(), HerdrError> {
        self.call(&["pane", "run", pane, command_line])?;
        Ok(())
    }

    pub fn agent_prompt(&self, target: &str, text: &str) -> Result<(), HerdrError> {
        self.call(&["agent", "prompt", target, text])?;
        Ok(())
    }

    pub fn pane_get(&self, pane: &str) -> Result<Option<PaneInfo>, HerdrError> {
        match self.call_timeout(&["pane", "get", pane], Duration::from_secs(5)) {
            Ok(result) => Ok(result.get("pane").and_then(PaneInfo::from_value)),
            Err(HerdrError::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn pane_list(&self, ws: &str) -> Result<Vec<PaneInfo>, HerdrError> {
        let result =
            self.call_timeout(&["pane", "list", "--workspace", ws], Duration::from_secs(5))?;
        Ok(result
            .get("panes")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(PaneInfo::from_value).collect())
            .unwrap_or_default())
    }

    pub fn send_keys(&self, pane: &str, keys: &[&str]) -> Result<(), HerdrError> {
        let mut args = vec!["pane", "send-keys", pane];
        args.extend_from_slice(keys);
        self.call(&args)?;
        Ok(())
    }

    pub fn agent_send_keys(&self, target: &str, keys: &[&str]) -> Result<(), HerdrError> {
        let mut args = vec!["agent", "send-keys", target];
        args.extend_from_slice(keys);
        self.call(&args)?;
        Ok(())
    }

    pub fn pane_close(&self, pane: &str) -> Result<(), HerdrError> {
        match self.call(&["pane", "close", pane]) {
            Ok(_) => Ok(()),
            Err(HerdrError::NotFound(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Focus a slot pane hosting an agent (targets accept pane ids).
    pub fn agent_focus(&self, target: &str) -> Result<(), HerdrError> {
        self.call(&["agent", "focus", target])?;
        Ok(())
    }

    /// Focus a tab (fallback when a pane hosts no detectable agent).
    pub fn tab_focus(&self, tab: &str) -> Result<(), HerdrError> {
        self.call(&["tab", "focus", tab])?;
        Ok(())
    }

    /// Focus a plugin-owned pane (the mission feed).
    pub fn plugin_pane_focus(&self, pane: &str) -> Result<(), HerdrError> {
        self.call(&["plugin", "pane", "focus", pane])?;
        Ok(())
    }

    pub fn report_title(&self, pane: &str, title: Option<&str>) -> Result<(), HerdrError> {
        let mut args = vec!["pane", "report-metadata", pane, "--source", "qoo"];
        match title {
            Some(t) => {
                args.push("--title");
                args.push(t);
            }
            None => args.push("--clear-title"),
        }
        self.call(&args)?;
        Ok(())
    }

    pub fn notify(&self, title: &str, body: &str, sound: Sound) -> Result<(), HerdrError> {
        // herdr wants the title positional first and `--body TEXT` (space form;
        // the `--body=TEXT` equals form is rejected by its parser).
        self.call(&[
            "notification",
            "show",
            title,
            "--body",
            body,
            "--sound",
            sound.as_str(),
        ])?;
        Ok(())
    }

    pub fn integration_install(&self, name: &str) -> Result<(), HerdrError> {
        self.call_timeout(&["integration", "install", name], Duration::from_secs(60))?;
        Ok(())
    }
}

fn paren_value(s: &str) -> Option<String> {
    let start = s.find('(')?;
    let end = s[start + 1..].find(')')? + start + 1;
    Some(s[start + 1..end].trim().to_string())
}

/// Compare dotted version strings numerically (0.9.5 vs 0.10.0).
pub fn version_at_least(actual: &str, min: &str) -> bool {
    let parse = |v: &str| -> Vec<u64> {
        v.trim()
            .trim_start_matches("herdr ")
            .split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty())
            .map(|s| s.parse().unwrap_or(0))
            .collect()
    };
    let a = parse(actual);
    let m = parse(min);
    for i in 0..m.len().max(a.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = m.get(i).copied().unwrap_or(0);
        if x != y {
            return x > y;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comparison() {
        assert!(version_at_least("herdr 0.9.5", "0.9.5"));
        assert!(version_at_least("herdr 0.10.0", "0.9.5"));
        assert!(version_at_least("0.9.6", "0.9.5"));
        assert!(!version_at_least("herdr 0.9.4", "0.9.5"));
        assert!(!version_at_least("herdr 0.8.9", "0.9.5"));
    }

    #[test]
    fn error_code_mapping() {
        assert!(HerdrError::from_code("agent_blocked", "").is_blocked());
        assert!(HerdrError::from_code("pane_not_found", "x").is_not_found());
        assert!(matches!(
            HerdrError::from_code("agent_not_ready", "x"),
            HerdrError::NotReady(_)
        ));
        assert!(matches!(
            HerdrError::from_code("ui_busy", "x"),
            HerdrError::Busy(_)
        ));
        assert!(matches!(
            HerdrError::from_code("timeout", ""),
            HerdrError::Timeout
        ));
        assert!(matches!(
            HerdrError::from_code("invalid_agent_argument", "x"),
            HerdrError::Invalid(_)
        ));
        assert!(matches!(
            HerdrError::from_code("whatever", "x"),
            HerdrError::Other { .. }
        ));
    }

    #[test]
    fn pane_info_parsing() {
        let v = serde_json::json!({
            "pane_id": "w1:p2",
            "tab_id": "w1:t1",
            "workspace_id": "w1",
            "agent": "omp",
            "agent_status": "idle",
            "cwd": "/tmp",
            "title": "❓ q",
            "terminal_title_stripped": "π > repo",
            "agent_session": {"agent": "omp", "kind": "path", "source": "herdr:omp", "value": "/x.jsonl"}
        });
        let p = PaneInfo::from_value(&v).unwrap();
        assert!(p.has_agent());
        assert!(p.is_ready());
        assert_eq!(p.title.as_deref(), Some("❓ q"));
        assert!(p.agent_session.is_some());

        let shell =
            serde_json::json!({"pane_id": "w1:p1", "agent_status": "unknown", "cwd": "/tmp"});
        let p = PaneInfo::from_value(&shell).unwrap();
        assert!(!p.has_agent());
        assert!(!p.is_ready());
    }

    #[test]
    fn integration_status_parsing() {
        // Exercise the line parser through a fake binary printing fixture text.
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-herdr");
        std::fs::write(
            &script,
            "#!/bin/sh\nif [ \"$1\" = \"integration\" ]; then\nprintf 'omp: current (v10) (/home/u/.omp/x.ts)\\nqwen: not installed (/home/u/.qwen/hooks/x.sh)\\n'\nexit 0\nfi\nexit 1\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let h = Herdr::with_bin(script);
        let rows = h.integration_status().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "omp");
        assert_eq!(rows[0].state, "current");
        assert_eq!(rows[0].version.as_deref(), Some("v10"));
        assert!(rows[0].installed());
        assert_eq!(rows[1].state, "not installed");
        assert!(!rows[1].installed());
    }

    #[test]
    fn large_output_does_not_deadlock() {
        // A fake herdr emitting >256 KiB of JSON (bigger than the OS pipe
        // buffer). Without reader threads the child would block on write while
        // the parent blocks in try_wait, hitting the timeout instead of parsing.
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-herdr-big");
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf '{\"result\":{\"type\":\"pane_list\",\"panes\":['\ni=0\nwhile [ $i -lt 3000 ]; do\n  [ $i -gt 0 ] && printf ','\n  printf '{\"pane_id\":\"w1:p%d\",\"tab_id\":\"w1:t1\",\"workspace_id\":\"w1\",\"agent_status\":\"idle\",\"cwd\":\"/tmp\"}' $i\n  i=$((i+1))\ndone\nprintf ']}}'\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let h = Herdr::with_bin(script);
        let panes = h
            .pane_list("w1")
            .expect("large pane_list must parse, not time out");
        assert_eq!(panes.len(), 3000);
    }
}

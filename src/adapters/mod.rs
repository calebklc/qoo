pub mod agy;
pub mod generic;
pub mod mcp_skills;
pub mod models;
pub mod oh_my_pi;
pub mod qwen_code;

use std::path::PathBuf;

use serde::Serialize;

use crate::config::AppConfig;
use crate::error::{AppError, AppResult};
use crate::herdr::{version_at_least, Herdr, PLUGIN_ID};

pub const ADAPTER_IDS: [&str; 5] = ["oh-my-pi", "agy", "qwen-code", "shell", "custom"];

pub fn validate_adapter(id: &str) -> AppResult<()> {
    if ADAPTER_IDS.contains(&id) {
        Ok(())
    } else {
        Err(AppError::BadRequest(format!(
            "unknown adapter '{id}' (expected one of: {})",
            ADAPTER_IDS.join(", ")
        )))
    }
}

/// How one slot pane gets its agent process.
#[derive(Debug, Clone, PartialEq)]
pub enum LaunchPlan {
    /// `herdr agent start <name> --kind <kind> --pane <id> -- <args>`.
    /// Only valid when every arg is single-line (herdr rejects newlines).
    AgentStart {
        kind: &'static str,
        args: Vec<String>,
    },
    /// `herdr pane run <id> "<command_line>"` with shell-words quoting;
    /// used for binary overrides, custom commands and multi-line prompts.
    PaneRun { command_line: String },
    /// Leave the pane's own login shell running (`shell` adapter).
    ShellOnly,
}

#[derive(Debug, Clone)]
pub struct LaunchOptions<'a> {
    pub adapter: &'a str,
    pub model: Option<&'a str>,
    pub extra_args: &'a [String],
    pub system_prompt: &'a str,
    /// Per-slot MCP config file (qwen-code `--mcp-config`).
    pub mcp_config_path: Option<PathBuf>,
    /// Custom binary path overriding the adapter's default program.
    pub binary_override: Option<&'a str>,
    /// Shell program override for the `shell` adapter.
    pub shell_override: Option<&'a str>,
    /// Reasoning effort level (`--thinking` / `--effort` / qwen settings).
    pub effort: Option<&'a str>,
    /// Generated qwen-code system settings file (effort injection).
    pub qwen_settings_path: Option<PathBuf>,
}

/// Launch plan plus pane-level env additions (identity env is composed by
/// the mission layer; qwen settings travel here).
#[derive(Debug, Clone)]
pub struct Launch {
    pub plan: LaunchPlan,
    pub env: Vec<(String, String)>,
}

/// herdr encodes `agent start` args into a shell command line and rejects
/// anything it cannot encode safely — verified in the P0 spike: any argument
/// containing a newline (or other control character) fails with
/// `invalid_agent_argument`. Those launches fall back to `pane run` with
/// shell-words quoting; the agent is detected and named afterwards.
fn args_safe_for_agent_start(args: &[String]) -> bool {
    !args.iter().any(|a| a.chars().any(|c| c.is_control()))
}

pub fn build_launch(opts: &LaunchOptions<'_>) -> AppResult<Launch> {
    validate_adapter(opts.adapter)?;
    match opts.adapter {
        "shell" | "custom" => generic::build(opts),
        "oh-my-pi" | "agy" | "qwen-code" => {
            let (kind, default_bin, args, env) = match opts.adapter {
                "oh-my-pi" => ("omp", "omp", oh_my_pi::args(opts)?, Vec::new()),
                "agy" => ("agy", "agy", agy::args(opts)?, Vec::new()),
                _ => ("qwen", "qwen", qwen_code::args(opts)?, qwen_code::env(opts)),
            };
            let binary = opts
                .binary_override
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let plan = if let Some(bin) = binary {
                let mut argv = vec![bin.to_string()];
                argv.extend(args);
                LaunchPlan::PaneRun {
                    command_line: shell_words::join(argv.iter().map(String::as_str)),
                }
            } else if args_safe_for_agent_start(&args) {
                LaunchPlan::AgentStart { kind, args }
            } else {
                let mut argv = vec![default_bin.to_string()];
                argv.extend(args);
                LaunchPlan::PaneRun {
                    command_line: shell_words::join(argv.iter().map(String::as_str)),
                }
            };
            Ok(Launch { plan, env })
        }
        other => Err(AppError::BadRequest(format!("unknown adapter: {other}"))),
    }
}

// ---- Doctor ----

#[derive(Debug, Clone, Serialize)]
pub struct DoctorCheck {
    pub id: String,
    pub binary: String,
    pub found: bool,
    pub resolved_path: Option<String>,
    pub version: Option<String>,
    pub mcp_status: String,
    pub mcp_config_path: Option<String>,
    pub mcp_note: String,
}

/// One herdr-side health check with an optional fix command.
#[derive(Debug, Clone, Serialize)]
pub struct HerdrCheck {
    pub id: String,
    pub title: String,
    pub ok: bool,
    pub detail: String,
    pub fix: Option<String>,
}

pub fn which_in(name: &str, path: &str) -> Option<PathBuf> {
    for dir in path.split(':').filter(|s| !s.is_empty()) {
        let candidate = PathBuf::from(dir).join(name);
        if let Ok(md) = std::fs::metadata(&candidate) {
            if !md.is_file() {
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if md.permissions().mode() & 0o111 == 0 {
                    continue;
                }
            }
            return Some(candidate);
        }
    }
    None
}

pub fn omp_mcp_config_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".omp/agent/mcp.json"))
}

pub fn agy_mcp_config_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".gemini/config/mcp_config.json"))
}

fn mcp_config_status(path: Option<&PathBuf>) -> (String, String) {
    let Some(path) = path else {
        return ("missing".into(), "no home directory".into());
    };
    if !path.exists() {
        return ("missing".into(), "config file does not exist yet".into());
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return ("missing".into(), "failed to read config file".into());
    };
    if text.trim().is_empty() {
        return ("missing".into(), "config file is empty".into());
    }
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(v) => {
            if v.pointer("/mcpServers/qoo").is_some() {
                ("configured".into(), "Qoo MCP server registered".into())
            } else {
                (
                    "missing".into(),
                    "Qoo entry not present in mcpServers".into(),
                )
            }
        }
        Err(_) => ("missing".into(), "config file is not valid JSON".into()),
    }
}

async fn binary_version(path: &PathBuf, effective_path: &str) -> Option<String> {
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(8),
        tokio::process::Command::new(path)
            .arg("--version")
            .env("PATH", effective_path)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    let text = if out.stdout.is_empty() {
        String::from_utf8_lossy(&out.stderr).to_string()
    } else {
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    let line = text.lines().next().unwrap_or("").trim().to_string();
    if line.is_empty() {
        None
    } else {
        Some(line)
    }
}

pub async fn run_doctor(config: &AppConfig) -> Vec<DoctorCheck> {
    let path = config.effective_path();
    let mut checks = Vec::new();
    let specs: [(&str, &str, Option<PathBuf>); 4] = [
        ("oh-my-pi", "omp", omp_mcp_config_path()),
        ("agy", "agy", agy_mcp_config_path()),
        ("qwen-code", "qwen", None),
        ("git", "git", None),
    ];
    for (id, binary, mcp_path) in specs {
        let resolved = which_in(binary, &path);
        let version = match &resolved {
            Some(p) => binary_version(p, &path).await,
            None => None,
        };
        let (mcp_status, mcp_note) = match id {
            "oh-my-pi" | "agy" => mcp_config_status(mcp_path.as_ref()),
            "qwen-code" => (
                "auto".into(),
                "per-slot --mcp-config generated automatically at mission start".into(),
            ),
            _ => ("n/a".into(), String::new()),
        };
        checks.push(DoctorCheck {
            id: id.into(),
            binary: binary.into(),
            found: resolved.is_some(),
            resolved_path: resolved.as_ref().map(|p| p.display().to_string()),
            version,
            mcp_status,
            mcp_config_path: mcp_path.map(|p| p.display().to_string()),
            mcp_note,
        });
    }
    checks
}

/// herdr-side checks: server version, plugin link, agent integrations and
/// the installed qoo binary. Best-effort: a missing herdr yields failing
/// checks with fix hints instead of an error.
pub fn run_herdr_doctor(herdr: &Herdr) -> Vec<HerdrCheck> {
    let mut checks = Vec::new();

    let version = herdr.version().unwrap_or_default();
    let version_ok =
        !version.is_empty() && version_at_least(&version, crate::herdr::MIN_HERDR_VERSION);
    checks.push(HerdrCheck {
        id: "herdr-version".into(),
        title: format!("herdr ≥ {}", crate::herdr::MIN_HERDR_VERSION),
        ok: version_ok,
        detail: if version.is_empty() {
            "herdr binary not found".into()
        } else {
            version.clone()
        },
        fix: (!version_ok).then(|| "install herdr ≥ 0.9.5 (https://herdr.dev)".into()),
    });

    let plugin = herdr.plugin_list();
    let (plugin_ok, plugin_detail, plugin_fix) = match &plugin {
        Ok(list) => {
            let entry = list
                .get("plugins")
                .and_then(|p| p.as_array())
                .and_then(|arr| {
                    arr.iter()
                        .find(|p| p.get("plugin_id").and_then(|v| v.as_str()) == Some(PLUGIN_ID))
                });
            match entry {
                Some(p) => {
                    let enabled = p.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
                    let warnings = p
                        .get("warnings")
                        .and_then(|v| v.as_array())
                        .map(|a| !a.is_empty())
                        .unwrap_or(false);
                    if enabled && !warnings {
                        (true, "linked and enabled".into(), None)
                    } else if !enabled {
                        (
                            false,
                            "linked but disabled".into(),
                            Some(format!("herdr plugin enable {PLUGIN_ID}")),
                        )
                    } else {
                        (
                            false,
                            "manifest warnings present".into(),
                            Some("herdr plugin log list --plugin calebklc.qoo".into()),
                        )
                    }
                }
                None => (
                    false,
                    "not linked".into(),
                    Some("herdr plugin link <qoo checkout>".into()),
                ),
            }
        }
        Err(e) => (false, format!("plugin list failed: {e}"), None),
    };
    checks.push(HerdrCheck {
        id: "plugin-link".into(),
        title: format!("plugin {PLUGIN_ID}"),
        ok: plugin_ok,
        detail: plugin_detail,
        fix: plugin_fix,
    });

    let integrations = herdr.integration_status().unwrap_or_default();
    for (adapter, integration) in [
        ("oh-my-pi", "omp"),
        ("agy", "antigravity-cli"),
        ("qwen-code", "qwen"),
    ] {
        let row = integrations.iter().find(|r| r.name == integration);
        let (ok, detail) = match row {
            Some(r) if r.state == "current" => (
                true,
                format!("current {}", r.version.clone().unwrap_or_default()),
            ),
            Some(r) if r.installed() => (
                false,
                format!("outdated {}", r.version.clone().unwrap_or_default()),
            ),
            Some(_) => (false, "not installed".into()),
            None => (false, "unknown".into()),
        };
        checks.push(HerdrCheck {
            id: format!("integration-{integration}"),
            title: format!("{adapter} integration ({integration})"),
            ok,
            detail,
            fix: (!ok).then(|| format!("herdr integration install {integration}")),
        });
    }

    let qoo_bin = dirs::home_dir().map(|h| h.join(".local/bin/qoo"));
    let bin_ok = qoo_bin.as_ref().map(|p| p.is_file()).unwrap_or(false);
    checks.push(HerdrCheck {
        id: "qoo-bin".into(),
        title: "~/.local/bin/qoo".into(),
        ok: bin_ok,
        detail: qoo_bin
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        fix: (!bin_ok).then(|| "install -m 755 target/release/qoo ~/.local/bin/qoo".into()),
    });

    checks
}

#[derive(Debug, Serialize)]
pub struct SetupMcpResult {
    pub ok: bool,
    pub path: String,
    pub backup_path: Option<String>,
}

/// Merge the Qoo MCP server entry into an agent's global MCP config,
/// preserving every other entry. Backs up the previous non-empty file first.
pub fn setup_mcp(target: &str) -> AppResult<SetupMcpResult> {
    let path = match target {
        "oh-my-pi" => omp_mcp_config_path(),
        "agy" => agy_mcp_config_path(),
        other => {
            return Err(AppError::BadRequest(format!(
                "unsupported setup-mcp target '{other}' (oh-my-pi | agy)"
            )))
        }
    }
    .ok_or_else(|| AppError::Internal(anyhow::anyhow!("no home directory")))?;

    let exe = std::env::current_exe()
        .map_err(|e| AppError::Internal(anyhow::anyhow!("current_exe: {e}")))?;

    setup_mcp_at(&path, &exe)
}

fn setup_mcp_at(path: &std::path::Path, exe: &std::path::Path) -> AppResult<SetupMcpResult> {
    let mut had_non_empty = false;
    let mut root: serde_json::Value = if path.exists() {
        let text = std::fs::read_to_string(path)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("read {}: {e}", path.display())))?;
        if text.trim().is_empty() {
            serde_json::json!({})
        } else {
            had_non_empty = true;
            serde_json::from_str(&text).map_err(|e| {
                AppError::BadRequest(format!("{} is not valid JSON: {e}", path.display()))
            })?
        }
    } else {
        serde_json::json!({})
    };
    if !root.is_object() {
        return Err(AppError::BadRequest(format!(
            "{} must contain a JSON object",
            path.display()
        )));
    }

    let mut backup_path = None;
    if had_non_empty {
        let bak = path.with_extension(format!("bak.{}", chrono::Utc::now().format("%Y%m%d%H%M%S")));
        std::fs::copy(path, &bak)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("backup: {e}")))?;
        backup_path = Some(bak.display().to_string());
    }

    let servers = root
        .as_object_mut()
        .unwrap()
        .entry("mcpServers")
        .or_insert_with(|| serde_json::json!({}));
    if !servers.is_object() {
        return Err(AppError::BadRequest(
            "existing mcpServers is not an object".into(),
        ));
    }
    servers.as_object_mut().unwrap().insert(
        "qoo".into(),
        serde_json::json!({ "command": exe.display().to_string(), "args": ["mcp-stdio"] }),
    );

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("create config dir: {e}")))?;
    }
    std::fs::write(path, serde_json::to_string_pretty(&root).unwrap() + "\n")
        .map_err(|e| AppError::Internal(anyhow::anyhow!("write config: {e}")))?;

    Ok(SetupMcpResult {
        ok: true,
        path: path.display().to_string(),
        backup_path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(adapter: &str) -> LaunchOptions<'_> {
        LaunchOptions {
            adapter,
            model: None,
            extra_args: &[],
            system_prompt: "",
            mcp_config_path: None,
            binary_override: None,
            shell_override: None,
            effort: None,
            qwen_settings_path: None,
        }
    }

    #[test]
    fn which_in_finds_executables() {
        let p = which_in("sh", "/usr/bin:/bin");
        assert!(p.is_some());
        assert!(which_in("definitely-not-a-binary-xyz", "/usr/bin:/bin").is_none());
    }

    #[test]
    fn adapter_validation() {
        assert!(validate_adapter("oh-my-pi").is_ok());
        assert!(validate_adapter("shell").is_ok());
        assert!(validate_adapter("nope").is_err());
    }

    #[test]
    fn launch_plans_per_adapter() {
        // omp: single-line prompt → AgentStart with identical argv.
        let foo_args = ["--foo".to_string()];
        let mut o = opts("oh-my-pi");
        o.model = Some("m1");
        o.system_prompt = "be nice";
        o.extra_args = &foo_args;
        let launch = build_launch(&o).unwrap();
        assert_eq!(
            launch.plan,
            LaunchPlan::AgentStart {
                kind: "omp",
                args: vec![
                    "--append-system-prompt".into(),
                    "be nice".into(),
                    "--model".into(),
                    "m1".into(),
                    "--foo".into()
                ]
            }
        );

        // omp effort → --thinking.
        o.effort = Some("high");
        let LaunchPlan::AgentStart { args, .. } = build_launch(&o).unwrap().plan else {
            panic!("expected AgentStart");
        };
        assert!(args.windows(2).any(|w| w == ["--thinking", "high"]));
        o.effort = None;

        // Multi-line system prompt → PaneRun fallback with shell quoting.
        o.system_prompt = "line one\nline two";
        let LaunchPlan::PaneRun { command_line } = build_launch(&o).unwrap().plan else {
            panic!("expected PaneRun for multi-line prompt");
        };
        assert!(command_line.starts_with("omp "));
        let parsed = shell_words::split(&command_line).unwrap();
        assert_eq!(parsed[0], "omp");
        assert!(parsed
            .windows(2)
            .any(|w| w == ["--append-system-prompt", "line one\nline two"]));
        o.system_prompt = "";

        // qwen: mcp-config arg + settings env.
        let mut o = opts("qwen-code");
        o.mcp_config_path = Some(PathBuf::from("/tmp/mcp.json"));
        o.qwen_settings_path = Some(PathBuf::from("/tmp/qwen.json"));
        let launch = build_launch(&o).unwrap();
        let LaunchPlan::AgentStart { kind, args } = launch.plan else {
            panic!("expected AgentStart");
        };
        assert_eq!(kind, "qwen");
        assert!(args
            .windows(2)
            .any(|w| w == ["--mcp-config", "/tmp/mcp.json"]));
        assert!(launch
            .env
            .iter()
            .any(|(k, v)| k == "QWEN_CODE_SYSTEM_SETTINGS_PATH" && v == "/tmp/qwen.json"));

        // agy: effort suffix stripping, no system prompt flag.
        let mut o = opts("agy");
        o.model = Some("gemini-4-neon-high");
        o.effort = Some("low");
        let LaunchPlan::AgentStart { kind, args } = build_launch(&o).unwrap().plan else {
            panic!("expected AgentStart");
        };
        assert_eq!(kind, "agy");
        assert!(!args.iter().any(|a| a == "--append-system-prompt"));
        assert!(args.windows(2).any(|w| w == ["--model", "gemini-4-neon"]));
        assert!(args.windows(2).any(|w| w == ["--effort", "low"]));
        // Without effort the variant id passes through untouched.
        o.effort = None;
        let LaunchPlan::AgentStart { args, .. } = build_launch(&o).unwrap().plan else {
            panic!("expected AgentStart");
        };
        assert!(args
            .windows(2)
            .any(|w| w == ["--model", "gemini-4-neon-high"]));
        assert!(!args.iter().any(|a| a == "--effort"));

        // custom: command from extra_args, shell-quoted.
        let mut o = opts("custom");
        let custom_args = ["cat".to_string(), "-n".to_string()];
        o.extra_args = &custom_args;
        assert_eq!(
            build_launch(&o).unwrap().plan,
            LaunchPlan::PaneRun {
                command_line: "cat -n".into()
            }
        );
        o.extra_args = &[];
        assert!(build_launch(&o).is_err());

        // shell: ShellOnly without override.
        let o = opts("shell");
        assert_eq!(build_launch(&o).unwrap().plan, LaunchPlan::ShellOnly);
    }

    #[test]
    fn binary_overrides_force_pane_run() {
        let mut o = opts("oh-my-pi");
        o.binary_override = Some("/custom/omp");
        let LaunchPlan::PaneRun { command_line } = build_launch(&o).unwrap().plan else {
            panic!("expected PaneRun for binary override");
        };
        assert!(command_line.starts_with("/custom/omp"));

        o.adapter = "agy";
        o.binary_override = Some("/custom/agy");
        assert!(matches!(
            build_launch(&o).unwrap().plan,
            LaunchPlan::PaneRun { .. }
        ));

        o.adapter = "qwen-code";
        o.binary_override = Some("/custom/qwen");
        assert!(matches!(
            build_launch(&o).unwrap().plan,
            LaunchPlan::PaneRun { .. }
        ));

        // shell honors shell_override via PaneRun.
        o.adapter = "shell";
        o.binary_override = None;
        o.shell_override = Some("/bin/zsh");
        assert_eq!(
            build_launch(&o).unwrap().plan,
            LaunchPlan::PaneRun {
                command_line: "/bin/zsh -l".into()
            }
        );
    }

    #[test]
    fn mcp_merge_preserves_other_servers() {
        let dir = tempfile::tempdir().unwrap();
        let exe = PathBuf::from("/usr/bin/qoo");

        // 0-byte / whitespace-only file initializes cleanly without backup.
        let empty_path = dir.path().join("empty_mcp.json");
        std::fs::write(&empty_path, "  \n").unwrap();
        assert_eq!(
            mcp_config_status(Some(&empty_path)),
            ("missing".into(), "config file is empty".into())
        );
        let res = setup_mcp_at(&empty_path, &exe).unwrap();
        assert!(res.ok);
        assert!(res.backup_path.is_none());
        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&empty_path).unwrap()).unwrap();
        assert_eq!(saved["mcpServers"]["qoo"]["command"], "/usr/bin/qoo");
        assert_eq!(
            saved["mcpServers"]["qoo"]["args"],
            serde_json::json!(["mcp-stdio"])
        );
        assert_eq!(mcp_config_status(Some(&empty_path)).0, "configured");

        // Existing non-empty JSON preserves other servers and creates a backup.
        let path = dir.path().join("mcp.json");
        std::fs::write(
            &path,
            r#"{"mcpServers":{"other":{"command":"x","args":[]}},"theme":"dark"}"#,
        )
        .unwrap();
        let res = setup_mcp_at(&path, &exe).unwrap();
        assert!(res.ok);
        let bak = res.backup_path.expect("backup created for non-empty file");
        assert!(std::path::Path::new(&bak).exists());
        let root: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(root.pointer("/mcpServers/other").is_some());
        assert!(root.pointer("/mcpServers/qoo").is_some());
        assert_eq!(root["theme"], "dark");

        // Genuinely corrupt non-empty JSON is still rejected.
        let bad_path = dir.path().join("bad_mcp.json");
        std::fs::write(&bad_path, "{bad").unwrap();
        assert!(matches!(
            setup_mcp_at(&bad_path, &exe),
            Err(AppError::BadRequest(_))
        ));
    }
}

use std::path::PathBuf;

/// Process-wide locations. Every qoo process (CLI, TUI, MCP, hook) resolves
/// the same directories from env or XDG defaults; herdr plugin env is not
/// required (agents' MCP subprocesses never receive it).
#[derive(Debug, Clone)]
pub struct AppConfig {
    pub data_dir: PathBuf,
    pub config_dir: PathBuf,
    pub extra_path: Option<String>,
}

impl AppConfig {
    pub fn from_env() -> Self {
        Self {
            data_dir: std::env::var("QOO_DATA_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|_| default_data_dir()),
            config_dir: std::env::var("QOO_CONFIG_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|_| default_config_dir()),
            extra_path: std::env::var("QOO_EXTRA_PATH")
                .ok()
                .filter(|s| !s.is_empty()),
        }
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("qoo.db")
    }

    pub fn runtime_dir(&self) -> PathBuf {
        self.data_dir.join("runtime")
    }

    pub fn briefings_dir(&self) -> PathBuf {
        self.data_dir.join("briefings")
    }

    pub fn worktrees_dir(&self) -> PathBuf {
        self.data_dir.join("worktrees")
    }

    pub fn config_path(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn roles_dir(&self) -> PathBuf {
        self.config_dir.join("roles")
    }

    pub fn crews_dir(&self) -> PathBuf {
        self.config_dir.join("crews")
    }

    /// PATH used for agent binary discovery and `pane run` commands:
    /// extra entries first, then the usual per-user toolchain dirs, then the
    /// inherited PATH (deduplicated).
    pub fn effective_path(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(extra) = &self.extra_path {
            for p in extra.split(':').filter(|s| !s.is_empty()) {
                parts.push(p.to_string());
            }
        }
        if let Some(home) = dirs::home_dir() {
            let candidates = [
                home.join(".local/share/mise/shims"),
                home.join(".local/bin"),
                home.join(".cargo/bin"),
                home.join(".bun/bin"),
                home.join(".gemini/antigravity-cli/bin"),
            ];
            for c in candidates {
                if let Some(s) = c.to_str() {
                    parts.push(s.to_string());
                }
            }
        }
        if let Ok(current) = std::env::var("PATH") {
            for p in current.split(':').filter(|s| !s.is_empty()) {
                if !parts.iter().any(|existing| existing == p) {
                    parts.push(p.to_string());
                }
            }
        }
        parts.join(":")
    }
}

pub fn default_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("qoo")
}

pub fn default_config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("qoo")
}

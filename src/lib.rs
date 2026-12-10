pub mod adapters;
pub mod catalog;
pub mod cli;
pub mod config;
pub mod db;
pub mod doctor;
pub mod error;
pub mod export;
pub mod herdr;
pub mod mcp;
pub mod mission;
pub mod settings;
pub mod tui;
pub mod worktree;

#[macro_use]
extern crate rust_i18n;

i18n!("locales", fallback = "en");

/// Resolve the UI locale from the config value and the environment.
/// `auto` follows LC_ALL / LANG; explicit values win.
pub fn resolve_locale(configured: &str) -> String {
    let pick = |s: &str| -> Option<String> {
        let s = s.trim();
        if s.is_empty() {
            return None;
        }
        // Normalize e.g. "zh_TW.UTF-8" -> "zh-TW".
        let base = s.split('.').next().unwrap_or(s).replace('_', "-");
        if base.eq_ignore_ascii_case("zh-CN") || base.eq_ignore_ascii_case("zh-Hans") {
            Some("zh-CN".into())
        } else if base.eq_ignore_ascii_case("zh-TW")
            || base.eq_ignore_ascii_case("zh-Hant")
            || base.eq_ignore_ascii_case("zh-HK")
        {
            Some("zh-TW".into())
        } else if base.to_ascii_lowercase().starts_with("zh") {
            Some("zh-CN".into())
        } else {
            Some("en".into())
        }
    };
    match configured {
        "en" | "zh-CN" | "zh-TW" => configured.to_string(),
        _ => {
            for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
                if let Ok(v) = std::env::var(var) {
                    if let Some(l) = pick(&v) {
                        return l;
                    }
                }
            }
            "en".into()
        }
    }
}

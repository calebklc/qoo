//! Shared output helpers: styles, status badges, tables, time and path
//! formatting. Renderers are pure (`data + &Styles -> String`);
//! `Styles::plain()` disables every ANSI escape so tests, pipes and slot
//! panes get byte-stable output.

use anstyle::{AnsiColor, Color, Style};
use comfy_table::{presets, Attribute, Cell, ContentArrangement, Table};

/// Terminal color palette for CLI output. `enabled == false` means every
/// `paint` call returns the text untouched.
#[derive(Debug, Clone)]
pub struct Styles {
    pub enabled: bool,
    pub ok: Style,
    pub err: Style,
    pub warn: Style,
    pub info: Style,
    pub dim: Style,
    pub bold: Style,
    pub accent: Style,
}

impl Styles {
    pub fn plain() -> Self {
        Self {
            enabled: false,
            ok: Style::new(),
            err: Style::new(),
            warn: Style::new(),
            info: Style::new(),
            dim: Style::new(),
            bold: Style::new(),
            accent: Style::new(),
        }
    }

    pub fn colored() -> Self {
        let fg = |c: AnsiColor| Style::new().fg_color(Some(Color::Ansi(c)));
        Self {
            enabled: true,
            ok: fg(AnsiColor::Green),
            err: fg(AnsiColor::Red),
            warn: fg(AnsiColor::Yellow),
            info: fg(AnsiColor::Cyan),
            dim: fg(AnsiColor::BrightBlack),
            bold: Style::new().bold(),
            accent: fg(AnsiColor::Magenta),
        }
    }

    pub fn paint(&self, style: Style, text: &str) -> String {
        if self.enabled {
            format!("{}{text}{}", style.render(), style.render_reset())
        } else {
            text.to_string()
        }
    }
}

/// Same symbols/colors as `tui::widgets::status_badge`, with English labels
/// (CLI output stays English, decision D3).
pub fn status_badge(status: &str, styles: &Styles) -> String {
    let (icon, style) = match status {
        "working" => ("●", styles.warn),
        "idle" => ("○", styles.ok),
        "done" => ("✔", styles.info),
        "blocked" => ("⏸", styles.err),
        "waiting_human" => ("❓", styles.accent),
        "running" => ("●", styles.ok),
        "stopped" => ("■", styles.dim),
        "exited" => ("✕", styles.err),
        "active" => ("●", styles.ok),
        "archived" => ("○", styles.dim),
        _ => ("?", styles.dim),
    };
    styles.paint(style, &format!("{icon} {status}"))
}

/// Terminal width when stdout is a TTY, else the 100-column fallback.
pub fn term_width() -> u16 {
    crossterm::terminal::size()
        .map(|(w, _)| w)
        .unwrap_or(100)
        .max(20)
}

/// Borderless table with an underlined header, dynamic wrapping at `width`.
/// Cells may contain ANSI when `styles.enabled`; comfy-table's
/// `custom_styling` feature measures display width correctly.
pub fn table(headers: &[&str], width: u16, styles: &Styles) -> Table {
    let mut t = Table::new();
    t.load_preset(presets::NOTHING);
    t.set_content_arrangement(ContentArrangement::Dynamic);
    t.set_width(width);
    let header: Vec<Cell> = headers
        .iter()
        .map(|h| {
            let cell = Cell::new(h);
            if styles.enabled {
                cell.add_attribute(Attribute::Bold)
                    .add_attribute(Attribute::Underlined)
            } else {
                cell
            }
        })
        .collect();
    t.set_header(header);
    for col in t.column_iter_mut() {
        col.set_padding((0, 1));
    }
    if styles.enabled {
        t.enforce_styling();
    } else {
        t.force_no_tty();
    }
    t
}

/// First 8 characters — matches the worktree branch `qoo/<short>/<slot>`.
pub fn short_id(id: &str) -> &str {
    let end = id.char_indices().nth(8).map(|(i, _)| i).unwrap_or(id.len());
    &id[..end]
}

/// Replace the `$HOME` prefix with `~`.
pub fn tilde(path: &str) -> String {
    if let Some(home) = dirs::home_dir() {
        if let Some(home) = home.to_str() {
            if path == home {
                return "~".into();
            }
            if let Some(rest) = path.strip_prefix(&format!("{home}/")) {
                return format!("~/{rest}");
            }
        }
    }
    path.to_string()
}

/// Relative age: `just now`, `5m ago`, `2h ago`, `3d ago`, else `YYYY-MM-DD`.
pub fn rel_time(rfc3339: &str) -> String {
    rel_time_at(rfc3339, chrono::Utc::now())
}

/// `rel_time` with an injectable clock (tests).
pub fn rel_time_at(rfc3339: &str, now: chrono::DateTime<chrono::Utc>) -> String {
    let Ok(t) = chrono::DateTime::parse_from_rfc3339(rfc3339) else {
        return rfc3339.to_string();
    };
    let secs = (now - t.with_timezone(&chrono::Utc)).num_seconds();
    if secs < 60 {
        "just now".into()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else if secs < 7 * 86_400 {
        format!("{}d ago", secs / 86_400)
    } else {
        t.with_timezone(&chrono::Local)
            .format("%Y-%m-%d")
            .to_string()
    }
}

/// `HH:MM` for today, else `MM-DD HH:MM`, in the local timezone.
pub fn local_clock(rfc3339: &str) -> String {
    let Ok(t) = chrono::DateTime::parse_from_rfc3339(rfc3339) else {
        return rfc3339.to_string();
    };
    let local = t.with_timezone(&chrono::Local);
    if local.date_naive() == chrono::Local::now().date_naive() {
        local.format("%H:%M").to_string()
    } else {
        local.format("%m-%d %H:%M").to_string()
    }
}

/// Word-wrap `text` at `width` display columns, prefixing every line with
/// `indent` spaces. Existing newlines are preserved and CJK double-width
/// characters are measured by their terminal column width.
pub fn wrap_indent(text: &str, indent: usize, width: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

    let pad = " ".repeat(indent);
    let avail = width.saturating_sub(indent).max(8);
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        // Chunks keep their trailing whitespace runs, so internal spacing
        // (e.g. between ask options) survives wrapping.
        for chunk in line.split_inclusive(char::is_whitespace) {
            let combined = format!("{cur}{chunk}");
            if combined.trim_end().width() > avail && !cur.trim().is_empty() {
                out.push(format!("{pad}{}", cur.trim_end()));
                cur.clear();
                let rest = chunk.trim_start();
                if rest.is_empty() {
                    continue;
                }
                cur.push_str(rest);
            } else {
                cur.push_str(chunk);
            }
            while cur.trim_end().width() > avail {
                let mut cut = String::new();
                let mut w = 0usize;
                let mut split_at = 0usize;
                for (idx, ch) in cur.char_indices() {
                    let cw = ch.width().unwrap_or(0);
                    if w + cw > avail && !cut.is_empty() {
                        break;
                    }
                    cut.push(ch);
                    w += cw;
                    split_at = idx + ch.len_utf8();
                }
                out.push(format!("{pad}{}", cut.trim_end()));
                cur = cur[split_at..].to_string();
            }
        }
        if !cur.trim().is_empty() {
            out.push(format!("{pad}{}", cur.trim_end()));
        }
    }
    out.join("\n")
}

/// `✔ <msg>` success line (stdout).
pub fn success(styles: &Styles, msg: &str) -> String {
    format!("{} {msg}", styles.paint(styles.ok, "✔"))
}

/// `! <msg>` warning line (stderr or stdout per call site).
pub fn warn(styles: &Styles, msg: &str) -> String {
    format!("{} {msg}", styles.paint(styles.warn, "!"))
}

/// `  hint: <msg>` guidance line (stderr).
pub fn hint(styles: &Styles, msg: &str) -> String {
    styles.paint(styles.dim, &format!("  hint: {msg}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_id_is_char_safe() {
        assert_eq!(short_id("1a2b3c4d-ef56-7890"), "1a2b3c4d");
        assert_eq!(short_id("abc"), "abc");
        assert_eq!(short_id("中文中文中文中文x"), "中文中文中文中文");
    }

    #[test]
    fn tilde_replaces_home_prefix() {
        let home = dirs::home_dir().unwrap();
        let h = home.to_str().unwrap();
        assert_eq!(tilde(&format!("{h}/Code/api")), "~/Code/api");
        assert_eq!(tilde(h), "~");
        assert_eq!(tilde("/tmp/x"), "/tmp/x");
        // A sibling directory sharing the home prefix is not shortened.
        assert_eq!(tilde(&format!("{h}2/x")), format!("{h}2/x"));
    }

    #[test]
    fn rel_time_buckets() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-10T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let at = |s: &str| {
            let t = now - chrono::Duration::seconds(s.parse().unwrap());
            rel_time_at(&t.to_rfc3339(), now)
        };
        assert_eq!(at("30"), "just now");
        assert_eq!(at("300"), "5m ago");
        assert_eq!(at("7200"), "2h ago");
        assert_eq!(at("259200"), "3d ago");
        let old = now - chrono::Duration::days(30);
        assert_eq!(
            rel_time_at(&old.to_rfc3339(), now),
            old.with_timezone(&chrono::Local)
                .format("%Y-%m-%d")
                .to_string()
        );
    }

    #[test]
    fn wrap_indent_wraps_and_indents() {
        let out = wrap_indent("alpha beta gamma delta", 4, 14);
        assert_eq!(out, "    alpha beta\n    gamma\n    delta");
        assert_eq!(wrap_indent("a\n\nb", 2, 40), "  a\n\n  b");
        // CJK double-width characters wrap by display width (avail = 8 cols -> 4 CJK chars).
        let cjk = wrap_indent("中文測試一二三四五六", 2, 10);
        let lines: Vec<&str> = cjk.lines().collect();
        assert_eq!(lines.len(), 3, "{cjk:?}");
        for l in lines {
            assert!(
                unicode_width::UnicodeWidthStr::width(l) <= 10,
                "exceeded display width: {l:?}"
            );
        }
    }

    #[test]
    fn plain_styles_emit_no_ansi() {
        let s = Styles::plain();
        assert!(!status_badge("working", &s).contains('\x1b'));
        assert_eq!(status_badge("working", &s), "● working");
        assert_eq!(success(&s, "done"), "✔ done");
        let c = Styles::colored();
        assert!(status_badge("working", &c).contains('\x1b'));
    }

    #[test]
    fn cjk_titles_align_in_tables() {
        let s = Styles::plain();
        let mut t = table(&["ID", "TITLE"], 60, &s);
        t.add_row(["1a2b3c4d", "中文標題"]);
        t.add_row(["77c0ffee", "Docs pass"]);
        let rendered = t.to_string();
        // Both title cells occupy the same display width column.
        let lines: Vec<&str> = rendered.lines().collect();
        let w = |l: &str| unicode_width::UnicodeWidthStr::width(l);
        let title_lines: Vec<_> = lines
            .iter()
            .filter(|l| l.contains("中文標題") || l.contains("Docs pass"))
            .collect();
        assert_eq!(title_lines.len(), 2);
        assert_eq!(w(title_lines[0]), w(title_lines[1]));
    }
}

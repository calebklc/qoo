//! Small shared widgets: status badges, confirm dialogs and toasts.

use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

/// Colored badge for a slot / agent status wire value.
pub fn status_badge(status: &str) -> Span<'static> {
    let (icon, color) = match status {
        "working" => ("●", Color::Yellow),
        "idle" => ("○", Color::Green),
        "done" => ("✔", Color::Cyan),
        "blocked" => ("⏸", Color::Red),
        "waiting_human" => ("❓", Color::Magenta),
        "running" => ("●", Color::Green),
        "stopped" => ("■", Color::DarkGray),
        "exited" => ("✕", Color::Red),
        _ => ("?", Color::DarkGray),
    };
    let label = format!("{icon} {}", status_label(status));
    Span::styled(label, Style::default().fg(color))
}

/// Localized status label (display only; wire values stay literal).
pub fn status_label(status: &str) -> String {
    let key = format!("status.{status}");
    let translated = rust_i18n::t!(&key);
    if translated == key {
        status.to_string()
    } else {
        translated.to_string()
    }
}

/// A centered modal confirm dialog. Returns the area it occupied.
pub fn confirm_dialog(f: &mut Frame, area: Rect, title: &str, body: &str) {
    let w = 60.min(area.width.saturating_sub(4));
    let h = 9.min(area.height.saturating_sub(2));
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let rect = Rect::new(x, y, w, h);
    f.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" {title} "))
        .border_style(Style::default().fg(Color::Yellow));
    let text = vec![
        Line::from(body.to_string()),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                "[y] ",
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(rust_i18n::t!("common.yes").to_string()),
            Span::raw("   "),
            Span::styled(
                "[n] ",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
            Span::raw(rust_i18n::t!("common.no").to_string()),
        ]),
    ];
    let p = Paragraph::new(text)
        .block(block)
        .wrap(Wrap { trim: true })
        .alignment(Alignment::Left);
    f.render_widget(p, rect);
}

/// A transient toast at the bottom of the screen.
pub fn toast(f: &mut Frame, area: Rect, message: &str) {
    let h = 3.min(area.height);
    let rect = Rect::new(
        area.x,
        area.y + area.height.saturating_sub(h),
        area.width,
        h,
    );
    f.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));
    let p = Paragraph::new(message.to_string())
        .block(block)
        .wrap(Wrap { trim: true });
    f.render_widget(p, rect);
}

/// A titled block with a consistent border style.
pub fn titled_block(title: &str, focused: bool) -> Block<'static> {
    let style = if focused {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    Block::default()
        .borders(Borders::ALL)
        .title(format!(" {title} "))
        .border_style(style)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badges_cover_known_states() {
        for s in [
            "working",
            "idle",
            "blocked",
            "waiting_human",
            "stopped",
            "exited",
            "done",
        ] {
            assert!(!status_badge(s).content.is_empty());
        }
        assert!(status_badge("nonsense").content.starts_with('?'));
    }
}

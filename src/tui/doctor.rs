//! Doctor popup: agent binaries + MCP wiring + herdr integration, with fix
//! actions (configure MCP, install integration). Check aggregation and fix
//! logic live in `crate::doctor`, shared with the CLI.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState};
use ratatui::Frame;

use crate::doctor::{self, Check};
use crate::mission::AppState;

use super::app::Outcome;
use super::widgets;

pub struct DoctorScreen {
    checks: Vec<Check>,
    sel: usize,
    state: ListState,
}

impl DoctorScreen {
    pub fn new(state: &AppState) -> Self {
        let mut s = Self {
            checks: Vec::new(),
            sel: 0,
            state: ListState::default(),
        };
        s.refresh(state);
        s
    }

    pub fn refresh(&mut self, state: &AppState) {
        self.checks = doctor::collect(state);
    }

    pub fn render(&mut self, f: &mut Frame, area: Rect) {
        let items: Vec<ListItem> = self
            .checks
            .iter()
            .map(|c| {
                let badge = if c.ok {
                    Span::styled(
                        format!("✔ {}", rust_i18n::t!("doctor.ok")),
                        Style::default().fg(Color::Green),
                    )
                } else {
                    Span::styled(
                        format!("✕ {}", rust_i18n::t!("doctor.fail")),
                        Style::default().fg(Color::Red),
                    )
                };
                let fix_hint = c
                    .fix
                    .as_ref()
                    .map(|_| format!("  [Enter: {}]", rust_i18n::t!("doctor.fix")))
                    .unwrap_or_default();
                ListItem::new(vec![
                    Line::from(vec![
                        badge,
                        Span::styled(
                            format!("  {}", c.title),
                            Style::default().add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(fix_hint, Style::default().fg(Color::Yellow)),
                    ]),
                    Line::from(Span::styled(
                        format!("    {}", c.detail),
                        Style::default().fg(Color::DarkGray),
                    )),
                ])
            })
            .collect();
        self.state
            .select(Some(self.sel.min(self.checks.len().saturating_sub(1))));
        let list = List::new(items)
            .block(widgets::titled_block(&rust_i18n::t!("doctor.title"), true))
            .highlight_style(Style::default().bg(Color::DarkGray));
        f.render_stateful_widget(list, area, &mut self.state);
    }

    pub fn handle_key(&mut self, key: KeyEvent, state: &AppState) -> Outcome {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.sel = self.sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                if !self.checks.is_empty() {
                    self.sel = (self.sel + 1).min(self.checks.len() - 1);
                }
            }
            KeyCode::Char('R') => {
                self.refresh(state);
                return Outcome::Toast("refreshed".into());
            }
            KeyCode::Enter => {
                if let Some(check) = self.checks.get(self.sel) {
                    if let Some(fix) = &check.fix {
                        let result = doctor::apply(fix);
                        self.refresh(state);
                        return match result {
                            Ok(msg) => Outcome::Toast(msg),
                            Err(e) => Outcome::Toast(format!("fix failed: {e}")),
                        };
                    }
                }
            }
            _ => {}
        }
        Outcome::None
    }
}

/// Plain-text doctor report for the CLI / non-TUI surfaces.
pub fn report_text(state: &AppState) -> String {
    let checks = doctor::collect(state);
    let mut out = String::new();
    for c in &checks {
        out.push_str(&format!(
            "[{}] {} — {}\n",
            if c.ok { "OK" } else { "FAIL" },
            c.title,
            c.detail
        ));
    }
    out
}

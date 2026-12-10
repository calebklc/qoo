//! Mission picker: choose which mission's feed to open (used by `qoo tui feed`
//! when no mission is given and the workspace has more than one).

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState};
use ratatui::Frame;

use crate::db::models::Mission;

use super::app::Outcome;
use super::widgets;

pub struct PickerScreen {
    missions: Vec<Mission>,
    sel: usize,
    state: ListState,
}

impl PickerScreen {
    pub fn new(missions: Vec<Mission>) -> Self {
        Self {
            missions,
            sel: 0,
            state: ListState::default(),
        }
    }

    pub fn render(&mut self, f: &mut Frame, area: Rect) {
        let items: Vec<ListItem> = self
            .missions
            .iter()
            .map(|m| {
                ListItem::new(vec![
                    Line::from(Span::styled(
                        m.title.clone(),
                        Style::default().add_modifier(Modifier::BOLD),
                    )),
                    Line::from(Span::styled(
                        format!("  {} · {}", m.status.as_str(), m.cwd),
                        Style::default().fg(Color::DarkGray),
                    )),
                ])
            })
            .collect();
        self.state
            .select(Some(self.sel.min(self.missions.len().saturating_sub(1))));
        let list = List::new(items)
            .block(widgets::titled_block(&rust_i18n::t!("feed.title"), true))
            .highlight_style(Style::default().bg(Color::DarkGray));
        f.render_stateful_widget(list, area, &mut self.state);
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Outcome {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.sel = self.sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                if !self.missions.is_empty() {
                    self.sel = (self.sel + 1).min(self.missions.len() - 1);
                }
            }
            KeyCode::Enter => {
                if let Some(m) = self.missions.get(self.sel) {
                    return Outcome::OpenFeed(m.id.clone());
                }
            }
            _ => {}
        }
        Outcome::None
    }
}

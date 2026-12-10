//! Mission feed: crew roster (left), scrollable feed (right), composer
//! (bottom). ask_human questions render selectable answer cards.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;
use tui_textarea::TextArea;

use crate::db::models::{EventType, FeedEvent, Mission, MissionSlot, SlotState};
use crate::mission::{self, AppState};

use super::app::{is_ctrl, EditKind, Outcome};
use super::{markdown, widgets};

pub struct FeedScreen {
    pub mission_id: String,
    pub mission: Option<Mission>,
    pub slots: Vec<MissionSlot>,
    pub events: Vec<FeedEvent>,
    live_status: HashMap<String, String>,
    queued: HashMap<String, i64>,
    pub roster_sel: usize,
    roster_state: ListState,
    feed_scroll: u16,
    auto_tail: bool,
    pub composer: TextArea<'static>,
    pub composer_focused: bool,
    pub nudge: bool,
    data_version: i64,
    last_status_poll: Instant,
    /// Option-card reply mode for an unresolved ask_human event.
    reply: Option<ReplyState>,
    /// Free-text reply mode: composer submits `human_reply` for this event.
    reply_to_event: Option<i64>,
    confirm: Option<Confirm>,
}

struct ReplyState {
    event_id: i64,
    options: Vec<crate::db::models::FeedOption>,
    sel: usize,
    chosen: Vec<bool>,
}

#[derive(Clone, Copy)]
enum Confirm {
    CleanupWorktrees,
    Archive,
}

impl FeedScreen {
    pub fn new(state: &AppState, mission_id: String) -> Self {
        let mut s = Self {
            mission_id,
            mission: None,
            slots: Vec::new(),
            events: Vec::new(),
            live_status: HashMap::new(),
            queued: HashMap::new(),
            roster_sel: 0,
            roster_state: ListState::default(),
            feed_scroll: 0,
            auto_tail: true,
            composer: TextArea::default(),
            composer_focused: false,
            nudge: true,
            data_version: -1,
            last_status_poll: Instant::now() - Duration::from_secs(2),
            reply: None,
            reply_to_event: None,
            confirm: None,
        };
        s.composer
            .set_placeholder_text(rust_i18n::t!("feed.message_crew").to_string());
        s.refresh(state);
        s
    }

    pub fn composer_active(&self) -> bool {
        self.composer_focused
    }

    pub fn captures_text(&self) -> bool {
        self.composer_focused
    }

    pub fn has_overlay(&self) -> bool {
        self.reply.is_some() || self.confirm.is_some()
    }

    /// True while an option-card reply is open (for tests).
    pub fn in_reply(&self) -> bool {
        self.reply.is_some()
    }

    /// True while a free-text reply is being composed (for tests).
    pub fn in_free_reply(&self) -> bool {
        self.reply_to_event.is_some()
    }

    pub fn on_editor_done(
        &mut self,
        kind: EditKind,
        path: &Path,
        result: Result<(), String>,
    ) -> Option<String> {
        if kind != EditKind::Composer {
            return None;
        }
        if let Ok(content) = std::fs::read_to_string(path) {
            self.composer = TextArea::from(content.lines().map(String::from).collect::<Vec<_>>());
        }
        let _ = std::fs::remove_file(path);
        result.err().map(|e| format!("editor failed: {e}"))
    }

    pub fn refresh(&mut self, state: &AppState) {
        let dv = state.db.data_version().unwrap_or(0);
        if dv != self.data_version {
            self.data_version = dv;
            self.mission = state.db.get_mission(&self.mission_id).ok();
            self.slots = state.db.mission_slots(&self.mission_id).unwrap_or_default();
            self.events = state
                .db
                .list_feed(&self.mission_id, 0, 500)
                .unwrap_or_default();
            self.queued.clear();
            for slot in &self.slots {
                let n = state.db.pending_nudge_count(&slot.id).unwrap_or(0);
                if n > 0 {
                    self.queued.insert(slot.id.clone(), n);
                }
            }
        }
        if self.last_status_poll.elapsed() >= Duration::from_secs(1) {
            self.last_status_poll = Instant::now();
            if let Some(m) = &self.mission {
                if let Some(ws) = &m.herdr_workspace_id {
                    if let Ok(panes) = state.herdr.pane_list(ws) {
                        self.live_status = panes
                            .into_iter()
                            .map(|p| (p.pane_id, p.agent_status))
                            .collect();
                    }
                }
            }
        }
    }

    pub fn tick(&mut self, state: &AppState) {
        self.refresh(state);
    }

    fn slot_status(&self, slot: &MissionSlot) -> String {
        if slot.state == SlotState::WaitingHuman {
            return "waiting_human".into();
        }
        slot.herdr_pane_id
            .as_deref()
            .and_then(|p| self.live_status.get(p))
            .filter(|s| s.as_str() != "unknown")
            .cloned()
            .unwrap_or_else(|| slot.state.as_str().to_string())
    }

    pub fn render(&mut self, f: &mut Frame, area: Rect, _state: &AppState) {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(5), Constraint::Length(3)])
            .split(area);
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(32), Constraint::Percentage(68)])
            .split(rows[0]);

        self.render_roster(f, cols[0]);
        self.render_feed(f, cols[1]);
        self.render_composer(f, rows[1]);

        if let Some(confirm) = self.confirm {
            let (title, body) = match confirm {
                Confirm::CleanupWorktrees => (
                    rust_i18n::t!("feed.cleanup_worktrees").to_string(),
                    "Remove slot worktrees? Git branches are preserved.".to_string(),
                ),
                Confirm::Archive => (
                    rust_i18n::t!("feed.archive").to_string(),
                    "Archive this mission and stop its slots?".to_string(),
                ),
            };
            widgets::confirm_dialog(f, area, &title, &body);
        }
    }

    fn render_roster(&mut self, f: &mut Frame, area: Rect) {
        let title = self
            .mission
            .as_ref()
            .map(|m| m.title.clone())
            .unwrap_or_else(|| rust_i18n::t!("feed.roster").to_string());
        let items: Vec<ListItem> = self
            .slots
            .iter()
            .map(|slot| {
                let status = self.slot_status(slot);
                let lead = if slot.is_lead { "★ " } else { "  " };
                let queued = self
                    .queued
                    .get(&slot.id)
                    .map(|n| format!(" [{n} queued]"))
                    .unwrap_or_default();
                let branch = slot
                    .worktree_branch
                    .as_deref()
                    .map(|b| format!(" ⎇ {b}"))
                    .unwrap_or_default();
                let line = Line::from(vec![
                    Span::raw(lead),
                    Span::styled(
                        format!("@{}", slot.slot_name),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(format!("  {}", slot.role_name)),
                ]);
                let line2 = Line::from(vec![
                    Span::raw("  "),
                    widgets::status_badge(&status),
                    Span::styled(branch, Style::default().fg(Color::DarkGray)),
                    Span::styled(queued, Style::default().fg(Color::Yellow)),
                ]);
                ListItem::new(vec![line, line2])
            })
            .collect();
        self.roster_state.select(Some(
            self.roster_sel.min(self.slots.len().saturating_sub(1)),
        ));
        let list = List::new(items)
            .block(widgets::titled_block(&title, !self.composer_focused))
            .highlight_style(
                Style::default()
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            );
        f.render_stateful_widget(list, area, &mut self.roster_state);
    }

    fn render_feed(&mut self, f: &mut Frame, area: Rect) {
        let mut lines: Vec<Line> = Vec::new();
        if self.events.is_empty() {
            lines.push(Line::from(Span::styled(
                rust_i18n::t!("feed.empty").to_string(),
                Style::default().fg(Color::DarkGray),
            )));
        }
        for ev in &self.events {
            lines.extend(self.event_lines(ev));
            lines.push(Line::from(""));
        }
        // Auto-tail using the wrapped line count so long markdown lines stay visible.
        let inner_height = area.height.saturating_sub(2) as usize;
        let inner_width = area.width.saturating_sub(2);
        if self.auto_tail {
            let total = wrapped_line_count(&lines, inner_width);
            self.feed_scroll = total.saturating_sub(inner_height) as u16;
        }
        let title = rust_i18n::t!("feed.events").to_string();
        let p = Paragraph::new(lines)
            .block(widgets::titled_block(&title, false))
            .wrap(Wrap { trim: false })
            .scroll((self.feed_scroll, 0));
        f.render_widget(p, area);
    }

    fn event_lines(&self, ev: &FeedEvent) -> Vec<Line<'static>> {
        let color = match ev.event_type {
            EventType::Handoff => Color::Cyan,
            EventType::AskHuman => Color::Magenta,
            EventType::HumanReply => Color::Green,
            EventType::UserMessage => Color::Blue,
            EventType::Update => Color::White,
            EventType::System => Color::DarkGray,
        };
        let from = ev.from_slot.clone().unwrap_or_else(|| "system".into());
        let to = ev.to_slot.clone().unwrap_or_default();
        let header = match ev.event_type {
            EventType::Handoff => {
                rust_i18n::t!("feed.event.handoff", from = from, to = to).to_string()
            }
            EventType::AskHuman => rust_i18n::t!("feed.event.ask_human", from = from).to_string(),
            EventType::HumanReply => rust_i18n::t!("feed.event.human_reply", to = to).to_string(),
            EventType::UserMessage => rust_i18n::t!(
                "feed.event.user_message",
                to = if to.is_empty() {
                    "@all".to_string()
                } else {
                    to.clone()
                }
            )
            .to_string(),
            EventType::Update => rust_i18n::t!("feed.event.update", from = from).to_string(),
            EventType::System => rust_i18n::t!("feed.event.system").to_string(),
        };
        let ts = relative_time(&ev.created_at);
        let mut out = vec![Line::from(vec![
            Span::styled(
                format!("▌ {header}"),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  {ts}"), Style::default().fg(Color::DarkGray)),
            if ev.event_type == EventType::AskHuman && ev.resolved {
                Span::styled(
                    format!("  ✔ {}", rust_i18n::t!("feed.resolved")),
                    Style::default().fg(Color::Green),
                )
            } else {
                Span::raw("")
            },
        ])];
        // Summary (markdown) + details.
        let summary = markdown::render(&ev.summary);
        for l in summary.lines {
            out.push(l);
        }
        if !ev.details.is_empty() {
            for l in markdown::render(&ev.details).lines {
                out.push(l);
            }
        }
        // ask_human option cards (with group headers).
        if ev.event_type == EventType::AskHuman && !ev.options.is_empty() {
            let in_reply = self
                .reply
                .as_ref()
                .map(|r| r.event_id == ev.id)
                .unwrap_or(false);
            let mut last_group = String::new();
            for (i, opt) in ev.options.iter().enumerate() {
                if !opt.group.is_empty() && opt.group != last_group {
                    let label = if opt.group_title.is_empty() {
                        opt.group.clone()
                    } else {
                        opt.group_title.clone()
                    };
                    out.push(Line::from(Span::styled(
                        format!("  ── {label} ──"),
                        Style::default()
                            .fg(Color::Magenta)
                            .add_modifier(Modifier::BOLD),
                    )));
                    last_group = opt.group.clone();
                }
                let chosen = self
                    .reply
                    .as_ref()
                    .filter(|r| r.event_id == ev.id)
                    .map(|r| r.chosen.get(i).copied().unwrap_or(false))
                    .unwrap_or(false);
                let cursor = in_reply && self.reply.as_ref().map(|r| r.sel == i).unwrap_or(false);
                let mark = if chosen { "◉" } else { "○" };
                let rec = if opt.recommended {
                    format!(" ({})", rust_i18n::t!("feed.recommended"))
                } else {
                    String::new()
                };
                let style = if cursor {
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::Magenta)
                };
                out.push(Line::from(Span::styled(
                    format!("  {mark} [{}] {}{rec}", opt.key, opt.label),
                    style,
                )));
                if !opt.description.is_empty() {
                    out.push(Line::from(Span::styled(
                        format!("      {}", opt.description),
                        Style::default().fg(Color::DarkGray),
                    )));
                }
            }
            if !ev.resolved {
                out.push(Line::from(Span::styled(
                    format!("  ❓ {}", rust_i18n::t!("feed.needs_input")),
                    Style::default().fg(Color::Magenta),
                )));
            }
        }
        out
    }

    fn render_composer(&mut self, f: &mut Frame, area: Rect) {
        let nudge = if self.nudge { "nudge:on" } else { "nudge:off" };
        let title = if let Some(id) = self.reply_to_event {
            let from = self
                .events
                .iter()
                .find(|e| e.id == id)
                .and_then(|e| e.from_slot.clone())
                .unwrap_or_default();
            format!("Reply to #{id} (@{from}) · {nudge} · Esc cancel")
        } else {
            let target = self.composer_target_label();
            format!("{target} · {nudge} · {}", rust_i18n::t!("feed.send_hint"))
        };
        self.composer
            .set_block(widgets::titled_block(&title, self.composer_focused));
        self.composer.set_cursor_line_style(Style::default());
        f.render_widget(&self.composer, area);
    }

    fn composer_target_label(&self) -> String {
        let text = self.composer.lines().join("\n");
        if text.strip_prefix("@all").is_some() {
            return rust_i18n::t!("feed.target_all").to_string();
        }
        if text.starts_with('@') {
            if let Some(name) = text.split_whitespace().next() {
                return name.to_string();
            }
        }
        self.slots
            .get(self.roster_sel)
            .map(|s| format!("@{}", s.slot_name))
            .unwrap_or_else(|| rust_i18n::t!("feed.target_all").to_string())
    }

    pub fn handle_key(&mut self, key: KeyEvent, state: &AppState) -> Outcome {
        // Confirm dialog takes priority.
        if let Some(confirm) = self.confirm {
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.confirm = None;
                    return self.run_confirm(confirm, state);
                }
                _ => {
                    self.confirm = None;
                    return Outcome::None;
                }
            }
        }
        // Option-card reply mode for ask_human.
        if self.reply.is_some() {
            return self.handle_reply_key(key, state);
        }
        if self.composer_focused {
            if key.code == KeyCode::Esc {
                self.composer_focused = false;
                self.reply_to_event = None;
                return Outcome::None;
            }
            if is_ctrl(&key, 'n') {
                self.nudge = !self.nudge;
                return Outcome::Toast(format!("nudge: {}", self.nudge));
            }
            if key.code == KeyCode::Enter
                && !key
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::SHIFT)
            {
                return self.send(state);
            }
            if is_ctrl(&key, 'e') {
                return self.open_editor();
            }
            self.composer.input(key);
            return Outcome::None;
        }
        // Roster / feed navigation and commands.
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => {
                self.composer_focused = true;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.roster_sel = self.roster_sel.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !self.slots.is_empty() {
                    self.roster_sel = (self.roster_sel + 1).min(self.slots.len() - 1);
                }
            }
            KeyCode::PageUp => {
                self.feed_scroll = self.feed_scroll.saturating_sub(5);
                self.auto_tail = false;
            }
            KeyCode::PageDown => {
                self.feed_scroll = self.feed_scroll.saturating_add(5);
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.auto_tail = true;
            }
            KeyCode::Char('s') => return self.slot_action(state, SlotAction::Start),
            KeyCode::Char('x') => return self.slot_action(state, SlotAction::Stop),
            KeyCode::Char('r') => return self.slot_action(state, SlotAction::Restart),
            KeyCode::Char('n') => return self.slot_action(state, SlotAction::Nudge),
            KeyCode::Char('N') => {
                self.nudge = !self.nudge;
                return Outcome::Toast(format!("nudge: {}", self.nudge));
            }
            KeyCode::Char('f') => {
                self.focus_slot(state);
            }
            KeyCode::Enter => return self.focus_or_reply(state),
            KeyCode::Char('A') => {
                if let Some(m) = &self.mission {
                    let new = !m.auto_nudge;
                    let _ = state.db.set_auto_nudge(&m.id, new);
                    self.data_version = -1;
                    return Outcome::Toast(format!("auto-nudge: {new}"));
                }
            }
            KeyCode::Char('W') => self.confirm = Some(Confirm::CleanupWorktrees),
            KeyCode::Char('X') => self.confirm = Some(Confirm::Archive),
            KeyCode::Char('i') => {
                self.composer_focused = true;
            }
            _ => {}
        }
        Outcome::None
    }

    fn handle_reply_key(&mut self, key: KeyEvent, state: &AppState) -> Outcome {
        let Some(reply) = &mut self.reply else {
            return Outcome::None;
        };
        match key.code {
            KeyCode::Esc => {
                self.reply = None;
            }
            KeyCode::Char('t') => {
                // Switch to a free-text note for this question.
                let id = reply.event_id;
                self.reply = None;
                self.reply_to_event = Some(id);
                self.composer_focused = true;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                reply.sel = reply.sel.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !reply.options.is_empty() {
                    reply.sel = (reply.sel + 1).min(reply.options.len() - 1);
                }
            }
            KeyCode::Char(' ') => {
                if let Some(c) = reply.chosen.get_mut(reply.sel) {
                    *c = !*c;
                }
            }
            KeyCode::Enter => {
                let event_id = reply.event_id;
                let chosen: Vec<String> = reply
                    .options
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| reply.chosen.get(*i).copied().unwrap_or(false))
                    .map(|(_, o)| format!("{}: {}", o.key, o.label))
                    .collect();
                let message = if chosen.is_empty() {
                    reply
                        .options
                        .get(reply.sel)
                        .map(|o| format!("{}: {}", o.key, o.label))
                        .unwrap_or_default()
                } else {
                    chosen.join("; ")
                };
                self.reply = None;
                if !message.is_empty() {
                    return self.submit_reply(state, event_id, &message);
                }
            }
            _ => {}
        }
        Outcome::None
    }

    fn submit_reply(&mut self, state: &AppState, event_id: i64, message: &str) -> Outcome {
        match mission::human_reply(state, &self.mission_id, event_id, message) {
            Ok(_) => {
                self.data_version = -1;
                Outcome::Toast("reply sent".into())
            }
            Err(e) => Outcome::Toast(format!("reply failed: {e}")),
        }
    }

    fn focus_or_reply(&mut self, state: &AppState) -> Outcome {
        // If the latest unresolved ask_human exists, offer reply mode.
        if let Some(ev) = self
            .events
            .iter()
            .rev()
            .find(|e| e.event_type == EventType::AskHuman && !e.resolved)
        {
            if !ev.options.is_empty() {
                self.reply = Some(ReplyState {
                    event_id: ev.id,
                    options: ev.options.clone(),
                    sel: ev.options.iter().position(|o| o.recommended).unwrap_or(0),
                    chosen: vec![false; ev.options.len()],
                });
            } else {
                // Free-text question: compose a reply directly.
                self.reply_to_event = Some(ev.id);
                self.composer_focused = true;
            }
            return Outcome::None;
        }
        // Otherwise focus the selected slot pane.
        self.focus_slot(state);
        Outcome::None
    }

    fn focus_slot(&self, state: &AppState) {
        if let Some(slot) = self.slots.get(self.roster_sel) {
            if let Some(pane) = &slot.herdr_pane_id {
                // Agent focus fails on shell/stopped panes; fall back to the tab.
                if state.herdr.agent_focus(pane).is_err() {
                    if let Ok(Some(info)) = state.herdr.pane_get(pane) {
                        let _ = state.herdr.tab_focus(&info.tab_id);
                    }
                }
            }
        }
    }

    fn slot_action(&mut self, state: &AppState, action: SlotAction) -> Outcome {
        let Some(slot) = self.slots.get(self.roster_sel) else {
            return Outcome::None;
        };
        let name = slot.slot_name.clone();
        let result = match action {
            SlotAction::Start => mission::start_slot(state, &self.mission_id, &name).map(|_| ()),
            SlotAction::Stop => mission::stop_slot(state, &self.mission_id, &name).map(|_| ()),
            SlotAction::Restart => {
                mission::restart_slot(state, &self.mission_id, &name).map(|_| ())
            }
            SlotAction::Nudge => {
                let text = "[qoo message from human]: please continue".to_string();
                mission::nudge_slot(state, &self.mission_id, &name, &text).map(|_| ())
            }
        };
        self.data_version = -1;
        match result {
            Ok(()) => Outcome::Toast(format!("@{name}: {action:?}")),
            Err(e) => Outcome::Toast(format!("@{name} failed: {e}")),
        }
    }

    fn run_confirm(&mut self, confirm: Confirm, state: &AppState) -> Outcome {
        let result = match confirm {
            Confirm::CleanupWorktrees => mission::cleanup_worktrees(state, &self.mission_id)
                .map(|v| Outcome::Toast(format!("removed {} worktrees", v.len()))),
            Confirm::Archive => mission::archive_mission(state, &self.mission_id).map(|_| {
                // Exit cleanly when running inside the feed pane; herdr closes the pane.
                Outcome::Quit
            }),
        };
        self.data_version = -1;
        match result {
            Ok(outcome) => outcome,
            Err(e) => Outcome::Toast(format!("failed: {e}")),
        }
    }

    fn send(&mut self, state: &AppState) -> Outcome {
        let text = self.composer.lines().join("\n").trim().to_string();
        if text.is_empty() {
            return Outcome::None;
        }
        // Free-text reply to a specific ask_human question.
        if let Some(event_id) = self.reply_to_event {
            self.reply_to_event = None;
            self.composer = TextArea::default();
            self.composer
                .set_placeholder_text(rust_i18n::t!("feed.message_crew").to_string());
            self.composer_focused = false;
            return self.submit_reply(state, event_id, &text);
        }
        let (target, message) = self.parse_target(&text);
        if message.trim().is_empty() {
            return Outcome::Toast("empty message — type something after the @target".into());
        }
        let result = mission::user_message(
            state,
            &self.mission_id,
            target.as_deref(),
            &message,
            self.nudge,
        );
        self.composer = TextArea::default();
        self.composer
            .set_placeholder_text(rust_i18n::t!("feed.message_crew").to_string());
        self.data_version = -1;
        match result {
            Ok(_) => Outcome::Toast("message sent".into()),
            Err(e) => Outcome::Toast(format!("send failed: {e}")),
        }
    }

    fn parse_target(&self, text: &str) -> (Option<String>, String) {
        if let Some(rest) = text.strip_prefix("@all") {
            return (None, rest.trim().to_string());
        }
        if text.starts_with('@') {
            let mut parts = text.splitn(2, char::is_whitespace);
            let token = parts.next().unwrap_or("");
            let rest = parts.next().unwrap_or("").trim().to_string();
            let name = token.trim_start_matches('@').to_string();
            if self.slots.iter().any(|s| s.slot_name == name) {
                return (Some(name), rest);
            }
        }
        // Default: the selected roster slot.
        let target = self.slots.get(self.roster_sel).map(|s| s.slot_name.clone());
        (target, text.to_string())
    }

    fn open_editor(&mut self) -> Outcome {
        let tmp = std::env::temp_dir().join(format!("qoo-compose-{}.md", std::process::id()));
        let current = self.composer.lines().join("\n");
        let _ = std::fs::write(&tmp, &current);
        Outcome::EditFile {
            path: tmp,
            kind: EditKind::Composer,
        }
    }
}

#[derive(Debug)]
enum SlotAction {
    Start,
    Stop,
    Restart,
    Nudge,
}

fn wrapped_line_count(lines: &[Line<'_>], width: u16) -> usize {
    let w = width.max(1) as usize;
    lines.iter().map(|l| l.width().max(1).div_ceil(w)).sum()
}

fn relative_time(created_at: &str) -> String {
    let Ok(ts) = chrono::DateTime::parse_from_rfc3339(created_at) else {
        return String::new();
    };
    let delta = chrono::Utc::now().signed_duration_since(ts.with_timezone(&chrono::Utc));
    let secs = delta.num_seconds();
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86400)
    }
}

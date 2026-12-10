//! New-mission popup: crew picker → form (title/goal/cwd + per-slot overrides)
//! → launch progress. Model lists come from adapter discovery (300 s cache).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;
use tui_textarea::TextArea;

use crate::adapters::{self, models::AdapterModelCatalog};
use crate::catalog::CrewDef;
use crate::db::models::SlotOverride;
use crate::mission::{self, AppState, CreateMissionReq};

use super::app::{EditKind, Outcome};
use super::widgets;

enum Step {
    CrewPicker,
    Form,
    Done(String),
}

pub struct LaunchScreen {
    step: Step,
    crews: Vec<(String, CrewDef)>,
    crew_sel: usize,
    crew_state: ListState,
    // Form fields.
    title: TextArea<'static>,
    goal: TextArea<'static>,
    cwd: String,
    workspace_id: Option<String>,
    auto_start: bool,
    auto_nudge: bool,
    overrides: Vec<SlotOverride>,
    /// Per-slot adapter/model/effort option lists.
    models: HashMap<String, AdapterModelCatalog>,
    model_fetched: HashMap<String, Instant>,
    field: usize,
    launching: bool,
}

impl LaunchScreen {
    pub fn new(state: &AppState) -> Self {
        let crews: Vec<(String, CrewDef)> = state
            .catalog()
            .map(|c| {
                c.crews
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let cwd = std::env::var("HERDR_WORKSPACE_CWD")
            .ok()
            .or_else(|| {
                std::env::var("HERDR_PLUGIN_CONTEXT_JSON")
                    .ok()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                    .and_then(|v| {
                        v.get("workspace_cwd")
                            .and_then(|c| c.as_str())
                            .map(String::from)
                    })
            })
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
            });
        let workspace_id = context_workspace_id();
        let mut title = TextArea::default();
        title.set_placeholder_text(rust_i18n::t!("launch.title_placeholder").to_string());
        let mut goal = TextArea::default();
        goal.set_placeholder_text(rust_i18n::t!("launch.goal_placeholder").to_string());
        Self {
            step: Step::CrewPicker,
            crews,
            crew_sel: 0,
            crew_state: ListState::default(),
            title,
            goal,
            cwd,
            workspace_id,
            auto_start: state.settings.runtime.default_auto_start,
            auto_nudge: state.settings.runtime.default_auto_nudge,
            overrides: Vec::new(),
            models: HashMap::new(),
            model_fetched: HashMap::new(),
            field: 0,
            launching: false,
        }
    }

    fn selected_crew(&self) -> Option<&CrewDef> {
        self.crews.get(self.crew_sel).map(|(_, c)| c)
    }

    fn enter_form(&mut self, state: &AppState) {
        if let Some(crew) = self.selected_crew().cloned() {
            self.overrides = crew
                .slots
                .iter()
                .map(|cs| SlotOverride {
                    slot_name: cs.name.clone(),
                    adapter: None,
                    model: None,
                    effort: None,
                    use_worktree: None,
                })
                .collect();
            // Warm model discovery for the crew's adapters.
            let adapters: Vec<String> = crew
                .slots
                .iter()
                .map(|cs| {
                    let role = state.catalog().ok().and_then(|c| c.role(&cs.role).ok());
                    if cs.adapter.is_empty() {
                        role.map(|r| r.adapter.clone()).unwrap_or_default()
                    } else {
                        cs.adapter.clone()
                    }
                })
                .collect();
            for a in adapters {
                self.fetch_models(state, &a);
            }
        }
        self.step = Step::Form;
        self.field = 0;
    }

    fn fetch_models(&mut self, state: &AppState, adapter: &str) {
        if adapter.is_empty() || adapter == "shell" || adapter == "custom" {
            return;
        }
        if let Some(at) = self.model_fetched.get(adapter) {
            if at.elapsed() < Duration::from_secs(300) {
                return;
            }
        }
        let binary = state.settings.agent(adapter).binary;
        let binary = if binary.is_empty() {
            None
        } else {
            Some(binary.as_str())
        };
        let catalog = state.rt().block_on(adapters::models::discover_models(
            &state.config,
            adapter,
            binary,
        ));
        self.models.insert(adapter.to_string(), catalog);
        self.model_fetched
            .insert(adapter.to_string(), Instant::now());
    }

    pub fn tick(&mut self, _state: &AppState) {}

    pub fn captures_text(&self) -> bool {
        matches!(self.step, Step::Form) && matches!(self.field, 0 | 1)
    }

    pub fn has_overlay(&self) -> bool {
        matches!(self.step, Step::Form)
    }

    /// True when showing the crew picker (for tests).
    pub fn at_picker(&self) -> bool {
        matches!(self.step, Step::CrewPicker)
    }

    /// True when in the form step (for tests).
    pub fn in_form(&self) -> bool {
        matches!(self.step, Step::Form)
    }

    pub fn title_text(&self) -> String {
        self.title.lines().join("\n")
    }

    pub fn goal_text(&self) -> String {
        self.goal.lines().join("\n")
    }

    pub fn render(&mut self, f: &mut Frame, area: Rect, state: &AppState) {
        match &self.step {
            Step::CrewPicker => self.render_picker(f, area),
            Step::Form => self.render_form(f, area, state),
            Step::Done(msg) => {
                let p = Paragraph::new(msg.clone())
                    .block(widgets::titled_block(&rust_i18n::t!("launch.title"), true))
                    .wrap(Wrap { trim: true });
                f.render_widget(p, area);
            }
        }
    }

    fn render_picker(&mut self, f: &mut Frame, area: Rect) {
        let items: Vec<ListItem> = self
            .crews
            .iter()
            .map(|(_, c)| {
                ListItem::new(vec![
                    Line::from(Span::styled(
                        c.name.clone(),
                        Style::default().add_modifier(Modifier::BOLD),
                    )),
                    Line::from(Span::styled(
                        format!(
                            "  {} · {}",
                            rust_i18n::t!("launch.slots", count = c.slots.len()),
                            c.description
                        ),
                        Style::default().fg(Color::DarkGray),
                    )),
                ])
            })
            .collect();
        self.crew_state.select(Some(self.crew_sel));
        let title = rust_i18n::t!("launch.crew").to_string();
        if items.is_empty() {
            let p = Paragraph::new(rust_i18n::t!("launch.no_crews").to_string())
                .block(widgets::titled_block(&title, true));
            f.render_widget(p, area);
            return;
        }
        let list = List::new(items)
            .block(widgets::titled_block(&title, true))
            .highlight_style(Style::default().bg(Color::DarkGray));
        f.render_stateful_widget(list, area, &mut self.crew_state);
    }

    fn render_form(&mut self, f: &mut Frame, area: Rect, state: &AppState) {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3), // title
                Constraint::Length(5), // goal
                Constraint::Length(3), // cwd
                Constraint::Length(3), // toggles
                Constraint::Min(4),    // per-slot
                Constraint::Length(3), // launch
            ])
            .split(area);

        self.title.set_block(widgets::titled_block(
            &rust_i18n::t!("launch.mission_title"),
            self.field == 0,
        ));
        f.render_widget(&self.title, rows[0]);
        self.goal.set_block(widgets::titled_block(
            &rust_i18n::t!("launch.goal"),
            self.field == 1,
        ));
        f.render_widget(&self.goal, rows[1]);

        let cwd_line = Line::from(vec![
            Span::styled(
                format!("{}: ", rust_i18n::t!("launch.cwd")),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::raw(self.cwd.clone()),
        ]);
        f.render_widget(
            Paragraph::new(cwd_line).block(widgets::titled_block("", self.field == 2)),
            rows[2],
        );

        let toggles = Line::from(vec![
            Span::styled(
                format!(
                    "[{}] {}  ",
                    if self.auto_start { "x" } else { " " },
                    rust_i18n::t!("launch.auto_start")
                ),
                if self.field == 3 {
                    Style::default().fg(Color::Cyan)
                } else {
                    Style::default()
                },
            ),
            Span::styled(
                format!(
                    "[{}] {}",
                    if self.auto_nudge { "x" } else { " " },
                    rust_i18n::t!("launch.auto_nudge")
                ),
                if self.field == 4 {
                    Style::default().fg(Color::Cyan)
                } else {
                    Style::default()
                },
            ),
        ]);
        f.render_widget(
            Paragraph::new(toggles).block(widgets::titled_block(
                "",
                self.field == 3 || self.field == 4,
            )),
            rows[3],
        );

        self.render_slots(f, rows[4], state);

        let launch_label = if self.launching {
            rust_i18n::t!("launch.launching").to_string()
        } else {
            rust_i18n::t!("launch.launch").to_string()
        };
        let style = if self.field == self.launch_field() {
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::DarkGray)
        };
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(format!("▶ {launch_label}"), style)))
                .block(widgets::titled_block("", self.field == self.launch_field())),
            rows[5],
        );
    }

    fn render_slots(&mut self, f: &mut Frame, area: Rect, state: &AppState) {
        let Some(crew) = self.selected_crew() else {
            return;
        };
        let mut lines: Vec<Line> = Vec::new();
        for (i, cs) in crew.slots.iter().enumerate() {
            let ov = &self.overrides[i];
            let role = state.catalog().ok().and_then(|c| c.role(&cs.role).ok());
            let base_adapter = if cs.adapter.is_empty() {
                role.map(|r| r.adapter.clone()).unwrap_or_default()
            } else {
                cs.adapter.clone()
            };
            let adapter = ov.adapter.clone().unwrap_or(base_adapter.clone());
            let model = ov
                .model
                .clone()
                .unwrap_or_else(|| rust_i18n::t!("launch.adapter_default").to_string());
            let effort = ov
                .effort
                .clone()
                .unwrap_or_else(|| rust_i18n::t!("launch.adapter_default").to_string());
            let wt = ov.use_worktree.unwrap_or(cs.worktree);
            // Field indices: 5 + i*4 .. +3
            let base = 5 + i * 4;
            let hl = |idx: usize| {
                if self.field == idx {
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                }
            };
            lines.push(Line::from(vec![
                Span::styled(
                    format!("@{} ", cs.name),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{}:{} ", rust_i18n::t!("launch.adapter"), adapter),
                    hl(base),
                ),
                Span::styled(
                    format!("{}:{} ", rust_i18n::t!("launch.model"), model),
                    hl(base + 1),
                ),
                Span::styled(
                    format!("{}:{} ", rust_i18n::t!("launch.effort"), effort),
                    hl(base + 2),
                ),
                Span::styled(
                    format!(
                        "{}:[{}]",
                        rust_i18n::t!("launch.worktree"),
                        if wt { "x" } else { " " }
                    ),
                    hl(base + 3),
                ),
            ]));
        }
        f.render_widget(
            Paragraph::new(lines)
                .block(widgets::titled_block(
                    &rust_i18n::t!("launch.per_slot"),
                    (5..self.launch_field()).contains(&self.field),
                ))
                .wrap(Wrap { trim: false }),
            area,
        );
    }

    fn launch_field(&self) -> usize {
        5 + self.overrides.len() * 4
    }

    pub fn handle_key(&mut self, key: KeyEvent, state: &AppState) -> Outcome {
        match self.step {
            Step::CrewPicker => match key.code {
                KeyCode::Up | KeyCode::Char('k') => self.crew_sel = self.crew_sel.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    if !self.crews.is_empty() {
                        self.crew_sel = (self.crew_sel + 1).min(self.crews.len() - 1);
                    }
                }
                KeyCode::Enter => self.enter_form(state),
                KeyCode::Esc => return Outcome::Quit,
                _ => {}
            },
            Step::Form => return self.handle_form_key(key, state),
            Step::Done(_) => {
                if matches!(key.code, KeyCode::Enter | KeyCode::Esc) {
                    return Outcome::Quit;
                }
            }
        }
        Outcome::None
    }

    fn handle_form_key(&mut self, key: KeyEvent, state: &AppState) -> Outcome {
        let nfields = self.launch_field() + 1;
        // Text fields capture input.
        if self.field == 0 {
            if key.code == KeyCode::Enter || key.code == KeyCode::Tab {
                self.field = 1;
                return Outcome::None;
            }
            if key.code == KeyCode::Esc {
                self.step = Step::CrewPicker;
                return Outcome::None;
            }
            self.title.input(key);
            return Outcome::None;
        }
        if self.field == 1 {
            if key.code == KeyCode::Tab
                || (key.code == KeyCode::Enter
                    && key
                        .modifiers
                        .contains(crossterm::event::KeyModifiers::CONTROL))
            {
                self.field = 2;
                return Outcome::None;
            }
            if key.code == KeyCode::Esc {
                self.field = 0;
                return Outcome::None;
            }
            self.goal.input(key);
            return Outcome::None;
        }
        match key.code {
            KeyCode::Tab | KeyCode::Down => self.field = (self.field + 1) % nfields,
            KeyCode::BackTab | KeyCode::Up => self.field = (self.field + nfields - 1) % nfields,
            KeyCode::Esc => {
                self.step = Step::CrewPicker;
            }
            KeyCode::Enter => {
                if self.field == self.launch_field() {
                    return self.launch(state);
                }
                if self.field == 2 {
                    return self.edit_cwd();
                }
                self.toggle_or_cycle(state, 1);
            }
            KeyCode::Char(' ') => self.toggle_or_cycle(state, 1),
            KeyCode::Left => self.toggle_or_cycle(state, -1),
            KeyCode::Right => self.toggle_or_cycle(state, 1),
            _ => {}
        }
        Outcome::None
    }

    fn toggle_or_cycle(&mut self, state: &AppState, dir: i32) {
        match self.field {
            2 => {} // cwd is edited via $EDITOR on Enter (see edit_cwd)
            3 => self.auto_start = !self.auto_start,
            4 => self.auto_nudge = !self.auto_nudge,
            f if f >= 5 && f < self.launch_field() => {
                let i = (f - 5) / 4;
                let kind = (f - 5) % 4;
                let Some(crew) = self.selected_crew().cloned() else {
                    return;
                };
                let cs = crew.slots[i].clone();
                let role_adapter = state
                    .catalog()
                    .ok()
                    .and_then(|c| c.role(&cs.role).ok())
                    .map(|r| r.adapter.clone())
                    .unwrap_or_default();
                let base_adapter = if cs.adapter.is_empty() {
                    role_adapter
                } else {
                    cs.adapter.clone()
                };
                let cur_adapter = self.overrides[i].adapter.clone().unwrap_or(base_adapter);
                match kind {
                    0 => {
                        let ids = adapters::ADAPTER_IDS;
                        let pos = ids.iter().position(|a| *a == cur_adapter).unwrap_or(0) as i32;
                        let next = (pos + dir).rem_euclid(ids.len() as i32) as usize;
                        self.overrides[i].adapter = Some(ids[next].to_string());
                        self.overrides[i].model = None;
                        self.overrides[i].effort = None;
                        self.fetch_models(state, ids[next]);
                    }
                    1 => {
                        let options = self.model_options(&cur_adapter);
                        if !options.is_empty() {
                            let cur = self.overrides[i].model.clone().unwrap_or_default();
                            let pos = options
                                .iter()
                                .position(|m| *m == cur)
                                .map(|p| p as i32)
                                .unwrap_or(-1);
                            let next = (pos + dir).rem_euclid(options.len() as i32) as usize;
                            self.overrides[i].model = if options[next].is_empty() {
                                None
                            } else {
                                Some(options[next].clone())
                            };
                        }
                    }
                    2 => {
                        let options = self.effort_options(&cur_adapter);
                        if !options.is_empty() {
                            let cur = self.overrides[i].effort.clone().unwrap_or_default();
                            let pos = options
                                .iter()
                                .position(|m| *m == cur)
                                .map(|p| p as i32)
                                .unwrap_or(-1);
                            let next = (pos + dir).rem_euclid(options.len() as i32) as usize;
                            self.overrides[i].effort = if options[next].is_empty() {
                                None
                            } else {
                                Some(options[next].clone())
                            };
                        }
                    }
                    _ => {
                        let cur = self.overrides[i].use_worktree.unwrap_or(cs.worktree);
                        self.overrides[i].use_worktree = Some(!cur);
                    }
                }
            }
            _ => {}
        }
    }

    fn edit_cwd(&mut self) -> Outcome {
        let tmp = std::env::temp_dir().join(format!("qoo-cwd-{}.txt", std::process::id()));
        let _ = std::fs::write(&tmp, &self.cwd);
        Outcome::EditFile {
            path: tmp,
            kind: EditKind::LaunchCwd,
        }
    }

    pub fn on_editor_done(
        &mut self,
        kind: EditKind,
        path: &std::path::Path,
        result: Result<(), String>,
    ) -> Option<String> {
        if kind != EditKind::LaunchCwd {
            return None;
        }
        if let Ok(content) = std::fs::read_to_string(path) {
            let trimmed = content.trim().to_string();
            if !trimmed.is_empty() {
                self.cwd = trimmed;
            }
        }
        let _ = std::fs::remove_file(path);
        result.err().map(|e| format!("editor failed: {e}"))
    }

    fn model_options(&self, adapter: &str) -> Vec<String> {
        let mut out = vec![String::new()]; // adapter default
        if let Some(cat) = self.models.get(adapter) {
            out.extend(cat.models.iter().map(|m| m.id.clone()));
        }
        out
    }

    fn effort_options(&self, adapter: &str) -> Vec<String> {
        let mut out = vec![String::new()];
        if let Some(cat) = self.models.get(adapter) {
            if cat.supports_effort {
                out.extend(cat.default_efforts.iter().cloned());
            }
        }
        out
    }

    fn launch(&mut self, state: &AppState) -> Outcome {
        let Some((slug, _)) = self.crews.get(self.crew_sel) else {
            return Outcome::Toast("no crew selected".into());
        };
        let title = self.title.lines().join("\n").trim().to_string();
        let goal = self.goal.lines().join("\n").trim().to_string();
        if title.is_empty() || goal.is_empty() {
            return Outcome::Toast("title and goal are required".into());
        }
        self.launching = true;
        let req = CreateMissionReq {
            crew: slug.clone(),
            title,
            goal,
            cwd: self.cwd.clone(),
            workspace_id: self.workspace_id.clone(),
            auto_nudge: Some(self.auto_nudge),
            auto_start: Some(self.auto_start),
            slot_overrides: self.overrides.clone(),
        };
        match mission::create_mission(state, req) {
            Ok(summary) => {
                self.step = Step::Done(format!(
                    "Mission \"{}\" created ({} slots). Open the feed to follow it.",
                    summary.mission.title,
                    summary.slots.len()
                ));
                Outcome::None
            }
            Err(e) => {
                self.launching = false;
                Outcome::Toast(format!("launch failed: {e}"))
            }
        }
    }
}

/// Resolve the herdr workspace id: `HERDR_WORKSPACE_ID` (trimmed, non-empty)
/// wins; otherwise fall back to `HERDR_PLUGIN_CONTEXT_JSON.workspace_id`,
/// which is the authoritative source when launch runs as a popup (Fix 2.2).
pub fn context_workspace_id() -> Option<String> {
    if let Ok(ws) = std::env::var("HERDR_WORKSPACE_ID") {
        let ws = ws.trim().to_string();
        if !ws.is_empty() {
            return Some(ws);
        }
    }
    std::env::var("HERDR_PLUGIN_CONTEXT_JSON")
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| {
            v.get("workspace_id")
                .and_then(|w| w.as_str())
                .map(str::trim)
                .filter(|w| !w.is_empty())
                .map(String::from)
        })
}

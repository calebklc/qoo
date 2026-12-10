//! Settings popup: MCP servers per agent, global skills, and config.toml.

use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;
use tui_textarea::TextArea;

use crate::adapters::mcp_skills::{self, AgentMcpGroup, SkillEntry, MCP_AGENTS};
use crate::settings::QooConfig;

use super::app::{is_ctrl, EditKind, Outcome};
use super::widgets;

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Mcp,
    Skills,
    Config,
}

pub struct SettingsScreen {
    tab: Tab,
    groups: Vec<AgentMcpGroup>,
    /// Flattened (agent, server name) rows for selection.
    rows: Vec<(String, String, bool)>,
    sel: usize,
    list_state: ListState,
    skills: Vec<SkillEntry>,
    skill_sel: usize,
    skill_content: Option<String>,
    config_text: String,
    config_path: std::path::PathBuf,
    add_form: Option<AddForm>,
    confirm_delete: Option<(String, String)>,
    /// Scroll offset for the skill preview / config view.
    detail_scroll: u16,
}

struct AddForm {
    agent: String,
    name: TextArea<'static>,
    command: TextArea<'static>,
    args: TextArea<'static>,
    /// 0 = agent selector, 1 = name, 2 = command, 3 = args.
    field: usize,
}

impl SettingsScreen {
    pub fn new(config_path: std::path::PathBuf) -> Self {
        let mut s = Self {
            tab: Tab::Mcp,
            groups: Vec::new(),
            rows: Vec::new(),
            sel: 0,
            list_state: ListState::default(),
            skills: Vec::new(),
            skill_sel: 0,
            skill_content: None,
            config_text: String::new(),
            config_path,
            add_form: None,
            confirm_delete: None,
            detail_scroll: 0,
        };
        s.reload();
        s
    }

    pub fn captures_text(&self) -> bool {
        self.add_form.is_some()
    }

    pub fn has_overlay(&self) -> bool {
        self.add_form.is_some() || self.confirm_delete.is_some() || self.skill_content.is_some()
    }

    /// True while the add-server form is open (for tests).
    pub fn add_form_open(&self) -> bool {
        self.add_form.is_some()
    }

    pub fn on_editor_done(
        &mut self,
        kind: EditKind,
        _path: &Path,
        result: Result<(), String>,
    ) -> Option<String> {
        if kind != EditKind::ConfigFile {
            return None;
        }
        self.reload();
        match result {
            Ok(()) => Some("config reloaded".into()),
            Err(e) => Some(format!("editor failed: {e}")),
        }
    }

    fn reload(&mut self) {
        self.groups = mcp_skills::list_mcp_groups().unwrap_or_default();
        self.rows.clear();
        for g in &self.groups {
            for srv in &g.servers {
                self.rows
                    .push((g.agent.clone(), srv.name.clone(), srv.enabled));
            }
        }
        self.skills = mcp_skills::list_skills().unwrap_or_default();
        self.config_text = QooConfig::load(&self.config_path)
            .and_then(|c| c.to_toml())
            .unwrap_or_else(|e| format!("# error: {e}"));
    }

    pub fn render(&mut self, f: &mut Frame, area: Rect) {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(3)])
            .split(area);
        let tabs = Line::from(vec![
            tab_span("MCP", self.tab == Tab::Mcp),
            Span::raw("  "),
            tab_span(
                &rust_i18n::t!("settings.tab_skills"),
                self.tab == Tab::Skills,
            ),
            Span::raw("  "),
            tab_span(
                &rust_i18n::t!("settings.tab_config"),
                self.tab == Tab::Config,
            ),
        ]);
        f.render_widget(Paragraph::new(tabs), rows[0]);

        match self.tab {
            Tab::Mcp => self.render_mcp(f, rows[1]),
            Tab::Skills => self.render_skills(f, rows[1]),
            Tab::Config => self.render_config(f, rows[1]),
        }

        if let Some((agent, name)) = &self.confirm_delete {
            widgets::confirm_dialog(
                f,
                area,
                &rust_i18n::t!("common.del"),
                &format!("Remove {name} from {agent}? A backup is created first."),
            );
        }
        if let Some(form) = &mut self.add_form {
            Self::render_add_form(f, area, form);
        }
    }

    fn render_mcp(&mut self, f: &mut Frame, area: Rect) {
        let items: Vec<ListItem> = self
            .rows
            .iter()
            .map(|(agent, name, enabled)| {
                let badge = if *enabled {
                    Span::styled("● ", Style::default().fg(Color::Green))
                } else {
                    Span::styled("○ ", Style::default().fg(Color::DarkGray))
                };
                ListItem::new(Line::from(vec![
                    badge,
                    Span::styled(
                        format!("{agent} / {name}"),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                ]))
            })
            .collect();
        self.list_state
            .select(Some(self.sel.min(self.rows.len().saturating_sub(1))));
        let title = format!(
            "{} · Enter:{} · d:{} · a:{}",
            rust_i18n::t!("settings.tab_mcp"),
            rust_i18n::t!("settings.enable"),
            rust_i18n::t!("common.del"),
            rust_i18n::t!("settings.add_server")
        );
        if items.is_empty() {
            f.render_widget(
                Paragraph::new(rust_i18n::t!("settings.no_servers").to_string())
                    .block(widgets::titled_block(&title, true)),
                area,
            );
            return;
        }
        let list = List::new(items)
            .block(widgets::titled_block(&title, true))
            .highlight_style(Style::default().bg(Color::DarkGray));
        f.render_stateful_widget(list, area, &mut self.list_state);
    }

    fn render_skills(&mut self, f: &mut Frame, area: Rect) {
        if let Some(content) = &self.skill_content {
            let p = Paragraph::new(super::markdown::render(content))
                .block(widgets::titled_block("Skill (Esc back)", true))
                .wrap(Wrap { trim: false })
                .scroll((self.detail_scroll, 0));
            f.render_widget(p, area);
            return;
        }
        let items: Vec<ListItem> = self
            .skills
            .iter()
            .map(|s| {
                ListItem::new(vec![
                    Line::from(Span::styled(
                        s.name.clone(),
                        Style::default().add_modifier(Modifier::BOLD),
                    )),
                    Line::from(Span::styled(
                        format!("  {} · {}", s.source, s.description),
                        Style::default().fg(Color::DarkGray),
                    )),
                ])
            })
            .collect();
        self.list_state.select(Some(
            self.skill_sel.min(self.skills.len().saturating_sub(1)),
        ));
        if items.is_empty() {
            f.render_widget(
                Paragraph::new(rust_i18n::t!("settings.no_skills").to_string()).block(
                    widgets::titled_block(&rust_i18n::t!("settings.tab_skills"), true),
                ),
                area,
            );
            return;
        }
        let list = List::new(items)
            .block(widgets::titled_block(
                &rust_i18n::t!("settings.tab_skills"),
                true,
            ))
            .highlight_style(Style::default().bg(Color::DarkGray));
        f.render_stateful_widget(list, area, &mut self.list_state);
    }

    fn render_config(&mut self, f: &mut Frame, area: Rect) {
        let title = format!(
            "{} · e:{}",
            self.config_path.display(),
            rust_i18n::t!("settings.edit_config")
        );
        let p = Paragraph::new(self.config_text.clone())
            .block(widgets::titled_block(&title, true))
            .wrap(Wrap { trim: false })
            .scroll((self.detail_scroll, 0));
        f.render_widget(p, area);
    }

    fn render_add_form(f: &mut Frame, area: Rect, form: &mut AddForm) {
        let w = 70.min(area.width.saturating_sub(4));
        let h = 14.min(area.height.saturating_sub(2));
        let rect = Rect::new(
            area.x + (area.width.saturating_sub(w)) / 2,
            area.y + (area.height.saturating_sub(h)) / 2,
            w,
            h,
        );
        f.render_widget(ratatui::widgets::Clear, rect);
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Length(2),
            ])
            .split(rect);
        let agent_line = Line::from(vec![Span::styled(
            format!("Agent: ← {} →", form.agent),
            if form.field == 0 {
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            },
        )]);
        f.render_widget(
            Paragraph::new(agent_line).block(widgets::titled_block("Agent", form.field == 0)),
            rows[0],
        );
        form.name.set_block(widgets::titled_block(
            &rust_i18n::t!("common.name"),
            form.field == 1,
        ));
        f.render_widget(&form.name, rows[1]);
        form.command.set_block(widgets::titled_block(
            &rust_i18n::t!("settings.command"),
            form.field == 2,
        ));
        f.render_widget(&form.command, rows[2]);
        form.args.set_block(widgets::titled_block(
            "Args (one per line)",
            form.field == 3,
        ));
        f.render_widget(&form.args, rows[3]);
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "Tab: next · Ctrl+S: save · Esc: cancel",
                Style::default().fg(Color::DarkGray),
            ))),
            rows[4],
        );
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Outcome {
        if let Some((agent, name)) = self.confirm_delete.take() {
            if matches!(key.code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                return match mcp_skills::delete_mcp_server(&agent, &name) {
                    Ok(()) => {
                        self.reload();
                        Outcome::Toast(format!("removed {name}"))
                    }
                    Err(e) => Outcome::Toast(format!("delete failed: {e}")),
                };
            }
            return Outcome::None;
        }
        if self.add_form.is_some() {
            return self.handle_add_form(key);
        }
        if self.tab == Tab::Skills && self.skill_content.is_some() {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => {
                    self.skill_content = None;
                    self.detail_scroll = 0;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.detail_scroll = self.detail_scroll.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.detail_scroll = self.detail_scroll.saturating_add(1);
                }
                KeyCode::PageUp => {
                    self.detail_scroll = self.detail_scroll.saturating_sub(10);
                }
                KeyCode::PageDown => {
                    self.detail_scroll = self.detail_scroll.saturating_add(10);
                }
                _ => {}
            }
            return Outcome::None;
        }
        match key.code {
            KeyCode::Tab | KeyCode::Right => {
                self.tab = match self.tab {
                    Tab::Mcp => Tab::Skills,
                    Tab::Skills => Tab::Config,
                    Tab::Config => Tab::Mcp,
                };
                self.detail_scroll = 0;
            }
            KeyCode::BackTab | KeyCode::Left => {
                self.tab = match self.tab {
                    Tab::Mcp => Tab::Config,
                    Tab::Skills => Tab::Mcp,
                    Tab::Config => Tab::Skills,
                };
                self.detail_scroll = 0;
            }
            KeyCode::Up | KeyCode::Char('k') => match self.tab {
                Tab::Mcp => self.sel = self.sel.saturating_sub(1),
                Tab::Skills => self.skill_sel = self.skill_sel.saturating_sub(1),
                Tab::Config => self.detail_scroll = self.detail_scroll.saturating_sub(1),
            },
            KeyCode::Down | KeyCode::Char('j') => match self.tab {
                Tab::Mcp => {
                    if !self.rows.is_empty() {
                        self.sel = (self.sel + 1).min(self.rows.len() - 1);
                    }
                }
                Tab::Skills => {
                    if !self.skills.is_empty() {
                        self.skill_sel = (self.skill_sel + 1).min(self.skills.len() - 1);
                    }
                }
                Tab::Config => self.detail_scroll = self.detail_scroll.saturating_add(1),
            },
            KeyCode::PageUp if self.tab == Tab::Config => {
                self.detail_scroll = self.detail_scroll.saturating_sub(10);
            }
            KeyCode::PageDown if self.tab == Tab::Config => {
                self.detail_scroll = self.detail_scroll.saturating_add(10);
            }
            KeyCode::Enter => match self.tab {
                Tab::Mcp => {
                    if let Some((agent, name, enabled)) = self.rows.get(self.sel).cloned() {
                        return match mcp_skills::toggle_mcp_server(&agent, &name, !enabled) {
                            Ok(_) => {
                                self.reload();
                                Outcome::Toast(format!(
                                    "{name}: {}",
                                    if !enabled { "enabled" } else { "disabled" }
                                ))
                            }
                            Err(e) => Outcome::Toast(format!("toggle failed: {e}")),
                        };
                    }
                }
                Tab::Skills => {
                    if let Some(skill) = self.skills.get(self.skill_sel) {
                        self.skill_content = mcp_skills::read_skill_content(&skill.path).ok();
                        self.detail_scroll = 0;
                    }
                }
                Tab::Config => {}
            },
            KeyCode::Char('d') if self.tab == Tab::Mcp => {
                if let Some((agent, name, _)) = self.rows.get(self.sel).cloned() {
                    self.confirm_delete = Some((agent, name));
                }
            }
            KeyCode::Char('a') if self.tab == Tab::Mcp => {
                let agent = self
                    .rows
                    .get(self.sel)
                    .map(|(a, _, _)| a.clone())
                    .unwrap_or_else(|| "oh-my-pi".into());
                self.add_form = Some(AddForm {
                    agent,
                    name: TextArea::default(),
                    command: TextArea::default(),
                    args: TextArea::default(),
                    field: 0,
                });
            }
            KeyCode::Char('e') if self.tab == Tab::Config => {
                return self.edit_config();
            }
            KeyCode::Char('R') => {
                self.reload();
                return Outcome::Toast("refreshed".into());
            }
            _ => {}
        }
        Outcome::None
    }

    fn handle_add_form(&mut self, key: KeyEvent) -> Outcome {
        // Ctrl+S submits from any field.
        if is_ctrl(&key, 's') {
            return self.submit_add_form();
        }
        let Some(form) = &mut self.add_form else {
            return Outcome::None;
        };
        if key.code == KeyCode::Esc {
            self.add_form = None;
            return Outcome::None;
        }
        if key.code == KeyCode::Tab {
            form.field = (form.field + 1) % 4;
            return Outcome::None;
        }
        if key.code == KeyCode::BackTab {
            form.field = (form.field + 3) % 4;
            return Outcome::None;
        }
        match form.field {
            0 => {
                // Agent selector: Left/Right/Space cycles; Enter advances.
                let dir = match key.code {
                    KeyCode::Left => -1,
                    KeyCode::Right | KeyCode::Char(' ') => 1,
                    KeyCode::Enter => {
                        form.field = 1;
                        return Outcome::None;
                    }
                    _ => 0,
                };
                if dir != 0 {
                    let pos = MCP_AGENTS
                        .iter()
                        .position(|a| *a == form.agent)
                        .unwrap_or(0) as i32;
                    let next = (pos + dir).rem_euclid(MCP_AGENTS.len() as i32) as usize;
                    form.agent = MCP_AGENTS[next].to_string();
                }
            }
            1 => {
                if key.code == KeyCode::Enter {
                    form.field = 2;
                    return Outcome::None;
                }
                form.name.input(key);
            }
            2 => {
                if key.code == KeyCode::Enter {
                    form.field = 3;
                    return Outcome::None;
                }
                form.command.input(key);
            }
            _ => {
                // Args: Enter inserts a newline (multi-line args); Ctrl+S saves.
                form.args.input(key);
            }
        }
        Outcome::None
    }

    fn submit_add_form(&mut self) -> Outcome {
        let Some(form) = &self.add_form else {
            return Outcome::None;
        };
        let name = form.name.lines().join("").trim().to_string();
        let command = form.command.lines().join("").trim().to_string();
        let args: Vec<String> = form
            .args
            .lines()
            .iter()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        let agent = form.agent.clone();
        self.add_form = None;
        if name.is_empty() || command.is_empty() {
            return Outcome::Toast("name and command are required".into());
        }
        let req = mcp_skills::UpsertMcpServerReq {
            name: name.clone(),
            transport: "stdio".into(),
            command: Some(command),
            args: Some(args),
            url: None,
            env: None,
        };
        match mcp_skills::upsert_mcp_server(&agent, &req) {
            Ok(_) => {
                self.reload();
                Outcome::Toast(format!("added {name}"))
            }
            Err(e) => Outcome::Toast(format!("add failed: {e}")),
        }
    }

    fn edit_config(&mut self) -> Outcome {
        // Seed defaults when the file does not exist yet (matches `qoo config edit`).
        if !self.config_path.exists() {
            if let Some(parent) = self.config_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(text) = QooConfig::default().to_toml() {
                let _ = std::fs::write(&self.config_path, text);
            }
        }
        Outcome::EditFile {
            path: self.config_path.clone(),
            kind: EditKind::ConfigFile,
        }
    }
}

fn tab_span(label: &str, active: bool) -> Span<'static> {
    if active {
        Span::styled(
            format!("[{label}]"),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(format!(" {label} "), Style::default().fg(Color::DarkGray))
    }
}

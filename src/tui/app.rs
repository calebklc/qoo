//! Terminal setup/teardown and the shared event loop. Every screen renders
//! from cached state and refreshes on a 250 ms tick (feed re-queries only when
//! `PRAGMA data_version` changes; slot status polls herdr every 1 s).

use std::io::{self, Stdout};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;

use crate::error::AppResult;
use crate::mission::AppState;

use super::doctor::DoctorScreen;
use super::feed::FeedScreen;
use super::launch::LaunchScreen;
use super::picker::PickerScreen;
use super::settings::SettingsScreen;
use super::widgets;

pub type Tui = Terminal<CrosstermBackend<Stdout>>;

pub fn setup_terminal() -> AppResult<Tui> {
    enable_raw_mode().map_err(io_err)?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen).map_err(io_err)?;
    let backend = CrosstermBackend::new(stdout);
    Terminal::new(backend).map_err(io_err)
}

pub fn restore_terminal() -> AppResult<()> {
    disable_raw_mode().map_err(io_err)?;
    execute!(io::stdout(), LeaveAlternateScreen).map_err(io_err)?;
    Ok(())
}

fn io_err(e: io::Error) -> crate::error::AppError {
    crate::error::AppError::Internal(anyhow::anyhow!("terminal: {e}"))
}

/// Which top-level screen is active.
#[allow(clippy::large_enum_variant)] // one screen is active at a time
pub enum Screen {
    Feed(FeedScreen),
    Launch(LaunchScreen),
    Doctor(DoctorScreen),
    Settings(SettingsScreen),
    Picker(PickerScreen),
}

impl Screen {
    /// True when the screen is capturing literal text input, so `q`, `?` and
    /// `Esc` must be forwarded rather than intercepted globally.
    pub fn captures_text(&self) -> bool {
        match self {
            Screen::Feed(s) => s.captures_text(),
            Screen::Launch(s) => s.captures_text(),
            Screen::Settings(s) => s.captures_text(),
            Screen::Doctor(_) | Screen::Picker(_) => false,
        }
    }

    /// True when a modal / sub-step is open, so `Esc` (and `q`) belong to the
    /// screen's own handler instead of quitting the app.
    pub fn has_overlay(&self) -> bool {
        match self {
            Screen::Feed(s) => s.has_overlay(),
            Screen::Launch(s) => s.has_overlay(),
            Screen::Settings(s) => s.has_overlay(),
            Screen::Doctor(_) | Screen::Picker(_) => false,
        }
    }

    fn on_editor_done(
        &mut self,
        kind: EditKind,
        path: &Path,
        result: Result<(), String>,
    ) -> Option<String> {
        match self {
            Screen::Feed(s) => s.on_editor_done(kind, path, result),
            Screen::Launch(s) => s.on_editor_done(kind, path, result),
            Screen::Settings(s) => s.on_editor_done(kind, path, result),
            Screen::Doctor(_) | Screen::Picker(_) => None,
        }
    }
}

pub struct App {
    pub state: AppState,
    pub screen: Screen,
    pub toast: Option<(String, Instant)>,
    pub quit: bool,
    pub show_help: bool,
}

/// Which file an `$EDITOR` session is editing (for the post-edit hook).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EditKind {
    Composer,
    LaunchCwd,
    ConfigFile,
}

/// What a screen asks the app to do after a key press.
pub enum Outcome {
    None,
    Quit,
    Toast(String),
    /// Switch to the launch popup (from an action / keybinding).
    OpenLaunch,
    /// Open the feed for a chosen mission (from the picker).
    OpenFeed(String),
    /// Suspend the TUI and open `$EDITOR` on a file, then reload it.
    EditFile {
        path: PathBuf,
        kind: EditKind,
    },
}

impl App {
    pub fn new(state: AppState, screen: Screen) -> Self {
        Self {
            state,
            screen,
            toast: None,
            quit: false,
            show_help: false,
        }
    }

    pub fn toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn render(&mut self, f: &mut ratatui::Frame) {
        let area = f.area();
        match &mut self.screen {
            Screen::Feed(s) => s.render(f, area, &self.state),
            Screen::Launch(s) => s.render(f, area, &self.state),
            Screen::Doctor(s) => s.render(f, area),
            Screen::Settings(s) => s.render(f, area),
            Screen::Picker(s) => s.render(f, area),
        }
        if self.show_help {
            render_help(f, area);
        }
        if let Some((msg, at)) = &self.toast {
            if at.elapsed() < Duration::from_secs(3) {
                widgets::toast(f, area, msg);
            } else {
                self.toast = None;
            }
        }
    }

    /// Handle one key press. Returns an `EditFile` outcome when the event loop
    /// must suspend the TUI for an `$EDITOR` session; all other outcomes are
    /// applied here.
    pub fn handle_key(&mut self, key: KeyEvent) -> Outcome {
        if self.show_help {
            self.show_help = false;
            return Outcome::None;
        }
        // Only intercept global quit/help keys when the screen is neither
        // capturing text nor showing a modal/sub-step.
        if !self.screen.captures_text() && !self.screen.has_overlay() {
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => {
                    self.quit = true;
                    return Outcome::None;
                }
                KeyCode::Char('?') => {
                    self.show_help = true;
                    return Outcome::None;
                }
                _ => {}
            }
        }
        let outcome = match &mut self.screen {
            Screen::Feed(s) => s.handle_key(key, &self.state),
            Screen::Launch(s) => s.handle_key(key, &self.state),
            Screen::Doctor(s) => s.handle_key(key, &self.state),
            Screen::Settings(s) => s.handle_key(key),
            Screen::Picker(s) => s.handle_key(key),
        };
        match outcome {
            Outcome::None => Outcome::None,
            Outcome::Quit => {
                self.quit = true;
                Outcome::None
            }
            Outcome::Toast(m) => {
                self.toast(m);
                Outcome::None
            }
            Outcome::OpenLaunch => {
                self.screen = Screen::Launch(LaunchScreen::new(&self.state));
                Outcome::None
            }
            Outcome::OpenFeed(id) => {
                // When running inside a feed pane, remember it so `prefix+f`
                // focuses this pane next time (Fix 3.3).
                if let Ok(pane) = std::env::var("HERDR_PANE_ID") {
                    if !pane.is_empty() {
                        let _ = self.state.db.set_feed_pane(&id, Some(&pane));
                    }
                }
                self.screen = Screen::Feed(FeedScreen::new(&self.state, id));
                Outcome::None
            }
            edit @ Outcome::EditFile { .. } => edit,
        }
    }

    fn tick(&mut self) {
        match &mut self.screen {
            Screen::Feed(s) => s.tick(&self.state),
            Screen::Launch(s) => s.tick(&self.state),
            _ => {}
        }
    }
}

fn render_help(f: &mut ratatui::Frame, area: Rect) {
    let lines = vec![
        ratatui::text::Line::from(rust_i18n::t!("help.nav").to_string()),
        ratatui::text::Line::from(rust_i18n::t!("help.feed_keys").to_string()),
        ratatui::text::Line::from(rust_i18n::t!("help.composer").to_string()),
        ratatui::text::Line::from(rust_i18n::t!("help.commands").to_string()),
        ratatui::text::Line::from(rust_i18n::t!("help.quit").to_string()),
    ];
    let block = widgets::titled_block(&rust_i18n::t!("help.title"), true);
    let p = ratatui::widgets::Paragraph::new(lines).block(block);
    let w = 60.min(area.width.saturating_sub(4));
    let h = 9.min(area.height.saturating_sub(2));
    let rect = Rect::new(
        area.x + (area.width.saturating_sub(w)) / 2,
        area.y + (area.height.saturating_sub(h)) / 2,
        w,
        h,
    );
    f.render_widget(ratatui::widgets::Clear, rect);
    f.render_widget(p, rect);
}

/// Run the configured editor (`config.editor` → `$EDITOR` → `$VISUAL` → `vi`)
/// on a file. Supports multi-word editor commands like `code --wait`.
pub fn run_editor(configured: &str, path: &Path) -> Result<(), String> {
    crate::settings::open_editor(configured, path)
}

/// Run the event loop until the user quits.
pub fn run(state: AppState, screen: Screen) -> AppResult<()> {
    let locale = crate::resolve_locale(&state.settings.language);
    rust_i18n::set_locale(&locale);
    let mut terminal = setup_terminal()?;
    let mut app = App::new(state, screen);
    let result = run_loop(&mut terminal, &mut app);
    let _ = restore_terminal();
    result
}

fn run_loop(terminal: &mut Tui, app: &mut App) -> AppResult<()> {
    while !app.quit {
        terminal.draw(|f| app.render(f)).map_err(io_err)?;
        if event::poll(Duration::from_millis(250)).map_err(io_err)? {
            if let Event::Key(key) = event::read().map_err(io_err)? {
                // Ignore key release / repeat on platforms that emit them.
                if key.kind == crossterm::event::KeyEventKind::Press {
                    if let Outcome::EditFile { path, kind } = app.handle_key(key) {
                        editor_session(terminal, app, &path, kind)?;
                    }
                }
            }
        }
        app.tick();
    }
    Ok(())
}

/// Suspend the TUI, run the configured editor, then restore and force a full
/// redraw so the ratatui diff buffer stays in sync (Fix 2.5).
fn editor_session(terminal: &mut Tui, app: &mut App, path: &Path, kind: EditKind) -> AppResult<()> {
    restore_terminal()?;
    let result = run_editor(&app.state.settings.editor, path);
    enable_raw_mode().map_err(io_err)?;
    execute!(io::stdout(), EnterAlternateScreen).map_err(io_err)?;
    terminal.clear().map_err(io_err)?;
    if kind == EditKind::ConfigFile {
        let _ = app.state.reload();
    }
    if let Some(msg) = app.screen.on_editor_done(kind, path, result) {
        app.toast(msg);
    }
    Ok(())
}

/// Helper: is this a ctrl+<char> press?
pub fn is_ctrl(key: &KeyEvent, c: char) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char(ch) if ch.eq_ignore_ascii_case(&c))
}

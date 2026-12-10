//! Command-line interface: clap tree, dispatch and the human-readable
//! output layer. Plugin entrypoints live in `plugin`.

pub mod catalog;
pub mod completions;
pub mod config;
pub mod context;
pub mod doctor;
pub mod error;
pub mod mcp;
pub mod mission;
pub mod output;
pub mod plugin;
pub mod prompt;
pub mod render;
pub mod resolve;
pub mod skills;
pub mod transfer;

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::config::AppConfig;
use crate::db::Db;

use context::Ctx;
use error::CliError;

/// When to use colors (D1). Auto disables on non-TTY, `NO_COLOR`, `--json`
/// and inside slot panes.
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorChoice {
    #[default]
    Auto,
    Always,
    Never,
}

#[derive(clap::Args, Debug, Clone)]
pub struct GlobalOpts {
    /// Print machine-readable JSON instead of formatted text.
    #[arg(long, global = true)]
    pub json: bool,
    /// When to use colors.
    #[arg(long, global = true, value_enum, default_value_t = ColorChoice::Auto)]
    pub color: ColorChoice,
    /// Never prompt; fail on ambiguity and require --yes for destructive actions.
    #[arg(long, global = true)]
    pub no_input: bool,
}

/// Mission selector for commands without other leading positionals:
/// `[MISSION]` (id, unique prefix or title) or the legacy `--mission` flag.
#[derive(clap::Args, Debug, Clone, Default)]
pub struct MissionSel {
    /// Mission ID, unique ID prefix, or title. Defaults to the current
    /// slot / workspace mission.
    #[arg(value_name = "MISSION")]
    pub mission: Option<String>,
    /// Same as the positional MISSION (kept for scripts and briefings).
    #[arg(long = "mission", value_name = "MISSION", conflicts_with = "mission")]
    pub mission_flag: Option<String>,
}

impl MissionSel {
    pub fn needle(&self) -> Option<&str> {
        self.mission_flag.as_deref().or(self.mission.as_deref())
    }
}

/// Flag-only mission selector for commands whose positionals come first
/// (post, handoff, ask, check-reply, nudge, slot lifecycle).
#[derive(clap::Args, Debug, Clone, Default)]
pub struct MissionFlag {
    /// Mission ID, unique ID prefix, or title. Defaults to the current
    /// slot / workspace mission.
    #[arg(long = "mission", value_name = "MISSION")]
    pub mission: Option<String>,
}

impl MissionFlag {
    pub fn needle(&self) -> Option<&str> {
        self.mission.as_deref()
    }
}

#[derive(Parser)]
#[command(
    name = "qoo",
    version,
    about = "Qoo — crews, missions and MCP collaboration for herdr agents"
)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalOpts,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Check agent binaries, MCP configuration and herdr wiring.
    Doctor {
        /// Apply available fixes (setup MCP, install herdr integration).
        #[arg(long)]
        fix: bool,
        /// Exit 1 when any check fails.
        #[arg(long)]
        strict: bool,
        /// Skip the --fix confirmation prompt.
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Inspect or edit ~/.config/qoo/config.toml.
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// Manage crew TOML files.
    Crew {
        #[command(subcommand)]
        cmd: CatalogCmd,
    },
    /// Manage role TOML files.
    Role {
        #[command(subcommand)]
        cmd: CatalogCmd,
    },
    /// herdr plugin hook entrypoints (startup reconciliation, pane events).
    #[command(hide = true)]
    Hook {
        #[command(subcommand)]
        cmd: HookCmd,
    },
    /// MCP stdio server (in-process; for agent MCP configs).
    #[command(hide = true)]
    McpStdio,
    /// Mission feed CLI fallback for non-MCP agents.
    #[command(
        visible_alias = "m",
        after_help = "Examples:\n  qoo mission list\n  qoo mission context 1a2b\n  qoo mission feed -f\n  qoo mission post \"tests pass\" --mission auth\n  qoo mission ask \"Deploy?\" --option 'A=Yes' --option 'B=No' --recommended A\n  qoo mission check-reply --wait\n  qoo mission delete 1a2b -y"
    )]
    Mission {
        #[command(subcommand)]
        cmd: MissionCmd,
    },
    /// Manage agent MCP servers (oh-my-pi / agy / qwen-code).
    Mcp {
        #[command(subcommand)]
        cmd: McpCmd,
    },
    /// List / preview global skills.
    Skills {
        #[command(subcommand)]
        cmd: SkillsCmd,
    },
    /// Generate shell completion scripts.
    Completions {
        /// Target shell.
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// Export roles, crews and config (optionally missions) as JSON.
    Export {
        /// Include mission data (slots, feed) in the bundle.
        #[arg(long)]
        with_missions: bool,
        /// Write the bundle to this file instead of stdout.
        #[arg(short = 'o', long)]
        output: Option<PathBuf>,
        /// Overwrite an existing output file without asking.
        #[arg(long)]
        force: bool,
    },
    /// Import a JSON bundle produced by `qoo export`.
    Import {
        file: PathBuf,
        /// Overwrite existing roles/crews instead of skipping.
        #[arg(long)]
        overwrite: bool,
        /// Compute the report without writing files or DB rows.
        #[arg(long)]
        dry_run: bool,
    },
    /// Terminal UI (feed / launch / doctor / settings).
    Tui {
        #[command(subcommand)]
        cmd: TuiCmd,
    },
    /// Plugin action entrypoints (open Qoo panes via herdr).
    #[command(hide = true)]
    Action {
        #[command(subcommand)]
        cmd: ActionCmd,
    },
}

#[derive(Subcommand)]
pub enum ConfigCmd {
    /// Print the config file path.
    Path,
    /// Print the effective configuration as TOML.
    Show,
    /// Print one effective value (or --list all keys).
    Get {
        /// Dotted key, e.g. runtime.default_auto_nudge.
        key: Option<String>,
        /// List every known key with its type and current value.
        #[arg(long)]
        list: bool,
    },
    /// Set a key (comment-preserving, validated, atomic write).
    #[command(
        after_help = "Examples:\n  qoo config set editor nano\n  qoo config set runtime.default_auto_nudge false\n  qoo config set agents.agy.default_model gemini-3-pro\n  qoo config set agents.oh-my-pi.default_extra_args --foo,--bar"
    )]
    Set {
        /// Dotted key, e.g. agents.agy.default_model.
        key: String,
        /// Value parsed by the key's schema type.
        value: String,
    },
    /// Remove a key from the file (restores the default).
    Unset {
        /// Dotted key to remove.
        key: String,
    },
    /// Open the config file in $EDITOR (re-edit on validation failure).
    Edit,
}

#[derive(Subcommand)]
pub enum CatalogCmd {
    /// List definitions.
    #[command(visible_alias = "ls")]
    List,
    /// Show one definition (pretty summary; --toml for the raw file).
    Show {
        /// Slug; omit for an interactive picker.
        slug: Option<String>,
        /// Print the raw TOML file instead of the summary.
        #[arg(long)]
        toml: bool,
    },
    /// Open the definition in $EDITOR, then validate (re-edit on failure).
    Edit {
        /// Slug; omit for an interactive picker.
        slug: Option<String>,
    },
    /// Scaffold a new definition, edit and validate.
    New {
        /// Slug for the new file (slugified).
        slug: String,
        /// Copy an existing definition instead of the blank scaffold.
        #[arg(long, value_name = "SLUG")]
        from: Option<String>,
    },
    /// Delete a definition file.
    Rm {
        slug: String,
        /// Delete even when crews reference the role.
        #[arg(long)]
        force: bool,
        /// Skip the confirmation prompt.
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Validate all files (or one when a slug is given).
    Validate { slug: Option<String> },
}

#[derive(Subcommand)]
pub enum HookCmd {
    /// Reconcile missions after a herdr server restart.
    Startup,
    /// Handle one pane lifecycle / agent-status event (fast no-op for foreign panes).
    Event,
}

#[derive(Subcommand)]
pub enum MissionCmd {
    /// List missions.
    #[command(visible_alias = "ls")]
    List {
        /// Only active missions.
        #[arg(long, conflicts_with = "archived")]
        active: bool,
        /// Only archived missions.
        #[arg(long)]
        archived: bool,
    },
    /// Mission goal, conventions, roster and live statuses.
    #[command(visible_alias = "show")]
    Context {
        #[command(flatten)]
        sel: MissionSel,
    },
    /// Read the feed.
    Feed {
        #[command(flatten)]
        sel: MissionSel,
        /// Only events with id > since (exclusive).
        #[arg(long, default_value_t = 0)]
        since: i64,
        /// Max events to return.
        #[arg(short = 'n', long, default_value_t = 50)]
        limit: i64,
        /// Summaries only (no details or options).
        #[arg(long)]
        oneline: bool,
        /// Keep printing new events until Ctrl+C.
        #[arg(short = 'f', long)]
        follow: bool,
    },
    /// Post a progress update.
    Post {
        summary: String,
        #[arg(long, default_value = "")]
        details: String,
        #[command(flatten)]
        sel: MissionFlag,
        #[arg(long)]
        from: Option<String>,
    },
    /// Hand work off to another slot.
    Handoff {
        to_slot: String,
        summary: String,
        #[arg(long, default_value = "")]
        details: String,
        #[command(flatten)]
        sel: MissionFlag,
        #[arg(long)]
        from: Option<String>,
    },
    /// Ask the human a question.
    Ask {
        question: String,
        #[arg(long, default_value = "")]
        context: String,
        /// Options as a JSON array (legacy form).
        #[arg(long, conflicts_with = "option")]
        options: Option<String>,
        /// Selectable answer, repeatable: --option 'A=Deploy now'.
        #[arg(long = "option", value_name = "KEY=LABEL")]
        option: Vec<String>,
        /// Mark one --option key as recommended.
        #[arg(long, value_name = "KEY", requires = "option")]
        recommended: Option<String>,
        #[command(flatten)]
        sel: MissionFlag,
        #[arg(long)]
        from: Option<String>,
    },
    /// Check for the human's answer (defaults to your latest question).
    CheckReply {
        /// Question id; omit to use the caller slot's latest question.
        question_id: Option<i64>,
        #[command(flatten)]
        sel: MissionFlag,
        /// Calling slot when no env identity is present.
        #[arg(long)]
        from: Option<String>,
        /// Block until the human answers (poll every --interval seconds).
        #[arg(long)]
        wait: bool,
        /// Give up after this many seconds (exit 124).
        #[arg(long, default_value_t = 600, requires = "wait")]
        timeout: u64,
        /// Poll interval in seconds while waiting.
        #[arg(long, default_value_t = 5, requires = "wait")]
        interval: u64,
    },
    /// Start slot agents.
    #[command(visible_alias = "start")]
    StartSlot {
        /// Slot names; omit for an interactive picker or --all.
        #[arg(value_name = "SLOT")]
        slots: Vec<String>,
        /// Every slot of the mission.
        #[arg(long)]
        all: bool,
        #[command(flatten)]
        sel: MissionFlag,
    },
    /// Stop slot agents.
    #[command(visible_alias = "stop")]
    StopSlot {
        /// Slot names; omit for an interactive picker or --all.
        #[arg(value_name = "SLOT")]
        slots: Vec<String>,
        /// Every slot of the mission.
        #[arg(long)]
        all: bool,
        #[command(flatten)]
        sel: MissionFlag,
    },
    /// Restart slot agents.
    #[command(visible_alias = "restart")]
    RestartSlot {
        /// Slot names; omit for an interactive picker or --all.
        #[arg(value_name = "SLOT")]
        slots: Vec<String>,
        /// Every slot of the mission.
        #[arg(long)]
        all: bool,
        #[command(flatten)]
        sel: MissionFlag,
    },
    /// Send a nudge to a slot (or @all).
    Nudge {
        /// Slot name, or @all to broadcast.
        slot: String,
        message: String,
        #[command(flatten)]
        sel: MissionFlag,
    },
    /// Archive missions (stops their slots).
    Archive {
        /// Mission IDs, prefixes or titles; defaults to the context mission.
        #[arg(value_name = "MISSION")]
        missions: Vec<String>,
        /// Legacy single-mission flag.
        #[arg(long = "mission", value_name = "MISSION")]
        mission_flag: Option<String>,
        /// Skip the confirmation prompt.
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Delete missions, their panes, worktrees and feed.
    #[command(visible_alias = "rm")]
    Delete {
        /// Mission IDs, prefixes or titles; defaults to the context mission.
        #[arg(value_name = "MISSION")]
        missions: Vec<String>,
        /// Legacy single-mission flag.
        #[arg(long = "mission", value_name = "MISSION")]
        mission_flag: Option<String>,
        /// Skip the confirmation prompt.
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Remove slot worktrees (branches preserved).
    CleanupWorktrees {
        #[command(flatten)]
        sel: MissionSel,
        /// Skip the confirmation prompt.
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Delete all archived missions (optionally older than a duration).
    Prune {
        /// Only prune missions archived longer ago than this (30m, 12h, 7d, 2w).
        #[arg(long, value_name = "DURATION")]
        older_than: Option<String>,
        /// Skip the confirmation prompt.
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
pub enum McpCmd {
    /// List MCP servers per agent.
    List {
        /// Only this agent (oh-my-pi | agy | qwen-code).
        agent: Option<String>,
    },
    /// Enable a server.
    Enable {
        /// Server name, or legacy <AGENT> <NAME>.
        #[arg(num_args = 1..=2, value_name = "NAME")]
        targets: Vec<String>,
        /// Target agent (repeatable).
        #[arg(long = "agent", value_name = "AGENT")]
        agents: Vec<String>,
        /// Every agent whose config contains the server.
        #[arg(long)]
        all_agents: bool,
    },
    /// Disable a server.
    Disable {
        /// Server name, or legacy <AGENT> <NAME>.
        #[arg(num_args = 1..=2, value_name = "NAME")]
        targets: Vec<String>,
        /// Target agent (repeatable).
        #[arg(long = "agent", value_name = "AGENT")]
        agents: Vec<String>,
        /// Every agent whose config contains the server.
        #[arg(long)]
        all_agents: bool,
    },
    /// Remove a server.
    #[command(visible_alias = "remove")]
    Rm {
        /// Server name, or legacy <AGENT> <NAME>.
        #[arg(num_args = 1..=2, value_name = "NAME")]
        targets: Vec<String>,
        /// Target agent (repeatable).
        #[arg(long = "agent", value_name = "AGENT")]
        agents: Vec<String>,
        /// Every agent whose config contains the server.
        #[arg(long)]
        all_agents: bool,
        /// Skip the confirmation prompt.
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Add a server: -- CMD ARGS... (stdio) or --url URL (http).
    #[command(
        after_help = "Examples:\n  qoo mcp add github --agent agy -- npx -y @mcp/github\n  qoo mcp add web --url https://example.com/mcp --all-agents\n  qoo mcp add qoo --agent oh-my-pi -- ~/.local/bin/qoo mcp-stdio"
    )]
    Add {
        /// Server name, or legacy <AGENT> <NAME>.
        #[arg(num_args = 1..=2, value_name = "NAME")]
        targets: Vec<String>,
        /// Target agent (repeatable).
        #[arg(long = "agent", value_name = "AGENT")]
        agents: Vec<String>,
        /// Add to every agent.
        #[arg(long)]
        all_agents: bool,
        /// Environment KEY=VALUE (repeatable).
        #[arg(long = "env", value_name = "KEY=VALUE")]
        env: Vec<String>,
        /// HTTP transport URL.
        #[arg(long, conflicts_with_all = ["command", "trailing"])]
        url: Option<String>,
        /// Legacy: stdio command.
        #[arg(long, hide = true, conflicts_with = "trailing")]
        command: Option<String>,
        /// Legacy: repeatable command argument.
        #[arg(long = "arg", hide = true, conflicts_with = "trailing")]
        args: Vec<String>,
        /// Command and args after `--` (stdio transport).
        #[arg(last = true, num_args = 1.., value_name = "CMD")]
        trailing: Vec<String>,
    },
}

#[derive(Subcommand)]
pub enum SkillsCmd {
    /// List global skills.
    List {
        /// Substring filter over name/id/description.
        query: Option<String>,
        /// Only this source (oh-my-pi, agy, qwen-code, shared, ...).
        #[arg(long, value_name = "SOURCE")]
        source: Option<String>,
    },
    /// Print one skill's content.
    Show {
        /// Skill id (source/dir), dir name, name, or SKILL.md path.
        skill: String,
        /// Never pipe through $PAGER.
        #[arg(long)]
        no_pager: bool,
    },
}

#[derive(Subcommand)]
pub enum TuiCmd {
    /// Mission feed dashboard.
    Feed {
        #[command(flatten)]
        sel: MissionSel,
    },
    /// New-mission form.
    Launch,
    /// Doctor report.
    Doctor,
    /// MCP / skills / config settings.
    Settings,
}

#[derive(Subcommand)]
pub enum ActionCmd {
    /// Open the new-mission popup.
    NewMission,
    /// Focus the mission feed, or open it.
    OpenFeed,
    /// Open the doctor popup.
    Doctor,
    /// Open the settings pane.
    Settings,
}

pub fn build_state(config: &AppConfig) -> anyhow::Result<crate::mission::AppState> {
    let db = Db::open(&config.db_path())?;
    Ok(crate::mission::AppState::new(config.clone(), db)?)
}

/// Call one MCP tool in-process and return its JSON result. `mission`/`from`
/// flags become explicit identity args; env identity (slot token / pane) is
/// resolved by `Identity::from_env` and takes precedence.
pub fn mission_tool(
    state: &crate::mission::AppState,
    name: &str,
    mut args: serde_json::Value,
    mission: Option<&str>,
    from: Option<&str>,
) -> anyhow::Result<serde_json::Value> {
    if let Some(m) = mission {
        args["mission_id"] = serde_json::Value::String(m.to_string());
    }
    if let Some(f) = from {
        args["from_slot"] = serde_json::Value::String(f.to_string());
    }
    let identity = crate::mcp::Identity::from_env(&state.db);
    Ok(crate::mcp::tools::call(state, &identity, name, &args)?)
}

pub fn run() -> std::process::ExitCode {
    let cli = Cli::parse();
    // Internal entrypoints dispatch before any Ctx construction: hooks must
    // not pay for styles, terminal probes or a read-write DB.
    match &cli.command {
        Command::Hook { cmd } => {
            // Hooks must never take down the plugin event loop on error.
            let result = match cmd {
                HookCmd::Startup => plugin::hook_startup(),
                HookCmd::Event => plugin::hook_event(),
            };
            if let Err(e) = result {
                eprintln!("qoo hook: {e}");
            }
            return std::process::ExitCode::SUCCESS;
        }
        Command::McpStdio => {
            return match crate::mcp::stdio::run() {
                Ok(()) => std::process::ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("Error: {e}");
                    std::process::ExitCode::FAILURE
                }
            };
        }
        Command::Completions { shell } => {
            return match completions::run(*shell) {
                Ok(()) => std::process::ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("error: {}", e.message);
                    std::process::ExitCode::from(e.code)
                }
            };
        }
        _ => {}
    }
    let ctx = Ctx::new(&cli.global);
    match dispatch(&ctx, cli.command) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            e.render(&ctx);
            std::process::ExitCode::from(e.code)
        }
    }
}

fn dispatch(ctx: &Ctx, command: Command) -> Result<(), CliError> {
    dispatch_inner(ctx, command).map_err(CliError::from)
}

fn dispatch_inner(ctx: &Ctx, command: Command) -> anyhow::Result<()> {
    let config = &ctx.config;
    let is_crew = matches!(command, Command::Crew { .. });
    match command {
        Command::Doctor { fix, strict, yes } => doctor::run(ctx, fix, strict, yes)?,
        Command::Hook { .. } | Command::McpStdio | Command::Completions { .. } => {
            unreachable!("dispatched before Ctx")
        }
        Command::Mission { cmd } => mission::run(ctx, cmd)?,
        Command::Mcp { cmd } => mcp::run(ctx, cmd)?,
        Command::Skills { cmd } => skills::run(ctx, cmd)?,
        Command::Tui { cmd } => plugin::run_tui(config, &ctx.scope, cmd)?,
        Command::Action { cmd } => plugin::run_action(config, &ctx.scope, cmd)?,
        Command::Export {
            with_missions,
            output,
            force,
        } => transfer::export(ctx, with_missions, output, force)?,
        Command::Import {
            file,
            overwrite,
            dry_run,
        } => transfer::import(ctx, file, overwrite, dry_run)?,
        Command::Config { cmd } => config::run(ctx, cmd)?,
        Command::Crew { cmd } | Command::Role { cmd } => catalog::run(ctx, is_crew, cmd)?,
    }
    Ok(())
}

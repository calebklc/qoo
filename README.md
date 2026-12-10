# Qoo

Crews, missions, MCP collaboration and a shared mission feed for
[herdr](https://herdr.dev) agents — packaged as the herdr plugin
**`calebklc.qoo`**.

Qoo is a **daemon-less single binary**. There is no web server and no
self-managed PTYs: herdr owns every terminal, layout, agent status, persistence
and remote access. Qoo adds the team layer on top — **Roles** and **Crews** as
git-able TOML files, **Missions** that fan a crew out into a tab of agent panes,
and an in-process MCP coordinator with a live shared feed so agents can hand
work off, ask the human questions, and report progress.

Every `qoo` process (TUI, MCP server, hook, CLI) is short-lived or pane-scoped
and coordinates through SQLite (WAL). Nudges go through `herdr agent prompt`;
when a target agent is blocked at an approval dialog the nudge is queued and
flushed automatically when it returns to `idle` / `done`.

The TUI ships in **English**, **Simplified Chinese**, and **Traditional Chinese**
(`language = "auto"` follows `LC_ALL` / `LC_MESSAGES` / `LANG`).

The mission feed dashboard — live roster on the left, team activity on the
right, with an open `ask_human` question and its selectable answer cards:

![Qoo mission feed dashboard](docs/screenshots/mission-feed.png)

## Install

Requires **herdr ≥ 0.9.5** and a Rust toolchain.

```bash
# Build, install the binary, and link the local plugin checkout
cargo build --release
install -m 755 target/release/qoo ~/.local/bin/qoo
herdr plugin link /path/to/qoo

# Once published on GitHub:
herdr plugin install calebklc/qoo
```

Install the herdr agent integrations so herdr can resume agent sessions natively
after a server restart:

```bash
herdr integration install omp
herdr integration install antigravity-cli
herdr integration install qwen
```

### Register MCP & verify

Run the interactive Doctor TUI (`qoo tui doctor`, or invoke the `Qoo: Doctor`
action in herdr) to inspect binaries, MCP wiring, and herdr integrations — press
`Enter` on any failing item to run its fix action (**Configure MCP** or
**Install integration**).

![Qoo doctor checklist](docs/screenshots/doctor.png)

`qoo doctor` prints the same report as a human-readable
checklist; `qoo doctor --fix` applies the fixes after confirmation, `--strict`
exits 1 on any failure, and `--json` emits the machine-readable report for
scripting.

**Configure MCP** merges a `qoo` entry (`qoo mcp-stdio`) into
`~/.omp/agent/mcp.json` and `~/.gemini/config/mcp_config.json`, backing up any
existing file and preserving all other servers. `qwen-code` receives a per-slot
`--mcp-config` generated automatically at mission start.

### Keybindings & notifications

Add to `~/.config/herdr/config.toml`:

```toml
[[keys.command]]
key = "prefix+m"
type = "plugin_action"
command = "calebklc.qoo.new-mission"
description = "qoo: new mission"

[[keys.command]]
key = "prefix+f"
type = "plugin_action"
command = "calebklc.qoo.open-feed"
description = "qoo: mission feed"

[ui.toast]
delivery = "herdr"
```

Apply without restarting panes:

```bash
herdr server reload-config
```

Available plugin actions (also invocable via `herdr plugin action invoke`):

| Action ID | Purpose |
| --- | --- |
| `calebklc.qoo.new-mission` | Open the New Mission popup (`launch`) |
| `calebklc.qoo.open-feed` | Focus existing feed pane, open the workspace's feed, or show the mission picker |
| `calebklc.qoo.doctor` | Open the Doctor popup with interactive fix actions |
| `calebklc.qoo.settings` | Open the zoomed Settings pane (MCP servers, Skills, `config.toml`) |

## Concepts

- **Role** (`~/.config/qoo/roles/<slug>.toml`): an agent's adapter, model,
  effort, extra args and system prompt.
- **Crew** (`~/.config/qoo/crews/<slug>.toml`): ordered slots referencing roles,
  with optional per-slot adapter/model/effort overrides, a lead flag and a
  worktree flag.
- **Mission**: one tab inside the project workspace — a feed dashboard pane plus
  one pane per slot. Overflow slots spill into extra tabs
  (`layout.max_panes_per_tab`, default `4`). Worktree slots run in qoo-created
  git worktrees under `~/.local/share/qoo/worktrees/<mission>/<slot>` on branch
  `qoo/<short-id>/<slot>` (branches are preserved on cleanup).

On first run (when `~/.config/qoo/crews/` is empty), Qoo seeds **9 starter
roles** and **4 starter crews** (`pair-coding`, `full-squad`, `team-lead-core`,
`team-lead-full`). Existing files are never overwritten.

### Role TOML

```toml
name = "Coder"
description = "Implements features"
adapter = "oh-my-pi"        # oh-my-pi | agy | qwen-code | shell | custom
model = ""                  # empty = adapter default
effort = ""                 # off | minimal | low | medium | high | xhigh | max | auto
extra_args = []
system_prompt = """You are the Coder…"""
```

### Crew TOML

```toml
name = "Pair Coding"
description = "Coder + reviewer"
conventions = """# Team Conventions …"""

[[slots]]
name = "coder"
role = "coder"              # slug of roles/<slug>.toml
lead = true
worktree = false

[[slots]]
name = "reviewer"
role = "reviewer"
adapter = "agy"             # optional overrides: adapter / model / effort
```

Override precedence: **launch override → crew slot override → role**. Model and
effort inherit **only from layers targeting the same adapter**. `config.toml`
adapter defaults apply last.

### `config.toml`

`~/.config/qoo/config.toml` (missing file ⇒ defaults; unknown keys ⇒ warning on
stderr):

```toml
language = "auto"           # auto | en | zh-CN | zh-TW

[agents.oh-my-pi]           # same keys for agy, qwen-code, shell, custom
binary = ""                 # non-empty ⇒ launch via `pane run`
default_model = ""
default_effort = ""
default_extra_args = []

[agents.shell]
shell = ""                  # login shell override

[runtime]
default_auto_nudge = true
default_auto_start = true
nudge_max_attempts = 5

[layout]
max_panes_per_tab = 4

[restore]
auto_restart_slots = false

[notifications]
enabled = true
on_ask_human = true
on_handoff = false
on_error = true
on_idle = false
```

## Example Use Cases

### Feature work with a second pair of eyes

Press `prefix+m` in a herdr workspace, pick **Pair Coding**, enter a title and
goal, and launch. The mission opens as a tab: a feed dashboard plus one agent
pane per slot. From there the team runs itself:

![Qoo new mission form](docs/screenshots/new-mission.png)

```text
@coder     update    Implemented retry backoff in src/retry.rs; 14 tests pass.
@coder     handoff → @reviewer   Please review commit a1b2c3d (retry backoff).
@reviewer  ask_human ❓ Cap retries at 3, or make it configurable?
you        reply     Configurable, default 3.
@reviewer  update    Approved; nit fixed, landed as e4f5a6b.
```

You only ever intervene in the feed (`prefix+f`): `Enter` answers the open
question (option cards are selectable), the composer with `@slot` / `@all`
nudges agents directly. `ask_human` and errors raise herdr toasts, so the tab
can stay in the background.

### Parallel changes without touching your checkout

The **Team Lead · Core** preset gives the implementer `worktree = true`. When
the mission starts, Qoo creates a git worktree under
`~/.local/share/qoo/worktrees/<mission>/<slot>` on branch
`qoo/<short-id>/<slot>`, and launches the agent there — your main checkout
stays clean while the reviewer audits the branch in the same feed. Land the
work by merging the branch yourself; `W` in the feed (or
`qoo mission cleanup-worktrees`) removes the worktrees and keeps the branches.

### Drive a mission from a script or another terminal

Inside a slot pane `qoo mission …` needs no flags; from anywhere else pass
`--mission`. This makes non-MCP agents (and humans) first-class feed
participants:

```bash
qoo mission post "Smoke tests pass on staging"
qoo mission handoff qa "Verify the exported CSV; fixtures in tests/data" --from coder
qoo mission ask "Deploy now or wait?" --option 'A=Deploy' --option 'B=Wait' --recommended A
qoo mission check-reply --wait        # block until the human answers (exit 124 on --timeout)
qoo mission nudge qa "blocker cleared, go" --mission 7
```

`--mission` accepts a full ID, a unique ID prefix (≥ 4 chars), or a title —
`qoo mission context 1a2b` and `qoo mission feed "Refactor auth"` both work.
Destructive commands (`delete`, `archive`, `prune`) show a preview and ask for
confirmation; pass `-y/--yes` to skip it (required in non-interactive shells).

### A standing second brain

**Team Lead · Full** runs five slots — `lead`, `implementer`, `reviewer`,
`verifier` and a **Standing Assistant** on the low-cost `qwen-code` adapter.
The assistant keeps project docs and the tracker current and answers fact-check
requests on the shared feed, so the lead never leaves its review loop to grep
the tree. With `layout.max_panes_per_tab = 4` the fifth slot spills into an
extra tab; mid-run the assistant can still be steered directly —
`qoo mission nudge assistant "verify the deps list" --mission <ID>` — or
`@assistant` from the feed composer.

### The TUI screens, opened straight from the shell

Every TUI screen is also a `qoo tui` subcommand, so you can drive Qoo from a
plain terminal instead of the herdr `prefix+m` / `prefix+f` actions — handy over
SSH, in a scratch pane, or when you just want the launch form without the
popup:

```bash
qoo tui launch              # new-mission form (crew → title/goal/cwd → launch)
qoo tui feed                # current workspace mission's feed dashboard
qoo tui feed "Refactor auth"  # pin one mission by ID, unique prefix or title
qoo tui doctor              # health checklist — Enter applies a fix
qoo tui settings            # MCP Servers / Skills / Config tabs
```

The `feed` screen picks its mission exactly like the CLI: inside a slot pane
`qoo tui feed` resolves the mission from `QOO_TOKEN` / the pane identity and
opens it; with no slot it lists the workspace's active missions in a picker (all
missions if there is no workspace). So from anywhere:

```bash
qoo tui feed                          # resume wherever you left off
qoo tui feed 1a2b && qoo tui doctor   # open a mission, then check wiring
```

Once the feed is open you are driving the whole crew from the keyboard —
`s`/`x`/`r` start, stop and restart a selected slot, `n` nudges it, `Enter`
answers the latest question, `W` cleans up worktrees, `X` archives the mission,
and `?` shows every shortcut. Away from the feed, `qoo tui settings` toggles or
adds MCP servers and previews skills, and `qoo tui doctor` fixes a missing
`qoo` MCP entry — all without leaving the terminal.

## Adapters

| Adapter | Binary | MCP Setup | Notes |
| --- | --- | --- | --- |
| `oh-my-pi` | `omp` | Doctor → Configure MCP (`~/.omp/agent/mcp.json`) | `--append-system-prompt`, `--model`, `--thinking`; auto-discovers models/efforts |
| `agy` | `agy` | Doctor → Configure MCP (`~/.gemini/config/mcp_config.json`) | `--model`, `--effort`; briefing delivered via `BRIEFING.md` + initial nudge |
| `qwen-code` | `qwen` | Automatic per-slot `--mcp-config` | Effort via `QWEN_CODE_SYSTEM_SETTINGS_PATH`; auto-injects `NODE_OPTIONS` title preload for herdr detection |
| `shell` | `$SHELL` | Uses `qoo mission …` CLI directly | Login shell with `QOO_*` env |
| `custom` | `extra_args[0]` | Uses `qoo mission …` CLI directly | Command and args taken from `extra_args` |

## MCP Collaboration Tools

Agents in a mission get six tools via `qoo mcp-stdio` (or the `qoo mission …`
CLI fallback). Identity resolves from `QOO_TOKEN`, falling back to
`(HERDR_SOCKET_PATH, HERDR_PANE_ID)` after herdr restarts, or explicit
`mission_id` / `from_slot` arguments:

| Tool | Purpose |
| --- | --- |
| `mission_get_context` | Goal, conventions, your role/cwd, full roster with live herdr statuses |
| `mission_read_feed` | Chronological team feed (`since_id` polling) |
| `mission_post_update` | Post a concise progress update |
| `mission_handoff` | Pass work to another slot (auto-nudges its pane; queues if blocked) |
| `mission_ask_human` | Ask a blocking question (supports selectable `options` with groups); sets a `❓` pane title & toast |
| `mission_check_reply` | Poll for the human's answer |

## TUI Shortcuts

### Mission Feed (`qoo tui feed` / `prefix+f`)

- **Roster & slots**: `↑`/`↓` (`k`/`j`) select slot · `s` start · `x` stop ·
  `r` restart · `n` nudge · `f` focus slot pane
- **Reply / focus**: `Enter` replies to the latest unresolved `ask_human`
  (option cards: `↑`/`↓`, `Space` toggle, `t` free-text reply, `Enter` send,
  `Esc` cancel; free-text questions open the composer directly) or focuses the
  selected slot when no question is open
- **Composer**: `Tab` or `i` focus composer · prefix with `@slot` or `@all` ·
  `Enter` send · `Shift+Enter` newline · `Ctrl+E` open `$EDITOR` · `Ctrl+N` (or
  `N` outside composer) toggle nudge · `Esc` leave composer
- **Feed & mission**: `PageUp`/`PageDown` scroll (`End`/`G` resume auto-tail) ·
  `A` toggle mission auto-nudge · `W` cleanup worktrees · `X` archive mission ·
  `?` help · `q`/`Esc` quit

### New Mission (`qoo tui launch` / `prefix+m`)

- Pick a crew → enter title, goal, working directory (`Enter` on cwd opens
  `$EDITOR`), auto-start/auto-nudge toggles, and per-slot overrides (`←`/`→` or
  `Space` cycle adapter, discovered models, effort, and worktree) → `Enter` on
  **Launch Mission**.

### Settings (`qoo tui settings`)

![Qoo settings — MCP servers](docs/screenshots/settings-mcp.png)

- `Tab` / `←` / `→` switch between **MCP Servers**, **Skills**, and **Config**.
- **MCP**: `Enter` enable/disable · `a` add stdio server (`←`/`→` pick agent,
  `Tab` next field, `Enter` newline in Args, `Ctrl+S` save) · `d` delete.
- **Skills**: `Enter` preview (`↑`/`↓`/`PageUp`/`PageDown` scroll, `Esc` back).
- **Config**: `↑`/`↓`/`PageUp`/`PageDown` scroll · `e` edit `config.toml` in
  `$EDITOR`.

## Remote Access

There is no Qoo auth or remote server layer — use herdr's:

- `herdr --remote <ssh-target>` attaches to a remote herdr server.
- The [Ovis](https://github.com/devswha/ovis) plugin renders any herdr pane
  (including the Qoo feed) in a browser or phone client.

## CLI Reference

```text
qoo mission (list|ls | context|show | feed | post | handoff | ask | check-reply |
             start-slot|start | stop-slot|stop | restart-slot|restart | nudge |
             archive | delete|rm | cleanup-worktrees | prune) …   [alias: m]
qoo doctor [--fix] [--strict] [--json]
qoo crew (list|ls | show | edit | new | rm | validate) · qoo role (…)
qoo mcp (list | enable | disable | rm|remove | add) · qoo skills (list | show)
qoo config (path | show | get | set | unset | edit)
qoo export [--with-missions] [-o FILE] [--force] · qoo import FILE [--overwrite] [--dry-run]
qoo completions (bash | zsh | fish | elvish | powershell)
qoo tui (feed [MISSION] | launch | doctor | settings)
```

Global flags (accepted before or after any subcommand): `--json` (machine-readable
output), `--color auto|always|never`, `--no-input` (never prompt). The plugin
entrypoints `qoo hook`, `qoo action` and `qoo mcp-stdio` still work but are hidden
from `--help`.

Inside a slot pane, `qoo mission …` works without flags. Data lives in
`~/.local/share/qoo/` (`qoo.db`, `briefings/`, `runtime/`, `worktrees/`) and
configuration lives in `~/.config/qoo/`.

### Shell completions

```bash
source <(qoo completions bash)          # bash
qoo completions zsh > ~/.zfunc/_qoo     # zsh (then restart the shell)
qoo completions fish > ~/.config/fish/completions/qoo.fish
```

### Output & scripting

Every command prints styled, human-readable text by default and reproduces the
legacy JSON with `--json`. Colors turn off automatically when stdout is not a
TTY, when `NO_COLOR` is set, or inside a slot pane; `--color` overrides this.
Interactive prompts (pickers, confirmations) are disabled when `--json`,
`--no-input`, `CI`, a non-TTY, or a slot identity is present — an ambiguity then
becomes an error listing candidates, and destructive commands require `--yes`.

Exit codes: `0` success · `1` error · `2` usage · `124` `check-reply --wait`
timeout · `130` prompt cancelled (Esc / Ctrl+C).

### Environment Variables

| Variable | Default | Purpose |
| --- | --- | --- |
| `QOO_DATA_DIR` | `~/.local/share/qoo` | SQLite DB, briefings, runtime files, worktrees |
| `QOO_CONFIG_DIR` | `~/.config/qoo` | `config.toml`, `roles/`, `crews/` |
| `QOO_EXTRA_PATH` | — | Extra `PATH` prefix for agent discovery |
| `QOO_BIN` | `~/.local/bin/qoo` | Override binary path used by `bin/qoo.sh` |
| `EDITOR` / `VISUAL` | `vi` | Fallback editor when `editor` in `config.toml` is unset (supports arguments, e.g. `qoo config set editor nano`) |

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

See [AGENTS.md](AGENTS.md) for the atomic install and plugin verification
procedure.

## License

MIT

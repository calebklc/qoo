---
description: Build, test, atomic install and herdr-plugin verification rules for Qoo (daemon-less herdr plugin).
---

# Qoo Build & Deploy Rules

Qoo is a daemon-less single binary packaged as the herdr plugin `calebklc.qoo`.
There is **no web UI, no HTTP server and no systemd service**. herdr owns every
PTY; Qoo processes (TUI, MCP, hooks, CLI) coordinate through SQLite. Follow this
procedure whenever building or redeploying the repository checkout.

## 1. When to Redeploy
- Rebuild and reinstall the binary when Rust sources change. There is no service
  to restart: open TUI panes keep the old binary until reopened, and agent MCP
  processes pick up the new binary when the agents restart.
- Do **not** restart the user's default herdr server (it would kill the processes
  in every workspace). The plugin startup hook runs at the next natural server
  start. Experiments use an isolated named session (`herdr --session <name>`).

## 2. Pre-Flight
- Non-login shell `PATH`: ensure toolchains resolve before `cargo`:
  ```bash
  export PATH="$HOME/.local/share/mise/shims:$HOME/.local/bin:$HOME/.cargo/bin:$HOME/.bun/bin:$PATH"
  ```
- Never touch the user's default herdr session for experiments; use a named
  session and clean it up afterwards.

## 3. Build & Test (all must pass before installing)
```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```
Abort if any step fails. There is no frontend build step.

## 4. Atomic Binary Install (avoid ETXTBSY)
Never `cp` over a running binary. Install via a staging file on the same
filesystem followed by an atomic rename:
```bash
install -m 755 target/release/qoo ~/.local/bin/qoo.new && mv -f ~/.local/bin/qoo.new ~/.local/bin/qoo
```

## 5. Plugin Manifest
- Re-run `herdr plugin link <repo-root>` (from the checkout) **only if
  `herdr-plugin.toml` changed**; a binary-only rebuild does not need a re-link.
- Do not overwrite the user's `~/.config/herdr/config.toml`; apply targeted edits
  (keybindings, `[ui.toast]` delivery) and `herdr server reload-config`.

## 6. Post-Deploy Verification
```bash
herdr plugin list --json                       # calebklc.qoo enabled, warnings empty
herdr plugin log list --plugin calebklc.qoo --limit 20
qoo doctor                                     # binaries, MCP wiring, herdr integration
```
Confirm the plugin is enabled with no manifest warnings, recent hook/action logs
succeed, and `qoo doctor` reports the expected integrations. Report the deployed
commit and any warnings.

## 7. Coding Rules
- **English-only codebase.** All source, comments, docstrings, identifiers,
  error/log messages, scripts, manifests, TOML presets, docs and commit messages
  must be in English. The only non-English text is localized UI strings in
  `locales/zh-CN.yml` / `locales/zh-TW.yml` (and explicit i18n/CJK test fixtures).
- All herdr access is isolated in `src/herdr.rs`; keep it that way.
- Hooks must stay cheap: `qoo hook event` exits fast for panes that are not qoo
  slots of the current socket (read-only DB, one indexed lookup).
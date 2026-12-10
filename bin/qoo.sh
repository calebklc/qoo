#!/bin/sh
# Resolve the qoo binary: $QOO_BIN -> ~/.local/bin/qoo -> plugin checkout build.
# Plugin commands run with the plugin root as cwd and no shell expansion, so
# this wrapper locates the binary the same way for hooks, actions and panes.
for c in "${QOO_BIN:-}" "$HOME/.local/bin/qoo" "${HERDR_PLUGIN_ROOT:-.}/target/release/qoo" "${HERDR_PLUGIN_ROOT:-.}/target/debug/qoo"; do
  [ -n "$c" ] && [ -x "$c" ] && exec "$c" "$@"
done
echo "qoo: binary not found (build with cargo build --release)" >&2
exit 127
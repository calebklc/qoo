#!/usr/bin/env python3
"""Fake herdr CLI for qoo integration tests.

Point HERDR_BIN_PATH at this file. Every invocation appends its argv (as JSON)
to $FAKE_HERDR_LOG and returns canned JSON keyed by subcommand. A JSON state
file at $FAKE_HERDR_STATE controls pane inventory, blocked agents and forced
errors; the fake writes it back after mutations so later reads stay consistent.

State shape:
  {
    "panes": { "<pane_id>": {pane_id, tab_id, workspace_id, agent, agent_status, cwd, ...} },
    "blocked": ["<agent target>", ...],
    "agent_start_error": null | "agent_not_ready" | ...,
    "fail": ["plugin.pane.open", ...],   # method keys forced to error
    "next_pane": 100, "next_tab": 100
  }
"""
import json
import os
import sys

LOG = os.environ.get("FAKE_HERDR_LOG", "/tmp/fake-herdr.log")
STATE = os.environ.get("FAKE_HERDR_STATE", "/tmp/fake-herdr-state.json")


def load_state():
    try:
        with open(STATE) as f:
            return json.load(f)
    except (FileNotFoundError, json.JSONDecodeError):
        return {}


def save_state(state):
    with open(STATE, "w") as f:
        json.dump(state, f)


def out(result):
    print(json.dumps({"id": "fake", "result": result}))
    sys.exit(0)


def err(code, message="fake error"):
    print(json.dumps({"id": "fake", "error": {"code": code, "message": message}}))
    sys.exit(1)


def new_pane(state, tab_id="w1:t1", ws="w1", cwd="/tmp", agent=None, status="unknown"):
    n = state.get("next_pane", 100)
    state["next_pane"] = n + 1
    pid = f"w1:p{n}"
    state.setdefault("panes", {})[pid] = {
        "pane_id": pid,
        "tab_id": tab_id,
        "workspace_id": ws,
        "agent": agent,
        "agent_status": status,
        "cwd": cwd,
        "foreground_cwd": cwd,
        "focused": False,
        "revision": 0,
    }
    return pid


def main():
    argv = sys.argv[1:]
    with open(LOG, "a") as f:
        f.write(json.dumps(argv) + "\n")
    state = load_state()
    state.setdefault("panes", {})
    state.setdefault("blocked", [])
    state.setdefault("fail", [])

    def failed(method):
        return method in state.get("fail", [])

    if not argv:
        err("invalid_params", "no command")

    # herdr --version
    if argv[0] == "--version":
        print("herdr 0.9.5")
        sys.exit(0)

    cmd = argv[0]

    if cmd == "integration":
        if argv[1] == "status":
            print("omp: current (v10) (/home/u/.omp/agent/extensions/herdr-omp-agent-state.ts)")
            print("antigravity-cli: current (v1) (/home/u/.gemini/config/hooks/herdr-agent-state.sh)")
            print("qwen: current (v2) (/home/u/.qwen/hooks/herdr-agent-session.sh)")
            sys.exit(0)
        if argv[1] == "install":
            out({"type": "ok"})
        err("invalid_params", "integration")

    if cmd == "plugin":
        if argv[1] == "list":
            out({"type": "plugin_list", "plugins": [
                {"plugin_id": "calebklc.qoo", "name": "Qoo", "enabled": True, "warnings": None}
            ]})
        if argv[1] == "pane":
            if argv[2] == "open":
                if failed("plugin.pane.open"):
                    err("internal", "forced plugin.pane.open failure")
                entry = argv[argv.index("--entrypoint") + 1] if "--entrypoint" in argv else ""
                placement = argv[argv.index("--placement") + 1] if "--placement" in argv else "overlay"
                if placement in ("popup", "overlay"):
                    out({"type": "ok"})
                ws = argv[argv.index("--workspace") + 1] if "--workspace" in argv else "w1"
                pid = new_pane(state, tab_id=f"w1:t{state.get('next_tab', 100)}", ws=ws)
                save_state(state)
                out({"type": "plugin_pane_opened", "plugin_pane": {"entrypoint": entry, "pane": state["panes"][pid]}})
            if argv[2] in ("focus", "close"):
                out({"type": "ok"})
        err("invalid_params", "plugin")

    if cmd == "workspace":
        if argv[1] == "get":
            ws = argv[2]
            out({"type": "workspace_info", "workspace": {
                "workspace_id": ws, "label": "fake", "tab_count": 1, "pane_count": len(state["panes"])
            }})
        err("invalid_params", "workspace")

    if cmd == "tab":
        if argv[1] == "create":
            if failed("tab.create"):
                err("internal", "forced tab.create failure")
            n = state.get("next_tab", 100)
            state["next_tab"] = n + 1
            tab_id = f"w1:t{n}"
            ws = argv[argv.index("--workspace") + 1] if "--workspace" in argv else "w1"
            cwd = argv[argv.index("--cwd") + 1] if "--cwd" in argv else "/tmp"
            pid = new_pane(state, tab_id=tab_id, ws=ws, cwd=cwd)
            save_state(state)
            out({"type": "tab_created", "tab": {"tab_id": tab_id, "workspace_id": ws},
                 "root_pane": state["panes"][pid]})
        if argv[1] == "rename":
            out({"type": "ok"})
        err("invalid_params", "tab")

    if cmd == "pane":
        sub = argv[1]
        if sub == "split":
            if failed("pane.split"):
                err("internal", "forced pane.split failure")
            target = argv[2]
            parent = state["panes"].get(target, {})
            cwd = argv[argv.index("--cwd") + 1] if "--cwd" in argv else parent.get("cwd", "/tmp")
            pid = new_pane(state, tab_id=parent.get("tab_id", "w1:t1"),
                         ws=parent.get("workspace_id", "w1"), cwd=cwd)
            save_state(state)
            out({"type": "pane_split", "pane": state["panes"][pid]})
        if sub == "get":
            pid = argv[2]
            if pid in state["panes"]:
                out({"type": "pane_info", "pane": state["panes"][pid]})
            err("pane_not_found", f"pane {pid} not found")
        if sub == "list":
            ws = argv[argv.index("--workspace") + 1] if "--workspace" in argv else "w1"
            panes = [p for p in state["panes"].values() if p.get("workspace_id") == ws]
            out({"type": "pane_list", "panes": panes})
        if sub == "run":
            pid = argv[2]
            kind = state.get("pane_run_agent")
            if kind and pid in state["panes"]:
                state["panes"][pid]["agent"] = kind
                state["panes"][pid]["agent_status"] = "idle"
                save_state(state)
            out({"type": "ok"})
        if sub == "close":
            pid = argv[2]
            state["panes"].pop(pid, None)
            save_state(state)
            out({"type": "ok"})
        if sub == "send-keys":
            pid = argv[2]
            # Two Ctrl+C presses exit the CLI: model the agent leaving so
            # stop/restart tests see the pane become a plain shell.
            if "ctrl+c" in argv and pid in state["panes"]:
                state["panes"][pid]["agent"] = None
                state["panes"][pid]["agent_status"] = "unknown"
                save_state(state)
            out({"type": "ok"})
        if sub in ("send-text", "focus", "report-metadata", "report-agent",
                   "report-agent-session", "release-agent"):
            out({"type": "ok"})
        err("invalid_params", "pane " + sub)

    if cmd == "agent":
        sub = argv[1]
        if sub == "start":
            if failed("agent.start"):
                err("internal", "forced agent.start failure")
            name = argv[2]
            pane = argv[argv.index("--pane") + 1] if "--pane" in argv else None
            forced = state.get("agent_start_error")
            if forced:
                # A not-ready startup still leaves the agent present in the pane.
                if forced == "agent_not_ready" and pane and pane in state["panes"]:
                    state["panes"][pane]["agent"] = "omp"
                    state["panes"][pane]["agent_status"] = "blocked"
                    save_state(state)
                err(forced, "forced agent start error")
            if pane and pane in state["panes"]:
                kind = argv[argv.index("--kind") + 1] if "--kind" in argv else "omp"
                state["panes"][pane]["agent"] = kind
                state["panes"][pane]["agent_status"] = "idle"
                save_state(state)
            out({"type": "agent_started", "agent": {"name": name, "pane_id": pane, "agent_status": "idle"}})
        if sub == "prompt":
            target = argv[2]
            if target in state.get("blocked", []):
                err("agent_blocked", f"agent {target} is blocked")
            out({"type": "agent_prompted", "agent": {"agent_status": "working"}})
        if sub == "rename":
            out({"type": "ok"})
        if sub in ("send-keys", "focus", "wait", "get", "read"):
            out({"type": "ok"})
        err("invalid_params", "agent " + sub)

    if cmd == "notification":
        out({"type": "notification_show", "shown": True, "reason": "ok"})

    err("invalid_params", "unknown command " + cmd)


if __name__ == "__main__":
    main()
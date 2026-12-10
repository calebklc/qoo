//! `qoo mission` commands. Single data path, two renderers: `--json` keeps
//! the legacy tool JSON byte-compatible; the default is human-readable text
//! produced by the pure functions in `render`.

use serde_json::{json, Value};

use crate::db::models::{FeedEvent, Mission, MissionStatus, SlotState};
use crate::db::Db;
use crate::mission::{AppState, NudgeOutcome};

use super::context::Ctx;
use super::error::CliError;
use super::output::{self, short_id, tilde};
use super::render;
use super::resolve::{self, pick_mission, resolve_slot, Resolution, Scope};
use super::{prompt, MissionCmd};

pub fn run(ctx: &Ctx, cmd: MissionCmd) -> Result<(), CliError> {
    // List does not need a full AppState (no catalog/herdr) — keep it fast.
    if let MissionCmd::List { active, archived } = cmd {
        return list(ctx, active, archived);
    }
    let state = super::build_state(&ctx.config)?;
    match cmd {
        MissionCmd::List { .. } => unreachable!(),
        MissionCmd::Context { sel } => {
            let mid = tool_mission_id(ctx, &state, sel.needle())?;
            let v = super::mission_tool(
                &state,
                "mission_get_context",
                json!({}),
                mid.as_deref(),
                None,
            )?;
            if ctx.json {
                return ctx.print_json(&v);
            }
            ctx.out_line(&render::context(&v, &ctx.styles, output::term_width()));
            Ok(())
        }
        MissionCmd::Feed {
            sel,
            since,
            limit,
            oneline,
            follow,
        } => {
            let mid = tool_mission_id(ctx, &state, sel.needle())?;
            let v = super::mission_tool(
                &state,
                "mission_read_feed",
                json!({"since_id": since, "limit": limit}),
                mid.as_deref(),
                None,
            )?;
            if ctx.json && !follow {
                return ctx.print_json(&v);
            }
            let events: Vec<FeedEvent> = serde_json::from_value(v["events"].clone())
                .map_err(|e| CliError::new(format!("bad feed payload: {e}")))?;
            let latest = v["latest_id"].as_i64().unwrap_or(0);
            if ctx.json {
                // NDJSON while following: one JSON event per line.
                for e in &events {
                    ctx.out_line(
                        &serde_json::to_string(e).map_err(|e| CliError::new(e.to_string()))?,
                    );
                }
            } else {
                ctx.out_line(&render::feed(
                    &events,
                    latest,
                    &ctx.styles,
                    output::term_width(),
                    oneline,
                ));
            }
            if !follow {
                return Ok(());
            }
            let mission_id = effective_mission_id(ctx, &state, mid.as_deref())
                .ok_or_else(|| CliError::new("no mission context"))?;
            // Advance from the last printed event (not latest_id) so an
            // initial --limit truncation is drained rather than skipped.
            let mut last = events.last().map(|e| e.id).unwrap_or(latest);
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let latest_id = state.db.latest_feed_id(&mission_id)?;
                if latest_id <= last {
                    continue;
                }
                let new_events = state.db.list_feed(&mission_id, last, 500)?;
                if ctx.json {
                    for e in &new_events {
                        ctx.out_line(
                            &serde_json::to_string(e).map_err(|e| CliError::new(e.to_string()))?,
                        );
                    }
                } else if !new_events.is_empty() {
                    let rendered = render::feed_events(
                        &new_events,
                        &ctx.styles,
                        output::term_width(),
                        oneline,
                    );
                    ctx.out_line(rendered.trim_end_matches('\n'));
                }
                last = new_events.last().map(|e| e.id).unwrap_or(latest_id);
            }
        }
        MissionCmd::Post {
            summary,
            details,
            sel,
            from,
        } => {
            let from = strip_at(from.as_deref());
            let mid = tool_mission_id(ctx, &state, sel.needle())?;
            let v = super::mission_tool(
                &state,
                "mission_post_update",
                json!({"summary": summary, "details": details}),
                mid.as_deref(),
                from,
            )?;
            if ctx.json {
                return ctx.print_json(&v);
            }
            let m = current_mission(ctx, &state, mid.as_deref())?;
            let evid = v["event_id"].as_i64().unwrap_or(0);
            ctx.out_line(&output::success(
                &ctx.styles,
                &format!(
                    "Posted update #{evid} to \"{}\" ({})",
                    m.title,
                    short_id(&m.id)
                ),
            ));
            Ok(())
        }
        MissionCmd::Handoff {
            to_slot,
            summary,
            details,
            sel,
            from,
        } => {
            let to = to_slot.strip_prefix('@').unwrap_or(&to_slot);
            let from = strip_at(from.as_deref());
            let mid = tool_mission_id(ctx, &state, sel.needle())?;
            // Suggestion-rich error before the tool call when the mission is
            // already known.
            if let Some(id) = effective_mission_id(ctx, &state, mid.as_deref()) {
                resolve_slot(&state.db, &id, to)?;
            }
            let v = super::mission_tool(
                &state,
                "mission_handoff",
                json!({"to_slot": to, "summary": summary, "details": details}),
                mid.as_deref(),
                from,
            )?;
            if ctx.json {
                return ctx.print_json(&v);
            }
            let evid = v["event_id"].as_i64().unwrap_or(0);
            let suffix = if v["nudged"].as_bool().unwrap_or(false) {
                "— wake-up nudge sent".to_string()
            } else {
                format!("— not nudged (auto-nudge off or @{to} not running)")
            };
            ctx.out_line(&output::success(
                &ctx.styles,
                &format!("Handed off to @{to} (#{evid}) {suffix}"),
            ));
            Ok(())
        }
        MissionCmd::Ask {
            question,
            context,
            options,
            option,
            recommended,
            sel,
            from,
        } => {
            let mut args = json!({"question": question, "context": context});
            if !option.is_empty() {
                let mut arr = Vec::new();
                for o in &option {
                    let (key, label) = o.split_once('=').ok_or_else(|| {
                        CliError::new(format!("--option '{o}' must be KEY=LABEL"))
                    })?;
                    let key = key.trim();
                    arr.push(json!({
                        "key": key,
                        "label": label.trim(),
                        "recommended": recommended.as_deref().map(str::trim) == Some(key),
                    }));
                }
                if let Some(rec) = recommended.as_deref().map(str::trim) {
                    if !arr.iter().any(|o| o["key"].as_str() == Some(rec)) {
                        return Err(CliError::new(format!(
                            "--recommended '{rec}' does not match any --option key"
                        )));
                    }
                }
                args["options"] = Value::Array(arr);
            } else if let Some(opts) = options {
                args["options"] = serde_json::from_str(&opts)
                    .map_err(|e| CliError::new(format!("--options is not valid JSON: {e}")))?;
            }
            let from = strip_at(from.as_deref());
            let mid = tool_mission_id(ctx, &state, sel.needle())?;
            let v = super::mission_tool(&state, "mission_ask_human", args, mid.as_deref(), from)?;
            if ctx.json {
                return ctx.print_json(&v);
            }
            let qid = v["question_id"].as_i64().unwrap_or(0);
            ctx.out_line(&format!(
                "{} Question #{qid} posted.",
                ctx.styles.paint(ctx.styles.accent, "?")
            ));
            ctx.out_line(&format!(
                "  Poll: qoo mission check-reply {qid}   (or: qoo mission check-reply --wait)"
            ));
            Ok(())
        }
        MissionCmd::CheckReply {
            question_id,
            sel,
            from,
            wait,
            timeout,
            interval,
        } => {
            let from = strip_at(from.as_deref());
            let mid = tool_mission_id(ctx, &state, sel.needle())?;
            let qid = match question_id {
                Some(id) => id,
                None => latest_question_id(ctx, &state, mid.as_deref(), from)?,
            };
            let check = |qid: i64| -> Result<Value, CliError> {
                Ok(super::mission_tool(
                    &state,
                    "mission_check_reply",
                    json!({"question_id": qid}),
                    mid.as_deref(),
                    from,
                )?)
            };
            let v = check(qid)?;
            if !wait || v["resolved"].as_bool().unwrap_or(false) {
                if ctx.json {
                    return ctx.print_json(&v);
                }
                print_reply(ctx, qid, &v);
                return Ok(());
            }
            if !ctx.json {
                ctx.err_line(&format!(
                    "{} Waiting for the human to answer #{qid} … (Ctrl+C to stop)",
                    ctx.styles.paint(ctx.styles.warn, "⏳")
                ));
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout);
            loop {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    return Err(CliError::timeout(format!(
                        "question #{qid} not answered within {timeout}s"
                    )));
                }
                std::thread::sleep(remaining.min(std::time::Duration::from_secs(interval.max(1))));
                let v = check(qid)?;
                if v["resolved"].as_bool().unwrap_or(false) {
                    if ctx.json {
                        return ctx.print_json(&v);
                    }
                    print_reply(ctx, qid, &v);
                    return Ok(());
                }
            }
        }
        MissionCmd::StartSlot { slots, all, sel } => {
            slot_batch(ctx, &state, sel.needle(), &slots, all, SlotAction::Start)
        }
        MissionCmd::StopSlot { slots, all, sel } => {
            slot_batch(ctx, &state, sel.needle(), &slots, all, SlotAction::Stop)
        }
        MissionCmd::RestartSlot { slots, all, sel } => {
            slot_batch(ctx, &state, sel.needle(), &slots, all, SlotAction::Restart)
        }
        MissionCmd::Nudge { slot, message, sel } => {
            nudge(ctx, &state, sel.needle(), &slot, &message)
        }
        MissionCmd::Archive {
            missions,
            mission_flag,
            yes,
        } => archive(ctx, &state, &missions, mission_flag.as_deref(), yes),
        MissionCmd::Delete {
            missions,
            mission_flag,
            yes,
        } => delete(ctx, &state, &missions, mission_flag.as_deref(), yes),
        MissionCmd::CleanupWorktrees { sel, yes } => {
            cleanup_worktrees(ctx, &state, sel.needle(), yes)
        }
        MissionCmd::Prune { older_than, yes } => prune(ctx, &state, older_than.as_deref(), yes),
    }
}

// ---- helpers ----

fn strip_at(s: Option<&str>) -> Option<&str> {
    s.map(|v| v.strip_prefix('@').unwrap_or(v))
}

fn plural(n: usize, singular: &str) -> String {
    if n == 1 {
        format!("1 {singular}")
    } else {
        format!("{n} {singular}s")
    }
}

/// Tool commands keep today's identity semantics: env identity wins inside
/// `resolve_caller`; a needle resolves to a full id first so prefixes and
/// titles work. Without either, pick from the context (prompt or candidates).
fn tool_mission_id(
    ctx: &Ctx,
    state: &AppState,
    needle: Option<&str>,
) -> Result<Option<String>, CliError> {
    if let Some(n) = needle {
        return Ok(Some(
            pick_mission(ctx, &state.db, Some(n), Scope::Any, "use")?.id,
        ));
    }
    let identity = resolve::identity_from_scope(&state.db, &ctx.scope);
    if identity.slot.is_some() || identity.mission_id.is_some() {
        return Ok(None);
    }
    Ok(Some(
        pick_mission(ctx, &state.db, None, Scope::Active, "use")?.id,
    ))
}

fn effective_mission_id(ctx: &Ctx, state: &AppState, mid: Option<&str>) -> Option<String> {
    if let Some(id) = mid {
        return Some(id.to_string());
    }
    let identity = resolve::identity_from_scope(&state.db, &ctx.scope);
    identity.slot.map(|s| s.mission_id).or(identity.mission_id)
}

fn current_mission(ctx: &Ctx, state: &AppState, mid: Option<&str>) -> Result<Mission, CliError> {
    let id =
        effective_mission_id(ctx, state, mid).ok_or_else(|| CliError::new("no mission context"))?;
    Ok(state.db.get_mission(&id)?)
}

/// `check-reply` without an id: the caller slot's latest question (any
/// resolved state). Needs a slot identity (env or --from).
fn latest_question_id(
    ctx: &Ctx,
    state: &AppState,
    mid: Option<&str>,
    from: Option<&str>,
) -> Result<i64, CliError> {
    let identity = resolve::identity_from_scope(&state.db, &ctx.scope);
    let slot_name = from
        .map(|s| s.strip_prefix('@').unwrap_or(s).to_string())
        .or_else(|| identity.slot.as_ref().map(|s| s.slot_name.clone()))
        .or(identity.slot_name.clone());
    let mission_id = mid
        .map(str::to_string)
        .or_else(|| identity.slot.as_ref().map(|s| s.mission_id.clone()))
        .or(identity.mission_id.clone());
    let (Some(mission_id), Some(slot_name)) = (mission_id, slot_name) else {
        return Err(
            CliError::new("no caller slot to derive the latest question from")
                .hint("pass a question id"),
        );
    };
    let q = state
        .db
        .latest_question_from(&mission_id, &slot_name)?
        .ok_or_else(|| {
            CliError::new(format!(
                "no question from @{slot_name} in mission {}",
                short_id(&mission_id)
            ))
            .hint("pass a question id")
        })?;
    Ok(q.id)
}

fn print_reply(ctx: &Ctx, qid: i64, v: &Value) {
    if v["resolved"].as_bool().unwrap_or(false) {
        let reply = &v["reply"];
        let rid = reply["id"].as_i64().unwrap_or(0);
        let clock = output::local_clock(reply["created_at"].as_str().unwrap_or(""));
        let summary = reply["summary"].as_str().unwrap_or("");
        ctx.out_line(&output::success(
            &ctx.styles,
            &format!("Answered (#{rid}, {clock}): {summary}"),
        ));
        let details = reply["details"].as_str().unwrap_or("");
        if !details.is_empty() {
            ctx.out_line(&output::wrap_indent(
                details,
                2,
                output::term_width() as usize,
            ));
        }
    } else {
        ctx.out_line(&format!(
            "{} Question #{qid} is still waiting for the human.",
            ctx.styles.paint(ctx.styles.warn, "⏳")
        ));
    }
}

// ---- list ----

fn list(ctx: &Ctx, active: bool, archived: bool) -> Result<(), CliError> {
    let db = Db::open(&ctx.config.db_path())?;
    let status = if active {
        Some(MissionStatus::Active)
    } else if archived {
        Some(MissionStatus::Archived)
    } else {
        None
    };
    let missions = db.list_missions(status)?;
    if ctx.json {
        // Legacy shape and order (created_at DESC).
        let rows: Vec<Value> = missions
            .iter()
            .map(|m| {
                json!({
                    "id": m.id, "title": m.title, "status": m.status,
                    "cwd": m.cwd, "created_at": m.created_at,
                })
            })
            .collect();
        return ctx.print_json(&Value::Array(rows));
    }
    if missions.is_empty() {
        let msg = if active {
            "No active missions."
        } else if archived {
            "No archived missions."
        } else {
            "No missions yet. Launch one with prefix+m or `qoo tui launch`."
        };
        ctx.out_line(msg);
        return Ok(());
    }
    // Match what `context` / `feed` select by default: active missions first,
    // falling back to an explicit slot/env identity if that mission is archived.
    let marker = match resolve::resolve_mission(&db, &ctx.scope, None, Scope::Active)? {
        Resolution::One(m) => Some(m.id),
        _ => {
            let id = resolve::identity_from_scope(&db, &ctx.scope);
            id.slot.map(|s| s.mission_id).or(id.mission_id)
        }
    };
    let mut rows = Vec::new();
    for m in &missions {
        let slots = db.mission_slots(&m.id)?;
        rows.push(render::MissionRow {
            running: slots.iter().filter(|s| s.state.is_live()).count(),
            total: slots.len(),
            open_questions: db.unresolved_count(&m.id)?,
            mission: m.clone(),
        });
    }
    // Active first, stable within each status.
    rows.sort_by_key(|r| r.mission.status != MissionStatus::Active);
    ctx.out_line(&render::mission_list(
        &rows,
        marker.as_deref(),
        &ctx.styles,
        output::term_width(),
    ));
    Ok(())
}

// ---- slot lifecycle ----

#[derive(Clone, Copy)]
enum SlotAction {
    Start,
    Stop,
    Restart,
}

fn slot_batch(
    ctx: &Ctx,
    state: &AppState,
    needle: Option<&str>,
    slots: &[String],
    all: bool,
    action: SlotAction,
) -> Result<(), CliError> {
    let verb = match action {
        SlotAction::Start => "start",
        SlotAction::Stop => "stop",
        SlotAction::Restart => "restart",
    };
    let m = pick_mission(ctx, &state.db, needle, Scope::Active, verb)?;
    let roster = state.db.mission_slots(&m.id)?;
    let names: Vec<String> = if all {
        roster.iter().map(|s| s.slot_name.clone()).collect()
    } else if !slots.is_empty() {
        slots
            .iter()
            .map(|s| s.strip_prefix('@').unwrap_or(s).to_string())
            .collect()
    } else if ctx.interactive {
        let labels: Vec<String> = roster
            .iter()
            .map(|s| format!("@{} ({})", s.slot_name, s.role_name))
            .collect();
        let defaults = vec![false; labels.len()];
        let idx =
            prompt::multi_select(ctx, &format!("Select slots to {verb}"), &labels, &defaults)?;
        if idx.is_empty() {
            return Err(CliError::cancelled());
        }
        idx.iter().map(|&i| roster[i].slot_name.clone()).collect()
    } else {
        return Err(
            CliError::new("no slots given; pass slot names or --all").hint(format!(
                "slots: {}",
                roster
                    .iter()
                    .map(|s| s.slot_name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        );
    };

    let mut json_results: Vec<Value> = Vec::new();
    let mut failed = false;
    for name in &names {
        let pre = match resolve_slot(&state.db, &m.id, name) {
            Ok(s) => s,
            Err(e) => {
                e.render(ctx);
                failed = true;
                continue;
            }
        };
        if matches!(action, SlotAction::Stop) && pre.state == SlotState::Stopped {
            if ctx.json {
                json_results.push(slot_json(&pre)?);
            } else {
                ctx.out_line(&output::warn(
                    &ctx.styles,
                    &format!("@{name} already stopped"),
                ));
            }
            continue;
        }
        let result = match action {
            SlotAction::Start => crate::mission::start_slot(state, &m.id, &pre.slot_name),
            SlotAction::Stop => crate::mission::stop_slot(state, &m.id, &pre.slot_name),
            SlotAction::Restart => crate::mission::restart_slot(state, &m.id, &pre.slot_name),
        };
        match result {
            Ok(updated) => {
                if ctx.json {
                    json_results.push(slot_json(&updated)?);
                } else {
                    let line = match action {
                        SlotAction::Stop => format!("@{} stopped", updated.slot_name),
                        _ => {
                            let pane = updated
                                .herdr_pane_id
                                .as_deref()
                                .map(|p| format!(" (pane {p})"))
                                .unwrap_or_default();
                            format!("@{} running{pane}", updated.slot_name)
                        }
                    };
                    ctx.out_line(&output::success(&ctx.styles, &line));
                }
            }
            Err(e) => {
                CliError::from(e).render(ctx);
                failed = true;
            }
        }
    }
    if ctx.json {
        // Single slot keeps today's per-command JSON; batches emit an array.
        if names.len() == 1 && json_results.len() == 1 {
            ctx.print_json(&json_results[0])?;
        } else {
            ctx.print_json(&Value::Array(json_results))?;
        }
    }
    if failed {
        return Err(CliError::batch_failed());
    }
    Ok(())
}

fn slot_json(slot: &crate::db::models::MissionSlot) -> Result<Value, CliError> {
    serde_json::to_value(slot).map_err(|e| CliError::new(e.to_string()))
}

// ---- nudge ----

fn nudge(
    ctx: &Ctx,
    state: &AppState,
    needle: Option<&str>,
    slot_raw: &str,
    message: &str,
) -> Result<(), CliError> {
    let m = pick_mission(ctx, &state.db, needle, Scope::Active, "nudge")?;
    let broadcast = slot_raw == "@all" || slot_raw == "all";
    let targets: Vec<String> = if broadcast {
        state
            .db
            .mission_slots(&m.id)?
            .into_iter()
            .map(|s| s.slot_name)
            .collect()
    } else {
        vec![resolve_slot(&state.db, &m.id, slot_raw)?.slot_name]
    };
    let mut results: Vec<Value> = Vec::new();
    let mut failed = false;
    for name in &targets {
        let slot = state.db.get_slot_by_name(&m.id, name)?;
        let outcome = if !slot.state.is_live() {
            NudgeOutcome::NotRunning
        } else {
            crate::mission::nudge_slot(state, &m.id, name, message).unwrap_or(NudgeOutcome::Failed)
        };
        if ctx.json {
            if broadcast {
                results.push(json!({"slot": name, "outcome": format!("{outcome:?}")}));
            } else {
                results.push(json!({"outcome": format!("{outcome:?}")}));
            }
        } else {
            match outcome {
                NudgeOutcome::Sent => {
                    ctx.out_line(&output::success(
                        &ctx.styles,
                        &format!("@{name} nudge delivered"),
                    ));
                }
                NudgeOutcome::Queued => {
                    ctx.out_line(&format!(
                        "{} @{name} busy — nudge queued, delivered when idle",
                        ctx.styles.paint(ctx.styles.warn, "⏸")
                    ));
                }
                NudgeOutcome::NotRunning => {
                    let line = format!(
                        "{} @{name} not running (start it: qoo mission start {name})",
                        ctx.styles.paint(ctx.styles.dim, "■")
                    );
                    if broadcast {
                        ctx.out_line(&line);
                    } else {
                        ctx.err_line(&line);
                    }
                }
                NudgeOutcome::Failed => {
                    ctx.err_line(&format!(
                        "{} @{name} nudge failed",
                        ctx.styles.paint(ctx.styles.err, "✕")
                    ));
                }
            }
        }
        if matches!(outcome, NudgeOutcome::Failed)
            || (!broadcast && matches!(outcome, NudgeOutcome::NotRunning))
        {
            failed = true;
        }
    }
    if ctx.json {
        if broadcast {
            ctx.print_json(&Value::Array(results))?;
        } else if let Some(v) = results.first() {
            ctx.print_json(v)?;
        }
    }
    if failed {
        return Err(CliError::batch_failed());
    }
    Ok(())
}

// ---- archive / delete / cleanup ----

fn resolve_targets(
    ctx: &Ctx,
    db: &Db,
    needles: &[String],
    flag: Option<&str>,
    default_scope: Scope,
    action: &str,
) -> Result<Vec<Mission>, CliError> {
    let mut all: Vec<String> = needles.to_vec();
    if let Some(f) = flag {
        all.push(f.to_string());
    }
    if all.is_empty() {
        return Ok(vec![pick_mission(ctx, db, None, default_scope, action)?]);
    }
    let mut out: Vec<Mission> = Vec::new();
    for n in &all {
        let m = pick_mission(ctx, db, Some(n), Scope::Any, action)?;
        if !out.iter().any(|x| x.id == m.id) {
            out.push(m);
        }
    }
    Ok(out)
}

fn warn_current_pane(ctx: &Ctx, m: &Mission, slots: &[crate::db::models::MissionSlot]) {
    let Some(pane) = &ctx.scope.pane else {
        return;
    };
    // Pane IDs are only unique per herdr server, so require the same socket
    // when both sides know it.
    if let (Some(ms), Some(cs)) = (m.herdr_socket.as_deref(), ctx.scope.socket.as_deref()) {
        if ms != cs {
            return;
        }
    }
    let owns = m.feed_pane_id.as_deref() == Some(pane.as_str())
        || slots
            .iter()
            .any(|s| s.herdr_pane_id.as_deref() == Some(pane.as_str()));
    if owns {
        ctx.err_line(&output::warn(
            &ctx.styles,
            "your current pane belongs to this mission and will close",
        ));
    }
}

fn archive(
    ctx: &Ctx,
    state: &AppState,
    needles: &[String],
    flag: Option<&str>,
    yes: bool,
) -> Result<(), CliError> {
    let targets = resolve_targets(ctx, &state.db, needles, flag, Scope::Active, "archive")?;
    let mut ids: Vec<String> = Vec::new();
    let mut previews: Vec<String> = Vec::new();
    for m in &targets {
        if m.status == MissionStatus::Archived {
            if !ctx.json {
                ctx.out_line(&output::warn(
                    &ctx.styles,
                    &format!(
                        "mission {} \"{}\" already archived",
                        short_id(&m.id),
                        m.title
                    ),
                ));
            }
            continue;
        }
        let slots = state.db.mission_slots(&m.id)?;
        let running = slots.iter().filter(|s| s.state.is_live()).count();
        let panes = slots.iter().filter(|s| s.herdr_pane_id.is_some()).count()
            + usize::from(m.feed_pane_id.is_some());
        previews.push(format!(
            "This will archive mission {} \"{}\":\n  • stop {} running, close {}",
            short_id(&m.id),
            m.title,
            plural(running, "slot"),
            plural(panes, "pane"),
        ));
        warn_current_pane(ctx, m, &slots);
        ids.push(m.id.clone());
    }
    if ids.is_empty() {
        if ctx.json {
            ctx.print_json(&json!({"archived": []}))?;
        }
        return Ok(());
    }
    if !ctx.json {
        for p in &previews {
            ctx.out_line(p);
        }
    }
    let question = if ids.len() == 1 {
        let m = targets.iter().find(|m| m.id == ids[0]).unwrap();
        format!("Archive mission \"{}\"?", m.title)
    } else {
        format!("Archive {} missions?", ids.len())
    };
    prompt::confirm_yes(ctx, yes, &question)?;
    for id in &ids {
        crate::mission::archive_mission(state, id)?;
        if !ctx.json {
            let m = targets.iter().find(|m| &m.id == id).unwrap();
            ctx.out_line(&output::success(
                &ctx.styles,
                &format!("Archived mission {} \"{}\"", short_id(id), m.title),
            ));
        }
    }
    if ctx.json {
        ctx.print_json(&json!({"archived": ids}))?;
    }
    Ok(())
}

fn delete(
    ctx: &Ctx,
    state: &AppState,
    needles: &[String],
    flag: Option<&str>,
    yes: bool,
) -> Result<(), CliError> {
    let targets = resolve_targets(ctx, &state.db, needles, flag, Scope::Any, "delete")?;
    let mut previews: Vec<String> = Vec::new();
    for m in &targets {
        let slots = state.db.mission_slots(&m.id)?;
        let slot_panes = slots.iter().filter(|s| s.herdr_pane_id.is_some()).count();
        let has_feed = m.feed_pane_id.is_some();
        let panes = slot_panes + usize::from(has_feed);
        let pane_line = if has_feed {
            format!(
                "  • close {} ({} + feed)",
                plural(panes, "herdr pane"),
                plural(slot_panes, "slot"),
            )
        } else {
            format!("  • close {}", plural(panes, "herdr pane"))
        };
        let wts: Vec<&crate::db::models::MissionSlot> =
            slots.iter().filter(|s| s.worktree_path.is_some()).collect();
        let mut lines = vec![format!(
            "This will permanently delete mission {} \"{}\":",
            short_id(&m.id),
            m.title
        )];
        if panes > 0 {
            lines.push(pane_line);
        }
        if !wts.is_empty() {
            let branches: Vec<&str> = wts
                .iter()
                .filter_map(|s| s.worktree_branch.as_deref())
                .collect();
            if wts.len() == 1 {
                lines.push(format!(
                    "  • remove 1 worktree (branch {} is kept)",
                    branches.first().copied().unwrap_or("?")
                ));
            } else {
                lines.push(format!(
                    "  • remove {} worktrees (branches kept: {})",
                    wts.len(),
                    branches.join(", ")
                ));
            }
        }
        let events = state.db.feed_count(&m.id)?;
        lines.push(format!(
            "  • delete {} and briefings",
            plural(events.max(0) as usize, "feed event")
        ));
        previews.push(lines.join("\n"));
        warn_current_pane(ctx, m, &slots);
    }
    if !ctx.json {
        for p in &previews {
            ctx.out_line(p);
        }
    }
    let question = if targets.len() == 1 {
        format!("Delete mission \"{}\"?", targets[0].title)
    } else {
        format!("Delete {} missions?", targets.len())
    };
    prompt::confirm_yes(ctx, yes, &question)?;
    let ids: Vec<String> = targets.iter().map(|m| m.id.clone()).collect();
    for (m, id) in targets.iter().zip(&ids) {
        crate::mission::delete_mission_full(state, id)?;
        if !ctx.json {
            ctx.out_line(&output::success(
                &ctx.styles,
                &format!("Deleted mission {} \"{}\"", short_id(id), m.title),
            ));
        }
    }
    if ctx.json {
        ctx.print_json(&json!({"deleted": ids}))?;
    }
    Ok(())
}

fn cleanup_worktrees(
    ctx: &Ctx,
    state: &AppState,
    needle: Option<&str>,
    yes: bool,
) -> Result<(), CliError> {
    let m = pick_mission(ctx, &state.db, needle, Scope::Any, "clean up worktrees of")?;
    let slots = state.db.mission_slots(&m.id)?;
    let wts: Vec<&crate::db::models::MissionSlot> =
        slots.iter().filter(|s| s.worktree_path.is_some()).collect();
    if wts.is_empty() {
        if ctx.json {
            ctx.print_json(&json!({"removed": []}))?;
        } else {
            ctx.out_line("No worktrees to clean up.");
        }
        return Ok(());
    }
    let live = wts.iter().filter(|s| s.state.is_live()).count();
    if !ctx.json {
        for s in &wts {
            ctx.out_line(&format!(
                "  {} (branch {})",
                tilde(s.worktree_path.as_deref().unwrap_or("")),
                s.worktree_branch.as_deref().unwrap_or("?")
            ));
        }
    }
    if live > 0 {
        prompt::confirm_yes(
            ctx,
            yes,
            &format!(
                "Stop {live} running slots and remove {} worktrees?",
                wts.len()
            ),
        )?;
    }
    let removed = crate::mission::cleanup_worktrees(state, &m.id)?;
    if ctx.json {
        return ctx.print_json(&json!({"removed": removed}));
    }
    for path in &removed {
        let branch = wts
            .iter()
            .find(|s| s.worktree_path.as_deref() == Some(path.as_str()))
            .and_then(|s| s.worktree_branch.as_deref())
            .unwrap_or("?");
        ctx.out_line(&output::success(
            &ctx.styles,
            &format!("Removed {} (branch {branch} kept)", tilde(path)),
        ));
    }
    Ok(())
}

// ---- prune ----

/// Parse `30m`, `12h`, `7d`, `2w` into a duration.
fn parse_duration(s: &str) -> Result<chrono::Duration, CliError> {
    let s = s.trim();
    let split = s.find(|c: char| c.is_alphabetic()).unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let bad = || CliError::new(format!("invalid duration '{s}'")).hint("use e.g. 30m, 12h, 7d, 2w");
    let n: i64 = num.trim().parse().map_err(|_| bad())?;
    if n < 0 {
        return Err(bad());
    }
    match unit.trim() {
        "m" => chrono::Duration::try_minutes(n).ok_or_else(bad),
        "h" => chrono::Duration::try_hours(n).ok_or_else(bad),
        "d" => chrono::Duration::try_days(n).ok_or_else(bad),
        "w" => chrono::Duration::try_weeks(n).ok_or_else(bad),
        _ => Err(bad()),
    }
}

fn prune(ctx: &Ctx, state: &AppState, older_than: Option<&str>, yes: bool) -> Result<(), CliError> {
    let cutoff = older_than.map(parse_duration).transpose()?;
    let now = chrono::Utc::now();
    let candidates: Vec<Mission> = state
        .db
        .list_missions(Some(MissionStatus::Archived))?
        .into_iter()
        .filter(|m| match cutoff {
            None => true,
            Some(d) => chrono::DateTime::parse_from_rfc3339(&m.updated_at)
                .map(|t| now - t.with_timezone(&chrono::Utc) > d)
                .unwrap_or(true),
        })
        .collect();
    if candidates.is_empty() {
        if ctx.json {
            ctx.print_json(&json!({"deleted": []}))?;
        } else {
            ctx.out_line("No archived missions to prune.");
        }
        return Ok(());
    }
    if !ctx.json {
        let mut rows = Vec::new();
        for m in &candidates {
            rows.push(render::MissionRow {
                running: 0,
                total: state.db.mission_slots(&m.id)?.len(),
                open_questions: 0,
                mission: m.clone(),
            });
        }
        ctx.out_line(&render::mission_list(
            &rows,
            None,
            &ctx.styles,
            output::term_width(),
        ));
    }
    prompt::confirm_yes(
        ctx,
        yes,
        &format!(
            "Delete {} archived mission{}?",
            candidates.len(),
            if candidates.len() == 1 { "" } else { "s" }
        ),
    )?;
    let ids: Vec<String> = candidates.iter().map(|m| m.id.clone()).collect();
    for m in &candidates {
        crate::mission::delete_mission_full(state, &m.id)?;
        if !ctx.json {
            ctx.out_line(&output::success(
                &ctx.styles,
                &format!("Deleted mission {} \"{}\"", short_id(&m.id), m.title),
            ));
        }
    }
    if ctx.json {
        ctx.print_json(&json!({"deleted": ids}))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_parsing() {
        assert_eq!(
            parse_duration("30m").unwrap(),
            chrono::Duration::minutes(30)
        );
        assert_eq!(parse_duration("12h").unwrap(), chrono::Duration::hours(12));
        assert_eq!(parse_duration("7d").unwrap(), chrono::Duration::days(7));
        assert_eq!(parse_duration("2w").unwrap(), chrono::Duration::weeks(2));
        assert_eq!(parse_duration(" 7d ").unwrap(), chrono::Duration::days(7));
        assert!(parse_duration("7").is_err());
        assert!(parse_duration("x").is_err());
        assert!(parse_duration("-1d").is_err());
        assert!(parse_duration("3y").is_err());
        // Huge values must error cleanly instead of panicking on i64 overflow.
        assert!(parse_duration("99999999999999999w").is_err());
    }
}

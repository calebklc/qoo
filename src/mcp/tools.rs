use std::collections::HashMap;

use serde_json::{json, Value};

use super::Identity;
use crate::db::models::{EventType, FeedOption, MissionSlot, SlotState};
use crate::error::{AppError, AppResult};
use crate::mission::{self, AppState};

/// Resolved caller identity: slot-token / pane identity wins, then explicit
/// tool args, then the QOO_MISSION_ID / QOO_SLOT_NAME env.
pub struct Caller {
    pub mission_id: String,
    pub slot_name: Option<String>,
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub fn resolve_caller(state: &AppState, identity: &Identity, args: &Value) -> AppResult<Caller> {
    let arg_mission = arg_str(args, "mission_id");
    let arg_slot = arg_str(args, "from_slot");

    if let Some(slot) = &identity.slot {
        if let Some(am) = arg_mission {
            if am != slot.mission_id {
                return Err(AppError::BadRequest(
                    "mission_id does not match the slot token's mission".into(),
                ));
            }
        }
        return Ok(Caller {
            mission_id: slot.mission_id.clone(),
            slot_name: Some(slot.slot_name.clone()),
        });
    }

    let mission_id = arg_mission
        .or(identity.mission_id.as_deref())
        .ok_or_else(|| {
            AppError::BadRequest(
                "mission_id is required (pass it explicitly or use a slot token)".into(),
            )
        })?;
    state.db.get_mission(mission_id)?;
    let slot_name = arg_slot.or(identity.slot_name.as_deref());
    if let Some(sn) = slot_name {
        state.db.get_slot_by_name(mission_id, sn)?;
    }
    Ok(Caller {
        mission_id: mission_id.to_string(),
        slot_name: slot_name.map(|s| s.to_string()),
    })
}

fn required<'a>(args: &'a Value, key: &str) -> AppResult<&'a str> {
    arg_str(args, key)
        .ok_or_else(|| AppError::BadRequest(format!("missing required field '{key}'")))
}

/// Validate the optional `options` array of `mission_ask_human`.
fn parse_options(args: &Value) -> AppResult<Vec<FeedOption>> {
    let Some(raw) = args.get("options").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let options: Vec<FeedOption> = serde_json::from_value(raw.clone())
        .map_err(|e| AppError::BadRequest(format!("invalid options: {e}")))?;
    if options.len() > 24 {
        return Err(AppError::BadRequest("options: at most 24 entries".into()));
    }
    for o in &options {
        if o.key.trim().is_empty() || o.key.chars().count() > 16 {
            return Err(AppError::BadRequest(
                "options: key must be 1-16 chars".into(),
            ));
        }
        if o.label.trim().is_empty() || o.label.chars().count() > 200 {
            return Err(AppError::BadRequest(
                "options: label must be 1-200 chars".into(),
            ));
        }
        if o.description.chars().count() > 500
            || o.group.chars().count() > 16
            || o.group_title.chars().count() > 120
        {
            return Err(AppError::BadRequest(
                "options: description/group/group_title too long".into(),
            ));
        }
    }
    Ok(options)
}

/// Combine the DB lifecycle state with the live herdr agent status.
fn live_status(slot: &MissionSlot, agent_status: Option<&str>) -> String {
    if slot.state == SlotState::WaitingHuman {
        return "waiting_human".into();
    }
    match agent_status {
        Some(s) if s != "unknown" => s.to_string(),
        _ => slot.state.as_str().to_string(),
    }
}

pub fn call(state: &AppState, identity: &Identity, name: &str, args: &Value) -> AppResult<Value> {
    match name {
        "mission_get_context" => {
            let caller = resolve_caller(state, identity, args)?;
            let mission = state.db.get_mission(&caller.mission_id)?;
            let slots = state.db.mission_slots(&caller.mission_id)?;
            // One best-effort pane list for the whole workspace, not per slot.
            let live: HashMap<String, String> = mission
                .herdr_workspace_id
                .as_deref()
                .and_then(|ws| state.herdr.pane_list(ws).ok())
                .map(|panes| {
                    panes
                        .into_iter()
                        .map(|p| (p.pane_id, p.agent_status))
                        .collect()
                })
                .unwrap_or_default();
            let status_of = |s: &MissionSlot| -> String {
                live_status(
                    s,
                    s.herdr_pane_id
                        .as_deref()
                        .and_then(|p| live.get(p))
                        .map(String::as_str),
                )
            };
            let roster: Vec<Value> = slots
                .iter()
                .map(|s| {
                    json!({
                        "slot_name": s.slot_name,
                        "role_name": s.role_name,
                        "adapter": s.adapter,
                        "is_lead": s.is_lead,
                        "status": status_of(s),
                        "cwd": s.cwd,
                    })
                })
                .collect();
            let caller_info = slots
                .iter()
                .find(|s| Some(s.slot_name.as_str()) == caller.slot_name.as_deref())
                .map(|s| {
                    json!({
                        "slot_name": s.slot_name,
                        "role_name": s.role_name,
                        "adapter": s.adapter,
                        "cwd": s.cwd,
                        "status": status_of(s),
                    })
                });
            Ok(json!({
                "mission": {
                    "id": mission.id,
                    "title": mission.title,
                    "goal": mission.goal,
                    "conventions": mission.conventions,
                    "status": mission.status,
                    "auto_nudge": mission.auto_nudge,
                },
                "caller": caller_info,
                "roster": roster,
            }))
        }
        "mission_read_feed" => {
            let caller = resolve_caller(state, identity, args)?;
            let since_id = args.get("since_id").and_then(|v| v.as_i64()).unwrap_or(0);
            let limit = args
                .get("limit")
                .and_then(|v| v.as_i64())
                .unwrap_or(50)
                .clamp(1, 500);
            let events = state.db.list_feed(&caller.mission_id, since_id, limit)?;
            let latest_id = state.db.latest_feed_id(&caller.mission_id)?;
            Ok(json!({ "events": events, "latest_id": latest_id }))
        }
        "mission_post_update" => {
            let caller = resolve_caller(state, identity, args)?;
            let summary = required(args, "summary")?;
            let details = arg_str(args, "details").unwrap_or("");
            let ev = mission::post_update(
                state,
                &caller.mission_id,
                caller.slot_name.as_deref(),
                summary,
                details,
            )?;
            Ok(json!({ "event_id": ev.id }))
        }
        "mission_handoff" => {
            let caller = resolve_caller(state, identity, args)?;
            let to_slot = required(args, "to_slot")?;
            let summary = required(args, "summary")?;
            let details = arg_str(args, "details").unwrap_or("");
            let (ev, nudged) = mission::handoff(
                state,
                &caller.mission_id,
                caller.slot_name.as_deref(),
                to_slot,
                summary,
                details,
            )?;
            Ok(json!({ "event_id": ev.id, "nudged": nudged }))
        }
        "mission_ask_human" => {
            let caller = resolve_caller(state, identity, args)?;
            let question = required(args, "question")?;
            let context = arg_str(args, "context").unwrap_or("");
            let options = parse_options(args)?;
            let ev = mission::ask_human(
                state,
                &caller.mission_id,
                caller.slot_name.as_deref(),
                question,
                context,
                &options,
            )?;
            Ok(json!({ "question_id": ev.id }))
        }
        "mission_check_reply" => {
            let caller = resolve_caller(state, identity, args)?;
            let question_id = args
                .get("question_id")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| {
                    AppError::BadRequest("missing required field 'question_id'".into())
                })?;
            let question = state.db.get_event(question_id)?;
            if question.mission_id != caller.mission_id {
                return Err(AppError::NotFound(format!("question {question_id}")));
            }
            if question.event_type != EventType::AskHuman {
                return Err(AppError::BadRequest(
                    "event is not an ask_human question".into(),
                ));
            }
            let reply = state.db.reply_for_question(question_id)?;
            Ok(json!({
                "resolved": question.resolved || reply.is_some(),
                "reply": reply.map(|r| json!({
                    "id": r.id,
                    "summary": r.summary,
                    "details": r.details,
                    "created_at": r.created_at,
                })),
            }))
        }
        other => Err(AppError::BadRequest(format!("unknown tool '{other}'"))),
    }
}

pub fn list() -> Vec<Value> {
    let identity_props = json!({
        "mission_id": { "type": "string", "description": "Mission ID fallback when QOO_MISSION_ID / slot token identity is absent." },
        "from_slot": { "type": "string", "description": "Calling slot name fallback when QOO_SLOT_NAME / slot token identity is absent." }
    });
    let with_identity = |props: Value, required: &[&str]| {
        let mut map = props.as_object().unwrap().clone();
        for (k, v) in identity_props.as_object().unwrap() {
            map.insert(k.clone(), v.clone());
        }
        json!({ "type": "object", "properties": map, "required": required })
    };
    vec![
        json!({
            "name": "mission_get_context",
            "description": "Get the mission title, goal, conventions, your slot/role/cwd, and the full crew roster with live statuses. Call this first.",
            "inputSchema": with_identity(json!({}), &[])
        }),
        json!({
            "name": "mission_read_feed",
            "description": "Read the chronological mission feed (updates, handoffs, human messages). Use since_id to poll only new events.",
            "inputSchema": with_identity(json!({
                "since_id": { "type": "integer", "description": "Only events with id > since_id (exclusive). Default 0." },
                "limit": { "type": "integer", "description": "Max events to return (default 50, max 500)." }
            }), &[])
        }),
        json!({
            "name": "mission_post_update",
            "description": "Post a concise progress update to the mission feed.",
            "inputSchema": with_identity(json!({
                "summary": { "type": "string", "description": "One-line summary of the update." },
                "details": { "type": "string", "description": "Optional longer details (markdown)." }
            }), &["summary"])
        }),
        json!({
            "name": "mission_handoff",
            "description": "Hand work off to another slot. The target receives a wake-up nudge in its terminal when auto-nudge is enabled.",
            "inputSchema": with_identity(json!({
                "to_slot": { "type": "string", "description": "Target slot name, e.g. 'reviewer'." },
                "summary": { "type": "string", "description": "One-line handoff summary." },
                "details": { "type": "string", "description": "Optional full details for the target." }
            }), &["to_slot", "summary"])
        }),
        json!({
            "name": "mission_ask_human",
            "description": "Ask the human a question and block until answered. Returns question_id; poll mission_check_reply for the answer. Pass options to render selectable answer cards in the feed.",
            "inputSchema": with_identity(json!({
                "question": { "type": "string", "description": "The question for the human." },
                "context": { "type": "string", "description": "Optional context shown with the question." },
                "options": {
                    "type": "array",
                    "description": "Selectable answers: {key, label, description?, recommended?, group?, group_title?}. Unique keys ('A','B' or '1A','2B' for multi-part questions; group/group_title title each part). The human's reply lists chosen keys plus optional notes.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "key": { "type": "string", "description": "Short unique answer key, e.g. 'A' or '1A'." },
                            "label": { "type": "string", "description": "Option title shown on the card." },
                            "description": { "type": "string", "description": "Optional one-line explanation." },
                            "recommended": { "type": "boolean", "description": "Mark the recommended choice." },
                            "group": { "type": "string", "description": "Optional question-part id for multi-part questions." },
                            "group_title": { "type": "string", "description": "Optional title of the question part." }
                        },
                        "required": ["key", "label"]
                    }
                }
            }), &["question"])
        }),
        json!({
            "name": "mission_check_reply",
            "description": "Check whether the human has answered your question; returns the reply when resolved.",
            "inputSchema": with_identity(json!({
                "question_id": { "type": "integer", "description": "The question_id returned by mission_ask_human." }
            }), &["question_id"])
        }),
    ]
}

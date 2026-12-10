//! Mission and slot resolution: full id, unique id prefix (≥ 4 chars),
//! exact title, title substring — then env context (slot identity,
//! `QOO_MISSION_ID`, socket+workspace scope). Ambiguity never auto-picks:
//! interactive callers get a picker, everyone else a candidates list.

use crate::db::models::{Mission, MissionSlot, MissionStatus};
use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::mcp::Identity;

use super::context::{Ctx, EnvScope};
use super::error::CliError;
use super::output::{rel_time, short_id, status_badge, tilde};
use super::prompt;

/// Which mission statuses a command accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Active,
    Archived,
    Any,
}

impl Scope {
    fn status(self) -> Option<MissionStatus> {
        match self {
            Self::Active => Some(MissionStatus::Active),
            Self::Archived => Some(MissionStatus::Archived),
            Self::Any => None,
        }
    }

    fn matches(self, m: &Mission) -> bool {
        match self {
            Self::Active => m.status == MissionStatus::Active,
            Self::Archived => m.status == MissionStatus::Archived,
            Self::Any => true,
        }
    }
}

// Mission is a short-lived stack value here; boxing would add an allocation
// on every single-mission resolution.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum Resolution {
    One(Mission),
    /// Ambiguous: the caller prompts (interactive) or errors with candidates.
    Many(Vec<Mission>),
    NotFound,
}

fn one_or_many(mut ms: Vec<Mission>) -> Resolution {
    if ms.len() == 1 {
        Resolution::One(ms.pop().unwrap())
    } else {
        Resolution::Many(ms)
    }
}

fn filter_in_scope(all: &[Mission], env: &EnvScope) -> Vec<Mission> {
    all.iter()
        .filter(|m| {
            let ws_ok = env
                .workspace
                .as_deref()
                .map(|w| m.herdr_workspace_id.as_deref() == Some(w))
                .unwrap_or(true);
            let sock_ok = env
                .socket
                .as_deref()
                .map(|s| m.herdr_socket.as_deref() == Some(s))
                .unwrap_or(true);
            ws_ok && sock_ok
        })
        .cloned()
        .collect()
}

/// Strictly missions belonging to the current herdr socket and workspace
/// (no fallback to other sessions/workspaces). Used by `ActionCmd::OpenFeed`
/// so a workspace with no active missions never steals panes from another
/// workspace or named herdr session.
pub fn strict_missions_in_scope(db: &Db, env: &EnvScope, status: Scope) -> AppResult<Vec<Mission>> {
    let all = db.list_missions(status.status())?;
    Ok(filter_in_scope(&all, env))
}

/// Missions visible from the current herdr context: socket AND workspace
/// filter (ids like w1 collide across named sessions). Falls back to all
/// missions when the filtered set is empty — same semantics as `qoo tui feed`.
pub fn missions_in_scope(db: &Db, env: &EnvScope, status: Scope) -> AppResult<Vec<Mission>> {
    let all = db.list_missions(status.status())?;
    let scoped = filter_in_scope(&all, env);
    Ok(if scoped.is_empty() { all } else { scoped })
}

/// `mcp::Identity::from_env` over a captured `EnvScope` (testable without
/// process-global env mutation). Precedence is identical: slot token, then
/// (socket, pane) fallback, then QOO_MISSION_ID / QOO_SLOT_NAME.
pub fn identity_from_scope(db: &Db, env: &EnvScope) -> Identity {
    if let Some(token) = &env.token {
        if let Some(slot) = db.slot_by_token(token) {
            return Identity {
                slot: Some(slot),
                ..Default::default()
            };
        }
    }
    if let (Some(socket), Some(pane)) = (&env.socket, &env.pane) {
        if let Some(slot) = db.slot_by_pane(socket, pane) {
            return Identity {
                slot: Some(slot),
                ..Default::default()
            };
        }
    }
    Identity {
        slot: None,
        mission_id: env.env_mission.clone(),
        slot_name: env.slot_name.clone(),
    }
}

/// Resolution order with a needle: exact id → id prefix (≥ 4 chars,
/// case-insensitive) → exact title → title substring; each step returns as
/// soon as it yields ≥ 1 match. In-scope missions are searched first, then
/// all missions (a full id from another session still resolves). Without a
/// needle: slot identity → QOO_MISSION_ID → the in-scope set.
pub fn resolve_mission(
    db: &Db,
    env: &EnvScope,
    needle: Option<&str>,
    status: Scope,
) -> AppResult<Resolution> {
    let needle = needle.map(str::trim).filter(|s| !s.is_empty());
    let Some(needle) = needle else {
        let identity = identity_from_scope(db, env);
        if let Some(slot) = &identity.slot {
            return Ok(match db.get_mission(&slot.mission_id) {
                Ok(m) if status.matches(&m) => Resolution::One(m),
                _ => Resolution::NotFound,
            });
        }
        if let Some(mid) = &identity.mission_id {
            return Ok(match db.get_mission(mid) {
                Ok(m) if status.matches(&m) => Resolution::One(m),
                _ => Resolution::NotFound,
            });
        }
        let scoped = missions_in_scope(db, env, status)?;
        return Ok(match scoped.len() {
            0 => Resolution::NotFound,
            1 => Resolution::One(scoped.into_iter().next().unwrap()),
            _ => Resolution::Many(scoped),
        });
    };

    // Exact id is global (ids are unique across sessions).
    if let Ok(m) = db.get_mission(needle) {
        if status.matches(&m) {
            return Ok(Resolution::One(m));
        }
    }
    let all = db.list_missions(status.status())?;
    let scoped = filter_in_scope(&all, env);
    let lower = needle.to_ascii_lowercase();
    let pools: [&[Mission]; 2] = if scoped.is_empty() {
        [&all, &[]]
    } else {
        [&scoped, &all]
    };
    let find = |pred: &dyn Fn(&Mission) -> bool| -> Option<Resolution> {
        for pool in pools {
            if pool.is_empty() {
                continue;
            }
            let hits: Vec<Mission> = pool.iter().filter(|m| pred(m)).cloned().collect();
            if !hits.is_empty() {
                return Some(one_or_many(hits));
            }
        }
        None
    };
    if needle.chars().count() >= 4 {
        if let Some(r) = find(&|m| m.id.to_ascii_lowercase().starts_with(&lower)) {
            return Ok(r);
        }
    }
    if let Some(r) = find(&|m| m.title.eq_ignore_ascii_case(needle)) {
        return Ok(r);
    }
    if let Some(r) = find(&|m| m.title.to_ascii_lowercase().contains(&lower)) {
        return Ok(r);
    }
    Ok(Resolution::NotFound)
}

/// One-line mission label for pickers and candidate lists.
pub fn mission_label(m: &Mission, styles: &super::output::Styles) -> String {
    format!(
        "{}  {}  {}  {}  {}",
        short_id(&m.id),
        m.title,
        status_badge(m.status.as_str(), styles),
        tilde(&m.cwd),
        rel_time(&m.created_at)
    )
}

fn ambiguous_error(
    needle: Option<&str>,
    ms: &[Mission],
    styles: &super::output::Styles,
) -> CliError {
    let head = match needle {
        Some(n) => format!("{} missions match '{n}'", ms.len()),
        None => format!("{} missions in scope; pass one of:", ms.len()),
    };
    let lines: Vec<String> = ms
        .iter()
        .map(|m| format!("  {}", mission_label(m, styles)))
        .collect();
    let mut err = CliError::new(format!("{head}\n{}", lines.join("\n")));
    if let Some(first) = ms.first() {
        err = err.hint(format!(
            "pass a longer ID prefix, e.g. `{}`",
            short_id(&first.id)
        ));
    }
    err
}

fn not_found_error(needle: Option<&str>) -> CliError {
    let msg = match needle {
        Some(n) => format!("mission '{n}' not found"),
        None => "no mission found in the current context".to_string(),
    };
    CliError::new(msg).hint("list missions with `qoo mission list`")
}

/// Resolve to exactly one mission, prompting on ambiguity when interactive.
pub fn pick_mission(
    ctx: &Ctx,
    db: &Db,
    needle: Option<&str>,
    status: Scope,
    action: &str,
) -> Result<Mission, CliError> {
    match resolve_mission(db, &ctx.scope, needle, status)? {
        Resolution::One(m) => Ok(m),
        Resolution::Many(ms) if ctx.interactive => {
            let labels: Vec<String> = ms.iter().map(|m| mission_label(m, &ctx.styles)).collect();
            let i = prompt::select(ctx, &format!("Select a mission to {action}"), &labels)?;
            Ok(ms[i].clone())
        }
        Resolution::Many(ms) => Err(ambiguous_error(needle, &ms, &ctx.styles)),
        Resolution::NotFound => Err(not_found_error(needle)),
    }
}

/// Best "did you mean" candidate (Jaro-Winkler ≥ 0.8), reused for slots,
/// crew/role slugs, MCP server names, skills and config keys.
pub fn suggest<S: AsRef<str>>(input: &str, candidates: &[S]) -> Option<String> {
    let mut best: Option<(f64, &str)> = None;
    for c in candidates {
        let c = c.as_ref();
        let score = strsim::jaro_winkler(input, c);
        if score >= 0.8 && best.map(|(b, _)| score > b).unwrap_or(true) {
            best = Some((score, c));
        }
    }
    best.map(|(_, c)| c.to_string())
}

/// Resolve a slot name (a leading `@` is stripped); NotFound gains a
/// "did you mean" suggestion and the slot list.
pub fn resolve_slot(db: &Db, mission_id: &str, raw: &str) -> Result<MissionSlot, CliError> {
    let name = raw.strip_prefix('@').unwrap_or(raw);
    match db.get_slot_by_name(mission_id, name) {
        Ok(s) => Ok(s),
        Err(AppError::NotFound(_)) => {
            let slots = db.mission_slots(mission_id).unwrap_or_default();
            let names: Vec<&str> = slots.iter().map(|s| s.slot_name.as_str()).collect();
            let mut err = CliError::new(format!(
                "slot '@{name}' not found in mission {}",
                short_id(mission_id)
            ));
            if let Some(s) = suggest(name, &names) {
                err = err.hint(format!("did you mean @{s}?"));
            }
            if !names.is_empty() {
                err = err.hint(format!("slots: {}", names.join(", ")));
            }
            Err(err)
        }
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::models::{now, SlotState};

    fn seed(
        db: &Db,
        id: &str,
        title: &str,
        status: MissionStatus,
        ws: Option<&str>,
        socket: Option<&str>,
    ) -> Mission {
        let m = Mission {
            id: id.into(),
            title: title.into(),
            goal: "g".into(),
            conventions: String::new(),
            crew_name: None,
            cwd: "/tmp/p".into(),
            herdr_socket: socket.map(Into::into),
            herdr_session: None,
            herdr_workspace_id: ws.map(Into::into),
            feed_pane_id: None,
            auto_nudge: true,
            status,
            created_at: now(),
            updated_at: now(),
        };
        db.restore_mission(&m, &[], &[], false).unwrap();
        db.get_mission(id).unwrap()
    }

    const A: &str = "1a2b3c4d-0000-0000-0000-000000000001";
    const B: &str = "1a2b9999-0000-0000-0000-000000000002";
    const C: &str = "77c0ffee-0000-0000-0000-000000000003";

    fn three(db: &Db) {
        seed(
            db,
            A,
            "API refactor",
            MissionStatus::Active,
            Some("w1"),
            Some("/s.sock"),
        );
        seed(
            db,
            B,
            "API docs",
            MissionStatus::Archived,
            Some("w1"),
            Some("/s.sock"),
        );
        seed(
            db,
            C,
            "Public API cleanup",
            MissionStatus::Active,
            Some("w2"),
            Some("/s.sock"),
        );
    }

    #[test]
    fn exact_id_and_prefix() {
        let db = Db::memory().unwrap();
        three(&db);
        let env = EnvScope::default();
        let r = resolve_mission(&db, &env, Some(A), Scope::Any).unwrap();
        assert!(matches!(r, Resolution::One(m) if m.id == A));
        // Unique prefix (>= 4 chars), case-insensitive.
        let r = resolve_mission(&db, &env, Some("77C0"), Scope::Any).unwrap();
        assert!(matches!(r, Resolution::One(m) if m.id == C));
        // Ambiguous prefix -> Many.
        let r = resolve_mission(&db, &env, Some("1a2b"), Scope::Any).unwrap();
        assert!(matches!(r, Resolution::Many(ms) if ms.len() == 2));
        // Prefix shorter than 4 chars is ignored (no title match either).
        let r = resolve_mission(&db, &env, Some("1a2"), Scope::Any).unwrap();
        assert!(matches!(r, Resolution::NotFound));
    }

    #[test]
    fn title_exact_beats_substring_and_case_insensitive() {
        let db = Db::memory().unwrap();
        three(&db);
        let env = EnvScope::default();
        // "api docs" is an exact title (case-insensitive) even though
        // "API refactor" also contains "api"... exact title wins outright.
        let r = resolve_mission(&db, &env, Some("api docs"), Scope::Any).unwrap();
        assert!(matches!(r, Resolution::One(m) if m.id == B));
        // Substring matches all three.
        let r = resolve_mission(&db, &env, Some("api"), Scope::Any).unwrap();
        assert!(matches!(r, Resolution::Many(ms) if ms.len() == 3));
        // Exact title beats a longer substring pool.
        let r = resolve_mission(&db, &env, Some("API refactor"), Scope::Any).unwrap();
        assert!(matches!(r, Resolution::One(m) if m.id == A));
    }

    #[test]
    fn scope_filters_status() {
        let db = Db::memory().unwrap();
        three(&db);
        let env = EnvScope::default();
        let r = resolve_mission(&db, &env, Some("api"), Scope::Active).unwrap();
        assert!(matches!(r, Resolution::Many(ms) if ms.len() == 2));
        let r = resolve_mission(&db, &env, Some("api docs"), Scope::Active).unwrap();
        assert!(matches!(r, Resolution::NotFound));
        let r = resolve_mission(&db, &env, Some("api docs"), Scope::Archived).unwrap();
        assert!(matches!(r, Resolution::One(m) if m.id == B));
    }

    #[test]
    fn no_needle_uses_env_mission() {
        let db = Db::memory().unwrap();
        three(&db);
        let env = EnvScope {
            env_mission: Some(C.into()),
            ..Default::default()
        };
        let r = resolve_mission(&db, &env, None, Scope::Active).unwrap();
        assert!(matches!(r, Resolution::One(m) if m.id == C));
    }

    #[test]
    fn no_needle_scopes_by_socket_and_workspace() {
        let db = Db::memory().unwrap();
        three(&db);
        // w1 has one active mission -> One.
        let env = EnvScope {
            socket: Some("/s.sock".into()),
            workspace: Some("w1".into()),
            ..Default::default()
        };
        let r = resolve_mission(&db, &env, None, Scope::Active).unwrap();
        assert!(matches!(r, Resolution::One(m) if m.id == A));
        // No workspace filter: two active missions on the socket -> Many.
        let env = EnvScope {
            socket: Some("/s.sock".into()),
            ..Default::default()
        };
        let r = resolve_mission(&db, &env, None, Scope::Active).unwrap();
        assert!(matches!(r, Resolution::Many(ms) if ms.len() == 2));
        // Filter matches nothing -> falls back to all missions.
        let env = EnvScope {
            socket: Some("/other.sock".into()),
            workspace: Some("w9".into()),
            ..Default::default()
        };
        let r = resolve_mission(&db, &env, None, Scope::Active).unwrap();
        assert!(matches!(r, Resolution::Many(ms) if ms.len() == 2));
        // Empty DB -> NotFound.
        let empty = Db::memory().unwrap();
        let r = resolve_mission(&empty, &EnvScope::default(), None, Scope::Any).unwrap();
        assert!(matches!(r, Resolution::NotFound));
    }

    #[test]
    fn no_needle_uses_slot_identity() {
        let db = Db::memory().unwrap();
        three(&db);
        let slot = db
            .insert_mission_slot(
                C,
                "coder",
                "Coder",
                "",
                "oh-my-pi",
                None,
                None,
                &[],
                false,
                false,
                None,
                None,
                "/tmp/p",
                "tok-c",
                0,
            )
            .unwrap();
        // Via token.
        let env = EnvScope {
            token: Some("tok-c".into()),
            ..Default::default()
        };
        let r = resolve_mission(&db, &env, None, Scope::Active).unwrap();
        assert!(matches!(r, Resolution::One(m) if m.id == C));
        // Via (socket, pane) fallback.
        db.set_slot_pane(&slot.id, Some("w2:p7"), None).unwrap();
        db.set_slot_state(&slot.id, SlotState::Running).unwrap();
        let env = EnvScope {
            socket: Some("/s.sock".into()),
            pane: Some("w2:p7".into()),
            ..Default::default()
        };
        let r = resolve_mission(&db, &env, None, Scope::Active).unwrap();
        assert!(matches!(r, Resolution::One(m) if m.id == C));
    }

    #[test]
    fn needle_resolves_out_of_scope_mission_by_full_id() {
        let db = Db::memory().unwrap();
        three(&db);
        let env = EnvScope {
            socket: Some("/other.sock".into()),
            workspace: Some("w9".into()),
            ..Default::default()
        };
        let r = resolve_mission(&db, &env, Some(B), Scope::Any).unwrap();
        assert!(matches!(r, Resolution::One(m) if m.id == B));
    }

    #[test]
    fn slot_resolution_strips_at_and_suggests() {
        let db = Db::memory().unwrap();
        seed(&db, A, "M", MissionStatus::Active, None, None);
        db.insert_mission_slot(
            A,
            "coder",
            "Coder",
            "",
            "oh-my-pi",
            None,
            None,
            &[],
            false,
            false,
            None,
            None,
            "/tmp/p",
            "t1",
            0,
        )
        .unwrap();
        db.insert_mission_slot(
            A,
            "qa",
            "QA",
            "",
            "agy",
            None,
            None,
            &[],
            false,
            false,
            None,
            None,
            "/tmp/p",
            "t2",
            1,
        )
        .unwrap();
        assert_eq!(resolve_slot(&db, A, "@coder").unwrap().slot_name, "coder");
        assert_eq!(resolve_slot(&db, A, "qa").unwrap().slot_name, "qa");
        let err = resolve_slot(&db, A, "codr").unwrap_err();
        assert!(err.message.contains("@codr"));
        assert!(err.hints.iter().any(|h| h.contains("did you mean @coder?")));
        assert!(err.hints.iter().any(|h| h.contains("slots: coder, qa")));
    }

    #[test]
    fn suggest_threshold() {
        assert_eq!(suggest("codr", &["coder", "qa"]).as_deref(), Some("coder"));
        assert_eq!(suggest("xyz", &["coder", "qa"]), None);
    }

    #[test]
    fn strict_scope_never_falls_back_to_other_sessions() {
        let db = Db::memory().unwrap();
        three(&db);
        let foreign = EnvScope {
            socket: Some("/other.sock".into()),
            workspace: Some("w1".into()),
            ..Default::default()
        };
        assert!(strict_missions_in_scope(&db, &foreign, Scope::Active)
            .unwrap()
            .is_empty());
        // Matching socket+workspace still returns the mission.
        let same = EnvScope {
            socket: Some("/s.sock".into()),
            workspace: Some("w1".into()),
            ..Default::default()
        };
        let hits = strict_missions_in_scope(&db, &same, Scope::Active).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, A);
    }

    #[test]
    fn ambiguous_error_hint_is_command_agnostic() {
        let db = Db::memory().unwrap();
        three(&db);
        let ms = db.list_missions(Some(MissionStatus::Active)).unwrap();
        let err = ambiguous_error(Some("api"), &ms, &super::super::output::Styles::plain());
        assert!(!err.hints.iter().any(|h| h.contains("delete")));
    }
}

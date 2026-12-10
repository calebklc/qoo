use rusqlite::{params, OptionalExtension, Row};

use super::models::*;
use super::Db;
use crate::error::{AppError, AppResult};

fn args_to_json(args: &[String]) -> String {
    serde_json::to_string(args).unwrap_or_else(|_| "[]".into())
}

fn args_from_json(s: &str) -> Vec<String> {
    serde_json::from_str(s).unwrap_or_default()
}

fn map_unique(err: rusqlite::Error) -> AppError {
    match &err {
        rusqlite::Error::SqliteFailure(e, Some(msg))
            if e.code == rusqlite::ErrorCode::ConstraintViolation && msg.contains("UNIQUE") =>
        {
            AppError::Conflict(msg.clone())
        }
        rusqlite::Error::SqliteFailure(e, Some(msg))
            if e.code == rusqlite::ErrorCode::ConstraintViolation
                && msg.contains("FOREIGN KEY") =>
        {
            AppError::BadRequest(format!("referenced record does not exist: {msg}"))
        }
        _ => err.into(),
    }
}

fn row_mission(r: &Row<'_>) -> rusqlite::Result<Mission> {
    Ok(Mission {
        id: r.get("id")?,
        title: r.get("title")?,
        goal: r.get("goal")?,
        conventions: r.get("conventions")?,
        crew_name: r.get("crew_name")?,
        cwd: r.get("cwd")?,
        herdr_socket: r.get("herdr_socket")?,
        herdr_session: r.get("herdr_session")?,
        herdr_workspace_id: r.get("herdr_workspace_id")?,
        feed_pane_id: r.get("feed_pane_id")?,
        auto_nudge: r.get::<_, i64>("auto_nudge")? != 0,
        status: MissionStatus::parse(&r.get::<_, String>("status")?),
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
    })
}

fn row_slot(r: &Row<'_>) -> rusqlite::Result<MissionSlot> {
    Ok(MissionSlot {
        id: r.get("id")?,
        mission_id: r.get("mission_id")?,
        slot_name: r.get("slot_name")?,
        role_name: r.get("role_name")?,
        system_prompt: r.get("system_prompt")?,
        adapter: r.get("adapter")?,
        model: r.get("model")?,
        effort: r.get("effort")?,
        extra_args: args_from_json(&r.get::<_, String>("extra_args")?),
        is_lead: r.get::<_, i64>("is_lead")? != 0,
        use_worktree: r.get::<_, i64>("use_worktree")? != 0,
        worktree_path: r.get("worktree_path")?,
        worktree_branch: r.get("worktree_branch")?,
        cwd: r.get("cwd")?,
        herdr_pane_id: r.get("herdr_pane_id")?,
        agent_name: r.get("agent_name")?,
        state: SlotState::parse(&r.get::<_, String>("state")?),
        slot_token: r.get("slot_token")?,
        sort_order: r.get("sort_order")?,
    })
}

fn row_feed_event(r: &Row<'_>) -> rusqlite::Result<FeedEvent> {
    Ok(FeedEvent {
        id: r.get("id")?,
        mission_id: r.get("mission_id")?,
        event_type: EventType::parse(&r.get::<_, String>("event_type")?),
        from_slot: r.get("from_slot")?,
        to_slot: r.get("to_slot")?,
        summary: r.get("summary")?,
        details: r.get("details")?,
        options: r
            .get::<_, Option<String>>("options")?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default(),
        reply_to_id: r.get("reply_to_id")?,
        resolved: r.get::<_, i64>("resolved")? != 0,
        created_at: r.get("created_at")?,
    })
}

fn row_nudge(r: &Row<'_>) -> rusqlite::Result<PendingNudge> {
    Ok(PendingNudge {
        id: r.get("id")?,
        slot_id: r.get("slot_id")?,
        text: r.get("text")?,
        created_at: r.get("created_at")?,
        attempts: r.get("attempts")?,
    })
}

impl Db {
    // ---- Missions ----

    #[allow(clippy::too_many_arguments)]
    pub fn create_mission(
        &self,
        title: &str,
        goal: &str,
        conventions: &str,
        crew_name: Option<&str>,
        cwd: &str,
        auto_nudge: bool,
        herdr_socket: Option<&str>,
        herdr_session: Option<&str>,
        herdr_workspace_id: Option<&str>,
    ) -> AppResult<Mission> {
        let id = new_id();
        let ts = now();
        let conn = self.lock();
        conn.execute(
            "INSERT INTO missions (id, title, goal, conventions, crew_name, cwd, herdr_socket, herdr_session, herdr_workspace_id, auto_nudge, status, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'active', ?11, ?11)",
            params![id, title, goal, conventions, crew_name, cwd, herdr_socket, herdr_session, herdr_workspace_id, auto_nudge as i64, ts],
        )
        .map_err(map_unique)?;
        drop(conn);
        self.get_mission(&id)
    }

    pub fn get_mission(&self, id: &str) -> AppResult<Mission> {
        let conn = self.lock();
        conn.query_row("SELECT * FROM missions WHERE id = ?1", [id], row_mission)
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    AppError::NotFound(format!("mission '{id}' not found"))
                }
                other => other.into(),
            })
    }

    pub fn list_missions(&self, status: Option<MissionStatus>) -> AppResult<Vec<Mission>> {
        let conn = self.lock();
        let mut out = Vec::new();
        match status {
            Some(s) => {
                let mut stmt = conn
                    .prepare("SELECT * FROM missions WHERE status = ?1 ORDER BY created_at DESC")?;
                for r in stmt.query_map([s.as_str()], row_mission)? {
                    out.push(r?);
                }
            }
            None => {
                let mut stmt = conn.prepare("SELECT * FROM missions ORDER BY created_at DESC")?;
                for r in stmt.query_map([], row_mission)? {
                    out.push(r?);
                }
            }
        }
        Ok(out)
    }

    /// Active missions bound to one herdr server (startup reconciliation).
    pub fn active_missions_for_socket(&self, socket: &str) -> AppResult<Vec<Mission>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT * FROM missions WHERE status = 'active' AND herdr_socket = ?1 ORDER BY created_at",
        )?;
        let rows = stmt
            .query_map([socket], row_mission)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn set_mission_status(&self, id: &str, status: MissionStatus) -> AppResult<()> {
        let conn = self.lock();
        let n = conn.execute(
            "UPDATE missions SET status = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, status.as_str(), now()],
        )?;
        if n == 0 {
            return Err(AppError::NotFound(format!("mission {id}")));
        }
        Ok(())
    }

    pub fn set_auto_nudge(&self, id: &str, auto_nudge: bool) -> AppResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE missions SET auto_nudge = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, auto_nudge as i64, now()],
        )?;
        Ok(())
    }

    pub fn set_feed_pane(&self, id: &str, pane_id: Option<&str>) -> AppResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE missions SET feed_pane_id = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, pane_id, now()],
        )?;
        Ok(())
    }

    pub fn delete_mission(&self, id: &str) -> AppResult<()> {
        let conn = self.lock();
        let n = conn.execute("DELETE FROM missions WHERE id = ?1", [id])?;
        if n == 0 {
            return Err(AppError::NotFound(format!("mission {id}")));
        }
        Ok(())
    }

    pub fn mission_summary(&self, id: &str) -> AppResult<MissionSummary> {
        let mission = self.get_mission(id)?;
        let slots = self.mission_slots(id)?;
        let unresolved_questions = self.unresolved_count(id)?;
        Ok(MissionSummary {
            mission,
            slots,
            unresolved_questions,
        })
    }

    /// Restore a mission backup. Returns `Ok(false)` when the mission already
    /// exists and `overwrite` is false. Feed event ids are re-assigned on
    /// insert (never reused) so importing into a non-empty DB cannot collide
    /// on the global AUTOINCREMENT key; `reply_to_id` is translated through
    /// the old→new map.
    pub fn restore_mission(
        &self,
        mission: &Mission,
        slots: &[MissionSlot],
        feed: &[FeedEvent],
        overwrite: bool,
    ) -> AppResult<bool> {
        let conn = self.lock();
        let tx = conn.unchecked_transaction()?;
        let exists: i64 = tx.query_row(
            "SELECT COUNT(*) FROM missions WHERE id = ?1",
            [&mission.id],
            |r| r.get(0),
        )?;
        if exists > 0 && !overwrite {
            return Ok(false);
        }
        tx.execute("DELETE FROM missions WHERE id = ?1", [&mission.id])?;
        tx.execute(
            "INSERT INTO missions (id, title, goal, conventions, crew_name, cwd, herdr_socket, herdr_session, herdr_workspace_id, feed_pane_id, auto_nudge, status, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                mission.id, mission.title, mission.goal, mission.conventions, mission.crew_name,
                mission.cwd, mission.herdr_socket, mission.herdr_session, mission.herdr_workspace_id,
                mission.feed_pane_id, mission.auto_nudge as i64, mission.status.as_str(),
                mission.created_at, mission.updated_at
            ],
        )?;
        for s in slots {
            // Imported slots deserialize with an empty token (serde skip);
            // never store an empty bearer secret.
            let token = if s.slot_token.trim().is_empty() {
                crate::mission::random_hex_secret()
            } else {
                s.slot_token.clone()
            };
            tx.execute(
                "INSERT INTO mission_slots (id, mission_id, slot_name, role_name, system_prompt, adapter, model, effort, extra_args, \
                 is_lead, use_worktree, worktree_path, worktree_branch, cwd, herdr_pane_id, agent_name, state, slot_token, sort_order) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
                params![
                    s.id, s.mission_id, s.slot_name, s.role_name, s.system_prompt, s.adapter,
                    s.model, s.effort, args_to_json(&s.extra_args), s.is_lead as i64,
                    s.use_worktree as i64, s.worktree_path, s.worktree_branch, s.cwd,
                    s.herdr_pane_id, s.agent_name, s.state.as_str(), token, s.sort_order
                ],
            )?;
        }
        // Insert events without an explicit id; remember old→new so replies
        // can be re-linked after every row exists.
        let mut id_map: std::collections::HashMap<i64, i64> = std::collections::HashMap::new();
        for e in feed {
            let options_json = if e.options.is_empty() {
                None
            } else {
                serde_json::to_string(&e.options).ok()
            };
            tx.execute(
                "INSERT INTO feed_events (mission_id, event_type, from_slot, to_slot, summary, details, options, reply_to_id, resolved, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9)",
                params![
                    e.mission_id, e.event_type.as_str(), e.from_slot, e.to_slot,
                    e.summary, e.details, options_json, e.resolved as i64, e.created_at
                ],
            )?;
            id_map.insert(e.id, tx.last_insert_rowid());
        }
        for e in feed {
            if let Some(old_reply) = e.reply_to_id {
                if let (Some(&new_reply), Some(&new_id)) =
                    (id_map.get(&old_reply), id_map.get(&e.id))
                {
                    tx.execute(
                        "UPDATE feed_events SET reply_to_id = ?1 WHERE id = ?2",
                        params![new_reply, new_id],
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(true)
    }

    // ---- Slots ----

    #[allow(clippy::too_many_arguments)]
    pub fn insert_mission_slot(
        &self,
        mission_id: &str,
        slot_name: &str,
        role_name: &str,
        system_prompt: &str,
        adapter: &str,
        model: Option<&str>,
        effort: Option<&str>,
        extra_args: &[String],
        is_lead: bool,
        use_worktree: bool,
        worktree_path: Option<&str>,
        worktree_branch: Option<&str>,
        cwd: &str,
        slot_token: &str,
        sort_order: i64,
    ) -> AppResult<MissionSlot> {
        let id = new_id();
        let conn = self.lock();
        conn.execute(
            "INSERT INTO mission_slots (id, mission_id, slot_name, role_name, system_prompt, adapter, model, effort, extra_args, \
             is_lead, use_worktree, worktree_path, worktree_branch, cwd, state, slot_token, sort_order) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, 'stopped', ?15, ?16)",
            params![
                id, mission_id, slot_name, role_name, system_prompt, adapter, model, effort,
                args_to_json(extra_args), is_lead as i64, use_worktree as i64,
                worktree_path, worktree_branch, cwd, slot_token, sort_order
            ],
        )
        .map_err(map_unique)?;
        drop(conn);
        self.get_slot_by_name(mission_id, slot_name)
    }

    pub fn mission_slots(&self, mission_id: &str) -> AppResult<Vec<MissionSlot>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT * FROM mission_slots WHERE mission_id = ?1 ORDER BY sort_order, slot_name",
        )?;
        let rows = stmt
            .query_map([mission_id], row_slot)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_slot_by_name(&self, mission_id: &str, slot_name: &str) -> AppResult<MissionSlot> {
        let conn = self.lock();
        conn.query_row(
            "SELECT * FROM mission_slots WHERE mission_id = ?1 AND slot_name = ?2",
            params![mission_id, slot_name],
            row_slot,
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => {
                let short: String = mission_id.chars().take(8).collect();
                AppError::NotFound(format!("slot '@{slot_name}' not found in mission {short}"))
            }
            other => other.into(),
        })
    }

    pub fn get_slot(&self, slot_id: &str) -> AppResult<MissionSlot> {
        let conn = self.lock();
        Ok(conn.query_row(
            "SELECT * FROM mission_slots WHERE id = ?1",
            [slot_id],
            row_slot,
        )?)
    }

    /// Authenticate + identify an MCP caller by its per-slot bearer secret.
    /// Only slots of active missions are accepted.
    pub fn slot_by_token(&self, token: &str) -> Option<MissionSlot> {
        let conn = self.lock();
        conn.query_row(
            "SELECT ms.* FROM mission_slots ms JOIN missions m ON m.id = ms.mission_id \
             WHERE ms.slot_token = ?1 AND m.status = 'active'",
            [token],
            row_slot,
        )
        .ok()
    }

    /// Identity fallback after a herdr restore dropped the pane env:
    /// `(herdr_socket, herdr_pane_id)` resolves the slot. Socket-keyed because
    /// pane ids are only unique per herdr server.
    pub fn slot_by_pane(&self, socket: &str, pane_id: &str) -> Option<MissionSlot> {
        let conn = self.lock();
        conn.query_row(
            "SELECT ms.* FROM mission_slots ms JOIN missions m ON m.id = ms.mission_id \
             WHERE ms.herdr_pane_id = ?1 AND m.herdr_socket = ?2 AND m.status = 'active'",
            params![pane_id, socket],
            row_slot,
        )
        .ok()
    }

    pub fn set_slot_pane(
        &self,
        slot_id: &str,
        pane_id: Option<&str>,
        agent_name: Option<&str>,
    ) -> AppResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE mission_slots SET herdr_pane_id = ?2, agent_name = ?3 WHERE id = ?1",
            params![slot_id, pane_id, agent_name],
        )?;
        Ok(())
    }

    pub fn set_slot_state(&self, slot_id: &str, state: SlotState) -> AppResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE mission_slots SET state = ?2 WHERE id = ?1",
            params![slot_id, state.as_str()],
        )?;
        Ok(())
    }

    pub fn clear_slot_worktree(&self, slot_id: &str) -> AppResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE mission_slots SET worktree_path = NULL, worktree_branch = NULL WHERE id = ?1",
            [slot_id],
        )?;
        Ok(())
    }

    // ---- Feed ----

    #[allow(clippy::too_many_arguments)]
    pub fn insert_event(
        &self,
        mission_id: &str,
        event_type: EventType,
        from_slot: Option<&str>,
        to_slot: Option<&str>,
        summary: &str,
        details: &str,
        reply_to_id: Option<i64>,
        options: &[FeedOption],
    ) -> AppResult<FeedEvent> {
        let options_json = if options.is_empty() {
            None
        } else {
            serde_json::to_string(options).ok()
        };
        let conn = self.lock();
        conn.execute(
            "INSERT INTO feed_events (mission_id, event_type, from_slot, to_slot, summary, details, reply_to_id, options, resolved, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9)",
            params![mission_id, event_type.as_str(), from_slot, to_slot, summary, details, reply_to_id, options_json, now()],
        )?;
        let id = conn.last_insert_rowid();
        drop(conn);
        self.get_event(id)
    }

    pub fn get_event(&self, id: i64) -> AppResult<FeedEvent> {
        let conn = self.lock();
        Ok(conn.query_row(
            "SELECT * FROM feed_events WHERE id = ?1",
            [id],
            row_feed_event,
        )?)
    }

    pub fn list_feed(
        &self,
        mission_id: &str,
        since_id: i64,
        limit: i64,
    ) -> AppResult<Vec<FeedEvent>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT * FROM feed_events WHERE mission_id = ?1 AND id > ?2 ORDER BY id LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(params![mission_id, since_id, limit], row_feed_event)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn latest_feed_id(&self, mission_id: &str) -> AppResult<i64> {
        let conn = self.lock();
        Ok(conn.query_row(
            "SELECT COALESCE(MAX(id), 0) FROM feed_events WHERE mission_id = ?1",
            [mission_id],
            |r| r.get(0),
        )?)
    }

    pub fn resolve_event(&self, id: i64) -> AppResult<()> {
        let conn = self.lock();
        conn.execute("UPDATE feed_events SET resolved = 1 WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn reply_for_question(&self, question_id: i64) -> AppResult<Option<FeedEvent>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT * FROM feed_events WHERE reply_to_id = ?1 AND event_type = 'human_reply' \
                 ORDER BY id DESC LIMIT 1",
                [question_id],
                row_feed_event,
            )
            .ok())
    }

    pub fn unresolved_count(&self, mission_id: &str) -> AppResult<i64> {
        let conn = self.lock();
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM feed_events WHERE mission_id = ?1 AND event_type = 'ask_human' AND resolved = 0",
            [mission_id],
            |r| r.get(0),
        )?)
    }

    /// Unresolved ask_human questions of one slot (feed TUI badges).
    pub fn slot_unresolved_count(&self, mission_id: &str, slot_name: &str) -> AppResult<i64> {
        let conn = self.lock();
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM feed_events WHERE mission_id = ?1 AND from_slot = ?2 \
             AND event_type = 'ask_human' AND resolved = 0",
            params![mission_id, slot_name],
            |r| r.get(0),
        )?)
    }

    /// Newest ask_human of a slot with no human reply yet. SQL-side so it is
    /// correct regardless of feed length (no 500-event scan window).
    pub fn latest_unresolved_question(
        &self,
        mission_id: &str,
        slot_name: &str,
    ) -> AppResult<Option<FeedEvent>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT e.* FROM feed_events e WHERE e.mission_id = ?1 \
                 AND e.event_type = 'ask_human' AND e.resolved = 0 AND e.from_slot = ?2 \
                 AND NOT EXISTS (SELECT 1 FROM feed_events r WHERE r.reply_to_id = e.id) \
                 ORDER BY e.id DESC LIMIT 1",
                params![mission_id, slot_name],
                row_feed_event,
            )
            .optional()?)
    }

    /// Newest ask_human of a slot in ANY resolved state (CLI `check-reply`
    /// without an explicit question id). SQL-side, no feed scan window.
    pub fn latest_question_from(
        &self,
        mission_id: &str,
        slot_name: &str,
    ) -> AppResult<Option<FeedEvent>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT * FROM feed_events WHERE mission_id = ?1 \
                 AND event_type = 'ask_human' AND from_slot = ?2 \
                 ORDER BY id DESC LIMIT 1",
                params![mission_id, slot_name],
                row_feed_event,
            )
            .optional()?)
    }

    /// Total feed events of a mission (delete previews).
    pub fn feed_count(&self, mission_id: &str) -> AppResult<i64> {
        let conn = self.lock();
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM feed_events WHERE mission_id = ?1",
            [mission_id],
            |r| r.get(0),
        )?)
    }

    // ---- Pending nudges (D6) ----

    pub fn queue_nudge(&self, slot_id: &str, text: &str) -> AppResult<PendingNudge> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO pending_nudges (slot_id, text, created_at, attempts) VALUES (?1, ?2, ?3, 0)",
            params![slot_id, text, now()],
        )?;
        let id = conn.last_insert_rowid();
        drop(conn);
        self.get_nudge(id)
    }

    pub fn get_nudge(&self, id: i64) -> AppResult<PendingNudge> {
        let conn = self.lock();
        Ok(conn.query_row(
            "SELECT * FROM pending_nudges WHERE id = ?1",
            [id],
            row_nudge,
        )?)
    }

    /// FIFO queue of one slot.
    pub fn pending_nudges(&self, slot_id: &str) -> AppResult<Vec<PendingNudge>> {
        let conn = self.lock();
        let mut stmt =
            conn.prepare("SELECT * FROM pending_nudges WHERE slot_id = ?1 ORDER BY id")?;
        let rows = stmt
            .query_map([slot_id], row_nudge)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn pending_nudge_count(&self, slot_id: &str) -> AppResult<i64> {
        let conn = self.lock();
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM pending_nudges WHERE slot_id = ?1",
            [slot_id],
            |r| r.get(0),
        )?)
    }

    pub fn bump_nudge_attempts(&self, id: i64) -> AppResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE pending_nudges SET attempts = attempts + 1 WHERE id = ?1",
            [id],
        )?;
        Ok(())
    }

    pub fn delete_nudge(&self, id: i64) -> AppResult<()> {
        let conn = self.lock();
        conn.execute("DELETE FROM pending_nudges WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Drop every queued nudge of a slot (archive/delete isolation).
    pub fn delete_slot_nudges(&self, slot_id: &str) -> AppResult<()> {
        let conn = self.lock();
        conn.execute("DELETE FROM pending_nudges WHERE slot_id = ?1", [slot_id])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mission(db: &Db) -> Mission {
        db.create_mission(
            "M",
            "goal",
            "conv",
            Some("Pair Coding"),
            "/tmp/p",
            true,
            Some("/tmp/herdr.sock"),
            Some("qoo-spike"),
            Some("w1"),
        )
        .unwrap()
    }

    fn slot(db: &Db, m: &Mission, name: &str, token: &str) -> MissionSlot {
        db.insert_mission_slot(
            &m.id,
            name,
            "Role",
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
            token,
            0,
        )
        .unwrap()
    }

    #[test]
    fn mission_crud_and_cascade() {
        let db = Db::memory().unwrap();
        let m = mission(&db);
        assert_eq!(db.list_missions(None).unwrap().len(), 1);
        assert_eq!(
            db.active_missions_for_socket("/tmp/herdr.sock")
                .unwrap()
                .len(),
            1
        );
        assert!(db
            .active_missions_for_socket("/other.sock")
            .unwrap()
            .is_empty());

        let s = slot(&db, &m, "coder", "tok");
        let ev = db
            .insert_event(
                &m.id,
                EventType::Update,
                Some("coder"),
                None,
                "s",
                "d",
                None,
                &[],
            )
            .unwrap();
        db.queue_nudge(&s.id, "wake up").unwrap();

        db.set_mission_status(&m.id, MissionStatus::Archived)
            .unwrap();
        assert_eq!(
            db.get_mission(&m.id).unwrap().status,
            MissionStatus::Archived
        );
        assert!(db.slot_by_token("tok").is_none()); // archived mission
        db.set_mission_status(&m.id, MissionStatus::Active).unwrap();
        assert_eq!(db.slot_by_token("tok").unwrap().slot_name, "coder");
        assert!(db.slot_by_token("nope").is_none());

        db.delete_mission(&m.id).unwrap();
        assert!(db.get_slot(&s.id).is_err());
        assert!(db.list_feed(&m.id, 0, 50).unwrap().is_empty());
        assert!(db.get_event(ev.id).is_err());
        assert!(db.pending_nudges(&s.id).unwrap().is_empty());
        assert!(db.get_mission(&m.id).is_err());
    }

    #[test]
    fn slot_pane_lookup_is_socket_keyed() {
        let db = Db::memory().unwrap();
        let m = mission(&db);
        let s = slot(&db, &m, "coder", "tok");
        db.set_slot_pane(&s.id, Some("w1:p2"), Some("qabcd-coder"))
            .unwrap();
        db.set_slot_state(&s.id, SlotState::Running).unwrap();

        let found = db.slot_by_pane("/tmp/herdr.sock", "w1:p2").unwrap();
        assert_eq!(found.id, s.id);
        assert_eq!(found.state, SlotState::Running);
        assert_eq!(found.agent_name.as_deref(), Some("qabcd-coder"));
        // Same pane id on another server must not resolve.
        assert!(db.slot_by_pane("/other.sock", "w1:p2").is_none());

        db.set_slot_pane(&s.id, None, None).unwrap();
        assert!(db.slot_by_pane("/tmp/herdr.sock", "w1:p2").is_none());
    }

    #[test]
    fn feed_options_and_reply() {
        let db = Db::memory().unwrap();
        let m = mission(&db);
        let ev = db
            .insert_event(
                &m.id,
                EventType::AskHuman,
                Some("coder"),
                None,
                "q?",
                "ctx",
                None,
                &[FeedOption {
                    key: "A".into(),
                    label: "Alpha".into(),
                    description: "first".into(),
                    recommended: true,
                    group: "1".into(),
                    group_title: "Part one".into(),
                }],
            )
            .unwrap();
        assert_eq!(ev.options.len(), 1);
        assert!(ev.options[0].recommended);
        assert_eq!(db.unresolved_count(&m.id).unwrap(), 1);
        assert_eq!(db.slot_unresolved_count(&m.id, "coder").unwrap(), 1);
        assert_eq!(db.slot_unresolved_count(&m.id, "reviewer").unwrap(), 0);

        let reply = db
            .insert_event(
                &m.id,
                EventType::HumanReply,
                None,
                Some("coder"),
                "a",
                "",
                Some(ev.id),
                &[],
            )
            .unwrap();
        db.resolve_event(ev.id).unwrap();
        assert_eq!(db.unresolved_count(&m.id).unwrap(), 0);
        assert_eq!(db.reply_for_question(ev.id).unwrap().unwrap().id, reply.id);
        assert_eq!(db.latest_feed_id(&m.id).unwrap(), reply.id);
        assert_eq!(db.list_feed(&m.id, ev.id, 50).unwrap().len(), 1);
    }

    #[test]
    fn nudge_queue_fifo_attempts_and_cascade() {
        let db = Db::memory().unwrap();
        let m = mission(&db);
        let s = slot(&db, &m, "coder", "tok");
        let n1 = db.queue_nudge(&s.id, "first").unwrap();
        let n2 = db.queue_nudge(&s.id, "second").unwrap();
        assert_eq!(db.pending_nudge_count(&s.id).unwrap(), 2);
        let queue = db.pending_nudges(&s.id).unwrap();
        assert_eq!(queue[0].id, n1.id);
        assert_eq!(queue[1].id, n2.id);
        db.bump_nudge_attempts(n1.id).unwrap();
        assert_eq!(db.get_nudge(n1.id).unwrap().attempts, 1);
        db.delete_nudge(n1.id).unwrap();
        assert_eq!(db.pending_nudges(&s.id).unwrap()[0].id, n2.id);
        // Slot delete cascades the queue.
        db.delete_mission(&m.id).unwrap();
        assert!(db.get_nudge(n2.id).is_err());
    }

    #[test]
    fn duplicate_slot_name_conflicts() {
        let db = Db::memory().unwrap();
        let m = mission(&db);
        slot(&db, &m, "coder", "t1");
        let err = db
            .insert_mission_slot(
                &m.id,
                "coder",
                "Role",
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
            .unwrap_err();
        assert!(matches!(err, AppError::Conflict(_)));
    }

    #[test]
    fn latest_question_from_any_state_and_feed_count() {
        let db = Db::memory().unwrap();
        let m = mission(&db);
        assert!(db.latest_question_from(&m.id, "coder").unwrap().is_none());
        assert_eq!(db.feed_count(&m.id).unwrap(), 0);

        let q1 = db
            .insert_event(
                &m.id,
                EventType::AskHuman,
                Some("coder"),
                None,
                "first?",
                "",
                None,
                &[],
            )
            .unwrap();
        let q2 = db
            .insert_event(
                &m.id,
                EventType::AskHuman,
                Some("coder"),
                None,
                "second?",
                "",
                None,
                &[],
            )
            .unwrap();
        db.insert_event(
            &m.id,
            EventType::AskHuman,
            Some("qa"),
            None,
            "other?",
            "",
            None,
            &[],
        )
        .unwrap();
        db.insert_event(
            &m.id,
            EventType::Update,
            Some("coder"),
            None,
            "s",
            "",
            None,
            &[],
        )
        .unwrap();
        // Newest question of the slot wins, even once resolved.
        assert_eq!(
            db.latest_question_from(&m.id, "coder").unwrap().unwrap().id,
            q2.id
        );
        db.resolve_event(q2.id).unwrap();
        assert_eq!(
            db.latest_question_from(&m.id, "coder").unwrap().unwrap().id,
            q2.id
        );
        assert_ne!(
            db.latest_question_from(&m.id, "coder").unwrap().unwrap().id,
            q1.id
        );
        assert!(db.latest_question_from(&m.id, "ghost").unwrap().is_none());
        assert_eq!(db.feed_count(&m.id).unwrap(), 4);
    }
}

pub mod models;
pub mod repo;

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::{Connection, OpenFlags};

use crate::error::{AppError, AppResult};

/// Schema v1: daemon-less, herdr-owned panes. Roles/crews live in TOML files;
/// projects/sessions/app_settings are gone.
const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS missions (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    goal TEXT NOT NULL,
    conventions TEXT NOT NULL DEFAULT '',
    crew_name TEXT,
    cwd TEXT NOT NULL,
    herdr_socket TEXT,
    herdr_session TEXT,
    herdr_workspace_id TEXT,
    feed_pane_id TEXT,
    auto_nudge INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL DEFAULT 'active',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS mission_slots (
    id TEXT PRIMARY KEY,
    mission_id TEXT NOT NULL REFERENCES missions(id) ON DELETE CASCADE,
    slot_name TEXT NOT NULL,
    role_name TEXT NOT NULL,
    system_prompt TEXT NOT NULL DEFAULT '',
    adapter TEXT NOT NULL,
    model TEXT,
    effort TEXT,
    extra_args TEXT NOT NULL DEFAULT '[]',
    is_lead INTEGER NOT NULL DEFAULT 0,
    use_worktree INTEGER NOT NULL DEFAULT 0,
    worktree_path TEXT,
    worktree_branch TEXT,
    cwd TEXT NOT NULL,
    herdr_pane_id TEXT,
    agent_name TEXT,
    state TEXT NOT NULL DEFAULT 'stopped',
    slot_token TEXT NOT NULL,
    sort_order INTEGER NOT NULL DEFAULT 0,
    UNIQUE (mission_id, slot_name)
);
CREATE INDEX IF NOT EXISTS idx_slots_pane ON mission_slots(herdr_pane_id);
CREATE INDEX IF NOT EXISTS idx_mission_slots_mission ON mission_slots(mission_id);

CREATE TABLE IF NOT EXISTS feed_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    mission_id TEXT NOT NULL REFERENCES missions(id) ON DELETE CASCADE,
    event_type TEXT NOT NULL,
    from_slot TEXT,
    to_slot TEXT,
    summary TEXT NOT NULL,
    details TEXT NOT NULL DEFAULT '',
    options TEXT,
    reply_to_id INTEGER REFERENCES feed_events(id),
    resolved INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_feed_events_mission ON feed_events(mission_id, id);

CREATE TABLE IF NOT EXISTS pending_nudges (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    slot_id TEXT NOT NULL REFERENCES mission_slots(id) ON DELETE CASCADE,
    text TEXT NOT NULL,
    created_at TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_pending_nudges_slot ON pending_nudges(slot_id, id);
"#;

/// Thread-safe SQLite handle (WAL mode, busy_timeout 5 s). Every process opens
/// its own handle; transactions are short. Hooks use `open_readonly` for the
/// fast no-op path.
#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

impl Db {
    pub fn open(path: &Path) -> AppResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| AppError::Internal(anyhow::anyhow!("create data dir: {e}")))?;
        }
        let conn = Connection::open(path)?;
        let db = Self::init(conn)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // The DB carries per-slot MCP secrets.
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(db)
    }

    /// Read-only handle for event hooks: no schema writes, no seeding.
    /// Fails when the database does not exist yet (hooks then exit silently).
    pub fn open_readonly(path: &Path) -> AppResult<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "query_only", "ON")?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    #[cfg(test)]
    pub fn memory() -> AppResult<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> AppResult<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(SCHEMA)?;
        conn.pragma_update(None, "user_version", 1)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `PRAGMA data_version`: changes whenever another connection commits.
    /// The feed TUI polls this instead of re-querying on every tick.
    pub fn data_version(&self) -> AppResult<i64> {
        let conn = self.lock();
        Ok(conn.query_row("PRAGMA data_version", [], |r| r.get(0))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_creates_and_reopens_idempotently() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("qoo.db");
        let db = Db::open(&path).unwrap();
        {
            let conn = db.lock();
            let version: i64 = conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            assert_eq!(version, 1);
            let tables: Vec<String> = conn
                .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .filter_map(Result::ok)
                .collect();
            assert_eq!(
                tables,
                vec!["feed_events", "mission_slots", "missions", "pending_nudges"]
            );
        }
        drop(db);
        // Re-open over the existing file is safe.
        let db2 = Db::open(&path).unwrap();
        assert!(db2.data_version().unwrap() > 0);
        // Read-only handle sees the same schema.
        let ro = Db::open_readonly(&path).unwrap();
        let n: i64 = ro
            .lock()
            .query_row("SELECT COUNT(*) FROM missions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn readonly_open_missing_file_fails() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Db::open_readonly(&dir.path().join("absent.db")).is_err());
    }
}

use parking_lot::Mutex;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use thiserror::Error;

pub const MAX_HISTORY_BLOB_BYTES: usize = 8_388_608; // 8 MiB Skydive observed cap

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("Serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("History blob exceeds 8 MiB limit ({0} bytes)")]
    BlobTooLarge(usize),
}

/// Checkpoint payload persisted on every task transition so WebRTC/WS drops
/// resume with 0% lost session context (fixing Skydive's reconnect wipe bug).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCheckpoint {
    pub task_id: String,
    pub revision: u64,
    pub goal_text: String,
    pub completed_commands: Vec<String>,
    pub pending_commands: Vec<String>,
    pub bound_app: Option<String>,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxEvent {
    pub sequence: i64,
    pub id: String,
    pub kind: String,
    pub payload_json: String,
    pub accepted: bool,
}

#[derive(Clone)]
pub struct SlipstreamStore {
    conn: Arc<Mutex<Connection>>,
}

impl SlipstreamStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let conn = Connection::open(path)?;
        Self::init_conn(conn)
    }

    pub fn open_in_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory()?;
        Self::init_conn(conn)
    }

    fn init_conn(conn: Connection) -> Result<Self, StoreError> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;

             CREATE TABLE IF NOT EXISTS state (
                 singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                 revision INTEGER NOT NULL DEFAULT 0,
                 last_update_id TEXT NOT NULL DEFAULT '',
                 last_digest BLOB,
                 writer_epoch INTEGER NOT NULL DEFAULT 1,
                 next_task_id INTEGER NOT NULL DEFAULT 1
             );

             INSERT OR IGNORE INTO state (singleton, revision, last_update_id, writer_epoch, next_task_id)
             VALUES (1, 0, '', 1, 1);

             CREATE TABLE IF NOT EXISTS pending (
                 sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                 id TEXT NOT NULL UNIQUE,
                 kind TEXT NOT NULL,
                 payload BLOB NOT NULL,
                 accepted INTEGER NOT NULL DEFAULT 0
             );

             CREATE TABLE IF NOT EXISTS tasks (
                 id TEXT PRIMARY KEY,
                 revision INTEGER NOT NULL,
                 record BLOB NOT NULL,
                 wire_bytes INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS files (
                 id TEXT PRIMARY KEY,
                 owner_task_id TEXT NOT NULL,
                 revision INTEGER NOT NULL,
                 ciphertext TEXT NOT NULL,
                 wire_bytes INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS history_items (
                 id TEXT PRIMARY KEY,
                 kind TEXT NOT NULL,
                 created INTEGER NOT NULL,
                 expires_at INTEGER NOT NULL,
                 revision INTEGER NOT NULL,
                 record BLOB NOT NULL
             );

             CREATE TABLE IF NOT EXISTS history_blobs (
                 id TEXT PRIMARY KEY,
                 item_id TEXT NOT NULL,
                 media_type TEXT NOT NULL,
                 byte_count INTEGER NOT NULL CHECK (byte_count BETWEEN 1 AND 8388608),
                 sealed BLOB NOT NULL CHECK (length(sealed) = byte_count)
             );

             CREATE TABLE IF NOT EXISTS history_session (
                 singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                 session_id TEXT NOT NULL,
                 writer_pid INTEGER NOT NULL,
                 confirmed INTEGER NOT NULL DEFAULT 0,
                 activity_ms INTEGER NOT NULL
             );",
        )?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn current_revision(&self) -> Result<u64, StoreError> {
        let conn = self.conn.lock();
        let rev: i64 =
            conn.query_row("SELECT revision FROM state WHERE singleton = 1", [], |r| {
                r.get(0)
            })?;
        Ok(rev as u64)
    }

    pub fn save_checkpoint(&self, mut cp: TaskCheckpoint) -> Result<u64, StoreError> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE state SET revision = revision + 1, last_update_id = ?1 WHERE singleton = 1",
            params![cp.task_id],
        )?;
        let rev: i64 =
            conn.query_row("SELECT revision FROM state WHERE singleton = 1", [], |r| {
                r.get(0)
            })?;
        cp.revision = rev as u64;
        let bytes = serde_json::to_vec(&cp)?;
        conn.execute(
            "INSERT INTO tasks (id, revision, record, wire_bytes)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET
                 revision = excluded.revision,
                 record = excluded.record,
                 wire_bytes = excluded.wire_bytes",
            params![cp.task_id, rev, bytes, bytes.len() as i64],
        )?;
        Ok(cp.revision)
    }

    pub fn load_checkpoint(&self, task_id: &str) -> Result<Option<TaskCheckpoint>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT record FROM tasks WHERE id = ?1")?;
        let mut rows = stmt.query(params![task_id])?;
        if let Some(row) = rows.next()? {
            let bytes: Vec<u8> = row.get(0)?;
            let cp: TaskCheckpoint = serde_json::from_slice(&bytes)?;
            Ok(Some(cp))
        } else {
            Ok(None)
        }
    }

    pub fn enqueue_outbox(
        &self,
        id: &str,
        kind: &str,
        payload_json: &str,
    ) -> Result<i64, StoreError> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO pending (id, kind, payload, accepted) VALUES (?1, ?2, ?3, 0)",
            params![id, kind, payload_json.as_bytes()],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn unaccepted_outbox(&self) -> Result<Vec<OutboxEvent>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT sequence, id, kind, payload, accepted FROM pending WHERE accepted = 0 ORDER BY sequence ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let payload: Vec<u8> = row.get(3)?;
            Ok(OutboxEvent {
                sequence: row.get(0)?,
                id: row.get(1)?,
                kind: row.get(2)?,
                payload_json: String::from_utf8_lossy(&payload).into_owned(),
                accepted: row.get::<_, i64>(4)? != 0,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn mark_outbox_accepted(&self, id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        conn.execute("UPDATE pending SET accepted = 1 WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn save_sealed_history_blob(
        &self,
        blob_id: &str,
        item_id: &str,
        media_type: &str,
        sealed_bytes: &[u8],
    ) -> Result<(), StoreError> {
        if sealed_bytes.is_empty() || sealed_bytes.len() > MAX_HISTORY_BLOB_BYTES {
            return Err(StoreError::BlobTooLarge(sealed_bytes.len()));
        }
        let conn = self.conn.lock();
        conn.execute(
            "INSERT OR REPLACE INTO history_blobs (id, item_id, media_type, byte_count, sealed)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                blob_id,
                item_id,
                media_type,
                sealed_bytes.len() as i64,
                sealed_bytes
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_wal_checkpoint_recovers_full_task_state_on_reconnect() {
        let store = SlipstreamStore::open_in_memory().unwrap();
        store
            .enqueue_outbox("evt-1", "task.activate", "{\"id\":\"t-100\"}")
            .unwrap();
        let rev = store
            .save_checkpoint(TaskCheckpoint {
                task_id: "t-100".into(),
                revision: 0,
                goal_text: "Export Q4 YouTube metrics into Sheets".into(),
                completed_commands: vec!["click @e1".into(), "text \"Q4\"".into()],
                pending_commands: vec!["hotkey primary+s".into()],
                bound_app: Some("Safari".into()),
                updated_at_ms: 12_345,
            })
            .unwrap();
        assert_eq!(rev, 1);

        let recovered = store.load_checkpoint("t-100").unwrap().unwrap();
        assert_eq!(recovered.revision, 1);
        assert_eq!(recovered.completed_commands.len(), 2);
        assert_eq!(recovered.pending_commands, vec!["hotkey primary+s"]);

        let pending = store.unaccepted_outbox().unwrap();
        assert_eq!(pending.len(), 1);
        store.mark_outbox_accepted("evt-1").unwrap();
        assert!(store.unaccepted_outbox().unwrap().is_empty());
    }
}

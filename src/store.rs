//! SQLite-backed persistence. No external queue — durability comes from
//! synchronous, ordered writes to a local SQLite database.
//!
//! Crash recovery is trivial by construction: a session is `seed` + the ordered
//! list of *accepted* commands. On restart we reload those and deterministically
//! rebuild the live engine, guaranteeing the recovered state hash equals the
//! pre-crash hash.

use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};

use crate::audit::{Snapshot, TrailEntry};
use crate::sim::{ApplyOutcome, Command};

/// Thread-safe SQLite store. A single connection guarded by a mutex keeps
/// writes serialised and ordering deterministic without an external queue.
pub struct Store {
    conn: Mutex<Connection>,
}

/// Everything needed to reconstruct a live session in memory.
pub struct SessionRecord {
    pub seed: u64,
    /// Accepted commands in acceptance (seq) order.
    pub accepted: Vec<Command>,
    /// The full audit trail (accepted and rejected) in arrival order.
    pub trail: Vec<TrailEntry>,
}

impl Store {
    /// Open (and migrate) a store at `path`. Use `":memory:"` for tests.
    pub fn open(path: &str) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        // WAL + synchronous=FULL: durable, crash-safe local writes.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS sessions (
                id         TEXT PRIMARY KEY,
                seed       INTEGER NOT NULL,
                created_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS commands (
                session_id TEXT NOT NULL,
                arrival    INTEGER NOT NULL, -- arrival order within session
                seq        INTEGER NOT NULL,
                at_ms      INTEGER NOT NULL,
                cmd_json   TEXT NOT NULL,
                accepted   INTEGER NOT NULL,
                outcome_json TEXT NOT NULL,
                post_hash  TEXT NOT NULL,
                PRIMARY KEY (session_id, arrival)
            );
            CREATE TABLE IF NOT EXISTS snapshots (
                session_id TEXT NOT NULL,
                after_seq  INTEGER NOT NULL,
                state_json TEXT NOT NULL,
                state_hash TEXT NOT NULL,
                PRIMARY KEY (session_id, after_seq)
            );
            "#,
        )?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Persist a new session.
    pub fn create_session(&self, id: &str, seed: u64, created_ms: i64) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO sessions (id, seed, created_ms) VALUES (?1, ?2, ?3)",
            params![id, seed as i64, created_ms],
        )?;
        Ok(())
    }

    /// Fetch a session's seed.
    pub fn session_seed(&self, id: &str) -> rusqlite::Result<Option<u64>> {
        let conn = self.conn.lock().unwrap();
        let seed: Option<i64> = conn
            .query_row(
                "SELECT seed FROM sessions WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(seed.map(|s| s as u64))
    }

    /// Append one processed command (accepted or rejected) to the durable log.
    pub fn append_command(
        &self,
        session_id: &str,
        arrival: i64,
        cmd: &Command,
        outcome: &ApplyOutcome,
        post_hash: &str,
    ) -> rusqlite::Result<()> {
        let accepted = matches!(outcome, ApplyOutcome::Accepted { .. }) as i64;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO commands
                (session_id, arrival, seq, at_ms, cmd_json, accepted, outcome_json, post_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                session_id,
                arrival,
                cmd.seq as i64,
                cmd.at_ms as i64,
                serde_json::to_string(cmd).unwrap(),
                accepted,
                serde_json::to_string(outcome).unwrap(),
                post_hash,
            ],
        )?;
        Ok(())
    }

    /// Number of commands already recorded for a session (== next arrival idx).
    pub fn command_count(&self, session_id: &str) -> rusqlite::Result<i64> {
        let conn = self.conn.lock().unwrap();
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM commands WHERE session_id = ?1",
            params![session_id],
            |r| r.get(0),
        )?;
        Ok(n)
    }

    /// Persist a snapshot.
    pub fn save_snapshot(&self, session_id: &str, snap: &Snapshot) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO snapshots (session_id, after_seq, state_json, state_hash)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                session_id,
                snap.after_seq as i64,
                serde_json::to_string(&snap.state).unwrap(),
                snap.state_hash,
            ],
        )?;
        Ok(())
    }

    /// Load a specific snapshot by `after_seq`.
    pub fn load_snapshot(
        &self,
        session_id: &str,
        after_seq: u64,
    ) -> rusqlite::Result<Option<Snapshot>> {
        let conn = self.conn.lock().unwrap();
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT state_json, state_hash FROM snapshots
                 WHERE session_id = ?1 AND after_seq = ?2",
                params![session_id, after_seq as i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(state_json, state_hash)| {
            let mut state: crate::sim::SimState = serde_json::from_str(&state_json).unwrap();
            state.rehydrate();
            Snapshot {
                after_seq,
                state,
                state_hash,
            }
        }))
    }

    /// List available snapshot seqs for a session, ascending.
    pub fn list_snapshots(&self, session_id: &str) -> rusqlite::Result<Vec<u64>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT after_seq FROM snapshots WHERE session_id = ?1 ORDER BY after_seq ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |r| r.get::<_, i64>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r? as u64);
        }
        Ok(out)
    }

    /// Reload everything needed to rebuild a live session (crash recovery).
    pub fn load_session(&self, session_id: &str) -> rusqlite::Result<Option<SessionRecord>> {
        let seed = match self.session_seed(session_id)? {
            Some(s) => s,
            None => return Ok(None),
        };
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT cmd_json, outcome_json, post_hash, accepted
             FROM commands WHERE session_id = ?1 ORDER BY arrival ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;

        let mut accepted = Vec::new();
        let mut trail = Vec::new();
        for row in rows {
            let (cmd_json, outcome_json, post_hash, is_accepted) = row?;
            let command: Command = serde_json::from_str(&cmd_json).unwrap();
            let outcome: ApplyOutcome = serde_json::from_str(&outcome_json).unwrap();
            if is_accepted != 0 {
                accepted.push(command);
            }
            trail.push(TrailEntry {
                command,
                outcome,
                post_hash,
            });
        }
        Ok(Some(SessionRecord {
            seed,
            accepted,
            trail,
        }))
    }
}

//! SQLite-backed persistence. No external queue — durability comes from
//! synchronous, ordered writes to a local SQLite database.
//!
//! Crash recovery is trivial by construction: a session is `seed` + the ordered
//! list of *raw* arrival commands. On restart we reload those and
//! deterministically replay them to rebuild the live engine, guaranteeing the
//! recovered state hash equals the pre-crash hash.
//!
//! Tamper evidence: alongside the raw command log we maintain, at the session
//! level, a committed rolling **hash chain** and a **command total**. Those two
//! values are the audit anchor — the full-session verifier re-derives every
//! accepted/outcome/post-hash from the raw commands and cross-checks them, then
//! confirms the recomputed chain and length match the committed anchor. That
//! catches accepted-flag tampering, command-content edits and tail truncation
//! even though the per-row derived columns themselves are never trusted.

use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};

use crate::audit::{self, ClaimedEntry, Snapshot};
use crate::sim::{ApplyOutcome, Command, Engine};

/// Thread-safe SQLite store. A single connection guarded by a mutex keeps
/// writes serialised and ordering deterministic without an external queue.
pub struct Store {
    conn: Mutex<Connection>,
}

/// Everything needed to reconstruct or audit a session.
pub struct SessionRecord {
    pub seed: u64,
    /// Committed rolling chain hash (the tamper-evidence anchor).
    pub head_chain: String,
    /// Committed number of arrival records (detects tail truncation).
    pub command_total: i64,
    /// Raw commands in arrival order, exactly as submitted (never trusted for
    /// their derived effect, only replayed).
    pub arrivals: Vec<Command>,
    /// The per-row derived values the DB *claims* (untrusted).
    pub claimed: Vec<ClaimedEntry>,
}

impl Store {
    /// Open (and migrate) a store at `path`. Use `":memory:"` for tests.
    ///
    /// Migration is idempotent and transactional: a legacy `sessions` table
    /// that predates the `head_chain` / `command_total` columns is upgraded in
    /// place, and the trustworthy anchor for every existing session is
    /// **recomputed** from its `seed` and arrival-ordered raw commands rather
    /// than filled with an unverifiable default.
    pub fn open(path: &str) -> rusqlite::Result<Self> {
        let mut conn = Connection::open(path)?;
        // WAL + synchronous=FULL: durable, crash-safe local writes.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS sessions (
                id            TEXT PRIMARY KEY,
                seed          INTEGER NOT NULL,
                created_ms    INTEGER NOT NULL,
                head_chain    TEXT NOT NULL DEFAULT '',
                command_total INTEGER NOT NULL DEFAULT 0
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
        // `CREATE TABLE IF NOT EXISTS` above is a no-op when `sessions` already
        // exists, so a pre-existing legacy table keeps its old (narrower) shape.
        // Detect and repair that here.
        Self::migrate_session_anchor_columns(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Idempotently add the `head_chain` / `command_total` columns to a legacy
    /// `sessions` table and backfill a verifiable anchor for existing rows.
    ///
    /// Runs entirely inside a single transaction so an interrupted upgrade
    /// leaves the database untouched. On an up-to-date (or freshly created)
    /// database both columns already exist and this is a cheap no-op, which is
    /// what makes repeated opens / repeated migrations safe.
    fn migrate_session_anchor_columns(conn: &mut Connection) -> rusqlite::Result<()> {
        // Which anchor columns does `sessions` currently have?
        let (mut have_head, mut have_total) = (false, false);
        {
            let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
            // table_info columns: cid, name, type, notnull, dflt_value, pk.
            let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
            for r in rows {
                match r?.as_str() {
                    "head_chain" => have_head = true,
                    "command_total" => have_total = true,
                    _ => {}
                }
            }
        }
        if have_head && have_total {
            return Ok(()); // Already migrated (or fresh schema): nothing to do.
        }

        let tx = conn.transaction()?;
        if !have_head {
            tx.execute(
                "ALTER TABLE sessions ADD COLUMN head_chain TEXT NOT NULL DEFAULT ''",
                [],
            )?;
        }
        if !have_total {
            tx.execute(
                "ALTER TABLE sessions ADD COLUMN command_total INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }

        // Backfill: recompute the trustworthy anchor for every existing session
        // from its seed + arrival-ordered raw commands (never trusting stored
        // derived columns or a default). We replay the raw commands to obtain
        // the honest accepted/outcome/post_hash, and chain over the *stored*
        // `cmd_json` bytes so the committed head lines up exactly with what
        // `verify_session` recomputes from the stored rows of an honest log.
        let sessions: Vec<(String, i64)> = {
            let mut stmt = tx.prepare("SELECT id, seed FROM sessions")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            let mut v = Vec::new();
            for r in rows {
                v.push(r?);
            }
            v
        };
        for (id, seed) in sessions {
            // Stored raw command rows, in arrival order — the trusted input.
            let raw_rows: Vec<(i64, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT arrival, cmd_json FROM commands
                     WHERE session_id = ?1 ORDER BY arrival ASC",
                )?;
                let rows =
                    stmt.query_map(params![id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
                let mut v = Vec::new();
                for r in rows {
                    v.push(r?);
                }
                v
            };

            let mut engine = Engine::new(seed as u64);
            let mut head = audit::chain_genesis(seed as u64);
            for (arrival, cmd_json) in &raw_rows {
                let cmd: Command = serde_json::from_str(cmd_json).unwrap();
                let outcome = engine.apply(&cmd);
                let post_hash = engine.state.state_hash();
                let accepted = matches!(outcome, ApplyOutcome::Accepted { .. });
                let outcome_json = serde_json::to_string(&outcome).unwrap();
                head = audit::chain_step(
                    &head,
                    *arrival,
                    cmd_json,
                    accepted,
                    &outcome_json,
                    &post_hash,
                );
            }
            tx.execute(
                "UPDATE sessions SET head_chain = ?1, command_total = ?2 WHERE id = ?3",
                params![head, raw_rows.len() as i64, id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The largest numeric ordinal among existing `s%08d` session ids, or 0 if
    /// none. Used to seed a restart-safe id counter so freshly generated ids
    /// never collide with records already in SQLite.
    pub fn max_session_ordinal(&self) -> rusqlite::Result<u64> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id FROM sessions")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut max = 0u64;
        for r in rows {
            let id = r?;
            if let Some(n) = id.strip_prefix('s').and_then(|d| d.parse::<u64>().ok()) {
                max = max.max(n);
            }
        }
        Ok(max)
    }

    /// Persist a new session. Fails (UNIQUE violation) if `id` already exists,
    /// which the caller uses to detect and skip collisions.
    pub fn create_session(&self, id: &str, seed: u64, created_ms: i64) -> rusqlite::Result<()> {
        let conn = self.conn.lock().unwrap();
        // The genesis chain commits the seed so an empty session already has a
        // non-trivial, seed-bound anchor.
        let genesis = audit::chain_genesis(seed);
        conn.execute(
            "INSERT INTO sessions (id, seed, created_ms, head_chain, command_total)
             VALUES (?1, ?2, ?3, ?4, 0)",
            params![id, seed as i64, created_ms, genesis],
        )?;
        Ok(())
    }

    /// Whether a session id already exists.
    pub fn session_exists(&self, id: &str) -> rusqlite::Result<bool> {
        let conn = self.conn.lock().unwrap();
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sessions WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )?;
        Ok(n > 0)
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

    /// Append one processed command (accepted or rejected) to the durable log
    /// and advance the committed hash chain / command total atomically.
    pub fn append_command(
        &self,
        session_id: &str,
        arrival: i64,
        cmd: &Command,
        outcome: &ApplyOutcome,
        post_hash: &str,
    ) -> rusqlite::Result<()> {
        let accepted = matches!(outcome, ApplyOutcome::Accepted { .. });
        let cmd_json = serde_json::to_string(cmd).unwrap();
        let outcome_json = serde_json::to_string(outcome).unwrap();

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        // Read current committed chain head.
        let prev: String = tx.query_row(
            "SELECT head_chain FROM sessions WHERE id = ?1",
            params![session_id],
            |r| r.get(0),
        )?;
        let next = audit::chain_step(&prev, arrival, &cmd_json, accepted, &outcome_json, post_hash);
        tx.execute(
            "INSERT INTO commands
                (session_id, arrival, seq, at_ms, cmd_json, accepted, outcome_json, post_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                session_id,
                arrival,
                cmd.seq as i64,
                cmd.at_ms as i64,
                cmd_json,
                accepted as i64,
                outcome_json,
                post_hash,
            ],
        )?;
        tx.execute(
            "UPDATE sessions SET head_chain = ?1, command_total = command_total + 1
             WHERE id = ?2",
            params![next, session_id],
        )?;
        tx.commit()?;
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

    /// Reload everything needed to rebuild or audit a session.
    pub fn load_session(&self, session_id: &str) -> rusqlite::Result<Option<SessionRecord>> {
        let conn = self.conn.lock().unwrap();
        let head: Option<(i64, String, i64)> = conn
            .query_row(
                "SELECT seed, head_chain, command_total FROM sessions WHERE id = ?1",
                params![session_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (seed, head_chain, command_total) = match head {
            Some(h) => h,
            None => return Ok(None),
        };

        let mut stmt = conn.prepare(
            "SELECT arrival, cmd_json, outcome_json, post_hash, accepted
             FROM commands WHERE session_id = ?1 ORDER BY arrival ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?;

        let mut arrivals = Vec::new();
        let mut claimed = Vec::new();
        for row in rows {
            let (arrival, cmd_json, outcome_json, post_hash, is_accepted) = row?;
            let command: Command = serde_json::from_str(&cmd_json).unwrap();
            let outcome: ApplyOutcome = serde_json::from_str(&outcome_json).unwrap();
            arrivals.push(command);
            claimed.push(ClaimedEntry {
                arrival,
                command,
                cmd_json,
                accepted: is_accepted != 0,
                outcome,
                outcome_json,
                post_hash,
            });
        }
        Ok(Some(SessionRecord {
            seed: seed as u64,
            head_chain,
            command_total,
            arrivals,
            claimed,
        }))
    }
}

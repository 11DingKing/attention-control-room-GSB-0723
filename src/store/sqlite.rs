use crate::config::Config;
use crate::error::AppResult;
use crate::simulation::hash::{chain_hash_with_seq, hash_bytes, GENESIS_HASH};
use crate::simulation::snapshot::Snapshot;
use crate::simulation::types::*;
use rusqlite::{params, Connection, OptionalExtension};
use std::sync::Mutex;

pub struct Store {
    conn: Mutex<Connection>,
    config: Config,
}

#[derive(Clone, Debug)]
pub struct SessionRecord {
    pub id: String,
    pub seed: [u8; 32],
    pub created_at: u64,
    pub duration_ms: u64,
    pub status: String,
    pub final_score: Option<i32>,
    pub final_state_hash: Option<String>,
    pub checksum: Option<String>,
}

impl Store {
    pub fn new(path: &str, config: &Config) -> AppResult<Self> {
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;")?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            config: config.clone(),
        })
    }

    pub fn new_in_memory(config: &Config) -> AppResult<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA foreign_keys=ON;")?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            config: config.clone(),
        })
    }

    fn init_schema(conn: &Connection) -> AppResult<()> {
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                seed BLOB NOT NULL,
                created_at INTEGER NOT NULL,
                duration_ms INTEGER NOT NULL,
                status TEXT NOT NULL,
                final_score INTEGER,
                final_state_hash TEXT,
                checksum TEXT
            );

            CREATE TABLE IF NOT EXISTS commands (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                logical_clock INTEGER NOT NULL,
                command_type TEXT NOT NULL,
                payload TEXT NOT NULL,
                accepted INTEGER NOT NULL,
                rejection_reason TEXT,
                state_hash_before TEXT,
                state_hash_after TEXT,
                recorded_at INTEGER NOT NULL,
                FOREIGN KEY (session_id) REFERENCES sessions(id)
            );
            CREATE INDEX IF NOT EXISTS idx_commands_session_seq
                ON commands(session_id, seq);

            CREATE TABLE IF NOT EXISTS events (
                id INTEGER NOT NULL,
                session_id TEXT NOT NULL,
                stim_type TEXT NOT NULL,
                appears_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL,
                status TEXT NOT NULL,
                data TEXT NOT NULL,
                scroll_press_ms INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (session_id, id),
                FOREIGN KEY (session_id) REFERENCES sessions(id)
            );

            CREATE TABLE IF NOT EXISTS snapshots (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                logical_clock INTEGER NOT NULL,
                state BLOB NOT NULL,
                state_hash TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                FOREIGN KEY (session_id) REFERENCES sessions(id)
            );

            CREATE TABLE IF NOT EXISTS hash_chain (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                kind TEXT NOT NULL,
                ref_id TEXT,
                entry_hash TEXT NOT NULL,
                chain_hash TEXT NOT NULL,
                prev_hash TEXT NOT NULL,
                FOREIGN KEY (session_id) REFERENCES sessions(id)
            );
            CREATE UNIQUE INDEX IF NOT EXISTS idx_hashchain_session_seq
                ON hash_chain(session_id, seq);

            CREATE TABLE IF NOT EXISTS wal_checkpoints (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                last_command_seq INTEGER NOT NULL,
                state_hash TEXT NOT NULL,
                checkpoint_at INTEGER NOT NULL
            );
            "#,
        )?;
        Ok(())
    }

    pub fn create_session(
        &self,
        id: &str,
        seed: [u8; 32],
        duration_ms: u64,
        created_at: u64,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO sessions (id, seed, created_at, duration_ms, status) VALUES (?1, ?2, ?3, ?4, 'running')",
            params![id, seed.to_vec(), created_at, duration_ms],
        )?;

        let genesis_entry_hash = hash_bytes(b"genesis");
        let chain = chain_hash_with_seq(GENESIS_HASH, 0, &genesis_entry_hash);
        conn.execute(
            "INSERT INTO hash_chain (session_id, seq, kind, ref_id, entry_hash, chain_hash, prev_hash) VALUES (?1, 0, 'genesis', NULL, ?2, ?3, ?4)",
            params![id, genesis_entry_hash, chain, GENESIS_HASH],
        )?;
        Ok(())
    }

    pub fn get_session(&self, id: &str) -> AppResult<Option<SessionRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, seed, created_at, duration_ms, status, final_score, final_state_hash, checksum FROM sessions WHERE id = ?1",
        )?;
        let rec = stmt
            .query_row(params![id], |row| {
                let seed_blob: Vec<u8> = row.get(1)?;
                let mut seed = [0u8; 32];
                if seed_blob.len() == 32 {
                    seed.copy_from_slice(&seed_blob);
                }
                Ok(SessionRecord {
                    id: row.get(0)?,
                    seed,
                    created_at: row.get(2)?,
                    duration_ms: row.get(3)?,
                    status: row.get(4)?,
                    final_score: row.get(5)?,
                    final_state_hash: row.get(6)?,
                    checksum: row.get(7)?,
                })
            })
            .optional()?;
        Ok(rec)
    }

    pub fn record_command(
        &self,
        session_id: &str,
        env: &CommandEnvelope,
        accepted: bool,
        rejection_reason: Option<&RejectionReason>,
        hash_before: &str,
        hash_after: &str,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        let payload = serde_json::to_string(&env.command)?;
        let reason_str = rejection_reason.map(|r| r.to_string());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        conn.execute(
            "INSERT INTO commands (session_id, seq, logical_clock, command_type, payload, accepted, rejection_reason, state_hash_before, state_hash_after, recorded_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                session_id,
                env.seq,
                env.logical_clock,
                env.command.type_name(),
                payload,
                accepted as i32,
                reason_str,
                hash_before,
                hash_after,
                now
            ],
        )?;

        if accepted {
            let entry_bytes = serde_json::to_vec(&(
                env.seq,
                env.logical_clock,
                env.command.type_name(),
                &payload,
            ))?;
            let entry_hash = hash_bytes(&entry_bytes);
            let prev: String = conn.query_row(
                "SELECT chain_hash FROM hash_chain WHERE session_id = ?1 ORDER BY id DESC LIMIT 1",
                params![session_id],
                |row| row.get(0),
            )?;
            let chain_seq = env.seq + 1;
            let chain = chain_hash_with_seq(&prev, chain_seq, &entry_hash);
            conn.execute(
                "INSERT INTO hash_chain (session_id, seq, kind, ref_id, entry_hash, chain_hash, prev_hash) VALUES (?1, ?2, 'command', ?3, ?4, ?5, ?6)",
                params![session_id, chain_seq, env.seq.to_string(), entry_hash, chain, prev],
            )?;
        }
        Ok(())
    }

    pub fn record_events(&self, session_id: &str, events: &[StimulusEvent]) -> AppResult<()> {
        if events.is_empty() {
            return Ok(());
        }
        let conn = self.conn.lock().unwrap();
        for ev in events {
            let data_json = serde_json::to_string(&ev.data)?;
            let status_json = serde_json::to_string(&ev.status)?;
            conn.execute(
                "INSERT OR REPLACE INTO events (id, session_id, stim_type, appears_at, expires_at, status, data, scroll_press_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    ev.id,
                    session_id,
                    ev.stim_type.to_string(),
                    ev.appears_at,
                    ev.expires_at,
                    status_json,
                    data_json,
                    ev.scroll_press_accumulated_ms
                ],
            )?;

            let entry_bytes = serde_json::to_vec(ev)?;
            let entry_hash = hash_bytes(&entry_bytes);
            let prev: String = conn.query_row(
                "SELECT chain_hash FROM hash_chain WHERE session_id = ?1 ORDER BY id DESC LIMIT 1",
                params![session_id],
                |row| row.get(0),
            )?;
            let seq = (ev.id as u64).wrapping_add(1_000_000);
            let chain = chain_hash_with_seq(&prev, seq, &entry_hash);
            conn.execute(
                "INSERT OR REPLACE INTO hash_chain (session_id, seq, kind, ref_id, entry_hash, chain_hash, prev_hash) VALUES (?1, ?2, 'event', ?3, ?4, ?5, ?6)",
                params![session_id, seq, ev.id.to_string(), entry_hash, chain, prev],
            )?;
        }
        Ok(())
    }

    pub fn update_event_statuses(
        &self,
        session_id: &str,
        events: &[StimulusEvent],
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        for ev in events {
            let status_json = serde_json::to_string(&ev.status)?;
            conn.execute(
                "UPDATE events SET status = ?1, scroll_press_ms = ?2 WHERE session_id = ?3 AND id = ?4",
                params![status_json, ev.scroll_press_accumulated_ms, session_id, ev.id],
            )?;
        }
        Ok(())
    }

    pub fn save_snapshot(&self, snap: &Snapshot) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO snapshots (id, session_id, seq, logical_clock, state, state_hash, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                snap.id,
                snap.session_id,
                snap.seq,
                snap.logical_clock,
                snap.state_bytes,
                snap.state_hash,
                snap.created_at_unix_ms
            ],
        )?;
        Ok(())
    }

    pub fn load_snapshot(&self, snap_id: &str) -> AppResult<Option<Snapshot>> {
        let conn = self.conn.lock().unwrap();
        let result = conn
            .query_row(
                "SELECT id, session_id, seq, logical_clock, state, state_hash, created_at FROM snapshots WHERE id = ?1",
                params![snap_id],
                |row| {
                    Ok(Snapshot {
                        id: row.get(0)?,
                        session_id: row.get(1)?,
                        seq: row.get(2)?,
                        logical_clock: row.get(3)?,
                        state_bytes: row.get(4)?,
                        state_hash: row.get(5)?,
                        created_at_unix_ms: row.get(6)?,
                    })
                },
            )
            .optional()?;
        Ok(result)
    }

    pub fn latest_snapshot(&self, session_id: &str) -> AppResult<Option<Snapshot>> {
        let conn = self.conn.lock().unwrap();
        let result = conn
            .query_row(
                "SELECT id, session_id, seq, logical_clock, state, state_hash, created_at FROM snapshots WHERE session_id = ?1 ORDER BY seq DESC LIMIT 1",
                params![session_id],
                |row| {
                    Ok(Snapshot {
                        id: row.get(0)?,
                        session_id: row.get(1)?,
                        seq: row.get(2)?,
                        logical_clock: row.get(3)?,
                        state_bytes: row.get(4)?,
                        state_hash: row.get(5)?,
                        created_at_unix_ms: row.get(6)?,
                    })
                },
            )
            .optional()?;
        Ok(result)
    }

    pub fn list_snapshots(&self, session_id: &str) -> AppResult<Vec<Snapshot>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, seq, logical_clock, state, state_hash, created_at FROM snapshots WHERE session_id = ?1 ORDER BY seq ASC",
        )?;
        let snaps = stmt
            .query_map(params![session_id], |row| {
                Ok(Snapshot {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    seq: row.get(2)?,
                    logical_clock: row.get(3)?,
                    state_bytes: row.get(4)?,
                    state_hash: row.get(5)?,
                    created_at_unix_ms: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(snaps)
    }

    pub fn load_commands_after(
        &self,
        session_id: &str,
        after_seq: u64,
    ) -> AppResult<Vec<CommandEnvelope>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT seq, logical_clock, payload FROM commands WHERE session_id = ?1 AND accepted = 1 AND seq >= ?2 ORDER BY seq ASC",
        )?;
        let cmds = stmt
            .query_map(params![session_id, after_seq], |row| {
                let seq: u64 = row.get(0)?;
                let lc: u64 = row.get(1)?;
                let payload: String = row.get(2)?;
                let command: Command = serde_json::from_str(&payload)
                    .map_err(|e| rusqlite::Error::FromSqlConversionFailure(
                        3,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    ))?;
                Ok(CommandEnvelope {
                    seq,
                    logical_clock: lc,
                    command,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(cmds)
    }

    pub fn load_all_commands(&self, session_id: &str) -> AppResult<Vec<CommandEnvelope>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT seq, logical_clock, payload FROM commands WHERE session_id = ?1 AND accepted = 1 ORDER BY seq ASC",
        )?;
        let cmds = stmt
            .query_map(params![session_id], |row| {
                let seq: u64 = row.get(0)?;
                let lc: u64 = row.get(1)?;
                let payload: String = row.get(2)?;
                let command: Command = serde_json::from_str(&payload)
                    .map_err(|e| rusqlite::Error::FromSqlConversionFailure(
                        2,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    ))?;
                Ok(CommandEnvelope { seq, logical_clock: lc, command })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(cmds)
    }

    pub fn load_events(&self, session_id: &str) -> AppResult<Vec<StimulusEvent>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, stim_type, appears_at, expires_at, status, data, scroll_press_ms FROM events WHERE session_id = ?1 ORDER BY id ASC",
        )?;
        let events = stmt
            .query_map(params![session_id], |row| {
                let id: u64 = row.get(0)?;
                let stype: String = row.get(1)?;
                let appears_at: u64 = row.get(2)?;
                let expires_at: u64 = row.get(3)?;
                let status_str: String = row.get(4)?;
                let data_str: String = row.get(5)?;
                let scroll_press_ms: u64 = row.get(6)?;
                let stim_type = match stype.as_str() {
                    "target" => StimulusType::Target,
                    "decoy" => StimulusType::Decoy,
                    "infinite_scroll" => StimulusType::InfiniteScroll,
                    _ => StimulusType::Neutral,
                };
                let data: StimulusData = serde_json::from_str(&data_str).unwrap_or(StimulusData::Neutral);
                let status: StimulusStatus = serde_json::from_str(&status_str).unwrap_or(StimulusStatus::Active);
                Ok(StimulusEvent {
                    id,
                    stim_type,
                    data,
                    appears_at,
                    expires_at,
                    status,
                    scroll_press_accumulated_ms: scroll_press_ms,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(events)
    }

    pub fn finalize_session(
        &self,
        session_id: &str,
        final_score: i32,
        final_state_hash: &str,
        checksum: &str,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sessions SET status = 'completed', final_score = ?1, final_state_hash = ?2, checksum = ?3 WHERE id = ?4",
            params![final_score, final_state_hash, checksum, session_id],
        )?;
        Ok(())
    }

    pub fn get_hash_chain(&self, session_id: &str) -> AppResult<Vec<(u64, String, String, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT seq, kind, entry_hash, chain_hash FROM hash_chain WHERE session_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map(params![session_id], |row| {
                Ok((
                    row.get::<_, u64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn latest_checksum(&self, session_id: &str) -> AppResult<Option<String>> {
        let conn = self.conn.lock().unwrap();
        let result: Option<String> = conn
            .query_row(
                "SELECT chain_hash FROM hash_chain WHERE session_id = ?1 ORDER BY id DESC LIMIT 1",
                params![session_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(result)
    }

    pub fn checkpoint(
        &self,
        session_id: &str,
        last_command_seq: u64,
        state_hash: &str,
    ) -> AppResult<()> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO wal_checkpoints (session_id, last_command_seq, state_hash, checkpoint_at) VALUES (?1, ?2, ?3, ?4)",
            params![session_id, last_command_seq, state_hash, now],
        )?;
        Ok(())
    }

    pub fn latest_checkpoint(&self, session_id: &str) -> AppResult<Option<(u64, String)>> {
        let conn = self.conn.lock().unwrap();
        let result = conn
            .query_row(
                "SELECT last_command_seq, state_hash FROM wal_checkpoints WHERE session_id = ?1 ORDER BY id DESC LIMIT 1",
                params![session_id],
                |row| Ok((row.get::<_, u64>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        Ok(result)
    }

    pub fn recover_state(
        &self,
        session_id: &str,
    ) -> AppResult<Option<(State, u64)>> {
        let session = match self.get_session(session_id)? {
            Some(s) => s,
            None => return Ok(None),
        };

        if let Some(snap) = self.latest_snapshot(session_id)? {
            if let Ok(state) = crate::simulation::snapshot::restore_snapshot(&snap) {
                let after = self.load_commands_after(session_id, snap.seq)?;
                let mut state = state;
                for env in after {
                    crate::simulation::engine::process_command(
                        &mut state,
                        env,
                        &self.config,
                    );
                }
                let next_seq = state.next_seq;
                return Ok(Some((state, next_seq)));
            }
        }

        let commands = self.load_all_commands(session_id)?;
        let mut state = crate::simulation::engine::initial_state_at(
            session_id.to_string(),
            session.seed,
            &self.config,
            session.created_at,
        );
        for env in commands {
            crate::simulation::engine::process_command(&mut state, env, &self.config);
        }
        let next_seq = state.next_seq;
        Ok(Some((state, next_seq)))
    }

    pub fn config(&self) -> &Config {
        &self.config
    }
}

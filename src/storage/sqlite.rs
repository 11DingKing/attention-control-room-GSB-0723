use rusqlite::{params, Connection, OptionalExtension};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct GameRecord {
    pub id: String,
    pub seed: u64,
    pub final_state_hash: Option<String>,
    pub final_score: Option<i32>,
    pub status: String,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct SnapshotRecord {
    pub id: i64,
    pub game_id: String,
    pub snapshot_json: String,
    pub state_hash: String,
    pub command_sequence: u64,
    pub created_at: String,
}

#[derive(Clone)]
pub struct Storage {
    conn: Arc<Mutex<Connection>>,
}

impl Storage {
    pub fn new(path: &str) -> Result<Self, rusqlite::Error> {
        let conn = Connection::open(path)?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn new_in_memory() -> Result<Self, rusqlite::Error> {
        let conn = Connection::open_in_memory()?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn init_schema(conn: &Connection) -> Result<(), rusqlite::Error> {
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS games (
                id TEXT PRIMARY KEY,
                seed INTEGER NOT NULL,
                final_state_hash TEXT,
                final_score INTEGER,
                status TEXT NOT NULL DEFAULT 'running',
                created_at TEXT NOT NULL DEFAULT (datetime('now')),
                initial_state_json TEXT NOT NULL,
                command_log_json TEXT NOT NULL DEFAULT '[]'
            );

            CREATE TABLE IF NOT EXISTS snapshots (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                game_id TEXT NOT NULL,
                snapshot_json TEXT NOT NULL,
                state_hash TEXT NOT NULL,
                command_sequence INTEGER NOT NULL,
                created_at TEXT NOT NULL DEFAULT (datetime('now')),
                FOREIGN KEY (game_id) REFERENCES games(id)
            );

            CREATE TABLE IF NOT EXISTS commands (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                game_id TEXT NOT NULL,
                sequence INTEGER NOT NULL,
                command_json TEXT NOT NULL,
                result_json TEXT NOT NULL,
                state_hash_after TEXT NOT NULL,
                sim_tick_after INTEGER NOT NULL,
                created_at TEXT NOT NULL DEFAULT (datetime('now')),
                FOREIGN KEY (game_id) REFERENCES games(id)
            );

            CREATE INDEX IF NOT EXISTS idx_commands_game_seq ON commands(game_id, sequence);
            CREATE INDEX IF NOT EXISTS idx_snapshots_game ON snapshots(game_id);
            "#,
        )?;
        Ok(())
    }

    pub fn create_game(&self, game_id: &str, seed: u64, initial_state_json: &str) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO games (id, seed, initial_state_json, command_log_json) VALUES (?1, ?2, ?3, '[]')",
            params![game_id, seed as i64, initial_state_json],
        )?;
        Ok(())
    }

    pub fn get_game(&self, game_id: &str) -> Result<Option<GameRecord>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, seed, final_state_hash, final_score, status, created_at FROM games WHERE id = ?1",
            params![game_id],
            |row| {
                Ok(GameRecord {
                    id: row.get(0)?,
                    seed: row.get::<_, i64>(1)? as u64,
                    final_state_hash: row.get(2)?,
                    final_score: row.get::<_, Option<i64>>(3)?.map(|v| v as i32),
                    status: row.get(4)?,
                    created_at: row.get(5)?,
                })
            },
        )
        .optional()
    }

    pub fn get_initial_state_json(&self, game_id: &str) -> Result<Option<String>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT initial_state_json FROM games WHERE id = ?1",
            params![game_id],
            |row| row.get(0),
        )
        .optional()
    }

    pub fn save_command(
        &self,
        game_id: &str,
        sequence: u64,
        command_json: &str,
        result_json: &str,
        state_hash_after: &str,
        sim_tick_after: u64,
    ) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO commands (game_id, sequence, command_json, result_json, state_hash_after, sim_tick_after) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                game_id,
                sequence as i64,
                command_json,
                result_json,
                state_hash_after,
                sim_tick_after as i64
            ],
        )?;
        Ok(())
    }

    pub fn get_commands(&self, game_id: &str) -> Result<Vec<(u64, String, String, String, u64)>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT sequence, command_json, result_json, state_hash_after, sim_tick_after FROM commands WHERE game_id = ?1 ORDER BY sequence",
        )?;
        let rows = stmt.query_map(params![game_id], |row| {
            Ok((
                row.get::<_, i64>(0)? as u64,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)? as u64,
            ))
        })?;
        let mut result = Vec::new();
        for row in rows {
            result.push(row?);
        }
        Ok(result)
    }

    pub fn save_snapshot(
        &self,
        game_id: &str,
        snapshot_json: &str,
        state_hash: &str,
        command_sequence: u64,
    ) -> Result<i64, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO snapshots (game_id, snapshot_json, state_hash, command_sequence) VALUES (?1, ?2, ?3, ?4)",
            params![game_id, snapshot_json, state_hash, command_sequence as i64],
        )?;
        let id = conn.last_insert_rowid();
        Ok(id)
    }

    pub fn get_latest_snapshot(&self, game_id: &str) -> Result<Option<SnapshotRecord>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, game_id, snapshot_json, state_hash, command_sequence, created_at FROM snapshots WHERE game_id = ?1 ORDER BY command_sequence DESC LIMIT 1",
            params![game_id],
            |row| {
                Ok(SnapshotRecord {
                    id: row.get(0)?,
                    game_id: row.get(1)?,
                    snapshot_json: row.get(2)?,
                    state_hash: row.get(3)?,
                    command_sequence: row.get::<_, i64>(4)? as u64,
                    created_at: row.get(5)?,
                })
            },
        )
        .optional()
    }

    pub fn get_snapshot_by_id(&self, snap_id: i64) -> Result<Option<SnapshotRecord>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, game_id, snapshot_json, state_hash, command_sequence, created_at FROM snapshots WHERE id = ?1",
            params![snap_id],
            |row| {
                Ok(SnapshotRecord {
                    id: row.get(0)?,
                    game_id: row.get(1)?,
                    snapshot_json: row.get(2)?,
                    state_hash: row.get(3)?,
                    command_sequence: row.get::<_, i64>(4)? as u64,
                    created_at: row.get(5)?,
                })
            },
        )
        .optional()
    }

    pub fn get_snapshot_by_sequence(&self, game_id: &str, seq: u64) -> Result<Option<SnapshotRecord>, rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, game_id, snapshot_json, state_hash, command_sequence, created_at FROM snapshots WHERE game_id = ?1 AND command_sequence = ?2",
            params![game_id, seq as i64],
            |row| {
                Ok(SnapshotRecord {
                    id: row.get(0)?,
                    game_id: row.get(1)?,
                    snapshot_json: row.get(2)?,
                    state_hash: row.get(3)?,
                    command_sequence: row.get::<_, i64>(4)? as u64,
                    created_at: row.get(5)?,
                })
            },
        )
        .optional()
    }

    pub fn finalize_game(
        &self,
        game_id: &str,
        final_hash: &str,
        final_score: i32,
    ) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE games SET final_state_hash = ?1, final_score = ?2, status = 'completed' WHERE id = ?3",
            params![final_hash, final_score as i64, game_id],
        )?;
        Ok(())
    }

    pub fn update_game_status(&self, game_id: &str, status: &str) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE games SET status = ?1 WHERE id = ?2",
            params![status, game_id],
        )?;
        Ok(())
    }

    pub fn conn_lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_storage_basic() {
        let storage = Storage::new_in_memory().unwrap();
        storage.create_game("test1", 42, "{}").unwrap();
        let game = storage.get_game("test1").unwrap().unwrap();
        assert_eq!(game.seed, 42);
        assert_eq!(game.status, "running");
    }

    #[test]
    fn test_snapshot_save_load() {
        let storage = Storage::new_in_memory().unwrap();
        storage.create_game("test1", 42, "{}").unwrap();
        storage.save_snapshot("test1", "{}", "hash123", 5).unwrap();
        let snap = storage.get_latest_snapshot("test1").unwrap().unwrap();
        assert_eq!(snap.state_hash, "hash123");
        assert_eq!(snap.command_sequence, 5);
    }

    #[test]
    fn test_commands() {
        let storage = Storage::new_in_memory().unwrap();
        storage.create_game("test1", 42, "{}").unwrap();
        storage.save_command("test1", 1, "{}", "{}", "hash1", 1000).unwrap();
        storage.save_command("test1", 2, "{}", "{}", "hash2", 2000).unwrap();
        let cmds = storage.get_commands("test1").unwrap();
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0].0, 1);
        assert_eq!(cmds[1].0, 2);
    }
}

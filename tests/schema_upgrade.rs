//! Schema-upgrade regression tests.
//!
//! These build a *legacy* database by hand — a `sessions` table that predates
//! the `head_chain` / `command_total` anchor columns — populate it with a
//! historical session and its raw command log, then open it with the current
//! [`Store`] and assert that:
//!   * the migration is applied (columns added, anchor recomputed from
//!     seed + raw commands, not a default),
//!   * recovery / replay reproduce the pre-upgrade state hash,
//!   * full-session verification passes and localises tampering,
//!   * appending new commands after the upgrade keeps working,
//!   * reopening the migrated database is a stable no-op,
//!   * fresh databases and repeated migrations are unaffected.

use attention_control_room::audit;
use attention_control_room::sim::{ApplyOutcome, Command, CommandKind, Engine};
use attention_control_room::store::Store;
use rusqlite::{params, Connection};

fn tmp_db(tag: &str) -> String {
    let p = std::env::temp_dir().join(format!(
        "acr_upgrade_{tag}_{}_{}.sqlite",
        std::process::id(),
        tag
    ));
    let s = p.to_str().unwrap().to_string();
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{s}{suffix}"));
    }
    s
}

/// A valid raw command stream for `seed`, including a duplicate seq (rejected).
fn stream(seed: u64) -> Vec<Command> {
    let engine = Engine::new(seed);
    let sched = engine.state.schedule();
    let s0 = sched.iter().find(|s| s.spawn_ms >= 500).copied().unwrap();
    let s1 = sched
        .iter()
        .find(|s| s.spawn_ms > s0.deadline_ms())
        .copied()
        .unwrap();
    let t0 = s0.spawn_ms + s0.ttl_ms / 2;
    let t1 = s1.spawn_ms + s1.ttl_ms / 2;
    vec![
        Command { seq: 1, at_ms: t0, kind: CommandKind::Classify(s0.id) },
        // Duplicate seq: rejected, must not pollute state.
        Command { seq: 1, at_ms: t0 + 1, kind: CommandKind::Classify(s0.id) },
        Command { seq: 2, at_ms: t1, kind: CommandKind::Wait(s1.id) },
        Command { seq: 3, at_ms: t1 + 100, kind: CommandKind::Pause },
        Command { seq: 4, at_ms: t1 + 2000, kind: CommandKind::Resume },
    ]
}

/// Build a legacy-schema database at `path` with one historical session whose
/// `sessions` table lacks the anchor columns. Returns the session's pre-upgrade
/// live state hash (computed independently by replaying the raw commands).
fn seed_legacy_db(path: &str, session_id: &str, seed: u64, cmds: &[Command]) -> String {
    let conn = Connection::open(path).unwrap();
    // Old schema: NO head_chain / command_total columns on `sessions`.
    conn.execute_batch(
        r#"
        CREATE TABLE sessions (
            id         TEXT PRIMARY KEY,
            seed       INTEGER NOT NULL,
            created_ms INTEGER NOT NULL
        );
        CREATE TABLE commands (
            session_id TEXT NOT NULL,
            arrival    INTEGER NOT NULL,
            seq        INTEGER NOT NULL,
            at_ms      INTEGER NOT NULL,
            cmd_json   TEXT NOT NULL,
            accepted   INTEGER NOT NULL,
            outcome_json TEXT NOT NULL,
            post_hash  TEXT NOT NULL,
            PRIMARY KEY (session_id, arrival)
        );
        CREATE TABLE snapshots (
            session_id TEXT NOT NULL,
            after_seq  INTEGER NOT NULL,
            state_json TEXT NOT NULL,
            state_hash TEXT NOT NULL,
            PRIMARY KEY (session_id, after_seq)
        );
        "#,
    )
    .unwrap();

    conn.execute(
        "INSERT INTO sessions (id, seed, created_ms) VALUES (?1, ?2, ?3)",
        params![session_id, seed as i64, 0i64],
    )
    .unwrap();

    // Replay to produce the historical derived columns exactly as the old
    // version would have written them.
    let mut engine = Engine::new(seed);
    for (i, cmd) in cmds.iter().enumerate() {
        let outcome = engine.apply(cmd);
        let post_hash = engine.state.state_hash();
        let accepted = matches!(outcome, ApplyOutcome::Accepted { .. });
        conn.execute(
            "INSERT INTO commands
                (session_id, arrival, seq, at_ms, cmd_json, accepted, outcome_json, post_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                session_id,
                i as i64,
                cmd.seq as i64,
                cmd.at_ms as i64,
                serde_json::to_string(cmd).unwrap(),
                accepted as i64,
                serde_json::to_string(&outcome).unwrap(),
                post_hash,
            ],
        )
        .unwrap();
    }
    engine.state.state_hash()
}

fn column_exists(path: &str, table: &str, column: &str) -> bool {
    let conn = Connection::open(path).unwrap();
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})")).unwrap();
    let rows = stmt.query_map([], |r| r.get::<_, String>(1)).unwrap();
    let found = rows.filter_map(|r| r.ok()).any(|name| name == column);
    found
}

#[test]
fn upgrades_legacy_db_and_recomputes_anchor() {
    let path = tmp_db("main");
    let seed = 4242u64;
    let cmds = stream(seed);

    // 1. Historical legacy database.
    let pre_hash = seed_legacy_db(&path, "s00000001", seed, &cmds);
    assert!(!column_exists(&path, "sessions", "head_chain"));
    assert!(!column_exists(&path, "sessions", "command_total"));

    // 2. Open with the current version: migration must run.
    let recovered_hash;
    {
        let store = Store::open(&path).unwrap();
        assert!(column_exists(&path, "sessions", "head_chain"));
        assert!(column_exists(&path, "sessions", "command_total"));

        let record = store.load_session("s00000001").unwrap().unwrap();
        assert_eq!(record.seed, seed);
        // command_total is the recomputed count (all 5 arrivals, incl. the
        // rejected duplicate), NOT a default 0.
        assert_eq!(record.command_total, 5);
        assert_ne!(record.head_chain, "");
        // The recomputed head must equal an independent recompute from the
        // stored rows (i.e. it is verifiable, not a placeholder).
        let (head, total, claimed) = audit::build_log(seed, &record.arrivals);
        assert_eq!(record.command_total, total);
        assert_eq!(record.head_chain, head);

        // 3. Recovery: replay raw arrivals reproduces the pre-upgrade hash.
        let mut e = Engine::new(record.seed);
        for c in &record.arrivals {
            e.apply(c);
        }
        recovered_hash = e.state.state_hash();
        assert_eq!(recovered_hash, pre_hash);

        // 4. Full verification passes for the honestly-migrated session.
        let report = audit::verify_session(seed, &record.head_chain, record.command_total, &claimed, &[]);
        assert!(report.ok, "migrated session should verify clean: {report:?}");
        assert!(report.chain_ok);
        assert!(report.length_ok);

        // 5. Tamper localisation still works post-migration: flip a flag.
        let mut tampered = claimed.clone();
        let idx = tampered.len() / 2;
        tampered[idx].accepted = !tampered[idx].accepted;
        let bad = audit::verify_session(seed, &record.head_chain, record.command_total, &tampered, &[]);
        assert!(!bad.ok);
        assert!(!bad.chain_ok);

        // 6. Appending new commands after upgrade keeps working. Choose an
        // actionable stimulus after the last command time.
        let engine_now = {
            let mut e = Engine::new(record.seed);
            for c in &record.arrivals {
                e.apply(c);
            }
            e
        };
        let now_ms = engine_now.state.sim_now_ms;
        let next = engine_now
            .state
            .schedule()
            .iter()
            .find(|s| s.spawn_ms >= now_ms + 50)
            .copied()
            .unwrap();
        let at = next.spawn_ms + next.ttl_ms / 2;
        let new_cmd = Command { seq: 5, at_ms: at, kind: CommandKind::Wait(next.id) };

        let mut e2 = Engine::new(record.seed);
        for c in &record.arrivals {
            e2.apply(c);
        }
        let outcome = e2.apply(&new_cmd);
        let post = e2.state.state_hash();
        store
            .append_command("s00000001", record.arrivals.len() as i64, &new_cmd, &outcome, &post)
            .unwrap();

        // The committed anchor advanced consistently.
        let after = store.load_session("s00000001").unwrap().unwrap();
        assert_eq!(after.command_total, 6);
        let (head2, total2, claimed2) = audit::build_log(seed, &after.arrivals);
        assert_eq!(after.head_chain, head2);
        assert_eq!(after.command_total, total2);
        let rep2 = audit::verify_session(seed, &after.head_chain, after.command_total, &claimed2, &[]);
        assert!(rep2.ok);
    }

    // 7. Reopening the migrated database is a stable no-op (idempotent).
    {
        let store = Store::open(&path).unwrap();
        let record = store.load_session("s00000001").unwrap().unwrap();
        assert_eq!(record.command_total, 6);
        let (head, _, claimed) = audit::build_log(seed, &record.arrivals);
        assert_eq!(record.head_chain, head);
        let report = audit::verify_session(seed, &record.head_chain, record.command_total, &claimed, &[]);
        assert!(report.ok);

        // Rebuild reproduces the same hash again.
        let mut e = Engine::new(record.seed);
        for c in &record.arrivals {
            e.apply(c);
        }
        // (state advanced by the appended command, but must be deterministic)
        let h1 = e.state.state_hash();
        let mut e2 = Engine::new(record.seed);
        for c in &record.arrivals {
            e2.apply(c);
        }
        assert_eq!(h1, e2.state.state_hash());
    }

    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{suffix}"));
    }
}

#[test]
fn fresh_db_is_unaffected_and_migration_is_idempotent() {
    let path = tmp_db("fresh");

    // Fresh database: opening creates the full schema; no legacy rows to touch.
    {
        let store = Store::open(&path).unwrap();
        assert!(column_exists(&path, "sessions", "head_chain"));
        assert!(column_exists(&path, "sessions", "command_total"));
        store.create_session("s00000001", 9u64, 0).unwrap();
        let rec = store.load_session("s00000001").unwrap().unwrap();
        assert_eq!(rec.command_total, 0);
        assert_ne!(rec.head_chain, ""); // genesis anchor, not empty
    }

    // Reopen several times: idempotent, values stable.
    let mut prev_head = None;
    for _ in 0..3 {
        let store = Store::open(&path).unwrap();
        let rec = store.load_session("s00000001").unwrap().unwrap();
        assert_eq!(rec.command_total, 0);
        if let Some(h) = &prev_head {
            assert_eq!(&rec.head_chain, h);
        }
        prev_head = Some(rec.head_chain.clone());
    }

    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{suffix}"));
    }
}

#[test]
fn migration_handles_only_one_missing_column() {
    // A partially-upgraded legacy table that has head_chain but not
    // command_total (e.g. an interrupted hand-migration) must still be repaired.
    let path = tmp_db("partial");
    let seed = 55u64;
    let cmds = stream(seed);

    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE sessions (
                id         TEXT PRIMARY KEY,
                seed       INTEGER NOT NULL,
                created_ms INTEGER NOT NULL,
                head_chain TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE commands (
                session_id TEXT NOT NULL, arrival INTEGER NOT NULL, seq INTEGER NOT NULL,
                at_ms INTEGER NOT NULL, cmd_json TEXT NOT NULL, accepted INTEGER NOT NULL,
                outcome_json TEXT NOT NULL, post_hash TEXT NOT NULL,
                PRIMARY KEY (session_id, arrival)
            );
            CREATE TABLE snapshots (
                session_id TEXT NOT NULL, after_seq INTEGER NOT NULL,
                state_json TEXT NOT NULL, state_hash TEXT NOT NULL,
                PRIMARY KEY (session_id, after_seq)
            );
            "#,
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, seed, created_ms, head_chain) VALUES (?1, ?2, 0, '')",
            params!["s00000001", seed as i64],
        )
        .unwrap();
        let mut engine = Engine::new(seed);
        for (i, cmd) in cmds.iter().enumerate() {
            let outcome = engine.apply(cmd);
            let post = engine.state.state_hash();
            let accepted = matches!(outcome, ApplyOutcome::Accepted { .. });
            conn.execute(
                "INSERT INTO commands (session_id, arrival, seq, at_ms, cmd_json, accepted, outcome_json, post_hash)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    "s00000001", i as i64, cmd.seq as i64, cmd.at_ms as i64,
                    serde_json::to_string(cmd).unwrap(), accepted as i64,
                    serde_json::to_string(&outcome).unwrap(), post
                ],
            ).unwrap();
        }
    }

    assert!(column_exists(&path, "sessions", "head_chain"));
    assert!(!column_exists(&path, "sessions", "command_total"));

    let store = Store::open(&path).unwrap();
    assert!(column_exists(&path, "sessions", "command_total"));
    let record = store.load_session("s00000001").unwrap().unwrap();
    assert_eq!(record.command_total, cmds.len() as i64);
    let (head, _, claimed) = audit::build_log(seed, &record.arrivals);
    assert_eq!(record.head_chain, head);
    let report = audit::verify_session(seed, &record.head_chain, record.command_total, &claimed, &[]);
    assert!(report.ok);

    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{suffix}"));
    }
}

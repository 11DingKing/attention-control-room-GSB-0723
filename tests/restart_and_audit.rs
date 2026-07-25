//! Process-restart & trustless-audit tests at the store/audit layer.
//!
//! * Session ids generated after a "restart" must not collide with records
//!   already persisted in SQLite.
//! * Full verification must detect snapshot tampering and command-content edits
//!   without trusting any derived database column.

use attention_control_room::api::AppState;
use attention_control_room::audit::{self, Snapshot};
use attention_control_room::sim::{Command, CommandKind, Engine};
use attention_control_room::store::Store;

fn tmp_db(tag: &str) -> String {
    let p = std::env::temp_dir().join(format!("acr_{tag}_{}.sqlite", std::process::id()));
    let s = p.to_str().unwrap().to_string();
    let _ = std::fs::remove_file(&s);
    s
}

#[test]
fn session_ids_do_not_collide_after_restart() {
    let path = tmp_db("restart_id");

    // First "process": create three sessions using the AppState id allocator.
    let ids_before: Vec<String> = {
        let store = Store::open(&path).unwrap();
        let st = AppState::new(store);
        let mut ids = Vec::new();
        for _ in 0..3 {
            // Mimic the handler's allocate-then-insert loop.
            let n = st
                .next_id
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let id = format!("s{n:08}");
            st.store.create_session(&id, 1, 0).unwrap();
            ids.push(id);
        }
        ids
    };

    // "Restart": reopen the same DB with a fresh AppState. Its counter must be
    // seeded beyond the highest existing ordinal.
    {
        let store = Store::open(&path).unwrap();
        assert_eq!(store.max_session_ordinal().unwrap(), 3);
        let st = AppState::new(store);

        // Allocate three more ids; none may collide with the pre-restart ids,
        // and every insert must succeed (no UNIQUE violation).
        for _ in 0..3 {
            let n = st
                .next_id
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let id = format!("s{n:08}");
            assert!(!ids_before.contains(&id), "id {id} collided after restart");
            st.store
                .create_session(&id, 1, 0)
                .unwrap_or_else(|e| panic!("insert of {id} failed: {e}"));
        }
    }

    let _ = std::fs::remove_file(&path);
}

/// Build a valid raw command stream for `seed`.
fn stream(seed: u64) -> Vec<Command> {
    let engine = Engine::new(seed);
    let sched = engine.state.schedule();
    let s0 = sched.iter().find(|s| s.spawn_ms >= 500).copied().unwrap();
    let t0 = s0.spawn_ms + s0.ttl_ms / 2;
    vec![
        Command { seq: 1, at_ms: t0, kind: CommandKind::Classify(s0.id) },
        Command { seq: 2, at_ms: t0 + 100, kind: CommandKind::Pause },
        Command { seq: 3, at_ms: t0 + 2000, kind: CommandKind::Resume },
    ]
}

#[test]
fn verification_detects_snapshot_tampering() {
    let seed = 2024u64;
    let cmds = stream(seed);
    let (head, total, claimed) = audit::build_log(seed, &cmds);

    // A legitimate snapshot after 1 accepted command.
    let mut e = Engine::new(seed);
    e.apply(&cmds[0]);
    let good = Snapshot::capture(&e);
    assert_eq!(good.after_seq, 1);

    // Honest run with the good snapshot verifies clean.
    let clean = audit::verify_session(seed, &head, total, &claimed, std::slice::from_ref(&good));
    assert!(clean.ok);
    assert!(clean.snapshots[0].self_consistent);
    assert!(clean.snapshots[0].matches_replay);

    // Tamper 1: corrupt the snapshot's recorded hash -> self-inconsistent.
    let mut bad_hash = good.clone();
    bad_hash.state_hash = "0".repeat(64);
    let r1 = audit::verify_session(seed, &head, total, &claimed, &[bad_hash]);
    assert!(!r1.ok);
    assert!(!r1.snapshots[0].self_consistent);

    // Tamper 2: mutate the snapshot's state (energy) but re-hash it so it is
    // self-consistent — it must still fail the replay cross-check.
    let mut bad_state = good.clone();
    bad_state.state.energy += 1;
    bad_state.state_hash = Engine::from_state(bad_state.state.clone()).state.state_hash();
    let r2 = audit::verify_session(seed, &head, total, &claimed, &[bad_state]);
    assert!(!r2.ok);
    assert!(r2.snapshots[0].self_consistent);
    assert!(!r2.snapshots[0].matches_replay, "mutated state must not match replay");
}

#[test]
fn verification_detects_command_content_edit() {
    let seed = 99u64;
    let cmds = stream(seed);
    let (head, total, mut claimed) = audit::build_log(seed, &cmds);

    // Edit the raw command content of the first row (change its target id),
    // leaving the derived post_hash/outcome untouched. Re-derivation from the
    // edited command diverges, and the committed chain (bound to cmd_json) also
    // breaks.
    let edited = Command { seq: 1, at_ms: claimed[0].command.at_ms, kind: CommandKind::Wait(999) };
    claimed[0].command = edited;
    claimed[0].cmd_json = serde_json::to_string(&edited).unwrap();

    let r = audit::verify_session(seed, &head, total, &claimed, &[]);
    assert!(!r.ok);
    assert!(!r.chain_ok, "chain binds cmd_json, so a content edit breaks it");
}

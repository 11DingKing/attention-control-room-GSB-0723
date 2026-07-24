//! Crash-recovery tests: after a simulated crash we reopen the SQLite store and
//! deterministically rebuild the engine from the durable command log. The
//! recovered state hash must equal the pre-crash hash, and the snapshot taken
//! before the crash must match the recovered state.

use attention_control_room::audit::Snapshot;
use attention_control_room::sim::{ApplyOutcome, Command, CommandKind, Engine};
use attention_control_room::store::Store;

/// Build a schedule-aware, guaranteed-valid stream for `seed` that also embeds
/// one duplicate-seq command (which must be rejected without polluting state).
fn stream(seed: u64) -> Vec<Command> {
    let engine = Engine::new(seed);
    let sched = engine.state.schedule();
    // Pick the first two stimuli that spawn after 500ms, acting mid-window.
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
        // A duplicate seq (should be rejected, must not pollute state).
        Command { seq: 1, at_ms: t0 + 1, kind: CommandKind::Classify(s0.id) },
        Command { seq: 2, at_ms: t1, kind: CommandKind::Wait(s1.id) },
        Command { seq: 3, at_ms: t1 + 100, kind: CommandKind::Pause },
        Command { seq: 4, at_ms: t1 + 2000, kind: CommandKind::Resume },
    ]
}

/// Simulate a live session: apply a stream through an engine while durably
/// logging each command to `store`, exactly as the API handler does.
fn live_apply(store: &Store, id: &str, seed: u64, cmds: &[Command]) -> String {
    let mut engine = Engine::new(seed);
    let mut arrival = store.command_count(id).unwrap();
    for c in cmds {
        let outcome = engine.apply(c);
        let post = engine.state.state_hash();
        store.append_command(id, arrival, c, &outcome, &post).unwrap();
        arrival += 1;
    }
    engine.state.state_hash()
}

#[test]
fn recovers_identical_state_after_crash() {
    let tmp = std::env::temp_dir().join(format!("acr_crash_{}.sqlite", std::process::id()));
    let path = tmp.to_str().unwrap().to_string();
    let _ = std::fs::remove_file(&path);

    let seed = 777u64;
    let cmds = stream(seed);

    // --- Session 1: "before the crash" ---
    let live_hash;
    {
        let store = Store::open(&path).unwrap();
        store.create_session("s1", seed, 0).unwrap();
        live_hash = live_apply(&store, "s1", seed, &cmds);

        // Persist a snapshot of the live engine too. State is rebuilt by
        // replaying the *raw* arrival log; the engine re-rejects duplicates.
        let record = store.load_session("s1").unwrap().unwrap();
        let mut e = Engine::new(record.seed);
        for c in &record.arrivals {
            e.apply(c);
        }
        let snap = Snapshot::capture(&e);
        store.save_snapshot("s1", &snap).unwrap();
        // Drop store => simulate process exit / crash.
    }

    // --- "Restart": reopen the DB and rebuild from the durable log ---
    {
        let store = Store::open(&path).unwrap();
        let record = store.load_session("s1").unwrap().unwrap();
        assert_eq!(record.seed, seed);

        // Rebuild deterministically by replaying raw arrivals (the duplicate
        // is re-rejected by the engine, so it never pollutes state).
        let mut e = Engine::new(record.seed);
        let mut accepted = 0u64;
        for c in &record.arrivals {
            if let ApplyOutcome::Accepted { .. } = e.apply(c) {
                accepted += 1;
            }
        }
        let recovered = e.state.state_hash();
        assert_eq!(recovered, live_hash, "recovered hash must match pre-crash hash");

        // 5 raw arrivals, 4 accepted (the duplicate seq is rejected).
        assert_eq!(record.arrivals.len(), 5);
        assert_eq!(accepted, 4);
        assert_eq!(record.command_total, 5);

        // Snapshot restore must also match the recovered state.
        let snap = store.load_snapshot("s1", accepted).unwrap().unwrap();
        let restored = snap.restore().unwrap();
        assert_eq!(restored.state.state_hash(), recovered);
    }

    let _ = std::fs::remove_file(&path);
}

#[test]
fn resuming_after_partial_write_is_consistent() {
    // Apply the first half, "crash", reopen, apply the second half, and verify
    // the result equals a single uninterrupted run.
    let tmp = std::env::temp_dir().join(format!("acr_partial_{}.sqlite", std::process::id()));
    let path = tmp.to_str().unwrap().to_string();
    let _ = std::fs::remove_file(&path);

    let seed = 31337u64;
    let cmds = stream(seed);
    let (first, second) = cmds.split_at(3);

    {
        let store = Store::open(&path).unwrap();
        store.create_session("s2", seed, 0).unwrap();
        live_apply(&store, "s2", seed, first);
    }

    let after_second;
    {
        let store = Store::open(&path).unwrap();
        // Rebuild, then continue with the second half.
        after_second = {
            let record = store.load_session("s2").unwrap().unwrap();
            let mut e = Engine::new(record.seed);
            for c in &record.arrivals {
                e.apply(c);
            }
            let mut arrival = store.command_count("s2").unwrap();
            for c in second {
                let o = e.apply(c);
                let post = e.state.state_hash();
                store.append_command("s2", arrival, c, &o, &post).unwrap();
                arrival += 1;
            }
            e.state.state_hash()
        };
    }

    // Uninterrupted reference run.
    let mut ref_engine = Engine::new(seed);
    for c in &cmds {
        ref_engine.apply(c);
    }
    assert_eq!(after_second, ref_engine.state.state_hash());

    let _ = std::fs::remove_file(&path);
}

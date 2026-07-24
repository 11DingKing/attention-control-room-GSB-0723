//! Concurrent replay determinism: replaying the same session on many threads
//! simultaneously must produce identical hashes and scores — proving the core
//! is free of shared mutable state and non-deterministic ordering.

use std::sync::Arc;
use std::thread;

use attention_control_room::audit;
use attention_control_room::sim::{ApplyOutcome, Command, CommandKind, Engine, SESSION_DURATION_MS};

fn sample_stream() -> Vec<Command> {
    // A deterministic, hand-built stream exercising all command kinds including
    // a full 2s decoy hold and a pause/resume cycle.
    let mut v = Vec::new();
    let mut seq = 0u64;
    let push = |v: &mut Vec<Command>, seq: &mut u64, at_ms: u64, kind: CommandKind| {
        *seq += 1;
        v.push(Command {
            seq: *seq,
            at_ms,
            kind,
        });
    };
    push(&mut v, &mut seq, 1000, CommandKind::Classify(0));
    push(&mut v, &mut seq, 1500, CommandKind::Wait(1));
    push(&mut v, &mut seq, 2000, CommandKind::Pause);
    push(&mut v, &mut seq, 5000, CommandKind::Resume);
    push(&mut v, &mut seq, 6000, CommandKind::Classify(2));
    push(&mut v, &mut seq, 7000, CommandKind::CloseDecoy(3));
    push(&mut v, &mut seq, 8500, CommandKind::CloseDecoy(3));
    push(&mut v, &mut seq, 10000, CommandKind::Classify(4));
    v
}

#[test]
fn concurrent_replays_agree() {
    let seed = 0xA11CE_u64;
    let commands = Arc::new(sample_stream());

    // Establish a reference result on the main thread.
    let (ref_trail, ref_score) = audit::replay_from_genesis(seed, &commands);
    let ref_final = ref_trail
        .last()
        .map(|e| e.post_hash.clone())
        .unwrap_or_default();

    let mut handles = Vec::new();
    for _ in 0..16 {
        let commands = Arc::clone(&commands);
        let ref_final = ref_final.clone();
        handles.push(thread::spawn(move || {
            for _ in 0..25 {
                let (trail, score) = audit::replay_from_genesis(seed, &commands);
                assert_eq!(score, ref_score);
                assert_eq!(
                    trail.last().map(|e| e.post_hash.clone()).unwrap_or_default(),
                    ref_final
                );
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
}

#[test]
fn concurrent_distinct_seeds_are_independent() {
    // Different seeds replayed concurrently must each be internally consistent.
    let commands = Arc::new(sample_stream());
    let mut handles = Vec::new();
    for seed in 0..32u64 {
        let commands = Arc::clone(&commands);
        handles.push(thread::spawn(move || {
            let (_, a) = audit::replay_from_genesis(seed, &commands);
            let (_, b) = audit::replay_from_genesis(seed, &commands);
            assert_eq!(a, b);
            a.total
        }));
    }
    let totals: Vec<i64> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(totals.len(), 32);
}

#[test]
fn full_2s_hold_closes_decoy() {
    // Find a seed with a decoy long enough to hold for 2s, then prove the hold
    // logic closes it — and that a single press does not.
    for seed in 0..500u64 {
        let engine = Engine::new(seed);
        if let Some(decoy) = engine
            .state
            .schedule()
            .iter()
            .find(|s| s.class == attention_control_room::sim::StimulusClass::Decoy && s.ttl_ms >= 2000)
            .copied()
        {
            let start = decoy.spawn_ms;
            let cmds = vec![
                Command { seq: 1, at_ms: start, kind: CommandKind::CloseDecoy(decoy.id) },
                Command { seq: 2, at_ms: start + 2000, kind: CommandKind::CloseDecoy(decoy.id) },
            ];
            let mut e = Engine::new(seed);
            let o1 = e.apply(&cmds[0]);
            assert!(matches!(o1, ApplyOutcome::Accepted { decoy_closed: false }));
            // Only close if the second press is still within the deadline.
            if start + 2000 <= decoy.deadline_ms() {
                let o2 = e.apply(&cmds[1]);
                assert!(matches!(o2, ApplyOutcome::Accepted { decoy_closed: true }),
                    "seed {seed}: expected decoy to close after 2s hold, got {o2:?}");
                assert_eq!(e.state.decoys_closed, 1);
                return;
            }
        }
    }
    panic!("no suitable decoy found in first 500 seeds");
}

#[test]
fn time_travel_and_out_of_window_rejected() {
    let mut e = Engine::new(1);
    // First accept a command at t=5000.
    let ok = e.apply(&Command { seq: 1, at_ms: 5000, kind: CommandKind::Pause });
    assert!(matches!(ok, ApplyOutcome::Accepted { .. }));
    // Time travel backwards.
    let tt = e.apply(&Command { seq: 2, at_ms: 4000, kind: CommandKind::Resume });
    assert!(matches!(tt, ApplyOutcome::Rejected { .. }));
    // Out of window.
    let oow = e.apply(&Command { seq: 2, at_ms: SESSION_DURATION_MS + 1, kind: CommandKind::Resume });
    assert!(matches!(oow, ApplyOutcome::Rejected { .. }));
}

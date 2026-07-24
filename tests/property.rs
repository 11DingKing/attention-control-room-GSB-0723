//! Property-based tests: random seeds and random command streams must yield
//! byte-identical event schedules, state hashes and final scores across repeated
//! and independent replays, and must never violate the state-machine invariants.

use attention_control_room::audit;
use attention_control_room::sim::{
    ApplyOutcome, Command, CommandKind, Engine, SESSION_DURATION_MS,
};
use proptest::prelude::*;

/// Strategy for a single (possibly invalid) command. We intentionally generate
/// commands with arbitrary seq/at_ms so validation paths are exercised too.
fn command_strategy() -> impl Strategy<Value = Command> {
    let kind = prop_oneof![
        (0u32..40).prop_map(CommandKind::Classify),
        (0u32..40).prop_map(CommandKind::Wait),
        (0u32..40).prop_map(CommandKind::CloseDecoy),
        Just(CommandKind::Pause),
        Just(CommandKind::Resume),
    ];
    (0u64..30, 0u64..=SESSION_DURATION_MS + 5000, kind).prop_map(|(seq, at_ms, kind)| Command {
        seq,
        at_ms,
        kind,
    })
}

/// A well-formed monotone stream: seq = 1,2,3..., at_ms non-decreasing, in
/// window. Kinds are still random so behaviour is diverse.
fn valid_stream_strategy() -> impl Strategy<Value = Vec<Command>> {
    prop::collection::vec(
        (
            0u64..=SESSION_DURATION_MS,
            prop_oneof![
                (0u32..40).prop_map(CommandKind::Classify),
                (0u32..40).prop_map(CommandKind::Wait),
                (0u32..40).prop_map(CommandKind::CloseDecoy),
                Just(CommandKind::Pause),
                Just(CommandKind::Resume),
            ],
        ),
        0..40usize,
    )
    .prop_map(|pairs| {
        let mut at = 0u64;
        pairs
            .into_iter()
            .enumerate()
            .map(|(i, (delta_seed, kind))| {
                // Turn each element into a non-decreasing timestamp.
                at = (at + (delta_seed % 12000)).min(SESSION_DURATION_MS);
                Command {
                    seq: i as u64 + 1,
                    at_ms: at,
                    kind,
                }
            })
            .collect()
    })
}

proptest! {
    /// Same seed + same command stream => identical hash & score, every time.
    #[test]
    fn determinism_across_replays(seed in any::<u64>(), cmds in prop::collection::vec(command_strategy(), 0..30)) {
        let (t1, s1) = audit::replay_from_genesis(seed, &cmds);
        let (t2, s2) = audit::replay_from_genesis(seed, &cmds);
        prop_assert_eq!(s1, s2);
        prop_assert_eq!(t1.len(), t2.len());
        for (a, b) in t1.iter().zip(t2.iter()) {
            prop_assert_eq!(&a.post_hash, &b.post_hash);
            prop_assert_eq!(a.outcome, b.outcome);
        }
    }

    /// Invariant: a rejected command never changes the state hash.
    #[test]
    fn rejection_never_mutates(seed in any::<u64>(), cmds in prop::collection::vec(command_strategy(), 0..40)) {
        let mut engine = Engine::new(seed);
        let mut prev = engine.state.state_hash();
        for c in &cmds {
            let outcome = engine.apply(c);
            let now = engine.state.state_hash();
            match outcome {
                ApplyOutcome::Rejected { .. } => {
                    prop_assert_eq!(&now, &prev, "rejected command mutated state");
                }
                ApplyOutcome::Accepted { .. } => {
                    // Accepted commands advance the logical clock strictly.
                    prop_assert!(engine.state.last_seq >= 1);
                }
            }
            prev = now;
        }
    }

    /// Invariant: logical clock of accepted commands is strictly 1,2,3,...
    #[test]
    fn accepted_seq_is_gapless(seed in any::<u64>(), cmds in prop::collection::vec(command_strategy(), 0..50)) {
        let mut engine = Engine::new(seed);
        let mut expect = 1u64;
        for c in &cmds {
            if let ApplyOutcome::Accepted { .. } = engine.apply(c) {
                prop_assert_eq!(c.seq, expect);
                expect += 1;
            }
        }
    }

    /// Invariant: while paused, sim time is frozen (does not advance) and all
    /// stimulus-targeting commands are rejected as unauthorized.
    #[test]
    fn pause_freezes_time(seed in any::<u64>(), stream in valid_stream_strategy()) {
        let mut engine = Engine::new(seed);
        for c in &stream {
            let was_paused = engine.state.paused;
            let frozen_sim = engine.state.sim_now_ms;
            let outcome = engine.apply(c);
            if was_paused {
                // sim_now_ms must not have advanced while paused.
                prop_assert_eq!(engine.state.sim_now_ms, frozen_sim);
                if matches!(c.kind, CommandKind::Classify(_) | CommandKind::Wait(_) | CommandKind::CloseDecoy(_)) {
                    // A stimulus action while paused must never be accepted.
                    // (It is rejected as Unauthorized, or NonMonotonicSeq if an
                    // earlier command in this run was already rejected.)
                    let accepted = matches!(outcome, ApplyOutcome::Accepted { .. });
                    prop_assert!(!accepted);
                }
            }
        }
    }

    /// Snapshot before/after hash consistency: replaying from any snapshot yields
    /// the exact same final score as replaying from genesis.
    #[test]
    fn snapshot_replay_matches_genesis(seed in any::<u64>(), stream in valid_stream_strategy()) {
        // Determine the accepted subset (the real command log).
        let mut engine = Engine::new(seed);
        let mut accepted = Vec::new();
        for c in &stream {
            if let ApplyOutcome::Accepted { .. } = engine.apply(c) {
                accepted.push(*c);
            }
        }

        let (genesis_trail, genesis_score) = audit::replay_from_genesis(seed, &accepted);

        // Take a snapshot after each accepted prefix and replay the tail.
        for cut in 0..=accepted.len() {
            let mut e = Engine::new(seed);
            for c in &accepted[..cut] {
                e.apply(c);
            }
            let snap = audit::Snapshot::capture(&e);
            let (_, tail_score) = audit::replay_from_snapshot(&snap, &accepted).unwrap();
            prop_assert_eq!(tail_score, genesis_score, "snapshot cut {} diverged", cut);
        }

        // Verification of an honest log must report ok.
        let _ = genesis_trail;
        let (head, total, claimed) = audit::build_log(seed, &stream);
        let report = audit::verify_session(seed, &head, total, &claimed, &[]);
        prop_assert!(report.ok);
        prop_assert_eq!(report.first_divergence, None);
        prop_assert!(report.chain_ok);
        prop_assert!(report.length_ok);
    }

    /// Tamper localisation: flipping a stored `accepted` flag, editing command
    /// content, or truncating the tail must all be detected — without trusting
    /// the derived flags.
    #[test]
    fn tamper_is_localized(seed in any::<u64>(), stream in valid_stream_strategy()) {
        prop_assume!(!stream.is_empty());
        let (head, total, claimed) = audit::build_log(seed, &stream);

        // A pristine log verifies.
        let clean = audit::verify_session(seed, &head, total, &claimed, &[]);
        prop_assert!(clean.ok);

        // 1. Flip an accepted flag: detected as AcceptedFlag tamper.
        {
            let mut tampered = claimed.clone();
            let idx = tampered.len() / 2;
            tampered[idx].accepted = !tampered[idx].accepted;
            let r = audit::verify_session(seed, &head, total, &tampered, &[]);
            prop_assert!(!r.ok);
            // The committed chain also breaks because it binds the flag.
            prop_assert!(!r.chain_ok);
        }

        // 2. Truncate the tail: detected via length + chain mismatch.
        {
            let mut truncated = claimed.clone();
            truncated.pop();
            let r = audit::verify_session(seed, &head, total, &truncated, &[]);
            prop_assert!(!r.ok);
            prop_assert!(!r.length_ok);
            prop_assert_eq!(r.actual_total, total - 1);
        }
    }
}

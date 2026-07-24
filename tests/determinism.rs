use attention_control_room::config::Config;
use attention_control_room::simulation::engine::{
    generate_schedule, initial_state_at, process_command,
};
use attention_control_room::simulation::hash::hash_state;
use attention_control_room::simulation::snapshot::{create_snapshot, restore_snapshot};
use attention_control_room::simulation::types::*;
use attention_control_room::simulation::replay::{replay_from_snapshot, replay_full};

fn test_config() -> Config {
    let mut cfg = Config::default();
    cfg.session_duration_ms = 60_000;
    cfg.min_event_gap_ms = 1000;
    cfg.max_event_gap_ms = 3000;
    cfg
}

fn fixed_seed() -> [u8; 32] {
    let mut seed = [0u8; 32];
    seed[0] = 42;
    seed[31] = 99;
    seed
}

fn classify_target(seq: u64, clock: u64, event_id: u64, choice: u8) -> CommandEnvelope {
    CommandEnvelope { seq, logical_clock: clock, command: Command::Classify { event_id, choice } }
}
fn wait_cmd(seq: u64, clock: u64, until: u64) -> CommandEnvelope {
    CommandEnvelope { seq, logical_clock: clock, command: Command::Wait { until_clock: until } }
}
fn pause_cmd(seq: u64, clock: u64) -> CommandEnvelope {
    CommandEnvelope { seq, logical_clock: clock, command: Command::Pause }
}
fn resume_cmd(seq: u64, clock: u64) -> CommandEnvelope {
    CommandEnvelope { seq, logical_clock: clock, command: Command::Resume }
}
fn press_cmd(seq: u64, clock: u64, event_id: u64) -> CommandEnvelope {
    CommandEnvelope { seq, logical_clock: clock, command: Command::ScrollPress { event_id } }
}
fn release_cmd(seq: u64, clock: u64) -> CommandEnvelope {
    CommandEnvelope { seq, logical_clock: clock, command: Command::ScrollRelease }
}
fn close_decoy_cmd(seq: u64, clock: u64, event_id: u64) -> CommandEnvelope {
    CommandEnvelope { seq, logical_clock: clock, command: Command::CloseDecoy { event_id } }
}

fn cmd_wait(state: &State, seq: u64, add_ms: u64) -> CommandEnvelope {
    let clock = state.logical_clock + add_ms;
    wait_cmd(seq, clock, clock)
}

#[test]
fn test_schedule_is_deterministic() {
    let cfg = test_config();
    let seed = fixed_seed();
    let s1 = generate_schedule(&seed, &cfg);
    let s2 = generate_schedule(&seed, &cfg);
    assert_eq!(s1, s2, "same seed must produce identical schedule");
    assert!(!s1.is_empty(), "schedule must contain events");
}

#[test]
fn test_different_seeds_produce_different_schedules() {
    let cfg = test_config();
    let s1 = generate_schedule(&[1u8; 32], &cfg);
    let s2 = generate_schedule(&[2u8; 32], &cfg);
    assert_ne!(s1, s2);
}

#[test]
fn test_same_seed_and_commands_produce_identical_state() {
    let cfg = test_config();
    let seed = fixed_seed();

    let run = |seed: [u8; 32]| -> (String, Vec<CommandResult>) {
        let mut state = initial_state_at("test".to_string(), seed, &cfg, 0);
        let mut results = Vec::new();
        let target_ids: Vec<u64> = state
            .event_log
            .iter()
            .filter(|e| e.stim_type == StimulusType::Target)
            .map(|e| e.id)
            .take(3)
            .collect();
        let mut next = 0u64;
        for tid in target_ids {
            let clock = state.logical_clock + 2000;
            let r = process_command(&mut state, wait_cmd(next, clock, clock), &cfg);
            assert!(r.accepted);
            results.push(r);
            next += 1;

            let correct = match &state.event_log.iter().find(|e| e.id == tid).unwrap().data {
                StimulusData::Target { correct_choice, .. } => *correct_choice,
                _ => 0,
            };
            let c = state.logical_clock + 500;
            let r = process_command(&mut state, classify_target(next, c, tid, correct), &cfg);
            assert!(r.accepted);
            results.push(r);
            next += 1;
        }
        (hash_state(&state), results)
    };

    let (h1, r1) = run(seed);
    let (h2, r2) = run(seed);
    assert_eq!(h1, h2, "same seed+commands must produce identical final hash");
    assert_eq!(r1.len(), r2.len());
    for (a, b) in r1.iter().zip(r2.iter()) {
        assert_eq!(a.state_hash, b.state_hash);
        assert_eq!(a.score, b.score);
        assert_eq!(a.new_events.len(), b.new_events.len());
    }
}

#[test]
fn test_duplicate_seq_is_rejected() {
    let cfg = test_config();
    let mut state = initial_state_at("test".to_string(), fixed_seed(), &cfg, 0);
    let c0 = cmd_wait(&state, 0, 1000);
    let r1 = process_command(&mut state, c0, &cfg);
    assert!(r1.accepted);
    let hash_after_first = hash_state(&state);
    let clock = state.logical_clock + 1000;
    let dup = wait_cmd(0, clock, clock);
    let r2 = process_command(&mut state, dup, &cfg);
    assert!(!r2.accepted);
    assert_eq!(r2.rejection_reason, Some(RejectionReason::DuplicateSeq { seq: 0 }));
    assert_eq!(hash_state(&state), hash_after_first);
}

#[test]
fn test_out_of_order_seq_is_rejected() {
    let cfg = test_config();
    let mut state = initial_state_at("test".to_string(), fixed_seed(), &cfg, 0);
    let c0 = cmd_wait(&state, 0, 1000);
    process_command(&mut state, c0, &cfg);
    let hash_before = hash_state(&state);
    let clock = state.logical_clock + 1000;
    let r = process_command(&mut state, wait_cmd(5, clock, clock), &cfg);
    assert!(!r.accepted);
    assert!(matches!(r.rejection_reason, Some(RejectionReason::SeqGap { .. })));
    assert_eq!(hash_state(&state), hash_before);
}

#[test]
fn test_time_travel_is_rejected() {
    let cfg = test_config();
    let mut state = initial_state_at("test".to_string(), fixed_seed(), &cfg, 0);
    let c0 = wait_cmd(0, 5000, 5000);
    process_command(&mut state, c0, &cfg);
    let clock_before = state.logical_clock;
    let energy_before = state.energy;
    let events_before = state.event_log.len();
    let score_before = state.score.clone();
    let next_seq_before = state.next_seq;
    let r = process_command(&mut state, wait_cmd(1, 3000, 3000), &cfg);
    assert!(!r.accepted);
    assert!(matches!(r.rejection_reason, Some(RejectionReason::TimeTravel { .. })));
    assert_eq!(state.logical_clock, clock_before, "simulation clock must not change");
    assert_eq!(state.energy, energy_before, "energy must not change");
    assert_eq!(state.event_log.len(), events_before, "events must not change");
    assert_eq!(state.score, score_before, "score must not change");
    assert_eq!(state.next_seq, next_seq_before + 1, "seq counter should advance");
}

#[test]
fn test_classify_decoy_counts_as_chase() {
    let cfg = test_config();
    let mut state = initial_state_at("test".to_string(), fixed_seed(), &cfg, 0);
    let decoy_info = state
        .event_log
        .iter()
        .find(|e| e.stim_type == StimulusType::Decoy)
        .map(|e| (e.id, e.appears_at));
    if let Some((did, appears)) = decoy_info {
        let c0 = wait_cmd(0, appears + 500, appears + 500);
        process_command(&mut state, c0, &cfg);
        let chases_before = state.score.decoys_chased;
        let clock = state.logical_clock;
        let r = process_command(&mut state, classify_target(1, clock, did, 0), &cfg);
        assert!(r.accepted);
        assert_eq!(state.score.decoys_chased, chases_before + 1);
    }
}

#[test]
fn test_close_decoy_rejected_for_target() {
    let cfg = test_config();
    let mut state = initial_state_at("test".to_string(), fixed_seed(), &cfg, 0);
    let tid = state
        .event_log
        .iter()
        .find(|e| e.stim_type == StimulusType::Target)
        .map(|e| e.id)
        .unwrap();
    let appears = state.event_log.iter().find(|e| e.id == tid).unwrap().appears_at;
    let r = process_command(&mut state, close_decoy_cmd(0, appears + 500, tid), &cfg);
    assert!(!r.accepted);
    assert!(matches!(r.rejection_reason, Some(RejectionReason::WrongEventType { .. })));
}

#[test]
fn test_pause_freezes_simulation_time() {
    let cfg = test_config();
    let mut state = initial_state_at("test".to_string(), fixed_seed(), &cfg, 0);
    let c0 = wait_cmd(0, 5000, 5000);
    process_command(&mut state, c0, &cfg);
    let clock_before = state.logical_clock;
    let c1 = pause_cmd(1, clock_before);
    process_command(&mut state, c1, &cfg);
    assert!(state.paused);
    let r = process_command(&mut state, wait_cmd(2, 10000, 10000), &cfg);
    assert!(!r.accepted, "wait while paused must be rejected");
    assert_eq!(state.logical_clock, clock_before);
    let c3 = resume_cmd(3, clock_before);
    process_command(&mut state, c3, &cfg);
    assert!(!state.paused);
    let r = process_command(&mut state, wait_cmd(4, 8000, 8000), &cfg);
    assert!(r.accepted);
    assert_eq!(state.logical_clock, 8000);
}

#[test]
fn test_pause_then_resume_press_invariant() {
    let cfg = test_config();
    let mut state = initial_state_at("test".to_string(), fixed_seed(), &cfg, 0);
    let scroll_info = state
        .event_log
        .iter()
        .find(|e| e.stim_type == StimulusType::InfiniteScroll)
        .map(|e| (e.id, e.appears_at));
    if let Some((sid, appears)) = scroll_info {
        let c0 = wait_cmd(0, appears + 100, appears + 100);
        process_command(&mut state, c0, &cfg);
        let c1 = press_cmd(1, state.logical_clock, sid);
        process_command(&mut state, c1, &cfg);
        assert!(state.scroll_press.is_some());
        let c2 = pause_cmd(2, state.logical_clock);
        process_command(&mut state, c2, &cfg);
        let c3 = resume_cmd(3, state.logical_clock);
        process_command(&mut state, c3, &cfg);
        let clock = state.logical_clock;
        let c4 = wait_cmd(4, clock + 1000, clock + 1000);
        process_command(&mut state, c4, &cfg);
        let c5 = release_cmd(5, state.logical_clock);
        process_command(&mut state, c5, &cfg);
        let ev = state.event_log.iter().find(|e| e.id == sid).unwrap();
        assert!(
            ev.scroll_press_accumulated_ms >= 900,
            "press time should be ~1000ms after pause/resume"
        );
    }
}

#[test]
fn test_infinite_scroll_closes_at_2_seconds() {
    let cfg = test_config();
    let mut state = initial_state_at("test".to_string(), fixed_seed(), &cfg, 0);
    let scroll_info = state
        .event_log
        .iter()
        .find(|e| e.stim_type == StimulusType::InfiniteScroll)
        .map(|e| (e.id, e.appears_at));
    if let Some((sid, appears)) = scroll_info {
        let c0 = wait_cmd(0, appears + 100, appears + 100);
        process_command(&mut state, c0, &cfg);
        let before = state.score.scrolls_closed;
        let c1 = press_cmd(1, state.logical_clock, sid);
        process_command(&mut state, c1, &cfg);
        let clock = state.logical_clock;
        let c2 = wait_cmd(2, clock + 1000, clock + 1000);
        process_command(&mut state, c2, &cfg);
        let c3 = release_cmd(3, state.logical_clock);
        process_command(&mut state, c3, &cfg);
        assert_eq!(state.score.scrolls_closed, before, "1000ms press must not close");
        let c4 = press_cmd(4, state.logical_clock, sid);
        process_command(&mut state, c4, &cfg);
        let clock2 = state.logical_clock;
        let c5 = wait_cmd(5, clock2 + 1100, clock2 + 1100);
        process_command(&mut state, c5, &cfg);
        assert!(
            state.score.scrolls_closed > before,
            "cumulative ~2100ms press must close scroll"
        );
    }
}

#[test]
fn test_snapshot_and_replay_hash_consistency() {
    let cfg = test_config();
    let mut state = initial_state_at("test".to_string(), fixed_seed(), &cfg, 0);
    let mut seq = 0u64;
    for _ in 0..10 {
        let clock = state.logical_clock + 2000;
        if clock > cfg.session_duration_ms { break; }
        let r = process_command(&mut state, wait_cmd(seq, clock, clock), &cfg);
        assert!(r.accepted);
        seq += 1;
        let tid = state
            .event_log
            .iter()
            .filter(|e| e.stim_type == StimulusType::Target && e.status == StimulusStatus::Active)
            .map(|e| e.id)
            .next();
        if let Some(t) = tid {
            let correct = match &state.event_log.iter().find(|e| e.id == t).unwrap().data {
                StimulusData::Target { correct_choice, .. } => *correct_choice,
                _ => 0,
            };
            let clock = state.logical_clock;
            let r = process_command(&mut state, classify_target(seq, clock, t, correct), &cfg);
            assert!(r.accepted);
            seq += 1;
        }
    }

    let snap = create_snapshot(&state);
    let hash_at_snap = snap.state_hash.clone();
    let restored = restore_snapshot(&snap).expect("restore");
    assert_eq!(hash_state(&restored), hash_at_snap);

    let replay_cmds: Vec<CommandEnvelope> = (0..5)
        .map(|i| {
            let clock = state.logical_clock + (i as u64 + 1) * 2000;
            wait_cmd(seq + i as u64, clock, clock)
        })
        .collect();

    let live_final_hash = {
        let mut live = state.clone();
        for env in &replay_cmds {
            let r = process_command(&mut live, env.clone(), &cfg);
            assert!(r.accepted);
        }
        hash_state(&live)
    };

    for env in &replay_cmds {
        let r = process_command(&mut state, env.clone(), &cfg);
        assert!(r.accepted);
    }
    assert_eq!(hash_state(&state), live_final_hash);

    let replay_result =
        replay_from_snapshot(&snap, &replay_cmds, Some(&live_final_hash), &cfg).unwrap();
    assert!(replay_result.matches, "replay mismatch: {:?}", replay_result.divergence_reason);
    assert_eq!(replay_result.final_state_hash, live_final_hash);
}

#[test]
fn test_full_replay_determinism() {
    let cfg = test_config();
    let seed = fixed_seed();
    let cmds: Vec<CommandEnvelope> = (0..20)
        .map(|i| wait_cmd(i, (i as u64 + 1) * 2000, (i as u64 + 1) * 2000))
        .collect();
    let (s1, _) = replay_full(seed, "same", &cmds, &cfg);
    let (s2, _) = replay_full(seed, "same", &cmds, &cfg);
    assert_eq!(hash_state(&s1), hash_state(&s2));
    assert_eq!(s1.score, s2.score);
    assert_eq!(s1.event_log.len(), s2.event_log.len());
}

#[test]
fn test_state_machine_invariant_energy_bounds() {
    let cfg = test_config();
    let mut state = initial_state_at("test".to_string(), fixed_seed(), &cfg, 0);
    for i in 0u64..50 {
        let clock = state.logical_clock + 1000;
        if clock > cfg.session_duration_ms { break; }
        process_command(&mut state, wait_cmd(i, clock, clock), &cfg);
        assert!(state.energy >= 0);
        assert!(state.energy <= cfg.initial_energy as i32);
    }
}

#[test]
fn test_logical_clock_monotonic() {
    let cfg = test_config();
    let mut state = initial_state_at("test".to_string(), fixed_seed(), &cfg, 0);
    let mut last_clock = state.logical_clock;
    for i in 0u64..30 {
        let clock = state.logical_clock + (i % 3 + 1) as u64 * 500;
        if clock > cfg.session_duration_ms { break; }
        let r = process_command(&mut state, wait_cmd(i, clock, clock), &cfg);
        if r.accepted {
            assert!(state.logical_clock >= last_clock);
            last_clock = state.logical_clock;
        }
    }
}

#[test]
fn test_session_completes_on_duration() {
    let cfg = test_config();
    let mut state = initial_state_at("test".to_string(), fixed_seed(), &cfg, 0);
    let mut seq = 0u64;
    while !state.is_finished() {
        let clock = (state.logical_clock + 5000).min(cfg.session_duration_ms);
        let r = process_command(&mut state, wait_cmd(seq, clock, clock), &cfg);
        if !r.accepted { break; }
        seq += 1;
    }
    assert!(state.is_finished());
    assert!(state.score.finished);
}

#[test]
fn test_score_computation() {
    let mut score = Score::initial(100);
    score.targets_total = 10;
    score.targets_correct = 8;
    score.targets_missed = 1;
    score.targets_incorrect = 1;
    score.recompute();
    assert!((score.accuracy_pct - 80.0).abs() < 0.01);
    assert!(score.composite_score > 0);
}

use proptest::prelude::*;

proptest! {
    #[test]
    fn prop_determinism_any_seed(seed_bytes in proptest::collection::vec(any::<u8>(), 32),
                                  cmds_offset in proptest::collection::vec(100u64..5000, 0..30)) {
        let mut cfg = test_config();
        cfg.session_duration_ms = 30_000;
        let mut seed = [0u8; 32];
        seed.copy_from_slice(&seed_bytes);
        let mut clock = 0u64;
        let cmds: Vec<CommandEnvelope> = cmds_offset.iter().enumerate().map(|(i, &off)| {
            clock += off;
            wait_cmd(i as u64, clock, clock)
        }).collect();
        let (s1, r1) = replay_full(seed, "same", &cmds, &cfg);
        let (s2, r2) = replay_full(seed, "same", &cmds, &cfg);
        prop_assert_eq!(hash_state(&s1), hash_state(&s2));
        prop_assert_eq!(&s1.score, &s2.score);
        prop_assert_eq!(s1.event_log.len(), s2.event_log.len());
        for (a, b) in r1.iter().zip(r2.iter()) {
            prop_assert_eq!(&a.state_hash, &b.state_hash);
            prop_assert_eq!(a.accepted, b.accepted);
        }
    }

    #[test]
    fn prop_invariant_clock_never_backwards(offsets in proptest::collection::vec(100u64..2000, 0..50)) {
        let mut cfg = test_config();
        cfg.session_duration_ms = 30_000;
        let mut state = initial_state_at("t".to_string(), fixed_seed(), &cfg, 0);
        let mut clock = 0u64;
        for (i, off) in offsets.iter().enumerate() {
            clock += off;
            if clock > cfg.session_duration_ms { break; }
            let prev = state.logical_clock;
            let r = process_command(&mut state, wait_cmd(i as u64, clock, clock), &cfg);
            if r.accepted {
                prop_assert!(state.logical_clock >= prev);
            }
        }
    }

    #[test]
    fn prop_invariant_seq_next_monotonic(count in 0u32..30) {
        let mut cfg = test_config();
        cfg.session_duration_ms = 30_000;
        let mut state = initial_state_at("t".to_string(), fixed_seed(), &cfg, 0);
        let mut expected = 0u64;
        let mut clock = 0u64;
        for _i in 0..count {
            clock += 1500;
            if clock > cfg.session_duration_ms { break; }
            let r = process_command(&mut state, wait_cmd(expected, clock, clock), &cfg);
            if r.accepted {
                expected += 1;
                prop_assert_eq!(state.next_seq, expected);
            }
        }
    }

    #[test]
    fn prop_rejected_commands_no_state_change(
        bad_seqs in proptest::collection::vec(1u64..100, 1..10)
    ) {
        let cfg = test_config();
        let mut state = initial_state_at("t".to_string(), fixed_seed(), &cfg, 0);
        process_command(&mut state, wait_cmd(0, 1000, 1000), &cfg);
        let hash_good = hash_state(&state);
        for (i, &bad_seq) in bad_seqs.iter().enumerate() {
            let clock = 2000 + i as u64 * 100;
            let bad = if bad_seq == 1 {
                wait_cmd(0, clock, clock)
            } else {
                wait_cmd(bad_seq, clock, clock)
            };
            let h_before = hash_state(&state);
            let r = process_command(&mut state, bad, &cfg);
            let h_after = hash_state(&state);
            prop_assert!(!r.accepted);
            prop_assert_eq!(&h_before, &h_after);
        }
        prop_assert_eq!(hash_state(&state), hash_good);
    }
}

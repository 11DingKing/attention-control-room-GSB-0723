use std::sync::Arc;

use attention_control_room::engine::audit::compute_game_checksum;
use attention_control_room::engine::hasher::hash_state;
use attention_control_room::engine::simulation::SimulationEngine;
use attention_control_room::engine::snapshot::{create_snapshot, replay_from_snapshot};
use attention_control_room::engine::types::*;

fn build_deterministic_command_stream(seed: u64) -> Vec<Command> {
    let mut cmds = Vec::new();
    let mut tick = 2000u64;

    let mut rng_state = seed;
    let mut next_rand = || -> u64 {
        rng_state ^= rng_state << 13;
        rng_state ^= rng_state >> 7;
        rng_state ^= rng_state << 17;
        rng_state
    };

    for _ in 0..200 {
        tick += 1000 + (next_rand() % 2000);
        if tick >= SIM_DURATION_MS {
            break;
        }

        let r = next_rand() % 10;
        match r {
            0 => cmds.push(Command::Pause { tick }),
            1 => cmds.push(Command::Resume { tick }),
            _ => {
                let mut eng = SimulationEngine::new(seed);
                eng.advance_time(tick);
                if let Some(ae) = eng.state().active_events.first() {
                    let eid = ae.event.id;
                    match r {
                        2 | 3 | 4 => {
                            if ae.event.stimulus_type == StimulusType::Target {
                                let label = ae.event.correct_label.unwrap_or('A');
                                cmds.push(Command::Classify { event_id: eid, label, tick });
                            } else {
                                cmds.push(Command::Wait { event_id: eid, tick });
                            }
                        }
                        5 | 6 => {
                            cmds.push(Command::CloseDecoy {
                                event_id: eid, tick,
                                press_duration_ms: 500,
                            });
                        }
                        _ => {
                            cmds.push(Command::Wait { event_id: eid, tick });
                        }
                    }
                }
            }
        }
    }

    cmds
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn test_concurrent_replay_consistency() {
    let seed: u64 = 0xDEADBEEF;
    let commands = Arc::new(build_deterministic_command_stream(seed));

    let mut expected_hash = String::new();
    let mut expected_score_final = 0i32;
    {
        let mut eng = SimulationEngine::new(seed);
        for cmd in commands.iter() {
            eng.submit_command(cmd.clone());
        }
        expected_hash = hash_state(eng.state());
        expected_score_final = eng.score().final_score;
    }

    let mut handles = Vec::new();
    for thread_id in 0..16 {
        let cmds = Arc::clone(&commands);
        let expected = expected_hash.clone();
        handles.push(tokio::spawn(async move {
            let mut eng = SimulationEngine::new(seed);
            for cmd in cmds.iter() {
                eng.submit_command(cmd.clone());
            }
            let h = hash_state(eng.state());
            let s = eng.score().final_score;
            assert_eq!(h, expected, "Thread {} hash mismatch", thread_id);
            assert_eq!(s, expected_score_final, "Thread {} score mismatch", thread_id);
            (h, s)
        }));
    }

    for h in handles {
        let (h, s) = h.await.unwrap();
        assert_eq!(h, expected_hash);
        assert_eq!(s, expected_score_final);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn test_concurrent_snapshot_replay_consistency() {
    let seed: u64 = 0xCAFEBABE;
    let commands = Arc::new(build_deterministic_command_stream(seed));
    let split = commands.len() / 3;

    let snapshot = {
        let mut eng = SimulationEngine::new(seed);
        for cmd in commands[..split].iter() {
            eng.submit_command(cmd.clone());
        }
        Arc::new(create_snapshot(&eng))
    };

    let mut expected_hash = String::new();
    {
        let mut eng = SimulationEngine::new(seed);
        for cmd in commands.iter() {
            eng.submit_command(cmd.clone());
        }
        expected_hash = hash_state(eng.state());
    }

    let expected = Arc::new(expected_hash);
    let mut handles = Vec::new();

    for thread_id in 0..16 {
        let snap = Arc::clone(&snapshot);
        let cmds = Arc::clone(&commands);
        let exp = Arc::clone(&expected);
        handles.push(tokio::spawn(async move {
            let (eng, results) = replay_from_snapshot(&snap, &cmds[split..]);
            let h = hash_state(eng.state());
            assert_eq!(h, *exp, "Thread {} snapshot replay hash mismatch", thread_id);
            results
        }));
    }

    let first_results = handles.remove(0).await.unwrap();
    for h in handles {
        let results = h.await.unwrap();
        assert_eq!(results, first_results, "Result mismatch across threads");
    }
}

#[tokio::test]
async fn test_checksum_matches_across_runs() {
    let seed: u64 = 12345;
    let commands = build_deterministic_command_stream(seed);

    let cs1 = compute_game_checksum(seed, &commands);
    let cs2 = compute_game_checksum(seed, &commands);
    assert_eq!(cs1, cs2, "Checksum must be deterministic");

    let cmds2 = build_deterministic_command_stream(seed);
    let cs3 = compute_game_checksum(seed, &cmds2);
    assert_eq!(cs1, cs3, "Same seed must produce same checksum");
}

#[test]
fn test_interleaved_pause_resume_freezes_time() {
    let seed: u64 = 99999;
    let mut eng = SimulationEngine::new(seed);

    let sequence = vec![
        Command::Pause { tick: 5000 },
        Command::Resume { tick: 5000 },
        Command::Pause { tick: 10000 },
        Command::Resume { tick: 50000 },
        Command::Pause { tick: 60000 },
        Command::Resume { tick: 100000 },
    ];

    for cmd in &sequence {
        let result = eng.submit_command(cmd.clone());
        assert!(matches!(result, CommandResult::Accepted),
            "Command {:?} rejected: {:?}", cmd, result);
    }

    assert_eq!(eng.state().sim_tick, 100000);
    assert!(!eng.state().paused);
}

#[test]
fn test_byte_identical_across_multiple_runs() {
    let seed: u64 = 0x12345678;
    let commands = build_deterministic_command_stream(seed);

    let mut hashes = Vec::new();
    let mut scores = Vec::new();
    let mut all_results = Vec::new();

    for _ in 0..10 {
        let mut eng = SimulationEngine::new(seed);
        let mut results = Vec::new();
        for cmd in &commands {
            results.push(eng.submit_command(cmd.clone()));
        }
        hashes.push(hash_state(eng.state()));
        scores.push(eng.score().final_score);
        all_results.push(results);
    }

    for w in hashes.windows(2) {
        assert_eq!(w[0], w[1], "Hashes differ between runs");
    }
    for w in scores.windows(2) {
        assert_eq!(w[0], w[1], "Scores differ between runs");
    }
    for w in all_results.windows(2) {
        assert_eq!(w[0], w[1], "Command results differ between runs");
    }
}

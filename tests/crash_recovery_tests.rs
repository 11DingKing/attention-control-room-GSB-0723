use attention_control_room::engine::hasher::hash_state;
use attention_control_room::engine::simulation::SimulationEngine;
use attention_control_room::engine::snapshot::{create_snapshot, restore_snapshot};
use attention_control_room::engine::types::*;
use attention_control_room::storage::Storage;

#[test]
fn test_crash_recovery_from_snapshot() {
    let seed: u64 = 0xC0A5;
    let seed = seed.wrapping_mul(0x12345);

    let commands = vec![
        Command::Pause { tick: 5000 },
        Command::Resume { tick: 8000 },
        Command::Pause { tick: 15000 },
        Command::Resume { tick: 20000 },
    ];

    let mut full_engine = SimulationEngine::new(seed);
    for cmd in &commands {
        full_engine.submit_command(cmd.clone());
    }
    let expected_hash = hash_state(full_engine.state());
    let expected_score = full_engine.score();

    let mut crash_engine = SimulationEngine::new(seed);
    crash_engine.submit_command(commands[0].clone());
    crash_engine.submit_command(commands[1].clone());

    let snapshot = create_snapshot(&crash_engine);
    let snap_json = serde_json::to_string(&snapshot).unwrap();

    let restored_snapshot: GameSnapshot = serde_json::from_str(&snap_json).unwrap();
    let mut recovered = restore_snapshot(&restored_snapshot);

    let snap_hash = recovered.state_hash();
    assert_eq!(snap_hash, snapshot.state_hash, "Snapshot hash must be preserved through serialization");

    recovered.submit_command(commands[2].clone());
    recovered.submit_command(commands[3].clone());

    let final_hash = hash_state(recovered.state());
    assert_eq!(final_hash, expected_hash,
        "Crash recovery must produce identical final state");
    assert_eq!(recovered.score().final_score, expected_score.final_score);
}

#[test]
fn test_sqlite_persistence_and_recovery() {
    let storage = Storage::new_in_memory().unwrap();
    let seed: u64 = 0x9E95;
    let seed = seed.wrapping_mul(777);
    let game_id = format!("crash_test_{}", seed);

    let mut eng = SimulationEngine::new(seed);
    let initial_state_json = serde_json::to_string(eng.state()).unwrap();
    storage.create_game(&game_id, seed, &initial_state_json).unwrap();

    let commands = vec![
        Command::Pause { tick: 3000 },
        Command::Resume { tick: 7000 },
    ];

    for cmd in &commands {
        let result = eng.submit_command(cmd.clone());
        let cmd_json = serde_json::to_string(cmd).unwrap();
        let res_json = serde_json::to_string(&result).unwrap();
        storage.save_command(
            &game_id,
            eng.state().last_command_sequence,
            &cmd_json,
            &res_json,
            &hash_state(eng.state()),
            eng.state().sim_tick,
        ).unwrap();
    }

    let snapshot = create_snapshot(&eng);
    let snap_json = serde_json::to_string(&snapshot).unwrap();
    storage.save_snapshot(&game_id, &snap_json, &snapshot.state_hash, eng.state().last_command_sequence).unwrap();

    drop(eng);

    let loaded_snap = storage.get_latest_snapshot(&game_id).unwrap().unwrap();
    let restored: GameSnapshot = serde_json::from_str(&loaded_snap.snapshot_json).unwrap();
    assert_eq!(restored.state_hash, loaded_snap.state_hash);

    let mut recovered = restore_snapshot(&restored);
    let h1 = recovered.state_hash();

    recovered.submit_command(Command::Pause { tick: 12000 });
    let h2 = recovered.state_hash();
    assert_ne!(h1, h2, "State should change after new command");

    let raw_cmds = storage.get_commands(&game_id).unwrap();
    assert_eq!(raw_cmds.len(), 2);
}

#[test]
fn test_recovery_after_every_command() {
    let seed: u64 = 424242;
    let commands: Vec<Command> = (0..50)
        .map(|i| {
            let tick = (i as u64 + 1) * 2000;
            if i % 5 == 0 {
                Command::Pause { tick }
            } else if i % 5 == 1 {
                Command::Resume { tick }
            } else {
                Command::Wait { event_id: 0, tick }
            }
        })
        .collect();

    let mut full = SimulationEngine::new(seed);
    for cmd in &commands {
        full.submit_command(cmd.clone());
    }
    let expected_hash = hash_state(full.state());

    for crash_point in 1..commands.len() {
        let mut incremental = SimulationEngine::new(seed);
        for cmd in &commands[..crash_point] {
            incremental.submit_command(cmd.clone());
        }

        let snap = create_snapshot(&incremental);
        let json = serde_json::to_string(&snap).unwrap();
        let deserialized: GameSnapshot = serde_json::from_str(&json).unwrap();

        let mut recovered = restore_snapshot(&deserialized);
        for cmd in &commands[crash_point..] {
            recovered.submit_command(cmd.clone());
        }

        let recovered_hash = hash_state(recovered.state());
        assert_eq!(recovered_hash, expected_hash,
            "Crash at command {}: hash mismatch", crash_point);
    }
}

#[test]
fn test_tamper_detection_via_checksum() {
    let seed: u64 = 0x7A49;
    let seed = seed.wrapping_mul(31337);

    let honest_commands = vec![
        Command::Pause { tick: 5000 },
        Command::Resume { tick: 10000 },
    ];

    let mut eng = SimulationEngine::new(seed);
    for cmd in &honest_commands {
        eng.submit_command(cmd.clone());
    }
    let checksum = attention_control_room::engine::audit::compute_game_checksum(seed, &honest_commands);

    let tampered_commands = vec![
        Command::Pause { tick: 5000 },
        Command::Resume { tick: 9999 },
    ];

    let tampered_checksum = attention_control_room::engine::audit::compute_game_checksum(seed, &tampered_commands);
    assert_ne!(checksum, tampered_checksum,
        "Tampered commands must produce different checksum");

    let result = attention_control_room::engine::audit::verify_game_integrity(
        seed, &tampered_commands, &checksum);
    assert!(result.is_err(), "Tampered data must fail verification");

    let result_ok = attention_control_room::engine::audit::verify_game_integrity(
        seed, &honest_commands, &checksum);
    assert!(result_ok.is_ok(), "Honest data must pass verification");
}

#[test]
fn test_snapshot_hash_stability_through_serialization() {
    for seed in [1u64, 42, 999, 0xDEAD, 0xBEEF] {
        let mut eng = SimulationEngine::new(seed);
        eng.advance_time(50000);

        let snap = create_snapshot(&eng);
        let json = serde_json::to_string(&snap).unwrap();
        let restored: GameSnapshot = serde_json::from_str(&json).unwrap();

        assert_eq!(snap.state_hash, restored.state_hash,
            "Snapshot hash for seed {} must survive serialization round-trip", seed);
        assert_eq!(snap.sim_tick, restored.sim_tick);
        assert_eq!(snap.seed, restored.seed);
        assert_eq!(snap.energy, restored.energy);
    }
}

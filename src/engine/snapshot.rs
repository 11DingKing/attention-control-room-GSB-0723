use crate::engine::hasher::hash_state;
use crate::engine::simulation::SimulationEngine;
use crate::engine::state::GameState;
use crate::engine::types::*;

pub fn create_snapshot(engine: &SimulationEngine) -> GameSnapshot {
    let state = engine.state();
    GameSnapshot {
        seed: state.seed,
        sim_tick: state.sim_tick,
        paused: state.paused,
        last_command_tick: state.last_command_tick,
        last_command_key: state.last_command_key.clone(),
        last_command_sequence: state.last_command_sequence,
        events: state.events.clone(),
        active_events: state.active_events.clone(),
        processed_event_ids: state.processed_event_ids.clone(),
        misclassified: state.misclassified.clone(),
        missed_event_ids: state.missed_event_ids.clone(),
        decoy_chase_count: state.decoy_chase_count,
        decoys_closed_count: state.decoys_closed_count,
        neutrals_waited_count: state.neutrals_waited_count,
        infinite_scrolls_closed_count: state.infinite_scrolls_closed_count,
        correct_classifications: state.correct_classifications,
        energy: state.energy,
        command_log: state.command_log.clone(),
        status: state.status,
        state_hash: hash_state(state),
    }
}

pub fn restore_snapshot(snapshot: &GameSnapshot) -> SimulationEngine {
    let mut state = GameState {
        seed: snapshot.seed,
        sim_tick: snapshot.sim_tick,
        paused: snapshot.paused,
        last_command_tick: snapshot.last_command_tick,
        last_command_key: snapshot.last_command_key.clone(),
        last_command_sequence: snapshot.last_command_sequence,
        events: snapshot.events.clone(),
        active_events: snapshot.active_events.clone(),
        processed_event_ids: snapshot.processed_event_ids.clone(),
        misclassified: snapshot.misclassified.clone(),
        missed_event_ids: snapshot.missed_event_ids.clone(),
        decoy_chase_count: snapshot.decoy_chase_count,
        decoys_closed_count: snapshot.decoys_closed_count,
        neutrals_waited_count: snapshot.neutrals_waited_count,
        infinite_scrolls_closed_count: snapshot.infinite_scrolls_closed_count,
        correct_classifications: snapshot.correct_classifications,
        energy: snapshot.energy,
        command_log: snapshot.command_log.clone(),
        status: snapshot.status,
        event_index: snapshot.events.len(),
    };

    state.event_index = snapshot
        .events
        .iter()
        .filter(|e| e.appear_tick <= snapshot.sim_tick)
        .count();

    SimulationEngine::from_state(state)
}

pub fn replay_from_snapshot(
    snapshot: &GameSnapshot,
    commands: &[Command],
) -> (SimulationEngine, Vec<CommandResult>) {
    let mut engine = restore_snapshot(snapshot);
    let results = engine.replay_commands(commands);
    (engine, results)
}

pub fn verify_snapshot_hash(snapshot: &GameSnapshot) -> bool {
    let engine = restore_snapshot(snapshot);
    let computed = engine.state_hash();
    computed == snapshot.state_hash
}

pub fn replay_full_game(seed: u64, commands: &[Command]) -> (SimulationEngine, Vec<CommandResult>) {
    let mut engine = SimulationEngine::new(seed);
    let results = engine.replay_commands(commands);
    (engine, results)
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReplayDelta {
    pub command_index: usize,
    pub expected_hash: String,
    pub actual_hash: String,
    pub command: Command,
}

pub fn replay_and_compare(
    seed: u64,
    commands: &[Command],
    checkpoint_hashes: &[(usize, String)],
) -> Result<Vec<String>, Vec<ReplayDelta>> {
    let mut engine = SimulationEngine::new(seed);
    let mut deltas = Vec::new();
    let mut hashes = Vec::new();

    let mut checkpoint_idx = 0;

    for (i, cmd) in commands.iter().enumerate() {
        engine.submit_command(cmd.clone());
        let hash = engine.state_hash();
        hashes.push(hash.clone());

        while checkpoint_idx < checkpoint_hashes.len()
            && checkpoint_hashes[checkpoint_idx].0 == i + 1
        {
            let expected = &checkpoint_hashes[checkpoint_idx].1;
            if *expected != hash {
                deltas.push(ReplayDelta {
                    command_index: i,
                    expected_hash: expected.clone(),
                    actual_hash: hash.clone(),
                    command: cmd.clone(),
                });
            }
            checkpoint_idx += 1;
        }
    }

    if deltas.is_empty() {
        Ok(hashes)
    } else {
        Err(deltas)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_snapshot_restore() {
        let mut engine = SimulationEngine::new(42);
        engine.submit_command(Command::Pause { tick: 5000 });
        let snapshot = create_snapshot(&engine);
        let hash1 = snapshot.state_hash.clone();

        let restored = restore_snapshot(&snapshot);
        let hash2 = restored.state_hash();
        assert_eq!(hash1, hash2);
    }

    #[test]
    fn test_snapshot_deterministic_replay() {
        let seed: u64 = 999;
        let commands = vec![
            Command::Pause { tick: 3000 },
            Command::Resume { tick: 5000 },
            Command::Pause { tick: 10000 },
            Command::Resume { tick: 15000 },
        ];

        let (eng1, _) = replay_full_game(seed, &commands);
        let hash1 = eng1.state_hash();

        let mut eng2 = SimulationEngine::new(seed);
        eng2.submit_command(commands[0].clone());
        eng2.submit_command(commands[1].clone());
        let snap = create_snapshot(&eng2);
        let (eng2_restored, _) = replay_from_snapshot(&snap, &commands[2..]);

        assert_eq!(eng2_restored.state_hash(), hash1);
    }

    #[test]
    fn test_snapshot_hash_verification() {
        let mut engine = SimulationEngine::new(42);
        engine.submit_command(Command::Pause { tick: 5000 });
        let mut snapshot = create_snapshot(&engine);
        assert!(verify_snapshot_hash(&snapshot));

        snapshot.energy = 99999;
        assert!(!verify_snapshot_hash(&snapshot));
    }
}

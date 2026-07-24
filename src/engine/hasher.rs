use sha2::{Digest, Sha256};

use crate::engine::state::GameState;
use crate::engine::types::*;

pub fn hash_state(state: &GameState) -> String {
    let mut hasher = Sha256::new();

    hasher.update(b"ACR_V1|");
    hasher.update(state.seed.to_le_bytes());
    hasher.update(b"|");
    hasher.update(state.sim_tick.to_le_bytes());
    hasher.update(b"|");
    hasher.update(if state.paused { &[1u8] } else { &[0u8] });
    hasher.update(b"|");
    hasher.update(state.last_command_tick.to_le_bytes());
    hasher.update(b"|");
    hasher.update(state.last_command_sequence.to_le_bytes());
    hasher.update(b"|");

    if let Some(ref key) = state.last_command_key {
        hasher.update(key.as_bytes());
    }
    hasher.update(b"|");

    hasher.update(state.events.len().to_le_bytes());
    for ev in &state.events {
        hasher.update(ev.id.to_le_bytes());
        hasher.update([ev.stimulus_type as u8]);
        hasher.update(ev.appear_tick.to_le_bytes());
        hasher.update(ev.lifetime_ms.to_le_bytes());
        if let Some(label) = ev.correct_label {
            hasher.update(&[1u8, label as u8]);
        } else {
            hasher.update(&[0u8]);
        }
    }
    hasher.update(b"|");

    hasher.update(state.active_events.len().to_le_bytes());
    for ae in &state.active_events {
        hasher.update(ae.event.id.to_le_bytes());
        hasher.update([ae.status as u8]);
        hasher.update(ae.scroll_press_accumulated_ms.to_le_bytes());
        if let Some(end_tick) = ae.scroll_press_last_end_tick {
            hasher.update(&[1u8]);
            hasher.update(end_tick.to_le_bytes());
        } else {
            hasher.update(&[0u8]);
        }
    }
    hasher.update(b"|");

    hasher.update(state.processed_event_ids.len().to_le_bytes());
    let mut sorted_processed = state.processed_event_ids.clone();
    sorted_processed.sort();
    for id in &sorted_processed {
        hasher.update(id.to_le_bytes());
    }
    hasher.update(b"|");

    hasher.update(state.misclassified.len().to_le_bytes());
    let mut sorted_mis = state.misclassified.clone();
    sorted_mis.sort_by_key(|(id, _)| *id);
    for (id, label) in &sorted_mis {
        hasher.update(id.to_le_bytes());
        hasher.update(&[*label as u8]);
    }
    hasher.update(b"|");

    hasher.update(state.missed_event_ids.len().to_le_bytes());
    let mut sorted_missed = state.missed_event_ids.clone();
    sorted_missed.sort();
    for id in &sorted_missed {
        hasher.update(id.to_le_bytes());
    }
    hasher.update(b"|");

    hasher.update(state.decoy_chase_count.to_le_bytes());
    hasher.update(state.decoys_closed_count.to_le_bytes());
    hasher.update(state.neutrals_waited_count.to_le_bytes());
    hasher.update(state.infinite_scrolls_closed_count.to_le_bytes());
    hasher.update(state.correct_classifications.to_le_bytes());
    hasher.update(state.energy.to_le_bytes());
    hasher.update([state.status as u8]);
    hasher.update(state.event_index.to_le_bytes());

    hex::encode(hasher.finalize())
}

pub fn hash_commands(commands: &[Command]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"CMD_V1|");
    hasher.update(commands.len().to_le_bytes());
    for cmd in commands {
        hasher.update(serialize_command(cmd).as_bytes());
        hasher.update(b"|");
    }
    hex::encode(hasher.finalize())
}

fn serialize_command(cmd: &Command) -> String {
    match cmd {
        Command::Classify { event_id, label, tick } => {
            format!("C:{}:{}:{}", event_id, *label as u8, tick)
        }
        Command::Wait { event_id, tick } => format!("W:{}:{}", event_id, tick),
        Command::CloseDecoy { event_id, tick, press_duration_ms } => {
            format!("D:{}:{}:{}", event_id, tick, press_duration_ms)
        }
        Command::Pause { tick } => format!("P:{}", tick),
        Command::Resume { tick } => format!("R:{}", tick),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hash_deterministic() {
        let s1 = GameState::new(42);
        let s2 = GameState::new(42);
        assert_eq!(hash_state(&s1), hash_state(&s2));
    }

    #[test]
    fn test_hash_different_seeds() {
        let s1 = GameState::new(1);
        let s2 = GameState::new(2);
        assert_ne!(hash_state(&s1), hash_state(&s2));
    }

    #[test]
    fn test_hash_changes_after_action() {
        let mut s1 = GameState::new(42);
        let h1 = hash_state(&s1);
        s1.sim_tick = 100;
        let h2 = hash_state(&s1);
        assert_ne!(h1, h2);
    }
}

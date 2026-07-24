use crate::simulation::hash::hash_state;
use crate::simulation::types::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: String,
    pub session_id: String,
    pub seq: u64,
    pub logical_clock: u64,
    pub state_bytes: Vec<u8>,
    pub state_hash: String,
    pub created_at_unix_ms: u64,
}

pub fn create_snapshot(state: &State) -> Snapshot {
    use std::time::{SystemTime, UNIX_EPOCH};
    let id = uuid::Uuid::new_v4().to_string();
    let state_bytes =
        bincode::serialize(state).expect("state serialization must succeed");
    let state_hash = hash_state(state);
    let created_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    Snapshot {
        id,
        session_id: state.session_id.clone(),
        seq: state.next_seq,
        logical_clock: state.logical_clock,
        state_bytes,
        state_hash,
        created_at_unix_ms: created_at,
    }
}

pub fn restore_snapshot(snap: &Snapshot) -> Result<State, String> {
    let state: State = bincode::deserialize(&snap.state_bytes)
        .map_err(|e| format!("snapshot deserialization failed: {}", e))?;
    let computed = hash_state(&state);
    if computed != snap.state_hash {
        return Err(format!(
            "snapshot hash mismatch: expected {}, got {}",
            snap.state_hash, computed
        ));
    }
    Ok(state)
}

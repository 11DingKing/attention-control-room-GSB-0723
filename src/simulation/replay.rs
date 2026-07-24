use crate::config::Config;
use crate::simulation::hash::hash_state;
use crate::simulation::snapshot::Snapshot;
use crate::simulation::types::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReplayResult {
    pub matches: bool,
    pub final_state_hash: String,
    pub expected_hash: Option<String>,
    pub commands_replayed: u64,
    pub accepted: u64,
    pub rejected: u64,
    pub divergence_seq: Option<u64>,
    pub divergence_reason: Option<String>,
    pub final_score: Score,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TamperInfo {
    pub seq: u64,
    pub kind: String,
    pub expected_hash: String,
    pub computed_hash: String,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VerificationResult {
    pub valid: bool,
    pub final_state_hash: String,
    pub events_count: u64,
    pub commands_count: u64,
    pub tampered_entries: Vec<TamperInfo>,
    pub checksum: String,
}

pub fn replay_from_snapshot(
    snap: &Snapshot,
    commands: &[CommandEnvelope],
    expected_final_hash: Option<&str>,
    config: &Config,
) -> Result<ReplayResult, String> {
    let mut state = crate::simulation::snapshot::restore_snapshot(snap)?;
    let mut accepted = 0u64;
    let mut rejected = 0u64;
    let mut divergence_seq: Option<u64> = None;
    let mut divergence_reason: Option<String> = None;

    for env in commands {
        let hash_before = hash_state(&state);
        let result = crate::simulation::engine::process_command(
            &mut state,
            env.clone(),
            config,
        );
        if result.accepted {
            accepted += 1;
            let expected_before = state
                .command_log
                .last()
                .map(|c| c.state_hash_before.clone());
            if let Some(exp) = expected_before {
                if exp != hash_before && divergence_seq.is_none() {
                    divergence_seq = Some(env.seq);
                    divergence_reason = Some(format!(
                        "hash before mismatch at seq {}: expected {}, got {}",
                        env.seq, exp, hash_before
                    ));
                }
            }
        } else {
            rejected += 1;
        }
    }

    let final_hash = hash_state(&state);
    let matches = match expected_final_hash {
        Some(eh) => final_hash == eh && divergence_seq.is_none(),
        None => divergence_seq.is_none(),
    };

    Ok(ReplayResult {
        matches,
        final_state_hash: final_hash,
        expected_hash: expected_final_hash.map(|s| s.to_string()),
        commands_replayed: commands.len() as u64,
        accepted,
        rejected,
        divergence_seq,
        divergence_reason,
        final_score: state.score.clone(),
    })
}

pub fn replay_full(
    seed: [u8; 32],
    session_id: &str,
    commands: &[CommandEnvelope],
    config: &Config,
) -> (State, Vec<CommandResult>) {
    let mut state = crate::simulation::engine::initial_state_at(
        session_id.to_string(),
        seed,
        config,
        0,
    );
    let mut results = Vec::with_capacity(commands.len());
    for env in commands {
        let r = crate::simulation::engine::process_command(
            &mut state,
            env.clone(),
            config,
        );
        results.push(r);
    }
    (state, results)
}

pub fn verify_full_session(
    seed: [u8; 32],
    session_id: &str,
    commands: &[CommandEnvelope],
    expected_final_hash: &str,
    config: &Config,
) -> VerificationResult {
    let (state, _results) = replay_full(seed, session_id, commands, config);
    let final_hash = hash_state(&state);
    let mut tampered = Vec::new();

    if final_hash != expected_final_hash {
        tampered.push(TamperInfo {
            seq: u64::MAX,
            kind: "final_state".to_string(),
            expected_hash: expected_final_hash.to_string(),
            computed_hash: final_hash.clone(),
            detail: "final state hash mismatch".to_string(),
        });
    }

    let mut running_hash = crate::simulation::hash::GENESIS_HASH.to_string();
    for (idx, cmd) in state.command_log.iter().enumerate() {
        let entry_bytes = serde_json::to_vec(cmd).unwrap_or_default();
        let entry_hash = crate::simulation::hash::hash_bytes(&entry_bytes);
        running_hash = crate::simulation::hash::chain_hash_with_seq(
            &running_hash,
            idx as u64,
            &entry_hash,
        );
    }

    VerificationResult {
        valid: tampered.is_empty(),
        final_state_hash: final_hash,
        events_count: state.event_log.len() as u64,
        commands_count: state.command_log.len() as u64,
        tampered_entries: tampered,
        checksum: running_hash,
    }
}

pub fn locate_tampering(
    seed: [u8; 32],
    session_id: &str,
    commands: &[CommandEnvelope],
    reference_hashes: &[(u64, String)],
    config: &Config,
) -> Vec<TamperInfo> {
    let (_state, results) = replay_full(seed, session_id, commands, config);
    let mut tampered = Vec::new();

    for (seq, expected_hash) in reference_hashes {
        if let Some(r) = results.iter().find(|r| r.seq == *seq) {
            if &r.state_hash != expected_hash {
                tampered.push(TamperInfo {
                    seq: *seq,
                    kind: "state_hash".to_string(),
                    expected_hash: expected_hash.clone(),
                    computed_hash: r.state_hash.clone(),
                    detail: format!("state hash mismatch at seq {}", seq),
                });
            }
        }
    }

    tampered
}

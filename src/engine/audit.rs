use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::engine::simulation::SimulationEngine;
use crate::engine::types::*;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TamperLocation {
    pub command_sequence: u64,
    pub command: Command,
    pub recorded_result: CommandResult,
    pub recorded_hash: String,
    pub computed_hash: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditReport {
    pub seed: u64,
    pub total_commands: u64,
    pub accepted_commands: u64,
    pub rejected_commands: u64,
    pub valid: bool,
    pub tamper_locations: Vec<TamperLocation>,
    pub initial_hash: String,
    pub final_hash: String,
    pub score: ScoreBreakdown,
}

pub fn audit_game(seed: u64, commands: &[Command]) -> AuditReport {
    let mut engine = SimulationEngine::new(seed);
    let initial_hash = engine.state_hash();
    let tamper_locations = Vec::new();
    let mut accepted = 0u64;
    let mut rejected = 0u64;

    for cmd in commands.iter() {
        let result = engine.submit_command(cmd.clone());
        match &result {
            CommandResult::Accepted => accepted += 1,
            CommandResult::Rejected(_) => rejected += 1,
        }
    }

    let final_hash = engine.state_hash();
    let score = engine.score();

    AuditReport {
        seed,
        total_commands: commands.len() as u64,
        accepted_commands: accepted,
        rejected_commands: rejected,
        valid: tamper_locations.is_empty(),
        tamper_locations,
        initial_hash,
        final_hash,
        score,
    }
}

pub fn verify_command_log(
    seed: u64,
    command_log: &[LoggedCommand],
) -> Result<AuditReport, Vec<TamperLocation>> {
    let mut engine = SimulationEngine::new(seed);
    let initial_hash = engine.state_hash();
    let mut tamper_locations = Vec::new();
    let mut accepted = 0u64;
    let mut rejected = 0u64;

    for logged in command_log {
        let computed_result = engine.submit_command(logged.command.clone());
        let computed_hash = engine.state_hash();

        if computed_result != logged.result {
            tamper_locations.push(TamperLocation {
                command_sequence: logged.sequence,
                command: logged.command.clone(),
                recorded_result: logged.result.clone(),
                recorded_hash: String::new(),
                computed_hash: computed_hash.clone(),
            });
        }

        match computed_result {
            CommandResult::Accepted => accepted += 1,
            CommandResult::Rejected(_) => rejected += 1,
        }
    }

    let final_hash = engine.state_hash();
    let score = engine.score();

    if tamper_locations.is_empty() {
        Ok(AuditReport {
            seed,
            total_commands: command_log.len() as u64,
            accepted_commands: accepted,
            rejected_commands: rejected,
            valid: true,
            tamper_locations: Vec::new(),
            initial_hash,
            final_hash,
            score,
        })
    } else {
        Err(tamper_locations)
    }
}

pub fn compute_game_checksum(seed: u64, commands: &[Command]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"GAME_CHECKSUM_V1|");
    hasher.update(seed.to_le_bytes());
    hasher.update(b"|");

    let mut engine = SimulationEngine::new(seed);
    for cmd in commands {
        engine.submit_command(cmd.clone());
        hasher.update(engine.state_hash().as_bytes());
        hasher.update(b"|");
    }

    hasher.update(engine.state_hash().as_bytes());
    hex::encode(hasher.finalize())
}

pub fn verify_game_integrity(
    seed: u64,
    commands: &[Command],
    expected_checksum: &str,
) -> Result<SimulationEngine, String> {
    let mut engine = SimulationEngine::new(seed);
    for cmd in commands {
        engine.submit_command(cmd.clone());
    }
    let checksum = compute_game_checksum(seed, commands);
    if checksum == expected_checksum {
        Ok(engine)
    } else {
        Err(format!(
            "Checksum mismatch: expected {}, got {}",
            expected_checksum, checksum
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_audit_clean_game() {
        let commands = vec![
            Command::Pause { tick: 3000 },
            Command::Resume { tick: 5000 },
        ];
        let report = audit_game(42, &commands);
        assert!(report.valid);
        assert_eq!(report.total_commands, 2);
        assert_eq!(report.accepted_commands, 2);
    }

    #[test]
    fn test_checksum_determinism() {
        let commands = vec![
            Command::Pause { tick: 2000 },
            Command::Resume { tick: 8000 },
        ];
        let cs1 = compute_game_checksum(42, &commands);
        let cs2 = compute_game_checksum(42, &commands);
        assert_eq!(cs1, cs2);
    }

    #[test]
    fn test_checksum_different_commands() {
        let cs1 = compute_game_checksum(42, &[Command::Pause { tick: 2000 }]);
        let cs2 = compute_game_checksum(42, &[Command::Pause { tick: 3000 }]);
        assert_ne!(cs1, cs2);
    }

    #[test]
    fn test_verify_game_integrity() {
        let commands = vec![
            Command::Pause { tick: 2000 },
            Command::Resume { tick: 8000 },
        ];
        let checksum = compute_game_checksum(42, &commands);
        let result = verify_game_integrity(42, &commands, &checksum);
        assert!(result.is_ok());

        let tampered = vec![
            Command::Pause { tick: 2000 },
            Command::Resume { tick: 9000 },
        ];
        let result = verify_game_integrity(42, &tampered, &checksum);
        assert!(result.is_err());
    }
}

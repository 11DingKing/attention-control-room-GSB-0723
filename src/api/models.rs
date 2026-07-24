use serde::{Deserialize, Serialize};

use crate::engine::types::*;

#[derive(Debug, Deserialize)]
pub struct CreateGameRequest {
    pub seed: u64,
}

#[derive(Debug, Serialize)]
pub struct CreateGameResponse {
    pub game_id: String,
    pub seed: u64,
    pub state_hash: String,
    pub total_events: u64,
}

#[derive(Debug, Deserialize)]
pub struct SubmitCommandRequest {
    pub command: CommandRequest,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
pub enum CommandRequest {
    Classify {
        event_id: u64,
        label: char,
        tick: u64,
    },
    Wait {
        event_id: u64,
        tick: u64,
    },
    CloseDecoy {
        event_id: u64,
        tick: u64,
        press_duration_ms: u64,
    },
    Pause {
        tick: u64,
    },
    Resume {
        tick: u64,
    },
}

impl CommandRequest {
    pub fn to_command(&self) -> Command {
        match self {
            CommandRequest::Classify { event_id, label, tick } => Command::Classify {
                event_id: *event_id,
                label: *label,
                tick: *tick,
            },
            CommandRequest::Wait { event_id, tick } => Command::Wait {
                event_id: *event_id,
                tick: *tick,
            },
            CommandRequest::CloseDecoy { event_id, tick, press_duration_ms } => {
                Command::CloseDecoy {
                    event_id: *event_id,
                    tick: *tick,
                    press_duration_ms: *press_duration_ms,
                }
            }
            CommandRequest::Pause { tick } => Command::Pause { tick: *tick },
            CommandRequest::Resume { tick } => Command::Resume { tick: *tick },
        }
    }
}

#[derive(Debug, Serialize)]
pub struct SubmitCommandResponse {
    pub accepted: bool,
    pub result: CommandResult,
    pub state_hash: String,
    pub sim_tick: u64,
    pub score: Option<ScoreBreakdown>,
}

#[derive(Debug, Serialize)]
pub struct GameStateResponse {
    pub game_id: String,
    pub seed: u64,
    pub sim_tick: u64,
    pub paused: bool,
    pub status: GameStatus,
    pub state_hash: String,
    pub score: ScoreBreakdown,
    pub active_events: Vec<ActiveEventState>,
    pub energy: i32,
}

#[derive(Debug, Serialize)]
pub struct EventsResponse {
    pub events: Vec<StimulusEvent>,
    pub active: Vec<ActiveEventState>,
    pub since_tick: u64,
    pub current_tick: u64,
}

#[derive(Debug, Serialize)]
pub struct SnapshotResponse {
    pub snapshot_id: i64,
    pub game_id: String,
    pub snapshot: GameSnapshot,
}

#[derive(Debug, Deserialize)]
pub struct ReplayRequest {
    pub snapshot_id: Option<i64>,
    pub commands: Vec<CommandRequest>,
}

#[derive(Debug, Serialize)]
pub struct ReplayResponse {
    pub results: Vec<CommandResult>,
    pub final_state_hash: String,
    pub final_score: ScoreBreakdown,
    pub sim_tick: u64,
}

#[derive(Debug, Serialize)]
pub struct AuditResponse {
    pub valid: bool,
    pub seed: u64,
    pub initial_hash: String,
    pub final_hash: String,
    pub total_commands: u64,
    pub accepted_commands: u64,
    pub rejected_commands: u64,
    pub tamper_locations: Vec<TamperInfo>,
    pub first_tamper_at: Option<u64>,
    pub score: ScoreBreakdown,
    pub disclaimer: String,
}

#[derive(Debug, Serialize)]
pub struct TamperInfo {
    pub command_sequence: u64,
    pub command_type: String,
    pub command_tick: u64,
    pub issue: String,
    pub tamper_kind: String,
    pub recorded_result: Option<String>,
    pub expected_result: Option<String>,
    pub recorded_hash: Option<String>,
    pub expected_hash: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ChecksumResponse {
    pub game_id: String,
    pub checksum: String,
    pub state_hash: String,
}

#[derive(Debug, Serialize)]
pub struct ErrorResponse {
    pub error: String,
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct CommandLogResponse {
    pub game_id: String,
    pub commands: Vec<LoggedCommand>,
    pub total: u64,
}

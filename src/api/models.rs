use crate::simulation::types::*;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
pub struct CreateSessionRequest {
    pub seed: Option<String>,
    pub duration_ms: Option<u64>,
}

#[derive(Serialize)]
pub struct CreateSessionResponse {
    pub session_id: String,
    pub seed: String,
    pub duration_ms: u64,
    pub initial_state_hash: String,
    pub initial_events: Vec<StimulusEvent>,
    pub next_seq: u64,
}

#[derive(Deserialize)]
pub struct CommandRequest {
    pub seq: u64,
    pub logical_clock: u64,
    #[serde(flatten)]
    pub command: CommandPayload,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "command_type", rename_all = "snake_case")]
pub enum CommandPayload {
    Classify { event_id: u64, choice: u8 },
    Wait { until_clock: u64 },
    CloseDecoy { event_id: u64 },
    Pause,
    Resume,
    ScrollPress { event_id: u64 },
    ScrollRelease,
}

impl CommandPayload {
    pub fn to_command(&self) -> Command {
        match self {
            CommandPayload::Classify { event_id, choice } => {
                Command::Classify { event_id: *event_id, choice: *choice }
            }
            CommandPayload::Wait { until_clock } => Command::Wait { until_clock: *until_clock },
            CommandPayload::CloseDecoy { event_id } => Command::CloseDecoy { event_id: *event_id },
            CommandPayload::Pause => Command::Pause,
            CommandPayload::Resume => Command::Resume,
            CommandPayload::ScrollPress { event_id } => Command::ScrollPress { event_id: *event_id },
            CommandPayload::ScrollRelease => Command::ScrollRelease,
        }
    }
}

#[derive(Serialize)]
pub struct CommandResponse {
    pub accepted: bool,
    pub seq: u64,
    pub logical_clock: u64,
    pub new_events: Vec<StimulusEvent>,
    pub expired_events: Vec<StimulusEvent>,
    pub rejection_reason: Option<RejectionReason>,
    pub state_hash: String,
    pub score: Score,
    pub session_finished: bool,
    pub finish_reason: Option<String>,
    pub disclaimer: String,
}

#[derive(Serialize)]
pub struct SessionStateResponse {
    pub session_id: String,
    pub logical_clock: u64,
    pub paused: bool,
    pub next_seq: u64,
    pub energy: i32,
    pub status: String,
    pub finish_reason: Option<String>,
    pub active_events: Vec<StimulusEvent>,
    pub score: Score,
    pub state_hash: String,
    pub disclaimer: String,
}

#[derive(Serialize)]
pub struct EventsResponse {
    pub session_id: String,
    pub events: Vec<StimulusEvent>,
    pub count: usize,
}

#[derive(Serialize)]
pub struct SnapshotResponse {
    pub snapshot_id: String,
    pub session_id: String,
    pub seq: u64,
    pub logical_clock: u64,
    pub state_hash: String,
    pub created_at: u64,
}

#[derive(Serialize)]
pub struct SnapshotListResponse {
    pub snapshots: Vec<SnapshotResponse>,
}

#[derive(Deserialize)]
pub struct ReplayRequest {
    pub snapshot_id: Option<String>,
    pub commands: Option<Vec<CommandRequest>>,
    pub expected_final_hash: Option<String>,
}

#[derive(Serialize)]
pub struct ReplayResponse {
    pub matches: bool,
    pub final_state_hash: String,
    pub expected_hash: Option<String>,
    pub commands_replayed: u64,
    pub accepted: u64,
    pub rejected: u64,
    pub divergence_seq: Option<u64>,
    pub divergence_reason: Option<String>,
    pub final_score: Score,
    pub disclaimer: String,
}

#[derive(Serialize)]
pub struct ChecksumResponse {
    pub session_id: String,
    pub checksum: String,
    pub final_state_hash: Option<String>,
    pub events_count: u64,
    pub commands_count: u64,
    pub final_score: Option<Score>,
    pub disclaimer: String,
}

#[derive(Serialize)]
pub struct VerifyResponse {
    pub valid: bool,
    pub final_state_hash: String,
    pub events_count: u64,
    pub commands_count: u64,
    pub tampered_entries: Vec<TamperEntry>,
    pub checksum: String,
    pub disclaimer: String,
}

#[derive(Serialize)]
pub struct TamperEntry {
    pub seq: u64,
    pub kind: String,
    pub expected_hash: String,
    pub computed_hash: String,
    pub detail: String,
}

#[derive(Serialize)]
pub struct ScoreResponse {
    pub session_id: String,
    pub score: Score,
    pub health_education: String,
    pub disclaimer: String,
}

pub const DISCLAIMER: &str =
    "本系统输出仅供注意力健康教育参考，不构成任何医学诊断。如有注意力相关健康问题，请咨询专业医生。";

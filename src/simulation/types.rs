use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SESSION_DURATION_MS: u64 = 7 * 60 * 1000;
pub const INITIAL_ENERGY: u32 = 100;
pub const TARGET_LIFETIME_MS: u64 = 5000;
pub const DECOY_LIFETIME_MS: u64 = 8000;
pub const NEUTRAL_LIFETIME_MS: u64 = 3000;
pub const SCROLL_PRESS_REQUIRED_MS: u64 = 2000;
pub const ENERGY_COST_CLASSIFY: i32 = 3;
pub const ENERGY_COST_CLOSE_DECOY: i32 = 1;
pub const ENERGY_COST_SCROLL_PER_MS: f64 = 1.0 / 400.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StimulusType {
    Target,
    Decoy,
    InfiniteScroll,
    Neutral,
}

impl std::fmt::Display for StimulusType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StimulusType::Target => write!(f, "target"),
            StimulusType::Decoy => write!(f, "decoy"),
            StimulusType::InfiniteScroll => write!(f, "infinite_scroll"),
            StimulusType::Neutral => write!(f, "neutral"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum StimulusData {
    Target { correct_choice: u8, num_choices: u8 },
    Decoy,
    InfiniteScroll,
    Neutral,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum StimulusStatus {
    Active,
    Classified { choice: u8, correct: bool, at_clock: u64 },
    Missed { at_clock: u64 },
    Closed { at_clock: u64 },
    Dismissed { at_clock: u64 },
    ScrollClosed { at_clock: u64, press_ms: u64 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StimulusEvent {
    pub id: u64,
    pub stim_type: StimulusType,
    pub data: StimulusData,
    pub appears_at: u64,
    pub expires_at: u64,
    pub status: StimulusStatus,
    pub scroll_press_accumulated_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Command {
    Classify { event_id: u64, choice: u8 },
    Wait { until_clock: u64 },
    CloseDecoy { event_id: u64 },
    Pause,
    Resume,
    ScrollPress { event_id: u64 },
    ScrollRelease,
}

impl Command {
    pub fn type_name(&self) -> &'static str {
        match self {
            Command::Classify { .. } => "classify",
            Command::Wait { .. } => "wait",
            Command::CloseDecoy { .. } => "close_decoy",
            Command::Pause => "pause",
            Command::Resume => "resume",
            Command::ScrollPress { .. } => "scroll_press",
            Command::ScrollRelease => "scroll_release",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommandEnvelope {
    pub seq: u64,
    pub logical_clock: u64,
    pub command: Command,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RejectionReason {
    DuplicateSeq { seq: u64 },
    SeqGap { expected: u64, got: u64 },
    TimeTravel { current_clock: u64, attempted: u64 },
    SessionFinished,
    NotPaused,
    AlreadyPaused,
    EventNotFound { event_id: u64 },
    EventNotActive { event_id: u64 },
    WrongEventType { event_id: u64, expected: String, got: String },
    InvalidChoice { choice: u8, max: u8 },
    AlreadyPressing { event_id: u64 },
    NotPressing,
    ScrollEventMismatch { pressed: u64, requested: u64 },
    ClockOverflow,
}

impl std::fmt::Display for RejectionReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RejectionReason::DuplicateSeq { seq } => write!(f, "duplicate seq {}", seq),
            RejectionReason::SeqGap { expected, got } => {
                write!(f, "seq gap: expected {}, got {}", expected, got)
            }
            RejectionReason::TimeTravel {
                current_clock,
                attempted,
            } => write!(
                f,
                "time travel: current_clock={}, attempted={}",
                current_clock, attempted
            ),
            RejectionReason::SessionFinished => write!(f, "session already finished"),
            RejectionReason::NotPaused => write!(f, "cannot resume: not paused"),
            RejectionReason::AlreadyPaused => write!(f, "already paused"),
            RejectionReason::EventNotFound { event_id } => {
                write!(f, "event {} not found", event_id)
            }
            RejectionReason::EventNotActive { event_id } => {
                write!(f, "event {} not active", event_id)
            }
            RejectionReason::WrongEventType {
                event_id,
                expected,
                got,
            } => write!(
                f,
                "event {} is {} not {}",
                event_id, got, expected
            ),
            RejectionReason::InvalidChoice { choice, max } => {
                write!(f, "invalid choice {} (max {})", choice, max)
            }
            RejectionReason::AlreadyPressing { event_id } => {
                write!(f, "already pressing scroll event {}", event_id)
            }
            RejectionReason::NotPressing => write!(f, "not pressing any scroll"),
            RejectionReason::ScrollEventMismatch { pressed, requested } => write!(
                f,
                "scroll event mismatch: pressing {}, requested {}",
                pressed, requested
            ),
            RejectionReason::ClockOverflow => write!(f, "clock overflow"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RejectedCommand {
    pub seq: u64,
    pub logical_clock: u64,
    pub command: Command,
    pub reason: RejectionReason,
    pub at_clock: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AcceptedCommand {
    pub seq: u64,
    pub logical_clock: u64,
    pub command: Command,
    pub state_hash_before: String,
    pub state_hash_after: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Score {
    pub targets_total: u32,
    pub targets_correct: u32,
    pub targets_incorrect: u32,
    pub targets_missed: u32,
    pub decoys_total: u32,
    pub decoys_chased: u32,
    pub decoys_closed: u32,
    pub scrolls_total: u32,
    pub scrolls_closed: u32,
    pub scrolls_chased: u32,
    pub neutrals_total: u32,
    pub neutrals_interacted: u32,
    pub energy_remaining: u32,
    pub energy_drained_scroll: u32,
    pub accuracy_pct: f64,
    pub composite_score: i32,
    pub finished: bool,
    pub finish_reason: Option<String>,
}

impl Score {
    pub fn initial(energy: u32) -> Self {
        Self {
            targets_total: 0,
            targets_correct: 0,
            targets_incorrect: 0,
            targets_missed: 0,
            decoys_total: 0,
            decoys_chased: 0,
            decoys_closed: 0,
            scrolls_total: 0,
            scrolls_closed: 0,
            scrolls_chased: 0,
            neutrals_total: 0,
            neutrals_interacted: 0,
            energy_remaining: energy,
            energy_drained_scroll: 0,
            accuracy_pct: 0.0,
            composite_score: 0,
            finished: false,
            finish_reason: None,
        }
    }

    pub fn recompute(&mut self) {
        self.accuracy_pct = if self.targets_total > 0 {
            (self.targets_correct as f64 / self.targets_total as f64) * 100.0
        } else {
            0.0
        };
        let accuracy_pts = self.targets_correct as i32 * 10;
        let miss_penalty = self.targets_missed as i32 * 10;
        let incorrect_penalty = self.targets_incorrect as i32 * 5;
        let decoy_penalty =
            (self.decoys_chased + self.scrolls_chased) as i32 * 20;
        let neutral_penalty = self.neutrals_interacted as i32 * 5;
        let close_bonus =
            (self.decoys_closed + self.scrolls_closed) as i32 * 5;
        let energy_bonus = self.energy_remaining as i32 * 2;
        self.composite_score = accuracy_pts
            - miss_penalty
            - incorrect_penalty
            - decoy_penalty
            - neutral_penalty
            + close_bonus
            + energy_bonus;
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScrollPressState {
    pub event_id: u64,
    pub started_at: u64,
    pub accumulated_before_start_ms: u64,
}

impl ScrollPressState {
    pub fn accumulated_ms(&self, current_clock: u64) -> u64 {
        self.accumulated_before_start_ms + (current_clock - self.started_at)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScheduledEvent {
    pub appears_at: u64,
    pub stim_type: StimulusType,
    pub data: StimulusData,
    pub lifetime_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SessionStatus {
    Running,
    Finished { reason: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub session_id: String,
    pub seed: [u8; 32],
    pub created_at_unix_ms: u64,
    pub duration_ms: u64,
    pub logical_clock: u64,
    pub paused: bool,
    pub next_event_id: u64,
    pub next_seq: u64,
    pub energy: i32,
    pub status: SessionStatus,
    pub active_events: BTreeMap<u64, StimulusEvent>,
    pub event_log: Vec<StimulusEvent>,
    pub command_log: Vec<AcceptedCommand>,
    pub rejections: Vec<RejectedCommand>,
    pub score: Score,
    pub scroll_press: Option<ScrollPressState>,
    pub schedule: Vec<ScheduledEvent>,
    pub schedule_index: usize,
}

impl State {
    pub fn is_finished(&self) -> bool {
        matches!(self.status, SessionStatus::Finished { .. })
    }

    pub fn all_events(&self) -> &[StimulusEvent] {
        &self.event_log
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommandResult {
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
}

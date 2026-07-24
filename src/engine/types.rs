use serde::{Deserialize, Serialize};

pub const SIM_DURATION_MS: u64 = 7 * 60 * 1000;
pub const INFINITE_SCROLL_PRESS_THRESHOLD_MS: u64 = 2000;
pub const INITIAL_ENERGY: i32 = 1000;
pub const EVENT_LIFETIME_MS: u64 = 5000;

pub const TARGET_LABELS: [char; 4] = ['A', 'B', 'C', 'D'];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StimulusType {
    Target,
    Decoy,
    Neutral,
    InfiniteScroll,
}

impl std::fmt::Display for StimulusType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StimulusType::Target => write!(f, "Target"),
            StimulusType::Decoy => write!(f, "Decoy"),
            StimulusType::Neutral => write!(f, "Neutral"),
            StimulusType::InfiniteScroll => write!(f, "InfiniteScroll"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CommandType {
    Classify,
    Wait,
    CloseDecoy,
    Pause,
    Resume,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StimulusEvent {
    pub id: u64,
    pub stimulus_type: StimulusType,
    pub appear_tick: u64,
    pub lifetime_ms: u64,
    pub correct_label: Option<char>,
}

impl StimulusEvent {
    pub fn expire_tick(&self) -> u64 {
        self.appear_tick + self.lifetime_ms
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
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

impl Command {
    pub fn tick(&self) -> u64 {
        match self {
            Command::Classify { tick, .. } => *tick,
            Command::Wait { tick, .. } => *tick,
            Command::CloseDecoy { tick, .. } => *tick,
            Command::Pause { tick } => *tick,
            Command::Resume { tick } => *tick,
        }
    }

    pub fn command_type(&self) -> CommandType {
        match self {
            Command::Classify { .. } => CommandType::Classify,
            Command::Wait { .. } => CommandType::Wait,
            Command::CloseDecoy { .. } => CommandType::CloseDecoy,
            Command::Pause { .. } => CommandType::Pause,
            Command::Resume { .. } => CommandType::Resume,
        }
    }

    pub fn event_id(&self) -> Option<u64> {
        match self {
            Command::Classify { event_id, .. } => Some(*event_id),
            Command::Wait { event_id, .. } => Some(*event_id),
            Command::CloseDecoy { event_id, .. } => Some(*event_id),
            Command::Pause { .. } => None,
            Command::Resume { .. } => None,
        }
    }

    pub fn command_key(&self) -> String {
        match self {
            Command::Classify { event_id, .. } => format!("classify:{}", event_id),
            Command::Wait { event_id, .. } => format!("wait:{}", event_id),
            Command::CloseDecoy { event_id, .. } => format!("closedecoy:{}", event_id),
            Command::Pause { .. } => "pause".to_string(),
            Command::Resume { .. } => "resume".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RejectReason {
    DuplicateCommand,
    OutOfOrder,
    TimeTravel,
    Unauthorized,
    EventNotFound,
    EventExpired,
    EventAlreadyProcessed,
    AlreadyPaused,
    NotPaused,
    GameOver,
    InvalidLabel,
    PressDurationZero,
}

impl std::fmt::Display for RejectReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RejectReason::DuplicateCommand => write!(f, "Duplicate command"),
            RejectReason::OutOfOrder => write!(f, "Command out of order"),
            RejectReason::TimeTravel => write!(f, "Command tick is in the past (time travel)"),
            RejectReason::Unauthorized => write!(f, "Unauthorized command for this event type"),
            RejectReason::EventNotFound => write!(f, "Event not found"),
            RejectReason::EventExpired => write!(f, "Event has expired"),
            RejectReason::EventAlreadyProcessed => write!(f, "Event already processed"),
            RejectReason::AlreadyPaused => write!(f, "Game is already paused"),
            RejectReason::NotPaused => write!(f, "Game is not paused"),
            RejectReason::GameOver => write!(f, "Game is over"),
            RejectReason::InvalidLabel => write!(f, "Invalid classification label"),
            RejectReason::PressDurationZero => write!(f, "Press duration must be positive"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandResult {
    Accepted,
    Rejected(RejectReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventStatus {
    Active,
    CorrectlyClassified,
    Misclassified,
    Waited,
    DecoyClosed,
    DecoyChased,
    ScrollClosed,
    Missed,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveEventState {
    pub event: StimulusEvent,
    pub status: EventStatus,
    pub scroll_press_accumulated_ms: u64,
    pub scroll_press_last_end_tick: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GameStatus {
    Running,
    Paused,
    Completed,
}

impl std::fmt::Display for GameStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GameStatus::Running => write!(f, "Running"),
            GameStatus::Paused => write!(f, "Paused"),
            GameStatus::Completed => write!(f, "Completed"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoggedCommand {
    pub sequence: u64,
    pub command: Command,
    pub result: CommandResult,
    pub sim_tick_after: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoreBreakdown {
    pub correct_classifications: u64,
    pub misclassifications: u64,
    pub missed_events: u64,
    pub decoy_chases: u64,
    pub decoys_properly_closed: u64,
    pub neutrals_waited: u64,
    pub infinite_scrolls_closed: u64,
    pub total_targets: u64,
    pub total_decoys: u64,
    pub total_neutrals: u64,
    pub total_infinite_scrolls: u64,
    pub accuracy: f64,
    pub energy_remaining: i32,
    pub final_score: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GameSnapshot {
    pub seed: u64,
    pub sim_tick: u64,
    pub paused: bool,
    pub last_command_tick: u64,
    pub last_command_key: Option<String>,
    pub last_command_sequence: u64,
    pub events: Vec<StimulusEvent>,
    pub active_events: Vec<ActiveEventState>,
    pub processed_event_ids: Vec<u64>,
    pub misclassified: Vec<(u64, char)>,
    pub missed_event_ids: Vec<u64>,
    pub decoy_chase_count: u64,
    pub decoys_closed_count: u64,
    pub neutrals_waited_count: u64,
    pub infinite_scrolls_closed_count: u64,
    pub correct_classifications: u64,
    pub energy: i32,
    pub command_log: Vec<LoggedCommand>,
    pub status: GameStatus,
    pub state_hash: String,
}

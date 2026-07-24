//! Client commands and the rules that make them auditable.
//!
//! Every command carries a **logical clock** (`seq`) and a **simulated
//! timestamp** (`at_ms`). The engine enforces a total, monotonic order on both:
//! duplicates, gaps that go backwards, and "time travel" (a timestamp earlier
//! than the last accepted one, or beyond the session window) are rejected
//! *without mutating state*. This is what lets a replay reject exactly the same
//! commands as the live run.

use serde::{Deserialize, Serialize};

/// The kinds of instruction a client may send.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "target")]
pub enum CommandKind {
    /// Classify (act on) a specific stimulus by id.
    Classify(u32),
    /// Explicitly wait / ignore a specific stimulus by id.
    Wait(u32),
    /// Press-and-hold on the infinite-scroll decoy entry. Carries the id of the
    /// decoy stimulus currently being held closed.
    CloseDecoy(u32),
    /// Freeze simulated time.
    Pause,
    /// Resume simulated time.
    Resume,
}

impl CommandKind {
    /// Stable ordinal for hashing.
    pub fn ordinal(&self) -> u8 {
        match self {
            CommandKind::Classify(_) => 0,
            CommandKind::Wait(_) => 1,
            CommandKind::CloseDecoy(_) => 2,
            CommandKind::Pause => 3,
            CommandKind::Resume => 4,
        }
    }

    /// The stimulus id this command targets, if any.
    pub fn target(&self) -> Option<u32> {
        match self {
            CommandKind::Classify(id) | CommandKind::Wait(id) | CommandKind::CloseDecoy(id) => {
                Some(*id)
            }
            CommandKind::Pause | CommandKind::Resume => None,
        }
    }
}

/// A single client instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    /// Logical clock: must strictly increase by exactly the acceptance order.
    /// The first accepted command must have `seq == 1`.
    pub seq: u64,
    /// Simulated timestamp (ms from session start) the client asserts.
    pub at_ms: u64,
    /// What the client wants to do.
    #[serde(flatten)]
    pub kind: CommandKind,
}

/// Why a command was rejected. Rejections never mutate simulation state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectReason {
    /// `seq` was not exactly `last_accepted_seq + 1`.
    NonMonotonicSeq,
    /// A command with this `seq` was already applied (replay/duplicate).
    DuplicateSeq,
    /// `at_ms` moved backwards relative to the last accepted command.
    TimeTravel,
    /// `at_ms` is outside the 7 minute session window.
    OutOfWindow,
    /// Command targets a stimulus that does not exist or is not actionable
    /// at `at_ms` (expired / not yet spawned) — an out-of-authority action.
    Unauthorized,
    /// The targeted stimulus has already been classified, waited, or closed;
    /// re-operating on it is rejected and leaves state untouched.
    AlreadyResolved,
    /// Resume received while not paused, or Pause while already paused.
    IllegalTransition,
}

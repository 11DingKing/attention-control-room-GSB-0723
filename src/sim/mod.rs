//! Deterministic attention-simulation core.
//!
//! Everything in this module is pure and integer-only: given the same seed and
//! the same ordered command stream it produces a byte-identical event sequence,
//! state hash and final score. No floating point, wall clock, hashing of
//! unordered maps, or hidden randomness is allowed here — those are the
//! preconditions for the auditable replay guarantees the API exposes.
//!
//! Health-education note: this engine models *attention* as an abstract game.
//! It is a training / education toy and is **not** a medical device and does
//! **not** provide any medical diagnosis.

pub mod rng;
pub mod event;
pub mod command;
pub mod state;
pub mod engine;

/// Total simulated duration of one session: 7 minutes in milliseconds.
pub const SESSION_DURATION_MS: u64 = 7 * 60 * 1000;

/// Energy the player starts with, expressed in centi-units (100.00 -> 10_000)
/// so that all scoring arithmetic stays in integers and thus fully reproducible.
pub const START_ENERGY: i64 = 10_000;

/// Continuous press time required to close the "infinite scroll" decoy.
pub const DECOY_CLOSE_MS: u64 = 2_000;

pub use command::{Command, CommandKind, RejectReason};
pub use engine::{ApplyOutcome, Engine};
pub use event::{Stimulus, StimulusClass};
pub use state::{Outcome, Score, SimState};

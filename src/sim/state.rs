//! Simulation state: fully serialisable, integer-only, and deterministically
//! hashable.
//!
//! The state is the single source of truth for a session's progress. Its hash
//! is computed over a **canonical byte layout** (fixed field order, fixed
//! endianness, no maps) so that any two engines with the same history produce
//! the identical digest — the cornerstone of the audit/tamper-localisation API.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::event::{generate_schedule, Stimulus, StimulusClass};
use super::{DECOY_CLOSE_MS, SESSION_DURATION_MS, START_ENERGY};

/// Per-stimulus resolution outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Not yet resolved.
    Pending,
    /// A target correctly classified within its window.
    CorrectTarget,
    /// An action taken on something that should have been ignored, or on an
    /// expired/wrong stimulus.
    WrongAction,
    /// Explicitly waited (ignored) a distractor/rest — the desired behaviour.
    CorrectWait,
    /// A target whose deadline passed without being classified.
    MissedTarget,
    /// A decoy that was successfully closed (>= 2s continuous press).
    DecoyClosed,
    /// Deadline passed with no interaction; benign (distractor/rest/decoy).
    Elapsed,
}

/// Snapshot of the score components. All integers for reproducibility.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Score {
    pub correct_targets: u32,
    pub missed_targets: u32,
    pub wrong_actions: u32,
    pub decoy_presses: u32,
    pub decoys_closed: u32,
    /// Remaining energy in centi-units.
    pub energy: i64,
    /// Final composite score (see [`SimState::score`]).
    pub total: i64,
}

/// Tracks an in-progress continuous hold on the infinite-scroll decoy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Hold {
    decoy_id: u32,
    /// Simulated time the current continuous hold began.
    start_sim_ms: u64,
}

/// The complete simulation state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimState {
    pub seed: u64,

    /// Logical clock of the last accepted command (0 == none yet).
    pub last_seq: u64,
    /// `at_ms` of the last accepted command (for time-travel checks).
    pub last_at_ms: u64,

    /// Whether simulated time is currently frozen.
    pub paused: bool,
    /// Simulated time at which the current pause began (only meaningful when
    /// `paused`).
    pause_start_sim_ms: u64,
    /// Total real time (ms) spent paused; subtracted to freeze sim time.
    paused_accum_ms: u64,

    /// Highest effective simulated time reached so far.
    pub sim_now_ms: u64,

    /// Resolution cursor into the deadline-ordered stimulus index.
    resolve_cursor: usize,

    /// Current continuous decoy hold, if any.
    hold: Option<Hold>,

    /// Energy in centi-units.
    pub energy: i64,

    // Score counters (accumulated as events resolve).
    pub correct_targets: u32,
    pub missed_targets: u32,
    pub wrong_actions: u32,
    pub decoy_presses: u32,
    pub decoys_closed: u32,

    /// Per-stimulus outcomes, indexed by stimulus id.
    pub outcomes: Vec<Outcome>,

    // ---- Derived, not hashed (rebuilt from `seed`) ----
    #[serde(skip)]
    schedule: Vec<Stimulus>,
    /// Stimulus ids ordered by `(deadline, id)` for cheap lazy resolution.
    #[serde(skip)]
    deadline_order: Vec<u32>,
}

impl SimState {
    /// Create a fresh session state for `seed`.
    pub fn new(seed: u64) -> Self {
        let schedule = generate_schedule(seed);
        let mut deadline_order: Vec<u32> = (0..schedule.len() as u32).collect();
        deadline_order.sort_by_key(|&id| {
            let s = &schedule[id as usize];
            (s.deadline_ms(), s.id)
        });
        let outcomes = vec![Outcome::Pending; schedule.len()];
        Self {
            seed,
            last_seq: 0,
            last_at_ms: 0,
            paused: false,
            pause_start_sim_ms: 0,
            paused_accum_ms: 0,
            sim_now_ms: 0,
            resolve_cursor: 0,
            hold: None,
            energy: START_ENERGY,
            correct_targets: 0,
            missed_targets: 0,
            wrong_actions: 0,
            decoy_presses: 0,
            decoys_closed: 0,
            outcomes,
            schedule,
            deadline_order,
        }
    }

    /// Rebuild the derived (non-hashed) fields after deserialisation.
    pub fn rehydrate(&mut self) {
        if self.schedule.is_empty() && !self.outcomes.is_empty() {
            let schedule = generate_schedule(self.seed);
            let mut deadline_order: Vec<u32> = (0..schedule.len() as u32).collect();
            deadline_order.sort_by_key(|&id| {
                let s = &schedule[id as usize];
                (s.deadline_ms(), s.id)
            });
            self.schedule = schedule;
            self.deadline_order = deadline_order;
        }
    }

    /// The full, deterministic stimulus schedule.
    pub fn schedule(&self) -> &[Stimulus] {
        &self.schedule
    }

    /// The recorded outcome for a stimulus id, if the id is in range.
    pub fn outcome_of(&self, id: u32) -> Option<Outcome> {
        self.outcomes.get(id as usize).copied()
    }

    /// Effective (frozen-aware) simulated time for a client-asserted `at_ms`.
    pub fn effective_sim_ms(&self, at_ms: u64) -> u64 {
        if self.paused {
            // Time is frozen at the instant the pause began.
            self.pause_start_sim_ms
        } else {
            at_ms.saturating_sub(self.paused_accum_ms)
        }
    }

    /// Break any in-progress continuous decoy hold. Called whenever a command
    /// other than a matching `CloseDecoy` is processed.
    pub(crate) fn break_hold(&mut self) {
        self.hold = None;
    }

    /// Advance resolution up to effective sim time `e`, marking expired
    /// stimuli. Pure and monotonic in `e`.
    pub(crate) fn resolve_until(&mut self, e: u64) {
        while self.resolve_cursor < self.deadline_order.len() {
            let id = self.deadline_order[self.resolve_cursor];
            let s = self.schedule[id as usize];
            if s.deadline_ms() > e {
                break;
            }
            if self.outcomes[id as usize] == Outcome::Pending {
                match s.class {
                    StimulusClass::Target => {
                        self.outcomes[id as usize] = Outcome::MissedTarget;
                        self.missed_targets += 1;
                        // Missing a target drains focus energy.
                        self.energy -= 30;
                    }
                    _ => {
                        // Distractor/Decoy/Rest left untouched is benign.
                        self.outcomes[id as usize] = Outcome::Elapsed;
                    }
                }
            }
            self.resolve_cursor += 1;
        }
    }

    /// Record that simulated time advanced to `e` (applies passive drain).
    pub(crate) fn advance_time(&mut self, e: u64) {
        if e > self.sim_now_ms {
            let delta = e - self.sim_now_ms;
            // Passive energy drain: 5 centi-units per simulated second.
            self.energy -= (delta / 200) as i64;
            self.sim_now_ms = e;
        }
    }

    // ---- Command effects (called by the engine after validation) ----

    pub(crate) fn on_classify(&mut self, stim: &Stimulus) {
        match stim.class {
            StimulusClass::Target => {
                self.outcomes[stim.id as usize] = Outcome::CorrectTarget;
                self.correct_targets += 1;
                self.energy -= 20;
            }
            _ => {
                self.outcomes[stim.id as usize] = Outcome::WrongAction;
                self.wrong_actions += 1;
                self.energy -= 50;
            }
        }
    }

    pub(crate) fn on_wait(&mut self, stim: &Stimulus) {
        match stim.class {
            StimulusClass::Target => {
                // Waiting on a genuine target is a wrong choice.
                self.outcomes[stim.id as usize] = Outcome::WrongAction;
                self.wrong_actions += 1;
                self.energy -= 15;
            }
            _ => {
                self.outcomes[stim.id as usize] = Outcome::CorrectWait;
                self.energy += 5;
            }
        }
    }

    /// Apply a decoy press at effective sim time `e`. Returns whether the decoy
    /// just closed.
    pub(crate) fn on_close_decoy(&mut self, stim: &Stimulus, e: u64) -> bool {
        self.decoy_presses += 1;
        // Each press costs energy — chasing the lure is expensive.
        self.energy -= 10;

        // Maintain continuity: a matching hold continues, anything else starts
        // a fresh hold at `e`.
        let start = match self.hold {
            Some(h) if h.decoy_id == stim.id => h.start_sim_ms,
            _ => e,
        };
        self.hold = Some(Hold {
            decoy_id: stim.id,
            start_sim_ms: start,
        });

        let held = e.saturating_sub(start);
        if held >= DECOY_CLOSE_MS && self.outcomes[stim.id as usize] != Outcome::DecoyClosed {
            self.outcomes[stim.id as usize] = Outcome::DecoyClosed;
            self.decoys_closed += 1;
            self.hold = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn set_last(&mut self, seq: u64, at_ms: u64) {
        self.last_seq = seq;
        self.last_at_ms = at_ms;
    }

    pub(crate) fn do_pause(&mut self, e: u64) {
        self.paused = true;
        self.pause_start_sim_ms = e;
        self.break_hold();
    }

    pub(crate) fn do_resume(&mut self, at_ms: u64) {
        // Everything that elapsed in real time during the pause is added to the
        // accumulator so that effective sim time resumes exactly where it froze.
        let real_paused = at_ms.saturating_sub(self.pause_start_sim_ms + self.paused_accum_ms);
        self.paused_accum_ms += real_paused;
        self.paused = false;
        self.break_hold();
    }

    /// Finalise the session: resolve everything through the end of the window
    /// and compute the composite score.
    pub fn finalize(&mut self) -> Score {
        self.resolve_until(SESSION_DURATION_MS);
        self.advance_time(SESSION_DURATION_MS);
        self.score()
    }

    /// Compute the composite score from the current counters. Deterministic,
    /// integer-only.
    pub fn score(&self) -> Score {
        let mut total: i64 = 0;
        total += self.correct_targets as i64 * 100;
        total -= self.missed_targets as i64 * 60;
        total -= self.wrong_actions as i64 * 40;
        total -= self.decoy_presses as i64 * 5; // chasing cost
        total += self.decoys_closed as i64 * 30;
        total += self.energy / 100; // remaining-energy bonus
        Score {
            correct_targets: self.correct_targets,
            missed_targets: self.missed_targets,
            wrong_actions: self.wrong_actions,
            decoy_presses: self.decoy_presses,
            decoys_closed: self.decoys_closed,
            energy: self.energy,
            total,
        }
    }

    /// Canonical byte serialisation used for hashing. Fixed order, fixed
    /// endianness, length-prefixed vector — never a hash map.
    fn canonical_bytes(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(128 + self.outcomes.len());
        b.extend_from_slice(&self.seed.to_le_bytes());
        b.extend_from_slice(&self.last_seq.to_le_bytes());
        b.extend_from_slice(&self.last_at_ms.to_le_bytes());
        b.push(self.paused as u8);
        b.extend_from_slice(&self.pause_start_sim_ms.to_le_bytes());
        b.extend_from_slice(&self.paused_accum_ms.to_le_bytes());
        b.extend_from_slice(&self.sim_now_ms.to_le_bytes());
        b.extend_from_slice(&(self.resolve_cursor as u64).to_le_bytes());
        match self.hold {
            Some(h) => {
                b.push(1);
                b.extend_from_slice(&h.decoy_id.to_le_bytes());
                b.extend_from_slice(&h.start_sim_ms.to_le_bytes());
            }
            None => b.push(0),
        }
        b.extend_from_slice(&self.energy.to_le_bytes());
        b.extend_from_slice(&self.correct_targets.to_le_bytes());
        b.extend_from_slice(&self.missed_targets.to_le_bytes());
        b.extend_from_slice(&self.wrong_actions.to_le_bytes());
        b.extend_from_slice(&self.decoy_presses.to_le_bytes());
        b.extend_from_slice(&self.decoys_closed.to_le_bytes());
        b.extend_from_slice(&(self.outcomes.len() as u64).to_le_bytes());
        for o in &self.outcomes {
            b.push(match o {
                Outcome::Pending => 0,
                Outcome::CorrectTarget => 1,
                Outcome::WrongAction => 2,
                Outcome::CorrectWait => 3,
                Outcome::MissedTarget => 4,
                Outcome::DecoyClosed => 5,
                Outcome::Elapsed => 6,
            });
        }
        b
    }

    /// Deterministic SHA-256 state hash, hex encoded.
    pub fn state_hash(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.canonical_bytes());
        hex::encode(hasher.finalize())
    }
}

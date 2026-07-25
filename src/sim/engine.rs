//! The command-processing engine.
//!
//! [`Engine::apply`] is the single choke point through which every command
//! passes. It performs validation *first* and only mutates state on success,
//! so a rejected command (duplicate, out-of-order, time-travel, out-of-window,
//! unauthorized, illegal transition) provably cannot pollute the simulation.

use serde::{Deserialize, Serialize};

use super::command::{Command, CommandKind, RejectReason};
use super::event::Stimulus;
use super::state::SimState;
use super::SESSION_DURATION_MS;

/// Wraps the mutable simulation state and exposes safe command application.
#[derive(Clone, Debug)]
pub struct Engine {
    pub state: SimState,
}

/// The result of attempting to apply one command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum ApplyOutcome {
    /// Accepted and applied.
    Accepted {
        /// True only when a `CloseDecoy` command just crossed the 2s threshold.
        decoy_closed: bool,
    },
    /// Rejected; state was left untouched.
    Rejected { reason: RejectReason },
}

impl Engine {
    /// Start a fresh engine for `seed`.
    pub fn new(seed: u64) -> Self {
        Self {
            state: SimState::new(seed),
        }
    }

    /// Wrap an existing (e.g. snapshot-loaded) state.
    pub fn from_state(mut state: SimState) -> Self {
        state.rehydrate();
        Self { state }
    }

    /// Look up an actionable stimulus for `target` at effective time `e`.
    ///
    /// "Actionable" means the stimulus exists, has already spawned, and has not
    /// yet passed its deadline. Anything else is an out-of-authority action.
    fn actionable(&self, target: u32, e: u64) -> Option<Stimulus> {
        let sched = self.state.schedule();
        let s = sched.get(target as usize).copied()?;
        if s.id != target {
            return None;
        }
        if e < s.spawn_ms || e > s.deadline_ms() {
            return None;
        }
        Some(s)
    }

    /// Validate and (if valid) apply a command. Never mutates on rejection.
    pub fn apply(&mut self, cmd: &Command) -> ApplyOutcome {
        // 1. Logical-clock ordering. Must be exactly last_seq + 1.
        if cmd.seq <= self.state.last_seq {
            return ApplyOutcome::Rejected {
                reason: RejectReason::DuplicateSeq,
            };
        }
        if cmd.seq != self.state.last_seq + 1 {
            return ApplyOutcome::Rejected {
                reason: RejectReason::NonMonotonicSeq,
            };
        }

        // 2. Simulated-time bounds & monotonicity ("time travel").
        if cmd.at_ms > SESSION_DURATION_MS {
            return ApplyOutcome::Rejected {
                reason: RejectReason::OutOfWindow,
            };
        }
        if cmd.at_ms < self.state.last_at_ms {
            return ApplyOutcome::Rejected {
                reason: RejectReason::TimeTravel,
            };
        }

        // 3. State-machine legality for pause/resume, checked before mutation.
        match cmd.kind {
            CommandKind::Pause if self.state.paused => {
                return ApplyOutcome::Rejected {
                    reason: RejectReason::IllegalTransition,
                };
            }
            CommandKind::Resume if !self.state.paused => {
                return ApplyOutcome::Rejected {
                    reason: RejectReason::IllegalTransition,
                };
            }
            _ => {}
        }

        // Effective simulated time (frozen while paused).
        let e = self.state.effective_sim_ms(cmd.at_ms);

        // 4. Authority check for stimulus-targeting commands. Done before any
        //    mutation so unauthorized commands leave state pristine.
        let target_stim = match cmd.kind {
            CommandKind::Classify(id)
            | CommandKind::Wait(id)
            | CommandKind::CloseDecoy(id) => {
                // While paused, no stimulus is actionable (time is frozen and
                // deadlines don't advance, but neither can the player act).
                if self.state.paused {
                    return ApplyOutcome::Rejected {
                        reason: RejectReason::Unauthorized,
                    };
                }
                match self.actionable(id, e) {
                    Some(s) => {
                        // CloseDecoy only applies to decoys.
                        if matches!(cmd.kind, CommandKind::CloseDecoy(_))
                            && s.class != super::event::StimulusClass::Decoy
                        {
                            return ApplyOutcome::Rejected {
                                reason: RejectReason::Unauthorized,
                            };
                        }
                        // Re-operating a stimulus that was already classified,
                        // waited, or closed is rejected without mutating state.
                        // (Repeated decoy presses stay valid while the decoy is
                        // still Pending — it only becomes resolved once closed.)
                        if self.state.outcome_of(id) != Some(super::state::Outcome::Pending) {
                            return ApplyOutcome::Rejected {
                                reason: RejectReason::AlreadyResolved,
                            };
                        }
                        Some(s)
                    }
                    None => {
                        return ApplyOutcome::Rejected {
                            reason: RejectReason::Unauthorized,
                        };
                    }
                }
            }
            CommandKind::Pause | CommandKind::Resume => None,
        };

        // -- All checks passed: from here on we mutate. --

        // Resolve expired stimuli and advance passive time up to `e` (except
        // while paused, where sim time is frozen and must not advance).
        if !self.state.paused {
            self.state.resolve_until(e);
            self.state.advance_time(e);
        }

        let mut decoy_closed = false;
        match cmd.kind {
            CommandKind::Classify(_) => {
                self.state.break_hold();
                self.state.on_classify(&target_stim.unwrap());
            }
            CommandKind::Wait(_) => {
                self.state.break_hold();
                self.state.on_wait(&target_stim.unwrap());
            }
            CommandKind::CloseDecoy(_) => {
                decoy_closed = self.state.on_close_decoy(&target_stim.unwrap(), e);
            }
            CommandKind::Pause => {
                self.state.do_pause(e);
            }
            CommandKind::Resume => {
                self.state.do_resume(cmd.at_ms);
            }
        }

        // Any command other than a continuing CloseDecoy breaks the hold; that
        // is handled inside the match above for classify/wait/pause, and
        // on_close_decoy manages its own continuity.

        self.state.set_last(cmd.seq, cmd.at_ms);
        ApplyOutcome::Accepted { decoy_closed }
    }

    /// Convenience: apply a whole ordered stream, returning per-command results.
    pub fn apply_stream(&mut self, cmds: &[Command]) -> Vec<ApplyOutcome> {
        cmds.iter().map(|c| self.apply(c)).collect()
    }
}

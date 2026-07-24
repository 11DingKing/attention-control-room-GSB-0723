//! Replay, snapshotting and tamper-localisation on top of the deterministic
//! engine.
//!
//! A session is fully described by its `seed` plus the ordered list of accepted
//! commands. From that we can:
//!   * replay from scratch or from any snapshot,
//!   * verify a full session (recompute every intermediate hash),
//!   * localise tampering (find the first command index whose post-state hash
//!     diverges from a recorded hash chain).

use serde::{Deserialize, Serialize};

use crate::sim::{ApplyOutcome, Command, Engine, Score, SimState};

/// A persisted snapshot: the full state plus the seq it corresponds to.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    /// Logical clock value after which this snapshot was taken (0 == genesis).
    pub after_seq: u64,
    /// The captured simulation state.
    pub state: SimState,
    /// State hash at capture time (redundant, but lets us detect corrupted
    /// snapshots on load).
    pub state_hash: String,
}

impl Snapshot {
    /// Capture the current engine state.
    pub fn capture(engine: &Engine) -> Self {
        Snapshot {
            after_seq: engine.state.last_seq,
            state_hash: engine.state.state_hash(),
            state: engine.state.clone(),
        }
    }

    /// Rebuild an engine from this snapshot, verifying the recorded hash.
    pub fn restore(&self) -> Result<Engine, ReplayError> {
        let engine = Engine::from_state(self.state.clone());
        let got = engine.state.state_hash();
        if got != self.state_hash {
            return Err(ReplayError::CorruptSnapshot {
                expected: self.state_hash.clone(),
                got,
            });
        }
        Ok(engine)
    }
}

/// One entry in a session's audit trail.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrailEntry {
    pub command: Command,
    pub outcome: ApplyOutcome,
    /// State hash immediately after processing this command.
    pub post_hash: String,
}

/// Errors raised during replay / verification.
#[derive(Clone, Debug, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case", tag = "error")]
pub enum ReplayError {
    #[error("snapshot hash mismatch: expected {expected}, got {got}")]
    CorruptSnapshot { expected: String, got: String },
    #[error("snapshot after_seq {snapshot_seq} does not divide command stream cleanly")]
    SnapshotSeqMismatch { snapshot_seq: u64 },
}

/// Deterministically replay `commands` from a fresh session for `seed`,
/// returning the full audit trail and final score.
pub fn replay_from_genesis(seed: u64, commands: &[Command]) -> (Vec<TrailEntry>, Score) {
    let mut engine = Engine::new(seed);
    run(&mut engine, commands)
}

/// Replay the tail of a command stream starting from a snapshot.
///
/// `commands` must be the *full* accepted stream; only those with
/// `seq > snapshot.after_seq` are (re)applied on top of the restored state.
pub fn replay_from_snapshot(
    snapshot: &Snapshot,
    commands: &[Command],
) -> Result<(Vec<TrailEntry>, Score), ReplayError> {
    let mut engine = snapshot.restore()?;
    let tail: Vec<Command> = commands
        .iter()
        .copied()
        .filter(|c| c.seq > snapshot.after_seq)
        .collect();
    Ok(run(&mut engine, &tail))
}

fn run(engine: &mut Engine, commands: &[Command]) -> (Vec<TrailEntry>, Score) {
    let mut trail = Vec::with_capacity(commands.len());
    for cmd in commands {
        let outcome = engine.apply(cmd);
        trail.push(TrailEntry {
            command: *cmd,
            outcome,
            post_hash: engine.state.state_hash(),
        });
    }
    let score = engine.state.finalize();
    (trail, score)
}

/// The result of verifying a claimed hash chain against a fresh replay.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VerifyReport {
    pub ok: bool,
    /// Index (0-based, into the command stream) of the first divergence, if any.
    pub first_divergence: Option<usize>,
    /// The command whose post-state first diverged, if any.
    pub diverging_command: Option<Command>,
    pub expected_hash: Option<String>,
    pub actual_hash: Option<String>,
    /// Recomputed final score from the honest replay.
    pub recomputed_score: Score,
    /// Final state hash from the honest replay.
    pub final_hash: String,
}

/// Verify a session and localise tampering.
///
/// `claimed` is the recorded audit trail (command + post-hash). We re-run the
/// commands honestly and compare each post-hash; the first mismatch localises
/// the tamper to a specific command index.
pub fn verify_and_localize(seed: u64, claimed: &[TrailEntry]) -> VerifyReport {
    let commands: Vec<Command> = claimed.iter().map(|e| e.command).collect();
    let (honest, score) = replay_from_genesis(seed, &commands);

    let mut first_divergence = None;
    let mut diverging_command = None;
    let mut expected_hash = None;
    let mut actual_hash = None;

    for (i, (c, h)) in claimed.iter().zip(honest.iter()).enumerate() {
        if c.post_hash != h.post_hash {
            first_divergence = Some(i);
            diverging_command = Some(h.command);
            expected_hash = Some(h.post_hash.clone());
            actual_hash = Some(c.post_hash.clone());
            break;
        }
    }

    // A length mismatch is also a divergence (truncated / padded trail).
    if first_divergence.is_none() && claimed.len() != honest.len() {
        first_divergence = Some(claimed.len().min(honest.len()));
    }

    let final_hash = honest
        .last()
        .map(|e| e.post_hash.clone())
        .unwrap_or_else(|| Engine::new(seed).state.state_hash());

    VerifyReport {
        ok: first_divergence.is_none(),
        first_divergence,
        diverging_command,
        expected_hash,
        actual_hash,
        recomputed_score: score,
        final_hash,
    }
}

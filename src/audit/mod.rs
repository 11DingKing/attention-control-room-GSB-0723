//! Replay, snapshotting and **trustless** tamper detection on top of the
//! deterministic engine.
//!
//! A session is fully described by its `seed` plus the ordered list of *raw*
//! arrival commands. From that we can:
//!   * replay from scratch or from any snapshot,
//!   * **re-derive** every command's `accepted`/`outcome`/`post_hash` from the
//!     raw commands — never trusting the derived columns SQLite happens to hold,
//!   * detect and localise tampering: flipped `accepted` flags, edited command
//!     content, truncated tails and corrupted/inconsistent snapshots.
//!
//! Trust anchor: a rolling **hash chain** (`chain_genesis` + `chain_step`) is
//! committed at the session level on every append. It binds `arrival`, the raw
//! `cmd_json`, the `accepted` flag, the `outcome_json` and the `post_hash`
//! together, so any change to any stored byte — or any dropped tail row —
//! breaks the chain and is caught even before per-row replay localises it.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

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

/// One entry in a session's audit trail (the *honest*, recomputed view).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrailEntry {
    pub command: Command,
    pub outcome: ApplyOutcome,
    /// State hash immediately after processing this command.
    pub post_hash: String,
}

/// One row of what the database *claims* about a processed command. These
/// derived fields are treated as **untrusted** input to verification.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClaimedEntry {
    pub arrival: i64,
    /// The raw command, re-parsed. This is what we actually replay.
    pub command: Command,
    /// The exact stored JSON of the command (used for chain recomputation so
    /// even a semantically-equal but byte-different edit is caught).
    pub cmd_json: String,
    pub accepted: bool,
    pub outcome: ApplyOutcome,
    pub outcome_json: String,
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

// ------------------------- Hash chain -------------------------

fn sha_hex(parts: &[&[u8]]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    hex::encode(h.finalize())
}

/// Genesis link of a session's commit chain, binding the seed.
pub fn chain_genesis(seed: u64) -> String {
    sha_hex(&[b"acr-chain-v1|genesis|", &seed.to_le_bytes()])
}

/// Advance the commit chain by one processed command. Binds every stored field
/// so any later mutation to any of them breaks the chain.
pub fn chain_step(
    prev: &str,
    arrival: i64,
    cmd_json: &str,
    accepted: bool,
    outcome_json: &str,
    post_hash: &str,
) -> String {
    sha_hex(&[
        prev.as_bytes(),
        b"|",
        &arrival.to_le_bytes(),
        b"|",
        cmd_json.as_bytes(),
        b"|",
        &[accepted as u8],
        b"|",
        outcome_json.as_bytes(),
        b"|",
        post_hash.as_bytes(),
    ])
}

/// Recompute the committed chain head from a sequence of claimed rows.
pub fn recompute_chain(seed: u64, claimed: &[ClaimedEntry]) -> String {
    let mut head = chain_genesis(seed);
    for e in claimed {
        head = chain_step(
            &head,
            e.arrival,
            &e.cmd_json,
            e.accepted,
            &e.outcome_json,
            &e.post_hash,
        );
    }
    head
}

/// Build the honest claimed-entry log plus the committed anchor
/// (`head_chain`, `command_total`) from raw arrival commands — mirroring
/// exactly what the [`crate::store::Store`] persists live. Handy for tests and
/// offline auditing.
pub fn build_log(seed: u64, arrivals: &[Command]) -> (String, i64, Vec<ClaimedEntry>) {
    let mut engine = Engine::new(seed);
    let mut head = chain_genesis(seed);
    let mut claimed = Vec::with_capacity(arrivals.len());
    for (i, cmd) in arrivals.iter().enumerate() {
        let outcome = engine.apply(cmd);
        let post_hash = engine.state.state_hash();
        let accepted = matches!(outcome, ApplyOutcome::Accepted { .. });
        let cmd_json = serde_json::to_string(cmd).unwrap();
        let outcome_json = serde_json::to_string(&outcome).unwrap();
        head = chain_step(&head, i as i64, &cmd_json, accepted, &outcome_json, &post_hash);
        claimed.push(ClaimedEntry {
            arrival: i as i64,
            command: *cmd,
            cmd_json,
            accepted,
            outcome,
            outcome_json,
            post_hash,
        });
    }
    (head, arrivals.len() as i64, claimed)
}

// ------------------------- Replay -------------------------

/// Deterministically replay `commands` from a fresh session for `seed`,
/// returning the full audit trail and final score.
pub fn replay_from_genesis(seed: u64, commands: &[Command]) -> (Vec<TrailEntry>, Score) {
    let mut engine = Engine::new(seed);
    run(&mut engine, commands)
}

/// Replay the tail of a command stream starting from a snapshot.
///
/// `commands` here are the *raw arrival* commands; the engine itself decides
/// which are accepted, so passing the full arrival list is safe — already
/// applied ones (seq <= after_seq) are filtered out and the rest re-applied.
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
    // Score is computed on a clone so finalisation never pollutes live state.
    let score = engine.state.clone().finalize();
    (trail, score)
}

// ------------------------- Verification -------------------------

/// Classification of the first anomaly found for a command row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowTamper {
    /// The stored `accepted` flag disagrees with the honest re-derivation.
    AcceptedFlag,
    /// The stored outcome disagrees with the honest re-derivation.
    Outcome,
    /// The stored command content is inconsistent with the stored post-hash /
    /// outcome (its bytes were edited after the fact), or the post-hash itself
    /// was altered.
    CommandOrPostHash,
}

/// Per-snapshot verification result.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapshotReport {
    pub after_seq: u64,
    /// The snapshot's self-recorded hash matches a rehash of its state.
    pub self_consistent: bool,
    /// The snapshot state matches the honest replay at `after_seq`.
    pub matches_replay: bool,
}

/// The result of a full, trustless session verification.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VerifyReport {
    /// Overall verdict: everything checks out.
    pub ok: bool,
    /// Committed-length matches the number of stored rows.
    pub length_ok: bool,
    /// Recomputed commit chain matches the committed head.
    pub chain_ok: bool,
    /// Committed vs actual row counts (detects tail truncation / extension).
    pub committed_total: i64,
    pub actual_total: i64,
    /// Committed chain head and what we recomputed from stored rows.
    pub committed_head: String,
    pub recomputed_head: String,
    /// First row index (arrival order) whose honest re-derivation diverges from
    /// the stored claim, if any.
    pub first_divergence: Option<usize>,
    /// Classification of that first divergence.
    pub tamper: Option<RowTamper>,
    /// Per-snapshot results.
    pub snapshots: Vec<SnapshotReport>,
    /// Honest final score and state hash recomputed purely from raw commands.
    pub recomputed_score: Score,
    pub final_hash: String,
}

/// Verify a whole session without trusting any derived database column.
///
/// * `arrivals` and `claimed` must be in matching arrival order.
/// * `committed_head` / `committed_total` are the session-level trust anchor.
/// * `snapshots` are cross-checked against the honest replay.
pub fn verify_session(
    seed: u64,
    committed_head: &str,
    committed_total: i64,
    claimed: &[ClaimedEntry],
    snapshots: &[Snapshot],
) -> VerifyReport {
    // 1. Length / truncation check.
    let actual_total = claimed.len() as i64;
    let length_ok = actual_total == committed_total;

    // 2. Recompute the commit chain over the stored rows.
    let recomputed_head = recompute_chain(seed, claimed);
    let chain_ok = recomputed_head == committed_head && length_ok;

    // 3. Honest replay from raw commands — the ground truth for accepted/outcome
    //    and post-hash. We DO NOT read the claimed derived fields here.
    let raw: Vec<Command> = claimed.iter().map(|e| e.command).collect();
    let (honest, score) = replay_from_genesis(seed, &raw);

    // 4. Row-by-row divergence localisation & classification.
    let mut first_divergence = None;
    let mut tamper = None;
    for (i, (c, h)) in claimed.iter().zip(honest.iter()).enumerate() {
        let honest_accepted = matches!(h.outcome, ApplyOutcome::Accepted { .. });
        if c.accepted != honest_accepted {
            first_divergence = Some(i);
            tamper = Some(RowTamper::AcceptedFlag);
            break;
        }
        if c.outcome != h.outcome {
            first_divergence = Some(i);
            tamper = Some(RowTamper::Outcome);
            break;
        }
        if c.post_hash != h.post_hash {
            first_divergence = Some(i);
            tamper = Some(RowTamper::CommandOrPostHash);
            break;
        }
    }

    // 5. Snapshot cross-check against the honest replay.
    let genesis_hash = Engine::new(seed).state.state_hash();
    let snapshot_reports: Vec<SnapshotReport> = snapshots
        .iter()
        .map(|s| {
            let self_consistent = Engine::from_state(s.state.clone()).state.state_hash()
                == s.state_hash;
            // The honest post-hash after `after_seq` accepted commands.
            let expected = expected_hash_at(&honest, s.after_seq, &genesis_hash);
            let matches_replay = expected.as_deref() == Some(s.state_hash.as_str());
            SnapshotReport {
                after_seq: s.after_seq,
                self_consistent,
                matches_replay,
            }
        })
        .collect();

    let final_hash = honest
        .last()
        .map(|e| e.post_hash.clone())
        .unwrap_or_else(|| genesis_hash.clone());

    let snapshots_ok = snapshot_reports
        .iter()
        .all(|r| r.self_consistent && r.matches_replay);

    let ok = length_ok && chain_ok && first_divergence.is_none() && snapshots_ok;

    VerifyReport {
        ok,
        length_ok,
        chain_ok,
        committed_total,
        actual_total,
        committed_head: committed_head.to_string(),
        recomputed_head,
        first_divergence,
        tamper,
        snapshots: snapshot_reports,
        recomputed_score: score,
        final_hash,
    }
}

/// The honest state hash after the accepted command whose `seq == after_seq`.
/// `after_seq == 0` means the genesis (pre-command) state.
fn expected_hash_at(honest: &[TrailEntry], after_seq: u64, genesis_hash: &str) -> Option<String> {
    if after_seq == 0 {
        return Some(genesis_hash.to_string());
    }
    honest
        .iter()
        .filter(|e| matches!(e.outcome, ApplyOutcome::Accepted { .. }))
        .find(|e| e.command.seq == after_seq)
        .map(|e| e.post_hash.clone())
}

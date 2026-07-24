//! Axum HTTP API exposing session creation, stimulus querying, command
//! submission, snapshotting, replay-from-snapshot, and trustless full-session
//! verification with tamper localisation.
//!
//! The API layer is deliberately thin: all determinism-critical logic lives in
//! [`crate::sim`] and [`crate::audit`]. Handlers just marshal JSON and serialise
//! writes through the SQLite [`Store`]. The authoritative engine state is always
//! rebuilt by replaying the *raw* arrival commands — never by trusting derived
//! flags in the database.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::audit::{self, Snapshot};
use crate::sim::{ApplyOutcome, Command, Engine, Stimulus};
use crate::store::Store;
use crate::HEALTH_DISCLAIMER;

/// Shared application state.
pub struct AppState {
    pub store: Store,
    /// Monotonic session-id counter. Seeded past any id already in SQLite so
    /// generated ids never collide with existing records after a restart.
    pub next_id: AtomicU64,
}

impl AppState {
    /// Build shared state, seeding the id counter beyond the highest existing
    /// session ordinal recovered from the store.
    pub fn new(store: Store) -> Arc<Self> {
        let start = store.max_session_ordinal().unwrap_or(0) + 1;
        Arc::new(Self {
            store,
            next_id: AtomicU64::new(start),
        })
    }
}

/// Build the router.
pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/sessions", post(create_session))
        .route("/sessions/:id/stimuli", get(get_stimuli))
        .route("/sessions/:id/commands", post(submit_commands))
        .route("/sessions/:id/snapshot", post(take_snapshot))
        .route("/sessions/:id/snapshots", get(list_snapshots))
        .route("/sessions/:id/replay/:after_seq", get(replay_snapshot))
        .route("/sessions/:id/verify", get(verify_session))
        .with_state(state)
}

// ----------------------------- DTOs -----------------------------

#[derive(Deserialize)]
pub struct CreateReq {
    pub seed: u64,
}

#[derive(Serialize)]
pub struct CreateResp {
    pub session_id: String,
    pub seed: u64,
    pub state_hash: String,
    /// The full, deterministic stimulus schedule the server generated.
    pub stimuli: Vec<Stimulus>,
    pub disclaimer: &'static str,
}

#[derive(Serialize)]
pub struct StimuliResp {
    pub seed: u64,
    pub stimuli: Vec<Stimulus>,
    pub disclaimer: &'static str,
}

#[derive(Deserialize)]
pub struct SubmitReq {
    pub commands: Vec<Command>,
}

#[derive(Serialize)]
pub struct SubmitResp {
    pub results: Vec<ApplyOutcome>,
    pub state_hash: String,
    pub score: crate::sim::Score,
    pub disclaimer: &'static str,
}

#[derive(Serialize)]
pub struct SnapshotResp {
    pub after_seq: u64,
    pub state_hash: String,
}

#[derive(Serialize)]
pub struct ApiError {
    pub error: String,
}

fn err(status: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<ApiError>) {
    (status, Json(ApiError { error: msg.into() }))
}

/// Rebuild the authoritative engine by replaying the raw arrival commands.
/// The engine itself decides accept/reject, so we never trust stored flags.
fn rebuild_engine(seed: u64, arrivals: &[Command]) -> Engine {
    let mut engine = Engine::new(seed);
    for c in arrivals {
        let _ = engine.apply(c);
    }
    engine
}

// ----------------------------- Handlers -----------------------------

async fn health() -> impl IntoResponse {
    Json(serde_json::json!({
        "status": "ok",
        "disclaimer": HEALTH_DISCLAIMER,
    }))
}

async fn create_session(
    State(st): State<Arc<AppState>>,
    Json(req): Json<CreateReq>,
) -> impl IntoResponse {
    let now = chrono_now_ms();
    // Generate ids until we find one not already present. The counter starts
    // beyond any recovered id, and we still guard against a UNIQUE collision so
    // concurrent processes / stale counters can never overwrite a record.
    let mut attempts = 0;
    let id = loop {
        let n = st.next_id.fetch_add(1, Ordering::SeqCst);
        let candidate = format!("s{n:08}");
        match st.store.create_session(&candidate, req.seed, now) {
            Ok(()) => break candidate,
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                attempts += 1;
                if attempts > 10_000 {
                    return err(StatusCode::INTERNAL_SERVER_ERROR, "id allocation exhausted")
                        .into_response();
                }
                continue;
            }
            Err(e) => {
                return err(StatusCode::INTERNAL_SERVER_ERROR, format!("db: {e}")).into_response()
            }
        }
    };

    let engine = Engine::new(req.seed);
    (
        StatusCode::CREATED,
        Json(CreateResp {
            session_id: id,
            seed: req.seed,
            state_hash: engine.state.state_hash(),
            stimuli: engine.state.schedule().to_vec(),
            disclaimer: HEALTH_DISCLAIMER,
        }),
    )
        .into_response()
}

/// Return the server-generated four-class stimulus schedule for a session.
async fn get_stimuli(
    State(st): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let seed = match st.store.session_seed(&id) {
        Ok(Some(s)) => s,
        Ok(None) => return err(StatusCode::NOT_FOUND, "unknown session").into_response(),
        Err(e) => {
            return err(StatusCode::INTERNAL_SERVER_ERROR, format!("db: {e}")).into_response()
        }
    };
    let engine = Engine::new(seed);
    Json(StimuliResp {
        seed,
        stimuli: engine.state.schedule().to_vec(),
        disclaimer: HEALTH_DISCLAIMER,
    })
    .into_response()
}

/// Submit a batch of commands. We rebuild the authoritative engine from the
/// durable raw command log (crash-safe), apply each command, and persist it.
async fn submit_commands(
    State(st): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<SubmitReq>,
) -> impl IntoResponse {
    let record = match st.store.load_session(&id) {
        Ok(Some(r)) => r,
        Ok(None) => return err(StatusCode::NOT_FOUND, "unknown session").into_response(),
        Err(e) => {
            return err(StatusCode::INTERNAL_SERVER_ERROR, format!("db: {e}")).into_response()
        }
    };

    let mut engine = rebuild_engine(record.seed, &record.arrivals);
    let mut arrival = record.arrivals.len() as i64;

    let mut results = Vec::with_capacity(req.commands.len());
    for cmd in &req.commands {
        let outcome = engine.apply(cmd);
        let post_hash = engine.state.state_hash();
        if let Err(e) = st
            .store
            .append_command(&id, arrival, cmd, &outcome, &post_hash)
        {
            return err(StatusCode::INTERNAL_SERVER_ERROR, format!("db: {e}")).into_response();
        }
        arrival += 1;
        results.push(outcome);
    }

    // Score is computed on a *clone* so finalisation (which advances time to the
    // end of the window) never pollutes the live, resumable state.
    let score = engine.state.clone().finalize();

    Json(SubmitResp {
        results,
        state_hash: engine.state.state_hash(),
        score,
        disclaimer: HEALTH_DISCLAIMER,
    })
    .into_response()
}

async fn take_snapshot(
    State(st): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let record = match st.store.load_session(&id) {
        Ok(Some(r)) => r,
        Ok(None) => return err(StatusCode::NOT_FOUND, "unknown session").into_response(),
        Err(e) => {
            return err(StatusCode::INTERNAL_SERVER_ERROR, format!("db: {e}")).into_response()
        }
    };
    let engine = rebuild_engine(record.seed, &record.arrivals);
    let snap = Snapshot::capture(&engine);
    if let Err(e) = st.store.save_snapshot(&id, &snap) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, format!("db: {e}")).into_response();
    }
    Json(SnapshotResp {
        after_seq: snap.after_seq,
        state_hash: snap.state_hash,
    })
    .into_response()
}

async fn list_snapshots(
    State(st): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match st.store.list_snapshots(&id) {
        Ok(v) => Json(serde_json::json!({ "snapshots": v })).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("db: {e}")).into_response(),
    }
}

/// Replay from a stored snapshot and confirm the recomputed score matches a
/// full-from-genesis replay (snapshot before/after consistency).
async fn replay_snapshot(
    State(st): State<Arc<AppState>>,
    Path((id, after_seq)): Path<(String, u64)>,
) -> impl IntoResponse {
    let record = match st.store.load_session(&id) {
        Ok(Some(r)) => r,
        Ok(None) => return err(StatusCode::NOT_FOUND, "unknown session").into_response(),
        Err(e) => {
            return err(StatusCode::INTERNAL_SERVER_ERROR, format!("db: {e}")).into_response()
        }
    };
    let snap = match st.store.load_snapshot(&id, after_seq) {
        Ok(Some(s)) => s,
        Ok(None) => return err(StatusCode::NOT_FOUND, "unknown snapshot").into_response(),
        Err(e) => {
            return err(StatusCode::INTERNAL_SERVER_ERROR, format!("db: {e}")).into_response()
        }
    };

    let from_snap = match audit::replay_from_snapshot(&snap, &record.arrivals) {
        Ok((_, score)) => score,
        Err(e) => return err(StatusCode::CONFLICT, format!("{e}")).into_response(),
    };
    let (genesis_trail, from_genesis) = audit::replay_from_genesis(record.seed, &record.arrivals);

    Json(serde_json::json!({
        "from_snapshot_score": from_snap,
        "from_genesis_score": from_genesis,
        "consistent": from_snap == from_genesis,
        "final_hash": genesis_trail.last().map(|e| e.post_hash.clone()),
    }))
    .into_response()
}

/// Trustless full-session verification: re-derive accepted/outcome/post-hash
/// from raw commands, cross-check the committed hash chain and length, and
/// validate every stored snapshot.
async fn verify_session(
    State(st): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let record = match st.store.load_session(&id) {
        Ok(Some(r)) => r,
        Ok(None) => return err(StatusCode::NOT_FOUND, "unknown session").into_response(),
        Err(e) => {
            return err(StatusCode::INTERNAL_SERVER_ERROR, format!("db: {e}")).into_response()
        }
    };

    // Load every snapshot for cross-checking.
    let snap_seqs = st.store.list_snapshots(&id).unwrap_or_default();
    let mut snapshots = Vec::new();
    for s in snap_seqs {
        if let Ok(Some(snap)) = st.store.load_snapshot(&id, s) {
            snapshots.push(snap);
        }
    }

    let report = audit::verify_session(
        record.seed,
        &record.head_chain,
        record.command_total,
        &record.claimed,
        &snapshots,
    );
    Json(report).into_response()
}

/// Wall-clock milliseconds. Only used for the human-facing `created_ms`
/// bookkeeping column — never fed into the deterministic simulation.
fn chrono_now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

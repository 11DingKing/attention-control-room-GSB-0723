//! Axum HTTP API exposing session creation, command submission, snapshotting,
//! replay-from-snapshot, full-session verification and tamper localisation.
//!
//! The API layer is deliberately thin: all determinism-critical logic lives in
//! [`crate::sim`] and [`crate::audit`]. Handlers just marshal JSON and serialise
//! writes through the SQLite [`Store`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::audit::{self, Snapshot, TrailEntry};
use crate::sim::{ApplyOutcome, Command, Engine};
use crate::store::Store;
use crate::HEALTH_DISCLAIMER;

/// Shared application state.
pub struct AppState {
    pub store: Store,
    /// Monotonic session-id counter (also seeds a stable id string).
    pub next_id: AtomicU64,
}

impl AppState {
    pub fn new(store: Store) -> Arc<Self> {
        Arc::new(Self {
            store,
            next_id: AtomicU64::new(1),
        })
    }
}

/// Build the router.
pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/sessions", post(create_session))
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
    let n = st.next_id.fetch_add(1, Ordering::SeqCst);
    let id = format!("s{n:08}");
    let now = chrono_now_ms();
    if let Err(e) = st.store.create_session(&id, req.seed, now) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, format!("db: {e}")).into_response();
    }
    let engine = Engine::new(req.seed);
    (
        StatusCode::CREATED,
        Json(CreateResp {
            session_id: id,
            seed: req.seed,
            state_hash: engine.state.state_hash(),
            disclaimer: HEALTH_DISCLAIMER,
        }),
    )
        .into_response()
}

/// Submit a batch of commands. We rebuild the authoritative engine from the
/// durable log (crash-safe), apply each command, and persist the result.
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

    // Rebuild authoritative state deterministically from accepted commands.
    let mut engine = Engine::new(record.seed);
    for c in &record.accepted {
        let _ = engine.apply(c);
    }
    let mut arrival = record.trail.len() as i64;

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
    let mut engine = Engine::new(record.seed);
    for c in &record.accepted {
        let _ = engine.apply(c);
    }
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

/// Replay from a stored snapshot and confirm the recomputed state hash matches
/// a full-from-genesis replay (snapshot before/after hash consistency).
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

    let from_snap = match audit::replay_from_snapshot(&snap, &record.accepted) {
        Ok((_, score)) => score,
        Err(e) => return err(StatusCode::CONFLICT, format!("{e}")).into_response(),
    };
    let (genesis_trail, from_genesis) = audit::replay_from_genesis(record.seed, &record.accepted);

    Json(serde_json::json!({
        "from_snapshot_score": from_snap,
        "from_genesis_score": from_genesis,
        "consistent": from_snap == from_genesis,
        "final_hash": genesis_trail.last().map(|e| e.post_hash.clone()),
    }))
    .into_response()
}

/// Verify the full recorded audit trail and localise any tampering.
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
    // Only accepted commands contribute to state; verify their post-hash chain.
    let claimed: Vec<TrailEntry> = record
        .trail
        .into_iter()
        .filter(|e| matches!(e.outcome, ApplyOutcome::Accepted { .. }))
        .collect();
    let report = audit::verify_and_localize(record.seed, &claimed);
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

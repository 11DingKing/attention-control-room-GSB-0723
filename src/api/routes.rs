use crate::api::models::*;
use crate::config::Config;
use crate::error::{AppError, AppResult};
use crate::simulation::hash::hash_state;
use crate::simulation::snapshot::{create_snapshot, Snapshot};
use crate::simulation::types::{
    CommandEnvelope, Score, SessionStatus, StimulusEvent,
};
use crate::simulation::{initial_state_at, process_command, replay_from_snapshot};
use crate::simulation::types::State as SimState;
use crate::store::Store;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub struct AppState {
    pub store: Arc<Store>,
    pub live: Mutex<HashMap<String, Arc<Mutex<SimState>>>>,
    pub config: Config,
}

pub fn create_router(store: Arc<Store>, config: Config) -> Router {
    let app_state = Arc::new(AppState {
        store,
        live: Mutex::new(HashMap::new()),
        config,
    });
    Router::new()
        .route("/health", get(health))
        .route("/sessions", post(create_session))
        .route("/sessions/{id}", get(get_session))
        .route("/sessions/{id}/commands", post(submit_command))
        .route("/sessions/{id}/events", get(get_events))
        .route("/sessions/{id}/snapshots", post(make_snapshot).get(list_snapshots))
        .route("/sessions/{id}/replay", post(replay))
        .route("/sessions/{id}/checksum", get(get_checksum))
        .route("/sessions/{id}/verify", post(verify))
        .route("/sessions/{id}/score", get(get_score))
        .with_state(app_state)
}

async fn health() -> &'static str {
    "ok"
}

fn parse_seed(input: &str) -> AppResult<[u8; 32]> {
    if input.len() != 64 {
        return Err(AppError::InvalidSeed(
            "seed must be 64 hex characters (32 bytes)".to_string(),
        ));
    }
    let bytes = hex::decode(input)
        .map_err(|_| AppError::InvalidSeed("invalid hex seed".to_string()))?;
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&bytes);
    Ok(seed)
}

fn random_seed() -> [u8; 32] {
    use rand::RngCore;
    let mut seed = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut seed);
    seed
}

fn seed_to_hex(seed: &[u8; 32]) -> String {
    seed.iter().map(|b| format!("{:02x}", b)).collect()
}

async fn create_session(
    State(app): State<Arc<AppState>>,
    Json(req): Json<CreateSessionRequest>,
) -> AppResult<Json<CreateSessionResponse>> {
    let seed = match &req.seed {
        Some(s) => parse_seed(s)?,
        None => random_seed(),
    };
    let duration = req.duration_ms.unwrap_or(app.config.session_duration_ms);
    let id = uuid::Uuid::new_v4().to_string();
    let created_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    let mut cfg = app.config.clone();
    cfg.session_duration_ms = duration;
    let state = initial_state_at(id.clone(), seed, &cfg, created_at);

    app.store.create_session(&id, seed, duration, created_at)?;

    let initial_events: Vec<StimulusEvent> = state.event_log.clone();
    let initial_hash = hash_state(&state);

    {
        let mut live = app.live.lock().unwrap();
        live.insert(id.clone(), Arc::new(Mutex::new(state)));
    }

    let initial_events_clone = initial_events.clone();
    app.store.record_events(&id, &initial_events_clone)?;
    app.store.update_event_statuses(&id, &initial_events_clone)?;

    Ok(Json(CreateSessionResponse {
        session_id: id,
        seed: seed_to_hex(&seed),
        duration_ms: duration,
        initial_state_hash: initial_hash,
        initial_events,
        next_seq: 0,
    }))
}

fn get_or_recover_state(app: &Arc<AppState>, session_id: &str) -> AppResult<Arc<Mutex<SimState>>> {
    {
        let live = app.live.lock().unwrap();
        if let Some(s) = live.get(session_id) {
            return Ok(s.clone());
        }
    }

    let recovered = app.store.recover_state(session_id)?;
    match recovered {
        Some((state, _seq)) => {
            let arc = Arc::new(Mutex::new(state));
            let mut live = app.live.lock().unwrap();
            live.insert(session_id.to_string(), arc.clone());
            Ok(arc)
        }
        None => Err(AppError::SessionNotFound(session_id.to_string())),
    }
}

async fn get_session(
    State(app): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> AppResult<Json<SessionStateResponse>> {
    let state_arc = get_or_recover_state(&app, &id)?;
    let state = state_arc.lock().unwrap();
    let active: Vec<StimulusEvent> = state.active_events.values().cloned().collect();
    let hash = hash_state(&state);
    let (status_str, finish_reason) = match &state.status {
        SessionStatus::Running => ("running".to_string(), None),
        SessionStatus::Finished { reason } => {
            ("finished".to_string(), Some(reason.clone()))
        }
    };
    Ok(Json(SessionStateResponse {
        session_id: id,
        logical_clock: state.logical_clock,
        paused: state.paused,
        next_seq: state.next_seq,
        energy: state.energy,
        status: status_str,
        finish_reason,
        active_events: active,
        score: state.score.clone(),
        state_hash: hash,
        disclaimer: DISCLAIMER.to_string(),
    }))
}

async fn submit_command(
    State(app): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<CommandRequest>,
) -> AppResult<(StatusCode, Json<CommandResponse>)> {
    let state_arc = get_or_recover_state(&app, &id)?;
    let mut state = state_arc.lock().unwrap();

    let envelope = CommandEnvelope {
        seq: req.seq,
        logical_clock: req.logical_clock,
        command: req.command.to_command(),
    };

    let hash_before = hash_state(&state);
    let result = process_command(&mut state, envelope.clone(), &app.config);
    let hash_after = hash_state(&state);

    app.store.record_command(
        &id,
        &envelope,
        result.accepted,
        result.rejection_reason.as_ref(),
        &hash_before,
        &hash_after,
    )?;

    if !result.new_events.is_empty() {
        app.store.record_events(&id, &result.new_events)?;
    }

    let all_known: Vec<StimulusEvent> = state.event_log.clone();
    app.store.update_event_statuses(&id, &all_known)?;

    if result.session_finished && result.accepted {
        let checksum = app.store.latest_checksum(&id)?.unwrap_or_default();
        app.store.finalize_session(
            &id,
            result.score.composite_score,
            &hash_after,
            &checksum,
        )?;
    }

    let status = if result.accepted {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };

    Ok((status, Json(CommandResponse {
        accepted: result.accepted,
        seq: result.seq,
        logical_clock: result.logical_clock,
        new_events: result.new_events,
        expired_events: result.expired_events,
        rejection_reason: result.rejection_reason,
        state_hash: result.state_hash,
        score: result.score,
        session_finished: result.session_finished,
        finish_reason: result.finish_reason,
        disclaimer: DISCLAIMER.to_string(),
    })))
}

async fn get_events(
    State(app): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> AppResult<Json<EventsResponse>> {
    let events = app.store.load_events(&id)?;
    Ok(Json(EventsResponse {
        session_id: id,
        count: events.len(),
        events,
    }))
}

async fn make_snapshot(
    State(app): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> AppResult<Json<SnapshotResponse>> {
    let state_arc = get_or_recover_state(&app, &id)?;
    let state = state_arc.lock().unwrap();
    let snap = create_snapshot(&state);
    app.store.save_snapshot(&snap)?;
    app.store.checkpoint(&id, snap.seq, &snap.state_hash)?;
    Ok(Json(SnapshotResponse {
        snapshot_id: snap.id,
        session_id: snap.session_id,
        seq: snap.seq,
        logical_clock: snap.logical_clock,
        state_hash: snap.state_hash,
        created_at: snap.created_at_unix_ms,
    }))
}

async fn list_snapshots(
    State(app): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> AppResult<Json<SnapshotListResponse>> {
    let snaps = app.store.list_snapshots(&id)?;
    Ok(Json(SnapshotListResponse {
        snapshots: snaps
            .into_iter()
            .map(|s| SnapshotResponse {
                snapshot_id: s.id,
                session_id: s.session_id,
                seq: s.seq,
                logical_clock: s.logical_clock,
                state_hash: s.state_hash,
                created_at: s.created_at_unix_ms,
            })
            .collect(),
    }))
}

async fn replay(
    State(app): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<ReplayRequest>,
) -> AppResult<Json<ReplayResponse>> {
    let snap: Snapshot = if let Some(snap_id) = &req.snapshot_id {
        app.store
            .load_snapshot(snap_id)?
            .ok_or_else(|| AppError::SnapshotNotFound(snap_id.clone()))?
    } else {
        app.store
            .latest_snapshot(&id)?
            .ok_or_else(|| AppError::SnapshotNotFound(id.clone()))?
    };

    let commands: Vec<CommandEnvelope> = if let Some(cmds) = req.commands {
        cmds.into_iter()
            .map(|c| CommandEnvelope {
                seq: c.seq,
                logical_clock: c.logical_clock,
                command: c.command.to_command(),
            })
            .collect()
    } else {
        app.store.load_commands_after(&id, snap.seq)?
    };

    let result = replay_from_snapshot(
        &snap,
        &commands,
        req.expected_final_hash.as_deref(),
        &app.config,
    )
    .map_err(|e| AppError::Internal(e))?;

    Ok(Json(ReplayResponse {
        matches: result.matches,
        final_state_hash: result.final_state_hash,
        expected_hash: result.expected_hash,
        commands_replayed: result.commands_replayed,
        accepted: result.accepted,
        rejected: result.rejected,
        divergence_seq: result.divergence_seq,
        divergence_reason: result.divergence_reason,
        final_score: result.final_score,
        disclaimer: DISCLAIMER.to_string(),
    }))
}

async fn get_checksum(
    State(app): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> AppResult<Json<ChecksumResponse>> {
    let session = app
        .store
        .get_session(&id)?
        .ok_or_else(|| AppError::SessionNotFound(id.clone()))?;
    let checksum = app.store.latest_checksum(&id)?.unwrap_or_default();
    let commands_count = app.store.load_all_commands(&id)?.len() as u64;
    let events = app.store.load_events(&id)?;
    let score = {
        let state_arc = get_or_recover_state(&app, &id)?;
        let state = state_arc.lock().unwrap();
        Some(state.score.clone())
    };
    Ok(Json(ChecksumResponse {
        session_id: id,
        checksum,
        final_state_hash: session.final_state_hash,
        events_count: events.len() as u64,
        commands_count,
        final_score: score,
        disclaimer: DISCLAIMER.to_string(),
    }))
}

async fn verify(
    State(app): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> AppResult<Json<VerifyResponse>> {
    let session = app
        .store
        .get_session(&id)?
        .ok_or_else(|| AppError::SessionNotFound(id.clone()))?;
    let commands = app.store.load_all_commands(&id)?;

    let (state, _results) = crate::simulation::replay::replay_full(
        session.seed,
        &id,
        &commands,
        &app.config,
    );
    let final_hash = hash_state(&state);
    let chain_entries = app.store.get_hash_chain(&id)?;

    use crate::simulation::hash::{chain_hash_with_seq, GENESIS_HASH};
    let mut expected = GENESIS_HASH.to_string();
    let mut tampered = Vec::new();

    for (seq, kind, entry_hash, stored_chain) in &chain_entries {
        expected = chain_hash_with_seq(&expected, *seq, entry_hash);
        if &expected != stored_chain {
            tampered.push(TamperEntry {
                seq: *seq,
                kind: kind.clone(),
                expected_hash: expected.clone(),
                computed_hash: stored_chain.clone(),
                detail: format!("hash chain mismatch at {} seq {}", kind, seq),
            });
        }
    }

    if let Some(expected_final) = &session.final_state_hash {
        if &final_hash != expected_final {
            tampered.push(TamperEntry {
                seq: u64::MAX,
                kind: "final_state".to_string(),
                expected_hash: expected_final.clone(),
                computed_hash: final_hash.clone(),
                detail: "final state hash differs from stored value".to_string(),
            });
        }
    }

    Ok(Json(VerifyResponse {
        valid: tampered.is_empty(),
        final_state_hash: final_hash,
        events_count: state.event_log.len() as u64,
        commands_count: state.command_log.len() as u64,
        tampered_entries: tampered,
        checksum: expected,
        disclaimer: DISCLAIMER.to_string(),
    }))
}

async fn get_score(
    State(app): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> AppResult<Json<ScoreResponse>> {
    let state_arc = get_or_recover_state(&app, &id)?;
    let state = state_arc.lock().unwrap();
    let score = state.score.clone();
    Ok(Json(ScoreResponse {
        session_id: id,
        score,
        health_education: health_advice_text(&state.score),
        disclaimer: DISCLAIMER.to_string(),
    }))
}

fn health_advice_text(score: &Score) -> String {
    let mut parts: Vec<String> = Vec::new();
    if score.accuracy_pct >= 80.0 {
        parts.push("靶刺激识别准确率较高，说明你在目标定向方面表现良好。".to_string());
    } else if score.accuracy_pct >= 50.0 {
        parts.push("靶刺激识别准确率中等，建议练习专注力和快速反应。".to_string());
    } else {
        parts.push("靶刺激识别准确率偏低，建议进行系统的注意力训练。".to_string());
    }
    if score.targets_missed > 0 {
        parts.push(format!(
            "共有 {} 个靶刺激被漏处理，提示在持续监控方面有提升空间。",
            score.targets_missed
        ));
    }
    if score.decoys_chased + score.scrolls_chased > 0 {
        parts.push("你多次追逐诱饵或无限下滑入口，这与现实中容易被通知/短视频吸引的倾向类似。".to_string());
    } else {
        parts.push("你成功避免了诱饵追逐，抑制控制表现良好。".to_string());
    }
    parts.push(format!(
        "剩余能量 {}%，{}",
        score.energy_remaining,
        if score.energy_remaining > 50 {
            "表示你在任务中保持了较好的精力分配。"
        } else {
            "提示精神疲劳可能影响了后段表现。"
        }
    ));
    parts.join(" ")
}

pub async fn run_server(config: Config) -> anyhow::Result<()> {
    let store = Arc::new(Store::new(&config.database_path, &config)?);
    let app = create_router(store, config.clone());

    let listener = tokio::net::TcpListener::bind(&config.bind_addr).await?;
    tracing::info!("server listening on {}", config.bind_addr);
    axum::serve(listener, app).await?;
    Ok(())
}

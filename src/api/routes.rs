use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use tokio::sync::Mutex;

use crate::api::error::{ApiError, ApiResult};
use crate::api::models::*;
use crate::engine::simulation::SimulationEngine;
use crate::engine::snapshot::{create_snapshot, replay_from_snapshot};
use crate::engine::state::GameState;
use crate::engine::types::*;
use crate::storage::Storage;

const DISCLAIMER: &str = "本系统输出仅作健康教育用途，不作为医学诊断依据。";

pub struct AppState {
    pub storage: Storage,
    pub engines: Arc<Mutex<HashMap<String, SimulationEngine>>>,
}

pub fn create_router(storage: Storage) -> Router {
    let state = Arc::new(AppState {
        storage,
        engines: Arc::new(Mutex::new(HashMap::<String, SimulationEngine>::new())),
    });

    Router::new()
        .route("/api/games", post(create_game))
        .route("/api/games/:game_id/state", get(get_game_state))
        .route("/api/games/:game_id/events", get(get_events))
        .route("/api/games/:game_id/commands", post(submit_command))
        .route("/api/games/:game_id/commands", get(get_command_log))
        .route("/api/games/:game_id/snapshots", post(create_snapshot_handler))
        .route("/api/games/:game_id/snapshots/:seq", get(get_snapshot_handler))
        .route("/api/games/:game_id/replay", post(replay_handler))
        .route("/api/games/:game_id/audit", get(audit_handler))
        .route("/api/games/:game_id/checksum", get(checksum_handler))
        .route("/api/health", get(health_check))
        .with_state(state)
}

async fn health_check() -> &'static str {
    "OK"
}

async fn create_game(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateGameRequest>,
) -> ApiResult<Json<CreateGameResponse>> {
    let game_id = format!("game_{:016x}", req.seed);
    let engine = SimulationEngine::new(req.seed);
    let state_hash = engine.state_hash();
    let total_events = engine.state().events.len() as u64;

    let initial_json = serde_json::to_string(engine.state())?;
    state.storage.create_game(&game_id, req.seed, &initial_json)?;

    state.engines.lock().await.insert(game_id.clone(), engine);

    Ok(Json(CreateGameResponse {
        game_id,
        seed: req.seed,
        state_hash,
        total_events,
    }))
}

async fn get_game_state(
    State(state): State<Arc<AppState>>,
    Path(game_id): Path<String>,
) -> ApiResult<Json<GameStateResponse>> {
    let engines = state.engines.lock().await;
    let engine = engines
        .get(&game_id)
        .ok_or_else(|| ApiError::GameNotFound(game_id.clone()))?;

    Ok(Json(GameStateResponse {
        game_id,
        seed: engine.state().seed,
        sim_tick: engine.state().sim_tick,
        paused: engine.state().paused,
        status: engine.state().status,
        state_hash: engine.state_hash(),
        score: engine.score(),
        active_events: engine.state().active_events.clone(),
        energy: engine.state().energy,
    }))
}

async fn get_events(
    State(state): State<Arc<AppState>>,
    Path(game_id): Path<String>,
) -> ApiResult<Json<EventsResponse>> {
    let engines = state.engines.lock().await;
    let engine = engines
        .get(&game_id)
        .ok_or_else(|| ApiError::GameNotFound(game_id.clone()))?;

    Ok(Json(EventsResponse {
        events: engine.state().events.clone(),
        active: engine.state().active_events.clone(),
        since_tick: 0,
        current_tick: engine.state().sim_tick,
    }))
}

async fn submit_command(
    State(state): State<Arc<AppState>>,
    Path(game_id): Path<String>,
    Json(req): Json<SubmitCommandRequest>,
) -> ApiResult<Json<SubmitCommandResponse>> {
    let mut engines = state.engines.lock().await;
    let engine = engines
        .get_mut(&game_id)
        .ok_or_else(|| ApiError::GameNotFound(game_id.clone()))?;

    let command = req.command.to_command();
    let result = engine.submit_command(command.clone());

    let state_hash = engine.state_hash();
    let sim_tick = engine.state().sim_tick;
    let score = if engine.state().is_over() {
        Some(engine.score())
    } else {
        None
    };

    let cmd_json = serde_json::to_string(&command)?;
    let result_json = serde_json::to_string(&result)?;
    state.storage.save_command(
        &game_id,
        engine.state().last_command_sequence,
        &cmd_json,
        &result_json,
        &state_hash,
        sim_tick,
    )?;

    if engine.state().is_over() {
        let s = engine.score();
        state
            .storage
            .finalize_game(&game_id, &state_hash, s.final_score)?;
    }

    let accepted = matches!(result, CommandResult::Accepted);

    Ok(Json(SubmitCommandResponse {
        accepted,
        result,
        state_hash,
        sim_tick,
        score,
    }))
}

async fn get_command_log(
    State(state): State<Arc<AppState>>,
    Path(game_id): Path<String>,
) -> ApiResult<Json<CommandLogResponse>> {
    let _rec = state
        .storage
        .get_game(&game_id)?
        .ok_or_else(|| ApiError::GameNotFound(game_id.clone()))?;

    let raw_cmds = state.storage.get_commands(&game_id)?;
    let mut commands = Vec::new();
    for (seq, cmd_json, result_json, _hash, sim_tick) in raw_cmds {
        let cmd: Command = serde_json::from_str(&cmd_json)?;
        let res: CommandResult = serde_json::from_str(&result_json)?;
        commands.push(LoggedCommand {
            sequence: seq,
            command: cmd,
            result: res,
            sim_tick_after: sim_tick,
        });
    }

    Ok(Json(CommandLogResponse {
        game_id,
        total: commands.len() as u64,
        commands,
    }))
}

async fn create_snapshot_handler(
    State(state): State<Arc<AppState>>,
    Path(game_id): Path<String>,
) -> ApiResult<Json<SnapshotResponse>> {
    let engines = state.engines.lock().await;
    let engine = engines
        .get(&game_id)
        .ok_or_else(|| ApiError::GameNotFound(game_id.clone()))?;

    let snapshot = create_snapshot(engine);
    let snap_json = serde_json::to_string(&snapshot)?;
    let snap_id = state.storage.save_snapshot(
        &game_id,
        &snap_json,
        &snapshot.state_hash,
        engine.state().last_command_sequence,
    )?;

    Ok(Json(SnapshotResponse {
        snapshot_id: snap_id,
        game_id,
        snapshot,
    }))
}

async fn get_snapshot_handler(
    State(state): State<Arc<AppState>>,
    Path((game_id, seq)): Path<(String, u64)>,
) -> ApiResult<Json<SnapshotResponse>> {
    let record = state
        .storage
        .get_snapshot_by_sequence(&game_id, seq)?
        .ok_or_else(|| ApiError::GameNotFound(format!("snapshot {} for game {}", seq, game_id)))?;

    let snapshot: GameSnapshot = serde_json::from_str(&record.snapshot_json)?;

    Ok(Json(SnapshotResponse {
        snapshot_id: record.id,
        game_id,
        snapshot,
    }))
}

async fn replay_handler(
    State(state): State<Arc<AppState>>,
    Path(game_id): Path<String>,
    Json(req): Json<ReplayRequest>,
) -> ApiResult<Json<ReplayResponse>> {
    let snapshot = match req.snapshot_id {
        Some(snap_id) => {
            let rec = state
                .storage
                .get_snapshot_by_id(snap_id)?
                .ok_or_else(|| ApiError::GameNotFound(format!("snapshot id {} not found", snap_id)))?;
            if rec.game_id != game_id {
                return Err(ApiError::InvalidRequest(format!(
                    "snapshot {} belongs to game {}, not {}",
                    snap_id, rec.game_id, game_id
                )));
            }
            serde_json::from_str::<GameSnapshot>(&rec.snapshot_json)?
        }
        None => {
            let game = state
                .storage
                .get_game(&game_id)?
                .ok_or_else(|| ApiError::GameNotFound(game_id.clone()))?;
            let initial_json = state
                .storage
                .get_initial_state_json(&game_id)?
                .ok_or_else(|| ApiError::Internal("initial state missing".to_string()))?;
            let st: GameState = serde_json::from_str(&initial_json)?;
            create_snapshot(&SimulationEngine::from_state(st))
        }
    };

    let commands: Vec<Command> = req.commands.iter().map(|c| c.to_command()).collect();
    let (engine, results) = replay_from_snapshot(&snapshot, &commands);
    let final_hash = engine.state_hash();
    let score = engine.score();

    Ok(Json(ReplayResponse {
        results,
        final_state_hash: final_hash,
        final_score: score,
        sim_tick: engine.state().sim_tick,
    }))
}

async fn audit_handler(
    State(state): State<Arc<AppState>>,
    Path(game_id): Path<String>,
) -> ApiResult<Json<AuditResponse>> {
    let game = state
        .storage
        .get_game(&game_id)?
        .ok_or_else(|| ApiError::GameNotFound(game_id.clone()))?;

    let raw_cmds = state.storage.get_commands(&game_id)?;

    let mut recompute = SimulationEngine::new(game.seed);
    let initial_hash = recompute.state_hash();

    let mut tamper_locations: Vec<TamperInfo> = Vec::new();
    let mut accepted = 0u64;
    let mut rejected = 0u64;

    for (seq, cmd_json, result_json, persisted_hash, _sim_tick) in &raw_cmds {
        let cmd: Command = serde_json::from_str(cmd_json)?;
        let persisted_result: CommandResult = serde_json::from_str(result_json)?;

        let computed_result = recompute.submit_command(cmd.clone());
        let computed_hash = recompute.state_hash();

        let result_mismatch = computed_result != persisted_result;
        let hash_mismatch = computed_hash != *persisted_hash;

        if result_mismatch || hash_mismatch {
            let tamper_kind = if result_mismatch && hash_mismatch {
                "result_and_hash"
            } else if result_mismatch {
                "result"
            } else {
                "hash"
            };
            tamper_locations.push(TamperInfo {
                command_sequence: *seq,
                command_type: format!("{:?}", cmd.command_type()),
                command_tick: cmd.tick(),
                issue: if result_mismatch && hash_mismatch {
                    "Command result and state hash both differ from recomputation".to_string()
                } else if result_mismatch {
                    "Persisted command result differs from deterministic recomputation".to_string()
                } else {
                    "Persisted state hash differs from deterministic recomputation".to_string()
                },
                tamper_kind: tamper_kind.to_string(),
                recorded_result: Some(format!("{:?}", persisted_result)),
                expected_result: Some(format!("{:?}", computed_result)),
                recorded_hash: Some(persisted_hash.clone()),
                expected_hash: Some(computed_hash.clone()),
            });
        }

        match &persisted_result {
            CommandResult::Accepted => accepted += 1,
            CommandResult::Rejected(_) => rejected += 1,
        }
    }

    let final_hash = recompute.state_hash();
    let score = recompute.score();
    let first_tamper_at = tamper_locations.first().map(|t| t.command_sequence);

    Ok(Json(AuditResponse {
        valid: tamper_locations.is_empty(),
        seed: game.seed,
        initial_hash,
        final_hash,
        total_commands: raw_cmds.len() as u64,
        accepted_commands: accepted,
        rejected_commands: rejected,
        tamper_locations,
        first_tamper_at,
        score,
        disclaimer: DISCLAIMER.to_string(),
    }))
}

async fn checksum_handler(
    State(state): State<Arc<AppState>>,
    Path(game_id): Path<String>,
) -> ApiResult<Json<ChecksumResponse>> {
    let game = state
        .storage
        .get_game(&game_id)?
        .ok_or_else(|| ApiError::GameNotFound(game_id.clone()))?;

    let raw_cmds = state.storage.get_commands(&game_id)?;

    let checksum = if raw_cmds.is_empty() {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(b"GAME_CHECKSUM_V1|");
        h.update(game.seed.to_le_bytes());
        h.update(b"|");
        let mut eng = SimulationEngine::new(game.seed);
        h.update(eng.state_hash().as_bytes());
        hex::encode(h.finalize())
    } else {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(b"GAME_CHECKSUM_V1|");
        h.update(game.seed.to_le_bytes());
        h.update(b"|");

        let mut eng = SimulationEngine::new(game.seed);
        for (_seq, cmd_json, _result_json, _hash, _tick) in &raw_cmds {
            let cmd: Command = serde_json::from_str(cmd_json)?;
            eng.submit_command(cmd);
            h.update(eng.state_hash().as_bytes());
            h.update(b"|");
        }
        h.update(eng.state_hash().as_bytes());
        hex::encode(h.finalize())
    };

    let state_hash = if let Some(final_hash) = &game.final_state_hash {
        final_hash.clone()
    } else if let Some((_, _, _, last_hash, _)) = raw_cmds.last() {
        last_hash.clone()
    } else {
        SimulationEngine::new(game.seed).state_hash()
    };

    Ok(Json(ChecksumResponse {
        game_id,
        checksum,
        state_hash,
    }))
}

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use tokio::sync::Mutex;

use crate::api::error::{ApiError, ApiResult};
use crate::api::models::*;
use crate::engine::audit::{audit_game, compute_game_checksum};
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
    let snapshot = if let Some(snap_id) = req.snapshot_id {
        let raw = state.storage.get_latest_snapshot(&game_id)?;
        match raw {
            Some(rec) => {
                let snap: GameSnapshot = serde_json::from_str(&rec.snapshot_json)?;
                snap
            }
            None => {
                let game = state
                    .storage
                    .get_game(&game_id)?
                    .ok_or_else(|| ApiError::GameNotFound(game_id.clone()))?;
                let initial_json = state.storage.get_initial_state_json(&game_id)?.unwrap();
                let st: GameState = serde_json::from_str(&initial_json)?;
                create_snapshot(&SimulationEngine::from_state(st))
            }
        }
    } else {
        let game = state
            .storage
            .get_game(&game_id)?
            .ok_or_else(|| ApiError::GameNotFound(game_id.clone()))?;
        let initial_json = state.storage.get_initial_state_json(&game_id)?.unwrap();
        let st: GameState = serde_json::from_str(&initial_json)?;
        create_snapshot(&SimulationEngine::from_state(st))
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
    let mut commands = Vec::new();
    let mut logged = Vec::new();
    for (seq, cmd_json, result_json, _hash, sim_tick) in &raw_cmds {
        let cmd: Command = serde_json::from_str(cmd_json)?;
        let res: CommandResult = serde_json::from_str(result_json)?;
        commands.push(cmd.clone());
        logged.push(LoggedCommand {
            sequence: *seq,
            command: cmd,
            result: res,
            sim_tick_after: *sim_tick,
        });
    }

    let report = audit_game(game.seed, &commands);

    let tamper_locations: Vec<TamperInfo> = report
        .tamper_locations
        .iter()
        .map(|t| TamperInfo {
            command_sequence: t.command_sequence,
            command_type: format!("{:?}", t.command.command_type()),
            command_tick: t.command.tick(),
            issue: format!("Result mismatch: recorded {:?}, computed differently", t.recorded_result),
        })
        .collect();

    Ok(Json(AuditResponse {
        valid: report.valid,
        seed: report.seed,
        initial_hash: report.initial_hash,
        final_hash: report.final_hash,
        total_commands: report.total_commands,
        accepted_commands: report.accepted_commands,
        rejected_commands: report.rejected_commands,
        tamper_locations,
        score: report.score,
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
    let commands: Vec<Command> = raw_cmds
        .iter()
        .map(|(_, json, _, _, _)| serde_json::from_str(json))
        .collect::<Result<_, _>>()?;

    let checksum = compute_game_checksum(game.seed, &commands);

    let engines = state.engines.lock().await;
    let state_hash = engines
        .get(&game_id)
        .map(|e| e.state_hash())
        .unwrap_or_default();

    Ok(Json(ChecksumResponse {
        game_id,
        checksum,
        state_hash,
    }))
}

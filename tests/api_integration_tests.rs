use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use rusqlite::params;
use serde_json::{json, Value};
use tower::ServiceExt;

use attention_control_room::api::create_router;
use attention_control_room::storage::Storage;

async fn body_to_json(resp: axum::response::Response) -> Value {
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap()
}

fn app() -> axum::Router {
    let storage = Storage::new_in_memory().unwrap();
    create_router(storage)
}

#[tokio::test]
async fn test_create_game_and_get_state() {
    let app = app();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/games")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_string(&json!({"seed": 42})).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_to_json(resp).await;
    assert!(body["game_id"].as_str().unwrap().starts_with("game_"));
    assert_eq!(body["seed"], 42);
    let state_hash1 = body["state_hash"].as_str().unwrap().to_string();

    let game_id = body["game_id"].as_str().unwrap().to_string();

    let resp2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/games/{}/state", game_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp2.status(), StatusCode::OK);
    let body2 = body_to_json(resp2).await;
    assert_eq!(body2["state_hash"], state_hash1);
}

#[tokio::test]
async fn test_specific_snapshot_replay() {
    let app = app();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/games")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_string(&json!({"seed": 12345})).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = body_to_json(resp).await;
    let game_id = body["game_id"].as_str().unwrap().to_string();

    let pause_cmd = json!({"type": "Pause", "tick": 5000});
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/games/{}/commands", game_id))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_string(&json!({"command": pause_cmd})).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    let resp_snap1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/games/{}/snapshots", game_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_snap1.status(), StatusCode::OK);
    let snap1 = body_to_json(resp_snap1).await;
    let snap1_id = snap1["snapshot_id"].as_i64().unwrap();

    let resume_cmd = json!({"type": "Resume", "tick": 8000});
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/games/{}/commands", game_id))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_string(&json!({"command": resume_cmd})).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    let resp_snap2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/games/{}/snapshots", game_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let snap2 = body_to_json(resp_snap2).await;
    let snap2_id = snap2["snapshot_id"].as_i64().unwrap();
    let snap2_hash = snap2["snapshot"]["state_hash"].as_str().unwrap().to_string();

    assert_ne!(snap1_id, snap2_id);
    assert_ne!(
        snap1["snapshot"]["state_hash"].as_str().unwrap(),
        snap2_hash
    );

    let replay_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/games/{}/replay", game_id))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_string(&json!({
                        "snapshot_id": snap1_id,
                        "commands": [{"type": "Resume", "tick": 8000}]
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replay_resp.status(), StatusCode::OK);
    let replay_body = body_to_json(replay_resp).await;
    assert_eq!(
        replay_body["final_state_hash"].as_str().unwrap(),
        snap2_hash,
        "Replay from snapshot 1 + Resume should match snapshot 2 hash"
    );
}

#[tokio::test]
async fn test_audit_detects_result_tampering() {
    let storage = Storage::new_in_memory().unwrap();
    let app = create_router(storage.clone());

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/games")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_string(&json!({"seed": 777})).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = body_to_json(resp).await;
    let game_id = body["game_id"].as_str().unwrap().to_string();

    let pause_cmd = json!({"type": "Pause", "tick": 3000});
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/games/{}/commands", game_id))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_string(&json!({"command": pause_cmd})).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    {
        let conn = storage.conn_lock();
        conn.execute(
            "UPDATE commands SET result_json = ?1 WHERE game_id = ?2 AND sequence = 1",
            params![
                serde_json::to_string(&serde_json::json!({"Rejected": "GameOver"})).unwrap(),
                game_id
            ],
        )
        .unwrap();
    }

    let audit_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/games/{}/audit", game_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(audit_resp.status(), StatusCode::OK);
    let audit_body = body_to_json(audit_resp).await;
    assert_eq!(audit_body["valid"], false);
    let tampers = audit_body["tamper_locations"].as_array().unwrap();
    assert!(tampers.len() >= 1);
    let first = &tampers[0];
    assert!(
        first["tamper_kind"].as_str().unwrap() == "result"
            || first["tamper_kind"].as_str().unwrap() == "result_and_hash"
    );
    assert_eq!(audit_body["first_tamper_at"], 1);
}

#[tokio::test]
async fn test_audit_detects_hash_tampering() {
    let storage = Storage::new_in_memory().unwrap();
    let app = create_router(storage.clone());

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/games")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_string(&json!({"seed": 888})).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = body_to_json(resp).await;
    let game_id = body["game_id"].as_str().unwrap().to_string();

    let pause_cmd = json!({"type": "Pause", "tick": 4000});
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/games/{}/commands", game_id))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_string(&json!({"command": pause_cmd})).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    {
        let conn = storage.conn_lock();
        conn.execute(
            "UPDATE commands SET state_hash_after = 'tampered_hash_value' WHERE game_id = ?1 AND sequence = 1",
            params![game_id],
        )
        .unwrap();
    }

    let audit_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/games/{}/audit", game_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let audit_body = body_to_json(audit_resp).await;
    assert_eq!(audit_body["valid"], false);
    let tampers = audit_body["tamper_locations"].as_array().unwrap();
    assert!(tampers.len() >= 1);
    assert!(tampers[0]["tamper_kind"].as_str().unwrap().contains("hash"));
}

#[tokio::test]
async fn test_crash_restart_recovery() {
    let storage = Storage::new_in_memory().unwrap();
    let seed: u64 = 0x9EC0;
    let seed = seed.wrapping_mul(55555);

    let game_id = {
        let app = create_router(storage.clone());
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/games")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_string(&json!({"seed": seed})).unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = body_to_json(resp).await;
        let game_id = body["game_id"].as_str().unwrap().to_string();

        let pause_cmd = json!({"type": "Pause", "tick": 5000});
        let _ = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/games/{}/commands", game_id))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_string(&json!({"command": pause_cmd})).unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        let snap_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/games/{}/snapshots", game_id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let snap_body = body_to_json(snap_resp).await;
        let snap_id = snap_body["snapshot_id"].as_i64().unwrap();

        let checksum_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/games/{}/checksum", game_id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let checksum_body = body_to_json(checksum_resp).await;
        let checksum_before = checksum_body["checksum"].as_str().unwrap().to_string();

        drop(app);
        (game_id, snap_id, checksum_before)
    };

    let (game_id_str, snap_id_val, checksum_before_str) = game_id;

    let restarted_app = create_router(storage.clone());

    let checksum_resp2 = restarted_app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/games/{}/checksum", game_id_str))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let checksum_body2 = body_to_json(checksum_resp2).await;
    let checksum_after = checksum_body2["checksum"].as_str().unwrap().to_string();
    assert_eq!(checksum_before_str, checksum_after, "Checksum must survive restart");

    let audit_resp = restarted_app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/games/{}/audit", game_id_str))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let audit_body = body_to_json(audit_resp).await;
    assert_eq!(audit_body["valid"], true, "Audit must pass after restart");

    let replay_resp = restarted_app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/games/{}/replay", game_id_str))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_string(&json!({
                        "snapshot_id": snap_id_val,
                        "commands": [{"type": "Resume", "tick": 10000}]
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replay_resp.status(), StatusCode::OK);
    let replay_body = body_to_json(replay_resp).await;
    assert_eq!(replay_body["sim_tick"], 10000);
}

#[tokio::test]
async fn test_replay_wrong_snapshot_id_rejected() {
    let app = app();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/games")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_string(&json!({"seed": 555})).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = body_to_json(resp).await;
    let game_id = body["game_id"].as_str().unwrap().to_string();

    let replay_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/games/{}/replay", game_id))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_string(&json!({
                        "snapshot_id": 999999,
                        "commands": []
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replay_resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_disclaimer_present_in_audit() {
    let app = app();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/games")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_string(&json!({"seed": 1})).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = body_to_json(resp).await;
    let game_id = body["game_id"].as_str().unwrap().to_string();

    let audit_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/games/{}/audit", game_id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let audit_body = body_to_json(audit_resp).await;
    assert!(audit_body["disclaimer"]
        .as_str()
        .unwrap()
        .contains("健康教育"));
}

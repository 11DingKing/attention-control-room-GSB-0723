//! API integration tests. These drive the real Axum router (with an in-memory
//! SQLite store) via `tower::ServiceExt::oneshot`, exercising the full HTTP
//! surface: session creation, stimulus querying, command submission, repeated
//! stimulus operation rejection, snapshotting and trustless verification.

use attention_control_room::api::{router, AppState};
use attention_control_room::store::Store;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

fn app() -> axum::Router {
    let store = Store::open(":memory:").unwrap();
    router(AppState::new(store))
}

async fn call(app: &axum::Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = Request::builder().method(method).uri(uri);
    let req = match body {
        Some(b) => req
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&b).unwrap()))
            .unwrap(),
        None => req.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, val)
}

#[tokio::test]
async fn create_returns_stimuli_and_disclaimer() {
    let app = app();
    let (status, body) = call(&app, "POST", "/sessions", Some(json!({"seed": 42}))).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["seed"], 42);
    assert!(body["state_hash"].as_str().unwrap().len() == 64);
    let stimuli = body["stimuli"].as_array().unwrap();
    assert!(!stimuli.is_empty(), "create must return the stimulus schedule");
    // Health-education disclaimer, never medical diagnosis.
    let disc = body["disclaimer"].as_str().unwrap();
    assert!(disc.contains("health education"));
    assert!(disc.contains("not") && disc.contains("diagnosis"));

    // The dedicated stimulus-query endpoint returns the same schedule.
    let id = body["session_id"].as_str().unwrap();
    let (s2, b2) = call(&app, "GET", &format!("/sessions/{id}/stimuli"), None).await;
    assert_eq!(s2, StatusCode::OK);
    assert_eq!(b2["stimuli"], body["stimuli"]);
}

/// End-to-end: submit valid commands, then re-operate an already-classified
/// stimulus and confirm it is rejected while the state hash & score are frozen.
#[tokio::test]
async fn repeated_operation_is_rejected_without_state_change() {
    let app = app();
    // Pick a seed and find a target we can classify twice.
    let seed = 42u64;
    let (_, created) = call(&app, "POST", "/sessions", Some(json!({"seed": seed}))).await;
    let id = created["session_id"].as_str().unwrap().to_string();
    let stimuli = created["stimuli"].as_array().unwrap();

    // Find a target stimulus and an actionable timestamp.
    let target = stimuli
        .iter()
        .find(|s| s["class"] == "target")
        .expect("a target exists");
    let sid = target["id"].as_u64().unwrap();
    let spawn = target["spawn_ms"].as_u64().unwrap();
    let ttl = target["ttl_ms"].as_u64().unwrap();
    let at = spawn + ttl / 2;

    // First classify: accepted.
    let (_, r1) = call(
        &app,
        "POST",
        &format!("/sessions/{id}/commands"),
        Some(json!({"commands": [{"seq": 1, "at_ms": at, "kind": "classify", "target": sid}]})),
    )
    .await;
    assert_eq!(r1["results"][0]["status"], "accepted");
    let hash_after_first = r1["state_hash"].as_str().unwrap().to_string();
    let score_after_first = r1["score"].clone();

    // Re-operate the same stimulus: must be rejected as already_resolved and
    // leave the state hash & score unchanged.
    let (_, r2) = call(
        &app,
        "POST",
        &format!("/sessions/{id}/commands"),
        Some(json!({"commands": [{"seq": 2, "at_ms": at + 10, "kind": "classify", "target": sid}]})),
    )
    .await;
    assert_eq!(r2["results"][0]["status"], "rejected");
    assert_eq!(r2["results"][0]["reason"], "already_resolved");
    assert_eq!(r2["state_hash"].as_str().unwrap(), hash_after_first);
    assert_eq!(r2["score"], score_after_first);
}

#[tokio::test]
async fn snapshot_and_verify_roundtrip() {
    let app = app();
    let (_, created) = call(&app, "POST", "/sessions", Some(json!({"seed": 7}))).await;
    let id = created["session_id"].as_str().unwrap().to_string();

    // A couple of pause/resume commands (always valid, no stimulus dependency).
    call(
        &app,
        "POST",
        &format!("/sessions/{id}/commands"),
        Some(json!({"commands": [
            {"seq": 1, "at_ms": 1000, "kind": "pause"},
            {"seq": 2, "at_ms": 3000, "kind": "resume"}
        ]})),
    )
    .await;

    // Take a snapshot.
    let (s, snap) = call(&app, "POST", &format!("/sessions/{id}/snapshot"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(snap["after_seq"], 2);

    // Replay from that snapshot is consistent with genesis.
    let (_, replay) = call(&app, "GET", &format!("/sessions/{id}/replay/2"), None).await;
    assert_eq!(replay["consistent"], true);

    // Full verification passes and includes the snapshot cross-check.
    let (_, report) = call(&app, "GET", &format!("/sessions/{id}/verify"), None).await;
    assert_eq!(report["ok"], true);
    assert_eq!(report["chain_ok"], true);
    assert_eq!(report["length_ok"], true);
    let snaps = report["snapshots"].as_array().unwrap();
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0]["self_consistent"], true);
    assert_eq!(snaps[0]["matches_replay"], true);
}

#[tokio::test]
async fn unknown_session_is_404() {
    let app = app();
    let (s, _) = call(&app, "GET", "/sessions/s99999999/stimuli", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

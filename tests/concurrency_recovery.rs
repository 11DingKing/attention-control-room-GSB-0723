use attention_control_room::config::Config;
use attention_control_room::simulation::engine::{initial_state_at, process_command};
use attention_control_room::simulation::hash::hash_state;
use attention_control_room::simulation::replay::replay_full;
use attention_control_room::simulation::snapshot::create_snapshot;
use attention_control_room::simulation::types::*;
use attention_control_room::store::Store;
use std::sync::Arc;
use std::thread;

fn test_config() -> Config {
    let mut cfg = Config::default();
    cfg.session_duration_ms = 60_000;
    cfg.min_event_gap_ms = 1000;
    cfg.max_event_gap_ms = 3000;
    cfg
}

fn fixed_seed() -> [u8; 32] {
    let mut s = [0u8; 32];
    s[0] = 7;
    s[1] = 77;
    s
}

fn wait_cmd(seq: u64, clock: u64, until: u64) -> CommandEnvelope {
    CommandEnvelope { seq, logical_clock: clock, command: Command::Wait { until_clock: until } }
}

fn build_command_stream(n: u64, step_ms: u64) -> Vec<CommandEnvelope> {
    (0..n).map(|i| wait_cmd(i, (i + 1) * step_ms, (i + 1) * step_ms)).collect()
}

fn run_in_memory(seed: [u8; 32], cmds: &[CommandEnvelope], cfg: &Config, session_id: &str) -> String {
    let mut state = initial_state_at(session_id.to_string(), seed, cfg, 0);
    for env in cmds {
        process_command(&mut state, env.clone(), cfg);
    }
    hash_state(&state)
}

#[test]
fn test_concurrent_replays_produce_same_hash() {
    let cfg = Arc::new(test_config());
    let seed = fixed_seed();
    let cmds = Arc::new(build_command_stream(25, 2000));
    let expected = run_in_memory(seed, &cmds, &cfg, "concurrent");

    let handles: Vec<_> = (0..8)
        .map(|_| {
            let cfg = Arc::clone(&cfg);
            let cmds = Arc::clone(&cmds);
            thread::spawn(move || {
                let (state, results) = replay_full(seed, "concurrent", &cmds, &cfg);
                (hash_state(&state), results.len())
            })
        })
        .collect();

    for h in handles {
        let (hash, n) = h.join().expect("thread ok");
        assert_eq!(hash, expected);
        assert_eq!(n, 25);
    }
}

#[test]
fn test_concurrent_replay_with_snapshot() {
    let cfg = Arc::new(test_config());
    let seed = fixed_seed();
    let cmds = Arc::new(build_command_stream(20, 2000));
    let expected = run_in_memory(seed, &cmds, &cfg, "concurrent");

    let handles: Vec<_> = (0..4)
        .map(|_| {
            let cfg = Arc::clone(&cfg);
            let cmds = Arc::clone(&cmds);
            thread::spawn(move || {
                let mut state = initial_state_at("concurrent".to_string(), seed, &cfg, 0);
                let mut mid_hash = String::new();
                for (i, env) in cmds.iter().enumerate() {
                    let r = process_command(&mut state, env.clone(), &cfg);
                    assert!(r.accepted);
                    if i == 9 {
                        let snap = create_snapshot(&state);
                        mid_hash = snap.state_hash.clone();
                        let restored = attention_control_room::simulation::snapshot::restore_snapshot(&snap)
                            .expect("restore ok");
                        assert_eq!(hash_state(&restored), mid_hash);
                    }
                }
                (hash_state(&state), mid_hash)
            })
        })
        .collect();

    let mut mids = Vec::new();
    for h in handles {
        let (fin, mid) = h.join().unwrap();
        assert_eq!(fin, expected);
        mids.push(mid);
    }
    for w in mids.windows(2) {
        assert_eq!(w[0], w[1]);
    }
}

#[test]
fn test_crash_recovery_from_sqlite() {
    let dir = std::env::temp_dir();
    let db_path = dir.join(format!("attention_crash_test_{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&db_path);

    let cfg = test_config();
    let seed = fixed_seed();
    let session_id = "crash-session".to_string();

    let store = Store::new(db_path.to_str().unwrap(), &cfg).expect("store open");
    store.create_session(&session_id, seed, cfg.session_duration_ms, 0).unwrap();

    let mut state = initial_state_at(session_id.clone(), seed, &cfg, 0);
    store.record_events(&session_id, &state.event_log).unwrap();

    let cmds = build_command_stream(15, 3000);
    for (i, env) in cmds.iter().enumerate() {
        let hb = hash_state(&state);
        let r = process_command(&mut state, env.clone(), &cfg);
        let ha = hash_state(&state);
        store.record_command(&session_id, env, r.accepted, r.rejection_reason.as_ref(), &hb, &ha).unwrap();
        if !r.new_events.is_empty() {
            store.record_events(&session_id, &r.new_events).unwrap();
        }
        store.update_event_statuses(&session_id, &state.event_log).unwrap();
        if i == 7 {
            let snap = create_snapshot(&state);
            store.save_snapshot(&snap).unwrap();
            store.checkpoint(&session_id, snap.seq, &snap.state_hash).unwrap();
        }
    }

    let live_hash = hash_state(&state);
    drop(store);

    let store2 = Store::new(db_path.to_str().unwrap(), &cfg).expect("reopen");
    let (rec_state, _seq) = store2.recover_state(&session_id).unwrap().unwrap();
    assert_eq!(hash_state(&rec_state), live_hash, "crash recovery must match");
    assert_eq!(rec_state.score, state.score);
    assert_eq!(rec_state.event_log.len(), state.event_log.len());

    let all_cmds = store2.load_all_commands(&session_id).unwrap();
    let (replay_state, _) = replay_full(seed, &session_id, &all_cmds, &cfg);
    assert_eq!(hash_state(&replay_state), live_hash);

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn test_crash_recovery_without_snapshot() {
    let dir = std::env::temp_dir();
    let db_path = dir.join(format!("attention_crash_no_snap_{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&db_path);

    let cfg = test_config();
    let seed = fixed_seed();
    let session_id = "no-snap".to_string();

    let store = Store::new(db_path.to_str().unwrap(), &cfg).unwrap();
    store.create_session(&session_id, seed, cfg.session_duration_ms, 0).unwrap();

    let mut state = initial_state_at(session_id.clone(), seed, &cfg, 0);
    store.record_events(&session_id, &state.event_log).unwrap();

    let cmds = build_command_stream(10, 2500);
    for env in &cmds {
        let hb = hash_state(&state);
        let r = process_command(&mut state, env.clone(), &cfg);
        let ha = hash_state(&state);
        store.record_command(&session_id, env, r.accepted, r.rejection_reason.as_ref(), &hb, &ha).unwrap();
        store.update_event_statuses(&session_id, &state.event_log).unwrap();
    }
    let live_hash = hash_state(&state);
    drop(store);

    let store2 = Store::new(db_path.to_str().unwrap(), &cfg).unwrap();
    let (rec_state, _) = store2.recover_state(&session_id).unwrap().unwrap();
    assert_eq!(hash_state(&rec_state), live_hash);

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn test_hash_chain_verifies() {
    let cfg = test_config();
    let seed = fixed_seed();
    let session_id = "chain-test".to_string();
    let dir = std::env::temp_dir();
    let db_path = dir.join(format!("attention_chain_{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&db_path);

    let store = Store::new(db_path.to_str().unwrap(), &cfg).unwrap();
    store.create_session(&session_id, seed, cfg.session_duration_ms, 0).unwrap();

    let mut state = initial_state_at(session_id.clone(), seed, &cfg, 0);
    store.record_events(&session_id, &state.event_log).unwrap();

    let cmds = build_command_stream(8, 3000);
    for env in &cmds {
        let hb = hash_state(&state);
        let r = process_command(&mut state, env.clone(), &cfg);
        let ha = hash_state(&state);
        store.record_command(&session_id, env, r.accepted, r.rejection_reason.as_ref(), &hb, &ha).unwrap();
    }

    let chain = store.get_hash_chain(&session_id).unwrap();
    assert!(!chain.is_empty());
    let mut prev = attention_control_room::simulation::hash::GENESIS_HASH.to_string();
    for (seq, _kind, entry_hash, stored) in &chain {
        use attention_control_room::simulation::hash::chain_hash_with_seq;
        let expected = chain_hash_with_seq(&prev, *seq, entry_hash);
        assert_eq!(&expected, stored);
        prev = stored.clone();
    }

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn test_store_records_rejected_commands() {
    let cfg = test_config();
    let store = Store::new_in_memory(&cfg).unwrap();
    let sid = "rej-test".to_string();
    let seed = fixed_seed();
    store.create_session(&sid, seed, cfg.session_duration_ms, 0).unwrap();

    let mut state = initial_state_at(sid.clone(), seed, &cfg, 0);
    store.record_events(&sid, &state.event_log).unwrap();

    let c0 = wait_cmd(0, 1000, 1000);
    let hb = hash_state(&state);
    let r = process_command(&mut state, c0.clone(), &cfg);
    let ha = hash_state(&state);
    store.record_command(&sid, &c0, r.accepted, r.rejection_reason.as_ref(), &hb, &ha).unwrap();
    assert!(r.accepted);

    let dup = wait_cmd(0, 2000, 2000);
    let hb2 = hash_state(&state);
    let r2 = process_command(&mut state, dup.clone(), &cfg);
    let ha2 = hash_state(&state);
    store.record_command(&sid, &dup, r2.accepted, r2.rejection_reason.as_ref(), &hb2, &ha2).unwrap();
    assert!(!r2.accepted);
    assert_eq!(ha2, hb2);

    let loaded = store.load_all_commands(&sid).unwrap();
    assert_eq!(loaded.len(), 1);
}

#[test]
fn test_replay_divergence_detection() {
    let cfg = test_config();
    let seed = fixed_seed();
    let mut state = initial_state_at("div".to_string(), seed, &cfg, 0);
    let cmds = build_command_stream(5, 2000);
    for env in &cmds {
        process_command(&mut state, env.clone(), &cfg);
    }
    let snap = create_snapshot(&state);
    let base_clock = state.logical_clock;

    let follow_cmds: Vec<CommandEnvelope> = (0..5)
        .map(|i| wait_cmd((5 + i) as u64, base_clock + (i as u64 + 1) * 2000, base_clock + (i as u64 + 1) * 2000))
        .collect();

    let mut tampered = follow_cmds.clone();
    if let Some(c) = tampered.get_mut(2) {
        if let Command::Wait { until_clock } = &mut c.command {
            *until_clock += 9999;
        }
        c.logical_clock += 9999;
    }

    let mut live = state.clone();
    for env in &follow_cmds {
        process_command(&mut live, env.clone(), &cfg);
    }
    let expected_hash = hash_state(&live);

    let result = attention_control_room::simulation::replay::replay_from_snapshot(
        &snap, &tampered, Some(&expected_hash), &cfg,
    ).unwrap();
    assert!(!result.matches, "tampered replay should not match");
}

use attention_control_room::engine::hasher::hash_state;
use attention_control_room::engine::simulation::SimulationEngine;
use attention_control_room::engine::snapshot::{create_snapshot, replay_from_snapshot};
use attention_control_room::engine::types::*;
use proptest::prelude::*;

fn arb_label() -> impl Strategy<Value = char> {
    prop_oneof![Just('A'), Just('B'), Just('C'), Just('D'), Just('X'), Just('Y')]
}

fn arb_command_type() -> impl Strategy<Value = u8> {
    0u8..5u8
}

fn arb_tick() -> impl Strategy<Value = u64> {
    1000u64..SIM_DURATION_MS
}

fn arb_seed() -> impl Strategy<Value = u64> {
    any::<u64>()
}

proptest! {
    #[test]
    fn test_determinism_same_seed_same_commands(
        seed in arb_seed(),
        commands in arb_command_list(50),
    ) {
        let (eng1, results1) = replay_full(seed, &commands);
        let (eng2, results2) = replay_full(seed, &commands);

        prop_assert_eq!(results1, results2);
        prop_assert_eq!(hash_state(eng1.state()), hash_state(eng2.state()));
        prop_assert_eq!(eng1.score(), eng2.score());
    }

    #[test]
    fn test_rejected_commands_dont_pollute_state(
        seed in arb_seed(),
    ) {
        let mut eng1 = SimulationEngine::new(seed);
        let h1 = eng1.state_hash();

        let result = eng1.submit_command(Command::Resume { tick: 1000 });
        prop_assert!(matches!(result, CommandResult::Rejected(RejectReason::NotPaused)));
        prop_assert_eq!(&eng1.state_hash(), &h1);

        let result2 = eng1.submit_command(Command::Classify {
            event_id: 999999, label: 'Z', tick: 2000,
        });
        prop_assert!(matches!(result2, CommandResult::Rejected(_)));
        prop_assert_eq!(&eng1.state_hash(), &h1);

        let result3 = eng1.submit_command(Command::CloseDecoy {
            event_id: 999999, tick: 3000, press_duration_ms: 0,
        });
        prop_assert!(matches!(result3, CommandResult::Rejected(RejectReason::PressDurationZero)));
        prop_assert_eq!(&eng1.state_hash(), &h1);
    }

    #[test]
    fn test_time_travel_rejected(
        seed in arb_seed(),
        t1 in 5000u64..50000u64,
        t2 in 1000u64..4999u64,
    ) {
        let mut eng = SimulationEngine::new(seed);
        eng.submit_command(Command::Pause { tick: t1 });
        let h = eng.state_hash();

        let result = eng.submit_command(Command::Pause { tick: t2 });
        prop_assert!(matches!(result, CommandResult::Rejected(RejectReason::TimeTravel)));
        prop_assert_eq!(&eng.state_hash(), &h);
    }

    #[test]
    fn test_duplicate_commands_rejected(
        seed in arb_seed(),
        tick in 5000u64..100000u64,
    ) {
        let mut eng = SimulationEngine::new(seed);
        let r1 = eng.submit_command(Command::Pause { tick });
        prop_assert!(matches!(r1, CommandResult::Accepted));
        let h1 = eng.state_hash();

        let r2 = eng.submit_command(Command::Pause { tick: tick + 1000 });
        prop_assert!(matches!(r2, CommandResult::Rejected(RejectReason::AlreadyPaused)));
        prop_assert_eq!(&eng.state_hash(), &h1);
    }

    #[test]
    fn test_snapshot_replay_matches_full(
        seed in arb_seed(),
        commands in arb_command_list(30),
        split_point in 1usize..29usize,
    ) {
        let split = split_point.min(commands.len());
        let (first_half, second_half) = commands.split_at(split);

        let mut eng_full = SimulationEngine::new(seed);
        for cmd in &commands {
            eng_full.submit_command(cmd.clone());
        }
        let full_hash = hash_state(eng_full.state());

        let mut eng_partial = SimulationEngine::new(seed);
        for cmd in first_half {
            eng_partial.submit_command(cmd.clone());
        }
        let snapshot = create_snapshot(&eng_partial);

        let (eng_restored, results) = replay_from_snapshot(&snapshot, second_half);
        let restored_hash = hash_state(eng_restored.state());

        prop_assert_eq!(full_hash, restored_hash,
            "Hash mismatch after snapshot replay. Seed={}, split={}", seed, split);
    }

    #[test]
    fn test_pause_freezes_simulation(
        seed in arb_seed(),
        pause_tick in 5000u64..100000u64,
        resume_tick in 110000u64..200000u64,
    ) {
        let mut eng = SimulationEngine::new(seed);
        eng.submit_command(Command::Pause { tick: pause_tick });
        let sim_tick_paused = eng.state().sim_tick;
        let h_paused = eng.state_hash();

        eng.advance_time(resume_tick);
        prop_assert_eq!(eng.state().sim_tick, sim_tick_paused,
            "Simulation time should be frozen during pause");
        prop_assert_eq!(&eng.state_hash(), &h_paused);

        eng.submit_command(Command::Resume { tick: resume_tick });
        prop_assert_eq!(eng.state().sim_tick, resume_tick);
    }

    #[test]
    fn test_infinite_scroll_2s_threshold(
        seed in arb_seed(),
    ) {
        let mut eng = SimulationEngine::new(seed);
        eng.advance_time(30000);

        let scroll_event = eng.state().active_events.iter()
            .find(|ae| ae.event.stimulus_type == StimulusType::InfiniteScroll)
            .cloned();

        if let Some(ae) = scroll_event {
            let eid = ae.event.id;
            let appear = ae.event.appear_tick;

            let r1 = eng.submit_command(Command::CloseDecoy {
                event_id: eid, tick: appear + 100, press_duration_ms: 1000,
            });
            prop_assert!(matches!(r1, CommandResult::Accepted));

            let still_active = eng.state().active_events.iter()
                .any(|e| e.event.id == eid && e.status == EventStatus::Active);
            prop_assert!(still_active, "Scroll entry should still be active after 1s press");

            let r2 = eng.submit_command(Command::CloseDecoy {
                event_id: eid, tick: appear + 1100, press_duration_ms: 1000,
            });
            prop_assert!(matches!(r2, CommandResult::Accepted));

            let closed = eng.state().active_events.iter()
                .any(|e| e.event.id == eid && e.status == EventStatus::ScrollClosed);
            prop_assert!(closed, "Scroll entry should close after 2s continuous press");
        }
    }

    #[test]
    fn test_state_machine_invariants(
        seed in arb_seed(),
        commands in arb_command_list(100),
    ) {
        let mut eng = SimulationEngine::new(seed);
        let mut max_tick = 0u64;

        for cmd in &commands {
            let t = cmd.tick();
            let result = eng.submit_command(cmd.clone());

            if let CommandResult::Accepted = result {
                prop_assert!(t >= max_tick, "Accepted command tick should not go backwards");
                max_tick = t;
            }

            prop_assert!(eng.state().sim_tick <= SIM_DURATION_MS);
            prop_assert!(eng.state().energy >= 0);

            let total_processed = eng.state().processed_event_ids.len();
            let total_counted = eng.state().correct_classifications
                + eng.state().misclassified.len() as u64
                + eng.state().neutrals_waited_count
                + eng.state().decoy_chase_count
                + eng.state().decoys_closed_count
                + eng.state().infinite_scrolls_closed_count;
            prop_assert_eq!(total_processed as u64, total_counted,
                "Processed count mismatch");
        }
    }

    #[test]
    fn test_score_components_non_negative_counts(
        seed in arb_seed(),
        commands in arb_command_list(100),
    ) {
        let mut eng = SimulationEngine::new(seed);
        for cmd in &commands {
            eng.submit_command(cmd.clone());
        }
        let score = eng.score();
        prop_assert!(score.correct_classifications <= score.total_targets);
        prop_assert!(score.decoys_properly_closed <= score.total_decoys);
        prop_assert!(score.neutrals_waited <= score.total_neutrals);
        prop_assert!(score.accuracy >= 0.0 && score.accuracy <= 1.0);
    }

    #[test]
    fn test_gap_resets_infinite_scroll_press(
        seed in arb_seed(),
    ) {
        let mut eng = SimulationEngine::new(seed);
        eng.advance_time(30000);

        let scroll_event = eng.state().active_events.iter()
            .find(|ae| ae.event.stimulus_type == StimulusType::InfiniteScroll)
            .cloned();

        if let Some(ae) = scroll_event {
            let eid = ae.event.id;
            let appear = ae.event.appear_tick;

            eng.submit_command(Command::CloseDecoy {
                event_id: eid, tick: appear + 100, press_duration_ms: 1000,
            });

            eng.submit_command(Command::CloseDecoy {
                event_id: eid, tick: appear + 2000, press_duration_ms: 1500,
            });

            let idx = eng.state().active_events.iter()
                .position(|e| e.event.id == eid).unwrap();
            let accumulated = eng.state().active_events[idx].scroll_press_accumulated_ms;
            prop_assert!(accumulated <= 2000,
                "Gap should reset press counter, got {}", accumulated);
        }
    }
}

fn arb_command_list(max_len: usize) -> impl Strategy<Value = Vec<Command>> {
    (1..max_len).prop_flat_map(|len| {
        let mut ticks = Vec::with_capacity(len);
        let mut t = 1000u64;
        for _ in 0..len {
            t += 100;
            ticks.push(t);
        }

        let types = proptest::collection::vec(arb_command_type(), len);
        let labels = proptest::collection::vec(arb_label(), len);
        let durations = proptest::collection::vec(100u64..2000u64, len);

        (types, labels, durations, Just(ticks)).prop_map(move |(tys, lbls, durs, tks)| {
            tys.iter().zip(lbls.iter()).zip(durs.iter()).zip(tks.iter())
                .map(|(((ty, label), dur), tick)| {
                    match ty {
                        0 => Command::Pause { tick: *tick },
                        1 => Command::Resume { tick: *tick },
                        2 => Command::Classify { event_id: 0, label: *label, tick: *tick },
                        3 => Command::Wait { event_id: 0, tick: *tick },
                        _ => Command::CloseDecoy { event_id: 0, tick: *tick, press_duration_ms: *dur },
                    }
                })
                .collect()
        })
    })
}

fn replay_full(seed: u64, commands: &[Command]) -> (SimulationEngine, Vec<CommandResult>) {
    let mut eng = SimulationEngine::new(seed);
    let results: Vec<CommandResult> = commands.iter().map(|c| eng.submit_command(c.clone())).collect();
    (eng, results)
}

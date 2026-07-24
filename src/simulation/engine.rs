use crate::config::Config;
use crate::simulation::hash::hash_state;
use crate::simulation::types::*;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn generate_schedule(seed: &[u8; 32], config: &Config) -> Vec<ScheduledEvent> {
    let mut rng = StdRng::from_seed(*seed);
    let mut schedule = Vec::new();
    let mut t: u64 = 0;

    let push_event = |t: u64, rng: &mut StdRng, schedule: &mut Vec<ScheduledEvent>| {
        let roll: f64 = rng.gen();
        let stim_type = if roll < 0.40 {
            StimulusType::Target
        } else if roll < 0.65 {
            StimulusType::Decoy
        } else if roll < 0.80 {
            StimulusType::Neutral
        } else {
            StimulusType::InfiniteScroll
        };

        let (data, lifetime_ms) = match stim_type {
            StimulusType::Target => {
                let num_choices: u8 = 2;
                let correct_choice: u8 = rng.gen_range(0..num_choices);
                (
                    StimulusData::Target {
                        correct_choice,
                        num_choices,
                    },
                    config.target_lifetime_ms,
                )
            }
            StimulusType::Decoy => (StimulusData::Decoy, config.decoy_lifetime_ms),
            StimulusType::InfiniteScroll => {
                (StimulusData::InfiniteScroll, config.session_duration_ms)
            }
            StimulusType::Neutral => {
                (StimulusData::Neutral, config.neutral_lifetime_ms)
            }
        };

        schedule.push(ScheduledEvent {
            appears_at: t,
            stim_type,
            data,
            lifetime_ms,
        });
    };

    push_event(0, &mut rng, &mut schedule);

    while t < config.session_duration_ms {
        let gap = rng.gen_range(config.min_event_gap_ms..=config.max_event_gap_ms);
        t = t.saturating_add(gap);
        if t >= config.session_duration_ms {
            break;
        }
        push_event(t, &mut rng, &mut schedule);
    }

    schedule
}

pub fn initial_state(
    session_id: String,
    seed: [u8; 32],
    config: &Config,
) -> State {
    let created_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    initial_state_at(session_id, seed, config, created_at)
}

pub fn initial_state_at(
    session_id: String,
    seed: [u8; 32],
    config: &Config,
    created_at_unix_ms: u64,
) -> State {
    let schedule = generate_schedule(&seed, config);

    let mut state = State {
        session_id,
        seed,
        created_at_unix_ms,
        duration_ms: config.session_duration_ms,
        logical_clock: 0,
        paused: false,
        next_event_id: 0,
        next_seq: 0,
        energy: config.initial_energy as i32,
        status: SessionStatus::Running,
        active_events: std::collections::BTreeMap::new(),
        event_log: Vec::new(),
        command_log: Vec::new(),
        rejections: Vec::new(),
        score: Score::initial(config.initial_energy),
        scroll_press: None,
        schedule,
        schedule_index: 0,
    };

    advance_time_and_spawn(&mut state, 0, config);

    state
}

fn drain_energy_during_press(
    state: &mut State,
    from_clock: u64,
    to_clock: u64,
    config: &Config,
) {
    if from_clock >= to_clock {
        return;
    }
    let delta_ms = to_clock - from_clock;
    let cost = (delta_ms as f64 * config.energy_cost_scroll_per_ms).floor() as i32;
    if cost > 0 {
        state.energy = (state.energy - cost).max(0);
        state.score.energy_drained_scroll += cost as u32;
    }
}

fn advance_time_and_spawn(state: &mut State, target_clock: u64, config: &Config) {
    let effective_target = target_clock.min(state.duration_ms);
    if effective_target < state.logical_clock {
        return;
    }

    let scroll_check = state.scroll_press.as_ref().map(|p| {
        (p.event_id, p.started_at, p.accumulated_before_start_ms)
    });
    if let Some((eid, started_at, acc_before)) = scroll_check {
        let current_acc = acc_before + (state.logical_clock - started_at);
        if current_acc >= config.scroll_press_required_ms {
            close_scroll_now(state, state.logical_clock);
        } else {
            let remaining = config.scroll_press_required_ms - current_acc;
            let press_clock = state
                .logical_clock
                .saturating_add(remaining)
                .min(effective_target);
            if press_clock > state.logical_clock {
                drain_energy_during_press(
                    state,
                    state.logical_clock,
                    press_clock,
                    config,
                );
            }
            let new_acc = acc_before + (press_clock - started_at);
            if new_acc >= config.scroll_press_required_ms {
                state.logical_clock = press_clock;
                close_scroll_now(state, press_clock);
            }
        }
        let _ = eid;
    }

    while state.schedule_index < state.schedule.len() {
        let se = &state.schedule[state.schedule_index];
        if se.appears_at > effective_target {
            break;
        }
        let event = StimulusEvent {
            id: state.next_event_id,
            stim_type: se.stim_type,
            data: se.data.clone(),
            appears_at: se.appears_at,
            expires_at: se.appears_at.saturating_add(se.lifetime_ms),
            status: StimulusStatus::Active,
            scroll_press_accumulated_ms: 0,
        };
        match se.stim_type {
            StimulusType::Target => state.score.targets_total += 1,
            StimulusType::Decoy => state.score.decoys_total += 1,
            StimulusType::InfiniteScroll => state.score.scrolls_total += 1,
            StimulusType::Neutral => state.score.neutrals_total += 1,
        }
        state.active_events.insert(event.id, event.clone());
        state.event_log.push(event);
        state.next_event_id += 1;
        state.schedule_index += 1;
    }

    if state.scroll_press.is_some() {
        let press_elapsed_before = state.logical_clock;
        if effective_target > press_elapsed_before {
            drain_energy_during_press(
                state,
                press_elapsed_before,
                effective_target,
                config,
            );
        }
    }

    let expired: Vec<u64> = state
        .active_events
        .values()
        .filter(|e| e.stim_type != StimulusType::InfiniteScroll)
        .filter(|e| e.expires_at <= effective_target && e.status == StimulusStatus::Active)
        .map(|e| e.id)
        .collect();

    for eid in expired {
        if let Some(ev) = state.active_events.get_mut(&eid) {
            match ev.stim_type {
                StimulusType::Target => {
                    ev.status = StimulusStatus::Missed {
                        at_clock: ev.expires_at,
                    };
                    state.score.targets_missed += 1;
                }
                StimulusType::Decoy | StimulusType::Neutral => {
                    ev.status = StimulusStatus::Dismissed {
                        at_clock: ev.expires_at,
                    };
                }
                StimulusType::InfiniteScroll => {}
            }
            let updated = ev.clone();
            if let Some(pos) = state.event_log.iter().position(|e| e.id == eid) {
                state.event_log[pos] = updated;
            }
            state.active_events.remove(&eid);
        }
    }

    state.logical_clock = effective_target;
    state.score.energy_remaining = state.energy.max(0) as u32;
    state.score.recompute();

    if state.logical_clock >= state.duration_ms && matches!(state.status, SessionStatus::Running)
    {
        if let Some(press) = &state.scroll_press {
            let eid = press.event_id;
            state.scroll_press = None;
            if let Some(ev) = state.event_log.iter_mut().find(|e| e.id == eid) {
                if ev.status == StimulusStatus::Active {
                    ev.status = StimulusStatus::Dismissed {
                        at_clock: state.logical_clock,
                    };
                    state.active_events.remove(&eid);
                }
            }
        }
        state.status = SessionStatus::Finished {
            reason: "duration_complete".to_string(),
        };
        state.score.finished = true;
        state.score.finish_reason = Some("duration_complete".to_string());
    }

    if state.energy <= 0 && matches!(state.status, SessionStatus::Running) {
        state.status = SessionStatus::Finished {
            reason: "fatigue".to_string(),
        };
        state.score.finished = true;
        state.score.finish_reason = Some("fatigue".to_string());
    }
}

fn close_scroll_now(state: &mut State, at_clock: u64) {
    if let Some(press) = &state.scroll_press {
        let eid = press.event_id;
        let total_ms = press.accumulated_ms(at_clock);
        state.scroll_press = None;
        if let Some(ev) = state.active_events.get_mut(&eid) {
            ev.status = StimulusStatus::ScrollClosed {
                at_clock,
                press_ms: total_ms,
            };
            ev.scroll_press_accumulated_ms = total_ms;
            state.active_events.remove(&eid);
        }
        if let Some(ev) = state.event_log.iter_mut().find(|e| e.id == eid) {
            ev.status = StimulusStatus::ScrollClosed {
                at_clock,
                press_ms: total_ms,
            };
            ev.scroll_press_accumulated_ms = total_ms;
        }
        state.score.scrolls_closed += 1;
        state.score.recompute();
    }
}

pub fn process_command(
    state: &mut State,
    env: CommandEnvelope,
    config: &Config,
) -> CommandResult {
    let hash_before = hash_state(state);

    if state.is_finished() {
        return CommandResult {
            accepted: false,
            seq: env.seq,
            logical_clock: env.logical_clock,
            new_events: Vec::new(),
            expired_events: Vec::new(),
            rejection_reason: Some(RejectionReason::SessionFinished),
            state_hash: hash_state(state),
            score: state.score.clone(),
            session_finished: true,
            finish_reason: state.score.finish_reason.clone(),
        };
    }

    if env.seq != state.next_seq {
        let reason = if env.seq < state.next_seq {
            RejectionReason::DuplicateSeq { seq: env.seq }
        } else {
            RejectionReason::SeqGap {
                expected: state.next_seq,
                got: env.seq,
            }
        };
        return CommandResult {
            accepted: false,
            seq: env.seq,
            logical_clock: env.logical_clock,
            new_events: Vec::new(),
            expired_events: Vec::new(),
            rejection_reason: Some(reason),
            state_hash: hash_state(state),
            score: state.score.clone(),
            session_finished: state.is_finished(),
            finish_reason: state.score.finish_reason.clone(),
        };
    }

    if !state.paused && env.logical_clock < state.logical_clock {
        let reason = RejectionReason::TimeTravel {
            current_clock: state.logical_clock,
            attempted: env.logical_clock,
        };
        state.next_seq = env.seq + 1;
        return CommandResult {
            accepted: false,
            seq: env.seq,
            logical_clock: env.logical_clock,
            new_events: Vec::new(),
            expired_events: Vec::new(),
            rejection_reason: Some(reason),
            state_hash: hash_state(state),
            score: state.score.clone(),
            session_finished: state.is_finished(),
            finish_reason: state.score.finish_reason.clone(),
        };
    }

    if state.paused
        && env.logical_clock != state.logical_clock
        && !matches!(env.command, Command::Resume)
    {
        let reason = RejectionReason::TimeTravel {
            current_clock: state.logical_clock,
            attempted: env.logical_clock,
        };
        state.next_seq = env.seq + 1;
        return CommandResult {
            accepted: false,
            seq: env.seq,
            logical_clock: env.logical_clock,
            new_events: Vec::new(),
            expired_events: Vec::new(),
            rejection_reason: Some(reason),
            state_hash: hash_state(state),
            score: state.score.clone(),
            session_finished: state.is_finished(),
            finish_reason: state.score.finish_reason.clone(),
        };
    }

    let events_before: std::collections::HashSet<u64> =
        state.event_log.iter().map(|e| e.id).collect();
    let active_before: std::collections::HashSet<u64> =
        state.active_events.keys().cloned().collect();

    let backup = state.clone();
    let rejection_reason = validate_and_execute(state, &env, config);

    if let Some(reason) = rejection_reason {
        *state = backup;
        state.next_seq = env.seq + 1;
        return CommandResult {
            accepted: false,
            seq: env.seq,
            logical_clock: env.logical_clock,
            new_events: Vec::new(),
            expired_events: Vec::new(),
            rejection_reason: Some(reason),
            state_hash: hash_state(state),
            score: state.score.clone(),
            session_finished: state.is_finished(),
            finish_reason: state.score.finish_reason.clone(),
        };
    }

    let new_events: Vec<StimulusEvent> = state
        .event_log
        .iter()
        .filter(|e| !events_before.contains(&e.id))
        .cloned()
        .collect();

    let expired_events: Vec<StimulusEvent> = state
        .event_log
        .iter()
        .filter(|e| active_before.contains(&e.id) && !state.active_events.contains_key(&e.id))
        .filter(|e| {
            matches!(
                e.status,
                StimulusStatus::Missed { .. }
                    | StimulusStatus::Closed { .. }
                    | StimulusStatus::Dismissed { .. }
                    | StimulusStatus::ScrollClosed { .. }
            )
        })
        .cloned()
        .collect();

    state.next_seq = env.seq + 1;

    let hash_after = hash_state(state);

    state.command_log.push(AcceptedCommand {
        seq: env.seq,
        logical_clock: env.logical_clock,
        command: env.command.clone(),
        state_hash_before: hash_before,
        state_hash_after: hash_after.clone(),
    });

    CommandResult {
        accepted: true,
        seq: env.seq,
        logical_clock: state.logical_clock,
        new_events,
        expired_events,
        rejection_reason: None,
        state_hash: hash_after,
        score: state.score.clone(),
        session_finished: state.is_finished(),
        finish_reason: state.score.finish_reason.clone(),
    }
}

fn validate_and_execute(
    state: &mut State,
    env: &CommandEnvelope,
    config: &Config,
) -> Option<RejectionReason> {
    match &env.command {
        Command::Wait { until_clock } => {
            if state.paused {
                return Some(RejectionReason::AlreadyPaused);
            }
            if *until_clock < state.logical_clock {
                return Some(RejectionReason::TimeTravel {
                    current_clock: state.logical_clock,
                    attempted: *until_clock,
                });
            }
            if *until_clock > state.duration_ms {
                return Some(RejectionReason::ClockOverflow);
            }
            advance_time_and_spawn(state, *until_clock, config);
            None
        }
        Command::Pause => {
            if state.paused {
                return Some(RejectionReason::AlreadyPaused);
            }
            state.paused = true;
            None
        }
        Command::Resume => {
            if !state.paused {
                return Some(RejectionReason::NotPaused);
            }
            state.paused = false;
            None
        }
        Command::Classify { event_id, choice } => {
            if state.paused {
                return Some(RejectionReason::AlreadyPaused);
            }
            let target_clock = env.logical_clock;
            advance_time_and_spawn(state, target_clock, config);

            let ev = match state.active_events.get(event_id) {
                Some(e) => e.clone(),
                None => {
                    return Some(RejectionReason::EventNotFound {
                        event_id: *event_id,
                    })
                }
            };
            if ev.status != StimulusStatus::Active {
                return Some(RejectionReason::EventNotActive { event_id: *event_id });
            }

            state.energy = (state.energy - config.energy_cost_classify).max(0);

            match ev.stim_type {
                StimulusType::Target => {
                    if let StimulusData::Target {
                        correct_choice,
                        num_choices,
                    } = &ev.data
                    {
                        if *choice >= *num_choices {
                            return Some(RejectionReason::InvalidChoice {
                                choice: *choice,
                                max: *num_choices - 1,
                            });
                        }
                        let correct = choice == correct_choice;
                        let eid = *event_id;
                        if let Some(e) = state.active_events.get_mut(&eid) {
                            e.status = StimulusStatus::Classified {
                                choice: *choice,
                                correct,
                                at_clock: state.logical_clock,
                            };
                        }
                        if let Some(e) = state.event_log.iter_mut().find(|e| e.id == eid) {
                            e.status = StimulusStatus::Classified {
                                choice: *choice,
                                correct,
                                at_clock: state.logical_clock,
                            };
                        }
                        state.active_events.remove(&eid);
                        if correct {
                            state.score.targets_correct += 1;
                        } else {
                            state.score.targets_incorrect += 1;
                        }
                    }
                }
                StimulusType::Decoy => {
                    let eid = *event_id;
                    if let Some(e) = state.active_events.get_mut(&eid) {
                        e.status = StimulusStatus::Classified {
                            choice: *choice,
                            correct: false,
                            at_clock: state.logical_clock,
                        };
                    }
                    if let Some(e) = state.event_log.iter_mut().find(|e| e.id == eid) {
                        e.status = StimulusStatus::Classified {
                            choice: *choice,
                            correct: false,
                            at_clock: state.logical_clock,
                        };
                    }
                    state.active_events.remove(&eid);
                    state.score.decoys_chased += 1;
                }
                StimulusType::InfiniteScroll => {
                    let eid = *event_id;
                    if let Some(e) = state.active_events.get_mut(&eid) {
                        e.status = StimulusStatus::Classified {
                            choice: *choice,
                            correct: false,
                            at_clock: state.logical_clock,
                        };
                    }
                    if let Some(e) = state.event_log.iter_mut().find(|e| e.id == eid) {
                        e.status = StimulusStatus::Classified {
                            choice: *choice,
                            correct: false,
                            at_clock: state.logical_clock,
                        };
                    }
                    if let Some(press) = &state.scroll_press {
                        if press.event_id == eid {
                            state.scroll_press = None;
                        }
                    }
                    state.active_events.remove(&eid);
                    state.score.scrolls_chased += 1;
                }
                StimulusType::Neutral => {
                    let eid = *event_id;
                    if let Some(e) = state.active_events.get_mut(&eid) {
                        e.status = StimulusStatus::Classified {
                            choice: *choice,
                            correct: false,
                            at_clock: state.logical_clock,
                        };
                    }
                    if let Some(e) = state.event_log.iter_mut().find(|e| e.id == eid) {
                        e.status = StimulusStatus::Classified {
                            choice: *choice,
                            correct: false,
                            at_clock: state.logical_clock,
                        };
                    }
                    state.active_events.remove(&eid);
                    state.score.neutrals_interacted += 1;
                }
            }
            state.score.energy_remaining = state.energy.max(0) as u32;
            state.score.recompute();
            None
        }
        Command::CloseDecoy { event_id } => {
            if state.paused {
                return Some(RejectionReason::AlreadyPaused);
            }
            let target_clock = env.logical_clock;
            advance_time_and_spawn(state, target_clock, config);

            let ev = match state.active_events.get(event_id) {
                Some(e) => e.clone(),
                None => {
                    return Some(RejectionReason::EventNotFound {
                        event_id: *event_id,
                    })
                }
            };
            if ev.status != StimulusStatus::Active {
                return Some(RejectionReason::EventNotActive { event_id: *event_id });
            }
            if ev.stim_type != StimulusType::Decoy {
                return Some(RejectionReason::WrongEventType {
                    event_id: *event_id,
                    expected: "decoy".to_string(),
                    got: ev.stim_type.to_string(),
                });
            }

            state.energy = (state.energy - config.energy_cost_close_decoy).max(0);

            let eid = *event_id;
            if let Some(e) = state.active_events.get_mut(&eid) {
                e.status = StimulusStatus::Closed {
                    at_clock: state.logical_clock,
                };
            }
            if let Some(e) = state.event_log.iter_mut().find(|e| e.id == eid) {
                e.status = StimulusStatus::Closed {
                    at_clock: state.logical_clock,
                };
            }
            state.active_events.remove(&eid);
            state.score.decoys_closed += 1;
            state.score.energy_remaining = state.energy.max(0) as u32;
            state.score.recompute();
            None
        }
        Command::ScrollPress { event_id } => {
            if state.paused {
                return Some(RejectionReason::AlreadyPaused);
            }
            let target_clock = env.logical_clock;
            advance_time_and_spawn(state, target_clock, config);

            if let Some(press) = &state.scroll_press {
                if press.event_id == *event_id {
                    return Some(RejectionReason::AlreadyPressing {
                        event_id: *event_id,
                    });
                } else {
                    return Some(RejectionReason::AlreadyPressing {
                        event_id: press.event_id,
                    });
                }
            }

            let ev = match state.active_events.get(event_id) {
                Some(e) => e.clone(),
                None => {
                    return Some(RejectionReason::EventNotFound {
                        event_id: *event_id,
                    })
                }
            };
            if ev.status != StimulusStatus::Active {
                return Some(RejectionReason::EventNotActive { event_id: *event_id });
            }
            if ev.stim_type != StimulusType::InfiniteScroll {
                return Some(RejectionReason::WrongEventType {
                    event_id: *event_id,
                    expected: "infinite_scroll".to_string(),
                    got: ev.stim_type.to_string(),
                });
            }

            state.scroll_press = Some(ScrollPressState {
                event_id: *event_id,
                started_at: state.logical_clock,
                accumulated_before_start_ms: ev.scroll_press_accumulated_ms,
            });
            None
        }
        Command::ScrollRelease => {
            if state.paused {
                return Some(RejectionReason::AlreadyPaused);
            }
            let target_clock = env.logical_clock;
            advance_time_and_spawn(state, target_clock, config);

            let press = match state.scroll_press.take() {
                Some(p) => p,
                None => return Some(RejectionReason::NotPressing),
            };

            let eid = press.event_id;
            let accumulated = press.accumulated_ms(state.logical_clock);

            drain_energy_during_press(state, press.started_at, state.logical_clock, config);

            if let Some(ev) = state.active_events.get_mut(&eid) {
                ev.scroll_press_accumulated_ms = accumulated;
            }
            if let Some(ev) = state.event_log.iter_mut().find(|e| e.id == eid) {
                ev.scroll_press_accumulated_ms = accumulated;
            }

            if accumulated >= config.scroll_press_required_ms {
                if let Some(ev) = state.active_events.get_mut(&eid) {
                    ev.status = StimulusStatus::ScrollClosed {
                        at_clock: state.logical_clock,
                        press_ms: accumulated,
                    };
                    state.active_events.remove(&eid);
                }
                if let Some(ev) = state.event_log.iter_mut().find(|e| e.id == eid) {
                    ev.status = StimulusStatus::ScrollClosed {
                        at_clock: state.logical_clock,
                        press_ms: accumulated,
                    };
                }
                state.score.scrolls_closed += 1;
                state.score.energy_remaining = state.energy.max(0) as u32;
                state.score.recompute();
            }
            None
        }
    }
}

pub fn advance_to_completion(state: &mut State, config: &Config) {
    if !state.is_finished() {
        advance_time_and_spawn(state, state.duration_ms, config);
    }
}

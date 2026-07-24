use crate::engine::hasher::hash_state;
use crate::engine::scoring::compute_score;
use crate::engine::state::GameState;
use crate::engine::types::*;

pub struct SimulationEngine {
    state: GameState,
}

impl SimulationEngine {
    pub fn new(seed: u64) -> Self {
        Self {
            state: GameState::new(seed),
        }
    }

    pub fn from_state(state: GameState) -> Self {
        Self { state }
    }

    pub fn state(&self) -> &GameState {
        &self.state
    }

    pub fn state_hash(&self) -> String {
        hash_state(&self.state)
    }

    pub fn score(&self) -> ScoreBreakdown {
        compute_score(&self.state)
    }

    pub fn submit_command(&mut self, command: Command) -> CommandResult {
        let result = self.process_command(&command);
        if matches!(result, CommandResult::Accepted) {
            self.log_command(command, result.clone());
        }
        result
    }

    fn log_command(&mut self, command: Command, result: CommandResult) {
        self.state.last_command_sequence += 1;
        self.state.command_log.push(LoggedCommand {
            sequence: self.state.last_command_sequence,
            command,
            result: result.clone(),
            sim_tick_after: self.state.sim_tick,
        });
    }

    fn validate_event_at_tick(&self, event_id: u64, tick: u64) -> Result<&StimulusEvent, RejectReason> {
        let event = self
            .state
            .events
            .iter()
            .find(|e| e.id == event_id)
            .ok_or(RejectReason::EventNotFound)?;

        if self.state.processed_event_ids.contains(&event_id) {
            return Err(RejectReason::EventAlreadyProcessed);
        }

        if event.appear_tick > tick {
            return Err(RejectReason::EventNotFound);
        }

        if event.expire_tick() <= tick {
            return Err(RejectReason::EventExpired);
        }

        Ok(event)
    }

    fn find_active_index(&self, event_id: u64) -> Option<usize> {
        self.state
            .active_events
            .iter()
            .position(|e| e.event.id == event_id)
    }

    fn process_command(&mut self, command: &Command) -> CommandResult {
        if self.state.is_over() && !matches!(command, Command::Pause { .. } | Command::Resume { .. }) {
            return CommandResult::Rejected(RejectReason::GameOver);
        }

        let cmd_tick = command.tick();

        if cmd_tick < self.state.last_command_tick {
            return CommandResult::Rejected(RejectReason::TimeTravel);
        }

        match command {
            Command::Pause { tick } => self.handle_pause(*tick),
            Command::Resume { tick } => self.handle_resume(*tick),
            Command::Classify { event_id, label, tick } => {
                if cmd_tick == self.state.last_command_tick {
                    return CommandResult::Rejected(RejectReason::OutOfOrder);
                }
                if self.state.paused {
                    return CommandResult::Rejected(RejectReason::Unauthorized);
                }
                if !TARGET_LABELS.contains(label) {
                    return CommandResult::Rejected(RejectReason::InvalidLabel);
                }
                match self.validate_event_at_tick(*event_id, *tick) {
                    Ok(_) => {}
                    Err(r) => return CommandResult::Rejected(r),
                }
                self.apply_classify(*event_id, *label, *tick)
            }
            Command::Wait { event_id, tick } => {
                if cmd_tick == self.state.last_command_tick {
                    return CommandResult::Rejected(RejectReason::OutOfOrder);
                }
                if self.state.paused {
                    return CommandResult::Rejected(RejectReason::Unauthorized);
                }
                match self.validate_event_at_tick(*event_id, *tick) {
                    Ok(_) => {}
                    Err(r) => return CommandResult::Rejected(r),
                }
                self.apply_wait(*event_id, *tick)
            }
            Command::CloseDecoy { event_id, tick, press_duration_ms } => {
                if cmd_tick == self.state.last_command_tick {
                    return CommandResult::Rejected(RejectReason::OutOfOrder);
                }
                if *press_duration_ms == 0 {
                    return CommandResult::Rejected(RejectReason::PressDurationZero);
                }
                if self.state.paused {
                    return CommandResult::Rejected(RejectReason::Unauthorized);
                }
                match self.validate_event_at_tick(*event_id, *tick) {
                    Ok(_) => {}
                    Err(r) => return CommandResult::Rejected(r),
                }
                self.apply_close_decoy(*event_id, *tick, *press_duration_ms)
            }
        }
    }

    fn handle_pause(&mut self, tick: u64) -> CommandResult {
        if self.state.paused {
            return CommandResult::Rejected(RejectReason::AlreadyPaused);
        }
        if self.state.is_over() {
            return CommandResult::Rejected(RejectReason::GameOver);
        }

        self.state.advance_to_tick(tick);
        if self.state.is_over() {
            self.state.last_command_tick = tick;
            self.state.last_command_key = Some("pause".to_string());
            return CommandResult::Accepted;
        }

        self.state.paused = true;
        self.state.status = GameStatus::Paused;
        self.state.last_command_tick = tick;
        self.state.last_command_key = Some("pause".to_string());
        CommandResult::Accepted
    }

    fn handle_resume(&mut self, tick: u64) -> CommandResult {
        if !self.state.paused {
            return CommandResult::Rejected(RejectReason::NotPaused);
        }

        self.state.paused = false;
        self.state.status = GameStatus::Running;
        self.state.last_command_tick = tick;
        self.state.last_command_key = Some("resume".to_string());

        self.state.advance_to_tick(tick);

        CommandResult::Accepted
    }

    fn apply_classify(&mut self, event_id: u64, label: char, tick: u64) -> CommandResult {
        self.state.advance_to_tick(tick);

        let event = self.state.events.iter().find(|e| e.id == event_id).unwrap();
        let idx = self.find_active_index(event_id).unwrap();

        match event.stimulus_type {
            StimulusType::Target => {
                let correct = event.correct_label == Some(label);
                if correct {
                    self.state.active_events[idx].status = EventStatus::CorrectlyClassified;
                    self.state.correct_classifications += 1;
                    self.state.energy += 10;
                } else {
                    self.state.active_events[idx].status = EventStatus::Misclassified;
                    self.state.misclassified.push((event_id, label));
                    self.state.energy -= 15;
                }
            }
            StimulusType::Decoy => {
                self.state.active_events[idx].status = EventStatus::DecoyChased;
                self.state.decoy_chase_count += 1;
                self.state.energy -= 20;
            }
            StimulusType::Neutral => {
                self.state.active_events[idx].status = EventStatus::DecoyChased;
                self.state.decoy_chase_count += 1;
                self.state.energy -= 10;
            }
            StimulusType::InfiniteScroll => {
                self.state.active_events[idx].status = EventStatus::DecoyChased;
                self.state.decoy_chase_count += 1;
                self.state.energy -= 25;
            }
        }

        self.state.processed_event_ids.push(event_id);
        self.state.last_command_tick = tick;
        self.state.last_command_key = Some(format!("classify:{}", event_id));

        if self.state.energy < 0 {
            self.state.energy = 0;
        }

        CommandResult::Accepted
    }

    fn apply_wait(&mut self, event_id: u64, tick: u64) -> CommandResult {
        self.state.advance_to_tick(tick);

        let event = self.state.events.iter().find(|e| e.id == event_id).unwrap();
        let idx = self.find_active_index(event_id).unwrap();

        match event.stimulus_type {
            StimulusType::Neutral => {
                self.state.active_events[idx].status = EventStatus::Waited;
                self.state.neutrals_waited_count += 1;
                self.state.energy += 5;
            }
            StimulusType::Target => {
                self.state.active_events[idx].status = EventStatus::DecoyChased;
                self.state.decoy_chase_count += 1;
                self.state.energy -= 20;
            }
            StimulusType::Decoy => {
                self.state.active_events[idx].status = EventStatus::DecoyChased;
                self.state.decoy_chase_count += 1;
                self.state.energy -= 15;
            }
            StimulusType::InfiniteScroll => {
                self.state.active_events[idx].status = EventStatus::DecoyChased;
                self.state.decoy_chase_count += 1;
                self.state.energy -= 15;
            }
        }

        self.state.processed_event_ids.push(event_id);
        self.state.last_command_tick = tick;
        self.state.last_command_key = Some(format!("wait:{}", event_id));

        if self.state.energy < 0 {
            self.state.energy = 0;
        }

        CommandResult::Accepted
    }

    fn apply_close_decoy(
        &mut self,
        event_id: u64,
        tick: u64,
        press_duration_ms: u64,
    ) -> CommandResult {
        self.state.advance_to_tick(tick);

        let event = self.state.events.iter().find(|e| e.id == event_id).unwrap();
        let idx = self.find_active_index(event_id).unwrap();

        match event.stimulus_type {
            StimulusType::Decoy => {
                self.state.active_events[idx].status = EventStatus::DecoyClosed;
                self.state.decoys_closed_count += 1;
                self.state.energy += 15;
                self.state.processed_event_ids.push(event_id);
            }
            StimulusType::InfiniteScroll => {
                let press_end_tick = tick + press_duration_ms;
                let ae = &self.state.active_events[idx];
                let continuous = match ae.scroll_press_last_end_tick {
                    None => true,
                    Some(last_end) => tick <= last_end + 1,
                };

                if !continuous {
                    self.state.active_events[idx].scroll_press_accumulated_ms = 0;
                }

                self.state.active_events[idx].scroll_press_accumulated_ms += press_duration_ms;
                self.state.active_events[idx].scroll_press_last_end_tick = Some(press_end_tick);

                let accumulated = self.state.active_events[idx].scroll_press_accumulated_ms;
                if accumulated >= INFINITE_SCROLL_PRESS_THRESHOLD_MS {
                    self.state.active_events[idx].status = EventStatus::ScrollClosed;
                    self.state.infinite_scrolls_closed_count += 1;
                    self.state.energy += 40;
                    self.state.processed_event_ids.push(event_id);
                }

                self.state.energy -= 1;
            }
            StimulusType::Target => {
                self.state.active_events[idx].status = EventStatus::DecoyChased;
                self.state.decoy_chase_count += 1;
                self.state.energy -= 20;
                self.state.processed_event_ids.push(event_id);
            }
            StimulusType::Neutral => {
                self.state.active_events[idx].status = EventStatus::DecoyChased;
                self.state.decoy_chase_count += 1;
                self.state.energy -= 10;
                self.state.processed_event_ids.push(event_id);
            }
        }

        self.state.last_command_tick = tick;
        self.state.last_command_key = Some(format!("closedecoy:{}", event_id));

        if self.state.energy < 0 {
            self.state.energy = 0;
        }

        CommandResult::Accepted
    }

    pub fn advance_time(&mut self, target_tick: u64) {
        self.state.advance_to_tick(target_tick);
    }

    pub fn replay_commands(&mut self, commands: &[Command]) -> Vec<CommandResult> {
        let mut results = Vec::new();
        for cmd in commands {
            results.push(self.submit_command(cmd.clone()));
        }
        results
    }

    pub fn check_invariants(&self) -> Result<(), String> {
        self.state.check_invariants()?;

        let total_responses = self.state.correct_classifications
            + self.state.misclassified.len() as u64
            + self.state.neutrals_waited_count
            + self.state.decoy_chase_count
            + self.state.decoys_closed_count
            + self.state.infinite_scrolls_closed_count;

        let processed_count = self.state.processed_event_ids.len() as u64;
        if total_responses != processed_count {
            return Err(format!(
                "Response count ({}) doesn't match processed count ({})",
                total_responses, processed_count
            ));
        }

        if self.state.energy > INITIAL_ENERGY + (self.state.events.len() as i32) * 40 {
            return Err(format!("Energy {} exceeds maximum possible", self.state.energy));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_deterministic_same_seed() {
        let mut eng1 = SimulationEngine::new(42);
        let mut eng2 = SimulationEngine::new(42);
        assert_eq!(eng1.state_hash(), eng2.state_hash());

        let cmd = Command::Pause { tick: 5000 };
        let r1 = eng1.submit_command(cmd.clone());
        let r2 = eng2.submit_command(cmd);
        assert_eq!(r1, r2);
        assert_eq!(eng1.state_hash(), eng2.state_hash());
    }

    #[test]
    fn test_time_travel_rejected() {
        let mut eng = SimulationEngine::new(42);
        let h0 = eng.state_hash();
        eng.submit_command(Command::Pause { tick: 5000 });
        let result = eng.submit_command(Command::Pause { tick: 3000 });
        assert!(matches!(result, CommandResult::Rejected(RejectReason::TimeTravel)));
    }

    #[test]
    fn test_double_pause_rejected() {
        let mut eng = SimulationEngine::new(42);
        eng.submit_command(Command::Pause { tick: 5000 });
        let h = eng.state_hash();
        let result = eng.submit_command(Command::Pause { tick: 6000 });
        assert!(matches!(result, CommandResult::Rejected(RejectReason::AlreadyPaused)));
        assert_eq!(eng.state_hash(), h);
    }

    #[test]
    fn test_resume_without_pause_rejected() {
        let mut eng = SimulationEngine::new(42);
        let h = eng.state_hash();
        let result = eng.submit_command(Command::Resume { tick: 5000 });
        assert!(matches!(result, CommandResult::Rejected(RejectReason::NotPaused)));
        assert_eq!(eng.state_hash(), h);
    }

    #[test]
    fn test_pause_freezes_time() {
        let mut eng = SimulationEngine::new(42);
        eng.submit_command(Command::Pause { tick: 5000 });
        eng.advance_time(20000);
        assert_eq!(eng.state().sim_tick, 5000);
        eng.submit_command(Command::Resume { tick: 20000 });
        assert_eq!(eng.state().sim_tick, 20000);
    }

    #[test]
    fn test_classify_target() {
        let mut eng = SimulationEngine::new(100);
        eng.advance_time(3000);
        let target_event = eng
            .state()
            .active_events
            .iter()
            .find(|ae| ae.event.stimulus_type == StimulusType::Target)
            .cloned();

        if let Some(ae) = target_event {
            let correct_label = ae.event.correct_label.unwrap();
            let cmd = Command::Classify {
                event_id: ae.event.id,
                label: correct_label,
                tick: 3000,
            };
            let result = eng.submit_command(cmd);
            assert!(matches!(result, CommandResult::Accepted));
        }
    }
}

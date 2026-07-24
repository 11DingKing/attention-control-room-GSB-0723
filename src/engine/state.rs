use serde::{Deserialize, Serialize};

use crate::engine::prng::DeterministicPrng;
use crate::engine::types::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameState {
    pub seed: u64,
    pub sim_tick: u64,
    pub paused: bool,
    pub last_command_tick: u64,
    pub last_command_key: Option<String>,
    pub last_command_sequence: u64,
    pub events: Vec<StimulusEvent>,
    pub active_events: Vec<ActiveEventState>,
    pub processed_event_ids: Vec<u64>,
    pub misclassified: Vec<(u64, char)>,
    pub missed_event_ids: Vec<u64>,
    pub decoy_chase_count: u64,
    pub decoys_closed_count: u64,
    pub neutrals_waited_count: u64,
    pub infinite_scrolls_closed_count: u64,
    pub correct_classifications: u64,
    pub energy: i32,
    pub command_log: Vec<LoggedCommand>,
    pub status: GameStatus,
    pub event_index: usize,
}

impl GameState {
    pub fn new(seed: u64) -> Self {
        let events = Self::generate_events(seed);
        Self {
            seed,
            sim_tick: 0,
            paused: false,
            last_command_tick: 0,
            last_command_key: None,
            last_command_sequence: 0,
            events,
            active_events: Vec::new(),
            processed_event_ids: Vec::new(),
            misclassified: Vec::new(),
            missed_event_ids: Vec::new(),
            decoy_chase_count: 0,
            decoys_closed_count: 0,
            neutrals_waited_count: 0,
            infinite_scrolls_closed_count: 0,
            correct_classifications: 0,
            energy: INITIAL_ENERGY,
            command_log: Vec::new(),
            status: GameStatus::Running,
            event_index: 0,
        }
    }

    fn generate_events(seed: u64) -> Vec<StimulusEvent> {
        let mut prng = DeterministicPrng::new(seed);
        let mut events = Vec::new();
        let mut current_tick: u64 = 1000;
        let mut id: u64 = 0;

        while current_tick < SIM_DURATION_MS - EVENT_LIFETIME_MS {
            let type_roll = prng.next_f64();
            let stimulus_type = if type_roll < 0.40 {
                StimulusType::Target
            } else if type_roll < 0.65 {
                StimulusType::Decoy
            } else if type_roll < 0.88 {
                StimulusType::Neutral
            } else {
                StimulusType::InfiniteScroll
            };

            let lifetime_ms = match stimulus_type {
                StimulusType::InfiniteScroll => prng.next_range(4000, 8000),
                _ => EVENT_LIFETIME_MS,
            };

            let correct_label = if stimulus_type == StimulusType::Target {
                let idx = prng.next_range(0, TARGET_LABELS.len() as u64) as usize;
                Some(TARGET_LABELS[idx])
            } else {
                None
            };

            events.push(StimulusEvent {
                id,
                stimulus_type,
                appear_tick: current_tick,
                lifetime_ms,
                correct_label,
            });

            id += 1;

            let gap = match stimulus_type {
                StimulusType::InfiniteScroll => prng.next_range(3000, 6000),
                _ => prng.next_range(1500, 4000),
            };
            current_tick += gap;
        }

        events
    }

    pub fn advance_to_tick(&mut self, target_tick: u64) {
        if target_tick <= self.sim_tick {
            return;
        }
        if self.paused {
            return;
        }

        while self.event_index < self.events.len()
            && self.events[self.event_index].appear_tick <= target_tick
        {
            let event = &self.events[self.event_index];
            self.active_events.push(ActiveEventState {
                event: event.clone(),
                status: EventStatus::Active,
                scroll_press_accumulated_ms: 0,
                scroll_press_last_end_tick: None,
            });
            self.event_index += 1;
        }

        let mut i = 0;
        while i < self.active_events.len() {
            let ae = &self.active_events[i];
            if ae.status == EventStatus::Active && ae.event.expire_tick() <= target_tick {
                let expired = self.active_events.remove(i);
                match expired.event.stimulus_type {
                    StimulusType::Target => {
                        self.missed_event_ids.push(expired.event.id);
                    }
                    StimulusType::Neutral => {
                        self.missed_event_ids.push(expired.event.id);
                    }
                    _ => {}
                }
                self.energy -= 5;
            } else {
                i += 1;
            }
        }

        self.sim_tick = target_tick.min(SIM_DURATION_MS);

        if self.sim_tick >= SIM_DURATION_MS {
            self.finalize_game();
        }
    }

    fn finalize_game(&mut self) {
        let still_active: Vec<ActiveEventState> = self
            .active_events
            .iter()
            .filter(|ae| ae.status == EventStatus::Active)
            .cloned()
            .collect();
        for ae in still_active {
            match ae.event.stimulus_type {
                StimulusType::Target | StimulusType::Neutral => {
                    self.missed_event_ids.push(ae.event.id);
                }
                _ => {}
            }
        }
        self.active_events
            .retain(|ae| ae.status != EventStatus::Active);
        self.status = GameStatus::Completed;
        if self.energy < 0 {
            self.energy = 0;
        }
    }

    pub fn is_over(&self) -> bool {
        self.status == GameStatus::Completed
    }

    pub fn get_active_event(&self, event_id: u64) -> Option<&ActiveEventState> {
        self.active_events.iter().find(|ae| ae.event.id == event_id)
    }

    pub fn get_active_event_mut(&mut self, event_id: u64) -> Option<&mut ActiveEventState> {
        self.active_events
            .iter_mut()
            .find(|ae| ae.event.id == event_id)
    }

    pub fn event_exists(&self, event_id: u64) -> bool {
        self.events.iter().any(|e| e.id == event_id)
    }

    pub fn event_is_active(&self, event_id: u64) -> bool {
        self.get_active_event(event_id).is_some()
    }

    pub fn is_duplicate(&self, command: &Command) -> bool {
        match command {
            Command::Classify { event_id, .. }
            | Command::Wait { event_id, .. }
            | Command::CloseDecoy { event_id, .. } => self.processed_event_ids.contains(event_id),
            Command::Pause { .. } => {
                self.last_command_key.as_deref() == Some("pause") && self.paused
            }
            Command::Resume { .. } => {
                self.last_command_key.as_deref() == Some("resume") && !self.paused
            }
        }
    }

    pub fn total_targets(&self) -> u64 {
        self.events
            .iter()
            .filter(|e| e.stimulus_type == StimulusType::Target)
            .count() as u64
    }

    pub fn total_decoys(&self) -> u64 {
        self.events
            .iter()
            .filter(|e| e.stimulus_type == StimulusType::Decoy)
            .count() as u64
    }

    pub fn total_neutrals(&self) -> u64 {
        self.events
            .iter()
            .filter(|e| e.stimulus_type == StimulusType::Neutral)
            .count() as u64
    }

    pub fn total_infinite_scrolls(&self) -> u64 {
        self.events
            .iter()
            .filter(|e| e.stimulus_type == StimulusType::InfiniteScroll)
            .count() as u64
    }

    pub fn check_invariants(&self) -> Result<(), String> {
        let sorted_events = {
            let mut evts = self.events.clone();
            evts.sort_by_key(|e| e.id);
            evts
        };
        for i in 1..sorted_events.len() {
            if sorted_events[i].appear_tick < sorted_events[i - 1].appear_tick {
                return Err(format!(
                    "Events not in tick order: event {} at tick {} before event {} at tick {}",
                    sorted_events[i].id,
                    sorted_events[i].appear_tick,
                    sorted_events[i - 1].id,
                    sorted_events[i - 1].appear_tick
                ));
            }
        }

        if self.sim_tick > SIM_DURATION_MS {
            return Err(format!("sim_tick {} exceeds duration {}", self.sim_tick, SIM_DURATION_MS));
        }

        for ev in &sorted_events {
            if ev.appear_tick >= SIM_DURATION_MS {
                return Err(format!("Event {} appears after game end", ev.id));
            }
        }

        Ok(())
    }
}

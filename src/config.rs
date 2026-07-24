#[derive(Clone, Debug)]
pub struct Config {
    pub bind_addr: String,
    pub database_path: String,
    pub session_duration_ms: u64,
    pub initial_energy: u32,
    pub target_lifetime_ms: u64,
    pub decoy_lifetime_ms: u64,
    pub neutral_lifetime_ms: u64,
    pub scroll_press_required_ms: u64,
    pub energy_cost_classify: i32,
    pub energy_cost_close_decoy: i32,
    pub energy_cost_scroll_per_ms: f64,
    pub min_event_gap_ms: u64,
    pub max_event_gap_ms: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind_addr: "127.0.0.1:3000".to_string(),
            database_path: "attention.db".to_string(),
            session_duration_ms: 7 * 60 * 1000,
            initial_energy: 100,
            target_lifetime_ms: 5000,
            decoy_lifetime_ms: 8000,
            neutral_lifetime_ms: 3000,
            scroll_press_required_ms: 2000,
            energy_cost_classify: 3,
            energy_cost_close_decoy: 1,
            energy_cost_scroll_per_ms: 1.0 / 400.0,
            min_event_gap_ms: 2000,
            max_event_gap_ms: 8000,
        }
    }
}

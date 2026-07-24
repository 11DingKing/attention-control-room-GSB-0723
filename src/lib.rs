//! Attention Control Room — an auditable, deterministic attention simulation
//! and replay engine.
//!
//! Health-education disclaimer: this crate is an educational / training tool
//! about sustaining attention. It is **not a medical device** and provides
//! **no medical diagnosis**. See [`HEALTH_DISCLAIMER`].

pub mod api;
pub mod audit;
pub mod sim;
pub mod store;

/// The disclaimer surfaced by the API on every session.
pub const HEALTH_DISCLAIMER: &str =
    "This simulation is for health education and attention-training purposes only. \
     It is not a medical device and does not provide medical diagnosis or advice.";

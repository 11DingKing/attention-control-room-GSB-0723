//! Deterministic stimulus events.
//!
//! The engine pre-generates the full schedule of stimuli from the seed alone.
//! Because the schedule is a pure function of the seed, two servers replaying
//! the same session will agree on every stimulus down to the byte.

use serde::{Deserialize, Serialize};

use super::rng::DetRng;
use super::SESSION_DURATION_MS;

/// The four classes of stimulus the room can present.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum StimulusClass {
    /// A genuine target the player *should* classify (act on).
    Target,
    /// A distractor the player *should* ignore; acting on it is a miss of focus.
    Distractor,
    /// A decoy that lures the player into chasing (the "infinite scroll" lure).
    Decoy,
    /// A rest cue rewarding the player for waiting instead of acting.
    Rest,
}

impl StimulusClass {
    /// Stable ordinal used both for hashing and for deterministic generation.
    pub fn ordinal(self) -> u8 {
        match self {
            StimulusClass::Target => 0,
            StimulusClass::Distractor => 1,
            StimulusClass::Decoy => 2,
            StimulusClass::Rest => 3,
        }
    }
}

/// A single scheduled stimulus.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stimulus {
    /// Monotonic id, assigned in spawn order starting at 0.
    pub id: u32,
    /// Simulated spawn time in milliseconds from session start.
    pub spawn_ms: u64,
    /// How long (in sim ms) the stimulus stays actionable after spawning.
    pub ttl_ms: u64,
    /// Which class this stimulus belongs to.
    pub class: StimulusClass,
}

impl Stimulus {
    /// The last simulated instant at which this stimulus can still be acted on.
    pub fn deadline_ms(&self) -> u64 {
        self.spawn_ms + self.ttl_ms
    }
}

/// Deterministically build the full stimulus schedule for a seed.
///
/// The schedule is sorted by `(spawn_ms, id)` so iteration order is stable.
pub fn generate_schedule(seed: u64) -> Vec<Stimulus> {
    let mut rng = DetRng::new(seed);
    let mut out = Vec::new();
    let mut clock: u64 = 0;
    let mut id: u32 = 0;

    // Walk forward through the 7 minute window emitting stimuli spaced by a
    // deterministic gap. Everything is integer arithmetic on the RNG stream.
    loop {
        // Gap of 900..=2600 ms between spawns.
        let gap = rng.range_inclusive(900, 2600) as u64;
        clock += gap;
        if clock >= SESSION_DURATION_MS {
            break;
        }

        // Weighted class selection: targets are most common, decoys rarer.
        // Weights: Target 45, Distractor 30, Decoy 15, Rest 10 (sum 100).
        let roll = rng.below(100);
        let class = if roll < 45 {
            StimulusClass::Target
        } else if roll < 75 {
            StimulusClass::Distractor
        } else if roll < 90 {
            StimulusClass::Decoy
        } else {
            StimulusClass::Rest
        };

        // TTL depends on class but stays deterministic.
        let ttl_ms = match class {
            StimulusClass::Target => rng.range_inclusive(1200, 2200) as u64,
            StimulusClass::Distractor => rng.range_inclusive(1000, 1800) as u64,
            StimulusClass::Decoy => rng.range_inclusive(1500, 3000) as u64,
            StimulusClass::Rest => rng.range_inclusive(800, 1500) as u64,
        };

        out.push(Stimulus {
            id,
            spawn_ms: clock,
            ttl_ms,
            class,
        });
        id += 1;
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_is_deterministic() {
        assert_eq!(generate_schedule(123), generate_schedule(123));
    }

    #[test]
    fn schedule_within_window_and_sorted() {
        let sched = generate_schedule(999);
        assert!(!sched.is_empty());
        for w in sched.windows(2) {
            assert!(w[0].spawn_ms <= w[1].spawn_ms);
            assert!(w[0].id < w[1].id);
        }
        for s in &sched {
            assert!(s.spawn_ms < SESSION_DURATION_MS);
        }
    }

    #[test]
    fn different_seeds_differ() {
        assert_ne!(generate_schedule(1), generate_schedule(2));
    }
}

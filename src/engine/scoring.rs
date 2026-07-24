use crate::engine::state::GameState;
use crate::engine::types::*;

pub fn compute_score(state: &GameState) -> ScoreBreakdown {
    let total_targets = state.total_targets();
    let total_decoys = state.total_decoys();
    let total_neutrals = state.total_neutrals();
    let total_infinite_scrolls = state.total_infinite_scrolls();

    let correct = state.correct_classifications;
    let misclassifications = state.misclassified.len() as u64;
    let missed = state.missed_event_ids.len() as u64;
    let decoy_chases = state.decoy_chase_count;
    let decoys_closed = state.decoys_closed_count;
    let neutrals_waited = state.neutrals_waited_count;
    let scrolls_closed = state.infinite_scrolls_closed_count;

    let accuracy = if total_targets > 0 {
        correct as f64 / total_targets as f64
    } else {
        1.0
    };

    let accuracy_score = (correct as i32) * 100;
    let miss_penalty = (missed as i32) * 50;
    let misclassify_penalty = (misclassifications as i32) * 75;
    let decoy_chase_penalty = (decoy_chases as i32) * 60;
    let decoy_close_bonus = (decoys_closed as i32) * 30;
    let wait_bonus = (neutrals_waited as i32) * 20;
    let scroll_bonus = (scrolls_closed as i32) * 80;

    let energy_bonus = state.energy;

    let final_score = accuracy_score + decoy_close_bonus + wait_bonus + scroll_bonus + energy_bonus
        - miss_penalty
        - misclassify_penalty
        - decoy_chase_penalty;

    ScoreBreakdown {
        correct_classifications: correct,
        misclassifications,
        missed_events: missed,
        decoy_chases,
        decoys_properly_closed: decoys_closed,
        neutrals_waited,
        infinite_scrolls_closed: scrolls_closed,
        total_targets,
        total_decoys,
        total_neutrals,
        total_infinite_scrolls,
        accuracy,
        energy_remaining: state.energy,
        final_score,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_initial_score() {
        let state = GameState::new(42);
        let score = compute_score(&state);
        assert_eq!(score.correct_classifications, 0);
        assert_eq!(score.energy_remaining, INITIAL_ENERGY);
    }
}

// ─── tests/rhythm_tests.rs ───────────────────────────────────────────────────
// Deterministic probability and swing.

use crate::sequencer::{prob_hit, swung_step_len};

#[test]
fn probability_edges_are_certain() {
    for step in 0..64 {
        assert!(prob_hit(1.0, step, 3, 7));
        assert!(!prob_hit(0.0, step, 3, 7));
    }
}

#[test]
fn probability_is_deterministic_and_roughly_proportional() {
    let hits = |prob: f32| {
        (0..4000)
            .filter(|&loop_count| prob_hit(prob, 5, loop_count, 2))
            .count()
    };
    assert_eq!(hits(0.3), hits(0.3));
    let quarter = hits(0.25) as f32 / 4000.0;
    assert!((quarter - 0.25).abs() < 0.05, "{quarter}");
}

#[test]
fn swing_lengthens_on_beats_and_keeps_each_pair() {
    assert_eq!(swung_step_len(100.0, 0, 0.0), 100.0);
    assert_eq!(swung_step_len(100.0, 0, 0.5), 125.0);
    assert_eq!(swung_step_len(100.0, 1, 0.5), 75.0);
    let pair = swung_step_len(100.0, 2, 0.3) + swung_step_len(100.0, 3, 0.3);
    assert!((pair - 200.0).abs() < 1e-9);
    assert_eq!(swung_step_len(100.0, 0, 7.0), 150.0, "clamped to 1");
}

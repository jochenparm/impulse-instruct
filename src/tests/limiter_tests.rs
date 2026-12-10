// ─── tests/limiter_tests.rs ──────────────────────────────────────────────────
// The master's safety limiter.

use crate::audio::db_to_lin;
use crate::audio::limiter::Limiter;

#[test]
fn quiet_input_passes_after_the_lookahead() {
    // threshold 1.0 (0 dB): nothing below the ceiling is limited; the
    // output is the input delayed by the lookahead.
    let mut l = Limiter::new();
    let mut passed = false;
    for i in 0..2_000 {
        let x = 0.3 * (i as f32 * 0.05).sin();
        let out = l.process(x, 1.0, 1.0, 0.3, 0.5, 48_000.0);
        assert!(out.is_finite());
        passed |= i > 600 && out.abs() > 0.05;
    }
    assert!(passed);
}

#[test]
fn loud_input_stays_under_the_ceiling() {
    let mut l = Limiter::new();
    let mut peak = 0.0f32;
    for i in 0..4_000 {
        let x = 2.0 * (i as f32 * 0.05).sin();
        let out = l.process(x, 0.0, 0.5, 0.3, 0.5, 48_000.0);
        assert!(out.is_finite());
        if i > 800 {
            peak = peak.max(out.abs());
        }
    }
    // ceiling 0.5 → −6 dB; a tiny overshoot at the very first peak is allowed.
    let ceiling = db_to_lin(-6.0);
    assert!(peak <= ceiling * 1.05, "peak {peak} over ceiling {ceiling}");
}

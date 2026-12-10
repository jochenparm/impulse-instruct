// ─── tests/conditional_trigger_tests.rs ──────────────────────────────────────
// Cycle conditions: fire on every Nth pass of a pattern.

use crate::sequencer::cond_gate;

#[test]
fn cond_gate_zero_always_fires() {
    for cycle in 0..16 {
        assert!(cond_gate(cycle, 0));
    }
}

#[test]
fn cond_gate_one_fires_every_other_cycle() {
    assert!(cond_gate(0, 1));
    assert!(!cond_gate(1, 1));
    assert!(cond_gate(2, 1));
    assert!(!cond_gate(3, 1));
}

#[test]
fn cond_gate_three_fires_every_fourth_cycle() {
    assert!(cond_gate(0, 3));
    assert!(!cond_gate(1, 3));
    assert!(!cond_gate(2, 3));
    assert!(!cond_gate(3, 3));
    assert!(cond_gate(4, 3));
}

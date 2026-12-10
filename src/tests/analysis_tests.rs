// ─── tests/analysis_tests.rs ─────────────────────────────────────────────────
// Level alerts from an audio analysis.

use crate::audio::analysis::AudioAnalysis;

#[test]
fn clipping_detected() {
    let a = AudioAnalysis {
        peak_db: -0.5,
        ..Default::default()
    };
    assert!(a.alerts().contains(&"CLIPPING"));
}

#[test]
fn near_clip_detected() {
    let a = AudioAnalysis {
        peak_db: -1.2,
        ..Default::default()
    };
    assert!(a.alerts().contains(&"near clip"));
}

#[test]
fn near_clip_not_triggered_at_minus_2() {
    // -2 dB is comfortably below the new threshold; it shouldn't alarm.
    let a = AudioAnalysis {
        peak_db: -2.0,
        ..Default::default()
    };
    assert!(!a.alerts().contains(&"near clip"));
}

#[test]
fn silence_detected() {
    let a = AudioAnalysis {
        peak_db: -50.0,
        ..Default::default()
    };
    assert!(a.alerts().contains(&"near silence"));
}

#[test]
fn normal_levels_no_alerts() {
    let a = AudioAnalysis {
        sub_rms_db: -20.0,
        low_rms_db: -15.0,
        mid_rms_db: -12.0,
        high_rms_db: -18.0,
        peak_db: -6.0,
        crest_db: 8.0,
        transients_per_bar: 4.0,
        duration_secs: 2.0,
    };
    assert!(a.alerts().is_empty());
}

#[test]
fn harsh_highs_detected() {
    let a = AudioAnalysis {
        high_rms_db: -4.0,
        peak_db: -6.0,
        crest_db: 8.0,
        ..Default::default()
    };
    assert!(a.alerts().contains(&"harsh highs"));
}

#[test]
fn over_compressed_detected() {
    let a = AudioAnalysis {
        peak_db: -8.0,
        crest_db: 2.0,
        ..Default::default()
    };
    assert!(a.alerts().contains(&"over-compressed"));
}

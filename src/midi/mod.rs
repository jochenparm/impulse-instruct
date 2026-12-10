//! MIDI: output through the ALSA sequencer, Standard MIDI File helpers and
//! MIDI clock arithmetic.

pub mod clock_sync;
pub mod device;
pub mod device_monitor;
pub mod file;
pub mod io;
pub mod modulation;
pub mod monitor;
pub mod record;
pub mod router;
pub mod rules;
pub mod seq;
pub mod smf;
pub mod studio;

/// MIDI timing-clock resolution: 24 pulses per quarter note, as specified by
/// the MIDI 1.0 standard.  Used to compute the clock-out tick interval from
/// BPM and to recover BPM from incoming clock pulses.
pub const MIDI_CLOCK_PPQN: f64 = 24.0;

/// Samples between consecutive MIDI clock pulses (0xF8) at the given
/// BPM and sample rate.  24 PPQN means a 120-BPM clock fires every
/// 60s ÷ (120 × 24) ≈ 20.8 ms — at 48 kHz that's exactly 1000 samples.
/// Pure helper so the audio thread's clock-out accumulator can be
/// unit-tested without an audio engine.  Returns f64 to keep the
/// accumulator math precise across millions of pulses per session.
#[inline]
pub fn midi_clock_tick_interval_samples(bpm: f32, sample_rate: f32) -> f64 {
    let bpm = (bpm as f64).max(1.0);
    (sample_rate as f64 * 60.0) / (bpm * MIDI_CLOCK_PPQN)
}

/// True when an inter-pulse interval (seconds between two clock
/// pulses) is plausible enough to feed into the BPM averager.
/// Caps at 10 ms = 300 BPM (the upper bound of the BPM slider) and
/// 300 ms ≈ 7.5 BPM (slower than any plausible source clock).
/// Outside the window we discard the sample as a glitch — a short
/// interval is usually a doubled-up pulse, a long one usually a
/// dropped pulse or a paused source.
#[inline]
pub fn is_valid_clock_interval(secs: f64) -> bool {
    secs > 0.01 && secs < 0.30
}

/// Convert an averaged inter-pulse interval (seconds) into BPM.
/// 24 PPQN: BPM = 60 / (avg × 24).  Returns 0.0 for non-positive
/// inputs so a buggy averager (empty window, divide-by-zero) can't
/// poison the BPM display.
#[inline]
pub fn clock_interval_to_bpm(avg_secs: f64) -> f32 {
    if avg_secs <= 0.0 {
        return 0.0;
    }
    (60.0 / (avg_secs * MIDI_CLOCK_PPQN)) as f32
}

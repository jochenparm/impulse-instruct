//! Audio analysis and the master's safety limiter.

pub mod analysis;
pub mod capture;
pub mod limiter;
pub mod onset;
pub mod spectrum;

/// Concert pitch: A4 is MIDI note 69 at 440 Hz.
pub const A4_MIDI: f32 = 69.0;
pub const A4_HZ: f32 = 440.0;

/// Convert decibels into a linear amplitude via `10^(dB/20)`.
pub fn db_to_lin(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

/// Convert a linear amplitude into decibels via `20 · log10(lin)`.  At
/// `lin = 0` this returns `-inf`; callers floor as needed.
pub fn lin_to_db(lin: f32) -> f32 {
    20.0 * lin.log10()
}

/// Frequency in Hz to a fractional MIDI note number (12-TET).
pub fn hz_to_midi(hz: f32) -> f32 {
    A4_MIDI + 12.0 * (hz / A4_HZ).log2()
}

/// MIDI note number to frequency in Hz (12-TET).
pub fn midi_to_hz(note: f32) -> f32 {
    A4_HZ * 2.0_f32.powf((note - A4_MIDI) / 12.0)
}

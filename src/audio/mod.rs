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

/// The project recorder and offline renders share an IEEE float stereo format.
pub(crate) fn stereo_header(sample_rate: u32, frames: usize) -> Option<Vec<u8>> {
    let data = u32::try_from(frames.checked_mul(8)?).ok()?;
    let size = data.checked_add(36)?;
    let byte_rate = sample_rate.checked_mul(8)?;
    let mut header = Vec::with_capacity(44);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&size.to_le_bytes());
    header.extend_from_slice(b"WAVEfmt ");
    header.extend_from_slice(&16u32.to_le_bytes());
    // IEEE float, two channels, eight bytes a frame.
    header.extend_from_slice(&3u16.to_le_bytes());
    header.extend_from_slice(&2u16.to_le_bytes());
    header.extend_from_slice(&sample_rate.to_le_bytes());
    header.extend_from_slice(&byte_rate.to_le_bytes());
    header.extend_from_slice(&8u16.to_le_bytes());
    header.extend_from_slice(&32u16.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data.to_le_bytes());
    Some(header)
}

//! The instrument every format wraps: parameters, voices and state.
//!
//! A note is a cosine without an envelope that starts at phase 0 on the
//! exact frame of its note-on, so a test can predict every sample.

use std::f64::consts::TAU;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub struct Param {
    pub name: &'static str,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    /// Integer values only.
    pub stepped: bool,
}

/// Parameter `i` has the id `i + 1` in CLAP and VST3; in LV2 each is a
/// control port.
pub const PARAMS: [Param; 2] = [
    Param {
        name: "gain",
        min: 0.0,
        max: 1.0,
        default: 0.5,
        stepped: false,
    },
    Param {
        name: "octave",
        min: -2.0,
        max: 2.0,
        default: 0.0,
        stepped: true,
    },
];
pub const GAIN: usize = 0;
pub const OCTAVE: usize = 1;
/// The size of a saved state: each parameter as a little-endian `f64`.
pub const STATE_BYTES: usize = 8 * PARAMS.len();
const MAX_VOICES: usize = 16;

/// The parameter values (as `f64` bits), written and read by any thread.
pub struct Params {
    values: [AtomicU64; PARAMS.len()],
}

impl Default for Params {
    fn default() -> Self {
        Params {
            values: PARAMS
                .each_ref()
                .map(|p| AtomicU64::new(p.default.to_bits())),
        }
    }
}

impl Params {
    pub fn get(&self, index: usize) -> f64 {
        f64::from_bits(self.values[index].load(Relaxed))
    }

    /// Set parameter `index`, limited to its range (and rounded, if it is
    /// stepped).  An unknown index is ignored.
    pub fn set(&self, index: usize, value: f64) {
        let Some(param) = PARAMS.get(index) else {
            return;
        };
        let value = if param.stepped { value.round() } else { value };
        let value = value.clamp(param.min, param.max);
        self.values[index].store(value.to_bits(), Relaxed);
    }

    pub fn save(&self) -> [u8; STATE_BYTES] {
        let mut state = [0; STATE_BYTES];
        for (index, chunk) in state.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            *chunk = self.get(index).to_le_bytes();
        }
        state
    }

    /// Load a state from [`save`](Self::save); `false` (and nothing
    /// changed) if it is not one.
    pub fn load(&self, state: &[u8]) -> bool {
        let Ok(state) = <&[u8; STATE_BYTES]>::try_from(state) else {
            return false;
        };
        for (index, value) in state.as_chunks::<8>().0.iter().enumerate() {
            self.set(index, f64::from_le_bytes(*value));
        }
        true
    }
}

#[derive(Clone, Copy)]
struct Voice {
    key: u8,
    velocity: f64,
    phase: f64,
}

/// The sounding notes.
pub struct Synth {
    sample_rate: f64,
    voices: [Option<Voice>; MAX_VOICES],
}

impl Synth {
    pub fn new(sample_rate: f64) -> Synth {
        Synth {
            sample_rate,
            voices: [None; MAX_VOICES],
        }
    }

    /// Start a note from phase 0; ignored when every voice sounds.
    pub fn note_on(&mut self, key: u8, velocity: f64) {
        if let Some(voice) = self.voices.iter_mut().find(|v| v.is_none()) {
            *voice = Some(Voice {
                key,
                velocity,
                phase: 0.0,
            });
        }
    }

    /// End every note of `key`.
    pub fn note_off(&mut self, key: u8) {
        for voice in &mut self.voices {
            if voice.is_some_and(|v| v.key == key) {
                *voice = None;
            }
        }
    }

    pub fn all_off(&mut self) {
        self.voices = [None; MAX_VOICES];
    }

    /// Render the stretch between two events, during which nothing changes.
    pub fn render(&mut self, params: &Params, out: &mut [f32]) {
        let (gain, octave) = (params.get(GAIN), params.get(OCTAVE));
        out.fill(0.0);
        for voice in self.voices.iter_mut().flatten() {
            let key = f64::from(voice.key);
            let frequency = 440.0 * 2f64.powf((key - 69.0 + 12.0 * octave) / 12.0);
            let step = TAU * frequency / self.sample_rate;
            for sample in out.iter_mut() {
                *sample += (gain * voice.velocity * voice.phase.cos()) as f32;
                voice.phase += step;
            }
        }
    }
}

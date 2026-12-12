//! Transport-synced and note-triggered modulation of track parameters and MIDI CCs.

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};

use super::{InsertId, PPQ, TrackId};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    Sine,
    Triangle,
    Square,
    Saw,
    /// Sample and hold a seeded random level for each period.
    Random,
    /// Repeat a sequence of levels, holding each for one period.
    Step,
    /// Attack, decay, sustain and release triggered by the track's notes.
    Envelope,
}

/// The unipolar value at a phase in cycles, using the shape's default settings and no notes.
pub fn mod_value(shape: Shape, phase: f64) -> f64 {
    Modulator {
        shape,
        period_ticks: 1,
        ..Modulator::default()
    }
    .amount_at(phase, None)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ModTarget {
    /// A parameter of the track's instrument or of one of its inserts.
    Param { insert: Option<InsertId>, id: u32 },
    /// A controller on the track's assigned MIDI port and channel.
    Cc {
        #[schemars(range(max = 127))]
        controller: u8,
    },
}

/// The last note-on retriggers the attack. Releasing the last held note starts release.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NoteGate {
    pub triggered_at: f64,
    pub released_at: Option<f64>,
}

/// Linear ADSR stages in song ticks (960 per quarter note), with a normalized sustain level.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(default)]
pub struct Envelope {
    pub attack_ticks: u32,
    pub decay_ticks: u32,
    #[schemars(range(min = 0, max = 1))]
    pub sustain: f64,
    pub release_ticks: u32,
}

impl Default for Envelope {
    fn default() -> Self {
        Self {
            attack_ticks: 120,
            decay_ticks: 120,
            sustain: 0.5,
            release_ticks: 240,
        }
    }
}

// A strict function tool supplies null for each omitted setting, including individual ADSR stages.
impl<'de> Deserialize<'de> for Envelope {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Stages {
            attack_ticks: Option<u32>,
            decay_ticks: Option<u32>,
            sustain: Option<f64>,
            release_ticks: Option<u32>,
        }
        let stages = Stages::deserialize(deserializer)?;
        let default = Self::default();
        Ok(Self {
            attack_ticks: stages.attack_ticks.unwrap_or(default.attack_ticks),
            decay_ticks: stages.decay_ticks.unwrap_or(default.decay_ticks),
            sustain: stages.sustain.unwrap_or(default.sustain),
            release_ticks: stages.release_ticks.unwrap_or(default.release_ticks),
        })
    }
}

impl Envelope {
    fn held_at(&self, elapsed: f64) -> f64 {
        let attack = f64::from(self.attack_ticks);
        if elapsed < attack {
            return elapsed / attack;
        }
        let decay = f64::from(self.decay_ticks);
        let after_attack = elapsed - attack;
        if after_attack < decay {
            return 1.0 - (1.0 - self.sustain) * (after_attack / decay);
        }
        self.sustain
    }

    fn level_at(&self, tick: f64, gate: Option<NoteGate>) -> f64 {
        let Some(gate) = gate.filter(|g| g.triggered_at <= tick) else {
            return 0.0;
        };
        if let Some(off) = gate.released_at.filter(|&off| off <= tick) {
            let since_off = tick - off;
            let duration = f64::from(self.release_ticks);
            if since_off >= duration {
                return 0.0;
            }
            return self.held_at((off - gate.triggered_at).max(0.0)) * (1.0 - since_off / duration);
        }
        self.held_at(tick - gate.triggered_at)
    }
}

/// SplitMix64 turns the cycle index and seed into a repeatable level without advancing any state.
fn sample_and_hold(cycle: i128, seed: u32) -> f64 {
    let mut bits = (cycle as u64 ^ (u64::from(seed) << 32)).wrapping_add(0x9E37_79B9_7F4A_7C15);
    bits = (bits ^ (bits >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    bits = (bits ^ (bits >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    bits ^= bits >> 31;
    (bits >> 11) as f64 / (1_u64 << 53) as f64
}

pub(crate) fn is_default<T: PartialEq + Default>(value: &T) -> bool {
    *value == T::default()
}

pub(crate) fn null_as_default<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(
    deserializer: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Modulator {
    pub shape: Shape,
    /// Song ticks per LFO cycle, random sample or individual step (960 per quarter note).
    #[schemars(range(min = 1))]
    pub period_ticks: u32,
    /// Output range, in plugin units or MIDI controller values.
    pub min: f64,
    pub max: f64,
    /// Seed for the random shape. Seeking to the same tick reproduces the same value.
    #[serde(
        default,
        deserialize_with = "null_as_default",
        skip_serializing_if = "is_default"
    )]
    pub seed: u32,
    /// Normalized levels in playback order. The step shape requires at least one.
    #[serde(
        default,
        deserialize_with = "null_as_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[schemars(inner(range(min = 0, max = 1)))]
    pub steps: Vec<f64>,
    /// Stages of the note-triggered envelope.
    #[serde(
        default,
        deserialize_with = "null_as_default",
        skip_serializing_if = "is_default"
    )]
    pub envelope: Envelope,
}

impl Default for Modulator {
    fn default() -> Self {
        Self {
            shape: Shape::Sine,
            period_ticks: PPQ,
            min: 0.0,
            max: 1.0,
            seed: 0,
            steps: Vec::new(),
            envelope: Envelope::default(),
        }
    }
}

impl Modulator {
    pub fn check(&self, target: ModTarget) -> Result<(), &'static str> {
        if self.period_ticks == 0
            || !self.min.is_finite()
            || !self.max.is_finite()
            || self.min > self.max
        {
            return Err("a modulator needs a positive period and a finite ordered range");
        }
        if let ModTarget::Cc { controller } = target
            && (controller > 127 || self.min < 0.0 || self.max > 127.0)
        {
            return Err("MIDI controller and its modulation range must stay in 0..=127");
        }
        if self.shape == Shape::Step && self.steps.is_empty() {
            return Err("a step modulator needs at least one level");
        }
        if self.steps.iter().any(|v| !(0.0..=1.0).contains(v)) {
            return Err("step levels must stay in 0..=1");
        }
        if !(0.0..=1.0).contains(&self.envelope.sustain) {
            return Err("envelope sustain must stay in 0..=1");
        }
        Ok(())
    }

    pub fn value_at(&self, tick: f64) -> f64 {
        self.value_with_gate(tick, None)
    }

    pub fn value_with_gate(&self, tick: f64, gate: Option<NoteGate>) -> f64 {
        let amount = self.amount_at(tick, gate);
        (1.0 - amount) * self.min + amount * self.max
    }

    fn amount_at(&self, tick: f64, gate: Option<NoteGate>) -> f64 {
        let cycles = tick / f64::from(self.period_ticks.max(1));
        let phase = cycles.rem_euclid(1.0);
        match self.shape {
            Shape::Sine => 0.5 - 0.5 * (std::f64::consts::TAU * phase).cos(),
            Shape::Triangle => 1.0 - (2.0 * phase - 1.0).abs(),
            Shape::Square => {
                if phase < 0.5 {
                    0.0
                } else {
                    1.0
                }
            }
            Shape::Saw => phase,
            Shape::Random => sample_and_hold(cycles.floor() as i128, self.seed),
            Shape::Step => {
                if self.steps.is_empty() {
                    0.0
                } else {
                    let i = cycles.floor().rem_euclid(self.steps.len() as f64);
                    self.steps[i as usize]
                }
            }
            Shape::Envelope => self.envelope.level_at(tick, gate),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Modulation {
    pub track: TrackId,
    pub target: ModTarget,
    pub modulator: Modulator,
}

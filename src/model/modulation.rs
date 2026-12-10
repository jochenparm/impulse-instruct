//! Transport-synced modulation. One oscillator drives each target on a track.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{InsertId, TrackId};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    Sine,
    Triangle,
    Square,
    Saw,
}

/// The oscillator's unipolar value at a phase in cycles.
pub fn mod_value(shape: Shape, phase: f64) -> f64 {
    let phase = phase.rem_euclid(1.0);
    match shape {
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
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Modulator {
    pub shape: Shape,
    /// Song ticks per cycle (960 per quarter note).
    #[schemars(range(min = 1))]
    pub period_ticks: u32,
    /// Output range, in plugin units or MIDI controller values.
    pub min: f64,
    pub max: f64,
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
        Ok(())
    }

    pub fn value_at(self, tick: f64) -> f64 {
        let amount = mod_value(self.shape, tick / f64::from(self.period_ticks.max(1)));
        (1.0 - amount) * self.min + amount * self.max
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Modulation {
    pub track: TrackId,
    pub target: ModTarget,
    pub modulator: Modulator,
}

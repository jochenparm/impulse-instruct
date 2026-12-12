//! Clip MIDI uses the track's output channel. Each lane has one value per tick.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::RangeInclusive;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::Clip;

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MidiLane {
    #[serde(rename = "cc")]
    Control {
        controller: u8,
    },
    PitchBend,
    ChannelPressure,
    PolyPressure {
        key: u8,
    },
    Program,
}

impl fmt::Display for MidiLane {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Control { controller } => write!(f, "CC {controller}"),
            Self::PitchBend => f.write_str("pitch bend"),
            Self::ChannelPressure => f.write_str("channel pressure"),
            Self::PolyPressure { key } => write!(f, "pressure on key {key}"),
            Self::Program => f.write_str("program"),
        }
    }
}

impl MidiLane {
    pub fn range(self) -> RangeInclusive<i16> {
        match self {
            Self::PitchBend => -8192..=8191,
            _ => 0..=127,
        }
    }

    pub(crate) fn check(self) -> Result<(), String> {
        match self {
            Self::Control { controller: 128.. } | Self::PolyPressure { key: 128.. } => {
                Err(format!("{self} is outside the MIDI range 0..=127"))
            }
            _ => Ok(()),
        }
    }

    pub(crate) fn check_point(self, point: MidiPoint) -> Result<(), String> {
        if !self.range().contains(&point.value) {
            return Err(format!("{} is outside the range of {self}", point.value));
        }
        if self == Self::Program && point.shape != MidiShape::Step {
            return Err("a MIDI program change must be a step".into());
        }
        Ok(())
    }

    /// The bank bytes must reach the instrument before the program selection.
    pub(crate) fn order(self) -> u8 {
        match self {
            Self::Control { controller: 0 } => 0,
            Self::Control { controller: 32 } => 1,
            Self::Program => 2,
            _ => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MidiShape {
    #[default]
    Step,
    Linear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MidiPoint {
    pub tick: u32,
    /// Pitch bend uses -8192..=8191 with zero at centre. Other lanes use 0..=127.
    pub value: i16,
    /// How to reach the next point in this lane. Programs always step.
    #[serde(default)]
    pub shape: MidiShape,
}

impl MidiPoint {
    /// Chase an ordered lane without inventing a value before its first point.
    pub(crate) fn at(points: &[Self], tick: u32) -> Option<Self> {
        let next = points.partition_point(|p| p.tick <= tick);
        let last = *points.get(next.checked_sub(1)?)?;
        let value = match (last.shape, points.get(next)) {
            (MidiShape::Linear, Some(to)) => {
                let part = f64::from(tick - last.tick) / f64::from(to.tick - last.tick);
                (f64::from(last.value) + part * f64::from(to.value - last.value)).round() as i16
            }
            _ => last.value,
        };
        Some(Self {
            tick,
            value,
            ..last
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiEvent {
    pub lane: MidiLane,
    #[serde(flatten)]
    pub point: MidiPoint,
}

impl MidiEvent {
    pub(crate) fn order(&self) -> (u32, u8, MidiLane) {
        (self.point.tick, self.lane.order(), self.lane)
    }
}

impl Clip {
    pub(crate) fn midi_lanes(&self) -> BTreeMap<MidiLane, Vec<MidiPoint>> {
        let mut lanes = BTreeMap::<_, Vec<_>>::new();
        for event in self.midi.iter() {
            lanes.entry(event.lane).or_default().push(event.point);
        }
        lanes
    }

    pub fn midi_lane(&self, lane: MidiLane) -> impl Iterator<Item = MidiPoint> + '_ {
        self.midi
            .iter()
            .filter(move |e| e.lane == lane)
            .map(|e| e.point)
    }
}

//! The mixer: effect inserts on tracks, buses and the master; sends from
//! tracks to buses; and clips' automation of plugin
//! parameters.

use std::{collections::BTreeMap, sync::Arc, time::Instant};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{StripMix, TrackId};

/// A track's MIDI and audio effects share this budget.
pub const MAX_INSERTS: usize = 7;

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct InsertId(pub u32);

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct BusId(pub u32);

impl std::fmt::Display for InsertId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "insert {}", self.0)
    }
}

impl std::fmt::Display for BusId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "bus {}", self.0)
    }
}

/// The last agent to change each knob. Lives with the device in Undo
/// snapshots, so another plugin at the same slot starts unmarked.
#[derive(Clone, Debug, Default)]
pub(crate) struct KnobPlayers(BTreeMap<u32, (Arc<str>, Instant)>);

// Like the allocation, a window annotation is outside project equality.
impl PartialEq for KnobPlayers {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl KnobPlayers {
    pub(crate) fn get(&self, id: u32) -> Option<(&str, Instant)> {
        self.0.get(&id).map(|(name, at)| (name.as_ref(), *at))
    }

    pub(crate) fn record(&mut self, id: u32, player: Option<(&str, Instant)>) {
        if let Some((name, at)) = player {
            self.0.insert(id, (name.into(), at));
        } else {
            self.0.remove(&id);
        }
    }
}

/// The post-fader signal feeding an effect's auxiliary audio input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct Sidechain {
    pub source: StripRef,
    pub enabled: bool,
}

/// An effect plugin in a chain.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Insert {
    pub id: InsertId,
    /// MIDI effects precede the instrument. Older projects have only audio effects.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub midi_effect: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidechain: Option<Sidechain>,
    /// Clones, including Undo snapshots, share the allocation. Its unit value
    /// keeps structural equality independent of the runtime plugin instance.
    #[serde(skip)]
    pub(crate) allocation: Arc<()>,
    #[serde(skip)]
    pub(crate) knob_players: KnobPlayers,
    /// A key from the plugin registry, `<format>:<id>`.
    pub plugin: String,
    /// Explicit values in plugin units, by the plugin's parameter id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<u32, f64>,
    /// Kept loaded, but the signal passes it by.
    #[serde(default)]
    pub bypass: bool,
}

/// Identity of a particular allocation for live plugin helpers and gestures.
#[derive(Clone, Debug)]
pub struct InsertInstance(pub(super) Arc<()>);

impl PartialEq for InsertInstance {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for InsertInstance {}

impl Insert {
    pub(crate) fn instance(&self) -> InsertInstance {
        InsertInstance(self.allocation.clone())
    }
}

/// Both taps follow mute and solo. Pre takes the signal after the inserts,
/// before gain and pan. Post takes the same signal as the track output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SendTap {
    Pre,
    #[default]
    Post,
}

impl SendTap {
    fn is_post(&self) -> bool {
        *self == Self::Post
    }
}

/// Part of a track's signal sent to a bus.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Send {
    pub bus: BusId,
    #[serde(default, skip_serializing_if = "SendTap::is_post")]
    pub tap: SendTap,
    /// Linear, 0..=2.
    pub level: f32,
    /// Connections in Undo snapshots keep their owner. Reconnecting creates a fresh one.
    #[serde(skip)]
    pub(crate) allocation: Arc<()>,
}

impl Send {
    pub fn new(bus: BusId, level: f32) -> Self {
        Self {
            bus,
            tap: SendTap::Post,
            level,
            allocation: Arc::default(),
        }
    }

    pub(crate) fn is_new_since(&self, project: &super::Project, track: TrackId) -> bool {
        project
            .send(track, self.bus)
            .is_none_or(|previous| !Arc::ptr_eq(&previous.allocation, &self.allocation))
    }
}

/// A group strip: what tracks send to it, through its inserts and fader,
/// into the master.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bus {
    pub id: BusId,
    /// A gesture follows this allocation through edits, even when Undo reuses the bus id.
    #[serde(skip)]
    pub(crate) allocation: Arc<()>,
    pub name: String,
    #[serde(default)]
    pub inserts: Vec<Insert>,
    /// Gain, pan and mute (solo is a track's).
    #[serde(default)]
    pub mix: StripMix,
}

/// Every track and bus, through the master's inserts and gain, then the
/// safety limiter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Master {
    pub inserts: Vec<Insert>,
    /// Linear, 0..=2.
    pub gain: f32,
}

impl Default for Master {
    fn default() -> Self {
        Master {
            inserts: Vec::new(),
            gain: 1.0,
        }
    }
}

/// A strip that holds inserts.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StripRef {
    Track { track: TrackId },
    Bus { bus: BusId },
    Master,
}

/// A parameter a clip can automate: of its track's instrument, or of one
/// of the track's inserts.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub struct ParamTarget {
    /// `None` is the instrument.
    pub insert: Option<InsertId>,
    pub id: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AutoPoint {
    /// Ticks from the clip's start.
    pub tick: u32,
    /// Plugin units.
    pub value: f64,
}

/// One parameter's course through a clip: straight lines between points
/// (sorted by tick), the first point's value before it and the last one's
/// after it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Automation {
    pub target: ParamTarget,
    pub points: Vec<AutoPoint>,
}

impl Automation {
    /// The value at clip tick `tick`; `None` without points.
    pub fn value_at(&self, tick: f64) -> Option<f64> {
        let (first, last) = (self.points.first()?, self.points.last()?);
        if tick <= f64::from(first.tick) {
            return Some(first.value);
        }
        if tick >= f64::from(last.tick) {
            return Some(last.value);
        }
        let after = self.points.partition_point(|p| f64::from(p.tick) <= tick);
        let (a, b) = (self.points[after - 1], self.points[after]);
        let span = f64::from(b.tick - a.tick);
        let along = (tick - f64::from(a.tick)) / span;
        Some(a.value + (b.value - a.value) * along)
    }
}

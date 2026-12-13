//! The musician's recording choices and the destinations of the current pass.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use super::{Clip, LoopRegion, Project, SceneId, Track, TrackId};

/// The sources heard when a musician arms a track.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecordInput {
    #[default]
    Free,
    Port {
        name: String,
    },
    Routed,
}

/// Auto follows the arm switch. Off still allows a silent recording.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InputMonitor {
    In,
    #[default]
    Auto,
    Off,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct AudioInput {
    pub device: String,
    /// First channel, numbered from one like the device's sockets.
    pub channel: u16,
    #[serde(default)]
    pub stereo: bool,
    #[serde(default)]
    pub monitor: InputMonitor,
}

impl AudioInput {
    pub fn monitored(&self, armed: bool) -> bool {
        self.monitor == InputMonitor::In || (armed && self.monitor == InputMonitor::Auto)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Arming {
    pub tracks: BTreeSet<TrackId>,
    pub inputs: BTreeMap<TrackId, RecordInput>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub audio: BTreeMap<TrackId, AudioInput>,
    #[serde(default)]
    pub settings: RecordSettings,
}

impl Arming {
    pub(super) fn untouched(&self) -> bool {
        self == &Self::default()
    }

    pub fn input(&self, id: TrackId) -> &RecordInput {
        self.inputs.get(&id).unwrap_or(&RecordInput::Free)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RecordSettings {
    /// Grid in ticks. None keeps the original timing.
    pub grid: Option<u32>,
    /// Replace the playing part instead of overdubbing it.
    pub replace: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Slot {
    pub owner: Arc<()>,
    pub playing: Option<(Arc<Clip>, u64)>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ScenePass {
    pub scene: SceneId,
    pub start: u64,
    pub settings: RecordSettings,
    /// New clips are committed in whole bars of the project meter.
    #[serde(skip)]
    pub(crate) new_clip_bar: Option<u32>,
    #[serde(skip)]
    pub(crate) allocation: Arc<()>,
    #[serde(skip)]
    pub(crate) slots: BTreeMap<TrackId, Slot>,
}

impl ScenePass {
    /// Other tracks may change, including other cells of this very scene.
    pub(crate) fn matches(&self, project: &Project) -> bool {
        let Some(row) = project.scene(self.scene) else {
            return false;
        };
        self.new_clip_bar
            .is_none_or(|bar| bar == project.tempo.bar_ticks())
            && Arc::ptr_eq(&row.allocation, &self.allocation)
            && self.slots.iter().all(|(id, slot)| {
                let Some(track) = project.track(*id) else {
                    return false;
                };
                Arc::ptr_eq(&slot.owner, &track.allocation)
                    && match (&slot.playing, row.clips.get(id)) {
                        (None, None) => true,
                        (Some((clip, _)), Some(current)) => {
                            clip.id == *current && track.clips.iter().any(|c| Arc::ptr_eq(clip, c))
                        }
                        _ => false,
                    }
            })
    }
}

/// Use the edit cursor only for a stopped start. While playing, follow the playhead.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TimelineRecord {
    pub cursor: u32,
    pub punch_in: bool,
    pub punch_out: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TimelinePass {
    /// Absolute clock tick and its position in the arrangement, respectively.
    pub start: u64,
    pub from: u32,
    pub region: Option<LoopRegion>,
    pub looped: bool,
    pub punch_in: bool,
    pub punch_out: bool,
    pub grid: Option<u32>,
    #[serde(skip)]
    pub(crate) tracks: BTreeMap<TrackId, Arc<Track>>,
}

impl TimelinePass {
    pub(crate) fn matches(&self, project: &Project) -> bool {
        self.region == project.loop_region
            && self.looped == (project.loop_region.is_some() && !project.loop_disabled)
            && self.tracks.iter().all(|(id, saved)| {
                project.track(*id).is_some_and(|track| {
                    Arc::ptr_eq(&track.allocation, &saved.allocation)
                        && track.timeline == saved.timeline
                })
            })
    }

    pub fn first(&self) -> u32 {
        self.region
            .filter(|_| self.punch_in)
            .map_or(self.from, |r| r.start.max(self.from))
    }

    /// Convert a first-pass arrangement position into an absolute clock tick.
    pub fn tick(&self, position: u32) -> u64 {
        self.start
            .saturating_add(u64::from(position))
            .saturating_sub(u64::from(self.from))
    }

    pub fn cycle(&self, tick: u64) -> Option<u64> {
        let r = self.region.filter(|_| self.looped)?;
        Some(tick.checked_sub(self.tick(r.start))? / u64::from(r.end - r.start))
    }

    pub(crate) fn until(&self) -> Option<u64> {
        if self.looped {
            return None;
        }
        let limit = self.first().saturating_add(crate::command::MAX_CLIP_TICKS);
        let end = self
            .region
            .filter(|_| self.punch_out)
            .map_or(limit, |r| r.end.min(limit));
        Some(self.tick(end))
    }
}

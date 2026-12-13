//! The musician's recording choices and the destinations of the current pass.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use super::{Clip, Project, SceneId, TrackId};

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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Arming {
    pub tracks: BTreeSet<TrackId>,
    pub inputs: BTreeMap<TrackId, RecordInput>,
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

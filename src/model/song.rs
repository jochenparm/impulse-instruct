use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{ClipId, TrackId};

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct SceneId(pub u32);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scene {
    pub id: SceneId,
    /// Retained through edits, distinct when undo frees an id for a new scene.
    #[serde(skip)]
    pub(crate) allocation: std::sync::Arc<()>,
    pub name: String,
    /// An empty cell leaves this track playing its current clip.
    pub clips: BTreeMap<TrackId, ClipId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SongSlot {
    pub scene: SceneId,
    /// Number of bars before the next scene launches.
    pub bars: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Song {
    pub slots: Vec<SongSlot>,
    pub looped: bool,
}

impl Song {
    pub fn bars(&self) -> u64 {
        self.slots.iter().map(|s| u64::from(s.bars)).sum()
    }

    pub fn slot_at(&self, elapsed_bars: u64) -> Option<usize> {
        let length = self.bars();
        if length == 0 {
            return None;
        }
        let mut bar = if self.looped {
            elapsed_bars % length
        } else {
            elapsed_bars
        };
        self.slots.iter().position(|s| {
            let bars = u64::from(s.bars);
            if bar < bars {
                true
            } else {
                bar -= bars;
                false
            }
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SongTransport {
    pub start: u64,
    /// Read the linear placements instead of the scene chain.
    #[serde(default)]
    pub timeline: bool,
    /// A live clip or scene takes over only its assigned tracks.
    pub overrides: BTreeSet<TrackId>,
}

use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{MidiEvent, Note};

/// The pass number within a clip. Deleting a take never renumbers the others.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct TakeId(pub u32);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Take {
    pub id: TakeId,
    pub notes: Arc<Vec<Note>>,
    pub midi: Arc<Vec<MidiEvent>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Comp {
    /// Oldest first. The last take supplies all unpicked ranges.
    pub takes: Vec<Take>,
    /// Ordered, disjoint exceptions to the newest pass.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub picks: Vec<Pick>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pick {
    pub take: TakeId,
    pub from: u32,
    pub to: u32,
}

impl Comp {
    /// The complete sequence of half-open ranges heard on the comp lane.
    pub fn ranges(&self, len: u32) -> impl Iterator<Item = Pick> + '_ {
        let take = self.takes.last().expect("a comp has a take").id;
        let end = Pick {
            take,
            from: len,
            to: len,
        };
        let mut at = 0;
        self.picks.iter().copied().chain([end]).flat_map(move |p| {
            let gap = Pick {
                take,
                from: at,
                to: p.from,
            };
            at = p.to;
            [gap, p].into_iter().filter(|r| r.from < r.to)
        })
    }
}

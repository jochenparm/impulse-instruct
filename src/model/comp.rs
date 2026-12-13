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
}

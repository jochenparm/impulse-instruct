//! Order native edits with project revisions on the conductor. Only the folder worker writes.
use crate::engine::supervisor::Seed;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use crate::engine::supervisor::{CaptureAt, CapturedStates, SettledState, SlotKey, all_slots};
use crate::model::{Project, StripRef, mixer::InsertInstance};

pub(crate) type Capture =
    Arc<dyn Fn(u64, u64, CaptureAt, Duration) -> Result<CapturedStates, String> + Send + Sync>;

#[derive(Default)]
pub(crate) struct SoundOrder {
    engine: Option<u64>,
    sequence: u64,
    slots: BTreeMap<SlotKey, Binding>,
}
struct Binding {
    plugin: String,
    strip: StripRef,
    allocation: Option<InsertInstance>,
    since: u64,
    helper: Option<u64>,
    retired: Vec<u64>,
}

impl SoundOrder {
    pub fn engine(&mut self, id: u64) {
        self.engine = Some(id);
        self.sequence = 0;
    }

    pub fn project(&mut self, project: &Project, boundary: bool) {
        let mut old = std::mem::take(&mut self.slots);
        for (slot, (strip, plugin, allocation)) in all_slots(project) {
            let previous = old.remove(&slot).filter(|b| {
                !boundary && b.plugin == plugin && b.strip == strip && b.allocation == allocation
            });
            self.slots.insert(
                slot,
                previous.unwrap_or_else(|| Binding {
                    plugin: plugin.to_owned(),
                    strip,
                    allocation,
                    helper: None,
                    retired: Vec::new(),
                    since: project.rev,
                }),
            );
        }
    }

    pub fn settled(&mut self, event: &SettledState, epoch: u64, rev: u64) -> bool {
        if self.engine != Some(event.engine_instance)
            || event.epoch != epoch
            || event.sequence <= self.sequence
            || event.revision > rev
        {
            return false;
        }
        let Some(binding) = self.slots.get_mut(&event.slot) else {
            return false;
        };
        if binding.plugin != event.plugin
            || event.revision < binding.since
            || binding.retired.contains(&event.slot_instance)
        {
            return false;
        }
        if let Some(old) = binding.helper.replace(event.slot_instance)
            && old != event.slot_instance
        {
            binding.retired.push(old);
        }
        self.sequence = event.sequence;
        true
    }

    pub fn accepts(&mut self, stamp: Option<(u64, u64)>) -> bool {
        match (self.engine, stamp) {
            (None, None) => true,
            (Some(current), Some((engine, sequence)))
                if current == engine && sequence >= self.sequence =>
            {
                self.sequence = sequence;
                true
            }
            _ => false,
        }
    }
}

/// A forced snapshot replaces all available slots. Before a load, the engine reports
/// only the small slots it sampled, so omission retains the previous bytes.
pub enum SoundUpdate {
    Stored,
    Complete {
        states: Vec<Seed>,
        unavailable: Vec<(SlotKey, String)>,
    },
    BeforeLoad(Vec<Seed>),
}

impl From<Option<Vec<Seed>>> for SoundUpdate {
    fn from(states: Option<Vec<Seed>>) -> Self {
        match states {
            Some(states) => Self::Complete {
                states,
                unavailable: Vec::new(),
            },
            None => Self::Stored,
        }
    }
}

impl SoundUpdate {
    pub(super) fn captured(capture: &mut crate::engine::supervisor::CapturedStates) -> Self {
        Self::Complete {
            states: std::mem::take(&mut capture.states),
            unavailable: std::mem::take(&mut capture.unavailable),
        }
    }

    pub(super) fn apply(self, project: &Project, known: &mut Vec<Seed>) {
        match self {
            Self::Stored => return,
            Self::Complete {
                states,
                unavailable,
            } => {
                let mut next = super::file::kept(project, &states);
                for (slot, plugin) in unavailable {
                    if let Some(saved) = known.iter().find(|s| s.0 == slot && s.1 == plugin) {
                        next.retain(|s| s.0 != slot);
                        next.push(saved.clone());
                    }
                }
                *known = next;
            }
            Self::BeforeLoad(states) => {
                for seed in super::file::kept(project, &states) {
                    if !super::journal::keep_state(seed.2.len(), false) {
                        continue;
                    }
                    known.retain(|s| s.0 != seed.0);
                    if !seed.2.is_empty() {
                        known.push(seed);
                    }
                }
            }
        }
        known.sort_by_key(|s| s.0);
    }
}

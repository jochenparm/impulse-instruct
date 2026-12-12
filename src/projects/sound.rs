//! Order native edits with project revisions on the conductor. Only the folder worker writes.
use crate::engine::supervisor::Seed;
use crossbeam_channel::{Receiver, Sender, bounded};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::engine::supervisor::{CaptureAt, CapturedStates, SettledState, SlotKey, all_slots};
use crate::model::{Project, StripRef, mixer::InsertInstance};

pub(crate) type Capture =
    Arc<dyn Fn(u64, u64, CaptureAt, Duration) -> Result<CapturedStates, String> + Send + Sync>;

/// A short opportunity to retain the departing sound. Only the folder writer waits.
pub struct CursorCapture {
    epoch: u64,
    revision: u64,
    stamp: (u64, u64),
    pub(crate) deadline: Instant,
    reply: Sender<SoundUpdate>,
}

impl CursorCapture {
    pub(crate) fn new(
        epoch: u64,
        revision: u64,
        stamp: (u64, u64),
    ) -> (Self, Receiver<SoundUpdate>) {
        let (reply, result) = bounded(1);
        let deadline = Instant::now() + Duration::from_millis(100);
        (
            Self {
                epoch,
                revision,
                stamp,
                deadline,
                reply,
            },
            result,
        )
    }

    pub(super) fn sample(self, capture: &Capture) {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return;
        }
        if let Ok(mut source) = capture(self.epoch, self.revision, CaptureAt::CursorMove, remaining)
            && source.epoch == self.epoch
            && source.revision == self.revision
            && source.engine_instance == self.stamp.0
            && source.sequence >= self.stamp.1
        {
            source.cursor_applied();
            if Instant::now() <= self.deadline {
                let _ = self.reply.send(SoundUpdate::captured(&mut source));
            }
        }
    }
}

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
    pub(crate) fn stamp(&self) -> Option<(u64, u64)> {
        Some((self.engine?, self.sequence))
    }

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

#[derive(Clone, Default)]
pub struct StoredSounds {
    pub(super) states: Vec<Seed>,
    pub(super) cleared: BTreeMap<SlotKey, String>,
    pub(super) deferred: BTreeMap<SlotKey, (String, Arc<[u8]>)>,
}

impl StoredSounds {
    pub(super) fn include_deferred(&mut self) {
        for (slot, (plugin, bytes)) in std::mem::take(&mut self.deferred) {
            self.set((slot, plugin, bytes.to_vec()));
        }
    }

    pub(super) fn set(&mut self, seed: Seed) {
        self.deferred.remove(&seed.0);
        self.states.retain(|s| s.0 != seed.0);
        if seed.2.is_empty() {
            self.cleared.insert(seed.0, seed.1);
        } else {
            self.cleared.remove(&seed.0);
            self.states.push(seed);
            self.states.sort_by_key(|s| s.0);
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

    pub(super) fn apply(self, project: &Project, known: &mut StoredSounds) {
        let owners = super::file::slots(project);
        match self {
            Self::Stored => known.include_deferred(),
            Self::Complete {
                states,
                unavailable,
            } => {
                let keyed = |states: Vec<Seed>| {
                    states
                        .into_iter()
                        .map(|seed| (seed.0, seed))
                        .collect::<BTreeMap<_, _>>()
                };
                let mut supplied = keyed(states);
                let mut previous = keyed(std::mem::take(&mut known.states));
                let unavailable: BTreeMap<_, _> = unavailable.into_iter().collect();
                let mut next = StoredSounds::default();
                for (slot, plugin) in owners {
                    let captured = supplied.remove(&slot).filter(|s| s.1 == plugin);
                    let missing = unavailable.get(&slot).is_some_and(|p| p == plugin);
                    let cleared = known.cleared.get(&slot).is_some_and(|p| p == plugin);
                    let state = if missing && cleared {
                        None
                    } else if missing {
                        known
                            .deferred
                            .remove(&slot)
                            .filter(|(owner, _)| owner == plugin)
                            .map(|(owner, bytes)| (slot, owner, bytes.to_vec()))
                            .or_else(|| previous.remove(&slot).filter(|s| s.1 == plugin))
                            .or(captured)
                    } else {
                        captured
                    };
                    if let Some(seed) = state.filter(|s| !s.2.is_empty()) {
                        next.states.push(seed);
                    } else if !missing || cleared {
                        next.cleared.insert(slot, plugin.to_owned());
                    }
                }
                *known = next;
            }
            Self::BeforeLoad(states) => {
                for seed in states {
                    if owners.get(&seed.0) == Some(&seed.1.as_str())
                        && super::journal::keep_state(seed.2.len(), false)
                    {
                        known.set(seed);
                    }
                }
            }
        }
    }
}

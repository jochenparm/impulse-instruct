//! A running instrument's controls. Writers coalesce knob rides to the last
//! plain value for each parameter. The callback drains a scheduled stage;
//! the supervisor can service an open editor after its stage leaves the mix.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use km_ipc::shm::{EV_PARAM, Event, MAX_EVENTS};
use km_ipc::wire::{Edit, ParamInfo};

struct Value {
    bits: AtomicU64,
    pending: AtomicBool,
    /// The host has sent a value since the plugin listed its parameters.
    sent: AtomicBool,
}

/// Native editors may send explicit gestures or only a stream of values.
#[derive(Default)]
pub(crate) struct Gestures(BTreeMap<u32, Gesture>);

/// A gesture's start (unknown when the host only assumed it), and where it
/// is now.
#[derive(Default)]
struct Gesture {
    /// Ignore the rest of a bracketed gesture begun before a history move.
    retired: bool,
    before: Option<f64>,
    value: Option<f64>,
    last_unbracketed: Option<Instant>,
}

impl Gestures {
    /// Retire source gestures and return the knobs they actually moved, including
    /// a complete gesture that the helper first delivered at the cursor boundary.
    pub fn cursor_moved(&mut self, pending: impl Iterator<Item = (u32, Edit)>) -> BTreeSet<u32> {
        let mut moved: BTreeSet<_> = self
            .0
            .iter()
            .filter_map(|(&id, g)| g.value.map(|_| id))
            .collect();
        self.0
            .retain(|_, gesture| gesture.last_unbracketed.is_none());
        for (id, edit) in pending {
            match edit {
                Edit::Begin => {
                    self.0.entry(id).or_default();
                }
                Edit::End => {
                    self.0.remove(&id);
                }
                Edit::Value(_) => {
                    moved.insert(id);
                }
            }
        }
        for gesture in self.0.values_mut() {
            gesture.retired = true;
            gesture.value = None;
        }
        moved
    }

    pub fn continues_source(&self, id: u32, edit: Edit) -> bool {
        !matches!(edit, Edit::Begin) && self.0.get(&id).is_some_and(|g| g.retired)
    }

    pub fn edit(
        &mut self,
        id: u32,
        edit: Edit,
        before: Option<f64>,
        now: Instant,
    ) -> Option<(u32, Option<f64>, f64)> {
        match edit {
            Edit::Begin => {
                self.0.insert(
                    id,
                    Gesture {
                        before,
                        ..Gesture::default()
                    },
                );
            }
            Edit::Value(value) => {
                let g = self.0.entry(id).or_insert(Gesture {
                    before,
                    value: None,
                    last_unbracketed: Some(now),
                    retired: false,
                });
                if g.retired {
                    return None;
                }
                g.value = Some(value);
                if g.last_unbracketed.is_some() {
                    g.last_unbracketed = Some(now);
                }
            }
            Edit::End => {
                let g = self.0.remove(&id)?;
                return g.value.map(|v| (id, g.before, v));
            }
        }
        None
    }

    pub fn finish(&mut self, now: Instant, closed: bool, out: &mut Vec<(u32, Option<f64>, f64)>) {
        self.0.retain(|&id, g| {
            let done = closed
                || g.last_unbracketed
                    .is_some_and(|last| now.duration_since(last) >= Duration::from_millis(180));
            if done && let Some(value) = g.value {
                out.push((id, g.before, value));
            }
            !done
        });
    }
}

#[derive(Default)]
pub struct Parameters {
    pub plugin: String,
    pub info: Vec<ParamInfo>,
    values: Vec<Value>,
    dirty: AtomicBool,
    // A project edit can be committed before its audio block reaches the plugin.
    project_write: AtomicU64,
    in_block: AtomicU64,
    applied: AtomicU64,
}

impl Parameters {
    pub fn new(plugin: String, mut info: Vec<ParamInfo>) -> Self {
        info.retain(|p| {
            p.min.is_finite()
                && p.max.is_finite()
                && p.min < p.max
                && (p.min..=p.max).contains(&p.value)
        });
        info.sort_by_key(|p| p.id);
        info.dedup_by_key(|p| p.id);
        let values = info
            .iter()
            .map(|p| Value {
                bits: AtomicU64::new(p.value.to_bits()),
                pending: AtomicBool::new(false),
                sent: AtomicBool::new(false),
            })
            .collect();
        Self {
            plugin,
            info,
            values,
            ..Self::default()
        }
    }

    pub fn get(&self, id: u32) -> Option<&ParamInfo> {
        self.info
            .binary_search_by_key(&id, |p| p.id)
            .ok()
            .map(|i| &self.info[i])
    }

    /// Current plain value at an index in `info`, including a live ride.
    pub fn value(&self, index: usize) -> f64 {
        f64::from_bits(self.values[index].bits.load(Ordering::Acquire))
    }

    pub fn current(&self, id: u32) -> Option<f64> {
        self.info
            .binary_search_by_key(&id, |p| p.id)
            .ok()
            .map(|i| self.value(i))
    }

    /// Whether parameter `id`'s current value is only what the plugin
    /// declares, not one it reported or the host sent since.
    pub fn assumed(&self, id: u32) -> bool {
        self.info
            .binary_search_by_key(&id, |p| p.id)
            .is_ok_and(|i| self.info[i].assumed && !self.values[i].sent.load(Ordering::Acquire))
    }

    /// Convert a transient oscillator value to this plugin's legal range and steps.
    /// On release, use the knob's latest value (including manual rides).
    pub(crate) fn modulated(&self, id: u32, value: Option<f64>) -> Option<f64> {
        let p = self.get(id)?;
        if !p.automatable {
            return None;
        }
        let Some(v) = value else {
            return self.current(id);
        };
        if !v.is_finite() || !(p.min..=p.max).contains(&v) {
            return None;
        }
        if p.steps == 0 || p.min == p.max {
            return Some(v);
        }
        let steps = f64::from(p.steps);
        let step = ((v - p.min) / (p.max - p.min) * steps).round();
        Some((p.min + (p.max - p.min) * (step / steps)).clamp(p.min, p.max))
    }

    /// Queue a value in plugin units for the next block its helper can run.
    pub fn preview(&self, id: u32, value: f64) -> bool {
        let Ok(i) = self.info.binary_search_by_key(&id, |p| p.id) else {
            return false;
        };
        if !(self.info[i].min..=self.info[i].max).contains(&value) {
            return false;
        }
        self.values[i]
            .bits
            .store(value.to_bits(), Ordering::Release);
        self.values[i].sent.store(true, Ordering::Release);
        self.values[i].pending.store(true, Ordering::Release);
        self.dirty.store(true, Ordering::Release);
        true
    }

    /// Set parameter `id` from a controller's 0..=127 `amount`: spread over
    /// its range, on a step for a stepped one.
    pub fn ride(&self, id: u32, amount: u8) -> bool {
        let Some(p) = self.get(id) else {
            return false;
        };
        let mut at = f64::from(amount.min(127)) / 127.0;
        if p.steps > 0 {
            let steps = f64::from(p.steps);
            at = (at * steps).round() / steps;
        }
        self.preview(id, (p.min + at * (p.max - p.min)).clamp(p.min, p.max))
    }

    pub(super) fn project_changed(&self) {
        self.project_write.fetch_add(1, Ordering::Release);
    }

    pub(super) fn project_applied(&self) -> bool {
        self.applied.load(Ordering::Acquire) == self.project_write.load(Ordering::Acquire)
    }

    /// The chain has finished the last block built by drain.
    pub(super) fn block_finished(&self) {
        let processed = self.in_block.load(Ordering::Relaxed);
        if processed != self.applied.load(Ordering::Relaxed) {
            self.applied.store(processed, Ordering::Release);
        }
    }

    /// Deliver one batch after the last plan using this helper retired and its
    /// last audio block finished. Only a successful helper reply acknowledges
    /// the write. A rejected batch stays pending, including any newer rides.
    pub(super) fn deliver_inactive(
        &self,
        send: impl FnOnce(Vec<(u32, f64)>) -> Result<(), String>,
    ) -> Result<(), String> {
        self.block_finished();
        if self.project_applied() {
            return Ok(());
        }
        let previous = self.in_block.load(Ordering::Relaxed);
        let mut events = Vec::with_capacity(self.info.len().min(MAX_EVENTS));
        self.drain(&mut events);
        if !events.is_empty() {
            let values = events.iter().map(|event| (event.id, event.value)).collect();
            if let Err(why) = send(values) {
                self.in_block.store(previous, Ordering::Relaxed);
                for event in events {
                    let i = self.info.binary_search_by_key(&event.id, |p| p.id).unwrap();
                    self.values[i].pending.store(true, Ordering::Release);
                }
                self.dirty.store(true, Ordering::Release);
                return Err(why);
            }
        }
        self.block_finished();
        Ok(())
    }

    pub(crate) fn drain(&self, events: &mut Vec<Event>) {
        self.drain_after(events, 0)
    }

    pub(super) fn drain_after(&self, events: &mut Vec<Event>, prefix: usize) {
        // The chain is idle on entry, including when its last block finished late.
        self.block_finished();
        let write = self.project_write.load(Ordering::Acquire);
        let mut complete = true;
        if self.dirty.load(Ordering::Acquire) {
            if events.len() == events.capacity() {
                return;
            }
            self.dirty.swap(false, Ordering::AcqRel);
            let notes = events.len();
            for (p, value) in self.info.iter().zip(&self.values) {
                if !value.pending.load(Ordering::Acquire) {
                    continue;
                }
                if events.len() == events.capacity() {
                    complete = false;
                    self.dirty.store(true, Ordering::Release);
                    break;
                }
                if value.pending.swap(false, Ordering::AcqRel) {
                    events.push(Event {
                        kind: EV_PARAM,
                        id: p.id,
                        value: f64::from_bits(value.bits.load(Ordering::Acquire)),
                        ..Event::default()
                    });
                }
            }
            // Existing notes keep their slots. Offset-zero controls precede them.
            let controls = events.len() - notes;
            events[prefix..].rotate_right(controls);
        }
        // A later transient ride can set dirty again without invalidating this write.
        if complete && write != self.in_block.load(Ordering::Relaxed) {
            self.in_block.store(write, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_inactive_controls_keep_the_newest_value_pending() {
        let bank = Parameters::new(
            "gain".into(),
            vec![ParamInfo {
                id: 1,
                min: 0.0,
                max: 1.0,
                ..ParamInfo::default()
            }],
        );
        bank.preview(1, 0.25);
        bank.project_changed();
        assert!(
            bank.deliver_inactive(|values| {
                assert_eq!(values, [(1, 0.25)]);
                bank.preview(1, 0.75);
                Err("unavailable".into())
            })
            .is_err()
        );
        assert!(!bank.project_applied());
        bank.deliver_inactive(|values| {
            assert_eq!(values, [(1, 0.75)]);
            Ok(())
        })
        .unwrap();
        assert!(bank.project_applied());
    }

    #[test]
    fn the_last_free_event_can_acknowledge_the_only_pending_knob() {
        let knobs = [1, 2].map(|id| ParamInfo {
            id,
            min: 0.0,
            max: 1.0,
            ..ParamInfo::default()
        });
        let bank = Parameters::new("two knobs".into(), knobs.into());
        bank.preview(1, 0.75);
        bank.project_changed();

        let mut events = Vec::with_capacity(1);
        bank.drain(&mut events);
        assert_eq!(events.len(), 1);
        assert_eq!((events[0].id, events[0].value), (1, 0.75));
        assert!(!bank.project_applied());
        bank.block_finished();
        assert!(
            bank.project_applied(),
            "the second knob had no event to send"
        );
    }
}

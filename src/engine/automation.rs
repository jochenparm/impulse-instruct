//! Evaluate automation on the input clock. Delay the values alongside the
//! audio so each sample keeps its own mix when a live clip takes over.
use crate::model::{BusId, LaneTarget, TimelineLane, TrackId};
use crate::sequencer::render::{PlaybackSnapshot, RenderState};
use crate::sequencer::song::SongPlay;
use km_ipc::shm::MAX_FRAMES;
use std::sync::Arc;

/// Only automated samples travel through this queue. Manual controls
/// stay immediate once the last automated sample has passed.
pub(super) struct Lag<T> {
    queue: Vec<Option<T>>,
    cursor: usize,
    left: usize,
}

impl<T: Copy> Lag<T> {
    pub(super) fn new(latency: usize) -> Self {
        Self {
            queue: vec![None; latency],
            cursor: 0,
            left: 0,
        }
    }

    pub(super) fn adopt(&mut self, old: &mut Self) {
        if self.queue.len() == old.queue.len() {
            std::mem::swap(self, old);
        }
    }

    pub(super) fn pending(&self) -> bool {
        self.left > 0
    }

    pub(super) fn next(&mut self, value: Option<T>) -> Option<T> {
        if self.queue.is_empty() {
            return value;
        }
        self.left = if value.is_some() {
            self.queue.len()
        } else {
            self.left.saturating_sub(1)
        };
        let out = std::mem::replace(&mut self.queue[self.cursor], value);
        self.cursor += 1;
        if self.cursor == self.queue.len() {
            self.cursor = 0
        }
        out
    }
}

/// A scheduled control travels to an audio insert with the sample it
/// describes. Manual knob changes are drained separately and stay immediate.
#[derive(Default)]
pub(super) struct ParameterDelay {
    delay: usize,
    frame: u64,
    pending: std::collections::VecDeque<(u64, km_ipc::shm::Event)>,
}

impl ParameterDelay {
    pub fn new(delay: usize) -> Self {
        if delay == 0 {
            return Self::default();
        }
        // A full block can arrive while all earlier delayed blocks are still queued.
        let blocks = 1 + delay.div_ceil(*super::device::FRAMES.start() as usize);
        Self {
            delay,
            frame: 0,
            pending: std::collections::VecDeque::with_capacity(blocks * km_ipc::shm::MAX_EVENTS),
        }
    }

    pub fn adopt(&mut self, old: &mut Self) {
        if self.delay == old.delay {
            std::mem::swap(self, old);
        }
    }

    pub fn advance(&mut self, events: &mut Vec<km_ipc::shm::Event>, frames: usize) {
        if self.delay == 0 {
            return;
        }
        let due = self.frame + self.delay as u64;
        for event in events.drain(..) {
            if self.pending.len() == self.pending.capacity() {
                break;
            }
            self.pending
                .push_back((due + u64::from(event.offset), event));
        }
        let end = self.frame + frames as u64;
        while let Some((at, mut event)) = self.pending.pop_front_if(|(at, _)| *at < end) {
            if events.len() < events.capacity() {
                event.offset = (at - self.frame) as u32;
                events.push(event);
            }
        }
        self.frame = end;
    }
}

#[test]
fn delayed_parameters_preserve_full_blocks_at_the_smallest_buffer_size() {
    use km_ipc::shm::{EV_PARAM, Event, MAX_EVENTS};

    let frames = *super::device::FRAMES.start() as usize;
    let mut line = ParameterDelay::new(100);
    let mut block = Vec::with_capacity(MAX_EVENTS);
    let capacity = line.pending.capacity();
    for pass in 0..16 {
        block.clear();
        block.extend((0..MAX_EVENTS).map(|id| Event {
            offset: 0,
            kind: EV_PARAM,
            id: id as u32,
            value: pass as f64,
            ..Event::default()
        }));
        line.advance(&mut block, frames);
        assert_eq!(line.pending.capacity(), capacity);
        if pass < 100 / frames {
            assert!(block.is_empty());
        } else {
            assert_eq!(block.len(), MAX_EVENTS);
            for (id, event) in block.iter().enumerate() {
                assert_eq!(event.id, id as u32);
                assert_eq!(event.offset, (100 % frames) as u32);
                assert_eq!(event.value, (pass - 100 / frames) as f64);
            }
        }
    }
}

pub(super) type Sends = std::collections::BTreeMap<BusId, Lag<f32>>;

pub(super) struct Positions(Vec<f64>);

impl Default for Positions {
    fn default() -> Self {
        Self(vec![-1.; MAX_FRAMES])
    }
}

impl Positions {
    pub(super) fn block<'a>(
        &'a mut self,
        epoch: u64,
        state: &RenderState,
        frames: usize,
        current: &'a PlaybackSnapshot,
        change: Option<(u32, &'a PlaybackSnapshot)>,
    ) -> Block<'a> {
        let active = |snap: &'a PlaybackSnapshot| {
            snap.song
                .as_deref()
                .filter(|s| snap.epoch == epoch && !s.automation.is_empty())
        };
        let before = active(current);
        let (split, after) = change.map_or((frames, None), |(f, s)| (f as usize, active(s)));
        if before.is_some() || after.is_some() {
            let mut turns = state.turns();
            for frame in 0..frames {
                while turns.len() > 1 && turns[1].secs <= frame as f64 {
                    turns = &turns[1..];
                }
                let song = if frame < split { before } else { after };
                let tick = turns.first().and_then(|k| {
                    let tick = k.tick + k.pace.ticks(frame as f64 - k.secs);
                    song?.place(tick).map(|p| p.0)
                });
                self.0[frame] = tick.unwrap_or(-1.);
            }
        }
        Block {
            before,
            after,
            split,
            ticks: &self.0[..frames],
        }
    }
}

pub(super) struct Block<'a> {
    before: Option<&'a SongPlay>,
    after: Option<&'a SongPlay>,
    split: usize,
    ticks: &'a [f64],
}

impl<'a> Block<'a> {
    pub(super) fn track(&self, id: TrackId) -> Track<'_> {
        let lines = |s: Option<&'a SongPlay>| {
            s.and_then(|s| s.automation.get(&id))
                .map_or(&[][..], Vec::as_slice)
        };
        Track {
            block: self,
            before: lines(self.before),
            after: lines(self.after),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Track<'a> {
    block: &'a Block<'a>,
    before: &'a [Arc<TimelineLane>],
    after: &'a [Arc<TimelineLane>],
}

impl<'a> Track<'a> {
    pub(super) fn line(self, target: LaneTarget) -> Line<'a> {
        let get = |lines: &'a [Arc<TimelineLane>]| {
            lines
                .binary_search_by_key(&target, |l| l.target)
                .ok()
                .map(|i| lines[i].as_ref())
        };
        Line {
            block: self.block,
            before: get(self.before),
            after: get(self.after),
        }
    }
}

pub(super) struct Line<'a> {
    block: &'a Block<'a>,
    before: Option<&'a TimelineLane>,
    after: Option<&'a TimelineLane>,
}

impl Line<'_> {
    pub(super) fn active(&self) -> bool {
        self.before.is_some() || self.after.is_some()
    }

    pub(super) fn value(&self, frame: usize) -> Option<f32> {
        let b = self.block;
        let line = if frame < b.split {
            self.before
        } else {
            self.after
        }?;
        let tick = b.ticks[frame];
        if tick < 0. {
            return None;
        }
        line.value_at(tick).map(|v| v as f32)
    }
}

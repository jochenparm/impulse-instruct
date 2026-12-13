//! Positions follow the same delay as the signal at each fader and tap.
//! Allocate one history per mix plan, irrespective of how many knobs move.
use crate::model::{LaneTarget, TimelineLane, TrackId};
use crate::sequencer::render::{PlaybackSnapshot, RenderState};
use crate::sequencer::song::SongPlay;
use km_ipc::shm::MAX_FRAMES;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Positions {
    ticks: Vec<f64>,
    latency: usize,
    write: usize,
    valid: usize,
}

impl Positions {
    pub(super) fn new(latency: usize) -> Self {
        Self {
            ticks: vec![-1.; (latency + MAX_FRAMES).next_power_of_two()],
            latency,
            ..Self::default()
        }
    }

    pub(super) fn adopt(&mut self, old: &mut Self) {
        if self.ticks.len() == old.ticks.len() && self.latency == old.latency {
            std::mem::swap(self, old);
        }
    }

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
        let start = self.write;
        let prior = self.valid;
        if self.ticks.is_empty() || (before.is_none() && after.is_none()) {
            self.valid = 0;
        } else {
            let mask = self.ticks.len() - 1;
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
                self.ticks[(start + frame) & mask] = tick.unwrap_or(-1.);
            }
            self.write = (start + frames) & mask;
            self.valid = (prior + frames).min(self.latency);
        }
        Block {
            before,
            after,
            split,
            start,
            prior,
            positions: self,
        }
    }
}

pub(super) struct Block<'a> {
    before: Option<&'a SongPlay>,
    after: Option<&'a SongPlay>,
    split: usize,
    start: usize,
    prior: usize,
    positions: &'a Positions,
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
    pub(super) fn fader(self, target: LaneTarget, latency: usize) -> Line<'a> {
        let get = |lines: &'a [Arc<TimelineLane>]| {
            lines
                .binary_search_by_key(&target, |l| l.target)
                .ok()
                .map(|i| lines[i].as_ref())
        };
        Line {
            block: self.block,
            latency,
            before: get(self.before),
            after: get(self.after),
        }
    }

    pub(super) fn send(self, bus: crate::model::BusId) -> Line<'a> {
        self.fader(LaneTarget::Send { bus }, self.block.positions.latency)
    }
}

pub(super) struct Line<'a> {
    block: &'a Block<'a>,
    latency: usize,
    before: Option<&'a TimelineLane>,
    after: Option<&'a TimelineLane>,
}

impl Line<'_> {
    pub(super) fn active(&self) -> bool {
        self.before.is_some() || self.after.is_some()
    }

    pub(super) fn value(&self, frame: usize, fallback: f32) -> f32 {
        let b = self.block;
        let line = if frame < b.split + self.latency {
            self.before
        } else {
            self.after
        };
        let Some(line) = line else { return fallback };
        if frame + b.prior < self.latency {
            return fallback;
        }
        let ticks = &b.positions.ticks;
        let tick = ticks[(b.start + frame).wrapping_sub(self.latency) & (ticks.len() - 1)];
        if tick < 0. {
            return fallback;
        }
        line.value_at(tick).map_or(fallback, |v| v as f32)
    }
}

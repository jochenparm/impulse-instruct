//! Sparse clip launches compiled off the audio thread, in ticks from the
//! start of the chain. An empty cell carries the previous launch forward.

use std::collections::BTreeMap;

use super::render::TrackPlay;
use crate::model::{Project, SongTransport, TrackId};

#[derive(Clone, Debug, PartialEq)]
pub struct SongPlay {
    pub start: u64,
    pub length: u64,
    pub looped: bool,
    boundaries: Vec<u64>,
    pub lanes: BTreeMap<TrackId, Vec<TrackPlay>>,
}

impl SongPlay {
    pub fn compile(project: &Project, transport: &SongTransport, any_solo: bool) -> Option<Self> {
        let bar = u64::from(project.tempo.bar_ticks());
        let mut length = 0;
        let mut boundaries = Vec::new();
        let mut lanes: BTreeMap<TrackId, Vec<TrackPlay>> = BTreeMap::new();
        for slot in &project.song.slots {
            if slot.bars == 0 {
                continue;
            }
            boundaries.push(length);
            if let Some(scene) = project.scene(slot.scene) {
                for (&track, &clip) in &scene.clips {
                    if transport.overrides.contains(&track) {
                        continue;
                    }
                    let Some(owner) = project.track(track).filter(|t| t.mix.audible(any_solo))
                    else {
                        continue;
                    };
                    if let Some(c) = owner.clips.iter().find(|c| c.id == clip) {
                        lanes.entry(track).or_default().push(TrackPlay {
                            track,
                            clip,
                            len: c.len.max(1),
                            notes: c.notes.clone(),
                            launch: length,
                        });
                    }
                }
            }
            length += bar * u64::from(slot.bars);
        }
        (length > 0).then_some(Self {
            start: transport.start,
            length,
            looped: project.song.looped,
            boundaries,
            lanes,
        })
    }

    fn cycle(&self, tick: u64) -> Option<(u64, u64)> {
        let elapsed = tick.checked_sub(self.start)?;
        let within = elapsed % self.length;
        (self.looped || elapsed < self.length).then_some((tick - within, within))
    }

    pub fn next_boundary(&self, tick: u64) -> Option<u64> {
        if tick < self.start {
            return Some(self.start);
        }
        let (base, within) = self.cycle(tick)?;
        let next = self.boundaries.partition_point(|&b| b <= within);
        Some(base + self.boundaries.get(next).copied().unwrap_or(self.length))
    }

    /// The clip and absolute launch tick, including one carried into the next cycle.
    pub fn active<'a>(&self, lane: &'a [TrackPlay], tick: u64) -> Option<(&'a TrackPlay, u64)> {
        let (base, within) = self.cycle(tick)?;
        let count = lane.partition_point(|p| p.launch <= within);
        if count > 0 {
            let p = &lane[count - 1];
            Some((p, base + p.launch))
        } else if base > self.start {
            let p = lane.last()?;
            Some((p, base - self.length + p.launch))
        } else {
            None
        }
    }
}

//! Sparse clip launches compiled off the audio thread, in ticks from the
//! start of the chain. An empty cell carries the previous launch forward.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::render::{TrackPlay, audio::Source};
use crate::model::{
    Active, Cycle, LaneTarget, Meter, Performance, Project, SongTransport, TimelineLane, TrackId,
    TrackTree,
};

#[derive(Clone, Debug, PartialEq)]
pub struct SongPlay {
    pub start: u64,
    pub length: u64,
    pub looped: bool,
    pub timeline: bool,
    pub(super) loop_from: u64,
    /// The loop's passes in the song's bars, worked out once here.
    cycle: Option<Cycle>,
    boundaries: Vec<u64>,
    pub lanes: BTreeMap<TrackId, Vec<TrackPlay>>,
    /// Enabled lanes on tracks still following the arrangement, including gaps.
    pub(crate) automation: BTreeMap<TrackId, Vec<Arc<TimelineLane>>>,
    /// Absolute launches on the next turn of a recorded loop.
    pub(crate) recording: BTreeMap<TrackId, Vec<TrackPlay>>,
}

/// A live launch can remain in memory while the chain plays a different clip.
pub(crate) fn active_with_offset(
    song: Option<&SongPlay>,
    perf: &Performance,
    track: TrackId,
    tick: u64,
) -> Option<(Active, u32)> {
    if let Some(a) = perf.audition {
        return (a.track == track).then_some((
            Active {
                clip: a.clip,
                launch: a.launch,
            },
            0,
        ));
    }
    if let Some(song) = song
        && !song
            .recording
            .get(&track)
            .is_some_and(|parts| parts.iter().any(|t| t.launch <= tick))
        && let Some(lane) = song.lanes.get(&track)
        && let Some((part, launch)) = song.active(lane, tick)
    {
        return Some((
            Active {
                clip: part.clip,
                launch,
            },
            part.offset,
        ));
    }
    if perf
        .song
        .as_ref()
        .is_some_and(|s| s.timeline && !s.overrides.contains(&track))
    {
        return None;
    }
    perf.active.get(&track).copied().map(|active| (active, 0))
}

/// The bars as the clock counts song ticks while `song` plays (compiled
/// from `project`), else the project's time signature throughout.
pub fn bars<'a>(project: &'a Project, song: Option<&SongPlay>) -> Meter<'a> {
    match song {
        Some(song) => song.bars(project.meter()),
        None => Meter {
            changes: &[],
            ..project.meter()
        },
    }
}

impl SongPlay {
    pub fn compile(project: &Project, transport: &SongTransport, tree: &TrackTree) -> Option<Self> {
        if transport.timeline {
            return Some(Self::timeline(project, transport, tree));
        }
        let meter = project.meter();
        let mut bars = 0;
        let mut length = 0;
        let mut boundaries = Vec::new();
        let mut lanes: BTreeMap<TrackId, Vec<TrackPlay>> = BTreeMap::new();
        let mut midi = BTreeMap::new();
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
                    let Some(owner) = project.track(track).filter(|t| tree[&t.id].audible) else {
                        continue;
                    };
                    if let Some(c) = owner.clips.iter().find(|c| c.id == clip) {
                        lanes.entry(track).or_default().push(TrackPlay {
                            track,
                            clip,
                            len: c.len.max(1),
                            audio: Source::for_clip(owner, c),
                            notes: c.notes.clone(),
                            launch: length,
                            duration: None,
                            offset: 0,
                            automation: if owner.frozen.is_some() {
                                Arc::default()
                            } else {
                                Arc::new(c.automation.clone())
                            },
                            midi: midi
                                .entry(clip)
                                .or_insert_with(|| Arc::new(c.midi_lanes()))
                                .clone(),
                        });
                    }
                }
            }
            bars += u64::from(slot.bars);
            length = meter.tick_of_bar(bars);
        }
        let looped = project.song.looped;
        (length > 0).then_some(Self {
            start: transport.start,
            length,
            looped,
            timeline: false,
            loop_from: 0,
            cycle: looped.then(|| meter.looped(0, length).cycle).flatten(),
            boundaries,
            lanes,
            automation: BTreeMap::new(),
            recording: BTreeMap::new(),
        })
    }

    fn timeline(project: &Project, transport: &SongTransport, tree: &TrackTree) -> Self {
        let region = project
            .loop_region
            .filter(|r| !project.loop_disabled && r.start < r.end);
        let mut boundaries = Vec::new();
        let mut lanes = BTreeMap::new();
        let mut automation = BTreeMap::new();
        let mut midi = BTreeMap::new();
        for track in &project.tracks {
            if transport.overrides.contains(&track.id) || !tree[&track.id].audible {
                continue;
            }
            let print = track.frozen.as_ref().and_then(|f| f.timeline.as_ref());
            let lines: Vec<_> = track
                .automation_lanes
                .iter()
                .filter(|l| {
                    l.enabled
                        && (print.is_none() || !matches!(l.target, LaneTarget::Parameter { .. }))
                })
                .cloned()
                .collect();
            let mut lane = Vec::new();
            if let Some(print) = print {
                boundaries.extend([0, u64::from(print.len)]);
                lane.push(TrackPlay {
                    track: track.id,
                    clip: track.timeline[0].clip,
                    len: print.len,
                    launch: 0,
                    duration: Some(print.len),
                    offset: 0,
                    audio: Some(Source::new(track, &print.audio)),
                    notes: Arc::default(),
                    automation: Arc::default(),
                    midi: Arc::default(),
                });
            } else {
                for p in &track.timeline {
                    if let Some(clip) = track.clips.iter().find(|c| c.id == p.clip) {
                        boundaries.extend([u64::from(p.start), u64::from(p.end())]);
                        lane.push(TrackPlay {
                            track: track.id,
                            clip: clip.id,
                            len: clip.len.max(1),
                            launch: u64::from(p.start),
                            duration: Some(p.len),
                            offset: p.offset,
                            audio: Source::for_clip(track, clip),
                            notes: clip.notes.clone(),
                            automation: Arc::new(
                                clip.automation
                                    .iter()
                                    .filter(|env| {
                                        let target = LaneTarget::Parameter {
                                            insert: env.target.insert,
                                            id: env.target.id,
                                        };
                                        !lines.iter().any(|line| line.target == target)
                                    })
                                    .cloned()
                                    .collect(),
                            ),
                            midi: midi
                                .entry(clip.id)
                                .or_insert_with(|| Arc::new(clip.midi_lanes()))
                                .clone(),
                        });
                    }
                }
            }
            if !lines.is_empty() {
                automation.insert(track.id, lines);
            }
            if !lane.is_empty() {
                if track.is_audio() {
                    Source::classify_phrases(&mut lane, project);
                }
                lanes.insert(track.id, lane);
            }
        }
        boundaries.sort_unstable();
        boundaries.dedup();
        let length = u64::from(region.map_or_else(|| project.timeline_end(), |r| r.end));
        let loop_from = region.map_or(0, |r| u64::from(r.start));
        let meter = project.meter();
        Self {
            start: transport.start,
            length,
            loop_from,
            looped: region.is_some(),
            timeline: true,
            cycle: region.and_then(|_| meter.looped(loop_from, length).cycle),
            boundaries,
            lanes,
            automation,
            recording: BTreeMap::new(),
        }
    }

    fn cycle(&self, tick: u64) -> Option<(u64, u64)> {
        let elapsed = tick.checked_sub(self.start)?;
        if elapsed < self.length || (self.timeline && !self.looped) {
            return Some((self.start, elapsed));
        }
        if !self.looped {
            return None;
        }
        let within = self.loop_from + (elapsed - self.length) % (self.length - self.loop_from);
        Some((tick - within, within))
    }

    pub fn position(&self, tick: u64) -> Option<u64> {
        self.cycle(tick).map(|(_, within)| within)
    }

    /// The bars as the clock counts song ticks while this song plays: those
    /// of `meter` (in song positions) from where it started, on every pass
    /// of its loop.
    pub fn bars<'a>(&self, meter: Meter<'a>) -> Meter<'a> {
        Meter {
            start: self.start,
            cycle: self.cycle,
            ..meter
        }
    }

    /// Where song tick `tick` falls in the song (a fractional position),
    /// and for a looped song the song tick at which that pass ends.
    pub fn place(&self, tick: f64) -> Option<(f64, Option<f64>)> {
        let whole = tick.max(0.0).floor();
        let (base, within) = self.cycle(whole as u64)?;
        let position = within as f64 + (tick.max(0.0) - whole);
        let ends = (self.looped && within < self.length).then(|| (base + self.length) as f64);
        Some((position, ends))
    }

    pub(super) fn wraps_at(&self, tick: u64) -> bool {
        self.looped
            && tick >= self.start + self.length
            && (tick - self.start - self.length).is_multiple_of(self.length - self.loop_from)
    }

    pub fn next_boundary(&self, tick: u64) -> Option<u64> {
        if tick < self.start {
            return Some(self.start);
        }
        let (base, within) = self.cycle(tick)?;
        let next = self.boundaries.partition_point(|&b| b <= within);
        let boundary = self.boundaries.get(next).copied();
        if self.timeline && !self.looped {
            return boundary.map(|b| base + b);
        }
        Some(base + boundary.unwrap_or(self.length).min(self.length))
    }

    pub(crate) fn playing(&self, track: TrackId, tick: u64) -> Option<(&TrackPlay, u64)> {
        if let Some(takes) = self.recording.get(&track)
            && let Some(take) = takes.iter().rev().find(|t| t.launch <= tick)
        {
            return (tick - take.launch < u64::from(take.len)).then_some((take, take.launch));
        }
        self.active(self.lanes.get(&track)?, tick)
    }

    /// The clip and absolute launch tick, including one carried into the next cycle.
    pub fn active<'a>(&self, lane: &'a [TrackPlay], tick: u64) -> Option<(&'a TrackPlay, u64)> {
        let (base, within) = self.cycle(tick)?;
        let count = lane.partition_point(|p| p.launch <= within);
        if count > 0 {
            let p = &lane[count - 1];
            p.duration
                .is_none_or(|d| within < p.launch + u64::from(d))
                .then_some((p, base + p.launch))
        } else if !self.timeline && base > self.start {
            let p = lane.last()?;
            Some((p, base - self.length + p.launch))
        } else {
            None
        }
    }
}

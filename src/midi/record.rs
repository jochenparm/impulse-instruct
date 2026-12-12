//! Notes and expression heard on the armed track form one clip, on one clock.

use std::collections::{BTreeMap, HashMap};

use crate::command::{At, Author, Command, MAX_CLIP_TICKS, NoteSpec, Transaction};
use crate::model::routing::Msg;
use crate::model::{ClipId, Meter, MidiLane, MidiPoint, MidiShape, TrackId, bar_ticks};

/// Notes as they were played: start, end, key, velocity (ticks may be
/// fractions; a count-in may make them negative).
type Played = (f64, f64, u8, u8);

/// A take in progress.
#[derive(Clone, Debug, PartialEq)]
pub struct Take {
    pub track: TrackId,
    notes: Vec<Played>,
    controls: Vec<(f64, MidiLane, i16)>,
    held: HashMap<u8, (f64, u8)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Recording {
    pub track: TrackId,
    pub bars: u32,
    pub notes: Vec<NoteSpec>,
    pub lanes: BTreeMap<MidiLane, Vec<MidiPoint>>,
}

impl Recording {
    pub(crate) fn transaction(self, number: u32, clip: ClipId) -> Transaction {
        let mut cmds = vec![Command::AddClip {
            track: self.track,
            name: Some(format!("Take {number}")),
            bars: Some(self.bars),
            notes: Some(self.notes),
            launch: None,
        }];
        cmds.extend(
            self.lanes
                .into_iter()
                .map(|(lane, points)| Command::SetMidiLane {
                    clip,
                    lane,
                    points,
                    allow_tail: false,
                }),
        );
        Transaction {
            author: Author::User,
            label: "Record".into(),
            at: At::Now,
            cmds,
        }
    }
}

impl Take {
    pub fn new(track: TrackId) -> Take {
        Take {
            track,
            notes: Vec::new(),
            controls: Vec::new(),
            held: HashMap::new(),
        }
    }

    /// Input channels merge on the armed track. Playback uses the track's output channel.
    pub fn record(&mut self, tick: f64, msg: Msg) {
        let (lane, value) = match msg {
            Msg::NoteOn { key, velocity, .. } => return self.note_on(tick, key, velocity),
            Msg::NoteOff { key, .. } => return self.note_off(tick, key),
            Msg::Control {
                controller, value, ..
            } => (MidiLane::Control { controller }, i16::from(value)),
            Msg::PitchBend { value, .. } => (MidiLane::PitchBend, value),
            Msg::ChannelPressure { value, .. } => (MidiLane::ChannelPressure, i16::from(value)),
            Msg::PolyPressure { key, value, .. } => {
                (MidiLane::PolyPressure { key }, i16::from(value))
            }
            Msg::Program { program, .. } => (MidiLane::Program, i16::from(program)),
            Msg::Clock | Msg::Start | Msg::Stop | Msg::Continue | Msg::SongPosition { .. } => {
                return;
            }
        };
        self.controls.push((tick, lane, value));
    }

    /// A key went down at `tick`; one still held there ends first.
    pub fn note_on(&mut self, tick: f64, key: u8, velocity: u8) {
        self.note_off(tick, key);
        self.held.insert(key, (tick, velocity.clamp(1, 127)));
    }

    pub fn note_off(&mut self, tick: f64, key: u8) {
        if let Some((start, velocity)) = self.held.remove(&key) {
            self.notes.push((start, tick.max(start), key, velocity));
        }
    }

    /// Start at the bar line of the first note or controller. Finish held keys
    /// at `end`, keep what fits, and leave an empty take out of the project.
    pub fn finish(mut self, end: f64, bars: Meter<'_>) -> Option<Recording> {
        let held: Vec<(u8, (f64, u8))> = self.held.drain().collect();
        for (key, (start, velocity)) in held {
            self.notes.push((start, end.max(start), key, velocity));
        }
        self.notes
            .sort_by(|a, b| a.0.total_cmp(&b.0).then(a.2.cmp(&b.2)));
        let bar = bar_ticks(bars.num, bars.den);
        // A pickup before the song's start counts bars of the project's
        // time signature back from tick 0.
        let first = self
            .notes
            .first()
            .map(|n| n.0)
            .into_iter()
            .chain(self.controls.iter().map(|p| p.0))
            .min_by(f64::total_cmp)?;
        let origin = match first < 0.0 {
            true => (first / f64::from(bar)).floor() * f64::from(bar),
            false => bars.bar_start(first as u64) as f64,
        };
        let longest = MAX_CLIP_TICKS / bar * bar;
        let notes: Vec<NoteSpec> = self
            .notes
            .iter()
            .filter_map(|&(start, end, key, velocity)| {
                let at = (start - origin).round() as u32;
                let len = ((end - origin).round() as u32).saturating_sub(at).max(1);
                (at < longest).then_some(NoteSpec {
                    start: at,
                    len,
                    pitch: key,
                    vel: Some(velocity),
                    prob: None,
                    ratchet: None,
                    cond: None,
                })
            })
            .collect();
        let mut lanes = BTreeMap::<MidiLane, Vec<MidiPoint>>::new();
        let mut last = notes
            .iter()
            .map(|n| n.start.saturating_add(n.len))
            .max()
            .unwrap_or(0);
        for (tick, lane, value) in self.controls {
            let tick = (tick - origin).round() as u32;
            if tick < longest {
                last = last.max(tick + 1);
                lanes
                    .entry(lane)
                    .or_default()
                    .push(MidiPoint::new(tick, value, MidiShape::Step));
            }
        }
        if last == 0 {
            return None;
        }
        let bars = last.div_ceil(bar).clamp(1, longest / bar);
        Some(Recording {
            track: self.track,
            bars,
            notes,
            lanes,
        })
    }
}

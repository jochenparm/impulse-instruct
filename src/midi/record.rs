//! Recording: the notes routes play on the armed track while the song
//! plays, at the song ticks they were heard against, make a take, and a
//! finished take becomes a clip.  Pure.

use std::collections::HashMap;

use crate::command::{MAX_CLIP_TICKS, NoteSpec};
use crate::model::{Meter, TrackId, bar_ticks};

/// Notes as they were played: start, end, key, velocity (ticks may be
/// fractions; a count-in may make them negative).
type Played = (f64, f64, u8, u8);

/// A take in progress.
#[derive(Clone, Debug, PartialEq)]
pub struct Take {
    pub track: TrackId,
    notes: Vec<Played>,
    held: HashMap<u8, (f64, u8)>,
}

impl Take {
    pub fn new(track: TrackId) -> Take {
        Take {
            track,
            notes: Vec::new(),
            held: HashMap::new(),
        }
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

    /// The take as a clip of whole bars of the project's time signature: it
    /// starts on the line of the bar (of `bars`) its first note starts in,
    /// its notes in clip ticks (at least one tick long), keys still held end
    /// at `end`.  `None` without a note.  A take longer than the longest clip
    /// keeps what fits.
    pub fn finish(mut self, end: f64, bars: Meter<'_>) -> Option<(u32, Vec<NoteSpec>)> {
        let held: Vec<(u8, (f64, u8))> = self.held.drain().collect();
        for (key, (start, velocity)) in held {
            self.notes.push((start, end.max(start), key, velocity));
        }
        self.notes
            .sort_by(|a, b| a.0.total_cmp(&b.0).then(a.2.cmp(&b.2)));
        let bar = bar_ticks(bars.num, bars.den);
        // A pickup before the song's start counts bars of the project's
        // time signature back from tick 0.
        let first = self.notes.first()?.0;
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
        let last = notes.iter().map(|n| n.start + n.len).max()?;
        let bars = last.div_ceil(bar).clamp(1, longest / bar);
        Some((bars, notes))
    }
}

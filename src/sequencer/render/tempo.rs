//! The playing song's tempo as the renderer reads it from a snapshot: at a
//! song tick, how fast ticks pass from there, and where it next changes.

use super::PlaybackSnapshot;
use crate::model::tempo::{Pace, stretch_at};

/// The tempo of `snap` at song tick `tick`: that of its song's position
/// there, or its own.
pub fn bpm_at(snap: &PlaybackSnapshot, tick: f64) -> f64 {
    let base = snap.tempo.bpm;
    if snap.tempo_changes.is_empty() {
        return base;
    }
    match snap.song.as_ref().and_then(|song| song.place(tick)) {
        Some((position, _)) => crate::model::tempo_at(&snap.tempo_changes, base, position),
        None => base,
    }
}

/// How fast song ticks of `snap` pass in samples at `sample_rate` from song
/// tick `tick` on, up to its next tempo change: steady, or through a ramp.
pub fn pace_at(snap: &PlaybackSnapshot, tick: f64, sample_rate: f64) -> Pace {
    let base = snap.tempo.bpm;
    match snap.song.as_ref().and_then(|song| song.place(tick)) {
        Some((position, _)) if !snap.tempo_changes.is_empty() => {
            let stretch = stretch_at(&snap.tempo_changes, base, position);
            Pace::new(stretch.bpm, stretch.slope, sample_rate)
        }
        _ => Pace::new(base, 0.0, sample_rate),
    }
}

/// How many samples at `sample_rate` the song of `snap` takes from tick
/// `from` to tick `to`, each part at the tempo it plays (none backwards).
pub fn samples_between(snap: &PlaybackSnapshot, from: f64, to: f64, sample_rate: f64) -> f64 {
    let mut at = from;
    let mut samples = 0.0;
    let mut to = to;
    // Chasing a clip after a seek must not walk every previous repeat.
    if let Some(song) = snap.song.as_ref().filter(|s| s.looped)
        && !snap.tempo_changes.is_empty()
    {
        let period = (song.length - song.loop_from) as f64;
        let first = (song.start + song.length) as f64;
        let repeats = ((to - from.max(first)) / period).floor();
        if repeats > 0.0 {
            let duration = crate::model::tempo::seconds_between(
                &snap.tempo_changes,
                snap.tempo.bpm,
                song.loop_from as f64,
                song.length as f64,
            );
            samples = repeats * duration * sample_rate;
            to -= repeats * period;
        }
    }
    while at < to {
        let end = next_tempo_change(snap, at)
            .filter(|&next| next > at)
            .map_or(to, |next| next.min(to));
        samples += pace_at(snap, at, sample_rate).time(end - at);
        at = end;
    }
    samples
}

/// The first song tick after `tick` at which the tempo of `snap` may change
/// its course: one of its song's tempo changes, the start of a ramp into the
/// first, or the end of a looped song's pass.
pub(super) fn next_tempo_change(snap: &PlaybackSnapshot, tick: f64) -> Option<f64> {
    let first = snap.tempo_changes.first()?;
    let song = snap.song.as_ref()?;
    let Some((position, ends)) = song.place(tick) else {
        let start = song.start as f64;
        let course = if first.ramp { 0 } else { first.tick };
        return (tick < start).then(|| start + f64::from(course));
    };
    let next = snap
        .tempo_changes
        .partition_point(|c| f64::from(c.tick) <= position);
    let next = snap
        .tempo_changes
        .get(next)
        .map(|c| tick + (f64::from(c.tick) - position));
    match (next, ends) {
        (Some(next), Some(ends)) => Some(next.min(ends)),
        (next, ends) => next.or(ends),
    }
}

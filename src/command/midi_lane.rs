use std::sync::Arc;

use super::{Refusal, invalid};
use crate::model::{Clip, MidiEvent, MidiLane, MidiPoint, MidiShape};

/// Pressure addresses a key, so a partially moved unison needs both lanes.
pub(super) fn transpose_pressure(
    source: &Clip,
    next: &mut Clip,
    ids: Option<&[u32]>,
    semitones: i32,
) -> Result<(), Refusal> {
    use MidiLane::PolyPressure;
    if semitones == 0
        || !source
            .midi
            .iter()
            .any(|e| matches!(e.lane, PolyPressure { .. }))
    {
        return Ok(());
    }
    let mut moving = [ids.is_none(); 128];
    let mut staying = [false; 128];
    if let Some(ids) = ids {
        for note in source.notes.iter() {
            if ids.contains(&note.id) {
                moving[note.pitch as usize] = true;
            } else {
                staying[note.pitch as usize] = true;
            }
        }
    }
    let mut lanes = source.midi_lanes();
    let mut moved = Vec::new();
    for (key, &moves) in moving.iter().enumerate() {
        if !moves {
            continue;
        }
        let lane = PolyPressure { key: key as u8 };
        let Some(points) = lanes.remove(&lane) else {
            continue;
        };
        let pitch = key as i64 + i64::from(semitones);
        if !(0..=127).contains(&pitch) {
            return invalid(format!("{lane} would leave the MIDI range"));
        }
        if staying[key] {
            lanes.insert(lane, points.clone());
        }
        moved.push((PolyPressure { key: pitch as u8 }, points));
    }
    for (lane, points) in moved {
        if lanes.insert(lane, points).is_some() {
            return invalid(format!("transposing would merge two lanes of {lane}"));
        }
    }
    let mut events: Vec<_> = lanes
        .into_iter()
        .flat_map(|(lane, points)| {
            points
                .into_iter()
                .map(move |point| MidiEvent { lane, point })
        })
        .collect();
    events.sort_unstable_by_key(MidiEvent::order);
    next.midi = Arc::new(events);
    Ok(())
}

/// A split moves even the dormant tail of a shortened clip into the second half.
pub(super) fn tail(clip: &Clip, at: u32) -> Vec<MidiEvent> {
    let mut events = Vec::new();
    for (lane, points) in clip.midi_lanes() {
        let first = points.partition_point(|p| p.tick < at);
        let chase = (points.get(first).is_none_or(|p| p.tick != at))
            .then(|| MidiPoint::at(&points, at))
            .flatten();
        for mut point in chase.into_iter().chain(points[first..].iter().copied()) {
            point.tick -= at;
            events.push(MidiEvent { lane, point });
        }
    }
    events.sort_unstable_by_key(MidiEvent::order);
    events
}

/// Materialize a clip slice at its destination, including partial loop passes.
pub(super) fn region(clip: &Clip, offset: u32, mut len: u32, mut dest: u32) -> Vec<MidiEvent> {
    if clip.midi.is_empty() {
        return Vec::new();
    }
    let lanes = clip.midi_lanes();
    let mut events = Vec::new();
    let mut start = offset % clip.len;
    while len > 0 {
        let count = len.min(clip.len - start);
        append_slice(&mut events, &lanes, start, count, dest);
        start = 0;
        len -= count;
        dest += count;
    }
    events.sort_unstable_by_key(MidiEvent::order);
    events
}

/// Chase expression at a cut and finish any ramp before the next slice.
pub(super) fn append_slice(
    events: &mut Vec<MidiEvent>,
    lanes: &std::collections::BTreeMap<MidiLane, Vec<MidiPoint>>,
    start: u32,
    count: u32,
    dest: u32,
) {
    let end = start + count;
    for (&lane, points) in lanes {
        let first = points.partition_point(|p| p.tick < start);
        let after = points.partition_point(|p| p.tick < end);
        let at = events.len();
        let event = |mut point: MidiPoint| {
            point.tick = dest + (point.tick - start);
            MidiEvent { lane, point }
        };
        if first > 0 && points.get(first).is_none_or(|p| p.tick != start) {
            events.push(event(MidiPoint::at(points, start).unwrap()));
        }
        events.extend(points[first..after].iter().copied().map(event));
        let Some(last) = events[at..].last_mut() else {
            continue;
        };
        // End a cut ramp here so it cannot interpolate into a gap or the next clip.
        if last.point.shape == MidiShape::Linear {
            if after < points.len() && last.point.tick < dest + count - 1 {
                let tick = start + (last.point.tick - dest);
                *last = event(MidiPoint::at(points, tick).unwrap());
                let value = MidiPoint::at(points, end - 1).unwrap().value;
                events.push(event(MidiPoint::new(end - 1, value, MidiShape::Step)));
            } else {
                last.point = MidiPoint::new(last.point.tick, last.point.value, MidiShape::Step);
            }
        }
    }
}

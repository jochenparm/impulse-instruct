//! Slice absolute recording time at the punch and loop boundaries before committing.
use super::{ClipId, Command, NoteSpec, Take, TimelinePass, TrackId};
use crate::command::TakeSpec;
use crate::model::{MidiEvent, MidiPoint, MidiShape, Placement};
use crate::sequencer::render::TrackPlay;

#[derive(Clone, Debug)]
pub(super) struct Recorded {
    track: TrackId,
    replace: Vec<Placement>,
    clips: Vec<Part>,
}

#[derive(Clone, Debug)]
struct Part {
    start: u32,
    len: u32,
    takes: Takes,
}

#[derive(Clone, Debug)]
enum Takes {
    Midi(Vec<TakeSpec>),
    Audio(super::audio::Part),
}

impl Recorded {
    pub(super) fn place(self, cmds: &mut Vec<Command>, number: u32, next_id: &mut u32) {
        let track = self.track;
        let from = self.clips[0].start;
        let last = self.clips.last().unwrap();
        let to = last.start + last.len;
        for mut p in self.replace {
            let start = p.start;
            if p.end() > to {
                cmds.push(Command::SplitPlacement {
                    track,
                    start,
                    at: to,
                });
                p.len = to - start;
            }
            if start < from {
                cmds.push(Command::SplitPlacement {
                    track,
                    start,
                    at: from,
                });
                p.len -= from - start;
                // SplitPlacement refuses an unrepresentable offset before removal.
                p.offset = p.offset.saturating_add(from - start);
                p.start = from;
            }
            cmds.push(Command::remove_observed_placement(track, p));
        }
        for Part { start, len, takes } in self.clips {
            let clip = ClipId(*next_id);
            *next_id += 1;
            cmds.push(match takes {
                Takes::Midi(takes) => Command::RecordTakes {
                    track,
                    name: format!("Take {number}"),
                    len,
                    takes,
                },
                Takes::Audio(audio) => audio.command(track, number),
            });
            cmds.push(Command::PlaceClip {
                clip,
                start,
                len,
                offset: None,
            });
        }
    }
}

pub(super) fn finish(mut take: Take, end: f64, pass: &TimelinePass) -> Option<Recorded> {
    take.finish_notes(end);
    // An event may have arrived just after the worker's last transport sample.
    let latest = take
        .notes
        .iter()
        .map(|n| n.1.max(n.0.floor() + 1.))
        .chain(take.controls.iter().map(|p| p.0.floor() + 1.))
        .reduce(f64::max)?;
    let end = (end.max(latest).round() as u64).min(pass.until().unwrap_or(u64::MAX));
    let mut clips = Vec::new();
    for (start, len, until) in spans(pass, end)? {
        take.part(&mut clips, pass, start, len, until);
    }
    recorded(take.track, pass, clips)
}

/// The pickup and the repeating brace each own their own clip.
pub(super) fn spans(pass: &TimelinePass, end: u64) -> Option<Vec<(u32, u32, u64)>> {
    let first = pass.first();
    let begin = pass.tick(first);
    let mut parts = Vec::new();
    if let Some(region) = pass.region.filter(|_| pass.looped)
        && (end > pass.tick(region.end) || (first < region.start && end > pass.tick(region.start)))
    {
        // With punch-in off, material before the brace is played just once.
        if first < region.start {
            parts.push((first, region.start - first, pass.tick(region.start)));
        }
        parts.push((
            region.start,
            (end.min(pass.tick(region.end)) - pass.tick(region.start)) as u32,
            end,
        ));
    } else {
        let len = u32::try_from(end.checked_sub(begin)?).ok()?;
        parts.push((first, len, end));
    }
    parts.retain(|(start, len, until)| *len > 0 && pass.tick(*start) < *until);
    Some(parts)
}

pub(super) fn audio(
    track: TrackId,
    pass: &TimelinePass,
    parts: Vec<(u32, super::audio::Part)>,
) -> Option<Recorded> {
    let clips = parts
        .into_iter()
        .map(|(start, part)| Part {
            start,
            len: part.len,
            takes: Takes::Audio(part),
        })
        .collect();
    recorded(track, pass, clips)
}

fn recorded(track: TrackId, pass: &TimelinePass, clips: Vec<Part>) -> Option<Recorded> {
    let from = clips.first()?.start;
    let last = clips.last()?;
    let to = last.start + last.len;
    let replace = pass.tracks[&track]
        .timeline
        .iter()
        .copied()
        .filter(|p| p.start < to && p.end() > from)
        .collect();
    Some(Recorded {
        track,
        replace,
        clips,
    })
}

impl Take {
    fn part(&self, clips: &mut Vec<Part>, pass: &TimelinePass, start: u32, len: u32, end: u64) {
        let origin = pass.tick(start);
        if len == 0 || origin >= end {
            return;
        }
        let takes = self.slices(origin, end, len, pass.grid);
        if !takes.is_empty() {
            clips.push(Part {
                start,
                len,
                takes: Takes::Midi(takes),
            });
        }
    }

    fn slices(&self, origin: u64, end: u64, len: u32, grid: Option<u32>) -> Vec<TakeSpec> {
        let length = u64::from(len);
        let mut takes = Vec::new();
        // Preserve the same pass numbers on every armed track, including rests.
        fn slot(takes: &mut Vec<TakeSpec>, cycle: u64) -> &mut TakeSpec {
            let i = cycle as usize;
            if takes.len() <= i {
                takes.resize_with(i + 1, || TakeSpec {
                    notes: Vec::new(),
                    midi: Vec::new(),
                });
            }
            &mut takes[i]
        }
        let held = self
            .held
            .iter()
            .map(|(&key, &(on, vel))| (on, end as f64, key, vel));
        for (on, off, pitch, vel) in self.notes.iter().copied().chain(held) {
            if on >= end as f64 || (off < origin as f64 && on < origin as f64) {
                continue;
            }
            let mut tick = (on.floor() as u64).max(origin);
            let stop = (off.round() as u64)
                .max((on.floor() as u64).saturating_add(1))
                .min(end);
            while tick < stop {
                let cycle = (tick - origin) / length;
                let base = origin + cycle * length;
                let next = base.saturating_add(length).min(stop);
                let mut at = (tick - base) as u32;
                if let Some(grid) = grid {
                    at = ((at + grid / 2) / grid).min((len - 1) / grid) * grid;
                }
                slot(&mut takes, cycle).notes.push(NoteSpec {
                    start: at,
                    len: (next - tick) as u32,
                    pitch,
                    vel: Some(vel),
                    prob: None,
                    ratchet: None,
                    cond: None,
                });
                tick = next;
            }
        }
        for &(at, lane, value) in &self.controls {
            let tick = at.floor() as u64;
            if !(origin..end).contains(&tick) {
                continue;
            }
            let cycle = (tick - origin) / length;
            let tick = ((tick - origin) % length) as u32;
            slot(&mut takes, cycle).midi.push(MidiEvent {
                lane,
                point: MidiPoint::new(tick, value, MidiShape::Step),
            });
        }
        if takes.is_empty() {
            return takes;
        }
        // Do not append a silent partial pass just because Stop landed after the seam.
        let complete = (end - origin) / length;
        if complete > 0 {
            slot(&mut takes, complete - 1);
        }
        for take in &mut takes {
            // Keep the last value when several messages share a lane and tick.
            take.midi.reverse();
            take.midi.sort_by_key(MidiEvent::order);
            take.midi.dedup_by_key(|e| e.order());
        }
        takes
    }
}

/// Prepare the two passes that can sound now or after the next wrap. The
/// renderer only switches between immutable notes and controllers.
pub(super) fn playback(take: &Take, pass: &TimelinePass, now: u64) -> Option<Vec<TrackPlay>> {
    let r = pass.region.filter(|_| pass.looped)?;
    let len = r.end - r.start;
    let length = u64::from(len);
    let first = pass.tick(r.start);
    let cycle = pass.cycle(now)?;
    let origin = first + cycle.saturating_sub(1) * length;
    let end = first + (cycle + 1) * length;
    let mut takes = take.slices(origin, end, len, pass.grid);
    if takes.is_empty() {
        // A silent turn after a played one still replaces the old arrangement.
        // A pickup ending at the brace leaves the loop untouched.
        let played = take
            .notes
            .iter()
            .rev()
            .any(|&(on, off, ..)| on >= first as f64 || off.round() > first as f64)
            || take.controls.iter().rev().any(|p| p.0 >= first as f64);
        if !played {
            return None;
        }
        takes.push(TakeSpec {
            notes: Vec::new(),
            midi: Vec::new(),
        });
    }
    takes
        .into_iter()
        .zip(1..)
        .map(|(spec, i)| {
            Some(TrackPlay {
                track: take.track,
                // No project ID exists until the musician commits the pass.
                clip: ClipId(u32::MAX),
                launch: origin + i * length,
                len,
                duration: Some(len),
                offset: 0,
                audio: None,
                notes: spec.materialize_notes(len).ok()?.into(),
                midi: MidiEvent::lanes(&spec.midi).into(),
                automation: Default::default(),
            })
        })
        .collect()
}

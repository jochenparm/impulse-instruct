//! Everyday clip edits: duplicate, quantize, transpose, humanize, split,
//! fold to the project's scale and stamp a chord.
//! Each keeps note ids, so a selection survives the edit.

use std::sync::Arc;

use super::{
    Author, Command, Created, MAX_CLIP_TICKS, NoteSpec, Refusal, edit_content, edit_track, invalid,
    sort_notes, with_notes, writable,
};
use crate::model::{AutoPoint, Automation, Clip, ClipId, Note, Project, TrackId};

pub(super) fn apply(
    mut project: Project,
    cmd: &Command,
    author: &Author,
) -> Result<(Project, Option<Created>), Refusal> {
    let mut created = None;
    match cmd {
        Command::SetMidiLane {
            clip,
            lane,
            points,
            allow_tail,
        } => {
            project = edit_content(project, author, *clip, |c| {
                lane.check().map_err(Refusal::Invalid)?;
                let end = if *allow_tail { u32::MAX } else { c.len };
                for point in points {
                    lane.check_point(*point).map_err(Refusal::Invalid)?;
                    if point.tick >= end {
                        return invalid(format!(
                            "tick {} is outside the allowed {end} ticks",
                            point.tick
                        ));
                    }
                }
                let mut next = c.clone();
                let events = Arc::make_mut(&mut next.midi);
                events.retain(|e| e.lane != *lane);
                // Reverse first so the stable sort keeps the last value at a tick.
                events.extend(
                    points
                        .iter()
                        .rev()
                        .map(|&point| crate::model::MidiEvent { lane: *lane, point }),
                );
                events.sort_by_key(crate::model::MidiEvent::order);
                events.dedup_by_key(|e| e.order());
                Ok(next)
            })?;
        }
        Command::DuplicateClip { clip } => {
            let (track, source) = project.clip(*clip).ok_or(Refusal::NoClip(*clip))?;
            writable(&project, author, track, None)?;
            let id = ClipId(project.next_id);
            let copy = Clip {
                allocation: Default::default(),
                id,
                name: numbered(&source.name, &track.clips),
                ..Clip::clone(source)
            };
            let track = track.id;
            project.next_id += 1;
            project = beside(project, track, *clip, copy)?;
            created = Some(Created::Clip(id));
        }
        Command::Quantize {
            clip,
            ids,
            grid,
            strength,
            ends,
        } => {
            if !(1..=MAX_CLIP_TICKS).contains(grid) {
                return invalid(format!(
                    "a grid of {grid} ticks is outside 1..={MAX_CLIP_TICKS}"
                ));
            }
            if !(0.0..=1.0).contains(strength) {
                return invalid(format!("strength {strength} is outside 0..=1"));
            }
            project = edit_content(project, author, *clip, |c| {
                each_note(c, ids.as_deref(), |n| {
                    Ok(quantize(n, c.len, *grid, *strength, *ends))
                })
            })?;
        }
        Command::Transpose {
            clip,
            ids,
            semitones,
        } => {
            project = edit_content(project, author, *clip, |c| {
                let mut next = each_note(c, ids.as_deref(), |n| {
                    let pitch = i64::from(n.pitch) + i64::from(*semitones);
                    if !(0..=127).contains(&pitch) {
                        return invalid(format!("note {} would leave the MIDI range", n.id));
                    }
                    Ok(Note {
                        pitch: pitch as u8,
                        ..n
                    })
                })?;
                super::midi_lane::transpose_pressure(c, &mut next, ids.as_deref(), *semitones)?;
                Ok(next)
            })?;
        }
        Command::Humanize {
            clip,
            ids,
            timing,
            velocity,
            seed,
        } => {
            project = edit_content(project, author, *clip, |c| {
                each_note(c, ids.as_deref(), |n| {
                    Ok(humanize(n, c.len, *timing, *velocity, *seed))
                })
            })?;
        }
        Command::SplitClip { clip, at } => {
            let (track, source) = project.clip(*clip).ok_or(Refusal::NoClip(*clip))?;
            writable(&project, author, track, Some(*clip))?;
            if *at == 0 || *at >= source.len {
                return invalid(format!(
                    "tick {at} is not inside {clip}, which is {} ticks long",
                    source.len
                ));
            }
            if track.timeline.iter().any(|p| p.clip == *clip) {
                return invalid(format!(
                    "{clip} is placed on the Timeline: split its placements on the Timeline instead"
                ));
            }
            let id = ClipId(project.next_id);
            let (first, second) = halves(source, *at, id, numbered(&source.name, &track.clips));
            let track = track.id;
            project.next_id += 1;
            project = edit_content(project, author, *clip, |_| Ok(first))?;
            project = beside(project, track, *clip, second)?;
            created = Some(Created::Clip(id));
        }
        Command::FoldToScale { clip, ids } => {
            let Some(key) = project.key else {
                return invalid("the project has no key to fold into: set_key first");
            };
            project = edit_content(project, author, *clip, |c| {
                each_note(c, ids.as_deref(), |n| {
                    Ok(Note {
                        pitch: crate::music::snap_to_scale(n.pitch, key.root, key.scale),
                        ..n
                    })
                })
            })?;
        }
        Command::StampChord {
            clip,
            at,
            len,
            root,
            quality,
            velocity,
        } => {
            let chord: Vec<NoteSpec> = crate::music::chord(*root, *quality)
                .into_iter()
                .map(|pitch| NoteSpec {
                    start: *at,
                    len: *len,
                    pitch,
                    vel: Some(*velocity),
                    prob: None,
                    ratchet: None,
                    cond: None,
                })
                .collect();
            project = edit_content(project, author, *clip, |c| {
                with_notes(c, c.notes.to_vec(), &chord)
            })?;
        }
        _ => unreachable!("not one of the clip edits: {cmd:?}"),
    }
    Ok((project, created))
}

/// `clip` with `f` applied to the notes `ids` names (every note when
/// absent), sorted again; an id the clip lacks refuses the edit.
fn each_note(
    clip: &Clip,
    ids: Option<&[u32]>,
    mut f: impl FnMut(Note) -> Result<Note, Refusal>,
) -> Result<Clip, Refusal> {
    if let Some(missing) = ids
        .into_iter()
        .flatten()
        .find(|id| !clip.notes.iter().any(|n| n.id == **id))
    {
        return invalid(format!("{} has no note {missing}", clip.id));
    }
    let mut notes = clip
        .notes
        .iter()
        .map(|&n| match ids {
            Some(ids) if !ids.contains(&n.id) => Ok(n),
            _ => f(n),
        })
        .collect::<Result<Vec<_>, _>>()?;
    sort_notes(&mut notes);
    Ok(Clip {
        notes: Arc::new(notes),
        ..clip.clone()
    })
}

/// `note` moved by `strength` towards the nearest line of `grid`; a start
/// whose line is the clip's end (`clip_len`) or past it goes to the line
/// before.  With `ends`, the end moves the same way, at least one line after
/// the start's line; without, the length stays.
fn quantize(note: Note, clip_len: u32, grid: u32, strength: f32, ends: bool) -> Note {
    let grid = u64::from(grid.max(1));
    let line = |tick: u64| (tick + grid / 2) / grid * grid;
    let toward = |from: u64, to: u64| {
        (from as f64 + (to as f64 - from as f64) * f64::from(strength)).round()
    };
    let (start, end) = (
        u64::from(note.start),
        u64::from(note.start) + u64::from(note.len),
    );
    let mut target = line(start);
    if target >= u64::from(clip_len) {
        target -= grid;
    }
    let new_start = toward(start, target);
    let len = if ends {
        (toward(end, line(end).max(target + grid)) - new_start).max(1.0)
    } else {
        f64::from(note.len)
    };
    Note {
        start: new_start as u32,
        len: len as u32,
        ..note
    }
}

/// `note` with its start moved by up to `timing` ticks and its velocity by
/// up to `velocity`, either way, as `seed` and the note's id decide; the
/// start stays inside the clip and the velocity in 1..=127.
fn humanize(note: Note, clip_len: u32, timing: u32, velocity: u8, seed: u32) -> Note {
    let bits = mix(u64::from(seed) << 32 | u64::from(note.id));
    let start = i64::from(note.start) + spread(bits as u32, timing);
    let vel = i64::from(note.vel) + spread((bits >> 32) as u32, u32::from(velocity));
    Note {
        start: start.clamp(0, i64::from(clip_len.max(1)) - 1) as u32,
        vel: vel.clamp(1, 127) as u8,
        ..note
    }
}

/// `clip` in two at tick `at` inside it: the first keeps its id, its
/// automation and the notes that start before `at`, cut there; the second,
/// clip `id` called `name`, gets the rest from its start, each automation
/// lane going on from its value at `at`.
fn halves(clip: &Clip, at: u32, id: ClipId, name: String) -> (Clip, Clip) {
    let (before, after): (Vec<Note>, Vec<Note>) = clip.notes.iter().partition(|n| n.start < at);
    let cut = |n: Note| Note {
        len: n.len.min(at - n.start),
        ..n
    };
    let moved = |n: Note| Note {
        start: n.start - at,
        ..n
    };
    let lanes = clip.automation.iter().filter_map(|lane| {
        let value = lane.value_at(f64::from(at))?;
        let rest = lane
            .points
            .iter()
            .filter(|p| p.tick > at)
            .map(|p| AutoPoint {
                tick: p.tick - at,
                ..*p
            });
        Some(Automation {
            target: lane.target,
            points: std::iter::once(AutoPoint { tick: 0, value })
                .chain(rest)
                .collect(),
        })
    });
    let second = Clip {
        allocation: Default::default(),
        id,
        name,
        len: clip.len - at,
        notes: Arc::new(after.into_iter().map(moved).collect()),
        next_note: clip.next_note,
        audio: None,
        comp: None,
        automation: lanes.collect(),
        midi: Arc::new(super::midi_lane::tail(clip, at)),
    };
    let first = Clip {
        len: at,
        notes: Arc::new(before.into_iter().map(cut).collect()),
        midi: Arc::new(super::midi_lane::region(clip, 0, at, 0)),
        ..clip.clone()
    };
    (first, second)
}

/// SplitMix64's finaliser: a repeatable hash of `x`.
fn mix(x: u64) -> u64 {
    let mut x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// A value in `-max..=max` from random `bits`.
fn spread(bits: u32, max: u32) -> i64 {
    (u64::from(bits) % (2 * u64::from(max) + 1)) as i64 - i64::from(max)
}

/// `name` with the next number that no clip in `clips` is called by:
/// "Bass" gives "Bass 2", "Bass 2" gives "Bass 3".
pub(super) fn numbered(name: &str, clips: &[Arc<Clip>]) -> String {
    let (base, from) = match name
        .rsplit_once(' ')
        .and_then(|(base, n)| Some((base, n.parse::<u32>().ok()?)))
    {
        Some((base, n)) => (base, u64::from(n) + 1),
        None => (name, 2),
    };
    // Of any `clips.len() + 1` names, one is free.
    (from..=from + clips.len() as u64)
        .map(|n| format!("{base} {n}"))
        .find(|candidate| !clips.iter().any(|c| c.name == *candidate))
        .expect("more numbers than clips")
}

/// `project` with `clip` on `track` right after clip `after`.
fn beside(project: Project, track: TrackId, after: ClipId, clip: Clip) -> Result<Project, Refusal> {
    edit_track(project, track, |mut t| {
        let at = t
            .clips
            .iter()
            .position(|c| c.id == after)
            .map_or(t.clips.len(), |i| i + 1);
        t.clips.insert(at, Arc::new(clip));
        Ok(t)
    })
}

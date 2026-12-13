use super::editing::numbered;
use super::{
    Author, Command, Created, MAX_CLIP_TICKS, Refusal, arrangeable, invalid, sort_notes, writable,
    writable_track,
};
use crate::model::{
    Clip, ClipId, Cond, LoopRegion, Marker, MarkerId, Meter, MeterChange, Note, Performance,
    Placement, Project, SceneId, SongTransport, TempoChange, TrackId, tempo_at,
};
use crate::sequencer::{prob_hit, render::swing_tick};
use std::sync::Arc;

pub(super) fn use_if_arranged(project: &Project, perf: &mut Performance) {
    if perf.song.is_none()
        && (project.loop_region.is_some()
            || project.timeline_end() > 0
            || project
                .tracks
                .iter()
                .any(|t| !t.automation_lanes.is_empty()))
    {
        perf.song = Some(SongTransport {
            timeline: true,
            ..Default::default()
        });
    }
}

/// Place one clip: an edit of its track, so its owner's to make.
pub(super) fn place(project: &mut Project, author: &Author, p: Placement) -> Result<(), Refusal> {
    let (track, _) = project.clip(p.clip).ok_or(Refusal::NoClip(p.clip))?;
    writable(project, author, track, Some(p.clip))?;
    insert(project, p)
}

fn insert(project: &mut Project, p: Placement) -> Result<(), Refusal> {
    if p.len == 0 || p.start.checked_add(p.len).is_none() {
        return invalid("a placement needs a positive length within the timeline");
    }
    let (track, _) = project.clip(p.clip).ok_or(Refusal::NoClip(p.clip))?;
    let at = track
        .timeline
        .partition_point(|other| other.start < p.start);
    if (at > 0 && track.timeline[at - 1].end() > p.start)
        || track
            .timeline
            .get(at)
            .is_some_and(|other| other.start < p.end())
    {
        return invalid("placements on a track cannot overlap");
    }
    let id = track.id;
    let track = project
        .tracks
        .iter_mut()
        .find(|t| t.id == id)
        .expect("clip's track exists");
    Arc::make_mut(track).timeline.insert(at, p);
    Ok(())
}

pub(super) fn append(
    project: &mut Project,
    author: &Author,
    id: SceneId,
    bars: u16,
) -> Result<(), Refusal> {
    let scene = project.scene(id).ok_or(Refusal::NoScene(id))?;
    if bars == 0 || scene.clips.is_empty() {
        return invalid("a section needs at least one clip and one bar");
    }
    let meter = project.meter();
    let end = u64::from(project.timeline_end());
    let first = meter.bar_of(end) + u64::from(meter.bar_start(end) != end);
    let start = u32::try_from(meter.tick_of_bar(first))
        .map_err(|_| Refusal::Invalid("the timeline is full".into()))?;
    let len = u32::try_from(meter.tick_of_bar(first + u64::from(bars)) - u64::from(start))
        .ok()
        .filter(|len| start.checked_add(*len).is_some())
        .ok_or_else(|| Refusal::Invalid("the section exceeds the timeline".into()))?;
    // Arranging a whole section is the Producer's work, also on tracks the
    // players own; see `arrangeable`.
    let clips: Vec<_> = scene.clips.values().copied().collect();
    for clip in clips {
        let (track, _) = project.clip(clip).ok_or(Refusal::NoClip(clip))?;
        arrangeable(project, author, track, Some(clip))?;
        insert(
            project,
            Placement {
                clip,
                start,
                len,
                offset: 0,
            },
        )?;
    }
    Ok(())
}

/// The placement of `track` that starts at tick `start`, and its place in
/// the track's timeline, after checking `author` may change it.
fn placement_at(
    project: &Project,
    author: &Author,
    track: TrackId,
    start: u32,
) -> Result<(usize, Placement), Refusal> {
    let t = writable_track(project, author, track)?;
    let Some(at) = t.timeline.iter().position(|p| p.start == start) else {
        return invalid(format!("there is no placement at tick {start} on {track}"));
    };
    writable(project, author, t, Some(t.timeline[at].clip))?;
    Ok((at, t.timeline[at]))
}

/// The track `id`, which exists, to change in place.
fn track_mut(project: &mut Project, id: TrackId) -> &mut crate::model::Track {
    let track = project.tracks.iter_mut().find(|t| t.id == id);
    Arc::make_mut(track.expect("a track found before"))
}

/// `p` cut in two at tick `at` inside it: the second goes on where the
/// first stops.
fn halves(p: Placement, at: u32) -> Result<(Placement, Placement), Refusal> {
    let played = at - p.start;
    let Some(offset) = p.offset.checked_add(played) else {
        return invalid("the placement reaches too far into its clip");
    };
    let second = Placement {
        start: at,
        len: p.end() - at,
        offset,
        ..p
    };
    Ok((Placement { len: played, ..p }, second))
}

/// Split the placement at `start` on `track` in two at tick `at`.
pub(super) fn split(
    project: &mut Project,
    author: &Author,
    track: TrackId,
    start: u32,
    at: u32,
) -> Result<(), Refusal> {
    let (i, p) = placement_at(project, author, track, start)?;
    if at <= p.start || at >= p.end() {
        return invalid(format!(
            "tick {at} is not inside the placement from tick {} to {}",
            p.start,
            p.end()
        ));
    }
    let (first, second) = halves(p, at)?;
    track_mut(project, track)
        .timeline
        .splice(i..=i, [first, second]);
    Ok(())
}

/// Join the placements of `track` from the one at tick `from` to the one at
/// tick `to` into one new clip, placed in their stead; its id.
pub(super) fn join(
    project: &mut Project,
    author: &Author,
    track: TrackId,
    from: u32,
    to: u32,
) -> Result<ClipId, Refusal> {
    let (first, _) = placement_at(project, author, track, from)?;
    let (last, _) = placement_at(project, author, track, to)?;
    if last < first {
        return invalid(format!(
            "the placement at tick {to} comes before the one at tick {from}"
        ));
    }
    let t = project.track(track).expect("a track found before");
    if t.is_audio() {
        return invalid("join requires MIDI placements");
    }
    let joined = &t.timeline[first..=last];
    let len = joined[joined.len() - 1].end() - from;
    if len > MAX_CLIP_TICKS {
        return invalid(format!(
            "a joined clip of {len} ticks is longer than {MAX_CLIP_TICKS}"
        ));
    }
    let mut notes = Vec::new();
    let mut midi = Vec::new();
    for p in joined {
        writable(project, author, t, Some(p.clip))?;
        let Some(clip) = t.clips.iter().find(|c| c.id == p.clip) else {
            return Err(Refusal::NoClip(p.clip));
        };
        if !clip.automation.is_empty() {
            return invalid(format!("joining would drop the automation of {}", clip.id));
        }
        notes.extend(sounding(
            clip,
            *p,
            (track, project.tempo.swing),
            (from, from + len),
        )?);
        midi.extend(super::midi_lane::region(
            clip,
            p.offset,
            p.len,
            p.start - from,
        ));
    }
    sort_notes(&mut notes);
    for (note, id) in notes.iter_mut().zip(1..) {
        note.id = id;
    }
    let first_clip = t.clips.iter().find(|c| c.id == joined[0].clip);
    let id = ClipId(project.next_id);
    let clip = Clip {
        allocation: Default::default(),
        id,
        name: first_clip.map_or_else(|| format!("Clip {}", id.0), |c| numbered(&c.name, &t.clips)),
        len,
        next_note: notes.len() as u32 + 1,
        audio: None,
        comp: None,
        notes: Arc::new(notes),
        automation: Vec::new(),
        midi: Arc::new(midi),
    };
    project.next_id += 1;
    let t = track_mut(project, track);
    t.clips.push(Arc::new(clip));
    let whole = Placement {
        clip: id,
        start: from,
        len,
        offset: 0,
    };
    t.timeline.splice(first..=last, [whole]);
    Ok(id)
}

/// How close two positions in ticks must be to be one: the same sum taken
/// from another tick may differ in its last bits, never by a sample.
const SAME_TICK: f64 = 1e-4;

/// Why a join would change a note.
const GRID: &str = "one clip would swing it on another grid";
const ENDS: &str = "cut by its placement, it would end between ticks";

/// `at` as a whole tick, if it is one.
fn whole_tick(at: f64) -> Option<u32> {
    let tick = at.round();
    (tick >= 0.0 && (at - tick).abs() < SAME_TICK).then_some(tick as u32)
}

/// The notes of `clip` as placement `p` of `track` plays them with `swing`,
/// for the one pass of a joined clip placed from tick `zero` to `end`: of
/// each pass, the notes its condition and chance let play and the repeats
/// that start and end inside the placement, as `render::start_notes` has
/// them.  A note sounds alike in the joined clip or refuses the join: a
/// roll stays one as far as it plays whole from its start, other repeats
/// become notes.
fn sounding(
    clip: &Clip,
    p: Placement,
    (track, swing): (TrackId, f32),
    (zero, end): (u32, u32),
) -> Result<Vec<Note>, Refusal> {
    let len = clip.len.max(1);
    let origin = f64::from(p.start) - f64::from(p.offset);
    let (launch, stop) = (f64::from(p.start), f64::from(p.end()));
    let passes = u64::from(p.offset) / u64::from(len)
        ..(u64::from(p.offset) + u64::from(p.len)).div_ceil(u64::from(len));
    // Whether the joined clip, from note start `at`, plays repeats `slot`
    // apart at `ticks`.
    let lands = |at: u32, slot: f64, ticks: &[(u8, f64, f64)]| {
        let swung = swing_tick(f64::from(at), swing);
        ticks.iter().enumerate().all(|(r, &(_, tick, _))| {
            (f64::from(zero) + (swung + r as f64 * slot) - tick).abs() < SAME_TICK
        })
    };
    let mut notes = Vec::new();
    for pass in passes {
        let pass_start = origin + pass as f64 * f64::from(len);
        let joined = |at: f64| at + pass_start - f64::from(zero);
        for n in clip.notes.iter() {
            if !n.cond.plays(pass) || !prob_hit(n.prob, n.id as usize, pass as u32, track.0) {
                continue;
            }
            let ratchet = n.ratchet.max(1);
            let slot = f64::from(n.len) / f64::from(ratchet);
            let sound = (if ratchet > 1 { slot * 0.5 } else { slot }).max(1.0);
            let first = swing_tick(f64::from(n.start), swing);
            // The repeats that play: each one's number, tick and end.
            let repeats: Vec<(u8, f64, f64)> = (0..ratchet)
                .map(|r| (r, first + f64::from(r) * slot))
                .filter(|&(_, on)| on < f64::from(len))
                .map(|(r, on)| (r, pass_start + on))
                .filter(|&(_, tick)| tick >= launch && tick < stop)
                .map(|(r, tick)| (r, tick, (tick + sound).min(stop)))
                .collect();
            let decided = Note {
                prob: 1.0,
                cond: Cond::ALWAYS,
                ..*n
            };
            let refused = |tick: f64, why: &str| {
                invalid(format!(
                    "joining would change note {} of {} at tick {tick:.0}: {why}",
                    n.id, clip.id
                ))
            };
            // The roll from its start as far as it plays whole stays a roll;
            // a single repeat and what the placement cuts or enters late
            // become notes of their own.
            let natural =
                |&&(_, tick, off): &&(u8, f64, f64)| off == (tick + sound).min(f64::from(end));
            let whole = match repeats.first() {
                Some(&(0, ..)) => repeats.iter().take_while(natural).count(),
                _ => 0,
            };
            let rolled = if whole == usize::from(ratchet) || whole >= 2 {
                whole
            } else {
                0
            };
            if rolled > 0 {
                let tick = repeats[0].1;
                let len = if rolled == usize::from(ratchet) {
                    Some(n.len)
                } else {
                    whole_tick(rolled as f64 * slot)
                };
                let Some(len) = len else {
                    return refused(tick, ENDS);
                };
                let slot = f64::from(len) / rolled as f64;
                let start = whole_tick(joined(f64::from(n.start)))
                    .filter(|&start| lands(start, slot, &repeats[..rolled]));
                let Some(start) = start else {
                    return refused(tick, GRID);
                };
                notes.push(Note {
                    start,
                    len,
                    ratchet: rolled as u8,
                    ..decided
                });
            }
            for &(r, tick, off) in &repeats[rolled..] {
                let Some(start) = whole_tick(joined(f64::from(n.start) + f64::from(r) * slot))
                else {
                    return refused(tick, "cut by its placement, it would start between ticks");
                };
                let Some(held) = whole_tick(off - tick).filter(|&held| held >= 1) else {
                    return refused(tick, ENDS);
                };
                if !lands(start, 0.0, &[(r, tick, off)]) {
                    return refused(
                        tick,
                        match r {
                            0 => GRID,
                            _ => "cut from its roll, a repeat would be swung on its own",
                        },
                    );
                }
                notes.push(Note {
                    start,
                    len: held,
                    ratchet: 1,
                    ..decided
                });
            }
        }
    }
    Ok(notes)
}

/// Replace every placement of every track by what `f` makes of it (none,
/// one or two), after checking `author` may arrange each that changes.
fn retime(
    project: &mut Project,
    author: &Author,
    f: impl Fn(Placement) -> Result<Vec<Placement>, Refusal>,
) -> Result<(), Refusal> {
    for i in 0..project.tracks.len() {
        let t = &project.tracks[i];
        let mut timeline = Vec::with_capacity(t.timeline.len());
        for p in &t.timeline {
            let next = f(*p)?;
            if next != [*p] {
                arrangeable(project, author, t, Some(p.clip))?;
            }
            timeline.extend(next);
        }
        if timeline != t.timeline {
            Arc::make_mut(&mut project.tracks[i]).timeline = timeline;
        }
    }
    Ok(())
}

/// Move what lies at or after tick `at` of the timeline `len` ticks later.
pub(super) fn insert_time(
    project: &mut Project,
    author: &Author,
    at: u32,
    len: u32,
) -> Result<(), Refusal> {
    if len == 0 {
        return invalid("inserting time needs at least one tick");
    }
    let later = |tick: u32| {
        tick.checked_add(len)
            .ok_or_else(|| Refusal::Invalid("the timeline would run past its end".into()))
    };
    retime(project, author, |p| {
        let moved = |p: Placement| -> Result<Placement, Refusal> {
            later(p.end())?;
            Ok(Placement {
                start: later(p.start)?,
                ..p
            })
        };
        if p.end() <= at {
            Ok(vec![p])
        } else if p.start >= at {
            Ok(vec![moved(p)?])
        } else {
            let (first, second) = halves(p, at)?;
            Ok(vec![first, moved(second)?])
        }
    })?;
    for change in &mut project.tempo_changes {
        if change.tick >= at {
            change.tick = later(change.tick)?;
        }
    }
    let (from, by) = (u64::from(at), u64::from(len));
    move_meter(project, |t| Some(if t >= from { t + by } else { t }), None)?;
    if let Some(region) = &mut project.loop_region {
        // A loop that ends at `at` stays; one that reaches past it grows.
        if region.start >= at {
            region.start = later(region.start)?;
        }
        if region.end > at {
            region.end = later(region.end)?;
        }
    }
    for marker in &mut project.markers {
        if marker.tick >= at {
            marker.tick = later(marker.tick)?;
        }
    }
    Ok(())
}

/// Cut ticks `from..from + len` out of the timeline.
pub(super) fn delete_time(
    project: &mut Project,
    author: &Author,
    from: u32,
    len: u32,
) -> Result<(), Refusal> {
    let Some(end) = from.checked_add(len).filter(|_| len > 0) else {
        return invalid("deleting time needs at least one tick within the timeline");
    };
    retime(project, author, |p| {
        let mut kept = Vec::new();
        if p.start < from {
            kept.push(Placement {
                len: p.end().min(from) - p.start,
                ..p
            });
        }
        if p.end() > end {
            let rest = if p.start < end { halves(p, end)?.1 } else { p };
            kept.push(Placement {
                start: rest.start - len,
                ..rest
            });
        }
        Ok(kept)
    })?;
    let base = project.tempo.bpm;
    let changes = std::mem::take(&mut project.tempo_changes);
    let held = tempo_at(&changes, base, f64::from(end));
    let mut kept: Vec<TempoChange> = changes.iter().filter(|c| c.tick < from).copied().collect();
    // The music before the cut keeps its tempo: a ramp into the cut still
    // arrives there on its own line.
    let into = from > 0 && (changes.iter().find(|c| c.tick >= from)).is_some_and(|c| c.ramp);
    if into {
        let bpm = tempo_at(&changes, base, f64::from(from));
        kept.push(TempoChange {
            tick: from,
            bpm,
            ramp: true,
        });
    }
    // After it the song jumps to the tempo at the cut's end, and a ramp out
    // of the cut's end goes on from there at its own slope.
    // shortcut: one change a tick, so after a ramp into the cut that jump
    // comes a tick late; give a change a second tempo to land it on the cut.
    let resume = from + u32::from(into);
    let onward = (changes.iter().find(|c| c.tick > end)).is_some_and(|c| c.ramp);
    let playing = kept.last().map_or(base, |c| c.bpm);
    // A change a tick after the cut's end moves there and decides it.
    let free = !into || changes.iter().all(|c| Some(c.tick) != end.checked_add(1));
    if (held != playing || onward && !into) && free {
        match resume {
            0 => project.tempo.bpm = held,
            _ => kept.push(TempoChange {
                tick: resume,
                bpm: held,
                ramp: false,
            }),
        }
    }
    kept.extend(
        changes
            .iter()
            .filter(|c| c.tick > end)
            .map(|c| TempoChange {
                tick: c.tick - len,
                ..*c
            }),
    );
    project.tempo_changes = kept;
    let (cut, gone) = (u64::from(from)..=u64::from(end), u64::from(len));
    let held = project.meter().signature_at(*cut.end());
    move_meter(
        project,
        |t| match t {
            t if t < *cut.start() => Some(t),
            t if t > *cut.end() => Some(t - gone),
            _ => None,
        },
        Some((*cut.start(), held)),
    )?;
    let pull = |tick: u32| match tick {
        t if t <= from => t,
        t if t >= end => t - len,
        _ => from,
    };
    project.loop_region = project
        .loop_region
        .map(|r| LoopRegion {
            start: pull(r.start),
            end: pull(r.end),
        })
        .filter(|r| r.start < r.end);
    if project.loop_region.is_none() {
        project.loop_disabled = false;
    }
    project.markers.retain(|m| m.tick < from || m.tick >= end);
    for marker in &mut project.markers {
        marker.tick = pull(marker.tick);
    }
    Ok(())
}

/// Move the meter changes with the time around them: `moved` says where a
/// change's bar line goes (none once cut away), and `resume` is a signature
/// taken up at a tick unless it holds there already. Each change starts on
/// the first bar line at or after where it lands, or the bar after the
/// change before it if they would share one; one that lands past the last
/// bar there can be is refused.
fn move_meter(
    project: &mut Project,
    moved: impl Fn(u64) -> Option<u64>,
    resume: Option<(u64, (u8, u8))>,
) -> Result<(), Refusal> {
    let old = project.meter();
    let mut wanted: Vec<(u64, (u8, u8), bool)> = (project.meter_changes.iter())
        .filter_map(|c| {
            let tick = old.tick_of_bar(u64::from(c.bar) - 1);
            moved(tick).map(|tick| (tick, (c.num, c.den), true))
        })
        .collect();
    wanted.extend(resume.map(|(tick, signature)| (tick, signature, false)));
    wanted.sort_by_key(|w| w.0);
    let (mut num, mut den) = (project.tempo.num, project.tempo.den);
    let mut changes: Vec<MeterChange> = Vec::new();
    // The first bar (from 0) the next moved change may take.
    let mut free = 0;
    for (tick, (n, d), kept) in wanted {
        let meter = Meter {
            num,
            den,
            changes: &changes,
            start: 0,
            cycle: None,
        };
        let mut bar = meter.bar_of(tick) + u64::from(meter.bar_start(tick) != tick);
        if !kept && meter.signature_at(meter.tick_of_bar(bar)) == (n, d) {
            continue;
        }
        if kept {
            bar = bar.max(free);
            free = bar + 1;
        }
        match u32::try_from(bar + 1) {
            Ok(1) => (num, den) = (n, d),
            Ok(bar) => {
                changes.retain(|c| c.bar < bar);
                changes.push(MeterChange {
                    bar,
                    num: n,
                    den: d,
                });
            }
            Err(_) => return invalid("a meter change would move past the last bar"),
        }
    }
    (project.tempo.num, project.tempo.den) = (num, den);
    project.meter_changes = changes;
    Ok(())
}

/// The marker commands.  Markers are the arrangement's, so every author may
/// set them; they are kept in order of their ticks.
pub(super) fn marker(project: &mut Project, cmd: &Command) -> Result<Option<Created>, Refusal> {
    let named = |name: &str| match name.trim() {
        "" => invalid("a marker needs a name"),
        name => Ok(name.to_string()),
    };
    let mut created = None;
    match cmd {
        Command::AddMarker { tick, name } => {
            let id = MarkerId(project.next_id);
            let name = named(name)?;
            project.next_id += 1;
            project.markers.push(Marker::new(id, *tick, name));
            created = Some(Created::Marker(id));
        }
        Command::MoveMarker { marker, tick } => marker_mut(project, *marker)?.tick = *tick,
        Command::RenameMarker { marker, name } => {
            marker_mut(project, *marker)?.name = named(name)?;
        }
        Command::RemoveMarker { marker } => {
            marker_mut(project, *marker)?;
            project.markers.retain(|m| m.id != *marker);
        }
        _ => unreachable!("not one of the marker commands: {cmd:?}"),
    }
    project.markers.sort_by_key(|m| (m.tick, m.id));
    Ok(created)
}

fn marker_mut(project: &mut Project, id: MarkerId) -> Result<&mut Marker, Refusal> {
    let marker = project.markers.iter_mut().find(|m| m.id == id);
    marker.ok_or_else(|| Refusal::Invalid(format!("there is no {id}")))
}

use super::{
    Author, Command, Created, MAX_CLIP_TICKS, Refusal, arrangeable, invalid, sort_notes, writable,
    writable_track,
};
use crate::model::{
    Clip, ClipId, Cond, LoopRegion, Marker, MarkerId, Meter, MeterChange, Note, Performance,
    Placement, Project, SceneId, SongTransport, TempoChange, TrackId, tempo_at,
};
use std::sync::Arc;

pub(super) fn use_if_arranged(project: &Project, perf: &mut Performance) {
    if perf.song.is_none() && (project.loop_region.is_some() || project.timeline_end() > 0) {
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
    let joined = &t.timeline[first..=last];
    let len = joined[joined.len() - 1].end() - from;
    if len > MAX_CLIP_TICKS {
        return invalid(format!(
            "a joined clip of {len} ticks is longer than {MAX_CLIP_TICKS}"
        ));
    }
    let mut notes = Vec::new();
    for p in joined {
        writable(project, author, t, Some(p.clip))?;
        let Some(clip) = t.clips.iter().find(|c| c.id == p.clip) else {
            return Err(Refusal::NoClip(p.clip));
        };
        notes.extend(sounding(clip, *p, from));
    }
    sort_notes(&mut notes);
    for (note, id) in notes.iter_mut().zip(1..) {
        note.id = id;
    }
    let first_clip = t.clips.iter().find(|c| c.id == joined[0].clip);
    let id = ClipId(project.next_id);
    let clip = Clip {
        id,
        name: first_clip.map_or_else(|| format!("Clip {}", id.0), |c| c.name.clone()),
        len,
        next_note: notes.len() as u32 + 1,
        notes: Arc::new(notes),
        automation: Vec::new(),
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

/// The notes of `clip` as placement `p` plays them, at ticks from `zero`
/// on the timeline: each pass's notes that start inside the placement,
/// ending where it does at the latest, those whose condition skips their
/// pass left out.
fn sounding(clip: &Clip, p: Placement, zero: u32) -> impl Iterator<Item = Note> + '_ {
    let len = u64::from(clip.len.max(1));
    let origin = i64::from(p.start) - i64::from(p.offset);
    let (start, end) = (i64::from(p.start), i64::from(p.end()));
    let passes = u64::from(p.offset) / len..(u64::from(p.offset) + u64::from(p.len)).div_ceil(len);
    passes.flat_map(move |pass| {
        let pass_start = origin + (pass * len) as i64;
        clip.notes.iter().filter_map(move |n| {
            let at = pass_start + i64::from(n.start);
            (n.cond.plays(pass) && (start..end).contains(&at)).then(|| Note {
                start: (at - i64::from(zero)) as u32,
                len: n.len.min((end - at) as u32),
                cond: Cond::ALWAYS,
                ..*n
            })
        })
    })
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
    // A ramp cut at `from` goes on to the tempo the song resumes at; one cut
    // at `end` goes on from there at its own slope.
    let into = changes
        .iter()
        .find(|c| c.tick >= from)
        .is_some_and(|c| c.ramp);
    let onward = changes
        .iter()
        .find(|c| c.tick > end)
        .is_some_and(|c| c.ramp);
    let mut kept: Vec<TempoChange> = changes.iter().filter(|c| c.tick < from).copied().collect();
    if held != kept.last().map_or(base, |c| c.bpm) || into || onward {
        match from {
            0 => project.tempo.bpm = held,
            _ => kept.push(TempoChange {
                tick: from,
                bpm: held,
                ramp: into,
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
    project.markers.retain(|m| m.tick < from || m.tick >= end);
    for marker in &mut project.markers {
        marker.tick = pull(marker.tick);
    }
    Ok(())
}

/// Move the meter changes with the time around them: `moved` says where a
/// change's bar line goes (none once cut away), and `resume` is a signature
/// taken up at a tick unless it holds there already. Each change starts on
/// the first bar line at or after where it lands; one that lands past the
/// last bar there can be is refused.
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
    for (tick, (n, d), kept) in wanted {
        let meter = Meter {
            num,
            den,
            changes: &changes,
            start: 0,
            cycle: None,
        };
        let bar = meter.bar_of(tick) + u64::from(meter.bar_start(tick) != tick);
        if !kept && meter.signature_at(meter.tick_of_bar(bar)) == (n, d) {
            continue;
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
            project.markers.push(Marker {
                id,
                tick: *tick,
                name,
            });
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

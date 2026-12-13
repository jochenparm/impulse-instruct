//! The mixer's commands: inserts, buses, sends, the master and clip
//! automation.  Buses and the master belong to every author; a track's
//! inserts and sends follow its locks and owner.

use crate::model::{LaneTarget, TimelineLane};
use std::sync::Arc;

use super::{Author, Command, Created, Refusal, edit_clip, edit_track, invalid, writable_track};
use crate::model::{
    Automation, Bus, BusId, Insert, InsertId, LockTarget, MAX_INSERTS, ModTarget, Modulation,
    Project, Send, StripMix, StripRef, TrackId,
};

/// Linear gains a fader, send or the master may take.
const GAINS: std::ops::RangeInclusive<f32> = 0.0..=2.0;

fn no_bus<T>(bus: BusId) -> Result<T, Refusal> {
    invalid(format!("there is no {bus}"))
}

/// Check that `author` may change `strip`.
fn writable_strip(project: &Project, author: &Author, strip: StripRef) -> Result<(), Refusal> {
    match strip {
        StripRef::Track { track } => writable_track(project, author, track).map(|_| ()),
        StripRef::Bus { bus } => project.bus(bus).map(|_| ()).map_or_else(|| no_bus(bus), Ok),
        StripRef::Master => Ok(()),
    }
}

/// Replace bus `id` with `f` of it.
fn edit_bus(
    mut project: Project,
    id: BusId,
    f: impl FnOnce(&mut Bus) -> Result<(), Refusal>,
) -> Result<Project, Refusal> {
    let Some(at) = project.buses.iter().position(|b| b.id == id) else {
        return no_bus(id);
    };
    let mut bus = Bus::clone(&project.buses[at]);
    f(&mut bus)?;
    project.buses[at] = Arc::new(bus);
    Ok(project)
}

/// Replace the inserts of `strip` with `f` of them.
fn edit_inserts(
    mut project: Project,
    strip: StripRef,
    f: impl FnOnce(&mut Vec<Insert>) -> Result<(), Refusal>,
) -> Result<Project, Refusal> {
    match strip {
        StripRef::Track { track } => edit_track(project, track, |mut t| {
            f(&mut t.inserts)?;
            Ok(t)
        }),
        StripRef::Bus { bus } => edit_bus(project, bus, |b| f(&mut b.inserts)),
        StripRef::Master => {
            f(&mut project.master.inserts)?;
            Ok(project)
        }
    }
}

/// The insert `id`, after checking `author` may change its strip.
fn writable_insert(
    project: &Project,
    author: &Author,
    id: InsertId,
) -> Result<(StripRef, usize), Refusal> {
    let Some((strip, at, _)) = project.insert(id) else {
        return invalid(format!("there is no {id}"));
    };
    writable_strip(project, author, strip)?;
    Ok((strip, at))
}

fn check_gain(gain: f32) -> Result<(), Refusal> {
    if GAINS.contains(&gain) {
        Ok(())
    } else {
        invalid(format!("a gain must be in 0..=2, not {gain}"))
    }
}

/// Keep one ordered chain. The instrument sits between its two groups.
fn insert_position(inserts: &[Insert], midi: bool, at: Option<u32>) -> usize {
    let split = inserts.partition_point(|i| i.midi_effect);
    let requested = at.map_or(inserts.len(), |at| at as usize);
    if midi {
        requested.min(split)
    } else {
        requested.clamp(split, inserts.len())
    }
}

fn add_effect(
    mut project: Project,
    author: &Author,
    strip: StripRef,
    plugin: &str,
    at: Option<u32>,
    midi_effect: bool,
) -> Result<(Project, Option<Created>), Refusal> {
    writable_strip(&project, author, strip)?;
    let inserts = project.inserts(strip).unwrap_or_default();
    if inserts.len() >= MAX_INSERTS {
        return invalid(format!("a chain holds at most {MAX_INSERTS} inserts"));
    }
    let at = insert_position(inserts, midi_effect, at);
    let id = InsertId(project.next_id);
    project.next_id += 1;
    let insert = Insert {
        allocation: Default::default(),
        knob_players: Default::default(),
        id,
        midi_effect,
        sidechain: None,
        plugin: plugin.to_owned(),
        params: Default::default(),
        bypass: false,
    };
    let project = edit_inserts(project, strip, |inserts| {
        inserts.insert(at, insert);
        Ok(())
    })?;
    Ok((project, Some(Created::Insert(id))))
}

/// Removing a source also edits every insert that refers to it.
pub(super) fn disconnect(
    project: &mut Project,
    author: &Author,
    source: StripRef,
) -> Result<(), Refusal> {
    let targets: Vec<_> = project
        .strips()
        .flat_map(|(strip, inserts)| {
            inserts
                .iter()
                .filter(|i| i.sidechain.is_some_and(|k| k.source == source))
                .map(move |i| (strip, i.id))
        })
        .collect();
    for (strip, id) in targets {
        writable_strip(project, author, strip)?;
        project.insert_mut(id).unwrap().sidechain = None;
    }
    Ok(())
}

fn edit_send(
    project: Project,
    author: &Author,
    track: TrackId,
    bus: BusId,
    edit: impl FnOnce(&mut Send),
) -> Result<Project, Refusal> {
    writable_track(&project, author, track)?;
    edit_track(project, track, |mut t| {
        let Some(send) = t.sends.iter_mut().find(|s| s.bus == bus) else {
            return invalid(format!("there is no send from {track} to {bus}"));
        };
        edit(send);
        Ok(t)
    })
}

/// Apply one of the mixer's commands.
pub(super) fn apply(
    mut project: Project,
    cmd: &Command,
    author: &Author,
) -> Result<(Project, Option<Created>), Refusal> {
    let mut created = None;
    match cmd {
        Command::AddInsert { strip, plugin, at } => {
            return add_effect(project, author, *strip, plugin, *at, false);
        }
        Command::AddMidiEffect { track, plugin, at } => {
            return add_effect(
                project,
                author,
                StripRef::Track { track: *track },
                plugin,
                *at,
                true,
            );
        }
        Command::RemoveInsert { insert } => {
            let (strip, at) = writable_insert(&project, author, *insert)?;
            project.modulators.retain(
                |m| !matches!(m.target, ModTarget::Param {insert: Some(i), ..} if i == *insert),
            );
            if let StripRef::Track { track } = strip {
                project = edit_track(project, track, |mut t| {
                    t.automation_lanes.retain(|lane| {
                        !matches!(lane.target, LaneTarget::Parameter {insert: Some(id), ..} if id == *insert)
                    });
                    Ok(t)
                })?;
            }
            project = edit_inserts(project, strip, |inserts| {
                inserts.remove(at);
                Ok(())
            })?;
        }
        Command::MoveInsert { insert, to } => {
            let (strip, at) = writable_insert(&project, author, *insert)?;
            project = edit_inserts(project, strip, |inserts| {
                let moved = inserts.remove(at);
                let at = insert_position(inserts, moved.midi_effect, Some(*to));
                inserts.insert(at, moved);
                Ok(())
            })?;
        }
        Command::BypassInsert { insert, bypass } => {
            let (strip, at) = writable_insert(&project, author, *insert)?;
            project = edit_inserts(project, strip, |inserts| {
                inserts[at].bypass = *bypass;
                Ok(())
            })?;
        }
        Command::SetSidechain { insert, sidechain } => {
            let (strip, at) = writable_insert(&project, author, *insert)?;
            project = edit_inserts(project, strip, |inserts| {
                inserts[at].sidechain = *sidechain;
                Ok(())
            })?;
            project.signal_layers().map_err(Refusal::Invalid)?;
        }
        Command::SetInsertParam { insert, id, value } => {
            if !value.is_finite() {
                return invalid("a parameter value must be finite");
            }
            let (strip, at) = writable_insert(&project, author, *insert)?;
            project = edit_inserts(project, strip, |inserts| {
                inserts[at].params.insert(*id, *value);
                Ok(())
            })?;
        }
        Command::AddBus { name } => {
            let id = BusId(project.next_id);
            project.next_id += 1;
            project.buses.push(Arc::new(Bus {
                id,
                allocation: Default::default(),
                name: name.clone(),
                inserts: Vec::new(),
                mix: StripMix::default(),
            }));
            created = Some(Created::Bus(id));
        }
        Command::RemoveBus { bus } => {
            if project.bus(*bus).is_none() {
                return no_bus(*bus);
            }
            // Its sends go with it, so every track sending to it must be
            // the author's to change.
            let senders: Vec<_> = project
                .tracks
                .iter()
                .filter(|t| t.sends.iter().any(|s| s.bus == *bus))
                .map(|t| t.id)
                .collect();
            for track in senders {
                writable_track(&project, author, track)?;
                project = edit_track(project, track, |mut t| {
                    t.sends.retain(|s| s.bus != *bus);
                    t.automation_lanes
                        .retain(|lane| lane.target != (LaneTarget::Send { bus: *bus }));
                    Ok(t)
                })?;
            }
            disconnect(&mut project, author, StripRef::Bus { bus: *bus })?;
            project.buses.retain(|b| b.id != *bus);
        }
        Command::RenameBus { bus, name } => {
            project = edit_bus(project, *bus, |b| {
                b.name.clone_from(name);
                Ok(())
            })?;
        }
        Command::SetBusMix {
            bus,
            gain,
            pan,
            mute,
        } => {
            project = edit_bus(project, *bus, |b| {
                let mix = StripMix {
                    gain: gain.unwrap_or(b.mix.gain),
                    pan: pan.unwrap_or(b.mix.pan),
                    mute: mute.unwrap_or(b.mix.mute),
                    solo: false,
                };
                check_gain(mix.gain)?;
                if !(-1.0..=1.0).contains(&mix.pan) {
                    return invalid("pan must be in -1..=1");
                }
                b.mix = mix;
                Ok(())
            })?;
        }
        Command::SetSend { track, bus, level } => {
            writable_track(&project, author, *track)?;
            if project.bus(*bus).is_none() {
                return no_bus(*bus);
            }
            if let Some(level) = level {
                check_gain(*level)?;
            }
            project = edit_track(project, *track, |mut t| {
                if let Some(level) = level {
                    if let Some(send) = t.sends.iter_mut().find(|s| s.bus == *bus) {
                        send.level = *level;
                    } else {
                        t.sends.push(Send::new(*bus, *level));
                    }
                    t.sends.sort_by_key(|s| s.bus);
                } else {
                    t.sends.retain(|s| s.bus != *bus);
                    t.automation_lanes
                        .retain(|lane| lane.target != (LaneTarget::Send { bus: *bus }));
                }
                Ok(t)
            })?;
            project.signal_layers().map_err(Refusal::Invalid)?;
        }
        Command::SetSendTap { track, bus, tap } => {
            project = edit_send(project, author, *track, *bus, |s| s.tap = *tap)?;
        }
        Command::SetSendLevel { track, bus, level } => {
            check_gain(*level)?;
            project = edit_send(project, author, *track, *bus, |s| s.level = *level)?;
        }
        Command::SetMasterGain { gain } => {
            check_gain(*gain)?;
            project.master.gain = *gain;
        }
        Command::SetModulator {
            track,
            target,
            modulator,
        } => {
            let owner = writable_track(&project, author, *track)?;
            // A saved attachment can outlive its device. Its owner can still remove it.
            let remove_saved = *author == Author::User
                && modulator.is_none()
                && project
                    .modulators
                    .iter()
                    .any(|m| m.track == *track && m.target == *target);
            match *target {
                ModTarget::Param { insert: None, id } => {
                    let lock = LockTarget::Param { track: *track, id };
                    if *author != Author::User && project.is_locked(lock) {
                        return Err(Refusal::Locked(lock));
                    }
                    if owner.instrument.is_none() && !remove_saved {
                        return invalid(format!("{track} has no instrument"));
                    }
                }
                ModTarget::Param {
                    insert: Some(insert),
                    ..
                } => {
                    if !remove_saved && !owner.inserts.iter().any(|i| i.id == insert) {
                        return invalid(format!("{insert} is not on {track}"));
                    }
                }
                ModTarget::Cc { .. } => {
                    if matches!(author, Author::Agent(_)) {
                        return invalid("agents address named device parameters only");
                    }
                }
            }
            project
                .modulators
                .retain(|m| m.track != *track || m.target != *target);
            if let Some(m) = modulator {
                m.check(*target)
                    .map_err(|why| Refusal::Invalid(why.into()))?;
                project.modulators.push(Modulation {
                    track: *track,
                    target: *target,
                    modulator: m.clone(),
                });
            }
        }
        Command::SetTimelineAutomation {
            track,
            target,
            points,
            enabled,
            mode,
        } => {
            let owner = writable_track(&project, author, *track)?;
            if let LaneTarget::Parameter { insert: None, id } = *target {
                let lock = LockTarget::Param { track: *track, id };
                if *author != Author::User && project.is_locked(lock) {
                    return Err(Refusal::Locked(lock));
                }
            }
            let old = owner.automation_lanes.iter().find(|l| l.target == *target);
            let mut line = match points {
                Some(points) => points.clone(),
                None => old
                    .ok_or_else(|| {
                        Refusal::Invalid("choose an existing Timeline lane or supply points".into())
                    })?
                    .points
                    .clone(),
            };
            target.check_points(&line).map_err(Refusal::Invalid)?;
            line.reverse();
            line.sort_by_key(|p| p.tick);
            line.dedup_by_key(|p| p.tick);
            let lane = TimelineLane {
                target: *target,
                enabled: enabled.unwrap_or_else(|| old.is_none_or(|l| l.enabled)),
                mode: mode.or_else(|| old.map(|l| l.mode)).unwrap_or_default(),
                points: line,
            };
            if !target.available(owner) {
                return invalid(format!("automation needs a connected target on {track}"));
            }
            project = edit_track(project, *track, |mut t| {
                t.automation_lanes.retain(|l| l.target != *target);
                if !lane.points.is_empty() {
                    t.automation_lanes.push(Arc::new(lane));
                    t.automation_lanes.sort_by_key(|l| l.target);
                }
                Ok(t)
            })?;
        }
        Command::SetAutomation {
            clip,
            target,
            points,
            allow_tail,
        } => {
            let (track, c) = project.clip(*clip).ok_or(Refusal::NoClip(*clip))?;
            if let Some(insert) = target.insert
                && !track.inserts.iter().any(|i| i.id == insert)
            {
                return invalid(format!("{insert} is not on {}", track.id));
            }
            // The longest imported clip has u32::MAX ticks, numbered from zero.
            let end = if *allow_tail { u32::MAX } else { c.len };
            if let Some(p) = points
                .iter()
                .find(|p| !p.value.is_finite() || p.tick >= end)
            {
                return invalid(format!(
                    "an automation point needs a finite value and a tick below {end}, not {} at {}",
                    p.value, p.tick
                ));
            }
            let mut points = points.clone();
            // At one tick the last point given wins.
            points.reverse();
            points.sort_by_key(|p| p.tick);
            points.dedup_by_key(|p| p.tick);
            project = edit_clip(project, author, *clip, |c| {
                let mut c = c.clone();
                c.automation.retain(|a| a.target != *target);
                if !points.is_empty() {
                    c.automation.push(Automation {
                        target: *target,
                        points,
                    });
                    c.automation.sort_by_key(|a| a.target);
                }
                Ok(c)
            })?;
        }
        _ => unreachable!("not one of the mixer's commands: {cmd:?}"),
    }
    Ok((project, created))
}

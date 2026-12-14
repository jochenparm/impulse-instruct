//! Text for agents: what others changed since they last looked
//! ([`digest_since`]) and what the project holds ([`summarize`]).  Pure.

use serde::{Deserialize, Serialize};

use super::{Author, Command, Transaction};
use crate::model::{
    BusId, InsertId, LockTarget, MarkerId, PPQ, Performance, Project, StripRef, TrackId,
};

/// One applied transaction, as the log keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogEntry {
    /// The project revision the transaction produced.
    pub rev: u64,
    pub author: Author,
    pub label: String,
    /// One line per command.
    pub lines: Vec<String>,
}

const NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

/// MIDI note number as a name, 60 = C4.
pub fn note_name(pitch: u8) -> String {
    let octave = i32::from(pitch) / 12 - 1;
    format!("{}{octave}", NAMES[usize::from(pitch % 12)])
}

/// A tick position as bar.beat.tick, counted from 1.1.0.
pub fn position(tick: u64, bar_ticks: u32) -> String {
    let bar = tick / u64::from(bar_ticks) + 1;
    let in_bar = tick % u64::from(bar_ticks);
    let beat = in_bar / u64::from(PPQ) + 1;
    format!("{bar}.{beat}.{:03}", in_bar % u64::from(PPQ))
}

/// One line saying what `cmd` did, given the project it was applied to.
pub fn describe(cmd: &Command, project: &Project) -> String {
    let clip_name = |id| {
        project
            .clip(id)
            .map(|(_, c)| format!("{id} \"{}\"", c.name))
            .unwrap_or_else(|| id.to_string())
    };
    let track_name = |id: TrackId| {
        project
            .track(id)
            .map(|t| format!("{id} \"{}\"", t.name))
            .unwrap_or_else(|| id.to_string())
    };
    let bus_name = |id: BusId| {
        project
            .bus(id)
            .map(|b| format!("{id} \"{}\"", b.name))
            .unwrap_or_else(|| id.to_string())
    };
    let marker_name = |id: MarkerId| {
        project
            .markers
            .iter()
            .find(|m| m.id == id)
            .map(|m| format!("{id} \"{}\"", m.name))
            .unwrap_or_else(|| id.to_string())
    };
    let strip_name = |strip: StripRef| match strip {
        StripRef::Track { track } => track_name(track),
        StripRef::Bus { bus } => bus_name(bus),
        StripRef::Master => "the master".to_string(),
    };
    let insert_name = |id: InsertId| match project.insert(id) {
        Some((strip, _, insert)) => format!("the {} on {}", insert.plugin, strip_name(strip)),
        None => id.to_string(),
    };
    match cmd {
        Command::UnfreezeTrack { track } => format!("unfroze {}", track_name(*track)),
        Command::CommitRender { track, replace, .. } => {
            if *replace {
                format!("bounced {} in place", track_name(*track))
            } else {
                format!("froze {}", track_name(*track))
            }
        }
        Command::AddAudioTrack { name, .. } => format!("added audio track {name:?}"),
        Command::AddAudioClip { track, name, .. } => {
            format!("added audio clip {name:?} to {}", track_name(*track))
        }
        Command::ReplaceAudio { clip, .. } => format!("replaced audio for {}", clip_name(*clip)),
        Command::RecoverAudio { .. } => "located missing audio".into(),
        Command::AddTrack { name, .. } => format!("added track \"{name}\""),
        Command::InsertTrack { name, before, .. } => {
            format!("added track \"{name}\" before {}", track_name(*before))
        }
        Command::GroupTracks { name, tracks } => {
            format!(
                "grouped {} under {name}",
                tracks
                    .iter()
                    .map(|&id| track_name(id))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        Command::SetTrackGroup { track, group } => {
            let target = group.map(track_name).unwrap_or_else(|| "the master".into());
            format!("routed {} to {target}", track_name(*track))
        }
        Command::RemoveTrack { track } => format!("removed {}", track_name(*track)),
        Command::RenameTrack { track, name } => {
            format!("renamed {} to \"{name}\"", track_name(*track))
        }
        Command::SetTrackColor { track, color } => {
            format!("set the colour of {} to {color}", track_name(*track))
        }
        Command::SetRole { track, role } => {
            format!("set the role of {} to {role:?}", track_name(*track))
        }
        Command::SetDrumMap { track, drums } if drums.is_empty() => {
            format!("removed the drum map of {}", track_name(*track))
        }
        Command::SetDrumMap { track, drums } => {
            format!(
                "named {} drum sounds on {}",
                drums.len(),
                track_name(*track)
            )
        }
        Command::SetOwner { track, owner } => match owner {
            Some(owner) => format!("gave {} to {owner}", track_name(*track)),
            None => format!("released {}", track_name(*track)),
        },
        Command::SetStyle { player, style } => match style {
            Some(style) => format!("told {player} how to play: {style}"),
            None => format!("removed the style of {player}"),
        },
        Command::SetInstrument { track, plugin } => match plugin {
            Some(plugin) => format!("gave {} the instrument {plugin}", track_name(*track)),
            None => format!("removed the instrument of {}", track_name(*track)),
        },
        Command::BypassInstrument { track, bypass, .. } => match bypass {
            true => format!("bypassed the instrument on {}", track_name(*track)),
            false => format!("restored the instrument on {}", track_name(*track)),
        },
        Command::SetParam {
            track,
            plugin,
            id,
            value,
        } => {
            format!(
                "set {plugin} parameter {id} on {} to {value}",
                track_name(*track)
            )
        }
        Command::SetMix {
            track,
            gain,
            pan,
            mute,
            solo,
        } => {
            let mut line = format!("mixed {}", track_name(*track));
            if let Some(v) = gain {
                line += &format!(", gain {v:.2}");
            }
            if let Some(v) = pan {
                line += &format!(", pan {v:.2}");
            }
            if let Some(v) = mute {
                line += if *v { ", muted" } else { ", unmuted" };
            }
            if let Some(v) = solo {
                line += if *v { ", solo on" } else { ", solo off" };
            }
            line
        }
        Command::AddInsert { strip, plugin, at } => match at {
            Some(at) => format!("added {plugin} to {} at {at}", strip_name(*strip)),
            None => format!("added {plugin} to {}", strip_name(*strip)),
        },
        Command::AddMidiEffect { track, plugin, .. } => {
            format!("added MIDI effect {plugin} to {}", track_name(*track))
        }
        Command::RemoveInsert { insert } => format!("removed {}", insert_name(*insert)),
        Command::MoveInsert { insert, to } => {
            format!("moved {} to place {to}", insert_name(*insert))
        }
        Command::BypassInsert { insert, bypass } => match bypass {
            true => format!("bypassed {}", insert_name(*insert)),
            false => format!("put {} back in", insert_name(*insert)),
        },
        Command::SetSidechain { insert, sidechain } => match sidechain {
            Some(key) => format!(
                "{} sidechain from {} to {}",
                if key.enabled { "enabled" } else { "disabled" },
                strip_name(key.source),
                insert_name(*insert)
            ),
            None => format!("disconnected the sidechain of {}", insert_name(*insert)),
        },
        Command::SetInsertParam { insert, id, value } => {
            format!("set parameter {id} of {} to {value}", insert_name(*insert))
        }
        Command::AddBus { name } => format!("added bus \"{name}\""),
        Command::RemoveBus { bus } => format!("removed {}", bus_name(*bus)),
        Command::RenameBus { bus, name } => format!("renamed {} to \"{name}\"", bus_name(*bus)),
        Command::SetBusMix {
            bus,
            gain,
            pan,
            mute,
        } => {
            let mut line = format!("mixed {}", bus_name(*bus));
            if let Some(v) = gain {
                line += &format!(", gain {v:.2}");
            }
            if let Some(v) = pan {
                line += &format!(", pan {v:.2}");
            }
            if let Some(v) = mute {
                line += if *v { ", muted" } else { ", unmuted" };
            }
            line
        }
        Command::SetSend { track, bus, level } => match level {
            Some(level) => format!(
                "sent {} to {} at {level:.2}",
                track_name(*track),
                bus_name(*bus)
            ),
            None => format!(
                "stopped sending {} to {}",
                track_name(*track),
                bus_name(*bus)
            ),
        },
        Command::SetSendTap { track, bus, tap } => format!(
            "set the send from {} to {} {} the fader",
            track_name(*track),
            bus_name(*bus),
            match tap {
                crate::model::SendTap::Pre => "before",
                crate::model::SendTap::Post => "after",
            }
        ),
        Command::SetSendLevel { track, bus, level } => format!(
            "set the send from {} to {} to {level:.2}",
            track_name(*track),
            bus_name(*bus)
        ),
        Command::SetMasterGain { gain } => format!("set the master gain to {gain:.2}"),
        Command::SetModulator {
            track,
            target,
            modulator,
        } => {
            let target = match target {
                crate::model::ModTarget::Cc { controller } => format!("CC {controller}"),
                crate::model::ModTarget::Param { insert: None, id } => {
                    format!("instrument parameter {id}")
                }
                crate::model::ModTarget::Param {
                    insert: Some(i),
                    id,
                } => format!("parameter {id} of {}", insert_name(*i)),
            };
            let action = if modulator.is_some() {
                "set"
            } else {
                "removed"
            };
            format!("{action} modulation of {target} on {}", track_name(*track))
        }
        Command::SetMidiLane {
            clip, lane, points, ..
        } => {
            if points.is_empty() {
                format!("cleared {lane} in {}", clip_name(*clip))
            } else {
                format!("set {lane} in {}", clip_name(*clip))
            }
        }
        Command::SetTimelineAutomation {
            track,
            target,
            points,
            ..
        } => {
            use crate::model::LaneTarget;
            let name = match *target {
                LaneTarget::Volume => "volume".to_owned(),
                LaneTarget::Pan => "pan".to_owned(),
                LaneTarget::Send { bus } => format!("send to {}", bus_name(bus)),
                LaneTarget::Parameter { insert, id } => format!(
                    "parameter {id} of {}",
                    insert.map_or_else(|| "the instrument".into(), insert_name)
                ),
            };
            let action = if points.as_ref().is_some_and(Vec::is_empty) {
                "removed"
            } else {
                "edited"
            };
            format!("{action} {name} automation on {}", track_name(*track))
        }
        Command::SetAutomation {
            clip,
            target,
            points,
            ..
        } => {
            let of = match target.insert {
                Some(insert) => insert_name(insert),
                None => "the instrument".to_string(),
            };
            match points.len() {
                0 => format!(
                    "removed the automation of parameter {} of {of} in {}",
                    target.id,
                    clip_name(*clip)
                ),
                n => format!(
                    "automated parameter {} of {of} in {} with {n} points",
                    target.id,
                    clip_name(*clip)
                ),
            }
        }
        Command::AddRoute { from, to, rules } => match rules.as_deref().unwrap_or_default() {
            [] => format!("routed {from} to {to}"),
            rules => format!("routed {from} to {to} through {} rules", rules.len()),
        },
        Command::RemoveRoute { route } => match project.routes.iter().find(|r| r.id == *route) {
            Some(r) => format!("removed the route from {} to {}", r.from, r.to),
            None => format!("removed {route}"),
        },
        Command::SetRoute {
            route,
            rules,
            enabled,
        } => {
            let which = match project.routes.iter().find(|r| r.id == *route) {
                Some(r) => format!("the route from {} to {}", r.from, r.to),
                None => route.to_string(),
            };
            let switch = |on: bool| if on { "on" } else { "off" };
            match (rules, enabled) {
                (Some(rules), None) => format!("gave {which} {} rules", rules.len()),
                (None, Some(on)) => format!("switched {} {which}", switch(*on)),
                (Some(rules), Some(on)) => format!(
                    "gave {which} {} rules and switched it {}",
                    rules.len(),
                    switch(*on)
                ),
                (None, None) => format!("left {which} as it was"),
            }
        }
        Command::Bind {
            from,
            track,
            target,
            ..
        } => {
            let of = match target.insert {
                Some(insert) => insert_name(insert),
                None => format!("the instrument of {}", track_name(*track)),
            };
            format!("bound {from} to parameter {} of {of}", target.id)
        }
        Command::Unbind { binding } => format!("removed {binding}"),
        Command::SetMidiOut { track, port, .. } => match port {
            Some(port) => format!("sent {} to MIDI port {port}", track_name(*track)),
            None => format!("stopped the MIDI output of {}", track_name(*track)),
        },
        Command::AddClip {
            track,
            name,
            bars,
            notes,
            ..
        } => format!(
            "added a {}-bar clip{} with {} notes to {}",
            bars.unwrap_or(1),
            name.as_ref()
                .map(|n| format!(" \"{n}\""))
                .unwrap_or_default(),
            notes.as_ref().map_or(0, Vec::len),
            track_name(*track)
        ),
        Command::AuditionTake { clip, take } => match take {
            Some(id) => format!("auditioned take {} of {}", id.0, clip_name(*clip)),
            None => format!("stopped auditioning {}", clip_name(*clip)),
        },
        Command::RecordAudioTakes { track, takes, .. } => {
            format!(
                "recorded {} audio takes on {}",
                takes.len(),
                track_name(*track)
            )
        }
        Command::RecordTakes { track, takes, .. } => {
            format!("recorded {} takes on {}", takes.len(), track_name(*track))
        }
        Command::PickTake {
            clip,
            take,
            from,
            to,
        } => format!(
            "picked take {} of {} from tick {from} to {to}",
            take.0,
            clip_name(*clip)
        ),
        Command::DeleteTake { clip, take } => {
            format!("deleted take {} of {}", take.0, clip_name(*clip))
        }
        Command::FlattenComp { clip } => format!("flattened the takes in {}", clip_name(*clip)),
        Command::RemoveClip { clip } => format!("removed {}", clip_name(*clip)),
        Command::RenameClip { clip, name } => {
            format!("renamed {} to \"{name}\"", clip_name(*clip))
        }
        Command::EditAudioClip { clip, .. } => format!("edited the audio in {}", clip_name(*clip)),
        Command::SetAudioWarp { clip, .. } => format!("adjusted warp on {}", clip_name(*clip)),
        Command::SetClipLength { clip, len } => {
            format!("set the length of {} to {len} ticks", clip_name(*clip))
        }
        Command::WriteNotes { clip, notes } => {
            format!("wrote {} notes into {}", notes.len(), clip_name(*clip))
        }
        Command::AddNotes { clip, notes } => {
            format!("added {} notes to {}", notes.len(), clip_name(*clip))
        }
        Command::RemoveNotes { clip, ids } => {
            format!("removed {} notes from {}", ids.len(), clip_name(*clip))
        }
        Command::MoveNotes {
            clip,
            ids,
            ticks,
            semitones,
        } => format!(
            "moved {} notes in {} by {ticks} ticks and {semitones} semitones",
            ids.len(),
            clip_name(*clip)
        ),
        Command::EditNotes {
            clip,
            ids,
            len,
            vel,
            prob,
            ratchet,
            cond,
        } => {
            let changes: Vec<String> = [
                len.map(|v| format!("length {v} ticks")),
                vel.map(|v| format!("velocity {v}")),
                prob.map(|v| format!("probability {v:.2}")),
                ratchet.map(|v| format!("ratchet {v}")),
                cond.map(|c| format!("condition {}:{}", c.a, c.b)),
            ]
            .into_iter()
            .flatten()
            .collect();
            format!(
                "set {} of {} notes in {}",
                if changes.is_empty() {
                    "nothing".to_string()
                } else {
                    changes.join(", ")
                },
                ids.len(),
                clip_name(*clip)
            )
        }
        Command::DuplicateClip { clip } => format!("duplicated {}", clip_name(*clip)),
        Command::Quantize {
            clip,
            ids,
            grid,
            strength,
            ends,
        } => format!(
            "quantized {} in {} to {grid} ticks at {:.0} %{}",
            which(ids),
            clip_name(*clip),
            strength * 100.0,
            if *ends { ", ends too" } else { "" }
        ),
        Command::Transpose {
            clip,
            ids,
            semitones,
        } => format!(
            "transposed {} in {} by {semitones} semitones",
            which(ids),
            clip_name(*clip)
        ),
        Command::Humanize {
            clip,
            ids,
            timing,
            velocity,
            ..
        } => format!(
            "humanized {} in {} by up to {timing} ticks and {velocity} velocity",
            which(ids),
            clip_name(*clip)
        ),
        Command::SplitClip { clip, at } => format!("split {} at tick {at}", clip_name(*clip)),
        Command::SetTempo { bpm } => format!("set the tempo to {bpm} BPM"),
        Command::SetTempoChange {
            tick,
            bpm: Some(bpm),
            ramp,
        } => {
            let ramped = ramp.unwrap_or_else(|| {
                (project.tempo_changes.iter()).any(|c| c.tick == *tick && c.ramp)
            });
            match ramped {
                true => format!("set the tempo to ramp to {bpm} BPM by tick {tick} of the song"),
                false => format!("set the tempo to {bpm} BPM from tick {tick} of the song"),
            }
        }
        Command::SetTempoChange {
            tick, bpm: None, ..
        } => {
            format!("removed the tempo change at tick {tick} of the song")
        }
        Command::SetMeter { num, den } => format!("set the time signature to {num}/{den}"),
        Command::SetMeterChange {
            bar,
            num: Some(num),
            den: Some(den),
        } => format!("set the time signature to {num}/{den} from bar {bar} of the song"),
        Command::SetMeterChange { bar, .. } => {
            format!("removed the meter change at bar {bar} of the song")
        }
        Command::SetSwing { swing } => format!("set the swing to {swing:.2}"),
        Command::SetBrief { text } if text.trim().is_empty() => "cleared the brief".into(),
        Command::SetBrief { .. } => "rewrote the brief".into(),
        Command::SetKey { key: Some(key) } => format!("set the key to {key}"),
        Command::SetKey { key: None } => "removed the key".into(),
        Command::FoldToScale { clip, ids } => {
            let which = match ids {
                Some(ids) => format!("{} notes", ids.len()),
                None => "every note".into(),
            };
            let key = project.key.map_or("the key".into(), |k| k.to_string());
            format!("folded {which} of {} into {key}", clip_name(*clip))
        }
        Command::StampChord {
            clip,
            at,
            root,
            quality,
            ..
        } => {
            let quality = format!("{quality:?}").to_lowercase();
            format!(
                "stamped a {} {quality} chord at tick {at} into {}",
                note_name(*root),
                clip_name(*clip)
            )
        }
        Command::Lock { target } => format!("locked {}", lock_name(*target)),
        Command::Unlock { target } => format!("unlocked {}", lock_name(*target)),
        Command::LaunchClip { clip } => format!("launched {}", clip_name(*clip)),
        Command::StopClip { track } => format!("stopped {}", track_name(*track)),
        Command::AddScene { name } => format!("added scene \"{name}\""),
        Command::RenameScene { scene, name } => format!("renamed scene {} to \"{name}\"", scene.0),
        Command::RemoveScene { scene } => format!("removed scene {}", scene.0),
        Command::SetSceneClip { scene, track, clip } => match clip {
            Some(id) => format!(
                "assigned {id} to {} in scene {}",
                track_name(*track),
                scene.0
            ),
            None => format!("cleared {} in scene {}", track_name(*track), scene.0),
        },
        Command::SetSong { slots, looped } => format!(
            "set the {}-slot song, loop {}",
            slots.len(),
            if *looped { "on" } else { "off" }
        ),
        Command::LaunchScene { scene } => format!("launched scene {}", scene.0),
        Command::PlaySong => "played the song chain".into(),
        Command::PlaceClip {
            clip, start, len, ..
        } => {
            format!("placed {} at {start} for {len} ticks", clip_name(*clip))
        }
        Command::RemovePlacement { track, start, .. } => {
            format!("removed the placement at {start} on {}", track_name(*track))
        }
        Command::SplitPlacement { track, start, at } => format!(
            "split the placement at {start} on {} at tick {at}",
            track_name(*track)
        ),
        Command::JoinPlacements { track, from, to } => format!(
            "joined the placements from tick {from} to tick {to} on {} into one clip",
            track_name(*track)
        ),
        Command::InsertTime { at, len } => {
            format!("inserted {len} ticks of time at tick {at} of the timeline")
        }
        Command::DeleteTime { from, len } => {
            format!("deleted {len} ticks of time from tick {from} of the timeline")
        }
        Command::AddMarker { tick, name } => format!("added marker \"{name}\" at tick {tick}"),
        Command::MoveMarker { marker, tick } => {
            format!("moved {} to tick {tick}", marker_name(*marker))
        }
        Command::RenameMarker { marker, name } => {
            format!("renamed {} to \"{name}\"", marker_name(*marker))
        }
        Command::RemoveMarker { marker } => format!("removed {}", marker_name(*marker)),
        Command::SetLoopEnabled { enabled } => if *enabled {
            "enabled the timeline loop"
        } else {
            "disabled the timeline loop"
        }
        .into(),
        Command::SetLoopRegion { region } => match region {
            Some(r) => format!("looped timeline ticks {} to {}", r.start, r.end),
            None => "turned off the timeline loop".into(),
        },
        Command::AppendSection { scene, bars } => {
            format!("appended {bars} bars of scene {}", scene.0)
        }
        Command::PlayTimeline => "played the timeline".into(),
        Command::ImportMidi { .. } => "imported a MIDI file".into(),
        Command::BackToTimeline { track } => {
            format!("returned {} to the timeline", track_name(*track))
        }
        Command::Play => "started playback".into(),
        Command::Stop => "stopped playback".into(),
        Command::Record { track } => match track {
            Some(track) => format!("armed {} for recording", track_name(*track)),
            None => "stopped recording".into(),
        },
        Command::ArmAutomation { armed, .. } => if *armed {
            "armed Timeline automation"
        } else {
            "disarmed Timeline automation"
        }
        .into(),
        Command::TouchAutomation { track, .. } => {
            format!("moved automation on {}", track_name(*track))
        }
        Command::SetRecordSettings { .. } => "set recording options".into(),
        Command::RecordTimeline { start } => if start.is_some() {
            "started recording the timeline"
        } else {
            "finished recording"
        }
        .into(),
        Command::RecordScene { scene } => match scene {
            Some(id) => format!("started recording scene {}", id.0),
            None => "finished recording".into(),
        },
        Command::ArmTrack { track, armed } => {
            let action = if *armed { "armed" } else { "disarmed" };
            format!("{action} {}", track_name(*track))
        }
        Command::SetRecordInput { track, .. } | Command::SetAudioInput { track, .. } => {
            format!("set the recording input on {}", track_name(*track))
        }
    }
}

/// The notes an edit names: some by id, or all of them.
fn which(ids: &Option<Vec<u32>>) -> String {
    match ids {
        Some(ids) => format!("{} notes", ids.len()),
        None => "every note".into(),
    }
}

fn lock_name(target: LockTarget) -> String {
    match target {
        LockTarget::Track(id) => id.to_string(),
        LockTarget::Clip(id) => id.to_string(),
        LockTarget::Param { track, id } => format!("parameter {id} on {track}"),
    }
}

/// The log entry for `tx`, applied to `before` and producing revision `rev`.
/// Each command is described against the project as the commands before it
/// left it, so a fold after a key change names the new key.
pub fn log_entry(tx: &Transaction, before: &Project, rev: u64) -> LogEntry {
    let mut project = before.clone();
    let mut lines = Vec::with_capacity(tx.cmds.len());
    for (i, cmd) in tx.cmds.iter().enumerate() {
        lines.push(describe(cmd, &project));
        if i + 1 < tx.cmds.len() {
            // What plays never changes the project, so no performance is needed.
            let session = super::Session {
                project: project.clone(),
                perf: Performance::default(),
            };
            if let Ok((next, _)) = super::apply(session, cmd, &tx.author, 0) {
                project = next.project;
            }
        }
    }
    LogEntry {
        rev,
        author: tx.author.clone(),
        label: tx.label.clone(),
        lines,
    }
}

/// What others than `viewer` changed after revision `since`, oldest first;
/// empty when nothing changed.
pub fn digest_since(log: &[LogEntry], since: u64, viewer: &Author) -> String {
    let mut out = String::new();
    for entry in log.iter().filter(|e| e.rev > since && e.author != *viewer) {
        out += &format!(
            "rev {} by {}: {} ({})\n",
            entry.rev,
            entry.author,
            entry.label,
            entry.lines.join("; ")
        );
    }
    out
}

/// The project as text: tempo, tracks and clips, what plays, and locks.
/// `focus` adds every note of that track's clips.
pub fn summarize(project: &Project, perf: &Performance, focus: Option<TrackId>) -> String {
    let t = &project.tempo;
    let bar = t.bar_ticks();
    let song = project.meter();
    let mut out = format!(
        "Tempo {} BPM, {}/{}, swing {:.2}, {}. Revision {}.\n",
        t.bpm,
        t.num,
        t.den,
        t.swing,
        if perf.playing { "playing" } else { "stopped" },
        project.rev
    );
    if !project.tempo_changes.is_empty() {
        // Each ramp starts where the point before it is.
        let mut before = (0, t.bpm);
        let changes: Vec<String> = project
            .tempo_changes
            .iter()
            .map(|c| {
                let at = song.position(u64::from(c.tick));
                let (from, bpm) = std::mem::replace(&mut before, (c.tick, c.bpm));
                if c.ramp && bpm != c.bpm {
                    let way = if c.bpm > bpm { "rising" } else { "falling" };
                    let from = song.position(u64::from(from));
                    format!(
                        "{bpm} BPM {way} to {} BPM from {from} to {at} (tick {})",
                        c.bpm, c.tick
                    )
                } else {
                    format!("{} BPM from {at} (tick {})", c.bpm, c.tick)
                }
            })
            .collect();
        out += &format!("Tempo changes in the song: {}.\n", changes.join(", "));
    }
    if !project.meter_changes.is_empty() {
        let changes: Vec<String> = (project.meter_changes.iter())
            .map(|c| format!("{}/{} from bar {}", c.num, c.den, c.bar))
            .collect();
        out += &format!("Meter changes in the song: {}.\n", changes.join(", "));
    }
    if let Some(key) = project.key {
        out += &format!("Key: {key}.\n");
    }
    if !project.markers.is_empty() {
        let markers: Vec<String> = project
            .markers
            .iter()
            .map(|m| {
                let at = position(u64::from(m.tick), bar);
                format!("{} \"{}\" at {at} (tick {})", m.id, m.name, m.tick)
            })
            .collect();
        out += &format!("Markers: {}.\n", markers.join(", "));
    }
    if !project.brief.is_empty() {
        out += &format!("Brief: {}\n", project.brief);
    }
    if project.tracks.is_empty() {
        out += "No tracks.\n";
    }
    for track in &project.tracks {
        let locked = |target| {
            if project.is_locked(target) {
                " [locked]"
            } else {
                ""
            }
        };
        out += &format!(
            "{} \"{}\" ({:?}){}{}{}{}{}{}\n",
            track.id,
            track.name,
            track.role,
            if track.is_group() {
                " [group]"
            } else if track.frozen.is_some() {
                " [frozen]"
            } else {
                ""
            },
            track
                .parent
                .map(|p| format!(", routed to {p}"))
                .unwrap_or_default(),
            locked(LockTarget::Track(track.id)),
            track
                .owner
                .as_ref()
                .map(|o| format!(", written by {o}"))
                .unwrap_or_default(),
            track
                .instrument
                .as_ref()
                .map(|i| if i.bypass {
                    format!(", instrument {} bypassed", i.plugin)
                } else {
                    format!(", plays {}", i.plugin)
                })
                .unwrap_or_default(),
            track
                .midi_out
                .as_ref()
                .map(|m| format!(", MIDI to {} channel {}", m.port, m.channel))
                .unwrap_or_default(),
        );
        if focus == Some(track.id) || track.mix != Default::default() {
            out += &format!(
                "  gain {:.2}, pan {:.2}{}{}\n",
                track.mix.gain,
                track.mix.pan,
                if track.mix.mute { ", muted" } else { "" },
                if track.mix.solo { ", solo" } else { "" }
            );
        }
        if !track.drums.is_empty() {
            let names: Vec<String> = track
                .drums
                .iter()
                .map(|d| format!("{} {}", d.pitch, d.name))
                .collect();
            out += &format!("  drum map: {}\n", names.join(", "));
        }
        let active = perf.active.get(&track.id).map(|a| a.clip);
        for clip in &track.clips {
            out += &format!(
                "  {} \"{}\": {} ticks ({:.2} bars), {} notes{}{}\n",
                clip.id,
                clip.name,
                clip.len,
                f64::from(clip.len) / f64::from(bar),
                clip.notes.len(),
                if active == Some(clip.id) {
                    " [playing]"
                } else {
                    ""
                },
                locked(LockTarget::Clip(clip.id)),
            );
            if let Some(comp) = &clip.comp {
                let ids: Vec<_> = comp.takes.iter().map(|t| t.id.0.to_string()).collect();
                out += &format!("    takes {} (newest last)\n", ids.join(", "));
                if focus == Some(track.id) {
                    for range in comp.ranges(clip.len) {
                        out += &format!(
                            "    take {} at ticks {}..{}\n",
                            range.take.0, range.from, range.to
                        );
                    }
                }
            }
            if focus == Some(track.id) {
                for n in clip.notes.iter() {
                    let mut extras = String::new();
                    if n.prob < 1.0 {
                        extras += &format!(" prob {:.2}", n.prob);
                    }
                    if n.ratchet > 1 {
                        extras += &format!(" ratchet {}", n.ratchet);
                    }
                    if n.cond.b > 1 {
                        extras += &format!(" cond {}:{}", n.cond.a, n.cond.b);
                    }
                    out += &format!(
                        "    note {} at {} {} len {} vel {}{extras}\n",
                        n.id,
                        position(u64::from(n.start), bar),
                        note_name(n.pitch),
                        n.len,
                        n.vel
                    );
                }
            }
        }
    }
    out
}

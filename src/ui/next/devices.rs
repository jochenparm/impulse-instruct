//! The device chain in signal order, with the modulators on each device
//! and the transaction for each gesture.
//!
//! A drop lands before the device at its position. MIDI effects precede
//! the instrument and audio effects follow it. The model stores inserts
//! together, without counting the instrument itself.

use std::sync::Arc;

use crossbeam_channel::Receiver;
use km_ipc::wire::ParamInfo;

use crate::agent::profile::{Profile, worth};
use crate::command::{At, Author, Command, Refusal, Transaction};
use crate::conductor::{Done, Handle};
use crate::engine::registry::Registry;
use crate::engine::supervisor::SlotKey;
use crate::model::{InsertId, MAX_INSERTS, ModTarget, Modulator, Project, StripRef, TrackId};

/// How many parameters a device shows before it is opened up.
pub const FIRST: usize = 8;

/// Where a device sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Instrument(TrackId),
    Insert(InsertId),
}

impl Place {
    /// The plugin's slot in the engine, for its own window.
    pub fn slot(self) -> SlotKey {
        match self {
            Place::Instrument(track) => SlotKey::Instrument { track },
            Place::Insert(insert) => SlotKey::Insert { insert },
        }
    }
}

/// One device of a chain.
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub place: Place,
    /// A key from the plugin registry.
    pub plugin: String,
    /// The plugin's name, or its key when it is not installed here.
    pub name: String,
    pub installed: bool,
    pub has_editor: bool,
    /// The device remains loaded while it is out of the signal path.
    pub bypass: bool,
    /// The modulators on its parameters, by parameter id.
    pub modulators: Vec<(u32, Modulator)>,
}

/// The chain of `strip` in the same order the audio engine runs it.
pub fn chain(project: &Project, strip: StripRef, registry: &Registry) -> Vec<Device> {
    let track = match strip {
        StripRef::Track { track } => project.track(track),
        StripRef::Bus { .. } | StripRef::Master => None,
    };
    let device = |place: Place, plugin: &str, bypass: bool| {
        let entry = registry.get(plugin);
        let insert = match place {
            Place::Instrument(_) => None,
            Place::Insert(insert) => Some(insert),
        };
        // Modulators belong to a track: a bus's devices have none.
        let modulators = track.map_or_else(Vec::new, |track| {
            let on = project.modulators.iter().filter(|m| m.track == track.id);
            on.filter_map(|m| match m.target {
                ModTarget::Param { insert: at, id } if at == insert => {
                    Some((id, m.modulator.clone()))
                }
                _ => None,
            })
            .collect()
        });
        Device {
            place,
            plugin: plugin.into(),
            name: entry
                .as_ref()
                .map_or_else(|| plugin.into(), |e| e.desc.name.clone()),
            installed: entry.is_some(),
            has_editor: entry.is_some_and(|e| e.desc.has_editor),
            bypass,
            modulators,
        }
    };
    let instrument = track.and_then(|t| {
        let instrument = t.instrument.as_ref()?;
        Some(device(
            Place::Instrument(t.id),
            &instrument.plugin,
            instrument.bypass,
        ))
    });
    let inserts = project.inserts(strip).unwrap_or_default();
    let split = inserts.partition_point(|i| i.midi_effect);
    let mut result = Vec::with_capacity(inserts.len() + usize::from(instrument.is_some()));
    for (index, insert) in inserts.iter().enumerate() {
        let mut d = device(Place::Insert(insert.id), &insert.plugin, insert.bypass);
        if index < split {
            d.name = format!("MIDI · {}", d.name);
        }
        result.push(d);
    }
    if let Some(instrument) = instrument {
        result.insert(split, instrument);
    }
    result
}

/// A gesture's commands, under the label the history shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Gesture {
    pub label: String,
    pub cmds: Vec<Command>,
}

impl Gesture {
    fn one(label: String, cmd: Command) -> Option<Gesture> {
        Some(Gesture {
            label,
            cmds: vec![cmd],
        })
    }

    /// The user's transaction, applied now.
    pub fn transaction(self) -> Transaction {
        Transaction {
            author: Author::User,
            label: self.label,
            at: At::Now,
            cmds: self.cmds,
        }
    }
}

fn plugin_name(registry: &Registry, plugin: &str) -> String {
    registry
        .get(plugin)
        .map_or_else(|| plugin.into(), |entry| entry.desc.name)
}

/// The insert gap (in the strip's inserts) before chain position `at`.
fn insert_gap(project: &Project, strip: StripRef, at: usize, midi: bool) -> Option<usize> {
    let inserts = project.inserts(strip)?;
    let split = inserts.partition_point(|i| i.midi_effect);
    if midi {
        return Some(at.min(split));
    }
    let instrument = match strip {
        StripRef::Track { track } => project.track(track).is_some_and(|t| t.instrument.is_some()),
        StripRef::Bus { .. } | StripRef::Master => false,
    };
    Some(
        at.saturating_sub(usize::from(instrument))
            .clamp(split, inserts.len()),
    )
}

/// MIDI effects need a track. The shared insert limit and position within
/// each group are enforced again when the command reaches the conductor.
pub(crate) fn add_effect(
    strip: StripRef,
    plugin: &str,
    midi: bool,
    at: Option<u32>,
) -> Option<Command> {
    let plugin = plugin.to_owned();
    if midi {
        let StripRef::Track { track } = strip else {
            return None;
        };
        Some(Command::AddMidiEffect { track, plugin, at })
    } else {
        Some(Command::AddInsert { strip, plugin, at })
    }
}

/// A plugin from the browser dropped into the chain of `strip` before
/// position `at`.  An instrument goes in place of a track's instrument
/// (it has one place); an effect goes in among the inserts.  `None` where
/// it cannot go: an instrument on a bus or the master, an effect into a
/// full chain, a plugin not installed here.
pub fn drop_plugin(
    project: &Project,
    registry: &Registry,
    strip: StripRef,
    plugin: &str,
    at: usize,
) -> Option<Gesture> {
    let entry = registry.get(plugin)?;
    if let StripRef::Track { track } = strip
        && project.track(track)?.is_group()
        && (entry.desc.is_instrument || entry.desc.is_midi_effect)
    {
        return None;
    }
    let name = entry.desc.name.clone();
    if entry.desc.is_instrument {
        let StripRef::Track { track } = strip else {
            return None;
        };
        let has = project.track(track)?.instrument.is_some();
        let label = match has {
            true => format!("Replace the instrument with {name}"),
            false => format!("Play with {name}"),
        };
        let plugin = Some(plugin.into());
        return Gesture::one(label, Command::SetInstrument { track, plugin });
    }
    let inserts = project.inserts(strip)?;
    if inserts.len() >= MAX_INSERTS {
        return None;
    }
    let midi = entry.desc.is_midi_effect;
    let gap = insert_gap(project, strip, at, midi)?;
    let add = add_effect(strip, plugin, midi, Some(gap as u32))?;
    Gesture::one(format!("Add {name}"), add)
}

/// A plugin from the browser dropped onto a track (in Scenes or the
/// Timeline): an instrument plays it, an effect goes at the end of its
/// chain.
pub fn drop_on_track(
    project: &Project,
    registry: &Registry,
    track: TrackId,
    plugin: &str,
) -> Option<Gesture> {
    let strip = StripRef::Track { track };
    let end = chain(project, strip, registry).len();
    drop_plugin(project, registry, strip, plugin, end)
}

/// Create a track in the painted gap and load its device in one Undo step.
/// The caller passes the frame's project and epoch together. A gap of zero
/// precedes the first track and a gap of `tracks.len()` appends.
pub(crate) fn drop_between_tracks(
    handle: &Handle,
    epoch: u64,
    project: &Project,
    registry: &Registry,
    gap: usize,
    plugin: &str,
) -> Option<Receiver<Result<Done, Refusal>>> {
    if gap > project.tracks.len() {
        return None;
    }
    let desc = registry.get(plugin)?.desc;
    let name = desc.name;
    let label = format!("New track with {name}");
    let create = match project.tracks.get(gap) {
        Some(right) => Command::InsertTrack {
            name,
            role: None,
            before: right.id,
        },
        None => Command::AddTrack { name, role: None },
    };
    let track = TrackId(project.next_id);
    let assign = if desc.is_instrument {
        Command::SetInstrument {
            track,
            plugin: Some(plugin.to_owned()),
        }
    } else {
        add_effect(StripRef::Track { track }, plugin, desc.is_midi_effect, None)?
    };
    let tx = Gesture {
        label,
        cmds: vec![create, assign],
    }
    .transaction();
    // Both sides identify a gap. Preserve it across renames, but refuse
    // even a same-named replacement with a recycled ID after Undo.
    let positions = [gap.checked_sub(1), Some(gap)];
    let neighbors = positions.map(|i| i.and_then(|i| project.tracks.get(i)).cloned());
    Some(handle.submit_checked(
        epoch,
        tx,
        "The track gap changed. Drop the plugin again.",
        move |current| {
            current.next_id == track.0
                && positions.iter().zip(&neighbors).all(|(at, painted)| {
                    match (at.and_then(|i| current.tracks.get(i)), painted) {
                        (Some(now), Some(then)) => {
                            now.id == then.id && Arc::ptr_eq(&now.allocation, &then.allocation)
                        }
                        (None, None) => true,
                        _ => false,
                    }
                })
        },
    ))
}

/// An insert dragged to position `at` of its own chain.  `None` when it
/// would stay where it is, or `at` is in another chain (a move between
/// strips would leave the plugin's sound behind).
pub fn move_insert(
    project: &Project,
    registry: &Registry,
    strip: StripRef,
    insert: InsertId,
    at: usize,
) -> Option<Gesture> {
    let inserts = project.inserts(strip)?;
    let from = inserts.iter().position(|i| i.id == insert)?;
    let gap = insert_gap(project, strip, at, inserts[from].midi_effect)?;
    // The commands count positions after the insert has left its own.
    let to = if gap > from { gap - 1 } else { gap };
    if to == from {
        return None;
    }
    let name = plugin_name(registry, &inserts[from].plugin);
    let to = to as u32;
    Gesture::one(format!("Move {name}"), Command::MoveInsert { insert, to })
}

/// The device taken out of its chain.
pub fn remove(project: &Project, registry: &Registry, device: &Device) -> Option<Gesture> {
    let name = plugin_name(registry, &device.plugin);
    let cmd = match device.place {
        Place::Instrument(track) => {
            project.track(track)?;
            Command::SetInstrument {
                track,
                plugin: None,
            }
        }
        Place::Insert(insert) => Command::RemoveInsert { insert },
    };
    Gesture::one(format!("Remove {name}"), cmd)
}

/// Switch the device without disturbing its installed instance.
pub fn bypass(registry: &Registry, device: &Device) -> Option<Gesture> {
    let name = plugin_name(registry, &device.plugin);
    let (label, bypass) = match device.bypass {
        false => (format!("Bypass {name}"), true),
        true => (format!("Use {name} again"), false),
    };
    let command = match device.place {
        Place::Instrument(track) => Command::BypassInstrument {
            track,
            plugin: device.plugin.clone(),
            bypass,
        },
        Place::Insert(insert) => Command::BypassInsert { insert, bypass },
    };
    Gesture::one(label, command)
}

/// A new modulation starts around the parameter's current audible value.
pub fn parameter_range(param: &ParamInfo, current: f64) -> Modulator {
    let quarter = (param.max - param.min) / 4.0;
    Modulator {
        min: (current - quarter).max(param.min),
        max: (current + quarter).min(param.max),
        ..Modulator::default()
    }
}

/// Changing or removing one attachment is a single history entry.
pub fn modulation(
    track: TrackId,
    target: ModTarget,
    name: &str,
    value: Option<Modulator>,
) -> Gesture {
    let label = if value.is_some() {
        format!("Modulate {name}")
    } else {
        format!("Stop modulating {name}")
    };
    Gesture {
        label,
        cmds: vec![Command::SetModulator {
            track,
            target,
            modulator: value,
        }],
    }
}

/// The parameters a device shows first, at most [`FIRST`]: one from each
/// group of its profile in turn, so that every role is in reach, and the
/// first named ones when there is no profile.  Only parameters the plugin
/// reports (`params`) are shown.
pub fn first_params(profile: Option<&Profile>, params: &[ParamInfo]) -> Vec<u32> {
    let reported = |id: u32| params.iter().any(|p| p.id == id);
    let Some(profile) = profile.filter(|p| !p.groups.is_empty()) else {
        return worth(params).iter().map(|p| p.id).take(FIRST).collect();
    };
    let deepest = profile.groups.iter().map(|g| g.params.len()).max();
    let mut first = Vec::with_capacity(FIRST);
    for row in 0..deepest.unwrap_or(0) {
        for group in &profile.groups {
            let Some(entry) = group.params.get(row) else {
                continue;
            };
            if first.len() < FIRST && reported(entry.id) && !first.contains(&entry.id) {
                first.push(entry.id);
            }
        }
    }
    first
}

/// The left half of a card is the gap before it; the right half is the gap after it.
pub fn drop_gap(index: usize, pointer_x: f32, center_x: f32) -> usize {
    index + usize::from(pointer_x >= center_x)
}

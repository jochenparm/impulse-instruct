//! A project file: one JSON document that holds the project, what was
//! launched in it and every plugin's state.  Everything here is pure.

use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};

use crate::command::check::check;
use crate::engine::supervisor::{Seed, SlotKey};
use crate::model::{Performance, Project};

/// The version of the file's layout.  A newer one is refused, not guessed at.
pub const FORMAT: u32 = 2;
const MIDI_FORMAT: u32 = 1;
/// A project file's extension.
pub const EXTENSION: &str = "kmproj";
/// The longest name a project may have, in characters.
pub const NAME_MAX: usize = 64;

/// What a project file holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Content {
    /// The project, at revision 0: a file does not say how often it changed.
    pub project: Project,
    /// The launched clips, and nothing else of what played.
    pub perf: Performance,
    /// Each plugin's state: its slot, the plugin's key and the bytes.
    pub states: Vec<Seed>,
}

impl Content {
    /// A session and its plugin states, as a file keeps them.
    pub fn of(project: &Project, perf: &Performance, states: Vec<Seed>) -> Content {
        let mut active = perf.active.clone();
        active.values_mut().for_each(|launched| launched.launch = 0);
        let perf = Performance {
            active,
            ..Performance::default()
        };
        let project = Project {
            rev: 0,
            ..project.clone()
        };
        Content {
            project,
            perf,
            states,
        }
    }
}

/// The document itself.  `name` and `unsaved` are the autosave's: which
/// project it is, and whether it holds more than that project's own file.
#[derive(Serialize, Deserialize)]
struct Document {
    format: u32,
    /// The version that wrote the file; nothing depends on it.
    #[serde(default)]
    app: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    unsaved: bool,
    /// The autosave's: a fingerprint of the named file as it was when the
    /// session last read or wrote it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    baseline: Option<u64>,
    project: Project,
    #[serde(default)]
    performance: Performance,
    #[serde(default)]
    states: Vec<State>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    media: super::media::Archive,
}

#[derive(Serialize, Deserialize)]
struct State {
    slot: SlotKey,
    plugin: String,
    /// The plugin's own bytes, base64.
    state: String,
}

/// A file read back: its content, and what an autosave says about it.
#[derive(Debug, PartialEq)]
pub struct Read {
    pub content: Content,
    pub(super) media: super::media::Sources,
    pub name: Option<String>,
    pub unsaved: bool,
    /// The named file's fingerprint when the session last read or wrote it.
    pub baseline: Option<u64>,
}

/// What an autosave says besides its content: the project it is of, whether
/// it holds more than that project's file, and that file's fingerprint.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Of<'a> {
    pub name: Option<&'a str>,
    pub unsaved: bool,
    pub baseline: Option<u64>,
}

/// The bytes of a project file.  They are read back before they are
/// returned, so that nothing is ever written that would not open again.
pub fn encode(content: &Content, name: Option<&str>, unsaved: bool) -> Result<Vec<u8>, String> {
    let of = Of {
        name,
        unsaved,
        baseline: None,
    };
    encode_of(content, of)
}

/// [`encode`] for an autosave that also keeps its named file's fingerprint.
pub fn encode_of(content: &Content, of: Of<'_>) -> Result<Vec<u8>, String> {
    encode_with(content, of, Default::default())
}

pub(super) fn portable(content: &Content, root: &std::path::Path) -> Result<Vec<u8>, String> {
    encode_with(
        content,
        Of::default(),
        super::media::pack(root, &content.project)?,
    )
}

fn encode_with(
    content: &Content,
    of: Of<'_>,
    media: super::media::Archive,
) -> Result<Vec<u8>, String> {
    let document = Document {
        format: if content.project.has_audio() {
            FORMAT
        } else {
            MIDI_FORMAT
        },
        media,
        app: env!("CARGO_PKG_VERSION").into(),
        name: of.name.map(str::to_owned),
        unsaved: of.unsaved,
        baseline: of.baseline,
        project: content.project.clone(),
        performance: content.perf.clone(),
        states: content
            .states
            .iter()
            .map(|(slot, plugin, state)| State {
                slot: *slot,
                plugin: plugin.clone(),
                state: STANDARD.encode(state),
            })
            .collect(),
    };
    let bytes = serde_json::to_vec(&document).map_err(|e| format!("it cannot be written: {e}"))?;
    match decode(&bytes) {
        Ok(read) if read.content == *content => Ok(bytes),
        Ok(_) => Err("it would not read back as it is".into()),
        Err(why) => Err(format!("it would not read back: {why}")),
    }
}

/// Read a project file and hold it to the rules of [`check`].
pub fn decode(bytes: &[u8]) -> Result<Read, String> {
    #[derive(Deserialize)]
    struct Format {
        format: u32,
    }
    let Format { format } =
        serde_json::from_slice(bytes).map_err(|e| format!("this is not a project file: {e}"))?;
    if format > FORMAT {
        return Err(format!(
            "it was written by a newer Kapellmeister (format {format}, this one reads {FORMAT})"
        ));
    }
    let document: Document =
        serde_json::from_slice(bytes).map_err(|e| format!("this is not a project file: {e}"))?;
    check(&document.project)?;
    let states = document
        .states
        .into_iter()
        .map(
            |State {
                 slot,
                 plugin,
                 state,
             }| {
                let state = STANDARD
                    .decode(state)
                    .map_err(|e| format!("the state of {plugin} is damaged: {e}"))?;
                Ok((slot, plugin, state))
            },
        )
        .collect::<Result<Vec<Seed>, String>>()?;
    Ok(Read {
        media: super::media::Sources::unpack(&document.project, document.media)?,
        content: Content::of(&document.project, &document.performance, states),
        name: document.name.filter(|name| valid_name(name).is_ok()),
        unsaved: document.unsaved,
        baseline: document.baseline,
    })
}

/// Whether a project may be called `name`.  The name is the file's name,
/// so it holds nothing that could lead out of the projects folder, and
/// two names never mean one file.
pub fn valid_name(name: &str) -> Result<(), String> {
    let ok = |c: char| c.is_alphanumeric() || " -_.()'".contains(c);
    let edge = |c: Option<char>| c.is_some_and(|c| c != ' ' && c != '.');
    if name.chars().count() > NAME_MAX
        || !name.chars().all(ok)
        || !edge(name.chars().next())
        || !edge(name.chars().last())
    {
        return Err(format!(
            "a project's name has 1 to {NAME_MAX} letters, digits, spaces or - _ . ( ) ', \
             and neither starts nor ends with a space or a dot: not \"{name}\""
        ));
    }
    Ok(())
}

/// The plugin each slot of `project` names.
pub fn slots(project: &Project) -> BTreeMap<SlotKey, &str> {
    let instruments = project.tracks.iter().filter_map(|t| {
        let plugin = t.instrument.as_ref()?.plugin.as_str();
        Some((SlotKey::Instrument { track: t.id }, plugin))
    });
    let chains = project
        .tracks
        .iter()
        .map(|t| &t.inserts)
        .chain(project.buses.iter().map(|b| &b.inserts))
        .chain([&project.master.inserts]);
    let inserts = chains
        .flatten()
        .map(|i| (SlotKey::Insert { insert: i.id }, i.plugin.as_str()));
    instruments.chain(inserts).collect()
}

/// Of `states`, those of a plugin that `project` still names in that slot.
pub fn kept(project: &Project, states: &[Seed]) -> Vec<Seed> {
    let slots = slots(project);
    states
        .iter()
        .filter(|(slot, plugin, _)| slots.get(slot) == Some(&plugin.as_str()))
        .cloned()
        .collect()
}

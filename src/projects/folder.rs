//! A project as a folder of diffable files, ready for a git journal.
//! Everything here is pure: [`files`] turns a [`Content`] into relative
//! paths and bytes, and [`read`] turns those files back into a checked
//! [`Content`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::file::{Content, kept, slots};
use crate::command::check::check;
use crate::engine::supervisor::{Seed, SlotKey};
use crate::model::routing::{Binding, Route};
use crate::model::{
    Automation, Bus, Clip, ClipId, DrumName, Insert, InsertId, Instrument, LockTarget, LoopRegion,
    Marker, Master, MidiFile, MidiOut, Modulation, Performance, Placement, Project, Role, Scene,
    Send, Song, StripMix, Tempo, TempoChange, Track, TrackId, TrackKind,
};

/// The version of the folder's layout.  A newer one is refused, not guessed at.
pub const FORMAT: u32 = 3;
const MIDI_FORMAT: u32 = 2;

const META_FILE: &str = "kapellmeister.json";
const PROJECT_FILE: &str = "project.json";
const SCENES_FILE: &str = "scenes.json";
const BRIEF_FILE: &str = "brief.md";
const PERF_FILE: &str = "local/performance.json";

/// Relative paths and file bytes of a project folder.
pub type Files = BTreeMap<String, Vec<u8>>;

/// Whether `path` belongs to the uncommitted local folder (`local/`).
pub fn is_local(path: &str) -> bool {
    path == "local" || path.starts_with("local/")
}

#[derive(Serialize, Deserialize)]
struct MetaDoc {
    format: u32,
    #[serde(default)]
    app: String,
}

/// `project.json`.  What it always holds is required: a folder without it
/// is refused, not filled in.
#[derive(Serialize, Deserialize)]
struct ProjectDoc {
    tempo: Tempo,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    locks: BTreeSet<LockTarget>,
    song: Song,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    loop_region: Option<LoopRegion>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    loop_disabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    markers: Vec<Marker>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    midi_files: Vec<Arc<MidiFile>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    buses: Vec<Arc<Bus>>,
    master: Master,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    styles: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    routes: Vec<Route>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    bindings: Vec<Binding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    modulators: Vec<Modulation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tempo_changes: Vec<TempoChange>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    meter_changes: Vec<crate::model::MeterChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key: Option<crate::model::Key>,
    /// The tracks in the project's order (their folders are by id).
    tracks: Vec<TrackId>,
    next_id: u32,
}

#[derive(Serialize, Deserialize)]
struct TrackDoc {
    id: TrackId,
    #[serde(default)]
    kind: TrackKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    frozen: Option<Arc<crate::model::Frozen>>,
    #[serde(default)]
    parent: Option<TrackId>,
    name: String,
    #[serde(
        default = "crate::model::track_color::missing",
        deserialize_with = "crate::model::track_color::read"
    )]
    color: u8,
    role: Role,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    instrument: Option<Instrument>,
    #[serde(default)]
    instrument_step: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    midi_out: Option<MidiOut>,
    #[serde(default)]
    mix: StripMix,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    inserts: Vec<Insert>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sends: Vec<Send>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    timeline: Vec<Placement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    automation_lanes: Vec<Arc<crate::model::TimelineLane>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    drums: Vec<DrumName>,
    /// The clips in the track's order (their files are by id).
    clips: Vec<ClipId>,
}

#[derive(Serialize, Deserialize)]
struct ClipDoc {
    id: ClipId,
    name: String,
    len: u32,
    next_note: u32,
    #[serde(default)]
    notes: Vec<crate::model::Note>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    automation: Vec<Automation>,
    #[serde(default)]
    midi: Vec<crate::model::MidiEvent>,
    #[serde(default)]
    comp: Option<Arc<crate::model::Comp>>,
    #[serde(default)]
    audio: Option<Arc<crate::model::AudioClip>>,
}

/// Format a list of JSON items with one record per line at `indent` spaces.
fn push_array<T: Serialize>(out: &mut String, items: &[T], indent: usize) -> Result<(), String> {
    if items.is_empty() {
        out.push_str("[]");
        return Ok(());
    }
    out.push_str("[\n");
    for (i, item) in items.iter().enumerate() {
        let line =
            serde_json::to_string(item).map_err(|e| format!("cannot serialize item: {e}"))?;
        let _ = write!(out, "{:indent$}{line}", "");
        if i + 1 < items.len() {
            out.push(',');
        }
        out.push('\n');
    }
    let _ = write!(out, "{:width$}]", "", width = indent.saturating_sub(2));
    Ok(())
}

/// Format a map of JSON entries with one `"key": value` per line.
fn push_map<V: Serialize>(
    out: &mut String,
    entries: &BTreeMap<String, V>,
    indent: usize,
) -> Result<(), String> {
    if entries.is_empty() {
        out.push_str("{}");
        return Ok(());
    }
    out.push_str("{\n");
    for (i, (k, v)) in entries.iter().enumerate() {
        let key = serde_json::to_string(k).map_err(|e| format!("cannot serialize key: {e}"))?;
        let val = serde_json::to_string(v).map_err(|e| format!("cannot serialize value: {e}"))?;
        let _ = write!(out, "{:indent$}{key}: {val}", "");
        if i + 1 < entries.len() {
            out.push(',');
        }
        out.push('\n');
    }
    let _ = write!(out, "{:width$}}}", "", width = indent.saturating_sub(2));
    Ok(())
}

fn push_field<T: Serialize>(
    out: &mut String,
    first: &mut bool,
    name: &str,
    value: &T,
) -> Result<(), String> {
    let json = serde_json::to_string(value).map_err(|e| format!("cannot serialize {name}: {e}"))?;
    if !*first {
        out.push_str(",\n");
    }
    *first = false;
    let _ = write!(out, "  \"{name}\": {json}");
    Ok(())
}

fn push_array_field<T: Serialize>(
    out: &mut String,
    first: &mut bool,
    name: &str,
    items: &[T],
) -> Result<(), String> {
    if !*first {
        out.push_str(",\n");
    }
    *first = false;
    let _ = write!(out, "  \"{name}\": ");
    push_array(out, items, 4)
}

fn format_project(project: &Project) -> Result<Vec<u8>, String> {
    let mut out = String::from("{\n");
    let mut first = true;
    push_field(&mut out, &mut first, "tempo", &project.tempo)?;
    if !project.locks.is_empty() {
        let locks: Vec<&LockTarget> = project.locks.iter().collect();
        push_array_field(&mut out, &mut first, "locks", &locks)?;
    }
    out.push_str(",\n  \"song\": {\n    \"slots\": ");
    push_array(&mut out, &project.song.slots, 6)?;
    let _ = write!(out, ",\n    \"looped\": {}\n  }}", project.song.looped);
    if project.loop_disabled {
        push_field(&mut out, &mut first, "loop_disabled", &true)?;
    }
    if let Some(region) = &project.loop_region {
        push_field(&mut out, &mut first, "loop_region", region)?;
    }
    if !project.markers.is_empty() {
        push_array_field(&mut out, &mut first, "markers", &project.markers)?;
    }
    if !project.midi_files.is_empty() {
        push_array_field(&mut out, &mut first, "midi_files", &project.midi_files)?;
    }
    if !project.buses.is_empty() {
        push_array_field(&mut out, &mut first, "buses", &project.buses)?;
    }
    out.push_str(",\n  \"master\": {\n    \"inserts\": ");
    push_array(&mut out, &project.master.inserts, 6)?;
    let gain = serde_json::to_string(&project.master.gain)
        .map_err(|e| format!("cannot serialize master gain: {e}"))?;
    let _ = write!(out, ",\n    \"gain\": {gain}\n  }}");
    if !project.styles.is_empty() {
        out.push_str(",\n  \"styles\": ");
        push_map(&mut out, &project.styles, 4)?;
    }
    if !project.routes.is_empty() {
        push_array_field(&mut out, &mut first, "routes", &project.routes)?;
    }
    if !project.bindings.is_empty() {
        push_array_field(&mut out, &mut first, "bindings", &project.bindings)?;
    }
    if !project.modulators.is_empty() {
        push_array_field(&mut out, &mut first, "modulators", &project.modulators)?;
    }
    if !project.tempo_changes.is_empty() {
        push_array_field(
            &mut out,
            &mut first,
            "tempo_changes",
            &project.tempo_changes,
        )?;
    }
    if !project.meter_changes.is_empty() {
        push_array_field(
            &mut out,
            &mut first,
            "meter_changes",
            &project.meter_changes,
        )?;
    }
    if let Some(key) = &project.key {
        push_field(&mut out, &mut first, "key", key)?;
    }
    let order: Vec<TrackId> = project.tracks.iter().map(|t| t.id).collect();
    push_field(&mut out, &mut first, "tracks", &order)?;
    push_field(&mut out, &mut first, "next_id", &project.next_id)?;
    out.push_str("\n}\n");
    Ok(out.into_bytes())
}

fn format_scenes(scenes: &[Arc<Scene>]) -> Result<Vec<u8>, String> {
    let mut out = String::new();
    push_array(&mut out, scenes, 2)?;
    out.push('\n');
    Ok(out.into_bytes())
}

fn format_track(track: &Track) -> Result<Vec<u8>, String> {
    let mut out = String::from("{\n");
    let mut first = true;
    push_field(&mut out, &mut first, "id", &track.id)?;
    if track.kind != TrackKind::Midi {
        push_field(&mut out, &mut first, "kind", &track.kind)?;
    }
    if let Some(render) = &track.frozen {
        push_field(&mut out, &mut first, "frozen", render)?;
    }
    if let Some(parent) = track.parent {
        push_field(&mut out, &mut first, "parent", &parent)?;
    }
    push_field(&mut out, &mut first, "name", &track.name)?;
    push_field(&mut out, &mut first, "color", &track.color)?;
    push_field(&mut out, &mut first, "role", &track.role)?;
    if let Some(owner) = &track.owner {
        push_field(&mut out, &mut first, "owner", owner)?;
    }
    if let Some(instrument) = &track.instrument {
        push_field(&mut out, &mut first, "instrument", instrument)?;
        if let Some(step) = instrument.installed_at {
            push_field(&mut out, &mut first, "instrument_step", &step)?;
        }
    }
    if let Some(midi_out) = &track.midi_out {
        push_field(&mut out, &mut first, "midi_out", midi_out)?;
    }
    push_field(&mut out, &mut first, "mix", &track.mix)?;
    if !track.inserts.is_empty() {
        push_array_field(&mut out, &mut first, "inserts", &track.inserts)?;
    }
    if !track.sends.is_empty() {
        push_array_field(&mut out, &mut first, "sends", &track.sends)?;
    }
    if !track.timeline.is_empty() {
        push_array_field(&mut out, &mut first, "timeline", &track.timeline)?;
    }
    if !track.automation_lanes.is_empty() {
        push_array_field(
            &mut out,
            &mut first,
            "automation_lanes",
            &track.automation_lanes,
        )?;
    }
    if !track.drums.is_empty() {
        push_array_field(&mut out, &mut first, "drums", &track.drums)?;
    }
    let order: Vec<ClipId> = track.clips.iter().map(|c| c.id).collect();
    push_field(&mut out, &mut first, "clips", &order)?;
    out.push_str("\n}\n");
    Ok(out.into_bytes())
}

fn format_automation(out: &mut String, lanes: &[Automation]) -> Result<(), String> {
    out.push_str("[\n");
    for (i, lane) in lanes.iter().enumerate() {
        let target = serde_json::to_string(&lane.target)
            .map_err(|e| format!("cannot serialize automation target: {e}"))?;
        let _ = writeln!(out, "    {{\"target\":{target},\"points\":[");
        for (j, point) in lane.points.iter().enumerate() {
            let p = serde_json::to_string(point)
                .map_err(|e| format!("cannot serialize automation point: {e}"))?;
            let comma = if j + 1 < lane.points.len() { "," } else { "" };
            let _ = writeln!(out, "      {p}{comma}");
        }
        let comma = if i + 1 < lanes.len() { "," } else { "" };
        let _ = writeln!(out, "    ]}}{comma}");
    }
    out.push_str("  ]");
    Ok(())
}

fn format_clip(clip: &Clip) -> Result<Vec<u8>, String> {
    let mut out = String::from("{\n");
    let mut first = true;
    push_field(&mut out, &mut first, "id", &clip.id)?;
    push_field(&mut out, &mut first, "name", &clip.name)?;
    push_field(&mut out, &mut first, "len", &clip.len)?;
    push_field(&mut out, &mut first, "next_note", &clip.next_note)?;
    push_array_field(&mut out, &mut first, "notes", &clip.notes)?;
    if !clip.midi.is_empty() {
        push_array_field(&mut out, &mut first, "midi", &clip.midi)?;
    }
    if let Some(audio) = &clip.audio {
        push_field(&mut out, &mut first, "audio", audio)?;
    }
    if let Some(comp) = &clip.comp {
        push_field(&mut out, &mut first, "comp", comp)?;
    }
    if !clip.automation.is_empty() {
        out.push_str(",\n  \"automation\": ");
        format_automation(&mut out, &clip.automation)?;
    }
    out.push_str("\n}\n");
    Ok(out.into_bytes())
}

/// Relative state file path for `slot` (`states/<slot>.state`).
pub fn state_path(slot: SlotKey) -> String {
    match slot {
        SlotKey::Instrument { track } => format!("states/instrument-{}.state", track.0),
        SlotKey::Insert { insert } => format!("states/insert-{}.state", insert.0),
    }
}

pub(super) fn file_id(id: &str, path: &str) -> Result<u32, String> {
    id.parse::<u32>()
        .ok()
        .filter(|number| number.to_string() == id)
        .ok_or_else(|| format!("Invalid numeric ID in {path}"))
}

fn parse_state_path(path: &str) -> Result<SlotKey, String> {
    let stem = path
        .strip_prefix("states/")
        .and_then(|s| s.strip_suffix(".state"))
        .ok_or_else(|| format!("unexpected state file path: {path}"))?;
    if let Some(id) = stem.strip_prefix("instrument-") {
        let track = file_id(id, path)?;
        return Ok(SlotKey::Instrument {
            track: TrackId(track),
        });
    }
    if let Some(id) = stem.strip_prefix("insert-") {
        let insert = file_id(id, path)?;
        return Ok(SlotKey::Insert {
            insert: InsertId(insert),
        });
    }
    Err(format!("unknown state slot in {path}"))
}

/// The values of `items` in `order`, which must name each of them once.
pub fn in_order<K: Ord + std::fmt::Display, V>(
    order: &[K],
    mut items: BTreeMap<K, V>,
    list: &str,
) -> Result<Vec<V>, String> {
    let mut out = Vec::with_capacity(order.len());
    for key in order {
        let item = items
            .remove(key)
            .ok_or_else(|| format!("{list} lists {key} twice or without its file"))?;
        out.push(item);
    }
    match items.keys().next() {
        Some(key) => Err(format!("{key} is not listed in {list}")),
        None => Ok(out),
    }
}

/// Turn `content` into a deterministic map of relative folder paths and file
/// bytes.  Paths carry ids so renames never move files, and JSON arrays keep
/// one record per line for clean diffs.
pub fn files(content: &Content) -> Result<Files, String> {
    let mut out = Files::new();
    let meta = MetaDoc {
        format: if content.project.has_audio() {
            FORMAT
        } else {
            MIDI_FORMAT
        },
        app: env!("CARGO_PKG_VERSION").into(),
    };
    let mut meta_bytes =
        serde_json::to_vec_pretty(&meta).map_err(|e| format!("cannot serialize meta: {e}"))?;
    meta_bytes.push(b'\n');
    out.insert(META_FILE.into(), meta_bytes);
    out.insert(PROJECT_FILE.into(), format_project(&content.project)?);
    out.insert(SCENES_FILE.into(), format_scenes(&content.project.scenes)?);
    if !content.project.brief.is_empty() {
        out.insert(BRIEF_FILE.into(), content.project.brief.as_bytes().to_vec());
    }
    for track in &content.project.tracks {
        out.insert(
            format!("tracks/{}/track.json", track.id.0),
            format_track(track)?,
        );
        for clip in &track.clips {
            out.insert(
                format!("tracks/{}/clips/{}.clip", track.id.0, clip.id.0),
                format_clip(clip)?,
            );
        }
    }
    for (slot, _, bytes) in kept(&content.project, &content.states) {
        out.insert(state_path(slot), bytes);
    }
    if !content.perf.active.is_empty() {
        let normalized = Content::of(&content.project, &content.perf, Vec::new()).perf;
        let mut perf_bytes = serde_json::to_vec_pretty(&normalized)
            .map_err(|e| format!("cannot serialize performance: {e}"))?;
        perf_bytes.push(b'\n');
        out.insert(PERF_FILE.into(), perf_bytes);
    }
    Ok(out)
}

pub(super) fn validate_manifest(bytes: &[u8]) -> Result<(), String> {
    let meta: MetaDoc = serde_json::from_slice(bytes)
        .map_err(|e| format!("this is not a project folder ({META_FILE}): {e}"))?;
    if meta.format > FORMAT {
        return Err(format!(
            "it was written by a newer Kapellmeister (format {}, this one reads {FORMAT})",
            meta.format
        ));
    }
    Ok(())
}

/// Read a project folder back into a validated [`Content`], holding the
/// project to [`check`].
pub fn read(files: &Files) -> Result<Content, String> {
    if files.contains_key(super::baseline::FILE) {
        let mut effective = files.clone();
        super::baseline::apply(&mut effective)?;
        return read(&effective);
    }
    let project = read_project(files)?;
    let slot_plugins = slots(&project);
    let mut states: Vec<Seed> = Vec::new();
    for (path, bytes) in files {
        if !path.starts_with("states/") {
            continue;
        }
        let slot = parse_state_path(path)?;
        if let Some(plugin) = slot_plugins.get(&slot) {
            states.push((slot, (*plugin).to_string(), bytes.clone()));
        }
    }
    states.sort_by_key(|(slot, _, _)| *slot);

    let perf = match files.get(PERF_FILE) {
        Some(bytes) => {
            serde_json::from_slice(bytes).map_err(|e| format!("cannot read {PERF_FILE}: {e}"))?
        }
        None => Performance::default(),
    };
    Ok(Content::of(&project, &perf, states))
}

pub(super) fn read_project(files: &Files) -> Result<Project, String> {
    let meta_bytes = files
        .get(META_FILE)
        .ok_or_else(|| format!("missing {META_FILE}"))?;
    validate_manifest(meta_bytes)?;
    let project_bytes = files
        .get(PROJECT_FILE)
        .ok_or_else(|| format!("missing {PROJECT_FILE}"))?;
    let project_doc: ProjectDoc = serde_json::from_slice(project_bytes)
        .map_err(|e| format!("cannot read {PROJECT_FILE}: {e}"))?;
    let scenes_bytes = files
        .get(SCENES_FILE)
        .ok_or_else(|| format!("missing {SCENES_FILE}"))?;
    let scenes: Vec<Arc<Scene>> = serde_json::from_slice(scenes_bytes)
        .map_err(|e| format!("cannot read {SCENES_FILE}: {e}"))?;
    let brief = match files.get(BRIEF_FILE) {
        Some(bytes) => String::from_utf8(bytes.clone())
            .map_err(|e| format!("cannot read {BRIEF_FILE}: {e}"))?,
        None => String::new(),
    };

    let mut tracks: BTreeMap<TrackId, TrackDoc> = BTreeMap::new();
    let mut clips: BTreeMap<TrackId, BTreeMap<ClipId, Clip>> = BTreeMap::new();
    for (path, bytes) in files {
        let Some(rest) = path.strip_prefix("tracks/") else {
            continue;
        };
        let Some((id_str, tail)) = rest.split_once('/') else {
            return Err(format!("unexpected file in project folder: {path}"));
        };
        let dir_track_id = file_id(id_str, path)?;
        let track_id = TrackId(dir_track_id);
        if tail == "track.json" {
            let doc: TrackDoc =
                serde_json::from_slice(bytes).map_err(|e| format!("cannot read {path}: {e}"))?;
            if doc.id != track_id {
                return Err(format!("{path} holds {}, not {track_id}", doc.id));
            }
            tracks.insert(track_id, doc);
        } else if let Some(clip_name) = tail
            .strip_prefix("clips/")
            .and_then(|s| s.strip_suffix(".clip"))
        {
            let file_clip_id = file_id(clip_name, path)?;
            let doc: ClipDoc =
                serde_json::from_slice(bytes).map_err(|e| format!("cannot read {path}: {e}"))?;
            if doc.id != ClipId(file_clip_id) {
                return Err(format!("{path} holds {}, not clip {file_clip_id}", doc.id));
            }
            clips.entry(track_id).or_default().insert(
                doc.id,
                Clip {
                    allocation: Default::default(),
                    id: doc.id,
                    name: doc.name,
                    len: doc.len,
                    notes: Arc::new(doc.notes),
                    next_note: doc.next_note,
                    automation: doc.automation,
                    midi: Arc::new(doc.midi),
                    comp: doc.comp,
                    audio: doc.audio,
                },
            );
        } else {
            return Err(format!("unexpected track file: {path}"));
        }
    }
    for track_id in clips.keys() {
        if !tracks.contains_key(track_id) {
            return Err(format!("clips for missing {track_id}"));
        }
    }
    let mut assembled_tracks: Vec<Arc<Track>> =
        in_order(&project_doc.tracks, tracks, PROJECT_FILE)?
            .into_iter()
            .map(|doc| {
                let path = format!("tracks/{}/track.json", doc.id.0);
                let track_clips = clips.remove(&doc.id).unwrap_or_default();
                let track_clips: Vec<Arc<Clip>> = in_order(&doc.clips, track_clips, &path)?
                    .into_iter()
                    .map(Arc::new)
                    .collect();
                Ok(Arc::new(Track {
                    id: doc.id,
                    kind: doc.kind,
                    frozen: doc.frozen,
                    parent: doc.parent,
                    allocation: Default::default(),
                    name: doc.name,
                    color: doc.color,
                    role: doc.role,
                    owner: doc.owner,
                    assignment: Default::default(),
                    instrument: doc.instrument.map(|mut instrument| {
                        instrument.installed_at = doc.instrument_step;
                        instrument
                    }),
                    midi_out: doc.midi_out,
                    mix: doc.mix,
                    inserts: doc.inserts,
                    sends: doc.sends,
                    clips: track_clips,
                    timeline: doc.timeline,
                    automation_lanes: doc.automation_lanes,
                    drums: doc.drums,
                }))
            })
            .collect::<Result<_, String>>()?;
    crate::model::track_color::fill_missing(&mut assembled_tracks);

    let project = Project {
        tempo: project_doc.tempo,
        tracks: assembled_tracks,
        locks: project_doc.locks,
        scenes,
        song: Arc::new(project_doc.song),
        loop_region: project_doc.loop_region,
        loop_disabled: project_doc.loop_disabled,
        markers: project_doc.markers,
        midi_files: project_doc.midi_files,
        buses: project_doc.buses,
        master: project_doc.master,
        brief,
        styles: project_doc.styles,
        routes: project_doc.routes,
        bindings: project_doc.bindings,
        modulators: project_doc.modulators,
        tempo_changes: project_doc.tempo_changes,
        meter_changes: project_doc.meter_changes,
        key: project_doc.key,
        next_id: project_doc.next_id,
        rev: 0,
    };
    check(&project)?;

    Ok(project)
}

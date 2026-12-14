//! The project: tracks, clips and notes, tempo and locks.  Plain data with
//! shared pointers inside, so a new version shares everything it did not
//! change and a snapshot is cheap.  Positions are in ticks, [`PPQ`] per
//! quarter note.
//!
//! What is playing right now ([`Performance`]) is kept apart: it is not saved
//! and not undone.

pub(crate) mod track_color;
pub use track_color::TRACK_COLORS;
pub(crate) use track_color::TrackColors;
pub mod midi;
pub use midi::{MidiEvent, MidiLane, MidiPoint, MidiShape};
mod automation;
mod writing;
pub use automation::{AutomationMode, LanePoint, LaneTarget, TimelineLane};
pub use writing::{AutomationArm, AutomationPass};
pub mod audio;
pub use audio::AudioClip;
mod comp;
mod frozen;
mod groups;
pub use frozen::{Frozen, TimelinePrint};
mod signal;
pub use comp::{Audition, Comp, Pick, Take, TakeId};
pub use groups::{TrackKind, TrackTree};
pub mod mixer;
pub mod modulation;
pub use modulation::{ModTarget, Modulation, Modulator};
pub mod routing;
pub mod song;
pub use song::{Scene, SceneId, Song, SongSlot, SongTransport};
pub mod meter;
pub use meter::{Cycle, Meter, MeterChange};
pub mod tempo;
pub use tempo::tempo_at;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub use mixer::{
    AutoPoint, Automation, Bus, BusId, Insert, InsertId, MAX_INSERTS, Master, ParamTarget, Send,
    SendTap, Sidechain, StripRef,
};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Ticks per quarter note.
pub const PPQ: u32 = 960;
/// Ticks in a sixteenth note.
pub const SIXTEENTH: u32 = PPQ / 4;

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct TrackId(pub u32);

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct ClipId(pub u32);

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct MarkerId(pub u32);

impl std::fmt::Display for MarkerId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "marker {}", self.0)
    }
}

impl std::fmt::Display for TrackId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "track {}", self.0)
    }
}

impl std::fmt::Display for ClipId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "clip {}", self.0)
    }
}

/// Plays on the `a`-th of every `b` passes of its clip, counted from 1
/// (Elektron's A:B trig condition); 1:1 plays every pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Cond {
    /// The pass it plays on, 1..=b.
    #[schemars(range(min = 1, max = 16))]
    pub a: u8,
    /// Out of every so many passes, 1..=16.
    #[schemars(range(min = 1, max = 16))]
    pub b: u8,
}

impl Cond {
    pub const ALWAYS: Cond = Cond { a: 1, b: 1 };

    /// Whether a note with this condition plays on pass `pass` (from 0).
    pub fn plays(self, pass: u64) -> bool {
        let b = u64::from(self.b.max(1));
        pass % b == u64::from(self.a.max(1) - 1) % b
    }
}

impl Default for Cond {
    fn default() -> Self {
        Cond::ALWAYS
    }
}

/// A note in a clip.  `start` and `len` are ticks from the clip's start.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Note {
    /// Unique within its clip.
    pub id: u32,
    pub start: u32,
    pub len: u32,
    /// MIDI note number, 0..=127.
    pub pitch: u8,
    /// MIDI velocity, 1..=127.
    pub vel: u8,
    /// Chance of playing on each pass, 0..=1.
    pub prob: f32,
    /// Repeats spread evenly over the note's length, 1..=8.
    pub ratchet: u8,
    pub cond: Cond,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    /// Edits and undo snapshots retain the allocation; a newly made clip receives its own.
    #[serde(skip)]
    pub(crate) allocation: Arc<()>,
    pub id: ClipId,
    pub name: String,
    /// Loop length in ticks.
    pub len: u32,
    /// Sorted by start, then pitch.
    pub notes: Arc<Vec<Note>>,
    /// The id the next added note gets.
    pub next_note: u32,
    /// Plugin parameters the clip moves while it plays, one per target.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub automation: Vec<Automation>,
    /// Channel messages in playback order, shared by copies of this clip.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub midi: Arc<Vec<MidiEvent>>,
    /// Original passes behind the notes and expression heard in this clip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comp: Option<Arc<Comp>>,
    /// Source frames and edits. The audio itself lives outside project history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<Arc<AudioClip>>,
}

impl Clip {
    pub fn has_takes(&self) -> bool {
        self.comp.is_some()
    }

    pub(crate) fn same_instance(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.allocation, &other.allocation)
    }
}

/// What a track is for: helps agents and the layout, changes no sound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Drums,
    Bass,
    Chords,
    Lead,
    Pad,
    Percussion,
    Fx,
    #[default]
    Other,
}

/// Where a track's notes go when they leave as MIDI: an ALSA sequencer port
/// named "client:port", and a channel 0..=15.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MidiOut {
    pub port: String,
    pub channel: u8,
}

/// The plugin a track's notes play: a key from the plugin registry,
/// `<format>:<id>`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Instrument {
    /// Runtime identity is never read from a project file.
    #[serde(skip)]
    allocation: Arc<()>,
    /// Folder history only. A replacement can reuse both the track id and plugin key.
    #[serde(skip)]
    pub(crate) installed_at: Option<u64>,
    #[serde(skip)]
    pub(crate) knob_players: mixer::KnobPlayers,
    pub plugin: String,
    /// Keep the instrument loaded while its audio and upstream MIDI effects are off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bypass: bool,
    /// Explicit values in plugin units, keyed by the plugin's parameter ID.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<u32, f64>,
}

impl PartialEq for Instrument {
    fn eq(&self, other: &Self) -> bool {
        self.plugin == other.plugin && self.bypass == other.bypass && self.params == other.params
    }
}

impl Instrument {
    pub fn new(plugin: String) -> Self {
        Self {
            allocation: Arc::default(),
            installed_at: None,
            knob_players: Default::default(),
            plugin,
            bypass: false,
            params: BTreeMap::new(),
        }
    }

    pub(crate) fn instance(&self) -> mixer::InsertInstance {
        mixer::InsertInstance(self.allocation.clone())
    }

    pub(crate) fn same_install(&self, other: &Self) -> bool {
        self.installed_at.is_some()
            && self.installed_at == other.installed_at
            && self.plugin == other.plugin
    }

    pub(crate) fn retain_instance(&mut self, current: &Self) {
        self.allocation.clone_from(&current.allocation);
    }

    /// An immediate installation is applied to both sides of a pending bar.
    /// Share its owner only when this transaction installed the instrument on both sides.
    pub(crate) fn align_replayed_install(
        &mut self,
        committed: &Self,
        prior_replay: Option<&Self>,
        prior_committed: Option<&Self>,
    ) {
        if self.plugin == committed.plugin
            && prior_replay.is_none_or(|old| old.instance() != self.instance())
            && prior_committed.is_none_or(|old| old.instance() != committed.instance())
        {
            self.allocation.clone_from(&committed.allocation);
        }
    }
}

/// Post-instrument stereo balance and fader. Gain is linear; one is unity.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StripMix {
    pub gain: f32,
    pub pan: f32,
    pub mute: bool,
    pub solo: bool,
}

impl Default for StripMix {
    fn default() -> Self {
        Self {
            gain: 1.0,
            pan: 0.0,
            mute: false,
            solo: false,
        }
    }
}

impl StripMix {
    pub fn audible(self, any_solo: bool) -> bool {
        !self.mute && (!any_solo || self.solo)
    }

    pub fn channel_gains(self, any_solo: bool) -> [f32; 2] {
        if self.audible(any_solo) {
            [
                self.gain * (1.0 - self.pan.max(0.0)),
                self.gain * (1.0 + self.pan.min(0.0)),
            ]
        } else {
            [0.0, 0.0]
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: TrackId,
    #[serde(default, skip_serializing_if = "modulation::is_default")]
    pub kind: TrackKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen: Option<Arc<Frozen>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<TrackId>,
    /// Edits and undo snapshots retain the allocation; a new track receives
    /// its own, even under an id an undone track had. Its unit value keeps
    /// equality structural. See [`Project::track_by_allocation`].
    #[serde(skip)]
    pub(crate) allocation: Arc<()>,
    pub name: String,
    /// Index into the track palette.
    #[serde(
        default = "track_color::missing",
        deserialize_with = "track_color::read"
    )]
    pub color: u8,
    pub role: Role,
    /// The player agent that writes this track; `None` = anyone.
    pub owner: Option<String>,
    /// Retained through edits and undo, renewed when ownership changes.
    #[serde(skip)]
    pub(crate) assignment: Arc<()>,
    pub instrument: Option<Instrument>,
    pub midi_out: Option<MidiOut>,
    #[serde(default)]
    pub mix: StripMix,
    /// Effects after the instrument, in order.
    #[serde(default)]
    pub inserts: Vec<Insert>,
    /// Connections to return buses.
    #[serde(default)]
    pub sends: Vec<Send>,
    pub clips: Vec<Arc<Clip>>,
    #[serde(default)]
    pub timeline: Vec<Placement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub automation_lanes: Vec<Arc<TimelineLane>>,
    /// What each pitch plays on a drum instrument, in pitch order. Empty
    /// means the General MIDI drum layout is assumed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drums: Vec<DrumName>,
}

/// The name of the drum sound a pitch plays, such as 36 "Kick".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DrumName {
    /// MIDI note number, 0..=127.
    #[schemars(range(max = 127))]
    pub pitch: u8,
    #[schemars(length(min = 1, max = 40))]
    pub name: String,
}

impl Track {
    /// The plugin owning this instrument or insert parameter, if the slot exists.
    pub(crate) fn parameter_plugin(&self, insert: Option<InsertId>) -> Option<&str> {
        match insert {
            None => self.instrument.as_ref().map(|i| i.plugin.as_str()),
            Some(id) => self
                .inserts
                .iter()
                .find(|i| i.id == id)
                .map(|i| i.plugin.as_str()),
        }
    }

    pub fn new(id: TrackId, name: String, role: Role) -> Self {
        Self {
            id,
            kind: TrackKind::Midi,
            frozen: None,
            parent: None,
            allocation: Arc::default(),
            name,
            color: 0,
            role,
            owner: None,
            assignment: Arc::default(),
            instrument: None,
            midi_out: None,
            mix: Default::default(),
            inserts: Vec::new(),
            sends: Vec::new(),
            clips: Vec::new(),
            timeline: Vec::new(),
            automation_lanes: Vec::new(),
            drums: Vec::new(),
        }
    }

    /// The drum map's name for `pitch`, for labels; an unmapped pitch has none.
    pub fn drum_name(&self, pitch: u8) -> Option<&str> {
        self.drums
            .iter()
            .find(|d| d.pitch == pitch)
            .map(|d| d.name.as_str())
    }
}

/// Keep the original file so untouched events retain their own resolution and encoding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiFile {
    pub first_id: u32,
    pub data: String,
}

/// One clip repeats or is trimmed to fill this interval on its track.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Placement {
    pub clip: ClipId,
    pub start: u32,
    pub len: u32,
    /// Ticks of the clip already played where the placement starts: it
    /// begins that far into its loop and counts its passes on from there,
    /// as the second half of a split placement does.  0 starts the clip
    /// from its beginning.
    #[serde(default, skip_serializing_if = "modulation::is_default")]
    pub offset: u32,
}

impl Placement {
    pub fn end(self) -> u32 {
        self.start.saturating_add(self.len)
    }
}

/// A named point of the timeline (a locator), such as "Chorus".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Marker {
    pub id: MarkerId,
    /// Timeline position in ticks (960 per quarter note).
    pub tick: u32,
    pub name: String,
    /// Runtime identity shared by retained snapshots. A fresh locator may reuse an undone ID.
    #[serde(skip)]
    pub(crate) allocation: Arc<()>,
}

impl Marker {
    pub fn new(id: MarkerId, tick: u32, name: String) -> Self {
        Self {
            id,
            tick,
            name,
            allocation: Arc::default(),
        }
    }

    pub(crate) fn same_target(&self, before: &Self) -> bool {
        Arc::ptr_eq(&self.allocation, &before.allocation) && self == before
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoopRegion {
    pub start: u32,
    pub end: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tempo {
    pub bpm: f64,
    /// Time signature, e.g. 4/4.
    pub num: u8,
    pub den: u8,
    /// 0 = straight; 1 puts the off-beat sixteenth at 75 % of its pair.
    pub swing: f32,
}

/// A tempo from a point of the song on.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TempoChange {
    /// Song position in ticks (960 per quarter note): of the song chain, or
    /// of the timeline while it plays.
    pub tick: u32,
    pub bpm: f64,
    /// Reach `bpm` on a straight line (in ticks) from the point before: the
    /// change before, or the project's tempo at the song's start. False
    /// jumps to it here.
    #[serde(default, skip_serializing_if = "modulation::is_default")]
    pub ramp: bool,
}

impl Default for Tempo {
    fn default() -> Self {
        Tempo {
            bpm: 120.0,
            num: 4,
            den: 4,
            swing: 0.0,
        }
    }
}

impl Tempo {
    /// Ticks in one bar of this signature.
    pub fn bar_ticks(&self) -> u32 {
        bar_ticks(self.num, self.den)
    }
}

/// Ticks in one bar of `num`/`den`.
pub fn bar_ticks(num: u8, den: u8) -> u32 {
    PPQ * 4 * u32::from(num.max(1)) / u32::from(den.max(1))
}

/// The key a piece is in: a root and a scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Key {
    /// Pitch class of the root: 0 = C, 1 = C#, ... 11 = B.
    #[schemars(range(max = 11))]
    pub root: u8,
    pub scale: crate::music::Scale,
}

impl Key {
    /// Whether the root is a pitch class.
    pub fn check(self) -> Result<(), String> {
        if self.root > 11 {
            return Err(format!(
                "a key's root is a pitch class 0..=11 (0 = C), not {}",
                self.root
            ));
        }
        Ok(())
    }
}

/// "A natural minor".
impl std::fmt::Display for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let root = crate::music::ROOT_NAMES[usize::from(self.root % 12)];
        write!(f, "{root} {}", self.scale.name())
    }
}

/// What only the user may change.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum LockTarget {
    Track(TrackId),
    Clip(ClipId),
    Param { track: TrackId, id: u32 },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub tempo: Tempo,
    #[serde(deserialize_with = "track_color::read_tracks")]
    pub tracks: Vec<Arc<Track>>,
    pub locks: BTreeSet<LockTarget>,
    #[serde(default)]
    pub scenes: Vec<Arc<Scene>>,
    #[serde(default)]
    pub song: Arc<Song>,
    #[serde(default)]
    pub loop_region: Option<LoopRegion>,
    /// Keep the brace for punch recording even when playback runs past it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub loop_disabled: bool,
    /// Named points of the timeline, in order of their ticks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<Marker>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub midi_files: Vec<Arc<MidiFile>>,
    #[serde(default)]
    pub buses: Vec<Arc<Bus>>,
    #[serde(default)]
    pub master: Master,
    /// What was decided about this piece: genre, references, do and don't.
    /// Every agent reads it at the start of a turn.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub brief: String,
    /// The key the piece is in, once one was set: every agent is told it,
    /// and fold_to_scale moves notes into its scale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<Key>,
    /// How each player plays, by its name: a sentence it reads on every
    /// turn.  The band itself is whoever owns tracks.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub styles: BTreeMap<String, String>,
    /// MIDI routes of this project; the studio's own routes are not part
    /// of a project.
    #[serde(default)]
    pub routes: Vec<routing::Route>,
    /// Controllers bound to plugin parameters.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<routing::Binding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modulators: Vec<Modulation>,
    /// Where a playing song (the chain or the timeline) changes tempo, in
    /// order of their ticks; before the first, `tempo` holds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tempo_changes: Vec<TempoChange>,
    /// Where a playing song changes time signature, in order of their bars;
    /// before the first, `tempo`'s holds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub meter_changes: Vec<MeterChange>,
    /// The id the next track, clip, scene, insert, bus, route or marker gets.
    pub next_id: u32,
    /// Bumped once by every change.
    pub rev: u64,
}

impl Project {
    /// The song's bars, in song positions (of the chain or the timeline).
    pub fn meter(&self) -> Meter<'_> {
        Meter {
            num: self.tempo.num,
            den: self.tempo.den,
            changes: &self.meter_changes,
            start: 0,
            cycle: None,
        }
    }

    pub fn timeline_end(&self) -> u32 {
        self.tracks
            .iter()
            .filter_map(|t| {
                t.frozen
                    .as_ref()
                    .and_then(|f| f.timeline.as_ref())
                    .map(|r| r.len)
                    .or_else(|| t.timeline.last().map(|p| p.end()))
            })
            .max()
            .unwrap_or(0)
    }

    pub fn scene(&self, id: SceneId) -> Option<&Scene> {
        self.scenes.iter().find(|s| s.id == id).map(Arc::as_ref)
    }

    pub fn scene_mut(&mut self, id: SceneId) -> Option<&mut Scene> {
        self.scenes
            .iter_mut()
            .find(|s| s.id == id)
            .map(Arc::make_mut)
    }
    pub fn track(&self, id: TrackId) -> Option<&Arc<Track>> {
        self.tracks.iter().find(|t| t.id == id)
    }

    /// The track with this allocation, whatever id it has here: the same
    /// track can be numbered differently before and after a queued bar, and
    /// an id can belong to a replacement after an undo.
    pub(crate) fn track_by_allocation(&self, allocation: &Arc<()>) -> Option<&Arc<Track>> {
        self.tracks
            .iter()
            .find(|t| Arc::ptr_eq(&t.allocation, allocation))
    }

    pub(crate) fn instrument(&self, track: TrackId) -> Option<&Instrument> {
        self.track(track)?.instrument.as_ref()
    }

    pub fn bus(&self, id: BusId) -> Option<&Arc<Bus>> {
        self.buses.iter().find(|b| b.id == id)
    }

    pub(crate) fn send(&self, track: TrackId, bus: BusId) -> Option<&Send> {
        self.track(track)?.sends.iter().find(|s| s.bus == bus)
    }

    /// The inserts of a strip; `None` if it does not exist.
    pub fn inserts(&self, strip: StripRef) -> Option<&[Insert]> {
        match strip {
            StripRef::Track { track } => self.track(track).map(|t| &t.inserts[..]),
            StripRef::Bus { bus } => self.bus(bus).map(|b| &b.inserts[..]),
            StripRef::Master => Some(&self.master.inserts),
        }
    }

    /// The strip holding insert `id`, its place there, and the insert.
    pub fn insert(&self, id: InsertId) -> Option<(StripRef, usize, &Insert)> {
        self.strips().find_map(|(strip, inserts)| {
            let at = inserts.iter().position(|i| i.id == id)?;
            Some((strip, at, &inserts[at]))
        })
    }

    /// Insert `id`, to change in place (its track or bus copied if shared).
    pub fn insert_mut(&mut self, id: InsertId) -> Option<&mut Insert> {
        let (strip, at, _) = self.insert(id)?;
        let inserts = match strip {
            StripRef::Track { track } => {
                let t = self.tracks.iter_mut().find(|t| t.id == track)?;
                &mut Arc::make_mut(t).inserts
            }
            StripRef::Bus { bus } => {
                let b = self.buses.iter_mut().find(|b| b.id == bus)?;
                &mut Arc::make_mut(b).inserts
            }
            StripRef::Master => &mut self.master.inserts,
        };
        inserts.get_mut(at)
    }

    /// The track holding clip `id`, and the clip.
    pub fn clip(&self, id: ClipId) -> Option<(&Arc<Track>, &Arc<Clip>)> {
        self.tracks
            .iter()
            .find_map(|t| t.clips.iter().find(|c| c.id == id).map(|c| (t, c)))
    }

    pub fn is_locked(&self, target: LockTarget) -> bool {
        self.locks.contains(&target)
    }
}

/// The clip a track loops and the song tick at which its first pass began.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Active {
    pub clip: ClipId,
    pub launch: u64,
}

mod recording;
pub(crate) use recording::Slot;
pub use recording::{
    Arming, AudioInput, InputMonitor, RecordInput, RecordSettings, ScenePass, TimelinePass,
    TimelineRecord,
};

/// What is playing: not part of the project, not saved, not undone.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Performance {
    pub playing: bool,
    pub active: BTreeMap<TrackId, Active>,
    #[serde(default)]
    pub song: Option<SongTransport>,
    /// Studio's single-track selector records on Play.
    #[serde(default)]
    pub record: Option<TrackId>,
    /// The strip switches monitor independently of the transport.
    #[serde(default, skip_serializing_if = "Arming::untouched")]
    pub arming: Arming,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub scene_pass: Option<Arc<ScenePass>>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub audition: Option<Audition>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub timeline_pass: Option<Arc<TimelinePass>>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub automation_arm: Option<AutomationArm>,
    #[serde(skip)]
    pub writing: Option<Arc<AutomationPass>>,
}

impl Performance {
    pub(crate) fn end_audition(&mut self) {
        if let Some(a) = self.audition.take() {
            self.playing &= a.resume;
        }
    }

    pub fn armed(&self, track: TrackId) -> bool {
        self.record == Some(track) || self.arming.tracks.contains(&track)
    }

    pub fn recording(&self) -> bool {
        self.playing
            && (self.record.is_some()
                || self.scene_pass.is_some()
                || self.timeline_pass.is_some()
                || self.writing.is_some())
    }

    pub fn has_armed(&self) -> bool {
        self.record.is_some() || !self.arming.tracks.is_empty()
    }

    pub(crate) fn recording_armed(&self) -> bool {
        self.has_armed() || self.automation_arm.is_some()
    }

    pub(crate) fn retain_inputs(&mut self, keep: impl Fn(TrackId) -> bool) {
        self.timeline_pass
            .take_if(|pass| pass.tracks.keys().any(|id| !keep(*id)));
        self.scene_pass
            .take_if(|pass| pass.slots.keys().any(|id| !keep(*id)));
        self.record = self.record.filter(|id| keep(*id));
        self.arming.tracks.retain(|id| keep(*id));
        self.arming.inputs.retain(|id, _| keep(*id));
        self.arming.audio.retain(|id, _| keep(*id));
    }

    pub fn take_over(&mut self, track: TrackId) {
        if let Some(song) = &mut self.song {
            song.overrides.insert(track);
        }
    }
}

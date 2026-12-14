//! The one command set.  The window, the HTTP API, MCP and the agents all
//! change the session through these commands, grouped into transactions.
//! [`apply`] and [`apply_tx`] are pure: a session and a command in, a new
//! session or a [`Refusal`] out.

pub mod catalog;
pub mod check;
mod comp;
pub use comp::TakeSpec;
pub mod digest;
mod editing;
pub(crate) mod freeze;
mod groups;
mod midi_lane;
mod mixer;
mod recording;
mod routing;
mod timeline;
mod writing;

use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::model::routing::{BindingId, Endpoint, Match, RouteId, Rule};
use crate::model::{
    Active, AutoPoint, BusId, Clip, ClipId, Cond, DrumName, InsertId, Instrument, LockTarget,
    LoopRegion, MarkerId, MidiOut, Note, ParamTarget, Performance, Placement, Project, Role, Scene,
    SceneId, Song, SongSlot, SongTransport, StripRef, Tempo, Track, TrackColors, TrackId,
};

/// Longest clip: 64 bars of 4/4.
pub const MAX_CLIP_TICKS: u32 = 64 * 4 * crate::model::PPQ;

/// The project and what is playing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    pub project: Project,
    pub perf: Performance,
}

/// Who asked for a change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub enum Author {
    User,
    Agent(String),
    Api,
    Mcp,
    Osc,
}

impl Author {
    pub(crate) fn automated(&self) -> bool {
        matches!(self, Self::Agent(_) | Self::Mcp)
    }
}

impl std::fmt::Display for Author {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Author::User => write!(f, "you"),
            Author::Agent(name) => write!(f, "{name}"),
            Author::Api => write!(f, "API"),
            Author::Mcp => write!(f, "MCP"),
            Author::Osc => write!(f, "OSC"),
        }
    }
}

/// When a transaction takes effect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum At {
    #[default]
    Now,
    /// On the next bar line while playing; at once when stopped.
    NextBar,
}

/// A note as a command writes it; the clip gives it its id.  Positions are
/// ticks (960 per quarter note) from the clip's start.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NoteSpec {
    pub start: u32,
    #[schemars(range(min = 1))]
    pub len: u32,
    /// MIDI note number, 0..=127 (60 = C4).
    #[schemars(range(max = 127))]
    pub pitch: u8,
    /// MIDI velocity 1..=127; default 100.
    #[schemars(range(min = 1, max = 127))]
    pub vel: Option<u8>,
    /// Chance of playing on each pass, 0..=1; default 1.
    #[schemars(range(min = 0.0, max = 1.0))]
    pub prob: Option<f32>,
    /// Repeats within the note, 1..=8; default 1.
    #[schemars(range(min = 1, max = 8))]
    pub ratchet: Option<u8>,
    /// Plays on the a-th of every b passes; default 1:1 (every pass).
    pub cond: Option<Cond>,
}

/// Characters a project brief may have: it is sent with every agent turn.
pub const BRIEF_MAX: usize = 2000;
/// The longest style a player may have, in characters.
pub const STYLE_MAX: usize = 500;
/// The longest name a drum map gives a pitch, in characters.
pub const DRUM_NAME_MAX: usize = 40;

/// A drum map as a track keeps it: in pitch order, one name a pitch, each
/// name trimmed and short enough for a step-grid row.
pub(crate) fn drum_map(drums: &[DrumName]) -> Result<Vec<DrumName>, String> {
    let mut map: Vec<DrumName> = Vec::with_capacity(drums.len());
    for d in drums {
        let name = d.name.trim();
        if d.pitch > 127 {
            return Err(format!("pitch {} is above 127", d.pitch));
        }
        if name.is_empty() || name.chars().count() > DRUM_NAME_MAX {
            return Err(format!(
                "pitch {} needs a name of 1 to {DRUM_NAME_MAX} characters",
                d.pitch
            ));
        }
        if map.iter().any(|m| m.pitch == d.pitch) {
            return Err(format!("pitch {} is named twice", d.pitch));
        }
        map.push(DrumName {
            pitch: d.pitch,
            name: name.to_string(),
        });
    }
    map.sort_by_key(|d| d.pitch);
    Ok(map)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    /// Add an empty track.
    AddTrack {
        name: String,
        role: Option<Role>,
    },
    /// Add an empty track for audio clips and effects.
    AddAudioTrack {
        name: String,
        role: Option<Role>,
    },
    /// Add an empty track immediately before an existing track.
    InsertTrack {
        before: TrackId,
        name: String,
        role: Option<Role>,
    },
    /// Put sibling tracks and their subgroups under a new summing strip.
    GroupTracks {
        tracks: Vec<TrackId>,
        name: String,
    },
    /// Move a track and its children to a group, or to the top level with null.
    SetTrackGroup {
        track: TrackId,
        group: Option<TrackId>,
    },
    /// Removing a group keeps its children at the next level up.
    RemoveTrack {
        track: TrackId,
    },
    /// Restore the original clips and devices on a frozen track.
    UnfreezeTrack {
        track: TrackId,
    },
    // The render worker supplies prepared audio after checking the project and its sounds.
    #[serde(skip_deserializing)]
    #[schemars(skip)]
    CommitRender {
        track: TrackId,
        render: Arc<crate::model::Frozen>,
        replace: bool,
    },
    RenameTrack {
        track: TrackId,
        name: String,
    },
    /// Set the track's palette index. Multiple tracks may share a colour.
    SetTrackColor {
        track: TrackId,
        #[schemars(range(max = crate::model::TRACK_COLORS - 1))]
        color: u8,
    },
    SetRole {
        track: TrackId,
        role: Role,
    },
    /// Name the drum sounds of a track's instrument by pitch, such as 36
    /// "Kick" and 38 "Snare". The list replaces the old one; an empty list
    /// removes it, and agents then assume the General MIDI drum layout.
    SetDrumMap {
        track: TrackId,
        drums: Vec<DrumName>,
    },
    /// Give a track to a player agent by name, or to nobody.  An agent may
    /// do this only with a track that has no owner or is its own.
    SetOwner {
        track: TrackId,
        owner: Option<String>,
    },
    /// Say how a player plays, in a sentence it reads on every turn; no
    /// style removes it.  A player gets its tracks with set_owner.
    SetStyle {
        player: String,
        style: Option<String>,
    },
    /// Play the track's notes with a plugin, named by its key from the
    /// plugin list; no plugin removes the instrument.
    SetInstrument {
        track: TrackId,
        plugin: Option<String>,
    },
    /// Switch the named instrument off or on without unloading it. Audio
    /// inserts can still ring out and external MIDI routing is unchanged.
    BypassInstrument {
        track: TrackId,
        plugin: String,
        bypass: bool,
    },
    /// Set a parameter of this track's current instrument, in plugin units.
    SetParam {
        track: TrackId,
        plugin: String,
        id: u32,
        value: f64,
    },
    /// Change the supplied fields of the mixer strip. Gain is linear, pan is -1 (left) to 1 (right).
    SetMix {
        track: TrackId,
        gain: Option<f32>,
        pan: Option<f32>,
        mute: Option<bool>,
        solo: Option<bool>,
    },
    /// Add an audio effect after the instrument. A strip holds at most seven
    /// effects. Positions count all effects, starting with the MIDI effects.
    AddInsert {
        strip: StripRef,
        plugin: String,
        at: Option<u32>,
    },
    /// Add a MIDI effect before the instrument. By default it follows the
    /// track's other MIDI effects. The plugin key comes from the plugin list.
    AddMidiEffect {
        track: TrackId,
        plugin: String,
        at: Option<u32>,
    },
    RemoveInsert {
        insert: InsertId,
    },
    /// Move an insert to position `to` on its own side of the instrument.
    MoveInsert {
        insert: InsertId,
        to: u32,
    },
    /// Let the signal pass an insert by (it stays loaded), or through it.
    BypassInsert {
        insert: InsertId,
        bypass: bool,
    },
    /// Set the auxiliary input of an audio effect. Use null to disconnect it.
    SetSidechain {
        insert: InsertId,
        sidechain: Option<crate::model::Sidechain>,
    },
    /// Set a parameter of an insert, in plugin units.
    SetInsertParam {
        insert: InsertId,
        id: u32,
        value: f64,
    },
    /// Add a bus that tracks can send to.
    AddBus {
        name: String,
    },
    /// Remove a bus and every send to it.
    RemoveBus {
        bus: BusId,
    },
    RenameBus {
        bus: BusId,
        name: String,
    },
    /// Change the supplied fields of a bus's fader: gain is linear 0..=2,
    /// pan -1 (left) to 1 (right).
    SetBusMix {
        bus: BusId,
        gain: Option<f32>,
        pan: Option<f32>,
        mute: Option<bool>,
    },
    /// Connect a send or change its level (linear 0..=2). New sends are
    /// post-fader. Omit the level to disconnect.
    SetSend {
        track: TrackId,
        bus: BusId,
        level: Option<f32>,
    },
    /// Take an existing send before or after the track's gain and pan.
    SetSendTap {
        track: TrackId,
        bus: BusId,
        tap: crate::model::SendTap,
    },
    /// Adjust the level of a send that is still connected at apply time.
    #[schemars(skip)]
    SetSendLevel {
        track: TrackId,
        bus: BusId,
        level: f32,
    },
    /// The master's gain, linear 0..=2.
    SetMasterGain {
        gain: f32,
    },
    /// Edit a track's Timeline automation. Ticks are absolute. Volume and send
    /// levels are linear 0 to 2, pan is -1 to 1, and parameters use plugin units.
    /// Omit points to change only the mode or switch. An empty list removes the lane.
    SetTimelineAutomation {
        track: TrackId,
        target: crate::model::LaneTarget,
        points: Option<Vec<crate::model::LanePoint>>,
        enabled: Option<bool>,
        mode: Option<crate::model::AutomationMode>,
    },
    /// Replace the clip's automation of one parameter of its track's
    /// instrument (`insert` none) or of one of its inserts: points in clip
    /// ticks and plugin units, joined by straight lines.  No points removes
    /// the automation. Set `allow_tail` to keep points beyond the visible
    /// end without lengthening the clip. They still shape the line before it.
    SetAutomation {
        clip: ClipId,
        target: ParamTarget,
        points: Vec<AutoPoint>,
        /// Allow points at or after the clip end through tick 4294967294. Defaults to false.
        #[serde(
            default,
            deserialize_with = "crate::model::modulation::null_as_default",
            skip_serializing_if = "std::ops::Not::not"
        )]
        allow_tail: bool,
    },
    /// Replace one clip MIDI lane, or clear it with no points. Ticks start at
    /// zero. At one tick the last value given wins. CC and key numbers are 0..=127.
    /// Set allow_tail to true to retain points past the clip end without
    /// lengthening it. Hidden points can still shape a linear ramp.
    SetMidiLane {
        clip: ClipId,
        lane: crate::model::MidiLane,
        points: Vec<crate::model::MidiPoint>,
        #[serde(
            default,
            deserialize_with = "crate::model::modulation::null_as_default",
            skip_serializing_if = "std::ops::Not::not"
        )]
        allow_tail: bool,
    },
    /// Drive a track's plug-in parameter or MIDI controller with an LFO, sample-and-hold
    /// random values, a step sequence or a note-triggered envelope. A null modulator removes it.
    SetModulator {
        track: TrackId,
        target: crate::model::ModTarget,
        modulator: Option<crate::model::Modulator>,
    },
    /// Carry MIDI from one endpoint to another, through `rules` in order
    /// (none: every message as it comes).  A port is named "client:port",
    /// by its client alone, or by numbers like "20:0"; a virtual port is one
    /// of Kapellmeister's own that other programs connect to.  Routes run
    /// whether or not the song plays.
    AddRoute {
        from: Endpoint,
        to: Endpoint,
        rules: Option<Vec<Rule>>,
    },
    RemoveRoute {
        route: RouteId,
    },
    /// Replace a route's rules, or switch it off and on.
    SetRoute {
        route: RouteId,
        rules: Option<Vec<Rule>>,
        enabled: Option<bool>,
    },
    /// Let what `when` matches from `from` (a controller, say) ride a
    /// parameter of the track's instrument (`target.insert` none) or of
    /// one of its inserts, its amount 0..=127 spread over the parameter's
    /// range.  Riding does not change the project.
    Bind {
        from: Endpoint,
        when: Match,
        track: TrackId,
        target: ParamTarget,
    },
    Unbind {
        binding: BindingId,
    },
    /// Send the track's notes to an ALSA sequencer port ("client:port") as
    /// MIDI on `channel` 0..=15 (default 0); no port stops the output.
    SetMidiOut {
        track: TrackId,
        port: Option<String>,
        channel: Option<u8>,
    },
    /// Add a clip of `bars` bars (default 1), optionally with notes, and
    /// optionally loop it on its track at once.
    AddClip {
        track: TrackId,
        name: Option<String>,
        bars: Option<u32>,
        notes: Option<Vec<NoteSpec>>,
        launch: Option<bool>,
    },
    // The file worker supplies these only after preparing and storing the source.
    #[serde(skip_deserializing)]
    #[schemars(skip)]
    AddAudioClip {
        track: TrackId,
        name: String,
        len: u32,
        audio: Arc<crate::model::AudioClip>,
    },
    #[serde(skip_deserializing)]
    #[schemars(skip)]
    ReplaceAudio {
        clip: ClipId,
        media: crate::model::audio::MediaRef,
    },
    #[serde(skip_deserializing)]
    #[schemars(skip)]
    RecoverAudio {
        media: crate::model::audio::MediaRef,
    },
    // Only the recorder can furnish prepared, immutable audio passes.
    #[serde(skip_deserializing)]
    #[schemars(skip)]
    RecordAudioTakes {
        timing: Option<crate::model::audio::TakeTiming>,
        track: TrackId,
        name: String,
        len: u32,
        takes: Vec<crate::model::audio::MediaRef>,
    },
    /// Record successive passes as one clip. Takes start at clip tick zero, oldest first.
    RecordTakes {
        track: TrackId,
        name: String,
        len: u32,
        takes: Vec<TakeSpec>,
    },
    /// Hear one take alone. Omit the take to return to the previous transport.
    AuditionTake {
        clip: ClipId,
        take: Option<crate::model::TakeId>,
    },
    /// Use a pass for the range from the first tick up to but excluding the last.
    PickTake {
        clip: ClipId,
        take: crate::model::TakeId,
        from: u32,
        to: u32,
    },
    /// Remove one pass. Its ranges fall back to the newest remaining take.
    DeleteTake {
        clip: ClipId,
        take: crate::model::TakeId,
    },
    /// Keep the audible notes and expression as a plain editable clip and discard its take lanes.
    FlattenComp {
        clip: ClipId,
    },
    RemoveClip {
        clip: ClipId,
    },
    RenameClip {
        clip: ClipId,
        name: String,
    },
    /// Change playback without altering the recording. The range is in
    /// original source frames, start inclusive and end exclusive. Gain is linear.
    EditAudioClip {
        clip: ClipId,
        start: Option<u64>,
        end: Option<u64>,
        gain: Option<f32>,
        reverse: Option<bool>,
        looped: Option<bool>,
        fade_in: Option<crate::model::audio::Fade>,
        fade_out: Option<crate::model::audio::Fade>,
    },
    /// Pin source frames to beats. Disable warp to play at the recorded
    /// speed while retaining the marker positions and pitch settings.
    SetAudioWarp {
        clip: ClipId,
        warp: crate::model::audio::Warp,
    },
    /// Loop length in ticks; notes starting at or after it are removed.
    SetClipLength {
        clip: ClipId,
        len: u32,
    },
    /// Replace every note of the clip.
    WriteNotes {
        clip: ClipId,
        notes: Vec<NoteSpec>,
    },
    AddNotes {
        clip: ClipId,
        notes: Vec<NoteSpec>,
    },
    RemoveNotes {
        clip: ClipId,
        ids: Vec<u32>,
    },
    /// Shift notes in time (ticks) and pitch (semitones).
    MoveNotes {
        clip: ClipId,
        ids: Vec<u32>,
        ticks: i64,
        semitones: i32,
    },
    /// Change how notes play; the notes keep their ids, and a missing field
    /// stays as it is.
    EditNotes {
        clip: ClipId,
        ids: Vec<u32>,
        /// Length in ticks, at least 1.
        #[schemars(range(min = 1))]
        len: Option<u32>,
        /// MIDI velocity 1..=127.
        #[schemars(range(min = 1, max = 127))]
        vel: Option<u8>,
        /// Chance of playing on each pass, 0..=1.
        #[schemars(range(min = 0.0, max = 1.0))]
        prob: Option<f32>,
        /// Repeats within the note, 1..=8.
        #[schemars(range(min = 1, max = 8))]
        ratchet: Option<u8>,
        /// Plays on the a-th of every b passes.
        cond: Option<Cond>,
    },
    /// Copy a clip onto its track, right after it: the same length, notes
    /// and automation, named with the next free number ("Bass" becomes
    /// "Bass 2").
    DuplicateClip {
        clip: ClipId,
    },
    /// Move notes towards the nearest line of a grid of `grid` ticks (240 is
    /// a sixteenth) by `strength` (1 puts them on it); a start whose line is
    /// the clip's end goes to the line before.  `ends` moves where notes end
    /// too, at least one line after their start.  The notes keep their ids.
    Quantize {
        clip: ClipId,
        /// Ids of the notes to quantize; every note when absent.
        ids: Option<Vec<u32>>,
        #[schemars(range(min = 1))]
        grid: u32,
        #[schemars(range(min = 0.0, max = 1.0))]
        strength: f32,
        ends: bool,
    },
    /// Shift notes and their polyphonic pressure. Refused if a key would
    /// leave 0..=127 or two pressure lanes would collide.
    Transpose {
        clip: ClipId,
        /// Ids of the notes to transpose; every note when absent.
        ids: Option<Vec<u32>>,
        semitones: i32,
    },
    /// Loosen notes: each start moves by up to `timing` ticks and each
    /// velocity by up to `velocity`, either way, the same for the same
    /// `seed` every time.  No note moves before the clip's start or past its
    /// end, and velocities stay in 1..=127.
    Humanize {
        clip: ClipId,
        /// Ids of the notes to humanize; every note when absent.
        ids: Option<Vec<u32>>,
        timing: u32,
        velocity: u8,
        seed: u32,
    },
    /// Split a clip in two at tick `at`: it keeps what comes before, and a
    /// new clip right after it on its track, named with the next free
    /// number, gets the rest from its start, its automation going on from
    /// the value at `at`.  A note crossing `at` stays in the first part and
    /// ends there; its scene cells keep the first part.  A clip placed on
    /// the Timeline is refused: split its placements there instead.
    SplitClip {
        clip: ClipId,
        at: u32,
    },
    SetTempo {
        bpm: f64,
    },
    /// From song position `tick` on (960 ticks per quarter note, counted from
    /// the start of the song chain, or of the timeline while it plays), play
    /// at `bpm`; null removes the change at that tick. Before the first
    /// change the project's tempo holds. Clips launched outside a song keep
    /// the project's tempo.
    SetTempoChange {
        #[schemars(range(min = 1))]
        tick: u32,
        bpm: Option<f64>,
        /// True reaches `bpm` on a straight line from the point before (the
        /// change before, or the project's tempo at the song's start), as an
        /// accelerando or ritardando; false jumps to it at `tick`; null keeps
        /// what the change had (a new one jumps).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ramp: Option<bool>,
    },
    SetMeter {
        num: u8,
        den: u8,
    },
    /// From bar `bar` of the song on (counted from 1, of the song chain, or
    /// of the timeline while it plays), play in `num`/`den`; both null remove
    /// the change at that bar. Bar 1 has the project's time signature
    /// (set_meter). Outside a song the project's time signature holds.
    SetMeterChange {
        #[schemars(range(min = 2))]
        bar: u32,
        num: Option<u8>,
        den: Option<u8>,
    },
    /// 0 = straight; 1 puts the off-beat sixteenth at 75 % of its pair.
    SetSwing {
        swing: f32,
    },
    /// Replace the project's brief: what was decided about this piece (genre, references,
    /// do and don't). Every agent reads it at the start of a turn. The text replaces the
    /// old one, so keep what still holds.
    SetBrief {
        text: String,
    },
    /// Set the key the piece is in: a root pitch class and a scale. Every
    /// agent is told it, and fold_to_scale moves notes into it. Null removes
    /// it.
    SetKey {
        key: Option<crate::model::Key>,
    },
    /// Move notes to the nearest pitch of the project's scale; a note
    /// halfway between two goes down. Refused while the project has no key.
    /// The notes keep their ids.
    FoldToScale {
        clip: ClipId,
        /// Ids of the notes to fold; every note when absent.
        ids: Option<Vec<u32>>,
    },
    /// Add the notes of a chord to a clip in one step: `root` is the MIDI
    /// note it is built on (60 = C4), the others stack above it as `quality`
    /// says. Every note starts at tick `at` of the clip and lasts `len`
    /// ticks.
    StampChord {
        clip: ClipId,
        at: u32,
        #[schemars(range(min = 1))]
        len: u32,
        #[schemars(range(max = 127))]
        root: u8,
        quality: crate::music::ChordQuality,
        /// MIDI velocity 1..=127.
        #[schemars(range(min = 1, max = 127))]
        velocity: u8,
    },
    Lock {
        target: LockTarget,
    },
    Unlock {
        target: LockTarget,
    },
    /// Loop this clip on its track from the transaction's bar line.
    LaunchClip {
        clip: ClipId,
    },
    StopClip {
        track: TrackId,
    },
    AddScene {
        name: String,
    },
    RenameScene {
        scene: SceneId,
        name: String,
    },
    RemoveScene {
        scene: SceneId,
    },
    /// Assign a clip belonging to this track, or clear its cell.
    SetSceneClip {
        scene: SceneId,
        track: TrackId,
        clip: Option<ClipId>,
    },
    /// Replace the ordered song chain in a single undoable edit.
    SetSong {
        slots: Vec<SongSlot>,
        looped: bool,
    },
    /// Launch the scene's occupied cells together on the next bar.
    LaunchScene {
        scene: SceneId,
    },
    /// Start the song chain from its first scene on the next bar.
    PlaySong,
    PlaceClip {
        clip: ClipId,
        start: u32,
        len: u32,
        /// Ticks of the clip already played where the placement starts, so
        /// it begins that far into its loop; default 0, from the clip's start.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<u32>,
    },
    RemovePlacement {
        track: TrackId,
        start: u32,
        /// When supplied, remove only the placement the caller observed at this tick.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected: Option<Placement>,
    },
    /// Split the placement that starts at tick `start` on the track in two
    /// at timeline tick `at`; the second goes on where the first stopped,
    /// so nothing sounds different but a note crossing `at`, which ends
    /// there.
    SplitPlacement {
        track: TrackId,
        start: u32,
        at: u32,
    },
    /// Join the track's placements from the one starting at tick `from` to
    /// the one starting at tick `to` into one new clip holding their notes
    /// as they sound (gaps stay silent, a note ends where its placement
    /// does, condition and chance are decided for each pass, a cut ratchet's
    /// repeats become notes), placed once in their stead.  Their clips
    /// stay.  Refused for a clip with automation, and for a note one clip
    /// cannot play alike: swung on another grid or cut between ticks.
    JoinPlacements {
        track: TrackId,
        from: u32,
        to: u32,
    },
    /// Make room on the timeline: from tick `at` on, placements, tempo
    /// changes, markers and the loop region move `len` ticks later, and a
    /// placement across `at` is split there.
    InsertTime {
        at: u32,
        #[schemars(range(min = 1))]
        len: u32,
    },
    /// Cut `len` ticks out of the timeline from tick `from`: what lies inside
    /// goes (markers too; a placement across an edge is cut there) and what
    /// follows moves earlier.  The tempo before the cut stays as it was, a
    /// ramp into it included; the tempo that played where the cut ends plays
    /// on from `from` (at the song's start, as the project's tempo).
    DeleteTime {
        from: u32,
        #[schemars(range(min = 1))]
        len: u32,
    },
    /// Name a point of the timeline (a locator), such as "Chorus" at a bar.
    AddMarker {
        tick: u32,
        name: String,
    },
    MoveMarker {
        marker: MarkerId,
        tick: u32,
    },
    RenameMarker {
        marker: MarkerId,
        name: String,
    },
    RemoveMarker {
        marker: MarkerId,
    },
    SetLoopRegion {
        region: Option<LoopRegion>,
    },
    /// Enable or disable Timeline looping without moving its punch range.
    SetLoopEnabled {
        enabled: bool,
    },
    AppendSection {
        scene: SceneId,
        bars: u16,
    },
    PlayTimeline,
    /// Append the channels of a base64-encoded Standard MIDI File to the project.
    ImportMidi {
        data: String,
    },
    BackToTimeline {
        track: TrackId,
    },
    Play,
    Stop,
    /// Arm a track to record what routes play on it while the song plays;
    /// each run of playing becomes a new clip on it.  No track stops
    /// recording.
    Record {
        track: Option<TrackId>,
    },
    /// Monitor a track independently of the other armed tracks. Play alone does not record.
    ArmTrack {
        track: TrackId,
        armed: bool,
    },
    /// Choose free MIDI inputs, one named port, or the track's existing routes.
    SetRecordInput {
        track: TrackId,
        input: crate::model::RecordInput,
    },
    /// Choose an audio device, channel and monitor mode. Clearing the input disarms the track.
    SetAudioInput {
        track: TrackId,
        input: Option<crate::model::AudioInput>,
    },
    /// Set input quantization and how to record over a playing clip.
    SetRecordSettings {
        settings: crate::model::RecordSettings,
    },
    /// Record armed tracks into this scene. Omit the scene to finish the pass.
    RecordScene {
        scene: Option<SceneId>,
    },
    /// Enable recording of writable Timeline lanes independently of note arming.
    ArmAutomation {
        armed: bool,
        #[serde(default)]
        punch_in: bool,
        #[serde(default)]
        punch_out: bool,
    },
    /// Move an armed Timeline control in its native units. Omit value to release it.
    TouchAutomation {
        track: TrackId,
        target: crate::model::LaneTarget,
        value: Option<f64>,
    },
    /// Record armed tracks at the Timeline playhead. Omit start to finish.
    RecordTimeline {
        start: Option<crate::model::TimelineRecord>,
    },
}

impl Command {
    pub(crate) fn remove_observed_placement(track: TrackId, placement: Placement) -> Self {
        Self::RemovePlacement {
            track,
            start: placement.start,
            expected: Some(placement),
        }
    }

    /// Whether the command changes the project (and so the undo history),
    /// rather than only what is playing.
    pub fn edits_project(&self) -> bool {
        !matches!(
            self,
            Command::RecoverAudio { .. }
                | Command::LaunchClip { .. }
                | Command::StopClip { .. }
                | Command::LaunchScene { .. }
                | Command::PlaySong
                | Command::PlayTimeline
                | Command::BackToTimeline { .. }
                | Command::Play
                | Command::Stop
                | Command::Record { .. }
                | Command::ArmTrack { .. }
                | Command::SetRecordInput { .. }
                | Command::SetAudioInput { .. }
                | Command::SetRecordSettings { .. }
                | Command::AuditionTake { .. }
                | Command::RecordScene { .. }
                | Command::RecordTimeline { .. }
                | Command::ArmAutomation { .. }
                | Command::TouchAutomation { .. }
        )
    }
}

/// Commands grouped into one step: all apply or none, one revision, one
/// undo entry, one log entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transaction {
    pub author: Author,
    pub label: String,
    pub at: At,
    pub cmds: Vec<Command>,
}

/// Something a transaction created.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Created {
    Scene(SceneId),
    Track(TrackId),
    Clip(ClipId),
    Insert(InsertId),
    Bus(BusId),
    Route(RouteId),
    Binding(BindingId),
    Marker(MarkerId),
}

/// Why a command was not applied.  Readable: agents get it back as text.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum Refusal {
    NoScene(SceneId),
    NoTrack(TrackId),
    NoClip(ClipId),
    Locked(LockTarget),
    NotYours { track: TrackId, owner: String },
    UserOnly,
    Invalid(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::NoTrack(id) => write!(f, "there is no {id}"),
            Refusal::NoScene(id) => write!(f, "there is no scene {}", id.0),
            Refusal::NoClip(id) => write!(f, "there is no {id}"),
            Refusal::Locked(LockTarget::Track(id)) => {
                write!(f, "{id} is locked: only the user may change it")
            }
            Refusal::Locked(LockTarget::Clip(id)) => {
                write!(f, "{id} is locked: only the user may change it")
            }
            Refusal::Locked(LockTarget::Param { track, id }) => {
                write!(f, "parameter {id} on {track} is locked")
            }
            Refusal::NotYours { track, owner } => {
                write!(f, "{track} belongs to {owner}; only {owner} may write it")
            }
            Refusal::UserOnly => write!(f, "only the user may lock and unlock"),
            Refusal::Invalid(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for Refusal {}

fn invalid<T>(why: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal::Invalid(why.into()))
}

/// Check that no lock keeps `author` from `track` (and `clip` on it).
fn unlocked(
    project: &Project,
    author: &Author,
    track: &Track,
    clip: Option<ClipId>,
) -> Result<(), Refusal> {
    if *author == Author::User {
        return Ok(());
    }
    let lock = LockTarget::Track(track.id);
    if project.is_locked(lock) {
        return Err(Refusal::Locked(lock));
    }
    if let Some(clip) = clip.map(LockTarget::Clip)
        && project.is_locked(clip)
    {
        return Err(Refusal::Locked(clip));
    }
    Ok(())
}

/// Check that `author` may launch `track`'s clip or place it in the song.
///
/// Ownership protects what a track contains, not what plays or where it
/// sits in the arrangement.  An agent that owns no track (the Producer)
/// may therefore launch and arrange the players' tracks.  A player, an
/// agent that owns tracks, may do so only with its own.  Locks hold for
/// both.
fn arrangeable(
    project: &Project,
    author: &Author,
    track: &Track,
    clip: Option<ClipId>,
) -> Result<(), Refusal> {
    let is_player = matches!(author, Author::Agent(name)
        if project.tracks.iter().any(|t| t.owner.as_ref() == Some(name)));
    if is_player {
        writable(project, author, track, clip)
    } else {
        unlocked(project, author, track, clip)
    }
}

/// Check that `author` may change `track` (and `clip` on it).
fn writable(
    project: &Project,
    author: &Author,
    track: &Track,
    clip: Option<ClipId>,
) -> Result<(), Refusal> {
    unlocked(project, author, track, clip)?;
    if let (Author::Agent(name), Some(owner)) = (author, &track.owner)
        && name != owner
    {
        return Err(Refusal::NotYours {
            track: track.id,
            owner: owner.clone(),
        });
    }
    Ok(())
}

/// A note spec checked against its clip and given an id.
fn make_note(spec: &NoteSpec, id: u32, clip_len: u32) -> Result<Note, Refusal> {
    let vel = spec.vel.unwrap_or(100);
    let prob = spec.prob.unwrap_or(1.0);
    let ratchet = spec.ratchet.unwrap_or(1);
    let cond = spec.cond.unwrap_or_default();
    if spec.pitch > 127 {
        return invalid(format!("pitch {} is above 127", spec.pitch));
    }
    if !(1..=127).contains(&vel) {
        return invalid(format!("velocity {vel} is outside 1..=127"));
    }
    if !(0.0..=1.0).contains(&prob) {
        return invalid(format!("probability {prob} is outside 0..=1"));
    }
    if !(1..=8).contains(&ratchet) {
        return invalid(format!("ratchet {ratchet} is outside 1..=8"));
    }
    if !(1..=16).contains(&cond.b) || !(1..=cond.b).contains(&cond.a) {
        return invalid(format!(
            "condition {}:{} needs 1 <= a <= b <= 16",
            cond.a, cond.b
        ));
    }
    if spec.len == 0 {
        return invalid("a note needs a length of at least one tick");
    }
    if spec.start >= clip_len {
        return invalid(format!(
            "a note starts at tick {}, past the clip's length of {clip_len}",
            spec.start
        ));
    }
    Ok(Note {
        id,
        start: spec.start,
        len: spec.len,
        pitch: spec.pitch,
        vel,
        prob,
        ratchet,
        cond,
    })
}

fn sort_notes(notes: &mut [Note]) {
    notes.sort_by_key(|n| (n.start, n.pitch, n.id));
}

/// `clip` with `specs` added to `keep`.
fn with_notes(clip: &Clip, keep: Vec<Note>, specs: &[NoteSpec]) -> Result<Clip, Refusal> {
    let mut next = clip.next_note;
    let mut notes = keep;
    for spec in specs {
        notes.push(make_note(spec, next, clip.len)?);
        next += 1;
    }
    sort_notes(&mut notes);
    Ok(Clip {
        notes: Arc::new(notes),
        next_note: next,
        ..clip.clone()
    })
}

/// Replace track `id` with `f` of it.
fn edit_track(
    mut project: Project,
    id: TrackId,
    f: impl FnOnce(Track) -> Result<Track, Refusal>,
) -> Result<Project, Refusal> {
    let at = project
        .tracks
        .iter()
        .position(|t| t.id == id)
        .ok_or(Refusal::NoTrack(id))?;
    let track = Track::clone(&project.tracks[at]);
    let edited = f(track)?;
    edited.check_kind().map_err(Refusal::Invalid)?;
    project.tracks[at] = Arc::new(edited);
    Ok(project)
}

fn edit_instrument(
    project: Project,
    track: TrackId,
    plugin: &str,
    edit: impl FnOnce(&mut Instrument),
) -> Result<Project, Refusal> {
    edit_track(project, track, |mut t| {
        let Some(slot) = t.instrument.as_mut().filter(|i| i.plugin == plugin) else {
            return invalid(format!("track {} does not use {plugin}", track.0));
        };
        edit(slot);
        Ok(t)
    })
}

/// Replace clip `id` with `f` of it, after checking `author` may.
fn edit_clip(
    project: Project,
    author: &Author,
    id: ClipId,
    f: impl FnOnce(&Clip) -> Result<Clip, Refusal>,
) -> Result<Project, Refusal> {
    let (track, _) = project.clip(id).ok_or(Refusal::NoClip(id))?;
    writable(&project, author, track, Some(id))?;
    let track = track.id;
    edit_track(project, track, |mut t| {
        let at = t
            .clips
            .iter()
            .position(|c| c.id == id)
            .expect("found above");
        t.clips[at] = Arc::new(f(&t.clips[at])?);
        Ok(t)
    })
}

/// Only comp edits may replace the material assembled from the recorded passes.
fn edit_content(
    project: Project,
    author: &Author,
    id: ClipId,
    f: impl FnOnce(&Clip) -> Result<Clip, Refusal>,
) -> Result<Project, Refusal> {
    edit_clip(project, author, id, |clip| {
        if clip.audio.is_some() {
            return invalid(format!("{id} needs an audio edit"));
        }
        if clip.comp.is_some() {
            return invalid(format!(
                "flatten {id} before editing its length, notes or MIDI"
            ));
        }
        f(clip)
    })
}

fn empty_clip(id: ClipId, name: String, len: u32) -> Clip {
    Clip {
        allocation: Default::default(),
        id,
        name,
        len,
        notes: Arc::default(),
        next_note: 1,
        automation: Vec::new(),
        midi: Arc::default(),
        comp: None,
        audio: None,
    }
}

fn append_clip(mut project: Project, track: TrackId, clip: Clip) -> Result<Project, Refusal> {
    project.next_id += 1;
    edit_track(project, track, |mut t| {
        t.clips.push(Arc::new(clip));
        Ok(t)
    })
}

/// The track `id`, after checking `author` may change it.
pub(crate) fn writable_track<'p>(
    project: &'p Project,
    author: &Author,
    id: TrackId,
) -> Result<&'p Arc<Track>, Refusal> {
    let track = project.track(id).ok_or(Refusal::NoTrack(id))?;
    writable(project, author, track, None)?;
    Ok(track)
}

/// Replacing a plugin also replaces its parameter IDs.
fn remove_param_locks(
    project: &mut Project,
    author: &Author,
    track: TrackId,
) -> Result<(), Refusal> {
    let belongs =
        |lock: &LockTarget| matches!(lock, LockTarget::Param { track: t, .. } if *t == track);
    if *author != Author::User
        && let Some(lock) = project.locks.iter().copied().find(belongs)
    {
        return Err(Refusal::Locked(lock));
    }
    project.locks.retain(|l| !belongs(l));
    Ok(())
}

/// Apply one command.  `at_tick` is the song tick the change takes effect
/// at; a launched clip starts its first pass there.
pub fn apply(
    session: Session,
    cmd: &Command,
    author: &Author,
    at_tick: u64,
) -> Result<(Session, Option<Created>), Refusal> {
    let Session {
        mut project,
        mut perf,
    } = session;
    let locked = project
        .tracks
        .iter()
        .any(|t| t.frozen.is_some())
        .then(|| project.clone());
    let was_playing = perf.playing;
    let pass = perf.scene_pass.clone();
    if perf.audition.is_some()
        && matches!(
            cmd,
            Command::Play
                | Command::Stop
                | Command::PlaySong
                | Command::PlayTimeline
                | Command::LaunchScene { .. }
                | Command::LaunchClip { .. }
                | Command::BackToTimeline { .. }
                | Command::StopClip { .. }
        )
    {
        if author.automated() {
            return invalid("only the user may stop a take audition");
        }
        perf.end_audition();
    }
    let timeline = perf.timeline_pass.clone();
    let mut created = None;
    match cmd {
        Command::AddTrack { name, role }
        | Command::AddAudioTrack { name, role }
        | Command::InsertTrack { name, role, .. } => {
            let at = if let Command::InsertTrack { before, .. } = cmd {
                project
                    .tracks
                    .iter()
                    .position(|t| t.id == *before)
                    .ok_or(Refusal::NoTrack(*before))?
            } else {
                project.tracks.len()
            };
            let parent = project.tracks.get(at).and_then(|t| t.parent);
            if let Some(group) = parent {
                writable_track(&project, author, group)?;
            }
            let id = TrackId(project.next_id);
            project.next_id += 1;
            let track = Track {
                kind: if matches!(cmd, Command::AddAudioTrack { .. }) {
                    crate::model::TrackKind::Audio
                } else {
                    crate::model::TrackKind::Midi
                },
                parent,
                color: TrackColors::of(&project.tracks).take(),
                ..Track::new(id, name.clone(), role.unwrap_or_default())
            };
            project.tracks.insert(at, Arc::new(track));
            created = Some(Created::Track(id));
        }
        Command::GroupTracks { tracks, name } => {
            let group = groups::group(&mut project, &perf, author, tracks, name)?;
            created = Some(Created::Track(group));
        }
        Command::SetTrackGroup { track, group } => {
            groups::move_track(&mut project, &perf, author, *track, *group)?;
            project.signal_layers().map_err(Refusal::Invalid)?;
        }
        Command::RemoveTrack { track } => {
            let t = writable_track(&project, author, *track)?;
            if let Some(parent) = t.parent {
                writable_track(&project, author, parent)?;
            }
            if author.automated() && perf.armed(*track) {
                return invalid("only the user may remove an armed track");
            }
            perf.retain_inputs(|id| id != *track);
            for clip in &t.clips {
                writable(&project, author, t, Some(clip.id))?;
            }
            let clips: Vec<ClipId> = t.clips.iter().map(|c| c.id).collect();
            if t.is_group() {
                groups::promote(&mut project, &perf, author, *track)?;
            }
            remove_param_locks(&mut project, author, *track)?;
            mixer::disconnect(&mut project, author, StripRef::Track { track: *track })?;
            project.tracks.retain(|t| t.id != *track);
            project.modulators.retain(|m| m.track != *track);
            for scene in &mut project.scenes {
                if scene.clips.contains_key(track) {
                    Arc::make_mut(scene).clips.remove(track);
                }
            }
            if let Some(song) = &mut perf.song {
                song.overrides.remove(track);
            }
            project.locks.retain(|l| match l {
                LockTarget::Track(id) => id != track,
                LockTarget::Clip(id) => !clips.contains(id),
                LockTarget::Param { .. } => true,
            });
            perf.active.remove(track);
        }
        Command::CommitRender {
            track,
            render,
            replace,
        } => {
            project = freeze::commit(project, &mut perf, author, *track, render, *replace)?;
        }
        Command::UnfreezeTrack { track } => {
            let t = writable_track(&project, author, *track)?;
            for clip in &t.clips {
                writable(&project, author, t, Some(clip.id))?;
            }
            project = edit_track(project, *track, |mut t| {
                if t.frozen.take().is_none() {
                    return invalid("the track is not frozen");
                }
                Ok(t)
            })?;
        }
        Command::RenameTrack { track, name } => {
            writable_track(&project, author, *track)?;
            project = edit_track(project, *track, |t| {
                Ok(Track {
                    name: name.clone(),
                    ..t
                })
            })?;
        }
        Command::SetTrackColor { track, color } => {
            writable_track(&project, author, *track)?;
            Track::check_color(*color).map_err(Refusal::Invalid)?;
            project = edit_track(project, *track, |t| Ok(Track { color: *color, ..t }))?;
        }
        Command::SetRole { track, role } => {
            writable_track(&project, author, *track)?;
            project = edit_track(project, *track, |t| Ok(Track { role: *role, ..t }))?;
        }
        Command::SetDrumMap { track, drums } => {
            writable_track(&project, author, *track)?;
            let drums = drum_map(drums).map_err(Refusal::Invalid)?;
            project = edit_track(project, *track, |t| Ok(Track { drums, ..t }))?;
        }
        Command::SetOwner { track, owner } => {
            // The usual check does the work: locked tracks stay as they are,
            // and an agent cannot take a track that belongs to another.
            writable_track(&project, author, *track)?;
            let owner = owner.as_ref().map(|name| name.trim().to_string());
            if owner.as_ref().is_some_and(String::is_empty) {
                return invalid("an owner needs a name");
            }
            project = edit_track(project, *track, |mut t| {
                if t.owner != owner {
                    t.assignment = Arc::default();
                    t.owner = owner;
                }
                Ok(t)
            })?;
        }
        Command::SetStyle { player, style } => {
            // Existing style keys from imported projects are exact. A trimmed
            // spelling can name another player altogether.
            let player = if project.styles.contains_key(player) {
                player.as_str()
            } else {
                player.trim()
            };
            if player.is_empty() {
                return invalid("a style needs the player's name");
            }
            let style = style.as_deref().map(str::trim).filter(|s| !s.is_empty());
            if style.is_some_and(|s| s.chars().count() > STYLE_MAX) {
                return invalid(format!("a style is limited to {STYLE_MAX} characters"));
            }
            match style {
                Some(style) => project.styles.insert(player.into(), style.into()),
                None => project.styles.remove(player),
            };
        }
        Command::SetInstrument { track, plugin } => {
            let current = writable_track(&project, author, *track)?
                .instrument
                .as_ref();
            if current.map(|i| &i.plugin) != plugin.as_ref() {
                remove_param_locks(&mut project, author, *track)?;
                project.modulators.retain(|m| {
                    m.track != *track
                        || !matches!(
                            m.target,
                            crate::model::ModTarget::Param { insert: None, .. }
                        )
                });
                let instrument = plugin.clone().map(Instrument::new);
                project = edit_track(project, *track, |mut t| {
                    t.automation_lanes.retain(|lane| {
                        !matches!(
                            lane.target,
                            crate::model::LaneTarget::Parameter { insert: None, .. }
                        )
                    });
                    t.instrument = instrument;
                    Ok(t)
                })?;
            }
        }
        Command::BypassInstrument {
            track,
            plugin,
            bypass,
        } => {
            writable_track(&project, author, *track)?;
            project = edit_instrument(project, *track, plugin, |slot| slot.bypass = *bypass)?;
        }
        Command::SetParam {
            track,
            plugin,
            id,
            value,
        } => {
            writable_track(&project, author, *track)?;
            let lock = LockTarget::Param {
                track: *track,
                id: *id,
            };
            if *author != Author::User && project.is_locked(lock) {
                return Err(Refusal::Locked(lock));
            }
            if !value.is_finite() {
                return invalid("a parameter value must be finite");
            }
            project = edit_instrument(project, *track, plugin, |slot| {
                slot.params.insert(*id, *value);
            })?;
        }
        Command::SetMix {
            track,
            gain,
            pan,
            mute,
            solo,
        } => {
            let t = writable_track(&project, author, *track)?;
            let mix = crate::model::StripMix {
                gain: gain.unwrap_or(t.mix.gain),
                pan: pan.unwrap_or(t.mix.pan),
                mute: mute.unwrap_or(t.mix.mute),
                solo: solo.unwrap_or(t.mix.solo),
            };
            if !(0.0..=2.0).contains(&mix.gain) || !(-1.0..=1.0).contains(&mix.pan) {
                return invalid("gain must be 0..=2 and pan must be -1..=1");
            }
            project = edit_track(project, *track, |t| Ok(Track { mix, ..t }))?;
        }
        Command::SetMidiOut {
            track,
            port,
            channel,
        } => {
            writable_track(&project, author, *track)?;
            let channel = channel.unwrap_or(0);
            if channel > 15 {
                return invalid(format!("MIDI channel {channel} is outside 0..=15"));
            }
            let midi_out = port.as_ref().map(|port| MidiOut {
                port: port.clone(),
                channel,
            });
            project = edit_track(project, *track, |t| Ok(Track { midi_out, ..t }))?;
        }
        Command::AddClip {
            track,
            name,
            bars,
            notes,
            launch,
        } => {
            writable_track(&project, author, *track)?;
            let bars = bars.unwrap_or(1);
            let len = u64::from(bars) * u64::from(project.tempo.bar_ticks());
            if bars == 0 || len > u64::from(MAX_CLIP_TICKS) {
                return invalid(format!("a clip of {bars} bars is too short or too long"));
            }
            let id = ClipId(project.next_id);
            let empty = empty_clip(
                id,
                name.clone().unwrap_or_else(|| format!("Clip {}", id.0)),
                len as u32,
            );
            let clip = with_notes(&empty, Vec::new(), notes.as_deref().unwrap_or(&[]))?;
            project = append_clip(project, *track, clip)?;
            if launch.unwrap_or(false) {
                timeline::use_if_arranged(&project, &mut perf);
                perf.take_over(*track);
                perf.active.insert(
                    *track,
                    Active {
                        clip: id,
                        launch: at_tick,
                    },
                );
            }
            created = Some(Created::Clip(id));
        }
        Command::AuditionTake { clip, take } => {
            comp::audition(&project, &mut perf, author, *clip, *take, at_tick)?;
        }
        Command::AddAudioClip {
            track,
            name,
            len,
            audio,
        } => {
            writable_track(&project, author, *track)?;
            if *len == 0 || audio.media.pcm().is_none() {
                return invalid("an audio clip needs a length and a prepared source");
            }
            audio.check(*len).map_err(Refusal::Invalid)?;
            let id = ClipId(project.next_id);
            let mut clip = empty_clip(id, name.clone(), *len);
            clip.audio = Some(audio.clone());
            project = append_clip(project, *track, clip)?;
            created = Some(Created::Clip(id));
        }
        Command::ReplaceAudio { clip, media } => {
            project = edit_clip(project, author, *clip, |c| {
                let Some(audio) = &c.audio else {
                    return invalid("choose an audio clip");
                };
                if c.has_takes() {
                    return invalid(
                        "restore the original recording or flatten the comp before replacing it",
                    );
                }
                if audio.media.pcm().is_some() || media.pcm().is_none() {
                    return invalid("choose a missing source and a prepared replacement");
                }
                let replacement = crate::model::AudioClip {
                    media: media.clone(),
                    start: 0,
                    end: media.frames,
                    warp: None,
                    ..audio.as_ref().clone()
                };
                replacement.check(c.len).map_err(Refusal::Invalid)?;
                Ok(Clip {
                    audio: Some(Arc::new(replacement)),
                    ..c.clone()
                })
            })?;
        }
        Command::RecoverAudio { media } => {
            if media.pcm().is_none() || !project.recover_audio(media) {
                return invalid("the missing source changed");
            }
        }
        Command::RecordAudioTakes {
            timing,
            track,
            name,
            len,
            takes,
        } => {
            if author.automated() {
                return invalid("only the user may record takes");
            }
            writable_track(&project, author, *track)?;
            let id = ClipId(project.next_id);
            let clip = comp::record_audio(id, name, *len, takes, timing.clone())?;
            project = append_clip(project, *track, clip)?;
            created = Some(Created::Clip(id));
        }
        Command::RecordTakes {
            track,
            name,
            len,
            takes,
        } => {
            if author.automated() {
                return invalid("only the user may record takes");
            }
            writable_track(&project, author, *track)?;
            let id = ClipId(project.next_id);
            let clip = comp::record(id, name, *len, takes)?;
            project = append_clip(project, *track, clip)?;
            created = Some(Created::Clip(id));
        }
        Command::PickTake {
            clip,
            take,
            from,
            to,
        } => {
            project = edit_clip(project, author, *clip, |c| comp::pick(c, *take, *from, *to))?;
        }
        Command::DeleteTake { clip, take } => {
            project = edit_clip(project, author, *clip, |c| comp::delete(c, *take))?;
        }
        Command::FlattenComp { clip } => {
            project = edit_clip(project, author, *clip, |c| {
                if c.comp.is_none() {
                    return invalid(format!("{clip} has no takes"));
                }
                Ok(Clip {
                    comp: None,
                    ..c.clone()
                })
            })?;
        }
        Command::RemoveClip { clip } => {
            let (track, _) = project.clip(*clip).ok_or(Refusal::NoClip(*clip))?;
            writable(&project, author, track, Some(*clip))?;
            let track = track.id;
            project = edit_track(project, track, |mut t| {
                t.clips.retain(|c| c.id != *clip);
                t.timeline.retain(|p| p.clip != *clip);
                Ok(t)
            })?;
            project.locks.remove(&LockTarget::Clip(*clip));
            for scene in &mut project.scenes {
                if scene.clips.get(&track) == Some(clip) {
                    Arc::make_mut(scene).clips.remove(&track);
                }
            }
            if perf.active.get(&track).is_some_and(|a| a.clip == *clip) {
                perf.active.remove(&track);
            }
        }
        Command::RenameClip { clip, name } => {
            project = edit_clip(project, author, *clip, |c| {
                Ok(Clip {
                    name: name.clone(),
                    ..c.clone()
                })
            })?;
        }
        Command::EditAudioClip {
            clip,
            start,
            end,
            gain,
            reverse,
            looped,
            fade_in,
            fade_out,
        } => {
            project = edit_clip(project, author, *clip, |c| {
                let mut edited = c.clone();
                let Some(audio) = &mut edited.audio else {
                    return invalid(format!("{clip} is not an audio clip"));
                };
                let audio = Arc::make_mut(audio);
                audio.start = start.unwrap_or(audio.start);
                audio.end = end.unwrap_or(audio.end);
                audio.gain = gain.unwrap_or(audio.gain);
                audio.reverse = reverse.unwrap_or(audio.reverse);
                audio.looped = looped.unwrap_or(audio.looped);
                audio.fade_in = fade_in.unwrap_or(audio.fade_in);
                audio.fade_out = fade_out.unwrap_or(audio.fade_out);
                audio.check(c.len).map_err(Refusal::Invalid)?;
                Ok(edited)
            })?;
        }
        Command::SetAudioWarp { clip, warp } => {
            project = edit_clip(project, author, *clip, |c| {
                let mut edited = c.clone();
                let Some(audio) = &mut edited.audio else {
                    return invalid(format!("{clip} is not an audio clip"));
                };
                warp.check(&audio.media).map_err(Refusal::Invalid)?;
                Arc::make_mut(audio).warp = Some(warp.clone());
                Ok(edited)
            })?;
        }
        Command::SetClipLength { clip, len } => {
            if *len == 0 || *len > MAX_CLIP_TICKS {
                return invalid(format!("clip length {len} is outside 1..={MAX_CLIP_TICKS}"));
            }
            project = edit_content(project, author, *clip, |c| {
                let notes: Vec<Note> = c.notes.iter().filter(|n| n.start < *len).copied().collect();
                Ok(Clip {
                    len: *len,
                    notes: Arc::new(notes),
                    ..c.clone()
                })
            })?;
        }
        Command::WriteNotes { clip, notes } => {
            project = edit_content(project, author, *clip, |c| with_notes(c, Vec::new(), notes))?;
        }
        Command::AddNotes { clip, notes } => {
            project = edit_content(project, author, *clip, |c| {
                with_notes(c, c.notes.to_vec(), notes)
            })?;
        }
        Command::RemoveNotes { clip, ids } => {
            project = edit_content(project, author, *clip, |c| {
                if let Some(missing) = ids.iter().find(|id| !c.notes.iter().any(|n| n.id == **id)) {
                    return invalid(format!("{} has no note {missing}", c.id));
                }
                let notes = c.notes.iter().filter(|n| !ids.contains(&n.id)).copied();
                Ok(Clip {
                    notes: Arc::new(notes.collect()),
                    ..c.clone()
                })
            })?;
        }
        Command::MoveNotes {
            clip,
            ids,
            ticks,
            semitones,
        } => {
            project = edit_content(project, author, *clip, |c| {
                let mut notes = c.notes.to_vec();
                for id in ids {
                    let Some(note) = notes.iter_mut().find(|n| n.id == *id) else {
                        return invalid(format!("{} has no note {id}", c.id));
                    };
                    let start = i64::from(note.start) + ticks;
                    let pitch = i32::from(note.pitch) + semitones;
                    if !(0..i64::from(c.len)).contains(&start) {
                        return invalid(format!("note {id} would start outside the clip"));
                    }
                    if !(0..=127).contains(&pitch) {
                        return invalid(format!("note {id} would leave the MIDI range"));
                    }
                    note.start = start as u32;
                    note.pitch = pitch as u8;
                }
                sort_notes(&mut notes);
                Ok(Clip {
                    notes: Arc::new(notes),
                    ..c.clone()
                })
            })?;
        }
        Command::EditNotes {
            clip,
            ids,
            len,
            vel,
            prob,
            ratchet,
            cond,
        } => {
            project = edit_content(project, author, *clip, |c| {
                let mut notes = c.notes.to_vec();
                for id in ids {
                    let Some(note) = notes.iter_mut().find(|n| n.id == *id) else {
                        return invalid(format!("{} has no note {id}", c.id));
                    };
                    let spec = NoteSpec {
                        start: note.start,
                        len: len.unwrap_or(note.len),
                        pitch: note.pitch,
                        vel: Some(vel.unwrap_or(note.vel)),
                        prob: Some(prob.unwrap_or(note.prob)),
                        ratchet: Some(ratchet.unwrap_or(note.ratchet)),
                        cond: Some(cond.unwrap_or(note.cond)),
                    };
                    *note = make_note(&spec, *id, c.len)?;
                }
                Ok(Clip {
                    notes: Arc::new(notes),
                    ..c.clone()
                })
            })?;
        }
        Command::SetTempoChange { tick, bpm, ramp } => {
            if *tick == 0 {
                return invalid(
                    "a tempo change starts after the song's start: set_tempo sets the tempo there",
                );
            }
            let at = project.tempo_changes.partition_point(|c| c.tick < *tick);
            let here = project
                .tempo_changes
                .get(at)
                .filter(|c| c.tick == *tick)
                .is_some();
            match bpm {
                Some(bpm) if !(20.0..=400.0).contains(bpm) => {
                    return invalid(format!("tempo {bpm} is outside 20..=400 BPM"));
                }
                Some(bpm) if here => {
                    let change = &mut project.tempo_changes[at];
                    change.bpm = *bpm;
                    change.ramp = ramp.unwrap_or(change.ramp);
                }
                Some(bpm) => project.tempo_changes.insert(
                    at,
                    crate::model::TempoChange {
                        tick: *tick,
                        bpm: *bpm,
                        ramp: ramp.unwrap_or(false),
                    },
                ),
                None if here => {
                    project.tempo_changes.remove(at);
                }
                None => return invalid(format!("there is no tempo change at tick {tick}")),
            }
        }
        Command::SetTempo { bpm } => {
            if !(20.0..=400.0).contains(bpm) {
                return invalid(format!("tempo {bpm} is outside 20..=400 BPM"));
            }
            project.tempo = Tempo {
                bpm: *bpm,
                ..project.tempo
            };
        }
        Command::SetMeter { num, den } => {
            if !(1..=32).contains(num) || ![1, 2, 4, 8, 16].contains(den) {
                return invalid(format!("{num}/{den} is not a time signature"));
            }
            project.tempo = Tempo {
                num: *num,
                den: *den,
                ..project.tempo
            };
        }
        Command::SetMeterChange { bar, num, den } => {
            if *bar < 2 {
                return invalid(
                    "a meter change starts after bar 1: set_meter sets the time signature there",
                );
            }
            let at = project.meter_changes.partition_point(|c| c.bar < *bar);
            let here = (project.meter_changes.get(at)).is_some_and(|c| c.bar == *bar);
            match (num, den) {
                (Some(num), Some(den))
                    if !(1..=32).contains(num) || ![1, 2, 4, 8, 16].contains(den) =>
                {
                    return invalid(format!("{num}/{den} is not a time signature"));
                }
                (Some(num), Some(den)) => {
                    let change = crate::model::MeterChange {
                        bar: *bar,
                        num: *num,
                        den: *den,
                    };
                    match here {
                        true => project.meter_changes[at] = change,
                        false => project.meter_changes.insert(at, change),
                    }
                }
                (None, None) if here => {
                    project.meter_changes.remove(at);
                }
                (None, None) => return invalid(format!("there is no meter change at bar {bar}")),
                _ => return invalid("a time signature needs both num and den"),
            }
        }
        Command::SetSwing { swing } => {
            if !(0.0..=1.0).contains(swing) {
                return invalid(format!("swing {swing} is outside 0..=1"));
            }
            project.tempo = Tempo {
                swing: *swing,
                ..project.tempo
            };
        }
        Command::SetBrief { text } => {
            if text.chars().count() > BRIEF_MAX {
                return invalid(format!("the brief is limited to {BRIEF_MAX} characters"));
            }
            project.brief = text.trim().to_string();
        }
        Command::SetKey { key } => {
            if let Some(key) = key {
                key.check().map_err(Refusal::Invalid)?;
            }
            project.key = *key;
        }
        Command::Lock { target } | Command::Unlock { target } => {
            if *author != Author::User {
                return Err(Refusal::UserOnly);
            }
            match target {
                LockTarget::Param { track, .. } if project.track(*track).is_none() => {
                    return Err(Refusal::NoTrack(*track));
                }
                LockTarget::Track(id) if project.track(*id).is_none() => {
                    return Err(Refusal::NoTrack(*id));
                }
                LockTarget::Clip(id) if project.clip(*id).is_none() => {
                    return Err(Refusal::NoClip(*id));
                }
                _ => {}
            }
            if matches!(cmd, Command::Lock { .. }) {
                project.locks.insert(*target);
            } else {
                project.locks.remove(target);
            }
        }
        Command::AddScene { name } => {
            let id = SceneId(project.next_id);
            project.next_id += 1;
            project.scenes.push(Arc::new(Scene {
                id,
                allocation: Default::default(),
                name: name.clone(),
                clips: Default::default(),
            }));
            created = Some(Created::Scene(id));
        }
        Command::RenameScene { scene, name } => {
            let row = project.scene_mut(*scene).ok_or(Refusal::NoScene(*scene))?;
            row.name.clone_from(name);
        }
        Command::RemoveScene { scene } => {
            let row = project.scene(*scene).ok_or(Refusal::NoScene(*scene))?;
            for (&track, &clip) in &row.clips {
                let t = project.track(track).ok_or(Refusal::NoTrack(track))?;
                writable(&project, author, t, Some(clip))?;
            }
            project.scenes.retain(|s| s.id != *scene);
            if project.song.slots.iter().any(|s| s.scene == *scene) {
                Arc::make_mut(&mut project.song)
                    .slots
                    .retain(|s| s.scene != *scene);
            }
            if project.song.slots.is_empty() && perf.song.take_if(|s| !s.timeline).is_some() {
                perf.playing = false;
            }
        }
        Command::SetSceneClip { scene, track, clip } => {
            let t = writable_track(&project, author, *track)?;
            let previous = project
                .scene(*scene)
                .ok_or(Refusal::NoScene(*scene))?
                .clips
                .get(track)
                .copied();
            writable(&project, author, t, previous)?;
            if let Some(id) = clip {
                if !t.clips.iter().any(|c| c.id == *id) {
                    return invalid(format!("{id} does not belong to {track}"));
                }
                writable(&project, author, t, Some(*id))?;
                project
                    .scene_mut(*scene)
                    .ok_or(Refusal::NoScene(*scene))?
                    .clips
                    .insert(*track, *id);
            } else {
                project
                    .scene_mut(*scene)
                    .ok_or(Refusal::NoScene(*scene))?
                    .clips
                    .remove(track);
            }
        }
        Command::SetSong { slots, looped } => {
            for s in slots {
                if s.bars == 0 {
                    return invalid("a song slot needs at least one bar");
                }
                if project.scene(s.scene).is_none() {
                    return Err(Refusal::NoScene(s.scene));
                }
            }
            project.song = Arc::new(Song {
                slots: slots.clone(),
                looped: *looped,
            });
            if slots.is_empty() && perf.song.take_if(|s| !s.timeline).is_some() {
                perf.playing = false;
            }
        }
        Command::LaunchScene { scene } => {
            let row = project.scene(*scene).ok_or(Refusal::NoScene(*scene))?;
            timeline::use_if_arranged(&project, &mut perf);
            for (&id, &clip) in &row.clips {
                let t = project.track(id).ok_or(Refusal::NoTrack(id))?;
                arrangeable(&project, author, t, Some(clip))?;
                perf.take_over(id);
                perf.active.insert(
                    id,
                    Active {
                        clip,
                        launch: at_tick,
                    },
                );
            }
            perf.playing = true;
        }
        Command::PlaySong => {
            if project.song.slots.is_empty() {
                return invalid("the song chain is empty");
            }
            perf.song = Some(SongTransport {
                start: at_tick,
                timeline: false,
                overrides: Default::default(),
            });
            perf.playing = true;
        }
        Command::PlaceClip {
            clip,
            start,
            len,
            offset,
        } => {
            timeline::place(
                &mut project,
                author,
                Placement {
                    clip: *clip,
                    start: *start,
                    len: *len,
                    offset: offset.unwrap_or(0),
                },
            )?;
        }
        Command::RemovePlacement {
            track,
            start,
            expected,
        } => {
            let t = writable_track(&project, author, *track)?;
            let p = t
                .timeline
                .iter()
                .find(|p| p.start == *start)
                .ok_or_else(|| Refusal::Invalid("no placement at that tick".into()))?;
            if expected.as_ref().is_some_and(|seen| seen != p) {
                return invalid(format!("the placement at tick {start} on {track} changed"));
            }
            writable(&project, author, t, Some(p.clip))?;
            project = edit_track(project, *track, |mut t| {
                t.timeline.retain(|p| p.start != *start);
                Ok(t)
            })?;
        }
        Command::SplitPlacement { track, start, at } => {
            timeline::split(&mut project, author, *track, *start, *at)?;
        }
        Command::JoinPlacements { track, from, to } => {
            let clip = timeline::join(&mut project, author, *track, *from, *to)?;
            created = Some(Created::Clip(clip));
        }
        Command::InsertTime { at, len } => timeline::insert_time(&mut project, author, *at, *len)?,
        Command::DeleteTime { from, len } => {
            timeline::delete_time(&mut project, author, *from, *len)?;
        }
        Command::AddMarker { .. }
        | Command::MoveMarker { .. }
        | Command::RenameMarker { .. }
        | Command::RemoveMarker { .. } => created = timeline::marker(&mut project, cmd)?,
        Command::SetLoopRegion { region } => {
            if region.is_some_and(|r| r.start >= r.end) {
                return invalid("the loop end must follow the start");
            }
            if region.is_none() || project.loop_region.is_none() {
                project.loop_disabled = false;
            }
            project.loop_region = *region;
        }
        Command::SetLoopEnabled { enabled } => {
            if project.loop_region.is_none() {
                return invalid("draw a loop range on the Timeline first");
            }
            project.loop_disabled = !enabled;
        }
        Command::AppendSection { scene, bars } => {
            timeline::append(&mut project, author, *scene, *bars)?;
        }
        Command::PlayTimeline => {
            perf.song = Some(SongTransport {
                timeline: true,
                start: at_tick,
                ..Default::default()
            });
            perf.active.clear();
            perf.playing = true;
        }
        Command::ImportMidi { data } => {
            crate::midi::file::import(&mut project, data).map_err(Refusal::Invalid)?;
        }
        Command::BackToTimeline { track } => {
            writable_track(&project, author, *track)?;
            let Some(song) = perf.song.as_mut().filter(|s| s.timeline) else {
                return invalid("the timeline is not selected");
            };
            song.overrides.remove(track);
            perf.active.remove(track);
        }
        Command::LaunchClip { clip } => {
            let (track, _) = project.clip(*clip).ok_or(Refusal::NoClip(*clip))?;
            writable(&project, author, track, None)?;
            timeline::use_if_arranged(&project, &mut perf);
            perf.take_over(track.id);
            perf.active.insert(
                track.id,
                Active {
                    clip: *clip,
                    launch: at_tick,
                },
            );
        }
        Command::StopClip { track } => {
            writable_track(&project, author, *track)?;
            timeline::use_if_arranged(&project, &mut perf);
            perf.take_over(*track);
            perf.active.remove(track);
        }
        Command::Play => {
            timeline::use_if_arranged(&project, &mut perf);
            if !perf.playing
                && let Some(song) = &mut perf.song
            {
                song.start = 0;
            }
            perf.playing = true;
        }
        Command::Stop => perf.playing = false,
        Command::Record { .. }
        | Command::ArmTrack { .. }
        | Command::SetRecordInput { .. }
        | Command::SetAudioInput { .. }
        | Command::SetRecordSettings { .. }
        | Command::RecordScene { .. }
        | Command::RecordTimeline { .. } => {
            recording::apply(&project, &mut perf, cmd, author, at_tick)?
        }
        Command::ArmAutomation { .. } | Command::TouchAutomation { .. } => {
            writing::control(&mut perf, cmd, author, at_tick)?
        }
        Command::AddInsert { .. }
        | Command::AddMidiEffect { .. }
        | Command::RemoveInsert { .. }
        | Command::MoveInsert { .. }
        | Command::BypassInsert { .. }
        | Command::SetSidechain { .. }
        | Command::SetInsertParam { .. }
        | Command::AddBus { .. }
        | Command::RemoveBus { .. }
        | Command::RenameBus { .. }
        | Command::SetBusMix { .. }
        | Command::SetSend { .. }
        | Command::SetSendTap { .. }
        | Command::SetSendLevel { .. }
        | Command::SetMasterGain { .. }
        | Command::SetModulator { .. }
        | Command::SetTimelineAutomation { .. }
        | Command::SetAutomation { .. } => {
            (project, created) = mixer::apply(project, cmd, author)?;
        }
        Command::AddRoute { .. }
        | Command::RemoveRoute { .. }
        | Command::SetRoute { .. }
        | Command::Bind { .. }
        | Command::Unbind { .. } => {
            (project, created) = routing::apply(project, cmd, author)?;
        }
        Command::SetMidiLane { .. }
        | Command::DuplicateClip { .. }
        | Command::Quantize { .. }
        | Command::Transpose { .. }
        | Command::Humanize { .. }
        | Command::SplitClip { .. }
        | Command::FoldToScale { .. }
        | Command::StampChord { .. } => {
            (project, created) = editing::apply(project, cmd, author)?;
        }
    }
    if let Some(a) = perf.audition
        && (!perf.playing
            || project
                .clip(a.clip)
                .is_none_or(|(_, clip)| clip.comp.as_ref().and_then(|c| c.take(a.take)).is_none()))
    {
        if author.automated() {
            return invalid("only the user may stop a take audition");
        }
        perf.end_audition();
    }
    if let Some(pass) = pass {
        if !pass.matches(&project) {
            return invalid("finish recording before changing its destination");
        }
        let interrupted = !perf.playing
            || matches!(
                cmd,
                Command::LaunchScene { .. } | Command::PlaySong | Command::PlayTimeline
            )
            || pass.slots.iter().any(|(id, slot)| {
                let active = perf.active.get(id);
                match &slot.playing {
                    Some((clip, launch)) => {
                        active.is_none_or(|a| a.clip != clip.id || a.launch != *launch)
                    }
                    None => active.is_some(),
                }
            });
        if interrupted {
            if author.automated() {
                return invalid("only the user may stop recording");
            }
            perf.scene_pass = None;
        }
    }
    if let Some(pass) = timeline {
        if !pass.matches(&project) {
            return invalid("finish recording before changing its Timeline or punch range");
        }
        if !perf.playing
            || matches!(
                cmd,
                Command::PlaySong | Command::PlayTimeline | Command::LaunchScene { .. }
            )
            || perf.song.as_ref().is_none_or(|s| {
                !s.timeline || s.overrides.iter().any(|id| pass.tracks.contains_key(id))
            })
        {
            if author.automated() {
                return invalid("only the user may stop recording");
            }
            perf.timeline_pass = None;
        }
    }
    // Launching a scene or a song can start a take just as Play can.
    if author.automated() && perf.record.is_some() && was_playing != perf.playing {
        return invalid("only the user may start or stop recording");
    }
    writing::follow(&mut project, &mut perf, cmd, author, at_tick)?;
    if let Some(old) = locked {
        freeze::guard(&old, &project)?;
    }
    Ok((Session { project, perf }, created))
}

/// What a transaction did.
#[derive(Clone, Debug, PartialEq)]
pub struct Applied {
    pub session: Session,
    pub created: Vec<Created>,
    /// Whether the project changed (and the revision went up).
    pub edited: bool,
}

/// Apply every command of `tx` or none.  The revision goes up once if the
/// project changed.
pub fn apply_tx(session: Session, tx: &Transaction, at_tick: u64) -> Result<Applied, Refusal> {
    let rev = session.project.rev;
    let mut session = session;
    let mut created = Vec::new();
    let mut edited = false;
    for cmd in &tx.cmds {
        let writing = session.perf.writing.clone();
        let (next, made) = apply(session, cmd, &tx.author, at_tick)?;
        // PlayTimeline can finish one pass and open another in the same edit.
        edited |= writing.is_some_and(|pass| !pass.matches(&next.project));
        session = next;
        created.extend(made);
        edited |= cmd.edits_project();
    }
    if edited {
        session.project.rev = rev + 1;
    }
    // Whatever the commands can make must be a project a file may hold.
    #[cfg(test)]
    if let Err(why) = check::check(&session.project) {
        panic!("{} left a project that check refuses: {why}", tx.label);
    }
    Ok(Applied {
        session,
        created,
        edited,
    })
}

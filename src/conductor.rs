//! The conductor: the one thread that owns the session.
//!
//! Every change reaches it as a [`Transaction`].  `Now` transactions apply at
//! once.  `NextBar` ones wait until the next bar line is near, are applied to
//! the live session then (so locks are checked against the state they land
//! on), and their playback snapshot is handed to the clock to take over
//! exactly on the bar line.  Each transaction that changes the project is one
//! undo step and one log entry.  Readers get a [`View`], replaced whole on
//! every change.
//!
//! [`Handle::open`] replaces the whole session with another project: the
//! only thing that carries over is the revision count.

pub(crate) mod history;
mod knobs;

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, unbounded};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::command::digest::{LogEntry, log_entry};
use crate::command::{
    Applied, At, Author, Command, Created, Refusal, Session, Transaction, apply_tx,
};
use crate::engine::params::Parameters;
use crate::engine::supervisor::{
    SOUND_CURSOR_MOVED, SOUND_DESTINATION_CHANGED, Seed, SettledState, SlotKey,
};
use crate::history::Step;
use crate::history_tree::StepInfo;
use crate::midi::io::MidiRequest;
use crate::midi::monitor::{Monitor, PortNames, port_names};
use crate::midi::record::FinishedPass;
use crate::midi::router::{LearnTarget, RouterStatus};
use crate::midi::studio::Studio;
use crate::model::mixer::InsertInstance;
use crate::model::routing::{Endpoint, Match};
use crate::model::tempo::{Course, KNOTS, Knot, Pace};
use crate::model::{
    Bus, BusId, Clip, Insert, InsertId, LockTarget, ModTarget, PPQ, Project, StripRef, Track,
    TrackId,
};
use crate::projects::journal::JournalEvent;
use crate::sequencer::render::{OutEvent, PlaybackSnapshot, compile_playback};
use crate::sequencer::song::SongPlay;
use history::{ProjectHistory, Snapshot};

pub(crate) const UNDO_DEPTH: usize = 200;
/// A bar-line transaction is applied when its bar line is at most this far
/// ahead ...
const LEAD: Duration = Duration::from_millis(150);
/// ... and at least this far, so its snapshot reaches the clock in time;
/// closer than that, it waits for the following bar line.
const MIN_LEAD: Duration = Duration::from_millis(30);
/// How often the conductor looks at the clock while nothing arrives.
const POLL: Duration = Duration::from_millis(5);
/// Slots in the rings to and from the clock.
const RING: usize = 64;
/// Live notes on their way to the clock at most.
const LIVE: usize = 1024;

/// Why a transaction sent with [`Handle::submit_expecting`] is refused when
/// it would not create what it was prepared to create.
pub const IDS_MOVED: &str = "the project changed while this was prepared, so nothing was applied";

/// What an applied transaction produced.
#[derive(Clone, Debug, PartialEq)]
pub struct Done {
    pub rev: u64,
    pub created: Vec<Created>,
    /// ID allocated by a single-note AddNotes transaction on its committed project.
    pub(crate) added_note: Option<u32>,
    /// Exact result for the next keypress in a series of checked note edits.
    pub(crate) adjusted_clip: Option<Arc<Clip>>,
    /// Absolute tick of the snapshot switch, or None for an immediate commit.
    pub landing_bar: Option<u64>,
    /// Installed allocations for follow-ups and checked clip and track edits.
    pub(crate) committed_tracks: Vec<Arc<Track>>,
    /// The actual allocations created here. A later view may already show a
    /// replacement on the same track, even with an identical plugin key.
    pub(crate) installed_instruments: BTreeMap<TrackId, InsertInstance>,
}

// A replayed SetInstrument can keep a matching plugin installed by another writer.
// Only the projects on either side of the actual commit distinguish that case.
fn installed_instruments(
    tx: &Transaction,
    before: &Project,
    after: &Project,
) -> BTreeMap<TrackId, InsertInstance> {
    tx.cmds
        .iter()
        .filter_map(|cmd| {
            let Command::SetInstrument { track, .. } = cmd else {
                return None;
            };
            let current = after.instrument(*track)?;
            before
                .instrument(*track)
                .is_none_or(|old| old.instance() != current.instance())
                .then(|| (*track, current.instance()))
        })
        .collect()
}

pub type Reply = Sender<Result<Done, Refusal>>;

pub(crate) const CLOSING: &str = "The project is closing";

/// Why a transaction that waited for its bar line is refused when the
/// project it was meant for is replaced.
pub const REPLACED: &str = "another project was opened, so nothing was applied";

/// Why a transaction whose request was stopped is refused where it would land.
pub const STOPPED: &str = "the request was stopped, so nothing was applied";

/// Why an interactive project replacement must wait for the take to end.
pub const RECORDING: &str = "a take is being recorded: stop the song first";

const RECORDING_MOVE: &str =
    "only the user may move through history while recording is armed or a take is pending";

pub(crate) fn recording_conflict(session: &Session, author: &Author) -> Option<&'static str> {
    if session.perf.recording() {
        Some(RECORDING)
    } else {
        (author.automated() && session.perf.recording_armed())
            .then_some("only the user may switch projects while recording is armed")
    }
}

/// Why a project replacement must wait for a take that ended to land.
pub const TAKE_PENDING: &str = "the last take is still being written: try again";

/// The last time the whole project was replaced: the revision it got, and
/// every plugin's state that came with it.  The engine gives each plugin
/// its state when it sees a new one.
#[derive(Clone, Default, PartialEq)]
pub struct Opened {
    /// The revision the opened project got.
    pub rev: u64,
    /// Each plugin's state as it was saved: the slot, the plugin's key and
    /// the bytes.
    pub states: Vec<Seed>,
}

impl std::fmt::Debug for Opened {
    /// States are megabytes: say how many, not what.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Opened {{ rev: {}, states: {} }}",
            self.rev,
            self.states.len()
        )
    }
}

/// Whether a plugin key names a plugin the registry knows: commands may load
/// only those.
pub type Known = Box<dyn Fn(&str) -> bool + Send>;
/// Check the requested key and whether it is going into a MIDI effect slot.
type PluginCheck = Box<dyn Fn(&str, bool) -> bool + Send>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockSource {
    Midi,
    Link,
}

/// The running insert whose parameter began a mixer gesture. Undo may reuse
/// the insert id, and restarting a helper replaces its parameter bank.
#[derive(Clone)]
pub struct InsertParamTarget {
    pub(crate) epoch: u64,
    pub(crate) strip: StripRef,
    pub(crate) insert: InsertId,
    pub(crate) instance: InsertInstance,
    pub(crate) bank: Arc<Parameters>,
}

impl InsertParamTarget {
    pub(crate) fn same_instance(&self, other: &Self) -> bool {
        self.epoch == other.epoch
            && self.strip == other.strip
            && self.insert == other.insert
            && self.instance == other.instance
            && Arc::ptr_eq(&self.bank, &other.bank)
    }

    fn matches(&self, project: &Project, shared: &Shared) -> bool {
        project.insert(self.insert).is_some_and(|(strip, _, slot)| {
            strip == self.strip
                && slot.instance() == self.instance
                && shared
                    .insert_controls_for(slot)
                    .is_some_and(|bank| Arc::ptr_eq(&self.bank, &bank))
        })
    }

    pub(crate) fn preview(&self, handle: &Handle, id: u32, value: f64) -> bool {
        let view = handle.view();
        view.epoch() == self.epoch
            && self.matches(&view.session.project, handle.shared())
            && self.bank.preview(id, value)
    }
}

const DEVICE_CHANGED: &str = "The device owning this parameter changed";

fn native_parameter_owner(cmd: &Command, source: &Project) -> Box<dyn Fn(&Project) -> bool + Send> {
    let slot = match *cmd {
        Command::SetParam { track, .. } => SlotKey::Instrument { track },
        Command::SetInsertParam { insert, .. } => SlotKey::Insert { insert },
        _ => return Box::new(|_| true),
    };
    let instance = move |project: &Project| match slot {
        SlotKey::Instrument { track } => Some(project.instrument(track)?.instance()),
        SlotKey::Insert { insert } => Some(project.insert(insert)?.2.instance()),
    };
    let original = instance(source);
    Box::new(move |project| original.is_some() && instance(project) == original)
}

#[derive(Clone, Copy)]
pub enum CursorAction {
    Undo,
    Redo,
    GoTo(u64),
}

/// A mixer control changes one field of the bus the user saw.
#[derive(Clone, Copy)]
pub enum BusMixEdit {
    Gain(f32),
    Pan(f32),
    Mute(bool),
}

impl BusMixEdit {
    fn resolve(self, target: &Bus, project: &Project) -> Option<Transaction> {
        project
            .buses
            .iter()
            .find(|live| Arc::ptr_eq(&live.allocation, &target.allocation))
            .map(|live| self.transaction(live.id))
    }

    fn transaction(self, bus: BusId) -> Transaction {
        let (label, gain, pan, mute) = match self {
            Self::Gain(value) => ("Set bus gain", Some(value), None, None),
            Self::Pan(value) => ("Set bus pan", None, Some(value), None),
            Self::Mute(value) => ("Mute bus", None, None, Some(value)),
        };
        Transaction {
            author: Author::User,
            at: At::Now,
            label: label.into(),
            cmds: vec![Command::SetBusMix {
                bus,
                gain,
                pan,
                mute,
            }],
        }
    }
}

pub enum Request {
    SetClosing(bool, Sender<()>),
    PrepareBoundary(Option<u64>, Sender<Result<Arc<View>, &'static str>>),
    /// Install a window wakeup for whole-project changes.
    OnProjectOpened {
        seen_epoch: u64,
        wake: Box<dyn Fn() + Send>,
    },
    ExternalTempo(ClockSource, Option<f64>),
    ExternalTransport {
        source: ClockSource,
        from_tick: Option<u64>,
        epoch: u64,
    },
    ClockLost(ClockSource),
    /// A controller arrived after learning was armed; the slot may have changed.
    Learned {
        epoch: u64,
        target: LearnTarget,
        from: Endpoint,
        when: Match,
    },
    /// The last field: the project ([`View::epoch`]) the transaction was
    /// prepared for, if it says.  It is refused once another one is open.
    Tx(Transaction, Option<Reply>, Option<f64>, Option<u64>),
    NativeEdit {
        tx: Transaction,
        epoch: u64,
        cursor: u64,
        before: Option<f64>,
        owns_parameter: Box<dyn Fn(&Project) -> bool + Send>,
    },
    /// A transaction prepared on a copy of the project, with what it created
    /// there, that project's epoch and its request's stop.  It is refused
    /// whole if it would create anything else here, if another project is
    /// open by now, or if the stop is set.
    TxExpecting(Transaction, Reply, Vec<Created>, u64, Arc<AtomicBool>),
    RecordTake {
        epoch: u64,
        number: u32,
        pass: FinishedPass,
        reply: Reply,
    },
    /// An immediate edit of something observed in the window or controller.
    TxChecked {
        tx: Transaction,
        epoch: u64,
        matches: Box<dyn Fn(&Session) -> bool + Send>,
        changed: &'static str,
        reply: Reply,
    },
    BusMix {
        epoch: u64,
        target: Arc<Bus>,
        edit: BusMixEdit,
        reply: Reply,
    },
    /// Commit a mixer gesture only while the project still owns its original running insert.
    InsertParamGesture(InsertParamTarget, Transaction, f64),
    /// Reply: the label of the change undone, if any.
    Undo(Option<Sender<Option<String>>>, Option<u64>, Option<u64>),
    Redo(Option<Sender<Option<String>>>, Option<u64>),
    /// Undo or redo until the retained step with this id is the current one.
    /// Reply: its label, if anything moved; a step no longer retained moves nothing.
    GoTo(u64, Sender<Option<String>>, Option<u64>),
    MoveHistory(CursorAction, u64, Sender<Result<Option<String>, String>>),
    WatchHistory(
        Author,
        CursorAction,
        u64,
        tokio::sync::watch::Sender<Option<HistoryOutcome>>,
    ),
    /// Replace the whole session: the project with what is launched in it,
    /// every plugin's state, who asked and what for.  Reply: the revision
    /// the project got.
    Open(Box<Session>, Vec<Seed>, Author, String, Sender<u64>),
    /// Replace the session and its folder sink only at the prepared revision.
    OpenAtRevision {
        rev: u64,
        session: Box<Session>,
        states: Vec<Seed>,
        author: Author,
        label: String,
        journal: Sender<JournalEvent>,
        recovered: Option<Box<(ProjectHistory, BTreeMap<String, u64>)>>,
        reply: Sender<Result<u64, &'static str>>,
    },
    CheckpointNamed {
        epoch: u64,
        step: u64,
        name: String,
        reply: Sender<()>,
    },
    CursorWriter(Sender<crate::projects::sound::CursorCapture>),
    AfterCursor(AfterCursor),
    SoundEngine(u64),
    SettledSound(SettledState),
    LoadedSound {
        event: SettledState,
        cursor: u64,
        reply: Sender<Result<(), String>>,
    },
    PersistJournal {
        rev: u64,
        stamp: Option<(u64, u64)>,
        history: Option<history::PreparedSounds>,
        accepted: Sender<(u64, u64)>,
        states: crate::projects::sound::SoundUpdate,
        checkpoint: Option<(String, Author)>,
        reply: Sender<Result<(), String>>,
    },
    DuplicateProject {
        path: std::path::PathBuf,
        rev: u64,
        stamp: Option<(u64, u64)>,
        history: Option<history::PreparedSounds>,
        accepted: Sender<(u64, u64)>,
        states: crate::projects::sound::SoundUpdate,
        reply: Sender<Result<(), String>>,
    },
    /// Attach the background project journal; never waited on by the conductor.
    AttachJournal(Sender<JournalEvent>),
}

/// What the clock is told.
pub enum ClockMsg {
    Snapshot(Box<PlaybackSnapshot>),
    /// An immediate edit while an earlier transaction is queued for a bar.
    BeforeBar {
        now: Box<PlaybackSnapshot>,
        on_bar: Box<PlaybackSnapshot>,
    },
    Play {
        from_tick: f64,
        count_in: Option<crate::engine::metronome::CountIn>,
    },
    Stop,
}

/// The next audible bar-line change. The landing bar uses absolute ticks,
/// just like `Done::landing_bar`. Authors are in transaction order.
#[derive(Clone, Debug)]
pub struct Upcoming {
    pub project: Project,
    /// The clip launches and transport state prepared for the same bar.
    pub performance: crate::model::Performance,
    pub landing_bar: u64,
    pub authors: Vec<Author>,
}

/// Whether native editors have adopted the selected history step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CursorStatus {
    #[default]
    Ready,
    Restoring,
    Failed,
}

/// What readers see.
#[derive(Clone, Debug, Default)]
pub struct View {
    /// Playback tempo, including an external clock while following one.
    pub effective_bpm: f64,
    pub upcoming: Option<Upcoming>,
    pub tempo_source: Option<ClockSource>,
    pub session: Session,
    /// The revision at which Close stopped admitting edits. A sound already
    /// being applied can still reach history before the final capture.
    pub(crate) closing_since: Option<u64>,
    /// Labels of what undo and redo would do.
    pub undo: Option<String>,
    pub redo: Option<String>,
    /// Changes on the selected line, excluding its root.
    pub history: Arc<Vec<Step>>,
    /// Number of retained changes currently in effect.
    pub history_cursor: usize,
    /// All retained steps, including the root and alternate lines.
    pub history_tree: Arc<Vec<StepInfo>>,
    /// Stable step id at the cursor. The project epoch scopes this id.
    pub current_step: u64,
    pub(crate) cursor_status: CursorStatus,
    pub history_notice: Option<String>,
    pub(crate) history_sounds: history::Sounds,
    /// Names of durable checkpoints and the steps they identify.
    pub checkpoints: Arc<BTreeMap<String, u64>>,
    pub(crate) restored_sounds: Option<Arc<Snapshot>>,
    /// Revision of the last successful history move. Ordinary edits leave it alone.
    pub(crate) cursor_revision: u64,
    /// Monotonic handoff to this step, on the same clock as native editor gestures.
    /// Zero until the first history move in this project.
    pub(crate) cursor_started_ns: u64,
    pub log: Arc<Vec<LogEntry>>,
    /// The last time the whole project was replaced, if it ever was.
    pub opened: Option<Arc<Opened>>,
    song: Option<Arc<SongPlay>>,
    /// What sounds until a prepared bar-line change lands: the line, the
    /// project and the song it plays.
    before_bar: Option<(u64, Project, Option<Arc<SongPlay>>)>,
    last_tempo_landing: Option<TempoLanding>,
}

impl View {
    pub(crate) fn closing_from(&self, revision: u64) -> bool {
        self.closing_since
            .is_some_and(|start| (start..=self.session.project.rev).contains(&revision))
    }

    /// Which project this is: a number that changes whenever the whole
    /// project is replaced (0 until it first is).  Ids remembered from
    /// before a change of it mean nothing afterwards.
    pub fn epoch(&self) -> u64 {
        self.opened.as_ref().map_or(0, |opened| opened.rev)
    }

    /// The project audible at this tick, including a queued bar-line change.
    pub fn project_at(&self, tick: f64) -> &Project {
        match &self.before_bar {
            Some((bar, project, _)) if tick < *bar as f64 => project,
            _ => &self.session.project,
        }
    }

    /// The last audio block can start before a bar the renderer has already crossed.
    pub(crate) fn has_tempo_markers_at(&self, tick: f64) -> bool {
        if let Some(landing) = self.last_tempo_landing
            && tick < landing.tick as f64
        {
            return landing.had_markers;
        }
        !self.project_at(tick).tempo_changes.is_empty()
    }

    /// The song sounding at this tick, including a queued bar-line change.
    fn song_at(&self, tick: f64) -> Option<&SongPlay> {
        match &self.before_bar {
            Some((bar, _, song)) if tick < *bar as f64 => song.as_deref(),
            _ => self.song.as_deref(),
        }
    }

    pub fn active_at(&self, track: TrackId, tick: u64) -> Option<crate::model::Active> {
        self.active_with_offset(track, tick)
            .map(|(active, _)| active)
    }

    /// Local tick and original launch adjusted for the trim of a split
    /// placement. A scene or live launch starts from zero.
    pub(crate) fn clip_phase_and_origin_at(
        &self,
        track: TrackId,
        clip: &crate::model::Clip,
        tick: u64,
    ) -> Option<(u32, i64)> {
        let (active, offset) = self.active_with_offset(track, tick)?;
        if active.clip != clip.id {
            return None;
        }
        let len = u64::from(clip.len.max(1));
        let elapsed = tick.checked_sub(active.launch)? % len;
        let offset = u64::from(offset) % len;
        let phase = ((elapsed + offset) % len) as u32;
        Some((phase, active.launch as i64 - offset as i64))
    }

    fn active_with_offset(&self, track: TrackId, tick: u64) -> Option<(crate::model::Active, u32)> {
        crate::sequencer::song::active_with_offset(
            self.song.as_deref(),
            &self.session.perf,
            track,
            tick,
        )
    }

    /// Seconds the song takes from song tick `from` to `to` (none
    /// backwards): through its tempo changes and ramps in closed form, or at
    /// the outside clock's tempo while one leads.
    pub fn seconds_between(&self, from: f64, to: f64) -> f64 {
        let project = &self.session.project;
        let snap = PlaybackSnapshot {
            audition: None,
            epoch: 0,
            rev: project.rev,
            tempo: crate::model::Tempo {
                bpm: self.effective_bpm,
                ..project.tempo
            },
            tracks: Vec::new(),
            modulators: Vec::new(),
            song: self.song.clone(),
            muted: Default::default(),
            switch_at: None,
            meter_changes: Default::default(),
            tempo_changes: match (&self.song, self.tempo_source) {
                (Some(_), None) => Arc::new(project.tempo_changes.clone()),
                _ => Arc::default(),
            },
        };
        crate::sequencer::render::samples_between(&snap, from, to, 1.0)
    }

    /// The bars as the clock counts song ticks, as they sound at `tick`: a
    /// prepared bar-line change (a meter or another loop) only once it lands.
    pub fn bars(&self, tick: f64) -> crate::model::Meter<'_> {
        crate::sequencer::song::bars(self.project_at(tick), self.song_at(tick))
    }

    pub fn timeline_position(&self, tick: u64) -> Option<u64> {
        self.song_at(tick as f64)
            .filter(|s| s.timeline)?
            .position(tick)
    }
}

/// Where the song is in time: the tick heard at an instant, and how fast
/// ticks pass then.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    /// When a block's first frame is heard (the plugins' sound included).
    pub at: Instant,
    /// The song position then, in ticks.
    pub tick: f64,
    /// Ticks per second; 0 while stopped.
    pub rate: f64,
    /// How the song moves through the block to its end, if it plays on:
    /// through each ramp and change of tempo inside it, steady after it.
    pub end: Option<Course>,
}

/// Seconds from `from` to `to`, negative before it.
fn seconds(from: Instant, to: Instant) -> f64 {
    match to.checked_duration_since(from) {
        Some(later) => later.as_secs_f64(),
        None => -(from - to).as_secs_f64(),
    }
}

/// `s` seconds after `at` (before it when negative).
fn after(at: Instant, s: f64) -> Instant {
    let span = Duration::from_secs_f64(s.abs().min(1e9));
    match s >= 0.0 {
        true => at + span,
        false => at.checked_sub(span).unwrap_or(at),
    }
}

impl Anchor {
    /// The course, when its block ends later than it starts and plays on.
    fn ends(&self) -> Option<Course> {
        self.end.filter(|course| {
            course
                .end()
                .is_some_and(|end| end.secs > 0.0 && end.tick >= self.tick && end.pace.rate > 0.0)
        })
    }

    /// The song tick heard at `t`.
    pub fn tick_at(&self, t: Instant) -> f64 {
        let secs = seconds(self.at, t);
        match self.ends() {
            Some(course) if secs > 0.0 => course.tick_at(secs),
            _ => self.tick + secs * self.rate,
        }
    }

    /// The song tick the block ends on, if it plays on.
    pub fn end_tick(&self) -> Option<f64> {
        self.ends()
            .and_then(|course| course.end())
            .map(|end| end.tick)
    }

    /// When song tick `tick` is heard (the inverse of [`tick_at`](Self::tick_at)).
    pub fn heard_at(&self, tick: f64) -> Instant {
        match self.ends() {
            Some(course) if tick > self.tick => after(self.at, course.secs_at(tick)),
            _ => after(self.at, (tick - self.tick) / self.rate),
        }
    }
}

/// Where the clock is; written by the clock after every block.
pub struct ClockStatus {
    playing: AtomicBool,
    tick: AtomicU64,
    pub(crate) song_finished: AtomicBool,
    /// The anchor, as a sequence lock: odd while it is being written, 0
    /// before the first block.
    anchor_seq: AtomicU64,
    epoch: Instant,
    anchor_at: AtomicU64,
    anchor_tick: AtomicU64,
    anchor_rate: AtomicU64,
    /// The course's length (plus 1; 0 for none), then each knot's seconds,
    /// tick, rate and growth.
    anchor_end: [AtomicU64; 1 + 4 * KNOTS],
}

impl Default for ClockStatus {
    fn default() -> Self {
        ClockStatus {
            playing: AtomicBool::new(false),
            tick: AtomicU64::new(0),
            song_finished: AtomicBool::new(false),
            anchor_seq: AtomicU64::new(0),
            epoch: Instant::now(),
            anchor_at: AtomicU64::new(0),
            anchor_tick: AtomicU64::new(0),
            anchor_rate: AtomicU64::new(0),
            anchor_end: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }
}

impl ClockStatus {
    /// Publish where the song is (by the one clock that runs: the audio
    /// callback or the clock thread; lock-free).
    pub fn set_anchor(&self, anchor: Anchor) {
        let seq = self.anchor_seq.load(Ordering::Relaxed);
        self.anchor_seq.store(seq + 1, Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Release);
        let at = anchor.at.saturating_duration_since(self.epoch).as_nanos() as u64;
        self.anchor_at.store(at, Ordering::Relaxed);
        self.anchor_tick
            .store(anchor.tick.to_bits(), Ordering::Relaxed);
        self.anchor_rate
            .store(anchor.rate.to_bits(), Ordering::Relaxed);
        let [len, slots @ ..] = &self.anchor_end;
        let course = anchor.end.unwrap_or_default();
        len.store(
            anchor.end.map_or(0, |c| c.len as u64 + 1),
            Ordering::Relaxed,
        );
        for (slot, knot) in slots.chunks(4).zip(course.knots.iter().take(course.len)) {
            let words = [knot.secs, knot.tick, knot.pace.rate, knot.pace.growth];
            for (slot, word) in slot.iter().zip(words) {
                slot.store(word.to_bits(), Ordering::Relaxed);
            }
        }
        self.anchor_seq.store(seq + 2, Ordering::Release);
    }

    /// Where the song was at the last block; `None` before the first.
    pub fn anchor(&self) -> Option<Anchor> {
        loop {
            let before = self.anchor_seq.load(Ordering::Acquire);
            if before == 0 {
                return None;
            }
            if before % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let at = self.anchor_at.load(Ordering::Relaxed);
            let tick = f64::from_bits(self.anchor_tick.load(Ordering::Relaxed));
            let rate = f64::from_bits(self.anchor_rate.load(Ordering::Relaxed));
            let [len, slots @ ..] = &self.anchor_end;
            let end = len.load(Ordering::Relaxed).checked_sub(1).map(|len| {
                let mut course = Course {
                    len: (len as usize).min(KNOTS),
                    ..Course::default()
                };
                for (knot, slot) in course.knots.iter_mut().zip(slots.chunks(4)) {
                    let [secs, tick, rate, growth] =
                        std::array::from_fn(|i| f64::from_bits(slot[i].load(Ordering::Relaxed)));
                    *knot = Knot {
                        secs,
                        tick,
                        pace: Pace { rate, growth },
                    };
                }
                course
            });
            std::sync::atomic::fence(Ordering::Acquire);
            if self.anchor_seq.load(Ordering::Relaxed) == before {
                let at = self.epoch + Duration::from_nanos(at);
                return Some(Anchor {
                    at,
                    tick,
                    rate,
                    end,
                });
            }
        }
    }

    pub fn set(&self, playing: bool, tick: f64) {
        self.tick.store(tick.to_bits(), Ordering::Relaxed);
        self.playing.store(playing, Ordering::Release);
    }

    /// Follow the same audible clock as incoming MIDI. The render head
    /// can already be in the next take while this one is still playing.
    pub(crate) fn recording_tick(&self, now: Instant) -> Option<f64> {
        let (playing, rendered) = self.get();
        if !playing {
            return None;
        }
        let tick = self
            .anchor()
            .filter(|a| a.rate > 0.)
            .map_or(rendered, |a| a.tick_at(now).max(0.).min(rendered));
        Some(tick)
    }

    /// Whether it plays, and the song position in ticks.
    pub fn get(&self) -> (bool, f64) {
        let playing = self.playing.load(Ordering::Acquire);
        (playing, f64::from_bits(self.tick.load(Ordering::Relaxed)))
    }
}

pub struct Shared {
    view: RwLock<Arc<View>>,
    pub clock: ClockStatus,
    pub metronome: crate::engine::metronome::Metronome,
    pub inputs: crate::engine::input::Inputs,
    controls: RwLock<BTreeMap<TrackId, Arc<Parameters>>>,
    insert_controls: RwLock<BTreeMap<InsertId, (InsertInstance, Arc<Parameters>)>>,
    studio: RwLock<Arc<Studio>>,
    pub(crate) studio_edit: std::sync::Mutex<()>,
    /// Where the studio is saved; `None` keeps it in memory.
    studio_file: RwLock<Option<PathBuf>>,
    routing: RwLock<Arc<RouterStatus>>,
    /// Every MIDI message the MIDI thread takes in or sends out.
    pub monitor: Monitor,
    /// Set by the MIDI thread from a take's start until the conductor has
    /// answered for its clip: until then no other project may open.
    pub(crate) take_pending: AtomicBool,
    pub(crate) recording: crate::midi::record::Monitor,
    midi_requests: Sender<MidiRequest>,
    /// Taken by the MIDI thread: where notes routed to tracks go.
    live_in: std::sync::Mutex<Option<Producer<(u64, OutEvent)>>>,
    /// Taken by the MIDI thread when it starts.
    midi_inbox: std::sync::Mutex<Option<Receiver<MidiRequest>>>,
}

impl Shared {
    /// The studio's MIDI routes.
    pub fn studio(&self) -> Arc<Studio> {
        self.studio
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Put `studio` in force (see [`crate::midi::studio::update`]).
    pub(crate) fn set_studio(&self, studio: Studio) {
        *self.studio.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(studio);
    }

    pub fn studio_file(&self) -> Option<PathBuf> {
        self.studio_file
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Keep the studio in `file` from now on.
    pub fn set_studio_file(&self, file: Option<PathBuf>) {
        *self.studio_file.write().unwrap_or_else(|e| e.into_inner()) = file;
    }

    /// Ask the MIDI thread to send, take in or silence MIDI.
    pub fn midi(&self, request: MidiRequest) -> Result<(), String> {
        if self.routing().client.is_none() {
            return Err("MIDI is not running: no ALSA sequencer".into());
        }
        self.midi_requests
            .try_send(request)
            .map_err(|_| "the MIDI thread is busy; try again".to_string())
    }

    pub(crate) fn take_live_in(&self) -> Option<Producer<(u64, OutEvent)>> {
        self.live_in
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub(crate) fn take_midi_inbox(&self) -> Option<Receiver<MidiRequest>> {
        self.midi_inbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    /// The MIDI routes as the MIDI thread last found them.
    pub fn routing(&self) -> Arc<RouterStatus> {
        self.routing
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn publish_routing(&self, status: RouterStatus) {
        self.publish_routing_with_tracks(status, &[]);
    }

    pub(crate) fn publish_routing_with_tracks(
        &self,
        status: RouterStatus,
        tracks: &[Arc<Track>],
    ) -> Arc<PortNames> {
        let names = Arc::new(port_names(&status, tracks));
        self.monitor.set_names(names.clone());
        *self.routing.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(status);
        names
    }

    pub fn controls(&self, track: TrackId, plugin: &str) -> Option<Arc<Parameters>> {
        self.controls
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&track)
            .filter(|bank| bank.plugin == plugin)
            .cloned()
    }

    pub(crate) fn publish_controls(&self, banks: impl Iterator<Item = (TrackId, Arc<Parameters>)>) {
        *self.controls.write().unwrap_or_else(|e| e.into_inner()) = banks.collect();
    }

    /// The parameters of the insert currently assigned this id.
    pub fn insert_controls(&self, id: InsertId) -> Option<Arc<Parameters>> {
        let view = self.view.read().unwrap_or_else(|e| e.into_inner());
        self.insert_controls_for(view.session.project.insert(id)?.2)
    }

    pub(crate) fn insert_controls_for(&self, insert: &Insert) -> Option<Arc<Parameters>> {
        let banks = self
            .insert_controls
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let (instance, bank) = banks.get(&insert.id)?;
        (*instance == insert.instance() && bank.plugin == insert.plugin).then(|| bank.clone())
    }

    pub(crate) fn publish_insert_controls(
        &self,
        project: &Project,
        banks: impl Iterator<Item = (InsertId, Arc<Parameters>)>,
    ) {
        let mut published = self
            .insert_controls
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *published = banks
            .filter_map(|(id, bank)| {
                let (_, _, insert) = project.insert(id)?;
                Some((id, (insert.instance(), bank)))
            })
            .collect();
    }
}

/// Whether `value` is one `p` can take: inside its range, and on one of its
/// steps if it has any.
fn check_value(p: &km_ipc::wire::ParamInfo, value: f64) -> Result<(), Refusal> {
    if !(p.min..=p.max).contains(&value) {
        return Err(Refusal::Invalid(format!(
            "{} must be in {}..={}",
            p.name, p.min, p.max
        )));
    }
    let step = (value - p.min) / (p.max - p.min) * f64::from(p.steps);
    if (step.round() - step).abs() > 1e-6 {
        return Err(Refusal::Invalid(format!(
            "{} needs a value on one of its {} steps",
            p.name, p.steps
        )));
    }
    Ok(())
}

/// The clock's ends of the rings.
pub struct ClockPorts {
    pub from_conductor: Consumer<ClockMsg>,
    pub retire: Producer<Box<PlaybackSnapshot>>,
    /// Notes routed to tracks' instruments, played at the next block.
    pub live: Consumer<(u64, OutEvent)>,
}

type CapturedWrite = (Receiver<Result<(), String>>, Receiver<(u64, u64)>);

/// How everyone else reaches the conductor.
#[derive(Clone)]
pub struct Handle {
    requests: Sender<Request>,
    shared: Arc<Shared>,
    edit_epoch: Option<u64>,
}

impl Handle {
    /// Bind edits and undo/redo to the project displayed by a caller.
    pub fn in_epoch(&self, epoch: u64) -> Self {
        Self {
            edit_epoch: Some(epoch),
            ..self.clone()
        }
    }

    /// Bind the next controller to the displayed project, or cancel that project's learn.
    pub fn learn_controller(&self, target: Option<LearnTarget>) -> Result<(), String> {
        let epoch = self.edit_epoch.unwrap_or_else(|| self.view().epoch());
        self.shared.midi(MidiRequest::Learn { epoch, target })
    }

    pub(crate) fn bind_learned(
        &self,
        epoch: u64,
        target: LearnTarget,
        from: Endpoint,
        when: Match,
    ) {
        let _ = self.requests.send(Request::Learned {
            epoch,
            target,
            from,
            when,
        });
    }

    /// Follow the source's measured tempo without editing the saved project.
    pub fn external_tempo(&self, source: ClockSource, bpm: Option<f64>) {
        let _ = self.requests.send(Request::ExternalTempo(source, bpm));
    }

    pub fn external_play_from(&self, source: ClockSource, tick: u64) {
        self.external_transport_in(self.view().epoch(), source, Some(tick));
    }

    /// Release the vanished clock and stop only playback it started.
    pub fn clock_lost(&self, source: ClockSource) {
        let _ = self.requests.send(Request::ClockLost(source));
    }

    pub fn external_stop(&self, source: ClockSource) {
        self.external_transport_in(self.view().epoch(), source, None);
    }

    /// A locate/play or stop observed on this project. A clock's tempo outlives it.
    pub(crate) fn external_transport_in(
        &self,
        epoch: u64,
        source: ClockSource,
        from_tick: Option<u64>,
    ) {
        let _ = self.requests.send(Request::ExternalTransport {
            source,
            from_tick,
            epoch,
        });
    }

    pub fn view(&self) -> Arc<View> {
        self.shared
            .view
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Whether the clock plays, and its song position in ticks.
    pub fn clock(&self) -> (bool, f64) {
        self.shared.clock.get()
    }

    /// Wait on an agent worker thread for an accepted snapshot's bar. The
    /// render head leads the speakers. Only a block whose starting tick
    /// reaches the bar (or a stopped block, which flushes pending edits)
    /// establishes a time by which the edit is audible.
    pub fn wait_for_audible_bar(&self, bar: u64, timeout: Duration) -> Result<(), String> {
        let start = Instant::now();
        let mut previous = None;
        let mut first_block = None;
        loop {
            let now = Instant::now();
            let (playing, rendered) = self.clock();
            let mut wait = POLL;
            if let Some(anchor) = self.shared.clock.anchor() {
                if playing
                    && let Some((old_head, old_tick)) = previous
                    && (rendered < old_head || anchor.tick < old_tick)
                {
                    return Err("transport moved backwards before the device change".into());
                }
                previous = playing.then_some((rendered, anchor.tick));
                let reached = if playing {
                    anchor.rate > 0.0 && anchor.tick >= bar as f64 && rendered >= anchor.tick
                } else {
                    anchor.rate == 0.0
                };
                if reached {
                    // Newer blocks can all have future timestamps. Remember
                    // the first qualifying block while the transport agrees.
                    let heard_by = match first_block {
                        Some((was_playing, at)) if was_playing == playing => at,
                        _ => anchor.at,
                    };
                    if now >= heard_by {
                        return Ok(());
                    }
                    first_block = Some((playing, heard_by));
                    wait = wait.min(heard_by - now);
                } else {
                    first_block = None;
                }
            }
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return Err("timed out waiting for the audible bar".into());
            }
            std::thread::sleep(wait.min(remaining));
        }
    }

    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// Send a transaction; the receiver gets its outcome once it is applied
    /// (for a bar-line transaction, on the bar line).
    pub fn submit(&self, tx: Transaction) -> Receiver<Result<Done, Refusal>> {
        let (reply, outcome) = bounded(1);
        let _ = self
            .requests
            .send(Request::Tx(tx, Some(reply), None, self.edit_epoch));
        outcome
    }

    /// [`Handle::submit`] for a transaction that was prepared for the
    /// project of `epoch` ([`View::epoch`]): once another project has been
    /// opened it is refused with [`REPLACED`], because the ids it names
    /// mean other things there.  For everything that decides what to send
    /// some time before it sends it: a turn, a take, a learned controller.
    pub fn submit_in(&self, epoch: u64, tx: Transaction) -> Receiver<Result<Done, Refusal>> {
        let (reply, outcome) = bounded(1);
        let tx = Request::Tx(tx, Some(reply), None, Some(epoch));
        let _ = self.requests.send(tx);
        outcome
    }

    pub(crate) fn record_take(
        &self,
        epoch: u64,
        number: u32,
        pass: FinishedPass,
    ) -> Receiver<Result<Done, Refusal>> {
        let (reply, outcome) = bounded(1);
        let _ = self.requests.send(Request::RecordTake {
            epoch,
            number,
            pass,
            reply,
        });
        outcome
    }

    pub(crate) fn submit_device_edit(
        &self,
        epoch: u64,
        track: TrackId,
        insert: Option<InsertId>,
        plugin: Option<String>,
        tx: Transaction,
    ) -> Receiver<Result<Done, Refusal>> {
        self.submit_checked(epoch, tx, DEVICE_CHANGED, move |p| {
            p.track(track)
                .is_some_and(|t| t.parameter_plugin(insert) == plugin.as_deref())
        })
    }

    /// Check the fields the edit depends on in the conductor, at application.
    pub(crate) fn submit_checked(
        &self,
        epoch: u64,
        tx: Transaction,
        changed: &'static str,
        matches: impl Fn(&Project) -> bool + Send + 'static,
    ) -> Receiver<Result<Done, Refusal>> {
        self.submit_session_checked(epoch, tx, changed, move |s| matches(&s.project))
    }

    /// Recording choices can change without a new project revision.
    pub(crate) fn submit_session_checked(
        &self,
        epoch: u64,
        tx: Transaction,
        changed: &'static str,
        matches: impl Fn(&Session) -> bool + Send + 'static,
    ) -> Receiver<Result<Done, Refusal>> {
        let (reply, outcome) = bounded(1);
        // A newer inspector view cannot retarget an edit from an older frame.
        if self.edit_epoch.is_some_and(|bound| bound != epoch) {
            let _ = reply.send(Err(Refusal::Invalid(REPLACED.into())));
            return outcome;
        }
        let _ = self.requests.send(Request::TxChecked {
            epoch,
            tx,
            matches: Box::new(matches),
            changed,
            reply,
        });
        outcome
    }

    /// Edit the observed bus even if the sounding and prepared projects number it differently.
    pub(crate) fn submit_bus_mix(
        &self,
        epoch: u64,
        target: Arc<Bus>,
        edit: BusMixEdit,
    ) -> Receiver<Result<Done, Refusal>> {
        let (reply, outcome) = bounded(1);
        let _ = self.requests.send(Request::BusMix {
            epoch,
            target,
            edit,
            reply,
        });
        outcome
    }

    /// Send a transaction that was prepared on a copy of the project, with
    /// what it created there (`expect`, in order).
    ///
    /// Ids are handed out by a counter, and a bar-line transaction lands up
    /// to a bar after it was prepared.  If anything else created a track or
    /// a clip in between, this transaction's own ids have moved and its
    /// later commands would name the wrong things.  The conductor therefore
    /// compares what it creates on the live project with `expect` and, if
    /// they differ, refuses all of it and changes nothing.  `epoch` is the
    /// project it was prepared for, as in [`Handle::submit_in`].
    pub fn submit_expecting(
        &self,
        tx: Transaction,
        expect: Vec<Created>,
        epoch: u64,
    ) -> Receiver<Result<Done, Refusal>> {
        self.submit_stoppable(tx, expect, epoch, Arc::default())
    }

    /// [`Handle::submit_expecting`] for a request with a stop: once `stopped`
    /// is set, the transaction is refused with [`STOPPED`] where it would
    /// land, also on its bar line.
    pub fn submit_stoppable(
        &self,
        tx: Transaction,
        expect: Vec<Created>,
        epoch: u64,
        stopped: Arc<AtomicBool>,
    ) -> Receiver<Result<Done, Refusal>> {
        let (reply, outcome) = bounded(1);
        let tx = Request::TxExpecting(tx, reply, expect, epoch, stopped);
        let _ = self.requests.send(tx);
        outcome
    }

    /// Send a transaction without waiting for its outcome.
    pub fn send(&self, tx: Transaction) {
        let _ = self
            .requests
            .send(Request::Tx(tx, None, None, self.edit_epoch));
    }

    /// A one-command transaction by the user, applied now.
    pub fn user(&self, label: &str, cmd: Command) {
        self.user_edit(label, cmd, None);
    }

    /// A native or generic knob may already have changed the live sound.
    pub(crate) fn user_edit(&self, label: &str, cmd: Command, gesture_start: Option<f64>) {
        self.edit(self.edit_epoch, label, cmd, gesture_start);
    }

    pub(crate) fn finish_insert_param(
        &self,
        target: InsertParamTarget,
        id: u32,
        value: f64,
        before: f64,
        name: String,
    ) {
        let tx = Transaction {
            author: Author::User,
            label: format!("Set {name}"),
            at: At::Now,
            cmds: vec![Command::SetInsertParam {
                insert: target.insert,
                id,
                value,
            }],
        };
        let _ = self
            .requests
            .send(Request::InsertParamGesture(target, tx, before));
    }

    /// Completed native gestures belong to the cursor and device where their helper ran.
    pub(crate) fn native_edit(
        &self,
        view: &View,
        label: String,
        cmd: Command,
        before: Option<f64>,
    ) {
        let owns_parameter = native_parameter_owner(&cmd, &view.session.project);
        let tx = Transaction {
            author: Author::User,
            label,
            at: At::Now,
            cmds: vec![cmd],
        };
        let _ = self.requests.send(Request::NativeEdit {
            tx,
            epoch: view.epoch(),
            cursor: view.cursor_revision,
            before,
            owns_parameter,
        });
    }

    fn edit(&self, epoch: Option<u64>, label: &str, cmd: Command, gesture_start: Option<f64>) {
        let tx = Transaction {
            author: Author::User,
            label: label.into(),
            at: At::Now,
            cmds: vec![cmd],
        };
        let _ = self
            .requests
            .send(Request::Tx(tx, None, gesture_start, epoch));
    }

    pub fn undo(&self) -> Receiver<Option<String>> {
        self.undo_when_at(None)
    }

    /// Undo the step shown on an agent's card, only while that revision is current.
    pub(crate) fn undo_when_at(&self, revision: Option<u64>) -> Receiver<Option<String>> {
        let (reply, outcome) = bounded(1);
        let _ = self
            .requests
            .send(Request::Undo(Some(reply), self.edit_epoch, revision));
        outcome
    }

    pub fn redo(&self) -> Receiver<Option<String>> {
        let (reply, outcome) = bounded(1);
        let _ = self
            .requests
            .send(Request::Redo(Some(reply), self.edit_epoch));
        outcome
    }

    /// Undo or redo, as one change, until the step with this id
    /// ([`View::history`]) is the current one. A window names the step it
    /// shows, so a step that was replaced or evicted meanwhile is refused
    /// rather than another one restored in its place.
    pub fn go_to(&self, step: u64) -> Receiver<Option<String>> {
        let (reply, outcome) = bounded(1);
        let _ = self
            .requests
            .send(Request::GoTo(step, reply, self.edit_epoch));
        outcome
    }

    /// Move on the displayed project and distinguish an unavailable snapshot from the end of a line.
    pub fn move_history(&self, action: CursorAction) -> Receiver<Result<Option<String>, String>> {
        let (reply, rx) = bounded(1);
        let epoch = self.edit_epoch.unwrap_or_else(|| self.view().epoch());
        let _ = self
            .requests
            .send(Request::MoveHistory(action, epoch, reply));
        rx
    }

    pub(crate) fn watch_history(
        &self,
        author: Author,
        action: CursorAction,
    ) -> tokio::sync::watch::Receiver<Option<HistoryOutcome>> {
        let (reply, result) = tokio::sync::watch::channel(None);
        let epoch = self.edit_epoch.unwrap_or_else(|| self.view().epoch());
        let _ = self
            .requests
            .send(Request::WatchHistory(author, action, epoch, reply));
        result
    }

    /// Replace the window wakeup called after each newly opened project is
    /// published. It runs on the conductor thread and should return promptly.
    pub fn on_project_opened(&self, wake: impl Fn() + Send + 'static) {
        let _ = self.requests.send(Request::OnProjectOpened {
            seen_epoch: self.view().epoch(),
            wake: Box::new(wake),
        });
    }

    /// Replace the whole session with `session` (a project that was opened,
    /// or a new one) and give every plugin of `states` its saved state.
    ///
    /// Playback stops, undo starts afresh, and transactions still waiting
    /// for a bar line are refused with [`REPLACED`].  Of `session.perf`
    /// only the launched clips are kept.  The project goes on from the next
    /// revision, whatever its own said; the receiver gets that revision.
    pub fn open(
        &self,
        session: Session,
        states: Vec<Seed>,
        author: Author,
        label: &str,
    ) -> Receiver<u64> {
        let (reply, outcome) = bounded(1);
        let open = Request::Open(Box::new(session), states, author, label.into(), reply);
        let _ = self.requests.send(open);
        outcome
    }

    pub(crate) fn open_folder(
        &self,
        rev: u64,
        session: Session,
        states: Vec<Seed>,
        author: Author,
        label: &str,
        journal: Sender<JournalEvent>,
        recovered: Option<Box<(ProjectHistory, BTreeMap<String, u64>)>>,
    ) -> Receiver<Result<u64, &'static str>> {
        let (reply, outcome) = bounded(1);
        let _ = self.requests.send(Request::OpenAtRevision {
            rev,
            session: Box::new(session),
            states,
            author,
            label: label.into(),
            journal,
            recovered,
            reply,
        });
        outcome
    }

    pub(crate) fn checkpoint_named(&self, epoch: u64, step: u64, name: String) -> Receiver<()> {
        let (reply, result) = bounded(1);
        let _ = self.requests.send(Request::CheckpointNamed {
            epoch,
            step,
            name,
            reply,
        });
        result
    }

    pub(crate) fn prepare_boundary(
        &self,
        epoch: Option<u64>,
    ) -> Receiver<Result<Arc<View>, &'static str>> {
        let (reply, result) = bounded(1);
        let _ = self.requests.send(Request::PrepareBoundary(epoch, reply));
        result
    }

    pub(crate) fn set_closing(&self, closing: bool) -> Receiver<()> {
        let (reply, result) = bounded(1);
        let _ = self.requests.send(Request::SetClosing(closing, reply));
        result
    }

    pub(crate) fn cursor_writer(&self, tx: Sender<crate::projects::sound::CursorCapture>) {
        let _ = self.requests.send(Request::CursorWriter(tx));
    }

    pub(crate) fn after_cursor(&self, notify: AfterCursor) {
        let _ = self.requests.send(Request::AfterCursor(notify));
    }

    pub(crate) fn sound_engine(&self, engine: u64) {
        let _ = self.requests.send(Request::SoundEngine(engine));
    }

    pub(crate) fn settled_sound(&self, event: SettledState) {
        let _ = self.requests.send(Request::SettledSound(event));
    }

    /// An explicit load must reach the undo history before its caller can report success.
    /// The receipt covers the in-memory change only. The journal writes in the background.
    pub(crate) fn loaded_sound(
        &self,
        event: SettledState,
        cursor: u64,
    ) -> Receiver<Result<(), String>> {
        let (reply, result) = bounded(1);
        let _ = self.requests.send(Request::LoadedSound {
            event,
            cursor,
            reply,
        });
        result
    }

    pub(crate) fn persist_sounds(
        &self,
        rev: u64,
        stamp: Option<(u64, u64)>,
        states: impl Into<crate::projects::sound::SoundUpdate>,
        checkpoint: Option<(String, Author)>,
    ) -> Receiver<Result<(), String>> {
        self.persist_snapshot(rev, stamp, states.into(), checkpoint)
            .0
    }

    pub(crate) fn persist_snapshot(
        &self,
        rev: u64,
        stamp: Option<(u64, u64)>,
        states: crate::projects::sound::SoundUpdate,
        checkpoint: Option<(String, Author)>,
    ) -> CapturedWrite {
        let (reply, result) = bounded(1);
        let (accepted, receipt) = bounded(1);
        let view = self.view();
        let _ = self.requests.send(Request::PersistJournal {
            history: view
                .history_sounds
                .after_capture(&view.session.project, &states),
            accepted,
            rev,
            stamp,
            states,
            checkpoint,
            reply,
        });
        (result, receipt)
    }

    pub(crate) fn duplicate_project(
        &self,
        rev: u64,
        stamp: Option<(u64, u64)>,
        states: crate::projects::sound::SoundUpdate,
        path: std::path::PathBuf,
    ) -> CapturedWrite {
        let (reply, result) = bounded(1);
        let (accepted, receipt) = bounded(1);
        let view = self.view();
        let _ = self.requests.send(Request::DuplicateProject {
            history: view
                .history_sounds
                .after_capture(&view.session.project, &states),
            accepted,
            rev,
            stamp,
            states,
            path,
            reply,
        });
        (result, receipt)
    }

    /// Hand landed edits, undo/redo steps and project openings to the
    /// background journal thread without blocking.
    pub fn attach_journal(&self, tx: Sender<JournalEvent>) {
        let _ = self.requests.send(Request::AttachJournal(tx));
    }
}

#[derive(Clone, Copy, Default)]
enum ParameterStart {
    #[default]
    Bank,
    Known(f64),
    // A native editor can publish the new value before the conductor sees the edit.
    Unknown,
}

#[derive(Default)]
struct CommitOptions<'a> {
    bar: Option<u64>,
    gesture_start: ParameterStart,
    expect: Option<&'a [Created]>,
    from_tick: Option<u64>,
    matches: Option<&'a dyn Fn(&Session) -> bool>,
    /// Rebuild this control's command using the sounding snapshot's bus id.
    bus_mix: Option<(&'a Bus, BusMixEdit)>,
    stopped: Option<&'a AtomicBool>,
    /// What the tracks the transaction adds are given, as for [`Queued::tracks`].
    tracks: Option<&'a mut Vec<Arc<()>>>,
}

/// What `schedule` is given: the transaction, where to answer, what it is
/// expected to create and its request's stop, if it said so.
type Pending = (
    Transaction,
    Option<Reply>,
    Option<Vec<Created>>,
    Option<Arc<AtomicBool>>,
);

/// A bar-line transaction waiting for its bar.
struct Queued {
    tx: Transaction,
    reply: Option<Reply>,
    expect: Option<Vec<Created>>,
    /// Its request's stop, if it said so.
    stopped: Option<Arc<AtomicBool>>,
    guard: Option<TargetGuard>,
    /// The allocations of the tracks it adds, in project order, from its first
    /// preview: every later preview and the landing give them, so a queued
    /// track is one track throughout, whatever its id.
    tracks: RefCell<Vec<Arc<()>>>,
}

struct TargetGuard {
    changed: &'static str,
    matches: Box<dyn Fn(&Session) -> bool + Send>,
}

struct BarSwitch {
    tick: u64,
    before: Session,
    /// The song `before` plays, as compiled for the clock.
    song: Option<Arc<SongPlay>>,
    authors: Vec<Author>,
}

#[derive(Clone, Copy, Debug)]
struct TempoLanding {
    tick: u64,
    had_markers: bool,
}

impl BarSwitch {
    /// Whether the clock at `tick` has played the line: a block that ends
    /// on it has not, and the snapshot promised for it still waits there.
    fn played(&self, tick: f64) -> bool {
        tick > self.tick as f64
    }
}

/// The project already moved. An editor warning must not invite a second Undo.
#[derive(Clone, Debug)]
pub struct CompletedMove {
    pub label: String,
    pub warning: Option<String>,
}

pub type HistoryOutcome = Result<Option<CompletedMove>, String>;
type CursorReady = Box<dyn FnOnce(Result<(), String>) + Send>;
pub(crate) type AfterCursor = Box<dyn Fn(u64, u64, CursorReady) + Send>;

#[derive(Clone)]
enum CursorReply {
    Label(Sender<Option<String>>),
    Detailed(Sender<Result<Option<String>, String>>),
    Watched(Author, tokio::sync::watch::Sender<Option<HistoryOutcome>>),
}

impl CursorReply {
    fn send(self, result: Result<Option<String>, String>, warning: Option<String>) {
        match self {
            Self::Label(reply) => {
                let _ = reply.send(result.ok().flatten());
            }
            Self::Detailed(reply) => {
                // A detailed caller also waits for confirmation from the editor.
                let _ = reply.send(warning.map_or(result, Err));
            }
            Self::Watched(_, reply) => {
                let outcome =
                    result.map(|label| label.map(|label| CompletedMove { label, warning }));
                reply.send_replace(Some(outcome));
            }
        }
    }
}

enum HistoryReply {
    Loaded(LoadedStep),
    Editors {
        epoch: u64,
        cursor: u64,
        reply: Option<CursorReply>,
        moved: CompletedMove,
    },
    Source {
        epoch: u64,
        parent: u64,
        step: u64,
        rev: u64,
        snapshot: Snapshot,
    },
}

struct LoadedStep {
    id: u64,
    epoch: u64,
    revision: u64,
    action: CursorAction,
    state: Result<Snapshot, String>,
    reply: Option<CursorReply>,
}

struct Conductor {
    history_tx: Sender<HistoryReply>,
    history_rx: Receiver<HistoryReply>,
    closing_since: Option<u64>,
    tempo_source: Option<(ClockSource, f64)>,
    transport_source: Option<ClockSource>,
    song: Option<Arc<SongPlay>>,
    /// The still-audible state while a bar-line snapshot is in flight.
    before_bar: Option<BarSwitch>,
    last_tempo_landing: Option<TempoLanding>,
    requests: Receiver<Request>,
    project_wakeup: Option<Box<dyn Fn() + Send>>,
    shared: Arc<Shared>,
    session: Session,
    opened: Option<Arc<Opened>>,
    history: ProjectHistory,
    history_notice: Option<String>,
    checkpoints: Arc<BTreeMap<String, u64>>,
    restored_sounds: Option<Arc<Snapshot>>,
    log: Vec<LogEntry>,
    /// The highest revision so far: undo and redo move to a new one too.
    last_rev: u64,
    cursor_revision: u64,
    cursor_status: CursorStatus,
    /// Bar-line transactions waiting for their bar, each with what it is
    /// expected to create, if it said so.
    pending: VecDeque<Queued>,
    pending_bar: Option<u64>,
    to_clock: Producer<ClockMsg>,
    /// Messages the full ring did not take yet, oldest first.
    unsent: VecDeque<ClockMsg>,
    retired: Consumer<Box<PlaybackSnapshot>>,
    known: PluginCheck,
    journal: Option<Sender<JournalEvent>>,
    sounds: crate::projects::sound::SoundOrder,
    cursor_writer: Option<Sender<crate::projects::sound::CursorCapture>>,
    after_cursor: Option<AfterCursor>,
}

/// Start the conductor on `session`.  The clock takes the [`ClockPorts`].
pub fn spawn(session: Session, known: Known) -> (Handle, ClockPorts, JoinHandle<()>) {
    spawn_checked(session, Box::new(move |key, _| known(key)))
}

/// Check the current scan at the point where a command installs a plugin.
pub fn spawn_with_registry(
    session: Session,
    registry: crate::engine::registry::Registry,
) -> (Handle, ClockPorts, JoinHandle<()>) {
    spawn_checked(
        session,
        Box::new(move |key, midi| {
            registry
                .get(key)
                .is_some_and(|entry| entry.desc.is_midi_effect == midi)
        }),
    )
}

fn spawn_checked(session: Session, known: PluginCheck) -> (Handle, ClockPorts, JoinHandle<()>) {
    let (requests_tx, requests) = unbounded();
    let (history_tx, history_rx) = unbounded();
    let (to_clock, from_conductor) = RingBuffer::new(RING);
    let (retire, retired) = RingBuffer::new(RING);
    let (midi_requests, midi_inbox) = bounded(256);
    let (live_in, live) = RingBuffer::new(LIVE);
    let shared = Arc::new(Shared {
        view: RwLock::new(Arc::new(View::default())),
        clock: ClockStatus::default(),
        metronome: Default::default(),
        inputs: Default::default(),
        controls: RwLock::default(),
        insert_controls: RwLock::default(),
        studio: RwLock::default(),
        studio_edit: std::sync::Mutex::new(()),
        studio_file: RwLock::default(),
        routing: RwLock::default(),
        monitor: Monitor::default(),
        take_pending: AtomicBool::new(false),
        recording: Default::default(),
        midi_requests,
        live_in: std::sync::Mutex::new(Some(live_in)),
        midi_inbox: std::sync::Mutex::new(Some(midi_inbox)),
    });
    let handle = Handle {
        requests: requests_tx,
        shared: shared.clone(),
        edit_epoch: None,
    };
    let mut conductor = Conductor {
        history_rx,
        history_tx,
        tempo_source: None,
        transport_source: None,
        song: None,
        before_bar: None,
        last_tempo_landing: None,
        requests,
        project_wakeup: None,
        shared,
        last_rev: session.project.rev,
        cursor_revision: 0,
        cursor_status: CursorStatus::Ready,
        history_notice: None,
        history: ProjectHistory::new(&session.project, Vec::new(), "New project", false),
        session,
        opened: None,
        checkpoints: Arc::default(),
        restored_sounds: None,
        log: Vec::new(),
        pending: VecDeque::new(),
        pending_bar: None,
        to_clock,
        unsent: VecDeque::new(),
        retired,
        known,
        journal: None,
        sounds: Default::default(),
        cursor_writer: None,
        after_cursor: None,
        closing_since: None,
    };
    conductor.send_snapshot(None);
    conductor.publish();
    let thread = std::thread::Builder::new()
        .name("conductor".into())
        .spawn(move || conductor.run())
        .expect("failed to spawn the conductor thread");
    let ports = ClockPorts {
        from_conductor,
        retire,
        live,
    };
    (handle, ports, thread)
}

/// Pair new tracks in creation order across a preview and its replay. IDs
/// increase within each transaction even if a later track is inserted to
/// the left of an earlier one, or the two snapshots start at different IDs.
fn adopt_track_allocations(before: &Project, after: &mut Project, tracks: &mut Vec<Arc<()>>) {
    let mut added: Vec<_> = after
        .tracks
        .iter_mut()
        .filter(|t| {
            !before
                .tracks
                .iter()
                .any(|b| Arc::ptr_eq(&b.allocation, &t.allocation))
        })
        .collect();
    added.sort_unstable_by_key(|t| t.id.0);
    for (at, track) in added.into_iter().enumerate() {
        match tracks.get(at) {
            Some(allocation) => Arc::make_mut(track).allocation = allocation.clone(),
            None => tracks.push(track.allocation.clone()),
        }
    }
}

/// `sounding` with its id counters raised to `prepared`'s: the project's, and
/// the note counter of each clip both hold. What a transaction then makes gets
/// the same id on both sides, and an id only the queued change made names
/// nothing on the sounding side.
// shortcut: positions are not aligned (an insert's place in its strip, a
// placement's start), so an edit by position may land elsewhere on the sounding
// side until the bar; align them if an edit by position must hold in that window.
pub(crate) fn number_alike(mut sounding: Session, prepared: &Project) -> Session {
    let project = &mut sounding.project;
    project.next_id = project.next_id.max(prepared.next_id);
    let ahead = |clip: &Clip| {
        prepared
            .clip(clip.id)
            .map(|(_, p)| p.next_note)
            .filter(|&next| next > clip.next_note)
    };
    for track in &mut project.tracks {
        if track.clips.iter().any(|c| ahead(c).is_some()) {
            for clip in &mut Arc::make_mut(track).clips {
                if let Some(next) = ahead(clip) {
                    Arc::make_mut(clip).next_note = next;
                }
            }
        }
    }
    sounding
}

/// Replay `tx`, which turned the prepared project from `prepared[0]` into
/// `prepared[1]` (making `created`, and the tracks whose allocations
/// `tracks` holds), onto the sounding session, numbered alike first. An
/// object the transaction made on both sides is one object, with one
/// allocation, and a clip it made holds the same notes. A refusal leaves the
/// sounding side as it was.
pub(crate) fn replay_onto(
    sounding: &Session,
    [before, after]: [&Project; 2],
    created: &[Created],
    tx: &Transaction,
    at_tick: u64,
    tracks: &mut Vec<Arc<()>>,
) -> Result<Session, Refusal> {
    let mut replay = apply_tx(number_alike(sounding.clone(), before), tx, at_tick)?;
    // A clip made from others (a join numbers its notes by what each side holds)
    // must hold the same notes on both sides, or one note id names two notes.
    for made in created {
        if let Created::Clip(id) = made
            && after.clip(*id).map(|(_, c)| &c.notes)
                != replay.session.project.clip(*id).map(|(_, c)| &c.notes)
        {
            return Err(Refusal::Invalid(format!(
                "{id} holds other notes until then"
            )));
        }
    }
    let project = &mut replay.session.project;
    // An edit to an object first created on the bar affects only the later snapshot.
    // One immediate connection belongs to both snapshots only if both created it.
    for cmd in &tx.cmds {
        if let Command::SetSend {
            track,
            bus,
            level: Some(_),
        } = cmd
            && let Some(source) = after.send(*track, *bus)
            && source.is_new_since(before, *track)
            && let Some(track_before) = project.tracks.iter_mut().find(|t| t.id == *track)
            && let Some(target) = Arc::make_mut(track_before)
                .sends
                .iter_mut()
                .find(|s| s.bus == *bus)
            && target.is_new_since(&sounding.project, *track)
        {
            target.allocation.clone_from(&source.allocation);
        }
    }
    // The tracks it added are the same tracks in both.
    adopt_track_allocations(&sounding.project, project, tracks);
    // An object created in both snapshots has one runtime identity.
    for (actual, earlier) in created.iter().zip(&replay.created) {
        if let (Created::Insert(id), Created::Insert(earlier)) = (actual, earlier)
            && let Some((_, _, insert)) = after.insert(*id)
            && let Some(slot) = project.insert_mut(*earlier)
        {
            slot.allocation = insert.allocation.clone();
        } else if let (Created::Bus(id), Created::Bus(earlier)) = (actual, earlier)
            && let Some(bus) = after.bus(*id)
            && let Some(there) = project.buses.iter_mut().find(|b| b.id == *earlier)
        {
            Arc::make_mut(there).allocation = bus.allocation.clone();
        } else if let (Created::Marker(id), Created::Marker(earlier)) = (actual, earlier)
            && let Some(marker) = after.markers.iter().find(|m| m.id == *id)
            && let Some(there) = project.markers.iter_mut().find(|m| m.id == *earlier)
        {
            there.allocation.clone_from(&marker.allocation);
        }
    }
    for cmd in &tx.cmds {
        // A single immediate assignment made on both snapshots belongs to one hire.
        if let Command::SetOwner { track, .. } = cmd
            && let Some(assigned) = after.track(*track)
            && before
                .track(*track)
                .is_none_or(|t| !Arc::ptr_eq(&t.assignment, &assigned.assignment))
            && let Some(replayed) = project.tracks.iter_mut().find(|t| t.id == *track)
            && Arc::ptr_eq(&assigned.allocation, &replayed.allocation)
            && assigned.owner == replayed.owner
            && sounding
                .project
                .track(*track)
                .is_none_or(|t| !Arc::ptr_eq(&t.assignment, &replayed.assignment))
        {
            Arc::make_mut(replayed)
                .assignment
                .clone_from(&assigned.assignment);
        }
        if let Command::SetInstrument {
            track,
            plugin: Some(_),
        } = cmd
            && let Some(installed) = after.instrument(*track)
            && let Some(t) = project.tracks.iter_mut().find(|t| t.id == *track)
            && let Some(replayed) = Arc::make_mut(t).instrument.as_mut()
        {
            replayed.align_replayed_install(
                installed,
                sounding.project.instrument(*track),
                before.instrument(*track),
            );
        }
    }
    Ok(replay.session)
}

impl Conductor {
    fn run(&mut self) {
        loop {
            match self.requests.recv_timeout(POLL) {
                Ok(request) => self.serve(request),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            while let Ok(update) = self.history_rx.try_recv() {
                match update {
                    HistoryReply::Loaded(load) => self.install_loaded(load),
                    HistoryReply::Editors {
                        epoch,
                        cursor,
                        reply,
                        moved,
                    } => self.finish_cursor(epoch, cursor, reply, moved),
                    HistoryReply::Source {
                        epoch,
                        parent,
                        step,
                        rev,
                        snapshot,
                    } if self.epoch() == epoch => {
                        self.history.add_capture(parent, step, rev, snapshot);
                        self.publish();
                    }
                    HistoryReply::Source { .. } => {}
                }
            }
            while self.retired.pop().is_ok() {}
            if self.closing_since.is_none() {
                self.drop_stopped();
                self.land_pending();
                if self.shared.recording.loop_changed() && self.session.perf.timeline_pass.is_some()
                {
                    self.send_snapshot(None);
                }
                if let Some(pass) = &self.session.perf.timeline_pass
                    && let Some(end) = pass.until()
                    && let Some(tick) = self.shared.clock.recording_tick(Instant::now())
                    && tick >= end as f64
                {
                    if !pass.punch_out || pass.region.is_none_or(|r| pass.tick(r.end) > end) {
                        self.shared
                            .recording
                            .notify("Recording ended at the maximum clip length".into());
                    }
                    self.session.perf.timeline_pass = None;
                    self.send_snapshot(None);
                    self.publish();
                }
                if let Some(pass) = &self.session.perf.scene_pass
                    && let Some(bar) = pass.new_clip_bar
                    && let Some(tick) = self.shared.clock.recording_tick(Instant::now())
                    && (tick as u64).saturating_sub(pass.start)
                        >= u64::from(crate::midi::record::clip_limit(bar))
                {
                    self.session.perf.scene_pass = None;
                    self.shared
                        .recording
                        .notify("Recording ended at the maximum clip length".into());
                    self.publish();
                }
            }
            if self.closing_since.is_none()
                && self
                    .shared
                    .clock
                    .song_finished
                    .swap(false, Ordering::AcqRel)
                && self.session.perf.playing
                && self.song.is_some()
            {
                self.session.perf.playing = false;
                self.session.perf.audition = None;
                self.session.perf.scene_pass = None;
                self.session.perf.timeline_pass = None;
                self.emit_journal(JournalEvent::Transport { playing: false });
                self.publish();
            }
            self.flush();
        }
    }

    fn serve(&mut self, request: Request) {
        match request {
            Request::SetClosing(closing, reply) => {
                if self.closing_since.is_some() == closing {
                    let _ = reply.send(());
                    return;
                }
                self.closing_since = closing.then_some(self.session.project.rev);
                if closing {
                    for Queued { reply, .. } in self.pending.drain(..) {
                        if let Some(reply) = reply {
                            let _ = reply.send(Err(Refusal::Invalid(CLOSING.into())));
                        }
                    }
                    self.pending_bar = None;
                }
                self.publish();
                let _ = reply.send(());
            }
            Request::ExternalTempo(..)
            | Request::ExternalTransport { .. }
            | Request::ClockLost(_)
            | Request::Learned { .. }
                if self.closing_since.is_some() => {}
            Request::ExternalTempo(source, bpm) => self.set_clock_tempo(source, bpm),
            Request::ClockLost(source) => {
                if self.transport_source == Some(source) && self.session.perf.playing {
                    self.external_transport(Command::Stop, None);
                }
                self.set_clock_tempo(source, None);
            }
            Request::ExternalTransport {
                source,
                from_tick,
                epoch,
            } => {
                if epoch != self.epoch() || !self.follows(source) {
                    return;
                }
                match from_tick {
                    Some(tick) if source == ClockSource::Midi || self.session.perf.playing => {
                        // A locate changes the meaning of the previously queued bar.
                        self.before_bar = None;
                        self.external_transport(Command::Play, Some(tick));
                        if source == ClockSource::Midi {
                            self.transport_source = Some(source);
                        }
                    }
                    None => self.external_transport(Command::Stop, None),
                    Some(_) => {}
                }
            }
            Request::Learned {
                epoch,
                target,
                from,
                when,
            } => {
                if epoch == self.epoch() {
                    let bind = Command::Bind {
                        from,
                        when,
                        track: target.track,
                        target: target.param,
                    };
                    let tx = Transaction {
                        author: Author::User,
                        label: "Learn".into(),
                        at: At::Now,
                        cmds: vec![bind],
                    };
                    self.commit_checked(
                        tx,
                        None,
                        ParameterStart::Bank,
                        DEVICE_CHANGED,
                        |project| target.matches(project),
                    );
                }
            }
            Request::Tx(tx, reply, gesture_start, epoch) => {
                if self.still_open(epoch, &tx, reply.as_ref()) {
                    self.schedule((tx, reply, None, None), gesture_start, None);
                }
            }
            Request::NativeEdit {
                tx,
                epoch,
                cursor,
                before,
                owns_parameter,
            } => {
                if cursor == self.cursor_revision && self.still_open(Some(epoch), &tx, None) {
                    let start = before.map_or(ParameterStart::Unknown, ParameterStart::Known);
                    self.commit_checked(tx, None, start, DEVICE_CHANGED, owns_parameter);
                }
            }
            Request::RecordTake {
                epoch,
                number,
                pass,
                reply,
            } => {
                let (destination, tx) = pass.into_edit(number, self.session.project.next_id);
                if self.still_open(Some(epoch), &tx, Some(&reply)) {
                    self.commit_checked(
                        tx,
                        Some(reply),
                        ParameterStart::Bank,
                        "The recording destination changed",
                        |project| destination.matches(project),
                    );
                }
            }
            Request::TxChecked {
                epoch,
                tx,
                matches,
                changed,
                reply,
            } => {
                if self.still_open(Some(epoch), &tx, Some(&reply)) {
                    if !(matches)(&self.session) {
                        let _ = reply.send(Err(Refusal::Invalid(changed.into())));
                    } else {
                        self.schedule(
                            (tx, Some(reply), None, None),
                            None,
                            Some(TargetGuard { changed, matches }),
                        );
                    }
                }
            }
            Request::BusMix {
                epoch,
                target,
                edit,
                reply,
            } => {
                if self.still_open(Some(epoch), &edit.transaction(target.id), Some(&reply)) {
                    if let Some(tx) = edit.resolve(&target, &self.session.project) {
                        self.commit(
                            tx,
                            Some(reply),
                            CommitOptions {
                                bus_mix: Some((&target, edit)),
                                ..Default::default()
                            },
                        );
                    } else {
                        let _ = reply.send(Err(Refusal::Invalid(
                            "The bus owning this control changed".into(),
                        )));
                    }
                }
            }
            Request::InsertParamGesture(target, tx, before) => {
                if self.still_open(Some(target.epoch), &tx, None) {
                    let shared = self.shared.clone();
                    self.commit_checked(
                        tx,
                        None,
                        ParameterStart::Known(before),
                        DEVICE_CHANGED,
                        |project| target.matches(project, &shared),
                    );
                }
            }
            Request::TxExpecting(tx, reply, expect, epoch, stopped) => {
                if self.still_open(Some(epoch), &tx, Some(&reply)) {
                    self.schedule((tx, Some(reply), Some(expect), Some(stopped)), None, None);
                }
            }
            Request::Undo(reply, epoch, revision) => self.request_cursor(
                CursorAction::Undo,
                epoch,
                revision,
                reply.map(CursorReply::Label),
            ),
            Request::Redo(reply, epoch) => self.request_cursor(
                CursorAction::Redo,
                epoch,
                None,
                reply.map(CursorReply::Label),
            ),
            Request::GoTo(step, reply, epoch) => self.request_cursor(
                CursorAction::GoTo(step),
                epoch,
                None,
                Some(CursorReply::Label(reply)),
            ),
            Request::MoveHistory(action, epoch, reply) => self.request_cursor(
                action,
                Some(epoch),
                None,
                Some(CursorReply::Detailed(reply)),
            ),
            Request::WatchHistory(author, action, epoch, reply) => self.request_cursor(
                action,
                Some(epoch),
                None,
                Some(CursorReply::Watched(author, reply)),
            ),
            Request::CheckpointNamed {
                epoch,
                step,
                name,
                reply,
            } => {
                if epoch == self.epoch() && self.history.info(step).is_some() {
                    Arc::make_mut(&mut self.checkpoints).insert(name, step);
                    self.publish();
                }
                let _ = reply.send(());
            }
            Request::PrepareBoundary(epoch, reply) => {
                if epoch.is_some_and(|e| self.epoch() != e) {
                    let _ = reply.send(Err(REPLACED));
                } else {
                    self.finish_deferred_sounds();
                    let view =
                        Arc::clone(&self.shared.view.read().unwrap_or_else(|e| e.into_inner()));
                    let _ = reply.send(Ok(view));
                }
            }
            Request::CursorWriter(writer) => self.cursor_writer = Some(writer),
            Request::AfterCursor(notify) => self.after_cursor = Some(notify),
            Request::SoundEngine(engine) => self.sounds.engine(engine),
            Request::SettledSound(event) => {
                self.settle_sound(&event);
            }
            Request::LoadedSound {
                event,
                cursor,
                reply,
            } => {
                // The supervisor admitted this load before writing to the helper.
                // Its serial Close capture runs only after this reply.
                let result = if event.epoch != self.epoch() {
                    Err(REPLACED.into())
                } else if cursor != self.cursor_revision {
                    Err(SOUND_CURSOR_MOVED.into())
                } else if !self.settle_sound(&event) {
                    Err(SOUND_DESTINATION_CHANGED.into())
                } else {
                    Ok(())
                };
                let _ = reply.send(result);
            }
            Request::OnProjectOpened { seen_epoch, wake } => {
                // An open may have been queued before this registration and
                // published after the caller last read the view.
                if seen_epoch != self.epoch() {
                    wake();
                }
                self.project_wakeup = Some(wake);
            }
            Request::Open(session, states, author, label, reply) => {
                if self.closing_since.is_none() {
                    let recovered = self.journal.as_ref().map(|_| {
                        let next = self.history.reserve_capture();
                        Box::new((
                            ProjectHistory::new_at(
                                next,
                                &session.project,
                                states.clone(),
                                &label,
                                true,
                            ),
                            BTreeMap::new(),
                        ))
                    });
                    let _ = reply.send(self.open(*session, states, author, label, recovered));
                }
            }
            Request::OpenAtRevision {
                rev,
                session,
                states,
                author,
                label,
                journal,
                recovered,
                reply,
            } => {
                let result = if self.closing_since.is_some() {
                    Err(CLOSING)
                } else if let Some(why) = recording_conflict(&self.session, &author) {
                    Err(why)
                } else if self.shared.take_pending.load(Ordering::Acquire) {
                    Err(TAKE_PENDING)
                } else if self.session.project.rev != rev {
                    Err("the project changed while opening: try again")
                } else {
                    self.journal = Some(journal);
                    Ok(self.open(*session, states, author, label, recovered))
                };
                let _ = reply.send(result);
            }
            Request::PersistJournal {
                accepted,
                history,
                rev,
                stamp,
                states,
                checkpoint,
                reply,
            } => {
                let event = JournalEvent::Persist {
                    session: Box::new(self.session.clone()),
                    states,
                    checkpoint,
                    reply: reply.clone(),
                };
                if let Err(why) = self.send_at_revision(rev, stamp, history, accepted, event) {
                    let _ = reply.send(Err(why));
                }
            }
            Request::DuplicateProject {
                accepted,
                history,
                rev,
                stamp,
                states,
                path,
                reply,
            } => {
                let event = JournalEvent::Duplicate {
                    session: Box::new(self.session.clone()),
                    states,
                    path,
                    reply: reply.clone(),
                };
                if let Err(why) = self.send_at_revision(rev, stamp, history, accepted, event) {
                    let _ = reply.send(Err(why));
                }
            }
            Request::AttachJournal(tx) => {
                self.journal = Some(tx);
                self.history.attach_journal();
                self.emit_journal(JournalEvent::Landed {
                    session: Box::new(self.session.clone()),
                    entry: LogEntry {
                        rev: self.session.project.rev,
                        author: Author::User,
                        label: "New project".into(),
                        lines: Vec::new(),
                    },
                    opened: Some(Vec::new()),
                    restored: false,
                    step: self.journal_step(true),
                });
            }
        }
    }

    fn send_at_revision(
        &mut self,
        rev: u64,
        stamp: Option<(u64, u64)>,
        history: Option<history::PreparedSounds>,
        accepted: Sender<(u64, u64)>,
        mut event: JournalEvent,
    ) -> Result<(), String> {
        if self.session.project.rev != rev || !self.sounds.accepts(stamp) {
            return Err("The project changed during capture".into());
        }
        let update = match &event {
            JournalEvent::Persist { states, .. } | JournalEvent::Duplicate { states, .. } => states,
            _ => unreachable!("captured write"),
        };
        let changed = match history {
            Some(prepared) => {
                prepared.resolve(&self.history.sounds, &self.session.project, update)?
            }
            None => None,
        };
        if let crate::projects::sound::SoundUpdate::BeforeLoad(states) = update {
            self.history.observe_before_load(states);
        }
        if let Some(sounds) = changed {
            if self.history.has_deferred()
                && !matches!(update, crate::projects::sound::SoundUpdate::BeforeLoad(_))
            {
                return Err("The project changed during capture".into());
            }
            self.history.sounds = sounds;
            match &mut event {
                JournalEvent::Persist {
                    states: crate::projects::sound::SoundUpdate::BeforeLoad(_),
                    ..
                } => {
                    let snapshot = Snapshot {
                        project: self.session.project.clone(),
                        sounds: self.history.sounds.clone(),
                    };
                    let id = self.history.cursor();
                    self.history.hydrate(id, snapshot.clone());
                    if let Some(held) = self.history.before_at_boundary.get_mut(&id) {
                        *held = snapshot;
                    }
                    self.publish();
                }
                JournalEvent::Persist { session, .. } | JournalEvent::Duplicate { session, .. } => {
                    self.sound_step("Capture plugin sounds".into());
                    **session = self.session.clone();
                }
                _ => unreachable!("captured write"),
            }
        }
        let _ = accepted.send((self.session.project.rev, self.history.cursor()));
        self.journal
            .as_ref()
            .ok_or("There is no open project folder")?
            .send(event)
            .map_err(|_| crate::projects::journal::WRITER_STOPPED.to_owned())
    }

    fn recording_move_refusal(&self, reply: Option<&CursorReply>) -> Option<&'static str> {
        if self.session.perf.scene_pass.is_some()
            || self.session.perf.timeline_pass.is_some()
            || self.session.perf.writing.is_some()
        {
            return Some("finish recording before moving through history");
        }
        let pending = self.shared.take_pending.load(Ordering::Acquire);
        if pending && !self.session.perf.recording() {
            return Some(TAKE_PENDING);
        }
        (matches!(reply, Some(CursorReply::Watched(author, _)) if author.automated())
            && (self.session.perf.recording_armed() || pending))
            .then_some(RECORDING_MOVE)
    }

    fn request_cursor(
        &mut self,
        action: CursorAction,
        epoch: Option<u64>,
        revision: Option<u64>,
        reply: Option<CursorReply>,
    ) {
        let result = if self.closing_since.is_some() {
            Err(CLOSING.to_owned())
        } else if epoch.is_some_and(|e| e != self.epoch()) {
            Err(REPLACED.to_owned())
        } else if let Some(reason) = self.recording_move_refusal(reply.as_ref()) {
            Err(reason.into())
        } else {
            self.finish_deferred_sounds();
            if revision.is_some_and(|r| r != self.session.project.rev) {
                Err("A newer edit has landed.".to_owned())
            } else {
                match self.history.move_cursor(action, None) {
                    Ok((snapshot, label, result)) => {
                        self.restore(snapshot, label);
                        Ok(Some(result))
                    }
                    Err(crate::history_tree::Refusal::Evicted(id)) if self.journal.is_some() => {
                        let loaded = self.history_tx.clone();
                        let epoch = self.epoch();
                        let revision = self.session.project.rev;
                        let respond = reply.clone();
                        let callback = Box::new(move |state| {
                            let _ = loaded.send(HistoryReply::Loaded(LoadedStep {
                                id,
                                epoch,
                                revision,
                                action,
                                state,
                                reply: respond,
                            }));
                        });
                        if self
                            .journal
                            .as_ref()
                            .expect("checked above")
                            .send(JournalEvent::LoadStep(id, callback))
                            .is_ok()
                        {
                            return;
                        }
                        Err(format!(
                            "The project writer could not load history step {id}."
                        ))
                    }
                    Err(crate::history_tree::Refusal::Evicted(id)) => Err(format!(
                        "History step {id} needs its saved snapshot from the project folder."
                    )),
                    Err(_) => Ok(None),
                }
            }
        };
        if let Err(why) = &result {
            self.history_notice = Some(why.clone());
            self.publish();
        }
        self.reply_to_cursor(reply, result);
    }

    fn install_loaded(&mut self, load: LoadedStep) {
        // A large plugin edit can arrive without advancing the source revision.
        // Finish the same source boundary again before testing the revision.
        if self.closing_since.is_none()
            && self.epoch() == load.epoch
            && self.session.project.rev == load.revision
        {
            self.finish_deferred_sounds();
        }
        let result = if self.closing_since.is_some() {
            Err(CLOSING.to_owned())
        } else if self.epoch() != load.epoch {
            Err(REPLACED.to_owned())
        } else if let Some(reason) = self.recording_move_refusal(load.reply.as_ref()) {
            Err(reason.into())
        } else if self.session.project.rev != load.revision {
            Err("Another edit landed while this history step was loading.".into())
        } else {
            match load.state {
                Ok(state) => {
                    self.history.hydrate(load.id, state);
                    match self.history.move_cursor(load.action, Some(load.id)) {
                        Ok((snapshot, label, result)) => {
                            self.restore(snapshot, label);
                            Ok(Some(result))
                        }
                        Err(_) => Ok(None),
                    }
                }
                Err(why) => Err(format!(
                    "History step {} could not be loaded ({why}).",
                    load.id
                )),
            }
        };
        if let Err(why) = &result
            && self.epoch() == load.epoch
            && self.closing_since.is_none()
        {
            self.history_notice = Some(why.clone());
            self.publish();
        }
        self.reply_to_cursor(load.reply, result);
    }

    fn reply_to_cursor(&self, reply: Option<CursorReply>, result: Result<Option<String>, String>) {
        match (&self.after_cursor, result, reply) {
            (Some(notify), Ok(Some(label)), reply) => {
                let updates = self.history_tx.clone();
                let (epoch, cursor) = (self.epoch(), self.cursor_revision);
                notify(
                    epoch,
                    cursor,
                    Box::new(move |ready| {
                        let _ = updates.send(HistoryReply::Editors {
                            epoch,
                            cursor,
                            reply,
                            moved: CompletedMove {
                                label,
                                warning: ready.err(),
                            },
                        });
                    }),
                );
            }
            (_, result, Some(reply)) => reply.send(result, None),
            _ => {}
        }
    }

    fn finish_cursor(
        &mut self,
        epoch: u64,
        cursor: u64,
        reply: Option<CursorReply>,
        moved: CompletedMove,
    ) {
        // An older move still owes its caller a reply, but cannot mark the
        // next selection or a different project ready.
        if (epoch, cursor) == (self.epoch(), self.cursor_revision) {
            self.cursor_status = match &moved.warning {
                None => CursorStatus::Ready,
                Some(why) => {
                    self.history_notice = Some(why.clone());
                    CursorStatus::Failed
                }
            };
            self.publish();
        }
        if let Some(reply) = reply {
            reply.send(Ok(Some(moved.label)), moved.warning);
        }
    }

    fn learn_history(&mut self, snapshot: Snapshot) {
        let id = self.history.cursor();
        if let Some(held) = self.history.before_at_boundary.get_mut(&id) {
            *held = snapshot;
        } else {
            self.emit_journal(JournalEvent::Learned(id, Box::new(snapshot)));
        }
    }

    /// Ordinary edits such as tempo can advance the revision during a load.
    /// SoundOrder follows the slot's allocation across those edits. An accepted
    /// sound may be unchanged or deferred until the next boundary.
    fn settle_sound(&mut self, event: &SettledState) -> bool {
        if !self
            .sounds
            .settled(event, self.epoch(), self.session.project.rev)
        {
            return false;
        }
        if let Some(before) = self.history.learn_previous(&self.session.project, event) {
            self.learn_history(before);
        }
        if self.history.settle(event) {
            self.sound_step("Update plugin sounds".into());
        }
        if self.closing_since.is_some() {
            // Close may have prepared its boundary before this large sound arrived.
            self.finish_deferred_sounds();
        }
        true
    }

    fn finish_deferred_sounds(&mut self) {
        for (id, before) in std::mem::take(&mut self.history.before_at_boundary) {
            self.emit_journal(JournalEvent::Learned(id, Box::new(before)));
        }
        if let Some(label) = self.history.finish_deferred(&self.session.project) {
            self.sound_step(label);
        }
    }

    fn sound_step(&mut self, label: String) {
        self.last_rev += 1;
        self.session.project.rev = self.last_rev;
        self.history
            .push(Author::User, &label, &self.session.project);
        let entry = LogEntry {
            rev: self.last_rev,
            author: Author::User,
            lines: vec![label.clone()],
            label,
        };
        self.log.push(entry.clone());
        self.emit_journal(JournalEvent::Landed {
            session: Box::new(self.session.clone()),
            entry,
            opened: None,
            restored: false,
            step: self.journal_step(true),
        });
        self.publish();
    }

    fn journal_step(&self, sounds: bool) -> Option<crate::projects::journal::JournalStep> {
        let id = self.history.cursor();
        Some(crate::projects::journal::JournalStep {
            id,
            parent: self.history.info(id).and_then(|step| step.parent),
            sounds: sounds.then(|| self.history.sounds.clone()),
        })
    }

    fn emit_journal(&mut self, event: JournalEvent) {
        let Some(tx) = &self.journal else { return };
        if let JournalEvent::Landed {
            session,
            opened,
            restored,
            ..
        } = &event
        {
            self.sounds
                .project(&session.project, opened.is_some() || *restored);
        }
        let _ = tx.send(event);
    }

    fn epoch(&self) -> u64 {
        self.opened.as_ref().map_or(0, |opened| opened.rev)
    }

    /// Whether the project a transaction was prepared for (`epoch`, if it
    /// says) is still the open one.  If not, the transaction is refused
    /// here: requests arrive in order, so nothing prepared for a project
    /// that went can land on the one that came.
    fn still_open(&self, epoch: Option<u64>, tx: &Transaction, reply: Option<&Reply>) -> bool {
        let why = if self.closing_since.is_some() {
            CLOSING
        } else if epoch.is_some_and(|epoch| epoch != self.epoch()) {
            REPLACED
        } else {
            return true;
        };
        log::warn!("{} refused ({}): {why}", tx.author, tx.label);
        if let Some(reply) = reply {
            let _ = reply.send(Err(Refusal::Invalid(why.into())));
        }
        false
    }

    /// Make another project the session.  Nothing of the one that goes
    /// carries over but the revision count.
    fn open(
        &mut self,
        mut session: Session,
        states: Vec<Seed>,
        author: Author,
        label: String,
        recovered: Option<Box<(ProjectHistory, BTreeMap<String, u64>)>>,
    ) -> u64 {
        // What waited for a bar line was meant for the project that goes.
        for Queued { tx, reply, .. } in std::mem::take(&mut self.pending) {
            log::warn!("{} refused ({}): {REPLACED}", tx.author, tx.label);
            if let Some(reply) = reply {
                let _ = reply.send(Err(Refusal::Invalid(REPLACED.into())));
            }
        }
        self.before_bar = None;
        self.last_tempo_landing = None;
        self.pending_bar = None;
        self.checkpoints = Arc::default();
        self.history_notice = (self.cursor_status == CursorStatus::Restoring)
            .then(|| "Project changed. Any pending plugin edits were discarded.".into());
        self.cursor_status = CursorStatus::Ready;
        self.restored_sounds = None;
        self.transport_source = None;
        // Revisions go on counting: nothing may take the new project for
        // an earlier state of the old one.
        self.last_rev += 1;
        session.project.rev = self.last_rev;
        let Session { project, perf } = &mut session;
        perf.playing = false;
        perf.song = None;
        perf.audition = None;
        perf.writing = None;
        perf.automation_arm = None;
        perf.retain_inputs(|_| false);
        perf.active.retain(|track, active| {
            active.launch = 0;
            let owner = project.clip(active.clip).map(|(owner, _)| owner.id);
            owner == Some(*track)
        });
        let entry = LogEntry {
            rev: self.last_rev,
            author,
            label: label.clone(),
            lines: vec![label.clone()],
        };
        self.log.push(entry.clone());
        log::info!("rev {}: {label}", self.last_rev);
        self.session = session;
        if let Some(tree) = recovered {
            let (history, tags) = *tree;
            self.history = history;
            self.checkpoints = Arc::new(tags);
        } else {
            self.history = ProjectHistory::new(
                &self.session.project,
                states.clone(),
                &label,
                self.journal.is_some(),
            );
        }
        self.opened = Some(Arc::new(Opened {
            rev: self.last_rev,
            states: states.clone(),
        }));
        self.emit_journal(JournalEvent::Landed {
            session: Box::new(self.session.clone()),
            entry,
            opened: Some(states),
            restored: false,
            step: self.journal_step(false),
        });
        // The plugins' controls are the project before's until the
        // supervisor runs this one's.
        self.shared.publish_controls(std::iter::empty());
        self.shared
            .publish_insert_controls(&self.session.project, std::iter::empty());
        self.send_snapshot(None);
        // Routed live notes can be driving envelopes even with the transport stopped.
        self.shared.metronome.cancel();
        self.unsent.push_back(ClockMsg::Stop);
        self.publish();
        if let Some(wake) = &self.project_wakeup {
            wake();
        }
        self.last_rev
    }

    fn schedule(
        &mut self,
        pending: Pending,
        gesture_start: Option<f64>,
        guard: Option<TargetGuard>,
    ) {
        let (tx, reply, expect, stopped) = pending;
        let (playing, tick) = self.shared.clock.get();
        let on_bar = tx.at == At::NextBar
            || tx.cmds.iter().any(|c| {
                matches!(
                    c,
                    Command::LaunchScene { .. }
                        | Command::PlaySong
                        | Command::PlayTimeline
                        | Command::BackToTimeline { .. }
                )
            });
        if playing && on_bar {
            self.pending.push_back(Queued {
                tx,
                reply,
                expect,
                stopped,
                guard,
                tracks: RefCell::default(),
            });
            self.pending_bar = Some(self.bar_target(tick).0);
            self.publish();
        } else {
            self.commit(
                tx,
                reply,
                CommitOptions {
                    gesture_start: gesture_start
                        .map_or(ParameterStart::Bank, ParameterStart::Known),
                    expect: expect.as_deref(),
                    stopped: stopped.as_deref(),
                    matches: guard
                        .as_ref()
                        .map(|g| g.matches.as_ref() as &dyn Fn(&Session) -> bool),
                    ..Default::default()
                },
            );
        }
    }

    fn set_clock_tempo(&mut self, source: ClockSource, bpm: Option<f64>) {
        let next = match bpm {
            Some(b) if self.follows(source) && (20.0..=400.0).contains(&b) => Some((source, b)),
            None if self
                .tempo_source
                .is_some_and(|(active, _)| source == active) =>
            {
                None
            }
            _ => return,
        };
        if self.tempo_source != next {
            self.tempo_source = next;
            self.send_snapshot(None);
            self.publish();
        }
    }

    fn follows(&self, source: ClockSource) -> bool {
        (source == ClockSource::Midi) == self.shared.studio().clock.input.is_some()
    }

    fn external_transport(&mut self, cmd: Command, from_tick: Option<u64>) {
        // A locate changes the clock discontinuously. Commit the old
        // gesture before the jump, without writing through the skipped bars.
        if from_tick.is_some() && self.session.perf.automation_arm.is_some() {
            self.external_transport(
                Command::ArmAutomation {
                    armed: false,
                    punch_in: false,
                    punch_out: false,
                },
                None,
            );
        }
        let tx = Transaction {
            author: Author::User,
            label: "External transport".into(),
            at: At::Now,
            cmds: vec![cmd],
        };
        self.commit(
            tx,
            None,
            CommitOptions {
                from_tick,
                ..Default::default()
            },
        );
    }

    fn effective_bpm(&self) -> f64 {
        self.tempo_source
            .map_or(self.session.project.tempo.bpm, |(_, b)| b)
    }

    /// The bar a new snapshot can still reach and whether it is time to send it.
    fn bar_target(&self, tick: f64) -> (u64, bool) {
        let bars = self.sounding_bars(tick);
        let rate = self
            .shared
            .clock
            .anchor()
            .map(|a| a.rate)
            .filter(|&rate| rate > 0.0)
            .unwrap_or(self.effective_bpm() * f64::from(PPQ) / 60.0);
        let ahead = |bar: u64| Duration::from_secs_f64(((bar as f64 - tick) / rate).max(0.0));
        // The first line a snapshot can still reach: past those too near,
        // as many as there are (a short loop has a line each pass).
        let mut bar = bars.next_bar(tick);
        while ahead(bar) < MIN_LEAD {
            bar = bars.next_bar(bar as f64);
        }
        (bar, ahead(bar) <= LEAD)
    }

    /// The bars sounding at `tick`: an edit prepared for a bar line ahead (a
    /// meter change or another loop among them) counts only once it lands.
    fn sounding_bars(&self, tick: f64) -> crate::model::Meter<'_> {
        match self.before_bar.as_ref().filter(|s| tick < s.tick as f64) {
            Some(s) => crate::sequencer::song::bars(&s.before.project, s.song.as_deref()),
            None => crate::sequencer::song::bars(&self.session.project, self.song.as_deref()),
        }
    }

    /// Refuse the bar-line transactions whose request was stopped as soon as
    /// the stop is seen, so that what comes next no longer shows them.
    fn drop_stopped(&mut self) {
        let is_stopped = |p: &Queued| {
            p.stopped
                .as_ref()
                .is_some_and(|s| s.load(Ordering::Acquire))
        };
        if !self.pending.iter().any(is_stopped) {
            return;
        }
        let (stopped, waiting) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition::<VecDeque<_>, _>(is_stopped);
        self.pending = waiting;
        if self.pending.is_empty() {
            self.pending_bar = None;
        }
        self.publish();
        for Queued { tx, reply, .. } in stopped {
            log::warn!("{} refused ({}): {STOPPED}", tx.author, tx.label);
            if let Some(reply) = reply {
                let _ = reply.send(Err(Refusal::Invalid(STOPPED.into())));
            }
        }
    }

    fn retire_bar(&mut self, playing: bool, tick: f64) -> bool {
        let Some(switch) = self.before_bar.take_if(|s| !playing || s.played(tick)) else {
            return false;
        };
        // The published render position is the end of the block. The tempo anchor is
        // its start, so keep its source available to readers of the next View.
        self.last_tempo_landing = playing.then_some(TempoLanding {
            tick: switch.tick,
            had_markers: !switch.before.project.tempo_changes.is_empty(),
        });
        true
    }

    /// Apply bar-line transactions once their bar line is near.
    fn land_pending(&mut self) {
        if self.pending.is_empty() && self.before_bar.is_none() {
            return;
        }
        let (playing, tick) = self.shared.clock.get();
        let crossed = self.retire_bar(playing, tick);
        if self.pending.is_empty() {
            if crossed {
                self.publish();
            }
            return;
        }
        let target = if playing {
            let (bar, ready) = self.bar_target(tick);
            let moved = self.pending_bar.replace(bar) != Some(bar);
            // A later line waits for the promised one to pass: landing now
            // would start the edits prepared for it early.
            let promised = self.before_bar.as_ref().is_some_and(|s| s.tick != bar);
            if !ready || promised {
                if crossed || moved {
                    self.publish();
                }
                return;
            }
            Some(bar)
        } else {
            // Stopping flushes the queue immediately, even when every edit is refused.
            self.pending_bar = None;
            self.publish();
            None
        };
        while let Some(Queued {
            tx,
            reply,
            expect,
            stopped,
            guard,
            tracks,
        }) = self.pending.pop_front()
        {
            if let Some(guard) = &guard
                && !(guard.matches)(&self.session)
            {
                if let Some(reply) = reply {
                    let _ = reply.send(Err(Refusal::Invalid(guard.changed.into())));
                }
                continue;
            }
            self.commit(
                tx,
                reply,
                CommitOptions {
                    bar: target,
                    matches: guard
                        .as_ref()
                        .map(|g| g.matches.as_ref() as &dyn Fn(&Session) -> bool),
                    expect: expect.as_deref(),
                    stopped: stopped.as_deref(),
                    tracks: Some(&mut tracks.into_inner()),
                    ..Default::default()
                },
            );
        }
        self.pending_bar = None;
    }

    /// A running insert's parameters, while it is the plugin `project` has
    /// there: an insert of a project opened before may have had its id.
    fn insert_bank(&self, project: &Project, insert: InsertId) -> Option<Arc<Parameters>> {
        let (_, _, i) = project.insert(insert)?;
        self.shared.insert_controls_for(i)
    }

    /// A parameter a modulator moves keeps its knob in the project, so a
    /// project saved while the modulator plays opens on the knob, not on
    /// the modulator's value of that moment.
    fn keep_knobs(&self, tx: &Transaction, project: &mut Project) {
        for cmd in &tx.cmds {
            let Command::SetModulator {
                track,
                target: ModTarget::Param { insert, id },
                modulator: Some(_),
            } = cmd
            else {
                continue;
            };
            match insert {
                Some(insert) => {
                    let knob = self
                        .insert_bank(project, *insert)
                        .and_then(|bank| bank.current(*id));
                    if let (Some(knob), Some(i)) = (knob, project.insert_mut(*insert)) {
                        i.params.entry(*id).or_insert(knob);
                    }
                }
                None => {
                    let Some(t) = project.tracks.iter_mut().find(|t| t.id == *track) else {
                        continue;
                    };
                    let Some(instrument) = Arc::make_mut(t).instrument.as_mut() else {
                        continue;
                    };
                    let bank = self.shared.controls(*track, &instrument.plugin);
                    if let Some(knob) = bank.and_then(|bank| bank.current(*id)) {
                        instrument.params.entry(*id).or_insert(knob);
                    }
                }
            }
        }
    }

    /// Validate live plugin IDs and ranges. On a first edit, remember what
    /// the instrument actually played so undo also restores a loaded preset.
    fn check_plugins(
        &self,
        tx: &Transaction,
        before: &mut Project,
        gesture_start: ParameterStart,
    ) -> Result<Vec<knobs::Knob>, Refusal> {
        let mut knobs = Vec::new();
        for (index, cmd) in tx.cmds.iter().enumerate() {
            match cmd {
                Command::SetInstrument {
                    plugin: Some(plugin),
                    ..
                }
                | Command::AddInsert { plugin, .. }
                | Command::AddMidiEffect { plugin, .. }
                    if !(self.known)(plugin, matches!(cmd, Command::AddMidiEffect { .. })) =>
                {
                    return Err(Refusal::Invalid(format!(
                        "no plugin {plugin} for this slot. GET /api/plugins lists the keys and MIDI effects"
                    )));
                }
                Command::SetModulator {
                    track,
                    target: crate::model::ModTarget::Param { insert, id },
                    modulator: Some(m),
                } => {
                    let bank = match insert {
                        Some(i) => self.insert_bank(before, *i),
                        None => {
                            // A transaction may replace the instrument before configuring the lane.
                            let current = before
                                .track(*track)
                                .and_then(|t| t.instrument.as_ref())
                                .map(|i| i.plugin.as_str());
                            let plugin = tx.cmds[..index]
                                .iter()
                                .rev()
                                .find_map(|prior| match prior {
                                    Command::SetInstrument { track: t, plugin } if t == track => {
                                        Some(plugin.as_deref())
                                    }
                                    _ => None,
                                })
                                .unwrap_or(current);
                            plugin.and_then(|key| self.shared.controls(*track, key))
                        }
                    }
                    .ok_or_else(|| {
                        Refusal::Invalid(format!("{track} has no running modulation target"))
                    })?;
                    let p = bank.get(*id).filter(|p| p.automatable).ok_or_else(|| {
                        Refusal::Invalid(format!(
                            "{} has no automatable parameter {id}",
                            bank.plugin
                        ))
                    })?;
                    check_value(p, m.min)?;
                    check_value(p, m.max)?;
                }
                Command::SetInsertParam { insert, id, value } => {
                    let bank = self
                        .insert_bank(before, *insert)
                        .ok_or_else(|| Refusal::Invalid(format!("{insert} is not running")))?;
                    let p = bank.get(*id).ok_or_else(|| {
                        Refusal::Invalid(format!("{insert} has no parameter {id}"))
                    })?;
                    check_value(p, *value)?;
                    let knob =
                        knobs::Knob::new(SlotKey::Insert { insert: *insert }, p, gesture_start);
                    if let Some(i) = before.insert_mut(*insert) {
                        knob.remember(&mut i.params, &mut i.knob_players);
                    }
                    knobs.push(knob);
                }
                Command::SetParam {
                    track,
                    plugin,
                    id,
                    value,
                } => {
                    let bank = self.shared.controls(*track, plugin).ok_or_else(|| {
                        Refusal::Invalid(format!("{plugin} is not running on track {}", track.0))
                    })?;
                    let p = bank.get(*id).ok_or_else(|| {
                        Refusal::Invalid(format!("{plugin} has no parameter {id}"))
                    })?;
                    check_value(p, *value)?;
                    let knob =
                        knobs::Knob::new(SlotKey::Instrument { track: *track }, p, gesture_start);
                    if let Some(t) = before.tracks.iter_mut().find(|t| t.id == *track)
                        && let Some(slot) = Arc::make_mut(t)
                            .instrument
                            .as_mut()
                            .filter(|i| &i.plugin == plugin)
                    {
                        knob.remember(&mut slot.params, &mut slot.knob_players);
                    }
                    knobs.push(knob);
                }
                Command::Lock {
                    target: LockTarget::Param { track, id },
                } => {
                    let t = before.track(*track).ok_or(Refusal::NoTrack(*track))?;
                    if !t
                        .instrument
                        .as_ref()
                        .and_then(|i| self.shared.controls(*track, &i.plugin))
                        .is_some_and(|bank| bank.get(*id).is_some())
                    {
                        return Err(Refusal::Invalid(format!(
                            "{track} has no running parameter {id}"
                        )));
                    }
                }
                _ => {}
            }
        }
        Ok(knobs)
    }

    /// Prepare both versions of a change, including the knob positions undo restores.
    /// Previews pass through the same plugin, lock and ID checks as commits.
    fn prepare(
        &self,
        session: &Session,
        tx: &Transaction,
        at_tick: u64,
        gesture_start: ParameterStart,
        expect: Option<&[Created]>,
        tracks: &mut Vec<Arc<()>>,
    ) -> Result<(Session, Applied, Vec<knobs::Knob>), Refusal> {
        let mut before = session.clone();
        let knobs = self.check_plugins(tx, &mut before.project, gesture_start)?;
        let mut applied = apply_tx(session.clone(), tx, at_tick)?;
        if tx.cmds.iter().any(|c| {
            matches!(
                c,
                Command::RecordScene { scene: Some(_) }
                    | Command::RecordTimeline { start: Some(_) }
            )
        }) {
            let session = &applied.session;
            for (&id, source) in &session.perf.arming.audio {
                if session.perf.armed(id) {
                    let track = session.project.track(id).ok_or(Refusal::NoTrack(id))?;
                    self.shared
                        .inputs
                        .recording(track, source)
                        .map_err(Refusal::Invalid)?;
                }
            }
        }
        if expect.is_some_and(|ids| ids != applied.created) {
            return Err(Refusal::Invalid(IDS_MOVED.into()));
        }
        adopt_track_allocations(&session.project, &mut applied.session.project, tracks);
        self.keep_knobs(tx, &mut before.project);
        self.keep_knobs(tx, &mut applied.session.project);
        knobs::credit(
            &knobs,
            &tx.author,
            &before.project,
            &mut applied.session.project,
            None,
        );
        Ok((before, applied, knobs))
    }

    /// An observed target must match in each snapshot to receive the edit.
    fn commit_checked(
        &mut self,
        tx: Transaction,
        reply: Option<Reply>,
        gesture_start: ParameterStart,
        changed: &'static str,
        matches: impl Fn(&Project) -> bool,
    ) {
        if tx.at != At::Now || !matches(&self.session.project) {
            if let Some(reply) = reply {
                let _ = reply.send(Err(Refusal::Invalid(changed.into())));
            }
            return;
        }
        self.commit(
            tx,
            reply,
            CommitOptions {
                gesture_start,
                matches: Some(&|s| matches(&s.project)),
                ..Default::default()
            },
        );
    }

    /// Apply `tx` to the live session.  `bar` is the bar line it lands on,
    /// or `None` for now.  With `expect`, the transaction must create
    /// exactly that, or nothing of it is applied.
    fn commit(&mut self, tx: Transaction, reply: Option<Reply>, options: CommitOptions<'_>) {
        let CommitOptions {
            bar,
            gesture_start,
            expect,
            from_tick,
            matches,
            bus_mix,
            stopped,
            tracks,
        } = options;
        let mut added = Vec::new();
        let tracks = tracks.unwrap_or(&mut added);
        let (playing, tick) = self.shared.clock.get();
        let at_tick = bar.unwrap_or_else(|| {
            if !playing {
                return 0;
            }
            // Record the gesture against what the musician hears. Launches
            // and other scheduled commands still target the render clock.
            if tx.cmds.iter().all(|c| match c {
                Command::ArmAutomation { .. } | Command::TouchAutomation { .. } => true,
                Command::Stop => self.session.perf.writing.is_some(),
                _ => false,
            }) {
                return self
                    .shared
                    .clock
                    .recording_tick(Instant::now())
                    .unwrap_or(tick) as u64;
            }
            tick.ceil() as u64
        });
        let result = match stopped.is_some_and(|s| s.load(Ordering::Acquire)) {
            true => Err(Refusal::Invalid(STOPPED.into())),
            false => self.prepare(&self.session, &tx, at_tick, gesture_start, expect, tracks),
        };
        let outcome = result.map(|(mut before, applied, knobs)| {
            let mut session = applied.session;
            if from_tick.is_some() {
                // A locate ends this pass on the old clock.
                session.perf.timeline_pass = None;
            }
            if from_tick.is_none()
                && tx.cmds.iter().any(|cmd| {
                    matches!(
                        cmd,
                        Command::Play
                            | Command::Stop
                            | Command::PlaySong
                            | Command::PlayTimeline
                            | Command::RecordScene { scene: Some(_) }
                            | Command::AuditionTake { .. }
                            | Command::RecordTimeline { start: Some(_) }
                    )
                })
            {
                self.transport_source = None;
            }
            if applied.edited
                && let Some(label) = self
                    .history
                    .finish_departing(&before.project, &session.project)
            {
                self.sound_step(label);
                before.project.rev = self.last_rev;
                session.project.rev = self.last_rev + 1;
            }
            // Align attribution before recording either history snapshot.
            self.retire_bar(playing, tick);
            if bar.is_none()
                && session.perf.playing
                && let Some(switch) = &mut self.before_bar
                && matches.is_none_or(|accepts| accepts(&switch.before))
                && let Some(replay_tx) = bus_mix
                    .map_or(Some(Cow::Borrowed(&tx)), |(target, edit)| {
                        edit.resolve(target, &switch.before.project).map(Cow::Owned)
                    })
            {
                let prepared = [&before.project, &session.project];
                match replay_onto(
                    &switch.before,
                    prepared,
                    &applied.created,
                    &replay_tx,
                    at_tick,
                    tracks,
                ) {
                    Ok(mut sounding) => {
                        knobs::credit(
                            &knobs,
                            &tx.author,
                            &switch.before.project,
                            &mut sounding.project,
                            Some(&mut session.project),
                        );
                        switch.before = sounding;
                    }
                    Err(why) => log::info!(
                        "{} ({}) is heard from the bar line on: {why}",
                        tx.author,
                        tx.label
                    ),
                }
            }
            for cmd in &tx.cmds {
                if let Command::RecoverAudio { media } = cmd {
                    self.history.recover_audio(media);
                }
            }
            let mut landed_entry = None;
            if applied.edited {
                self.last_rev = session.project.rev;
                if self.journal.is_some()
                    && tx.cmds.iter().any(|c| {
                        matches!(
                            c,
                            Command::SetModulator { .. }
                                | Command::SetParam { .. }
                                | Command::SetInsertParam { .. }
                        )
                    })
                    && before.project != self.session.project
                {
                    self.learn_history(Snapshot {
                        project: before.project.clone(),
                        sounds: self.history.sounds.clone(),
                    });
                }
                self.history.edit(
                    tx.author.clone(),
                    &tx.label,
                    &before.project,
                    &mut session.project,
                );
                let entry = log_entry(&tx, &before.project, self.last_rev);
                log::info!(
                    "rev {} by {}: {} ({})",
                    entry.rev,
                    entry.author,
                    entry.label,
                    entry.lines.join("; ")
                );
                self.log.push(entry.clone());
                landed_entry = Some(entry);
            }
            if session.perf.playing && !before.perf.playing {
                self.shared
                    .clock
                    .song_finished
                    .store(false, Ordering::Release);
                if session.perf.audition.is_none() {
                    // Playback starts from the top: every playing clip with it.
                    for active in session.perf.active.values_mut() {
                        active.launch = 0;
                    }
                    if let Some(song) = &mut session.perf.song {
                        song.start = 0;
                    }
                }
            }
            let playing_now = session.perf.playing;
            self.session = session;
            if let Some(entry) = landed_entry {
                self.emit_journal(JournalEvent::Landed {
                    session: Box::new(self.session.clone()),
                    entry,
                    opened: None,
                    restored: false,
                    step: self.journal_step(false),
                });
            } else if before.perf.playing != playing_now {
                self.emit_journal(JournalEvent::Transport {
                    playing: playing_now,
                });
            }
            self.before_bar
                .take_if(|s| bar.is_some_and(|b| b != s.tick));
            if let Some(bar) = bar {
                let sounding = self.song.clone();
                let switch = self.before_bar.get_or_insert_with(|| BarSwitch {
                    tick: bar,
                    before: before.clone(),
                    song: sounding,
                    authors: Vec::new(),
                });
                switch.authors.push(tx.author.clone());
            } else if !self.session.perf.playing {
                self.before_bar = None;
            }
            // The clock can render between messages. Stop before restoring
            // the mix after a solo, and publish the new notes before Play.
            if before.perf.playing && !self.session.perf.playing {
                self.last_tempo_landing = None;
                self.shared.metronome.cancel();
                self.unsent.push_back(ClockMsg::Stop);
            }
            self.send_snapshot(bar);
            if self.session.perf.playing && (!before.perf.playing || from_tick.is_some()) {
                self.last_tempo_landing = None;
                let recording = !before.perf.playing
                    && self.session.perf.recording()
                    && from_tick.is_none()
                    && tx.cmds.iter().any(|c| match c {
                        Command::Play => tx.author == Author::User,
                        Command::RecordScene { scene: Some(_) }
                        | Command::RecordTimeline { start: Some(_) } => !tx.author.automated(),
                        _ => false,
                    });
                self.unsent.push_back(ClockMsg::Play {
                    from_tick: from_tick
                        .or_else(|| self.session.perf.timeline_pass.as_ref().map(|p| p.start))
                        .unwrap_or(0) as f64,
                    count_in: self.shared.metronome.request(recording),
                });
            }
            Done {
                rev: self.session.project.rev,
                adjusted_clip: match tx.cmds.first() {
                    Some(
                        Command::MoveNotes { clip, .. }
                        | Command::EditNotes { clip, .. }
                        | Command::Transpose { clip, .. },
                    ) if matches.is_some() => {
                        self.session.project.clip(*clip).map(|(_, c)| c.clone())
                    }
                    _ => None,
                },
                committed_tracks: if expect.is_some()
                    || (matches.is_some()
                        && (matches!(tx.cmds.first(), Some(Command::SplitPlacement { .. }))
                            || applied
                                .created
                                .iter()
                                .any(|c| matches!(c, Created::Clip(_) | Created::Track(_)))))
                {
                    self.session.project.tracks.clone()
                } else {
                    Vec::new()
                },
                installed_instruments: installed_instruments(
                    &tx,
                    &before.project,
                    &self.session.project,
                ),
                added_note: match tx.cmds.as_slice() {
                    [Command::AddNotes { clip, notes }] if notes.len() == 1 => self
                        .session
                        .project
                        .clip(*clip)
                        .map(|(_, c)| c.next_note - 1),
                    _ => None,
                },
                created: applied.created,
                landing_bar: bar,
            }
        });
        if let Err(refusal) = &outcome {
            log::warn!("{} refused ({}): {refusal}", tx.author, tx.label);
        }
        if outcome.is_ok() || bar.is_some() {
            self.publish();
        }
        if let Some(reply) = reply {
            let _ = reply.send(outcome);
        }
    }

    /// Make `project` (from undo or redo) the current one, as a new revision.
    fn restore(&mut self, mut snapshot: Snapshot, label: String) {
        for track in &mut snapshot.project.tracks {
            if let Some(saved) = &track.instrument
                && let Some(live) = self.session.project.instrument(track.id)
                && saved.same_install(live)
                && saved.instance() != live.instance()
            {
                Arc::make_mut(track)
                    .instrument
                    .as_mut()
                    .unwrap()
                    .retain_instance(live);
            }
        }
        if let (Some(writer), Some(stamp)) = (&self.cursor_writer, self.sounds.stamp()) {
            let (capture, sounds) = crate::projects::sound::CursorCapture::new(
                self.epoch(),
                self.session.project.rev,
                stamp,
            );
            let deadline = capture.deadline;
            if writer.send(capture).is_ok() {
                let parent = self
                    .shared
                    .view
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .current_step;
                let id = self.history.reserve_capture();
                let epoch = self.epoch();
                let rev = self.session.project.rev;
                let results = self.history_tx.clone();
                let done = Box::new(move |snapshot| {
                    let _ = results.send(HistoryReply::Source {
                        epoch,
                        parent,
                        step: id,
                        rev,
                        snapshot,
                    });
                });
                self.emit_journal(JournalEvent::Departing {
                    extra: crate::projects::journal::SourceStep { id, parent, done },
                    rev: self.session.project.rev,
                    sounds,
                    deadline,
                });
            }
        }
        self.last_rev += 1;
        snapshot.project.rev = self.last_rev;
        let project = snapshot.project.clone();
        self.restored_sounds = self.sounds.stamp().map(|_| Arc::new(snapshot));
        self.cursor_revision = self.last_rev;
        self.history_notice = (self.cursor_status == CursorStatus::Restoring)
            .then(|| "Step changed. Any pending plugin edits were discarded.".into());
        self.cursor_status = if self.after_cursor.is_some() {
            CursorStatus::Restoring
        } else {
            CursorStatus::Ready
        };
        let perf = &mut self.session.perf;
        if perf.audition.is_some() {
            perf.end_audition();
            if !perf.playing {
                self.shared.metronome.cancel();
                self.unsent.push_back(ClockMsg::Stop);
            }
        }
        perf.retain_inputs(|id| {
            self.session.project.track(id).is_some_and(|before| {
                project.track(id).is_some_and(|after| {
                    after.frozen.is_none() && Arc::ptr_eq(&before.allocation, &after.allocation)
                })
            })
        });
        perf.active.retain(|track, active| {
            project
                .clip(active.clip)
                .is_some_and(|(owner, _)| owner.id == *track)
        });
        if let Some(song) = &mut perf.song {
            song.overrides.retain(|t| project.track(*t).is_some());
            if !song.timeline && project.song.slots.is_empty() {
                perf.song = None;
                perf.playing = false;
                self.shared.metronome.cancel();
                self.unsent.push_back(ClockMsg::Stop);
            }
        }
        let entry = LogEntry {
            rev: self.last_rev,
            author: Author::User,
            label: label.clone(),
            lines: vec![label.clone()],
        };
        self.log.push(entry.clone());
        log::info!("rev {}: {label}", self.last_rev);
        self.session.project = project;
        self.emit_journal(JournalEvent::Landed {
            session: Box::new(self.session.clone()),
            entry,
            opened: None,
            restored: true,
            step: self.journal_step(true),
        });
        let (playing, tick) = self.shared.clock.get();
        self.retire_bar(playing, tick);
        if !self.session.perf.playing {
            self.last_tempo_landing = None;
        }
        if let Some(switch) = &mut self.before_bar {
            switch.before.project = self.session.project.clone();
        }
        self.send_snapshot(None);
        self.publish();
    }

    fn send_snapshot(&mut self, bar: Option<u64>) {
        let pending = self.before_bar.as_ref().filter(|_| bar.is_none());
        let compile = |session: &Session, switch_at| {
            let mut snap = compile_playback(&session.project, &session.perf, switch_at);
            if let Some(pass) = &session.perf.timeline_pass
                && let Some(draft) = self.shared.recording.timeline(pass)
                && let Some(song) = &mut snap.song
            {
                let song = Arc::make_mut(song);
                for (&id, takes) in &draft.playback {
                    if !snap.muted.contains(&id) {
                        song.lanes.entry(id).or_default();
                        song.recording.insert(id, takes.clone());
                    }
                }
            }
            snap.epoch = self.opened.as_ref().map_or(0, |o| o.rev);
            if let Some((_, bpm)) = self.tempo_source {
                // An outside clock sets the tempo, the song's changes too.
                snap.tempo.bpm = bpm;
                snap.tempo_changes = Arc::default();
            }
            snap
        };
        let snap = compile(&self.session, bar.or_else(|| pending.map(|s| s.tick)));
        self.song = snap.song.clone();
        let mut sounding = None;
        let msg = match pending {
            Some(switch) => {
                let now = compile(&switch.before, None);
                sounding = Some(now.song.clone());
                ClockMsg::BeforeBar {
                    now: Box::new(now),
                    on_bar: Box::new(snap),
                }
            }
            None => ClockMsg::Snapshot(Box::new(snap)),
        };
        // Until the line, the view and the lines ahead follow the song the
        // clock plays, with what is heard at once replayed onto it.
        if let (Some(song), Some(switch)) = (sounding, &mut self.before_bar) {
            switch.song = song;
        }
        self.unsent.push_back(msg);
        self.flush();
    }

    fn flush(&mut self) {
        while let Some(msg) = self.unsent.pop_front() {
            if let Err(rtrb::PushError::Full(msg)) = self.to_clock.push(msg) {
                self.unsent.push_front(msg);
                break;
            }
        }
        // Without a clock nothing drains the ring; only the latest
        // snapshot matters then.
        if self.unsent.len() > RING {
            self.unsent.drain(..self.unsent.len() - RING);
        }
    }

    fn upcoming(&self) -> Option<Upcoming> {
        let switch = self.before_bar.as_ref();
        let landing_bar = switch.map(|s| s.tick).or(self.pending_bar)?;
        let mut session = self.session.clone();
        let mut authors = switch.map(|s| s.authors.clone()).unwrap_or_default();
        if self.pending_bar == Some(landing_bar) {
            for Queued {
                tx,
                expect,
                guard,
                tracks,
                ..
            } in &self.pending
            {
                if guard.as_ref().is_some_and(|g| !(g.matches)(&session)) {
                    continue;
                }
                let tracks = &mut tracks.borrow_mut();
                if let Ok((_, applied, _)) = self.prepare(
                    &session,
                    tx,
                    landing_bar,
                    ParameterStart::Bank,
                    expect.as_deref(),
                    tracks,
                ) {
                    session = applied.session;
                    authors.push(tx.author.clone());
                }
            }
        }
        (!authors.is_empty()).then_some(Upcoming {
            project: session.project,
            performance: session.perf,
            landing_bar,
            authors,
        })
    }

    fn publish(&self) {
        let mut view = View {
            effective_bpm: self.effective_bpm(),
            tempo_source: self.tempo_source.map(|(source, _)| source),
            song: self.song.clone(),
            session: self.session.clone(),
            closing_since: self.closing_since,
            upcoming: self.upcoming(),
            before_bar: self
                .before_bar
                .as_ref()
                .map(|s| (s.tick, s.before.project.clone(), s.song.clone())),
            last_tempo_landing: self.last_tempo_landing,
            undo: self
                .history
                .line
                .get(..self.history.position)
                .and_then(|past| past.last())
                .map(|step| step.label.clone()),
            redo: self
                .history
                .line
                .get(self.history.position)
                .map(|step| step.label.clone()),
            history: Arc::clone(&self.history.line),
            history_cursor: self.history.position,
            history_tree: Arc::clone(&self.history.steps),
            current_step: self.history.cursor(),
            cursor_status: self.cursor_status,
            history_notice: self.history_notice.clone(),
            history_sounds: self.history.sounds.clone(),
            checkpoints: Arc::clone(&self.checkpoints),
            restored_sounds: self.restored_sounds.clone(),
            cursor_revision: self.cursor_revision,
            cursor_started_ns: 0,
            log: Arc::new(self.log.clone()),
            opened: self.opened.clone(),
        };
        let mut current = self.shared.view.write().unwrap_or_else(|e| e.into_inner());
        // Timestamp the handoff under the publication lock. An ordinary edit or
        // editor acknowledgement must not move the boundary past a new gesture.
        if view.epoch() == current.epoch() {
            view.cursor_started_ns = if view.cursor_revision == current.cursor_revision {
                current.cursor_started_ns
            } else {
                km_ipc::handover::now_ns()
            };
        }
        self.shared
            .recording
            .transition(&current.session.perf, &view.session.perf, Instant::now());
        *current = Arc::new(view);
    }
}

//! The supervisor: one helper process per plugin, a track's instrument or
//! an insert on a track, a bus or the master.
//!
//! It watches the project for plugins, starts a `km-host` for each on its
//! strip's chain (one block of shared memory per strip, a fixed stage per
//! plugin) and hands the engine a new [`MixPlan`] whenever what runs, the
//! faders, sends or delays change.  It also looks after the helpers.  One
//! that dies, or whose chain stays late for [`STUCK`], is killed; its
//! strip's chain is rebuilt for the others, so only that plugin is missing
//! (a track without its instrument is silent) until a reload.  A plugin's
//! state is captured after it has been quiet for [`QUIET`] and before its
//! helper goes, and is kept per slot and plugin, so a reload, or an undo
//! that brings a plugin back, restores its sound.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::hash::{BuildHasher, Hash, Hasher, RandomState};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, unbounded};
use km_ipc::client::HelperClient;
use km_ipc::handover::{chain_idle, now_ns};
use km_ipc::shm::{Chain, MAX_FRAMES, MAX_STAGES};
pub use km_ipc::wire::Preset;
use km_ipc::wire::{Edit, Notice, ParamInfo, Reply, Request};
use serde::{Deserialize, Serialize};

use super::listen::ListenRing;
use super::meter::Meter;
use super::mix::Input;
use super::params::{Gestures, Parameters};
use super::pcm::{self, PcmInput, PcmRing};
use super::registry::{Entry, Registry};
use super::routing::{Key, Node, Routing};
use super::{
    BusStrip, ChainPlan, Delay, MasterStrip, MixPlan, PlanSender, Stage, Strip, StripStatus,
};
use crate::command::Command;
use crate::conductor::{self, Handle, View};
use crate::model::mixer::InsertInstance;
use crate::model::{BusId, Insert, InsertId, Project, StripRef, TrackId};

/// A chain late for this long has its helper killed.
pub const STUCK: Duration = Duration::from_millis(500);
/// A plugin's state is captured once it has been quiet this long.
pub const QUIET: Duration = Duration::from_secs(2);
/// What a plugin reports this soon after the supervisor gave it a state or
/// started it is the plugin settling, not a change.
const SETTLING: Duration = Duration::from_secs(5);
/// How often the supervisor looks at the project and its helpers.
const TICK: Duration = Duration::from_millis(20);
/// Longest a request to a helper may take, loading a big plugin included.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest a helper that is about to go may take to hand over its state.
const LAST_STATE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a removed plugin's helper outlives it, so the engine has taken
/// the plan without it before the helper stops answering.
const GRACE: Duration = Duration::from_millis(200);
/// States of removed plugins kept for an undo, at most.
const SHELF: usize = 32;
/// How long an opening waits for the engine to finish with what it sent a
/// plugin that stays, before the plugin takes its saved state.
const SETTLE: Duration = Duration::from_millis(100);

/// One plugin the supervisor runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SlotKey {
    Instrument { track: TrackId },
    Insert { insert: InsertId },
}

impl SlotKey {
    fn bypassed(self, project: &Project) -> bool {
        match self {
            Self::Instrument { track } => project.instrument(track).is_some_and(|i| i.bypass),
            Self::Insert { insert } => project.insert(insert).is_some_and(|(strip, _, i)| {
                if let StripRef::Track { track } = strip
                    && i.midi_effect
                    && project.instrument(track).is_some_and(|s| s.bypass)
                {
                    return true;
                }
                i.bypass
            }),
        }
    }

    fn overrides(self, project: &Project) -> Option<&BTreeMap<u32, f64>> {
        match self {
            Self::Instrument { track } => Some(&project.track(track)?.instrument.as_ref()?.params),
            Self::Insert { insert } => project.insert(insert).map(|(_, _, i)| &i.params),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotState {
    Loading,
    Running,
    /// The helper died or stopped answering; a reload restarts it.
    Crashed,
    /// The plugin did not load or start; a reload tries again.
    Failed,
}

/// What the UI and the API see of one plugin.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StripInfo {
    pub slot: SlotKey,
    pub strip: StripRef,
    pub plugin: String,
    pub name: String,
    pub state: SlotState,
    /// Why it crashed or failed.
    pub message: Option<String>,
    /// Its chain is missing its deadlines right now.
    pub late: bool,
    pub editor: bool,
    /// The helper's audio thread got real-time priority.
    pub realtime: bool,
    pub pid: Option<u32>,
    /// Frames the plugin delays its sound by.
    pub latency: u32,
}

/// A point of the mix to listen to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ListenPoint {
    /// A track after its fader and pan.
    Track(TrackId),
    /// A bus after its fader and pan.
    Bus(BusId),
    /// The master as heard: after its gain and the safety limiter.
    Master,
}

/// What a point of the mix sounded like lately.
#[derive(Clone, Debug, PartialEq)]
pub struct Listened {
    pub sample_rate: u32,
    /// Stereo, the oldest first.
    pub frames: Vec<[f32; 2]>,
}

/// The points being kept, and their rings.
pub type Listening = BTreeMap<ListenPoint, Arc<ListenRing>>;

/// Before the supervisor starts a plugin, persist the session and small states
/// read from running plugins. Empty bytes clear a slot. Omitted slots keep
/// their previous durable states.
pub type BeforeLoad = Arc<dyn Fn(&crate::command::Session, Vec<Seed>) + Send + Sync>;

/// A plugin edit observed by the supervisor serving this project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettledState {
    pub engine_instance: u64,
    pub sequence: u64,
    pub epoch: u64,
    pub revision: u64,
    pub slot: SlotKey,
    /// The helper incarnation within this engine; changes on relaunch.
    pub slot_instance: u64,
    pub plugin: String,
    /// Last confirmed sound before this edit, when the helper could provide one.
    pub previous: Option<Arc<[u8]>>,
    /// None means defer these bytes until a forced boundary. Some(empty)
    /// is an observed empty state, which supersedes any previous bytes.
    pub bytes: Option<Vec<u8>>,
    /// A confirmed large sound retained in memory until a storage boundary.
    pub deferred: Option<Arc<[u8]>>,
}

/// Called on the supervisor thread. Enqueue the event and return without
/// waiting for storage or for another supervisor request.
pub type OnSettled = Arc<dyn Fn(SettledState) + Send + Sync>;

pub(crate) const SOUND_CURSOR_MOVED: &str = "The history moved while the sound was loading.";
pub(crate) const SOUND_DESTINATION_CHANGED: &str =
    "The destination device changed while the sound was loading.";

/// Explicit loads carry the source cursor and wait for in-memory acceptance.
/// Background observations have no waiter.
pub(crate) type OnSoundChange =
    Arc<dyn Fn(SettledState, Option<u64>) -> Result<(), String> + Send + Sync>;

enum Sound<'a> {
    Observed(&'a [u8]),
    Loaded(&'a [u8]),
}

#[derive(Default)]
struct SettledObserver(Mutex<Option<OnSoundChange>>);

impl SettledObserver {
    fn changed(
        &self,
        engine: u64,
        changes: &AtomicU64,
        view: &View,
        key: SlotKey,
        slot: &Slot,
        sound: Sound<'_>,
    ) -> Result<(), String> {
        let sequence = changes.fetch_add(1, Ordering::AcqRel) + 1;
        let hook = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(hook) = hook else { return Ok(()) };
        let (state, cursor) = match sound {
            Sound::Observed(bytes) => (bytes, None),
            Sound::Loaded(bytes) => (bytes, Some(view.cursor_revision)),
        };
        let ordinary = ordinary_payload(state);
        hook(
            SettledState {
                engine_instance: engine,
                sequence,
                epoch: view.epoch(),
                revision: view.session.project.rev,
                slot: key,
                slot_instance: slot.helper_instance,
                plugin: slot.plugin.clone(),
                previous: slot.saved.as_deref().map(Arc::from),
                bytes: ordinary.map(<[u8]>::to_vec),
                deferred: ordinary.is_none().then(|| Arc::from(state)),
            },
            cursor,
        )
    }
}

fn ordinary_payload<T: AsRef<[u8]>>(state: T) -> Option<T> {
    (state.as_ref().len() <= crate::projects::journal::LARGE_STATE_BYTES).then_some(state)
}

fn next_instance() -> u64 {
    // All supervisors and helper launches are distinct within the process.
    // Start the sequence at a random nonce so restarted processes do not
    // reuse the same initial identifiers in an existing journal.
    static NEXT: LazyLock<AtomicU64> =
        LazyLock::new(|| AtomicU64::new(RandomState::new().build_hasher().finish()));
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn same_snapshot(left: &View, right: &View) -> bool {
    left.epoch() == right.epoch() && left.session.project.rev == right.session.project.rev
}

fn require_snapshot(source: &View, current: &View) -> Result<(), String> {
    if same_snapshot(source, current) {
        Ok(())
    } else if source.epoch() != current.epoch() {
        Err(conductor::REPLACED.into())
    } else {
        Err("The project changed before the sound was ready. Try again.".into())
    }
}

pub(crate) enum PluginChange {
    State(Vec<u8>),
    Preset(String),
}

#[derive(Clone, PartialEq)]
pub(crate) struct PluginTarget {
    slot: SlotKey,
    plugin: Option<String>,
    epoch: Option<u64>,
    instance: Option<InsertInstance>,
    pid: Option<u32>,
}

impl PluginTarget {
    fn slot(slot: SlotKey) -> Self {
        Self {
            slot,
            plugin: None,
            epoch: None,
            instance: None,
            pid: None,
        }
    }

    /// A preset choice stays with the device and helper that supplied its list.
    pub(crate) fn displayed(
        device: &StripInfo,
        epoch: u64,
        instance: InsertInstance,
    ) -> Option<Self> {
        Some(Self {
            slot: device.slot,
            plugin: Some(device.plugin.clone()),
            epoch: Some(epoch),
            instance: Some(instance),
            pid: Some(device.pid?),
        })
    }

    fn resolve<'a>(&self, state: &'a mut State, view: &View) -> Result<&'a mut Slot, String> {
        if self.epoch.is_some_and(|epoch| epoch != view.epoch()) {
            return Err(conductor::REPLACED.into());
        }
        let slot = state
            .slots
            .get_mut(&self.slot)
            .ok_or_else(|| not_found(self.slot))?;
        if !slot.holds(&self.plugin) {
            return Err(slot.not(&self.plugin));
        }
        if self.instance.is_some() && self.instance != slot.instance
            || self.pid.is_some() && self.pid != slot.helper.as_ref().map(HelperClient::pid)
        {
            return Err("The device was replaced before its sound could be loaded.".into());
        }
        Ok(slot)
    }
}

fn not_found(key: SlotKey) -> String {
    match key {
        SlotKey::Instrument { track } => format!("track {} has no instrument", track.0),
        SlotKey::Insert { insert } => format!("{insert} is not running"),
    }
}

/// An activated insert's auxiliary audio input, even before a source is chosen.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyInfo {
    pub insert: InsertId,
    pub(crate) instance: InsertInstance,
    pub channels: u8,
    /// Stereo peaks before any mono fold-down in the helper.
    pub level: [f32; 2],
    /// Frames of compensation applied to the sidechain.
    pub delay: usize,
}

struct KeyMeter {
    insert: InsertId,
    instance: InsertInstance,
    channels: u8,
    delay: usize,
    meter: Option<Arc<Meter>>,
}

/// Every strip's level meter, the master's included.
pub type Meters = BTreeMap<ListenPoint, Arc<Meter>>;

/// What the callback keeps of points of the mix besides mixing them.
#[derive(Clone, Default)]
pub struct Taps {
    /// The strips whose sound to keep.
    pub listening: Listening,
    /// The strips whose part of the master to keep.
    pub stems: Listening,
    pub meters: Meters,
}

/// One strip's level, at one moment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Level {
    pub point: ListenPoint,
    /// Each side's peak, falling 20 dB a second (linear; 1 is full scale).
    pub level: [f32; 2],
    /// Each side's highest sample since the last reset.
    pub held: [f32; 2],
}

/// Tracks fed sound from outside the plugins, and their rings.
pub type Feeds = BTreeMap<TrackId, Arc<PcmRing>>;

/// A running plugin of a chain, for [`mix_plan`].
pub struct RunningStage {
    /// Stable through parameter rescans, unique to this helper launch.
    pub helper_instance: u64,
    /// `None` for the instrument.
    pub insert: Option<InsertId>,
    pub slot: usize,
    pub key_channels: u8,
    pub latency: u32,
    pub parameters: Arc<Parameters>,
}

/// A strip's chain and the plugins running on it.
pub struct Running {
    pub strip: StripRef,
    pub chain: Arc<Chain>,
    pub status: Arc<StripStatus>,
    pub stages: Vec<RunningStage>,
}

/// The chain of `strip` with the running plugins `inserts` names (after
/// its instrument, if `instrument`), and the frames it delays by.
fn chain_plan(
    project: &Project,
    running: &[Running],
    strip: StripRef,
    instrument: bool,
    inserts: &[Insert],
    keys: &mut Vec<Key>,
) -> Option<(ChainPlan, usize)> {
    let r = running.iter().find(|r| r.strip == strip)?;
    let active = |i: &Insert| {
        r.stages
            .iter()
            .find(|s| !i.bypass && s.insert == Some(i.id))
    };
    let (midi, audio) = inserts.split_at(inserts.partition_point(|i| i.midi_effect));
    let mut stages = Vec::new();
    let mut latency = 0;
    let mut append = |s: &RunningStage| {
        let key = s.insert.filter(|_| s.key_channels > 0).and_then(|id| {
            let insert = inserts.iter().find(|i| i.id == id)?;
            let index = keys.len();
            keys.push(Key::new(project, insert));
            Some(index)
        });
        stages.push(Stage {
            helper_instance: s.helper_instance,
            slot: s.slot,
            parameters: s.parameters.clone(),
            insert: s.insert,
            before: latency,
            controls: Default::default(),
            key,
        });
        latency += s.latency as usize;
    };
    if instrument {
        let synth = r.stages.iter().find(|s| s.insert.is_none())?;
        for effect in midi.iter().filter_map(active) {
            append(effect);
        }
        append(synth);
    }
    for effect in audio.iter().filter_map(active) {
        append(effect);
    }
    if stages.is_empty() {
        return None;
    }
    let plan = ChainPlan {
        chain: r.chain.clone(),
        stages,
        status: r.status.clone(),
        hold: None,
    };
    Some((plan, latency))
}

/// What the engine mixes: every track whose instrument runs, in the
/// project's order, through its running inserts and fader into its sends
/// and the master; every bus through its running inserts and fader; the
/// master's running inserts and gain.  A track without an instrument that
/// `fed` names plays its ring the same way.  Delay lines hold each track
/// back to the latest track and each bus to the latest bus, and the
/// tracks' path to the master by the buses' latency as well, so every path
/// arrives at once.  `taps` say what to keep of each point besides.
pub fn mix_plan(project: &Project, running: &[Running], taps: &Taps, fed: &Feeds) -> MixPlan {
    let ring = |point| taps.listening.get(&point).cloned();
    let stem = |point| taps.stems.get(&point).cloned();
    let meter = |point| taps.meters.get(&point).cloned();
    let tree = project.track_tree();
    let mut keys = Vec::new();
    let tracks: Vec<_> = project
        .tracks
        .iter()
        .filter_map(|t| {
            let strip = StripRef::Track { track: t.id };
            if t.frozen.is_some() {
                let input = Input::Audio(crate::sequencer::render::audio::Voice::new(MAX_FRAMES));
                return Some((t, None, 0, input));
            }
            let input = match &t.instrument {
                Some(i) if !i.bypass => {
                    let (chain, latency) =
                        chain_plan(project, running, strip, true, &t.inserts, &mut keys)?;
                    return Some((t, Some(chain), latency, Input::Instrument));
                }
                Some(_) => Input::Instrument,
                None if t.is_audio() => {
                    Input::Audio(crate::sequencer::render::audio::Voice::new(MAX_FRAMES))
                }
                None if t.is_group() => Input::Group([vec![0.; MAX_FRAMES], vec![0.; MAX_FRAMES]]),
                None => Input::External(fed.get(&t.id)?.clone()),
            };
            let chain = chain_plan(project, running, strip, false, &t.inserts, &mut keys);
            let latency = chain.as_ref().map_or(0, |c| c.1);
            Some((t, chain.map(|c| c.0), latency, input))
        })
        .collect();
    let buses: Vec<_> = project
        .buses
        .iter()
        .map(|b| {
            let chain = chain_plan(
                project,
                running,
                StripRef::Bus { bus: b.id },
                false,
                &b.inserts,
                &mut keys,
            );
            let latency = chain.as_ref().map_or(0, |c| c.1);
            (b, chain.map(|c| c.0), latency)
        })
        .collect();
    let master = chain_plan(
        project,
        running,
        StripRef::Master,
        false,
        &project.master.inserts,
        &mut keys,
    );
    let sources =
        tracks
            .iter()
            .enumerate()
            .map(|(i, (t, c, own, _))| {
                (
                    StripRef::Track { track: t.id },
                    Node::Track(i),
                    c.as_ref(),
                    *own,
                )
            })
            .chain(buses.iter().enumerate().map(|(i, (b, c, own))| {
                (StripRef::Bus { bus: b.id }, Node::Bus(i), c.as_ref(), *own)
            }));
    let routing = Routing::new(project, sources, master.as_ref().map(|m| &m.0), &mut keys);
    let track_latency = routing.tracks;
    let master_latency = master.as_ref().map_or(0, |m| m.1);
    let latency = routing.master + master_latency;
    let strips: Vec<Strip> = tracks
        .into_iter()
        .map(|(t, mut chain, _, input)| {
            let mut pre_sends = Vec::new();
            let mut post_sends = Vec::new();
            for s in &t.sends {
                let Some(at) = project.buses.iter().position(|b| b.id == s.bus) else {
                    continue;
                };
                match s.tap {
                    crate::model::SendTap::Pre => pre_sends.push((at, s.level)),
                    crate::model::SendTap::Post => post_sends.push((at, s.level)),
                }
            }
            let path = &routing.paths[&StripRef::Track { track: t.id }];
            path.align(&mut chain);
            let latency = path.output;
            let near = track_latency - latency;
            let audible = tree[&t.id].audible;
            Strip {
                track: t.id,
                owner: t.audio_owner().clone(),
                chain,
                mix: t.mix,
                fader: super::automation::Lag::new(latency),
                levels: t
                    .sends
                    .iter()
                    .map(|s| {
                        (
                            s.bus,
                            super::automation::Lag::new(
                                routing.paths[&StripRef::Bus { bus: s.bus }].input,
                            ),
                        )
                    })
                    .collect(),
                audible,
                gains: if audible {
                    t.mix.channel_gains(false)
                } else {
                    [0.; 2]
                },
                latency,
                parent: routing.destination(t.parent, latency),
                keys: path.sends.clone(),
                pre_sends,
                post_sends,
                pre_delay: (near != 0 && !t.sends.is_empty()).then(|| Delay::new(near, near)),
                delay: Delay::new(near, routing.master - latency),
                listen: ring(ListenPoint::Track(t.id)),
                stem: stem(ListenPoint::Track(t.id)),
                input,
                meter: meter(ListenPoint::Track(t.id)),
            }
        })
        .collect();
    let buses = buses
        .into_iter()
        .map(|(b, mut chain, _)| {
            let path = &routing.paths[&StripRef::Bus { bus: b.id }];
            path.align(&mut chain);
            let late = routing.master - path.output;
            let mut strip = BusStrip::new(
                b.id,
                chain,
                b.mix.channel_gains(false),
                Delay::new(late, late),
            );
            strip.keys = path.sends.clone();
            strip.advance = track_latency - path.input;
            strip.listen = ring(ListenPoint::Bus(b.id));
            strip.stem = stem(ListenPoint::Bus(b.id));
            strip.meter = meter(ListenPoint::Bus(b.id));
            strip
        })
        .collect();
    MixPlan {
        lifetime: Arc::default(),
        positions: Default::default(),
        audio: strips
            .iter()
            .enumerate()
            .filter(|(_, s)| matches!(s.input, Input::Audio(_)))
            .map(|(i, s)| (s.track, i))
            .collect(),
        strips,
        layers: routing.layers,
        keys,
        buses,
        master: MasterStrip {
            chain: master.map(|m| m.0),
            gain: project.master.gain,
            listen: ring(ListenPoint::Master),
            meter: meter(ListenPoint::Master),
        },
        latency,
        master_latency,
        epoch: 0,
    }
}

/// What the supervisor needs to start helpers.
pub struct Config {
    pub helper: PathBuf,
    pub sample_rate: u32,
    /// The core the helpers' audio threads share with the engine.
    pub cpu: Option<u16>,
    /// With parallel chains, the cores the strips' chains spread over
    /// (each strip's helpers on one); empty: every chain on `cpu`.
    pub cores: Vec<u16>,
}

/// The core for a new strip's chain: of `cores`, the one fewest of the
/// strips' chains in `used` run on (the first of those); `None` without
/// cores.
pub fn least_used_core(cores: &[u16], used: impl Iterator<Item = u16>) -> Option<u16> {
    let mut counts: Vec<(u16, usize)> = cores.iter().map(|&c| (c, 0)).collect();
    for core in used {
        if let Some((_, n)) = counts.iter_mut().find(|(c, _)| *c == core) {
            *n += 1;
        }
    }
    let fewest = counts.iter().map(|&(_, n)| n).min()?;
    counts
        .into_iter()
        .find(|&(_, n)| n == fewest)
        .map(|(c, _)| c)
}

/// The exact plugin and project whose native window or helper the caller saw.
struct SlotIntent {
    plugin: String,
    pid: Option<u32>,
    epoch: u64,
}

enum Ask {
    AfterCursor(CursorCompletion),
    Editor(
        SlotKey,
        Option<SlotIntent>,
        bool,
        Sender<Result<(), String>>,
    ),
    Reload(SlotKey, Option<SlotIntent>, Sender<Result<(), String>>),
    Params(SlotKey, Sender<Result<Vec<ParamInfo>, String>>),
    /// The plugin key the asker means (`None`: whatever the slot holds).
    State(
        SlotKey,
        Option<String>,
        Option<(u64, InsertInstance)>,
        Sender<Result<Vec<u8>, String>>,
    ),
    ChangeState(PluginTarget, PluginChange, Sender<Result<(), String>>),
    Presets(PluginTarget, Sender<Result<Vec<Preset>, String>>),
    Boundary {
        epoch: u64,
        revision: u64,
        at: CaptureAt,
        reply: Sender<Result<CapturedStates, String>>,
    },
    /// The revision, and whether a plugin that does not answer fails the lot.
    ProjectStates(u64, bool, Sender<Result<Vec<Seed>, String>>),
    /// The revision: its states as last known, no plugin asked.
    KnownStates(u64, Sender<Result<Vec<Seed>, String>>),
    /// A copy of the project at a revision, and the slots it names.
    StatesFor(u64, Vec<SlotOwner>, Sender<Result<Vec<Seed>, String>>),
    /// The project the states are of ([`View::epoch`]), and the states.
    Restore(u64, Vec<Seed>, Sender<Result<Restored, String>>),
}

struct CursorCompletion {
    epoch: u64,
    cursor: u64,
    deadline: Instant,
    done: Box<dyn FnOnce(Result<(), String>) + Send>,
}

/// The storage operations that require every plugin's current bytes, regardless of size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureAt {
    Checkpoint,
    CursorMove,
    Switch,
    Close,
}

/// Keep the entire value alive through the durable cursor, switch or close operation.
/// Dropping it releases the source if the conductor still has that project open.
#[derive(Debug)]
pub struct CapturedStates {
    pub epoch: u64,
    pub revision: u64,
    pub engine_instance: u64,
    pub sequence: u64,
    pub states: Vec<Seed>,
    /// Current owners whose helper could only supply a cached or shelved fallback.
    pub unavailable: Vec<(SlotKey, String)>,
    pub(crate) _hold: Option<Arc<()>>,
}

struct SealedSource {
    epoch: u64,
    hold: Arc<()>,
    cursor: u64,
    /// Native windows to reopen if the handoff is abandoned.
    editors: Vec<(SlotKey, u64)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptureMode {
    Save,
    BestEffort,
    Boundary,
}

/// How [`Supervisor::restore_states`] went: the slots it set, and those it
/// could not, with why.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Restored {
    pub set: Vec<SlotKey>,
    pub skipped: Vec<(SlotKey, String)>,
}

/// How everyone else reaches the supervisor.  Its thread ends, and kills
/// every helper, when the last handle is dropped.
#[derive(Clone)]
pub struct Supervisor {
    asks: Sender<Ask>,
    epoch: Arc<std::sync::atomic::AtomicU64>,
    changes: Arc<AtomicU64>,
    engine_instance: u64,
    settled: Arc<SettledObserver>,
    before_load: Arc<Mutex<Option<BeforeLoad>>>,
    status: Arc<RwLock<Arc<Vec<StripInfo>>>>,
    listening: Arc<Mutex<Listening>>,
    fed: Arc<Mutex<Feeds>>,
    stems: Arc<Mutex<Listening>>,
    meters: Arc<Mutex<Meters>>,
    keys: Arc<Mutex<Vec<KeyMeter>>>,
    sample_rate: u32,
}

impl Supervisor {
    /// Enqueue completion of a published history move. A surviving editor must
    /// finish its source gestures and take the destination controls before a
    /// successful reply can prompt the next native gesture.
    /// The callback runs on the supervisor, or immediately if it has stopped.
    pub fn after_cursor(
        &self,
        epoch: u64,
        cursor: u64,
        done: impl FnOnce(Result<(), String>) + Send + 'static,
    ) {
        let completion = CursorCompletion {
            epoch,
            cursor,
            deadline: Instant::now() + REQUEST_TIMEOUT,
            done: Box::new(done),
        };
        if let Err(crossbeam_channel::SendError(Ask::AfterCursor(completion))) =
            self.asks.send(Ask::AfterCursor(completion))
        {
            (completion.done)(Err("the engine has stopped".into()));
        }
    }

    /// Feed `track` sound from outside the plugins (speech, say): what the
    /// input pushes plays through the track's inserts, fader, pan and
    /// sends, as long as the track has no instrument.  One input a track;
    /// dropping it lets what is queued play out.
    pub fn pcm_input(&self, track: TrackId) -> Result<PcmInput, String> {
        self.pcm_input_in(None, track)
    }

    /// [`pcm_input`](Self::pcm_input) for the project of `epoch`, if one is
    /// named: refused once another one is open, so that its tracks never
    /// play what was meant for the one before.
    pub fn pcm_input_in(&self, epoch: Option<u64>, track: TrackId) -> Result<PcmInput, String> {
        let mut fed = self.fed.lock().unwrap_or_else(|e| e.into_inner());
        // Checked under the feeds' lock, which an opening holds while it
        // moves the epoch on and retires the feeds.
        if epoch.is_some_and(|e| e != self.epoch()) {
            return Err(crate::conductor::REPLACED.into());
        }
        if fed.get(&track).is_some_and(|ring| ring.is_open()) {
            return Err(format!("track {} has a sound input already", track.0));
        }
        let (input, ring) = pcm::channel(self.sample_rate);
        fed.insert(track, ring);
        Ok(input)
    }

    /// The project the plugins are of ([`View::epoch`]), as far as the
    /// supervisor has opened it.
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Put the plugin states of a step of the history (`seeds`, of the
    /// project of `epoch`) into the plugins that run, as moving through the
    /// history does: only where a state is not the one a plugin has, and as
    /// the supervisor's own load does, so what a plugin reports while it
    /// settles is no edit.  Never counted in
    /// [`state_changes`](Self::state_changes).  Refused with
    /// [`conductor::REPLACED`] once another project is open.
    pub fn restore_states(&self, epoch: u64, seeds: Vec<Seed>) -> Result<Restored, String> {
        self.ask(|reply| Ask::Restore(epoch, seeds, reply))
    }

    /// How often a plugin's state changed without a command: a state or
    /// preset loaded on request, at once; a change the plugin reported (a
    /// patch picked in its own window) once it has been quiet for [`QUIET`],
    /// if its state differs from the last settled sound. Project boundaries
    /// and bounces leave a pending report for the quiet check. Excludes what the
    /// supervisor loads itself (a project opened, a plugin started from its
    /// saved state), nor what a plugin reports while it settles after that.
    pub fn state_changes(&self) -> u64 {
        self.changes.load(Ordering::Acquire)
    }

    pub fn engine_instance(&self) -> u64 {
        self.engine_instance
    }

    /// Register the recipient for subsequent settled plugin edits.
    pub fn on_settled(&self, hook: OnSettled) {
        self.on_sound_change(Arc::new(move |event, _| {
            hook(event);
            Ok(())
        }));
    }

    pub(crate) fn on_sound_change(&self, hook: OnSoundChange) {
        *self.settled.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// Every plugin: instruments and inserts, by strip.
    pub fn status(&self) -> Arc<Vec<StripInfo>> {
        self.status
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The ring keeping what a track or bus adds to the master, delay
    /// compensated, from now on (for bouncing stems).
    pub fn stem(&self, at: ListenPoint) -> Result<Arc<ListenRing>, String> {
        if at == ListenPoint::Master {
            return Err("the master is the mix itself, not a stem of it".into());
        }
        let mut stems = self.stems.lock().unwrap_or_else(|e| e.into_inner());
        let new = || Arc::new(ListenRing::new(self.sample_rate));
        Ok(stems.entry(at).or_insert_with(new).clone())
    }

    /// Have `hook` called before each plugin starts (see [`BeforeLoad`]).
    pub fn before_load(&self, hook: BeforeLoad) {
        *self.before_load.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    pub(crate) fn before_load_with_sequence(
        &self,
        hook: impl Fn(&crate::command::Session, Vec<Seed>, u64) + Send + Sync + 'static,
    ) {
        let changes = self.changes.clone();
        self.before_load(Arc::new(move |session, states| {
            hook(session, states, changes.load(Ordering::Acquire))
        }));
    }

    pub fn keys(&self) -> Vec<KeyInfo> {
        let keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        keys.iter()
            .map(|k| KeyInfo {
                insert: k.insert,
                instance: k.instance.clone(),
                channels: k.channels,
                delay: k.delay,
                level: k.meter.as_ref().map_or([0.; 2], |meter| meter.level()),
            })
            .collect()
    }

    /// Every strip's level and the master's, as the callback left them.
    pub fn levels(&self) -> Vec<Level> {
        let meters = self.meters.lock().unwrap_or_else(|e| e.into_inner());
        let level = |(point, meter): (&ListenPoint, &Arc<Meter>)| Level {
            point: *point,
            level: meter.level(),
            held: meter.held(),
        };
        meters.iter().map(level).collect()
    }

    /// Forget every strip's highest sample.
    pub fn reset_levels(&self) {
        let meters = self.meters.lock().unwrap_or_else(|e| e.into_inner());
        meters.values().for_each(|meter| meter.reset());
    }

    /// The last `seconds` of a point of the mix, off the audio thread.
    /// The master keeps its last 10 s all the time; a track or bus from the
    /// first time it is listened to, so that answer may be shorter.
    pub fn listen(&self, at: ListenPoint, seconds: f32) -> Result<Listened, String> {
        if !(seconds.is_finite() && seconds > 0.0) {
            return Err(format!("cannot listen for {seconds} seconds"));
        }
        let ring = {
            let mut listening = self.listening.lock().unwrap_or_else(|e| e.into_inner());
            let new = || Arc::new(ListenRing::new(self.sample_rate));
            listening.entry(at).or_insert_with(new).clone()
        };
        let frames = (f64::from(seconds) * f64::from(self.sample_rate)) as usize;
        Ok(Listened {
            sample_rate: self.sample_rate,
            frames: ring.read(frames),
        })
    }

    /// Open or close a plugin's own window.
    pub fn slot_editor(&self, slot: SlotKey, open: bool) -> Result<(), String> {
        self.ask(|reply| Ask::Editor(slot, None, open, reply))
    }

    /// Restart a crashed or failed plugin with its last state.
    pub fn slot_reload(&self, slot: SlotKey) -> Result<(), String> {
        self.ask(|reply| Ask::Reload(slot, None, reply))
    }

    pub(crate) fn slot_editor_for(
        &self,
        device: StripInfo,
        epoch: u64,
        open: bool,
    ) -> Result<(), String> {
        self.ask(|reply| {
            Ask::Editor(
                device.slot,
                Some(SlotIntent {
                    plugin: device.plugin,
                    pid: device.pid,
                    epoch,
                }),
                open,
                reply,
            )
        })
    }

    pub(crate) fn slot_reload_for(&self, device: StripInfo, epoch: u64) -> Result<(), String> {
        self.ask(|reply| {
            Ask::Reload(
                device.slot,
                Some(SlotIntent {
                    plugin: device.plugin,
                    pid: device.pid,
                    epoch,
                }),
                reply,
            )
        })
    }
    /// A plugin's parameters and their values.
    pub fn slot_params(&self, slot: SlotKey) -> Result<Vec<ParamInfo>, String> {
        self.ask(|reply| Ask::Params(slot, reply))
    }

    /// A plugin's state as it saves it.
    pub fn slot_state(&self, slot: SlotKey) -> Result<Vec<u8>, String> {
        self.ask(|reply| Ask::State(slot, None, None, reply))
    }

    /// Load a state from [`slot_state`](Self::slot_state) into a plugin.
    pub fn slot_set_state(&self, slot: SlotKey, state: Vec<u8>) -> Result<(), String> {
        self.ask(|reply| {
            Ask::ChangeState(PluginTarget::slot(slot), PluginChange::State(state), reply)
        })
    }

    /// The sounds a plugin ships (its factory presets or programs), with
    /// ids that stay the same from run to run.  Empty when it has none.
    pub fn slot_presets(&self, slot: SlotKey) -> Result<Vec<Preset>, String> {
        self.presets_at(PluginTarget::slot(slot))
    }

    pub(crate) fn presets_at(&self, target: PluginTarget) -> Result<Vec<Preset>, String> {
        self.ask(|reply| Ask::Presets(target, reply))
    }

    /// Load a preset from [`slot_presets`](Self::slot_presets): the plugin
    /// sounds like it, and [`slot_state`](Self::slot_state) is its state.
    /// Its values stand over the project's explicit parameter values until
    /// those change again.
    pub fn slot_load_preset(&self, slot: SlotKey, id: &str) -> Result<(), String> {
        self.load_preset_at(PluginTarget::slot(slot), id.to_owned())
    }

    pub(crate) fn load_preset_at(&self, target: PluginTarget, id: String) -> Result<(), String> {
        self.ask(|reply| Ask::ChangeState(target, PluginChange::Preset(id), reply))
    }

    /// [`state`](Self::state), only while the track's instrument is the
    /// plugin `expected` (a key): asked later, it may have changed.
    pub fn state_for(&self, track: TrackId, expected: &str) -> Result<Vec<u8>, String> {
        self.instrument_state(track, expected, None)
    }

    pub(crate) fn instrument_state(
        &self,
        track: TrackId,
        expected: &str,
        owner: Option<(u64, &InsertInstance)>,
    ) -> Result<Vec<u8>, String> {
        let slot = SlotKey::Instrument { track };
        let owner = owner.map(|(epoch, instance)| (epoch, instance.clone()));
        self.ask(|reply| Ask::State(slot, Some(expected.into()), owner, reply))
    }

    /// [`set_state`](Self::set_state), only into the plugin `expected`,
    /// and with `epoch` only while that project is open.
    pub fn set_state_for(
        &self,
        track: TrackId,
        expected: &str,
        state: Vec<u8>,
        epoch: Option<u64>,
    ) -> Result<(), String> {
        self.change_instrument(track, expected, epoch, None, PluginChange::State(state))
    }

    /// [`slot_presets`](Self::slot_presets) of the track's instrument,
    /// only while it is the plugin `expected`.
    pub fn presets_for(&self, track: TrackId, expected: &str) -> Result<Vec<Preset>, String> {
        self.presets_at(PluginTarget {
            plugin: Some(expected.into()),
            ..PluginTarget::slot(SlotKey::Instrument { track })
        })
    }

    /// [`slot_load_preset`](Self::slot_load_preset) into the track's
    /// instrument, only while it is the plugin `expected`, and with `epoch`
    /// only while that project is open.
    pub fn load_preset_for(
        &self,
        track: TrackId,
        expected: &str,
        id: &str,
        epoch: Option<u64>,
    ) -> Result<(), String> {
        self.change_instrument(
            track,
            expected,
            epoch,
            None,
            PluginChange::Preset(id.into()),
        )
    }

    /// A delayed sound load supplies the instance in the installation receipt.
    /// Keep it with the request until the supervisor is about to write.
    pub(crate) fn change_instrument(
        &self,
        track: TrackId,
        expected: &str,
        epoch: Option<u64>,
        instance: Option<InsertInstance>,
        change: PluginChange,
    ) -> Result<(), String> {
        let target = PluginTarget {
            plugin: Some(expected.into()),
            epoch,
            instance,
            ..PluginTarget::slot(SlotKey::Instrument { track })
        };
        self.ask(|reply| Ask::ChangeState(target, change, reply))
    }

    /// Enqueue a strict capture. The storage worker waits on the receiver
    /// with its own deadline; neither the conductor nor audio waits on a helper.
    pub fn capture_boundary(
        &self,
        epoch: u64,
        revision: u64,
        at: CaptureAt,
    ) -> Result<Receiver<Result<CapturedStates, String>>, String> {
        let (reply, result) = bounded(1);
        self.asks
            .send(Ask::Boundary {
                epoch,
                revision,
                at,
                reply,
            })
            .map_err(|_| "the engine has stopped".to_string())?;
        Ok(result)
    }

    /// The plugin states of the project at revision `rev`, for saving it:
    /// every slot it names (instruments and inserts on tracks, buses and
    /// the master), a running plugin's state captured now, another's last
    /// one.  A plugin with no state yet is left out: it opens with its
    /// defaults.  Refused when the project has moved on from `rev`.
    pub fn project_states(&self, rev: u64) -> Result<Vec<Seed>, String> {
        self.ask(|reply| Ask::ProjectStates(rev, true, reply))
    }

    /// [`project_states`](Self::project_states), where a running plugin
    /// that does not give its state gives its last one (for recovery).
    pub fn project_states_last_known(&self, rev: u64) -> Result<Vec<Seed>, String> {
        self.ask(|reply| Ask::ProjectStates(rev, false, reply))
    }

    /// Return the last known plugin states for `rev` from the supervisor's
    /// cache. Pending edits still reach the quiet check. Refuses a stale revision.
    pub fn last_known_states(&self, rev: u64) -> Result<Vec<Seed>, String> {
        self.ask(|reply| Ask::KnownStates(rev, reply))
    }

    /// The plugin states a copy of the project starts from (a bounce's):
    /// every slot `project` names, as [`project_states`](Self::project_states)
    /// gives them, whatever was edited since the copy.  Refused once
    /// another project has been opened after it.
    pub fn states_for(&self, project: &Project) -> Result<Vec<Seed>, String> {
        let slots = owned_slots(wanted(project, &Feeds::new()));
        self.ask(|reply| Ask::StatesFor(project.rev, slots, reply))
    }

    /// Open or close the instrument's own window.
    pub fn editor(&self, track: TrackId, open: bool) -> Result<(), String> {
        self.slot_editor(SlotKey::Instrument { track }, open)
    }

    /// Restart a crashed or failed instrument with its last state.
    pub fn reload(&self, track: TrackId) -> Result<(), String> {
        self.slot_reload(SlotKey::Instrument { track })
    }

    /// The instrument's parameters and their values.
    pub fn params(&self, track: TrackId) -> Result<Vec<ParamInfo>, String> {
        self.slot_params(SlotKey::Instrument { track })
    }

    /// The instrument's state as the plugin saves it.
    pub fn state(&self, track: TrackId) -> Result<Vec<u8>, String> {
        self.slot_state(SlotKey::Instrument { track })
    }

    /// Load a state from [`state`](Self::state) into the instrument.
    pub fn set_state(&self, track: TrackId, state: Vec<u8>) -> Result<(), String> {
        self.slot_set_state(SlotKey::Instrument { track }, state)
    }

    fn ask<T>(&self, ask: impl FnOnce(Sender<Result<T, String>>) -> Ask) -> Result<T, String> {
        let (reply, answer) = bounded(1);
        self.asks
            .send(ask(reply))
            .map_err(|_| "the engine has stopped".to_string())?;
        answer
            .recv_timeout(REQUEST_TIMEOUT * 2)
            .map_err(|_| "the engine did not answer".to_string())?
    }
}

/// A plugin's state to start a slot with: the slot, its plugin's key and
/// the state as the plugin saved it.
pub type Seed = (SlotKey, String, Vec<u8>);

/// Start the supervisor.
pub fn spawn(
    config: Config,
    conductor: Handle,
    registry: Registry,
    plans: PlanSender,
) -> (Supervisor, JoinHandle<()>) {
    spawn_seeded(config, conductor, registry, plans, Vec::new())
}

/// Start the supervisor, each plugin of `seeds` with its state (when the
/// slot runs that plugin).
pub fn spawn_seeded(
    config: Config,
    conductor: Handle,
    registry: Registry,
    plans: PlanSender,
    seeds: Vec<Seed>,
) -> (Supervisor, JoinHandle<()>) {
    let (asks, inbox) = unbounded();
    let status = Arc::new(RwLock::new(Arc::new(Vec::new())));
    let sample_rate = config.sample_rate;
    let master = Arc::new(ListenRing::new(sample_rate));
    let listening = Arc::new(Mutex::new(Listening::from([(ListenPoint::Master, master)])));
    let fed = Arc::new(Mutex::new(Feeds::new()));
    let stems = Arc::new(Mutex::new(Listening::new()));
    let before_load = Arc::new(Mutex::new(None));
    let epoch = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let changes = Arc::new(AtomicU64::new(0));
    let engine_instance = next_instance();
    let settled = Arc::new(SettledObserver::default());
    let meters = Arc::new(Mutex::new(Meters::new()));
    let keys = Arc::new(Mutex::new(Vec::new()));
    let shelf = shelved_seeds(&conductor.view().session.project, seeds.into_iter());
    let state = State {
        cursor_completions: Vec::new(),
        failed_editor_controls: BTreeMap::new(),
        catalog: registry.list(),
        reconciled_revision: None,
        restored_cursor: None,
        epoch: epoch.clone(),
        changes: changes.clone(),
        engine_instance,
        settled: settled.clone(),
        before_load: before_load.clone(),
        config,
        conductor,
        registry,
        plans,
        slots: BTreeMap::new(),
        chains: BTreeMap::new(),
        leaving: Vec::new(),
        shelf,
        sent: None,
        planned: BTreeSet::new(),
        status: status.clone(),
        listening: listening.clone(),
        fed: fed.clone(),
        stems: stems.clone(),
        meters: meters.clone(),
        keys: keys.clone(),
        sealed: None,
        opened: None,
    };
    let thread = std::thread::Builder::new()
        .name("supervisor".into())
        .spawn(move || state.run(inbox))
        .expect("failed to spawn the supervisor thread");
    let supervisor = Supervisor {
        asks,
        epoch,
        changes,
        engine_instance,
        settled,
        before_load,
        status,
        listening,
        fed,
        stems,
        meters,
        keys,
        sample_rate,
    };
    (supervisor, thread)
}

/// A strip's block of shared memory, which every plugin on it maps.
struct StripChain {
    chain: Arc<Chain>,
    fd: OwnedFd,
    status: Arc<StripStatus>,
    /// The core its helpers run on.
    core: Option<u16>,
}

impl StripChain {
    fn create(core: Option<u16>) -> Result<StripChain, String> {
        let (chain, fd) = Chain::create().map_err(|e| format!("cannot create a chain: {e}"))?;
        Ok(StripChain {
            chain: Arc::new(chain),
            fd,
            status: Arc::default(),
            core,
        })
    }
}

/// Native input received after the conductor published a new history step,
/// while the helper was still adopting its sound.
#[derive(Default)]
struct PendingEdits {
    since: u64,
    edits: VecDeque<Notice>,
    failed: bool,
}

impl PendingEdits {
    /// Pull destination edits out of the flushed prefix, keeping its remaining
    /// length for the ordinary replacement fence. Older helpers have no stamp.
    fn hold(&mut self, notices: &mut VecDeque<Notice>, received: usize) -> usize {
        let mut left = received;
        let mut source = 0;
        notices.retain(|notice| {
            if left == 0 {
                return true;
            }
            left -= 1;
            let hold = match notice {
                Notice::ParamEdit { at_ns, .. } => at_ns.is_none_or(|t| t >= self.since),
                Notice::EditorClosed => !self.edits.is_empty(),
                _ => false,
            };
            if hold {
                self.edits.push_back(notice.clone());
                return false;
            }
            source += 1;
            true
        });
        source
    }
}

struct Slot {
    helper_instance: u64,
    midi_effect: bool,
    strip: StripRef,
    instance: Option<InsertInstance>,
    plugin: String,
    name: String,
    state: SlotState,
    message: Option<String>,
    helper: Option<HelperClient>,
    /// The cursor whose native input this helper has started serving.
    cursor: u64,
    /// On a cursor change reapply destination overrides and restore known
    /// values for discarded editor gestures, even if they had no override.
    cursor_edits: Option<BTreeMap<u32, Option<f64>>>,
    pending_edits: PendingEdits,
    /// The start of an unfinished gesture survives a replacement parameter scan.
    gesture_starts: BTreeMap<u32, Option<f64>>,
    /// Earliest start (possibly unknown) and latest submitted value for each
    /// native edit this helper has yet to see applied on its cursor.
    submitted_edits: BTreeMap<u32, (Option<f64>, f64)>,
    /// The latest queued mix plan which can send this insert an audio block.
    audible_plan: Weak<()>,
    /// The cycle observed after that plan retired. A late block may still be
    /// running in the helper even after the callback returns the plan.
    draining_cycle: Option<u32>,
    /// Its place in the strip's chain while it runs.
    stage: Option<usize>,
    key_channels: u8,
    latency: u32,
    editor: bool,
    realtime: bool,
    /// Factory sound for an unseeded launch. Older project steps may predate any state file.
    initial: Option<Arc<[u8]>>,
    /// The plugin's last captured state.
    saved: Option<Vec<u8>>,
    /// When the plugin last reported a change not captured yet.
    dirty_since: Option<Instant>,
    /// When the supervisor last gave the plugin a state or started it.
    loaded_at: Option<Instant>,
    parameters: Arc<Parameters>,
    /// Old knob values by index in the helper's notice queue. GetParams
    /// may already include these edits. None until this sound has a bank.
    scanned_edits: Option<Vec<Option<f64>>>,
    rescan_pending: bool,
    applied: BTreeMap<u32, f64>,
    gestures: Gestures,
    /// It failed because the plugin scan does not know its plugin (yet).
    unknown: bool,
}

impl Slot {
    fn new(strip: StripRef, plugin: &str, name: &str, instance: Option<InsertInstance>) -> Slot {
        Slot {
            helper_instance: 0,
            midi_effect: false,
            cursor: 0,
            cursor_edits: None,
            pending_edits: PendingEdits::default(),
            gesture_starts: BTreeMap::new(),
            submitted_edits: BTreeMap::new(),
            strip,
            instance,
            plugin: plugin.into(),
            name: name.into(),
            state: SlotState::Loading,
            message: None,
            helper: None,
            audible_plan: Weak::new(),
            draining_cycle: None,
            stage: None,
            key_channels: 0,
            latency: 0,
            editor: false,
            realtime: false,
            initial: None,
            saved: None,
            dirty_since: None,
            loaded_at: None,
            parameters: Arc::default(),
            scanned_edits: None,
            rescan_pending: false,
            applied: BTreeMap::new(),
            gestures: Gestures::default(),
            unknown: false,
        }
    }

    // Compensation buffers are sized from this value, including after a
    // live latency change. Reject an unusable report before building a plan.
    fn check_latency(&mut self, sample_rate: u32) -> bool {
        const LIMIT_SECONDS: u32 = 5;
        if self.latency <= sample_rate.saturating_mul(LIMIT_SECONDS) {
            return true;
        }
        let message = format!(
            "Plugin reported {} frames of latency at {sample_rate} Hz. The limit is {LIMIT_SECONDS} seconds. Reduce its latency setting and reload.",
            self.latency
        );
        self.down(SlotState::Failed, &message);
        self.latency = 0;
        false
    }

    /// Stop the helper; the plugin leaves its chain.
    fn down(&mut self, state: SlotState, why: &str) {
        log::warn!("engine: {}: {why}", self.name);
        self.state = state;
        self.message = Some(why.into());
        self.helper = None;
        self.cursor_edits = None;
        self.pending_edits.edits.clear();
        self.gesture_starts.clear();
        self.submitted_edits.clear();
        self.scanned_edits = None;
        self.stage = None;
        self.editor = false;
        self.gestures = Gestures::default();
    }

    fn matches(&self, (strip, plugin, instance): &SlotSpec<'_>) -> bool {
        self.strip == *strip && self.plugin == *plugin && self.instance == *instance
    }

    // Both single and split VST3 plugins queue program changes for the next block.
    // Refuse before touching the controller, including choices made before bypass.
    fn check_preset(&self, key: SlotKey, project: &Project) -> Result<(), String> {
        if self.plugin.starts_with("vst3:") && key.bypassed(project) {
            return Err(if self.midi_effect {
                "Turn on the instrument and this MIDI effect to use VST3 presets."
            } else {
                "Turn on this device to use VST3 presets."
            }
            .into());
        }
        Ok(())
    }

    /// The running helper.
    fn helper(&mut self) -> Result<&mut HelperClient, String> {
        match (self.state, self.helper.as_mut()) {
            (SlotState::Running, Some(helper)) => Ok(helper),
            _ => Err(format!("{} is not running", self.name)),
        }
    }

    /// Send a request to the running helper.  One that fails to answer is
    /// lost: its channel may hold half a message.
    fn request(&mut self, request: Request, blob: &[u8]) -> Result<(Reply, Vec<u8>), String> {
        let replaces = matches!(request, Request::LoadPreset { .. })
            || matches!(request, Request::SetState) && !blob.is_empty();
        let result = self
            .helper()?
            .request_with_params_after_load(request, blob, replaces);
        let (reply, blob) = result.map_err(|e| {
            if e.kind() == std::io::ErrorKind::Other {
                // `Reply::Err` from the plugin: the helper is fine.
                e.to_string()
            } else {
                self.down(SlotState::Crashed, "stopped answering");
                format!("{} stopped answering: {e}", self.name)
            }
        })?;
        let reply = if replaces {
            let received = self.helper()?.notices.len();
            self.accept_replacement(reply, received)
        } else {
            reply
        };
        Ok((reply, blob))
    }

    fn accept_replacement(&mut self, reply: Reply, received: usize) -> Reply {
        self.discard_native_edits(received);
        if let Reply::Params { params } = reply {
            // This bank was read before the helper serviced another editor event.
            self.parameters = Arc::new(Parameters::new(self.plugin.clone(), params));
            self.scanned_edits = Some(Vec::new());
            Reply::Ok
        } else {
            reply
        }
    }

    fn open_editor(&mut self, title: String, restored: bool) -> Result<(), String> {
        match self
            .request(Request::OpenEditor { title, restored }, &[])?
            .0
        {
            Reply::EditorOpened { .. } => self.editor = true,
            other => return Err(format!("unexpected reply: {other:?}")),
        }
        Ok(())
    }

    fn close_editor(&mut self) -> Result<(), String> {
        self.request(Request::CloseEditor, &[])?;
        self.editor = false;
        Ok(())
    }

    /// A native rescan replaces the control bank. Let the callback finish
    /// any committed writes in that bank before reading its replacement.
    fn rescan_parameters(&mut self, requested: bool) {
        self.rescan_pending |= requested;
        if self.rescan_pending && self.parameters.project_applied() {
            self.refresh_parameters();
        }
    }

    fn refresh_parameters(&mut self) {
        self.rescan_pending = false;
        match self.request(Request::GetParams, &[]) {
            Ok((Reply::Params { params }, _)) => {
                let notices = &self.helper.as_ref().expect("answered GetParams").notices;
                let same_sound = self.scanned_edits.is_some();
                let scanned = self.scanned_edits.get_or_insert_with(Vec::new);
                let mut last_values = BTreeMap::new();
                for notice in notices.iter().skip(scanned.len()) {
                    let before = match *notice {
                        Notice::ParamEdit { id, edit, .. } => {
                            let before = last_values.get(&id).copied().or_else(|| {
                                self.parameters
                                    .current(id)
                                    .filter(|_| same_sound && !self.parameters.assumed(id))
                            });
                            if let Edit::Value(value) = edit {
                                last_values.insert(id, value);
                            }
                            before
                        }
                        _ => None,
                    };
                    scanned.push(before);
                }
                self.parameters = Arc::new(Parameters::new(self.plugin.clone(), params));
            }
            other => log::warn!("{}: could not read its parameters: {other:?}", self.name),
        }
    }

    fn apply_notices(&mut self, key: SlotKey, conductor: &Handle, view: &View, now: Instant) {
        if !self.submitted_edits.is_empty()
            && let Some(desired) = key.overrides(&view.session.project)
        {
            self.submitted_edits.retain(|id, (_, sent)| {
                desired.get(id) != Some(sent) || self.applied.get(id) != Some(sent)
            });
        }
        let mut notices =
            std::mem::take(&mut self.helper.as_mut().expect("running helper").notices);
        let mut replayed = 0;
        let mut restore = BTreeSet::new();
        match view.cursor_status {
            conductor::CursorStatus::Restoring => {
                self.pending_edits.hold(&mut notices, usize::MAX);
            }
            conductor::CursorStatus::Failed if self.pending_edits.failed => {
                self.pending_edits.failed = false;
                let cancelled = std::mem::take(&mut self.pending_edits.edits);
                if cancelled.contains(&Notice::EditorClosed) {
                    self.editor = false;
                }
                restore = self
                    .gestures
                    .cursor_moved(cancelled.iter().filter_map(parameter_edit));
            }
            conductor::CursorStatus::Failed | conductor::CursorStatus::Ready => {
                replayed = self.pending_edits.edits.len();
                if replayed != 0 {
                    self.pending_edits.edits.append(&mut notices);
                    notices = std::mem::take(&mut self.pending_edits.edits);
                }
            }
        }
        let mut refresh = false;
        let mut completed = Vec::new();
        let mut values = BTreeMap::new();
        let scanned = self.scanned_edits.as_mut().map(std::mem::take);
        for (index, notice) in notices.into_iter().enumerate() {
            match notice {
                Notice::EditorClosed => {
                    self.editor = false;
                    self.gestures.finish(now, true, &mut completed);
                    self.gesture_starts.clear();
                }
                Notice::StateDirty => self.dirty_since = Some(now),
                Notice::ParamsChanged => {
                    refresh = true;
                    self.dirty_since = Some(now);
                }
                Notice::ParamEdit { id, edit, .. } => {
                    let retired = self.gestures.continues_source(id, edit);
                    if retired {
                        restore.insert(id);
                    } else {
                        restore.remove(&id);
                        self.dirty_since = Some(now);
                    }
                    if let Some(before) = self.parameters.current(id) {
                        // A second gesture in the batch starts where the first
                        // ended, even when it returns to the destination value.
                        let before = values.get(&id).copied().or_else(|| {
                            scanned.as_ref().and_then(|scan| {
                                index
                                    .checked_sub(replayed)
                                    .and_then(|i| scan.get(i).copied())
                                    .unwrap_or_else(|| {
                                        (!self.parameters.assumed(id)).then_some(before)
                                    })
                            })
                        });
                        if !retired {
                            match edit {
                                Edit::Begin => {
                                    self.gesture_starts.insert(id, before);
                                }
                                Edit::Value(value) => {
                                    self.gesture_starts.entry(id).or_insert(before);
                                    values.insert(id, value);
                                }
                                Edit::End => {
                                    self.gesture_starts.remove(&id);
                                }
                            }
                        }
                        if let Some(done) = self.gestures.edit(id, edit, before, now) {
                            completed.push(done);
                        }
                    }
                }
                Notice::LatencyChanged { samples } => self.latency = samples,
                Notice::EditorResized { .. } => {}
            }
        }
        // A release can write its last value inside the plugin even when its
        // source gesture was retired. Put the destination knob back there too.
        for id in restore {
            let known = self.applied.get(&id).copied().or_else(|| {
                self.parameters
                    .current(id)
                    .filter(|_| !self.parameters.assumed(id))
            });
            if let Some(value) = known
                && self.parameters.preview(id, value)
            {
                self.parameters.project_changed();
            }
        }
        let ended = completed.len();
        self.gestures.finish(now, false, &mut completed);
        for (id, _, _) in &completed[ended..] {
            self.gesture_starts.remove(id);
        }
        for (id, before, value) in completed {
            let Some(p) = self.parameters.get(id) else {
                continue;
            };
            if !(p.min..=p.max).contains(&value) || before == Some(value) {
                continue;
            }
            let cmd = match key {
                SlotKey::Instrument { track } => Command::SetParam {
                    track,
                    plugin: self.plugin.clone(),
                    id,
                    value,
                },
                SlotKey::Insert { insert } => Command::SetInsertParam { insert, id, value },
            };
            let label = format!("Set {}", p.name);
            // Undo can win after watch sampled this view. The gesture is
            // complete here even if the conductor subsequently refuses it.
            self.submitted_edits
                .entry(id)
                .and_modify(|(_, sent)| *sent = value)
                .or_insert((before, value));
            conductor.native_edit(view, label, cmd, before);
        }
        self.rescan_parameters(refresh);
    }

    /// A flush can span both sides of the move. The conductor's publication
    /// time separates them, even when the audio worker was asleep.
    fn start_cursor(&mut self, view: &View) -> Result<(), String> {
        if self.cursor != view.cursor_revision {
            self.request(Request::FlushEditorEdits, &[])?;
            let notices = &mut self.helper.as_mut().expect("running helper").notices;
            let scanned = self.scanned_edits.as_mut().map(std::mem::take);
            let mut starts = std::mem::take(&mut self.gesture_starts);
            for (notice, before) in notices.iter().zip(scanned.iter().flatten()) {
                if let Notice::ParamEdit {
                    id,
                    edit: Edit::Begin | Edit::Value(_),
                    ..
                } = notice
                {
                    starts.entry(*id).or_insert(*before);
                }
            }
            let previous = std::mem::take(&mut self.pending_edits.edits);
            if previous.contains(&Notice::EditorClosed) {
                self.editor = false;
            }
            self.pending_edits.failed = false;
            self.pending_edits.since = view.cursor_started_ns;
            self.pending_edits.hold(notices, usize::MAX);
            let moved = self.gestures.cursor_moved(
                previous
                    .iter()
                    .chain(notices.iter())
                    .filter_map(parameter_edit),
            );
            let restore = self.cursor_edits.get_or_insert_with(BTreeMap::new);
            for (id, (before, _)) in std::mem::take(&mut self.submitted_edits) {
                restore.entry(id).or_insert(before);
            }
            for id in moved {
                let before = starts.get(&id).copied().unwrap_or_else(|| {
                    self.parameters
                        .current(id)
                        .filter(|_| scanned.is_some() && !self.parameters.assumed(id))
                });
                restore.entry(id).or_insert(before);
            }
            discard_source_notices(notices, notices.len());
            self.dirty_since = None;
            self.cursor = view.cursor_revision;
        }
        Ok(())
    }

    fn apply_parameters(&mut self, desired: &BTreeMap<u32, f64>) {
        let cursor_edits = self.cursor_edits.take();
        if cursor_edits.is_none() && desired == &self.applied {
            return;
        }
        let mut queued = false;
        for (&id, &value) in desired {
            if cursor_edits.is_some() || self.applied.get(&id) != Some(&value) {
                queued |= self.parameters.preview(id, value);
            }
        }
        for id in self.applied.keys().filter(|id| !desired.contains_key(id)) {
            // Back to what the plugin had, unless the host only assumed
            // that: then it keeps what it has.
            if let Some(p) = self.parameters.get(*id).filter(|p| !p.assumed) {
                queued |= self.parameters.preview(*id, p.value);
            }
        }
        for (id, before) in cursor_edits.into_iter().flatten() {
            // With no project override on either cursor, an uncommitted editor
            // gesture restores the last known live value, including a MIDI ride.
            if let Some(before) = before
                && !desired.contains_key(&id)
                && !self.applied.contains_key(&id)
            {
                queued |= self.parameters.preview(id, before);
            }
        }
        if queued {
            self.parameters.project_changed();
        }
        self.applied.clone_from(desired);
    }

    fn check_sound_destination(
        &self,
        key: SlotKey,
        source: &View,
        current: &View,
    ) -> Result<(), String> {
        if current.epoch() != source.epoch() {
            return Err(conductor::REPLACED.into());
        }
        if current.cursor_revision != source.cursor_revision {
            return Err(SOUND_CURSOR_MOVED.into());
        }
        if !self.belongs_to(&current.session.project, key) {
            return Err(SOUND_DESTINATION_CHANGED.into());
        }
        Ok(())
    }

    fn belongs_to(&self, project: &Project, key: SlotKey) -> bool {
        let target = match key {
            SlotKey::Instrument { track } => project
                .track(track)
                .and_then(|t| t.instrument.as_ref())
                .map(|i| {
                    (
                        StripRef::Track { track },
                        i.plugin.as_str(),
                        Some(i.instance()),
                    )
                }),
            SlotKey::Insert { insert } => project
                .insert(insert)
                .map(|(strip, _, i)| (strip, i.plugin.as_str(), Some(i.instance()))),
        };
        target.is_some_and(|spec| self.matches(&spec))
    }

    /// Whether it is the plugin `expected` names, if it names one.
    fn holds(&self, expected: &Option<String>) -> bool {
        expected
            .as_ref()
            .is_none_or(|plugin| *plugin == self.plugin)
    }

    fn not(&self, expected: &Option<String>) -> String {
        let expected = expected.as_deref().unwrap_or_default();
        format!("{} runs here now, not {expected}", self.plugin)
    }

    /// The plugin's state now; empty for one that keeps none, which is then
    /// not kept as its last state either.  See [`after_capture`] for
    /// when a capture settles a pending report. A boundary only reads.
    fn capture(&mut self, mode: CaptureMode) -> Result<Vec<u8>, String> {
        let (_, state) = self.request(Request::GetState, &[])?;
        if mode != CaptureMode::Boundary {
            (self.saved, self.dirty_since) = after_capture(
                self.saved.take(),
                self.dirty_since,
                &state,
                mode == CaptureMode::Save,
            );
        }
        Ok(state)
    }

    fn project_state(&mut self) -> Result<Option<Vec<u8>>, String> {
        match self.request(Request::GetStateForProject, &[])? {
            (Reply::State, bytes) => Ok(Some(bytes)),
            (Reply::StateUnavailable, _) => Ok(None),
            (other, _) => Err(format!("unexpected project state reply: {other:?}")),
        }
    }

    fn restore_state(&mut self, wanted: &[u8]) -> Result<bool, String> {
        // MIDI rides can change the helper without changing its last saved patch.
        // Confirm a cache hit against the live helper before skipping a restore.
        if !needs_state(self.saved.as_deref(), self.dirty_since, wanted)
            && self
                .capture(CaptureMode::Boundary)
                .is_ok_and(|live| live == wanted)
        {
            return Ok(false);
        }
        self.load_state(wanted)?;
        Ok(true)
    }

    /// Give the plugin `state` as the supervisor itself does (a project
    /// opened, the history moved): what it reports while it settles, and a
    /// knob turned in its window before, are no edit of the project.
    fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        self.request(Request::SetState, state)?;
        if state.is_empty() {
            // Even a stateless plugin is crossing a project boundary here.
            let received = self.helper()?.notices.len();
            self.discard_native_edits(received);
        }
        self.saved = Some(state.to_vec());
        self.loaded_at = Some(Instant::now());
        self.applied.clear();
        if self.scanned_edits.is_none() {
            self.refresh_parameters();
        }
        Ok(())
    }

    fn discard_native_edits(&mut self, received: usize) {
        self.scanned_edits = None;
        self.gesture_starts.clear();
        self.submitted_edits.clear();
        if let Some(helper) = &mut self.helper {
            let received = if let Some(edits) = &mut self.cursor_edits {
                // The patch takes care of the knob values, but the old editor
                // can still deliver a physical release after this reply.
                edits.clear();
                let received = self.pending_edits.hold(&mut helper.notices, received);
                self.gestures.cursor_moved(
                    helper
                        .notices
                        .iter()
                        .take(received)
                        .filter_map(parameter_edit),
                );
                received
            } else {
                self.gestures = Gestures::default();
                self.pending_edits.edits.clear();
                received
            };
            discard_source_notices(&mut helper.notices, received);
        }
        self.dirty_since = None;
    }
}

fn parameter_edit(notice: &Notice) -> Option<(u32, Edit)> {
    match notice {
        Notice::ParamEdit { id, edit, .. } => Some((*id, *edit)),
        _ => None,
    }
}

fn discard_source_notices(notices: &mut VecDeque<Notice>, received: usize) {
    let later = notices.split_off(received.min(notices.len()));
    notices.retain(|notice| {
        !matches!(
            notice,
            Notice::ParamEdit { .. } | Notice::ParamsChanged | Notice::StateDirty
        )
    });
    notices.extend(later);
}

/// Whether the last captured sound or a pending report already calls for
/// a restore. A match still needs confirmation from the live helper.
pub(crate) fn needs_state(saved: Option<&[u8]>, reported: Option<Instant>, wanted: &[u8]) -> bool {
    reported.is_some() || saved != Some(wanted)
}

/// The last known state and the change reported since it, after `state`
/// was captured.  A capture that `settles` (the quiet check, a save, a
/// preset loaded) takes the state and closes the report.  Any other (a
/// bounce or a project boundary) leaves both while a report waits, so
/// the quiet check still compares with the state from before the report.
pub(crate) fn after_capture(
    saved: Option<Vec<u8>>,
    reported: Option<Instant>,
    state: &[u8],
    settles: bool,
) -> (Option<Vec<u8>>, Option<Instant>) {
    if reported.is_some() && !settles {
        return (saved, reported);
    }
    ((!state.is_empty()).then(|| state.to_vec()), None)
}

/// Whether a plugin's state `captured` after it reported a change, that
/// change reported `since_load` after the supervisor last gave it a state or
/// started it, is a change of the project: not while it settles, and not
/// when the state is what it was `before`.
pub(crate) fn reported_change_counts(
    since_load: Option<Duration>,
    before: Option<&[u8]>,
    captured: &[u8],
) -> bool {
    since_load.is_none_or(|since| since >= SETTLING) && before.unwrap_or_default() != captured
}

/// The persisted slot id can be reused after Undo. Keep the plugin allocation
/// with its transient state, including after its helper has gone.
type SlotOwner = (SlotKey, StripRef, String, Option<InsertInstance>);

#[derive(Default)]
struct SlotStates {
    states: Vec<Seed>,
    unavailable: Vec<(SlotKey, String)>,
}

pub(crate) type SlotSpec<'a> = (StripRef, &'a str, Option<InsertInstance>);

fn owned_slots(slots: BTreeMap<SlotKey, SlotSpec<'_>>) -> Vec<SlotOwner> {
    slots
        .into_iter()
        .map(|(key, (strip, plugin, instance))| (key, strip, plugin.to_owned(), instance))
        .collect()
}

fn shelved_seeds(
    project: &Project,
    seeds: impl Iterator<Item = Seed>,
) -> VecDeque<(SlotOwner, Vec<u8>)> {
    let slots = all_slots(project);
    seeds
        .filter_map(|(key, plugin, state)| {
            let (strip, expected, instance) = slots.get(&key)?;
            (plugin == *expected).then(|| ((key, *strip, plugin, instance.clone()), state))
        })
        .collect()
}

fn trim_shelf(shelf: &mut VecDeque<(SlotOwner, Vec<u8>)>, project: &Project) {
    let owned = all_slots(project);
    let dormant = |(key, strip, plugin, instance): &SlotOwner| {
        owned
            .get(key)
            .is_some_and(|(s, p, i)| s == strip && *p == plugin && i == instance)
    };
    let mut excess = shelf
        .iter()
        .filter(|(o, _)| !dormant(o))
        .count()
        .saturating_sub(SHELF);
    shelf.retain(|(owner, _)| {
        if excess == 0 || dormant(owner) {
            true
        } else {
            excess -= 1;
            false
        }
    });
}

/// Only inserts on a track with an instrument or an audio feed run.
pub(super) fn wanted<'p>(project: &'p Project, fed: &Feeds) -> BTreeMap<SlotKey, SlotSpec<'p>> {
    project_slots(project, Some(fed))
}

pub(crate) fn all_slots(project: &Project) -> BTreeMap<SlotKey, SlotSpec<'_>> {
    project_slots(project, None)
}

/// With no feed filter, include dormant inserts for project files and checkpoints.
fn project_slots<'p>(project: &'p Project, fed: Option<&Feeds>) -> BTreeMap<SlotKey, SlotSpec<'p>> {
    fn inserts<'p>(
        wanted: &mut BTreeMap<SlotKey, SlotSpec<'p>>,
        strip: StripRef,
        list: &'p [Insert],
    ) {
        for i in list {
            wanted.insert(
                SlotKey::Insert { insert: i.id },
                (strip, i.plugin.as_str(), Some(i.instance())),
            );
        }
    }
    let mut wanted = BTreeMap::new();
    for t in &project.tracks {
        if fed.is_some() && t.frozen.is_some() {
            continue;
        }
        if let Some(instrument) = &t.instrument {
            let strip = StripRef::Track { track: t.id };
            let plugin = instrument.plugin.as_str();
            wanted.insert(
                SlotKey::Instrument { track: t.id },
                (strip, plugin, Some(instrument.instance())),
            );
            inserts(&mut wanted, strip, &t.inserts);
        } else if !t.is_midi() || fed.is_none_or(|fed| fed.contains_key(&t.id)) {
            // Folder snapshots include dormant MIDI effects. An audio feed
            // without an instrument only wakes the track's audio effects.
            let first = if fed.is_some() {
                t.inserts.partition_point(|i| i.midi_effect)
            } else {
                0
            };
            inserts(
                &mut wanted,
                StripRef::Track { track: t.id },
                &t.inserts[first..],
            );
        }
    }
    for b in &project.buses {
        inserts(&mut wanted, StripRef::Bus { bus: b.id }, &b.inserts);
    }
    inserts(&mut wanted, StripRef::Master, &project.master.inserts);
    wanted
}

/// Retain a negative receipt even when an I/O failure closes the editor
/// before the conductor forwards its completion.
struct EditorControlFailure {
    destination: (u64, u64),
    revision: u64,
    helper_instance: u64,
    why: String,
}

struct State {
    failed_editor_controls: BTreeMap<SlotKey, EditorControlFailure>,
    cursor_completions: Vec<CursorCompletion>,
    /// The revision whose slot allocations have been reconciled with the running helpers.
    reconciled_revision: Option<u64>,
    restored_cursor: Option<(u64, u64)>,
    /// The plugin catalog as the supervisor last looked at it.
    catalog: Arc<Vec<Entry>>,
    /// The epoch of the project opened last, for the handles.
    epoch: Arc<std::sync::atomic::AtomicU64>,
    /// See [`Supervisor::state_changes`].
    changes: Arc<AtomicU64>,
    engine_instance: u64,
    settled: Arc<SettledObserver>,
    /// What to call before a plugin starts.
    before_load: Arc<Mutex<Option<BeforeLoad>>>,
    config: Config,
    conductor: Handle,
    registry: Registry,
    plans: PlanSender,
    slots: BTreeMap<SlotKey, Slot>,
    chains: BTreeMap<StripRef, StripChain>,
    /// Helpers of removed plugins, until [`GRACE`] has passed.
    leaving: Vec<(Instant, HelperClient)>,
    /// States of removed plugins, oldest first.
    shelf: VecDeque<(SlotOwner, Vec<u8>)>,
    /// What the last plan the engine took was made of.
    sent: Option<u64>,
    /// The points the last plan sent mixes, and so meters.
    planned: BTreeSet<ListenPoint>,
    status: Arc<RwLock<Arc<Vec<StripInfo>>>>,
    listening: Arc<Mutex<Listening>>,
    fed: Arc<Mutex<Feeds>>,
    stems: Arc<Mutex<Listening>>,
    meters: Arc<Mutex<Meters>>,
    keys: Arc<Mutex<Vec<KeyMeter>>>,
    sealed: Option<SealedSource>,
    /// The revision of the last project opened whose states are applied.
    opened: Option<u64>,
}

impl State {
    fn run(mut self, inbox: Receiver<Ask>) {
        loop {
            match inbox.recv_timeout(TICK) {
                Ok(ask) => self.answer(ask),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    for completion in self.cursor_completions.drain(..) {
                        (completion.done)(Err("the engine has stopped".into()));
                    }
                    return;
                }
            }
            let view = self.conductor.view();
            self.sync(&view, &self.feeds());
            if !self.source_sealed(&view) {
                self.discovered(&view);
                self.watch(&view);
            }
            // Read again: an opening retires the feeds.
            self.send_plan(&view, &self.feeds());
            self.publish();
            self.finish_cursor_completions(&view);
            while self.plans.retired.pop().is_ok() {}
            self.leaving.retain(|(since, _)| since.elapsed() < GRACE);
        }
    }

    fn finish_cursor_completions(&mut self, view: &View) {
        if self.cursor_completions.is_empty() {
            return;
        }
        let current = self.conductor.view();
        let destination = (current.epoch(), current.cursor_revision);
        let failed = |key: &SlotKey, slot: &Slot| {
            self.failed_editor_controls.get(key).filter(|failure| {
                failure.destination == destination
                    && failure.helper_instance == slot.helper_instance
            })
        };
        let ready = |slot: &Slot| {
            !slot.editor
                || slot.state != SlotState::Running
                || (slot.cursor == destination.1 && slot.parameters.project_applied())
        };
        // A failed editor must not cut short adoption by a healthy neighbour.
        let settled = (view.epoch(), view.cursor_revision) == destination
            && self
                .slots
                .iter()
                .all(|(key, slot)| ready(slot) || failed(key, slot).is_some());
        for completion in self.cursor_completions.extract_if(.., |wait| {
            (wait.epoch, wait.cursor) != destination || settled || Instant::now() >= wait.deadline
        }) {
            let result = if completion.epoch != destination.0 {
                Err(conductor::REPLACED.into())
            } else if completion.cursor != destination.1 {
                Err("another history step is now selected".into())
            } else {
                let mut result = if settled {
                    Ok(())
                } else {
                    Err("a plugin editor did not reach the history step".into())
                };
                for (key, slot) in &mut self.slots {
                    let failure = failed(key, slot);
                    slot.pending_edits.failed = failure.is_some() || !ready(slot);
                    if let Some(failure) = failure {
                        result = Err(failure.why.clone());
                    }
                }
                result
            };
            (completion.done)(result);
        }
    }

    /// Start the plugins that failed because this machine did not know
    /// them, once the plugin scan has found them (a project opened at start
    /// names plugins before the first scan is done).
    fn discovered(&mut self, view: &View) {
        let catalog = self.registry.list();
        if Arc::ptr_eq(&catalog, &self.catalog) {
            return;
        }
        self.catalog = catalog;
        let found: Vec<SlotKey> = self
            .slots
            .iter()
            .filter(|(_, slot)| slot.unknown && self.registry.get(&slot.plugin).is_some())
            .map(|(key, _)| *key)
            .collect();
        if found.is_empty() {
            return;
        }
        self.checkpoint(view, &self.feeds());
        for key in found {
            self.launch(key);
        }
    }

    /// The tracks fed sound now: an input that is gone leaves once what it
    /// queued has played.
    fn feeds(&self) -> Feeds {
        let mut fed = self.fed.lock().unwrap_or_else(|e| e.into_inner());
        fed.retain(|_, ring| ring.is_open() || ring.queued() > 0);
        fed.clone()
    }

    /// Bring the plugins up to the conductor's project: first the states of
    /// a project it opened (once), then start and stop helpers.
    fn sync(&mut self, view: &View, fed: &Feeds) {
        let project = &view.session.project;
        let mut fed = std::borrow::Cow::Borrowed(fed);
        if let Some(opened) = view.opened.as_ref().filter(|o| Some(o.rev) != self.opened) {
            self.opened = Some(opened.rev);
            self.open(project, &fed, &opened.states);
            // The feeds went with the project before.
            fed = std::borrow::Cow::Owned(self.feeds());
        }
        let wanted = wanted(project, &fed);
        let starts = wanted
            .iter()
            .any(|(key, spec)| self.slots.get(key).is_none_or(|slot| !slot.matches(spec)));
        let cursor = (view.epoch(), view.cursor_revision);
        self.failed_editor_controls
            .retain(|_, failure| failure.destination == cursor);
        let restore = view
            .restored_sounds
            .as_ref()
            .filter(|_| self.restored_cursor != Some(cursor));
        let mut without_patch = Vec::new();
        let seeds = restore.map(|snapshot| {
            let mut seeds = snapshot.seeds_for(project);
            let owners = all_slots(project);
            let old = all_slots(&snapshot.project);
            for (key, spec) in &owners {
                if old.get(key) != Some(spec) || seeds.iter().any(|(slot, _, _)| slot == key) {
                    continue;
                }
                if let Some(slot) = self.slots.get(key).filter(|s| s.matches(spec)) {
                    if let Some(bytes) = &slot.initial {
                        seeds.push((*key, spec.1.to_owned(), bytes.to_vec()));
                        continue;
                    } else if slot.saved.as_ref().is_some_and(|b| !b.is_empty()) {
                        log::debug!("History has no initial patch for {}", slot.name);
                    }
                }
                without_patch.push((*key, spec.0, spec.1.to_owned(), spec.2.clone()));
            }
            seeds
        });
        if starts
            && (seeds.as_ref().is_none_or(Vec::is_empty) || project.rev != view.cursor_revision)
        {
            self.checkpoint(view, &fed);
        }
        // Retirement shelves the departing sound. Install the destination only
        // after that write, while preserving any initial patch obtained above.
        self.retire_unwanted(project, &wanted);
        if let Some(seeds) = &seeds {
            // A dormant or relaunched slot must start with the destination's sound.
            self.shelf
                .retain(|(owner, _)| !without_patch.contains(owner));
            for (owner, bytes) in shelved_seeds(project, seeds.iter().cloned()) {
                self.shelf.retain(|(previous, _)| previous != &owner);
                if let Some(slot) = self
                    .slots
                    .get_mut(&owner.0)
                    .filter(|s| s.state != SlotState::Running && s.belongs_to(project, owner.0))
                {
                    slot.saved = Some(bytes.clone());
                }
                self.shelf.push_back((owner, bytes));
            }
        }
        for (key, (strip, plugin, instance)) in wanted {
            if !self.slots.contains_key(&key) {
                self.start(key, strip, plugin, instance, view);
            }
        }
        // A dormant slot still belongs to the project. Limit only the history
        // cache, never the sole copy of a frozen device's sound.
        if self.shelf.len() > SHELF && self.reconciled_revision != Some(project.rev) {
            trim_shelf(&mut self.shelf, project);
        }
        self.reconciled_revision = Some(project.rev);
        for slot in self
            .slots
            .values_mut()
            .filter(|s| s.state == SlotState::Running)
        {
            if let Err(why) = slot.start_cursor(view) {
                log::warn!(
                    "engine: {} could not finish its source edits: {why}",
                    slot.name
                );
            }
        }
        if let Some(seeds) = seeds {
            self.restored_cursor = Some(cursor);
            let restored = self.restore(&seeds);
            for (slot, why) in restored.skipped {
                log::debug!("history sound for {slot:?}: {why}");
            }
        }
    }

    /// Flush current small plugin sounds before starting another helper.
    fn checkpoint(&mut self, view: &View, fed: &Feeds) {
        let session = &view.session;
        let hook = self
            .before_load
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(hook) = hook else {
            return;
        };
        let mode = if self.sealed.is_some() {
            CaptureMode::Boundary
        } else {
            CaptureMode::BestEffort
        };
        let mut states = Vec::new();
        for (key, spec) in wanted(&session.project, fed) {
            let Some(slot) = self.slots.get_mut(&key) else {
                continue;
            };
            let desired = key.overrides(&session.project);
            // A plugin can start before the new revision's mix plan is published.
            if slot.state != SlotState::Running
                || !slot.matches(&spec)
                || slot.cursor != view.cursor_revision
                || slot.cursor_edits.is_some()
                || desired != Some(&slot.applied)
                || !slot.parameters.project_applied()
            {
                continue;
            }
            match slot.capture(mode) {
                Ok(bytes) => {
                    if let Some(bytes) = ordinary_payload(bytes) {
                        states.push((key, slot.plugin.clone(), bytes));
                    }
                }
                Err(why) => log::warn!(
                    "engine: {} gives no state before plugin load: {why}",
                    slot.name
                ),
            }
        }
        hook(session, states);
    }

    /// [`Supervisor::restore_states`]: as [`open`](Self::open) gives a
    /// plugin that stays its state, once the engine is done with what it
    /// sent it, but only the plugins whose state is not the one wanted.
    fn restore(&mut self, seeds: &[Seed]) -> Restored {
        let strips: BTreeSet<StripRef> = seeds
            .iter()
            .filter_map(|(key, plugin, _)| {
                let slot = self.slots.get(key)?;
                (slot.state == SlotState::Running && slot.plugin == *plugin).then_some(slot.strip)
            })
            .collect();
        if !strips.is_empty() {
            self.settle(&strips);
        }
        let mut restored = Restored::default();
        for (key, plugin, state) in seeds {
            let why = match self.slots.get_mut(key) {
                None => Some("it does not run".to_string()),
                Some(slot) if slot.plugin != *plugin => {
                    Some(format!("it plays {} now, not {plugin}", slot.plugin))
                }
                Some(slot) if slot.state != SlotState::Running => {
                    Some(format!("{} is not running", slot.name))
                }
                Some(slot) => match slot.restore_state(state) {
                    Ok(false) => None,
                    Ok(true) => {
                        restored.set.push(*key);
                        None
                    }
                    Err(why) => Some(format!("{} did not take it: {why}", slot.name)),
                },
            };
            if let Some(why) = why {
                restored.skipped.push((*key, why));
            }
        }
        restored
    }

    /// Make the plugins sound like a project that was just opened: none
    /// keeps a sound of the project before.  A plugin that runs in a slot
    /// of the same key, strip and plugin takes its saved state at once;
    /// every other one stops, and starts again (from its saved state, or
    /// its defaults) when the project is reconciled.
    fn open(&mut self, project: &Project, fed: &Feeds, states: &[Seed]) {
        let wanted = wanted(project, fed);
        let saved: BTreeMap<SlotKey, (&str, &[u8])> = states
            .iter()
            .map(|(key, plugin, state)| (*key, (plugin.as_str(), state.as_slice())))
            .collect();
        // A plugin that stays takes its state once the engine is done with
        // what it sent it for the project before.
        let staying: BTreeSet<StripRef> = self
            .slots
            .iter()
            .filter(|(key, slot)| {
                slot.state == SlotState::Running
                    && wanted.get(key).is_some_and(|(strip, plugin, _)| {
                        *strip == slot.strip && *plugin == slot.plugin
                    })
                    && saved
                        .get(key)
                        .is_some_and(|(plugin, _)| *plugin == slot.plugin)
            })
            .map(|(_, slot)| slot.strip)
            .collect();
        if !staying.is_empty() {
            self.settle(&staying);
        }
        let running: Vec<SlotKey> = self.slots.keys().copied().collect();
        for key in running {
            let slot = &self.slots[&key];
            let same = wanted
                .get(&key)
                .is_some_and(|(strip, plugin, _)| *strip == slot.strip && *plugin == slot.plugin);
            let state = saved
                .get(&key)
                .filter(|(plugin, _)| same && *plugin == slot.plugin)
                .map(|(_, state)| *state);
            let kept = match state {
                Some(state) if slot.state == SlotState::Running => {
                    let slot = self.slots.get_mut(&key).expect("listed above");
                    slot.cursor_edits = None;
                    slot.pending_edits.edits.clear();
                    match slot.load_state(state) {
                        Ok(()) => {
                            slot.instance = wanted[&key].2.clone();
                            true
                        }
                        Err(why) => {
                            log::warn!("engine: {} did not take its saved state: {why}", slot.name);
                            false
                        }
                    }
                }
                _ => false,
            };
            if !kept {
                self.remove(key);
            }
        }
        // States of the previous project's removed plugins go with it.
        let pending = states
            .iter()
            .filter(|(key, _, _)| !self.slots.contains_key(key));
        self.shelf = shelved_seeds(project, pending.cloned());
        // Sound fed from outside was for its tracks, not this project's.
        let mut fed = self.fed.lock().unwrap_or_else(|e| e.into_inner());
        self.epoch
            .store(self.opened.unwrap_or(0), Ordering::Release);
        fed.values().for_each(|ring| ring.retire());
        fed.clear();
        drop(fed);
        // Nor is anything heard of it left to listen to or on a meter.
        let master = Arc::new(ListenRing::new(self.config.sample_rate));
        *self.listening.lock().unwrap_or_else(|e| e.into_inner()) =
            Listening::from([(ListenPoint::Master, master)]);
        self.stems.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.meters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Wait until the engine is done with what it sent `strips`' plugins:
    /// an opening stops playback, which puts modulated parameters back on
    /// the knobs of the project before, and a knob ride may wait in a
    /// bank.  Until the engine has stopped and each strip's chain ran a
    /// whole cycle since, or for [`SETTLE`] at most.
    fn settle(&self, strips: &BTreeSet<StripRef>) {
        let since: Vec<(&StripStatus, u32)> = strips
            .iter()
            .filter_map(|strip| self.chains.get(strip))
            .map(|c| (&*c.status, c.status.started.load(Ordering::Relaxed)))
            .collect();
        let until = Instant::now() + SETTLE;
        while Instant::now() < until {
            // The second cycle to start since began after the first ended.
            let ran = since
                .iter()
                .all(|(status, at)| status.started.load(Ordering::Relaxed).wrapping_sub(*at) >= 2);
            if ran && !self.conductor.clock().0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn retire_unwanted(&mut self, project: &Project, wanted: &BTreeMap<SlotKey, SlotSpec<'_>>) {
        let gone: Vec<SlotKey> = self
            .slots
            .iter()
            .filter(|(key, slot)| {
                // Removing a source can leave an editor open on a dormant effect.
                // Freezing explicitly releases every device, including open editors.
                let frozen = matches!(slot.strip, StripRef::Track { track }
                    if project.track(track).is_some_and(|t| t.frozen.is_some()));
                wanted.get(key).is_none_or(|spec| !slot.matches(spec))
                    && (frozen || !slot.editor || !slot.belongs_to(project, **key))
            })
            .map(|(key, _)| *key)
            .collect();
        for key in gone {
            self.remove(key);
        }
    }

    fn remove(&mut self, key: SlotKey) {
        let Some(mut slot) = self.slots.remove(&key) else {
            return;
        };
        if slot.state == SlotState::Running
            && let Some(helper) = slot.helper.as_mut()
        {
            let _ = helper.set_timeout(Some(LAST_STATE_TIMEOUT));
            if let Ok((_, state)) = helper.request(Request::GetState, &[]) {
                slot.saved = Some(state);
            }
        }
        if let Some(state) = slot.saved.take() {
            self.shelf.push_back((
                (key, slot.strip, slot.plugin.clone(), slot.instance.clone()),
                state,
            ));
        }
        if let Some(helper) = slot.helper.take() {
            self.leaving.push((Instant::now(), helper));
        }
        if !self.slots.values().any(|s| s.strip == slot.strip) {
            self.chains.remove(&slot.strip);
        }
        log::info!("engine: removed {}", slot.name);
    }

    fn start(
        &mut self,
        key: SlotKey,
        strip: StripRef,
        plugin: &str,
        instance: Option<InsertInstance>,
        view: &View,
    ) {
        let entry = self.registry.get(plugin);
        let name = entry.as_ref().map_or(plugin, |e| e.desc.name.as_str());
        let mut slot = Slot::new(strip, plugin, name, instance);
        slot.cursor = view.cursor_revision;
        if let SlotKey::Insert { insert } = key {
            slot.midi_effect = view
                .session
                .project
                .insert(insert)
                .is_some_and(|(_, _, i)| i.midi_effect);
        }
        let shelved = self.shelf.iter().rposition(|((k, s, p, instance), _)| {
            *k == key && *s == strip && p == plugin && *instance == slot.instance
        });
        slot.saved = shelved
            .and_then(|i| self.shelf.remove(i))
            .map(|(_, state)| state);
        self.slots.insert(key, slot);
        self.publish();
        self.launch(key);
    }

    /// A stage of `strip`'s chain no running plugin holds; an instrument's
    /// is always the first.
    fn free_stage(&self, key: SlotKey, strip: StripRef) -> Option<usize> {
        let used: BTreeSet<usize> = self
            .slots
            .values()
            .filter(|s| s.strip == strip)
            .filter_map(|s| s.stage)
            .collect();
        match (key, strip) {
            (SlotKey::Instrument { .. }, _) => Some(0).filter(|s| !used.contains(s)),
            (_, StripRef::Track { .. }) => (1..MAX_STAGES).find(|s| !used.contains(s)),
            _ => (0..MAX_STAGES).find(|s| !used.contains(s)),
        }
    }

    /// Start the slot's helper on its strip's chain, with its saved state
    /// if it has one.
    fn launch(&mut self, key: SlotKey) {
        let Some(strip) = self.slots.get(&key).map(|s| s.strip) else {
            return;
        };
        // With parallel chains, a new strip's helpers go to the core fewest
        // strips use; otherwise they share the engine's.
        let core = match self.config.cores.is_empty() {
            true => self.config.cpu,
            false => {
                let used = self.chains.values().filter_map(|c| c.core);
                least_used_core(&self.config.cores, used)
            }
        };
        if let std::collections::btree_map::Entry::Vacant(vacant) = self.chains.entry(strip) {
            match StripChain::create(core) {
                Ok(chain) => {
                    vacant.insert(chain);
                }
                Err(why) => {
                    let slot = self.slots.get_mut(&key).expect("checked above");
                    slot.down(SlotState::Failed, &why);
                    return;
                }
            }
        }
        let stage = self.free_stage(key, strip);
        let slot = self.slots.get_mut(&key).expect("checked above");
        let Some(stage) = stage else {
            slot.down(SlotState::Failed, "its chain has no room");
            return;
        };
        let (fd, core) = (self.chains[&strip].fd.as_fd(), self.chains[&strip].core);
        let result = match self.registry.get(&slot.plugin) {
            Some(entry) if entry.desc.is_midi_effect != slot.midi_effect => {
                Err(format!("{} cannot run in this plugin slot", slot.name))
            }
            Some(entry) => {
                start_helper(&self.config, &entry, slot.saved.as_deref(), stage, fd, core)
            }
            None => {
                slot.unknown = true;
                Err(format!("no plugin {} on this machine", slot.plugin))
            }
        };
        match result {
            Ok(StartedHelper {
                helper,
                realtime,
                latency,
                key_channels,
                initial,
            }) => {
                slot.latency = latency;
                if !slot.check_latency(self.config.sample_rate) {
                    return;
                }
                slot.initial = initial;
                log::info!(
                    "engine: {} runs{}",
                    slot.name,
                    if realtime {
                        ""
                    } else {
                        " (without real-time priority)"
                    }
                );
                slot.state = SlotState::Running;
                slot.message = None;
                slot.unknown = false;
                slot.helper_instance = next_instance();
                slot.helper = Some(helper);
                slot.stage = Some(stage);
                slot.key_channels = key_channels;
                slot.realtime = realtime;
                slot.loaded_at = Some(Instant::now());
                slot.applied.clear();
                if slot.saved.is_none()
                    && let Ok(Some(initial)) = slot.project_state()
                {
                    slot.initial = Some(Arc::from(initial.as_slice()));
                    slot.saved = Some(initial);
                }
                slot.refresh_parameters();
            }
            Err(why) => slot.down(SlotState::Failed, &why),
        }
    }

    /// Give `strip` a fresh chain and move its running plugins onto it:
    /// one that crashed in the middle of a block leaves the old one stuck.
    fn rebuild(&mut self, strip: StripRef) {
        let core = self.chains.get(&strip).map_or(self.config.cpu, |c| c.core);
        let chain = match StripChain::create(core) {
            Ok(chain) => chain,
            Err(why) => {
                log::error!("engine: {why}");
                return;
            }
        };
        let (rate, cpu) = (self.config.sample_rate, core);
        for slot in self.slots.values_mut().filter(|s| s.strip == strip) {
            let (Some(stage), Some(helper)) = (slot.stage, slot.helper.as_mut()) else {
                continue;
            };
            let fd = chain.fd.as_fd();
            match helper.activate(rate, MAX_FRAMES as u32, stage as u8, cpu, fd) {
                Ok(Reply::Activated {
                    latency,
                    realtime,
                    key_channels,
                    ..
                }) => {
                    slot.key_channels = key_channels;
                    slot.latency = latency;
                    slot.realtime = realtime;
                    slot.check_latency(rate);
                }
                _ => slot.down(SlotState::Crashed, "could not restart with its chain"),
            }
        }
        if self.slots.values().any(|s| s.strip == strip) {
            self.chains.insert(strip, chain);
        } else {
            self.chains.remove(&strip);
        }
    }

    /// Notice helpers that died or hang, take their notices and capture
    /// states that settled.
    fn watch(&mut self, view: &View) {
        // What a plugin's window edits belongs to the project it is in.
        let epoch = self.opened.unwrap_or(0);
        let mut broken = BTreeSet::new();
        for (strip, chain) in &self.chains {
            let late_since = chain.status.late_since.load(Ordering::Relaxed);
            if late_since == 0 || now_ns().saturating_sub(late_since) <= STUCK.as_nanos() as u64 {
                continue;
            }
            // The plugin that took the block and has not passed it on, or
            // failing that the slowest one.
            let started = chain.status.started.load(Ordering::Relaxed);
            let words = |slot: &Slot| slot.stage.map(|s| &chain.chain.stages[s]);
            let on_strip = || {
                self.slots
                    .iter()
                    .filter(|(_, s)| s.strip == *strip && s.state == SlotState::Running)
            };
            let stuck = on_strip()
                .find(|(_, s)| {
                    words(s).is_some_and(|w| {
                        w.go.load(Ordering::Acquire) == started
                            && w.done.load(Ordering::Acquire) != started
                    })
                })
                .or_else(|| {
                    on_strip().max_by_key(|(_, s)| {
                        words(s).map_or(0, |w| {
                            let woken = w.woken_ns.load(Ordering::Relaxed);
                            w.done_ns.load(Ordering::Relaxed).saturating_sub(woken)
                        })
                    })
                })
                .map(|(key, _)| *key);
            if let Some(key) = stuck {
                broken.insert((*strip, key));
            }
        }
        let mut rebuild = BTreeSet::new();
        for (strip, key) in broken {
            if let Some(slot) = self.slots.get_mut(&key) {
                slot.down(SlotState::Crashed, "stopped responding and was stopped");
            }
            rebuild.insert(strip);
        }
        for (key, slot) in &mut self.slots {
            let Some(helper) = slot
                .helper
                .as_mut()
                .filter(|_| slot.state == SlotState::Running)
            else {
                continue;
            };
            // A dead helper's socket can close before it can be reaped.
            if helper.exited() || helper.poll_notices().is_err() {
                slot.down(SlotState::Crashed, "crashed");
                rebuild.insert(slot.strip);
                continue;
            }
            if slot.cursor != view.cursor_revision {
                continue;
            }
            // A move can arrive between sync and this poll. Let the next
            // start_cursor classify the batch against the new publication.
            if !helper.notices.is_empty() || !slot.pending_edits.edits.is_empty() {
                let latest = self.conductor.view();
                if (latest.epoch(), latest.cursor_revision) != (view.epoch(), view.cursor_revision)
                {
                    continue;
                }
            }
            let now = Instant::now();
            if view.cursor_status == conductor::CursorStatus::Failed
                && slot.pending_edits.failed
                && !slot.pending_edits.edits.is_empty()
            {
                // Permit one delivery of the restored knobs after cancellation.
                self.failed_editor_controls.remove(key);
            }
            slot.apply_notices(*key, &self.conductor, view, now);
            if !slot.check_latency(self.config.sample_rate) {
                rebuild.insert(slot.strip);
                continue;
            }
            if let Some(since) = slot.dirty_since.filter(|since| since.elapsed() >= QUIET)
                && slot.parameters.project_applied()
                && epoch == view.epoch()
                && slot.belongs_to(&view.session.project, *key)
                && same_snapshot(view, &self.conductor.view())
                && let Ok((_, bytes)) = slot.request(Request::GetState, &[])
                && same_snapshot(view, &self.conductor.view())
            {
                let since_load = slot.loaded_at.map(|at| since.saturating_duration_since(at));
                if reported_change_counts(since_load, slot.saved.as_deref(), &bytes) {
                    let _ = self.settled.changed(
                        self.engine_instance,
                        &self.changes,
                        view,
                        *key,
                        slot,
                        Sound::Observed(&bytes),
                    );
                }
                slot.saved = (!bytes.is_empty()).then_some(bytes);
                slot.dirty_since = None;
            }
        }
        for strip in rebuild {
            self.rebuild(strip);
        }
    }

    /// The running plugins, by strip.
    fn running(&self) -> Vec<Running> {
        self.chains
            .iter()
            .map(|(strip, chain)| Running {
                strip: *strip,
                chain: chain.chain.clone(),
                status: chain.status.clone(),
                stages: self
                    .slots
                    .iter()
                    .filter(|(_, s)| s.strip == *strip && s.state == SlotState::Running)
                    .filter_map(|(key, s)| {
                        Some(RunningStage {
                            helper_instance: s.helper_instance,
                            insert: match key {
                                SlotKey::Instrument { .. } => None,
                                SlotKey::Insert { insert } => Some(*insert),
                            },
                            slot: s.stage?,
                            key_channels: s.key_channels,
                            latency: s.latency,
                            parameters: s.parameters.clone(),
                        })
                    })
                    .collect(),
            })
            .collect()
    }

    /// An editor can survive bypass or the loss of its track's source. Once
    /// its last audible plan and block have retired, give its DSP worker the
    /// pending controls without audio. Saving or loading a patch needs the same barrier.
    fn service_inactive_controls(&mut self, view: &View, target: Option<SlotKey>) {
        let project = &view.session.project;
        let destination = (view.epoch(), view.cursor_revision);
        for (key, slot) in &mut self.slots {
            if (!slot.editor && target != Some(*key))
                || slot.state != SlotState::Running
                || slot.parameters.project_applied()
                || slot.cursor != view.cursor_revision
                || slot.audible_plan.strong_count() != 0
                || self.failed_editor_controls.get(key).is_some_and(|failure| {
                    failure.destination == destination
                        && failure.revision == project.rev
                        && failure.helper_instance == slot.helper_instance
                })
                || !slot.belongs_to(project, *key)
            {
                continue;
            }
            let chain = &self.chains[&slot.strip];
            let started = chain.status.started.load(Ordering::Acquire);
            let retiring = *slot.draining_cycle.get_or_insert(started);
            if started == retiring && !chain_idle(&chain.chain, retiring) {
                continue;
            }
            let bank = slot.parameters.clone();
            let delivered = bank.deliver_inactive(|values| {
                match slot.request(Request::ApplyEditorParameters { values }, &[])? {
                    (Reply::Ok, _) => Ok(()),
                    (reply, _) => Err(format!("unexpected editor parameter reply: {reply:?}")),
                }
            });
            match delivered {
                Ok(()) => {
                    self.failed_editor_controls.remove(key);
                }
                Err(why) => {
                    let why = format!("{} could not apply its editor controls: {why}", slot.name);
                    log::warn!("engine: {why}");
                    self.failed_editor_controls.insert(
                        *key,
                        EditorControlFailure {
                            destination,
                            revision: project.rev,
                            helper_instance: slot.helper_instance,
                            why,
                        },
                    );
                }
            }
        }
    }

    /// Send the engine what it mixes, if that changed.
    fn send_plan(&mut self, view: &View, fed: &Feeds) {
        let project = &view.session.project;
        for t in &project.tracks {
            if let Some(instrument) = &t.instrument
                && let Some(slot) = self.slots.get_mut(&SlotKey::Instrument { track: t.id })
                && slot.plugin == instrument.plugin
                && slot.state == SlotState::Running
            {
                slot.apply_parameters(&instrument.params);
            }
        }
        let inserts = project
            .tracks
            .iter()
            .flat_map(|t| &t.inserts)
            .chain(project.buses.iter().flat_map(|b| &b.inserts))
            .chain(&project.master.inserts);
        for insert in inserts {
            if let Some(slot) = self.slots.get_mut(&SlotKey::Insert { insert: insert.id })
                && slot.plugin == insert.plugin
                && slot.state == SlotState::Running
            {
                slot.apply_parameters(&insert.params);
            }
        }
        let running = self.running();
        let listening = {
            let mut listening = self.listening.lock().unwrap_or_else(|e| e.into_inner());
            // Strips that are gone keep nothing.
            listening.retain(|point, _| match *point {
                ListenPoint::Track(track) => project.track(track).is_some(),
                ListenPoint::Bus(bus) => project.bus(bus).is_some(),
                ListenPoint::Master => true,
            });
            listening.clone()
        };
        let stems = self.stems.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let meters = {
            let mut meters = self.meters.lock().unwrap_or_else(|e| e.into_inner());
            meters.retain(|point, _| match *point {
                ListenPoint::Track(track) => project.track(track).is_some(),
                ListenPoint::Bus(bus) => project.bus(bus).is_some(),
                ListenPoint::Master => true,
            });
            let points = project.tracks.iter().map(|t| ListenPoint::Track(t.id));
            let buses = project.buses.iter().map(|b| ListenPoint::Bus(b.id));
            for point in points.chain(buses).chain([ListenPoint::Master]) {
                meters.entry(point).or_default();
            }
            // A strip that left the mix (its instrument crashed or went) is
            // not metered by the callback any more: it shows silence.
            for (point, meter) in meters.iter() {
                if !self.planned.contains(point) {
                    meter.silence();
                }
            }
            meters.clone()
        };
        let taps = Taps {
            listening,
            stems,
            meters,
        };
        let epoch = self.opened.unwrap_or(0);
        let made_of = plan_inputs(epoch, project, &running, &taps, fed);
        // A full ring: the engine is not running; try again next time.
        if self.sent == Some(made_of) {
            self.service_inactive_controls(view, None);
            return;
        }
        if self.plans.plans.slots() == 0 {
            return;
        }
        let shared = self.conductor.shared();
        let banks = |key: &SlotKey| {
            self.slots
                .get(key)
                .filter(|s| s.state == SlotState::Running)
                .map(|s| s.parameters.clone())
        };
        shared.publish_controls(self.slots.keys().filter_map(|key| match key {
            SlotKey::Instrument { track } => Some((*track, banks(key)?)),
            SlotKey::Insert { .. } => None,
        }));
        shared.publish_insert_controls(
            project,
            self.slots.keys().filter_map(|key| match key {
                SlotKey::Insert { insert } => Some((*insert, banks(key)?)),
                SlotKey::Instrument { .. } => None,
            }),
        );
        let mut plan = mix_plan(project, &running, &taps, fed);
        plan.epoch = epoch;
        let planned: BTreeSet<ListenPoint> = (plan.strips.iter())
            .map(|s| ListenPoint::Track(s.track))
            .chain(plan.buses.iter().map(|b| ListenPoint::Bus(b.bus)))
            .chain([ListenPoint::Master])
            .collect();
        let lifetime = Arc::downgrade(&plan.lifetime);
        let audible: BTreeSet<_> = plan
            .strips
            .iter()
            .filter_map(|s| s.chain.as_ref())
            .chain(plan.buses.iter().filter_map(|b| b.chain.as_ref()))
            .chain(plan.master.chain.as_ref())
            .flat_map(|chain| chain.stages.iter().map(|stage| stage.helper_instance))
            .collect();
        let keys = running
            .iter()
            .flat_map(|r| &r.stages)
            .filter(|s| s.key_channels > 0)
            .filter_map(|s| {
                let insert = s.insert?;
                let active = plan.keys.iter().find(|k| k.insert == insert);
                Some(KeyMeter {
                    insert,
                    instance: self
                        .slots
                        .get(&SlotKey::Insert { insert })?
                        .instance
                        .clone()?,
                    channels: s.key_channels,
                    delay: active.map_or(0, |k| k.delay),
                    meter: active.map(|k| k.meter.clone()),
                })
            })
            .collect();
        if self.plans.plans.push(Box::new(plan)).is_ok() {
            *self.keys.lock().unwrap_or_else(|e| e.into_inner()) = keys;
            for slot in self.slots.values_mut() {
                if audible.contains(&slot.helper_instance) {
                    slot.audible_plan = lifetime.clone();
                    slot.draining_cycle = None;
                }
            }
            self.sent = Some(made_of);
            self.planned = planned;
        }
    }

    fn publish(&self) {
        let info: Vec<StripInfo> = self
            .slots
            .iter()
            .map(|(key, slot)| StripInfo {
                slot: *key,
                strip: slot.strip,
                plugin: slot.plugin.clone(),
                name: slot.name.clone(),
                state: slot.state,
                message: slot.message.clone(),
                late: self
                    .chains
                    .get(&slot.strip)
                    .is_some_and(|c| c.status.late_since.load(Ordering::Relaxed) != 0),
                editor: slot.editor,
                realtime: slot.realtime,
                pid: slot.helper.as_ref().map(HelperClient::pid),
                latency: slot.latency,
            })
            .collect();
        let mut status = self.status.write().unwrap_or_else(|e| e.into_inner());
        if **status != info {
            *status = Arc::new(info);
        }
    }

    fn check_slot_intent(
        &self,
        key: SlotKey,
        intent: &SlotIntent,
        view: &View,
    ) -> Result<(), String> {
        if intent.epoch != view.epoch() || intent.epoch != self.opened.unwrap_or(0) {
            return Err(crate::conductor::REPLACED.into());
        }
        let project = &view.session.project;
        let wanted = match key {
            SlotKey::Instrument { track } => {
                project.track(track).and_then(|t| t.parameter_plugin(None))
            }
            SlotKey::Insert { insert } => project.insert(insert).map(|(_, _, i)| i.plugin.as_str()),
        };
        let hosted = self.slots.get(&key);
        if wanted != Some(intent.plugin.as_str())
            || !hosted.is_some_and(|s| {
                s.plugin == intent.plugin && s.helper.as_ref().map(HelperClient::pid) == intent.pid
            })
        {
            return Err(format!("The slot no longer holds {}", intent.plugin));
        }
        Ok(())
    }

    /// Do not pair a revision or a new sound with controls still in an older audio block.
    fn wait_for_project_params(
        &mut self,
        view: &View,
        target: Option<SlotKey>,
    ) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            require_snapshot(view, &self.conductor.view())?;
            // A full retired-plan ring can keep the callback from taking the current bank.
            while self.plans.retired.pop().is_ok() {}
            self.send_plan(view, &self.feeds());
            if target.is_some_and(|key| key.bypassed(&view.session.project)) {
                self.service_inactive_controls(view, target);
            }
            let pending = self.slots.iter().find(|(key, slot)| {
                target.is_none_or(|target| target == **key)
                    && slot.state == SlotState::Running
                    && !slot.parameters.project_applied()
                    // Snapshots keep a bypassed device's bytes and pending overrides separately.
                    && (target.is_some() || !key.bypassed(&view.session.project))
            });
            let Some((_, slot)) = pending else {
                return require_snapshot(view, &self.conductor.view());
            };
            if Instant::now() >= deadline {
                return Err(format!("pending plugin parameter change on {}", slot.name));
            }
            std::thread::sleep(TICK);
        }
    }

    /// A library patch, unlike a checkpoint, has no project overrides to apply later.
    fn capture_bypassed_sound(
        &mut self,
        view: &View,
        key: SlotKey,
        sealed: bool,
    ) -> Result<Vec<u8>, String> {
        if sealed || view.closing_since.is_some() {
            return Err("The project is closing or switching. Try again once it is ready.".into());
        }
        self.wait_for_project_params(view, Some(key))?;
        let slot = self.slots.get_mut(&key).ok_or_else(|| not_found(key))?;
        slot.capture(CaptureMode::BestEffort)
    }

    fn change_state(
        &mut self,
        view: &View,
        target: PluginTarget,
        change: PluginChange,
    ) -> Result<(), String> {
        if self.opened.unwrap_or(0) != view.epoch() {
            return Err(conductor::REPLACED.into());
        }
        require_snapshot(view, &self.conductor.view())?;
        let key = target.slot;
        let slot = target.resolve(self, view)?;
        if !slot.belongs_to(&view.session.project, key) {
            return Err(
                "The destination plugin was replaced before its sound could be loaded.".into(),
            );
        }
        slot.helper()?;
        if matches!(change, PluginChange::Preset(_)) {
            slot.check_preset(key, &view.session.project)?;
        }
        // A previous mix plan may still deliver a committed knob value to
        // this helper. Apply the current project's overrides (and removals)
        // on its old bank before the helper takes the new sound.
        self.wait_for_project_params(view, Some(key))?;
        let slot = self.slots.get_mut(&key).expect("validated above");
        match change {
            PluginChange::State(bytes) => slot.request(Request::SetState, &bytes)?,
            PluginChange::Preset(id) => slot.request(Request::LoadPreset { id }, &[])?,
        };
        // A plugin can normalize a supplied patch; an empty SetState is a helper no-op.
        slot.dirty_since = Some(Instant::now());
        let (_, state) = slot.request(Request::GetState, &[])?;
        // GetState can flush editor edits made just after the load. A rescan
        // pairs each queued edit with its start in the load-time bank.
        if slot.scanned_edits.is_none() || !slot.helper()?.notices.is_empty() {
            slot.refresh_parameters();
        }
        // A tempo edit can land while the plugin applies the patch. Keep the
        // original revision so the conductor can check ownership again before
        // accepting these bytes. A new owner or cursor must never inherit them.
        slot.check_sound_destination(key, view, &self.conductor.view())?;
        self.settled.changed(
            self.engine_instance,
            &self.changes,
            view,
            key,
            slot,
            Sound::Loaded(&state),
        )?;
        slot.saved = (!state.is_empty()).then_some(state);
        slot.dirty_since = None;
        Ok(())
    }

    fn answer(&mut self, ask: Ask) {
        // A request made for a project that is no longer open: once the
        // conductor has opened another, the slot it names is that one's.
        let view = self.conductor.view();
        // Admission precedes any helper write. Once this worker starts a load it
        // finishes the history receipt before it can process the Close capture.
        if view.closing_since.is_some()
            && let Ask::ChangeState(_, _, reply) = &ask
        {
            let _ = reply.send(Err(conductor::CLOSING.into()));
            return;
        }
        if self.reconciled_revision != Some(view.session.project.rev)
            || self.opened.unwrap_or(0) != view.epoch()
            || self
                .slots
                .values()
                .any(|s| s.state == SlotState::Running && s.cursor != view.cursor_revision)
        {
            self.sync(&view, &self.feeds());
        }
        let sealed = self.source_sealed(&view);
        if sealed {
            const HELD: &str = "plugin state is held for project switch or close";
            match &ask {
                Ask::Editor(_, _, _, reply)
                | Ask::Reload(_, _, reply)
                | Ask::ChangeState(_, _, reply) => {
                    let _ = reply.send(Err(HELD.into()));
                    return;
                }
                Ask::Restore(_, _, reply) => {
                    let _ = reply.send(Err(HELD.into()));
                    return;
                }
                _ => {}
            }
        }
        if let Ask::Editor(key, Some(intent), _, reply) | Ask::Reload(key, Some(intent), reply) =
            &ask
            && let Err(why) = self.check_slot_intent(*key, intent, &view)
        {
            let _ = reply.send(Err(why));
            return;
        }
        let open = view.epoch();
        let replaced = |epoch: Option<u64>| epoch.is_some_and(|e| e != open);

        let send: Box<dyn FnOnce()> = match ask {
            Ask::AfterCursor(completion) => {
                self.cursor_completions.push(completion);
                return;
            }
            Ask::Editor(key, _, open, reply) => {
                let title = self.title(key);
                let result = self
                    .slots
                    .get_mut(&key)
                    .ok_or_else(|| not_found(key))
                    .and_then(|slot| {
                        if open {
                            slot.open_editor(title, false)
                        } else {
                            slot.close_editor()
                        }
                    });
                Box::new(move || drop(reply.send(result)))
            }
            Ask::Reload(key, _, reply) => {
                let result = match self.slots.get(&key).map(|s| s.state) {
                    None => Err(not_found(key)),
                    Some(SlotState::Running | SlotState::Loading) => Ok(()),
                    Some(SlotState::Crashed | SlotState::Failed) => {
                        self.launch(key);
                        match &self.slots[&key] {
                            slot if slot.state == SlotState::Running => Ok(()),
                            slot => Err(slot.message.clone().unwrap_or_default()),
                        }
                    }
                };
                Box::new(move || drop(reply.send(result)))
            }
            Ask::Params(key, reply) => {
                let result = match self.slots.get_mut(&key) {
                    None => Err(not_found(key)),
                    Some(slot) => match slot.request(Request::GetParams, &[]) {
                        Ok((Reply::Params { params }, _)) => Ok(params),
                        Ok((other, _)) => Err(format!("unexpected reply: {other:?}")),
                        Err(e) => Err(e),
                    },
                };
                Box::new(move || drop(reply.send(result)))
            }
            Ask::State(key, expected, owner, reply) => {
                let result = match self.slots.get_mut(&key) {
                    _ if owner.as_ref().is_some_and(|(epoch, _)| {
                        *epoch != open || self.opened.unwrap_or(0) != open
                    }) =>
                    {
                        Err(conductor::REPLACED.into())
                    }
                    None => Err(not_found(key)),
                    Some(slot)
                        if owner.as_ref().is_some_and(|(_, instance)| {
                            slot.instance.as_ref() != Some(instance)
                                || !slot.belongs_to(&view.session.project, key)
                        }) =>
                    {
                        Err("the instrument was replaced before its sound could be read".into())
                    }
                    Some(slot) if !slot.holds(&expected) => Err(slot.not(&expected)),
                    Some(_) if expected.is_some() && key.bypassed(&view.session.project) => {
                        self.capture_bypassed_sound(&view, key, sealed)
                    }
                    Some(slot) if slot.state == SlotState::Running => slot.capture(if sealed {
                        CaptureMode::Boundary
                    } else {
                        CaptureMode::BestEffort
                    }),
                    Some(slot) => slot
                        .saved
                        .clone()
                        .ok_or_else(|| format!("{} has no state", slot.name)),
                };
                Box::new(move || drop(reply.send(result)))
            }
            Ask::ChangeState(target, change, reply) => {
                let result = self.change_state(&view, target, change);
                Box::new(move || drop(reply.send(result)))
            }
            Ask::Presets(target, reply) => {
                let result = target.resolve(self, &view).and_then(|slot| {
                    slot.check_preset(target.slot, &view.session.project)?;
                    match slot.request(Request::Presets, &[])? {
                        (Reply::Presets { presets }, _) => Ok(presets),
                        (other, _) => Err(format!("unexpected reply: {other:?}")),
                    }
                });
                Box::new(move || drop(reply.send(result)))
            }
            Ask::Boundary {
                epoch,
                revision,
                at,
                reply,
            } => {
                let result = if sealed {
                    Err("another project handoff is in progress".to_string())
                } else {
                    self.capture_boundary(&view, epoch, revision, at)
                };
                Box::new(move || drop(reply.send(result)))
            }
            Ask::ProjectStates(rev, strict, reply) => {
                let result = self.project_states(rev, strict);
                Box::new(move || drop(reply.send(result)))
            }
            Ask::KnownStates(rev, reply) => {
                let result = self.known_states(rev);
                Box::new(move || drop(reply.send(result)))
            }
            Ask::StatesFor(rev, slots, reply) => {
                let result = self.states_for(rev, &slots);
                Box::new(move || drop(reply.send(result)))
            }
            Ask::Restore(epoch, seeds, reply) => {
                let result = match replaced(Some(epoch)) {
                    true => Err(conductor::REPLACED.into()),
                    false => Ok(self.restore(&seeds)),
                };
                Box::new(move || drop(reply.send(result)))
            }
        };
        // A change during the request can reuse a slot. Publish its plan and
        // control banks only after sync has installed that revision's helpers.
        let view = self.conductor.view();
        if view.epoch() == self.opened.unwrap_or(0)
            && self.reconciled_revision == Some(view.session.project.rev)
        {
            let fed = self.feeds();
            self.send_plan(&view, &fed);
        }
        self.publish();
        send();
    }

    /// A delayed guard from an older epoch cannot release the current handoff.
    fn source_sealed(&mut self, view: &View) -> bool {
        let Some(seal) = &mut self.sealed else {
            return false;
        };
        if seal.epoch == view.epoch()
            && seal.cursor == view.cursor_revision
            && Arc::strong_count(&seal.hold) > 1
        {
            return true;
        }
        let seal = self.sealed.take().expect("checked above");
        if seal.epoch == view.epoch() {
            for (key, instance) in seal.editors {
                let title = self.title(key);
                if let Some(slot) = self.slots.get_mut(&key)
                    && slot.helper_instance == instance
                    && slot.belongs_to(&view.session.project, key)
                    && let Err(why) = slot.open_editor(title, true)
                {
                    log::warn!("engine: could not reopen {}: {why}", slot.name);
                }
            }
        }
        false
    }

    fn capture_boundary(
        &mut self,
        view: &View,
        epoch: u64,
        revision: u64,
        at: CaptureAt,
    ) -> Result<CapturedStates, String> {
        // A load admitted before Close can have landed while its capture was queued.
        let finishing = at == CaptureAt::Close && view.closing_from(revision);
        if view.epoch() != epoch || (view.session.project.rev != revision && !finishing) {
            return Err("the project changed before plugin capture".into());
        }
        self.sync(view, &self.feeds());
        self.wait_for_project_params(view, None)?;
        let mut hold = None;
        if matches!(
            at,
            CaptureAt::CursorMove | CaptureAt::Switch | CaptureAt::Close
        ) {
            let guard = Arc::new(());
            let seal = self.sealed.insert(SealedSource {
                epoch,
                hold: Arc::clone(&guard),
                cursor: view.cursor_revision,
                editors: Vec::new(),
            });
            for (key, slot) in &mut self.slots {
                if at == CaptureAt::CursorMove && slot.state == SlotState::Running {
                    slot.request(Request::FlushEditorEdits, &[])?;
                } else if slot.editor {
                    // A helper can close the window and then fail its final flush.
                    // Return that editor to the source if the handoff is canceled.
                    seal.editors.push((*key, slot.helper_instance));
                    slot.request(Request::CloseEditorForProject, &[])?;
                    slot.editor = false;
                }
            }
            hold = Some(guard);
        }
        // Capture without consuming a pending dirty report. A failed disk write must
        // leave the quiet observer able to publish the same edit to the source.
        let slots = owned_slots(all_slots(&view.session.project));
        let SlotStates {
            states,
            unavailable,
        } = self.states_of(&slots, CaptureMode::Boundary)?;
        if !same_snapshot(view, &self.conductor.view()) {
            return Err("the project changed during plugin capture".into());
        }
        Ok(CapturedStates {
            epoch,
            revision: view.session.project.rev,
            engine_instance: self.engine_instance,
            sequence: self.changes.load(Ordering::Acquire),
            states,
            unavailable,
            _hold: hold,
        })
    }

    /// Every plugin state of the project at revision `rev`: see
    /// [`Supervisor::project_states`], and [`State::states_of`] for `strict`.
    fn project_states(&mut self, rev: u64, strict: bool) -> Result<Vec<Seed>, String> {
        let view = self.conductor.view();
        let project = &view.session.project;
        if project.rev != rev {
            return Err(format!(
                "the project is at revision {} now, not {rev}: save it again",
                project.rev
            ));
        }
        self.sync(&view, &self.feeds());
        // Every slot the project names, a dormant insert's too.
        let slots = owned_slots(all_slots(project));
        self.states_of(
            &slots,
            if strict {
                CaptureMode::Save
            } else {
                CaptureMode::BestEffort
            },
        )
        .map(|capture| capture.states)
    }

    /// See [`Supervisor::last_known_states`].
    fn known_states(&mut self, rev: u64) -> Result<Vec<Seed>, String> {
        let view = self.conductor.view();
        let project = &view.session.project;
        if project.rev != rev {
            return Err(format!(
                "the project is at revision {} now, not {rev}",
                project.rev
            ));
        }
        // The plugins become this project's, as before any question.
        self.sync(&view, &self.feeds());
        let states = owned_slots(all_slots(project))
            .into_iter()
            .filter_map(|owner| {
                let (key, strip, plugin, instance) = &owner;
                let state = match self.slots.get(key) {
                    Some(slot)
                        if slot.strip == *strip
                            && slot.plugin == *plugin
                            && slot.instance == *instance =>
                    {
                        slot.saved.clone()
                    }
                    _ => self.shelved(&owner),
                };
                state.map(|state| (*key, plugin.clone(), state))
            })
            .collect();
        Ok(states)
    }

    fn shelved(&self, owner: &SlotOwner) -> Option<Vec<u8>> {
        self.shelf
            .iter()
            .rev()
            .find(|(saved, _)| saved == owner)
            .map(|(_, state)| state.clone())
    }

    /// See [`Supervisor::states_for`].
    fn states_for(&mut self, rev: u64, slots: &[SlotOwner]) -> Result<Vec<Seed>, String> {
        let view = self.conductor.view();
        let fed = self.feeds();
        self.sync(&view, &fed);
        match self.opened {
            Some(opened) if opened > rev => Err(format!(
                "another project was opened (revision {opened}) after revision {rev}"
            )),
            _ => self
                .states_of(slots, CaptureMode::BestEffort)
                .map(|capture| capture.states),
        }
    }

    /// Keep unavailable owners distinct from a helper that confirmed an empty state.
    fn states_of(&mut self, slots: &[SlotOwner], mode: CaptureMode) -> Result<SlotStates, String> {
        let mut capture = SlotStates::default();
        for owner @ (key, strip, plugin, instance) in slots {
            let mut slot = self.slots.get_mut(key).filter(|slot| {
                slot.strip == *strip && slot.plugin == *plugin && slot.instance == *instance
            });
            if let Some(running) = slot.as_deref_mut()
                && running.state == SlotState::Running
            {
                let live = if mode == CaptureMode::Boundary {
                    running.project_state()
                } else {
                    running
                        .capture(if self.sealed.is_some() {
                            CaptureMode::Boundary
                        } else {
                            mode
                        })
                        .map(Some)
                };
                match live {
                    Ok(Some(state)) => {
                        if !state.is_empty() {
                            capture.states.push((*key, plugin.clone(), state));
                        }
                        continue;
                    }
                    Ok(None) => {}
                    Err(why) if mode != CaptureMode::BestEffort => {
                        return Err(format!("{} did not give its state: {why}", running.name));
                    }
                    Err(why) => log::warn!("engine: {} gives its last state: {why}", running.name),
                }
            }
            capture.unavailable.push((*key, plugin.clone()));
            let saved = slot
                .and_then(|slot| slot.saved.clone())
                .or_else(|| self.shelved(owner));
            if let Some(state) = saved {
                capture.states.push((*key, plugin.clone(), state));
            }
        }
        Ok(capture)
    }

    /// A plugin window's title: its strip and the plugin.
    fn title(&self, key: SlotKey) -> String {
        let view = self.conductor.view();
        let project = &view.session.project;
        let plugin = self.slots.get(&key).map_or("", |s| s.name.as_str());
        let strip = match self.slots.get(&key).map(|s| s.strip) {
            Some(StripRef::Track { track }) => project
                .track(track)
                .map_or_else(|| format!("Track {}", track.0), |t| t.name.clone()),
            Some(StripRef::Bus { bus }) => project
                .bus(bus)
                .map_or_else(|| format!("Bus {}", bus.0), |b| b.name.clone()),
            Some(StripRef::Master) | None => "Master".to_string(),
        };
        format!("{strip}: {plugin}")
    }
}

/// A fingerprint of everything [`mix_plan`] reads, so a plan is only built
/// and sent when something in it would change.
fn plan_inputs(
    epoch: u64,
    project: &Project,
    running: &[Running],
    taps: &Taps,
    fed: &Feeds,
) -> u64 {
    let mut h = DefaultHasher::new();
    epoch.hash(&mut h);
    for (point, ring) in taps.listening.iter().chain(&taps.stems) {
        (point, Arc::as_ptr(ring) as usize).hash(&mut h);
    }
    for (point, meter) in &taps.meters {
        (point, Arc::as_ptr(meter) as usize).hash(&mut h);
    }
    for (track, ring) in fed {
        (track, Arc::as_ptr(ring) as usize).hash(&mut h);
    }
    let bits = |gains: [f32; 2]| gains.map(f32::to_bits);
    let inserts = |list: &[Insert]| -> Vec<_> {
        list.iter()
            .map(|i| {
                (
                    i.id,
                    Arc::as_ptr(&i.allocation),
                    i.bypass,
                    i.midi_effect,
                    i.sidechain,
                )
            })
            .collect()
    };
    for t in &project.tracks {
        let sends: Vec<_> = t
            .sends
            .iter()
            .map(|s| (s.bus, s.level.to_bits(), s.tap))
            .collect();
        (
            t.id,
            Arc::as_ptr(t.audio_owner()),
            t.frozen.is_some(),
            t.is_group(),
            t.is_audio(),
            t.parent,
            t.instrument.as_ref().map(|i| i.bypass),
            t.mix.solo,
            t.mix.mute,
            t.mix.gain.to_bits(),
            t.mix.pan.to_bits(),
        )
            .hash(&mut h);
        (sends, inserts(&t.inserts)).hash(&mut h);
    }
    for b in &project.buses {
        (
            b.id,
            Arc::as_ptr(&b.allocation),
            bits(b.mix.channel_gains(false)),
            inserts(&b.inserts),
        )
            .hash(&mut h);
    }
    (
        project.master.gain.to_bits(),
        inserts(&project.master.inserts),
    )
        .hash(&mut h);
    for r in running {
        (r.strip, Arc::as_ptr(&r.chain) as usize).hash(&mut h);
        for s in &r.stages {
            let parameters = Arc::as_ptr(&s.parameters) as usize;
            (s.insert, s.slot, s.latency, s.key_channels, parameters).hash(&mut h);
        }
    }
    h.finish()
}

/// Install the project's seed before activating a newly launched helper.
fn seed_helper(helper: &mut HelperClient, state: &[u8]) -> std::io::Result<()> {
    helper.request(Request::SetState, state)?;
    let received = helper.notices.len();
    discard_source_notices(&mut helper.notices, received);
    Ok(())
}

/// Start a helper for `entry`, restore `state` if given, and activate it as
/// stage `stage` of the chain `fd` names.  The helper, whether it got
/// real-time priority, and its latency.
struct StartedHelper {
    helper: HelperClient,
    realtime: bool,
    key_channels: u8,
    latency: u32,
    initial: Option<Arc<[u8]>>,
}

fn start_helper(
    config: &Config,
    entry: &Entry,
    state: Option<&[u8]>,
    stage: usize,
    fd: BorrowedFd<'_>,
    cpu: Option<u16>,
) -> Result<StartedHelper, String> {
    let name = &entry.desc.name;
    let mut helper = HelperClient::spawn(&config.helper)
        .map_err(|e| format!("cannot start {}: {e}", config.helper.display()))?;
    helper
        .set_timeout(Some(REQUEST_TIMEOUT))
        .map_err(|e| e.to_string())?;
    let load = Request::Load {
        format: entry.format,
        path: entry.path.clone(),
        plugin_id: entry.desc.id.clone(),
    };
    match helper.request(load, &[]) {
        Ok((Reply::Loaded(desc), _)) if desc.is_midi_effect != entry.desc.is_midi_effect => {
            return Err(format!(
                "{name} changed its MIDI ports. Rescan the plugin folder"
            ));
        }
        Ok((Reply::Loaded(_), _)) => {}
        Ok((other, _)) => return Err(format!("unexpected reply to Load: {other:?}")),
        Err(e) => return Err(format!("{name} did not load: {e}")),
    }
    // A seeded helper may later move to a step predating its first saved patch.
    // Learn its factory sound before installing the seed, without replacing the helper or window.
    let initial = state.and_then(|_| match helper.request(Request::GetStateForProject, &[]) {
        Ok((Reply::State, bytes)) => Some(Arc::from(bytes)),
        _ => None,
    });
    // A plugin that refuses its saved state does not run with its
    // defaults: a save would put those in place of the state it was given.
    if let Some(state) = state {
        seed_helper(&mut helper, state).map_err(|e| {
            format!(
                "{name} did not take its saved state ({e}); its state is kept: reload it to try \
             again, or remove it to start it afresh"
            )
        })?;
    }
    let rate = config.sample_rate;
    match helper.activate(rate, MAX_FRAMES as u32, stage as u8, cpu, fd) {
        Ok(Reply::Activated {
            realtime,
            latency,
            key_channels,
            ..
        }) => Ok(StartedHelper {
            helper,
            realtime,
            latency,
            key_channels,
            initial,
        }),
        Ok(other) => Err(format!("unexpected reply to Activate: {other:?}")),
        Err(e) => Err(format!("{name} did not start: {e}")),
    }
}

#[cfg(test)]
mod settled_tests {
    use super::*;
    use km_ipc::wire::{Edit, Format};

    #[test]
    fn dormant_devices_stay_addressable_when_the_undo_shelf_is_full() {
        let mut p = Project::default();
        let mut seeds = Vec::new();
        for id in 0..SHELF + 2 {
            let track = TrackId(id as u32);
            let mut t = crate::model::Track::new(track, format!("Track {id}"), Default::default());
            t.instrument = Some(crate::model::Instrument::new("test".into()));
            p.tracks.push(Arc::new(t));
            seeds.push((SlotKey::Instrument { track }, "test".into(), vec![id as u8]));
        }
        let mut shelf = shelved_seeds(&p, seeds.into_iter());
        trim_shelf(&mut shelf, &p);
        assert_eq!(shelf.len(), SHELF + 2);
        p.tracks.clear();
        trim_shelf(&mut shelf, &p);
        assert_eq!(shelf.len(), SHELF);
        assert_eq!(shelf.front().unwrap().1, [2]);
    }

    #[test]
    fn cursor_discards_only_edits_observed_on_the_source() {
        let value = |value| Notice::ParamEdit {
            id: 1,
            edit: Edit::Value(value),
            at_ns: None,
        };
        let mut notices = VecDeque::from([value(0.25), Notice::EditorClosed, Notice::StateDirty]);
        let source = notices.len();
        notices.extend([Notice::StateDirty, value(0.75), Notice::ParamsChanged]);
        discard_source_notices(&mut notices, source);
        assert_eq!(
            notices,
            [
                Notice::EditorClosed,
                Notice::StateDirty,
                value(0.75),
                Notice::ParamsChanged
            ]
        );
    }

    fn sine_slot() -> Option<Slot> {
        let exe = crate::paths::km_host();
        if !exe.exists() {
            assert!(
                std::env::var_os("CI").is_none(),
                "missing {}",
                exe.display()
            );
            return None;
        }
        let mut helper = HelperClient::spawn(&exe).unwrap();
        let plugin = std::env::current_exe()
            .unwrap()
            .with_file_name("libkm_test_plugin.so");
        helper
            .request(
                Request::Load {
                    format: Format::Clap,
                    path: plugin,
                    plugin_id: "kapellmeister.test.sine".into(),
                },
                &[],
            )
            .unwrap();
        let mut slot = Slot::new(StripRef::Master, "sine", "Sine", None);
        slot.helper = Some(helper);
        slot.state = SlotState::Running;
        Some(slot)
    }

    #[test]
    fn a_gesture_drained_with_an_old_view_restores_the_live_knob_after_undo() {
        check_drained_gesture(EditDrain::Released);
    }

    #[test]
    fn a_held_gesture_drained_before_undo_preserves_the_live_knob_on_release() {
        check_drained_gesture(EditDrain::Held);
    }

    #[test]
    fn a_history_patch_reload_retires_the_held_drag_until_release() {
        check_drained_gesture(EditDrain::HeldAcrossPatch);
    }

    #[test]
    fn a_gesture_sampled_before_the_old_view_drains_restores_the_live_knob() {
        check_drained_gesture(EditDrain::RescanBeforeWatch);
    }

    #[test]
    fn a_gesture_sampled_and_still_buffered_at_undo_restores_the_live_knob() {
        check_drained_gesture(EditDrain::RescanBeforeCursor);
    }

    enum EditDrain {
        Held,
        HeldAcrossPatch,
        Released,
        RescanBeforeWatch,
        RescanBeforeCursor,
    }

    fn add_test_instrument(handle: &Handle, slot: &Slot) -> TrackId {
        let track = TrackId(0);
        handle.user(
            "Track",
            Command::AddTrack {
                name: "Test".into(),
                role: None,
            },
        );
        handle.user(
            "Instrument",
            Command::SetInstrument {
                track,
                plugin: Some(slot.plugin.clone()),
            },
        );
        track
    }

    #[test]
    fn only_the_same_endpoints_inherit_a_buffered_sidechain_sample() {
        use crate::model::{Bus, Sidechain};
        let bus = BusId(3);
        let source = StripRef::Bus { bus };
        let mut project = Project::default();
        project.buses.push(Arc::new(Bus {
            id: bus,
            name: "Return".into(),
            allocation: Arc::default(),
            inserts: vec![],
            mix: Default::default(),
        }));
        let insert = |id| Insert {
            id: InsertId(id),
            plugin: "delay".into(),
            allocation: Arc::default(),
            knob_players: Default::default(),
            midi_effect: false,
            sidechain: (id == 1).then_some(Sidechain {
                source,
                enabled: true,
            }),
            params: Default::default(),
            bypass: false,
        };
        project.master.inserts = vec![insert(0), insert(1)];
        let master = Running {
            strip: StripRef::Master,
            chain: Arc::new(Chain::create().unwrap().0),
            status: Default::default(),
            stages: (0..2)
                .map(|id| RunningStage {
                    helper_instance: u64::from(id),
                    insert: Some(InsertId(id)),
                    slot: id as usize,
                    key_channels: if id == 1 { 2 } else { 0 },
                    latency: 1,
                    parameters: Default::default(),
                })
                .collect(),
        };
        let make = |project: &Project| {
            mix_plan(
                project,
                std::slice::from_ref(&master),
                &Taps::default(),
                &Feeds::new(),
            )
        };
        let next = |destination: &Project| {
            let mut old = make(&project);
            assert_eq!(old.keys[0].delay, 1);
            Key::feed(
                &mut old.keys,
                &old.buses[0].keys,
                &[vec![0.75], vec![0.]],
                1,
                0.,
            );
            let mut current = make(destination);
            current.adopt(&mut old);
            Key::feed(
                &mut current.keys,
                &current.buses[0].keys,
                &[vec![0.], vec![0.]],
                1,
                0.,
            );
            current.keys[0].block[0][0]
        };
        assert_eq!(next(&project), 0.75);
        let mut other = project.clone();
        Arc::make_mut(&mut other.buses[0]).allocation = Arc::default();
        let mut replacement = project.clone();
        replacement.master.inserts[1] = insert(1);
        assert_eq!((next(&other), next(&replacement)), (0., 0.));
        let fingerprint = |p| plan_inputs(0, p, &[], &Taps::default(), &Feeds::new());
        assert_ne!(fingerprint(&project), fingerprint(&other));
        assert_ne!(fingerprint(&project), fingerprint(&replacement));
    }

    #[test]
    fn high_latency_is_rate_relative_and_an_invalid_notice_retires_the_helper() {
        let Some(mut slot) = sine_slot() else { return };
        slot.latency = 66_560;
        assert!(slot.check_latency(44_100));
        slot.latency = 5 * 96_000;
        assert!(slot.check_latency(96_000));
        let (handle, _ports, _thread) = conductor::spawn(Default::default(), Box::new(|_| true));
        let track = add_test_instrument(&handle, &slot);
        slot.helper()
            .unwrap()
            .notices
            .push_back(Notice::LatencyChanged { samples: u32::MAX });
        slot.apply_notices(
            SlotKey::Instrument { track },
            &handle,
            &handle.view(),
            Instant::now(),
        );
        assert!(!slot.check_latency(96_000));
        assert_eq!(slot.state, SlotState::Failed);
        assert!(slot.helper.is_none());
        assert_eq!(slot.latency, 0);
        assert!(slot.message.unwrap().contains("5 seconds"));
    }

    #[test]
    fn a_failed_or_superseded_editor_returns_to_the_destination_knob() {
        for superseded in [false, true] {
            let Some(mut slot) = sine_slot() else { return };
            let (_chain, fd) = Chain::create().unwrap();
            slot.helper()
                .unwrap()
                .activate(48_000, 128, 0, None, fd.as_fd())
                .unwrap();
            slot.refresh_parameters();
            let (handle, _ports, _thread) =
                conductor::spawn(Default::default(), Box::new(|_| true));
            let track = add_test_instrument(&handle, &slot);
            let key = SlotKey::Instrument { track };
            let wait = Duration::from_secs(3);
            handle.user("Tempo", Command::SetTempo { bpm: 149.0 });
            assert!(handle.undo().recv_timeout(wait).unwrap().is_some());
            let mut view = (*handle.view()).clone();
            view.cursor_status = conductor::CursorStatus::Restoring;
            slot.start_cursor(&view).unwrap();
            slot.apply_parameters(&BTreeMap::new());
            let gain = |slot: &mut Slot| {
                let (Reply::Params { params }, _) = slot.request(Request::GetParams, &[]).unwrap()
                else {
                    panic!("missing gain")
                };
                params.into_iter().find(|p| p.id == 1).unwrap().value
            };
            assert_eq!(gain(&mut slot), 0.5);
            // The editor already changed the running plugin, before the
            // supervisor was allowed to commit that edit on the destination.
            slot.request(
                Request::ApplyEditorParameters {
                    values: vec![(1, 0.75)],
                },
                &[],
            )
            .unwrap();
            assert_eq!(gain(&mut slot), 0.75);
            for edit in [Edit::Begin, Edit::Value(0.75), Edit::End] {
                slot.helper().unwrap().notices.push_back(Notice::ParamEdit {
                    id: 1,
                    edit,
                    at_ns: Some(view.cursor_started_ns),
                });
            }
            slot.apply_notices(key, &handle, &view, Instant::now());
            assert_eq!(slot.pending_edits.edits.len(), 3);
            if superseded {
                assert!(handle.redo().recv_timeout(wait).unwrap().is_some());
                slot.start_cursor(&handle.view()).unwrap();
                slot.apply_parameters(&BTreeMap::new());
            } else {
                slot.pending_edits.failed = true;
                view.cursor_status = conductor::CursorStatus::Failed;
                slot.apply_notices(key, &handle, &view, Instant::now());
            }
            let bank = slot.parameters.clone();
            bank.deliver_inactive(|values| {
                slot.request(Request::ApplyEditorParameters { values }, &[])
                    .map(|_| ())
            })
            .unwrap();
            assert_eq!(gain(&mut slot), 0.5);
            assert!(slot.pending_edits.edits.is_empty());
            handle.set_closing(false).recv_timeout(wait).unwrap();
            assert!(
                key.overrides(&handle.view().session.project)
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(handle.view().redo.is_some(), !superseded);
        }
    }

    #[test]
    fn a_close_during_restore_ends_the_held_gesture_at_its_place_in_the_batch() {
        check_restored_gesture(true);
    }

    #[test]
    fn another_editors_failure_does_not_cancel_a_successfully_restored_gesture() {
        check_restored_gesture(false);
    }

    fn check_restored_gesture(close: bool) {
        let Some(mut slot) = sine_slot() else { return };
        slot.refresh_parameters();
        let (handle, _ports, _thread) = conductor::spawn(Default::default(), Box::new(|_| true));
        let track = add_test_instrument(&handle, &slot);
        let key = SlotKey::Instrument { track };
        let wait = Duration::from_secs(3);
        handle.set_closing(false).recv_timeout(wait).unwrap();
        handle
            .shared()
            .publish_controls(std::iter::once((track, slot.parameters.clone())));
        let mut view = (*handle.view()).clone();
        view.cursor_status = conductor::CursorStatus::Restoring;
        slot.start_cursor(&view).unwrap();
        slot.apply_parameters(&BTreeMap::new());
        slot.editor = true;
        let notice = |edit| Notice::ParamEdit {
            id: 1,
            edit,
            at_ns: Some(view.cursor_started_ns),
        };
        let notices = &mut slot.helper().unwrap().notices;
        notices.extend([notice(Edit::Begin), notice(Edit::Value(0.75))]);
        if close {
            notices.push_back(Notice::EditorClosed);
            notices.extend([notice(Edit::Begin), notice(Edit::Value(0.25))]);
        } else {
            notices.push_back(notice(Edit::End));
        }
        let now = Instant::now();
        slot.apply_notices(key, &handle, &view, now);
        handle.set_closing(false).recv_timeout(wait).unwrap();
        assert_eq!(handle.view().session.project.rev, view.session.project.rev);
        view.cursor_status = if close {
            conductor::CursorStatus::Ready
        } else {
            conductor::CursorStatus::Failed
        };
        slot.apply_notices(key, &handle, &view, now);
        handle.set_closing(false).recv_timeout(wait).unwrap();
        assert_eq!(
            handle.view().session.project.rev,
            view.session.project.rev + 1
        );
        assert_eq!(
            key.overrides(&handle.view().session.project).unwrap()[&1],
            0.75
        );
        if close {
            slot.helper().unwrap().notices.push_back(Notice::ParamEdit {
                id: 1,
                edit: Edit::End,
                at_ns: None,
            });
            slot.apply_notices(key, &handle, &handle.view(), now);
            handle.set_closing(false).recv_timeout(wait).unwrap();
            assert_eq!(
                key.overrides(&handle.view().session.project).unwrap()[&1],
                0.25
            );
        }
    }

    #[test]
    fn a_native_batch_crossing_the_restore_replays_on_the_destination_in_order() {
        let Some(mut slot) = sine_slot() else { return };
        slot.refresh_parameters();
        let state = slot.capture(CaptureMode::Save).unwrap();
        let (handle, _ports, _thread) = conductor::spawn(Default::default(), Box::new(|_| true));
        let track = add_test_instrument(&handle, &slot);
        let key = SlotKey::Instrument { track };
        handle.user("Tempo", Command::SetTempo { bpm: 149.0 });
        let wait = Duration::from_secs(3);
        handle.set_closing(false).recv_timeout(wait).unwrap();
        slot.start_cursor(&handle.view()).unwrap();
        slot.apply_parameters(&BTreeMap::new());
        assert!(handle.undo().recv_timeout(wait).unwrap().is_some());
        let mut destination = (*handle.view()).clone();
        destination.cursor_status = conductor::CursorStatus::Restoring;
        let handoff = destination.cursor_started_ns;
        assert_ne!(handoff, 0);
        let report = |slot: &mut Slot, value, at_ns| {
            for edit in [Edit::Begin, Edit::Value(value), Edit::End] {
                slot.helper()
                    .unwrap()
                    .notices
                    .push_back(Notice::ParamEdit { id: 1, edit, at_ns });
            }
        };
        // One source gesture, one arriving with the flush and an unstamped
        // legacy edit with the replacement reply. A final gesture arrives
        // after loading but before the conductor confirms the move.
        report(&mut slot, 0.125, Some(handoff - 1));
        report(&mut slot, 0.75, Some(handoff));
        slot.start_cursor(&destination).unwrap();
        report(&mut slot, 0.5, None);
        slot.load_state(&state).unwrap();
        slot.apply_parameters(&BTreeMap::new());
        handle
            .shared()
            .publish_controls(std::iter::once((track, slot.parameters.clone())));
        report(&mut slot, 0.375, Some(handoff + 1));
        slot.apply_notices(key, &handle, &destination, Instant::now());
        assert_eq!(slot.pending_edits.edits.len(), 9);
        handle.set_closing(false).recv_timeout(wait).unwrap();
        let rev = destination.session.project.rev;
        assert_eq!(handle.view().session.project.rev, rev);
        assert!(handle.view().redo.is_some());

        destination.cursor_status = conductor::CursorStatus::Ready;
        slot.apply_notices(key, &handle, &destination, Instant::now());
        assert!(slot.pending_edits.edits.is_empty());
        handle.set_closing(false).recv_timeout(wait).unwrap();
        assert_eq!(handle.view().session.project.rev, rev + 3);
        for expected in [0.375, 0.5, 0.75] {
            assert_eq!(
                key.overrides(&handle.view().session.project).unwrap()[&1],
                expected
            );
            assert!(handle.undo().recv_timeout(wait).unwrap().is_some());
        }
    }

    fn check_drained_gesture(drain: EditDrain) {
        use crate::tests::engine_tests::p19::{sine_editor_button, sine_editor_id};
        use km_ipc::handover::{finish_cycle, start_cycle, write_events, write_transport};
        use km_ipc::shm::Transport;

        if std::env::var("KM_XVFB").as_deref() != Ok("1") {
            return;
        }
        let Some(mut slot) = sine_slot() else {
            return;
        };
        let (chain, fd) = Chain::create().unwrap();
        slot.helper()
            .unwrap()
            .activate(48_000, 128, 0, None, fd.as_fd())
            .unwrap();
        slot.refresh_parameters();
        let live_gain = |slot: &mut Slot| {
            let (Reply::Params { params }, _) = slot.request(Request::GetParams, &[]).unwrap()
            else {
                panic!("expected live plugin parameters")
            };
            params.into_iter().find(|p| p.id == 1).unwrap().value
        };
        assert_eq!(live_gain(&mut slot), 0.5);

        let (handle, _ports, _thread) = conductor::spawn(Default::default(), Box::new(|_| true));
        let track = add_test_instrument(&handle, &slot);
        handle
            .shared()
            .publish_controls(std::iter::once((track, slot.parameters.clone())));
        handle.user("Tempo", Command::SetTempo { bpm: 149.0 });
        let wait = Duration::from_secs(5);
        handle.set_closing(false).recv_timeout(wait).unwrap();
        let source = handle.view();
        slot.start_cursor(&source).unwrap();
        slot.apply_parameters(&BTreeMap::new());
        let title = format!("Old-view gain {}", slot.helper().unwrap().pid());
        slot.open_editor(title.clone(), false).unwrap();
        let xid = sine_editor_id(&title);
        let patch = matches!(drain, EditDrain::HeldAcrossPatch)
            .then(|| slot.capture(CaptureMode::Save).unwrap());
        sine_editor_button(&title, 64, true);
        let wait_edit = |slot: &mut Slot, edit| {
            let deadline = Instant::now() + wait;
            while !slot.helper().unwrap().notices.iter().any(|n| {
                matches!(n,
                Notice::ParamEdit { id: 1, edit: actual, at_ns: Some(_) } if *actual == edit)
            }) {
                slot.request(Request::FlushEditorEdits, &[]).unwrap();
                assert!(Instant::now() < deadline, "plugin did not report {edit:?}");
            }
        };
        let undo_tempo = || {
            assert_eq!(
                handle.undo().recv_timeout(wait).unwrap().as_deref(),
                Some("Tempo")
            )
        };
        let held = matches!(drain, EditDrain::Held | EditDrain::HeldAcrossPatch);
        if !held {
            sine_editor_button(&title, 64, false);
            wait_edit(&mut slot, Edit::End);
            // Undo lands after the supervisor sampled the source but before it drains End.
            undo_tempo();
        } else {
            wait_edit(&mut slot, Edit::Value(0.25));
        }
        assert_eq!(live_gain(&mut slot), 0.25);
        if matches!(
            drain,
            EditDrain::RescanBeforeWatch | EditDrain::RescanBeforeCursor
        ) {
            assert_eq!(slot.parameters.current(1), Some(0.5));
            slot.rescan_parameters(true);
            assert_eq!(slot.parameters.current(1), Some(0.25));
            slot.rescan_parameters(true);
        }
        if !matches!(drain, EditDrain::RescanBeforeCursor) {
            slot.apply_notices(
                SlotKey::Instrument { track },
                &handle,
                &source,
                Instant::now(),
            );
        }
        // The rescan reports the temporary knob position; only the original
        // source bank knew the live value before the pointer went down.
        slot.refresh_parameters();
        assert_eq!(slot.parameters.current(1), Some(0.25));
        if held {
            undo_tempo();
        }
        handle.set_closing(false).recv_timeout(wait).unwrap();
        let destination = handle.view();
        let desired = &destination
            .session
            .project
            .track(track)
            .unwrap()
            .instrument
            .as_ref()
            .unwrap()
            .params;
        assert!(desired.is_empty());
        assert!(destination.redo.is_some());
        slot.start_cursor(&destination).unwrap();
        if let Some(patch) = patch {
            assert!(slot.restore_state(&patch).unwrap());
        }
        slot.apply_parameters(desired);

        let run_block = |slot: &mut Slot, cycle| {
            let mut events = Vec::with_capacity(2);
            slot.parameters.drain(&mut events);
            // SAFETY: this test is the only sender and waits for each block to finish.
            unsafe {
                write_transport(
                    &chain,
                    Transport {
                        frames: 128,
                        ..Default::default()
                    },
                );
                write_events(&chain, 0, &events);
            }
            start_cycle(&chain, cycle, 0);
            assert!(finish_cycle(
                &chain,
                cycle,
                Duration::ZERO,
                Some(Instant::now() + wait)
            ));
        };
        run_block(&mut slot, 1);
        assert_eq!(
            live_gain(&mut slot),
            0.5,
            "Undo did not restore the live knob"
        );
        if held {
            assert_eq!(sine_editor_id(&title), xid, "Undo replaced the held editor");
            sine_editor_button(&title, 64, false);
            wait_edit(&mut slot, Edit::End);
            assert_eq!(
                live_gain(&mut slot),
                0.25,
                "release did not write the source gain"
            );
            slot.apply_notices(
                SlotKey::Instrument { track },
                &handle,
                &destination,
                Instant::now(),
            );
            run_block(&mut slot, 2);
            assert_eq!(
                live_gain(&mut slot),
                0.5,
                "retired release changed the destination"
            );
        }
        assert_eq!(
            handle.redo().recv_timeout(wait).unwrap().as_deref(),
            Some("Tempo")
        );
    }

    #[test]
    fn native_rescan_waits_for_the_committed_block_and_keeps_the_live_control() {
        let Some(mut slot) = sine_slot() else {
            return;
        };
        slot.refresh_parameters();
        let desired = BTreeMap::from([(1, 0.75)]);
        slot.apply_parameters(&desired);
        let original = slot.parameters.clone();
        slot.rescan_parameters(true);
        assert!(Arc::ptr_eq(&slot.parameters, &original));

        let mut events = Vec::with_capacity(2);
        original.drain(&mut events);
        assert_eq!((events[0].id, events[0].value), (1, 0.75));
        slot.rescan_parameters(false);
        assert!(Arc::ptr_eq(&slot.parameters, &original));
        original.block_finished();

        // The helper now reports a later native value. Refresh must preserve
        // it, without replaying the previously acknowledged project value.
        let native = [0.375f64.to_le_bytes(), 0.0f64.to_le_bytes()].concat();
        slot.request(Request::SetState, &native).unwrap();
        slot.rescan_parameters(false);
        assert!(!Arc::ptr_eq(&slot.parameters, &original));
        slot.apply_parameters(&desired);
        assert!(slot.parameters.project_applied());
        assert_eq!(slot.parameters.current(1), Some(0.375));
    }

    // Older helpers acknowledge a replacement without reporting parameter values.
    fn load_without_parameter_values(slot: &mut Slot, state: &[u8]) {
        let helper = slot.helper().unwrap();
        let (reply, _) = helper.request(Request::SetState, state).unwrap();
        let received = helper.notices.len();
        assert_eq!(reply, Reply::Ok);
        assert_eq!(slot.accept_replacement(reply, received), Reply::Ok);
    }

    #[test]
    fn a_native_gesture_seen_by_the_legacy_replacement_scan_keeps_the_project_override() {
        use crate::command::{At, Author, Session, Transaction, apply_tx};
        let Some(mut slot) = sine_slot() else {
            return;
        };
        let track = TrackId(0);
        let tx = Transaction {
            author: Author::User,
            label: "Set up instrument".into(),
            at: At::Now,
            cmds: vec![
                Command::AddTrack {
                    name: "Test".into(),
                    role: None,
                },
                Command::SetInstrument {
                    track,
                    plugin: Some(slot.plugin.clone()),
                },
                Command::SetParam {
                    track,
                    plugin: slot.plugin.clone(),
                    id: 1,
                    value: 0.375,
                },
            ],
        };
        let session = apply_tx(Session::default(), &tx, 0).unwrap().session;
        let (handle, _ports, _thread) = conductor::spawn(session, Box::new(|_| true));
        // A previous sound used the same parameter ID at the new gesture's
        // end value. That old bank cannot supply the start of the new edit.
        slot.refresh_parameters();
        assert!(slot.parameters.preview(1, 0.75));
        let state = [0.75f64.to_le_bytes(), 0.0f64.to_le_bytes()].concat();
        load_without_parameter_values(&mut slot, &state);
        // The first parameter read after the acknowledgement already reflects
        // the final value reported by this new gesture.
        let notices = &mut slot.helper.as_mut().unwrap().notices;
        for edit in [Edit::Begin, Edit::Value(0.75), Edit::End] {
            notices.push_back(Notice::ParamEdit {
                id: 1,
                edit,
                at_ns: Some(now_ns()),
            });
        }
        slot.refresh_parameters();
        assert_eq!(slot.parameters.current(1), Some(0.75));
        handle
            .shared()
            .publish_controls(std::iter::once((track, slot.parameters.clone())));
        slot.apply_notices(
            SlotKey::Instrument { track },
            &handle,
            &handle.view(),
            Instant::now(),
        );
        let value = || {
            handle
                .view()
                .session
                .project
                .track(track)
                .unwrap()
                .instrument
                .as_ref()
                .unwrap()
                .params[&1]
        };
        assert!(
            handle
                .undo()
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .is_some()
        );
        assert_eq!(value(), 0.375);
        assert!(
            handle
                .redo()
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .is_some()
        );
        assert_eq!(value(), 0.75);
    }

    #[test]
    fn a_later_buffered_gesture_cannot_supply_an_unknown_start_for_undo() {
        let Some(mut slot) = sine_slot() else { return };
        let (handle, _ports, _thread) = conductor::spawn(Default::default(), Box::new(|_| true));
        let track = add_test_instrument(&handle, &slot);
        handle.user("Tempo", Command::SetTempo { bpm: 149.0 });
        let wait = Duration::from_secs(2);
        handle.set_closing(false).recv_timeout(wait).unwrap();
        let source = handle.view();
        assert_eq!(
            handle.undo().recv_timeout(wait).unwrap().as_deref(),
            Some("Tempo")
        );
        let destination = handle.view();

        for second_ends in [true, false] {
            slot.start_cursor(&source).unwrap();
            let state = [0.75f64.to_le_bytes(), 0.0f64.to_le_bytes()].concat();
            load_without_parameter_values(&mut slot, &state);
            let notices = &mut slot.helper.as_mut().unwrap().notices;
            for edit in [
                Edit::Begin,
                Edit::Value(0.25),
                Edit::End,
                Edit::Begin,
                Edit::Value(0.75),
            ] {
                notices.push_back(Notice::ParamEdit {
                    id: 1,
                    edit,
                    at_ns: Some(now_ns()),
                });
            }
            if second_ends {
                notices.push_back(Notice::ParamEdit {
                    id: 1,
                    edit: Edit::End,
                    at_ns: Some(now_ns()),
                });
            }
            slot.refresh_parameters();
            slot.apply_notices(
                SlotKey::Instrument { track },
                &handle,
                &source,
                Instant::now(),
            );
            slot.start_cursor(&destination).unwrap();
            slot.apply_parameters(&BTreeMap::new());
            // Undo discarded both gestures. The second started at 0.25,
            // but that says nothing about the knob before the first.
            let mut events = Vec::with_capacity(2);
            slot.parameters.drain(&mut events);
            assert!(events.is_empty(), "second gesture ended: {second_ends}");
            assert_eq!(slot.parameters.current(1), Some(0.75));
        }
        assert_eq!(
            handle.redo().recv_timeout(wait).unwrap().as_deref(),
            Some("Tempo")
        );
    }

    #[test]
    fn only_a_successful_sound_replacement_retires_pending_native_edits() {
        let Some(mut slot) = sine_slot() else {
            return;
        };
        let (Reply::Presets { presets }, _) = slot.request(Request::Presets, &[]).unwrap() else {
            panic!("expected presets");
        };
        let quiet = presets.into_iter().find(|p| p.name == "Quiet").unwrap();
        let state = [0.75f64.to_le_bytes(), 0.0f64.to_le_bytes()].concat();
        let invalid = Request::LoadPreset {
            id: "missing".into(),
        };
        for (request, bytes, succeeds, replaces) in [
            (Request::SetState, &[][..], true, false),
            (invalid, &[], false, false),
            (Request::SetState, &state, true, true),
            (Request::LoadPreset { id: quiet.id }, &[], true, true),
        ] {
            let old = Notice::ParamEdit {
                id: 1,
                edit: Edit::Value(0.125),
                at_ns: None,
            };
            let now = Instant::now();
            slot.gestures.edit(1, Edit::Value(0.25), Some(0.5), now);
            let notices = &mut slot.helper.as_mut().unwrap().notices;
            notices.clear();
            notices.extend([Notice::EditorClosed, old.clone(), Notice::StateDirty]);
            let result = slot.request(request, bytes);
            assert_eq!(result.is_ok(), succeeds, "{result:?}");
            let notices = &slot.helper.as_ref().unwrap().notices;
            assert!(notices.contains(&Notice::EditorClosed));
            assert_eq!(notices.contains(&old), !replaces);
            assert_eq!(
                slot.gestures.edit(1, Edit::End, None, now).is_some(),
                !replaces
            );
        }
    }

    #[test]
    fn seeded_and_reused_helpers_retire_the_native_edits_that_preceded_the_seed() {
        let Some(mut slot) = sine_slot() else { return };
        let seed = [0.75f64.to_le_bytes(), 0.0f64.to_le_bytes()].concat();
        for launching in [true, false] {
            let helper = slot.helper.as_mut().unwrap();
            helper.notices.clear();
            helper.notices.extend([
                Notice::ParamEdit {
                    id: 1,
                    edit: Edit::Value(0.25),
                    at_ns: None,
                },
                Notice::StateDirty,
                Notice::EditorClosed,
            ]);
            if launching {
                seed_helper(helper, &seed).unwrap();
            } else {
                slot.load_state(&seed).unwrap();
            }
            assert_eq!(slot.capture(CaptureMode::Boundary).unwrap(), seed);
            let pending = &slot.helper.as_ref().unwrap().notices;
            assert!(pending.contains(&Notice::EditorClosed));
            assert!(
                !pending
                    .iter()
                    .any(|n| matches!(n, Notice::ParamEdit { .. }))
            );
        }
    }

    #[test]
    fn a_completed_load_can_cross_a_tempo_edit_but_not_undo_or_replacement() {
        let (handle, _ports, _thread) = conductor::spawn(Default::default(), Box::new(|_| true));
        let track = TrackId(0);
        let key = SlotKey::Instrument { track };
        let mut slot = Slot::new(StripRef::Track { track }, "sine", "Sine", None);
        let published = || {
            handle
                .set_closing(false)
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            handle.view()
        };
        assert_eq!(add_test_instrument(&handle, &slot), track);
        let source = published();
        slot.instance = Some(source.session.project.instrument(track).unwrap().instance());
        handle.user("Tempo", Command::SetTempo { bpm: 131.0 });
        let edited = published();
        assert!(require_snapshot(&source, &edited).is_err());
        slot.check_sound_destination(key, &source, &edited).unwrap();

        assert_eq!(
            handle
                .undo()
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .as_deref(),
            Some("Tempo")
        );
        let moved = published();
        assert_eq!(
            slot.check_sound_destination(key, &source, &moved),
            Err(SOUND_CURSOR_MOVED.into()),
        );
        handle.user(
            "Remove",
            Command::SetInstrument {
                track,
                plugin: None,
            },
        );
        handle.user(
            "Install",
            Command::SetInstrument {
                track,
                plugin: Some(slot.plugin.clone()),
            },
        );
        assert_eq!(
            slot.check_sound_destination(key, &moved, &published()),
            Err(SOUND_DESTINATION_CHANGED.into()),
        );
    }

    #[test]
    fn ordinary_events_include_one_mib_and_defer_larger_states() {
        let observer = SettledObserver::default();
        let (tx, rx) = unbounded();
        *observer.0.lock().unwrap() = Some(Arc::new(move |event, cursor| {
            assert_eq!(cursor, None);
            tx.send(event).unwrap();
            Ok(())
        }));
        let (handle, _ports, _thread) = conductor::spawn(Default::default(), Box::new(|_| true));
        let view = handle.view();
        let track = TrackId(0);
        let key = SlotKey::Instrument { track };
        let slot = Slot::new(StripRef::Track { track }, "test", "Test", None);
        let changes = AtomicU64::new(0);
        let send = |bytes: &[u8]| {
            observer
                .changed(7, &changes, &view, key, &slot, Sound::Observed(bytes))
                .unwrap();
            rx.recv().unwrap()
        };
        let mut bytes = vec![0x5a; crate::projects::journal::LARGE_STATE_BYTES];
        let ordinary = send(&bytes);
        assert_eq!(ordinary.bytes.as_deref(), Some(bytes.as_slice()));
        assert!(ordinary.deferred.is_none());

        bytes.push(0x5b);
        let large = send(&bytes);
        assert!(large.bytes.is_none());
        assert_eq!(large.deferred.as_deref(), Some(bytes.as_slice()));
        let empty = send(&[]);
        assert_eq!(empty.bytes.as_deref(), Some([].as_slice()));
        assert!(empty.deferred.is_none());
        assert_eq!(large.sequence + 1, empty.sequence);
    }

    mod native_preset_baseline;
}

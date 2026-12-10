//! The supervisor: one helper process per track instrument.
//!
//! It watches the project for instruments, starts a `km-host` for each and
//! hands the engine a new [`MixPlan`] whenever the running chains change.
//! It also looks after the helpers. One that dies, or whose chain stays
//! late for [`STUCK`], is killed and its track goes silent until a reload.
//! A plugin's state is captured after it has been quiet for [`QUIET`] and
//! before its helper goes, and is kept per track and plugin, so a reload,
//! or an undo that brings an instrument back, restores its sound.

use std::collections::{BTreeMap, VecDeque};
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, unbounded};
use km_ipc::client::HelperClient;
use km_ipc::handover::now_ns;
use km_ipc::shm::{Chain, MAX_FRAMES};
use km_ipc::wire::{Notice, ParamInfo, Reply, Request};
use serde::Serialize;

use super::params::{Gestures, Parameters};
use super::registry::{Entry, Registry};
use super::{MixPlan, PlanSender, Strip, StripStatus};
use crate::command::Command;
use crate::conductor::Handle;
use crate::model::{Project, TrackId};

/// A chain late for this long has its helper killed.
pub const STUCK: Duration = Duration::from_millis(500);
/// A plugin's state is captured once it has been quiet this long.
pub const QUIET: Duration = Duration::from_secs(2);
/// How often the supervisor looks at the project and its helpers.
const TICK: Duration = Duration::from_millis(20);
/// Longest a request to a helper may take, loading a big plugin included.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest a helper that is about to go may take to hand over its state.
const LAST_STATE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a removed chain's helper outlives it, so the engine has taken
/// the plan without it before the helper stops answering.
const GRACE: Duration = Duration::from_millis(200);
/// States of removed instruments kept for an undo, at most.
const SHELF: usize = 32;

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

/// What the UI and the API see of one track's instrument.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StripInfo {
    pub track: TrackId,
    pub plugin: String,
    pub name: String,
    pub state: SlotState,
    /// Why it crashed or failed.
    pub message: Option<String>,
    /// The chain is missing its deadlines right now.
    pub late: bool,
    pub editor: bool,
    /// The helper's audio thread got real-time priority.
    pub realtime: bool,
    pub pid: Option<u32>,
}

/// A chain the engine may mix.
pub struct Running {
    pub track: TrackId,
    pub chain: Arc<Chain>,
    pub stages: usize,
    pub status: Arc<StripStatus>,
    pub parameters: Arc<Parameters>,
}

/// The strips the engine mixes: each running chain whose track is still in
/// `project`, in track order with the current stereo mix.
pub fn mix_plan(project: &Project, running: &[Running]) -> Vec<Strip> {
    let any_solo = project.tracks.iter().any(|t| t.mix.solo);
    project
        .tracks
        .iter()
        .filter_map(|track| {
            let r = running.iter().find(|r| r.track == track.id)?;
            Some(Strip {
                track: r.track,
                chain: r.chain.clone(),
                stages: r.stages,
                gains: track.mix.channel_gains(any_solo),
                status: r.status.clone(),
                parameters: r.parameters.clone(),
            })
        })
        .collect()
}

/// What the supervisor needs to start helpers.
pub struct Config {
    pub helper: PathBuf,
    pub sample_rate: u32,
    /// The core the helpers' audio threads share with the engine.
    pub cpu: Option<u16>,
}

enum Ask {
    Editor(TrackId, bool, Sender<Result<(), String>>),
    Reload(TrackId, Sender<Result<(), String>>),
    Params(TrackId, Sender<Result<Vec<ParamInfo>, String>>),
    State(TrackId, Sender<Result<Vec<u8>, String>>),
    SetState(TrackId, Vec<u8>, Sender<Result<(), String>>),
}

/// How everyone else reaches the supervisor.  Its thread ends, and kills
/// every helper, when the last handle is dropped.
#[derive(Clone)]
pub struct Supervisor {
    asks: Sender<Ask>,
    status: Arc<RwLock<Arc<Vec<StripInfo>>>>,
}

impl Supervisor {
    /// Every track instrument, in track order.
    pub fn status(&self) -> Arc<Vec<StripInfo>> {
        self.status
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Open or close the plugin's own window.
    pub fn editor(&self, track: TrackId, open: bool) -> Result<(), String> {
        self.ask(|reply| Ask::Editor(track, open, reply))
    }

    /// Restart a crashed or failed instrument with its last state.
    pub fn reload(&self, track: TrackId) -> Result<(), String> {
        self.ask(|reply| Ask::Reload(track, reply))
    }

    /// The instrument's parameters and their values.
    pub fn params(&self, track: TrackId) -> Result<Vec<ParamInfo>, String> {
        self.ask(|reply| Ask::Params(track, reply))
    }

    /// The instrument's state as the plugin saves it.
    pub fn state(&self, track: TrackId) -> Result<Vec<u8>, String> {
        self.ask(|reply| Ask::State(track, reply))
    }

    /// Load a state from [`state`](Self::state) into the instrument.
    pub fn set_state(&self, track: TrackId, state: Vec<u8>) -> Result<(), String> {
        self.ask(|reply| Ask::SetState(track, state, reply))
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

/// Start the supervisor.
pub fn spawn(
    config: Config,
    conductor: Handle,
    registry: Registry,
    plans: PlanSender,
) -> (Supervisor, JoinHandle<()>) {
    let (asks, inbox) = unbounded();
    let status = Arc::new(RwLock::new(Arc::new(Vec::new())));
    let state = State {
        config,
        conductor,
        registry,
        plans,
        slots: BTreeMap::new(),
        leaving: Vec::new(),
        shelf: VecDeque::new(),
        sent: Vec::new(),
        status: status.clone(),
    };
    let thread = std::thread::Builder::new()
        .name("supervisor".into())
        .spawn(move || state.run(inbox))
        .expect("failed to spawn the supervisor thread");
    (Supervisor { asks, status }, thread)
}

struct Slot {
    plugin: String,
    name: String,
    state: SlotState,
    message: Option<String>,
    helper: Option<HelperClient>,
    /// Set while the instrument runs.
    chain: Option<Arc<Chain>>,
    status: Arc<StripStatus>,
    editor: bool,
    realtime: bool,
    /// The plugin's last captured state.
    saved: Option<Vec<u8>>,
    /// When the plugin last reported a change not captured yet.
    dirty_since: Option<Instant>,
    parameters: Arc<Parameters>,
    applied: BTreeMap<u32, f64>,
    gestures: Gestures,
}

impl Slot {
    fn new(plugin: &str, name: &str) -> Slot {
        Slot {
            plugin: plugin.into(),
            name: name.into(),
            state: SlotState::Loading,
            message: None,
            helper: None,
            chain: None,
            status: Arc::default(),
            editor: false,
            realtime: false,
            saved: None,
            dirty_since: None,
            parameters: Arc::default(),
            applied: BTreeMap::new(),
            gestures: Gestures::default(),
        }
    }

    /// Stop the helper; the track goes silent.
    fn down(&mut self, state: SlotState, why: &str) {
        log::warn!("engine: {}: {why}", self.name);
        self.state = state;
        self.message = Some(why.into());
        self.helper = None;
        self.chain = None;
        self.editor = false;
        self.gestures = Gestures::default();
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
        let result = self.helper()?.request(request, blob);
        result.map_err(|e| {
            if e.kind() == std::io::ErrorKind::Other {
                // `Reply::Err` from the plugin: the helper is fine.
                e.to_string()
            } else {
                self.down(SlotState::Crashed, "stopped answering");
                format!("{} stopped answering: {e}", self.name)
            }
        })
    }

    fn refresh_parameters(&mut self) {
        match self.request(Request::GetParams, &[]) {
            Ok((Reply::Params { params }, _)) => {
                self.parameters = Arc::new(Parameters::new(self.plugin.clone(), params));
            }
            other => log::warn!("{}: could not read its parameters: {other:?}", self.name),
        }
    }

    fn apply_parameters(&mut self, desired: &BTreeMap<u32, f64>) {
        if desired == &self.applied {
            return;
        }
        for (&id, &value) in desired {
            if self.applied.get(&id) != Some(&value) {
                self.parameters.preview(id, value);
            }
        }
        for id in self.applied.keys().filter(|id| !desired.contains_key(id)) {
            if let Some(p) = self.parameters.get(*id) {
                self.parameters.preview(*id, p.value);
            }
        }
        self.applied.clone_from(desired);
    }

    fn capture(&mut self) -> Result<Vec<u8>, String> {
        let (_, state) = self.request(Request::GetState, &[])?;
        self.saved = Some(state.clone());
        self.dirty_since = None;
        Ok(state)
    }
}

struct State {
    config: Config,
    conductor: Handle,
    registry: Registry,
    plans: PlanSender,
    slots: BTreeMap<TrackId, Slot>,
    /// Helpers of removed instruments, until [`GRACE`] has passed.
    leaving: Vec<(Instant, HelperClient)>,
    /// States of removed instruments, oldest first.
    shelf: VecDeque<(TrackId, String, Vec<u8>)>,
    /// The chains of the last plan the engine was sent.
    sent: Vec<(TrackId, usize, [f32; 2], usize)>,
    status: Arc<RwLock<Arc<Vec<StripInfo>>>>,
}

impl State {
    fn run(mut self, inbox: Receiver<Ask>) {
        loop {
            match inbox.recv_timeout(TICK) {
                Ok(ask) => self.answer(ask),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            let view = self.conductor.view();
            let project = &view.session.project;
            self.reconcile(project);
            self.watch();
            self.send_plan(project);
            self.publish();
            while self.plans.retired.pop().is_ok() {}
            self.leaving.retain(|(since, _)| since.elapsed() < GRACE);
        }
    }

    /// Start and stop helpers until each track has the instrument the
    /// project names.
    fn reconcile(&mut self, project: &Project) {
        let wanted: BTreeMap<TrackId, &str> = project
            .tracks
            .iter()
            .filter_map(|t| Some((t.id, t.instrument.as_ref()?.plugin.as_str())))
            .collect();
        let gone: Vec<TrackId> = self
            .slots
            .iter()
            .filter(|(track, slot)| wanted.get(track) != Some(&slot.plugin.as_str()))
            .map(|(track, _)| *track)
            .collect();
        for track in gone {
            self.remove(track);
        }
        for (track, plugin) in wanted {
            if !self.slots.contains_key(&track) {
                self.start(track, plugin);
            }
        }
    }

    fn remove(&mut self, track: TrackId) {
        let Some(mut slot) = self.slots.remove(&track) else {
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
            self.shelf.push_back((track, slot.plugin.clone(), state));
            if self.shelf.len() > SHELF {
                self.shelf.pop_front();
            }
        }
        if let Some(helper) = slot.helper.take() {
            self.leaving.push((Instant::now(), helper));
        }
        log::info!("engine: removed {} from track {}", slot.name, track.0);
    }

    fn start(&mut self, track: TrackId, plugin: &str) {
        let entry = self.registry.get(plugin);
        let name = entry.as_ref().map_or(plugin, |e| e.desc.name.as_str());
        let mut slot = Slot::new(plugin, name);
        let shelved = self
            .shelf
            .iter()
            .rposition(|(t, p, _)| *t == track && p == plugin);
        slot.saved = shelved
            .and_then(|i| self.shelf.remove(i))
            .map(|(_, _, state)| state);
        self.slots.insert(track, slot);
        self.publish();
        self.launch(track);
    }

    /// Start the slot's helper, with its saved state if it has one.
    fn launch(&mut self, track: TrackId) {
        let Some(slot) = self.slots.get_mut(&track) else {
            return;
        };
        let result = match self.registry.get(&slot.plugin) {
            Some(entry) => start_helper(&self.config, &entry, slot.saved.as_deref()),
            None => Err(format!("no plugin {} on this machine", slot.plugin)),
        };
        match result {
            Ok((helper, chain, realtime)) => {
                log::info!(
                    "engine: {} runs for track {}{}",
                    slot.name,
                    track.0,
                    if realtime {
                        ""
                    } else {
                        " (without real-time priority)"
                    }
                );
                slot.state = SlotState::Running;
                slot.message = None;
                slot.helper = Some(helper);
                slot.chain = Some(Arc::new(chain));
                slot.status = Arc::default();
                slot.realtime = realtime;
                slot.applied.clear();
                slot.refresh_parameters();
            }
            Err(why) => slot.down(SlotState::Failed, &why),
        }
    }

    /// Notice helpers that died or hang, take their notices and capture
    /// states that settled.
    fn watch(&mut self) {
        for (&track, slot) in &mut self.slots {
            let Some(helper) = slot
                .helper
                .as_mut()
                .filter(|_| slot.state == SlotState::Running)
            else {
                continue;
            };
            if helper.exited() {
                slot.down(SlotState::Crashed, "crashed");
                continue;
            }
            let late_since = slot.status.late_since.load(Ordering::Relaxed);
            if late_since != 0 && now_ns().saturating_sub(late_since) > STUCK.as_nanos() as u64 {
                slot.down(SlotState::Crashed, "stopped responding and was stopped");
                continue;
            }
            // A dead helper's socket can close before it can be reaped.
            if helper.poll_notices().is_err() {
                slot.down(SlotState::Crashed, "crashed");
                continue;
            }
            let now = Instant::now();
            let mut closed = false;
            let mut refresh = false;
            let mut completed = Vec::new();
            for notice in std::mem::take(&mut helper.notices) {
                match notice {
                    Notice::EditorClosed => {
                        slot.editor = false;
                        closed = true;
                    }
                    Notice::StateDirty => slot.dirty_since = Some(now),
                    Notice::ParamsChanged => {
                        refresh = true;
                        slot.dirty_since = Some(now);
                    }
                    Notice::ParamEdit { id, edit } => {
                        slot.dirty_since = Some(now);
                        if let Some(before) = slot.parameters.current(id)
                            && let Some(done) = slot.gestures.edit(id, edit, before, now)
                        {
                            completed.push(done);
                        }
                    }
                    Notice::LatencyChanged { .. } | Notice::EditorResized { .. } => {}
                }
            }
            slot.gestures.finish(now, closed, &mut completed);
            for (id, before, value) in completed {
                if let Some(p) = slot.parameters.get(id)
                    && (p.min..=p.max).contains(&value)
                    && before != value
                {
                    self.conductor.user_edit(
                        &format!("Set {}", p.name),
                        Command::SetParam {
                            track,
                            plugin: slot.plugin.clone(),
                            id,
                            value,
                        },
                        Some(before),
                    );
                }
            }
            if refresh {
                slot.refresh_parameters();
            }
            if slot
                .dirty_since
                .is_some_and(|since| since.elapsed() >= QUIET)
            {
                let _ = slot.capture();
            }
        }
    }

    /// Send the engine the running chains, if they changed.
    fn send_plan(&mut self, project: &Project) {
        for t in &project.tracks {
            if let Some(instrument) = &t.instrument
                && let Some(slot) = self.slots.get_mut(&t.id)
                && slot.plugin == instrument.plugin
                && slot.state == SlotState::Running
            {
                slot.apply_parameters(&instrument.params);
            }
        }
        let running: Vec<Running> = self
            .slots
            .iter()
            .filter_map(|(track, slot)| {
                Some(Running {
                    track: *track,
                    chain: slot.chain.clone()?,
                    stages: 1,
                    status: slot.status.clone(),
                    parameters: slot.parameters.clone(),
                })
            })
            .collect();
        let strips = mix_plan(project, &running);
        let sent: Vec<_> = strips
            .iter()
            .map(|s| {
                (
                    s.track,
                    Arc::as_ptr(&s.chain) as usize,
                    s.gains,
                    Arc::as_ptr(&s.parameters) as usize,
                )
            })
            .collect();
        // A full ring: the engine is not running; try again next time.
        if sent != self.sent && self.plans.plans.slots() > 0 {
            self.conductor
                .shared()
                .publish_controls(strips.iter().map(|s| (s.track, s.parameters.clone())));
            if self.plans.plans.push(Box::new(MixPlan { strips })).is_ok() {
                self.sent = sent;
            }
        }
    }

    fn publish(&self) {
        let info: Vec<StripInfo> = self
            .slots
            .iter()
            .map(|(track, slot)| StripInfo {
                track: *track,
                plugin: slot.plugin.clone(),
                name: slot.name.clone(),
                state: slot.state,
                message: slot.message.clone(),
                late: slot.status.late_since.load(Ordering::Relaxed) != 0,
                editor: slot.editor,
                realtime: slot.realtime,
                pid: slot.helper.as_ref().map(HelperClient::pid),
            })
            .collect();
        let mut status = self.status.write().unwrap_or_else(|e| e.into_inner());
        if **status != info {
            *status = Arc::new(info);
        }
    }

    fn answer(&mut self, ask: Ask) {
        let not_found = |track: TrackId| format!("track {} has no instrument", track.0);
        let send: Box<dyn FnOnce()> = match ask {
            Ask::Editor(track, open, reply) => {
                let title = self.title(track);
                let result = match self.slots.get_mut(&track) {
                    None => Err(not_found(track)),
                    Some(slot) if !open => slot
                        .request(Request::CloseEditor, &[])
                        .map(|_| slot.editor = false),
                    Some(slot) => match slot.request(Request::OpenEditor { title }, &[]) {
                        Ok((Reply::EditorOpened { .. }, _)) => {
                            slot.editor = true;
                            Ok(())
                        }
                        Ok((other, _)) => Err(format!("unexpected reply: {other:?}")),
                        Err(e) => Err(e),
                    },
                };
                Box::new(move || drop(reply.send(result)))
            }
            Ask::Reload(track, reply) => {
                let result = match self.slots.get(&track).map(|s| s.state) {
                    None => Err(not_found(track)),
                    Some(SlotState::Running | SlotState::Loading) => Ok(()),
                    Some(SlotState::Crashed | SlotState::Failed) => {
                        self.launch(track);
                        match &self.slots[&track] {
                            slot if slot.state == SlotState::Running => Ok(()),
                            slot => Err(slot.message.clone().unwrap_or_default()),
                        }
                    }
                };
                Box::new(move || drop(reply.send(result)))
            }
            Ask::Params(track, reply) => {
                let result = match self.slots.get_mut(&track) {
                    None => Err(not_found(track)),
                    Some(slot) => match slot.request(Request::GetParams, &[]) {
                        Ok((Reply::Params { params }, _)) => Ok(params),
                        Ok((other, _)) => Err(format!("unexpected reply: {other:?}")),
                        Err(e) => Err(e),
                    },
                };
                Box::new(move || drop(reply.send(result)))
            }
            Ask::State(track, reply) => {
                let result = match self.slots.get_mut(&track) {
                    None => Err(not_found(track)),
                    Some(slot) if slot.state == SlotState::Running => slot.capture(),
                    Some(slot) => slot
                        .saved
                        .clone()
                        .ok_or_else(|| format!("{} has no state", slot.name)),
                };
                Box::new(move || drop(reply.send(result)))
            }
            Ask::SetState(track, state, reply) => {
                let result = match self.slots.get_mut(&track) {
                    None => Err(not_found(track)),
                    Some(slot) => slot.request(Request::SetState, &state).map(|_| {
                        slot.saved = Some(state);
                        slot.dirty_since = None;
                        slot.refresh_parameters();
                    }),
                };
                Box::new(move || drop(reply.send(result)))
            }
        };
        // The engine's plan and the status show what the answer did before
        // the asker hears it.
        let view = self.conductor.view();
        self.send_plan(&view.session.project);
        self.publish();
        send();
    }

    /// The plugin window's title: track and plugin.
    fn title(&self, track: TrackId) -> String {
        let view = self.conductor.view();
        let track_name = view
            .session
            .project
            .tracks
            .iter()
            .find(|t| t.id == track)
            .map_or_else(|| format!("Track {}", track.0), |t| t.name.clone());
        let plugin = self.slots.get(&track).map_or("", |s| s.name.as_str());
        format!("{track_name}: {plugin}")
    }
}

/// Start a helper for `entry`, restore `state` if given, and activate it
/// on a fresh chain.
fn start_helper(
    config: &Config,
    entry: &Entry,
    state: Option<&[u8]>,
) -> Result<(HelperClient, Chain, bool), String> {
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
        Ok((Reply::Loaded(_), _)) => {}
        Ok((other, _)) => return Err(format!("unexpected reply to Load: {other:?}")),
        Err(e) => return Err(format!("{name} did not load: {e}")),
    }
    if let Some(state) = state
        && let Err(e) = helper.request(Request::SetState, state)
    {
        log::warn!("engine: {name} did not take its last state: {e}");
    }
    let (chain, fd) = Chain::create().map_err(|e| format!("cannot create a chain: {e}"))?;
    let sample_rate = config.sample_rate;
    match helper.activate(sample_rate, MAX_FRAMES as u32, 0, config.cpu, fd.as_fd()) {
        Ok(Reply::Activated { realtime, .. }) => Ok((helper, chain, realtime)),
        Ok(other) => Err(format!("unexpected reply to Activate: {other:?}")),
        Err(e) => Err(format!("{name} did not start: {e}")),
    }
}

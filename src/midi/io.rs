//! The MIDI thread.  It schedules the clock's timed track events on the ALSA
//! queue for each track's port and channel, and runs the MIDI routes: what
//! arrives from a route's source goes through its rules to its destination
//! at once, whether or not the song plays.  Ports that come and go are
//! followed by name.

mod routing_log;
pub use routing_log::HeldNote;
mod track_controls;
mod worker;

#[cfg(test)]
pub(crate) use worker::spawn_with_ports;
pub use worker::{spawn, spawn_with_input};

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, TryRecvError};
use rtrb::Producer;

use super::clock_sync::{Follower, Sender as ClockSender};
use super::device_monitor::PortProfile;
use super::monitor::{Dir, Flow, NamedTap, PortNames, TRACK_CLIENT, Tap};
use super::record::Pass;
use super::router::{End, Key, LearnTarget, PortInfo, RouterStatus, Table, VirtualPort};
use super::rules::Held;
use super::seq::{Addr, Client, Message};
use super::studio::Studio;
use crate::command::Refusal;
use crate::conductor::{ClockSource, Done, Handle, Shared, View};
use crate::model::ParamTarget;
use crate::model::routing::{Binding, Endpoint, Kind, Match, Msg, Range, Route};
use crate::model::{Project, TrackId};
use crate::sequencer::render::{EventKind, OutEvent};

/// How often an unknown port name may trigger a new scan of the ports.
const RESCAN: Duration = Duration::from_secs(1);

/// A port others can send to: its "client:port" name and address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Port {
    pub name: String,
    pub addr: Addr,
}

/// Every sequencer port that takes MIDI from other clients, except
/// `skip_client`'s own.
pub fn scan(skip_client: Option<i32>) -> Result<Vec<Port>, String> {
    let ports = scan_ports(skip_client)?.into_iter().filter(|p| p.output);
    let ports = ports.map(|p| Port {
        addr: p.addr(),
        name: p.name,
    });
    Ok(ports.collect())
}

/// Every other program's sequencer port that sends or takes MIDI, except
/// `skip_client`'s and the system's own.
pub fn scan_ports(skip_client: Option<i32>) -> Result<Vec<PortInfo>, String> {
    use alsa::seq::{ClientIter, PortCap, PortIter, Seq};
    let seq = Seq::open(None, None, false).map_err(|e| e.to_string())?;
    let mut ports = Vec::new();
    for client in ClientIter::new(&seq) {
        let id = client.get_client();
        if id == 0 || Some(id) == skip_client {
            continue;
        }
        let client_name = client.get_name().unwrap_or_default().to_string();
        for port in PortIter::new(&seq, id) {
            let caps = port.get_capability();
            if caps.contains(PortCap::NO_EXPORT) {
                continue;
            }
            let input = caps.contains(PortCap::READ | PortCap::SUBS_READ);
            let output = caps.contains(PortCap::WRITE | PortCap::SUBS_WRITE);
            if input || output {
                let addr = Addr {
                    client: id,
                    port: port.get_port(),
                };
                let name = port.get_name().unwrap_or_default();
                ports.push(PortInfo::new(&client_name, name, addr, input, output));
            }
        }
    }
    Ok(ports)
}

/// The address `name` stands for among `ports`: "client:port" exactly,
/// a client name alone (its first port), or numbers like "14:0".
pub fn find_port(ports: &[Port], name: &str) -> Option<Addr> {
    if let Some((c, p)) = name.split_once(':')
        && let (Ok(client), Ok(port)) = (c.trim().parse(), p.trim().parse())
    {
        return Some(Addr { client, port });
    }
    let exact = ports.iter().find(|p| p.name.eq_ignore_ascii_case(name));
    let by_client = || {
        ports.iter().find(|p| {
            p.name
                .split_once(':')
                .is_some_and(|(client, _)| client.eq_ignore_ascii_case(name))
        })
    };
    exact.or_else(by_client).map(|p| p.addr)
}

/// Where an event goes and as what.  A note-on goes to the track's current
/// destination (if any) and is remembered; its note-off follows it there
/// even if the track's output changed meanwhile.
pub fn route(
    sounding: &mut HashMap<(TrackId, u8), (Addr, u8)>,
    track: TrackId,
    kind: EventKind,
    dest: Option<(Addr, u8)>,
) -> Option<(Addr, Message)> {
    match kind {
        EventKind::NoteOn { pitch, vel } => {
            let (addr, channel) = dest?;
            sounding.insert((track, pitch), (addr, channel));
            Some((
                addr,
                Message::NoteOn {
                    channel,
                    pitch,
                    vel,
                },
            ))
        }
        EventKind::NoteOff { pitch } => {
            let (addr, channel) = sounding.remove(&(track, pitch))?;
            Some((addr, Message::NoteOff { channel, pitch }))
        }
        _ => None,
    }
}

/// A track's expressive MIDI uses its current output and channel. Notes keep
/// their original release destination through `route`.
pub(crate) fn track_output(
    sounding: &mut Sounding,
    track: TrackId,
    kind: EventKind,
    dest: Option<(Addr, u8)>,
) -> Option<(Addr, Msg)> {
    match kind {
        EventKind::Expression(expression) => {
            let (addr, channel) = dest?;
            Some((addr, expression.message().on_channel(channel)))
        }
        _ => route(sounding, track, kind, dest).map(|(addr, note)| (addr, note.into())),
    }
}

/// Feed the same live ring for the armed input and explicit track routes.
pub(crate) fn queue_live(
    ring: &mut Producer<(u64, OutEvent)>,
    epoch: u64,
    track: TrackId,
    kind: EventKind,
) -> bool {
    let event = OutEvent {
        frame: 0,
        track,
        kind,
    };
    crate::clock::has_midi_room(ring, kind) && ring.push((epoch, event)).is_ok()
}

/// The real instant of queue time `time`, given one moment read on both
/// clocks.
pub fn arrival(origin: (Instant, Duration), time: Duration) -> Instant {
    let (instant, queue) = origin;
    match time.checked_sub(queue) {
        Some(later) => instant + later,
        None => instant.checked_sub(queue - time).unwrap_or(instant),
    }
}

/// The queue time of real instant `due`, given one moment read on both
/// clocks.  Instants before the queue started map to its start.
pub fn queue_time(origin: (Instant, Duration), due: Instant) -> Duration {
    let (instant, queue) = origin;
    match due.checked_duration_since(instant) {
        Some(later) => queue + later,
        None => queue.saturating_sub(instant - due),
    }
}

struct Output {
    out: Client,
    origin: (Instant, Duration),
    ports: Vec<Port>,
    scanned: Option<Instant>,
}

/// Track notes sounding on ports: where each went, and on which channel.
type Sounding = HashMap<(TrackId, u8), (Addr, u8)>;

/// Release the old hardware destinations before a newer project's first note.
/// A delayed release from that old project has already been sent.
pub(crate) fn track_notes_in(
    epoch: &mut u64,
    sounding: &mut Sounding,
    event_epoch: u64,
    mut release: impl FnMut(Addr, Msg),
) -> bool {
    if event_epoch > *epoch {
        for ((_, key), (addr, channel)) in sounding.drain() {
            release(
                addr,
                Msg::NoteOff {
                    channel,
                    key,
                    velocity: 0,
                },
            );
        }
        *epoch = event_epoch;
    }
    event_epoch == *epoch
}

impl Output {
    fn destination(&mut self, project: &Project, track: TrackId) -> Option<(Addr, u8)> {
        let midi = project
            .track(track)
            .filter(|t| t.frozen.is_none())?
            .midi_out
            .as_ref()?;
        Some((self.resolve(&midi.port)?, midi.channel))
    }

    fn send_at(&self, routing: &mut Routing, due: Instant, addr: Addr, msg: Msg) -> bool {
        let at = queue_time(self.origin, due);
        match self.out.send_at(addr, at, msg) {
            Ok(()) => {
                routing.tap(due, Dir::Out, addr, msg);
                true
            }
            Err(e) => {
                log::warn!("MIDI: {e}");
                false
            }
        }
    }

    fn resolve(&mut self, name: &str) -> Option<Addr> {
        if let Some(addr) = find_port(&self.ports, name) {
            return Some(addr);
        }
        if self.scanned.is_some_and(|at| at.elapsed() < RESCAN) {
            return None;
        }
        self.scanned = Some(Instant::now());
        match scan(Some(self.out.addr().client)) {
            Ok(ports) => self.ports = ports,
            Err(e) => log::warn!("MIDI: cannot list ports: {e}"),
        }
        let found = find_port(&self.ports, name);
        if found.is_none() {
            log::warn!("MIDI: no port \"{name}\"");
        }
        found
    }
}

/// What others ask of the MIDI thread.
#[derive(Clone, Debug, PartialEq)]
pub enum MidiRequest {
    /// End one press still owned by the MIDI thread.
    Release(Arc<HeldNote>),
    Device {
        port: PortInfo,
        param: super::device::ParameterSend,
    },
    /// Send these to `to` now.
    Send { to: Endpoint, msgs: Vec<Msg> },
    /// Play `msg` on the track with this allocation (`Track::allocation`) while
    /// project `epoch` is open; never on a track that has taken its place.
    Audition {
        epoch: u64,
        track: Arc<()>,
        msg: Msg,
    },
    /// Take these as if they had just arrived from `from`: through its
    /// routes.
    /// `at`: when they arrived (default now), for recording.
    Arrive {
        from: Endpoint,
        msgs: Vec<Msg>,
        at: Option<Instant>,
    },
    /// Silence: end every note routes and tracks hold, then all sound off,
    /// all notes off and sustain off on every channel of every port in use.
    Panic,
    /// Bind the next controller (or pressure, or bend) to arrive to this
    /// parameter of the track's instrument or insert; `None` stops waiting.
    Learn {
        epoch: u64,
        target: Option<LearnTarget>,
    },
}

/// A binding as the MIDI thread rides it.
struct Riding {
    from: End,
    when: Match,
    track: TrackId,
    target: ParamTarget,
    /// The instrument's plugin, whose parameter bank it rides.
    plugin: Option<String>,
}

/// The routes as the MIDI thread runs them.
struct Routing {
    clock_in: Option<Addr>,
    clock_out: Option<Addr>,
    follower: Follower,
    clock_sender: ClockSender,
    /// Everything that comes in or goes out, for the monitor.
    taps: Producer<NamedTap>,
    notes: BTreeMap<(Dir, Addr, u8, u8), Arc<HeldNote>>,
    names: Arc<PortNames>,
    /// Live track events, to the renderer.
    live: Option<Producer<(u64, OutEvent)>>,
    shared: Arc<Shared>,
    handle: Handle,
    /// The project's bindings, resolved, and the parameter waiting for one.
    riding: Vec<Riding>,
    bindings: Vec<Binding>,
    learning: Option<(u64, LearnTarget)>,
    /// What is being recorded, and where the song was last heard.
    epoch: u64,
    take: Option<Pass>,
    take_end: f64,
    takes: u32,
    landing: Vec<Receiver<Result<Done, Refusal>>>,
    next_preview: Instant,
    preview_dirty: bool,
    table: Table,
    armed: Option<TrackId>,
    arming: crate::model::Arming,
    held: BTreeMap<Key, Held>,
    /// Routes merge on a track. Remember only bends accepted by its live queue.
    bent: BTreeSet<TrackId>,
    /// Device profile attached to each currently present port.
    profiles: BTreeMap<Addr, Arc<PortProfile>>,
    /// The ports our input port takes MIDI from.
    subscribed: BTreeSet<Addr>,
    /// Our virtual ports, by name.
    virtuals: BTreeMap<String, i32>,
    /// Other programs' ports at the last scan.
    ports: Vec<PortInfo>,
    /// What the table was made from.
    studio: Option<Arc<Studio>>,
    project: Vec<Route>,
    /// The project's tracks, which routes can end at.
    tracks: Vec<(TrackId, String)>,
    cursor: u64,
    /// Ports came or went since the last scan.
    rescan: bool,
}

impl Drop for Routing {
    /// A take this thread will never finish must not hold off an open.
    fn drop(&mut self) {
        self.shared.recording.show(None, 0);
        self.shared.take_pending.store(false, Ordering::Release);
    }
}

impl Routing {
    fn new(taps: Producer<NamedTap>, handle: Handle) -> Routing {
        let shared = handle.shared().clone();
        let view = handle.view();
        Routing {
            epoch: view.epoch(),
            clock_in: None,
            clock_out: None,
            follower: Follower::default(),
            clock_sender: ClockSender::default(),
            taps,
            notes: BTreeMap::new(),
            names: Arc::default(),
            live: shared.take_live_in(),
            shared,
            handle,
            riding: Vec::new(),
            bindings: Vec::new(),
            learning: None,
            take: None,
            take_end: 0.0,
            takes: 0,
            landing: Vec::new(),
            next_preview: Instant::now(),
            preview_dirty: false,
            table: Table::default(),
            armed: None,
            arming: Default::default(),
            held: BTreeMap::new(),
            bent: BTreeSet::new(),
            subscribed: BTreeSet::new(),
            profiles: BTreeMap::new(),
            virtuals: BTreeMap::new(),
            ports: Vec::new(),
            studio: None,
            project: Vec::new(),
            tracks: Vec::new(),
            cursor: view.cursor_revision,
            rescan: true,
        }
    }

    /// Identify the endpoint on the MIDI thread, before the next scan.
    fn observe(&mut self, tap: Tap, flow: Flow) {
        let addr = Addr {
            client: tap.client,
            port: tap.port,
        };
        self.observe_on(tap, flow, addr);
    }

    fn observe_on(&mut self, tap: Tap, flow: Flow, endpoint: Addr) {
        let press = self.observe_note(&tap, &flow, endpoint);
        let mut named = tap.named(&self.names);
        named.press = press;
        named.flow = flow;
        let _ = self.taps.push(named);
    }

    fn tap(&mut self, at: Instant, dir: Dir, addr: Addr, msg: Msg) {
        self.observe(self.midi_tap(at, dir, addr, msg), Flow::Direct);
    }

    /// Direct incoming notes to the current project and armed track.
    fn current_project(&mut self, output: &Output, handle: &Handle) -> Arc<View> {
        let view = handle.view();
        if self.epoch != view.epoch()
            || self.cursor != view.cursor_revision
            || self.armed != view.session.perf.record
            || self.arming != view.session.perf.arming
        {
            self.update(output, handle, &view, false);
        }
        // Transport and track allocation can change between inputs without
        // changing either the project epoch or the armed track number.
        self.follow_recording(&view);
        view
    }

    /// Follow changed routes or ports: end the notes of routes that moved
    /// or stopped, then create and remove virtual ports and subscribe to
    /// the sources the running routes need.
    fn update(&mut self, output: &Output, handle: &Handle, view: &View, ports_changed: bool) {
        let client = &output.out;
        let shared = handle.shared();
        let project_changed = self.epoch != view.epoch();
        if project_changed {
            self.follower.project_opened();
            self.take = None;
            self.shared.recording.show(None, 0);
            self.takes = 0;
            self.take_end = 0.0;
        }
        let project = &view.session.project;
        let expired = self
            .learning
            .as_ref()
            .is_some_and(|(epoch, target)| *epoch != view.epoch() || !target.matches(project));
        if expired {
            self.learning = None;
        }
        let whole = project;
        let project = &project.routes[..];
        let studio = shared.studio();
        let same_studio = self
            .studio
            .as_ref()
            .is_some_and(|s| Arc::ptr_eq(s, &studio));
        let rebind = self.bindings != whole.bindings;
        self.cursor = view.cursor_revision;
        if !ports_changed
            && !project_changed
            && !expired
            && !rebind
            && same_studio
            && self.project == project
            && self.armed == view.session.perf.record
            && self.arming == view.session.perf.arming
            && self
                .tracks
                .iter()
                .map(|(id, name)| (*id, name))
                .eq(whole.midi_tracks().map(|t| (t.id, &t.name)))
        {
            return;
        }
        self.armed = view.session.perf.record;
        self.arming.clone_from(&view.session.perf.arming);
        let tracks: Vec<_> = whole.midi_tracks().map(|t| t.id).collect();
        let next = Table::compile_inputs(
            &studio.routes,
            project,
            &self.ports,
            &tracks,
            self.armed,
            &self.arming,
        );
        self.release_inputs(client, &next, project_changed);
        // Cleanup above belongs to the project that received the presses.
        if project_changed {
            self.bent.clear();
            self.notes.clear();
        }
        self.epoch = view.epoch();
        for name in &next.virtuals {
            if !self.virtuals.contains_key(name) {
                match client.create_port(name) {
                    Ok(port) => {
                        self.virtuals.insert(name.clone(), port);
                    }
                    Err(e) => log::warn!("MIDI: no virtual port \"{name}\": {e}"),
                }
            }
        }
        self.virtuals.retain(|name, port| {
            let keep = next.virtuals.contains(name);
            if !keep && let Err(e) = client.delete_port(*port) {
                log::warn!("MIDI: {e}");
            }
            keep
        });
        self.riding = whole
            .bindings
            .iter()
            .filter_map(|b| {
                Some(Riding {
                    from: self.resolve(&b.from, true)?,
                    when: b.when.clone(),
                    track: b.track,
                    target: b.target,
                    plugin: whole
                        .track(b.track)
                        .and_then(|t| t.instrument.as_ref())
                        .map(|i| i.plugin.clone()),
                })
            })
            .collect();
        self.bindings = whole.bindings.clone();
        let clock_in = studio
            .clock
            .input
            .as_ref()
            .and_then(|name| super::router::find(self.ports.iter().filter(|p| p.input), name));
        let clock_out = studio
            .clock
            .output
            .as_ref()
            .and_then(|name| super::router::find(self.ports.iter().filter(|p| p.output), name))
            .filter(|addr| Some(*addr) != clock_in);
        if self.clock_in != clock_in {
            handle.clock_lost(ClockSource::Midi);
            self.follower = Follower::default();
            self.clock_in = clock_in;
        }
        if self.clock_out != clock_out {
            let mut sender = std::mem::take(&mut self.clock_sender);
            if let Some(old) = self.clock_out
                && self.ports.iter().any(|p| p.addr() == old)
            {
                sender.stop(Instant::now(), |at, msg| {
                    self.queue_clock(client, old, output.origin, at, msg)
                });
                let _ = client.drain();
            }
            self.clock_out = clock_out;
        }
        let mut previous = std::mem::take(&mut self.profiles);
        for port in &self.ports {
            if let Some(id) = studio.profiles.get(&port.name) {
                let profile = previous
                    .remove(&port.addr())
                    .filter(|p| same_studio && p.id == *id)
                    .unwrap_or_else(|| Arc::new(PortProfile::new(id.clone())));
                self.profiles.insert(port.addr(), profile);
            }
        }
        self.table = next;
        self.subscribe(client);
        self.studio = Some(studio);
        self.project = project.to_vec();
        self.tracks = whole
            .midi_tracks()
            .map(|t| (t.id, t.name.clone()))
            .collect();
        self.names = shared.publish_routing_with_tracks(
            RouterStatus {
                client: Some(client.client()),
                learning: self.learning.clone(),
                ports: self.ports.clone(),
                virtual_ports: self
                    .virtuals
                    .iter()
                    .map(|(name, &port)| VirtualPort {
                        name: name.clone(),
                        port,
                    })
                    .collect(),
                routes: self.table.routes.clone(),
            },
            &whole.tracks,
        );
        self.retire_notes();
    }

    /// Take MIDI from the clock, route and binding sources, and while
    /// learning from every port that sends any.
    fn subscribe(&mut self, client: &Client) {
        let mut wanted = self.table.sources();
        wanted.extend(self.clock_in);
        wanted.extend(
            self.ports
                .iter()
                .filter(|p| p.input && self.profiles.contains_key(&p.addr()))
                .map(PortInfo::addr),
        );
        wanted.extend(self.riding.iter().filter_map(|r| match r.from {
            End::Port(addr) => Some(addr),
            End::Virtual(_) | End::Track(_) => None,
        }));
        if self.learning.is_some() {
            wanted.extend(self.ports.iter().filter(|p| p.input).map(PortInfo::addr));
        }
        for &source in self.subscribed.difference(&wanted) {
            // The port may be gone already, and its subscription with it.
            let _ = client.disconnect_from(source);
        }
        self.subscribed.retain(|s| wanted.contains(s));
        for &source in &wanted {
            if self.subscribed.contains(&source) {
                continue;
            }
            match client.connect_from(source) {
                Ok(()) => {
                    self.subscribed.insert(source);
                }
                Err(e) => log::warn!(
                    "MIDI: cannot take from {}:{}: {e}",
                    source.client,
                    source.port
                ),
            }
        }
    }

    /// Send what arrived at our port `at` from `from` through the routes.
    fn arrived(&mut self, client: &Client, at: i32, from: Addr, msg: Msg, when: Instant) {
        let origin = if at == client.input_port() {
            End::Port(from)
        } else {
            match self.virtuals.iter().find(|(_, port)| **port == at) {
                Some((name, _)) => End::Virtual(name.clone()),
                None => return self.tap(when, Dir::In, from, msg),
            }
        };
        self.route(client, &origin, from, msg, when);
    }

    /// Where `endpoint` is now, as a source or a destination.
    fn resolve(&self, endpoint: &Endpoint, sending: bool) -> Option<End> {
        match endpoint {
            Endpoint::Virtual { name } => Some(End::Virtual(name.clone())),
            Endpoint::Track { track }
                if !sending && self.tracks.iter().any(|(id, _)| id == track) =>
            {
                Some(End::Track(*track))
            }
            Endpoint::Track { .. } => None,
            Endpoint::Port { name } => {
                let usable = self.ports.iter().filter(|p| match sending {
                    true => p.input,
                    false => p.output,
                });
                super::router::find(usable, name).map(End::Port)
            }
        }
    }

    /// The address the monitor shows for `end`.
    fn shown(&self, client: &Client, end: &End) -> Option<Addr> {
        match end {
            End::Port(addr) => Some(*addr),
            End::Virtual(name) => self.virtuals.get(name).map(|&port| Addr {
                client: client.client(),
                port,
            }),
            End::Track(track) => Some(Addr {
                client: TRACK_CLIENT,
                port: track.0 as i32,
            }),
        }
    }

    /// Carry out a request; why it could not be, if it could not.
    fn request(
        &mut self,
        client: &Client,
        handle: &Handle,
        request: MidiRequest,
        sounding: &mut Sounding,
    ) {
        match request {
            MidiRequest::Send { to, msgs } => match self.resolve(&to, false) {
                Some(end) => msgs.into_iter().for_each(|m| self.send(client, &end, m)),
                None => log::warn!("MIDI: nothing to send to: no {to}"),
            },
            MidiRequest::Audition { epoch, track, msg } => {
                // Queued in `self.epoch`, which the engine plays only in that project.
                let view = handle.view();
                let to = (self.epoch == epoch && view.epoch() == epoch)
                    .then(|| view.session.project.track_by_allocation(&track))
                    .flatten()
                    .filter(|t| t.is_midi() && t.frozen.is_none());
                match to {
                    Some(t) => self.send(client, &End::Track(t.id), msg),
                    None => log::debug!("MIDI: the auditioned track is gone"),
                }
            }
            MidiRequest::Arrive { from, msgs, at } => match self.resolve(&from, true) {
                Some(origin) => {
                    let shown = self.shown(client, &origin).unwrap_or(client.addr());
                    let when = at.unwrap_or_else(Instant::now);
                    for msg in msgs {
                        if let End::Port(addr) = origin {
                            self.receive_clock(handle, addr, when, msg);
                        }
                        self.route(client, &origin, shown, msg, when);
                    }
                }
                None => log::warn!("MIDI: nothing arrives from: no {from}"),
            },
            MidiRequest::Device { port, param } => {
                if let Err(why) = self.send_parameter(client, &port, param) {
                    log::warn!("MIDI device parameter: {why}");
                }
            }
            MidiRequest::Release(note) if handle.view().epoch() == self.epoch => {
                self.release_note(client, sounding, &note);
            }
            MidiRequest::Release(_) => (),
            MidiRequest::Panic => self.panic(client, sounding),
            MidiRequest::Learn { epoch, target } => {
                let view = handle.view();
                if view.epoch() == epoch
                    && target
                        .as_ref()
                        .is_none_or(|t| t.matches(&view.session.project))
                {
                    self.learning = target.map(|target| (epoch, target));
                    self.subscribe(client);
                    let shared = handle.shared();
                    let mut status = (*shared.routing()).clone();
                    status.learning.clone_from(&self.learning);
                    self.names =
                        shared.publish_routing_with_tracks(status, &view.session.project.tracks);
                }
            }
        }
    }

    fn send_parameter(
        &mut self,
        client: &Client,
        port: &PortInfo,
        param: super::device::ParameterSend,
    ) -> Result<(), String> {
        use super::monitor::Observed;
        if !port.output || !self.ports.contains(port) {
            return Err(format!("MIDI output {} is no longer available", port.name));
        }
        let addr = port.addr();
        for bytes in param.messages {
            let msg = if let Some(msg) = Msg::from_bytes(&bytes) {
                client.send_now(client.addr().port, Some(addr), msg)?;
                Observed::Midi(msg)
            } else {
                client.send_sysex(addr, &bytes)?;
                Observed::SysEx {
                    sysex_bytes: bytes.len(),
                }
            };
            self.observe(
                Tap {
                    at: Instant::now(),
                    dir: Dir::Out,
                    client: addr.client,
                    port: addr.port,
                    msg,
                    parameter: Some(param.label.clone()),
                    profile: self.profiles.get(&addr).cloned(),
                    sysex: if matches!(msg, Observed::SysEx { .. }) {
                        bytes
                    } else {
                        Vec::new()
                    },
                },
                Flow::Profile,
            );
        }
        Ok(())
    }

    fn panic(&mut self, client: &Client, sounding: &mut Sounding) {
        self.notes.clear();
        self.release_inputs(client, &Table::default(), false);
        let mut quiet: BTreeSet<End> = self.table.targets();
        quiet.extend(self.virtuals.keys().map(|name| End::Virtual(name.clone())));
        for ((_, pitch), (addr, channel)) in sounding.drain() {
            let off = Msg::NoteOff {
                channel,
                key: pitch,
                velocity: 0,
            };
            self.send(client, &End::Port(addr), off);
            quiet.insert(End::Port(addr));
        }
        for end in quiet {
            // Track inputs merge onto one instrument and hardware channel.
            let channels = if matches!(end, End::Track(_)) { 1 } else { 16 };
            for channel in 0..channels {
                for controller in [120, 123, 64] {
                    let msg = Msg::Control {
                        channel,
                        controller,
                        value: 0,
                    };
                    self.send(client, &end, msg);
                }
            }
        }
        log::info!("MIDI: panic");
    }

    /// What arrived rides the parameters bound to it; while learning, the
    /// first controller binds.
    fn ride(&mut self, origin: &End, msg: Msg) {
        if self.learning.is_some()
            && let Some(when) = learned(&msg)
            && let Some(from) = self.endpoint(origin)
            && let Some((epoch, target)) = self.learning.take()
        {
            // The next update subscribes to what the binding needs only.
            self.rescan = true;
            self.handle.bind_learned(epoch, target, from, when);
            return;
        }
        let Some(amount) = msg.amount() else {
            return;
        };
        for r in self
            .riding
            .iter()
            .filter(|r| r.from == *origin && r.when.matches(&msg))
        {
            let bank = match r.target.insert {
                Some(insert) => self.shared.insert_controls(insert),
                None => r
                    .plugin
                    .as_deref()
                    .and_then(|plugin| self.shared.controls(r.track, plugin)),
            };
            if let Some(bank) = bank {
                bank.ride(r.target.id, amount);
            }
        }
    }

    /// How a route or binding names `end`.
    fn endpoint(&self, end: &End) -> Option<Endpoint> {
        match end {
            End::Port(addr) => {
                let port = self.ports.iter().find(|p| p.addr() == *addr)?;
                Some(Endpoint::Port {
                    name: port.name.clone(),
                })
            }
            End::Virtual(name) => Some(Endpoint::Virtual { name: name.clone() }),
            End::Track(_) => None,
        }
    }

    /// A release belongs to the input that played the note, even after a route change.
    fn release_inputs(&mut self, client: &Client, next: &Table, project_changed: bool) {
        let mut ends = Vec::new();
        self.table
            .retire_to(next, project_changed, &mut self.held, |path, msg| {
                ends.push((path.to.clone(), msg, self.table.records(path)))
            });
        for (to, msg, record) in ends {
            // A departed destination may already have a different owner.
            if let End::Port(addr) = &to
                && !self.ports.iter().any(|p| p.addr() == *addr)
            {
                continue;
            }
            if record {
                self.record(&to, msg, Instant::now());
            }
            self.send(client, &to, msg);
        }
    }

    fn record(&mut self, to: &End, msg: Msg, when: Instant) {
        if let (End::Track(track), Some(take)) = (to, self.take.as_mut())
            && self.shared.metronome.accepts(when)
            && let Some(anchor) = self.shared.clock.anchor()
        {
            let tick = anchor.tick_at(when);
            self.take_end = self.take_end.max(tick);
            take.record(*track, tick, msg);
            self.preview_dirty = true;
        }
    }

    /// Follow the take, and say whether one is still on its way into the
    /// project: recorded, or sent and not yet answered for.
    fn follow_recording(&mut self, view: &View) {
        self.follow_take(view);
        if self.preview_dirty && Instant::now() >= self.next_preview {
            self.shared
                .recording
                .show(self.take.as_ref(), self.take_end as u64);
            self.preview_dirty = false;
            self.next_preview = Instant::now() + Duration::from_millis(33);
        }
        self.landing.retain(|answer| {
            match answer.try_recv() {
                Err(TryRecvError::Empty) => return true,
                Ok(Ok(_)) => (),
                Ok(Err(err)) => self.shared.recording.failed(err.to_string()),
                Err(TryRecvError::Disconnected) => {
                    self.shared.recording.failed("The project closed".into())
                }
            }
            false
        });
        let pending = self.take.is_some() || !self.landing.is_empty();
        self.shared.take_pending.store(pending, Ordering::Release);
    }

    /// Start a take when the song plays with a track armed, and turn it
    /// into a clip when the song stops or the arming changes.
    fn follow_take(&mut self, view: &View) {
        if self
            .take
            .as_ref()
            .is_some_and(|take| take.active(&view.session))
        {
            let now = Instant::now();
            if self.shared.metronome.accepts(now)
                && let Some(anchor) = self.shared.clock.anchor()
            {
                let tick = anchor.tick_at(now);
                if let Some(pass) = &view.session.perf.timeline_pass
                    && pass.cycle(tick as u64) != pass.cycle(self.take_end as u64)
                {
                    self.preview_dirty = true;
                }
                self.preview_dirty |=
                    self.take
                        .as_mut()
                        .unwrap()
                        .observe(view, &self.shared, anchor, tick);
                self.take_end = tick;
            }
            return;
        }
        if self.take.is_some() {
            self.shared.recording.show(None, 0);
        }
        if let Some(take) = self.take.take()
            && let Some(reply) = take.commit(
                self.take_end,
                view.bars(self.take_end),
                &self.handle,
                self.epoch,
                self.takes + 1,
            )
        {
            self.takes += 1;
            self.landing.push(reply);
        }
        self.take_end = 0.0;
        self.take = Pass::begin(&view.session);
    }

    fn send(&mut self, client: &Client, to: &End, msg: Msg) {
        if let Some(shown) = self.transmit(client, to, msg) {
            self.tap(Instant::now(), Dir::Out, shown, msg);
        }
    }

    fn transmit(&mut self, client: &Client, to: &End, msg: Msg) -> Option<Addr> {
        let (sent, shown) = match to {
            End::Port(addr) => {
                let sent = client.send_now(client.addr().port, Some(*addr), msg);
                (sent, *addr)
            }
            End::Virtual(name) => match self.virtuals.get(name) {
                Some(&port) => {
                    let ours = Addr {
                        client: client.client(),
                        port,
                    };
                    (client.send_now(port, None, msg), ours)
                }
                None => return None,
            },
            End::Track(track) => {
                let kind = EventKind::from_live_midi(msg, self.bent.contains(track))?;
                let queued = self
                    .live
                    .as_mut()
                    .is_some_and(|ring| queue_live(ring, self.epoch, *track, kind));
                if queued {
                    match msg {
                        Msg::PitchBend { value: 0, .. }
                        | Msg::Control {
                            controller: 121, ..
                        } => {
                            self.bent.remove(track);
                        }
                        Msg::PitchBend { .. } => {
                            self.bent.insert(*track);
                        }
                        _ => {}
                    }
                }
                let sent = queued
                    .then_some(())
                    .ok_or_else(|| "live MIDI queue unavailable or full".to_string());
                let at = Addr {
                    client: TRACK_CLIENT,
                    port: track.0 as i32,
                };
                (sent, at)
            }
        };
        if let Err(e) = sent {
            // A port that just went: the next scan takes its routes down.
            log::debug!("MIDI route: {e}");
            return None;
        }
        Some(shown)
    }
}

/// The binding a controller, pressure or bend makes while learning: its
/// channel, its kind and (for a controller) its number.
fn learned(msg: &Msg) -> Option<Match> {
    let channel = msg.channel()?;
    let (kind, controllers) = match *msg {
        Msg::Control { controller, .. } => (
            Kind::Control,
            Some(Range {
                lo: controller,
                hi: controller,
            }),
        ),
        Msg::ChannelPressure { .. } => (Kind::ChannelPressure, None),
        Msg::PitchBend { .. } => (Kind::PitchBend, None),
        _ => return None,
    };
    Some(Match {
        channels: Some(vec![channel]),
        kinds: Some(vec![kind]),
        controllers,
        ..Match::default()
    })
}

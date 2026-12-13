//! The MIDI thread.  It schedules the clock's timed track events on the ALSA
//! queue for each track's port and channel, and runs the MIDI routes: what
//! arrives from a route's source goes through its rules to its destination
//! at once, whether or not the song plays.  Ports that come and go are
//! followed by name.

mod track_pedals;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, TryRecvError};
use rtrb::{Consumer, Producer};

use super::clock_sync::{Follower, Motion, Sender as ClockSender};
use super::device_monitor::PortProfile;
use super::monitor::{Dir, TRACK_CLIENT, Tap};
use super::record::Take;
use super::router::{End, Key, LearnTarget, PortInfo, RouterStatus, Table, VirtualPort};
use super::rules::Held;
use super::seq::{Addr, Client, Input, Message};
use super::studio::Studio;
use crate::clock::Timed;
use crate::command::{At, Author, Command, Refusal, Transaction};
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
        let midi = project.track(track)?.midi_out.as_ref()?;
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
    Device {
        port: String,
        param: super::device::ParameterSend,
    },
    /// Send these to `to` now.
    Send { to: Endpoint, msgs: Vec<Msg> },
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

/// Taps the MIDI thread can hand the monitor before it drains them.
const TAPS: usize = 8192;

/// The routes as the MIDI thread runs them.
struct Routing {
    clock_in: Option<Addr>,
    clock_out: Option<Addr>,
    follower: Follower,
    clock_sender: ClockSender,
    /// Everything that comes in or goes out, for the monitor.
    taps: Producer<Tap>,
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
    take: Option<Take>,
    take_end: f64,
    takes: u32,
    /// The conductor's answer to the last take's clip, until it comes.
    landing: Option<Receiver<Result<Done, Refusal>>>,
    table: Table,
    armed: Option<TrackId>,
    held: BTreeMap<Key, Held>,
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
    tracks: Vec<TrackId>,
    /// Ports came or went since the last scan.
    rescan: bool,
}

impl Drop for Routing {
    /// A take this thread will never finish must not hold off an open.
    fn drop(&mut self) {
        self.shared.take_pending.store(false, Ordering::Release);
    }
}

impl Routing {
    fn new(taps: Producer<Tap>, handle: Handle) -> Routing {
        let shared = handle.shared().clone();
        Routing {
            epoch: handle.view().epoch(),
            clock_in: None,
            clock_out: None,
            follower: Follower::default(),
            clock_sender: ClockSender::default(),
            taps,
            live: shared.take_live_in(),
            shared,
            handle,
            riding: Vec::new(),
            bindings: Vec::new(),
            learning: None,
            take: None,
            take_end: 0.0,
            takes: 0,
            landing: None,
            table: Table::default(),
            armed: None,
            held: BTreeMap::new(),
            subscribed: BTreeSet::new(),
            profiles: BTreeMap::new(),
            virtuals: BTreeMap::new(),
            ports: Vec::new(),
            studio: None,
            project: Vec::new(),
            tracks: Vec::new(),
            rescan: true,
        }
    }

    /// Show the monitor `msg`; when its ring is full, it misses it.
    fn tap(&mut self, at: Instant, dir: Dir, addr: Addr, msg: Msg) {
        let (client, port) = (addr.client, addr.port);
        let _ = self.taps.push(Tap {
            at,
            dir,
            client,
            port,
            msg: super::monitor::Observed::Midi(msg),
            parameter: None,
            profile: self.profiles.get(&addr).cloned(),
            sysex: Vec::new(),
        });
    }

    /// Direct incoming notes to the current project and armed track.
    fn current_project(&mut self, output: &Output, handle: &Handle) -> Arc<View> {
        let view = handle.view();
        if self.epoch != view.epoch() || self.armed != view.session.perf.record {
            self.update(output, handle, &view, false);
            self.follow_recording(&view);
        }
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
        let tracks: Vec<TrackId> = project.tracks.iter().map(|t| t.id).collect();
        let (project, tracks) = (&project.routes[..], tracks);
        let studio = shared.studio();
        let same_studio = self
            .studio
            .as_ref()
            .is_some_and(|s| Arc::ptr_eq(s, &studio));
        let rebind = self.bindings != whole.bindings;
        if !ports_changed
            && !project_changed
            && !expired
            && !rebind
            && same_studio
            && self.project == project
            && self.armed == view.session.perf.record
            && self.tracks == tracks
        {
            return;
        }
        self.armed = view.session.perf.record;
        let next = Table::compile(&studio.routes, project, &self.ports, &tracks, self.armed);
        let mut ends = Vec::new();
        self.table
            .retire(&next, project_changed, &mut self.held, &mut ends);
        for (to, msg) in ends {
            // A departed destination may already have a different owner.
            if let End::Port(addr) = &to
                && !self.ports.iter().any(|p| p.addr() == *addr)
            {
                continue;
            }
            self.deliver(client, &to, msg, Instant::now());
        }
        // Cleanup above belongs to the project that received the presses.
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
        self.tracks = tracks;
        shared.publish_routing(RouterStatus {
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
        });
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
        self.tap(when, Dir::In, from, msg);
        let origin = if at == client.input_port() {
            End::Port(from)
        } else {
            match self.virtuals.iter().find(|(_, port)| **port == at) {
                Some((name, _)) => End::Virtual(name.clone()),
                None => return,
            }
        };
        self.ride(&origin, msg);
        self.route(client, &origin, msg, when);
    }

    fn receive_clock(&mut self, handle: &Handle, from: Addr, at: Instant, msg: Msg) {
        if self.clock_in != Some(from) {
            return;
        }
        let change = self
            .follower
            .receive(at, msg, handle.shared().clock.anchor());
        if let Some(bpm) = change.tempo {
            handle.external_tempo(ClockSource::Midi, Some(bpm));
        }
        match change.transport {
            Some(Motion::Play(tick)) => {
                handle.external_transport_in(self.epoch, ClockSource::Midi, Some(tick))
            }
            Some(Motion::Stop) => handle.external_transport_in(self.epoch, ClockSource::Midi, None),
            None => {}
        }
    }

    fn queue_clock(
        &mut self,
        client: &Client,
        to: Addr,
        origin: (Instant, Duration),
        due: Instant,
        msg: Msg,
    ) {
        match client.send_at(to, queue_time(origin, due), msg) {
            Ok(()) => self.tap(due, Dir::Out, to, msg),
            Err(e) => log::debug!("MIDI clock: {e}"),
        }
    }

    fn drive_clock(&mut self, handle: &Handle, output: &Output) -> bool {
        let now = Instant::now();
        if self.follower.expired(now) {
            handle.clock_lost(ClockSource::Midi);
        }
        let (Some(to), Some(mut anchor)) = (self.clock_out, handle.shared().clock.anchor()) else {
            return false;
        };
        let view = handle.view();
        let whole_tick = anchor.tick.floor().max(0.0) as u64;
        if let Some(song_tick) = view.timeline_position(whole_tick) {
            // The block's end moves with it: a wrap inside it shows as a jump.
            let shift = song_tick as f64 + anchor.tick.fract() - anchor.tick;
            anchor.tick += shift;
            if let Some(course) = &mut anchor.end {
                course.shift(shift);
            }
        }
        let mut sender = std::mem::take(&mut self.clock_sender);
        let mut queued = false;
        sender.schedule(now, anchor, |at, msg| {
            self.queue_clock(&output.out, to, output.origin, at, msg);
            queued = true;
        });
        self.clock_sender = sender;
        queued
    }

    /// Where `endpoint` is now, as a source or a destination.
    fn resolve(&self, endpoint: &Endpoint, sending: bool) -> Option<End> {
        match endpoint {
            Endpoint::Virtual { name } => Some(End::Virtual(name.clone())),
            Endpoint::Track { track } if !sending && self.tracks.contains(track) => {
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
            MidiRequest::Arrive { from, msgs, at } => match self.resolve(&from, true) {
                Some(origin) => {
                    let shown = self.shown(client, &origin).unwrap_or(client.addr());
                    let when = at.unwrap_or_else(Instant::now);
                    for msg in msgs {
                        if let End::Port(addr) = origin {
                            self.receive_clock(handle, addr, when, msg);
                        }
                        self.tap(when, Dir::In, shown, msg);
                        self.ride(&origin, msg);
                        self.route(client, &origin, msg, when);
                    }
                }
                None => log::warn!("MIDI: nothing arrives from: no {from}"),
            },
            MidiRequest::Device { port, param } => {
                if let Err(why) = self.send_parameter(client, &port, param) {
                    log::warn!("MIDI device parameter: {why}");
                }
            }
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
                    shared.publish_routing(status);
                }
            }
        }
    }

    fn send_parameter(
        &mut self,
        client: &Client,
        port: &str,
        param: super::device::ParameterSend,
    ) -> Result<(), String> {
        use super::monitor::Observed;
        let addr = super::router::find(self.ports.iter().filter(|p| p.output), port)
            .ok_or_else(|| format!("no MIDI output destination named {port}"))?;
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
            let _ = self.taps.push(Tap {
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
            });
        }
        Ok(())
    }

    fn panic(&mut self, client: &Client, sounding: &mut Sounding) {
        let mut ends = Vec::new();
        self.table
            .retire(&Table::default(), false, &mut self.held, &mut ends);
        for (to, msg) in ends {
            self.deliver(client, &to, msg, Instant::now());
        }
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

    /// Send `msg`, arrived from `origin` at `when`, through its routes;
    /// what they play on the track being recorded goes into the take.
    fn route(&mut self, client: &Client, origin: &End, msg: Msg, when: Instant) {
        let mut out = Vec::new();
        self.table.deliver(&mut self.held, origin, msg, &mut out);
        for (to, msg) in out {
            self.deliver(client, &to, msg, when);
        }
    }

    /// Live input and releases from retired routes both belong in the take.
    fn deliver(&mut self, client: &Client, to: &End, msg: Msg, when: Instant) {
        if let (End::Track(track), Some(take)) = (to, self.take.as_mut())
            && take.track == *track
            && let Some(anchor) = self.shared.clock.anchor()
        {
            let tick = anchor.tick_at(when);
            match msg {
                Msg::NoteOn { key, velocity, .. } => take.note_on(tick, key, velocity),
                Msg::NoteOff { key, .. } => take.note_off(tick, key),
                _ => {}
            }
        }
        self.send(client, to, msg);
    }

    /// Follow the take, and say whether one is still on its way into the
    /// project: recorded, or sent and not yet answered for.
    fn follow_recording(&mut self, view: &View) {
        self.follow_take(view);
        // Applied, refused or never to come: either way the take is done.
        let waiting = |answer: &Receiver<_>| matches!(answer.try_recv(), Err(TryRecvError::Empty));
        self.landing = self.landing.take().filter(waiting);
        let pending = self.take.is_some() || self.landing.is_some();
        self.shared.take_pending.store(pending, Ordering::Release);
    }

    /// Start a take when the song plays with a track armed, and turn it
    /// into a clip when the song stops or the arming changes.
    fn follow_take(&mut self, view: &View) {
        let playing = view.session.perf.playing;
        let recording = view.session.perf.record.filter(|_| playing);
        if let Some(anchor) = self.shared.clock.anchor().filter(|_| playing) {
            self.take_end = anchor.tick_at(Instant::now());
        }
        if self.take.as_ref().map(|t| t.track) == recording {
            return;
        }
        if let Some(take) = self.take.take() {
            let track = take.track;
            let grid = view.session.project.bars(&view.session.perf);
            if let Some((bars, notes)) = take.finish(self.take_end, grid) {
                self.takes += 1;
                let add = Command::AddClip {
                    track,
                    name: Some(format!("Take {}", self.takes)),
                    bars: Some(bars),
                    notes: Some(notes),
                    launch: None,
                };
                let tx = Transaction {
                    author: Author::User,
                    label: "Record".into(),
                    at: At::Now,
                    cmds: vec![add],
                };
                self.landing = Some(self.handle.submit_in(self.epoch, tx));
            }
        }
        self.take = recording.map(Take::new);
    }

    fn send(&mut self, client: &Client, to: &End, msg: Msg) {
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
                None => return,
            },
            End::Track(track) => {
                let Some(kind) = EventKind::from_midi(msg) else {
                    return;
                };
                let queued = self
                    .live
                    .as_mut()
                    .is_some_and(|ring| queue_live(ring, self.epoch, *track, kind));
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
        self.tap(Instant::now(), Dir::Out, shown, msg);
        if let Err(e) = sent {
            // A port that just went: the next scan takes its routes down.
            log::debug!("MIDI route: {e}");
        }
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

/// Drain the MIDI thread's taps into the monitor until the thread ends.
fn spawn_monitor(mut drained: Consumer<Tap>, shared: Arc<Shared>) {
    let drain = move || {
        let mut batch = Vec::new();
        while !drained.is_abandoned() || !drained.is_empty() {
            while let Ok(tap) = drained.pop() {
                batch.push(tap);
            }
            if !batch.is_empty() {
                shared.monitor.push(batch.drain(..));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let spawned = std::thread::Builder::new()
        .name("midi-monitor".into())
        .spawn(drain);
    if let Err(e) = spawned {
        log::warn!("MIDI monitor unavailable: {e}");
    }
}

/// Without a sequencer no route can run: show them all waiting.
fn publish_offline(shared: &Shared, project: &Project) {
    let tracks: Vec<TrackId> = project.tracks.iter().map(|t| t.id).collect();
    let table = Table::compile(&shared.studio().routes, &project.routes, &[], &tracks, None);
    shared.publish_routing(RouterStatus {
        routes: table.routes,
        ..RouterStatus::default()
    });
}

/// Run the MIDI thread.  Without an ALSA sequencer it logs why and
/// discards events.
pub fn spawn(events: Consumer<Timed>, handle: Handle) -> JoinHandle<()> {
    spawn_with_input(events, handle, None)
}

/// Optionally restrict inputs to one sequencer address. Keep outputs and
/// port-change notifications visible so hotplug and output lookup still work.
pub fn spawn_with_input(
    mut events: Consumer<Timed>,
    handle: Handle,
    input_source: Option<Addr>,
) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("midi-io".into())
        .spawn(move || {
            let shared = handle.shared().clone();
            let out = match Client::open("Kapellmeister") {
                Ok(out) => out,
                Err(e) => {
                    log::warn!("MIDI unavailable: {e}");
                    loop {
                        while events.pop().is_ok() {}
                        publish_offline(&shared, &handle.view().session.project);
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            };
            let origin = (Instant::now(), out.now().unwrap_or_default());
            log::info!(
                "MIDI: sequencer client {} (out port {}, in port {})",
                out.client(),
                out.addr().port,
                out.input_port()
            );
            let inbox = shared.take_midi_inbox();
            let (taps, drained) = rtrb::RingBuffer::new(TAPS);
            spawn_monitor(drained, shared.clone());
            let mut routing = Routing::new(taps, handle.clone());
            let mut controllers = super::modulation::ControllerOutput::default();
            let mut pending = super::modulation::Pending::default();
            let mut pedals = track_pedals::Pedals::default();
            let mut sounding = Sounding::new();
            let mut note_epoch = routing.epoch;
            let mut output = Output {
                out,
                origin,
                ports: Vec::new(),
                scanned: None,
            };
            loop {
                output.out.wait(Duration::from_millis(1));
                let previous_epoch = routing.epoch;
                let mut view = routing.current_project(&output, &handle);
                routing.follow_recording(&view);
                while let Some(input) = output.out.read() {
                    match input {
                        // Addressed messages bypass subscriptions.
                        Input::Midi { from, .. } | Input::SysEx { from, .. }
                            if input_source.is_some_and(|source| source != from) =>
                        {
                            continue;
                        }
                        Input::Changed => routing.rescan = true,
                        Input::ClientChanged(client) => {
                            routing.rescan |= routing.ports.iter().any(|p| p.client == client);
                        }
                        Input::Removed { client, port } => {
                            // A replacement may already have the same ALSA address by
                            // the next scan. Retire the old notes and subscriptions first.
                            controllers.forget_port(client, port);
                            if let Some(port) = port
                                && let Err(e) = output.out.cancel_output(Addr { client, port })
                            {
                                log::warn!("MIDI: {e}");
                            }
                            pedals.forget_port(client, port);
                            sounding.retain(|_, (addr, _)| {
                                addr.client != client || port.is_some_and(|p| p != addr.port)
                            });
                            let before = routing.ports.len();
                            routing.ports.retain(|p| {
                                p.client != client || port.is_some_and(|removed| removed != p.port)
                            });
                            if routing.ports.len() != before {
                                routing.rescan = true;
                                view = handle.view();
                                routing.update(&output, &handle, &view, true);
                                routing.follow_recording(&view);
                            }
                        }
                        Input::SysEx {
                            from,
                            bytes,
                            len,
                            time,
                        } => {
                            let at = time.map_or_else(Instant::now, |t| arrival(output.origin, t));
                            let _ = routing.taps.push(Tap {
                                at,
                                dir: Dir::In,
                                client: from.client,
                                port: from.port,
                                msg: super::monitor::Observed::SysEx { sysex_bytes: len },
                                parameter: None,
                                profile: routing.profiles.get(&from).cloned(),
                                sysex: bytes,
                            });
                        }
                        Input::Midi {
                            at,
                            from,
                            msg,
                            time,
                        } => {
                            view = routing.current_project(&output, &handle);
                            let when =
                                time.map_or_else(Instant::now, |t| arrival(output.origin, t));
                            if at == output.out.input_port() {
                                routing.receive_clock(&handle, from, when, msg);
                            }
                            routing.arrived(&output.out, at, from, msg, when);
                        }
                    }
                }
                let rescan = std::mem::take(&mut routing.rescan);
                if rescan {
                    match scan_ports(Some(output.out.client())) {
                        Ok(mut ports) => {
                            if let Some(source) = input_source {
                                ports.retain_mut(|p| {
                                    p.input &= p.addr() == source;
                                    p.input || p.output
                                });
                            }
                            routing.ports = ports;
                        }
                        Err(e) => log::warn!("MIDI: cannot list ports: {e}"),
                    }
                    // Track outputs look their ports up again as well.
                    output.ports.clear();
                    output.scanned = None;
                }
                routing.update(&output, &handle, &view, rescan);
                let mut panic = false;
                while let Some(request) = inbox.as_ref().and_then(|i| i.try_recv().ok()) {
                    view = routing.current_project(&output, &handle);
                    panic |= matches!(request, MidiRequest::Panic);
                    routing.request(&output.out, &handle, request, &mut sounding);
                }
                if previous_epoch != routing.epoch {
                    controllers.reset();
                }
                let mut sent = routing.drive_clock(&handle, &output);
                pedals.retire(panic || previous_epoch != view.epoch(), |track| {
                    output.destination(&view.session.project, track)
                });
                sent |= pedals.flush(Instant::now(), |due, addr, msg| {
                    output.send_at(&mut routing, due, addr, msg)
                });
                while let Ok(ev) = events.pop() {
                    if matches!(ev.kind, EventKind::ModCc { .. }) {
                        pending.push(ev);
                        continue;
                    }
                    if matches!(ev.kind, EventKind::Expression(_)) && ev.epoch != view.epoch() {
                        continue;
                    }
                    if matches!(
                        ev.kind,
                        EventKind::NoteOn { .. } | EventKind::NoteOff { .. }
                    ) && !track_notes_in(
                        &mut note_epoch,
                        &mut sounding,
                        ev.epoch,
                        |addr, msg| {
                            sent |= output.send_at(&mut routing, ev.due, addr, msg);
                        },
                    ) {
                        continue;
                    }
                    let dest = output.destination(&view.session.project, ev.track);
                    if let EventKind::Expression(expression) = ev.kind
                        && let Msg::Control {
                            controller: cc @ (64 | 66 | 69),
                            value,
                            ..
                        } = expression.message()
                    {
                        sent |= pedals.send(ev.track, cc, value, dest, ev.due, |due, addr, msg| {
                            output.send_at(&mut routing, due, addr, msg)
                        });
                    } else if let Some((addr, message)) =
                        track_output(&mut sounding, ev.track, ev.kind, dest)
                    {
                        sent |= output.send_at(&mut routing, ev.due, addr, message);
                    }
                }
                let view = handle.view();
                pending.due(Instant::now(), view.epoch(), |ev| {
                    let EventKind::ModCc { controller, value } = ev.kind else {
                        unreachable!()
                    };
                    let audible = shared.clock.anchor().map_or(&view.session.project, |a| {
                        view.project_at(a.tick_at(ev.due))
                    });
                    let dest = output.destination(audible, ev.track);
                    controllers.update(
                        ev.track,
                        controller,
                        value,
                        dest,
                        |addr, channel, value| {
                            let msg = Msg::Control {
                                channel,
                                controller,
                                value,
                            };
                            let at = queue_time(output.origin, ev.due);
                            match output.out.send_at(addr, at, msg) {
                                Ok(()) => {
                                    routing.tap(ev.due, Dir::Out, addr, msg);
                                    sent = true;
                                    true
                                }
                                Err(e) => {
                                    log::debug!("MIDI controller: {e}");
                                    false
                                }
                            }
                        },
                    );
                });
                if sent && let Err(e) = output.out.drain() {
                    log::warn!("MIDI: {e}");
                }
            }
        })
        .expect("failed to spawn the MIDI thread")
}

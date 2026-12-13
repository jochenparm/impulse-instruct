//! Which MIDI goes where: the studio's and the project's routes resolved
//! against the sequencer ports that exist now, the notes each route holds,
//! and what a changed set of routes has to let go of.  Pure; the MIDI
//! thread feeds it what arrives and sends what it returns.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::Serialize;

use super::rules::{self, Held, HeldControl};
use super::seq::Addr;
use crate::model::routing::{Endpoint, Msg, Route, RouteId, Rule};
use crate::model::{Arming, ParamTarget, Project, RecordInput, TrackId};

/// The sequencer client name of `rtpmidid`: its ports are network sessions.
pub const RTPMIDID: &str = "rtpmidid";

/// Whether sequencer client `client` is an `rtpmidid` session: the
/// daemon's own client, or one it names "rtpmidi" and an instance (a peer
/// or this host).
pub fn is_network(client: &str) -> bool {
    let instance = client.strip_prefix("rtpmidi ");
    client == RTPMIDID || instance.is_some_and(|name| !name.trim().is_empty())
}

/// Another program's sequencer port.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PortInfo {
    /// "client:port".
    pub name: String,
    pub client: i32,
    pub port: i32,
    /// It sends MIDI a route can take.
    pub input: bool,
    /// It takes MIDI a route can send.
    pub output: bool,
    /// A network session, through `rtpmidid`.
    pub network: bool,
}

impl PortInfo {
    pub fn new(client: &str, port: &str, addr: Addr, input: bool, output: bool) -> PortInfo {
        PortInfo {
            name: format!("{client}:{port}"),
            client: addr.client,
            port: addr.port,
            input,
            output,
            network: is_network(client),
        }
    }

    pub fn addr(&self) -> Addr {
        Addr {
            client: self.client,
            port: self.port,
        }
    }
}

/// The port `name` stands for among `ports`: "client:port" exactly, a
/// client's name alone (its first port), or numbers like "20:0".
pub fn find<'a>(ports: impl Iterator<Item = &'a PortInfo> + Clone, name: &str) -> Option<Addr> {
    find_port(ports, name).map(PortInfo::addr)
}

pub(super) fn find_port<'a>(
    ports: impl Iterator<Item = &'a PortInfo> + Clone,
    name: &str,
) -> Option<&'a PortInfo> {
    let name = name.trim();
    if let Some((c, p)) = name.split_once(':')
        && let (Ok(client), Ok(port)) = (c.trim().parse::<i32>(), p.trim().parse::<i32>())
    {
        let addr = Addr { client, port };
        return ports.into_iter().find(|p| p.addr() == addr);
    }
    let exact = ports.clone().find(|p| p.name.eq_ignore_ascii_case(name));
    let by_client = || {
        ports.into_iter().find(|p| {
            p.name
                .split_once(':')
                .is_some_and(|(client, _)| client.eq_ignore_ascii_case(name))
        })
    };
    exact.or_else(by_client)
}

/// A saved route, or an input playing the armed track.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Key {
    Studio(RouteId),
    Project(RouteId),
    Armed(End, TrackId),
}

/// One end of a running route: another program's port, one of ours, or a
/// track's instrument.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum End {
    Port(Addr),
    Virtual(String),
    Track(TrackId),
}

impl End {
    /// Track instruments merge MIDI channels. Hardware and virtual ports retain them.
    fn control_channel(&self, channel: u8) -> Option<u8> {
        (!matches!(self, Self::Track(_))).then_some(channel)
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Live {
    path: Arc<Path>,
    rules: Vec<Rule>,
}

/// Keep the resolved ends of a route with its messages. Updating the table
/// should not change the path reported for an earlier message.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Path {
    pub route: Option<(bool, RouteId)>,
    pub from: End,
    pub to: End,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Outcome {
    Passed(Msg),
    DroppedBy(usize),
    Suppressed,
    NotSent,
}

#[derive(Clone, Debug)]
pub(crate) struct Delivery {
    pub epoch: u64,
    pub revision: Revision,
    pub path: Arc<Path>,
    pub destination: Arc<str>,
    pub outcome: Outcome,
}

/// Project IDs can be reused after undo. Studio IDs are positions in a list.
#[derive(Clone, Debug)]
pub(crate) enum Revision {
    Project(u64),
    Studio(std::sync::Weak<super::studio::Studio>),
}

impl PartialEq for Revision {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Project(a), Self::Project(b)) => a == b,
            (Self::Studio(a), Self::Studio(b)) => a.ptr_eq(b),
            _ => false,
        }
    }
}

/// What the API and the window show of a route.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RouteState {
    /// A studio route (else the project's).
    pub studio: bool,
    pub id: RouteId,
    pub from: Endpoint,
    pub to: Endpoint,
    pub enabled: bool,
    /// On, and both ends exist: its MIDI flows.
    pub live: bool,
    /// The ends no port stands for now.
    pub missing: Vec<Endpoint>,
}

/// One of Kapellmeister's own ports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct VirtualPort {
    pub name: String,
    /// Its number in Kapellmeister's client.
    pub port: i32,
}

/// The exact plugin slot and parameter displayed when controller learning was armed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LearnTarget {
    pub track: TrackId,
    pub param: ParamTarget,
    plugin: String,
}

impl LearnTarget {
    fn slot_plugin(project: &Project, track: TrackId, param: ParamTarget) -> Option<&str> {
        let t = project.track(track)?;
        match param.insert {
            Some(id) => t
                .inserts
                .iter()
                .find(|i| i.id == id)
                .map(|i| i.plugin.as_str()),
            None => t.instrument.as_ref().map(|i| i.plugin.as_str()),
        }
    }

    pub fn capture(project: &Project, track: TrackId, param: ParamTarget) -> Option<Self> {
        let plugin = Self::slot_plugin(project, track, param)?.to_owned();
        Some(Self {
            track,
            param,
            plugin,
        })
    }

    pub(crate) fn matches(&self, project: &Project) -> bool {
        Self::slot_plugin(project, self.track, self.param) == Some(self.plugin.as_str())
    }
}

/// What the MIDI thread publishes.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct RouterStatus {
    /// Kapellmeister's sequencer client; `None` without an ALSA sequencer.
    pub client: Option<i32>,
    /// Pending controller assignment, scoped to the displayed project epoch.
    #[serde(skip)]
    pub learning: Option<(u64, LearnTarget)>,
    /// Other programs' ports.
    pub ports: Vec<PortInfo>,
    /// Kapellmeister's own ports that routes name.
    pub virtual_ports: Vec<VirtualPort>,
    pub routes: Vec<RouteState>,
}

/// The routes, resolved against the ports there are.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    live: BTreeMap<Key, Live>,
    record_routes: BTreeSet<(bool, RouteId)>,
    pub routes: Vec<RouteState>,
    /// The virtual ports every route (on or off) names.
    pub virtuals: BTreeSet<String>,
}

impl Table {
    /// The studio's routes, then the project's, against `ports` (other
    /// programs' ports only, so no route can loop through our own) and the
    /// project's `tracks`. Unclaimed inputs feed the armed track.
    pub fn compile(
        studio: &[Route],
        project: &[Route],
        ports: &[PortInfo],
        tracks: &[TrackId],
        armed: Option<TrackId>,
    ) -> Table {
        Self::compile_inputs(studio, project, ports, tracks, armed, &Arming::default())
    }

    pub(crate) fn compile_inputs(
        studio: &[Route],
        project: &[Route],
        ports: &[PortInfo],
        tracks: &[TrackId],
        single: Option<TrackId>,
        arming: &Arming,
    ) -> Table {
        let mut table = Table::default();
        let mut claimed = BTreeSet::new();
        let studio = studio.iter().map(|r| (Key::Studio(r.id), r));
        let project = project.iter().map(|r| (Key::Project(r.id), r));
        for (key, route) in studio.chain(project) {
            let end = |endpoint: &Endpoint, sending: bool| match endpoint {
                Endpoint::Virtual { name } => Some(End::Virtual(name.clone())),
                Endpoint::Track { track } if !sending && tracks.contains(track) => {
                    Some(End::Track(*track))
                }
                Endpoint::Track { .. } => None,
                Endpoint::Port { name } => {
                    let usable = ports
                        .iter()
                        .filter(|p| if sending { p.input } else { p.output });
                    find(usable, name).map(End::Port)
                }
            };
            for endpoint in [&route.from, &route.to] {
                if let Endpoint::Virtual { name } = endpoint {
                    table.virtuals.insert(name.clone());
                }
            }
            let (from, to) = (end(&route.from, true), end(&route.to, false));
            let missing: Vec<Endpoint> = [(&from, &route.from), (&to, &route.to)]
                .into_iter()
                .filter(|(end, _)| end.is_none())
                .map(|(_, endpoint)| endpoint.clone())
                .collect();
            let in_studio = matches!(key, Key::Studio(_));
            if route.enabled
                && let Some(source) = &from
            {
                claimed.insert(source.clone());
            }
            let live = route.enabled && missing.is_empty();
            if let (true, Some(from), Some(to)) = (live, from, to) {
                let rules = route.rules.clone();
                table.live.insert(
                    key,
                    Live {
                        path: Arc::new(Path {
                            route: Some((in_studio, route.id)),
                            from,
                            to,
                        }),
                        rules,
                    },
                );
            }
            table.routes.push(RouteState {
                studio: in_studio,
                id: route.id,
                from: route.from.clone(),
                to: route.to.clone(),
                enabled: route.enabled,
                live,
                missing,
            });
        }
        for track in single.into_iter().chain(arming.tracks.iter().copied()) {
            if !tracks.contains(&track) {
                continue;
            }
            let input = arming.input(track);
            let port = match input {
                RecordInput::Port { name } => {
                    find(ports.iter().filter(|p| p.input), name).map(End::Port)
                }
                _ => None,
            };
            let mut routed = false;
            for route in table.live.values().map(|l| &l.path) {
                if route.to == End::Track(track)
                    && let Some(key) = route.route
                    && (single == Some(track)
                        || *input == RecordInput::Routed
                        || Some(&route.from) == port.as_ref())
                {
                    table.record_routes.insert(key);
                    routed = true;
                }
            }
            let mut play = |from: End| {
                table.live.insert(
                    Key::Armed(from.clone(), track),
                    Live {
                        path: Arc::new(Path {
                            route: None,
                            from,
                            to: End::Track(track),
                        }),
                        rules: Vec::new(),
                    },
                );
            };
            if single == Some(track) || *input == RecordInput::Free {
                let inputs = ports
                    .iter()
                    .filter(|p| p.input)
                    .map(|p| End::Port(p.addr()));
                let virtuals = table.virtuals.iter().cloned().map(End::Virtual);
                for from in inputs.chain(virtuals).filter(|end| !claimed.contains(end)) {
                    play(from);
                }
            } else if let Some(port) = port
                && !routed
            {
                // A route from this port to the same track already plays its processed notes.
                play(port);
            }
        }
        table
    }

    pub(crate) fn records(&self, path: &Path) -> bool {
        path.route
            .is_none_or(|key| self.record_routes.contains(&key))
    }

    /// Where the running routes send.
    pub fn targets(&self) -> BTreeSet<End> {
        self.live.values().map(|l| l.path.to.clone()).collect()
    }

    /// The ports whose MIDI the running routes take.
    pub fn sources(&self) -> BTreeSet<Addr> {
        let ports = self.live.values().filter_map(|l| match l.path.from {
            End::Port(addr) => Some(addr),
            End::Virtual(_) | End::Track(_) => None,
        });
        ports.collect()
    }

    /// Send `msg`, arrived from `from`, through every running route that
    /// starts there: where each result goes, in route order.
    pub fn deliver(
        &self,
        held: &mut BTreeMap<Key, Held>,
        from: &End,
        msg: Msg,
        out: &mut Vec<(End, Msg)>,
    ) {
        self.visit(held, from, msg, |path, outcome| {
            if let Outcome::Passed(m) = outcome {
                out.push((path.to.clone(), m));
            }
        });
    }

    /// Observe the same decisions that feed the output queues. In
    /// particular, releases follow the saved note even after a rule edit.
    pub(crate) fn visit(
        &self,
        held: &mut BTreeMap<Key, Held>,
        from: &End,
        msg: Msg,
        mut report: impl FnMut(&Arc<Path>, Outcome),
    ) {
        let mut produced = Vec::new();
        for (key, live) in self.live.iter().filter(|(_, l)| l.path.from == *from) {
            let path = &live.path;
            let notes = held.entry(key.clone()).or_default();
            // Rearming already released the old track. Its key-up must not silence the new one.
            if matches!(key, Key::Armed(..))
                && let Msg::NoteOff { channel, key, .. } = msg
                && !notes.holds(channel, key)
            {
                report(path, Outcome::Suppressed);
                continue;
            }
            produced.clear();
            let mut dropped = false;
            rules::process_observed(&live.rules, notes, msg, &mut produced, |rule| {
                report(path, Outcome::DroppedBy(rule));
                dropped = true;
            });
            if notes.orphan_release(msg, &produced) || produced.is_empty() {
                if !dropped {
                    report(path, Outcome::Suppressed);
                }
                continue;
            }
            for m in produced.drain(..) {
                if let Msg::Control {
                    channel,
                    controller: 121,
                    ..
                } = m
                {
                    // Reset All Controllers reaches every player on this destination channel.
                    for (key, _) in self.live.iter().filter(|(_, l)| l.path.to == path.to) {
                        if let Some(state) = held.get_mut(key) {
                            state.reset_controls(path.to.control_channel(channel));
                        }
                    }
                }
                if let Some((channel, controller, down)) = HeldControl::of(m) {
                    held.get_mut(key)
                        .unwrap()
                        .observe_control(channel, controller, down);
                    if !down && self.control_held(held, &path.to, channel, controller) {
                        report(path, Outcome::Suppressed);
                        continue;
                    }
                }
                report(path, Outcome::Passed(m));
            }
        }
    }

    pub(crate) fn sounding(
        &self,
        held: &BTreeMap<Key, Held>,
        from: &End,
        channel: u8,
        pitch: u8,
    ) -> bool {
        self.live.iter().any(|(key, route)| {
            route.path.from == *from
                && held
                    .get(key)
                    .is_some_and(|state| state.sounding(channel, pitch))
        })
    }

    /// Before a manual release, skip routes added since the press.
    /// Afterwards swallow the corresponding physical key-up.
    pub(crate) fn reserve_release(
        &self,
        held: &mut BTreeMap<Key, Held>,
        from: &End,
        channel: u8,
        pitch: u8,
    ) {
        for (key, route) in &self.live {
            if route.path.from == *from {
                held.entry(key.clone())
                    .or_default()
                    .reserve_release(channel, pitch);
            }
        }
    }

    pub(crate) fn released_output(
        &self,
        held: &mut BTreeMap<Key, Held>,
        to: &End,
        channel: u8,
        pitch: u8,
    ) -> bool {
        let mut removed = false;
        for (key, state) in held {
            if self.live.get(key).is_some_and(|route| route.path.to == *to) {
                removed |= state.released_output(channel, pitch);
            }
        }
        removed
    }

    fn control_held(
        &self,
        held: &BTreeMap<Key, Held>,
        to: &End,
        channel: u8,
        controller: HeldControl,
    ) -> bool {
        let channel = to.control_channel(channel);
        self.live.iter().any(|(key, route)| {
            route.path.to == *to
                && held
                    .get(key)
                    .is_some_and(|h| h.holds_control(channel, controller))
        })
    }

    /// Routes that stop or change endpoints release their notes and pedals at the
    /// original destination. On a project switch only studio routes between ports survive.
    pub fn retire(
        &self,
        next: &Table,
        project_changed: bool,
        held: &mut BTreeMap<Key, Held>,
        out: &mut Vec<(End, Msg)>,
    ) {
        self.retire_to(next, project_changed, held, |path, msg| {
            out.push((path.to.clone(), msg))
        });
    }

    pub(crate) fn retire_to(
        &self,
        next: &Table,
        project_changed: bool,
        held: &mut BTreeMap<Key, Held>,
        mut release: impl FnMut(&Path, Msg),
    ) {
        let mut retired = Vec::new();
        for (key, live) in &self.live {
            let project_note =
                matches!(key, Key::Project(_)) || matches!(live.path.to, End::Track(_));
            if let Some(new) = next.live.get(key)
                && live.path == new.path
                && !(project_changed && project_note)
            {
                if live.rules != new.rules
                    && let Some(state) = held.get_mut(key)
                {
                    retired.push((live, state.retire_rule_controls()));
                }
                continue;
            }
            if let Some(notes) = held.remove(key) {
                retired.push((live, notes));
            }
        }
        held.retain(|key, _| next.live.contains_key(key));
        let mut released_controls = BTreeSet::new();
        let surviving: BTreeSet<_> = held.keys().cloned().collect();
        for (old, mut notes) in retired {
            for (key, _) in next
                .live
                .iter()
                .filter(|(_, l)| l.path.from == old.path.from)
            {
                notes.suppress_releases_in(
                    held.entry(key.clone()).or_default(),
                    !surviving.contains(key),
                );
            }
            let mut ends = Vec::new();
            notes.release_all(&mut ends);
            for msg in ends {
                if let Some((channel, controller, _)) = HeldControl::of(msg) {
                    let output_channel = old.path.to.control_channel(channel);
                    if next.control_held(held, &old.path.to, channel, controller)
                        || !released_controls.insert((
                            old.path.to.clone(),
                            output_channel,
                            controller,
                        ))
                    {
                        continue;
                    }
                }
                release(&old.path, msg);
            }
        }
    }
}

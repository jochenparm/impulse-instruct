//! Capture the decision made for each branch of one incoming message.

use std::sync::Arc;
use std::time::Instant;

use super::{Addr, Client, Dir, End, Flow, Msg, PortNames, Routing, TRACK_CLIENT, Tap};
use crate::midi::monitor::Observed;
use crate::midi::router::{Delivery, Outcome, Revision};

fn name(names: &PortNames, client: i32, port: i32) -> Arc<str> {
    names
        .get(&(client, port))
        .map(|n| n.label.clone())
        .unwrap_or_else(|| {
            if client == TRACK_CLIENT {
                format!("Track {port}").into()
            } else {
                format!("{client}:{port}").into()
            }
        })
}

impl Routing {
    pub(super) fn midi_tap(&self, at: Instant, dir: Dir, addr: Addr, msg: Msg) -> Tap {
        Tap {
            at,
            dir,
            client: addr.client,
            port: addr.port,
            msg: Observed::Midi(msg),
            parameter: None,
            profile: self.profiles.get(&addr).cloned(),
            sysex: Vec::new(),
        }
    }

    /// Keep a record of what actually reached a port or the live event
    /// queue. The monitor can filter either direction without guessing
    /// which input caused a particular output.
    pub(super) fn route(
        &mut self,
        client: &Client,
        origin: &End,
        source: Addr,
        msg: Msg,
        when: Instant,
    ) {
        self.ride(origin, msg);
        let mut decisions = Vec::new();
        let names = &self.names;
        self.table
            .visit(&mut self.held, origin, msg, |path, outcome| {
                let destination = match &path.to {
                    End::Port(addr) => name(names, addr.client, addr.port),
                    End::Virtual(port) => Arc::from(port.as_str()),
                    End::Track(id) => name(names, TRACK_CLIENT, id.0 as i32),
                };
                decisions.push(Delivery {
                    epoch: self.epoch,
                    revision: match (path.route, &self.studio) {
                        (Some((true, _)), Some(studio)) => Revision::Studio(Arc::downgrade(studio)),
                        _ => Revision::Project(self.cursor),
                    },
                    path: path.clone(),
                    destination,
                    outcome,
                });
            });

        let mut sent = Vec::new();
        for decision in &mut decisions {
            let Outcome::Passed(m) = decision.outcome else {
                continue;
            };
            let to = &decision.path.to;
            if self.table.records(&decision.path) {
                self.record(to, m, when);
            }
            if let Some(addr) = self.transmit(client, to, m) {
                sent.push((Instant::now(), addr, m));
            } else {
                decision.outcome = Outcome::NotSent;
            }
        }

        // Preserve wire order and the actual time of each send.
        let flow = if decisions.is_empty() {
            Flow::Unrouted
        } else {
            Flow::Incoming(decisions.into())
        };
        // The wire remembers the sender. Held keys belong to the route's input,
        // which can be a virtual port shared by several senders.
        let input = self.shown(client, origin).unwrap_or(source);
        self.observe_on(self.midi_tap(when, Dir::In, source, msg), flow, input);
        for (at, addr, m) in sent {
            let from = name(&self.names, source.client, source.port);
            self.observe(self.midi_tap(at, Dir::Out, addr, m), Flow::From(from));
        }
    }
}

/// A release is valid only for this exact press, even if a key is played
/// twice on the same channel in the same project.
#[derive(Debug, PartialEq)]
pub struct HeldNote {
    pub(crate) dir: Dir,
    pub(crate) addr: Addr,
    pub(crate) channel: u8,
    pub(crate) key: u8,
    pub(crate) at: Instant,
    pub(crate) epoch: u64,
    pub(crate) name: Arc<str>,
    source: Option<End>,
}

impl Routing {
    pub(super) fn observe_note(
        &mut self,
        tap: &Tap,
        flow: &Flow,
        addr: Addr,
    ) -> Option<std::sync::Weak<HeldNote>> {
        let Observed::Midi(msg) = tap.msg else {
            return None;
        };
        match msg {
            Msg::NoteOff { channel, key, .. } => {
                self.notes.remove(&(tap.dir, addr, channel, key));
                None
            }
            Msg::Control {
                channel,
                controller: 120 | 123,
                ..
            } => {
                self.notes
                    .retain(|(dir, a, ch, _), _| (*dir, *a, *ch) != (tap.dir, addr, channel));
                None
            }
            Msg::NoteOn { channel, key, .. } => {
                let source = match flow {
                    Flow::Incoming(ds) => Some(
                        ds.iter()
                            .find(|d| {
                                matches!(
                                    d.outcome,
                                    Outcome::Passed(Msg::NoteOn { .. } | Msg::Control { .. })
                                )
                            })?
                            .path
                            .from
                            .clone(),
                    ),
                    _ if tap.dir == Dir::In => return None,
                    _ => None,
                };
                let note = Arc::new(HeldNote {
                    dir: tap.dir,
                    addr,
                    channel,
                    key,
                    at: tap.at,
                    epoch: self.epoch,
                    name: name(&self.names, addr.client, addr.port),
                    source,
                });
                let press = Arc::downgrade(&note);
                self.notes.insert((tap.dir, addr, channel, key), note);
                Some(press)
            }
            _ => None,
        }
    }

    pub(super) fn retire_notes(&mut self) {
        self.notes.retain(|_, note| {
            if let Some(from) = &note.source {
                return self
                    .table
                    .sounding(&self.held, from, note.channel, note.key);
            }
            self.names.contains_key(&(note.addr.client, note.addr.port))
        });
    }

    pub(super) fn release_note(
        &mut self,
        client: &Client,
        sounding: &mut super::Sounding,
        note: &Arc<HeldNote>,
    ) {
        let addr = note.addr;
        let key = (note.dir, addr, note.channel, note.key);
        if !self
            .notes
            .get(&key)
            .is_some_and(|live| Arc::ptr_eq(note, live))
            || note.epoch != self.epoch
            || name(&self.names, addr.client, addr.port) != note.name
        {
            return;
        }
        let off = Msg::NoteOff {
            channel: note.channel,
            key: note.key,
            velocity: 0,
        };
        if let Some(origin) = &note.source {
            self.table
                .reserve_release(&mut self.held, origin, note.channel, note.key);
            self.route(client, origin, addr, off, Instant::now());
            self.table
                .reserve_release(&mut self.held, origin, note.channel, note.key);
            return;
        }
        let to = if addr.client == TRACK_CLIENT {
            End::Track(crate::model::TrackId(addr.port as u32))
        } else if addr.client == client.client() {
            let Some((name, _)) = self.virtuals.iter().find(|(_, port)| **port == addr.port) else {
                return;
            };
            End::Virtual(name.clone())
        } else {
            if !self
                .ports
                .iter()
                .any(|port| port.output && port.addr() == addr)
            {
                return;
            }
            End::Port(addr)
        };
        if let Some(shown) = self.transmit(client, &to, off) {
            if self
                .table
                .released_output(&mut self.held, &to, note.channel, note.key)
            {
                self.record(&to, off, Instant::now());
                self.retire_notes();
            }
            sounding.retain(|(_, pitch), (to, ch)| {
                (*pitch, *to, *ch) != (note.key, addr, note.channel)
            });
            self.tap(Instant::now(), Dir::Out, shown, off);
        }
    }
}

#[test]
fn senders_to_the_same_virtual_input_share_one_press() {
    let (handle, _, _) = crate::conductor::spawn(Default::default(), Box::new(|_| true));
    let (tx, mut rx) = rtrb::RingBuffer::new(4);
    let mut routing = Routing::new(tx, handle);
    let input = Addr {
        client: 12,
        port: 3,
    };
    let mut play = |client, msg| {
        let tap = routing.midi_tap(Instant::now(), Dir::In, Addr { client, port: 0 }, msg);
        let branch = Delivery {
            epoch: routing.epoch,
            revision: Revision::Project(0),
            path: Arc::new(crate::midi::router::Path {
                route: None,
                from: End::Virtual("Keys".into()),
                to: End::Virtual("Bass".into()),
            }),
            destination: "Bass".into(),
            outcome: Outcome::Passed(msg),
        };
        routing.observe_on(tap, Flow::Incoming(vec![branch].into()), input);
        rx.pop().unwrap().press
    };
    let on = Msg::NoteOn {
        channel: 2,
        key: 60,
        velocity: 98,
    };
    let first = play(22, on).unwrap();
    let next = play(23, on).unwrap();
    assert!(first.upgrade().is_none());
    assert_eq!(next.upgrade().unwrap().addr, input);
    play(
        22,
        Msg::NoteOff {
            channel: 2,
            key: 60,
            velocity: 0,
        },
    );
    assert!(next.upgrade().is_none());
}

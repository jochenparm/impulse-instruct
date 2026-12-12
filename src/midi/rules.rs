//! What a route's rules do to the messages it carries.  Pure: the same
//! rules, held notes and message always give the same messages.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::model::routing::{Action, Msg, Rule};

/// The notes and pedals a route must release before going away.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Held {
    /// What each note-on became, so its note-off can follow even after a rule edit.
    notes: HashMap<(u8, u8), Vec<Msg>>,
    /// Source controllers whose next up belongs to this route or to its predecessor.
    pedal_inputs: BTreeMap<(u8, u8), PedalOwner>,
    /// Pedals this route actually sent down, after applying the rules.
    pedals: BTreeSet<(u8, u8)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PedalOwner {
    Physical,
    PlayedPedal,
    Retired,
}

/// Sustain, sostenuto and Hold 2 switch at 64; keep the exact live value.
pub(super) fn pedal(msg: Msg) -> Option<(u8, u8, u8)> {
    match msg {
        Msg::Control {
            channel,
            controller: controller @ (64 | 66 | 69),
            value,
        } => Some((channel, controller, value)),
        _ => None,
    }
}

impl Held {
    pub fn is_empty(&self) -> bool {
        self.notes.values().all(Vec::is_empty) && self.pedals.is_empty()
    }

    pub(super) fn holds(&self, channel: u8, key: u8) -> bool {
        self.notes.contains_key(&(channel, key))
    }

    /// A successor ignores retired keys' physical releases. A continuing route
    /// still receives its controllers, even if it used them for something else.
    pub(super) fn suppress_releases_in(&self, successor: &mut Self, new_route: bool) {
        for &note in self.notes.keys() {
            successor.notes.entry(note).or_default();
        }
        if new_route {
            for &input in self.pedal_inputs.keys() {
                successor.pedal_inputs.insert(input, PedalOwner::Retired);
            }
        }
    }

    /// A physical controller that played a pedal can outlive its route.
    pub(super) fn orphan_pedal_up(&mut self, input: Msg, produced: &[Msg]) -> bool {
        let Msg::Control {
            channel,
            controller,
            value,
        } = input
        else {
            return false;
        };
        let key = (channel, controller);
        if value < 64 {
            return self.pedal_inputs.remove(&key) == Some(PedalOwner::Retired);
        }
        if produced
            .iter()
            .any(|&m| matches!(pedal(m), Some((_, _, 64..))))
        {
            self.pedal_inputs.insert(key, PedalOwner::PlayedPedal);
        } else if pedal(input).is_some() || self.pedal_inputs.contains_key(&key) {
            self.pedal_inputs.insert(key, PedalOwner::Physical);
        }
        false
    }

    /// New rules may remap or drop a controller's eventual up. Notes keep their
    /// original outputs until key-up, including pedals gated by those notes.
    pub(super) fn retire_rule_pedals(&mut self) -> Self {
        let mut retired = Self {
            pedals: std::mem::take(&mut self.pedals),
            ..Self::default()
        };
        for &msg in self.notes.values().flatten() {
            if let Some((ch, cc, 64..)) = pedal(msg)
                && retired.pedals.remove(&(ch, cc))
            {
                self.pedals.insert((ch, cc));
            }
        }
        for owner in self.pedal_inputs.values_mut() {
            if *owner == PedalOwner::PlayedPedal {
                *owner = PedalOwner::Retired;
            }
        }
        retired
    }

    pub(super) fn observe_pedal(&mut self, channel: u8, controller: u8, value: u8) {
        if value >= 64 {
            self.pedals.insert((channel, controller));
        } else {
            self.pedals.remove(&(channel, controller));
        }
    }

    pub(super) fn reset_pedals(&mut self, channel: Option<u8>) {
        self.pedals
            .retain(|&(ch, _)| channel.is_some_and(|target| target != ch));
    }

    pub(super) fn holds_pedal(&self, channel: Option<u8>, controller: u8) -> bool {
        match channel {
            Some(ch) => self.pedals.contains(&(ch, controller)),
            None => self.pedals.iter().any(|&(_, cc)| cc == controller),
        }
    }

    /// End the route's held notes and any pedals still down after their releases.
    pub fn release_all(&mut self, out: &mut Vec<Msg>) {
        let mut held: Vec<_> = self.notes.drain().collect();
        held.sort_by_key(|(at, _)| *at);
        let start = out.len();
        for (_, became) in held {
            release(&became, 0, out);
        }
        // A note-to-controller rule can already have released a pedal here.
        for &msg in &out[start..] {
            if let Some((channel, controller, _)) = pedal(msg) {
                self.pedals.remove(&(channel, controller));
            }
        }
        out.extend(
            std::mem::take(&mut self.pedals)
                .into_iter()
                .map(|(channel, controller)| Msg::Control {
                    channel,
                    controller,
                    value: 0,
                }),
        );
        self.pedal_inputs.clear();
    }
}

/// The messages that end what a note-on became.
fn release(became: &[Msg], velocity: u8, out: &mut Vec<Msg>) {
    for msg in became {
        match *msg {
            Msg::NoteOn { channel, key, .. } => out.push(Msg::NoteOff {
                channel,
                key,
                velocity,
            }),
            Msg::Control {
                channel,
                controller,
                ..
            } => out.push(Msg::Control {
                channel,
                controller,
                value: 0,
            }),
            _ => {}
        }
    }
}

/// Run `msg` through `rules`, in order: a rule whose match takes a message
/// applies its actions to it, and every message one rule lets through goes
/// on to the next.  A note-off whose note-on came through ends whatever
/// that note-on became.
pub fn process(rules: &[Rule], held: &mut Held, msg: Msg, out: &mut Vec<Msg>) {
    if let Msg::NoteOff {
        channel,
        key,
        velocity,
    } = msg
        && let Some(became) = held.notes.remove(&(channel, key))
    {
        release(&became, velocity, out);
        return;
    }
    let mut msgs = vec![msg];
    for rule in rules {
        let mut next = Vec::with_capacity(msgs.len());
        for msg in msgs {
            if !rule.when.matches(&msg) {
                next.push(msg);
                continue;
            }
            let mut now = vec![msg];
            for action in &rule.then {
                now = now.into_iter().flat_map(|m| apply(action, m)).collect();
            }
            next.extend(now);
        }
        msgs = next;
    }
    if let Msg::NoteOn { channel, key, .. } = msg {
        // Kept even when empty: the note-off of a dropped note is dropped.
        let sounding = msgs
            .iter()
            .filter(|m| matches!(m, Msg::NoteOn { .. } | Msg::Control { .. }));
        held.notes
            .entry((channel, key))
            .or_default()
            .extend(sounding);
    }
    out.extend(msgs);
}

/// One action on one message.
pub fn apply(action: &Action, msg: Msg) -> Vec<Msg> {
    match *action {
        Action::Drop => vec![],
        Action::Channel { channel } => vec![msg.on_channel(channel)],
        Action::Transpose { semitones } => match msg.key() {
            Some(key) => match u8::try_from(i16::from(key) + i16::from(semitones)) {
                Ok(to) if to <= 127 => vec![with_key(msg, to)],
                _ => vec![],
            },
            None => vec![msg],
        },
        Action::MapNote { from, to } => match msg.key() {
            Some(key) if key == from => vec![with_key(msg, to & 0x7F)],
            _ => vec![msg],
        },
        Action::Velocity { min, max, gamma } => match msg {
            Msg::NoteOn {
                channel,
                key,
                velocity,
            } => {
                let (lo, hi) = (f64::from(min.min(127)), f64::from(max.min(127)));
                let curve = (f64::from(velocity) / 127.0).powf(f64::from(gamma.max(0.01)));
                let velocity = (lo + (hi - lo) * curve).round().clamp(1.0, 127.0) as u8;
                vec![Msg::NoteOn {
                    channel,
                    key,
                    velocity,
                }]
            }
            other => vec![other],
        },
        Action::ToControl { controller } => match (msg.channel(), msg) {
            (Some(channel), Msg::NoteOff { .. }) => vec![Msg::Control {
                channel,
                controller: controller & 0x7F,
                value: 0,
            }],
            (Some(channel), _) => vec![Msg::Control {
                channel,
                controller: controller & 0x7F,
                value: msg.amount().unwrap_or(0),
            }],
            (None, _) => vec![msg],
        },
        Action::ToNote { key } => match (msg.channel(), msg) {
            (_, Msg::NoteOn { .. } | Msg::NoteOff { .. }) | (None, _) => vec![msg],
            (Some(channel), _) => match msg.amount().unwrap_or(0) {
                0 => vec![Msg::NoteOff {
                    channel,
                    key: key & 0x7F,
                    velocity: 0,
                }],
                velocity => vec![Msg::NoteOn {
                    channel,
                    key: key & 0x7F,
                    velocity,
                }],
            },
        },
        Action::ToPitchBend => match msg {
            Msg::Control { channel, value, .. }
            | Msg::ChannelPressure { channel, value }
            | Msg::PolyPressure { channel, value, .. } => vec![Msg::PitchBend {
                channel,
                value: (i16::from(value) * 129 - 8192).min(8191),
            }],
            other => vec![other],
        },
        Action::ToProgram => match msg {
            Msg::NoteOn { channel, key, .. } => vec![Msg::Program {
                channel,
                program: key,
            }],
            Msg::NoteOff { .. } => vec![],
            Msg::Control { channel, value, .. } | Msg::ChannelPressure { channel, value } => {
                vec![Msg::Program {
                    channel,
                    program: value,
                }]
            }
            other => vec![other],
        },
        Action::ToNrpn { parameter } => match (msg.channel(), msg.amount()) {
            (Some(channel), Some(value)) => {
                let value = match msg {
                    Msg::NoteOff { .. } => 0,
                    _ => value,
                };
                let control = |controller, value| Msg::Control {
                    channel,
                    controller,
                    value,
                };
                let parameter = parameter & 0x3FFF;
                vec![
                    control(99, (parameter >> 7) as u8),
                    control(98, (parameter & 0x7F) as u8),
                    control(6, value),
                    control(38, 0),
                ]
            }
            _ => vec![msg],
        },
        Action::Emit { message } => vec![msg, message],
    }
}

/// A note or poly pressure on another key.
fn with_key(msg: Msg, key: u8) -> Msg {
    match msg {
        Msg::NoteOn {
            channel, velocity, ..
        } => Msg::NoteOn {
            channel,
            key,
            velocity,
        },
        Msg::NoteOff {
            channel, velocity, ..
        } => Msg::NoteOff {
            channel,
            key,
            velocity,
        },
        Msg::PolyPressure { channel, value, .. } => Msg::PolyPressure {
            channel,
            key,
            value,
        },
        other => other,
    }
}

//! What a route's rules do to the messages it carries.  Pure: the same
//! rules, held notes and message always give the same messages.

use std::collections::HashMap;

use crate::model::routing::{Action, Msg, Rule};

/// What each sounding note's note-on became, by the channel and key it
/// came in on, so its note-off can follow it whatever the rules say by
/// then (and no edit leaves a note hanging).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Held(HashMap<(u8, u8), Vec<Msg>>);

impl Held {
    pub fn is_empty(&self) -> bool {
        self.0.values().all(Vec::is_empty)
    }

    pub(super) fn holds(&self, channel: u8, key: u8) -> bool {
        self.0.contains_key(&(channel, key))
    }

    /// The old route is releasing these keys. A successor ignores their physical
    /// key-ups unless it already holds notes of its own for them.
    pub(super) fn suppress_releases_in(&self, successor: &mut Self) {
        for &note in self.0.keys() {
            successor.0.entry(note).or_default();
        }
    }

    /// End every held note: what a route sends when it goes away.
    pub fn release_all(&mut self, out: &mut Vec<Msg>) {
        let mut held: Vec<_> = self.0.drain().collect();
        held.sort_by_key(|(at, _)| *at);
        for (_, became) in held {
            release(&became, 0, out);
        }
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
        && let Some(became) = held.0.remove(&(channel, key))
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
        held.0.entry((channel, key)).or_default().extend(sounding);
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

//! Resolve monitor captions from the path taken by the original event.
use super::{Msg, Observed, describe, key_name};
use crate::midi::monitor::Flow;
use crate::midi::router::Outcome;

/// A sweep can change value, but its destination, mapping and result
/// must stay the same. A filtered-out message can still break a run.
pub(super) fn same(a: &Flow, b: &Flow) -> bool {
    match (a, b) {
        (Flow::Direct, Flow::Direct)
        | (Flow::Unrouted, Flow::Unrouted)
        | (Flow::Profile, Flow::Profile) => true,
        (Flow::From(a), Flow::From(b)) => a == b,
        (Flow::Incoming(a), Flow::Incoming(b)) => {
            a.len() == b.len()
                && a.iter().zip(b.iter()).all(|(a, b)| {
                    a.epoch == b.epoch
                        && a.revision == b.revision
                        && a.path == b.path
                        && a.destination == b.destination
                        && match (a.outcome, b.outcome) {
                            (
                                Outcome::Passed(Msg::Control {
                                    channel: ch1,
                                    controller: cc1,
                                    ..
                                }),
                                Outcome::Passed(Msg::Control {
                                    channel: ch2,
                                    controller: cc2,
                                    ..
                                }),
                            ) => ch1 == ch2 && cc1 == cc2,
                            (x, y) => x == y,
                        }
                })
        }
        _ => false,
    }
}

fn change(before: Msg, after: Msg) -> String {
    if before == after {
        return String::new();
    }
    let ch = match after.channel() {
        Some(n) if after.channel() != before.channel() => format!(" on channel {}", n + 1),
        _ => String::new(),
    };
    let detail = match (before, after) {
        (Msg::NoteOn { velocity: v, .. }, Msg::NoteOn { key, velocity, .. }) if v != velocity => {
            format!(" as {}, velocity {velocity}", key_name(key))
        }
        (a, Msg::NoteOn { key, .. } | Msg::NoteOff { key, .. } | Msg::PolyPressure { key, .. })
            if a.kind() == after.kind() && a.key() != Some(key) =>
        {
            format!(" as {}", key_name(key))
        }
        (
            Msg::Control {
                controller: c,
                value: v,
                ..
            },
            Msg::Control {
                controller, value, ..
            },
        ) => {
            let number = if c != controller {
                format!(" as controller {controller}")
            } else {
                String::new()
            };
            let amount = if v != value {
                format!(" at {value}")
            } else {
                String::new()
            };
            number + &amount
        }
        (a, b) if a.channel().is_some() && a.on_channel(b.channel().unwrap_or_default()) == b => {
            String::new()
        }
        _ => {
            return format!(
                " as {}",
                describe(&after)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            );
        }
    };
    detail + &ch
}

pub(super) fn label(flow: &Flow, msg: Observed) -> String {
    match (flow, msg) {
        (Flow::Direct, _) => String::new(),
        (Flow::From(name), _) => format!("from {name}"),
        (Flow::Profile, _) => "Device profile".into(),
        (Flow::Incoming(entries), Observed::Midi(input)) if !entries.is_empty() => entries
            .iter()
            .map(|d| {
                let to = &d.destination;
                match d.outcome {
                    Outcome::Passed(out) => format!("to {to}{}", change(input, out)),
                    Outcome::DroppedBy(rule) => format!("dropped by rule {rule} to {to}"),
                    Outcome::Suppressed => format!("release suppressed to {to}"),
                    Outcome::NotSent => format!("not sent to {to}"),
                }
            })
            .collect::<Vec<_>>()
            .join(" · "),
        (Flow::Incoming(_) | Flow::Unrouted, _) => "No active route".into(),
    }
}

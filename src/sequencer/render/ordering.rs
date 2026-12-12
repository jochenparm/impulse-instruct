//! Ordering local to the render buffer. The public event and the MIDI wire
//! do not need to carry a live key's position in the input queue.

use super::{EventKind, Msg, OutEvent};

#[derive(Clone, Copy)]
pub(super) struct Queued {
    pub(super) event: OutEvent,
    order: usize,
}

impl From<OutEvent> for Queued {
    fn from(event: OutEvent) -> Self {
        Self { event, order: 0 }
    }
}

impl Queued {
    pub(super) fn live(event: OutEvent, index: usize) -> Self {
        Self {
            event,
            order: index + 1,
        }
    }

    /// Keep a leading release ahead of parameter changes and sequenced
    /// retriggers. Once the key is pressed in this frame, its subsequent
    /// edges must stay with that press, even if admission favoured key-ups.
    pub(super) fn order_live(list: &mut [Self]) {
        let key = |entry: &Self| {
            let e = entry.event;
            let pitch = match e.kind {
                EventKind::NoteOn { pitch, .. } | EventKind::NoteOff { pitch } => pitch,
                _ => return None,
            };
            Some((e.frame, e.track, pitch))
        };
        list.sort_unstable_by_key(|entry| (key(entry), entry.order));
        let mut pressed = None;
        for entry in list {
            if entry.order == 0 {
                continue;
            }
            if matches!(entry.event.kind, EventKind::NoteOn { .. }) {
                pressed = key(entry);
            } else if key(entry) != pressed {
                entry.order = 0;
            }
        }
    }

    pub(super) fn sort(list: &mut [Self]) {
        list.sort_unstable_by_key(|entry| {
            let e = entry.event;
            let (rank, order) = match e.kind {
                EventKind::NoteOff { pitch } if entry.order == 0 => (0, usize::from(pitch)),
                EventKind::ModParam { value: None, .. } | EventKind::ModCc { value: None, .. } => {
                    (1, 0)
                }
                EventKind::Param { .. } => (2, 0),
                EventKind::Expression(expression) => {
                    let rank = match expression.message {
                        Msg::Control { controller: 0, .. } => 3,
                        Msg::Control { controller: 32, .. } => 4,
                        Msg::Program { .. } => 5,
                        _ => 6,
                    };
                    (rank, expression.order)
                }
                EventKind::ModParam { value: Some(_), .. }
                | EventKind::ModCc { value: Some(_), .. } => (6, 0),
                EventKind::NoteOn { pitch, .. } | EventKind::NoteOff { pitch } => {
                    (7, usize::from(pitch))
                }
            };
            (e.frame, rank, e.track, order, entry.order)
        });
    }
}

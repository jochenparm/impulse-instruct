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
    /// retriggers. Channel releases can separate presses of different keys,
    /// so recover arrival order per track after admission favoured key-ups.
    pub(super) fn order_live(list: &mut [Self]) {
        let target = |e: &Self| (e.event.frame, e.event.track);
        list.sort_unstable_by_key(|e| (target(e), e.order));
        for group in list.chunk_by_mut(|a, b| target(a) == target(b)) {
            let mut keys = [false; 256];
            let mut pressed = false;
            for entry in group.iter_mut().filter(|e| e.order != 0) {
                match &mut entry.event.kind {
                    EventKind::NoteOn { pitch, .. } => {
                        keys[usize::from(*pitch)] = true;
                        pressed = true;
                    }
                    EventKind::NoteOff { pitch } if !keys[usize::from(*pitch)] => entry.order = 0,
                    EventKind::Expression(e) if !pressed => {
                        e.order = entry.order - 1;
                        entry.order = 0;
                    }
                    _ => {}
                }
            }
        }
    }

    pub(super) fn sort(list: &mut [Self]) {
        list.sort_unstable_by_key(|entry| {
            let e = entry.event;
            let (rank, order) = match e.kind {
                _ if entry.order != 0 => (8, 0),
                EventKind::NoteOff { pitch } => (0, usize::from(pitch)),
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
                EventKind::NoteOn { pitch, .. } => (7, usize::from(pitch)),
            };
            (e.frame, rank, e.track, order, entry.order)
        });
    }
}

#[test]
fn a_full_release_backlog_never_grows_on_the_audio_thread() {
    use super::{Events, MAX_SOUNDING, TrackId};
    let up = OutEvent {
        frame: 0,
        track: TrackId(0),
        kind: EventKind::NoteOff { pitch: 60 },
    };
    let mut out = Events::with_capacity(1);
    out.set_mix_plan(1);
    out.plan_offs.resize(MAX_SOUNDING, up);
    out.retired.push((1, up));
    out.add(up);
    out.sort();
    assert_eq!(out.for_mix_plan(1, 1, None), &[up]);
    assert_eq!(out.dropped, 1);
    assert_eq!(out.plan_offs.capacity(), MAX_SOUNDING);
    out.clear();
    assert_eq!(out.for_mix_plan(1, 1, None), &[up]);
    assert_eq!(out.plan_offs.len(), MAX_SOUNDING - 1);
}

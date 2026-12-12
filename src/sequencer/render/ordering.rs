//! Ordering local to the render buffer. The public event and the MIDI wire
//! do not need to carry a live key's position in the input queue.

use super::{EventKind, Msg, OutEvent};

const EXPRESSION: u8 = 7;
const CLIP_ATTACK: u8 = 8;
const LIVE_NOTE: u8 = 9;

#[derive(Clone, Copy)]
pub(super) struct Queued {
    pub(super) event: OutEvent,
    /// State from strictly before the cursor, delivered on the first frame.
    pub(super) restored: bool,
    /// Bank bytes selected between this chased program and the seek point.
    pub(super) bank_after: [Option<u8>; 2],
    order: usize,
    segment: usize,
    floor: u8,
}

impl From<OutEvent> for Queued {
    fn from(event: OutEvent) -> Self {
        Self {
            event,
            restored: false,
            bank_after: [None; 2],
            order: 0,
            segment: 0,
            floor: 0,
        }
    }
}

impl Queued {
    pub(super) fn is_live(&self) -> bool {
        self.order != 0
    }

    pub(super) fn live(event: OutEvent, index: usize) -> Self {
        Self {
            order: index + 1,
            ..event.into()
        }
    }

    /// Keep a leading release ahead of parameter changes and sequenced
    /// retriggers. Channel releases can separate presses of different keys,
    /// so recover arrival order per track after admission favoured key-ups.
    fn order_live(list: &mut [Self]) {
        let target = |e: &Self| (e.event.frame, e.event.track);
        list.sort_unstable_by_key(|e| (target(e), e.order));
        for group in list.chunk_by_mut(|a, b| target(a) == target(b)) {
            let mut keys = [false; 256];
            let mut pressed = false;
            let mut after_pedal = false;
            let mut segment = 0;
            let mut floor = 0;
            for entry in group.iter_mut().filter(|e| e.order != 0) {
                match entry.event.kind {
                    EventKind::NoteOn { pitch, .. } => {
                        keys[usize::from(pitch)] = true;
                        pressed = true;
                    }
                    EventKind::Expression(e) if e.message.pedal().is_some() => after_pedal = true,
                    EventKind::NoteOff { pitch } if !keys[usize::from(pitch)] && !after_pedal => {
                        // The envelope pass sorts before all pedals have been admitted.
                        entry.floor = 0;
                        entry.segment = 0;
                        continue;
                    }
                    _ => {}
                }
                // A pedal or bank change after a tap must stay after its lift.
                let cut = entry.event.kind.ends_all_notes()
                    || matches!(entry.event.kind, EventKind::NoteOff { .. });
                if cut {
                    segment += 1;
                    floor = if pressed { LIVE_NOTE } else { EXPRESSION };
                }
                entry.segment = segment;
                entry.floor = floor;
                segment += usize::from(cut);
            }
            // Only a live tap or cut can kill a simultaneous clip attack.
            if floor == LIVE_NOTE {
                for entry in group.iter_mut().take_while(|e| e.order == 0) {
                    if matches!(entry.event.kind, EventKind::NoteOn { .. }) {
                        entry.floor = LIVE_NOTE + 1;
                    }
                }
            }
        }
    }

    pub(super) fn sort(list: &mut [Self]) {
        // The modulation pass can see the keys before the less urgent
        // controller changes are admitted to the final event list.
        if list.iter().any(|e| {
            e.order != 0
                && (e.event.kind.ends_all_notes()
                    || matches!(e.event.kind, EventKind::NoteOff { .. }))
        }) {
            Self::order_live(list);
        }
        Self::sort_wire(list);
    }

    pub(super) fn sort_wire(list: &mut [Self]) {
        list.sort_unstable_by_key(|entry| {
            let e = entry.event;
            let (rank, order) = match e.kind {
                EventKind::NoteOn { .. } if entry.order != 0 => (LIVE_NOTE, 0),
                // A pedal can precede a lift without moving it behind a retrigger.
                EventKind::NoteOff { pitch } => (entry.floor, usize::from(pitch)),
                EventKind::ModParam { value: None, .. } | EventKind::ModCc { value: None, .. } => {
                    (4, 0)
                }
                EventKind::Param { .. } => (5, 0),
                EventKind::ModParam { value: Some(_), .. } => (6, 0),
                EventKind::Expression(expression) => {
                    let rank = match expression.message {
                        Msg::Control { controller: 0, .. } => 1,
                        Msg::Control { controller: 32, .. } => 2,
                        Msg::Program { .. } => 3,
                        _ => EXPRESSION,
                    };
                    (rank, expression.order)
                }
                EventKind::ModCc { value: Some(_), .. } => (EXPRESSION, 0),
                EventKind::NoteOn { pitch, .. } => (CLIP_ATTACK, usize::from(pitch)),
            };
            // End old notes, restore the previous sound, then play this frame.
            let phase = match rank {
                0 => 0,
                _ if entry.restored => 1,
                _ => 2,
            };
            (
                e.frame,
                phase,
                rank.max(entry.floor),
                e.track,
                entry.segment,
                rank,
                order,
                entry.order,
            )
        });
    }
}

#[test]
fn saturated_release_queues_count_the_loss_without_growing() {
    use super::{ClipId, Events, RenderState, Sounding, TrackId, note_off};

    let held = Sounding {
        track: TrackId(0),
        clip: ClipId(1),
        launch: 0,
        pitch: 60,
        end: 1.0,
    };
    let mut state = RenderState {
        pending_offs: Vec::new(),
        ..Default::default()
    };
    let mut out = Events::with_capacity(0);
    state.sounding.push(held);
    note_off(&mut state, 0, 0, &mut out);
    assert_eq!(state.pending_offs.capacity(), 0);
    assert_eq!(out.dropped, 1);
    state.sounding.push(held);
    out.retired = Vec::new();
    state.enter_project(1, 0, &mut out);
    assert_eq!(out.retired.capacity(), 0);
    assert_eq!(out.dropped, 2);
}

#[test]
fn a_full_release_backlog_never_grows_on_the_audio_thread() {
    use super::{Events, MAX_RELEASES, TrackId};
    let up = OutEvent {
        frame: 0,
        track: TrackId(0),
        kind: EventKind::NoteOff { pitch: 60 },
    };
    let mut out = Events::with_capacity(1);
    out.set_mix_plan(1);
    out.plan_offs.resize(MAX_RELEASES, up);
    out.retired.push((1, up));
    out.add(up);
    out.sort();
    assert_eq!(out.for_mix_plan(1, 1, None), &[up]);
    assert_eq!(out.dropped, 1);
    assert_eq!(out.plan_offs.capacity(), MAX_RELEASES);
    out.clear();
    assert_eq!(out.for_mix_plan(1, 1, None), &[up]);
    assert_eq!(out.plan_offs.len(), MAX_RELEASES - 1);
}

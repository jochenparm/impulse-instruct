//! Convert the track's rendered notes and song position into plugin and MIDI controls.

use super::{
    EventKind, Events, MAX_SOUNDING, ModTarget, Modulation, OutEvent, PlaybackSnapshot, Span,
    TrackId,
};
use crate::model::modulation::{NoteGate, Shape};

#[derive(Clone, Copy)]
struct Held {
    track: TrackId,
    keys: [u8; 128],
    gate: NoteGate,
}

fn gate_event(kind: EventKind) -> bool {
    matches!(kind, EventKind::NoteOn { .. } | EventKind::NoteOff { .. }) || kind.ends_all_notes()
}

fn edge(held: Option<Held>, event: OutEvent, tick: f64) -> Option<Held> {
    match event.kind {
        EventKind::NoteOn { pitch, .. } if pitch < 128 => {
            let gate = NoteGate {
                triggered_at: tick,
                released_at: None,
            };
            let mut h = held.unwrap_or(Held {
                track: event.track,
                keys: [0; 128],
                gate,
            });
            let count = &mut h.keys[usize::from(pitch)];
            *count = count.saturating_add(1);
            h.gate = gate;
            Some(h)
        }
        EventKind::NoteOff { pitch } if pitch < 128 => held.map(|mut h| {
            let count = &mut h.keys[usize::from(pitch)];
            *count = count.saturating_sub(1);
            if h.keys == [0; 128] && h.gate.released_at.is_none() {
                h.gate.released_at = Some(tick);
            }
            h
        }),
        kind if kind.ends_all_notes() => held.map(|mut h| {
            h.keys.fill(0);
            h.gate.released_at.get_or_insert(tick);
            h
        }),
        _ => held,
    }
}

pub(super) struct Gates(Vec<Held>);

impl Default for Gates {
    fn default() -> Self {
        Self(Vec::with_capacity(MAX_SOUNDING))
    }
}

impl Gates {
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    pub(super) fn active(&self) -> bool {
        !self.0.is_empty()
    }

    /// The note slice belongs to this piece, including any release at its first
    /// frame and routed live notes. Read it in playback order, before appending
    /// control events to the same fixed-capacity buffer.
    pub(super) fn render(
        &mut self,
        snap: &PlaybackSnapshot,
        span: &Span,
        first: &mut usize,
        out: &mut Events,
        playing: bool,
    ) {
        if snap.modulators.is_empty() {
            self.clear();
            *first = out.list.len();
            return;
        }
        let notes = *first..out.list.len();
        let envelopes = snap
            .modulators
            .iter()
            .any(|m| m.modulator.shape == Shape::Envelope);
        if envelopes {
            super::Queued::sort(&mut out.list[notes.clone()]);
        }
        for lane in &snap.modulators {
            let m = &lane.modulator;
            if m.shape != Shape::Envelope {
                if playing {
                    periodic(lane, snap, span, out);
                }
                continue;
            }
            let mut held = self.0.iter().find(|h| h.track == lane.track).copied();
            let mut cursor = span.frame;
            for i in notes.clone() {
                let event = out.list[i].event;
                if event.track != lane.track || !gate_event(event.kind) {
                    continue;
                }
                envelope(lane, held, span, cursor, event.frame, playing, out);
                held = edge(held, event, span.tick_of(event.frame));
                cursor = event.frame;
            }
            envelope(lane, held, span, cursor, span.end, playing, out);
        }
        if envelopes {
            for i in notes {
                let e = out.list[i].event;
                if !gate_event(e.kind) {
                    continue;
                }
                if let Some(h) = self.0.iter_mut().find(|h| h.track == e.track) {
                    *h = edge(Some(*h), e, span.tick_of(e.frame)).unwrap();
                } else if self.0.len() < self.0.capacity()
                    && snap
                        .modulators
                        .iter()
                        .any(|m| m.track == e.track && m.modulator.shape == Shape::Envelope)
                    && let Some(h) = edge(None, e, span.tick_of(e.frame))
                {
                    self.0.push(h);
                }
            }
        }
        self.0.retain(|h| {
            snap.modulators.iter().any(|m| {
                m.track == h.track
                    && m.modulator.shape == Shape::Envelope
                    && h.gate.released_at.is_none_or(|off| {
                        off + f64::from(m.modulator.envelope.release_ticks) >= span.from
                    })
            })
        });
        *first = out.list.len();
    }
}

/// The original LFO phase runs continuously. Held sequences address song
/// positions, so revisiting a position in an arrangement recalls its level.
fn periodic(lane: &Modulation, snap: &PlaybackSnapshot, span: &Span, out: &mut Events) {
    let m = &lane.modulator;
    if !matches!(m.shape, Shape::Step | Shape::Random) {
        emit(lane, Some(m.value_at(span.from)), span.frame, out);
        return;
    }
    let whole = span.from.floor();
    let local = snap
        .song
        .as_ref()
        .and_then(|s| s.position(whole as u64))
        .map_or(span.from, |t| t as f64 + (span.from - whole));
    let offset = span.from - local;
    emit(lane, Some(m.value_at(local)), span.frame, out);
    let period = f64::from(m.period_ticks);
    let mut boundary = ((local / period).floor() + 1.) * period;
    while boundary < span.to - offset && out.controls.len() < out.controls.capacity() {
        let frame = span.control_frame(boundary + offset);
        if frame < span.end {
            emit(lane, Some(m.value_at(boundary)), frame, out);
        }
        let next = boundary + period;
        if next <= boundary {
            break;
        }
        boundary = next;
    }
}

/// Sample the envelope at its edges, at phase endpoints and on a four-tick
/// grid during ramps. The grid belongs to the song, independent of block size.
fn envelope(
    lane: &Modulation,
    held: Option<Held>,
    span: &Span,
    from: u32,
    to: u32,
    playing: bool,
    out: &mut Events,
) {
    if from >= to || (!playing && held.is_none()) {
        return;
    }
    let m = &lane.modulator;
    let Some(gate) = held.map(|h| h.gate) else {
        emit(lane, Some(m.min), from, out);
        return;
    };
    let e = &m.envelope;
    let attack = gate.triggered_at + f64::from(e.attack_ticks);
    let decay = attack + f64::from(e.decay_ticks);
    let release = gate.released_at.map(|off| off + f64::from(e.release_ticks));
    let end = span.tick_of(to).min(span.to);
    let mut at = span.tick_of(from);
    // Reproduce the most recent control point on entry, even when a callback
    // starts in the middle of a ramp. Callback sizes cannot change the curve.
    let points = [
        Some(gate.triggered_at),
        Some(attack),
        Some(decay),
        gate.released_at,
        release,
    ];
    let valid = |t: f64| gate.released_at.is_none_or(|off| t <= off) || Some(t) == release;
    let previous = points
        .into_iter()
        .flatten()
        .filter(|&t| t <= at && valid(t))
        .fold((at / 4.0).floor() * 4.0, f64::max);
    emit(
        lane,
        Some(m.value_with_gate(previous, Some(gate))),
        from,
        out,
    );
    while out.controls.len() < out.controls.capacity() {
        let grid = ((at / 4.0).floor() + 1.0) * 4.0;
        let next = points
            .into_iter()
            .flatten()
            .filter(|&t| t > at && valid(t))
            .fold(f64::INFINITY, f64::min);
        let next = if grid > at && grid < release.unwrap_or(decay) {
            next.min(grid)
        } else {
            next
        };
        if next >= end {
            break;
        }
        let frame = span.control_frame(next);
        if frame < to {
            emit(lane, Some(m.value_with_gate(next, Some(gate))), frame, out);
        }
        at = next;
    }
}

fn emit(lane: &Modulation, value: Option<f64>, frame: u32, out: &mut Events) {
    let kind = match lane.target {
        ModTarget::Param { insert, id } => EventKind::ModParam { insert, id, value },
        ModTarget::Cc { controller } => EventKind::ModCc {
            controller,
            value: value.map(|v| v.round() as u8),
        },
    };
    let event = OutEvent {
        frame,
        track: lane.track,
        kind,
    };
    if value.is_none() {
        out.push(event);
    } else if out.controls.len() < out.controls.capacity() {
        out.controls.push(event);
    } else {
        out.dropped += 1;
    }
}

pub(super) fn release(
    snap: &PlaybackSnapshot,
    next: Option<&PlaybackSnapshot>,
    frame: u32,
    out: &mut Events,
) {
    for lane in &snap.modulators {
        if !next.is_some_and(|s| {
            s.modulators
                .iter()
                .any(|m| m.track == lane.track && m.target == lane.target)
        }) {
            emit(lane, None, frame, out);
        }
    }
}

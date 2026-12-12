//! Sample only the part of a lane that falls inside this block.
use std::ops::Range;

use super::{EventKind, Events, Msg, OutEvent, Span, TrackPlay};
use crate::model::{MidiLane, MidiPoint, MidiShape};

const RAMP_TICKS: u32 = 30;

fn message(lane: MidiLane, value: i16) -> Msg {
    let channel = 0;
    match lane {
        MidiLane::PitchBend => Msg::PitchBend { channel, value },
        MidiLane::Control { controller } => Msg::Control {
            channel,
            controller,
            value: value as u8,
        },
        MidiLane::Program => Msg::Program {
            channel,
            program: value as u8,
        },
        MidiLane::PolyPressure { key } => Msg::PolyPressure {
            channel,
            key,
            value: value as u8,
        },
        MidiLane::ChannelPressure => Msg::ChannelPressure {
            channel,
            value: value as u8,
        },
    }
}

pub(super) fn render(
    track: &TrackPlay,
    origin: f64,
    window: Range<f64>,
    chase: bool,
    span: &Span,
    out: &mut Events,
) {
    for (&lane, points) in track.midi.iter() {
        sample(points, &window, chase, |tick, value| {
            out.add(OutEvent {
                frame: span.frame_of(origin + tick),
                track: track.track,
                kind: EventKind::from_midi(message(lane, value)).unwrap(),
            });
        });
    }
}

fn sample(points: &[MidiPoint], window: &Range<f64>, chase: bool, mut send: impl FnMut(f64, i16)) {
    // At a seek an event exactly on the cursor belongs to the chase.
    let begin = if chase {
        (window.start.floor() as u32).saturating_add(1)
    } else {
        window.start.ceil() as u32
    };
    let end = window.end.ceil() as u32;
    let first = points.partition_point(|p| p.tick < begin);
    let mut previous = None;
    for i in first.saturating_sub(1)..points.len() {
        let point = points[i];
        if point.tick >= end {
            break;
        }
        let next = points
            .get(i + 1)
            .filter(|_| point.shape == MidiShape::Linear);
        let limit = next.map_or(end, |p| p.tick.min(end));
        // Include the last sample before the block for chasing and deduplication.
        // Preserve the grid of the original line across a split.
        let line = next.map(|p| point.line(*p));
        let phase = line.map_or(0, |line| line.offset % RAMP_TICKS);
        let mut tick = point.tick;
        if next.is_some() && tick < begin {
            let before = begin - 1;
            let back = ((before - tick) % RAMP_TICKS + phase) % RAMP_TICKS;
            tick = before.saturating_sub(back).max(tick);
        }
        while tick < limit {
            let value = line.map_or(point.value, |line| line.value(tick - point.tick));
            if previous != Some(value) && (tick >= begin || chase) {
                send(f64::from(tick).max(window.start), value);
            }
            previous = Some(value);
            if next.is_none() {
                break;
            }
            let advance = if tick == point.tick {
                RAMP_TICKS - phase
            } else {
                RAMP_TICKS
            };
            tick = tick.saturating_add(advance);
        }
    }
}

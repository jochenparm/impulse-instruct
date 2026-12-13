//! Sample only the part of a lane that falls inside this block.
use std::ops::Range;

use super::pedals::Pedals;
use super::{EventKind, Events, MAX_SOUNDING, Msg, OutEvent, Queued, Span, TrackId, TrackPlay};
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

type Bank = [Option<u8>; 2];

#[derive(Default)]
struct Patch {
    bank: Bank,
    // At a seek, later bank selects are waiting for the next program.
    pending: Bank,
    selected: Option<(Bank, u8)>,
}

pub(super) struct State {
    pub(super) pedals: Pedals,
    pub(super) wheels: super::wheels::Wheels,
    patches: Vec<(TrackId, Patch)>,
    first_frame: u32,
}

impl Default for State {
    fn default() -> Self {
        Self {
            pedals: Pedals::default(),
            wheels: Default::default(),
            patches: Vec::with_capacity(MAX_SOUNDING),
            first_frame: 0,
        }
    }
}

impl State {
    pub(super) fn new_project(&mut self, previous: u64, frame: u32, out: &mut Events) {
        self.pedals.retire(previous, frame, out);
        self.wheels.clear();
        self.first_frame = frame;
        self.locate();
    }

    pub(super) fn locate(&mut self) {
        self.pedals.locate();
        self.patches.clear();
    }

    fn patch(&mut self, track: TrackId) -> Option<&mut Patch> {
        let i = match self.patches.binary_search_by_key(&track, |p| p.0) {
            Ok(i) => i,
            Err(i) if self.patches.len() < self.patches.capacity() => {
                self.patches.insert(i, (track, Patch::default()));
                i
            }
            Err(_) => return None,
        };
        Some(&mut self.patches[i].1)
    }

    // Bank selects and programs may have come from different lanes or live
    // input. Only remember changes that survived admission, in wire order.
    fn keep(
        &mut self,
        entry: &Queued,
        selects: &mut Vec<Queued>,
        room: usize,
        dropped: &mut u32,
    ) -> bool {
        let EventKind::Expression(e) = entry.event.kind else {
            return true;
        };
        let track = entry.event.track;
        if entry.event.frame < self.first_frame {
            return true;
        }
        if !matches!(
            e.message,
            Msg::Control {
                controller: 0 | 32,
                ..
            } | Msg::Program { .. }
        ) {
            return self.pedals.keep(track, e.message, entry.is_live());
        }
        let Some(patch) = self.patch(track) else {
            return true;
        };
        match e.message {
            Msg::Control {
                controller, value, ..
            } => {
                let i = usize::from(controller == 32);
                patch.bank[i] = Some(value);
                patch.pending[i] = None;
            }
            Msg::Program { channel, program } => {
                // The next program can be live or belong to another placement.
                // Never send it in the wrong bank if the event buffer is full.
                let needed = patch.pending.iter().flatten().count();
                if selects.len() + needed > room {
                    *dropped += 1;
                    return false;
                }
                for (i, pending) in patch.pending.into_iter().enumerate() {
                    if let Some(value) = pending {
                        let mut select = *entry;
                        select.event.kind = EventKind::from_midi(Msg::Control {
                            channel,
                            controller: [0, 32][i],
                            value,
                        })
                        .unwrap();
                        selects.push(select);
                        patch.bank[i] = Some(value);
                    }
                }
                patch.pending = entry.bank_after;
                let selection = (patch.bank, program);
                let prior = patch.selected.replace(selection);
                return entry.is_live() || prior != Some(selection);
            }
            _ => unreachable!(),
        }
        true
    }

    pub(super) fn finish(&mut self, out: &mut Events) {
        self.pedals.finish(out.order());
        let room = out.list.capacity() - out.list.len();
        out.list
            .retain(|entry| self.keep(entry, &mut out.controls, room, &mut out.dropped));
        self.wheels.finish(out, self.first_frame);
        if !out.controls.is_empty() {
            out.list.append(&mut out.controls);
            Queued::sort_wire(&mut out.list);
        }
        self.first_frame = 0;
        out.publish();
    }

    pub(super) fn render(
        &mut self,
        (track, launch, pass): (&TrackPlay, u64, u64),
        origin: f64,
        window: Range<f64>,
        chase: bool,
        span: &Span,
        out: &mut Events,
    ) {
        // The ordered lanes visit both bank bytes before the program.
        let mut pending = [None; 2];
        for (&lane, points) in track.midi.iter() {
            let program = lane == MidiLane::Program;
            let event = |tick: f64, value| {
                let mut entry = Queued::from(OutEvent {
                    frame: span.frame_of(origin + tick.max(window.start)),
                    track: track.track,
                    kind: EventKind::from_midi(message(lane, value)).unwrap(),
                });
                entry.restored = tick < window.start;
                entry
            };
            if chase
                && let MidiLane::Control {
                    controller: cc @ (0 | 32),
                } = lane
                && let Some(programs) = track.midi.get(&MidiLane::Program)
            {
                let bank = BankLane {
                    points,
                    programs,
                    len: track.len,
                    pass,
                };
                pending[usize::from(cc == 32)] = bank.chase(&window, |tick, value| {
                    out.admit(event(tick, value), false);
                });
                continue;
            }
            let mut emit = |tick, value| {
                let mut entry = event(tick, value);
                if program {
                    entry.bank_after = std::mem::take(&mut pending);
                }
                if let EventKind::Expression(e) = entry.event.kind
                    && let Some((_, cc, value)) = e.message.pedal()
                {
                    self.pedals.send(entry, track.clip, launch, cc, value, out);
                } else {
                    out.admit(entry, false);
                }
            };
            if chase
                && pass > 0
                && points
                    .first()
                    .is_some_and(|p| f64::from(p.tick) > window.start)
            {
                let end = f64::from(track.len);
                sample(points, &(end - 1.0..end), true, program, |tick, value| {
                    emit(tick - end, value);
                });
            }
            sample(points, &window, chase, program, emit);
        }
    }
}

/// A bank select changes the *next* program. A seek must restore the bank
/// at the last program change, even if a different bank is already queued.
struct BankLane<'a> {
    points: &'a [MidiPoint],
    programs: &'a [MidiPoint],
    len: u32,
    pass: u64,
}

impl BankLane<'_> {
    fn value(&self, mut tick: u32, mut pass: u64) -> Option<(f64, u8)> {
        if pass > 0 && self.points.first()?.tick > tick {
            tick = self.len - 1;
            pass -= 1;
        }
        let t = f64::from(tick);
        let mut held = None;
        let offset = if pass < self.pass {
            f64::from(self.len)
        } else {
            0.0
        };
        sample(self.points, &(t..t + 1.0), true, false, |tick, value| {
            held = Some((tick - offset, value as u8))
        });
        held
    }

    fn chase(&self, window: &Range<f64>, mut emit: impl FnMut(f64, i16)) -> Option<u8> {
        let start = window.start.floor() + 1.0;
        let index = self.programs.partition_point(|p| f64::from(p.tick) < start);
        let at = self.value(window.start as u32, self.pass);
        let active = if index > 0 {
            // Both bank bytes belong to the same selection, even if only
            // one was written on the program's tick.
            let tick = self.programs[index - 1].tick;
            self.value(tick, self.pass)
                .map(|(_, value)| (f64::from(tick), value))
        } else if self.pass > 0
            && let Some(prev) =
                self.programs[..self.programs.partition_point(|p| p.tick < self.len)].last()
        {
            self.value(prev.tick, self.pass - 1)
        } else {
            at
        };
        if let Some((tick, value)) = active {
            emit(tick, value.into());
        }
        sample(self.points, &(start..window.end), false, false, emit);
        let value = at?.1;
        (active.map(|(_, v)| v) != Some(value)).then_some(value)
    }
}

fn sample(
    points: &[MidiPoint],
    window: &Range<f64>,
    chase: bool,
    program: bool,
    mut send: impl FnMut(f64, i16),
) {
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
            if (program || previous != Some(value)) && (tick >= begin || chase) {
                send(f64::from(tick), value);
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

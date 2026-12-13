//! MIDI clock positions are sixteenths for Song Position Pointer and 24
//! pulses per quarter for timing clock. All positions here are song ticks.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::conductor::Anchor;
use crate::model::{PPQ, SIXTEENTH, routing::Msg};

const PULSE: u64 = PPQ as u64 / 24;
const SILENCE: Duration = Duration::from_millis(500);
const LOOKAHEAD: Duration = Duration::from_millis(2);
/// The most blocks waiting to be heard that the sender keeps.
const QUEUED: usize = 256;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Change {
    pub tempo: Option<f64>,
    pub transport: Option<Motion>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Motion {
    Play(u64),
    Stop,
}

#[derive(Default)]
pub struct Follower {
    /// Position of the next clock pulse.
    next: u64,
    running: bool,
    start_pending: bool,
    last: Option<Instant>,
    /// Measure over six intervals to reject single-pulse dispatch jitter.
    window: Option<(Instant, u8)>,
    last_bpm: Option<f64>,
}

impl Follower {
    /// Open stops the transport, but the selected MIDI clock still supplies tempo.
    pub fn project_opened(&mut self) {
        self.next = 0;
        self.running = false;
        self.start_pending = false;
    }

    pub fn receive(&mut self, at: Instant, msg: Msg, anchor: Option<Anchor>) -> Change {
        let mut change = Change::default();
        match msg {
            Msg::Start | Msg::Continue => {
                if msg == Msg::Start {
                    self.next = 0;
                }
                // MIDI Start/Continue takes effect on the following timing clock.
                self.start_pending = true;
            }
            Msg::SongPosition { sixteenths } => {
                self.next = u64::from(sixteenths) * u64::from(SIXTEENTH);
                self.start_pending |= self.running;
            }
            Msg::Stop => {
                self.running = false;
                self.start_pending = false;
                change.transport = Some(Motion::Stop);
            }
            Msg::Clock => {
                if self
                    .last
                    .is_none_or(|last| at.saturating_duration_since(last) >= SILENCE)
                {
                    self.window = None;
                }
                self.last = Some(at);
                if self.start_pending {
                    self.running = true;
                    self.start_pending = false;
                    change.transport = Some(Motion::Play(self.next));
                }

                let (since, count) = self.window.get_or_insert((at, 0));
                if *count == 6 {
                    let seconds = at.saturating_duration_since(*since).as_secs_f64();
                    let measured = 60.0 / (4.0 * seconds);
                    if (19.9..=400.1).contains(&measured) {
                        // Gently close the phase error accumulated by the local
                        // oscillator, including its initial device latency.
                        let error = anchor
                            .filter(|a| self.running && a.rate > 0.0)
                            .map_or(0.0, |a| self.next as f64 - a.tick_at(at));
                        let correction = (error * 60.0 / f64::from(PPQ))
                            .clamp(-measured * 0.05, measured * 0.05);
                        let bpm = ((measured + correction) * 10.0)
                            .round()
                            .clamp(200.0, 4000.0)
                            / 10.0;
                        if self.last_bpm != Some(bpm) {
                            self.last_bpm = Some(bpm);
                            change.tempo = Some(bpm);
                        }
                    }
                    *since = at;
                    *count = 0;
                }
                *count += 1;
                if self.running {
                    self.next = self.next.saturating_add(PULSE);
                }
            }
            _ => {}
        }
        change
    }

    /// The external source disappeared. Signal the loss once.
    pub fn expired(&mut self, now: Instant) -> bool {
        if self
            .last
            .is_some_and(|t| now.saturating_duration_since(t) >= SILENCE)
        {
            // A stopped device can stay silent until Continue, without resending SPP.
            *self = Self {
                next: self.next,
                start_pending: self.start_pending,
                ..Self::default()
            };
            true
        } else {
            false
        }
    }
}

#[derive(Default)]
pub struct Sender {
    /// The blocks seen and not yet heard to their end, the one heard now
    /// first. With output latency the newest is heard later, and its tempo
    /// says nothing of the blocks before it, so each instant and pulse is
    /// timed by its own block.
    blocks: VecDeque<Anchor>,
    next_pulse: u64,
    starting: bool,
    last_due: Option<Instant>,
}

impl Sender {
    pub fn stop(&mut self, now: Instant, mut send: impl FnMut(Instant, Msg)) {
        if let Some(at) = self.last_due {
            send(at.max(now), Msg::Stop);
        }
        // In place: the queue keeps its room for the next start.
        self.blocks.clear();
        (self.next_pulse, self.starting, self.last_due) = (0, false, None);
    }

    /// The song tick heard at `t`, by the last block heard by then (the
    /// first, while none is).
    fn tick_at(&self, t: Instant) -> f64 {
        let heard = self.blocks.partition_point(|a| a.at <= t);
        self.blocks[heard.saturating_sub(1)].tick_at(t)
    }

    /// When song tick `tick` is heard, by the block it falls in.
    fn heard_at(&self, tick: f64) -> Instant {
        let block = self.blocks.partition_point(|a| a.tick <= tick);
        self.blocks[block.saturating_sub(1)].heard_at(tick)
    }

    pub fn schedule(&mut self, now: Instant, anchor: Anchor, mut send: impl FnMut(Instant, Msg)) {
        if anchor.rate <= 0.0 {
            self.stop(now.max(anchor.at), send);
            return;
        }

        // Follow a locate/loop, and recover from a suspended MIDI thread
        // without sending a burst of stale pulses.
        let fresh = self.blocks.is_empty();
        let jumped = (self.blocks.back())
            .is_some_and(|old| (anchor.tick - old.tick_at(anchor.at)).abs() >= PULSE as f64);
        if self.blocks.back() != Some(&anchor) {
            if self.blocks.len() == QUEUED {
                self.blocks.pop_front();
            }
            self.blocks.push_back(anchor);
        }
        while self.blocks.get(1).is_some_and(|a| a.at <= now) {
            self.blocks.pop_front();
        }
        if fresh || jumped || (self.next_pulse as f64 + 2.0) * (PULSE as f64) < self.tick_at(now) {
            self.stop(now, &mut send);
            self.blocks.push_back(anchor);
            let tick = anchor.tick.max(anchor.tick_at(now)).max(0.0);
            // The first anchor can arrive just after the boundary. Keep
            // that position if its pulse is still the current pulse.
            let boundary = (tick / f64::from(SIXTEENTH)).floor() as u64;
            let late = tick - boundary as f64 * f64::from(SIXTEENTH);
            let sixteenths = boundary + u64::from(late >= PULSE as f64);
            self.next_pulse = sixteenths.saturating_mul(6);
            self.starting = true;
        }
        // Never past the newest block rendered: how the song goes on after
        // it is known only from the next block's course.
        let rendered = (self.blocks.back()).and_then(Anchor::end_tick);
        let horizon = self
            .tick_at(now + LOOKAHEAD)
            .min(rendered.unwrap_or(f64::INFINITY));
        while (self.next_pulse as f64) * (PULSE as f64) <= horizon {
            // Where the song reaches the pulse, through its block's tempo.
            let due = self
                .heard_at(self.next_pulse as f64 * PULSE as f64)
                .max(now);
            if self.starting {
                if self.next_pulse == 0 {
                    send(due, Msg::Start);
                } else {
                    send(
                        due,
                        Msg::SongPosition {
                            sixteenths: (self.next_pulse / 6).min(16383) as u16,
                        },
                    );
                    send(due, Msg::Continue);
                }
                self.starting = false;
            }
            send(due, Msg::Clock);
            self.last_due = Some(due);
            self.next_pulse += 1;
        }
    }
}

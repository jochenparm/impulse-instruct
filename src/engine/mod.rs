//! The audio engine: the sound card's callback.
//!
//! Each callback renders the block's note events, hands them to each
//! track's plugin chain in its helper process through shared memory (one
//! chain after another, all against one deadline), mixes their outputs
//! through the safety limiter and writes the device buffer.  It locks nothing,
//! allocates nothing and frees nothing: snapshots and mix plans arrive
//! through rings and leave through others.  A chain that misses the
//! deadline plays silence and is not restarted until it is idle again; the
//! supervisor kills a helper that stays late.

pub mod device;
pub mod params;
pub mod registry;
pub mod supervisor;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use km_ipc::handover::{
    chain_idle, finish_cycle, now_ns, start_cycle, write_events, write_transport,
};
use km_ipc::shm::{
    Chain, EV_NOTE_OFF, EV_NOTE_ON, Event, MAX_EVENTS, MAX_FRAMES, TRANSPORT_PLAYING, Transport,
};
use rtrb::{Consumer, Producer};

use crate::audio::limiter::{SAFETY, StereoLimiter};
use crate::clock::Timed;
use crate::conductor::{ClockMsg, ClockPorts, Shared};
use crate::model::{PPQ, TrackId, bar_ticks};
use crate::sequencer::render::{EventKind, Events, PlaybackSnapshot, RenderState, render_block};

/// Share of a block's period the engine waits for the chains.
pub const DEADLINE: f64 = 0.85;
/// Note events one block can produce at most.
const EVENTS: usize = 1024;

/// What the engine and the supervisor both see of one strip.
#[derive(Default)]
pub struct StripStatus {
    /// The last cycle started on the chain; 0 = none yet.
    pub started: AtomicU32,
    /// Monotonic ns since the chain has been missing its deadlines; 0 =
    /// on time.
    pub late_since: AtomicU64,
}

impl StripStatus {
    fn late(&self) {
        if self.late_since.load(Ordering::Relaxed) == 0 {
            self.late_since.store(now_ns().max(1), Ordering::Relaxed);
        }
    }
}

/// One track's plugin chain.
pub struct Strip {
    pub track: TrackId,
    pub chain: Arc<Chain>,
    /// Plugins in the chain; its output is stereo buffer `stages % 2`.
    pub stages: usize,
    /// Left and right linear gains into the master.
    pub gains: [f32; 2],
    pub parameters: Arc<params::Parameters>,
    pub status: Arc<StripStatus>,
}

/// The chains the engine mixes; replaced whole by the supervisor.
#[derive(Default)]
pub struct MixPlan {
    pub strips: Vec<Strip>,
}

/// The engine's ends of the supervisor's rings.
pub struct PlanPorts {
    pub plans: Consumer<Box<MixPlan>>,
    pub retire: Producer<Box<MixPlan>>,
}

/// The supervisor's ends.
pub struct PlanSender {
    pub plans: Producer<Box<MixPlan>>,
    pub retired: Consumer<Box<MixPlan>>,
}

/// Rings between the supervisor and the engine.
pub fn plan_rings() -> (PlanSender, PlanPorts) {
    let (plans_tx, plans) = rtrb::RingBuffer::new(16);
    let (retire, retired) = rtrb::RingBuffer::new(16);
    (
        PlanSender {
            plans: plans_tx,
            retired,
        },
        PlanPorts { plans, retire },
    )
}

/// The callback's state.  Everything it touches is allocated up front.
pub struct Engine {
    sample_rate: f64,
    clock: ClockPorts,
    shared: Arc<Shared>,
    plans: PlanPorts,
    plan: Box<MixPlan>,
    cur: Option<Box<PlaybackSnapshot>>,
    next: Option<Box<PlaybackSnapshot>>,
    state: RenderState,
    events: Events,
    /// One strip's events in the helpers' format.
    scratch: Vec<Event>,
    master: [Vec<f32>; 2],
    limiter: StereoLimiter,
    /// Share of a block's period the chains get.
    deadline: f64,
    cycle: u32,
    midi: Producer<Timed>,
}

impl Engine {
    pub fn new(
        sample_rate: f64,
        clock: ClockPorts,
        shared: Arc<Shared>,
        plans: PlanPorts,
        midi: Producer<Timed>,
    ) -> Engine {
        Engine {
            sample_rate,
            clock,
            shared,
            plans,
            plan: Box::default(),
            cur: None,
            next: None,
            state: RenderState::default(),
            events: Events::with_capacity(EVENTS),
            scratch: Vec::with_capacity(MAX_EVENTS),
            master: [vec![0.0; MAX_FRAMES], vec![0.0; MAX_FRAMES]],
            limiter: StereoLimiter::new(SAFETY, sample_rate as f32),
            deadline: DEADLINE,
            cycle: 0,
            midi,
        }
    }

    /// The engine's rings, for the clock to take over when no device plays.
    pub fn into_clock(self) -> (ClockPorts, Producer<Timed>) {
        (self.clock, self.midi)
    }

    /// Give the chains `share` of each period instead of [`DEADLINE`]
    /// (tests without real-time priority use more than one period).
    pub fn with_deadline(mut self, share: f64) -> Engine {
        self.deadline = share;
        self
    }

    /// Take what the conductor and the supervisor sent, as far as the
    /// rings back have room for what it replaces.
    fn take_messages(&mut self) {
        loop {
            // A snapshot can replace a pending one, which goes back.
            let room = self.clock.retire.slots() > 0;
            let msg = match self.clock.from_conductor.peek() {
                Ok(ClockMsg::BeforeBar { .. }) if self.clock.retire.slots() < 2 => break,
                Ok(ClockMsg::Snapshot(_)) if !room => break,
                Ok(_) => self.clock.from_conductor.pop().expect("peeked"),
                Err(_) => break,
            };
            match msg {
                ClockMsg::BeforeBar { now, on_bar } => {
                    if let Some(old) = self.cur.replace(now) {
                        let _ = self.clock.retire.push(old);
                    }
                    if let Some(old) = self.next.replace(on_bar) {
                        let _ = self.clock.retire.push(old);
                    }
                    self.state.recheck_mutes = true;
                }
                ClockMsg::Snapshot(snap) => {
                    if self.cur.is_none() {
                        self.cur = Some(snap);
                    } else if let Some(old) = self.next.replace(snap) {
                        let _ = self.clock.retire.push(old);
                    }
                }
                ClockMsg::Play { from_tick } => self.state.play_from(from_tick),
                ClockMsg::Stop => self.state.stop(),
            }
        }
        while self.plans.retire.slots() > 0 {
            let Ok(plan) = self.plans.plans.pop() else {
                break;
            };
            let old = std::mem::replace(&mut self.plan, plan);
            let _ = self.plans.retire.push(old);
        }
    }

    /// Fill `out`, interleaved frames of `channels` samples whose first
    /// frame is heard `latency` from now.
    pub fn process(&mut self, out: &mut [f32], channels: usize, latency: Duration) {
        self.take_messages();
        let channels = channels.max(1);
        let total = out.len() / channels;
        // Note events sound when their frame leaves the limiter.
        let delay = Duration::from_secs_f64(self.limiter.delay() as f64 / self.sample_rate);
        let heard = Instant::now() + latency + delay;
        let mut done = 0;
        while done < total {
            let frames = (total - done).min(MAX_FRAMES);
            let at = heard + Duration::from_secs_f64(done as f64 / self.sample_rate);
            self.run_block(frames, at);
            let [left, right] = &self.master;
            for (i, frame) in out[done * channels..(done + frames) * channels]
                .chunks_exact_mut(channels)
                .enumerate()
            {
                let (l, r) = self.limiter.process((left[i], right[i]));
                frame[0] = l;
                if channels > 1 {
                    frame[1] = r;
                    frame[2..].fill(0.0);
                }
            }
            done += frames;
        }
        self.shared.clock.set(self.state.playing, self.state.tick());
    }

    /// One block of at most `MAX_FRAMES`, its first frame heard at `heard`.
    fn run_block(&mut self, frames: usize, heard: Instant) {
        let block_start = Instant::now();
        let [left, right] = &mut self.master;
        left[..frames].fill(0.0);
        right[..frames].fill(0.0);
        let Some(cur) = self.cur.as_deref() else {
            return;
        };
        let sr = self.sample_rate;
        let start_tick = self.state.tick();
        let start_sample = self.state.sample();
        let tempo = cur.tempo;
        // Switching retires the current snapshot: only with room to do so.
        let next = match self.clock.retire.slots() {
            0 => None,
            _ => self.next.as_deref(),
        };
        let was_playing = self.state.playing;
        let switched = render_block(
            cur,
            next,
            &mut self.state,
            frames as u32,
            sr,
            &mut self.events,
        );
        if was_playing && !self.state.playing {
            self.shared
                .clock
                .song_finished
                .store(true, Ordering::Release);
        }
        for e in self.events.as_slice() {
            let _ = self.midi.push(Timed {
                due: heard + Duration::from_secs_f64(f64::from(e.frame) / sr),
                track: e.track,
                kind: e.kind,
            });
        }

        let bar = f64::from(bar_ticks(tempo.num, tempo.den));
        let bar_index = (start_tick / bar).floor();
        let transport = Transport {
            flags: if self.state.playing {
                TRANSPORT_PLAYING
            } else {
                0
            },
            frames: frames as u32,
            sample_pos: start_sample as i64,
            tempo: tempo.bpm,
            beat: start_tick / f64::from(PPQ),
            bar_beat: bar_index * bar / f64::from(PPQ),
            bar: bar_index as i32,
            sig_num: u16::from(tempo.num),
            sig_den: u16::from(tempo.den),
        };

        // The chains run one after another on this thread's core (see
        // docs/p0-probe-results.md), against one deadline for all.
        let deadline = block_start + Duration::from_secs_f64(frames as f64 / sr * self.deadline);
        self.cycle = self.cycle.wrapping_add(1).max(1);
        let cycle = self.cycle;
        let [left, right] = &mut self.master;
        for strip in &self.plan.strips {
            let last = strip.status.started.load(Ordering::Relaxed);
            if !chain_idle(&strip.chain, last) {
                // Still busy with an earlier block: it stays silent.
                strip.status.late();
                continue;
            }
            if Instant::now() >= deadline {
                // Out of time because of other chains: skipped, not late.
                break;
            }
            self.scratch.clear();
            for e in self
                .events
                .as_slice()
                .iter()
                .filter(|e| e.track == strip.track)
            {
                let (kind, key, value) = match e.kind {
                    EventKind::NoteOn { pitch, vel } => (EV_NOTE_ON, pitch, f64::from(vel) / 127.0),
                    EventKind::NoteOff { pitch } => (EV_NOTE_OFF, pitch, 0.0),
                    EventKind::Param { .. } => continue,
                };
                if self.scratch.len() < self.scratch.capacity() {
                    self.scratch.push(Event {
                        offset: e.frame,
                        kind,
                        key,
                        value,
                        ..Event::default()
                    });
                }
            }
            strip.parameters.drain(&mut self.scratch);
            // SAFETY: the chain is idle (checked above), so the app owns its
            // transport and event buffers.
            unsafe {
                write_transport(&strip.chain, transport);
                write_events(&strip.chain, 0, &self.scratch);
            }
            strip.status.started.store(cycle, Ordering::Relaxed);
            start_cycle(&strip.chain, cycle, 0);
            if !finish_cycle(&strip.chain, cycle, Duration::ZERO, Some(deadline)) {
                strip.status.late();
                continue;
            }
            strip.status.late_since.store(0, Ordering::Relaxed);
            // SAFETY: the chain finished this cycle and is idle, so the app
            // owns its buffers.
            let output = unsafe { &*strip.chain.buffer_ptr(strip.stages % 2) };
            for (mix, out) in left[..frames].iter_mut().zip(&output[0][..frames]) {
                *mix += out * strip.gains[0];
            }
            for (mix, out) in right[..frames].iter_mut().zip(&output[1][..frames]) {
                *mix += out * strip.gains[1];
            }
        }

        if switched.is_some()
            && let Some(new) = self.next.take()
            && let Some(old) = self.cur.replace(new)
        {
            let _ = self.clock.retire.push(old);
        }
    }
}

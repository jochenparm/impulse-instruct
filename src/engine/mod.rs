//! The audio engine: the sound card's callback.
//!
//! Each callback renders the block's note and automation events and runs
//! every plugin chain in its helpers through shared memory, one chain after
//! another against one deadline: each track's instrument and inserts, then
//! each bus's inserts on what the tracks sent it, then the master's
//! inserts.  Faders, pans and sends apply between them, and delay lines
//! keep every path as late as the latest, so nothing smears.  The master
//! goes through the safety limiter to the device.  It locks nothing,
//! allocates nothing and frees nothing: snapshots and mix plans arrive
//! through rings and leave through others.  A chain that misses the
//! deadline plays silence and is not restarted until it is idle again; the
//! supervisor kills a helper that stays late.

mod automation;
pub mod bounce;
pub mod device;
pub mod input;
pub mod listen;
pub mod meter;
pub mod metronome;
pub mod mix;
pub mod params;
pub mod pcm;
pub mod preview;
pub mod registry;
mod routing;
pub mod supervisor;

pub use mix::{BusStrip, ChainPlan, Delay, MasterStrip, MixPlan, Stage, Strip};

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use km_ipc::handover::now_ns;
use km_ipc::shm::{Event, MAX_EVENTS, MAX_FRAMES, TRANSPORT_PLAYING, Transport};
use rtrb::{Consumer, Producer};

use crate::audio::limiter::{SAFETY, StereoLimiter};
use crate::clock::Timed;
use crate::conductor::{Anchor, ClockMsg, ClockPorts, Shared};
use crate::model::PPQ;
use crate::sequencer::render::{Events, PlaybackSnapshot, RenderState, bpm_at, render_into};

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
    /// Survives skipped blocks and further plan updates until the instrument runs.
    reset_notes: AtomicBool,
}

impl StripStatus {
    fn late(&self) {
        if self.late_since.load(Ordering::Relaxed) == 0 {
            self.late_since.store(now_ns().max(1), Ordering::Relaxed);
        }
    }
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
    /// One stage's events in the helpers' format.
    scratch: Vec<Event>,
    /// A strip after its fader, and its delay line's two outputs.
    post: [Vec<f32>; 2],
    /// A strip's sound from outside the plugins, this block.
    pcm: Vec<f32>,
    near: [Vec<f32>; 2],
    far: [Vec<f32>; 2],
    master: [Vec<f32>; 2],
    /// The master after the limiter, for listening.
    heard: [Vec<f32>; 2],
    limiter: StereoLimiter,
    /// Delay still carrying a take preview after returning to the arrangement.
    audition_tail: usize,
    /// Share of a block's period the chains get.
    deadline: f64,
    /// Time each block gets whatever its length, when rendering offline.
    timeout: Option<Duration>,
    /// Chains that gave nothing for a block (busy, late or out of time).
    missed: u64,
    /// Whether the chains of one kind (tracks, then buses) all start
    /// before the callback waits for any: their helpers run on other
    /// cores, kept awake.
    parallel: bool,
    /// The callback's load and what went wrong, for the window and the API.
    stats: Arc<meter::EngineStats>,
    cycle: u32,
    midi: Producer<Timed>,
    /// What the browser plays, after the master and before the limiter.
    preview: Option<preview::Player>,
    click: Option<metronome::Player>,
    inputs: Option<input::Player>,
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
            post: [vec![0.0; MAX_FRAMES], vec![0.0; MAX_FRAMES]],
            pcm: vec![0.0; MAX_FRAMES],
            near: [vec![0.0; MAX_FRAMES], vec![0.0; MAX_FRAMES]],
            far: [vec![0.0; MAX_FRAMES], vec![0.0; MAX_FRAMES]],
            master: [vec![0.0; MAX_FRAMES], vec![0.0; MAX_FRAMES]],
            heard: [vec![0.0; MAX_FRAMES], vec![0.0; MAX_FRAMES]],
            limiter: StereoLimiter::new(SAFETY, sample_rate as f32),
            audition_tail: 0,
            deadline: DEADLINE,
            timeout: None,
            missed: 0,
            parallel: false,
            stats: Arc::default(),
            cycle: 0,
            midi,
            preview: None,
            click: None,
            inputs: None,
        }
    }

    pub fn with_inputs(mut self, handle: crate::conductor::Handle) -> Self {
        self.inputs = Some(input::start(handle, self.sample_rate as u32));
        self
    }

    /// The engine's rings, for the clock to take over when no device plays.
    pub fn into_clock(self) -> (ClockPorts, Producer<Timed>) {
        (self.clock, self.midi)
    }

    /// How many frames late the output is (the master as heard) and what
    /// the stems hold: a note at a block's first frame sounds that late.
    pub fn delays(&self) -> (usize, usize) {
        let stems = self.plan.latency - self.plan.master_latency;
        (self.plan.latency + self.limiter.delay(), stems)
    }

    /// Give the chains `share` of each period instead of [`DEADLINE`]
    /// (tests without real-time priority use more than one period).
    pub fn with_deadline(mut self, share: f64) -> Engine {
        self.deadline = share;
        self
    }

    /// Start every track's chain, then every bus's, before waiting for
    /// them, instead of one after another (for helpers on other cores).
    pub fn with_parallel_chains(mut self, parallel: bool) -> Engine {
        self.parallel = parallel;
        self
    }

    /// Play the browser's previews (see [`preview`]): the live engine's,
    /// never a bounce's.
    pub fn with_previews(mut self, player: preview::Player) -> Engine {
        self.preview = Some(player);
        self
    }

    /// Only the live output has a monitoring click.
    pub fn with_metronome(mut self) -> Self {
        self.click = Some(metronome::Player::new(self.sample_rate));
        self
    }

    /// Give every block `timeout`, whatever its length: offline, a block
    /// waits for its plugins rather than keep a period.
    pub fn with_timeout(mut self, timeout: Duration) -> Engine {
        self.timeout = Some(timeout);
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
                ClockMsg::Play {
                    from_tick,
                    count_in,
                } => {
                    self.state.play_from(from_tick);
                    if let Some(click) = &mut self.click {
                        click.stop();
                    }
                    if let Some(count) = count_in {
                        if let (Some(click), Some(snap)) = (
                            &mut self.click,
                            self.next.as_deref().or(self.cur.as_deref()),
                        ) {
                            click.count(count, from_tick, snap);
                            self.state.stop();
                        } else {
                            self.shared.metronome.skip(count);
                        }
                    }
                }
                ClockMsg::Stop => {
                    self.state.stop();
                    if let Some(click) = &mut self.click {
                        click.stop();
                    }
                }
            }
        }
        while self.plans.retire.slots() > 0 {
            let Ok(plan) = self.plans.plans.pop() else {
                break;
            };
            let mut old = std::mem::replace(&mut self.plan, plan);
            self.plan.adopt(&mut old);
            let _ = self.plans.retire.push(old);
        }
    }

    /// Fill `out`, interleaved frames of `channels` samples whose first
    /// frame is heard `latency` from now.
    pub fn process(&mut self, out: &mut [f32], channels: usize, latency: Duration) {
        let started = Instant::now();
        let missed = self.missed;
        self.take_messages();
        if let Some(preview) = &mut self.preview {
            preview.take_cues();
        }
        let channels = channels.max(1);
        let total = out.len() / channels;
        // Notes, MIDI and the monitoring click coincide after plugins and the limiter.
        let output_delay = self.delays().0;
        let heard =
            started + latency + Duration::from_secs_f64(output_delay as f64 / self.sample_rate);
        let mut limited = 1.0f32;
        let mut done = 0;
        while done < total {
            let frames = (total - done).min(MAX_FRAMES);
            let at = heard + Duration::from_secs_f64(done as f64 / self.sample_rate);
            let (frames, start) = match &mut self.click {
                Some(click) => click.before_block(&self.shared.metronome, frames, output_delay, at),
                None => (frames, None),
            };
            if let Some(tick) = start {
                self.state.play_from(tick);
            }
            let share = self.run_block(frames, at);
            if let Some(preview) = &mut self.preview {
                let [left, right] = &mut self.master;
                preview.mix(&mut left[..frames], &mut right[..frames]);
            }
            let [left, right] = &self.master;
            let [heard_l, heard_r] = &mut self.heard;
            for (i, frame) in out[done * channels..(done + frames) * channels]
                .chunks_exact_mut(channels)
                .enumerate()
            {
                let (l, r) = self.limiter.process((left[i], right[i]));
                limited = limited.min(self.limiter.gain());
                (heard_l[i], heard_r[i]) = (l, r);
                frame[0] = l;
                if channels > 1 {
                    frame[1] = r;
                    frame[2..].fill(0.0);
                }
            }
            if share && let Some(ring) = &self.plan.master.listen {
                ring.write(&heard_l[..frames], &heard_r[..frames]);
            }
            if let Some(meter) = &self.plan.master.meter {
                let fall = meter::fall(frames as f64 / self.sample_rate);
                meter.write(&heard_l[..frames], &heard_r[..frames], fall);
            }
            if let Some(click) = &mut self.click {
                click.mix(
                    &self.shared.metronome,
                    &mut out[done * channels..(done + frames) * channels],
                    channels,
                );
            }
            done += frames;
        }
        self.shared.clock.set(self.state.playing, self.state.tick());
        let seconds = total as f64 / self.sample_rate;
        let share = started.elapsed().as_secs_f64() / seconds;
        let late = self.missed != missed;
        self.stats.block(share as f32, seconds, late, limited);
    }

    /// The callback's load, its late blocks and its limiter, kept for
    /// whoever reads them.
    pub fn stats(&self) -> Arc<meter::EngineStats> {
        self.stats.clone()
    }

    /// Whether the thread that calls [`process`](Self::process) got
    /// real-time priority.
    pub fn report_realtime(&self, realtime: bool) {
        self.stats.set_realtime(realtime);
    }

    /// One block of at most `MAX_FRAMES`, its first frame heard at `heard`.
    /// Return whether this block belongs in the mix's listening rings.
    fn run_block(&mut self, frames: usize, heard: Instant) -> bool {
        let block_start = Instant::now();
        let [left, right] = &mut self.master;
        left[..frames].fill(0.0);
        right[..frames].fill(0.0);
        let Some(cur) = self.cur.as_deref() else {
            return true;
        };
        let sr = self.sample_rate;
        let fall = meter::fall(frames as f64 / sr);
        let start_tick = self.state.tick();
        let start_sample = self.state.sample();
        // The tempo this block starts at: the playing song's, if it has
        // changes.
        let bpm = bpm_at(cur, start_tick);
        // Switching retires the current snapshot: only with room to do so.
        let next = match self.clock.retire.slots() {
            0 => None,
            _ => self.next.as_deref(),
        };
        let was_playing = self.state.playing;
        let epoch = self.state.epoch_at_block_start(cur, next);
        self.events.set_mix_plan(self.plan.epoch);
        let plan = &mut *self.plan;
        for strip in &mut plan.strips {
            strip.input.clear(frames);
        }
        let switched = render_into(
            (cur, next),
            &mut self.state,
            frames as u32,
            sr,
            &mut self.events,
            self.clock.live_for_block(epoch),
            &mut |piece| {
                if piece.epoch() == plan.epoch
                    && let Some(&index) = plan.audio.get(&piece.track())
                    && piece.belongs_to(&plan.strips[index].owner)
                    && let mix::Input::Audio(voice) = &mut plan.strips[index].input
                {
                    voice.write(piece, start_sample, frames, sr as u32);
                }
            },
        );
        if let Some(inputs) = &mut self.inputs {
            inputs.mix(plan, epoch, frames);
        }
        if was_playing && !self.state.playing {
            self.shared
                .clock
                .song_finished
                .store(true, Ordering::Release);
        }
        let rate = match was_playing {
            true => bpm * f64::from(PPQ) / 60.0,
            false => 0.0,
        };
        let playing_now = switched.and(next).unwrap_or(cur);
        // A switch can split the block. Keep both sides and their delayed
        // samples out of every tap without touching the live device or meters.
        let audition = cur.audition.is_some() || playing_now.audition.is_some();
        let share = !audition && self.audition_tail == 0;
        self.audition_tail = if audition {
            self.plan.latency + self.limiter.delay()
        } else {
            self.audition_tail.saturating_sub(frames)
        };
        if was_playing
            && self.shared.metronome.enabled.load(Ordering::Relaxed)
            && let Some(click) = &mut self.click
        {
            let mut from = start_tick;
            if switched.is_some() {
                let at = playing_now
                    .switch_at
                    .map_or(from, |tick| from.max(tick as f64));
                click.beats(cur, from, at, 0);
                from = at;
            }
            click.beats(
                playing_now,
                from,
                self.state.tick(),
                switched.unwrap_or(0) as usize,
            );
        }
        let end = crate::clock::block_end(playing_now, &self.state, frames as u32, sr);
        self.shared.clock.set_anchor(Anchor {
            at: heard,
            tick: start_tick,
            rate,
            end: end.filter(|_| was_playing),
        });
        if was_playing && start_sample == 0 && self.click.is_some() {
            // Publish the first playing anchor before opening the recording gate.
            self.shared.metronome.take_started(heard);
        }
        let change = switched.zip(next.map(|n| n.epoch));
        crate::clock::send_midi(&mut self.midi, &self.events, heard, sr, cur.epoch, change);

        let (bar_index, bar_start, (sig_num, sig_den)) = cur.bar_at(start_tick);
        let transport = Transport {
            flags: if self.state.playing {
                TRANSPORT_PLAYING
            } else {
                0
            },
            frames: frames as u32,
            sample_pos: start_sample as i64,
            tempo: bpm,
            beat: start_tick / f64::from(PPQ),
            bar_beat: bar_start as f64 / f64::from(PPQ),
            bar: bar_index as i32,
            sig_num: u16::from(sig_num),
            sig_den: u16::from(sig_den),
        };
        self.cycle = self.cycle.wrapping_add(1).max(1);
        // The chains run one after another on this thread's core (see
        // docs/p0-probe-results.md), or with parallel chains side by side
        // on cores kept awake, against one deadline for all.
        let cycle = mix::Cycle {
            number: self.cycle,
            transport,
            deadline: block_start
                + self
                    .timeout
                    .unwrap_or_else(|| Duration::from_secs_f64(frames as f64 / sr * self.deadline)),
            frames,
            events: self.events.for_mix_plan(self.plan.epoch, cur.epoch, change),
        };

        let MixPlan {
            positions,
            epoch,
            strips,
            layers,
            keys,
            buses,
            master,
            ..
        } = &mut *self.plan;
        let lines = positions.block(*epoch, &self.state, frames, cur, switched.zip(next));
        let (post, near, far) = (&mut self.post, &mut self.near, &mut self.far);
        let [left, right] = &mut self.master;
        for bus in buses.iter_mut() {
            bus.input[0][..frames].fill(0.0);
            bus.input[1][..frames].fill(0.0);
        }
        let pcm = &mut self.pcm;
        let parallel = self.parallel;
        use routing::{Key, Node};
        for layer in layers.iter() {
            if parallel {
                for &node in layer {
                    match node {
                        Node::Track(index) => {
                            let strip = &mut strips[index];
                            if let Some(chain) = &mut strip.chain {
                                let input = strip.input.read(&mut pcm[..frames]);
                                chain.start(
                                    Some(strip.track),
                                    input,
                                    &cycle,
                                    keys,
                                    &mut self.scratch,
                                );
                            }
                        }
                        Node::Bus(index) => {
                            let bus = &mut buses[index];
                            if let Some(chain) = &mut bus.chain {
                                let input = [&bus.input[0][..frames], &bus.input[1][..frames]];
                                chain.start(None, Some(input), &cycle, keys, &mut self.scratch);
                            }
                        }
                    }
                }
            }
            for &node in layer {
                let Node::Track(index) = node else { continue };
                let (parents, rest) = strips.split_at_mut(index);
                let strip = &mut rest[0];
                let started = parallel && strip.chain.is_some();
                let input = if started {
                    None
                } else {
                    strip.input.read(&mut pcm[..frames])
                };
                let ran = strip.chain.as_mut().map(|chain| {
                    let index = if parallel {
                        chain.finish(Some(strip.track), &cycle, keys, &mut self.scratch)
                    } else {
                        chain.run(Some(strip.track), input, &cycle, keys, &mut self.scratch)
                    };
                    (&*chain, index)
                });
                if let Some((chain, None)) = ran
                    && !chain.stages.is_empty()
                {
                    self.missed += 1;
                }
                let silence = [&[0.0; MAX_FRAMES][..frames]; 2];
                let source = match ran {
                    Some((chain, Some(index))) => {
                        // SAFETY: the chain just finished and is idle.
                        let output = unsafe { chain.output(index) };
                        [&output[0][..frames], &output[1][..frames]]
                    }
                    Some((_, None)) => silence,
                    None => input.unwrap_or(silence),
                };
                let lanes = lines.track(strip.track);
                let source = if strip.audible { source } else { silence };
                if let Some(delay) = &mut strip.pre_delay {
                    let [l, r] = near;
                    let [a, b] = far;
                    delay.run(
                        source,
                        [&mut l[..frames], &mut r[..frames]],
                        [&mut a[..frames], &mut b[..frames]],
                    );
                    BusStrip::feed(
                        buses,
                        &strip.pre_sends,
                        &mut strip.levels,
                        [&l[..frames], &r[..frames]],
                        Some(delay),
                        lanes,
                    );
                } else {
                    BusStrip::feed(
                        buses,
                        &strip.pre_sends,
                        &mut strip.levels,
                        source,
                        None,
                        lanes,
                    );
                }
                strip
                    .fader
                    .apply_gain(strip.mix, strip.gains, source, post, lanes);
                Key::feed(keys, &strip.keys, post, frames, fall);
                if share && let Some(ring) = &strip.listen {
                    ring.write(&post[0][..frames], &post[1][..frames]);
                }
                if let Some(meter) = &strip.meter {
                    meter.write(&post[0][..frames], &post[1][..frames], fall);
                }
                let [near_l, near_r] = near;
                let [far_l, far_r] = far;
                strip.delay.run(
                    [&post[0][..frames], &post[1][..frames]],
                    [&mut near_l[..frames], &mut near_r[..frames]],
                    [&mut far_l[..frames], &mut far_r[..frames]],
                );
                if share && let Some(ring) = &strip.stem {
                    ring.write(&far[0][..frames], &far[1][..frames]);
                }
                BusStrip::feed(
                    buses,
                    &strip.post_sends,
                    &mut strip.levels,
                    [&near[0][..frames], &near[1][..frames]],
                    Some(&strip.delay),
                    lanes,
                );
                if let Some(dest) = &strip.parent {
                    strip
                        .delay
                        .sum_into(&mut parents[dest.group].input, dest.delay, frames);
                    continue;
                }
                for (m, f) in left[..frames].iter_mut().zip(&far[0][..frames]) {
                    *m += f;
                }
                for (m, f) in right[..frames].iter_mut().zip(&far[1][..frames]) {
                    *m += f;
                }
            }
            for &node in layer {
                let Node::Bus(index) = node else { continue };
                let bus = &mut buses[index];
                let input = [&bus.input[0][..frames], &bus.input[1][..frames]];
                let ran = bus.chain.as_mut().map(|chain| {
                    let index = if parallel {
                        chain.finish(None, &cycle, keys, &mut self.scratch)
                    } else {
                        chain.run(None, Some(input), &cycle, keys, &mut self.scratch)
                    };
                    (&*chain, index)
                });
                for c in 0..2 {
                    let source: &[f32] = match ran {
                        // SAFETY: the chain just finished and is idle.
                        Some((chain, Some(index))) => unsafe { &chain.output(index)[c][..frames] },
                        Some((chain, None)) => {
                            if c == 0 && !chain.stages.is_empty() {
                                self.missed += 1;
                            }
                            &[]
                        }
                        None => input[c],
                    };
                    post[c][..frames].fill(0.0);
                    for (p, s) in post[c][..frames].iter_mut().zip(source) {
                        *p = s * bus.gains[c];
                    }
                }
                Key::feed(keys, &bus.keys, post, frames, fall);
                if share && let Some(ring) = &bus.listen {
                    ring.write(&post[0][..frames], &post[1][..frames]);
                }
                if let Some(meter) = &bus.meter {
                    meter.write(&post[0][..frames], &post[1][..frames], fall);
                }
                let [near_l, near_r] = near;
                let [far_l, far_r] = far;
                bus.delay.run(
                    [&post[0][..frames], &post[1][..frames]],
                    [&mut near_l[..frames], &mut near_r[..frames]],
                    [&mut far_l[..frames], &mut far_r[..frames]],
                );
                if share && let Some(ring) = &bus.stem {
                    ring.write(&near[0][..frames], &near[1][..frames]);
                }
                for (m, n) in left[..frames].iter_mut().zip(&near[0][..frames]) {
                    *m += n;
                }
                for (m, n) in right[..frames].iter_mut().zip(&near[1][..frames]) {
                    *m += n;
                }
            }
        }
        if let Some(chain) = &mut master.chain {
            let input = [&left[..frames], &right[..frames]];
            match chain.run(None, Some(input), &cycle, keys, &mut self.scratch) {
                Some(index) => {
                    // SAFETY: the chain just finished and is idle.
                    let output = unsafe { chain.output(index) };
                    left[..frames].copy_from_slice(&output[0][..frames]);
                    right[..frames].copy_from_slice(&output[1][..frames]);
                }
                None => {
                    self.missed += u64::from(!chain.stages.is_empty());
                    left[..frames].fill(0.0);
                    right[..frames].fill(0.0);
                }
            }
        }
        for sample in left[..frames].iter_mut().chain(&mut right[..frames]) {
            *sample *= master.gain;
        }

        if switched.is_some()
            && let Some(new) = self.next.take()
            && let Some(old) = self.cur.replace(new)
        {
            let _ = self.clock.retire.push(old);
        }
        share
    }
}

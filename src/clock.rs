//! The clock: renders blocks against real time and hands their note events
//! on, each stamped with the moment it should sound.
//!
//! Blocks are rendered [`LOOKAHEAD`] ahead of real time, which is the slack
//! the MIDI output gets to schedule them on the kernel's queue.  Snapshots
//! arrive from the conductor through a ring and go back through another once
//! replaced, so this loop never frees one.

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rtrb::Producer;

use crate::conductor::{ClockMsg, ClockPorts, Shared};
use crate::engine::metronome::LeadIn;
use crate::model::TrackId;
use crate::model::tempo::{Course, Knot, Pace};
use crate::sequencer::render::{
    EventKind, Events, OutEvent, PlaybackSnapshot, RenderState, render_with_live,
};

impl ClockPorts {
    /// Leave input for the next project queued until its snapshot can play it.
    /// A stalled snapshot also holds up live MIDI out behind that input.
    pub(crate) fn live_for_block(
        &mut self,
        epoch: u64,
    ) -> impl Iterator<Item = (u64, OutEvent)> + '_ {
        std::iter::from_fn(move || {
            if self.live.peek().ok()?.0 > epoch {
                return None;
            }
            self.live.pop().ok()
        })
    }
}

pub const SAMPLE_RATE: f64 = 48_000.0;
pub const BLOCK: u32 = 128;
/// How far ahead of real time blocks are rendered.
pub const LOOKAHEAD: Duration = Duration::from_millis(20);
/// Events one block can produce at most.
pub(crate) const EVENTS: usize = 1024;

/// A track event and the moment it should sound.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timed {
    pub epoch: u64,
    pub due: Instant,
    pub track: TrackId,
    pub kind: EventKind,
}

/// The real-time instant of sample `sample` when sample 0 sounds at `origin`.
pub fn due(origin: Instant, sample: u64, sample_rate: f64) -> Instant {
    origin + Duration::from_secs_f64(sample as f64 / sample_rate)
}

/// How the song moved through the block of `frames` just rendered, for the
/// clock anchor: through each change of its tempo to its end, where `snap`
/// (the snapshot playing at the end) goes on; none once the song stopped.
pub fn block_end(
    snap: &PlaybackSnapshot,
    state: &RenderState,
    frames: u32,
    sample_rate: f64,
) -> Option<Course> {
    state.playing.then(|| {
        let tick = state.tick();
        let bpm = crate::sequencer::render::bpm_at(snap, tick);
        let end = Knot {
            secs: f64::from(frames) / sample_rate,
            tick,
            pace: Pace::new(bpm, 0.0, 1.0),
        };
        Course::new(state.turns(), sample_rate, end)
    })
}

/// Dense MIDI control streams leave space for notes in both real-time rings.
pub(crate) fn has_midi_room<T>(ring: &Producer<T>, kind: EventKind) -> bool {
    match kind {
        EventKind::ModCc { value: Some(_), .. } => {}
        EventKind::Expression(expression) if !expression.is_release() => {}
        _ => return true,
    }
    let reserve = (ring.buffer().capacity() / 4).min(crate::sequencer::render::MAX_SOUNDING);
    ring.slots() > reserve
}

/// Feed the same timestamped MIDI stream from the software clock and audio engine.
/// Keep headroom for notes and releases when a dense control lane floods the ring.
pub(crate) fn send_midi(
    ring: &mut Producer<Timed>,
    events: &Events,
    heard: Instant,
    rate: f64,
    epoch: u64,
    change: Option<(u32, u64)>,
) {
    // A same-block tap must not spend the last slot on its press.
    let mut releases = events.midi_release_reserve(ring.slots());
    for (owner, e) in events.midi_events(epoch, change) {
        if matches!(e.kind, EventKind::Param { .. } | EventKind::ModParam { .. })
            || !has_midi_room(ring, e.kind)
        {
            continue;
        }
        if releases != 0 {
            if e.kind.is_release() {
                releases -= 1;
            } else if ring.slots() <= releases {
                continue;
            }
        }
        let _ = ring.push(Timed {
            epoch: owner,
            due: due(heard, u64::from(e.frame), rate),
            track: e.track,
            kind: e.kind,
        });
    }
}

/// Run the clock on its own thread.  Events go to `events`; when that ring
/// is full they are dropped.
pub fn spawn(ports: ClockPorts, shared: Arc<Shared>, events: Producer<Timed>) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("clock".into())
        .spawn(move || run(ports, &shared, events))
        .expect("failed to spawn the clock thread")
}

fn run(mut ports: ClockPorts, shared: &Shared, mut events: Producer<Timed>) {
    let mut cur: Option<Box<PlaybackSnapshot>> = None;
    let mut next: Option<Box<PlaybackSnapshot>> = None;
    // Snapshots the full retire ring did not take yet.
    let mut parked: Vec<Box<PlaybackSnapshot>> = Vec::new();
    let mut state = RenderState::default();
    let mut out = Events::with_capacity(EVENTS);
    let mut origin = Instant::now();
    let mut count_from = None;
    loop {
        while let Ok(msg) = ports.from_conductor.pop() {
            match msg {
                ClockMsg::BeforeBar { now, on_bar } => {
                    parked.extend(cur.replace(now));
                    parked.extend(next.replace(on_bar));
                    state.recheck_mutes = true;
                }
                ClockMsg::Snapshot(snap) => {
                    if cur.is_none() {
                        cur = Some(snap);
                    } else if let Some(old) = next.replace(snap) {
                        parked.push(old);
                    }
                }
                ClockMsg::Play {
                    from_tick,
                    count_in,
                } => {
                    state.play_from(from_tick);
                    origin = Instant::now() + LOOKAHEAD;
                    count_from = None;
                    if let Some(count) = count_in {
                        if let Some(snap) = next.as_deref().or(cur.as_deref()) {
                            let lead = LeadIn::new(count, from_tick, snap, SAMPLE_RATE);
                            origin = lead.announce(&shared.metronome, origin);
                            count_from = Some(from_tick);
                            state.stop();
                        } else {
                            shared.metronome.skip(count);
                        }
                    }
                }
                ClockMsg::Stop => {
                    count_from = None;
                    state.stop();
                }
            }
        }
        while let Some(old) = parked.pop() {
            if let Err(rtrb::PushError::Full(old)) = ports.retire.push(old) {
                parked.push(old);
                break;
            }
        }
        let Some(snap) = cur.as_deref() else {
            std::thread::sleep(Duration::from_millis(2));
            continue;
        };
        // Keep passing live MIDI through during the visual count-in.
        if let Some(tick) = count_from.take_if(|_| Instant::now() + LOOKAHEAD >= origin) {
            state.play_from(tick);
        }
        if state.playing {
            // Render each block LOOKAHEAD before it is due.
            let wake = due(origin, state.sample(), SAMPLE_RATE) - LOOKAHEAD;
            let now = Instant::now();
            if now < wake {
                std::thread::sleep((wake - now).min(Duration::from_millis(2)));
                continue;
            }
        }
        let began = Instant::now();
        let start = state.sample();
        let start_tick = state.tick();
        let bpm = crate::sequencer::render::bpm_at(snap, start_tick);
        let was_playing = state.playing;
        let epoch = state.epoch_at_block_start(snap, next.as_deref());
        let switched = render_with_live(
            snap,
            next.as_deref(),
            &mut state,
            BLOCK,
            SAMPLE_RATE,
            &mut out,
            ports.live_for_block(epoch),
        );
        if was_playing && !state.playing {
            shared
                .clock
                .song_finished
                .store(true, std::sync::atomic::Ordering::Release);
        }
        let heard = if was_playing {
            due(origin, start, SAMPLE_RATE)
        } else {
            began
        };
        let change = switched.zip(next.as_deref().map(|n| n.epoch));
        send_midi(&mut events, &out, heard, SAMPLE_RATE, snap.epoch, change);
        let playing_now = switched.and(next.as_deref()).unwrap_or(snap);
        let end = block_end(playing_now, &state, BLOCK, SAMPLE_RATE).filter(|_| was_playing);
        if switched.is_some()
            && let Some(new) = next.take()
            && let Some(old) = cur.replace(new)
        {
            parked.push(old);
        }
        shared.clock.set(state.playing, state.tick());
        let rate = match was_playing {
            true => bpm * f64::from(crate::model::PPQ) / 60.0,
            false => 0.0,
        };
        shared.clock.set_anchor(crate::conductor::Anchor {
            at: heard,
            tick: start_tick,
            rate,
            end,
        });
        if was_playing && start == 0 {
            shared.metronome.take_started(heard);
        }
        if !state.playing {
            std::thread::sleep(
                Duration::from_secs_f64(f64::from(BLOCK) / SAMPLE_RATE)
                    .saturating_sub(began.elapsed()),
            );
        }
    }
}

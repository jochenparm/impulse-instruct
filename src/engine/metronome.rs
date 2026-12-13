//! The click goes only to the monitoring output. A count-in holds the
//! sequencer still while the instrument and live MIDI keep running.
use super::{PlaybackSnapshot, bpm_at};
#[cfg(test)]
mod tests;
use crate::sequencer::render::{FRAME_EPSILON, samples_between};
use crate::{audio::db_to_lin, model::PPQ};
use std::collections::VecDeque;
use std::sync::atomic::{
    AtomicBool, AtomicI8, AtomicU8, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::time::{Duration, Instant};

/// These preferences belong to the musician, across project changes.
pub struct Metronome {
    pub(crate) enabled: AtomicBool,
    pub(crate) accent: AtomicI8,
    pub(crate) volume: AtomicI8,
    bars: AtomicU8,
    origin: Instant,
    next: AtomicU64,
    requested: AtomicU64,
    announced: AtomicU64,
    start: AtomicU64,
    end: AtomicU64,
    beats: AtomicU8,
    counting: AtomicU8,
    record_at: AtomicU64,
}

impl Default for Metronome {
    fn default() -> Self {
        Self {
            enabled: false.into(),
            accent: 4.into(),
            volume: (-6).into(),
            bars: 0.into(),
            origin: Instant::now(),
            next: 1.into(),
            requested: 0.into(),
            announced: 0.into(),
            start: 0.into(),
            end: 0.into(),
            beats: 0.into(),
            counting: 0.into(),
            record_at: 0.into(),
        }
    }
}

#[derive(Clone, Copy)]
pub struct CountIn {
    id: u64,
    bars: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub bar: u8,
    pub bars: u8,
    pub beat: u8,
    pub beats: u8,
}

impl Metronome {
    pub fn count_bars(&self) -> u8 {
        self.bars.load(Relaxed)
    }

    pub fn set_count_bars(&self, bars: u8) {
        self.bars.store(bars.min(2), Relaxed);
    }

    // Only the conductor issues requests. Close the recording gate before
    // publishing the armed view, even if the callback has yet to run.
    pub(crate) fn request(&self, recording: bool) -> Option<CountIn> {
        let bars = self.count_bars();
        if !recording || bars == 0 {
            self.requested.store(0, Release);
            return None;
        }
        Some(CountIn {
            id: self.close_gate(),
            bars,
        })
    }

    fn close_gate(&self) -> u64 {
        let id = self.next.fetch_add(1, Relaxed);
        self.requested.store(id, Release);
        id
    }

    pub(crate) fn cancel(&self) {
        // A MIDI event already in flight may still see the previous armed view.
        // Only a new start can open the gate again.
        self.close_gate();
    }

    pub(crate) fn skip(&self, count: CountIn) {
        let _ = self
            .requested
            .compare_exchange(count.id, 0, Release, Relaxed);
    }

    pub(crate) fn take_started(&self, at: Instant) {
        self.record_at.store(self.nanos(at), Release);
    }

    fn nanos(&self, time: Instant) -> u64 {
        time.saturating_duration_since(self.origin).as_nanos() as u64
    }

    fn announce(&self, count: CountIn, beats: u8, at: Instant, duration: Duration) {
        self.beats.store(beats, Relaxed);
        self.counting.store(count.bars, Relaxed);
        self.start.store(self.nanos(at), Relaxed);
        self.end.store(self.nanos(at + duration), Relaxed);
        self.record_at.store(u64::MAX, Relaxed);
        self.announced.store(count.id, Release);
    }

    pub(crate) fn accepts(&self, when: Instant) -> bool {
        let id = self.requested.load(Acquire);
        id == 0
            || (id == self.announced.load(Acquire)
                && self.nanos(when) >= self.record_at.load(Acquire))
    }

    pub fn progress(&self, now: Instant) -> Option<Progress> {
        let id = self.requested.load(Acquire);
        if id == 0 || id != self.announced.load(Acquire) || self.accepts(now) {
            return None;
        }
        let (bars, beats) = (self.counting.load(Relaxed), self.beats.load(Relaxed));
        let total = bars * beats;
        let start = self.start.load(Relaxed);
        let duration = self.end.load(Relaxed).saturating_sub(start).max(1);
        let elapsed = self.nanos(now).saturating_sub(start).min(duration - 1);
        let index = (elapsed * u64::from(total) / duration) as u8;
        (id == self.requested.load(Acquire)).then_some(Progress {
            bar: index / beats + 1,
            bars,
            beat: index % beats + 1,
            beats,
        })
    }
}

/// A beat's sample offset includes the current plugin and limiter delay.
struct Strike {
    frame: u64,
    downbeat: bool,
    count: bool,
}

pub(crate) struct LeadIn {
    request: CountIn,
    from_tick: f64,
    beats: u8,
    period: f64,
    frames: u64,
    duration: Duration,
    next: u8,
}

impl LeadIn {
    pub(crate) fn new(
        request: CountIn,
        from_tick: f64,
        snap: &PlaybackSnapshot,
        rate: f64,
    ) -> Self {
        let (_, _, (beats, den)) = snap.bar_at(from_tick);
        let period = rate * 60. * 4. / (bpm_at(snap, from_tick) * f64::from(den));
        let frames = (period * f64::from(request.bars * beats)).round() as u64;
        Self {
            request,
            from_tick,
            beats,
            period,
            frames,
            duration: Duration::from_secs_f64(frames as f64 / rate),
            next: 0,
        }
    }

    pub(crate) fn announce(&self, controls: &Metronome, start: Instant) -> Instant {
        controls.announce(self.request, self.beats, start, self.duration);
        start + self.duration
    }
}

pub(super) struct Player {
    rate: f64,
    tones: Vec<[f32; 2]>,
    queue: VecDeque<Strike>,
    cursor: u64,
    delay: usize,
    sounding: Option<(usize, usize, bool)>,
    lead: Option<LeadIn>,
}

impl Player {
    pub fn new(rate: f64) -> Self {
        // Two short, softly attacked woodblock tones, made off the audio thread.
        let tones = (0..(rate * 0.028) as usize)
            .map(|i| {
                let time = (i + 1) as f32 / rate as f32;
                let envelope = (time * 2000.).min(1.) * (-230. * time).exp();
                [1150., 1720.].map(|hz| (std::f32::consts::TAU * hz * time).sin() * envelope)
            })
            .collect();
        Self {
            rate,
            tones,
            queue: VecDeque::with_capacity(km_ipc::shm::MAX_FRAMES),
            cursor: 0,
            delay: 0,
            sounding: None,
            lead: None,
        }
    }

    pub fn stop(&mut self) {
        self.lead = None;
        self.sounding = None;
        self.queue.clear();
        self.cursor = 0;
    }

    pub fn count(&mut self, request: CountIn, from_tick: f64, snap: &PlaybackSnapshot) {
        self.lead = Some(LeadIn::new(request, from_tick, snap, self.rate));
    }

    /// Keep processing live input during the count, then start a new render
    /// block on the first frame of the take, even inside a device callback.
    pub fn before_block(
        &mut self,
        controls: &Metronome,
        frames: usize,
        delay: usize,
        heard: Instant,
    ) -> (usize, Option<f64>) {
        if self.delay != delay {
            self.queue.clear();
            self.delay = delay;
        }
        let Some(lead) = &mut self.lead else {
            return (frames, None);
        };
        if self.cursor == 0 {
            lead.announce(controls, heard);
        }
        let left = lead.frames - self.cursor;
        if left == 0 {
            let tick = lead.from_tick;
            self.lead = None;
            return (frames, Some(tick));
        }
        let frames = frames.min(left as usize);
        while lead.next < lead.beats * lead.request.bars {
            let at = (lead.period * f64::from(lead.next)).round() as u64;
            if at >= self.cursor + frames as u64 {
                break;
            }
            self.queue.push_back(Strike {
                frame: at + delay as u64,
                downbeat: lead.next.is_multiple_of(lead.beats),
                count: true,
            });
            lead.next += 1;
        }
        (frames, None)
    }

    pub fn beats(&mut self, snap: &PlaybackSnapshot, from: f64, to: f64, offset: usize) {
        let bars = snap.bars();
        let mut tick = from.ceil() as u64;
        while (tick as f64) < to {
            let start = bars.bar_start(tick);
            let unit = 4 * u64::from(PPQ) / u64::from(bars.signature_at(tick).1);
            let beat = start + (tick - start).div_ceil(unit) * unit;
            tick = beat.min(bars.next_bar(tick as f64));
            if tick as f64 >= to || self.queue.len() == self.queue.capacity() {
                break;
            }
            let at = samples_between(snap, from, tick as f64, self.rate);
            self.queue.push_back(Strike {
                frame: self.cursor + (self.delay + offset) as u64 + (at + FRAME_EPSILON) as u64,
                downbeat: tick == bars.bar_start(tick),
                count: false,
            });
            tick += 1;
        }
    }

    pub fn mix(&mut self, controls: &Metronome, out: &mut [f32], channels: usize) {
        if self.queue.is_empty() && self.sounding.is_none() {
            self.cursor += (out.len() / channels) as u64;
            return;
        }
        let on = controls.enabled.load(Relaxed);
        let accent = controls.accent.load(Relaxed);
        let db = controls.volume.load(Relaxed);
        let gains = [db, db + accent].map(|level| db_to_lin(f32::from(level.min(0))));
        for frame in out.chunks_exact_mut(channels) {
            while self.queue.front().is_some_and(|s| s.frame <= self.cursor) {
                let hit = self.queue.pop_front().unwrap();
                self.sounding = Some((0, usize::from(accent > 0 && hit.downbeat), hit.count));
            }
            if let Some((i, tone, count)) = self.sounding {
                if count || on {
                    let click = self.tones[i][tone] * gains[tone];
                    for sample in frame.iter_mut().take(2) {
                        *sample = (*sample + click).clamp(-1., 1.);
                    }
                }
                self.sounding = (i + 1 < self.tones.len()).then_some((i + 1, tone, count));
            }
            self.cursor += 1;
        }
    }
}

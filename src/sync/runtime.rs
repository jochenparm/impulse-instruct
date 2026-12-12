//! Follow the shared tempo and bar phase while peers are present. Project tempo
//! edits travel the other way. Link work stays off the rendering threads.

use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::conductor::{ClockSource, Handle};
use crate::model::{Meter, PPQ};

use super::LinkSync;

/// Signed distance to the closest occurrence of the network phase, in ticks.
pub(crate) fn phase_error(tick: f64, phase: f64, quantum: f64) -> f64 {
    let quarter = f64::from(PPQ);
    let bar = quantum * quarter;
    (phase * quarter - tick + bar / 2.0).rem_euclid(bar) - bar / 2.0
}

/// Link's view of the bar `tick` lies in: its length in beats (the quantum),
/// and the beat `tick` is on, counted so that the bar starts on a multiple
/// of the quantum.
pub(crate) fn bar_beats(bars: Meter<'_>, tick: f64) -> (f64, f64) {
    let quarter = f64::from(PPQ);
    let bar = bars.bar_of(tick.max(0.0) as u64);
    let quantum = bars.ticks_per_bar(bar) as f64 / quarter;
    let within = tick - bars.tick_of_bar(bar) as f64;
    (quantum, bar as f64 * quantum + within / quarter)
}

/// Correct the next block rather than replaying the elapsed part of this block.
/// At song start the nearest earlier bar can lie before tick zero.
pub(crate) fn seek_tick(next: f64, error: f64, quantum: f64) -> u64 {
    let corrected = next + error;
    if corrected >= 0.0 {
        corrected.round() as u64
    } else {
        corrected.rem_euclid(quantum * f64::from(PPQ)).round() as u64
    }
}

#[derive(Default)]
pub(crate) struct Follower {
    tempo: Option<f64>,
    next_correction: Option<Instant>,
}

impl Follower {
    /// Apply a timeline observation. When alone, the result tells Link the local beat.
    pub(crate) fn update(
        &mut self,
        handle: &Handle,
        view: &crate::conductor::View,
        now: Instant,
        peer_bpm: Option<f64>,
        phase: f64,
    ) -> Option<f64> {
        let supported = peer_bpm.filter(|b| (20.0..=400.0).contains(b));
        let changed = match (self.tempo, supported) {
            (Some(old), Some(new)) => (old - new).abs() > 0.01,
            (old, new) => old != new,
        };
        if changed {
            handle.external_tempo(ClockSource::Link, supported);
            self.tempo = supported;
        }
        let anchor = handle.shared().clock.anchor()?;
        if !view.session.perf.playing
            || anchor.rate <= 0.0
            || self.next_correction.is_some_and(|t| now < t)
        {
            return None;
        }
        let audible = anchor.tick_at(now);
        let bars = view.session.project.bars(&view.session.perf);
        let (quantum, beat) = bar_beats(bars, audible);
        let error = phase_error(beat * f64::from(PPQ), phase, quantum);
        // Ignore small scheduling jitter and give a seek time to reach the output.
        if error.abs() < anchor.rate * 0.040 {
            return None;
        }
        self.next_correction = Some(now + Duration::from_millis(500));
        if peer_bpm.is_none() {
            return Some(beat);
        }
        let (playing, next) = handle.clock();
        if supported.is_some() && playing {
            handle.external_transport_in(
                view.epoch(),
                ClockSource::Link,
                Some(seek_tick(next, error, quantum)),
            );
        }
        None
    }
}

/// While alone, Link hears the tempo the song plays (its changes and ramps
/// included) and the project's again once it stops, so a peer that joins
/// meets it.
#[derive(Default)]
pub(crate) struct Feed(Option<f64>);

impl Feed {
    /// What to push, if anything, given the tempo the song plays (none
    /// while stopped).
    pub(crate) fn next(&mut self, playing: Option<f64>, project: f64) -> Option<f64> {
        match playing {
            Some(bpm) if self.0.is_none_or(|fed| (fed - bpm).abs() > 0.0001) => {
                self.0 = Some(bpm);
                Some(bpm)
            }
            Some(_) => None,
            None => self.0.take().map(|_| project),
        }
    }
}

#[derive(Default)]
pub(crate) struct Session {
    local_bpm: Option<f64>,
    link: Option<LinkSync>,
    follower: Follower,
    had_peers: bool,
    feed: Feed,
}

impl Session {
    pub(crate) fn update(&mut self, handle: &Handle) {
        let view = handle.view();
        let tempo = view.session.project.tempo;
        if handle.shared().studio().clock.input.is_some() {
            if self.link.take().is_some() {
                handle.external_tempo(ClockSource::Link, None);
                *self = Self::default();
            }
            return;
        }

        let link = self.link.get_or_insert_with(|| {
            let mut link = LinkSync::new(tempo.bpm as f32);
            link.enable(true);
            link
        });
        let has_peers = link.num_peers() > 0;
        if self
            .local_bpm
            .is_some_and(|b| (tempo.bpm - b).abs() > 0.0001)
            || (self.had_peers && !has_peers)
        {
            link.push_tempo(tempo.bpm as f32);
        }
        self.local_bpm = Some(tempo.bpm);
        self.had_peers = has_peers;
        if has_peers {
            // Peers own the tempo now: an outside clock turns the song's off.
            self.feed = Feed::default();
        } else {
            let playing = (handle.shared().clock.anchor())
                .filter(|a| a.rate > 0.0)
                .map(|a| a.rate * 60.0 / f64::from(PPQ));
            if let Some(bpm) = self.feed.next(playing, tempo.bpm) {
                link.push_tempo(bpm as f32);
            }
        }
        let bars = view.session.project.bars(&view.session.perf);
        let tick = (handle.shared().clock.anchor()).map_or(0.0, |a| a.tick_at(Instant::now()));
        let quantum = bar_beats(bars, tick).0;
        let (remote, phase) = link.timeline(quantum);
        if let Some(beat) = self.follower.update(
            handle,
            &view,
            Instant::now(),
            has_peers.then_some(remote),
            phase,
        ) {
            link.set_beat(beat, quantum);
        }
    }
}

pub fn spawn(handle: Handle) -> std::io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("ableton-link".into())
        .spawn(move || {
            let mut session = Session::default();
            loop {
                session.update(&handle);
                thread::sleep(Duration::from_millis(20));
            }
        })
}

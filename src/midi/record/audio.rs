//! Audio and MIDI share one destination, recording gate and history step.
use super::{Capture, Destination, FinishedPass, Pass, timeline};
use crate::command::{Command, Refusal};
use crate::conductor::{Anchor, Done, Handle, Shared, View};
use crate::engine::input::capture::Recording;
use crate::model::{
    Meter, TrackId,
    audio::{MediaRef, TakeTiming},
};
use crossbeam_channel::{Receiver, bounded};
use std::collections::BTreeMap;

pub(super) struct Audio {
    tracks: BTreeMap<TrackId, Recording>,
    origin: u64,
    anchor: Anchor,
    timing: TakeTiming,
    peaks: BTreeMap<TrackId, Wave>,
}

#[derive(Clone, Copy)]
pub(crate) struct Peak {
    pub at: u64,
    pub level: f32,
}

/// Keep the entire take visible without copying a growing list on every redraw.
#[derive(Default)]
struct Wave {
    peaks: Vec<Peak>,
    shift: u32,
    periods: u64,
}

impl Wave {
    fn push(&mut self, peak: Peak) {
        const COLUMNS: usize = 2048;
        if self.periods >> self.shift == COLUMNS as u64 {
            for i in 0..COLUMNS / 2 {
                let mut pair = self.peaks[2 * i];
                pair.level = pair.level.max(self.peaks[2 * i + 1].level);
                self.peaks[i] = pair;
            }
            self.peaks.truncate(COLUMNS / 2);
            self.shift += 1;
        }
        let column = (self.periods >> self.shift) as usize;
        if let Some(old) = self.peaks.get_mut(column) {
            old.level = old.level.max(peak.level);
        } else {
            self.peaks.push(peak);
        }
        self.periods += 1;
    }
}

#[derive(Clone, Debug)]
pub(super) struct Part {
    pub(super) len: u32,
    takes: Vec<MediaRef>,
    timing: TakeTiming,
}

impl Part {
    pub(super) fn command(self, track: TrackId, number: u32) -> Command {
        Command::RecordAudioTakes {
            track,
            name: format!("Take {number}"),
            len: self.len,
            takes: self.takes,
            timing: (!self.timing.changes.is_empty()).then_some(self.timing),
        }
    }
}

impl Pass {
    pub(super) fn peaks(&self) -> BTreeMap<TrackId, Vec<Peak>> {
        self.audio
            .as_ref()
            .and_then(|a| a.as_ref().ok())
            .map(|a| {
                a.peaks
                    .iter()
                    .map(|(track, wave)| (*track, wave.peaks.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn observe(
        &mut self,
        view: &View,
        shared: &Shared,
        anchor: Anchor,
        tick: f64,
    ) -> bool {
        let session = &view.session;
        if anchor.rate <= 0.
            || !session
                .perf
                .arming
                .audio
                .keys()
                .any(|id| session.perf.armed(*id))
        {
            return false;
        }
        let (origin, start) = match &self.destination {
            Destination::Timeline(pass) => (pass.tick(pass.first()), map_origin(pass)),
            Destination::Scene(pass) => (
                pass.start,
                view.timeline_position(pass.start).unwrap_or_default() as u32,
            ),
            Destination::Studio(..) => return false,
        };
        if tick < origin as f64 {
            return false;
        }
        let audio = self.audio.get_or_insert_with(|| {
            let mut tracks = BTreeMap::new();
            for (&id, source) in &session.perf.arming.audio {
                if !session.perf.armed(id) {
                    continue;
                }
                let track = session.project.track(id).ok_or("Recording track removed")?;
                let tape = shared.inputs.recording(track, source)?;
                tracks.insert(id, tape.from(anchor.heard_at(origin as f64)));
            }
            let mut timing =
                TakeTiming::at(&session.project, start, crate::command::MAX_CLIP_TICKS);
            if session.perf.song.is_none() {
                timing.changes.clear();
                timing.bpm = anchor.rate * 60. / f64::from(crate::model::PPQ);
            }
            Ok(Audio {
                tracks,
                origin,
                anchor,
                timing,
                peaks: BTreeMap::new(),
            })
        });
        let Ok(pass) = audio else {
            return false;
        };
        pass.anchor = anchor;
        let mut changed = false;
        for (&track, recording) in &mut pass.tracks {
            let from = recording.samples.len();
            recording.drain();
            let new = &recording.samples[from..];
            if new.is_empty() {
                continue;
            }
            let level = new.iter().flatten().map(|x| x.abs()).fold(0., f32::max);
            pass.peaks.entry(track).or_default().push(Peak {
                at: tick as u64,
                level,
            });
            changed = true;
        }
        changed
    }

    pub(crate) fn commit(
        mut self,
        end: f64,
        bars: Meter<'_>,
        handle: &Handle,
        epoch: u64,
        number: u32,
    ) -> Option<Receiver<Result<Done, Refusal>>> {
        let end = match (
            &self.audio,
            handle.shared().recording.stopped_at(&self.destination),
        ) {
            (Some(Ok(pass)), Some(stop)) => pass.anchor.tick_at(stop).max(pass.origin as f64),
            _ => end,
        };
        let audio = self.audio.take();
        let destination = self.destination.clone();
        let midi = self.finish(end, bars);
        let Some(audio) = audio else {
            return midi.map(|pass| handle.record_take(epoch, number, pass));
        };
        let mut pass = midi.unwrap_or(FinishedPass {
            destination,
            recordings: Vec::new(),
        });
        let handle = handle.clone();
        let (send, recv) = bounded(1);
        // Wait for the last input period and prepare immutable sources off both I/O threads.
        std::thread::Builder::new()
            .name("finish audio take".into())
            .spawn(move || {
                let result = audio
                    .and_then(|audio| audio.finish(&mut pass, end))
                    .map_err(Refusal::Invalid)
                    .and_then(|()| {
                        handle
                            .record_take(epoch, number, pass)
                            .recv()
                            .unwrap_or_else(|_| Err(Refusal::Invalid("The project closed".into())))
                    });
                let _ = send.send(result);
            })
            .expect("finish audio take");
        Some(recv)
    }
}

/// A single pass may start before the repeating range. The pickup and the
/// loop have separate clip-local tempo maps, even if a ramp crosses the punch.
struct Span {
    skip: u32,
    start: u32,
    len: u32,
    played: u64,
    timing: TakeTiming,
}

impl Span {
    fn frames(&self, ticks: u64, rate: u32) -> usize {
        let cycle = u64::from(self.len);
        let full = self.timing.seconds(f64::from(self.len));
        let seconds = (ticks / cycle) as f64 * full + self.timing.seconds((ticks % cycle) as f64);
        (seconds * f64::from(rate)).round() as usize
    }

    fn recorded_frames(&self, rate: u32) -> usize {
        self.frames(self.played, rate) - self.frames(u64::from(self.skip), rate)
    }

    fn slice(&self, samples: &[[f32; 2]], rate: u32) -> Result<Part, String> {
        let cycle = u64::from(self.len);
        let count = self.frames(cycle, rate).max(1);
        let mut takes = Vec::new();
        let mut at = 0;
        while at < self.played {
            let from = self.frames(at, rate);
            let stop = self.frames((at + cycle).min(self.played), rate);
            let skip = self.frames(u64::from(self.skip), rate);
            let mut frames = vec![[0.; 2]; skip.saturating_sub(from)];
            frames.extend_from_slice(&samples[from.saturating_sub(skip)..stop - skip]);
            // The final, partial pass ends in silence. Round adjacent edges only once.
            frames.resize(count, [0.; 2]);
            takes.push(MediaRef::recorded(rate, frames)?);
            at += cycle;
        }
        Ok(Part {
            len: self.len,
            timing: self.timing.clone(),
            takes,
        })
    }
}

fn map_origin(pass: &super::TimelinePass) -> u32 {
    pass.region
        .filter(|_| pass.looped)
        .map_or(pass.first(), |r| r.start.min(pass.first()))
}

impl Audio {
    fn spans(&self, destination: &Destination, end: f64) -> Vec<Span> {
        let end = end.round() as u64;
        match destination {
            Destination::Timeline(pass) => {
                let end = end.min(pass.until().unwrap_or(u64::MAX));
                timeline::spans(pass, end)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(start, len, until)| {
                        let played = until - pass.tick(start);
                        let timing = self.timing.slice(start - map_origin(pass), len);
                        Span {
                            // Beginning midway through a loop leaves the first pass empty before the cursor.
                            skip: pass.first().saturating_sub(start),
                            start,
                            len,
                            played,
                            timing,
                        }
                    })
                    .collect()
            }
            Destination::Scene(pass) => {
                let bar = pass.new_clip_bar.unwrap_or(1);
                let played = end
                    .saturating_sub(self.origin)
                    .min(u64::from(super::clip_limit(bar)));
                let len = (played as u32).div_ceil(bar) * bar;
                if len == 0 {
                    Vec::new()
                } else {
                    vec![Span {
                        skip: 0,
                        start: 0,
                        len,
                        played,
                        timing: self.timing.clone(),
                    }]
                }
            }
            Destination::Studio(..) => Vec::new(),
        }
    }

    fn finish(self, pass: &mut FinishedPass, end: f64) -> Result<(), String> {
        let spans = self.spans(&pass.destination, end);
        if spans.is_empty() {
            return Ok(());
        }
        for (track, recording) in self.tracks {
            let rate = recording.rate();
            let frames = spans.iter().map(|s| s.recorded_frames(rate)).sum();
            let samples = recording.finish(frames)?;
            let mut rest = samples.as_slice();
            let mut parts = Vec::new();
            for span in &spans {
                let (data, tail) = rest.split_at(span.recorded_frames(rate));
                parts.push((span.start, span.slice(data, rate)?));
                rest = tail;
            }
            match &pass.destination {
                Destination::Timeline(timeline) => {
                    if let Some(recorded) = timeline::audio(track, timeline, parts) {
                        pass.recordings.push(Capture::Timeline(recorded));
                    }
                }
                Destination::Scene(scene) => {
                    for (_, part) in parts {
                        pass.recordings
                            .push(Capture::Audio(track, scene.scene, part));
                    }
                }
                Destination::Studio(..) => unreachable!(),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    fn loop_pass() -> crate::model::TimelinePass {
        crate::model::TimelinePass {
            start: 6,
            from: 6,
            region: Some(crate::model::LoopRegion { start: 4, end: 8 }),
            looped: true,
            punch_in: false,
            punch_out: false,
            grid: None,
            tracks: Default::default(),
        }
    }

    #[test]
    fn the_live_wave_keeps_early_and_late_attacks_on_long_takes() {
        let mut wave = Wave::default();
        for at in 0..12500 {
            wave.push(Peak {
                at,
                level: if matches!(at, 1 | 12499) { 0.9 } else { 0. },
            });
        }
        assert!(wave.peaks.len() <= 2048);
        assert_eq!(wave.peaks[0].at, 0);
        assert_eq!(wave.peaks[0].level, 0.9);
        let last = wave.peaks.last().unwrap();
        assert!(last.at >= 12490);
        assert_eq!(last.level, 0.9);
        assert!(wave.peaks.windows(2).all(|p| p[0].at < p[1].at));
    }

    #[test]
    fn stop_between_input_polls_belongs_to_the_original_pass() {
        use crate::model::Performance;
        use std::time::{Duration, Instant};
        let monitor = super::super::Monitor::default();
        let running = || Performance {
            timeline_pass: Some(Arc::new(loop_pass())),
            playing: true,
            ..Default::default()
        };
        let first = running();
        let later = running();
        let start = Instant::now();
        let stop = start + Duration::from_millis(250);
        let anchor = Anchor {
            at: start,
            tick: 6.,
            rate: 1920.,
            end: None,
        };
        let destination = |p: &Performance| Destination::Timeline(p.timeline_pass.clone().unwrap());
        monitor.transition(&first, &first.clone(), start);
        assert!(monitor.stopped_at(&destination(&first)).is_none());
        monitor.transition(&first, &later, stop);
        assert!(monitor.stopped_at(&destination(&later)).is_none());
        let next = stop + Duration::from_millis(10);
        monitor.transition(&later, &Performance::default(), next);
        assert_eq!(
            anchor.tick_at(monitor.stopped_at(&destination(&first)).unwrap()),
            486.
        );
        assert_eq!(monitor.stopped_at(&destination(&later)), Some(next));
    }

    #[test]
    fn loop_starting_midway_preserves_the_first_hits_offset() {
        let pass = loop_pass();
        let audio = Audio {
            origin: 6,
            anchor: Anchor {
                at: std::time::Instant::now(),
                tick: 6.,
                rate: 1920.,
                end: None,
            },
            tracks: Default::default(),
            timing: TakeTiming {
                bpm: 120.,
                changes: vec![],
            },
            peaks: Default::default(),
        };
        let spans = audio.spans(&Destination::Timeline(Arc::new(pass)), 10.);
        let span = &spans[0];
        assert_eq!((span.start, span.len), (4, 4));
        assert_eq!(span.recorded_frames(48000), 100);
        let mut captured = vec![[0.; 2]; 100];
        captured[0] = [0.75; 2];
        captured[50] = [0.5; 2];
        let parts = span.slice(&captured, 48000).unwrap();
        assert_eq!(parts.takes.len(), 2);
        let first = &parts.takes[0].pcm().unwrap().samples;
        assert_eq!(first[0..50], [[0.; 2]; 50]);
        assert_eq!(first[50], [0.75; 2]);
        let second = &parts.takes[1].pcm().unwrap().samples;
        assert_eq!(second[0], [0.5; 2]);
        assert_eq!(second[50..], [[0.; 2]; 50]);
    }
}

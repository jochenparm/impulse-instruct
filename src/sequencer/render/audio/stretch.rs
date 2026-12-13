//! Render from musical time, including on the first frame after a seek.
//! Both FFT plans and all staging buffers belong to the mix plan. Only the
//! active window runs, and the player follows its track across plan swaps.
use super::{Native, Piece};
use crate::model::audio::{WarpMode, Warped};
use crate::model::tempo::tick_after;
use signalsmith_stretch::Stretch;
use std::hash::{DefaultHasher, Hash, Hasher};

/// A changed file or time map must evict the previous spectral history.
/// Fader and fade edits apply after stretching and leave that history intact.
pub(super) fn key(map: Warped<'_>) -> u64 {
    let a = map.clip;
    let w = map.warp;
    let mut hash = DefaultHasher::new();
    (
        &a.media.sha256,
        a.start,
        a.end,
        a.looped,
        a.reverse,
        w.bpm.to_bits(),
        w.mode,
        w.transpose,
        w.detune,
        &w.markers,
    )
        .hash(&mut hash);
    hash.finish()
}

pub(super) struct Input<'a> {
    pub map: Warped<'a>,
    pub native: Native<'a>,
    pub piece: &'a Piece<'a>,
    pub rate: u32,
    pub grain: Option<u64>,
}

impl Input<'_> {
    fn elapsed(&self, tick: f64) -> f64 {
        let at = (tick - self.piece.launch as f64) + f64::from(self.piece.track.offset);
        // Keep exact beats on the new side of a boundary across block sizes.
        if (at - at.round()).abs() < 1e-8 {
            at.round()
        } else {
            at.max(0.)
        }
    }

    fn phase(&self, elapsed: f64) -> f64 {
        elapsed.rem_euclid(self.map.ticks)
    }

    fn scale(&self) -> f64 {
        self.native.frames.len() as f64 / (self.map.clip.end - self.map.clip.start) as f64
    }

    /// The unwrapped frame index lets the stretcher see through loop joins.
    fn position(&self, tick: f64) -> f64 {
        let elapsed = self.elapsed(tick);
        let cycles = (elapsed / self.map.ticks).floor();
        cycles * self.native.frames.len() as f64
            + self.map.distance(self.phase(elapsed)) * self.scale()
    }

    fn frame(&self, index: i64) -> [f32; 2] {
        let len = self.native.frames.len();
        let k = if self.map.clip.looped {
            index.rem_euclid(len as i64) as usize
        } else if index < 0 || index as usize >= len {
            return [0.; 2];
        } else {
            index as usize
        };
        self.native.frames[if self.map.clip.reverse {
            len - 1 - k
        } else {
            k
        }]
    }

    /// Four-point interpolation for varispeed, including a reversed loop seam.
    fn sample(&self, pos: f64) -> [f32; 2] {
        let i = pos.floor() as i64;
        let x = (pos - i as f64) as f32;
        let [a, b, c, d] = [i - 1, i, i + 1, i + 2].map(|j| self.frame(j));
        std::array::from_fn(|k| {
            let slope = (c[k] - a[k]) * 0.5;
            let end = (d[k] - b[k]) * 0.5;
            let rise = c[k] - b[k];
            b[k] + x * (slope + x * (3. * rise - 2. * slope - end + x * (slope + end - 2. * rise)))
        })
    }

    /// Protect the attack itself from smearing across the FFT window. Fade
    /// into a short slice at natural speed (plus the requested tuning), then
    /// back into the stretched sustain. The slice follows the moved marker.
    fn attack(&self, phase: f64, tick: f64, pitch: f64, body: [f32; 2]) -> [f32; 2] {
        let a = self.map.clip;
        let Some(pcm) = a.media.pcm() else {
            return body;
        };
        let hits = &pcm.rhythm.transients;
        let distance = self.map.distance(phase);
        let file = if a.reverse {
            (a.end - 1) as f64 - distance
        } else {
            a.start as f64 + distance
        };
        let i = hits.partition_point(|&hit| (hit as f64) < file);
        let mut nearest = None;
        for &hit in &hits[i.saturating_sub(1)..(i + 1).min(hits.len())] {
            if !(a.start..a.end).contains(&hit) {
                continue;
            }
            let edge = hit + u64::from(a.reverse);
            let delta = phase - self.map.phase_at(edge);
            if nearest.is_none_or(|(t, _): (f64, u64)| delta.abs() < t.abs()) {
                nearest = Some((delta, hit));
            }
        }
        let Some((delta, hit)) = nearest else {
            return body;
        };
        let pace = self.piece.span.pace.after(tick - self.piece.span.from);
        let dt = delta / pace.rate;
        let seconds = dt / f64::from(self.rate);
        // Include the lead edge, otherwise the analysis window creates a
        // faint pre-echo before sharp attacks, especially after seeking.
        let blend = if seconds < 0. {
            (seconds + 0.012) / 0.007
        } else {
            (0.035 - seconds) / 0.010
        };
        if blend <= 0. {
            return body;
        }
        let hit = if a.reverse {
            a.end - 1 - hit
        } else {
            hit - a.start
        };
        let dry = self.sample(hit as f64 * self.scale() + dt * pitch);
        if blend >= 1. {
            return dry;
        }
        std::array::from_fn(|c| body[c] + (dry[c] - body[c]) * blend as f32)
    }

    /// Source centre to analyse for the upcoming synthesis window. Follow
    /// scheduled tempo knots instead of extrapolating the current ramp.
    fn ahead(&self, tick: f64, frames: usize) -> f64 {
        let snap = self.piece.snap;
        let seconds = frames as f64 / f64::from(self.rate);
        let next = if !snap.tempo_changes.is_empty()
            && let Some((at, _)) = snap.song.as_ref().and_then(|s| s.place(tick))
        {
            tick + (tick_after(&snap.tempo_changes, snap.tempo.bpm, at, seconds) - at)
        } else {
            tick + seconds * snap.tempo.bpm * f64::from(crate::model::PPQ) / 60.
        };
        self.position(next)
    }
}

// Short analysis windows track one voice closely. Texture trades time
// resolution for frequency resolution in sustained layers.
const SHORT: usize = 2048;
const LONG: usize = 4096;
// Leave room between the priming block and the next analysis.
const TONE_STEP: usize = SHORT / 4 + 64;
const TEXTURE_STEP: usize = LONG / 4 + 64;

pub(super) struct Player {
    tones: Stretch,
    texture: Stretch,
    next: i64,
    until_analysis: usize,
    input: Vec<[f32; 2]>,
    output: Vec<[f32; 2]>,
}

impl Player {
    pub fn new() -> Self {
        Self {
            tones: Stretch::new(2, SHORT, TONE_STEP),
            texture: Stretch::new(2, LONG, TEXTURE_STEP),
            next: 0,
            until_analysis: 0,
            input: vec![[0.; 2]; LONG * 2],
            output: vec![[0.; 2]; LONG],
        }
    }

    pub fn play(&mut self, src: &Input<'_>, start: usize, reset: bool, [l, r]: [&mut [f32]; 2]) {
        let w = src.map.warp;
        let tape = w.mode == WarpMode::Repitch;
        let pitch = 2f64.powf(f64::from(w.semitones()) / 12.);
        let (fx, step) = if w.mode == WarpMode::Texture {
            (&mut self.texture, TEXTURE_STEP)
        } else {
            (&mut self.tones, TONE_STEP)
        };
        let span = src.piece.span;
        let tick = |i: usize| span.tick_of((start + i) as u32);
        // A whole sub-10 ms trigger is shorter than one typical hop.
        // Play one tuned grain without an FFT reset on every retrigger.
        let grain = src.grain.map(|offset| {
            let from = src.piece.launch as f64 - f64::from(src.piece.track.offset) + offset as f64;
            let elapsed =
                super::super::samples_between(src.piece.snap, from, tick(0), f64::from(src.rate));
            src.position(from) + pitch * elapsed
        });
        let spectral = !tape && grain.is_none();
        let pre = fx.input_latency() as i64;
        let post = fx.output_latency();
        let feed = |to: i64, next: &mut i64, input: &mut [[f32; 2]]| {
            // A marker can skip arbitrarily far. Only the last analysis
            // window can affect the next spectrum, so keep work bounded.
            let count = to.saturating_sub(*next).clamp(0, input.len() as i64) as usize;
            for (i, sample) in input[..count].iter_mut().enumerate() {
                *sample = src.frame(to - count as i64 + i as i64);
            }
            *next = to;
            count
        };
        if reset && spectral {
            fx.reset();
            fx.set_transpose_factor_semitones(w.semitones(), None);
            let at = src.position(tick(0)).round() as i64;
            let target = src.ahead(tick(0), post).round() as i64;
            let speed = (target - at) as f64 / post as f64;
            self.next = at - pre;
            let n = feed(at.saturating_add(pre), &mut self.next, &mut self.input);
            fx.seek(self.input[..n].as_flattened(), speed);
            // The samples are already in memory, so consume both latencies
            // here. Output frame zero belongs to the requested position.
            let n = feed(target.saturating_add(pre), &mut self.next, &mut self.input);
            fx.process(
                self.input[..n].as_flattened(),
                self.output[..post].as_flattened_mut(),
            );
            self.until_analysis = step - post % step;
        }
        let mut base = 0;
        while base < l.len() {
            let mut count = l.len() - base;
            if spectral {
                // End at each analysis boundary. Interpolating a rounded input
                // count across it would change phase when a ramp is split.
                count = count.min(self.until_analysis);
                let target = src.ahead(tick(base + count), post).round() as i64;
                let n = feed(target.saturating_add(pre), &mut self.next, &mut self.input);
                fx.process(
                    self.input[..n].as_flattened(),
                    self.output[..count].as_flattened_mut(),
                );
                self.until_analysis -= count;
                if self.until_analysis == 0 {
                    self.until_analysis = step;
                }
            }
            for j in 0..count {
                let i = base + j;
                let at = tick(i);
                let elapsed = src.elapsed(at);
                if !src.map.clip.looped && elapsed >= src.map.ticks {
                    return;
                }
                let phase = src.phase(elapsed);
                let body = if tape {
                    src.sample(src.map.distance(phase) * src.scale())
                } else if let Some(first) = grain {
                    src.sample(first + pitch * i as f64)
                } else {
                    self.output[j]
                };
                let [a, b] = if w.mode == WarpMode::Beats {
                    src.attack(phase, at, pitch, body)
                } else {
                    body
                };
                let gain = src.map.clip.level(
                    src.native.len,
                    f64::from(src.native.len) * phase / src.map.ticks,
                );
                l[i] = a * gain;
                r[i] = b * gain;
            }
            base += count;
        }
    }
}

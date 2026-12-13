//! A clip contributes to the same part of a block as its sequenced events.
//! Only the transport and immutable sample slices cross into the mixer.
use super::{FRAME_EPSILON, PlaybackSnapshot, Span, TrackPlay};
use crate::model::{AudioClip, ClipId, TrackId, tempo::seconds_between};

pub(crate) struct Piece<'a> {
    pub(super) snap: &'a PlaybackSnapshot,
    pub(super) track: &'a TrackPlay,
    pub(super) clip: &'a AudioClip,
    pub(super) launch: u64,
    pub(super) span: &'a Span,
}

impl Piece<'_> {
    pub(crate) fn track(&self) -> TrackId {
        self.track.track
    }
    pub(crate) fn epoch(&self) -> u64 {
        self.snap.epoch
    }

    fn elapsed(&self, tick: f64, rate: u32) -> u64 {
        // A loop may start inside a placement. Integrate the placement's own
        // tempo map, even when its launch lies before this pass's loop start.
        let launch = self.launch as f64;
        let frames = if self.track.duration.is_some() {
            let from = self.track.launch as f64;
            seconds_between(
                &self.snap.tempo_changes,
                self.snap.tempo.bpm,
                from,
                from + (tick - launch),
            ) * f64::from(rate)
        } else {
            super::samples_between(self.snap, launch, tick, f64::from(rate))
        };
        (frames + FRAME_EPSILON) as u64
    }
}

#[derive(Clone, Copy)]
struct Cursor {
    clip: ClipId,
    launch: u64,
    next_sample: u64,
    elapsed: u64,
}

pub(crate) struct Voice {
    pub samples: [Vec<f32>; 2],
    cursor: Option<Cursor>,
}

impl Voice {
    pub fn new(frames: usize) -> Self {
        Self {
            samples: [vec![0.; frames], vec![0.; frames]],
            cursor: None,
        }
    }

    pub fn adopt(&mut self, old: &Self) {
        self.cursor = old.cursor;
    }

    pub fn write(&mut self, piece: Piece<'_>, block: u64, frames: usize, rate: u32) {
        let span = piece.span;
        let start = span.control_frame(span.from.max(piece.launch as f64)) as usize;
        let end = (span.control_frame(span.to) as usize).min(frames);
        if start >= end {
            return;
        }
        let track = piece.track;
        let Some(native) = Native::new(piece.clip, track.len, track.offset, rate) else {
            return;
        };
        let sample = block + start as u64;
        let elapsed = match self.cursor {
            Some(c)
                if c.clip == track.clip && c.launch == piece.launch && c.next_sample == sample =>
            {
                c.elapsed
            }
            _ => piece.elapsed(span.tick_of(start as u32), rate),
        };
        let [l, r] = &mut self.samples;
        native.play(elapsed, [&mut l[start..end], &mut r[start..end]]);
        self.cursor = Some(Cursor {
            clip: track.clip,
            launch: piece.launch,
            next_sample: block + end as u64,
            elapsed: elapsed + (end - start) as u64,
        });
    }
}

struct Native<'a> {
    clip: &'a AudioClip,
    frames: &'a [[f32; 2]],
    len: u32,
    start: usize,
}

impl<'a> Native<'a> {
    fn new(clip: &'a AudioClip, len: u32, offset: u32, rate: u32) -> Option<Self> {
        let pcm = clip.media.pcm()?;
        if pcm.sample_rate != rate || len == 0 {
            return None;
        }
        let frames = pcm.samples.get(clip.region(rate))?;
        if frames.is_empty() {
            return None;
        }
        let start = (f64::from(offset) * frames.len() as f64 / f64::from(len)).floor() as usize;
        Some(Self {
            clip,
            frames,
            len,
            start,
        })
    }

    /// Overwrite only the covered frames. A one-shot leaves silence after its tail.
    fn play(&self, elapsed: u64, [left, right]: [&mut [f32]; 2]) {
        let size = self.frames.len();
        let mut at = elapsed.saturating_add(self.start as u64);
        if self.clip.looped {
            at %= size as u64;
        }
        let mut at = usize::try_from(at).unwrap_or(usize::MAX);
        let step = f64::from(self.len) / size as f64;
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            if at >= size {
                if !self.clip.looped {
                    break;
                }
                at = 0;
            }
            let index = if self.clip.reverse { size - 1 - at } else { at };
            let gain = self.clip.level(self.len, at as f64 * step);
            let [a, b] = self.frames[index];
            *l = a * gain;
            *r = b * gain;
            at += 1;
        }
    }
}

//! A clip contributes to the same part of a block as its sequenced events.
//! Only the transport and immutable sample slices cross into the mixer.
use super::{FRAME_EPSILON, PlaybackSnapshot, Span, TrackPlay};
use crate::model::{AudioClip, ClipId, TrackId, tempo::seconds_from_origin};

use std::sync::Arc;
mod stretch;

/// A track number can be reused after Undo while the previous plan is live.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    owner: Arc<()>,
    clip: Arc<AudioClip>,
    stretch_key: Option<u64>,
}

impl Source {
    pub(crate) fn for_clip(track: &crate::model::Track, clip: &crate::model::Clip) -> Option<Self> {
        let audio = clip.audio.as_ref()?;
        Some(Self {
            clip: audio.clone(),
            stretch_key: audio.warped().map(stretch::key),
            owner: track.allocation.clone(),
        })
    }
}

pub(crate) struct Piece<'a> {
    pub(super) snap: &'a PlaybackSnapshot,
    pub(super) track: &'a TrackPlay,
    pub(super) source: &'a Source,
    pub(super) launch: u64,
    pub(super) span: &'a Span,
}

impl Piece<'_> {
    pub(crate) fn track(&self) -> TrackId {
        self.track.track
    }
    pub(crate) fn belongs_to(&self, owner: &Arc<()>) -> bool {
        Arc::ptr_eq(&self.source.owner, owner)
    }
    pub(crate) fn epoch(&self) -> u64 {
        self.snap.epoch
    }

    fn elapsed(&self, tick: f64, rate: u32) -> u64 {
        // A loop may start inside a placement. Integrate the placement's own
        // tempo map, even when its launch lies before this pass's loop start.
        let launch = self.launch as f64;
        let frames = if self.track.duration.is_some() {
            let start = self.track.launch as f64;
            seconds_from_origin(
                &self.snap.tempo_changes,
                self.snap.tempo.bpm,
                start - f64::from(self.track.offset),
                start + (tick - launch),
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
    offset: u32,
    next_sample: u64,
    elapsed: u64,
    stretch_key: Option<u64>,
}

pub(crate) struct Voice {
    pub samples: [Vec<f32>; 2],
    cursor: Option<Cursor>,
    player: Box<stretch::Player>,
}

impl Voice {
    pub fn new(frames: usize) -> Self {
        Self {
            samples: [vec![0.; frames], vec![0.; frames]],
            cursor: None,
            player: Box::new(stretch::Player::new()),
        }
    }

    pub fn adopt(&mut self, old: &mut Self) {
        self.cursor = old.cursor;
        std::mem::swap(&mut self.player, &mut old.player);
    }

    pub fn write(&mut self, piece: Piece<'_>, block: u64, frames: usize, rate: u32) {
        let span = piece.span;
        let start = span.control_frame(span.from.max(piece.launch as f64)) as usize;
        let end = (span.control_frame(span.to) as usize).min(frames);
        if start >= end {
            return;
        }
        let track = piece.track;
        let Some(native) = Native::new(&piece.source.clip, track.len, rate) else {
            return;
        };
        let sample = block + start as u64;
        let prior = self.cursor.filter(|c| {
            c.clip == track.clip
                && c.launch == piece.launch
                && c.offset == track.offset
                && c.stretch_key == piece.source.stretch_key
                && c.next_sample == sample
        });
        let [l, r] = &mut self.samples;
        let output = [&mut l[start..end], &mut r[start..end]];
        let elapsed = if let Some(map) = native.clip.warped() {
            let input = stretch::Input {
                map,
                native,
                rate,
                piece: &piece,
            };
            self.player.play(&input, start, prior.is_none(), output);
            0
        } else {
            let at = prior.map_or_else(
                || piece.elapsed(span.tick_of(start as u32), rate),
                |c| c.elapsed,
            );
            native.play(at, output);
            at + (end - start) as u64
        };
        self.cursor = Some(Cursor {
            clip: track.clip,
            launch: piece.launch,
            offset: track.offset,
            next_sample: block + end as u64,
            elapsed,
            stretch_key: piece.source.stretch_key,
        });
    }
}

struct Native<'a> {
    clip: &'a AudioClip,
    frames: &'a [[f32; 2]],
    len: u32,
}

impl<'a> Native<'a> {
    fn new(clip: &'a AudioClip, len: u32, rate: u32) -> Option<Self> {
        let pcm = clip.media.pcm()?;
        if pcm.sample_rate != rate || len == 0 {
            return None;
        }
        let frames = pcm.samples.get(clip.region(rate))?;
        if frames.is_empty() {
            return None;
        }
        Some(Self { clip, frames, len })
    }

    /// Overwrite only the covered frames. A one-shot leaves silence after its tail.
    fn play(&self, elapsed: u64, [left, right]: [&mut [f32]; 2]) {
        let size = self.frames.len();
        let mut at = if self.clip.looped {
            (elapsed % size as u64) as usize
        } else {
            usize::try_from(elapsed).unwrap_or(usize::MAX)
        };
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

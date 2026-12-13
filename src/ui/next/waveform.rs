//! Draw from the prepared peak pyramid, bounded by the visible pixel columns.
use super::tokens::{HAIRLINE, LINE, STROKE_WIDTH};
use crate::model::{AudioClip, audio::Pcm};
use egui::{Color32, Painter, Rect, Stroke};
use std::ops::Range;

pub(super) struct Waveform<'a> {
    clip: &'a AudioClip,
    len: u32,
    pcm: &'a Pcm,
    region: Range<usize>,
}

impl<'a> Waveform<'a> {
    pub fn new(clip: &'a AudioClip, len: u32) -> Option<Self> {
        let pcm = clip.media.pcm()?;
        let region = clip.region(pcm.sample_rate);
        if region.is_empty() || region.end > pcm.samples.len() {
            return None;
        }
        Some(Self {
            clip,
            len,
            pcm,
            region,
        })
    }

    fn peaks(&self, range: Range<usize>) -> [[f32; 2]; 2] {
        let r = if self.clip.reverse {
            self.region.end - range.end..self.region.end - range.start
        } else {
            self.region.start + range.start..self.region.start + range.end
        };
        self.pcm.peaks.range(&self.pcm.samples, r)
    }

    /// The span is in turns through the selected source range, in playback order.
    fn column(&self, from: f64, to: f64) -> [[f32; 2]; 2] {
        if !self.clip.looped && from >= 1. {
            return [[0.; 2]; 2];
        }
        let count = self.region.len();
        let size = count as f64;
        let width = (to - from).clamp(0., 1.);
        let at = from.fract();
        let map = self.clip.warped();
        let frame = |phase: f64| match map {
            None => phase * size,
            Some(m) => {
                m.distance(phase * m.ticks) * size / (self.clip.end - self.clip.start) as f64
            }
        };
        let start = (frame(at).floor() as usize).min(count - 1);
        let end = (frame((at + width).min(1.)).ceil() as usize).clamp(start + 1, count);
        let mut peaks = self.peaks(start..end);
        if self.clip.looped && at + width > 1. {
            let tail = self.peaks(0..(frame(at + width - 1.).ceil() as usize).clamp(1, count));
            for (p, [lo, hi]) in peaks.iter_mut().zip(tail) {
                p[0] = p[0].min(lo);
                p[1] = p[1].max(hi);
            }
        }
        let gain = self
            .clip
            .level(self.len, (at + width * 0.5).min(1.) * f64::from(self.len));
        peaks.map(|p| p.map(|v| (v * gain).clamp(-1., 1.)))
    }

    pub fn overview(&self, painter: &Painter, rect: Rect, ink: Color32, stereo: bool) {
        self.draw(painter, rect, ink, stereo, |x| {
            f64::from((x - rect.left()) / rect.width())
        });
    }

    pub fn draw(
        &self,
        painter: &Painter,
        rect: Rect,
        ink: Color32,
        stereo: bool,
        mut turn: impl FnMut(f32) -> f64,
    ) {
        let area = rect.intersect(painter.clip_rect());
        if !area.is_positive() {
            return;
        }
        let paint = painter.with_clip_rect(area);
        let separate = stereo && self.clip.media.channels == 2;
        let half = rect.height() / if separate { 4. } else { 2. };
        let center = |ch: f32| rect.top() + half * (1. + 2. * ch);
        for ch in 0..=u8::from(separate) {
            paint.hline(
                area.x_range(),
                center(f32::from(ch)),
                Stroke::new(HAIRLINE, LINE),
            );
        }
        let stroke = Stroke::new(STROKE_WIDTH, ink);
        let mut x = area.left();
        let mut prev = turn(x).max(0.);
        while x < area.right() {
            let next = (x + 1.).min(area.right());
            let end = turn(next).max(prev);
            let [[l, h], [a, b]] = self.column(prev, end);
            let line = |channel, lo: f32, hi: f32| {
                let y = center(channel);
                paint.vline(
                    (x + next) * 0.5,
                    y - hi.max(0.) * half..=y - lo.min(0.) * half,
                    stroke,
                );
            };
            if separate {
                line(0., l, h);
                line(1., a, b);
            } else {
                line(0., l.min(a), h.max(b));
            }
            x = next;
            prev = end;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::audio::MediaRef;
    use std::sync::Arc;

    #[test]
    fn a_pinned_peak_tracks_its_beat_in_both_directions() {
        use crate::model::audio::{Warp, WarpMarker};
        let mut samples = vec![[0.; 2]; 48000];
        samples[36000] = [0.8, -0.6];
        let mut clip = AudioClip::new(MediaRef {
            sha256: "af".repeat(32),
            ext: "wav".into(),
            channels: 2,
            sample_rate: 48000,
            frames: 48000,
            pcm: Some(Arc::new(Pcm::new(48000, samples))),
        });
        let mut warp = Warp::new(120.);
        warp.markers.push(WarpMarker {
            frame: 36000,
            tick: 960,
        });
        clip.warp = Some(warp);
        for reverse in [false, true] {
            clip.reverse = reverse;
            let wave = Waveform::new(&clip, 1920).unwrap();
            assert_eq!(wave.column(0.49, 0.51), [[0., 0.8], [-0.6, 0.]]);
            assert_eq!(wave.column(0.74, 0.76), [[0.; 2]; 2]);
            assert_eq!(wave.column(0.24, 0.26), [[0.; 2]; 2]);
        }
    }

    #[test]
    fn waveform_columns_keep_stereo_polarity_and_the_trim_on_both_sides_of_a_loop() {
        let pcm = Pcm::new(
            48000,
            vec![
                [1.; 2],
                [0.25, -0.5],
                [-0.25, 0.5],
                [0., 0.],
                [0.5, -0.25],
                [-1.; 2],
            ],
        );
        let mut clip = AudioClip::new(MediaRef {
            sha256: "af".repeat(32),
            ext: "wav".into(),
            channels: 2,
            sample_rate: 48000,
            frames: pcm.samples.len() as u64,
            pcm: Some(Arc::new(pcm)),
        });
        clip.start = 1;
        clip.end = 5;
        let wave = Waveform::new(&clip, 4).unwrap();
        assert_eq!(wave.column(0., 0.25), [[0.25; 2], [-0.5; 2]]);
        assert_eq!(wave.column(0.75, 1.25), [[0.25, 0.5], [-0.5, -0.25]]);
        assert_eq!(wave.column(0.75, 12.25), [[-0.25, 0.5], [-0.5, 0.5]]);
        clip.reverse = true;
        clip.looped = false;
        clip.gain = 0.5;
        let wave = Waveform::new(&clip, 4).unwrap();
        assert_eq!(wave.column(0., 0.25), [[0.25; 2], [-0.125; 2]]);
        assert_eq!(wave.column(0.75, 1.25), [[0.125; 2], [-0.25; 2]]);
        assert_eq!(wave.column(1., 2.), [[0.; 2]; 2]);
        clip.media.pcm = None;
        assert!(Waveform::new(&clip, 4).is_none());
    }
}

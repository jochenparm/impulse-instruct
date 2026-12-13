//! Musical time is anchored to immutable source frames, independent of
//! device rate, trim, playback direction and arrangement position.
use super::{AudioClip, MediaRef};
use crate::model::PPQ;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WarpMode {
    #[default]
    Beats,
    Tones,
    Texture,
    Repitch,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct WarpMarker {
    /// Frame in the original file, before sample rate conversion.
    pub frame: u64,
    /// Musical position from the start of the file, in ticks.
    pub tick: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Warp {
    pub enabled: bool,
    pub bpm: f64,
    #[serde(default)]
    pub mode: WarpMode,
    /// Semitones, before detuning.
    #[serde(default)]
    pub transpose: i8,
    /// Cents.
    #[serde(default)]
    pub detune: i16,
    #[serde(default)]
    pub markers: Vec<WarpMarker>,
}

impl Warp {
    pub fn new(bpm: f64) -> Self {
        Self {
            enabled: true,
            bpm,
            mode: WarpMode::Beats,
            transpose: 0,
            detune: 0,
            markers: vec![],
        }
    }

    pub fn semitones(&self) -> f32 {
        f32::from(self.transpose) + f32::from(self.detune) * 0.01
    }

    pub fn duration(&self, media: &MediaRef) -> u32 {
        (media.frames as f64 * (self.bpm * f64::from(PPQ)) / (60. * f64::from(media.sample_rate)))
            .round()
            .max(1.) as u32
    }

    pub fn check(&self, media: &MediaRef) -> Result<(), String> {
        if !(20.0..=400.0).contains(&self.bpm) {
            return Err("original tempo must be between 20 and 400 BPM".into());
        }
        if !(-48..=48).contains(&self.transpose) || !(-100..=100).contains(&self.detune) {
            return Err(
                "choose a transpose within four octaves and detune within 100 cents".into(),
            );
        }
        let len = self.duration(media);
        if len == u32::MAX {
            return Err("recording is too long to warp at this tempo".into());
        }
        let mut last = WarpMarker::default();
        for &m in &self.markers {
            if m.frame <= last.frame
                || m.tick <= last.tick
                || m.frame >= media.frames
                || m.tick >= len
            {
                return Err(
                    "warp markers must advance in both frames and ticks inside the recording"
                        .into(),
                );
            }
            last = m;
        }
        Ok(())
    }

    fn segment(&self, media: &MediaRef, index: usize) -> (WarpMarker, WarpMarker) {
        let start = if index == 0 {
            WarpMarker::default()
        } else {
            self.markers[index - 1]
        };
        let end = self
            .markers
            .get(index)
            .copied()
            .unwrap_or_else(|| WarpMarker {
                frame: media.frames,
                tick: self.duration(media),
            });
        (start, end)
    }

    pub fn tick_at(&self, media: &MediaRef, frame: u64) -> f64 {
        let (l, r) = self.segment(media, self.markers.partition_point(|m| m.frame <= frame));
        f64::from(l.tick)
            + (frame - l.frame) as f64 * f64::from(r.tick - l.tick) / (r.frame - l.frame) as f64
    }

    pub fn frame_at(&self, media: &MediaRef, tick: f64) -> f64 {
        let (l, r) = self.segment(
            media,
            self.markers.partition_point(|m| f64::from(m.tick) <= tick),
        );
        l.frame as f64
            + (tick - f64::from(l.tick)) * (r.frame - l.frame) as f64 / f64::from(r.tick - l.tick)
    }
}

/// A trimmed cycle, in playback order. The source markers stay fixed when
/// the loop brace moves, including those outside the audible range.
#[derive(Clone, Copy)]
pub struct Warped<'a> {
    pub warp: &'a Warp,
    pub clip: &'a AudioClip,
    start: f64,
    pub ticks: f64,
}

impl AudioClip {
    pub fn detect_tempo(&self) -> Option<f64> {
        self.media.pcm()?.rhythm.bpm
    }

    pub fn warped(&self) -> Option<Warped<'_>> {
        let warp = self.warp.as_ref().filter(|w| w.enabled)?;
        let start = warp.tick_at(&self.media, self.start);
        let end = warp.tick_at(&self.media, self.end);
        (end > start).then_some(Warped {
            warp,
            clip: self,
            start,
            ticks: end - start,
        })
    }
}

impl Warped<'_> {
    pub fn phase_at(&self, frame: u64) -> f64 {
        let tick = self.warp.tick_at(&self.clip.media, frame) - self.start;
        if self.clip.reverse {
            self.ticks - tick
        } else {
            tick
        }
    }

    /// Distance from the first audible frame, at the original rate.
    pub fn distance(&self, phase: f64) -> f64 {
        let tick = if self.clip.reverse {
            self.ticks - phase
        } else {
            phase
        };
        let frame = self.warp.frame_at(&self.clip.media, self.start + tick);
        if self.clip.reverse {
            self.clip.end as f64 - frame
        } else {
            frame - self.clip.start as f64
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn recording() -> AudioClip {
        AudioClip::new(MediaRef {
            sha256: "ad".repeat(32),
            ext: "wav".into(),
            frames: 120000,
            sample_rate: 48000,
            channels: 2,
            pcm: None,
        })
    }

    #[test]
    fn anchors_survive_cropping_reversal_and_rate_changes() {
        let mut a = recording();
        let mut warp = Warp::new(96.);
        assert_eq!(warp.duration(&a.media), 3840);
        warp.markers = vec![
            WarpMarker {
                frame: 33000,
                tick: 960,
            },
            WarpMarker {
                frame: 65000,
                tick: 1920,
            },
        ];
        a.start = 16500;
        a.end = 65000;
        a.warp = Some(warp.clone());
        a.check(3840).unwrap();
        for frame in [0, 1, 16000, 32999, 33000, 54000, 65000, 119999, 120000] {
            let tick = warp.tick_at(&a.media, frame);
            assert!((warp.frame_at(&a.media, tick) - frame as f64).abs() < 1e-8);
        }
        let m = a.warped().unwrap();
        assert_eq!(m.ticks, 1440.);
        assert_eq!(m.distance(480.), 16500.);
        a.reverse = true;
        let m = a.warped().unwrap();
        assert_eq!(m.distance(960.), 32000.);
        assert_eq!(a.media.at_rate(m.distance(960.) as u64, 96000), 64000);
        for enabled in [false, true] {
            a.warp.as_mut().unwrap().enabled = enabled;
            let stored = serde_json::to_string(&a).unwrap();
            let restored: AudioClip = serde_json::from_str(&stored).unwrap();
            assert_eq!(restored, a);
            assert_eq!(restored.warped().is_some(), enabled);
        }
        let legacy = recording();
        let plain = serde_json::to_string(&legacy).unwrap();
        assert!(!plain.contains("warp"));
        assert_eq!(serde_json::from_str::<AudioClip>(&plain).unwrap(), legacy);
    }

    #[test]
    fn refuse_folded_intervals_and_invalid_pitch_even_with_warp_off() {
        let mut warp = Warp::new(96.);
        let source = recording().media;
        warp.enabled = false;
        for (frame, tick) in [
            (0, 1),
            (2000, 0),
            (120000, 200),
            (6000, 3840),
            (1000, 150),
            (400, 201),
            (2000, 100),
            (2100, 99),
        ] {
            warp.markers = vec![
                WarpMarker {
                    frame: 1000,
                    tick: 100,
                },
                WarpMarker { frame, tick },
            ];
            assert!(warp.check(&source).is_err());
        }
        warp.markers.clear();
        warp.transpose = 49;
        assert!(warp.check(&source).is_err());
        warp.transpose = 0;
        warp.detune = -101;
        assert!(warp.check(&source).is_err());
        warp.detune = 0;
        for bpm in [f64::NAN, 0., 401.] {
            warp.bpm = bpm;
            assert!(warp.check(&source).is_err());
        }
    }
}

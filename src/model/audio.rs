//! Source coordinates stay in the original file's frames across device changes.
mod peaks;
pub use peaks::Peaks;
mod rhythm;
pub use rhythm::Rhythm;
mod warp;
pub use warp::{Warp, WarpMarker, WarpMode, Warped};

use serde::{Deserialize, Serialize};
use std::sync::Arc;

impl super::Clip {
    pub(crate) fn recordings(&self) -> impl Iterator<Item = &MediaRef> {
        self.audio.iter().map(|audio| &audio.media).chain(
            self.comp
                .iter()
                .flat_map(|comp| &comp.takes)
                .filter_map(|take| take.audio.as_ref()),
        )
    }

    pub(crate) fn recordings_mut(&mut self) -> impl Iterator<Item = &mut MediaRef> {
        self.audio
            .iter_mut()
            .map(|audio| &mut Arc::make_mut(audio).media)
            .chain(
                self.comp
                    .iter_mut()
                    .flat_map(|comp| &mut Arc::make_mut(comp).takes)
                    .filter_map(|take| take.audio.as_mut()),
            )
    }
}

impl super::Project {
    /// Only fill missing buffers. Clip edits and file references stay unchanged.
    pub(crate) fn recover_audio(&mut self, source: &MediaRef) -> bool {
        let missing =
            |clip: &super::Clip| clip.recordings().any(|a| a.pcm.is_none() && a == source);
        let mut found = false;
        for track in &mut self.tracks {
            if track
                .frozen
                .as_ref()
                .is_some_and(|f| f.media().any(|m| m.pcm.is_none() && m == source))
            {
                let frozen = Arc::make_mut(track).frozen.as_mut().unwrap();
                for m in Arc::make_mut(frozen)
                    .media_mut()
                    .filter(|m| m.pcm.is_none() && *m == source)
                {
                    m.pcm = source.pcm.clone();
                    found = true;
                }
            }
            if !track.clips.iter().any(|clip| missing(clip)) {
                continue;
            }
            for clip in &mut Arc::make_mut(track).clips {
                if missing(clip) {
                    for media in Arc::make_mut(clip)
                        .recordings_mut()
                        .filter(|m| m.pcm.is_none() && *m == source)
                    {
                        media.pcm = source.pcm.clone();
                    }
                    found = true;
                }
            }
        }
        found
    }

    pub fn has_audio(&self) -> bool {
        self.tracks
            .iter()
            .any(|t| t.is_audio() || t.frozen.is_some())
    }
}

#[derive(Clone, Debug)]
pub struct Pcm {
    pub sample_rate: u32,
    pub samples: Vec<[f32; 2]>,
    pub peaks: Peaks,
    /// Analysis always describes the original file, even at a different output rate.
    pub rhythm: Arc<Rhythm>,
    pub(crate) original: Option<Arc<Pcm>>,
    /// The journal releases the encoded bytes after syncing the immutable file.
    pub(crate) pending: Option<Arc<std::sync::Mutex<Vec<u8>>>>,
}

impl Pcm {
    pub fn new(sample_rate: u32, samples: Vec<[f32; 2]>) -> Self {
        let rhythm = Arc::new(Rhythm::analyze(&samples, sample_rate));
        Self {
            sample_rate,
            rhythm,
            peaks: Peaks::new(&samples),
            original: None,
            pending: None,
            samples,
        }
    }

    pub(crate) fn converted(sample_rate: u32, samples: Vec<[f32; 2]>, original: Arc<Self>) -> Self {
        Self {
            sample_rate,
            peaks: Peaks::new(&samples),
            rhythm: original.rhythm.clone(),
            original: Some(original),
            pending: None,
            samples,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MediaRef {
    pub sha256: String,
    pub ext: String,
    pub frames: u64,
    pub sample_rate: u32,
    pub channels: u8,
    #[serde(skip)]
    pub(crate) pcm: Option<Arc<Pcm>>,
}

// Session-local buffers are independent of project history and file identity.
impl PartialEq for MediaRef {
    fn eq(&self, other: &Self) -> bool {
        self.sha256 == other.sha256
            && self.ext == other.ext
            && self.frames == other.frames
            && self.sample_rate == other.sample_rate
            && self.channels == other.channels
    }
}

impl MediaRef {
    pub fn pcm(&self) -> Option<&Arc<Pcm>> {
        self.pcm.as_ref()
    }

    pub fn check(&self) -> Result<(), String> {
        if self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
        {
            return Err("invalid media digest".into());
        }
        if !matches!(self.ext.as_str(), "wav" | "aiff" | "flac") {
            return Err("expected WAV, AIFF or FLAC media".into());
        }
        if self.frames == 0 || self.sample_rate == 0 || !matches!(self.channels, 1 | 2) {
            return Err("expected non-empty mono or stereo audio with a sample rate".into());
        }
        Ok(())
    }

    /// Adjacent comp selections share one rounded source boundary.
    pub(crate) fn frames_at_tick(&self, tick: u32, len: u32) -> usize {
        ((u128::from(tick) * u128::from(self.frames) + u128::from(len / 2)) / u128::from(len))
            as usize
    }

    pub fn at_rate(&self, frame: u64, rate: u32) -> usize {
        let from = u128::from(self.sample_rate.max(1));
        let scaled = (u128::from(frame) * u128::from(rate) + from / 2) / from;
        // Preserve the last frame of a nonempty file shorter than half an output frame.
        let min = usize::from(frame > 0 && frame == self.frames);
        usize::try_from(scaled).unwrap_or(usize::MAX).max(min)
    }
}

/// The part of the tempo map that was heard while this audio was recorded.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TakeTiming {
    pub bpm: f64,
    pub changes: Vec<super::TempoChange>,
}

impl TakeTiming {
    pub(crate) fn at(project: &super::Project, start: u32, len: u32) -> Self {
        Self::range(&project.tempo_changes, project.tempo.bpm, start, len)
    }

    pub(crate) fn slice(&self, start: u32, len: u32) -> Self {
        Self::range(&self.changes, self.bpm, start, len)
    }

    fn range(map: &[super::TempoChange], base: f64, start: u32, len: u32) -> Self {
        let bpm = super::tempo::tempo_at(map, base, f64::from(start));
        let mut changes = Vec::new();
        for change in map.iter().filter(|c| c.tick > start) {
            let tick = change.tick - start;
            if tick >= len && !change.ramp {
                break;
            }
            changes.push(super::TempoChange { tick, ..*change });
            if tick >= len {
                break;
            }
        }
        Self { bpm, changes }
    }

    pub(crate) fn seconds(&self, ticks: f64) -> f64 {
        super::tempo::seconds_between(&self.changes, self.bpm, 0., ticks)
    }

    pub(crate) fn fraction(&self, at: f64, len: u32) -> f64 {
        self.seconds(at.clamp(0., f64::from(len))) / self.seconds(f64::from(len))
    }

    pub(crate) fn valid(&self) -> bool {
        (20.0..=400.0).contains(&self.bpm)
            && self
                .changes
                .iter()
                .all(|c| c.tick > 0 && (20.0..=400.0).contains(&c.bpm))
            && self
                .changes
                .iter()
                .map(|c| c.tick)
                .is_sorted_by(|a, b| a < b)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Fade {
    pub ticks: u32,
    pub curve: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AudioClip {
    pub media: MediaRef,
    pub start: u64,
    pub end: u64,
    pub gain: f32,
    pub reverse: bool,
    pub looped: bool,
    pub fade_in: Fade,
    pub fade_out: Fade,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warp: Option<Warp>,
}

impl AudioClip {
    pub fn new(media: MediaRef) -> Self {
        Self {
            start: 0,
            end: media.frames,
            media,
            gain: 1.,
            reverse: false,
            looped: true,
            fade_in: Fade::default(),
            fade_out: Fade::default(),
            warp: None,
        }
    }

    pub fn check(&self, len: u32) -> Result<(), String> {
        self.media.check()?;
        if let Some(warp) = &self.warp {
            warp.check(&self.media)?;
        }
        if self.start >= self.end || self.end > self.media.frames {
            return Err("audio trim must be within its source".into());
        }
        if !self.gain.is_finite() || self.gain < 0. {
            return Err("clip gain must be a nonnegative linear level".into());
        }
        if [self.fade_in, self.fade_out]
            .iter()
            .any(|f| f.ticks > len || !(-1.0..=1.0).contains(&f.curve))
        {
            return Err("audio fades must fit the clip with a curve between -1 and 1".into());
        }
        Ok(())
    }
}

impl Fade {
    pub(crate) fn level(self, ticks: f64) -> f32 {
        if ticks >= f64::from(self.ticks) {
            return 1.;
        }
        let x = (ticks / f64::from(self.ticks)) as f32;
        x + self.curve * x * (1. - x)
    }
}

impl AudioClip {
    /// Gain along the playback direction, in ticks of the trimmed clip.
    pub fn level(&self, len: u32, at: f64) -> f32 {
        let at = at.clamp(0., f64::from(len));
        self.gain * self.fade_in.level(at) * self.fade_out.level(f64::from(len) - at)
    }

    /// The exact region of the rate-converted buffer owned by this trim.
    pub fn region(&self, rate: u32) -> std::ops::Range<usize> {
        let start = self.media.at_rate(self.start, rate);
        let end = self.media.at_rate(self.end, rate);
        if start != end || self.start >= self.end {
            return start..end;
        }
        // Both edges rounded to the same boundary. Keep the output frame
        // containing the midpoint, including trims at the very end.
        let midpoint = (u128::from(self.start) + u128::from(self.end)) * u128::from(rate)
            / (2 * u128::from(self.media.sample_rate.max(1)));
        let last = self
            .media
            .at_rate(self.media.frames, rate)
            .saturating_sub(1);
        let frame = usize::try_from(midpoint).unwrap_or(last).min(last);
        frame..frame + 1
    }
}

//! The render is a cache of the locked source. Keep the clips and devices
//! themselves in the project so that unfreezing never needs to recreate them.
use super::{AudioClip, Clip, ClipId, Track, audio::MediaRef};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Frozen {
    /// A snapshot compiled before a switch must never play through the new signal path.
    #[serde(skip)]
    pub(crate) allocation: Arc<()>,
    /// Each launcher clip is printed once, from its own beginning.
    pub clips: BTreeMap<ClipId, Arc<AudioClip>>,
    /// The arranged performance includes placement offsets, instrument automation,
    /// tempo changes and releases between notes in adjacent placements.
    pub timeline: Option<TimelinePrint>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimelinePrint {
    pub len: u32,
    pub audio: Arc<AudioClip>,
}

impl Frozen {
    pub(crate) fn media(&self) -> impl Iterator<Item = &MediaRef> {
        self.clips
            .values()
            .chain(self.timeline.iter().map(|p| &p.audio))
            .map(|a| &a.media)
    }

    pub(crate) fn media_mut(&mut self) -> impl Iterator<Item = &mut MediaRef> {
        self.clips
            .values_mut()
            .chain(self.timeline.iter_mut().map(|p| &mut p.audio))
            .map(|a| &mut Arc::make_mut(a).media)
    }

    pub(crate) fn check(&self, track: &Track) -> Result<(), String> {
        if self.clips.is_empty() || self.clips.len() != track.clips.len() {
            return Err("a frozen track needs a render for each clip".into());
        }
        for clip in &track.clips {
            let audio = self.clips.get(&clip.id).ok_or("missing frozen clip")?;
            audio.check(clip.len)?;
        }
        match (track.timeline.last(), &self.timeline) {
            (None, None) => (),
            (Some(p), Some(print))
                if !print.audio.looped
                    && p.start
                        .checked_add(p.len)
                        .is_some_and(|end| print.len >= end) =>
            {
                print.audio.check(print.len)?
            }
            _ => return Err("a frozen arrangement needs one non-looping render".into()),
        }
        Ok(())
    }
}

impl Track {
    pub(crate) fn audio_owner(&self) -> &Arc<()> {
        self.frozen
            .as_ref()
            .map_or(&self.allocation, |f| &f.allocation)
    }

    pub fn playback_audio<'a>(&'a self, clip: &'a Clip) -> Option<&'a Arc<AudioClip>> {
        match &self.frozen {
            Some(print) => print.clips.get(&clip.id),
            None => clip.audio.as_ref(),
        }
    }
}

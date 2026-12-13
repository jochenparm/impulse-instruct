//! Timeline and Detail edit the same source range and playback envelope.
use crate::{
    command::{At, Author, Command, Refusal, Transaction},
    conductor::{Done, Handle},
    model::{AudioClip, Clip, Placement, Project, TrackId},
};
use std::sync::{Arc, Weak};

/// Keep the identities, without keeping the recording alive in egui.
#[derive(Clone)]
pub(super) struct Target {
    epoch: u64,
    clip: Weak<()>,
    source: Weak<AudioClip>,
    len: u32,
}

impl PartialEq for Target {
    fn eq(&self, other: &Self) -> bool {
        self.epoch == other.epoch
            && self.clip.ptr_eq(&other.clip)
            && self.source.ptr_eq(&other.source)
            && self.len == other.len
    }
}

impl Target {
    pub fn new(epoch: u64, clip: &Clip) -> Self {
        Self {
            epoch,
            clip: Arc::downgrade(&clip.allocation),
            source: Arc::downgrade(clip.audio.as_ref().expect("audio clip")),
            len: clip.len,
        }
    }

    pub fn submit(
        &self,
        handle: &Handle,
        clip: &Clip,
        next: &AudioClip,
        placement: Option<(TrackId, Placement, &Project)>,
    ) -> Option<crossbeam_channel::Receiver<Result<Done, Refusal>>> {
        let old = clip.audio.as_ref()?;
        if **old == *next {
            return None;
        }
        let id = clip.id;
        let cmd = if old.warp != next.warp {
            Command::SetAudioWarp {
                clip: id,
                warp: next.warp.clone()?,
            }
        } else {
            Command::EditAudioClip {
                clip: id,
                start: (old.start != next.start).then_some(next.start),
                end: (old.end != next.end).then_some(next.end),
                reverse: (old.reverse != next.reverse).then_some(next.reverse),
                gain: (old.gain != next.gain).then_some(next.gain),
                looped: (old.looped != next.looped).then_some(next.looped),
                fade_in: (old.fade_in != next.fade_in).then_some(next.fade_in),
                fade_out: (old.fade_out != next.fade_out).then_some(next.fade_out),
            }
        };
        let expected = self.clone();
        let placement = placement.map(|(track, at, project)| {
            (track, at, project.tempo.bpm, project.tempo_changes.clone())
        });
        Some(handle.submit_checked(
            self.epoch,
            Transaction {
                author: Author::User,
                at: At::Now,
                label: "Edit audio clip".into(),
                cmds: vec![cmd],
            },
            "The audio clip changed during the edit",
            move |p| {
                p.clip(id).is_some_and(|(t, c)| {
                    c.audio.is_some()
                        && Self::new(expected.epoch, c) == expected
                        && placement.as_ref().is_none_or(|(track, at, bpm, changes)| {
                            *track == t.id
                                && t.timeline.contains(at)
                                && p.tempo.bpm == *bpm
                                && p.tempo_changes == *changes
                        })
                })
            },
        ))
    }
}

// Decibels on the clip line and Detail slider. The lowest setting mutes.
pub(super) const FLOOR: f32 = -60.;
pub(super) const CEILING: f32 = 18.;
pub(super) fn level(gain: f32) -> f32 {
    crate::audio::lin_to_db(gain).max(FLOOR)
}
pub(super) fn gain(db: f32) -> f32 {
    if db <= FLOOR {
        0.
    } else {
        crate::audio::db_to_lin(db)
    }
}
pub(super) fn gain_label(gain: f32) -> String {
    if gain == 0. {
        "−∞ dB".into()
    } else {
        format!("{:+.1} dB", crate::audio::lin_to_db(gain))
    }
}

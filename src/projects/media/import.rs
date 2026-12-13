//! A drop is tied to the allocations seen by the musician. The file worker
//! prepares the source before locking the project or allocating any ids.
use super::super::Handle;
use crate::command::{At, Author, Command, Transaction};
use crate::model::{AudioClip, Clip, ClipId, Project, Scene, Track, TrackId, audio::MediaRef};
use std::sync::Arc;

#[derive(Clone)]
pub struct Prepared {
    data: Arc<[u8]>,
    pub(crate) source: MediaRef,
}

impl Prepared {
    pub fn from_bytes(data: Vec<u8>, rate: u32) -> Result<Self, String> {
        let data: Arc<[u8]> = data.into();
        let source = super::decode::prepare(data.clone(), rate)?;
        Ok(Self { data, source })
    }
}

#[derive(Clone)]
pub enum Destination {
    Timeline {
        track: Option<Arc<Track>>,
        start: u32,
    },
    Cell {
        track: Arc<Track>,
        scene: Arc<Scene>,
    },
    Locate(Arc<Clip>),
}

#[derive(Clone, Debug)]
pub struct Imported {
    pub clip: ClipId,
    pub track: TrackId,
    pub message: String,
}

impl Destination {
    pub(crate) fn matches(&self, project: &Project) -> bool {
        let current = |seen: &Track| {
            project
                .track(seen.id)
                .is_some_and(|t| t.is_audio() && Arc::ptr_eq(&t.allocation, &seen.allocation))
        };
        match self {
            Self::Timeline { track, .. } => track.as_deref().is_none_or(current),
            Self::Cell { track, scene } => {
                current(track)
                    && project.scene(scene.id).is_some_and(|s| {
                        Arc::ptr_eq(&s.allocation, &scene.allocation)
                            && !s.clips.contains_key(&track.id)
                    })
            }
            Self::Locate(clip) => project.clip(clip.id).is_some_and(|(_, c)| {
                clip.same_instance(c)
                    && c.audio == clip.audio
                    && c.audio.as_ref().is_some_and(|a| a.media.pcm().is_none())
            }),
        }
    }
}

const CHANGED: &str = "The audio destination changed. Choose it again.";

impl Handle {
    pub fn sample_rate(&self) -> u32 {
        self.0.sample_rate
    }

    /// Store the exact bytes that were decoded, even if the source moved.
    pub fn store_audio(&self, epoch: u64, prepared: &Prepared) -> Result<(), String> {
        let owner = self.in_epoch(epoch);
        let _op = owner.operation()?;
        super::store(
            &owner.active().journal.status().dir,
            &prepared.source,
            &prepared.data,
        )
    }

    /// Call on the file worker. No path crosses into a command or project history.
    pub fn import_audio(
        &self,
        epoch: u64,
        target: Destination,
        name: String,
        prepared: Prepared,
        replace: bool,
    ) -> Result<Imported, String> {
        let view = self.0.conductor.view();
        let p = &view.session.project;
        if view.epoch() != epoch || !target.matches(p) {
            return Err(CHANGED.into());
        }
        let source = &prepared.source;
        if source
            .pcm()
            .is_none_or(|pcm| pcm.sample_rate != self.sample_rate())
        {
            return Err("The output rate changed. Choose the file again.".into());
        }
        let mut cmds = Vec::new();
        let mut result = match &target {
            Destination::Locate(clip) => {
                let (track, old) = p.clip(clip.id).ok_or(CHANGED)?;
                let same = &old.audio.as_ref().ok_or(CHANGED)?.media == source;
                let message = if same {
                    cmds.push(Command::RecoverAudio {
                        media: source.clone(),
                    });
                    format!("Located {}", clip.name)
                } else if replace {
                    cmds.push(Command::ReplaceAudio {
                        clip: clip.id,
                        media: source.clone(),
                    });
                    format!("Replaced the audio for {}", clip.name)
                } else {
                    return Err(
                        "Confirm the different recording before replacing the sound.".into(),
                    );
                };
                Imported {
                    track: track.id,
                    clip: clip.id,
                    message,
                }
            }
            _ => {
                let (track, start) = match &target {
                    Destination::Timeline { track, start } => (track.as_deref(), *start),
                    Destination::Cell { track, .. } => (Some(track.as_ref()), 0),
                    Destination::Locate(_) => unreachable!(),
                };
                let track = match track {
                    Some(track) => track.id,
                    None => {
                        cmds.push(Command::AddAudioTrack {
                            name: name.clone(),
                            role: None,
                        });
                        TrackId(p.next_id)
                    }
                };
                let clip = ClipId(p.next_id + cmds.len() as u32);
                let mut audio = AudioClip::new(source.clone());
                audio.looped = matches!(target, Destination::Cell { .. });
                let mut message = format!("Copied {name} into the project");
                let len = if let Some(bpm) = audio.detect_tempo() {
                    let warp = crate::model::audio::Warp::new(bpm);
                    let ticks = warp.duration(source);
                    audio.warp = Some(warp);
                    message = format!("Warped from {bpm} BPM · {message}");
                    ticks
                } else {
                    let from = f64::from(start);
                    let seconds = source.frames as f64 / f64::from(source.sample_rate);
                    let end = crate::model::tempo::tick_after(
                        &p.tempo_changes,
                        p.tempo.bpm,
                        from,
                        seconds,
                    );
                    // Reserve the partial final tick of an unwarped recording,
                    // discounting floating point error at an exact tick boundary.
                    ((end - from - 8.0 * f64::EPSILON * end).ceil() as u32).max(1)
                };
                if start.checked_add(len).is_none() || len == u32::MAX {
                    return Err("This recording is too long to fit here.".into());
                }
                cmds.push(Command::AddAudioClip {
                    track,
                    name: name.clone(),
                    len,
                    audio: Arc::new(audio),
                });
                cmds.push(match &target {
                    Destination::Timeline { .. } => Command::PlaceClip {
                        clip,
                        start,
                        len,
                        offset: None,
                    },
                    Destination::Cell { scene, .. } => Command::SetSceneClip {
                        scene: scene.id,
                        track,
                        clip: Some(clip),
                    },
                    Destination::Locate(_) => unreachable!(),
                });
                Imported {
                    track,
                    clip,
                    message,
                }
            }
        };
        let next = p.next_id;
        let tempo = p.tempo;
        let changes = p.tempo_changes.clone();
        let allocates = !matches!(target, Destination::Locate(_));
        self.store_audio(epoch, &prepared)?;
        let tx = Transaction {
            at: At::Now,
            author: Author::User,
            label: result.message.clone(),
            cmds,
        };
        self.0
            .conductor
            .submit_checked(epoch, tx, CHANGED, move |current| {
                target.matches(current)
                    && (!allocates
                        || current.next_id == next
                            && current.tempo.bpm == tempo.bpm
                            && current.tempo_changes == changes)
            })
            .recv()
            .map_err(|why| why.to_string())?
            .map_err(|why| why.to_string())?;
        if source.sample_rate != self.sample_rate() {
            result.message.push_str(&format!(
                " · {} Hz → {} Hz",
                source.sample_rate,
                self.sample_rate()
            ));
        }
        Ok(result)
    }
}

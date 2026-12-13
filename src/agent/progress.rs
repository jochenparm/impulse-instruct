//! A turn owns its preview. The band keeps only a weak reference to the worker.

use std::sync::{Arc, Mutex, atomic::AtomicBool};

use super::{Activity, Status, tools::Stage};
use crate::{
    command::Author,
    conductor::View,
    model::{Clip, Project, Scene, Track, TrackId},
};

#[derive(Default)]
pub struct Progress {
    pub(super) listening: AtomicBool,
    draft: Mutex<Option<Draft>>,
}

struct Draft {
    scene: Arc<()>,
    parts: Vec<(Arc<Track>, Arc<Clip>)>,
}

impl Progress {
    pub(super) fn preview(&self, stage: &Stage, original: &[Arc<Track>], target: &Scene) {
        let project = &stage.session.project;
        let (Author::Agent(name), Some(scene)) = (&stage.author, project.scene(target.id)) else {
            return;
        };
        let parts = original
            .iter()
            .filter(|track| track.owner.as_ref() == Some(name))
            .filter_map(|track| {
                let id = scene.clips.get(&track.id)?;
                let clip = project
                    .track(track.id)?
                    .clips
                    .iter()
                    .find(|c| c.id == *id)?;
                // A player can replace a cell or edit its existing clip in place.
                let unchanged = target.clips.get(&track.id) == Some(id)
                    && track.clips.iter().any(|old| Arc::ptr_eq(old, clip));
                (!unchanged).then(|| (track.clone(), clip.clone()))
            })
            .collect();
        *self.draft.lock().unwrap_or_else(|e| e.into_inner()) = Some(Draft {
            scene: target.allocation.clone(),
            parts,
        });
    }
}

impl Status {
    /// Only show the part while this player still owes it on the same assignment.
    pub(crate) fn draft(
        &self,
        agent: &str,
        view: &View,
        project: &Project,
    ) -> Vec<(TrackId, Arc<Clip>)> {
        let Some((Activity::Composing, progress)) = self.active(agent) else {
            return Vec::new();
        };
        let Some(section) = self.sections.as_ref() else {
            return Vec::new();
        };
        if !self.jam || self.epoch != view.epoch() || !section.owed.iter().any(|name| name == agent)
        {
            return Vec::new();
        }
        let draft = progress.draft.lock().unwrap_or_else(|e| e.into_inner());
        let Some(draft) = draft.as_ref() else {
            return Vec::new();
        };
        let Some(scene) = section.next.and_then(|id| project.scene(id)) else {
            return Vec::new();
        };
        if !Arc::ptr_eq(&draft.scene, &scene.allocation) {
            return Vec::new();
        }
        draft
            .parts
            .iter()
            .filter_map(|(before, clip)| {
                let track = project.track_by_allocation(&before.allocation)?;
                (track.owner.as_deref() == Some(agent)
                    && Arc::ptr_eq(&before.assignment, &track.assignment))
                .then(|| (track.id, clip.clone()))
            })
            .collect()
    }
}

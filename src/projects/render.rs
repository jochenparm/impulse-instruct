//! Offline renders acquire the current sound, do their work off the conductor,
//! then submit one edit only if its source is still current.
use super::{Handle, lifecycle};
use crate::command::{At, Author, Command, Transaction, freeze};
use crate::engine::{
    bounce::{self, Studio},
    supervisor::CaptureAt,
};
use crate::model::Track;
use std::sync::Arc;

const CHANGED: &str = "The track, project or sound changed while rendering. Please try again.";

impl Handle {
    pub fn attach_renderer(&self, studio: Studio) {
        let _ = self.0.renderer.set(studio);
    }

    /// The caller retains the allocation it offered, even across a project reopen.
    /// Call from a worker: the project and its live engine remain available meanwhile.
    pub fn render_track(
        &self,
        target: &Arc<Track>,
        replace: bool,
        author: Author,
    ) -> Result<u64, String> {
        let _render = self
            .0
            .rendering
            .try_lock()
            .map_err(|_| "another track is rendering")?;
        let track = target.id;
        let handle = &self.0.conductor;
        let view = handle.view();
        let epoch = view.epoch();
        let session = &view.session;
        if !session
            .project
            .track(track)
            .is_some_and(|t| Arc::ptr_eq(t, target))
        {
            return Err(CHANGED.into());
        }
        freeze::ready(&session.project, &session.perf, &author, track)
            .map_err(|why| why.to_string())?;
        let studio = self
            .0
            .renderer
            .get()
            .ok_or("offline rendering is unavailable")?;

        // Save the state for Undo and cold reopen before retiring any helper.
        let (rev, sequence, seeds) = {
            let _guard = self.operation()?;
            self.wait_for_take(&author)?;
            let (saved, captured) = self.persist(CaptureAt::Checkpoint, None, lifecycle::WAIT)?;
            // Persisting a newly observed sound can itself add a history step.
            // Check its input against the request, then guard its receipt until commit.
            let input = captured.as_ref().map_or(saved, |c| c.revision);
            if input != session.project.rev || handle.view().epoch() != epoch {
                return Err(CHANGED.into());
            }
            let seeds = self.active().journal.states_at(saved)?.states;
            (
                saved,
                captured.map(|c| (c.engine_instance, c.sequence)),
                seeds,
            )
        };
        let render = if let Some(print) = &target.frozen {
            if !replace {
                return Err("the track is already frozen".into());
            }
            print.clone()
        } else {
            bounce::render_track(session, track, studio, self.0.sample_rate, seeds.clone())?
        };

        // Flush native edits once more and hold the sound only over the final commit.
        let _guard = self.operation()?;
        let (current, seal) = self.capture(CaptureAt::CursorMove, lifecycle::WAIT)?;
        if current.epoch() != epoch
            || current.session.project.rev != rev
            || seal.as_ref().map(|s| (s.engine_instance, s.sequence)) != sequence
            || seal.as_ref().is_some_and(|s| {
                s.states.iter().any(|seed| !seeds.contains(seed))
                    || seeds.iter().any(|seed| {
                        !s.states.contains(seed)
                            && !s
                                .unavailable
                                .iter()
                                .any(|(slot, plugin)| *slot == seed.0 && *plugin == seed.1)
                    })
            })
        {
            return Err(CHANGED.into());
        }
        let tx = Transaction {
            author,
            at: At::Now,
            label: if replace {
                "Bounce in place"
            } else {
                "Freeze track"
            }
            .into(),
            cmds: vec![Command::CommitRender {
                track,
                render,
                replace,
            }],
        };
        let target = target.clone();
        let active = session.perf.active.clone();
        let result = handle
            .submit_session_checked(epoch, tx, CHANGED, move |s| {
                s.project.rev == rev
                    && s.perf.active == active
                    && s.project
                        .track(track)
                        .is_some_and(|t| Arc::ptr_eq(t, &target))
            })
            .recv()
            .map_err(|_| "the conductor stopped while applying the render")?;
        drop(seal);
        result.map(|done| done.rev).map_err(|why| why.to_string())
    }
}

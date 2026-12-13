//! Connect a mixer or device gesture to a single live writing pass.
use super::{kit, tokens as t};
use crate::{
    command::{At, Author, Command, Transaction},
    conductor::{Handle, View},
    model::{LaneTarget, Track, TrackId},
};
use egui::{Id, PointerButton, Response, Stroke, StrokeKind, Ui};
use std::sync::Arc;

#[derive(Clone)]
struct Target {
    epoch: u64,
    track: TrackId,
    target: LaneTarget,
    pass: Arc<()>,
}
impl PartialEq for Target {
    fn eq(&self, other: &Self) -> bool {
        self.epoch == other.epoch
            && self.track == other.track
            && self.target == other.target
            && Arc::ptr_eq(&self.pass, &other.pass)
    }
}
impl Target {
    fn send(&self, handle: &Handle, value: Option<f64>) {
        let pass = self.pass.clone();
        let check = handle.clone();
        handle.submit_checked(
            self.epoch,
            Transaction {
                author: Author::User,
                at: At::Now,
                label: "Write automation".into(),
                cmds: vec![Command::TouchAutomation {
                    track: self.track,
                    target: self.target,
                    value,
                }],
            },
            "The automation pass ended",
            move |_| {
                check
                    .view()
                    .session
                    .perf
                    .writing
                    .as_ref()
                    .is_some_and(|p| Arc::ptr_eq(&p.id, &pass))
            },
        );
    }
}

fn held() -> Id {
    Id::unique("held automation control")
}

pub(super) fn finish(ui: &Ui, handle: &Handle) {
    if !ui.input(|i| i.pointer.primary_down())
        && let Some(target) = ui.data_mut(|d| d.remove_temp::<Option<Target>>(held()).flatten())
    {
        target.send(handle, None);
    }
}

pub(super) fn strip_label(handle: &Handle, view: &View, track: &Track) -> Option<String> {
    let pass = view.session.perf.writing.as_ref()?;
    let tick = super::transport::position(handle, view).1 as u64;
    let lane = track
        .automation_lanes
        .iter()
        .filter(|l| pass.contains(track.id, l.target))
        .max_by_key(|l| {
            (
                pass.holding(track.id, l.target, tick).is_some(),
                l.target == LaneTarget::Volume,
            )
        })?;
    let name = match lane.target {
        LaneTarget::Volume => "Volume",
        LaneTarget::Pan => "Pan",
        LaneTarget::Send { .. } => "Send",
        LaneTarget::Parameter { .. } => "Parameter",
    };
    Some(format!(
        "{name} · {}",
        super::timeline::mode_name(lane.mode)
    ))
}

pub(super) struct Control<'a> {
    handle: &'a Handle,
    target: Option<Target>,
    pub value: Option<f64>,
    pub active: bool,
    enabled: bool,
}
impl<'a> Control<'a> {
    pub fn new(handle: &'a Handle, view: &View, t: &Track, target: LaneTarget) -> Option<Self> {
        let line = t.automation_lanes.iter().find(|l| l.target == target)?;
        let perf = &view.session.perf;
        let pass = perf.writing.as_ref().filter(|p| p.contains(t.id, target));
        let tick = super::transport::position(handle, view).1 as u64;
        let value = if line.enabled
            && perf.playing
            && perf.audition.is_none()
            && perf
                .song
                .as_ref()
                .is_some_and(|s| s.timeline && !s.overrides.contains(&t.id))
        {
            view.timeline_position(tick).and_then(|at| {
                pass.and_then(|p| p.value_at(t.id, target, tick))
                    .or_else(|| line.value_at(at as f64))
            })
        } else {
            None
        };
        Some(Self {
            handle,
            value,
            target: pass.map(|p| Target {
                epoch: view.epoch(),
                track: t.id,
                target,
                pass: p.id.clone(),
            }),
            active: pass.is_some_and(|p| p.holding(t.id, target, tick).is_some()),
            enabled: line.enabled,
        })
    }

    /// True if this gesture belongs to the pass instead of the static control.
    pub fn gesture(&self, response: &Response, value: f64) -> bool {
        let painter = response.ctx.layer_painter(response.layer_id);
        let rect = response.rect;
        painter.circle_filled(
            rect.right_top() + egui::vec2(-t::SPACE_SM, t::SPACE_SM),
            t::SPACE_XS,
            if self.enabled { t::TEXT } else { t::TEXT_MUTED },
        );
        let allowed =
            kit::press_target(response, self.target.clone(), PointerButton::Primary).is_some();
        let Some(target) = &self.target else {
            return !allowed;
        };
        if self.active || response.dragged() {
            painter.rect_stroke(
                rect,
                t::RADIUS_SMALL,
                Stroke::new(t::STROKE_WIDTH, t::METER_CLIP),
                StrokeKind::Inside,
            );
        }
        if allowed && (response.changed() || response.drag_started()) {
            target.send(self.handle, Some(value));
            if let Some(old) = response.ctx.data_mut(|d| {
                let old = d.remove_temp::<Option<Target>>(held()).flatten();
                d.insert_temp(held(), Some(target.clone()));
                old
            }) && old != *target
            {
                old.send(self.handle, None);
            }
        }
        true
    }
}

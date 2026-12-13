//! A Browser drop belongs to the displayed track, or both sides of the gap.
//! The drop point is the release position even if the pointer has moved since.
use super::{devices, selection::EditSelection, state::DragPayload, tokens as t};
use crate::{
    command::{Created, Refusal},
    conductor::{Done, Handle},
    engine::registry::Registry,
    model::{Project, Track},
    ui::probe,
};
use egui::{DragAndDrop, PointerButton, Pos2, Rect, Stroke, Ui, pos2};
use std::sync::{Arc, Weak};

pub(super) fn pointer(ui: &Ui) -> Option<(Pos2, bool)> {
    let (position, released) = ui.input(|input| {
        let up = input.events.iter().find_map(|e| match e {
            egui::Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                ..
            } => Some(*pos),
            _ => None,
        });
        (up.or_else(|| input.pointer.interact_pos()), up.is_some())
    });
    let pos = position?;
    (ui.clip_rect().contains(pos) && ui.ctx().layer_id_at(pos) == Some(ui.layer_id()))
        .then_some((pos, released))
}

pub(super) struct Frame<'a> {
    pub project: &'a Project,
    pub visible: &'a [Arc<Track>],
    pub epoch: u64,
    pub handle: &'a Handle,
    pub registry: &'a Registry,
    pub selection: &'a EditSelection,
}

pub(super) enum Area<'a> {
    Scenes(Grid),
    Timeline {
        headers: &'a [egui::Response],
        append: Rect,
    },
}

pub(super) struct Grid {
    pub bounds: Rect,
    pub first: f32,
    pub header_end: f32,
    pub pitch: f32,
}

#[derive(Debug, PartialEq)]
enum Target {
    Gap(usize),
    Header(usize),
}

impl Grid {
    fn seam(&self, index: usize) -> f32 {
        (self.first + self.pitch * index as f32 - t::SPACE_XS * 0.5).max(self.first)
    }

    fn header(&self, index: usize) -> Rect {
        let start = self.first + self.pitch * index as f32;
        Rect::from_min_max(
            pos2(start, self.bounds.top()),
            pos2(start + self.pitch - t::SPACE_XS, self.header_end),
        )
    }

    fn target(&self, pos: Pos2, tracks: usize) -> Option<Target> {
        if !self.bounds.contains(pos) {
            return None;
        }
        let column = (pos.x - self.first + t::SPACE_XS * 0.5) / self.pitch;
        let gap = column.round() as usize;
        if gap <= tracks && (pos.x - self.seam(gap)).abs() <= t::SPACE_SM {
            return Some(Target::Gap(gap));
        }
        let track = column.floor() as usize;
        (track < tracks && self.header(track).contains(pos)).then_some(Target::Header(track))
    }

    fn show(&self, ui: &Ui, target: &Target, valid: bool) {
        let ink = if valid { t::HEAT } else { t::METER_CLIP };
        let stroke = Stroke::new(t::STROKE_WIDTH, ink);
        let painter = ui.painter_at(self.bounds);
        match *target {
            Target::Gap(gap) => {
                let x = self.seam(gap).max(self.bounds.left() + t::HAIRLINE);
                let top = self.bounds.top();
                painter.vline(x, self.bounds.y_range(), stroke);
                let span = x - t::SPACE_SM..=x + t::SPACE_SM;
                painter.hline(span, top + t::HAIRLINE, stroke);
                let id = format!("scenes.track.gap.{gap}");
                let rect = self
                    .bounds
                    .with_min_x(x - t::SPACE_SM)
                    .with_max_x(x + t::SPACE_SM);
                let r = ui.interact(
                    rect.intersect(self.bounds),
                    ui.make_persistent_id(&id),
                    egui::Sense::hover(),
                );
                r.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Label, valid, "Create track here")
                });
                probe::identify(&r, &id);
            }
            Target::Header(index) => {
                painter.rect_stroke(
                    self.header(index),
                    t::RADIUS_INNER,
                    stroke,
                    egui::StrokeKind::Inside,
                );
            }
        }
    }
}

type Reply = crossbeam_channel::Receiver<Result<Done, Refusal>>;

#[derive(Clone, Default)]
pub(super) struct PluginDrag {
    source: Weak<DragPayload>,
    order: Vec<Arc<()>>,
    pending: Option<(EditSelection, Reply)>,
    pub error: Option<String>,
}

impl PluginDrag {
    fn valid(&self, visible: &[Arc<Track>], target: &Target) -> bool {
        let same = |i: usize| match (self.order.get(i), visible.get(i)) {
            (Some(old), Some(now)) => Arc::ptr_eq(old, &now.allocation),
            (None, None) => true,
            _ => false,
        };
        match *target {
            Target::Gap(index) => same(index) && index.checked_sub(1).is_none_or(same),
            Target::Header(index) => same(index),
        }
    }

    pub fn show(&mut self, ui: &Ui, frame: Frame<'_>, area: Area<'_>) {
        let Some(payload) = DragAndDrop::payload::<DragPayload>(ui.ctx()) else {
            self.order.clear();
            return;
        };
        let DragPayload::Plugin(plugin) = &*payload else {
            return;
        };
        let project = frame.project;
        if !self.source.ptr_eq(&Arc::downgrade(&payload)) {
            self.source = Arc::downgrade(&payload);
            self.order = frame.visible.iter().map(|t| t.allocation.clone()).collect();
            self.error = None;
        }
        let Some((pos, released)) = pointer(ui) else {
            return;
        };
        let target = match &area {
            Area::Scenes(grid) => grid.target(pos, frame.visible.len()),
            Area::Timeline { headers, append } => {
                if append.contains(pos) {
                    Some(Target::Gap(headers.len()))
                } else {
                    headers
                        .iter()
                        .position(|r| r.rect.contains(pos))
                        .map(Target::Header)
                }
            }
        };
        let Some(target) = target else {
            return;
        };
        let valid = self.valid(frame.visible, &target);
        match area {
            Area::Scenes(grid) => grid.show(ui, &target, valid),
            Area::Timeline { headers, append } => {
                let rect = match target {
                    Target::Header(i) => headers[i].rect,
                    Target::Gap(_) => append,
                };
                ui.painter().rect_stroke(
                    rect,
                    t::RADIUS_INNER,
                    Stroke::new(t::STROKE_WIDTH, if valid { t::HEAT } else { t::METER_CLIP }),
                    egui::StrokeKind::Inside,
                );
            }
        }
        if !released {
            return;
        }
        DragAndDrop::clear_payload(ui.ctx());
        if !valid {
            self.error = Some("The track layout changed. Drop the plugin again.".into());
            return;
        }
        let registry = frame.registry;
        let epoch = frame.epoch;
        let reply = match target {
            Target::Gap(gap) => {
                // A folded group can hide several project tracks before this gap.
                let gap = frame
                    .visible
                    .get(gap)
                    .and_then(|next| project.tracks.iter().position(|t| t.id == next.id))
                    .unwrap_or(project.tracks.len());
                devices::drop_between_tracks(frame.handle, epoch, project, registry, gap, plugin)
            }
            Target::Header(index) => {
                let track = &frame.visible[index];
                let id = track.id;
                let allocation = track.allocation.clone();
                devices::drop_on_track(project, registry, id, plugin).map(|edit| {
                    frame.handle.submit_checked(
                        epoch,
                        edit.transaction(),
                        "The destination track changed. Drop the plugin again.",
                        move |p| {
                            p.track(id)
                                .is_some_and(|t| Arc::ptr_eq(&t.allocation, &allocation))
                        },
                    )
                })
            }
        };
        match reply {
            Some(reply) => self.pending = Some((frame.selection.clone(), reply)),
            None => self.error = Some("Cannot place that plugin here.".into()),
        }
    }

    pub fn poll(&mut self, handle: &Handle, epoch: u64, selection: &mut EditSelection) -> bool {
        let Some((selected, reply)) = self.pending.take() else {
            return false;
        };
        let done = match reply.try_recv() {
            Err(crossbeam_channel::TryRecvError::Empty) => {
                self.pending = Some((selected, reply));
                return false;
            }
            Err(crossbeam_channel::TryRecvError::Disconnected) => return false,
            Ok(Err(why)) => {
                self.error = Some(why.to_string());
                return false;
            }
            Ok(Ok(done)) => done,
        };
        // Publication can follow the captured frame. Undo and a fresh
        // allocation can also have reused this ID before we poll.
        let current = handle.view();
        current.epoch() == epoch
            && selection.unchanged_since(&selected)
            && select_created(&done, &current.session.project, selection)
    }
}

pub(super) fn select_created(
    done: &Done,
    project: &Project,
    selection: &mut EditSelection,
) -> bool {
    if let Some(Created::Track(id)) = done.created.first()
        && let Some(installed) = done.committed_tracks.iter().find(|t| t.id == *id)
        && let Some(track) = project.track(*id)
        && Arc::ptr_eq(&track.allocation, &installed.allocation)
    {
        selection.reconcile(|s| s.track(*id));
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        command::{At, Author, Command, Session, Transaction},
        conductor,
        model::TrackId,
    };
    use std::time::Duration;

    #[test]
    fn only_visible_gaps_and_live_headers_receive_the_plugin() {
        let mut grid = Grid {
            bounds: Rect::from_min_max(pos2(200., 40.), pos2(850., 600.)),
            first: 200.,
            header_end: 70.,
            pitch: t::SCENE_TRACK_WIDTH + t::SPACE_XS,
        };
        assert_eq!(grid.target(pos2(201., 55.), 0), Some(Target::Gap(0)));
        assert_eq!(grid.target(pos2(199., 55.), 2), None);
        assert_eq!(
            grid.target(grid.header(1).center(), 2),
            Some(Target::Header(1))
        );
        assert_eq!(grid.target(grid.header(2).center(), 2), None);
        assert_eq!(
            grid.target(pos2(grid.seam(2), 300.), 2),
            Some(Target::Gap(2))
        );
        assert_eq!(grid.target(pos2(grid.header(1).center().x, 300.), 2), None);
        grid.first -= grid.pitch;
        assert_eq!(grid.target(grid.header(0).center(), 2), None);
        assert_eq!(
            grid.target(grid.header(1).center(), 2),
            Some(Target::Header(1))
        );
        assert_eq!(
            grid.target(pos2(grid.seam(2), 50.), 2),
            Some(Target::Gap(2))
        );
    }

    #[test]
    fn a_late_reply_cannot_select_a_reused_track_or_replace_a_new_selection() {
        const WAIT: Duration = Duration::from_secs(3);
        let (handle, _ports, _) = conductor::spawn(Session::default(), Box::new(|_| true));
        let epoch = handle.view().epoch();
        let create = || Transaction {
            at: At::Now,
            author: Author::User,
            label: "Create".into(),
            cmds: vec![Command::AddTrack {
                name: "Sine".into(),
                role: None,
            }],
        };
        handle.submit(create()).recv_timeout(WAIT).unwrap().unwrap();
        let done = handle
            .submit_checked(epoch, create(), "gap changed", |_| true)
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap();
        let poll = |issued: &EditSelection, selection: &mut EditSelection| {
            let (send, reply) = crossbeam_channel::bounded(1);
            send.send(Ok(done.clone())).unwrap();
            let mut drop = PluginDrag {
                pending: Some((issued.clone(), reply)),
                ..Default::default()
            };
            drop.poll(&handle, epoch, selection)
        };
        let initial = EditSelection::default();
        let mut selection = initial.clone();
        assert!(poll(&initial, &mut selection));
        assert_eq!(selection.focus, super::super::Selection::Track(TrackId(1)));
        selection.track(TrackId(0));
        assert!(!poll(&initial, &mut selection));
        assert_eq!(selection.focus, super::super::Selection::Track(TrackId(0)));

        // A later click still owns focus when it returns to the same header.
        for revisit in [false, true] {
            let issued = selection.clone();
            if revisit {
                selection.track(TrackId(1));
            }
            selection.track(TrackId(0));
            assert!(!poll(&issued, &mut selection));
            assert_eq!(selection.focus, super::super::Selection::Track(TrackId(0)));
        }
        let issued = selection.clone();
        selection.reconcile(|s| s.track(TrackId(0)));
        assert!(poll(&issued, &mut selection));
        assert_eq!(selection.focus, super::super::Selection::Track(TrackId(1)));

        assert!(handle.undo().recv_timeout(WAIT).unwrap().is_some());
        handle.submit(create()).recv_timeout(WAIT).unwrap().unwrap();
        assert!(handle.view().session.project.track(TrackId(1)).is_some());
        selection.clear();
        let issued = selection.clone();
        assert!(!poll(&issued, &mut selection));
        assert_eq!(selection, EditSelection::default());
    }
}

//! Context menus keep the target that received the secondary press, including
//! its track/clip allocations if another writer reuses their numeric IDs.
use super::{
    Selection, Workspace, clipboard,
    kit::{self, shortcuts::Action},
    selection::{Cell, EditSelection, Items},
};
use crate::{
    command::{At, Author, Command, Transaction},
    conductor::{Done, Handle, View},
    model::{ClipId, Placement, Project, TrackId},
};
use egui::{Context, Id, PointerButton, Pos2, Response, Ui};
use std::sync::Arc;

#[derive(Clone, Copy)]
pub(super) enum Target {
    Cell(Cell),
    Track(TrackId),
    Placement(TrackId, Placement, u32, u32),
    Time(TrackId, u32, u32),
    Note(TrackId, ClipId, u32, u32),
}

impl Target {
    fn select(self, s: &mut EditSelection) {
        use super::selection::Cursor;
        let inside_range = |track, tick| matches!(&s.items,Items::Time{tracks,start,end} if tracks.contains(&track) && (*start..*end).contains(&u64::from(tick)));
        match self {
            Self::Cell(c) => {
                if !s.has_cell(c) {
                    s.cell(c, false);
                }
                s.focus = Selection::Clip(c.track, c.clip);
                s.cursor = c.scene.map(|scene| Cursor::Scene(c.track, scene));
            }
            Self::Track(t) => s.track(t),
            Self::Placement(t, _, tick, _) | Self::Time(t, tick, _) if inside_range(t, tick) => {}
            Self::Placement(t, p, ..) => {
                if !s.has_placement(t, p) {
                    s.placement(t, p, false);
                }
                s.focus = Selection::Clip(t, p.clip);
                s.cursor = Some(Cursor::Timeline(t, u64::from(p.start)));
            }
            Self::Time(t, _, snap) => s.timeline_cursor(t, u64::from(snap)),
            Self::Note(t, c, id, at) => {
                if !s.note_ids(c).contains(&id) {
                    s.notes(t, c, at, [id].into_iter().collect());
                }
                s.cursor = Some(Cursor::Editor(c, at));
            }
        }
    }
}

#[derive(Clone)]
struct Press {
    epoch: u64,
    clipboard: clipboard::Kind,
    selection: EditSelection,
    pos: Pos2,
}

impl Press {
    fn open(mut self, widget: Id, project: &Project, target: Target) -> Open {
        // A pending Timeline receipt can keep placements selected after their tracks disappear.
        // Use the visible items for commands and keep the pending selection for the workspace.
        let mut selection = self.selection.clone();
        selection.retain_live_items(project, true);
        target.select(&mut selection);
        target.select(&mut self.selection);
        Open {
            widget,
            epoch: self.epoch,
            clipboard: self.clipboard,
            project: Arc::new(project.clone()),
            selection,
            workspace_selection: self.selection,
            split_at: match target {
                Target::Placement(_, _, _, snap) | Target::Time(_, _, snap) => Some(snap),
                _ => None,
            },
        }
    }
}

#[derive(Clone)]
pub(super) struct Open {
    widget: Id,
    epoch: u64,
    clipboard: clipboard::Kind,
    project: Arc<Project>,
    selection: EditSelection,
    workspace_selection: EditSelection,
    split_at: Option<u32>,
}

impl Open {
    pub(super) fn matches(&self, now: &Project) -> bool {
        let before = &self.project;
        let same_track = |t| {
            before
                .track(t)
                .zip(now.track(t))
                .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
        };
        let same_cell = |c: &Cell| {
            same_track(c.track)
                && c.scene.is_none_or(|s| {
                    before
                        .scene(s)
                        .zip(now.scene(s))
                        .is_some_and(|(a, b)| std::ptr::eq(a, b))
                })
        };
        before.locks == now.locks
            && match &self.selection.items {
                Items::Clips(cells) => cells.iter().all(same_cell),
                Items::Time { tracks, .. } => tracks.iter().copied().all(same_track),
                Items::Placements(ps) => ps.iter().all(|(t, _)| same_track(*t)),
                _ => match self.selection.focus {
                    Selection::Clip(t, _) | Selection::Track(t) => same_track(t),
                    Selection::None => false,
                },
            }
    }

    pub fn submit(
        &self,
        handle: &Handle,
        tx: Transaction,
    ) -> crossbeam_channel::Receiver<Result<Done, crate::command::Refusal>> {
        let target = self.clone();
        let allocates = tx.cmds.iter().any(|c| matches!(c, Command::AddClip { .. }));
        handle.submit_checked(self.epoch, tx, "The menu target changed", move |now| {
            target.matches(now) && (!allocates || target.project.next_id == now.next_id)
        })
    }

    pub fn notes(&self, ui: &mut Ui) {
        if let Some(action) = kit::shortcuts::note_items(ui, self.selection.has_notes(), "context")
        {
            ui.ctx()
                .data_mut(|d| d.insert_temp(action_id(), (self.clone(), Some(action))));
        }
    }

    pub fn placements(
        &self,
        ui: &mut Ui,
        handle: &Handle,
        timeline: &mut super::timeline::Timeline,
    ) {
        let Some(at) = self.split_at else { return };
        if !matches!(
            self.selection.items,
            Items::Time { .. } | Items::Placements(_)
        ) {
            return;
        }
        for action in [Action::Split, Action::Join] {
            let plan = timeline.plan(action, &self.project, &self.selection, at);
            if action.entry().item_in(ui, plan.is_some(), "context")
                && let Some(plan) = plan
            {
                timeline.arrange(handle, self.epoch, &self.workspace_selection, plan);
            }
        }

        let Items::Placements(ps) = &self.selection.items else {
            return;
        };
        let name = "Remove selected placements";
        if kit::button(ui, "context.remove", name).clicked() {
            let cmds = ps
                .iter()
                .map(|(track, p)| Command::RemovePlacement {
                    track: *track,
                    start: p.start,
                    expected: Some(*p),
                })
                .collect();
            drop(self.submit(
                handle,
                Transaction {
                    cmds,
                    label: name.into(),
                    at: At::Now,
                    author: Author::User,
                },
            ));
            ui.close();
        }
    }
}

fn source_id() -> Id {
    Id::unique("window.context.frame")
}
fn open_id() -> Id {
    Id::unique("window.context.open")
}
fn action_id() -> Id {
    Id::unique("window.context.action")
}

pub(super) fn begin(ctx: &Context, view: &View, workspace: &Workspace) {
    let press = ctx.input(|i| {
        i.events.iter().find_map(|e| match e {
            egui::Event::PointerButton {
                button: PointerButton::Secondary,
                pressed: true,
                pos,
                ..
            } => Some(*pos),
            _ => None,
        })
    });
    ctx.data_mut(|d| {
        d.remove::<Press>(source_id());
        if let Some(pos) = press {
            d.remove::<Open>(open_id());
            d.insert_temp(
                source_id(),
                Press {
                    pos,
                    epoch: view.epoch(),
                    clipboard: workspace.clipboard.kind(),
                    selection: workspace.selection.clone(),
                },
            );
        }
    });
    if press.is_none()
        && !ctx.input(|i| {
            i.pointer.button_down(PointerButton::Secondary)
                || i.pointer.button_released(PointerButton::Secondary)
        })
        && !egui::Popup::is_any_open(ctx)
    {
        ctx.data_mut(|d| d.remove::<Open>(open_id()));
    }
}

pub(super) fn show(
    response: &Response,
    project: &Project,
    target: impl FnOnce(Pos2) -> Option<Target>,
    domain: impl FnOnce(&mut Ui, &Open),
) {
    let ctx = &response.ctx;
    if (response.is_pointer_button_down_on() || response.secondary_clicked())
        && let Some(press) = ctx.data(|d| d.get_temp::<Press>(source_id()))
        && let Some(target) = target(press.pos)
    {
        let open = press.open(response.id, project, target);
        ctx.data_mut(|d| d.insert_temp(open_id(), open));
    }
    egui::Popup::context_menu(response).show(|ui| {
        let Some(open) = ctx
            .data(|d| d.get_temp::<Open>(open_id()))
            .filter(|o| o.widget == response.id)
        else {
            ui.close();
            return;
        };
        if !open.matches(project) {
            ui.close();
            return;
        }
        if response.secondary_clicked() {
            ctx.data_mut(|d| d.insert_temp(action_id(), (open.clone(), None::<Action>)));
        }
        for (action, enabled) in [
            (
                Action::Copy,
                clipboard::can_copy(&open.project, &open.selection),
            ),
            (
                Action::Paste,
                open.clipboard.can_paste(&open.project, &open.selection),
            ),
        ] {
            if action.entry().item_in(ui, enabled, "context") {
                ctx.data_mut(|d| d.insert_temp(action_id(), (open.clone(), Some(action))));
            }
        }
        if !matches!(open.selection.items, Items::None) {
            let enabled = open.selection.has_notes()
                || clipboard::Clipboard::can_duplicate(&open.project, &open.selection);
            if Action::Duplicate.entry().item_in(ui, enabled, "context") {
                ctx.data_mut(|d| {
                    d.insert_temp(action_id(), (open.clone(), Some(Action::Duplicate)))
                });
            }
        }
        domain(ui, &open);
    });
}

pub(super) fn finish(
    ctx: &Context,
    workspace: &mut Workspace,
    view: &View,
    notes: &mut super::notes::Actions,
) {
    let Some((open, action)) = ctx.data_mut(|d| {
        let a = d.get_temp::<(Open, Option<Action>)>(action_id());
        d.remove::<(Open, Option<Action>)>(action_id());
        a
    }) else {
        return;
    };
    let current = view.project_at(workspace.handle.clock().1);
    if open.epoch != view.epoch() || !open.matches(current) {
        return;
    }
    match action {
        None => {
            workspace
                .timeline
                .follow_empty_lane_cursor(&open.workspace_selection);
            workspace.selection = open.workspace_selection;
        }
        Some(Action::Copy) => {
            workspace.clipboard.copy_at(&open.project, &open.selection);
        }
        Some(Action::Paste) => {
            workspace.clipboard.paste_at(
                &workspace.handle,
                open.epoch,
                current,
                &open.selection,
                Some(&open.project),
            );
        }
        Some(Action::Duplicate) if !open.selection.has_notes() => workspace.clipboard.duplicate_at(
            &workspace.handle,
            open.epoch,
            &open.project,
            &open.selection,
        ),
        Some(action @ (Action::Notes(_) | Action::Duplicate)) => notes.run(
            action,
            &workspace.handle,
            open.epoch,
            &open.project,
            &open.selection,
            workspace.editors.note_step(),
        ),
        _ => {}
    }
}

#[cfg(test)]
mod tests;

//! Group membership is part of the project. Folding is shared between
//! views in this window and only follows the original track allocation.
use super::{Workspace, kit, selection::EditSelection, tokens as t, track_drop};
use crate::{
    command::{At, Author, Command, Refusal, Transaction},
    conductor::{Done, Handle, View},
    library::Destination,
    model::{Project, Track, TrackId, TrackTree},
    ui::probe,
};
use egui::{Context, Rect, Sense, Stroke, Ui, vec2};
use std::{borrow::Cow, collections::BTreeMap, sync::Arc};

#[derive(Default)]
pub(super) struct Groups {
    folded: BTreeMap<TrackId, Destination>,
    pending: Option<(
        EditSelection,
        crossbeam_channel::Receiver<Result<Done, Refusal>>,
    )>,
    error: Option<String>,
}

pub(super) struct Rows<'a> {
    pub tracks: Cow<'a, [Arc<Track>]>,
    pub tree: TrackTree,
    project: &'a Project,
}

impl<'a> Rows<'a> {
    pub fn members(&self, track: &Track) -> &'a [Arc<Track>] {
        let span = &self.tree[&track.id].range;
        &self.project.tracks[span.start + 1..span.end]
    }

    pub fn brackets(&self, ui: &Ui, origin: egui::Pos2, pitch: f32) {
        for (i, t) in self.tracks.iter().enumerate().filter(|(_, t)| t.is_group()) {
            let group = &self.tree[&t.id];
            let past = self
                .tracks
                .partition_point(|track| self.tree[&track.id].range.start < group.range.end);
            let y = origin.y + (group.depth.min(3) as f32 * t::SPACE_XS) + t::HAIRLINE;
            ui.painter().hline(
                origin.x + i as f32 * pitch..=origin.x + past as f32 * pitch - t::SPACE_XS,
                y,
                Stroke::new(t::STROKE_WIDTH, t::TRACKS[usize::from(t.color)].1),
            );
        }
    }

    pub fn summary(&self, track: &Track) -> String {
        self.members(track)
            .iter()
            .filter(|t| t.parent == Some(track.id))
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl Groups {
    pub fn rows<'a>(&self, project: &'a Project) -> Rows<'a> {
        let tree = project.track_tree();
        let tracks = if self.folded.is_empty() {
            Cow::Borrowed(project.tracks.as_slice())
        } else {
            let mut list = Vec::new();
            let mut at = 0;
            while let Some(t) = project.tracks.get(at) {
                list.push(t.clone());
                at = if self.folded(t) {
                    tree[&t.id].range.end
                } else {
                    at + 1
                };
            }
            Cow::Owned(list)
        };
        Rows {
            tracks,
            tree,
            project,
        }
    }

    fn folded(&self, track: &Track) -> bool {
        self.folded
            .get(&track.id)
            .is_some_and(|d| d == &Destination::new(track))
    }

    pub fn chevron(&mut self, ui: &Ui, track: &Track, rect: Rect, base: &str) {
        let folded = self.folded(track);
        let id = format!("{base}.fold");
        let hit = ui.interact(rect, ui.make_persistent_id(&id), Sense::click());
        let verb = if folded { "Expand" } else { "Fold" };
        probe::identify(&hit, &id);
        hit.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{verb} {}", track.name))
        });
        let center = rect.center();
        let (a, b) = (t::SPACE_XS, t::STROKE_WIDTH);
        let points = if folded {
            [vec2(-b, -a), egui::Vec2::X * b, vec2(-b, a)]
        } else {
            [vec2(-a, -b), egui::Vec2::Y * b, vec2(a, -b)]
        };
        let ink = if hit.hovered() || hit.has_focus() {
            t::HEAT
        } else {
            t::TEXT
        };
        ui.painter_at(rect).add(egui::Shape::line(
            points.map(|v| center + v).to_vec(),
            Stroke::new(t::STROKE_WIDTH, ink),
        ));
        let target = Destination::new(track);
        if kit::clicked_on(&hit, (target.clone(), folded)) {
            if folded {
                self.folded.remove(&track.id);
            } else {
                self.folded.insert(track.id, target);
            }
            ui.ctx().request_repaint();
        }
    }

    pub fn finish(&mut self, ctx: &Context, handle: &Handle, selection: &mut EditSelection) {
        if let Some((old, reply)) = self.pending.take() {
            match reply.try_recv() {
                Ok(Ok(done)) if selection.unchanged_since(&old) => {
                    let view = handle.view();
                    let p = &view.session.project;
                    if track_drop::select_created(&done, p, selection)
                        && let Some(track) = selection.focused_track().and_then(|id| p.track(id))
                    {
                        selection.reconcile(|s| s.choose_header(track, false));
                    }
                }
                Ok(Err(why)) => self.error = Some(why.to_string()),
                Err(crossbeam_channel::TryRecvError::Empty) => self.pending = Some((old, reply)),
                _ => {}
            }
        }
        if let Some(reason) = &self.error {
            let mut open = true;
            egui::Window::new("Group tracks")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| probe::identify(&ui.label(reason), "group.error"));
            if !open {
                self.error = None;
            }
        }
    }
}

impl Workspace {
    pub(super) fn group_tracks(&mut self, view: &View) {
        let project = view.project_at(self.handle.clock().1);
        let Some(tracks) = self.selection.group_targets(project) else {
            return;
        };
        self.group_edit(
            view,
            project,
            "Group tracks",
            Command::GroupTracks {
                tracks,
                name: "Group".into(),
            },
        );
    }

    pub(super) fn group_edit(
        &mut self,
        view: &View,
        project: &Project,
        label: &str,
        command: Command,
    ) {
        if self.groups.pending.is_some() {
            return;
        }
        // The entire subtree moves with the selected header.
        let tracks = project.tracks.clone();
        let tx = Transaction {
            at: At::Now,
            author: Author::User,
            label: label.into(),
            cmds: vec![command],
        };
        let reply = self.handle.submit_checked(
            view.epoch(),
            tx,
            "The tracks changed. Select them again.",
            move |p| {
                p.tracks.len() == tracks.len()
                    && p.tracks.iter().zip(&tracks).all(|(a, b)| Arc::ptr_eq(a, b))
            },
        );
        self.groups.pending = Some((self.selection.clone(), reply));
    }
}

//! The window's focused object, edit selection and paste position.
pub(super) mod band;
pub(super) mod create;
use super::Selection;
use crate::model::{Clip, ClipId, ParamTarget, Placement, Project, SceneId, TrackId};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Cell {
    pub track: TrackId,
    pub scene: Option<SceneId>,
    pub clip: ClipId,
}

impl Cell {
    pub fn is_live(self, project: &Project) -> bool {
        self.clip_in(project).is_some()
    }

    pub(super) fn clip_in(self, project: &Project) -> Option<&Clip> {
        if let Some(scene) = self.scene
            && project.scene(scene)?.clips.get(&self.track) != Some(&self.clip)
        {
            return None;
        }
        project
            .track(self.track)?
            .clips
            .iter()
            .find(|c| c.id == self.clip)
            .map(AsRef::as_ref)
    }

    fn cursor(self) -> Option<Cursor> {
        self.scene.map(|scene| Cursor::Scene(self.track, scene))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum Items {
    #[default]
    None,
    Clips(Vec<Cell>),
    Placements(Vec<(TrackId, Placement)>),
    Time {
        tracks: Vec<TrackId>,
        start: u64,
        end: u64,
    },
    Notes {
        clip: ClipId,
        ids: BTreeSet<u32>,
    },
    Points {
        clip: ClipId,
        target: ParamTarget,
        ticks: BTreeSet<u32>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cursor {
    Scene(TrackId, SceneId),
    Timeline(TrackId, u64),
    /// A time explicitly chosen on the ruler or in Arrange. Keep the edit selection intact.
    TimelineInsert(Option<TrackId>, u32),
    Editor(ClipId, u32),
    Lane(ClipId, ParamTarget, u32),
}

/// Keep the occurrence's meter while editing notes or points inside a clip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Origin {
    Scene(SceneId),
    Timeline(Placement),
}

#[derive(Clone, Debug, Default)]
pub(super) struct EditSelection {
    headers: Vec<(TrackId, crate::library::Destination)>,
    pub origin: Option<Origin>,
    pub focus: Selection,
    pub items: Items,
    pub cursor: Option<Cursor>,
    choice: u64,
}

// Two selections can describe the same objects even after another gesture.
impl PartialEq for EditSelection {
    fn eq(&self, other: &Self) -> bool {
        self.origin == other.origin
            && self.headers == other.headers
            && self.focus == other.focus
            && self.items == other.items
            && self.cursor == other.cursor
    }
}

impl Eq for EditSelection {}

impl EditSelection {
    /// A delayed reply may follow the selection only if the user left it alone.
    pub fn unchanged_since(&self, issued: &Self) -> bool {
        self.choice == issued.choice && self == issued
    }

    fn new_choice(&mut self) {
        self.headers.clear();
        self.choice = self.choice.wrapping_add(1);
    }

    pub fn clear(&mut self) {
        self.new_choice();
        self.origin = None;
        self.focus = Selection::None;
        self.items = Items::None;
        self.cursor = None;
    }

    /// A frame refresh or delayed command reply may change the selected items.
    /// Only a new user gesture may replace an explicitly chosen insertion point.
    pub fn reconcile(&mut self, update: impl FnOnce(&mut Self)) {
        let cursor = self.cursor;
        let choice = self.choice;
        update(self);
        self.choice = choice;
        if matches!(cursor, Some(Cursor::TimelineInsert(..))) {
            self.cursor = cursor;
        }
    }

    /// Reconcile the shared selection with the project displayed in this frame.
    /// Timeline can keep an optimistic placement selection until its edit is acknowledged.
    pub fn retain_live_items(&mut self, project: &Project, prune_placements: bool) {
        if self
            .headers
            .iter()
            .any(|(_, target)| !target.matches(project))
        {
            self.reconcile(Self::clear);
        }
        match &self.items {
            Items::Clips(_) => self.retain_live_cells(project),
            Items::Placements(placements) if prune_placements => {
                let exists = |(track, p): &(TrackId, Placement)| {
                    project
                        .track(*track)
                        .is_some_and(|t| t.timeline.contains(p))
                };
                if !placements.iter().all(exists) {
                    let live = placements.iter().copied().filter(exists).collect();
                    self.reconcile(|s| s.placements(live, false));
                }
            }
            Items::Notes { clip, .. } | Items::Points { clip, .. } => {
                if let Some((_, clip)) = project.clip(*clip) {
                    self.retain_clip_items(clip);
                } else {
                    self.reconcile(Self::clear);
                }
            }
            Items::Time { tracks, start, end }
                if tracks.iter().any(|id| project.track(*id).is_none()) =>
            {
                let tracks = tracks
                    .iter()
                    .copied()
                    .filter(|id| project.track(*id).is_some())
                    .collect();
                let (start, end) = (*start, *end);
                self.reconcile(|s| s.time(tracks, start, end));
            }
            _ => {}
        }
    }

    pub fn retain_clip_items(&mut self, clip: &Clip) {
        match &mut self.items {
            Items::Notes {
                clip: selected,
                ids,
            } if *selected == clip.id && !ids.is_empty() => {
                let live = clip.notes.iter().filter(|n| ids.contains(&n.id));
                if live.clone().count() != ids.len() {
                    *ids = live.map(|n| n.id).collect();
                }
            }
            Items::Points {
                clip: selected,
                target,
                ticks,
            } if *selected == clip.id && !ticks.is_empty() => {
                if let Some(lane) = clip.automation.iter().find(|lane| lane.target == *target) {
                    ticks.retain(|tick| lane.points.binary_search_by_key(tick, |p| p.tick).is_ok());
                } else {
                    ticks.clear();
                }
            }
            _ => {}
        }
    }

    pub fn track(&mut self, track: TrackId) {
        self.clear();
        self.focus = Selection::Track(track);
    }

    pub fn header(&mut self, ui: &egui::Ui, track: &crate::model::Track) {
        let extend = ui.input(|i| i.modifiers.shift || i.modifiers.command);
        self.choose_header(track, extend);
    }

    pub fn choose_header(&mut self, track: &crate::model::Track, extend: bool) {
        let selected = std::mem::take(&mut self.headers);
        self.clear();
        if extend {
            self.headers = selected;
        }
        if let Some(i) = self.headers.iter().position(|(id, _)| *id == track.id) {
            self.headers.remove(i);
        } else {
            self.headers
                .push((track.id, crate::library::Destination::new(track)));
        }
        self.focus = self
            .headers
            .last()
            .map_or(Selection::None, |(id, _)| Selection::Track(*id));
    }

    pub fn highlights(&self, id: TrackId) -> bool {
        self.focused_track() == Some(id) || self.headers.iter().any(|(t, _)| *t == id)
    }

    pub fn group_targets(&self, project: &Project) -> Option<Vec<TrackId>> {
        if !matches!(self.focus, Selection::Track(_)) {
            return None;
        }
        let parent = project.track(self.headers.first()?.0)?.parent;
        self.headers
            .iter()
            .map(|(id, d)| {
                (d.matches(project) && project.track(*id)?.parent == parent).then_some(*id)
            })
            .collect()
    }

    pub fn scene_cursor(&mut self, track: TrackId, scene: SceneId) {
        self.track(track);
        self.cursor = Some(Cursor::Scene(track, scene));
    }

    pub fn timeline_cursor(&mut self, track: TrackId, tick: u64) {
        self.track(track);
        self.cursor = Some(Cursor::Timeline(track, tick));
    }

    pub fn choose_insertion(&mut self, project: &Project, tick: u32) {
        self.new_choice();
        let track = self
            .focused_track()
            .or_else(|| project.tracks.first().map(|t| t.id));
        self.cursor = Some(Cursor::TimelineInsert(track, tick));
    }

    pub fn clip_paste_track(&self) -> Option<TrackId> {
        match self.cursor {
            Some(Cursor::TimelineInsert(track, _)) => track,
            _ => self.focused_track(),
        }
    }

    pub(super) fn focused_track(&self) -> Option<TrackId> {
        match self.focus {
            Selection::Track(t) | Selection::Clip(t, _) => Some(t),
            Selection::None => None,
        }
    }

    pub fn cell(&mut self, cell: Cell, extend: bool) {
        if extend
            && let Items::Clips(cells) = &mut self.items
            && let Some(i) = cells.iter().position(|c| *c == cell)
        {
            cells.remove(i);
            let remaining = std::mem::take(cells);
            self.cells(remaining, false);
            return;
        }
        self.cells(vec![cell], extend);
    }

    pub fn cells(&mut self, cells: Vec<Cell>, extend: bool) {
        let start = cells.first().copied();
        let mut selected = match std::mem::take(&mut self.items) {
            Items::Clips(existing) if extend => existing,
            _ => Vec::new(),
        };
        for cell in cells {
            if !selected.contains(&cell) {
                selected.push(cell);
            }
        }
        if let Some(cell) = start.or_else(|| selected.first().copied()) {
            self.new_choice();
            self.focus = Selection::Clip(cell.track, cell.clip);
            self.origin = cell.scene.map(Origin::Scene);
            self.cursor = cell.cursor();
            self.items = Items::Clips(selected);
        } else {
            self.clear();
        }
    }

    pub fn retain_live_cells(&mut self, project: &Project) {
        let Items::Clips(cells) = &mut self.items else {
            return;
        };
        let insertion = self
            .cursor
            .filter(|c| matches!(c, Cursor::TimelineInsert(..)));
        let count = cells.len();
        cells.retain(|c| c.is_live(project));
        if count == cells.len()
            || cells.iter().any(|c| {
                self.focus == Selection::Clip(c.track, c.clip)
                    && self.origin == c.scene.map(Origin::Scene)
            })
        {
            return;
        }
        if let Some(first) = cells.first() {
            self.focus = Selection::Clip(first.track, first.clip);
            self.origin = first.scene.map(Origin::Scene);
            self.cursor = insertion.or_else(|| first.cursor());
        } else {
            self.clear();
            self.cursor = insertion;
        }
    }

    pub fn has_cell(&self, cell: Cell) -> bool {
        matches!(&self.items, Items::Clips(cells) if cells.contains(&cell))
    }

    pub fn placement(&mut self, track: TrackId, p: Placement, extend: bool) {
        if extend
            && let Items::Placements(ps) = &mut self.items
            && let Some(i) = ps.iter().position(|pair| *pair == (track, p))
        {
            ps.remove(i);
            let remaining = std::mem::take(ps);
            self.placements(remaining, false);
            return;
        }
        self.placements(vec![(track, p)], extend);
    }

    pub fn placements(&mut self, placements: Vec<(TrackId, Placement)>, extend: bool) {
        let start = placements.first().copied();
        let mut selected = match std::mem::take(&mut self.items) {
            Items::Placements(existing) if extend => existing,
            _ => Vec::new(),
        };
        for p in placements {
            if !selected.contains(&p) {
                selected.push(p);
            }
        }
        if let Some((track, p)) = start.or_else(|| selected.first().copied()) {
            self.new_choice();
            self.focus = Selection::Clip(track, p.clip);
            self.origin = Some(Origin::Timeline(p));
            self.cursor = Some(Cursor::Timeline(track, u64::from(p.start)));
            self.items = Items::Placements(selected);
        } else {
            self.clear();
        }
    }

    pub fn has_placement(&self, track: TrackId, p: Placement) -> bool {
        matches!(&self.items, Items::Placements(ps) if ps.contains(&(track,p)))
    }

    pub fn time(&mut self, tracks: Vec<TrackId>, start: u64, end: u64) {
        if let Some(&first) = tracks.first() {
            self.timeline_cursor(first, start.min(end));
            if start != end {
                self.items = Items::Time {
                    tracks,
                    start: start.min(end),
                    end: start.max(end),
                };
            }
        } else {
            self.clear();
        }
    }

    pub fn has_notes(&self) -> bool {
        matches!((&self.items, self.focus), (Items::Notes { clip, ids }, Selection::Clip(_, c)) if *clip == c && !ids.is_empty())
    }

    pub fn note_ids(&self, clip: ClipId) -> BTreeSet<u32> {
        match &self.items {
            Items::Notes { clip: owner, ids } if *owner == clip => ids.clone(),
            _ => BTreeSet::new(),
        }
    }

    pub fn notes(&mut self, track: TrackId, clip: ClipId, tick: u32, ids: BTreeSet<u32>) {
        self.new_choice();
        self.focus = Selection::Clip(track, clip);
        self.cursor = Some(Cursor::Editor(clip, tick));
        self.items = Items::Notes { clip, ids };
    }

    pub fn point_ticks(&self, clip: ClipId, target: ParamTarget) -> BTreeSet<u32> {
        match &self.items {
            Items::Points {
                clip: owner,
                target: t,
                ticks,
            } if *owner == clip && *t == target => ticks.clone(),
            _ => BTreeSet::new(),
        }
    }

    pub fn points(
        &mut self,
        track: TrackId,
        clip: ClipId,
        target: ParamTarget,
        tick: u32,
        ticks: BTreeSet<u32>,
    ) {
        self.new_choice();
        self.focus = Selection::Clip(track, clip);
        self.cursor = Some(Cursor::Lane(clip, target, tick));
        self.items = Items::Points {
            clip,
            target,
            ticks,
        };
    }
}

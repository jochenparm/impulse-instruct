//! Project snapshots and the views of history used by the conductor and window.
use std::collections::BTreeMap;
use std::sync::Arc;

use super::{CursorAction, UNDO_DEPTH};
use crate::command::Author;
use crate::engine::supervisor::{Seed, SettledState, SlotKey, all_slots};
use crate::history::Step;
use crate::history_tree::{HistoryTree, Refusal, StepInfo};
use crate::model::Project;

type SlotSounds = BTreeMap<SlotKey, (String, Arc<[u8]>)>;

/// Snapshots share unchanged sounds. A confirmed empty sound supersedes an older patch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sounds(Arc<SlotSounds>);

impl Sounds {
    pub(crate) fn from_seeds(seeds: Vec<Seed>) -> Self {
        Self(Arc::new(
            seeds
                .into_iter()
                .map(|(slot, plugin, bytes)| (slot, (plugin, Arc::from(bytes))))
                .collect(),
        ))
    }

    pub(crate) fn seeds(&self) -> Vec<Seed> {
        self.0
            .iter()
            .map(|(&slot, (plugin, bytes))| (slot, plugin.clone(), bytes.to_vec()))
            .collect()
    }

    pub(crate) fn stored(mut self) -> Self {
        if self.0.values().any(|(_, bytes)| bytes.is_empty()) {
            Arc::make_mut(&mut self.0).retain(|_, (_, bytes)| !bytes.is_empty());
        }
        self
    }

    /// Reuse the unchanged state of each slot when the writer freezes another revision.
    pub(crate) fn replace_stored(&mut self, seeds: Vec<Seed>) {
        let map = seeds
            .into_iter()
            .filter(|(_, _, bytes)| !bytes.is_empty())
            .map(|(key, plugin, bytes)| {
                let sound = match self.0.get(&key) {
                    Some((owner, previous)) if *owner == plugin && previous.as_ref() == bytes => {
                        previous.clone()
                    }
                    _ => Arc::from(bytes),
                };
                (key, (plugin, sound))
            })
            .collect();
        self.0 = Arc::new(map);
    }

    fn update(&mut self, project: &Project, mut capture: CapturedSounds) {
        let map = Arc::make_mut(&mut self.0);
        let owners = all_slots(project);
        if let Some(unavailable) = capture.unavailable {
            map.retain(|key, (plugin, _)| owners.get(key).is_some_and(|o| o.1 == plugin));
            for (key, (_, plugin, _)) in owners {
                let supplied = capture.states.remove(&key).filter(|(p, _)| p == plugin);
                if unavailable.get(&key).is_some_and(|p| p == plugin) {
                    if let Some(seed) = supplied.filter(|(_, bytes)| !bytes.is_empty()) {
                        map.entry(key).or_insert(seed);
                    }
                } else {
                    map.insert(
                        key,
                        supplied.unwrap_or_else(|| (plugin.to_owned(), Arc::default())),
                    );
                }
            }
        } else {
            for (key, (plugin, bytes)) in capture.states {
                if owners.get(&key).is_some_and(|o| o.1 == plugin)
                    && crate::projects::journal::keep_state(bytes.len(), false)
                {
                    map.insert(key, (plugin, bytes));
                }
            }
        }
    }

    pub(crate) fn after_capture(
        &self,
        project: &Project,
        update: &crate::projects::sound::SoundUpdate,
    ) -> Option<PreparedSounds> {
        let captured = CapturedSounds::from_update(update)?;
        let mut next = self.clone();
        next.update(project, captured);
        Some(PreparedSounds {
            before: self.clone(),
            changed: (next != *self).then_some(next),
        })
    }

    /// Keep a sound only if the new project still has the same allocation in that slot.
    pub(crate) fn keep(&mut self, before: &Project, after: &Project) {
        if self.0.is_empty() {
            return;
        }
        let old = all_slots(before);
        let new = all_slots(after);
        let stays = |key: &SlotKey| {
            old.get(key)
                .is_some_and(|owner| new.get(key) == Some(owner))
        };
        if self.0.keys().any(|key| !stays(key)) {
            Arc::make_mut(&mut self.0).retain(|key, _| stays(key));
        }
    }

    fn settle(&mut self, event: &SettledState) -> bool {
        let bytes = match (&event.bytes, &event.deferred) {
            (Some(bytes), _) => Arc::from(bytes.as_slice()),
            (None, Some(bytes)) => Arc::clone(bytes),
            (None, None) => return false,
        };
        if self.0.get(&event.slot).is_some_and(|(plugin, previous)| {
            plugin == &event.plugin && (Arc::ptr_eq(previous, &bytes) || previous == &bytes)
        }) {
            return false;
        }
        Arc::make_mut(&mut self.0).insert(event.slot, (event.plugin.clone(), bytes));
        true
    }
}

/// Complete captures are compared off the conductor. Sparse observations can arrive
/// at the same revision and must be applied to the latest observation of other slots.
pub struct PreparedSounds {
    before: Sounds,
    changed: Option<Sounds>,
}

impl PreparedSounds {
    pub(super) fn resolve(
        self,
        current: &Sounds,
        project: &Project,
        update: &crate::projects::sound::SoundUpdate,
    ) -> Result<Option<Sounds>, String> {
        if Arc::ptr_eq(&self.before.0, &current.0) {
            Ok(self.changed)
        } else if matches!(update, crate::projects::sound::SoundUpdate::BeforeLoad(_)) {
            Ok(current
                .after_capture(project, update)
                .and_then(|capture| capture.changed))
        } else {
            Err("The project changed during capture".into())
        }
    }
}

/// The capture thread shares the blobs before sending the conductor its receipt.
pub struct CapturedSounds {
    states: SlotSounds,
    unavailable: Option<BTreeMap<SlotKey, String>>,
}

impl CapturedSounds {
    pub fn from_update(update: &crate::projects::sound::SoundUpdate) -> Option<Self> {
        use crate::projects::sound::SoundUpdate;
        let (states, unavailable) = match update {
            SoundUpdate::Stored => return None,
            SoundUpdate::BeforeLoad(states) => (states, None),
            SoundUpdate::Complete {
                states,
                unavailable,
            } => (states, Some(unavailable.iter().cloned().collect())),
        };
        Some(Self {
            states: states
                .iter()
                .filter(|(_, _, bytes)| {
                    unavailable.is_some()
                        || crate::projects::journal::keep_state(bytes.len(), false)
                })
                .map(|(key, plugin, bytes)| (*key, (plugin.clone(), Arc::from(bytes.as_slice()))))
                .collect(),
            unavailable,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub(crate) project: Project,
    pub(crate) sounds: Sounds,
}

impl Snapshot {
    pub(crate) fn seeds_for(&self, current: &Project) -> Vec<Seed> {
        let mut sounds = self.sounds.clone();
        sounds.keep(&self.project, current);
        sounds.seeds()
    }

    pub(crate) fn new(project: Project, seeds: Vec<Seed>) -> Self {
        Self {
            project,
            sounds: Sounds::from_seeds(seeds),
        }
    }
}

pub struct ProjectHistory {
    tree: HistoryTree<Snapshot>,
    pub steps: Arc<Vec<StepInfo>>,
    pub line: Arc<Vec<Step>>,
    pub position: usize,
    pub sounds: Sounds,
    deferred: BTreeMap<SlotKey, (String, Arc<[u8]>, usize)>,
    pub(super) before_at_boundary: BTreeMap<u64, Snapshot>,
}

impl ProjectHistory {
    pub fn new(project: &Project, seeds: Vec<Seed>, label: &str, journaled: bool) -> Self {
        Self::new_at(0, project, seeds, label, journaled)
    }

    pub(super) fn new_at(
        id: u64,
        project: &Project,
        seeds: Vec<Seed>,
        label: &str,
        journaled: bool,
    ) -> Self {
        let state = Snapshot::new(project.clone(), seeds);
        let sounds = state.sounds.clone();
        let tree = HistoryTree::new_at(id, label, project.rev, state, journaled);
        let steps = tree.steps();
        Self {
            tree,
            steps,
            line: Arc::default(),
            position: 0,
            sounds,
            deferred: BTreeMap::new(),
            before_at_boundary: BTreeMap::new(),
        }
    }

    pub fn attach_journal(&mut self) {
        self.tree.set_journaled(true);
    }

    pub(crate) fn from_saved(
        mut saved: crate::projects::history::SavedHistory,
        state: Snapshot,
    ) -> Result<(Self, BTreeMap<String, u64>), String> {
        let sounds = state.sounds.clone();
        let cursor = saved
            .records
            .iter_mut()
            .find(|r| r.id == saved.cursor)
            .ok_or("Missing project cursor")?;
        cursor.snapshot = Some(state);
        let tree = HistoryTree::from_records(saved.records, saved.cursor, true)
            .map_err(|why| format!("Invalid project history: {why:?}"))?;
        let mut history = Self {
            tree,
            steps: Arc::default(),
            line: Arc::default(),
            position: 0,
            sounds,
            deferred: BTreeMap::new(),
            before_at_boundary: BTreeMap::new(),
        };
        history.refresh();
        Ok((history, saved.checkpoints))
    }

    pub(super) fn reserve_capture(&mut self) -> u64 {
        self.tree.reserve()
    }
    pub(super) fn add_capture(&mut self, parent: u64, id: u64, rev: u64, state: Snapshot) {
        self.tree.add_capture(parent, id, rev, state);
        self.tree.evict(UNDO_DEPTH);
        self.tree.prune_unreachable(UNDO_DEPTH);
        self.refresh();
    }

    pub(super) fn recover_audio(&mut self, source: &crate::model::audio::MediaRef) {
        for snapshot in self
            .tree
            .snapshots_mut()
            .chain(self.before_at_boundary.values_mut())
        {
            snapshot.project.recover_audio(source);
        }
    }

    pub fn hydrate(&mut self, id: u64, state: Snapshot) {
        self.tree.restore(id, state);
    }

    pub fn cursor(&self) -> u64 {
        self.tree.cursor()
    }

    pub fn edit(&mut self, author: Author, label: &str, before: &Project, after: &mut Project) {
        // Step numbers remain unique across Undo branches and app restarts.
        for track in &mut after.tracks {
            if track
                .instrument
                .as_ref()
                .is_some_and(|i| i.installed_at.is_none())
            {
                Arc::make_mut(track)
                    .instrument
                    .as_mut()
                    .unwrap()
                    .installed_at = Some(self.tree.next_id());
            }
        }
        // A first native gesture can reveal a knob value missing from the saved model.
        self.tree.restore(
            self.cursor(),
            Snapshot {
                project: before.clone(),
                sounds: self.sounds.clone(),
            },
        );
        self.sounds.keep(before, after);
        self.push(author, label, after);
    }

    pub(super) fn observe_before_load(&mut self, states: &[Seed]) {
        for (slot, plugin, bytes) in states {
            if crate::projects::journal::keep_state(bytes.len(), false)
                && self
                    .deferred
                    .get(slot)
                    .is_some_and(|(owner, _, _)| owner == plugin)
            {
                self.deferred.remove(slot);
            }
        }
    }

    pub fn has_deferred(&self) -> bool {
        !self.deferred.is_empty()
    }

    pub(super) fn learn_previous(
        &mut self,
        project: &Project,
        event: &SettledState,
    ) -> Option<Snapshot> {
        if self.sounds.0.contains_key(&event.slot) {
            return None;
        }
        let bytes = event.previous.as_ref()?;
        Arc::make_mut(&mut self.sounds.0).insert(event.slot, (event.plugin.clone(), bytes.clone()));
        let snapshot = Snapshot {
            project: project.clone(),
            sounds: self.sounds.clone(),
        };
        self.tree.restore(self.cursor(), snapshot.clone());
        if bytes.len() > crate::projects::journal::LARGE_STATE_BYTES {
            self.before_at_boundary.insert(self.cursor(), snapshot);
            None
        } else {
            Some(snapshot)
        }
    }

    pub fn settle(&mut self, event: &SettledState) -> bool {
        if let Some(bytes) = &event.deferred {
            let pending = self
                .deferred
                .entry(event.slot)
                .or_insert_with(|| (event.plugin.clone(), bytes.clone(), 0));
            pending.1 = bytes.clone();
            pending.2 += 1;
            return false;
        }
        self.deferred.remove(&event.slot);
        self.sounds.settle(event)
    }

    pub fn finish_deferred(&mut self, project: &Project) -> Option<String> {
        self.finish_matching(project, |_| true)
    }

    /// The allocation is about to disappear. Its last confirmed sound is a
    /// separate step so an earlier checkpoint keeps its original contents.
    pub fn finish_departing(&mut self, before: &Project, after: &Project) -> Option<String> {
        if self.deferred.is_empty() {
            return None;
        }
        let old = all_slots(before);
        let new = all_slots(after);
        self.finish_matching(before, |key| old.get(key) != new.get(key))
    }

    fn finish_matching(
        &mut self,
        project: &Project,
        selected: impl Fn(&SlotKey) -> bool,
    ) -> Option<String> {
        let changes: BTreeMap<_, _> = self
            .deferred
            .extract_if(.., |key, _| selected(key))
            .filter(|(key, (plugin, bytes, _))| {
                !self.sounds.0.get(key).is_some_and(|(owner, before)| {
                    owner == plugin && (Arc::ptr_eq(before, bytes) || before == bytes)
                })
            })
            .collect();
        if changes.is_empty() {
            return None;
        }
        let count = changes.values().map(|(_, _, n)| n).sum::<usize>();
        let name = match changes.keys().copied().collect::<Vec<_>>().as_slice() {
            [SlotKey::Instrument { track }] => project.track(*track).map(|t| t.name.clone()),
            [SlotKey::Insert { insert }] => {
                project.insert(*insert).map(|(_, _, i)| i.plugin.clone())
            }
            _ => None,
        };
        let sounds = Arc::make_mut(&mut self.sounds.0);
        for (key, (plugin, bytes, _)) in changes {
            sounds.insert(key, (plugin, bytes));
        }
        let label = name.map_or_else(
            || "Plugin sounds".to_owned(),
            |name| format!("Sound of {name}"),
        );
        let changes = if count == 1 { "change" } else { "changes" };
        Some(format!("{label} ({count} {changes})"))
    }

    pub fn push(&mut self, author: Author, label: &str, project: &Project) {
        self.tree.push(
            author,
            label,
            project.rev,
            Snapshot {
                project: project.clone(),
                sounds: self.sounds.clone(),
            },
        );
        self.tree.evict(UNDO_DEPTH);
        self.tree.prune_unreachable(UNDO_DEPTH);
        self.refresh();
    }

    /// Metadata is rebuilt on history changes. A transport publication shares it.
    fn refresh(&mut self) {
        self.steps = self.tree.steps();
        let ids = self.tree.line();
        let root = ids[0];
        self.position = ids
            .iter()
            .position(|&id| id == self.cursor())
            .expect("cursor on its line");
        self.line = Arc::new(
            ids.into_iter()
                .skip(1)
                .map(|id| {
                    let item = self.info(id).expect("line member");
                    Step {
                        id,
                        parent: item.parent.filter(|parent| *parent != root),
                        author: item.author.clone(),
                        label: item.label.clone(),
                    }
                })
                .collect(),
        );
    }

    pub fn info(&self, id: u64) -> Option<&StepInfo> {
        self.steps
            .binary_search_by_key(&id, |step| step.id)
            .ok()
            .map(|i| &self.steps[i])
    }

    pub fn move_cursor(
        &mut self,
        action: CursorAction,
        loaded_step: Option<u64>,
    ) -> Result<(Snapshot, String, String), Refusal> {
        let old = self.cursor();
        // A disk read already selected its step. A later source capture can
        // change the preferred Redo child while the snapshot is in flight.
        let destination = loaded_step.map_or(action, CursorAction::GoTo);
        let (id, state) = match destination {
            CursorAction::Undo => self.tree.undo()?,
            CursorAction::Redo => self.tree.redo()?,
            CursorAction::GoTo(id) => (id, self.tree.go_to(id)?),
        };
        let state = state.clone();
        let label_of = if matches!(action, CursorAction::Undo) {
            old
        } else {
            id
        };
        let label = self.info(label_of).expect("cursor record").label.clone();
        let (log, reply) = match action {
            CursorAction::Undo => (format!("undo {label}"), label),
            CursorAction::Redo => (format!("redo {label}"), label),
            CursorAction::GoTo(_) => {
                let log = format!("go to {label}");
                (log.clone(), log)
            }
        };
        self.sounds = state.sounds.clone();
        self.tree.evict(UNDO_DEPTH);
        self.refresh();
        Ok((state, log, reply))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{At, Command, Session, Transaction, apply_tx};
    use crate::model::TrackId;
    use crate::projects::journal::LARGE_STATE_BYTES;
    use crate::projects::sound::SoundUpdate;

    fn project() -> Project {
        let tx = Transaction {
            at: At::Now,
            author: Author::User,
            label: "Bass".into(),
            cmds: vec![
                Command::AddTrack {
                    name: "Bass".into(),
                    role: None,
                },
                Command::SetInstrument {
                    track: TrackId(0),
                    plugin: Some("synth".into()),
                },
            ],
        };
        apply_tx(Session::default(), &tx, 0)
            .unwrap()
            .session
            .project
    }

    fn seed(bytes: Vec<u8>) -> Seed {
        (
            SlotKey::Instrument { track: TrackId(0) },
            "synth".into(),
            bytes,
        )
    }

    #[test]
    fn a_move_without_a_reply_still_waits_for_its_editors() {
        use crate::conductor::{CursorStatus, Request, spawn};
        use std::time::Duration;

        let wait = Duration::from_secs(2);
        let (h, _ports, _thread) = spawn(Session::default(), Box::new(|_| true));
        let (entered, editor) = crossbeam_channel::unbounded();
        h.after_cursor(Box::new(move |_, _, done| entered.send(done).unwrap()));
        h.user("Tempo", Command::SetTempo { bpm: 91.0 });
        h.requests.send(Request::Undo(None, None, None)).unwrap();
        let done = editor.recv_timeout(wait).expect("no editor handoff");
        assert_eq!(h.view().cursor_status, CursorStatus::Restoring);
        done(Err("editor stopped".into()));
        // Completions drain between consecutive conductor requests.
        for _ in 0..2 {
            h.set_closing(false).recv_timeout(wait).unwrap();
        }
        assert_eq!(h.view().cursor_status, CursorStatus::Failed);
        assert_eq!(h.view().history_notice.as_deref(), Some("editor stopped"));
    }

    #[test]
    fn observations_prepared_at_the_same_revision_keep_both_slots() {
        let session = Session {
            project: project(),
            ..Session::default()
        };
        let tx = Transaction {
            at: At::Now,
            author: Author::User,
            label: "Second synth".into(),
            cmds: vec![
                Command::AddTrack {
                    name: "Lead".into(),
                    role: None,
                },
                Command::SetInstrument {
                    track: TrackId(1),
                    plugin: Some("synth".into()),
                },
            ],
        };
        let project = apply_tx(session, &tx, 0).unwrap().session.project;
        let a = seed(vec![2]);
        let b = (
            SlotKey::Instrument { track: TrackId(1) },
            "synth".into(),
            vec![3],
        );
        let first = SoundUpdate::BeforeLoad(vec![a.clone()]);
        let second = SoundUpdate::BeforeLoad(vec![b.clone()]);
        let original = Sounds::default();
        let pending = original.after_capture(&project, &second).unwrap();
        let current = original
            .after_capture(&project, &first)
            .unwrap()
            .resolve(&original, &project, &first)
            .unwrap()
            .unwrap();
        let merged = pending
            .resolve(&current, &project, &second)
            .unwrap()
            .unwrap();
        assert_eq!(merged.seeds(), vec![a, b]);
    }

    #[test]
    fn queued_revisions_share_unchanged_sound_bytes() {
        let (slot, _, _) = seed(vec![]);
        let other = SlotKey::Instrument { track: TrackId(1) };
        let mut stored = Sounds::from_seeds(vec![
            seed(vec![9; LARGE_STATE_BYTES]),
            (other, "lead".into(), vec![1]),
        ]);
        let first = stored.clone();
        stored.replace_stored(vec![
            seed(vec![9; LARGE_STATE_BYTES]),
            (other, "lead".into(), vec![2]),
        ]);
        assert!(Arc::ptr_eq(&first.0[&slot].1, &stored.0[&slot].1));
        assert_eq!(&*first.0[&other].1, &[1]);
        assert_eq!(&*stored.0[&other].1, &[2]);
    }

    #[test]
    fn complete_and_sparse_captures_preserve_unavailable_and_explicitly_empty_sounds() {
        let p = project();
        let mut sounds = Sounds::from_seeds(vec![seed(vec![1])]);
        let (key, plugin, _) = seed(vec![]);
        let fallback = || SoundUpdate::Complete {
            states: vec![seed(vec![9])],
            unavailable: vec![(key, plugin.clone())],
        };
        for change in [
            fallback(),
            SoundUpdate::BeforeLoad(vec![seed(vec![7; LARGE_STATE_BYTES + 1])]),
        ] {
            sounds.update(&p, CapturedSounds::from_update(&change).unwrap());
            assert_eq!(sounds.seeds(), [seed(vec![1])]);
        }
        let clear = SoundUpdate::Complete {
            states: vec![],
            unavailable: vec![],
        };
        sounds.update(&p, CapturedSounds::from_update(&clear).unwrap());
        sounds.update(&p, CapturedSounds::from_update(&fallback()).unwrap());
        assert_eq!(sounds.seeds(), [seed(vec![])]);
        sounds.keep(&p, &p.clone());
        assert_eq!(sounds.seeds(), [seed(vec![])]);
        sounds.keep(&p, &project());
        assert!(sounds.seeds().is_empty());
        assert!(CapturedSounds::from_update(&SoundUpdate::Stored).is_none());
    }

    #[test]
    fn deferred_changes_group_at_a_boundary_and_clear_or_replacement_retires_them() {
        let p = project();
        let (slot, plugin, _) = seed(vec![]);
        let mut history = ProjectHistory::new(&p, vec![seed(vec![1])], "New project", true);
        let mut event = SettledState {
            slot,
            plugin,
            sequence: 1,
            slot_instance: 1,
            revision: p.rev,
            epoch: 1,
            engine_instance: 7,
            bytes: Some(vec![2]),
            deferred: None,
            previous: None,
        };
        assert!(history.settle(&event));
        assert!(!history.settle(&event));
        event.bytes = None;
        let a = Arc::<[u8]>::from(vec![3; LARGE_STATE_BYTES + 1]);
        let b = Arc::<[u8]>::from(vec![4; LARGE_STATE_BYTES + 1]);
        for bytes in [&a, &b] {
            event.deferred = Some(bytes.clone());
            assert!(!history.settle(&event));
        }
        assert_eq!(history.sounds.seeds(), [seed(vec![2])]);
        assert_eq!(
            history.finish_deferred(&p).as_deref(),
            Some("Sound of Bass (2 changes)")
        );
        assert!(Arc::ptr_eq(&history.sounds.0[&slot].1, &b));
        assert!(history.finish_deferred(&p).is_none());
        assert!(!history.settle(&event));
        event.deferred = None;
        event.bytes = Some(vec![]);
        assert!(history.settle(&event));
        assert!(history.finish_deferred(&p).is_none());
        assert_eq!(history.sounds.seeds(), [seed(vec![])]);
        event.bytes = None;
        event.deferred = Some(a);
        assert!(!history.settle(&event));
        let mut replacement = project();
        assert!(history.finish_departing(&p, &replacement).is_some());
        history.edit(Author::Api, "Replace track", &p, &mut replacement);
        assert!(history.finish_deferred(&p).is_none());
        assert!(history.sounds.seeds().is_empty());
    }
    #[test]
    fn reloading_the_same_large_sound_does_not_consume_undo() {
        use crate::engine::supervisor::{SettledState, SlotKey};
        use crate::projects::journal::LARGE_STATE_BYTES;

        let p = project();
        let original = vec![3; LARGE_STATE_BYTES + 1];
        let mut history = ProjectHistory::new(&p, vec![seed(original.clone())], "Opened", true);
        let unchanged = SettledState {
            engine_instance: 1,
            epoch: 0,
            revision: p.rev,
            sequence: 1,
            slot: SlotKey::Instrument { track: TrackId(0) },
            slot_instance: 1,
            plugin: "synth".into(),
            previous: Some(Arc::from(original.as_slice())),
            bytes: None,
            deferred: Some(Arc::from(original.as_slice())),
        };
        assert!(!history.settle(&unchanged));
        assert_eq!(
            history.finish_deferred(&p),
            None,
            "identical saved and reported bytes cannot create an Undo step"
        );
    }
}

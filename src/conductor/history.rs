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

    fn update(&mut self, project: &Project, mut capture: CapturedSounds) {
        let map = Arc::make_mut(&mut self.0);
        let owners = all_slots(project);
        if let Some(unavailable) = capture.unavailable {
            map.retain(|key, (plugin, _)| owners.get(key).is_some_and(|o| o.1 == plugin));
            for (key, (_, plugin, _)) in owners {
                let supplied = capture.states.remove(&key).filter(|(p, _)| p == plugin);
                if unavailable.get(&key).is_some_and(|p| p == plugin) {
                    if let Some(seed) = supplied {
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

    /// Keep a sound only if the new project still has the same allocation in that slot.
    fn keep(&mut self, before: &Project, after: &Project) {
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
                .map(|(key, plugin, bytes)| (*key, (plugin.clone(), Arc::from(bytes.as_slice()))))
                .collect(),
            unavailable,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Snapshot {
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

pub(super) struct ProjectHistory {
    tree: HistoryTree<Snapshot>,
    pub steps: Arc<Vec<StepInfo>>,
    pub line: Arc<Vec<Step>>,
    pub position: usize,
    pub sounds: Sounds,
    deferred: BTreeMap<SlotKey, (String, Arc<[u8]>, usize)>,
}

impl ProjectHistory {
    pub fn new(project: &Project, seeds: Vec<Seed>, label: &str, journaled: bool) -> Self {
        let state = Snapshot::new(project.clone(), seeds);
        let sounds = state.sounds.clone();
        let tree = HistoryTree::new(label, project.rev, state, journaled);
        let steps = tree.steps();
        Self {
            tree,
            steps,
            line: Arc::default(),
            position: 0,
            sounds,
            deferred: BTreeMap::new(),
        }
    }

    pub fn cursor(&self) -> u64 {
        self.tree.cursor()
    }

    pub fn edit(&mut self, author: Author, label: &str, before: &Project, after: &Project) {
        // A first native gesture can reveal a knob value missing from the saved model.
        self.tree.restore(
            self.cursor(),
            Snapshot {
                project: before.clone(),
                sounds: self.sounds.clone(),
            },
        );
        self.sounds.keep(before, after);
        if !self.deferred.is_empty() {
            let from = all_slots(before);
            let to = all_slots(after);
            self.deferred.retain(|slot, _| {
                from.get(slot)
                    .is_some_and(|owner| to.get(slot) == Some(owner))
            });
        }
        self.push(author, label, after);
    }

    pub fn captured(&mut self, project: &Project, update: CapturedSounds) {
        self.sounds.update(project, update);
        self.tree.restore(
            self.cursor(),
            Snapshot {
                project: project.clone(),
                sounds: self.sounds.clone(),
            },
        );
    }

    pub fn settle(&mut self, project: &Project, event: &SettledState) -> bool {
        if !self.sounds.0.contains_key(&event.slot)
            && let Some(previous) = &event.previous
        {
            Arc::make_mut(&mut self.sounds.0)
                .insert(event.slot, (event.plugin.clone(), previous.clone()));
            self.tree.restore(
                self.cursor(),
                Snapshot {
                    project: project.clone(),
                    sounds: self.sounds.clone(),
                },
            );
        }
        if let Some(bytes) = &event.deferred {
            let pending = self
                .deferred
                .entry(event.slot)
                .or_insert_with(|| (event.plugin.clone(), bytes.clone(), 0));
            pending.1 = bytes.clone();
            pending.2 += 1;
            return false;
        }
        let pending = self.deferred.remove(&event.slot);
        self.sounds.settle(event) || pending.is_some() && event.bytes.is_some()
    }

    pub fn finish_deferred(&mut self, project: &Project) -> Option<String> {
        if self.deferred.is_empty() {
            return None;
        }
        let count = self.deferred.values().map(|(_, _, n)| n).sum::<usize>();
        let name = match self.deferred.keys().copied().collect::<Vec<_>>().as_slice() {
            [SlotKey::Instrument { track }] => project.track(*track).map(|t| t.name.clone()),
            [SlotKey::Insert { insert }] => {
                project.insert(*insert).map(|(_, _, i)| i.plugin.clone())
            }
            _ => None,
        };
        let sounds = Arc::make_mut(&mut self.sounds.0);
        for (key, (plugin, bytes, _)) in std::mem::take(&mut self.deferred) {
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
    ) -> Result<(Snapshot, String, String), Refusal> {
        let old = self.cursor();
        let (id, state) = match action {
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

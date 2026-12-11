//! Labelled undo and redo over snapshots of any state.
//!
//! Each step identifies the change that led from one snapshot to the next.
//! Readers see the steps and the current position without copying snapshots.
//! Snapshots are whole values; with shared pointers inside they are cheap.

use std::collections::VecDeque;
use std::sync::Arc;

use crate::command::Author;

/// A landed change. Its id is stable within a project, including across undo and redo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub id: u64,
    /// The preceding change, which can be older than the retained snapshots.
    pub parent: Option<u64>,
    pub author: Author,
    pub label: String,
}

/// A snapshot and the change it brackets.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry<T> {
    pub label: String,
    pub state: T,
}

pub struct History<T> {
    depth: usize,
    /// The first `past.len()` changes are in effect. Readers share these
    /// descriptions even as the cursor moves and snapshots change sides.
    steps: Arc<Vec<Step>>,
    /// Oldest first: the state before each applied change.
    past: VecDeque<T>,
    /// Most recently undone last: the state after each undone change.
    future: Vec<T>,
}

impl<T> History<T> {
    /// A history that keeps at most `depth` changes.
    pub fn new(depth: usize) -> Self {
        Self {
            depth: depth.max(1),
            steps: Arc::default(),
            past: VecDeque::new(),
            future: Vec::new(),
        }
    }

    /// Record the state before a change called `label`.  Clears redo.
    pub fn push(&mut self, label: impl Into<String>, before: T) {
        self.push_by(Author::User, label, before);
    }

    pub fn push_by(&mut self, author: Author, label: impl Into<String>, before: T) {
        let steps = Arc::make_mut(&mut self.steps);
        let id = steps.last().map_or(1, |step| step.id + 1);
        let parent = match steps.get(self.past.len()) {
            Some(undone) => undone.parent,
            None => steps.last().map(|step| step.id),
        };
        steps.truncate(self.past.len());
        self.future.clear();
        if self.past.len() == self.depth {
            self.past.pop_front();
            steps.remove(0);
        }
        steps.push(Step {
            id,
            parent,
            author,
            label: label.into(),
        });
        self.past.push_back(before);
    }

    /// Undo the last change: the state before it comes back with the
    /// change's label, and `current` moves to the redo side.
    pub fn undo(&mut self, current: T) -> Option<Entry<T>> {
        let state = self.past.pop_back()?;
        let label = self.steps[self.past.len()].label.clone();
        self.future.push(current);
        Some(Entry { label, state })
    }

    /// Redo the last undone change.
    pub fn redo(&mut self, current: T) -> Option<Entry<T>> {
        let state = self.future.pop()?;
        let label = self.steps[self.past.len()].label.clone();
        self.past.push_back(current);
        Some(Entry { label, state })
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    /// What undo would take back.
    pub fn undo_label(&self) -> Option<&str> {
        self.steps[..self.past.len()]
            .last()
            .map(|step| step.label.as_str())
    }

    /// What redo would bring back.
    pub fn redo_label(&self) -> Option<&str> {
        self.steps
            .get(self.past.len())
            .map(|step| step.label.as_str())
    }

    /// Labels of every change, oldest first, and how many of them are in
    /// effect (the rest were undone).
    pub fn labels(&self) -> (Vec<&str>, usize) {
        let labels = self.steps.iter().map(|step| step.label.as_str()).collect();
        (labels, self.past.len())
    }

    /// Retained changes in chronological order, including those ahead of the cursor.
    pub fn steps(&self) -> Arc<Vec<Step>> {
        self.steps.clone()
    }

    /// Index of the current state in the linear timeline: `past` before it,
    /// `future` after it.
    pub fn current_index(&self) -> usize {
        self.past.len()
    }

    /// Slots in the linear timeline: past, current and future.
    pub fn total_slots(&self) -> usize {
        self.past.len() + 1 + self.future.len()
    }

    /// Walk undo or redo until `target` is current; out-of-range targets
    /// clamp.  `None` when nothing moved.
    pub fn scrub_to(&mut self, target: usize, current: T) -> Option<T> {
        let target = target.min(self.total_slots() - 1);
        let cur = self.current_index();
        if target == cur {
            return None;
        }
        let mut running = current;
        while self.current_index() > target {
            running = self.undo(running)?.state;
        }
        while self.current_index() < target {
            running = self.redo(running)?.state;
        }
        Some(running)
    }
}

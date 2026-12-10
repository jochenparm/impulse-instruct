//! Labelled undo and redo over snapshots of any state.
//!
//! Each entry pairs a snapshot with the label of the change it brackets, so
//! the menu can say "Undo Add track" and a timeline can list what happened.
//! Snapshots are whole values; with shared pointers inside they are cheap.

use std::collections::VecDeque;

/// A snapshot and the change it brackets.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry<T> {
    pub label: String,
    pub state: T,
}

pub struct History<T> {
    depth: usize,
    /// Oldest first: the state before each change, labelled with that change.
    past: VecDeque<Entry<T>>,
    /// Most recently undone last: the state after each undone change.
    future: Vec<Entry<T>>,
}

impl<T> History<T> {
    /// A history that keeps at most `depth` changes.
    pub fn new(depth: usize) -> Self {
        Self {
            depth: depth.max(1),
            past: VecDeque::new(),
            future: Vec::new(),
        }
    }

    /// Record the state before a change called `label`.  Clears redo.
    pub fn push(&mut self, label: impl Into<String>, before: T) {
        if self.past.len() >= self.depth {
            self.past.pop_front();
        }
        self.past.push_back(Entry {
            label: label.into(),
            state: before,
        });
        self.future.clear();
    }

    /// Undo the last change: the state before it comes back with the
    /// change's label, and `current` moves to the redo side.
    pub fn undo(&mut self, current: T) -> Option<Entry<T>> {
        let before = self.past.pop_back()?;
        self.future.push(Entry {
            label: before.label.clone(),
            state: current,
        });
        Some(before)
    }

    /// Redo the last undone change.
    pub fn redo(&mut self, current: T) -> Option<Entry<T>> {
        let after = self.future.pop()?;
        if self.past.len() >= self.depth {
            self.past.pop_front();
        }
        self.past.push_back(Entry {
            label: after.label.clone(),
            state: current,
        });
        Some(after)
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    /// What undo would take back.
    pub fn undo_label(&self) -> Option<&str> {
        self.past.back().map(|e| e.label.as_str())
    }

    /// What redo would bring back.
    pub fn redo_label(&self) -> Option<&str> {
        self.future.last().map(|e| e.label.as_str())
    }

    /// Labels of every change, oldest first, and how many of them are in
    /// effect (the rest were undone).
    pub fn labels(&self) -> (Vec<&str>, usize) {
        let done = self.past.iter().map(|e| e.label.as_str());
        let undone = self.future.iter().rev().map(|e| e.label.as_str());
        (done.chain(undone).collect(), self.past.len())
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

//! Compare the two published note lists once while the playhead continues to move.
use crate::model::{Clip, Note};
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Change {
    Add,
    Move,
    Edit,
    Remove,
}

impl Change {
    pub fn verb(self) -> &'static str {
        match self {
            Self::Add => "Add",
            Self::Move => "Move",
            Self::Edit => "Edit",
            Self::Remove => "Remove",
        }
    }
}

#[derive(Default)]
pub(super) struct Ghosts {
    before: Option<Arc<Clip>>,
    after: Option<Arc<Clip>>,
    pub clip_changed: bool,
    pub notes: Vec<(Note, Change)>,
}

impl Ghosts {
    /// A missing future clip means that the entire clip is due to be removed.
    pub fn update(&mut self, before: &Arc<Clip>, after: Option<&Arc<Clip>>) {
        if self.before.as_ref().is_some_and(|c| Arc::ptr_eq(c, before))
            && self.after.as_ref().map(Arc::as_ptr) == after.map(Arc::as_ptr)
        {
            return;
        }
        self.before = Some(Arc::clone(before));
        self.after = after.cloned();
        self.clip_changed = after != Some(before);
        self.notes.clear();
        if !self.clip_changed || after.is_some_and(|c| Arc::ptr_eq(&c.notes, &before.notes)) {
            return;
        }
        let mut original: HashMap<_, _> = before.notes.iter().map(|n| (n.id, n)).collect();
        if let Some(after) = after {
            for n in after.notes.iter() {
                let change = match original.remove(&n.id) {
                    None => Change::Add,
                    Some(old) if old == n => continue,
                    Some(old) if (old.start, old.pitch) != (n.start, n.pitch) => Change::Move,
                    Some(_) => Change::Edit,
                };
                self.notes.push((*n, change));
            }
        }
        self.notes.extend(
            before
                .notes
                .iter()
                .filter(|n| original.contains_key(&n.id))
                .map(|n| (*n, Change::Remove)),
        );
    }
}

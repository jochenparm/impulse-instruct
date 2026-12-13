//! The history of a project as a tree of steps.
//!
//! Undo and redo move a cursor. A change after going back becomes one more
//! child of the cursor, a branch, so editing never discards a step. Each step
//! remembers the child it was last left from or last given, which is the way
//! redo goes. Old snapshots can be evicted while their records stay; a caller
//! that keeps them elsewhere (the journal) loads one and hands it back with
//! [`HistoryTree::restore`]. Without a journal, records no step can reach
//! again are pruned, and the root advances along a single line.
//!
//! Pure: no I/O, no time, no threads.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use crate::command::Author;

/// A step as readers see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepInfo {
    pub id: u64,
    /// None for the root.
    pub parent: Option<u64>,
    pub author: Author,
    pub label: String,
    /// The project's revision after the step landed.
    pub rev: u64,
    /// On [`HistoryTree::line`].
    pub on_line: bool,
    /// Children besides the one redo would take: [`HistoryTree::branches_at`].
    pub branches: usize,
    /// The child redo takes from here, for the journal to keep.
    pub last_child: Option<u64>,
    /// False once evicted: going there needs its state from elsewhere.
    pub has_snapshot: bool,
}

/// A step as saved, to rebuild a tree with [`HistoryTree::from_records`].
#[derive(Clone, Debug, PartialEq)]
pub struct StepRecord<T> {
    pub id: u64,
    pub parent: Option<u64>,
    pub author: Author,
    pub label: String,
    pub rev: u64,
    pub last_child: Option<u64>,
    pub snapshot: Option<T>,
}

/// Why saved records do not make a tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordError {
    /// Not exactly one record without a parent: how many there are.
    Roots(usize),
    /// Two records with this id.
    DuplicateId(u64),
    /// This step's parent is not among the records.
    UnknownParent(u64),
    /// This step never reaches the root: it sits on a cycle or below one.
    Cycle(u64),
    /// The cursor is not among the records.
    UnknownCursor(u64),
    /// This step's `last_child` is not one of its children.
    BadLastChild(u64),
}

/// Why a move did not happen. Nothing changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No step has this id: never made, or pruned.
    Unknown,
    /// The step is the cursor already.
    AtCursor,
    /// Undo at the root, or redo at a step without children.
    Nowhere,
    /// This step's snapshot was evicted: load its state, `restore` it, and go again.
    Evicted(u64),
}

struct Node<T> {
    parent: Option<u64>,
    /// Oldest first.
    children: Vec<u64>,
    /// The child redo goes to.
    last_child: Option<u64>,
    author: Author,
    label: String,
    rev: u64,
    state: Option<T>,
}

/// Steps keyed by id; ids grow with creation, so a parent's is below its children's.
///
/// Invariant: every ancestor of the cursor has its `last_child` towards the
/// cursor. Undo therefore leaves the way back for redo, and the line is the
/// `last_child` links followed from the root.
pub struct HistoryTree<T> {
    nodes: BTreeMap<u64, Node<T>>,
    /// The only step without a parent: the project as opened, until pruning advances it.
    root: u64,
    cursor: u64,
    next_id: u64,
    /// A journal keeps every step, so records are never pruned.
    journaled: bool,
}

impl<T> HistoryTree<T> {
    pub(crate) fn snapshots_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.nodes
            .values_mut()
            .filter_map(|step| step.state.as_mut())
    }

    /// A tree with only its root, the cursor. `journaled`: the steps are kept
    /// elsewhere too, so [`HistoryTree::prune_unreachable`] keeps every record.
    pub fn new(label: impl Into<String>, rev: u64, state: T, journaled: bool) -> Self {
        Self::new_at(0, label, rev, state, journaled)
    }

    pub(crate) fn new_at(
        id: u64,
        label: impl Into<String>,
        rev: u64,
        state: T,
        journaled: bool,
    ) -> Self {
        let root = Node {
            parent: None,
            children: Vec::new(),
            last_child: None,
            author: Author::User,
            label: label.into(),
            rev,
            state: Some(state),
        };
        Self {
            nodes: BTreeMap::from([(id, root)]),
            root: id,
            cursor: id,
            next_id: id + 1,
            journaled,
        }
    }

    pub(crate) fn set_journaled(&mut self, journaled: bool) {
        self.journaled = journaled;
    }

    /// The tree saved records describe, with `cursor` as its cursor. Every
    /// ancestor of the cursor is pointed at it, as a move would; a step with
    /// children but no `last_child` takes its newest child. New ids start
    /// above every given one.
    pub fn from_records(
        records: Vec<StepRecord<T>>,
        cursor: u64,
        journaled: bool,
    ) -> Result<Self, RecordError> {
        let mut nodes = BTreeMap::new();
        for record in records {
            let node = Node {
                parent: record.parent,
                children: Vec::new(),
                last_child: record.last_child,
                author: record.author,
                label: record.label,
                rev: record.rev,
                state: record.snapshot,
            };
            if nodes.insert(record.id, node).is_some() {
                return Err(RecordError::DuplicateId(record.id));
            }
        }
        let roots: Vec<u64> = nodes
            .iter()
            .filter(|(_, node)| node.parent.is_none())
            .map(|(id, _)| *id)
            .collect();
        let [root] = roots[..] else {
            return Err(RecordError::Roots(roots.len()));
        };
        let links: Vec<(u64, u64)> = nodes
            .iter()
            .filter_map(|(id, node)| node.parent.map(|parent| (parent, *id)))
            .collect();
        for (parent, child) in links {
            let parent = nodes
                .get_mut(&parent)
                .ok_or(RecordError::UnknownParent(child))?;
            parent.children.push(child);
        }
        let mut reached = HashSet::from([root]);
        let mut open = vec![root];
        while let Some(id) = open.pop() {
            for child in &nodes[&id].children {
                if reached.insert(*child) {
                    open.push(*child);
                }
            }
        }
        if let Some(id) = nodes.keys().find(|id| !reached.contains(id)) {
            return Err(RecordError::Cycle(*id));
        }
        if !nodes.contains_key(&cursor) {
            return Err(RecordError::UnknownCursor(cursor));
        }
        for (id, node) in &mut nodes {
            match node.last_child {
                Some(child) if !node.children.contains(&child) => {
                    return Err(RecordError::BadLastChild(*id));
                }
                Some(_) => {}
                None => node.last_child = node.children.last().copied(),
            }
        }
        let next_id = nodes.keys().last().map_or(0, |id| id + 1);
        let mut tree = Self {
            nodes,
            root,
            cursor,
            next_id,
            journaled,
        };
        tree.point_ancestors_at(cursor);
        Ok(tree)
    }

    pub(crate) fn next_id(&self) -> u64 {
        self.next_id
    }

    /// A landed change: a new child of the cursor, which moves to it. When
    /// the cursor had children already this is a new branch; redo from the
    /// parent now goes here. Returns the new step's id, never used before.
    pub fn push(&mut self, author: Author, label: impl Into<String>, rev: u64, state: T) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let parent = self.node_mut(self.cursor);
        parent.children.push(id);
        parent.last_child = Some(id);
        let node = Node {
            parent: Some(self.cursor),
            children: Vec::new(),
            last_child: None,
            author,
            label: label.into(),
            rev,
            state: Some(state),
        };
        self.nodes.insert(id, node);
        self.cursor = id;
        id
    }

    /// Reserve an ID for a capture leaving this cursor. The capture can finish after a move.
    pub(crate) fn reserve(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Install a timely source capture without changing the state under the cursor.
    pub(crate) fn add_capture(&mut self, parent: u64, id: u64, rev: u64, state: T) {
        if id >= self.next_id || self.nodes.contains_key(&id) {
            return;
        }
        let Some(node) = self.nodes.get_mut(&parent) else {
            return;
        };
        let at = node.children.partition_point(|&c| c < id);
        let newest = at == node.children.len();
        node.children.insert(at, id);
        if newest {
            node.last_child = Some(id);
        }
        self.nodes.insert(
            id,
            Node {
                parent: Some(parent),
                children: Vec::new(),
                last_child: None,
                author: Author::User,
                label: "Capture plugin sounds".into(),
                rev,
                state: Some(state),
            },
        );
        self.point_ancestors_at(self.cursor);
    }

    /// The cursor to its parent, which remembers the child it was left from.
    pub fn undo(&mut self) -> Result<(u64, &T), Refusal> {
        let parent = self.nodes[&self.cursor].parent.ok_or(Refusal::Nowhere)?;
        self.move_to(parent)
    }

    /// The cursor to the child it was last left from or last given.
    pub fn redo(&mut self) -> Result<(u64, &T), Refusal> {
        let child = self.nodes[&self.cursor]
            .last_child
            .ok_or(Refusal::Nowhere)?;
        self.move_to(child)
    }

    /// The cursor to any step that has its snapshot, on any branch.
    ///
    /// Every ancestor of the target remembers the child towards it, so the
    /// line runs through the target and undo then redo comes back to it.
    /// Nothing at or below the target changes: redo afterwards takes the
    /// target's own last child. Going to an ancestor of the cursor is thus
    /// the same as undoing to it, and redo walks back to where the user came
    /// from, step by step; going to a step on another line continues that
    /// line the way it was last left.
    pub fn go_to(&mut self, id: u64) -> Result<&T, Refusal> {
        if id == self.cursor {
            return Err(Refusal::AtCursor);
        }
        self.move_to(id).map(|(_, state)| state)
    }

    fn move_to(&mut self, id: u64) -> Result<(u64, &T), Refusal> {
        let node = self.nodes.get(&id).ok_or(Refusal::Unknown)?;
        if node.state.is_none() {
            return Err(Refusal::Evicted(id));
        }
        self.point_ancestors_at(id);
        self.cursor = id;
        let state = self.nodes[&id].state.as_ref();
        state.map(|state| (id, state)).ok_or(Refusal::Evicted(id))
    }

    /// Every ancestor of `id` remembers the child towards it.
    fn point_ancestors_at(&mut self, id: u64) {
        let mut child = id;
        while let Some(parent) = self.nodes[&child].parent {
            self.node_mut(parent).last_child = Some(child);
            child = parent;
        }
    }

    /// Give an evicted step its snapshot back (loaded from the journal).
    /// False for an unknown id.
    pub fn restore(&mut self, id: u64, state: T) -> bool {
        match self.nodes.get_mut(&id) {
            Some(node) => {
                node.state = Some(state);
                true
            }
            None => false,
        }
    }

    /// The path from the root to the cursor, continued through last children
    /// to a leaf: what redo would walk, and what the window shows.
    pub fn line(&self) -> Vec<u64> {
        std::iter::successors(Some(self.root), |id| self.nodes[id].last_child).collect()
    }

    /// How many children a step has besides the one redo takes from it: the
    /// other lines that fork there. Zero for an unknown id.
    pub fn branches_at(&self, id: u64) -> usize {
        self.nodes
            .get(&id)
            .map_or(0, |node| node.children.len().saturating_sub(1))
    }

    /// The tip of every line, oldest first.
    pub fn leaves(&self) -> Vec<u64> {
        self.nodes
            .iter()
            .filter(|(_, node)| node.children.is_empty())
            .map(|(id, _)| *id)
            .collect()
    }

    /// Keep snapshots only for the newest `keep` steps by id, the cursor and
    /// the root. Every record stays: the shape of the tree never changes here.
    pub fn evict(&mut self, keep: usize) {
        let (root, cursor) = (self.root, self.cursor);
        for (id, node) in self.nodes.iter_mut().rev().skip(keep) {
            if *id != root && *id != cursor {
                node.state = None;
            }
        }
    }

    /// Without a journal, an evicted step off the line can never be gone to
    /// again. Remove such records until at most `max_steps` remain: oldest
    /// first among those with no children left, so a step whose descendants
    /// keep a snapshot stays. Then, while still over, the root advances: a
    /// root with exactly one child that is not the cursor is dropped and the
    /// child becomes the root. No other step of the line goes, and never the
    /// cursor. Nothing with a journal. Pass `max_steps` no larger than
    /// [`HistoryTree::evict`]'s `keep` and every step a straight line keeps
    /// has its snapshot, the new root included.
    pub fn prune_unreachable(&mut self, max_steps: usize) {
        if self.journaled {
            return;
        }
        let line: HashSet<u64> = self.line().into_iter().collect();
        while self.nodes.len() > max_steps {
            let removable = self.nodes.iter().find(|(id, node)| {
                node.children.is_empty() && node.state.is_none() && !line.contains(id)
            });
            let Some((
                &id,
                &Node {
                    parent: Some(parent),
                    ..
                },
            )) = removable
            else {
                break;
            };
            self.nodes.remove(&id);
            let parent = self.node_mut(parent);
            parent.children.retain(|child| *child != id);
            if parent.last_child == Some(id) {
                parent.last_child = parent.children.last().copied();
            }
        }
        while self.nodes.len() > max_steps && self.root != self.cursor {
            let [child] = self.nodes[&self.root].children[..] else {
                return;
            };
            self.nodes.remove(&self.root);
            self.node_mut(child).parent = None;
            self.root = child;
        }
    }

    /// Every step, oldest first, for readers.
    pub fn steps(&self) -> Arc<Vec<StepInfo>> {
        let line: HashSet<u64> = self.line().into_iter().collect();
        let steps = self.nodes.iter().map(|(id, node)| StepInfo {
            id: *id,
            parent: node.parent,
            author: node.author.clone(),
            label: node.label.clone(),
            rev: node.rev,
            on_line: line.contains(id),
            branches: node.children.len().saturating_sub(1),
            last_child: node.last_child,
            has_snapshot: node.state.is_some(),
        });
        Arc::new(steps.collect())
    }

    /// The step whose state is the project's now.
    pub fn cursor(&self) -> u64 {
        self.cursor
    }

    fn node_mut(&mut self, id: u64) -> &mut Node<T> {
        self.nodes.get_mut(&id).expect("a step's parent is kept")
    }
}

// ─── tests/history_tree_tests.rs ─────────────────────────────────────────────
// The history as a tree of steps: undo, redo, branches, going to a step,
// eviction and pruning.

use std::collections::{BTreeMap, HashSet};

use crate::command::Author;
use crate::history_tree::{HistoryTree, RecordError, Refusal, StepInfo, StepRecord};

type Tree = HistoryTree<&'static str>;

fn opened() -> Tree {
    HistoryTree::new("open", 1, "open", false)
}

/// A change by the user whose snapshot is its own name.
fn edit(tree: &mut Tree, name: &'static str) -> u64 {
    tree.push(Author::User, name, 0, name)
}

fn ids(steps: &[StepInfo]) -> Vec<u64> {
    steps.iter().map(|step| step.id).collect()
}

#[test]
fn undo_and_redo_walk_a_straight_line() {
    let mut tree = opened();
    let root = tree.cursor();
    let a = edit(&mut tree, "a");
    let b = edit(&mut tree, "b");
    assert_eq!(tree.redo(), Err(Refusal::Nowhere));
    assert_eq!(tree.undo(), Ok((a, &"a")));
    assert_eq!(tree.undo(), Ok((root, &"open")));
    assert_eq!(tree.undo(), Err(Refusal::Nowhere));
    assert_eq!(tree.redo(), Ok((a, &"a")));
    assert_eq!(tree.redo(), Ok((b, &"b")));
    assert_eq!(tree.cursor(), b);
}

#[test]
fn a_change_after_undo_starts_a_branch_and_keeps_the_old_child() {
    let mut tree = opened();
    let a = edit(&mut tree, "a");
    let b = edit(&mut tree, "b");
    tree.undo().unwrap();
    let c = edit(&mut tree, "c");
    let steps = tree.steps();
    let parent = |id| steps.iter().find(|step| step.id == id).unwrap().parent;
    assert_eq!((parent(b), parent(c)), (Some(a), Some(a)));
    assert_eq!(tree.leaves(), [b, c]);
    assert_eq!(tree.go_to(b), Ok(&"b"));
}

#[test]
fn redo_after_a_branch_follows_the_newest_child() {
    let mut tree = opened();
    let root = tree.cursor();
    let a = edit(&mut tree, "a");
    edit(&mut tree, "b");
    tree.undo().unwrap();
    let c = edit(&mut tree, "c");
    tree.go_to(root).unwrap();
    assert_eq!(tree.redo(), Ok((a, &"a")));
    assert_eq!(tree.redo(), Ok((c, &"c")));
}

#[test]
fn undo_twice_and_redo_twice_return_along_the_same_path() {
    let mut tree = opened();
    let a = edit(&mut tree, "a");
    let b = edit(&mut tree, "b");
    let c = edit(&mut tree, "c");
    tree.go_to(a).unwrap();
    edit(&mut tree, "d");
    tree.go_to(c).unwrap();
    assert_eq!(tree.undo(), Ok((b, &"b")));
    assert_eq!(tree.undo(), Ok((a, &"a")));
    assert_eq!(tree.redo(), Ok((b, &"b")), "not the newer branch d");
    assert_eq!(tree.redo(), Ok((c, &"c")));
}

#[test]
fn going_across_branches_puts_the_target_on_the_line_undo_walks() {
    let mut tree = opened();
    let root = tree.cursor();
    let a = edit(&mut tree, "a");
    let b = edit(&mut tree, "b");
    tree.undo().unwrap();
    edit(&mut tree, "c");
    edit(&mut tree, "d");
    assert_eq!(tree.go_to(b), Ok(&"b"));
    assert_eq!(tree.line(), [root, a, b]);
    assert_eq!(tree.undo(), Ok((a, &"a")));
    assert_eq!(tree.undo(), Ok((root, &"open")));
    assert_eq!(tree.redo(), Ok((a, &"a")));
    assert_eq!(tree.redo(), Ok((b, &"b")), "the new line, not the one left");
}

#[test]
fn redo_after_going_back_walks_towards_where_the_user_came_from() {
    let mut tree = opened();
    let root = tree.cursor();
    let a = edit(&mut tree, "a");
    let b = edit(&mut tree, "b");
    let c = edit(&mut tree, "c");
    tree.undo().unwrap();
    let e = edit(&mut tree, "e");
    tree.go_to(c).unwrap();
    let d = edit(&mut tree, "d");
    // root a b c d, and e is the newest child of b.
    tree.go_to(root).unwrap();
    for (id, state) in [(a, "a"), (b, "b"), (c, "c"), (d, "d")] {
        assert_eq!(tree.redo(), Ok((id, &state)));
    }
    // A step on another line continues that line the way it was left.
    tree.go_to(e).unwrap();
    tree.go_to(c).unwrap();
    assert_eq!(tree.redo(), Ok((d, &"d")));
}

#[test]
fn the_line_runs_from_the_root_through_the_cursor_to_a_leaf() {
    let mut tree = opened();
    let root = tree.cursor();
    let a = edit(&mut tree, "a");
    let b = edit(&mut tree, "b");
    let c = edit(&mut tree, "c");
    tree.go_to(a).unwrap();
    let d = edit(&mut tree, "d");
    assert_eq!(tree.line(), [root, a, d]);
    tree.go_to(b).unwrap();
    assert_eq!(
        tree.line(),
        [root, a, b, c],
        "past the cursor, the way redo goes"
    );
}

#[test]
fn branches_count_the_other_children_and_leaves_every_tip() {
    let mut tree = opened();
    let root = tree.cursor();
    let a = edit(&mut tree, "a");
    let b = edit(&mut tree, "b");
    tree.go_to(a).unwrap();
    let c = edit(&mut tree, "c");
    tree.go_to(a).unwrap();
    let d = edit(&mut tree, "d");
    assert_eq!([root, a, b, d].map(|id| tree.branches_at(id)), [0, 2, 0, 0]);
    assert_eq!(tree.branches_at(99), 0);
    assert_eq!(tree.leaves(), [b, c, d]);
}

#[test]
fn moves_refuse_an_unknown_step_an_evicted_one_and_the_cursor() {
    let mut tree = opened();
    let root = tree.cursor();
    let a = edit(&mut tree, "a");
    let b = edit(&mut tree, "b");
    tree.undo().unwrap();
    let c = edit(&mut tree, "c");
    let d = edit(&mut tree, "d");
    tree.evict(0);
    assert_eq!(tree.go_to(99), Err(Refusal::Unknown));
    assert_eq!(tree.go_to(d), Err(Refusal::AtCursor));
    assert_eq!(tree.undo(), Err(Refusal::Evicted(c)));
    assert_eq!(tree.go_to(b), Err(Refusal::Evicted(b)));
    assert_eq!(
        (tree.cursor(), tree.line()),
        (d, vec![root, a, c, d]),
        "a refusal moves nothing"
    );
}

#[test]
fn a_restored_snapshot_can_be_gone_to_again() {
    let mut tree = opened();
    let a = edit(&mut tree, "a");
    edit(&mut tree, "b");
    tree.evict(0);
    assert!(tree.restore(a, "a from the journal"));
    assert!(!tree.restore(99, "nothing"));
    assert_eq!(tree.go_to(a), Ok(&"a from the journal"));
}

#[test]
fn evict_keeps_the_root_the_cursor_and_the_newest_steps() {
    let mut tree = opened();
    let root = tree.cursor();
    let [_, b, _, d, e] = ["a", "b", "c", "d", "e"].map(|name| edit(&mut tree, name));
    tree.go_to(b).unwrap();
    let (before, line) = (tree.steps(), tree.line());
    tree.evict(2);
    let after = tree.steps();
    let kept: Vec<u64> = after
        .iter()
        .filter(|s| s.has_snapshot)
        .map(|s| s.id)
        .collect();
    assert_eq!(kept, [root, b, d, e]);
    let shape = |steps: &[StepInfo]| steps.iter().map(|s| (s.id, s.parent)).collect::<Vec<_>>();
    assert_eq!(shape(&after), shape(&before), "every record stays");
    assert_eq!(tree.line(), line);
}

#[test]
fn prune_takes_the_oldest_dead_tip_first_and_keeps_the_line_and_kept_snapshots() {
    let mut tree = opened();
    let root = tree.cursor();
    let a = edit(&mut tree, "a");
    let x = edit(&mut tree, "x");
    let y = edit(&mut tree, "y");
    tree.go_to(a).unwrap();
    let b = edit(&mut tree, "b");
    let c = edit(&mut tree, "c");
    tree.go_to(root).unwrap();
    let p = edit(&mut tree, "p");
    let z = edit(&mut tree, "z");
    tree.go_to(p).unwrap();
    let q = edit(&mut tree, "q");
    tree.go_to(c).unwrap();
    tree.undo().unwrap();
    // The line root a b c runs past the cursor b; off it only q, the
    // newest, keeps its snapshot.
    tree.evict(1);
    tree.prune_unreachable(8);
    assert_eq!(ids(&tree.steps()), [root, a, x, b, c, p, z, q], "y first");
    tree.prune_unreachable(0);
    assert_eq!(ids(&tree.steps()), [root, a, b, c, p, q]);
    assert_eq!(tree.branches_at(a), 0);
    assert_eq!(tree.go_to(q), Ok(&"q"));
    assert_eq!(tree.go_to(y), Err(Refusal::Unknown));
}

#[test]
fn prune_keeps_every_step_a_journal_backs() {
    let mut tree = HistoryTree::new("open", 1, "open", true);
    edit(&mut tree, "a");
    edit(&mut tree, "b");
    tree.undo().unwrap();
    edit(&mut tree, "c");
    tree.evict(0);
    tree.prune_unreachable(0);
    assert_eq!(tree.steps().len(), 4);
}

#[test]
fn ids_are_never_reused_after_pruning() {
    let mut tree = opened();
    let root = tree.cursor();
    let a = edit(&mut tree, "a");
    tree.undo().unwrap();
    edit(&mut tree, "b");
    let c = edit(&mut tree, "c");
    tree.go_to(a).unwrap();
    tree.evict(0);
    tree.prune_unreachable(2);
    assert_eq!(ids(&tree.steps()), [root, a]);
    assert!(edit(&mut tree, "d") > c);
}

#[test]
fn without_a_journal_a_long_line_keeps_max_steps_and_undo_reaches_the_new_root() {
    let mut tree = HistoryTree::new("open", 0, 0, false);
    let made: Vec<u64> = (1..=10)
        .map(|n| {
            let id = tree.push(Author::User, "edit", n, n);
            tree.evict(4);
            tree.prune_unreachable(4);
            id
        })
        .collect();
    let steps = tree.steps();
    assert_eq!(ids(&steps), &made[6..]);
    assert_eq!(steps[0].parent, None);
    for n in [9, 8, 7] {
        assert_eq!(tree.undo(), Ok((made[n as usize - 1], &n)));
    }
    assert_eq!(tree.undo(), Err(Refusal::Nowhere));
}

#[test]
fn the_root_never_advances_past_the_cursor() {
    let mut tree = opened();
    let [a, b, c] = ["a", "b", "c"].map(|name| edit(&mut tree, name));
    tree.go_to(a).unwrap();
    tree.evict(0);
    tree.prune_unreachable(1);
    assert_eq!(ids(&tree.steps()), [a, b, c]);
    assert_eq!(tree.line(), [a, b, c]);
}

#[test]
fn steps_tell_readers_the_line_the_branches_and_the_snapshots() {
    let mut tree = HistoryTree::new("open", 7, "open", false);
    let root = tree.cursor();
    let a = tree.push(Author::Api, "a", 8, "a");
    let b = tree.push(Author::Mcp, "b", 9, "b");
    tree.go_to(a).unwrap();
    let c = tree.push(Author::Agent("Bass".into()), "c", 10, "c");
    tree.evict(1);
    let steps = tree.steps();
    let flags: Vec<_> = steps
        .iter()
        .map(|s| (s.id, s.on_line, s.branches, s.has_snapshot))
        .collect();
    assert_eq!(
        flags,
        [
            (root, true, 0, true),
            (a, true, 1, false),
            (b, false, 0, false),
            (c, true, 0, true)
        ]
    );
    let expected = StepInfo {
        id: b,
        parent: Some(a),
        author: Author::Mcp,
        label: "b".into(),
        rev: 9,
        on_line: false,
        branches: 0,
        last_child: None,
        has_snapshot: false,
    };
    assert_eq!(steps[2], expected);
    assert_eq!(steps[1].last_child, Some(c));
}

/// What a journal saves of a tree whose snapshots are its labels.
fn saved(tree: &HistoryTree<String>) -> Vec<StepRecord<String>> {
    let record = |s: &StepInfo| StepRecord {
        id: s.id,
        parent: s.parent,
        author: s.author.clone(),
        label: s.label.clone(),
        rev: s.rev,
        last_child: s.last_child,
        snapshot: s.has_snapshot.then(|| s.label.clone()),
    };
    tree.steps().iter().map(record).collect()
}

#[test]
fn a_rebuilt_tree_has_the_line_cursor_and_redo_it_was_saved_with() {
    let mut tree = HistoryTree::new("open", 1, "open".to_string(), true);
    let mut edit = |name: &str| tree.push(Author::Api, name, 2, name.to_string());
    let [a, b, c] = ["a", "b", "c"].map(&mut edit);
    tree.go_to(a).unwrap();
    let d = tree.push(Author::Mcp, "d", 3, "d".to_string());
    tree.go_to(b).unwrap();
    tree.evict(2);
    // The line root a b c with the cursor at b, d beside b; a is evicted.
    let mut rebuilt = HistoryTree::from_records(saved(&tree), tree.cursor(), true).unwrap();
    assert_eq!(rebuilt.steps(), tree.steps());
    assert_eq!((rebuilt.cursor(), rebuilt.line()), (b, tree.line()));
    assert_eq!(rebuilt.redo(), Ok((c, &"c".to_string())));
    assert_eq!(rebuilt.undo().map(|(id, _)| id), Ok(b));
    assert_eq!(rebuilt.undo(), Err(Refusal::Evicted(a)));
    assert!(rebuilt.push(Author::User, "e", 4, "e".to_string()) > d);
}

/// A saved step whose snapshot is its id.
fn record(id: u64, parent: Option<u64>, last_child: Option<u64>) -> StepRecord<u64> {
    StepRecord {
        id,
        parent,
        author: Author::User,
        label: String::new(),
        rev: 0,
        last_child,
        snapshot: Some(id),
    }
}

#[test]
fn a_rebuild_points_the_line_at_the_cursor_and_fills_a_missing_last_child() {
    let records = [
        (0, None),
        (1, Some(0)),
        (2, Some(1)),
        (3, Some(1)),
        (4, Some(3)),
        (5, Some(3)),
    ]
    .map(|(id, parent)| record(id, parent, None));
    let mut tree = HistoryTree::from_records(records.to_vec(), 2, false).unwrap();
    assert_eq!(
        tree.line(),
        [0, 1, 2],
        "towards the cursor, not the newest child 3"
    );
    tree.go_to(3).unwrap();
    assert_eq!(tree.redo(), Ok((5, &5)), "the newest child");
}

#[test]
fn a_rebuild_numbers_new_steps_above_every_saved_id() {
    let records = vec![record(0, None, None), record(7, Some(0), None)];
    let mut tree = HistoryTree::from_records(records, 7, true).unwrap();
    assert!(tree.push(Author::User, "next", 1, 8) > 7);
}

#[test]
fn records_that_do_not_make_one_tree_are_refused() {
    let root = record(0, None, None);
    let cases = [
        (vec![], 0, RecordError::Roots(0)),
        (
            vec![root.clone(), record(1, None, None)],
            0,
            RecordError::Roots(2),
        ),
        (
            vec![
                root.clone(),
                record(1, Some(0), None),
                record(1, Some(0), None),
            ],
            0,
            RecordError::DuplicateId(1),
        ),
        (
            vec![root.clone(), record(1, Some(9), None)],
            0,
            RecordError::UnknownParent(1),
        ),
        (
            vec![
                root.clone(),
                record(1, Some(2), None),
                record(2, Some(1), None),
            ],
            0,
            RecordError::Cycle(1),
        ),
        (vec![root.clone()], 9, RecordError::UnknownCursor(9)),
        (
            vec![
                record(0, None, Some(2)),
                record(1, Some(0), None),
                record(2, Some(1), None),
            ],
            0,
            RecordError::BadLastChild(0),
        ),
    ];
    for (records, cursor, refusal) in cases {
        let rebuilt = HistoryTree::from_records(records, cursor, true);
        assert_eq!(rebuilt.err(), Some(refusal), "{refusal:?}");
    }
}

/// A small xorshift, so every run takes the same sequence.
fn xorshift(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

/// Each step's parent and snapshot, as made.
type Made = BTreeMap<u64, (Option<u64>, u64)>;

fn holds_every_step_and_a_line_to_a_leaf(tree: &HistoryTree<u64>, made: &Made) {
    let shape: BTreeMap<u64, Option<u64>> = tree.steps().iter().map(|s| (s.id, s.parent)).collect();
    let expected: BTreeMap<u64, Option<u64>> = made.iter().map(|(id, (p, _))| (*id, *p)).collect();
    assert_eq!(shape, expected, "every step stays where it was made");
    let parents: HashSet<u64> = made.values().filter_map(|(parent, _)| *parent).collect();
    let leaves: Vec<u64> = made
        .keys()
        .filter(|id| !parents.contains(id))
        .copied()
        .collect();
    assert_eq!(tree.leaves(), leaves);
    let line = tree.line();
    assert_eq!(made[&line[0]].0, None, "the line starts at the root");
    assert!(line.windows(2).all(|w| made[&w[1]].0 == Some(w[0])));
    assert!(
        leaves.contains(line.last().unwrap()),
        "the line ends at a leaf"
    );
    assert!(line.contains(&tree.cursor()));
}

#[test]
fn random_moves_never_lose_a_reachable_leaf() {
    for mut seed in 1..=25u64 {
        let mut tree = HistoryTree::new("open", 0, 0, false);
        let mut made = Made::from([(tree.cursor(), (None, 0))]);
        for n in 1..=200 {
            let moved = match xorshift(&mut seed) % 4 {
                0 => {
                    let parent = tree.cursor();
                    let id = tree.push(Author::User, "edit", n, n);
                    made.insert(id, (Some(parent), n));
                    None
                }
                1 => tree.undo().ok().map(|(id, state)| (id, *state)),
                2 => tree.redo().ok().map(|(id, state)| (id, *state)),
                _ => {
                    let known: Vec<u64> = made.keys().copied().collect();
                    let id = known[(xorshift(&mut seed) % known.len() as u64) as usize];
                    tree.go_to(id).ok().map(|state| (id, *state))
                }
            };
            if let Some((id, state)) = moved {
                assert_eq!((id, state), (tree.cursor(), made[&id].1));
            }
            holds_every_step_and_a_line_to_a_leaf(&tree, &made);
        }
        for leaf in tree.leaves() {
            let _ = tree.go_to(leaf);
            assert_eq!(tree.line().last(), Some(&leaf));
        }
    }
}

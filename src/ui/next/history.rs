//! The history strip: undo, redo and the recent steps of the current line by
//! author, the current one outlined; a flag on a checkpointed step, a fork
//! marker where other lines leave the line; every step and line from the
//! history button.
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

use egui::{Atom, Button, RichText, Stroke, Ui, Vec2, vec2};

use super::{kit, kit::icon::Icon, tokens as t};
use crate::conductor::CursorStatus;
use crate::history_tree::StepInfo;
use crate::{command::Author, conductor, history::Step, ui::probe};

/// Steps shown as chips in the strip.
const RECENT: usize = 6;
/// Characters of a label a chip shows; its tooltip has the rest.
const CHIP_CHARS: usize = 28;

/// Who made a step and what it was. An agent's turn label already names it.
pub(super) fn parts<'a>(author: &Author, label: &'a str) -> (String, &'a str) {
    let author = author.to_string();
    let what = label
        .strip_prefix(author.as_str())
        .and_then(|rest| rest.strip_prefix(": "))
        .unwrap_or(label);
    (author, what)
}

pub(super) fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max - 1).chain(['…']).collect()
    }
}

/// The chips to show of `len` steps: the newest `shown`, moved back until the
/// current one (`cursor` steps in effect) is among them.
fn recent(len: usize, cursor: usize, shown: usize) -> Range<usize> {
    let start = len.saturating_sub(shown).min(cursor.saturating_sub(1));
    start..(start + shown).min(len)
}

/// Where step `index` stands when `cursor` steps are in effect.
fn state(index: usize, cursor: usize, status: CursorStatus) -> &'static str {
    match (index + 1).cmp(&cursor) {
        std::cmp::Ordering::Less => "applied",
        std::cmp::Ordering::Equal => match status {
            CursorStatus::Ready => "current",
            CursorStatus::Restoring => "restoring sounds",
            CursorStatus::Failed => "restore failed",
        },
        std::cmp::Ordering::Greater => "undone",
    }
}

fn describe(step: &Step, state: &str) -> String {
    let by = match step.author {
        Author::Agent(_) => "agent",
        Author::User => "your",
        _ => "outside",
    };
    format!("{by} step, {state}")
}

/// The lines that leave the current one, each as its leaf (newest first),
/// by the step of the current line they leave from.
fn other_lines(steps: &[StepInfo]) -> BTreeMap<u64, Vec<&StepInfo>> {
    let mut lines = BTreeMap::new();
    if steps.iter().all(|s| s.branches == 0) {
        return lines;
    }
    let mut children: HashMap<u64, Vec<&StepInfo>> = HashMap::new();
    for step in steps {
        if let Some(parent) = step.parent {
            children.entry(parent).or_default().push(step);
        }
    }
    for fork in steps.iter().filter(|s| s.on_line && s.branches > 0) {
        let below = children.get(&fork.id).into_iter().flatten();
        let mut open: Vec<&StepInfo> = below.filter(|c| !c.on_line).copied().collect();
        let mut leaves = Vec::new();
        while let Some(step) = open.pop() {
            match children.get(&step.id) {
                Some(below) => open.extend(below),
                None => leaves.push(step),
            }
        }
        leaves.sort_by_key(|leaf| std::cmp::Reverse(leaf.id));
        lines.insert(fork.id, leaves);
    }
    lines
}

/// The lines that leave the root or a step of the line left of the chips
/// (`hidden`), newest fork first.
fn earlier_lines<'a>(
    lines: &BTreeMap<u64, Vec<&'a StepInfo>>,
    root: Option<u64>,
    hidden: &[Step],
) -> Vec<&'a StepInfo> {
    let forks = root.into_iter().chain(hidden.iter().map(|s| s.id)).rev();
    forks
        .filter_map(|id| lines.get(&id))
        .flatten()
        .copied()
        .collect()
}

/// "1 other line", "2 other lines".
fn count_lines(count: usize) -> String {
    let s = if count == 1 { "" } else { "s" };
    format!("{count} other line{s}")
}

fn chip(ui: &mut Ui, step: &Step, index: usize, view: &conductor::View) -> egui::Response {
    let (author, what) = parts(&step.author, &step.label);
    let agent = matches!(step.author, Author::Agent(_));
    let cursor = view.history_cursor;
    let current = index + 1 == cursor && view.cursor_status == CursorStatus::Ready;
    let restoring = index + 1 == cursor && view.cursor_status == CursorStatus::Restoring;
    let ink = if index < cursor {
        t::TEXT
    } else {
        t::TEXT_MUTED
    };
    let dot = if agent { t::AGENT } else { t::TEXT };
    let size = if restoring {
        t::CAPTION
    } else {
        t::HISTORY_DOT_SIZE
    };
    let marker = Atom::paint(Vec2::splat(size), move |ui, atom| {
        if restoring {
            egui::Spinner::new()
                .color(t::METER_HOT)
                .paint_at(ui, atom.rect);
        } else {
            ui.painter()
                .circle_filled(atom.rect.center(), size * 0.5, dot);
        }
    });
    let undone = index >= cursor;
    let button = egui::Button::new((
        marker,
        RichText::new(format!("{author}:"))
            .size(t::CAPTION)
            .color(if agent { t::AGENT_TEXT } else { t::TEXT_MUTED }),
        RichText::new(shorten(what, CHIP_CHARS))
            .size(t::CAPTION)
            .color(ink),
    ))
    .fill(if undone { t::CLEAR } else { t::RAISED })
    .stroke(if restoring {
        Stroke::new(t::STROKE_WIDTH, t::METER_HOT)
    } else if current {
        Stroke::new(t::STROKE_WIDTH, t::TEXT_MUTED)
    } else if undone {
        Stroke::new(t::HAIRLINE, t::LINE_STRONG)
    } else {
        Stroke::NONE
    })
    .corner_radius(t::RADIUS_PILL)
    .min_size(Vec2::splat(t::HISTORY_CHIP_HEIGHT));
    let response = ui.add(button);
    let name = format!("{author}: {what}");
    let state = state(index, cursor, view.cursor_status);
    let value = describe(step, state);
    probe::identify(&response, &format!("history.step.{}", step.id));
    response.ctx.accesskit_node_builder(response.id, |node| {
        node.set_label(name.as_str());
        node.set_value(value.as_str());
    });
    response.on_hover_text(format!("{name} ({state})"))
}

/// A flag after a checkpointed step; its names in the tooltip.
fn flag(ui: &mut Ui, step: u64, names: &[&str]) {
    let name = format!("Checkpoint {}", names.join(", "));
    let flag = ui.label(
        Icon::Checkpoint
            .text()
            .size(t::CAPTION)
            .color(t::TEXT_MUTED),
    );
    probe::identify(&flag, &format!("history.checkpoint.{step}"));
    flag.ctx
        .accesskit_node_builder(flag.id, |node| node.set_label(name.as_str()));
    flag.on_hover_text(name);
}

/// A line in a menu, by its leaf: going there makes the leaf current.
fn line_entry(ui: &mut Ui, handle: &conductor::Handle, leaf: &StepInfo) {
    let (author, what) = parts(&leaf.author, &leaf.label);
    let row = ui
        .push_id(("history.line", leaf.id), |ui| {
            ui.button(format!("{author}: {what}"))
        })
        .inner;
    probe::identify(&row, &format!("history.line.{}", leaf.id));
    if row.clicked() {
        drop(handle.go_to(leaf.id));
        ui.close();
    }
}

/// The fork marker after a step other lines leave from: their count, and a
/// menu of them.
fn marker(ui: &mut Ui, handle: &conductor::Handle, id: &str, name: &str, lines: &[&StepInfo]) {
    let button = Button::new((
        Icon::Branch.text().size(t::CAPTION).color(t::TEXT_MUTED),
        RichText::new(lines.len().to_string())
            .size(t::CAPTION)
            .color(t::TEXT_MUTED),
    ))
    .frame(false);
    let menu = ui
        .push_id(id, |ui| {
            egui::containers::menu::MenuButton::from_button(button)
                .ui(ui, |ui| {
                    for leaf in lines {
                        line_entry(ui, handle, leaf);
                    }
                })
                .0
        })
        .inner;
    probe::identify(&menu, id);
    menu.ctx
        .accesskit_node_builder(menu.id, |node| node.set_label(name));
    menu.on_hover_text(name);
}

/// What follows a step in the strip: its checkpoint flag and fork marker.
fn after(
    ui: &mut Ui,
    handle: &conductor::Handle,
    view: &conductor::View,
    lines: &BTreeMap<u64, Vec<&StepInfo>>,
    step: u64,
) {
    let names: Vec<&str> = view
        .checkpoints
        .iter()
        .filter(|&(_, &at)| at == step)
        .map(|(name, _)| name.as_str())
        .collect();
    if !names.is_empty() {
        flag(ui, step, &names);
    }
    if let Some(leaves) = lines.get(&step) {
        let id = format!("history.branch.{step}");
        marker(ui, handle, &id, &count_lines(leaves.len()), leaves);
    }
}

pub(super) fn show(ui: &mut Ui, handle: &conductor::Handle, view: &conductor::View, pending: bool) {
    for (id, verb, icon, label, go) in [
        ("history.undo", "Undo", Icon::Undo, &view.undo, true),
        ("history.redo", "Redo", Icon::Redo, &view.redo, false),
    ] {
        let name = label
            .as_deref()
            .map_or(verb.to_string(), |l| format!("{verb} {l}"));
        let clicked = ui
            .add_enabled_ui(label.is_some(), |ui| {
                kit::icon_button(ui, id, &name, icon, false).clicked()
            })
            .inner;
        if clicked {
            drop(if go { handle.undo() } else { handle.redo() });
        }
    }
    // Keep this visible even at the root, where the destination has no chip.
    match view.cursor_status {
        CursorStatus::Ready => {}
        CursorStatus::Restoring => {
            kit::status_pill(ui, "history.restore", "Restoring sounds", t::METER_HOT)
                .on_hover_text("Waiting for plugin editors");
        }
        CursorStatus::Failed => {
            kit::status_pill(ui, "history.restore", "Restore failed", t::METER_HOT);
        }
    }
    if let Some(why) = &view.history_notice {
        let text = if view.cursor_status == CursorStatus::Failed {
            format!("Any pending edits for affected plugins were discarded. {why}")
        } else {
            why.clone()
        };
        let notice = ui.colored_label(t::METER_HOT, shorten(&text, 76));
        notice
            .ctx
            .accesskit_node_builder(notice.id, |node| node.set_label(text.as_str()));
        probe::identify(&notice.on_hover_text(text), "history.notice");
    }
    if pending {
        kit::status_pill(ui, "history.pending", "History pending", t::METER_HOT);
    }
    let (steps, cursor) = (&view.history, view.history_cursor);
    let shown = recent(steps.len(), cursor, RECENT);
    let lines = other_lines(&view.history_tree);
    if steps.len() > shown.len() || !lines.is_empty() {
        let older = ui.menu_button(Icon::History.text(), |ui| {
            egui::ScrollArea::vertical()
                .max_height(t::DETAIL_HEIGHT)
                .show(ui, |ui| {
                    for (index, step) in steps.iter().enumerate().rev() {
                        let (author, what) = parts(&step.author, &step.label);
                        let row = ui
                            .push_id(("history.older", step.id), |ui| {
                                ui.selectable_label(
                                    index + 1 == cursor
                                        && view.cursor_status == CursorStatus::Ready,
                                    format!("{author}: {what}"),
                                )
                            })
                            .inner;
                        probe::identify(&row, &format!("history.older.{}", step.id));
                        if row.clicked() {
                            drop(handle.go_to(step.id));
                            ui.close();
                        }
                    }
                    // Newest fork first, as the line above.
                    for (fork, leaves) in lines.iter().rev() {
                        ui.separator();
                        let from = view.history.iter().find(|s| s.id == *fork);
                        let heading = from.map_or("Other lines from the start".into(), |s| {
                            let (author, what) = parts(&s.author, &s.label);
                            format!("Other lines after {author}: {what}")
                        });
                        ui.label(RichText::new(heading).size(t::CAPTION).color(t::TEXT_MUTED));
                        for leaf in leaves {
                            line_entry(ui, handle, leaf);
                        }
                    }
                });
        });
        probe::identify(&older.response, "history.older");
        older.response.on_hover_text("Every step and line");
    }
    let spacing = ui.spacing_mut();
    spacing.interact_size.y = t::HISTORY_CHIP_HEIGHT;
    spacing.button_padding = vec2(t::SPACE_MD, t::HAIRLINE);
    // The root has no chip: what leaves it comes first. Lines that leave
    // before the first chip share one marker at the left edge.
    let root = view.history_tree.iter().find(|s| s.parent.is_none());
    let root = root.map(|s| s.id);
    match root {
        Some(root) if shown.start == 0 => after(ui, handle, view, &lines, root),
        _ => {
            let earlier = earlier_lines(&lines, root, &steps[..shown.start]);
            if !earlier.is_empty() {
                let name = format!("{} earlier", count_lines(earlier.len()));
                marker(ui, handle, "history.branch.earlier", &name, &earlier);
            }
        }
    }
    for index in shown {
        let step = &steps[index];
        // The widget follows its step, so a press held across a new step stays on this chip.
        let clicked = ui
            .push_id(("history.step", step.id), |ui| chip(ui, step, index, view))
            .inner
            .clicked();
        if clicked {
            drop(handle.go_to(step.id));
        }
        after(ui, handle, view, &lines, step.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(author: Author, label: &str) -> Step {
        Step {
            id: 1,
            parent: None,
            author,
            label: label.into(),
        }
    }

    #[test]
    fn a_chip_names_its_author_once() {
        let turn = Author::Agent("Producer".into());
        assert_eq!(
            parts(&turn, "Producer: add drums"),
            ("Producer".into(), "add drums")
        );
        assert_eq!(
            parts(&Author::User, "Set tempo"),
            ("you".into(), "Set tempo")
        );
        let named = Author::Agent("Keys".into());
        assert_eq!(parts(&named, "Keys up"), ("Keys".into(), "Keys up"));
    }

    #[test]
    fn long_labels_are_shortened_to_the_chip() {
        assert_eq!(shorten("tempo", 5), "tempo");
        assert_eq!(shorten("tempo 120", 5), "temp…");
    }

    #[test]
    fn the_current_step_is_always_among_the_chips() {
        assert_eq!(recent(3, 3, 6), 0..3);
        assert_eq!(recent(10, 10, 6), 4..10);
        assert_eq!(recent(10, 7, 6), 4..10);
        assert_eq!(recent(10, 2, 6), 1..7);
        assert_eq!(recent(10, 0, 6), 0..6);
        assert_eq!(recent(0, 0, 6), 0..0);
    }

    #[test]
    fn steps_are_applied_current_or_undone() {
        assert_eq!(
            [0, 1, 2].map(|i| state(i, 2, CursorStatus::Ready)),
            ["applied", "current", "undone"]
        );
        let turn = step(Author::Agent("Producer".into()), "Producer: x");
        assert_eq!(describe(&turn, "current"), "agent step, current");
        assert_eq!(
            describe(&step(Author::User, "x"), "undone"),
            "your step, undone"
        );
        assert_eq!(
            describe(&step(Author::Api, "x"), "current"),
            "outside step, current"
        );
    }

    #[test]
    fn a_step_is_current_only_after_its_editors_are_ready() {
        use CursorStatus::{Failed, Ready, Restoring};

        let (handle, _clock, _) = conductor::spawn(Default::default(), Box::new(|_| true));
        let ctx = egui::Context::default();
        kit::font::install(&ctx);
        ctx.enable_accesskit();
        let mut view = (*handle.view()).clone();
        view.history = vec![step(Author::Api, "Tempo")].into();
        for (cursor, status, badge, value) in [
            (0, Restoring, Some("Restoring sounds"), "undone"),
            (1, Restoring, Some("Restoring sounds"), "restoring sounds"),
            (1, Failed, Some("Restore failed"), "restore failed"),
            (1, Ready, None, "current"),
        ] {
            view.history_cursor = cursor;
            view.cursor_status = status;
            view.history_notice = (status == Failed).then(|| "editor stopped".into());
            let mut out = ctx.run_ui(Default::default(), |ui| {
                ui.horizontal(|ui| show(ui, &handle, &view, false));
            });
            out.textures_delta.clear();
            let tree = out.platform_output.accesskit_update.unwrap();
            let node = |id: &str| tree.nodes.iter().find(|(_, n)| n.author_id() == Some(id));
            assert_eq!(node("history.restore").and_then(|(_, n)| n.label()), badge);
            let notice = node("history.notice").and_then(|(_, n)| n.label());
            if status == Failed {
                let text = notice.expect("missing editor warning");
                assert!(text.contains("editor stopped"));
                assert!(text.contains("pending edits"));
            } else {
                assert_eq!(notice, None);
            }
            let chip = &node("history.step.1").unwrap().1;
            assert_eq!(chip.label(), Some("API: Tempo"));
            assert_eq!(chip.value().unwrap(), format!("outside step, {value}"));
        }
    }

    /// A step of a tree: `(id, parent, on_line)`; `branches` from the others.
    fn tree(shape: &[(u64, Option<u64>, bool)]) -> Vec<StepInfo> {
        shape
            .iter()
            .map(|&(id, parent, on_line)| {
                let children = shape.iter().filter(|s| s.1 == Some(id));
                let off = children.filter(|s| !s.2).count();
                StepInfo {
                    id,
                    parent,
                    author: Author::User,
                    label: format!("step {id}"),
                    rev: id,
                    on_line,
                    branches: if on_line { off } else { 0 },
                    last_child: None,
                    has_snapshot: true,
                }
            })
            .collect()
    }

    #[test]
    fn other_lines_are_their_leaves_by_where_they_leave_the_line() {
        // 0 - 1 - 2 - 6 is the line; 3 and 4 leave from 1 (3 itself splits
        // into 4 and 5), 7 leaves from the root.
        let steps = tree(&[
            (0, None, true),
            (1, Some(0), true),
            (2, Some(1), true),
            (3, Some(1), false),
            (4, Some(3), false),
            (5, Some(3), false),
            (6, Some(2), true),
            (7, Some(0), false),
        ]);
        let lines = other_lines(&steps);
        let ids: BTreeMap<u64, Vec<u64>> = lines
            .iter()
            .map(|(fork, leaves)| (*fork, leaves.iter().map(|l| l.id).collect()))
            .collect();
        assert_eq!(ids, BTreeMap::from([(0, vec![7]), (1, vec![5, 4])]));
        let line = |ids: &[u64]| -> Vec<Step> {
            ids.iter()
                .map(|&id| Step {
                    id,
                    ..step(Author::User, "x")
                })
                .collect()
        };
        // Chips from step 2 on: the root's line and step 1's are earlier.
        let earlier = earlier_lines(&lines, Some(0), &line(&[1]));
        assert_eq!(earlier.iter().map(|l| l.id).collect::<Vec<_>>(), [5, 4, 7]);
        // Chips from step 1 on: only the root's.
        let earlier = earlier_lines(&lines, Some(0), &line(&[]));
        assert_eq!(earlier.iter().map(|l| l.id).collect::<Vec<_>>(), [7]);
        assert!(other_lines(&tree(&[(0, None, true), (1, Some(0), true)])).is_empty());
        assert_eq!(count_lines(1), "1 other line");
        assert_eq!(count_lines(2), "2 other lines");
    }
}

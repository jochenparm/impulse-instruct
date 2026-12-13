//! The history strip shows undo, redo and groups of recent steps by
//! author. The current one has an outline, a checkpoint a flag and a fork
//! a marker for other lines. Every step and line remains available from the
//! history button.
mod groups;

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

use egui::{Atom, AtomExt, Button, RichText, Stroke, Ui, Vec2, vec2};

use super::{kit, kit::icon::Icon, tokens as t};
use crate::conductor::CursorStatus;
use crate::history_tree::StepInfo;
use crate::{command::Author, conductor, history::Step, ui::probe};

/// Maximum number of chips in the strip.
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

/// Space to the right of a chip that its label must never consume.
fn markers_width(
    ui: &Ui,
    view: &conductor::View,
    lines: &BTreeMap<u64, Vec<&StepInfo>>,
    step: u64,
) -> f32 {
    let gap = ui.spacing().item_spacing.x;
    let flag = view.checkpoints.values().any(|&id| id == step);
    let flag_width = if flag { t::CAPTION + gap } else { 0.0 };
    let fork_width = lines.get(&step).map_or(0.0, |leaves| {
        let count =
            egui::WidgetText::from(RichText::new(leaves.len().to_string()).size(t::CAPTION));
        let text = count.into_galley(ui, None, f32::INFINITY, egui::TextStyle::Button);
        gap + t::CAPTION + gap + text.size().x
    });
    flag_width + fork_width
}

/// The strip shares its row with the panel toggles and spend. Leave room
/// for the full history menu, then discard whole chips from the far ends.
fn fitting<'a>(
    ui: &Ui,
    view: &conductor::View,
    groups: &'a [Range<usize>],
    lines: &BTreeMap<u64, Vec<&StepInfo>>,
) -> &'a [Range<usize>] {
    let gap = ui.spacing().item_spacing.x;
    let icon = t::BUTTON_HEIGHT + gap;
    let room = ui.available_width() - icon - if lines.is_empty() { 0.0 } else { icon };
    let mut widths = [0.0; RECENT];
    for (width, group) in widths.iter_mut().zip(groups) {
        let step = &view.history[group.end - 1];
        let (author, what) = parts(&step.author, &step.label);
        let label = shorten(&groups::caption(what, group.len()), CHIP_CHARS);
        let text =
            egui::WidgetText::from(RichText::new(format!("{author}:{label}")).size(t::CAPTION));
        let text = text.into_galley(ui, None, f32::INFINITY, egui::TextStyle::Button);
        *width = text.size().x + t::HISTORY_DOT_SIZE + 2.0 * t::SPACE_MD + 3.0 * gap;
        *width += markers_width(ui, view, lines, step.id);
    }
    let mut keep = 0..groups.len();
    while keep.len() > 1 && widths[keep.clone()].iter().sum::<f32>() > room {
        if groups[keep.start].end < view.history_cursor {
            keep.start += 1;
        } else {
            keep.end -= 1;
        }
    }
    &groups[keep]
}

fn chip(
    ui: &mut Ui,
    step: &Step,
    index: usize,
    view: &conductor::View,
    count: usize,
) -> egui::Response {
    let (author, what) = parts(&step.author, &step.label);
    let caption = groups::caption(what, count);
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
            .color(if agent { t::AGENT_TEXT } else { t::TEXT_MUTED })
            .atom_max_width(ui.available_width() * 0.5),
        // By default egui shrinks the first text atom (the author) and
        // leaves the potentially much wider edit label at full width.
        RichText::new(shorten(&caption, CHIP_CHARS))
            .size(t::CAPTION)
            .color(ink)
            .atom_shrink(true),
    ))
    .truncate()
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
    let name = format!("{author}: {caption}");
    let state = state(index, cursor, view.cursor_status);
    let value = describe(step, state);
    probe::identify(&response, &format!("history.step.{}", step.id));
    response.ctx.accesskit_node_builder(response.id, |node| {
        node.set_label(name.as_str());
        node.set_value(value.as_str());
    });
    let mut tip = format!("{name} ({state})");
    if count > 1 {
        tip.push_str(&format!(
            "\nLast edit: {what}\nOpen History for the individual steps."
        ));
    }
    response.on_hover_text(tip)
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
    let lines = other_lines(&view.history_tree);
    let shown = groups::visible(steps, cursor, |id| {
        lines.contains_key(&id) || view.checkpoints.values().any(|&at| at == id)
    });
    let shown = fitting(ui, view, &shown, &lines);
    if steps.len() > shown.len() || !lines.is_empty() {
        let older = ui.menu_button(Icon::History.text(), |ui| {
            egui::ScrollArea::vertical()
                .max_height(t::DETAIL_HEIGHT)
                .show(ui, |ui| {
                    for (index, step) in steps.iter().enumerate().rev() {
                        let (author, what) = parts(&step.author, &step.label);
                        let row = ui
                            .push_id(("history.older", view.epoch(), step.id), |ui| {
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
    let first = shown.first().map_or(steps.len(), |group| group.start);
    match root {
        Some(root) if first == 0 => after(ui, handle, view, &lines, root),
        _ => {
            let earlier = earlier_lines(&lines, root, &steps[..first]);
            if !earlier.is_empty() {
                let name = format!("{} earlier", count_lines(earlier.len()));
                marker(ui, handle, "history.branch.earlier", &name, &earlier);
            }
        }
    }
    for group in shown {
        let index = group.end - 1;
        let step = &steps[index];
        // The widget follows its step, so a press held across a new step stays on this chip.
        let clicked = ui
            .push_id(("history.step", view.epoch(), step.id), |ui| {
                // Even when only the current chip fits, keep its fork clickable.
                let width = ui.available_width() - markers_width(ui, view, &lines, step.id);
                ui.set_max_width(width.max(t::HISTORY_CHIP_HEIGHT));
                chip(ui, step, index, view, group.len())
            })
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
        let steps: Vec<_> = (0..10)
            .map(|n| step(Author::User, &format!("step {n}")))
            .collect();
        let endpoints = |len, cursor| {
            groups::visible(&steps[..len], cursor, |_| false)
                .into_iter()
                .map(|g| g.end - 1)
                .collect::<Vec<_>>()
        };
        assert_eq!(endpoints(3, 3), [0, 1, 2]);
        assert_eq!(endpoints(10, 10), [4, 5, 6, 7, 8, 9]);
        assert_eq!(endpoints(10, 7), [4, 5, 6, 7, 8, 9]);
        assert_eq!(endpoints(10, 2), [1, 2, 3, 4, 5, 6]);
        assert_eq!(endpoints(10, 0), [0, 1, 2, 3, 4, 5]);
        assert!(endpoints(0, 0).is_empty());
    }

    #[test]
    fn setup_leaves_the_strip_empty_but_marks_and_real_edits_stay() {
        let steps = [
            step(Author::Api, "Set up"),
            step(Author::Api, "Set up the night"),
            step(Author::User, "Set up"),
            step(Author::Api, "Set up"),
            step(Author::Api, "SetupChanged"),
        ];
        for cursor in 0..=2 {
            assert!(groups::visible(&steps[..2], cursor, |_| false).is_empty());
        }
        assert_eq!(groups::visible(&steps, 5, |_| false), [2..3, 3..4, 4..5]);
        assert_eq!(groups::visible(&steps[..2], 2, |_| true), [0..1, 1..2]);
    }

    #[test]
    fn grouping_keeps_turns_authors_checkpoints_and_undo_positions_separate() {
        let mut steps = vec![step(Author::User, "Add clip"); 3];
        steps.extend((0..14).map(|i| {
            step(
                Author::User,
                if i % 2 == 0 {
                    "Draw note"
                } else {
                    "Resize notes"
                },
            )
        }));
        steps.push(step(Author::Api, "Resize notes"));
        steps.push(step(Author::Agent("Keys".into()), "Keys: again"));
        steps.push(step(Author::Agent("Keys".into()), "Keys: again"));
        for (i, step) in steps.iter_mut().enumerate() {
            step.id = i as u64 + 10;
        }
        assert_eq!(
            groups::visible(&steps, 20, |_| false),
            [0..3, 3..17, 17..18, 18..19, 19..20]
        );
        assert_eq!(groups::caption("Add clip", 3), "3 clips drawn");
        assert_eq!(groups::caption("Resize notes", 14), "14 note edits");
        assert_eq!(
            groups::visible(&steps[..17], 7, |_| false),
            [0..3, 3..7, 7..17]
        );
        assert_eq!(
            groups::visible(&steps[..17], 17, |id| id == 17),
            [0..3, 3..7, 7..8, 8..17]
        );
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

//! The history strip: undo, redo and the recent steps by author, the current
//! one outlined; every retained step from the history button.
use std::ops::Range;

use egui::{Atom, RichText, Stroke, Ui, Vec2, vec2};

use super::{kit, kit::icon::Icon, tokens as t};
use crate::{command::Author, conductor, history::Step, ui::probe};

/// Steps shown as chips in the strip.
const RECENT: usize = 6;
/// Characters of a label a chip shows; its tooltip has the rest.
const CHIP_CHARS: usize = 28;

/// Who made a step and what it was. An agent's turn label already names it.
pub(super) fn parts(step: &Step) -> (String, &str) {
    let author = step.author.to_string();
    let what = step
        .label
        .strip_prefix(author.as_str())
        .and_then(|rest| rest.strip_prefix(": "))
        .unwrap_or(&step.label);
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
fn state(index: usize, cursor: usize) -> &'static str {
    match (index + 1).cmp(&cursor) {
        std::cmp::Ordering::Less => "applied",
        std::cmp::Ordering::Equal => "current",
        std::cmp::Ordering::Greater => "undone",
    }
}

fn describe(step: &Step, index: usize, cursor: usize) -> String {
    let by = match step.author {
        Author::Agent(_) => "agent",
        Author::User => "your",
        _ => "outside",
    };
    format!("{by} step, {}", state(index, cursor))
}

fn chip(ui: &mut Ui, step: &Step, index: usize, cursor: usize) -> egui::Response {
    let (author, what) = parts(step);
    let agent = matches!(step.author, Author::Agent(_));
    let current = index + 1 == cursor;
    let ink = if index < cursor {
        t::TEXT
    } else {
        t::TEXT_MUTED
    };
    let dot = if agent { t::AGENT } else { t::TEXT };
    let marker = Atom::paint(Vec2::splat(t::HISTORY_DOT_SIZE), move |ui, atom| {
        ui.painter()
            .circle_filled(atom.rect.center(), t::HISTORY_DOT_SIZE * 0.5, dot);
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
    .stroke(if current {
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
    let value = describe(step, index, cursor);
    probe::identify(&response, &format!("history.step.{}", step.id));
    response.ctx.accesskit_node_builder(response.id, |node| {
        node.set_label(name.as_str());
        node.set_value(value.as_str());
    });
    response.on_hover_text(format!("{name} ({})", state(index, cursor)))
}

pub(super) fn show(ui: &mut Ui, handle: &conductor::Handle, view: &conductor::View) {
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
    if let Some(why) = &view.history_notice {
        ui.colored_label(t::METER_HOT, why);
    }
    let (steps, cursor) = (&view.history, view.history_cursor);
    let shown = recent(steps.len(), cursor, RECENT);
    if steps.len() > shown.len() {
        let older = ui.menu_button(Icon::History.text(), |ui| {
            egui::ScrollArea::vertical()
                .max_height(t::DETAIL_HEIGHT)
                .show(ui, |ui| {
                    for (index, step) in steps.iter().enumerate().rev() {
                        let (author, what) = parts(step);
                        let row = ui
                            .push_id(("history.older", step.id), |ui| {
                                ui.selectable_label(
                                    index + 1 == cursor,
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
                });
        });
        probe::identify(&older.response, "history.older");
        older.response.on_hover_text("Every step");
    }
    let spacing = ui.spacing_mut();
    spacing.interact_size.y = t::HISTORY_CHIP_HEIGHT;
    spacing.button_padding = vec2(t::SPACE_MD, t::HAIRLINE);
    for index in shown {
        let step = &steps[index];
        // The widget follows its step, so a press held across a new step stays on this chip.
        let clicked = ui
            .push_id(("history.step", step.id), |ui| {
                chip(ui, step, index, cursor)
            })
            .inner
            .clicked();
        if clicked {
            drop(handle.go_to(step.id));
        }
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
        let turn = step(Author::Agent("Producer".into()), "Producer: add drums");
        assert_eq!(parts(&turn), ("Producer".into(), "add drums"));
        let mine = step(Author::User, "Set tempo");
        assert_eq!(parts(&mine), ("you".into(), "Set tempo"));
        let named = step(Author::Agent("Keys".into()), "Keys up");
        assert_eq!(parts(&named), ("Keys".into(), "Keys up"));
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
            [0, 1, 2].map(|i| state(i, 2)),
            ["applied", "current", "undone"]
        );
        let turn = step(Author::Agent("Producer".into()), "Producer: x");
        assert_eq!(describe(&turn, 0, 1), "agent step, current");
        assert_eq!(
            describe(&step(Author::User, "x"), 1, 1),
            "your step, undone"
        );
        assert_eq!(
            describe(&step(Author::Api, "x"), 0, 1),
            "outside step, current"
        );
    }
}

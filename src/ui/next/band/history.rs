//! The latest applied edit from this member of the band.

use crate::{
    command::Author,
    conductor,
    ui::{
        next::{kit, tokens},
        probe,
    },
};

pub(super) fn show(
    ui: &mut egui::Ui,
    handle: &conductor::Handle,
    view: &conductor::View,
    who: &str,
) {
    let applied = &view.history[..view.history_cursor];
    let Some(step) = applied
        .iter()
        .rev()
        .find(|step| matches!(&step.author, Author::Agent(name) if name == who))
    else {
        return;
    };
    let id = format!("band.agent.{who}");
    let label = step
        .label
        .strip_prefix(who)
        .and_then(|s| s.strip_prefix(": "))
        .unwrap_or(&step.label);
    ui.label(
        egui::RichText::new("Last change")
            .small()
            .color(tokens::TEXT_MUTED),
    );
    ui.horizontal_wrapped(|ui| {
        probe::identify(&ui.label(label), &format!("{id}.change"));
        let current = applied.last().is_some_and(|last| last.id == step.id);
        super::wrap_action(ui, "Undo");
        let undo = ui
            .add_enabled_ui(current, |ui| kit::button(ui, &format!("{id}.undo"), "Undo"))
            .inner;
        if undo
            .on_disabled_hover_text("A newer change comes first in history")
            .clicked()
        {
            drop(handle.undo_when_at(Some(view.session.project.rev)));
        }
    });
}

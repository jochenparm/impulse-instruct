//! The latest applied edit from this member of the band.

use crate::{
    command::Author,
    conductor,
    ui::{
        next::{kit, tokens},
        probe,
    },
};

pub(in crate::ui::next) fn latest<'a>(
    view: &'a conductor::View,
    who: &str,
) -> Option<&'a crate::history::Step> {
    view.history[..view.history_cursor]
        .iter()
        .rev()
        .find(|step| matches!(&step.author, Author::Agent(name) if name == who))
}

pub(super) fn show(
    ui: &mut egui::Ui,
    handle: &conductor::Handle,
    view: &conductor::View,
    who: &str,
) {
    last_change(ui, handle, view, who, "band");
}

/// A single Undo can affect only the latest applied step. Never rewind
/// intervening work to reach an older change on another member's card.
pub(in crate::ui::next) fn last_change(
    ui: &mut egui::Ui,
    handle: &conductor::Handle,
    view: &conductor::View,
    who: &str,
    surface: &str,
) {
    let Some(step) = latest(view, who) else {
        return;
    };
    let id = format!("{surface}.agent.{who}");
    let label = step
        .label
        .strip_prefix(who)
        .and_then(|s| s.strip_prefix(": "))
        .unwrap_or(&step.label);
    let current = view.history[..view.history_cursor]
        .last()
        .is_some_and(|last| last.id == step.id);
    egui::containers::Sides::new().shrink_left().show(
        ui,
        |ui| {
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new("Last change")
                        .small()
                        .color(tokens::TEXT_MUTED),
                );
                let change = ui
                    .add(egui::Label::new(label).truncate())
                    .on_hover_text(label);
                probe::identify(&change, &format!("{id}.change"));
            });
        },
        |ui| {
            let undo = ui
                .add_enabled_ui(current, |ui| {
                    kit::icon_action(ui, &format!("{id}.undo"), "Undo", kit::icon::Icon::Undo)
                        .on_hover_text(format!("Undo {label}"))
                })
                .inner
                .on_disabled_hover_text("A newer change comes first in history");
            if kit::clicked_on(&undo, (view.epoch(), step.id)) {
                drop(handle.undo_when_at(Some(view.session.project.rev)));
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        command::{At, Command, Session, Transaction},
        ui::next::screen_tests::{Screen, press, release},
    };

    #[test]
    fn undo_pressed_on_one_step_never_undoes_a_newer_one() {
        let (handle, _ports, _thread) = conductor::spawn(Session::default(), Box::new(|_| true));
        let submit = |author: Author, cmds| {
            let (label, at) = ("Keys: tempo".into(), At::Now);
            let tx = Transaction {
                author,
                label,
                at,
                cmds,
            };
            handle.submit(tx).recv().unwrap().unwrap();
        };
        let tempo = |bpm| {
            submit(
                Author::Agent("Keys".into()),
                vec![Command::SetTempo { bpm }],
            )
        };
        // An empty transaction lands after anything the release sent.
        let settled = || {
            submit(Author::User, vec![]);
            handle.view().session.project.tempo.bpm
        };
        tempo(110.0);
        let screen = Screen::new(egui::vec2(400.0, 300.0));
        let draw = |events, view: &conductor::View| {
            screen.frame(events, |ui| show(ui, &handle, view, "Keys"))
        };
        let shown = handle.view();
        let at = draw(vec![], &shown)["band.agent.Keys.undo"].rect.center();
        draw(press(at), &shown);
        tempo(111.0);
        let newer = handle.view();
        draw(release(at), &newer);
        assert_eq!(settled(), 111.0, "undid a step newer than the one pressed");
        draw(press(at), &newer);
        draw(release(at), &newer);
        assert_eq!(settled(), 110.0);
    }
}

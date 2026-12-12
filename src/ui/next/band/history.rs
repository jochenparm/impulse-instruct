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
        let undo = undo.on_disabled_hover_text("A newer change comes first in history");
        // Only the step shown when pressed, and only while it is the newest.
        if kit::clicked_on(&undo, view.epoch(), step.id).is_some() {
            drop(handle.undo_when_at(Some(view.session.project.rev)));
        }
    });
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

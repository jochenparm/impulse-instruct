use crate::{conductor, ui::probe};

pub(super) fn show(ui: &mut egui::Ui, handle: &conductor::Handle, view: &conductor::View) {
    let mut button = |id, name, label: Option<&str>| {
        let response = ui.add_enabled(label.is_some(), egui::Button::new(name));
        probe::identify(&response, id);
        response.on_hover_text(label.unwrap_or(name)).clicked()
    };
    if button("history.undo", "Undo", view.undo.as_deref()) {
        drop(handle.undo());
    }
    if button("history.redo", "Redo", view.redo.as_deref()) {
        drop(handle.redo());
    }
}

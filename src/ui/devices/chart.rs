//! Reading the chart and calling the model can both block.
use crate::ui::{
    next::{kit, kit::icon::Icon, tokens},
    probe,
};
use egui::{TextEdit, Ui};
use std::thread::{Builder, JoinHandle};

#[derive(Default)]
pub(super) struct Chart {
    open: bool,
    name: String,
    file: String,
    worker: Option<JoinHandle<Result<String, String>>>,
}

impl Chart {
    pub fn busy(&self) -> bool {
        self.worker.is_some()
    }

    pub fn button(&mut self, ui: &mut Ui) {
        ui.add_enabled_ui(!self.busy(), |ui| {
            if kit::icon_action(
                ui,
                "studio.profiles.add",
                "New profile from a MIDI chart (billed)",
                Icon::Add,
            )
            .clicked()
            {
                self.open = true;
            }
        });
    }

    pub fn show(&mut self, ui: &mut Ui, model: Option<&str>) -> Option<Result<String, String>> {
        if let Some(worker) = self.worker.take_if(|job| job.is_finished()) {
            let result = worker
                .join()
                .unwrap_or_else(|_| Err("Device profile extraction stopped".into()));
            if result.is_ok() {
                self.name.clear();
                self.file.clear();
            }
            return Some(result);
        }
        if !self.open {
            return None;
        }
        let dialog = egui::Modal::new(ui.make_persistent_id("new-profile")).show(ui.ctx(), |ui| {
            ui.set_width(tokens::BROWSER_WIDTH);
            ui.heading("New hardware profile");
            ui.label("Device name");
            let name = TextEdit::singleline(&mut self.name).desired_width(ui.available_width());
            probe::identify(
                &ui.add(name).accessible_name("Device name"),
                "studio.chart.name",
            );
            ui.label("MIDI implementation chart (text file)");
            let file = TextEdit::singleline(&mut self.file)
                .hint_text("/path/to/chart.txt")
                .desired_width(ui.available_width());
            probe::identify(
                &ui.add(file).accessible_name("MIDI chart path"),
                "studio.chart.path",
            );
            if let Some(model) = model {
                ui.label(format!(
                    "Generate sends the file to {model}. Each excerpt is billed. \
                    Check the draft against the manual before use."
                ));
            } else {
                ui.label("Generation requires a live Producer with a configured provider key.");
            }
            ui.horizontal(|ui| {
                let ready =
                    model.is_some() && !self.name.trim().is_empty() && !self.file.trim().is_empty();
                let generate = ui
                    .add_enabled_ui(ready, |ui| {
                        let button = kit::button(ui, "studio.chart.generate", "Generate (billed)");
                        kit::clicked_on(&button, (self.name.clone(), self.file.clone()))
                    })
                    .inner;
                if kit::button(ui, "studio.chart.cancel", "Cancel").clicked() {
                    self.open = false;
                }
                generate
            })
            .inner
        });
        if dialog.should_close() || dialog.inner {
            self.open = false;
        }
        if dialog.inner
            && let Some(model) = model
        {
            let model = model.to_owned();
            let name = self.name.trim().to_owned();
            let file = std::path::PathBuf::from(self.file.trim());
            match Builder::new().name("MIDI chart".into()).spawn(move || {
                crate::agent::device_profile::generate(&model, &name, &file)?;
                Ok(crate::agent::sounds::slug(&name))
            }) {
                Ok(job) => self.worker = Some(job),
                Err(why) => return Some(Err(why.to_string())),
            }
        }
        None
    }
}

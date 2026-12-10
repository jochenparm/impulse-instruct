//! Offline master and stem export from the timeline.
use std::collections::BTreeSet;

use egui::{DragValue, Ui};

use crate::api::EngineApi;
use crate::command::Session;
use crate::engine::bounce::{self, Order, Status};
use crate::engine::supervisor::ListenPoint;

pub(super) struct Export {
    name: String,
    from: u64,
    to: Option<u64>,
    rate: Option<u32>,
    tail: f32,
    stems: BTreeSet<ListenPoint>,
    error: Option<String>,
}

impl Default for Export {
    fn default() -> Self {
        Self {
            name: "bounce".into(),
            from: 0,
            to: None,
            rate: None,
            tail: bounce::TAIL,
            stems: BTreeSet::new(),
            error: None,
        }
    }
}

impl Export {
    pub fn show(&mut self, ui: &mut Ui, session: &Session, engine: &EngineApi) {
        ui.collapsing("Export audio", |ui| {
            let project = &session.project;
            let end = bounce::arranged_end(project);
            ui.horizontal_wrapped(|ui| {
                ui.label("Export name");
                ui.text_edit_singleline(&mut self.name);
                ui.label("Sample rate");
                ui.add(
                    DragValue::new(self.rate.get_or_insert_with(|| engine.bounce_rate()))
                        .range(bounce::RATES)
                        .suffix(" Hz"),
                );
                ui.label("Tail");
                ui.add(
                    DragValue::new(&mut self.tail)
                        .speed(0.1)
                        .range(0.0..=bounce::MAX_TAIL)
                        .suffix(" s"),
                );
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("From tick");
                ui.add(DragValue::new(&mut self.from));
                let mut through_end = self.to.is_none();
                if ui
                    .checkbox(&mut through_end, "Through arrangement end")
                    .changed()
                {
                    self.to =
                        (!through_end).then(|| end.unwrap_or(u64::from(project.tempo.bar_ticks())));
                }
                if let Some(to) = &mut self.to {
                    ui.label("To tick");
                    ui.add(DragValue::new(to));
                } else if let Some(end) = end {
                    ui.label(format!("Tick {end}"));
                }
            });
            let slots = || {
                project
                    .tracks
                    .iter()
                    .map(|t| (ListenPoint::Track(t.id), t.name.as_str()))
                    .chain(
                        project
                            .buses
                            .iter()
                            .map(|b| (ListenPoint::Bus(b.id), b.name.as_str())),
                    )
            };
            self.stems
                .retain(|point| slots().any(|(slot, _)| slot == *point));
            ui.menu_button(format!("Stems ({})", self.stems.len()), |ui| {
                for (slot, name) in slots() {
                    let mut enabled = self.stems.contains(&slot);
                    let kind = if matches!(slot, ListenPoint::Track(_)) {
                        "Track"
                    } else {
                        "Bus"
                    };
                    if ui
                        .push_id(slot, |ui| {
                            ui.checkbox(&mut enabled, format!("{kind} · {name}"))
                        })
                        .inner
                        .changed()
                    {
                        if enabled {
                            self.stems.insert(slot);
                        } else {
                            self.stems.remove(&slot);
                        }
                    }
                }
            });
            let status = engine.bouncer.status();
            if ui
                .add_enabled(
                    !matches!(status, Status::Running { .. }),
                    egui::Button::new("Export WAV"),
                )
                .clicked()
            {
                let order = Order {
                    name: self.name.clone(),
                    from: self.from,
                    to: self.to,
                    tail: self.tail,
                    sample_rate: self.rate.unwrap_or_else(|| engine.bounce_rate()),
                    stems: self.stems.iter().copied().collect(),
                };
                self.error = engine.start_bounce(session.clone(), order).err();
            }
            if let Some(error) = &self.error {
                ui.label(error);
            }
            match status {
                Status::Idle => {}
                Status::Running { progress, .. } => {
                    ui.add(egui::ProgressBar::new(progress).show_percentage());
                }
                Status::Done {
                    folder,
                    files,
                    seconds,
                    ..
                } => {
                    ui.label(format!(
                        "Exported {} WAV files ({seconds:.2} s)",
                        files.len()
                    ));
                    ui.label(folder.display().to_string());
                }
                Status::Failed { error, .. } => {
                    ui.label(error);
                }
            }
        });
    }
}

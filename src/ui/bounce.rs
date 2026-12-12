//! Offline master and stem export from the timeline.
use std::collections::BTreeSet;

use egui::{DragValue, Ui};

use super::probe::identify;
use crate::api::EngineApi;
use crate::command::Session;
use crate::engine::bounce::{self, Order, Status};
use crate::engine::supervisor::ListenPoint;

pub(super) struct Export {
    reveal: bool,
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
            reveal: false,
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
    pub fn reveal(&mut self) {
        self.reveal = true;
    }

    pub fn show(&mut self, ui: &mut Ui, session: &Session, engine: &EngineApi) {
        let header = egui::CollapsingHeader::new("Export audio").open(self.reveal.then_some(true));
        let panel = header.show(ui, |ui| {
            let project = &session.project;
            let end = bounce::arranged_end(project);
            ui.horizontal_wrapped(|ui| {
                ui.label("Export name");
                identify(
                    &ui.text_edit_singleline(&mut self.name)
                        .accessible_name("Export name"),
                    "bounce.name",
                );
                ui.label("Sample rate");
                let rate = ui.add(
                    DragValue::new(self.rate.get_or_insert_with(|| engine.bounce_rate()))
                        .range(bounce::RATES)
                        .suffix(" Hz"),
                );
                identify(&rate.accessible_name("Sample rate"), "bounce.rate");
                ui.label("Tail");
                let tail = ui.add(
                    DragValue::new(&mut self.tail)
                        .speed(0.1)
                        .range(0.0..=bounce::MAX_TAIL)
                        .suffix(" s"),
                );
                identify(&tail.accessible_name("Tail"), "bounce.tail");
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("From tick");
                identify(
                    &ui.add(DragValue::new(&mut self.from))
                        .accessible_name("From tick"),
                    "bounce.range.from",
                );
                let mut through_end = self.to.is_none();
                let through = ui.checkbox(&mut through_end, "Through arrangement end");
                identify(&through, "bounce.range");
                if through.changed() {
                    self.to =
                        (!through_end).then(|| end.unwrap_or(u64::from(project.tempo.bar_ticks())));
                }
                if let Some(to) = &mut self.to {
                    ui.label("To tick");
                    identify(
                        &ui.add(DragValue::new(to)).accessible_name("To tick"),
                        "bounce.range.to",
                    );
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
            let stems = ui.menu_button(format!("Stems ({})", self.stems.len()), |ui| {
                for (slot, name) in slots() {
                    let mut enabled = self.stems.contains(&slot);
                    let kind = if matches!(slot, ListenPoint::Track(_)) {
                        "Track"
                    } else {
                        "Bus"
                    };
                    if ui
                        .push_id(slot, |ui| {
                            let checkbox = ui.checkbox(&mut enabled, format!("{kind} · {name}"));
                            let id = match slot {
                                ListenPoint::Track(t) => format!("bounce.track.{}", t.0),
                                ListenPoint::Bus(b) => format!("bounce.bus.{}", b.0),
                                ListenPoint::Master => "bounce.master".into(),
                            };
                            identify(&checkbox, &id);
                            checkbox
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
            identify(&stems.response, "bounce.stems");
            let status = engine.bouncer.status();
            let start = ui.add_enabled(
                !matches!(status, Status::Running { .. }),
                egui::Button::new("Export WAV"),
            );
            identify(&start, "bounce.start");
            if start.clicked() {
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
                    let result = ui.label(format!(
                        "Exported {} WAV files ({seconds:.2} s)",
                        files.len()
                    ));
                    identify(&result, "bounce.result");
                    ui.label(folder.display().to_string());
                }
                Status::Failed { error, .. } => {
                    ui.label(error);
                }
            }
        });
        if self.reveal && panel.fully_open() {
            self.reveal = false;
        }
        identify(&panel.header_response, "bounce");
    }
}

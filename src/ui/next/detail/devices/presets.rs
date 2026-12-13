//! Ask the running plugin for its factory presets only when its menu opens.
use super::{identify, kit, tokens};
use crate::{
    engine::supervisor::{PluginTarget, Preset, StripInfo, Supervisor},
    library::Job,
    model::mixer::InsertInstance,
};
use egui::{Button, Popup, RichText, ScrollArea, Ui};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Presets {
    menu: Option<(PluginTarget, Job<Arc<[Preset]>>)>,
    loading: Option<Job>,
}

impl Presets {
    pub fn finished(&mut self) -> Option<Result<(), String>> {
        let result = self.loading.as_ref()?.outcome()?;
        self.loading = None;
        Some(result)
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        name: &str,
        supervisor: &Supervisor,
        device: &StripInfo,
        epoch: u64,
        instance: &InsertInstance,
    ) {
        let Some(target) = PluginTarget::displayed(device, epoch, instance.clone()) else {
            return;
        };
        let button = ui.add_enabled(
            self.loading.is_none(),
            Button::new((
                RichText::new("Presets").small().color(tokens::TEXT_MUTED),
                kit::icon::Icon::Collapse
                    .text()
                    .size(tokens::CAPTION)
                    .color(tokens::TEXT_MUTED),
            ))
            .small()
            .frame(false),
        );
        identify(&button, &format!("{name}.presets"), "Device presets");
        let popup = Popup::menu(&button);
        let clicked = kit::clicked_on(&button, target.clone());
        if button.clicked() && !clicked {
            return;
        }
        if clicked && !popup.is_open() {
            let sup = supervisor.clone();
            let shown = target.clone();
            self.menu = Some((
                target.clone(),
                Job::spawn("list presets", move || sup.presets_at(shown).map(Arc::from)),
            ));
        }
        popup.show(|ui| {
            let Some((_, job)) = self.menu.as_ref().filter(|(shown, _)| shown == &target) else {
                ui.close();
                return;
            };
            match job.outcome() {
                None => {
                    ui.spinner();
                }
                Some(Err(why)) => {
                    ui.colored_label(ui.visuals().error_fg_color, why);
                }
                Some(Ok(list)) if list.is_empty() => {
                    ui.weak("No factory presets");
                }
                Some(Ok(list)) => {
                    ui.set_width(tokens::DEVICE_CARD_WIDTH);
                    ScrollArea::vertical()
                        .max_height(ui.ctx().content_rect().height() * 0.4)
                        .show_rows(ui, tokens::BUTTON_HEIGHT, list.len(), |ui, rows| {
                            for row in rows {
                                let preset = &list[row];
                                let label = match &preset.category {
                                    Some(category) => format!("{} · {category}", preset.name),
                                    None => preset.name.clone(),
                                };
                                let button = ui.add_sized(
                                    [ui.available_width(), tokens::BUTTON_HEIGHT],
                                    Button::new(&label).truncate(),
                                );
                                identify(&button, &format!("{name}.preset.{row}"), &label);
                                if kit::clicked_on(&button, (target.clone(), preset.id.clone())) {
                                    let sup = supervisor.clone();
                                    let id = preset.id.clone();
                                    self.loading = Some(Job::spawn("load preset", move || {
                                        sup.load_preset_at(target, id)
                                    }));
                                    ui.close();
                                    break;
                                }
                            }
                        });
                }
            }
        });
    }
}

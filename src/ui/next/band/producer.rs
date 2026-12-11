//! Voice and project brief on the Producer's card.

use crate::{
    agent,
    command::{BRIEF_MAX, Command},
    conductor, config,
    llm::backend::session_spent_usd,
    ui::{
        next::{kit, tokens},
        probe,
        producer::spend_line,
    },
};

#[derive(Default)]
pub(super) struct Settings {
    open: bool,
    voice: Option<String>,
    brief: Option<String>,
}

pub(super) fn show(
    ui: &mut egui::Ui,
    handle: &conductor::Handle,
    agent: &agent::Handle,
    view: &conductor::View,
    settings: &mut Settings,
) {
    let (chosen, model) = agent.status(|s| (s.voice.clone(), s.model.clone()));
    let voices = &config::get().tts_voices;
    if let Some(voice) = &chosen {
        settings.voice = Some(voice.clone());
    }
    let mut on = chosen.is_some();
    ui.horizontal_wrapped(|ui| {
        ui.label("Speaks its replies");
        if ui
            .add_enabled_ui(!voices.is_empty() || on, |ui| {
                kit::toggle(ui, "band.producer.speaks", "Speaks its replies", &mut on)
            })
            .inner
            .changed()
        {
            let voice = settings.voice.as_ref().or_else(|| voices.first());
            agent.set_voice(if on { voice.map(String::as_str) } else { None });
        }
        let details = kit::pill(ui, "band.producer.settings", "Settings", settings.open);
        if details.clicked() {
            settings.open = !settings.open;
        }
    });
    if !settings.open {
        return;
    }
    let pick = egui::ComboBox::from_id_salt("band.producer.voice")
        .selected_text(
            chosen
                .as_deref()
                .or(settings.voice.as_deref())
                .or_else(|| voices.first().map(String::as_str))
                .unwrap_or("No voices"),
        )
        .show_ui(ui, |ui| {
            for voice in voices {
                let row = ui.selectable_label(
                    settings.voice.as_ref().or(voices.first()) == Some(voice),
                    voice,
                );
                probe::identify(&row, &format!("band.producer.voice.{voice}"));
                if row.clicked() {
                    settings.voice = Some(voice.clone());
                    if on {
                        agent.set_voice(Some(voice));
                    }
                    ui.close();
                }
            }
        })
        .response
        .accessible_name("Voice");
    probe::identify(&pick, "band.producer.voice");
    ui.horizontal_wrapped(|ui| {
        if !model.is_empty() {
            probe::identify(&ui.small(&model), "band.producer.model");
        }
        let spent = spend_line(session_spent_usd(), config::get().budget_usd);
        probe::identify(&ui.small(format!("Spent {spent}")), "band.producer.spend");
    });
    ui.label(egui::RichText::new("Project brief").color(tokens::TEXT_MUTED));
    if let Some(draft) = &mut settings.brief {
        let field = ui.add(
            egui::TextEdit::multiline(draft)
                .char_limit(BRIEF_MAX)
                .desired_rows(2)
                .desired_width(f32::INFINITY),
        );
        probe::identify(
            &field.accessible_name("Project brief"),
            "band.producer.brief",
        );
        ui.horizontal(|ui| {
            if kit::button(ui, "band.producer.brief.save", "Apply").clicked() {
                if let Some(text) = settings.brief.take()
                    && text.trim() != view.session.project.brief
                {
                    handle.user("Edit the brief", Command::SetBrief { text });
                }
            } else if kit::button(ui, "band.producer.brief.cancel", "Cancel").clicked() {
                settings.brief = None;
            }
        });
    } else {
        let saved = &view.session.project.brief;
        if !saved.is_empty() {
            probe::identify(&ui.label(saved), "band.producer.brief");
        }
        if kit::button(ui, "band.producer.brief.edit", "Edit brief").clicked() {
            settings.brief = Some(saved.clone());
        }
    }
}

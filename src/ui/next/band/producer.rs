//! Voice and project brief on the Producer's card.

use crate::{
    agent,
    command::{At, Author, BRIEF_MAX, Command, Refusal, Transaction},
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
    brief: Option<BriefDraft>,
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
    let compact = super::compact_cards(ui);
    ui.horizontal(|ui| {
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
        let details = if compact {
            kit::icon_button(
                ui,
                "band.producer.settings",
                "Settings",
                kit::icon::Icon::Settings,
                settings.open,
            )
        } else {
            kit::pill(ui, "band.producer.settings", "Settings", settings.open)
        };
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
    let saved = &view.session.project.brief;
    if let Some(draft) = &mut settings.brief {
        if draft.refresh(saved) || draft.editor(ui, saved, handle, view.epoch()) {
            settings.brief = None;
        }
    } else {
        if !saved.is_empty() {
            probe::identify(&ui.label(saved), "band.producer.brief");
        }
        if kit::button(ui, "band.producer.brief.edit", "Edit brief").clicked() {
            settings.brief = Some(BriefDraft::new(saved));
        }
    }
}

struct BriefDraft {
    original: String,
    text: String,
    pending: Option<crossbeam_channel::Receiver<Result<conductor::Done, Refusal>>>,
    error: Option<String>,
}

impl BriefDraft {
    fn new(saved: &str) -> Self {
        Self {
            original: saved.to_owned(),
            text: saved.to_owned(),
            pending: None,
            error: None,
        }
    }

    /// Keep a clean draft current. Only close an edited draft when the conductor confirms it.
    fn refresh(&mut self, saved: &str) -> bool {
        if let Some(reply) = &self.pending {
            match reply.try_recv() {
                Ok(Ok(_)) => return true,
                Ok(Err(err)) => self.error = Some(err.to_string()),
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    self.error = Some("The conductor closed before confirming the brief.".into());
                }
                Err(crossbeam_channel::TryRecvError::Empty) => return false,
            }
            self.pending = None;
        }
        if self.original != saved && self.text == self.original {
            *self = Self::new(saved);
        }
        false
    }

    fn keep(&mut self, saved: &str) {
        self.original = saved.to_owned();
        self.error = None;
    }

    fn apply(&mut self, handle: &conductor::Handle, epoch: u64) {
        self.error = None;
        let expected = self.original.clone();
        let tx = Transaction {
            author: Author::User,
            label: "Edit the brief".into(),
            at: At::Now,
            cmds: vec![Command::SetBrief {
                text: self.text.clone(),
            }],
        };
        self.pending = Some(handle.submit_checked(
            epoch,
            tx,
            "The project brief changed before the edit was applied.",
            move |project| project.brief == expected,
        ));
    }

    fn editor(
        &mut self,
        ui: &mut egui::Ui,
        saved: &str,
        handle: &conductor::Handle,
        epoch: u64,
    ) -> bool {
        ui.add_enabled_ui(self.pending.is_none(), |ui| {
            let field = ui.add(
                egui::TextEdit::multiline(&mut self.text)
                    .char_limit(BRIEF_MAX)
                    .desired_rows(2)
                    .desired_width(f32::INFINITY),
            );
            probe::identify(
                &field.accessible_name("Project brief"),
                "band.producer.brief",
            );
            if let Some(error) = &self.error {
                probe::identify(
                    &ui.colored_label(tokens::METER_HOT, error),
                    "band.producer.brief.error",
                );
            }
            let conflict = saved != self.original && self.text.trim() != saved;
            if conflict {
                let message = if saved.is_empty() {
                    "The saved brief was cleared.".to_owned()
                } else {
                    format!("The saved brief changed to: {saved}")
                };
                probe::identify(&ui.label(message), "band.producer.brief.conflict");
                ui.horizontal_wrapped(|ui| {
                    let reload = kit::button(ui, "band.producer.brief.reload", "Use saved brief");
                    if kit::clicked_on(&reload, (epoch, saved.to_owned())) {
                        *self = Self::new(saved);
                    }
                    let keep = kit::button(ui, "band.producer.brief.keep", "Keep my draft");
                    if kit::clicked_on(&keep, (epoch, saved.to_owned())) {
                        self.keep(saved);
                    }
                });
            }
            ui.horizontal_wrapped(|ui| {
                let apply = ui
                    .add_enabled_ui(!conflict, |ui| {
                        kit::button(ui, "band.producer.brief.save", "Apply")
                    })
                    .inner;
                if apply.clicked() {
                    if self.text.trim() == saved {
                        return true;
                    }
                    self.apply(handle, epoch);
                }
                kit::button(ui, "band.producer.brief.cancel", "Cancel").clicked()
            })
            .inner
        })
        .inner
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_conflict_choice_only_acknowledges_the_version_shown_on_press() {
        use crate::ui::next::screen_tests::{Screen, press, release};
        let (handle, _ports, _worker) = conductor::spawn(Default::default(), Box::new(|_| true));
        let write = |saved: &str| {
            handle
                .submit(Transaction {
                    author: Author::Api,
                    label: "External edit".into(),
                    at: At::Now,
                    cmds: vec![Command::SetBrief { text: saved.into() }],
                })
                .recv()
                .unwrap()
                .unwrap();
        };
        for choice in ["band.producer.brief.keep", "band.producer.brief.reload"] {
            let screen = Screen::new(egui::vec2(440.0, 330.0));
            let mut draft = BriefDraft::new("Version A");
            draft.text = "My draft".into();
            let draw = |draft: &mut BriefDraft, events| {
                let view = handle.view();
                let saved = &view.session.project.brief;
                screen.frame(events, |ui| {
                    draft.refresh(saved);
                    draft.editor(ui, saved, &handle, view.epoch());
                })
            };
            write("Version B");
            let at = draw(&mut draft, vec![])[choice].rect.center();
            draw(&mut draft, press(at));
            write("Version C");
            draw(&mut draft, release(at));
            let frame = draw(&mut draft, vec![]);
            assert!(frame.contains_key("band.producer.brief.conflict"));
            assert_eq!(draft.text, "My draft");
            let apply = frame["band.producer.brief.save"].rect.center();
            draw(&mut draft, press(apply));
            draw(&mut draft, release(apply));
            assert!(draft.pending.is_none());
            assert_eq!(handle.view().session.project.brief, "Version C");
            // A new click on the visible version still resolves the conflict.
            draw(&mut draft, press(at));
            draw(&mut draft, release(at));
            assert_eq!(draft.original, "Version C");
            assert_eq!(
                draft.text,
                if choice.ends_with("keep") {
                    "My draft"
                } else {
                    "Version C"
                }
            );
        }
    }

    #[test]
    fn brief_follows_external_edits_until_touched_and_keeps_rejected_text() {
        let (handle, _ports, _) = conductor::spawn(Default::default(), Box::new(|_| true));
        let wait = Duration::from_secs(2);
        let write = |saved: &str| {
            handle
                .submit(Transaction {
                    author: Author::Api,
                    label: "External edit".into(),
                    at: At::Now,
                    cmds: vec![Command::SetBrief { text: saved.into() }],
                })
                .recv_timeout(wait)
                .unwrap()
                .unwrap();
        };
        let outcome = |draft: &BriefDraft| {
            let mut select = crossbeam_channel::Select::new();
            select.recv(draft.pending.as_ref().unwrap());
            select
                .ready_timeout(wait)
                .expect("conductor processed the brief");
        };
        let mut draft = BriefDraft::new("");
        write("More bass");
        assert!(!draft.refresh(&handle.view().session.project.brief));
        assert_eq!(draft.text, "More bass");
        draft.text = "More bass and brass".into();

        // Another writer wins after our frame but before the checked transaction.
        write("Keep it sparse");
        let external = handle.view();
        draft.apply(&handle, external.epoch());
        outcome(&draft);
        assert!(!draft.refresh(&handle.view().session.project.brief));
        assert!(
            draft
                .error
                .as_ref()
                .is_some_and(|s| s.contains("brief changed"))
        );
        assert_eq!(draft.original, "More bass");
        assert_eq!(draft.text, "More bass and brass");
        assert_eq!(handle.view().history_cursor, external.history_cursor);
        assert_eq!(handle.view().session.project.brief, "Keep it sparse");

        draft.keep("Keep it sparse");
        draft.apply(&handle, external.epoch());
        outcome(&draft);
        assert!(draft.refresh(&handle.view().session.project.brief));
        assert_eq!(handle.view().session.project.brief, "More bass and brass");
    }
}

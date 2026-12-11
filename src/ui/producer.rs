//! The Producer's panel: the conversation, a line to ask on, and what the
//! session has spent so far.

use std::collections::BTreeSet;
use std::time::Duration;

use crossbeam_channel::Receiver;
use egui::{Key, RichText, ScrollArea, TextEdit, Ui};

use crate::agent::{self, Who, jam};
use crate::audio::capture::{self, Capture};
use crate::command::{At, Author, Command, Refusal, Transaction};
use crate::conductor;
use crate::config;
use crate::llm::backend::session_spent_usd;
use crate::model::TrackId;
use crate::ui::{theme, widgets};

/// How often the panel looks for the Producer's answer while it works.
const WORKING_POLL: Duration = Duration::from_millis(200);
/// How tall the conversation may grow before it scrolls.
const TALK_HEIGHT: f32 = 220.0;

pub struct ProducerPanel {
    agent: agent::Handle,
    input: String,
    /// The brief as it stands in the text field.
    brief: String,
    talk: Talk,
    hire: Hire,
    /// The stop of the last request asked here.
    asked: Option<agent::Cancel>,
}

/// One push-to-talk gesture, shared by both windows.
#[derive(Default)]
pub(super) struct Talk {
    take: Option<Capture>,
    held: bool,
    pub(super) error: String,
}

/// Whether a clip handed over became a request (and which), else why not.
pub(super) type Heard = Receiver<Result<agent::Asked, String>>;

/// The window's hiring form. It needs no model: the band lives in the project.
#[derive(Default)]
struct Hire {
    name: String,
    style: String,
    tracks: BTreeSet<TrackId>,
    /// The hire or dismissal on its way to the conductor.
    sent: Option<Receiver<Result<conductor::Done, Refusal>>>,
    error: String,
}

impl ProducerPanel {
    pub fn new(agent: agent::Handle) -> Self {
        Self {
            agent,
            input: String::new(),
            brief: String::new(),
            talk: Talk::default(),
            hire: Hire::default(),
            asked: None,
        }
    }

    pub(super) fn reset_project(&mut self, brief: &str) {
        self.input.clear();
        self.brief = brief.to_owned();
        // Dropping a held take closes the microphone. A fresh press starts the next take.
        self.talk.take = None;
        self.talk.error.clear();
        self.hire = Hire::default();
    }
}

/// What the session has spent, and its limit if it has one.
pub fn spend_line(spent_usd: f64, budget_usd: f64) -> String {
    if budget_usd > 0.0 {
        format!("${spent_usd:.3} of ${budget_usd:.2}")
    } else {
        format!("${spent_usd:.3}")
    }
}

pub fn show(ui: &mut Ui, panel: &mut ProducerPanel, conductor: &conductor::Handle) {
    widgets::section_header(ui, "PRODUCER");
    let (busy, model) = panel.agent.status(|s| (s.busy, s.model.clone()));
    let spend = spend_line(session_spent_usd(), config::get().budget_usd);
    let state = match (busy, model.is_empty()) {
        (true, _) => format!("{model} is working ... {spend}"),
        (false, true) => spend,
        (false, false) => format!("{model}, {spend}"),
    };
    ui.label(RichText::new(state).small().color(theme::ASH));

    ScrollArea::vertical()
        .id_salt("producer-talk")
        .max_height(TALK_HEIGHT)
        .auto_shrink([false, true])
        .stick_to_bottom(true)
        .show(ui, |ui| {
            panel.agent.status(|status| {
                if status.lines.is_empty() {
                    ui.label(
                        RichText::new("Ask for a beat, a sound or a change.").color(theme::ASH),
                    );
                }
                for line in &status.lines {
                    let text = match line.who {
                        Who::You => RichText::new(format!("> {}", line.text)).color(theme::SMOKE),
                        Who::Producer => RichText::new(&line.text).color(theme::HAZE),
                        Who::Player => RichText::new(&line.text).color(theme::FOG),
                        Who::Note => RichText::new(&line.text).small().color(theme::ASH),
                    };
                    ui.label(text);
                }
            });
        });

    ui.horizontal(|ui| {
        let action = if busy { "Cancel" } else { "Send" };
        let field = ui.add(
            TextEdit::singleline(&mut panel.input)
                .hint_text("Ask the Producer")
                .desired_width(ui.available_width() - 64.0),
        );
        let entered = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let clicked = ui.button(action).clicked();
        if busy && clicked {
            panel.asked.iter().for_each(agent::Cancel::cancel);
        } else if !busy && (entered || clicked) && !panel.input.trim().is_empty() {
            panel.asked = Some(panel.agent.prompt(&panel.input));
            panel.input.clear();
            field.request_focus();
        }
    });
    band(ui, panel, conductor);
    voice(ui, panel);
    brief(ui, panel, conductor);
    ui.add_space(8.0);
    if busy || panel.agent.status(|s| s.jam) {
        ui.ctx().request_repaint_after(WORKING_POLL);
    }
}

/// The project's brief: saved as one undo step when the field is left.
fn brief(ui: &mut Ui, panel: &mut ProducerPanel, conductor: &conductor::Handle) {
    let saved = conductor.view().session.project.brief.clone();
    let field = ui.add(
        TextEdit::multiline(&mut panel.brief)
            .hint_text("Brief: genre, references, do and don't. Every agent reads it.")
            .desired_rows(2)
            .desired_width(f32::INFINITY),
    );
    if field.lost_focus() && panel.brief.trim() != saved {
        let text = panel.brief.clone();
        conductor.user("Edit the brief", Command::SetBrief { text });
    } else if !field.has_focus() && panel.brief != saved {
        panel.brief = saved;
    }
}

/// The Producer's voice, and the key to talk to it.  The microphone is open
/// only while the button or F9 is held.
fn voice(ui: &mut Ui, panel: &mut ProducerPanel) {
    let (chosen, hearing) = panel.agent.status(|s| (s.voice.clone(), s.hearing));
    let mut level = None;
    ui.horizontal(|ui| {
        let mut pick = chosen.clone();
        let shown = pick
            .as_deref()
            .map_or("Voice off".to_string(), |v| format!("Voice: {v}"));
        egui::ComboBox::from_id_salt("producer-voice")
            .selected_text(shown)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut pick, None, "Voice off");
                for voice in &config::get().tts_voices {
                    ui.selectable_value(&mut pick, Some(voice.clone()), voice);
                }
            });
        if pick != chosen {
            panel.agent.set_voice(pick.as_deref());
        }
        level = panel.talk.button(ui, &panel.agent);
    });
    let state = match (level, hearing) {
        (Some(level), _) => format!("Listening {}", "|".repeat((level * 20.0).ceil() as usize)),
        (None, true) => "Making words of it ...".to_string(),
        (None, false) => panel.talk.error.clone(),
    };
    if !state.is_empty() {
        ui.label(RichText::new(state).small().color(theme::ASH));
    }
    if level.is_some() || hearing {
        ui.ctx().request_repaint_after(WORKING_POLL);
    }
}

impl Talk {
    pub(super) fn button(&mut self, ui: &mut Ui, agent: &agent::Handle) -> Option<f32> {
        self.press(ui, agent, egui::Button::new("Hold to talk (F9)"))
            .0
    }

    /// The same gesture behind another face: the level while it listens,
    /// and the clip once it is handed over.
    pub(super) fn press(
        &mut self,
        ui: &mut Ui,
        agent: &agent::Handle,
        button: egui::Button<'_>,
    ) -> (Option<f32>, Option<Heard>) {
        let (mut level, mut heard) = (None, None);
        let talk = ui.add(button);
        super::probe::identify(&talk, "ask.talk");
        let held = ui.is_enabled()
            && (talk.is_pointer_button_down_on() || ui.input(|i| i.key_down(Key::F9)));
        match (held, self.take.take()) {
            // Pressed: open the microphone, once.
            (true, None) if !self.held => match capture::start(None) {
                Ok(take) => {
                    self.take = Some(take);
                    self.error.clear();
                }
                Err(why) => self.error = format!("No microphone: {why}"),
            },
            (true, Some(take)) => {
                level = Some(take.level());
                self.take = Some(take);
            }
            // Released: close it and hand over what was said.
            (false, Some(take)) => heard = Some(agent.hear(take.stop())),
            _ => {}
        }
        self.held = held;
        (level, heard)
    }

    pub(super) fn error(&self) -> &str {
        &self.error
    }
}

/// The band line, the jam switch and its heat, and hiring and dismissing
/// players by hand.
fn band(ui: &mut Ui, panel: &mut ProducerPanel, conductor: &conductor::Handle) {
    let (jam, heat, section) = panel.agent.status(|s| (s.jam, s.heat, s.section.clone()));
    ui.horizontal(|ui| {
        let mut on = jam;
        if widgets::button_emboss(ui, "JAM", &mut on) {
            panel.agent.jam(on);
        }
        let mut percent = (heat * 100.0).round();
        let slider = egui::Slider::new(&mut percent, 0.0..=100.0)
            .suffix("%")
            .text("heat");
        if ui.add(slider).changed() {
            panel.agent.set_heat(percent / 100.0);
        }
    });
    let view = conductor.view();
    let project = &view.session.project;
    let players = jam::band(project);
    let hire = &mut panel.hire;
    if let Some(sent) = &hire.sent
        && let Ok(outcome) = sent.try_recv()
    {
        match outcome {
            Ok(_) => {
                hire.name.clear();
                hire.style.clear();
                hire.tracks.clear();
                hire.error.clear();
            }
            Err(why) => hire.error = why.to_string(),
        }
        hire.sent = None;
    }
    if players.is_empty() {
        ui.label(
            RichText::new("No players: hire one here or ask the Producer.")
                .small()
                .color(theme::ASH),
        );
    }
    for player in &players {
        ui.horizontal(|ui| {
            let tracks: Vec<&str> = project
                .tracks
                .iter()
                .filter(|t| t.owner.as_deref() == Some(player.as_str()))
                .map(|t| t.name.as_str())
                .collect();
            if ui
                .add_enabled(hire.sent.is_none(), egui::Button::new("Dismiss").small())
                .on_hover_text("The player gives its tracks back and its style is forgotten.")
                .clicked()
                && let Some(mut tx) = jam::release(project, player)
            {
                tx.author = Author::User;
                tx.label = format!("Dismiss {player}");
                hire.sent = Some(conductor.submit(tx));
            }
            ui.label(
                RichText::new(format!("{player}: {}", tracks.join(", ")))
                    .small()
                    .color(theme::FOG),
            );
        });
    }
    if jam {
        ui.label(RichText::new(section).small().color(theme::ASH));
    }
    egui::CollapsingHeader::new("Hire a player")
        .id_salt("hire-player")
        .show(ui, |ui| {
            ui.add(
                TextEdit::singleline(&mut hire.name)
                    .hint_text("Name")
                    .desired_width(f32::INFINITY),
            );
            for track in &project.tracks {
                let mut give = hire.tracks.contains(&track.id);
                // A player's track is given away by dismissing that player first.
                let (label, free) = match &track.owner {
                    Some(owner) => (format!("{} ({owner}'s)", track.name), false),
                    None => (track.name.clone(), true),
                };
                if ui
                    .add_enabled(free, egui::Checkbox::new(&mut give, label))
                    .changed()
                {
                    if give {
                        hire.tracks.insert(track.id);
                    } else {
                        hire.tracks.remove(&track.id);
                    }
                }
            }
            hire.tracks
                .retain(|id| project.track(*id).is_some_and(|t| t.owner.is_none()));
            ui.add(
                TextEdit::singleline(&mut hire.style)
                    .hint_text("How the player plays (optional)")
                    .desired_width(f32::INFINITY),
            );
            let tracks: Vec<TrackId> = hire.tracks.iter().copied().collect();
            let style = Some(hire.style.trim().to_string()).filter(|s| !s.is_empty());
            let checked = jam::hire(project, &hire.name, &tracks, style);
            let button = ui.add_enabled(
                checked.is_ok() && hire.sent.is_none(),
                egui::Button::new("Hire"),
            );
            match checked {
                Ok(cmds) if button.clicked() => {
                    hire.sent = Some(conductor.submit(Transaction {
                        author: Author::User,
                        label: format!("Hire {}", hire.name.trim()),
                        at: At::Now,
                        cmds,
                    }));
                }
                Err(why) if !hire.name.trim().is_empty() || !hire.tracks.is_empty() => {
                    ui.label(RichText::new(why).small().color(theme::ASH));
                }
                _ => {}
            }
        });
    if !hire.error.is_empty() {
        ui.label(RichText::new(&hire.error).small().color(theme::CHALK));
    }
    if hire.sent.is_some() {
        ui.ctx().request_repaint_after(WORKING_POLL);
    }
}

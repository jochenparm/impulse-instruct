use std::sync::Arc;

use egui::{ComboBox, RichText, Sense, Stroke, Ui, pos2, vec2};

use super::{
    Browser, Render,
    catalog::{Group, Item},
};
use crate::{
    agent::sounds::{Sound, Sounds},
    api::engine::EngineApi,
    command::{At, Author, Command, Transaction},
    conductor::{Handle, View},
    library::{self, Job},
    llm::styles::StyleCatalog,
    model::{Project, StripRef, Track, TrackId},
    ui::{
        next::{Selection, kit, kit::icon::Icon, tokens},
        probe,
        projects::{Action, Projects},
    },
};

pub(super) struct Details<'a> {
    pub engine: &'a EngineApi,
    pub handle: &'a Handle,
    pub selection: &'a mut Selection,
    pub projects: &'a mut Projects,
    pub view: &'a Arc<View>,
}

impl Details<'_> {
    pub(super) fn show(&mut self, ui: &mut Ui, browser: &mut Browser, open_midi: impl FnOnce()) {
        let catalog = browser.catalog.clone();
        let item = catalog.items.iter().find(|row| {
            browser
                .selected
                .as_ref()
                .is_some_and(|(g, k)| row.group == *g && row.key == *k)
        });
        let project = &self.view.session.project;
        if let Some(item) = item {
            ui.label(RichText::new(&item.name).strong());
            if !item.description.is_empty() {
                ui.weak(&item.description);
            }
            if !item.tags.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for tag in &item.tags {
                        egui::Frame::new()
                            .fill(tokens::CONTROL)
                            .corner_radius(tokens::RADIUS_PILL)
                            .inner_margin(egui::Margin::symmetric(
                                tokens::SPACE_SM as i8,
                                tokens::HAIRLINE as i8,
                            ))
                            .show(ui, |ui| {
                                ui.small(tag);
                            });
                    }
                });
            }
            match item.group {
                Group::Files if item.key == "midi" => {
                    if kit::button(ui, "browser.file.open", "Open in Timeline").clicked() {
                        open_midi();
                    }
                    return;
                }
                Group::Projects | Group::Files => {
                    self.file(ui, item);
                    return;
                }
                Group::Sounds | Group::Presets => self.audition(ui, browser, item),
                Group::Styles => {
                    if let Some(style) = StyleCatalog::get().find_by_id(&item.key) {
                        ui.label(&style.brief);
                    }
                }
                _ => {}
            }
        }
        let track = target(ui, project, self.selection);
        let busy = browser.operation.is_some() || browser.loading.is_some();
        let Some(track) = track else {
            if kit::button(ui, "browser.track.add", "Add track").clicked() {
                self.command(
                    browser,
                    "Add track".into(),
                    Command::AddTrack {
                        name: "Track".into(),
                        role: None,
                    },
                );
            }
            return;
        };
        if let Some(item) = item {
            match item.group {
                Group::Sounds | Group::Presets => {
                    let label = format!("Load on {}", track.name);
                    if ui
                        .add_enabled_ui(!busy && self.engine.supervisor.is_some(), |ui| {
                            kit::button(ui, "browser.load", &label)
                        })
                        .inner
                        .clicked()
                    {
                        select_loaded_track(self.selection, track.id);
                        browser.message = format!("Loading {}…", item.name);
                        browser.loading = Some(library::load(
                            self.handle,
                            self.engine.supervisor.as_ref(),
                            &self.engine.data_dir,
                            self.view.epoch(),
                            track.id,
                            &item.key,
                        ));
                    }
                }
                Group::Instruments | Group::Effects => {
                    let label = format!(
                        "{} on {}",
                        if item.group == Group::Effects {
                            "Insert"
                        } else {
                            "Load"
                        },
                        track.name
                    );
                    if ui
                        .add_enabled_ui(!busy, |ui| kit::button(ui, "browser.load", &label))
                        .inner
                        .clicked()
                    {
                        select_loaded_track(self.selection, track.id);
                        let command = if item.group == Group::Effects {
                            Command::AddInsert {
                                strip: StripRef::Track { track: track.id },
                                plugin: item.key.clone(),
                                at: None,
                            }
                        } else {
                            Command::SetInstrument {
                                track: track.id,
                                plugin: Some(item.key.clone()),
                            }
                        };
                        self.command(browser, format!("{} on {}", item.name, track.name), command);
                    }
                }
                Group::Styles => {
                    if let Some(player) = &track.owner {
                        let label = format!("Set style for {player}");
                        if ui
                            .add_enabled_ui(!busy, |ui| {
                                kit::button(ui, "browser.style.apply", &label)
                            })
                            .inner
                            .clicked()
                        {
                            self.command(
                                browser,
                                label,
                                Command::SetStyle {
                                    player: player.clone(),
                                    style: Some(item.key.clone()),
                                },
                            );
                        }
                    } else {
                        ui.weak("Choose a player’s track to assign this style.");
                    }
                }
                _ => {}
            }
        }
        if let Some(instrument) = &track.instrument {
            if kit::pill(ui, "browser.save.form", "Keep sound…", browser.save).clicked() {
                browser.save = !browser.save;
            }
            if browser.save {
                for (id, name, value) in [
                    ("browser.save.name", "Sound name", &mut browser.name),
                    (
                        "browser.save.tags",
                        "Tags, separated by commas",
                        &mut browser.tags,
                    ),
                ] {
                    let response = ui
                        .add(
                            egui::TextEdit::singleline(value)
                                .id_salt(id)
                                .hint_text(name)
                                .desired_width(ui.available_width()),
                        )
                        .accessible_name(name);
                    probe::identify(&response, id);
                }
                if ui
                    .add_enabled_ui(
                        !busy
                            && !browser.name.trim().is_empty()
                            && self.engine.supervisor.is_some(),
                        |ui| kit::button(ui, "browser.save", "Keep sound"),
                    )
                    .inner
                    .clicked()
                {
                    let sound = Sound {
                        name: browser.name.trim().into(),
                        plugin: instrument.plugin.clone(),
                        role: format!("{:?}", track.role).to_lowercase(),
                        author: "you".into(),
                        tags: browser
                            .tags
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .collect(),
                    };
                    self.save(browser, track.id, sound);
                }
            }
        }
    }

    fn command(&self, browser: &mut Browser, label: String, cmd: Command) {
        let reply = self.handle.submit(Transaction {
            at: At::Now,
            author: Author::User,
            label: label.clone(),
            cmds: vec![cmd],
        });
        browser.operation = Some(Job::spawn("apply library choice", move || {
            reply
                .recv()
                .map_err(|why| why.to_string())?
                .map_err(|why| why.to_string())?;
            Ok(label)
        }));
    }

    fn save(&self, browser: &mut Browser, track: TrackId, sound: Sound) {
        let Some(supervisor) = self.engine.supervisor.clone() else {
            return;
        };
        let (handle, home, epoch) = (
            self.handle.clone(),
            self.engine.data_dir.clone(),
            self.view.epoch(),
        );
        browser.operation = Some(Job::spawn("keep sound", move || {
            if handle.view().epoch() != epoch {
                return Err("The project changed".into());
            }
            let bytes = supervisor.state_for(track, &sound.plugin)?;
            if handle.view().epoch() != epoch {
                return Err("The project changed".into());
            }
            Sounds::at(&home).save(&sound, &bytes)?;
            Ok(format!("Kept {}", sound.name))
        }));
    }

    fn audition(&self, ui: &mut Ui, browser: &mut Browser, item: &Item) {
        if !browser.waveform.is_empty() {
            let (rect, response) = ui.allocate_exact_size(
                vec2(ui.available_width(), tokens::ROW_HEIGHT),
                Sense::hover(),
            );
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Image, response.enabled(), "Preview waveform")
            });
            let response = response.accessible_name("Preview waveform");
            probe::identify(&response, "browser.waveform");
            let width = rect.width() / browser.waveform.len() as f32;
            let peak = browser
                .waveform
                .iter()
                .copied()
                .fold(f32::EPSILON, f32::max);
            let ink = target_track(&self.view.session.project, *self.selection)
                .and_then(|track| tokens::TRACKS.get(usize::from(track.color)))
                .map_or(tokens::TEXT_MUTED, |(_, ink)| *ink);
            for (i, sample) in browser.waveform.iter().enumerate() {
                let x = rect.left() + width * (i as f32 + 0.5);
                let half = sample / peak * rect.height() / 2.0;
                ui.painter().line_segment(
                    [
                        pos2(x, rect.center().y - half),
                        pos2(x, rect.center().y + half),
                    ],
                    Stroke::new(tokens::STROKE_WIDTH, ink),
                );
            }
        }
        let preparing = matches!(browser.rendering, Render::Preparing(_));
        let stopping = matches!(browser.rendering, Render::Discarding(_));
        let playing = preparing || browser.playing_until.is_some();
        let rate = self.engine.audio.info().map(|info| info.sample_rate);
        let enabled = !stopping && (playing || (rate.is_some() && self.engine.previews.is_some()));
        let label = if playing { "Stop preview" } else { "Preview" };
        let icon = if playing { Icon::Stop } else { Icon::Play };
        ui.horizontal(|ui| {
            let button = ui
                .add_enabled_ui(enabled, |ui| {
                    kit::icon_button(ui, "browser.preview", label, icon, playing)
                })
                .inner;
            if button.clicked() {
                if playing {
                    browser.stop(self.engine);
                } else if let Some(rate) = rate {
                    browser.message.clear();
                    browser.rendering.start(|| {
                        library::preview(
                            &self.engine.registry,
                            &self.engine.helper,
                            &self.engine.data_dir,
                            &item.key,
                            rate,
                        )
                    });
                }
            }
            ui.label(if stopping {
                "Waiting for previous preview…"
            } else if preparing {
                "Preparing preview…"
            } else {
                label
            });
        });
    }

    fn file(&mut self, ui: &mut Ui, item: &Item) {
        let Some(projects) = self
            .engine
            .projects
            .as_ref()
            .map(|p| p.in_epoch(self.view.epoch()))
        else {
            return;
        };
        let (label, action) = match item.group {
            Group::Projects => ("Open project", Action::Open(item.key.clone())),
            Group::Files if item.key == "import" => ("Choose file…", Action::PickImport),
            Group::Files => ("Export copy…", Action::PickExport),
            _ => return,
        };
        if ui
            .add_enabled_ui(self.projects.ready(&projects), |ui| {
                kit::button(ui, "browser.file.open", label)
            })
            .inner
            .clicked()
        {
            self.projects.request(ui.ctx(), &projects, action);
        }
    }
}

fn select_loaded_track(selection: &mut Selection, target: TrackId) {
    if !matches!(selection, Selection::Clip(track, _) if *track == target) {
        *selection = Selection::Track(target);
    }
}

fn target_track(project: &Project, selection: Selection) -> Option<&Track> {
    let selected = match selection {
        Selection::Track(id) | Selection::Clip(id, _) => project.track(id),
        Selection::None => None,
    };
    selected
        .or_else(|| project.tracks.first())
        .map(AsRef::as_ref)
}

fn target<'a>(ui: &mut Ui, project: &'a Project, selection: &mut Selection) -> Option<&'a Track> {
    let current = target_track(project, *selection)?;
    let choice = ComboBox::from_id_salt("browser.target")
        .selected_text(&current.name)
        .width(ui.available_width())
        .show_ui(ui, |ui| {
            for track in &project.tracks {
                let id = format!("browser.target.{}", track.id.0);
                if kit::track_chip(
                    ui,
                    &id,
                    &track.name,
                    tokens::TRACKS[usize::from(track.color)].1,
                    current.id == track.id,
                )
                .clicked()
                {
                    *selection = Selection::Track(track.id);
                }
            }
        });
    probe::identify(
        &choice.response.accessible_name("Destination track"),
        "browser.target",
    );
    target_track(project, *selection)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ClipId;

    #[test]
    fn a_browser_choice_from_the_old_frame_cannot_load_onto_a_reused_track_id() {
        use crate::{command::Session, conductor};
        use std::time::Duration;

        let wait = Duration::from_secs(2);
        let (handle, _clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
        handle
            .submit(Transaction {
                at: At::Now,
                author: Author::User,
                label: "Track".into(),
                cmds: vec![Command::AddTrack {
                    name: "Keys".into(),
                    role: None,
                }],
            })
            .recv_timeout(wait)
            .unwrap()
            .unwrap();
        let drawn = handle.view();
        let frame = handle.in_epoch(drawn.epoch());
        let track = drawn.session.project.tracks[0].id;
        handle
            .open(drawn.session.clone(), vec![], Author::User, "Other song")
            .recv_timeout(wait)
            .unwrap();
        let replacement = handle.view();
        assert_ne!(replacement.epoch(), drawn.epoch());
        let mut browser = Browser::default();
        // Even if newer data reaches the inspector, the drawn frame owns the edit.
        Details {
            engine: &Default::default(),
            handle: &frame,
            projects: &mut Default::default(),
            selection: &mut Selection::Track(track),
            view: &replacement,
        }
        .command(
            &mut browser,
            "Load synth".into(),
            Command::SetInstrument {
                track,
                plugin: Some("example".into()),
            },
        );
        let err = browser.operation.unwrap().wait(wait).unwrap().unwrap_err();
        assert!(err.contains(conductor::REPLACED), "{err}");
        assert!(
            handle
                .view()
                .session
                .project
                .track(track)
                .unwrap()
                .instrument
                .is_none()
        );
    }

    #[test]
    fn loading_selects_the_destination_and_preserves_its_open_clip() {
        let target = TrackId(2);
        let mut selection = Selection::None;
        select_loaded_track(&mut selection, target);
        assert_eq!(selection, Selection::Track(target));
        selection = Selection::Clip(target, ClipId(3));
        select_loaded_track(&mut selection, target);
        assert_eq!(selection, Selection::Clip(target, ClipId(3)));
        select_loaded_track(&mut selection, TrackId(7));
        assert_eq!(selection, Selection::Track(TrackId(7)));
    }
}

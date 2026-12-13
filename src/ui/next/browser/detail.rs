use std::sync::Arc;

use egui::{ComboBox, RichText, Sense, Stroke, Ui, pos2, vec2};

use super::{
    Browser, Render,
    catalog::{Group, Item},
};
use crate::{
    api::engine::EngineApi,
    command::{At, Author, Command, Transaction},
    conductor::{Handle, View},
    library::{Destination, Job},
    llm::styles::StyleCatalog,
    model::{Project, StripRef, Track, TrackId},
    ui::{
        next::{Selection, kit, kit::icon::Icon, selection::EditSelection, tokens},
        probe,
        projects::{Action, Projects},
    },
};

pub(super) struct Details<'a> {
    pub engine: &'a EngineApi,
    pub handle: &'a Handle,
    pub selection: &'a mut EditSelection,
    pub projects: &'a mut Projects,
    pub view: &'a Arc<View>,
}

impl Details<'_> {
    pub(super) fn show(&mut self, ui: &mut Ui, browser: &mut Browser, keep_open: bool) {
        let catalog = browser.catalog.clone();
        let item = catalog.items.iter().find(|row| {
            browser
                .selected
                .as_ref()
                .is_some_and(|(g, k)| row.group == *g && row.key == *k)
        });
        let project = &self.view.session.project;
        if let Some(item) = item {
            ui.horizontal_wrapped(|ui| {
                let name = ui.label(RichText::new(&item.name).strong());
                probe::identify(&name, "browser.inspector.name");
                if !item.format.is_empty() {
                    kit::format_badge(ui, "browser.inspector.format", &item.format);
                }
            });
            if !item.description.is_empty() {
                probe::identify(&ui.weak(&item.description), "browser.inspector.description");
            }
            if matches!(item.group, Group::Sounds | Group::Presets)
                && browser.selected == browser.preview_key
            {
                self.waveform(ui, browser);
            }
            if !item.tags.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for (i, tag) in item.tags.iter().enumerate() {
                        let padding = vec2(tokens::SPACE_SM, tokens::SPACE_XS) * 2.0;
                        let text = egui::WidgetText::from(RichText::new(tag).small()).into_galley(
                            ui,
                            Some(egui::TextWrapMode::Truncate),
                            (ui.max_rect().width() - padding.x).max(0.0),
                            egui::TextStyle::Small,
                        );
                        let (rect, response) =
                            ui.allocate_exact_size(text.size() + padding, Sense::hover());
                        ui.painter()
                            .rect_filled(rect, tokens::RADIUS_PILL, tokens::CONTROL);
                        ui.painter()
                            .galley(rect.center() - text.size() * 0.5, text, tokens::TEXT);
                        response.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Label, response.enabled(), tag)
                        });
                        probe::identify(&response, &format!("browser.inspector.tag.{i}"));
                    }
                });
            }
            match item.group {
                Group::Files if item.key == "midi" => {
                    ui.spacing_mut().text_edit_width = ui.available_width();
                    browser.files.show(ui, self.handle, self.view);
                    return;
                }
                Group::Files if item.key == "audio" => {
                    ui.spacing_mut().text_edit_width = ui.available_width();
                    browser.export.show(ui, &self.view.session, self.engine);
                    return;
                }
                Group::Projects | Group::Files => {
                    self.file(ui, item);
                    return;
                }
                Group::Styles => {
                    if let Some(style) = StyleCatalog::get().find_by_id(&item.key) {
                        ui.collapsing("Style notes", |ui| ui.label(&style.brief));
                    }
                }
                _ => {}
            }
        }
        let track = ui
            .horizontal(|ui| {
                if let Some(instrument) = target_track(project, self.selection.focus)
                    .and_then(|track| track.instrument.as_ref())
                {
                    browser.keep_button(ui, self.view.epoch(), instrument);
                }
                target(ui, project, self.selection)
            })
            .inner;
        let busy = browser.operation.is_some() || browser.loading.is_some();
        let Some(track) = track else {
            browser.save = None;
            if let Some(item) = item.filter(|i| matches!(i.group, Group::Sounds | Group::Presets)) {
                self.audition(ui, browser, item);
            }
            let add = kit::icon_action(ui, "browser.track.add", "Add track", Icon::Add)
                .on_hover_text("Add track");
            if kit::clicked_on(&add, self.view.epoch()) {
                self.command(
                    browser,
                    None,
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
                    let load = ui
                        .horizontal_wrapped(|ui| {
                            self.audition(ui, browser, item);
                            ui.add_enabled_ui(!busy && self.engine.supervisor.is_some(), |ui| {
                                target_action(ui, "browser.load", &label)
                            })
                            .inner
                        })
                        .inner;
                    if self.load_clicked(&load, track, item) {
                        self.load(browser, track, item);
                    }
                }
                Group::Instruments | Group::Effects => {
                    let label = format!(
                        "{} on {}",
                        if item.group == Group::Instruments {
                            "Load"
                        } else {
                            "Insert"
                        },
                        track.name
                    );
                    let load = ui
                        .add_enabled_ui(!busy, |ui| target_action(ui, "browser.load", &label))
                        .inner;
                    if self.load_clicked(&load, track, item) {
                        self.load(browser, track, item);
                    }
                }
                Group::Styles => {
                    if let Some(player) = &track.owner {
                        let label = format!("Set style for {player}");
                        let apply = ui
                            .add_enabled_ui(!busy, |ui| {
                                target_action(ui, "browser.style.apply", &label)
                            })
                            .inner;
                        let choice = (
                            self.view.epoch(),
                            Destination::new(track),
                            player.clone(),
                            project.styles.get(player).cloned(),
                            item.key.clone(),
                        );
                        if kit::clicked_on(&apply, choice) {
                            self.command(
                                browser,
                                Some(track),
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
        if keep_open {
            browser.keep_form(ui, self, track, busy);
        }
    }

    pub(super) fn load(&mut self, browser: &mut Browser, track: &Track, item: &Item) {
        if browser.operation.is_some() || browser.loading.is_some() {
            return;
        }
        match item.group {
            Group::Sounds | Group::Presets if self.engine.supervisor.is_some() => {
                browser.message = format!("Loading {}…", item.name);
                browser.loading = Some(Destination::new(track).load(
                    self.handle,
                    self.engine.supervisor.as_ref(),
                    &self.engine.data_dir,
                    self.view.epoch(),
                    &item.key,
                ));
            }
            Group::Instruments | Group::Effects => {
                let command = if item.group == Group::Instruments {
                    Command::SetInstrument {
                        track: track.id,
                        plugin: Some(item.key.clone()),
                    }
                } else {
                    crate::ui::next::devices::add_effect(
                        StripRef::Track { track: track.id },
                        &item.key,
                        item.midi_effect,
                        None,
                    )
                    .expect("a track accepts MIDI and audio effects")
                };
                self.command(
                    browser,
                    Some(track),
                    format!("{} on {}", item.name, track.name),
                    command,
                );
            }
            _ => return,
        }
        select_loaded_track(self.selection, track.id);
        browser.remember(item);
    }

    fn load_clicked(&self, response: &egui::Response, track: &Track, item: &Item) -> bool {
        let target = (Destination::new(track), item.group, item.key.clone());
        kit::clicked_on(response, (self.view.epoch(), target))
    }

    fn command(&self, browser: &mut Browser, track: Option<&Track>, label: String, cmd: Command) {
        let style = match &cmd {
            Command::SetStyle { player, .. } => Some((
                player.clone(),
                self.view.session.project.styles.get(player).cloned(),
            )),
            _ => None,
        };
        let tx = Transaction {
            at: At::Now,
            author: Author::User,
            label: label.clone(),
            cmds: vec![cmd],
        };
        let reply = if let Some(track) = track {
            let target = Destination::new(track);
            let id = track.id;
            self.handle.submit_checked(
                self.view.epoch(),
                tx,
                "The destination track changed. Check its player and try again.",
                move |project| {
                    target.matches(project)
                        && style.as_ref().is_none_or(|(player, before)| {
                            project.track(id).and_then(|t| t.owner.as_ref()) == Some(player)
                                && project.styles.get(player) == before.as_ref()
                        })
                },
            )
        } else {
            self.handle.submit(tx)
        };
        browser.operation = Some(Job::spawn("apply library choice", move || {
            reply
                .recv()
                .map_err(|why| why.to_string())?
                .map_err(|why| why.to_string())?;
            Ok(label)
        }));
    }

    fn waveform(&self, ui: &mut Ui, browser: &Browser) {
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
            let ink = target_track(&self.view.session.project, self.selection.focus)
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
    }

    fn audition(&self, ui: &mut Ui, browser: &mut Browser, item: &Item) {
        let playing = browser.auditioning(item);
        let preparing = playing && matches!(browser.rendering, Render::Preparing(_));
        let stopping = matches!(browser.rendering, Render::Discarding(_));
        let rate = self
            .engine
            .audio
            .info()
            .filter(|_| self.engine.previews.is_some())
            .map(|info| info.sample_rate);
        let enabled = playing || (matches!(browser.rendering, Render::Idle) && rate.is_some());
        let label = if playing { "Stop preview" } else { "Preview" };
        let icon = if playing { Icon::Stop } else { Icon::Play };
        let button = ui
            .add_enabled_ui(enabled, |ui| {
                super::preview_button(ui, label, icon, playing)
            })
            .inner;
        if kit::clicked_on(
            &button,
            (self.view.epoch(), item.group, item.key.clone(), playing),
        ) {
            browser.audition(self.engine, item, None, rate);
        }
        if stopping {
            ui.weak("Waiting for previous preview…");
        } else if preparing {
            ui.weak("Preparing preview…");
        }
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
        let button = ui
            .add_enabled_ui(self.projects.ready(&projects), |ui| {
                kit::button(ui, "browser.file.open", label)
            })
            .inner;
        if kit::clicked_on(&button, (self.view.epoch(), item.group, item.key.clone())) {
            self.projects.request(ui.ctx(), &projects, action);
        }
    }
}

fn select_loaded_track(selection: &mut EditSelection, target: TrackId) {
    if selection.focused_track() != Some(target) {
        selection.track(target);
    }
}

/// Track and player names can be wider than the inspector.
fn target_action(ui: &mut Ui, id: &str, label: &str) -> egui::Response {
    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
    kit::button(ui, id, label).on_hover_text(label)
}

pub(super) fn target_track(project: &Project, selection: Selection) -> Option<&Track> {
    let selected = match selection {
        Selection::Track(id) | Selection::Clip(id, _) => project.track(id),
        Selection::None => None,
    };
    selected
        .or_else(|| project.tracks.first())
        .map(AsRef::as_ref)
}

fn target<'a>(
    ui: &mut Ui,
    project: &'a Project,
    selection: &mut EditSelection,
) -> Option<&'a Track> {
    let current = target_track(project, selection.focus)?;
    let choice = ComboBox::from_id_salt("browser.target")
        .selected_text(&current.name)
        .width(ui.available_width())
        .truncate()
        .show_ui(ui, |ui| {
            for track in &project.tracks {
                let id = format!("browser.target.{}", track.id.0);
                let chip = kit::track_chip(
                    ui,
                    &id,
                    &track.name,
                    tokens::TRACKS[usize::from(track.color)].1,
                    current.id == track.id,
                );
                if kit::clicked_on(&chip, Destination::new(track)) {
                    // Re-selecting this track still takes precedence over a pending drop.
                    selection.track(track.id);
                    ui.ctx().request_repaint();
                }
            }
        });
    probe::identify(
        &choice
            .response
            .on_hover_text(&current.name)
            .accessible_name("Destination track"),
        "browser.target",
    );
    // Keep this frame's actions with the destination and panel height already drawn.
    Some(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ClipId;

    #[test]
    fn a_browser_choice_from_the_old_frame_cannot_load_onto_a_reused_track_id() {
        refuse_replaced_track(true);
    }

    #[test]
    fn a_style_choice_cannot_overwrite_a_new_assignment_or_player_edit() {
        use crate::{command::Session, conductor};
        use std::time::Duration;

        let wait = Duration::from_secs(2);
        let (handle, _clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
        let apply = |cmds| {
            handle
                .submit(Transaction {
                    at: At::Now,
                    author: Author::User,
                    label: "Band".into(),
                    cmds,
                })
                .recv_timeout(wait)
                .unwrap()
                .unwrap();
        };
        let owner = |name: &str| Command::SetOwner {
            track: TrackId(0),
            owner: Some(name.into()),
        };
        let style = |name: &str| Command::SetStyle {
            player: "Nina".into(),
            style: Some(name.into()),
        };
        apply(vec![
            Command::AddTrack {
                name: "Bass".into(),
                role: None,
            },
            owner("Nina"),
        ]);
        for update in [style("other"), owner("Lena")] {
            let drawn = handle.view();
            apply(vec![update]);
            let before = handle.view();
            let mut browser = Browser::default();
            Details {
                engine: &Default::default(),
                handle: &handle,
                projects: &mut Default::default(),
                selection: &mut Default::default(),
                view: &drawn,
            }
            .command(
                &mut browser,
                Some(&drawn.session.project.tracks[0]),
                "Assign style".into(),
                style("acid_classic"),
            );
            let why = browser.operation.unwrap().wait(wait).unwrap().unwrap_err();
            assert!(why.contains("destination track changed"), "{why}");
            assert_eq!(handle.view().history_cursor, before.history_cursor);
            assert_eq!(handle.view().session.project.styles["Nina"], "other");
        }
    }

    #[test]
    fn an_insert_waiting_for_the_conductor_cannot_reach_a_recreated_track() {
        refuse_replaced_track(false);
    }

    fn refuse_replaced_track(reopen: bool) {
        use crate::{command::Session, conductor};
        use std::time::Duration;

        let wait = Duration::from_secs(2);
        let (handle, _clock, _) = conductor::spawn(Session::default(), Box::new(|_| true));
        let add = || {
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
        };
        add();
        let drawn = handle.view();
        let frame = handle.in_epoch(drawn.epoch());
        let track = drawn.session.project.tracks[0].id;
        let (cmd, why) = if reopen {
            handle
                .open(drawn.session.clone(), vec![], Author::User, "Other song")
                .recv_timeout(wait)
                .unwrap();
            (
                Command::SetInstrument {
                    track,
                    plugin: Some("example".into()),
                },
                conductor::REPLACED,
            )
        } else {
            assert!(handle.undo().recv_timeout(wait).unwrap().is_some());
            add();
            let insert = crate::ui::next::devices::add_effect(
                StripRef::Track { track },
                "example",
                true,
                None,
            )
            .unwrap();
            (insert, "destination track changed")
        };
        let replacement = handle.view();
        assert_eq!(replacement.epoch() != drawn.epoch(), reopen);
        assert_eq!(
            replacement.session.project.tracks,
            drawn.session.project.tracks
        );
        let mut browser = Browser::default();
        let mut selection = EditSelection::default();
        selection.track(track);
        // Even if newer data reaches the inspector, the drawn frame owns the edit.
        Details {
            engine: &Default::default(),
            handle: &frame,
            projects: &mut Default::default(),
            selection: &mut selection,
            view: if reopen { &replacement } else { &drawn },
        }
        .command(
            &mut browser,
            Some(&drawn.session.project.tracks[0]),
            "Load plugin".into(),
            cmd,
        );
        let err = browser.operation.unwrap().wait(wait).unwrap().unwrap_err();
        assert!(err.contains(why), "{err}");
        let after = handle.view();
        assert_eq!(after.history_cursor, replacement.history_cursor);
        assert_eq!(after.session.project.rev, replacement.session.project.rev);
        let current = after.session.project.track(track).unwrap();
        assert!(current.inserts.is_empty());
        assert!(current.instrument.is_none());
    }

    #[test]
    fn switching_destination_collapses_the_draft_and_its_space_together() {
        use crate::command::{Session, apply_tx};
        use crate::ui::next::screen_tests::{Screen, press, release, test_window};

        let add = |name: &str| Command::AddTrack {
            name: name.into(),
            role: None,
        };
        let setup = Transaction {
            at: At::Now,
            author: Author::User,
            label: "Tracks".into(),
            cmds: vec![
                add("Bass"),
                add("Lead"),
                Command::SetInstrument {
                    track: TrackId(0),
                    plugin: Some("example".into()),
                },
            ],
        };
        let session = apply_tx(Session::default(), &setup, 0).unwrap().session;
        let mut shell = test_window(session, egui::Context::default(), "keep-target");
        shell.workspace.browser.message = "Sound loaded".into();
        let view = shell.workspace.handle.view();
        let screen = Screen::new(vec2(380., 920.));
        let mut frame = |events| {
            screen.frame(events, |ui| {
                super::super::show(
                    ui,
                    &mut shell.workspace,
                    &mut shell.window,
                    &mut shell.projects,
                    &view,
                );
            })
        };
        let closed = frame(vec![]);
        let keep = closed["browser.save.form"].rect.center();
        frame(press(keep));
        frame(release(keep));
        let open = frame(vec![]);
        let target = open["browser.target"].rect.center();
        frame(press(target));
        frame(release(target));
        let lead = frame(vec![])["browser.target.1"].rect.center();
        frame(press(lead));
        let choosing = frame(release(lead));
        let changed = frame(vec![]);
        let panel = "browser.actions.viewport";
        assert!(open[panel].rect.top() < closed[panel].rect.top());
        assert_eq!(choosing[panel].rect.top(), open[panel].rect.top());
        assert!(choosing.contains_key("browser.save.name"));
        assert_eq!(changed[panel].rect.top(), closed[panel].rect.top());
        assert!(!changed.contains_key("browser.save.name"));
        assert_eq!(
            shell.workspace.selection.focus,
            Selection::Track(TrackId(1))
        );
    }

    #[test]
    fn choosing_the_current_destination_is_a_new_selection() {
        use crate::command::{Session, apply_tx};
        use crate::ui::next::screen_tests::{Screen, press, release};

        let add = Transaction {
            at: At::Now,
            author: Author::User,
            label: "Track".into(),
            cmds: vec![Command::AddTrack {
                name: "Bass".into(),
                role: None,
            }],
        };
        let project = apply_tx(Session::default(), &add, 0)
            .unwrap()
            .session
            .project;
        let screen = Screen::new(vec2(300., 200.));
        let mut selection = EditSelection::default();
        selection.track(TrackId(0));
        let issued = selection.clone();
        let frame = |events, current: &mut EditSelection| {
            screen.frame(events, |ui| {
                target(ui, &project, current);
            })
        };
        let open = frame(vec![], &mut selection)["browser.target"]
            .rect
            .center();
        frame(press(open), &mut selection);
        frame(release(open), &mut selection);
        let bass = frame(vec![], &mut selection)["browser.target.0"]
            .rect
            .center();
        assert!(selection.unchanged_since(&issued));
        frame(press(bass), &mut selection);
        frame(release(bass), &mut selection);
        assert_eq!(selection, issued);
        assert!(!selection.unchanged_since(&issued));
    }

    #[test]
    fn loading_selects_the_destination_and_preserves_its_open_clip() {
        let target = TrackId(2);
        let mut selection = EditSelection::default();
        select_loaded_track(&mut selection, target);
        assert_eq!(selection.focus, Selection::Track(target));
        selection.focus = Selection::Clip(target, ClipId(3));
        select_loaded_track(&mut selection, target);
        assert_eq!(selection.focus, Selection::Clip(target, ClipId(3)));
        select_loaded_track(&mut selection, TrackId(7));
        assert_eq!(selection.focus, Selection::Track(TrackId(7)));
    }
}

//! Directory browsing and file actions stay on the Library's workers.
mod directory;
mod rows;

use super::{Browser, EngineApi, Group, Icon, Job, WindowState, kit, probe, tokens as t};
use crate::{
    conductor::View,
    model::Clip,
    projects::media::{Destination, Imported, Prepared},
    ui::next::track_drop,
};
use directory::{Directory, Source};
use egui::{DragAndDrop, Rect, Stroke, Ui};
use std::{path::PathBuf, sync::Arc};

#[derive(Default)]
pub(super) struct Files {
    pub(super) open: bool,
    pub(super) requested: bool,
    path: String,
    editing_path: bool,
    folder: Option<Arc<Directory>>,
    listing: Option<Job<Arc<Directory>>>,
    locate: Option<Arc<Clip>>,
    job: Option<Job<Import>>,
    confirm: Option<Replacement>,
}

#[derive(Clone)]
struct Owner(Arc<Clip>);

impl PartialEq for Owner {
    fn eq(&self, other: &Self) -> bool {
        self.0.same_instance(&other.0) && self.0.audio == other.0.audio
    }
}

struct Drag {
    view: Arc<View>,
    file: Source,
}

#[derive(Clone)]
struct Replacement {
    epoch: u64,
    clip: Arc<Clip>,
    name: String,
    prepared: Prepared,
}

#[derive(Clone)]
enum Import {
    Done(Imported),
    Confirm(Replacement),
}

impl Browser {
    fn browse(&mut self, engine: &EngineApi, path: PathBuf) {
        self.stop(engine);
        self.message.clear();
        self.audio.path = path.to_string_lossy().into_owned();
        self.audio.editing_path = false;
        self.audio.folder = None;
        self.audio.listing = Some(Job::spawn("Read audio folder", move || {
            Directory::read(path).map(Arc::new)
        }));
    }

    fn open_audio(&mut self, engine: &EngineApi, locate: Option<Arc<Clip>>) {
        self.stop(engine);
        self.selected = None;
        self.message.clear();
        self.match_group = false;
        self.query.clear();
        self.group = Group::Files;
        self.audio.open = true;
        self.audio.requested = false;
        self.audio.locate = locate;
        if self.audio.path.is_empty() {
            self.browse(
                engine,
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from(".")),
            );
        }
    }

    pub(in crate::ui::next) fn locate_audio(
        &mut self,
        state: &mut WindowState,
        engine: &EngineApi,
        clip: &Arc<Clip>,
    ) {
        state.browser = true;
        self.open_audio(engine, Some(clip.clone()));
    }

    pub(in crate::ui::next) fn locate_button(
        &mut self,
        ui: &mut Ui,
        state: &mut WindowState,
        engine: &EngineApi,
        view: &View,
        clip: &Arc<Clip>,
    ) {
        if clip.audio.as_ref().is_some_and(|a| a.media.pcm().is_none()) {
            ui.colored_label(t::METER_HOT, "Missing audio");
            let locate = kit::button(ui, "audio.locate", "Locate");
            if kit::clicked_on(&locate, (view.epoch(), Owner(clip.clone()))) {
                self.locate_audio(state, engine, clip);
            }
        }
    }

    pub(super) fn poll_audio(&mut self) {
        let files = &mut self.audio;
        if let Some(result) = files.listing.as_ref().and_then(Job::outcome) {
            files.listing = None;
            match result {
                Ok(folder) => files.folder = Some(folder),
                Err(why) => self.message = why,
            }
        }
        if let Some(result) = files.job.as_ref().and_then(Job::outcome) {
            files.job = None;
            match result {
                Ok(Import::Done(added)) => {
                    self.message = added.message;
                    files.locate = None;
                }
                Ok(Import::Confirm(change)) => files.confirm = Some(change),
                Err(why) => self.message = why,
            }
        }
    }

    fn import(&mut self, engine: &EngineApi, epoch: u64, target: Destination, file: Source) {
        let Some(projects) = engine.projects.clone() else {
            return;
        };
        if self.audio.job.is_some() || self.audio.confirm.is_some() {
            return;
        }
        self.stop(engine);
        self.message.clear();
        self.audio.job = Some(Job::spawn("Import audio", move || {
            let name = file
                .path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let prepared = file.read(projects.sample_rate())?;
            if let Destination::Locate(clip) = &target
                && clip
                    .audio
                    .as_ref()
                    .is_some_and(|a| a.media != prepared.source)
            {
                return Ok(Import::Confirm(Replacement {
                    epoch,
                    clip: clip.clone(),
                    name,
                    prepared,
                }));
            }
            projects
                .import_audio(epoch, target, name, prepared, false)
                .map(Import::Done)
        }));
    }

    pub(in crate::ui::next) fn confirm_audio(&mut self, ui: &Ui, engine: &EngineApi) {
        let Some(change) = self.audio.confirm.as_ref() else {
            return;
        };
        let dialog = egui::Modal::new(egui::Id::unique(("audio-replace", change.epoch))).show(
            ui.ctx(),
            |ui| {
                ui.heading("Different recording");
                ui.label(format!(
                    "Replace the missing audio in “{}” with “{}”? You can undo this edit.",
                    change.clip.name, change.name
                ));
                ui.horizontal(|ui| {
                    if kit::button(ui, "audio.replace.cancel", "Cancel").clicked() {
                        ui.close();
                    }
                    let button = kit::button(ui, "audio.replace.confirm", "Replace sound");
                    kit::clicked_on(
                        &button,
                        (
                            change.epoch,
                            Owner(change.clip.clone()),
                            change.prepared.source.sha256.clone(),
                        ),
                    )
                })
                .inner
            },
        );
        if dialog.inner
            && let Some(projects) = engine.projects.clone()
            && let Some(change) = self.audio.confirm.take()
        {
            self.audio.job = Some(Job::spawn("Replace recording", move || {
                projects
                    .import_audio(
                        change.epoch,
                        Destination::Locate(change.clip),
                        change.name,
                        change.prepared,
                        true,
                    )
                    .map(Import::Done)
            }));
        } else if dialog.should_close() {
            self.audio.confirm = None;
        }
    }

    pub(in crate::ui::next) fn audio_drop(
        &mut self,
        ui: &Ui,
        rect: Rect,
        engine: &EngineApi,
        view: &View,
        target: impl FnOnce(f32) -> Destination,
    ) {
        let Some(drag) = DragAndDrop::payload::<Drag>(ui.ctx()) else {
            return;
        };
        let Some((pos, released)) = track_drop::pointer(ui) else {
            return;
        };
        if !rect.contains(pos) {
            return;
        }
        let destination = target(pos.x);
        let valid = drag.view.epoch() == view.epoch()
            && destination.matches(&drag.view.session.project)
            && destination.matches(&view.session.project);
        let color = if valid { t::TEXT } else { t::METER_HOT };
        let painter = ui.painter_at(rect);
        painter.rect_stroke(
            rect,
            t::RADIUS_SMALL,
            Stroke::new(t::HAIRLINE, color),
            egui::StrokeKind::Inside,
        );
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            drag.file
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy(),
            egui::FontId::proportional(t::BODY),
            color,
        );
        if released {
            DragAndDrop::clear_payload(ui.ctx());
            if valid {
                self.import(engine, view.epoch(), destination, drag.file.clone())
            } else {
                self.message = "Choose an empty audio slot or an audio lane.".into();
            }
        }
    }
}

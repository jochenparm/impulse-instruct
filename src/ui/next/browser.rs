//! The shared library on the left of the window.
mod audio;
mod catalog;
mod detail;
mod header;
mod keep;
mod preview;
mod rows;
mod usage;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use egui::{Button, ScrollArea, Ui};

use self::catalog::{Catalog, Group, Item};
use self::preview::Render;
use super::kit::icon::Icon;
use super::{
    Projects, Workspace, kit,
    state::{DragPayload, View, WindowState},
    tokens,
};
use crate::{
    api::engine::EngineApi,
    engine::{preview::Previews, registry},
    library::Job,
    ui::{bounce::Export, midi_file::Files, probe},
};

pub(super) struct Browser {
    audio: audio::Files,
    files: Files,
    export: Export,
    usage: usage::Usage,
    query: String,
    group: Group,
    match_group: bool,
    focus_search: bool,
    order: header::Sort,
    recent: Vec<(Group, String)>,
    row_click: Option<rows::Click>,
    selected: Option<(Group, String)>,
    catalog: Arc<Catalog>,
    reading: Option<Job<Arc<Catalog>>>,
    next_read: Option<Instant>,
    operation: Option<Job<String>>,
    loading: Option<Job>,
    rendering: Render,
    preview_key: Option<(Group, String)>,
    waveform: Vec<f32>,
    // A queued Play remains ours to stop after the estimated end shown in the UI.
    preview_deadline: Option<Instant>,
    preview_duration: Duration,
    message: String,
    save: Option<keep::SoundDraft>,
}

impl Default for Browser {
    fn default() -> Self {
        Self {
            audio: audio::Files::default(),
            files: Files::default(),
            export: Export::default(),
            usage: Default::default(),
            query: String::new(),
            group: Group::Instruments,
            match_group: false,
            focus_search: false,
            order: header::Sort::default(),
            recent: Vec::new(),
            row_click: None,
            selected: None,
            catalog: Default::default(),
            reading: None,
            next_read: None,
            operation: None,
            rendering: Render::Idle,
            preview_key: None,
            loading: None,
            waveform: Vec::new(),
            preview_deadline: None,
            preview_duration: Duration::ZERO,
            message: String::new(),
            save: None,
        }
    }
}

impl Browser {
    pub(super) fn reset(&mut self, engine: &EngineApi) {
        self.stop(engine);
        *self = Self {
            rendering: std::mem::take(&mut self.rendering),
            ..Self::default()
        };
    }

    fn stop(&mut self, engine: &EngineApi) {
        self.preview_key = None;
        self.rendering.cancel();
        if self.preview_deadline.take().is_some()
            && let Some(sink) = &engine.previews
            && let Err(why) = sink.stop()
        {
            self.message = why;
        }
    }

    /// Keep a completed load, preview or rescan moving even if the panel was folded.
    pub(super) fn poll(&mut self, engine: &EngineApi) {
        self.poll_audio();
        if let Some(done) = self.reading.as_ref().and_then(Job::outcome) {
            match done {
                Ok(catalog) => self.catalog = catalog,
                Err(why) => self.message = why,
            }
            self.reading = None;
        }
        if let Some(done) = self.operation.as_ref().and_then(Job::outcome) {
            self.message = done.unwrap_or_else(|why| why);
            self.operation = None;
            self.next_read = None;
        }
        if let Some(done) = self.loading.as_ref().and_then(Job::outcome) {
            self.message = done
                .map(|()| "Sound loaded".to_owned())
                .unwrap_or_else(|why| why);
            self.loading = None;
        }
        self.poll_preview(engine.previews.as_ref(), || {
            engine.audio.info().map(|info| info.sample_rate)
        });
    }

    fn poll_preview(&mut self, sink: Option<&Previews>, rate: impl FnOnce() -> Option<u32>) {
        if let Some(done) = self.rendering.take_ready() {
            let queued = done.and_then(|preview| {
                let rate = rate().ok_or("Audio is off")?;
                if preview.sample_rate != rate {
                    return Err("The output rate changed. Preview the sound again.".into());
                }
                let length = Duration::from_secs_f64(preview.frames.len() as f64 / f64::from(rate));
                sink.ok_or("Audio is off")?.play_shared(preview.frames)?;
                self.waveform = preview.waveform;
                self.preview_duration = length;
                self.preview_deadline = Some(Instant::now() + length);
                Ok(())
            });
            if let Err(why) = queued {
                self.message = why;
            }
        }
    }

    fn preview_playing(&self) -> bool {
        self.preview_deadline
            .is_some_and(|end| end > Instant::now())
    }

    fn read_if_due(&mut self, engine: &EngineApi) {
        if self.reading.is_some() || self.next_read.is_some_and(|due| due > Instant::now()) {
            return;
        }
        let previous = self.next_read.map(|_| self.catalog.clone());
        let engine = engine.clone();
        self.reading = Some(Job::spawn("read library", move || {
            Ok(catalog::read(&engine, previous.as_ref()))
        }));
        self.next_read = Some(Instant::now() + Duration::from_secs(3));
    }

    pub(super) fn open_files(&mut self, midi: bool, engine: &EngineApi) {
        self.audio.open = false;
        self.audio.requested = false;
        self.group = Group::Files;
        self.query.clear();
        self.match_group = false;
        let key = if midi { "midi" } else { "audio" };
        if !midi {
            self.export.reveal();
        }
        self.select((Group::Files, key.into()), engine);
    }

    fn select(&mut self, item: (Group, String), engine: &EngineApi) {
        self.stop(engine);
        self.waveform.clear();
        self.message.clear();
        if item.0 == Group::Files && item.1 == "midi" {
            self.files.reveal();
        }
        self.selected = Some(item);
    }
}

fn preview_button(ui: &mut Ui, label: &str, icon: Icon, playing: bool) -> egui::Response {
    let button = Button::new((icon.text(), label))
        .selected(playing)
        .corner_radius(tokens::RADIUS_PILL)
        .min_size(egui::Vec2::Y * tokens::BUTTON_HEIGHT);
    let response = ui.add(button).accessible_name(label);
    probe::identify(&response, "browser.preview");
    response
}

pub(super) fn show(
    ui: &mut Ui,
    workspace: &mut Workspace,
    state: &mut WindowState,
    projects: &mut Projects,
    view: &Arc<crate::conductor::View>,
) {
    let Workspace {
        handle,
        engine,
        selection,
        browser,
        studio,
        ..
    } = workspace;
    browser.read_if_due(engine);
    browser.search(ui);
    let catalog = browser.catalog.clone();
    let lower = browser.query.to_lowercase();
    let words: Vec<_> = lower.split_whitespace().collect();
    if !browser.audio.open {
        browser.choose_group(&catalog, &words);
    }
    browser.tabs(ui);
    if browser.audio_files(ui, engine, view) {
        return;
    }
    let items = browser.results(&catalog, &words);
    browser.heading(ui, items.len(), state, studio, engine);

    let project = &view.session.project;
    browser.usage.refresh(project);
    // Double-clicks have no destination chooser. Only the current selection
    // may receive a plugin from the list.
    let target = selection
        .focused_track()
        .and_then(|id| project.track(id))
        .map(AsRef::as_ref);
    // Keep controls under the pointer when the engine publishes a change (for
    // example, a just-created track gains its destination and Load buttons).
    // Only opening an editor deliberately gives the inspector more height.
    let available = (ui.available_height() - ui.spacing().item_spacing.y).max(0.0);
    let keep_open = browser.keep_open(detail::target_track(project, selection.focus));
    let editor = keep_open || matches!(browser.selected, Some((Group::Files, _)));
    let inspector = browser.selected.is_some()
        || editor
        || !browser.message.is_empty()
        || catalog.error.is_some();
    let reserved = if !inspector {
        0.0
    } else if editor {
        available * 0.6
    } else {
        (tokens::DETAIL_HEIGHT + tokens::ROW_HEIGHT).min(available * 0.5)
    };
    let picked = browser.rows(
        ui,
        (available - reserved).max(tokens::ROW_HEIGHT),
        &items,
        engine,
        view.epoch(),
        target,
    );
    let mut details = detail::Details {
        engine,
        handle,
        selection,
        projects,
        view,
    };
    if inspector {
        let actions = ScrollArea::vertical()
            .id_salt("browser.actions")
            .max_height(ui.available_height())
            .show(ui, |ui| {
                super::style::inner_card().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    details.show(ui, browser, keep_open);
                    if !browser.message.is_empty() {
                        ui.label(&browser.message);
                    }
                    if let Some(why) = &browser.catalog.error {
                        ui.label(why);
                    }
                });
            });
        let viewport = ui.interact(
            actions.inner_rect.intersect(ui.clip_rect()),
            actions.id.with("viewport"),
            egui::Sense::hover(),
        );
        viewport.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::ScrollView, true, "Library actions")
        });
        probe::identify(&viewport, "browser.actions.viewport");
    }
    if let Some(pick) = picked {
        // The new inspector and the space it occupies must appear together.
        let item = pick.item;
        browser.select((item.group, item.key.clone()), engine);
        if pick.load {
            if let Some(track) = target {
                details.load(browser, track, item);
            } else {
                browser.message = if project.tracks.is_empty() {
                    "Add a track to load this sound."
                } else {
                    "Select a track to load this sound."
                }
                .into();
            }
        }
        ui.ctx().request_repaint();
    }
}

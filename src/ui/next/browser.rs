//! The shared library on the left of the window.
mod catalog;
mod detail;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use egui::{Align2, Button, FontId, Key, ScrollArea, Sense, Stroke, TextEdit, Ui, pos2, vec2};

use self::catalog::{Catalog, Group, Item};
use super::kit::icon::Icon;
use super::{
    Projects, Workspace,
    state::{DragPayload, View, WindowState},
    tokens,
};
use crate::{
    api::engine::EngineApi,
    engine::registry,
    library::{Job, Preview},
    ui::probe,
};

pub(super) struct Browser {
    query: String,
    expanded: [bool; 7],
    search_expanded: [bool; 7],
    selected: Option<(Group, String)>,
    catalog: Arc<Catalog>,
    reading: Option<Job<Arc<Catalog>>>,
    next_read: Option<Instant>,
    operation: Option<Job<String>>,
    loading: Option<Job>,
    rendering: Option<Job<Preview>>,
    midi: crate::ui::midi_file::Files,
    waveform: Vec<f32>,
    playing_until: Option<Instant>,
    message: String,
    save: bool,
    name: String,
    tags: String,
}

impl Default for Browser {
    fn default() -> Self {
        Self {
            query: String::new(),
            expanded: [true, false, true, false, false, false, false],
            search_expanded: [true; 7],
            selected: None,
            catalog: Default::default(),
            reading: None,
            next_read: None,
            operation: None,
            rendering: None,
            loading: None,
            midi: Default::default(),
            waveform: Vec::new(),
            playing_until: None,
            message: String::new(),
            save: false,
            name: String::new(),
            tags: String::new(),
        }
    }
}

impl Browser {
    pub(super) fn reset(&mut self, engine: &EngineApi) {
        self.stop(engine);
        *self = Self::default();
    }

    fn stop(&mut self, engine: &EngineApi) {
        self.rendering = None;
        if self.playing_until.take().is_some()
            && let Some(sink) = &engine.previews
            && let Err(why) = sink.stop()
        {
            self.message = why;
        }
    }

    /// Keep a completed load, preview or rescan moving even if the panel was folded.
    pub(super) fn poll(&mut self, engine: &EngineApi) {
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
        if let Some(done) = self.rendering.as_ref().and_then(Job::outcome) {
            self.rendering = None;
            let queued = done.and_then(|preview| {
                let info = engine.audio.info().ok_or("Audio is off")?;
                if preview.sample_rate != info.sample_rate {
                    return Err("The output rate changed. Preview the sound again.".into());
                }
                let length = Duration::from_secs_f64(
                    preview.frames.len() as f64 / f64::from(info.sample_rate),
                );
                engine
                    .previews
                    .as_ref()
                    .ok_or("Audio is off")?
                    .play(preview.frames.to_vec())?;
                self.waveform = preview.waveform;
                self.playing_until = Some(Instant::now() + length);
                Ok(())
            });
            if let Err(why) = queued {
                self.message = why;
            }
        }
        if self.playing_until.is_some_and(|end| end <= Instant::now()) {
            self.playing_until = None;
        }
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

    fn select(&mut self, item: &Item, engine: &EngineApi) {
        self.stop(engine);
        self.waveform.clear();
        self.message.clear();
        self.selected = Some((item.group, item.key.clone()));
    }

    fn rows(
        &mut self,
        ui: &mut Ui,
        engine: &EngineApi,
        height: f32,
        project: &crate::model::Project,
    ) {
        let catalog = self.catalog.clone();
        let lower = self.query.to_lowercase();
        let words: Vec<_> = lower.split_whitespace().collect();
        let mut rows = Vec::new();
        for group in Group::ALL {
            let matching = catalog
                .items
                .iter()
                .filter(|item| item.group == group && item.matches(&words));
            let count = matching.clone().count();
            if count == 0 && !words.is_empty() {
                continue;
            }
            let expanded = if words.is_empty() {
                self.expanded[group as usize]
            } else {
                self.search_expanded[group as usize]
            };
            rows.push(Row::Section(group, count, expanded));
            if expanded {
                rows.extend(matching.map(Row::Item));
            }
        }
        ScrollArea::vertical()
            .id_salt("browser.library")
            .max_height(height)
            .auto_shrink([false, false])
            .show_rows(ui, tokens::ROW_HEIGHT, rows.len(), |ui, range| {
                for row in &rows[range] {
                    match row {
                        Row::Section(group, count, expanded) => {
                            let name = group.name();
                            let id = format!("browser.group.{}", name.to_ascii_lowercase());
                            let response = list_button(
                                ui,
                                &id,
                                name,
                                "",
                                &count.to_string(),
                                RowStyle::Group(*group, *expanded),
                            );
                            response.ctx.accesskit_node_builder(response.id, |node| {
                                node.set_expanded(*expanded)
                            });
                            if response.clicked() {
                                if words.is_empty() {
                                    self.expanded[*group as usize] = !*expanded;
                                } else {
                                    self.search_expanded[*group as usize] = !*expanded;
                                }
                            }
                        }
                        Row::Item(item) => {
                            let selected = self
                                .selected
                                .as_ref()
                                .is_some_and(|(g, key)| *g == item.group && *key == item.key);
                            let mut subtitle = item.description.as_str();
                            let track_names;
                            if item.group == Group::Instruments {
                                track_names = project
                                    .tracks
                                    .iter()
                                    .filter(|t| {
                                        t.instrument.as_ref().is_some_and(|i| i.plugin == item.key)
                                    })
                                    .map(|t| t.name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                if !track_names.is_empty() {
                                    subtitle = &track_names;
                                }
                            }
                            let response = list_button(
                                ui,
                                &item.id(),
                                &item.name,
                                subtitle,
                                &item.format,
                                RowStyle::Item {
                                    selected,
                                    draggable: item.group.plugin(),
                                },
                            );
                            if item.group.plugin() {
                                response
                                    .dnd_set_drag_payload(DragPayload::Plugin(item.key.clone()));
                            }
                            if response.clicked() {
                                self.select(item, engine);
                            }
                        }
                    }
                }
            });
        if rows.is_empty() {
            ui.weak("No matches");
        }
    }
}

enum Row<'a> {
    Section(Group, usize, bool),
    Item(&'a Item),
}

enum RowStyle {
    Group(Group, bool),
    Item { selected: bool, draggable: bool },
}

fn list_button(
    ui: &mut Ui,
    id: &str,
    name: &str,
    subtitle: &str,
    right: &str,
    style: RowStyle,
) -> egui::Response {
    let width = ui.available_width();
    let selected = matches!(style, RowStyle::Item { selected: true, .. });
    let sense = if matches!(
        style,
        RowStyle::Item {
            draggable: true,
            ..
        }
    ) {
        Sense::click_and_drag()
    } else {
        Sense::click()
    };
    let r = ui
        .push_id(id, |ui| {
            ui.add_sized(
                vec2(width, tokens::ROW_HEIGHT),
                Button::selectable(selected, "")
                    .sense(sense)
                    .frame_when_inactive(selected)
                    .corner_radius(tokens::RADIUS_SMALL),
            )
        })
        .inner
        .accessible_name(name);
    probe::identify(&r, id);
    let rect = r.rect.shrink2(egui::Vec2::X * tokens::SPACE_SM);
    let ink = tokens::TEXT;
    let mut left = rect;
    match style {
        RowStyle::Group(group, expanded) => {
            for icon in [
                if expanded {
                    Icon::Collapse
                } else {
                    Icon::Expand
                },
                group.icon(),
            ] {
                let galley = egui::WidgetText::from(icon.text().color(tokens::TEXT_MUTED))
                    .into_galley(ui, None, tokens::ICON_SIZE, egui::TextStyle::Body);
                let top = left.center().y - galley.size().y / 2.0;
                ui.painter()
                    .galley(pos2(left.left(), top), galley, tokens::TEXT_MUTED);
                left.min.x += tokens::ICON_SIZE;
            }
            left.min.x += tokens::SPACE_XS;
        }
        RowStyle::Item { .. } => left.min.x += tokens::SPACE_MD,
    }
    if !right.is_empty() {
        let galley = ui.painter().layout_no_wrap(
            right.into(),
            FontId::monospace(tokens::CAPTION),
            tokens::TEXT_MUTED,
        );
        let mut badge = egui::Rect::from_center_size(
            rect.right_center(),
            galley.size() + vec2(tokens::SPACE_SM, tokens::SPACE_XS),
        );
        badge = badge.translate(egui::Vec2::X * -badge.width() / 2.0);
        if matches!(style, RowStyle::Item { .. }) {
            ui.painter().rect(
                badge,
                tokens::RADIUS_PILL,
                tokens::CONTROL,
                Stroke::new(tokens::HAIRLINE, tokens::LINE_STRONG),
                egui::StrokeKind::Inside,
            );
        }
        let pos = badge.center() - galley.size() / 2.0;
        ui.painter().galley(pos, galley, tokens::TEXT_MUTED);
        left.set_right(badge.left() - tokens::SPACE_XS);
    }
    let paint = ui.painter().with_clip_rect(left.intersect(ui.clip_rect()));
    if subtitle.is_empty() {
        paint.text(
            left.left_center(),
            Align2::LEFT_CENTER,
            name,
            FontId::proportional(tokens::BODY),
            ink,
        );
    } else {
        paint.text(
            left.left_top(),
            Align2::LEFT_TOP,
            name,
            FontId::proportional(tokens::BODY),
            ink,
        );
        paint.text(
            left.left_bottom(),
            Align2::LEFT_BOTTOM,
            subtitle,
            FontId::proportional(tokens::CAPTION),
            tokens::TEXT_MUTED,
        );
    }
    r.on_hover_text(if subtitle.is_empty() {
        name.into()
    } else {
        format!("{name}\n{subtitle}")
    })
}

pub(super) fn show(
    ui: &mut Ui,
    workspace: &mut Workspace,
    state: &mut WindowState,
    projects: &mut Projects,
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
    let search = egui::Frame::new()
        .fill(tokens::GROUND)
        .corner_radius(tokens::RADIUS_PILL)
        .inner_margin(egui::Margin::symmetric(
            tokens::SPACE_SM as i8,
            tokens::SPACE_XS as i8,
        ))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(Icon::Search.text().color(tokens::TEXT_MUTED));
                let width = (ui.available_width() - tokens::SPACE_XL).max(tokens::SPACE_MD);
                let input = ui
                    .add(
                        TextEdit::singleline(&mut browser.query)
                            .id_salt("browser.search")
                            .hint_text("Search the library")
                            .frame(egui::Frame::NONE)
                            .desired_width(width),
                    )
                    .accessible_name("Search the library");
                ui.weak("/");
                input
            })
            .inner
        })
        .inner;
    probe::identify(&search, "browser.search");
    if search.changed() {
        browser.search_expanded.fill(true);
    }
    if !ui.ctx().text_edit_focused()
        && !projects.has_dialog()
        && !egui::Popup::is_any_open(ui.ctx())
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Slash))
    {
        search.request_focus();
    }

    let view = handle.view();
    let project = &view.session.project;
    let max_height = ui.available_height() * 0.55;
    egui::Panel::bottom("browser.inspector")
        .frame(egui::Frame::NONE)
        .show_separator_line(false)
        .show(ui, |ui| {
            ScrollArea::vertical()
                .id_salt("browser.actions")
                .max_height(max_height)
                .show(ui, |ui| {
                    egui::Frame::new()
                        .fill(tokens::RAISED)
                        .corner_radius(tokens::RADIUS_MEDIUM)
                        .shadow(tokens::CONTROL_SHADOW)
                        .inner_margin(tokens::PANEL_INSET as i8)
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            detail::Details {
                                engine,
                                handle,
                                selection,
                                projects,
                                view: &view,
                            }
                            .show(ui, browser);
                            if !browser.message.is_empty() {
                                ui.label(&browser.message);
                            }
                            if let Some(why) = &browser.catalog.error {
                                ui.label(why);
                            }
                        });
                    ui.add_space(tokens::SPACE_SM);
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled_ui(browser.operation.is_none(), |ui| {
                                super::kit::button(ui, "browser.rescan", "Rescan plugins")
                            })
                            .inner
                            .clicked()
                        {
                            let engine = engine.clone();
                            browser.message = "Scanning plugins…".into();
                            browser.operation = Some(Job::spawn("rescan plugins", move || {
                                let count = engine.rescan.run(&engine.registry, || {
                                    registry::refresh(&engine.helper, &engine.data_dir)
                                })?;
                                Ok(format!("{count} plugins"))
                            }));
                        }
                        if super::kit::button(ui, "browser.audio", "Audio setup").clicked() {
                            studio.open_audio();
                            state.view = View::Studio;
                        }
                    });
                });
        });
    browser.rows(
        ui,
        engine,
        ui.available_height().max(tokens::ROW_HEIGHT),
        project,
    );
}

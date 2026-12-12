//! The shared library on the left of the window.
mod catalog;
mod detail;
mod preview;
mod usage;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use egui::{Align2, Button, FontId, ScrollArea, Sense, Stroke, TextEdit, Ui, pos2, vec2};

use self::catalog::{Catalog, Group, Item};
use self::preview::Render;
use super::kit::icon::Icon;
use super::{
    Projects, Workspace,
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
    files: Files,
    export: Export,
    usage: usage::Usage,
    query: String,
    expanded: [bool; 7],
    search_expanded: [bool; 7],
    selected: Option<(Group, String)>,
    catalog: Arc<Catalog>,
    reading: Option<Job<Arc<Catalog>>>,
    next_read: Option<Instant>,
    operation: Option<Job<String>>,
    loading: Option<Job>,
    rendering: Render,
    waveform: Vec<f32>,
    // A queued Play remains ours to stop after the estimated end shown in the UI.
    preview_deadline: Option<Instant>,
    message: String,
    save: bool,
    name: String,
    tags: String,
}

impl Default for Browser {
    fn default() -> Self {
        Self {
            files: Files::default(),
            export: Export::default(),
            usage: Default::default(),
            query: String::new(),
            expanded: [true, false, true, false, false, false, false],
            search_expanded: [true; 7],
            selected: None,
            catalog: Default::default(),
            reading: None,
            next_read: None,
            operation: None,
            rendering: Render::Idle,
            loading: None,
            waveform: Vec::new(),
            preview_deadline: None,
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
        *self = Self {
            rendering: std::mem::take(&mut self.rendering),
            ..Self::default()
        };
    }

    fn stop(&mut self, engine: &EngineApi) {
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
                sink.ok_or("Audio is off")?.play(preview.frames.to_vec())?;
                self.waveform = preview.waveform;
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

    pub(super) fn folded(&mut self, ui: &mut Ui) -> bool {
        let mut open = false;
        egui::ScrollArea::vertical()
            .id_salt("browser.icons")
            .show(ui, |ui| {
                for group in Group::ALL {
                    let name = group.name();
                    let id = format!("browser.folded.{}", name.to_lowercase());
                    if super::kit::icon_button(ui, &id, name, group.icon(), false)
                        .on_hover_text(name)
                        .clicked()
                    {
                        self.query.clear();
                        self.expanded = [false; 7];
                        self.expanded[group as usize] = true;
                        open = true;
                    }
                }
            });
        open
    }

    fn rows(
        &mut self,
        ui: &mut Ui,
        height: f32,
        project: &crate::model::Project,
    ) -> Option<(Group, String)> {
        let mut picked = None;
        self.usage.refresh(project);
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
            .min_scrolled_height(tokens::ROW_HEIGHT)
            .auto_shrink([false, false])
            .show_rows(ui, tokens::ROW_HEIGHT, rows.len().max(1), |ui, range| {
                if rows.is_empty() {
                    ui.weak("No matches");
                    return;
                }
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
                            let midi;
                            let subtitle = if item.midi_effect {
                                midi = format!("MIDI · {}", self.usage.label(&item.key));
                                midi.as_str()
                            } else if item.group.plugin() {
                                self.usage.label(&item.key)
                            } else {
                                &item.description
                            };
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
                                picked = Some((item.group, item.key.clone()));
                            }
                        }
                    }
                }
            });
        picked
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
        RowStyle::Item { .. } => left.min.x += tokens::ICON_SIZE + tokens::SPACE_XS,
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
                tokens::RADIUS_SMALL,
                tokens::PANEL,
                Stroke::new(tokens::HAIRLINE, tokens::LINE_STRONG),
                egui::StrokeKind::Inside,
            );
        }
        let suffix = if matches!(style, RowStyle::Group(..)) {
            "count"
        } else {
            "format"
        };
        row_label(ui, &r, id, suffix, right, badge);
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
        let subtitle_rect =
            egui::Rect::from_min_max(pos2(left.left(), left.center().y), left.right_bottom());
        row_label(ui, &r, id, "usage", subtitle, subtitle_rect);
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

fn preview_button(ui: &mut Ui, label: &str, icon: Icon, playing: bool) -> egui::Response {
    let button = Button::new((icon.text(), label))
        .selected(playing)
        .corner_radius(tokens::RADIUS_PILL)
        .min_size(egui::Vec2::Y * tokens::BUTTON_HEIGHT);
    let response = ui.add(button).accessible_name(label);
    probe::identify(&response, "browser.preview");
    response
}

// A painted row stays one click/drag target. Its visible secondary text
// also has real label nodes, so its usage and format can be read separately.
fn row_label(ui: &Ui, row: &egui::Response, id: &str, suffix: &str, text: &str, rect: egui::Rect) {
    let label = ui.interact(rect, row.id.with(suffix), Sense::hover());
    label.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, row.enabled(), text));
    probe::identify(&label, &format!("{id}.{suffix}"));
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
    let search = ui
        .horizontal(|ui| {
            let width =
                (ui.available_width() - tokens::BUTTON_HEIGHT - ui.spacing().item_spacing.x)
                    .max(tokens::SPACE_MD);
            let search = ui
                .allocate_ui_with_layout(
                    vec2(width, tokens::BUTTON_HEIGHT),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        egui::Frame::new()
                            .fill(tokens::GROUND)
                            .corner_radius(tokens::RADIUS_PILL)
                            .inner_margin(egui::Margin::symmetric(
                                tokens::SPACE_SM as i8,
                                tokens::SPACE_XS as i8,
                            ))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(Icon::Search.text().color(tokens::TEXT_MUTED));
                                    let width = (ui.available_width() - tokens::SPACE_XL)
                                        .max(tokens::SPACE_MD);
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
                            .inner
                    },
                )
                .inner;
            let menu = ui
                .menu_button(
                    egui_material_icons::icons::ICON_MORE_HORIZ
                        .rich_text()
                        .size(tokens::ICON_SIZE),
                    |ui| {
                        // The popup can expand over the workspace even at the
                        // minimum rail width. Show each action on one line.
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                        if ui
                            .add_enabled_ui(browser.operation.is_none(), |ui| {
                                super::kit::button(ui, "browser.rescan", "Rescan plugins")
                            })
                            .inner
                            .clicked()
                        {
                            ui.close();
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
                            ui.close();
                            studio.open_audio();
                            state.view = View::Studio;
                        }
                    },
                )
                .response
                .accessible_name("Browser menu");
            probe::identify(&menu, "browser.menu");
            search
        })
        .inner;
    probe::identify(&search, "browser.search");
    if search.changed() {
        browser.search_expanded.fill(true);
    }
    if !ui.ctx().text_edit_focused()
        && !projects.has_dialog()
        && !egui::Popup::is_any_open(ui.ctx())
        && ui.input_mut(|i| i.consume_shortcut(&super::kit::shortcuts::SEARCH.key))
    {
        search.request_focus();
    }

    let project = &view.session.project;
    // Keep controls under the pointer when the engine publishes a change (for
    // example, a just-created track gains its destination and Load buttons).
    // Only opening an editor deliberately gives the inspector more height.
    let available = (ui.available_height() - ui.spacing().item_spacing.y).max(0.0);
    let editor = browser.save || matches!(browser.selected, Some((Group::Files, _)));
    let reserved = if editor {
        available * 0.6
    } else {
        (tokens::DETAIL_HEIGHT + tokens::ROW_HEIGHT).min(available * 0.5)
    };
    let picked = browser.rows(ui, (available - reserved).max(tokens::ROW_HEIGHT), project);
    ScrollArea::vertical()
        .id_salt("browser.actions")
        .max_height(ui.available_height())
        .show(ui, |ui| {
            super::style::inner_card().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                let mut focus = selection.focus;
                detail::Details {
                    engine,
                    handle,
                    selection: &mut focus,
                    projects,
                    view,
                }
                .show(ui, browser);
                if focus != selection.focus
                    && let super::Selection::Track(id) = focus
                {
                    selection.track(id);
                }
                if !browser.message.is_empty() {
                    ui.label(&browser.message);
                }
                if let Some(why) = &browser.catalog.error {
                    ui.label(why);
                }
            });
        });
    if let Some(item) = picked {
        // The new inspector and the space it occupies must appear together.
        browser.select(item, engine);
        ui.ctx().request_repaint();
    }
}

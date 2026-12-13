//! One virtualized list for the active category. A preview is a separate
//! action from selecting, dragging or loading its row.
use std::time::Instant;

use super::{
    Browser, Catalog, DragPayload, EngineApi, Group, Icon, Item, Render, header::Sort, kit, probe,
    tokens,
};
use crate::{
    library::{self, Destination},
    model::Track,
};
use egui::{Align2, Button, FontId, ScrollArea, Sense, Stroke, Ui, pos2, vec2};

type RowKey = (Group, String);
pub(super) type Click = (u64, Option<Destination>, RowKey);

pub(super) struct Pick<'a> {
    pub item: &'a Item,
    pub load: bool,
}

impl Browser {
    pub(super) fn choose_group(&mut self, catalog: &Catalog, words: &[&str]) {
        if self.match_group && !words.is_empty() {
            let mut matching = catalog.items.iter().filter(|item| item.matches(words));
            if let Some(first) = matching.next() {
                if first.group != self.group && !matching.any(|item| item.group == self.group) {
                    self.group = first.group;
                }
                self.match_group = false;
            }
        }
    }

    pub(super) fn results<'a>(&self, catalog: &'a Catalog, words: &[&str]) -> Vec<&'a Item> {
        let mut items: Vec<_> = catalog
            .items
            .iter()
            .filter(|item| item.group == self.group && item.matches(words))
            .collect();
        // Catalog order is alphabetical. Equal keys retain that order.
        match self.order {
            Sort::Recent if !self.recent.is_empty() => items.sort_by_cached_key(|item| {
                self.recent
                    .iter()
                    .position(|(g, key)| *g == item.group && *key == item.key)
                    .unwrap_or(usize::MAX)
            }),
            Sort::Format => items.sort_by(|a, b| a.format.cmp(&b.format)),
            _ => {}
        }
        items
    }

    pub(super) fn remember(&mut self, item: &Item) {
        self.recent
            .retain(|(group, key)| *group != item.group || *key != item.key);
        self.recent.insert(0, (item.group, item.key.clone()));
    }

    pub(super) fn rows<'a>(
        &mut self,
        ui: &mut Ui,
        height: f32,
        items: &[&'a Item],
        engine: &EngineApi,
        epoch: u64,
        track: Option<&Track>,
    ) -> Option<Pick<'a>> {
        let mut picked = None;
        let rate = engine
            .audio
            .info()
            .filter(|_| engine.previews.is_some())
            .map(|i| i.sample_rate);
        let source = track
            .and_then(|t| t.instrument.as_ref())
            .map(|i| i.plugin.as_str());
        let target = track.map(Destination::new);
        let mut current = None;
        ScrollArea::vertical()
            .id_salt(("browser.library", self.group as usize))
            .max_height(height)
            .min_scrolled_height(tokens::ROW_HEIGHT)
            .auto_shrink([false, false])
            .show_rows(
                ui,
                tokens::LIBRARY_ROW_HEIGHT,
                items.len().max(1),
                |ui, range| {
                    if items.is_empty() {
                        ui.weak("No matches");
                        return;
                    }
                    for &item in &items[range] {
                        let size = vec2(ui.available_width(), tokens::LIBRARY_ROW_HEIGHT);
                        let layout = egui::Layout::left_to_right(egui::Align::Center);
                        let response = ui
                            .allocate_ui_with_layout(size, layout, |ui| {
                                self.row(ui, item, engine, epoch, source, rate)
                            })
                            .inner;
                        let shown = (epoch, target.clone(), (item.group, item.key.clone()));
                        if kit::clicked_on(&response, shown.clone()) {
                            // A recent click elsewhere can make egui count this
                            // pair as a triple. Consume each matching pair once.
                            let load = (response.double_clicked() || response.triple_clicked())
                                && self.row_click.as_ref() == Some(&shown)
                                && (item.group.plugin()
                                    || matches!(item.group, Group::Sounds | Group::Presets));
                            current = (!load).then_some(shown);
                            picked = Some(Pick { item, load });
                        }
                    }
                },
            );
        if current.is_some() || ui.input(|i| i.pointer.any_click() || !i.focused) {
            self.row_click = current;
        }
        picked
    }

    fn row(
        &mut self,
        ui: &mut Ui,
        item: &Item,
        engine: &EngineApi,
        epoch: u64,
        source: Option<&str>,
        rate: Option<u32>,
    ) -> egui::Response {
        let id = item.id();
        let selected = self
            .selected
            .as_ref()
            .is_some_and(|(group, key)| *group == item.group && *key == item.key);
        ui.spacing_mut().item_spacing.x = tokens::SPACE_XS;
        let active = self.auditioning(item);
        if item.group.plugin() || matches!(item.group, Group::Sounds | Group::Presets) {
            let available = item.group != Group::Effects || source.is_some();
            let busy = !matches!(self.rendering, Render::Idle);
            let enabled = active || (available && rate.is_some() && !busy);
            let name = if active {
                format!("Stop preview of {}", item.name)
            } else {
                format!("Preview {}", item.name)
            };
            let play_id = format!("{id}.preview");
            let button = ui
                .add_enabled_ui(enabled, |ui| {
                    if active {
                        kit::icon_button(ui, &play_id, &name, Icon::Stop, true)
                    } else {
                        kit::icon_action(ui, &play_id, &name, Icon::Play)
                    }
                })
                .inner
                .on_hover_text(&name)
                .on_disabled_hover_text(if !available {
                    "Select a track with an instrument to preview an effect."
                } else if busy {
                    "Finishing the previous preview"
                } else {
                    "Audio is off"
                });
            let cue = (
                epoch,
                item.group,
                item.key.clone(),
                active,
                source.map(str::to_owned),
            );
            if kit::clicked_on(&button, cue) {
                self.audition(engine, item, source, rate);
            }
        }
        let usage = if item.group.plugin() {
            self.usage.label(&item.key).unwrap_or(&item.description)
        } else {
            &item.description
        };
        let midi;
        let usage = if item.midi_effect && !usage.is_empty() {
            midi = format!("MIDI · {usage}");
            &midi
        } else if item.midi_effect {
            "MIDI effect"
        } else {
            usage
        };
        let row = list_button(ui, &id, item, usage, selected);
        if active {
            self.progress(ui, &row);
        }
        if item.group.plugin() {
            row.dnd_set_drag_payload(DragPayload::Plugin(item.key.clone()));
            if row.dragged() {
                drag_card(ui, &row, item);
            }
        }
        row
    }

    pub(super) fn auditioning(&self, item: &Item) -> bool {
        self.preview_key
            .as_ref()
            .is_some_and(|(group, key)| *group == item.group && *key == item.key)
            && (matches!(self.rendering, Render::Preparing(_)) || self.preview_playing())
    }

    pub(super) fn audition(
        &mut self,
        engine: &EngineApi,
        item: &Item,
        source: Option<&str>,
        rate: Option<u32>,
    ) {
        if self.auditioning(item) {
            self.stop(engine);
            return;
        }
        let Some(rate) = rate else { return };
        if !matches!(self.rendering, Render::Idle) {
            return;
        }
        self.stop(engine);
        self.message.clear();
        self.waveform.clear();
        self.preview_key = Some((item.group, item.key.clone()));
        self.rendering.start(|| {
            if item.group.plugin() {
                library::preview_plugin(&engine.registry, &engine.helper, &item.key, source, rate)
            } else {
                library::preview(
                    &engine.registry,
                    &engine.helper,
                    &engine.data_dir,
                    &item.key,
                    rate,
                )
            }
        });
    }

    pub(super) fn progress(&self, ui: &Ui, button: &egui::Response) {
        if let Some(end) = self.preview_deadline {
            let left = end.saturating_duration_since(Instant::now()).as_secs_f32();
            let progress = (1.0 - left / self.preview_duration.as_secs_f32().max(f32::EPSILON))
                .clamp(0.0, 1.0);
            let line = button
                .rect
                .shrink2(vec2(tokens::SPACE_SM, tokens::HAIRLINE));
            let rail = egui::Rect::from_x_y_ranges(
                line.x_range(),
                line.bottom() - tokens::STROKE_WIDTH..=line.bottom(),
            );
            let meter = ui.interact(rail, button.id.with("progress"), Sense::hover());
            meter.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::ProgressIndicator, true, "Preview progress")
            });
            ui.ctx().accesskit_node_builder(meter.id, |node| {
                node.set_numeric_value(f64::from(progress));
                node.set_min_numeric_value(0.0);
                node.set_max_numeric_value(1.0);
            });
            probe::identify(&meter, "browser.preview.progress");
            let x = line.left() + progress * line.width();
            ui.painter().hline(
                line.x_range(),
                line.bottom(),
                Stroke::new(tokens::STROKE_WIDTH, tokens::LINE),
            );
            ui.painter().hline(
                line.left()..=x,
                line.bottom(),
                Stroke::new(tokens::STROKE_WIDTH, tokens::TEXT),
            );
            ui.ctx().request_repaint();
        }
    }
}

fn drag_card(ui: &Ui, row: &egui::Response, item: &Item) {
    let Some(pos) = ui.ctx().pointer_interact_pos() else {
        return;
    };
    egui::Area::new(row.id.with("drag"))
        .order(egui::Order::Tooltip)
        .interactable(false)
        .fixed_pos(pos + egui::Vec2::splat(tokens::SPACE_MD))
        .show(ui.ctx(), |ui| {
            crate::ui::next::style::inner_card().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(item.group.icon().text());
                    ui.strong(&item.name);
                    if !item.format.is_empty() {
                        kit::format_badge(ui, "browser.drag.format", &item.format);
                    }
                });
            });
        });
}

fn list_button(
    ui: &mut Ui,
    id: &str,
    item: &Item,
    subtitle: &str,
    selected: bool,
) -> egui::Response {
    let name = &item.name;
    let right = &item.format;
    let width = ui.available_width();
    let sense = if item.group.plugin() {
        Sense::click_and_drag()
    } else {
        Sense::click()
    };
    let r = ui
        .push_id(id, |ui| {
            ui.add_sized(
                vec2(width, tokens::LIBRARY_ROW_HEIGHT),
                Button::selectable(selected, "")
                    .sense(sense)
                    .frame_when_inactive(selected)
                    .corner_radius(tokens::RADIUS_SMALL),
            )
        })
        .inner
        .accessible_name(name);
    probe::identify(&r, id);
    let rect = r.rect.shrink2(vec2(tokens::SPACE_SM, tokens::SPACE_XS));
    let ink = tokens::TEXT;
    let mut left = rect;
    if !right.is_empty() {
        let galley = ui.painter().layout_no_wrap(
            right.to_owned(),
            FontId::monospace(tokens::CAPTION),
            tokens::TEXT_MUTED,
        );
        let mut badge = egui::Rect::from_center_size(
            rect.right_center(),
            galley.size() + vec2(tokens::SPACE_SM, tokens::SPACE_XS),
        );
        badge = badge.translate(egui::Vec2::X * -badge.width() / 2.0);
        ui.painter().rect(
            badge,
            tokens::RADIUS_SMALL,
            tokens::PANEL,
            Stroke::new(tokens::HAIRLINE, tokens::LINE_STRONG),
            egui::StrokeKind::Inside,
        );
        row_label(ui, &r, id, "format", right, badge);
        let pos = badge.center() - galley.size() / 2.0;
        ui.painter().galley(pos, galley, tokens::TEXT_MUTED);
        left.set_right(badge.left() - tokens::SPACE_XS);
    }
    let paint = ui.painter().with_clip_rect(left.intersect(ui.clip_rect()));
    let title = egui::WidgetText::from(egui::RichText::new(name).strong().color(ink)).into_galley(
        ui,
        Some(egui::TextWrapMode::Truncate),
        left.width().max(0.0),
        egui::TextStyle::Body,
    );
    let top = left.center().y
        - title.size().y / 2.0
        - if subtitle.is_empty() {
            0.0
        } else {
            tokens::SPACE_SM
        };
    paint.galley(pos2(left.left(), top), title, ink);
    if !subtitle.is_empty() {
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
        name.clone()
    } else {
        format!("{name}\n{subtitle}")
    })
}

// A painted row stays one click/drag target. Its visible secondary text
// also has real label nodes, so its usage and format can be read separately.
fn row_label(ui: &Ui, row: &egui::Response, id: &str, suffix: &str, text: &str, rect: egui::Rect) {
    let label = ui.interact(rect, row.id.with(suffix), Sense::hover());
    label.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, row.enabled(), text));
    probe::identify(&label, &format!("{id}.{suffix}"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::next::screen_tests::{Screen, press, release};

    #[test]
    fn a_quick_switch_of_rows_does_not_consume_a_double_click() {
        let screen = Screen::new(vec2(tokens::BROWSER_WIDTH, 360.0));
        let mut browser = Browser::default();
        let engine = EngineApi::default();
        let row = |name| {
            Item::new(
                Group::Instruments,
                name,
                name,
                String::new(),
                "CLAP",
                vec![],
            )
        };
        let first = row("A");
        let second = row("B");
        let mut draw = |events, epoch| {
            let mut action = None;
            let frame = screen.frame(events, |ui| {
                if let Some(pick) = browser.rows(
                    ui,
                    ui.available_height(),
                    &[&first, &second],
                    &engine,
                    epoch,
                    None,
                ) {
                    action = Some((pick.item.key.as_str(), pick.load));
                }
            });
            (frame, action)
        };
        let mut click = |item: &Item, epoch, load| {
            let (frame, _) = draw(vec![], epoch);
            let at = frame[&item.id()].rect.center();
            assert_eq!(draw(press(at), epoch).1, None);
            assert_eq!(
                draw(release(at), epoch).1,
                Some((item.key.as_str(), load)),
                "epoch {epoch}"
            );
        };
        click(&first, 1, false);
        click(&second, 1, false);
        click(&second, 1, true);
        click(&second, 1, false);
        click(&second, 2, false);
    }
}

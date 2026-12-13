//! Search, categories and the compact library when its panel is folded.
use super::{Browser, Group, Icon, Job, View, WindowState, kit, probe, registry, tokens};
use crate::{api::engine::EngineApi, ui::next::studio::Studio};
use egui::{Button, RichText, ScrollArea, TextEdit, Ui, Vec2, vec2};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Sort {
    #[default]
    Recent,
    Name,
    Format,
}

impl Sort {
    fn name(self) -> &'static str {
        match self {
            Self::Recent => "Recent",
            Self::Name => "Name",
            Self::Format => "Format",
        }
    }
}

impl Browser {
    pub(in crate::ui::next) fn folded(&mut self, ui: &mut Ui) -> bool {
        let mut open = false;
        ScrollArea::vertical()
            .id_salt("browser.icons")
            .show(ui, |ui| {
                if folded_icon(
                    ui,
                    "browser.folded.search",
                    "Search the library",
                    Icon::Search,
                )
                .on_hover_text(format!(
                    "Search the library ({})",
                    kit::shortcuts::LIBRARY_SEARCH.keycap(ui.ctx())
                ))
                .clicked()
                {
                    self.focus_search = true;
                    open = true;
                }
                ui.separator();
                for group in Group::ALL {
                    let name = group.name();
                    let id = format!("browser.folded.{}", name.to_lowercase());
                    if folded_icon(ui, &id, name, group.icon())
                        .on_hover_text(name)
                        .clicked()
                    {
                        self.query.clear();
                        self.group = group;
                        self.audio.requested = group == Group::Files;
                        self.match_group = false;
                        open = true;
                    }
                }
            });
        open
    }

    pub(in crate::ui::next) fn search_requested(
        &mut self,
        ui: &Ui,
        open: bool,
        dialog: bool,
    ) -> bool {
        let requested = !ui.ctx().text_edit_focused()
            && !dialog
            && !egui::Popup::is_any_open(ui.ctx())
            && ui.input_mut(|i| {
                kit::shortcuts::LIBRARY_SEARCH.consume_exact(i)
                    || (open && kit::shortcuts::SEARCH.consume_exact(i))
            });
        self.focus_search |= requested;
        requested
    }

    pub(super) fn search(&mut self, ui: &mut Ui) {
        let keys = kit::shortcuts::LIBRARY_SEARCH.keycap(ui.ctx());
        let search = egui::Frame::new()
            .fill(tokens::GROUND)
            .corner_radius(tokens::RADIUS_PILL)
            .inner_margin(egui::Margin::symmetric(
                tokens::SPACE_SM as i8,
                tokens::SPACE_XS as i8,
            ))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.set_min_height(tokens::LIBRARY_SEARCH_HEIGHT);
                    ui.label(Icon::Search.text().color(tokens::TEXT_MUTED));
                    let width = (ui.available_width()
                        - kit::keycap_width(ui, &keys)
                        - ui.spacing().item_spacing.x)
                        .max(tokens::SPACE_MD);
                    let input = ui
                        .add(
                            TextEdit::singleline(&mut self.query)
                                .id_salt("browser.search")
                                .hint_text(format!(
                                    "Search {}",
                                    self.group.name().to_ascii_lowercase()
                                ))
                                .frame(egui::Frame::NONE)
                                .desired_width(width),
                        )
                        .accessible_name("Search the library");
                    if kit::keycap(ui, &keys)
                        .interact(egui::Sense::click())
                        .clicked()
                    {
                        input.request_focus();
                    }
                    input
                })
                .inner
            })
            .inner;
        probe::identify(&search, "browser.search");
        if search.changed() {
            self.match_group = true;
        }
        if std::mem::take(&mut self.focus_search) {
            search.request_focus();
        }
    }

    pub(super) fn tabs(&mut self, ui: &mut Ui) {
        egui::Frame::new()
            .fill(tokens::GROUND)
            .corner_radius(tokens::RADIUS_PILL)
            .inner_margin(tokens::SPACE_XS as i8)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    let width = ui.available_width() / Group::ALL.len() as f32;
                    let tabs = Group::ALL.map(|group| {
                        let id = format!("browser.group.{}", group.name().to_ascii_lowercase());
                        let (_, rect) = ui.allocate_space(vec2(width, tokens::BUTTON_HEIGHT));
                        let response = ui
                            .interact(rect, ui.scope_id().with(&id), egui::Sense::click())
                            .on_hover_text(group.name());
                        probe::identify(&response, &id);
                        if response.clicked() {
                            self.group = group;
                            self.audio.requested = group == Group::Files;
                            self.match_group = false;
                        }
                        (group, response)
                    });
                    for (group, response) in tabs {
                        paint_tab(ui, group, &response, group == self.group);
                    }
                });
            });
    }

    pub(super) fn heading(
        &mut self,
        ui: &mut Ui,
        count: usize,
        state: &mut WindowState,
        studio: &mut Studio,
        engine: &EngineApi,
    ) {
        let group = self.group.name();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = tokens::SPACE_XS;
            let name = ui.label(RichText::new(group).strong());
            probe::identify(&name, "browser.heading");
            let count = ui.weak(count.to_string());
            probe::identify(
                &count,
                &format!("browser.group.{}.count", group.to_ascii_lowercase()),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let fold = ui
                    .add(
                        Button::new(
                            egui_material_icons::icons::ICON_CHEVRON_LEFT
                                .rich_text()
                                .size(tokens::ICON_SIZE),
                        )
                        .frame(false),
                    )
                    .accessible_name("Fold library")
                    .on_hover_text("Fold library (Ctrl+Alt+B)");
                probe::identify(&fold, "browser.fold");
                if fold.clicked() {
                    if state.view == View::Stage {
                        state.stage.browser = false;
                    } else {
                        state.browser = false;
                    }
                }
                let narrow = ui.available_width() < tokens::LIBRARY_MENU_WIDTH;
                let label = if narrow {
                    egui::Atoms::new(Icon::More.text())
                } else {
                    egui::Atoms::new((
                        RichText::new(self.order.name()).size(tokens::CAPTION),
                        Icon::Collapse.text(),
                    ))
                };
                let menu = ui
                    .menu_button(label, |ui| {
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                        for order in [Sort::Recent, Sort::Name, Sort::Format] {
                            let choice = ui.selectable_label(self.order == order, order.name());
                            probe::identify(
                                &choice,
                                &format!("browser.sort.{}", order.name().to_ascii_lowercase()),
                            );
                            if choice.clicked() {
                                self.order = order;
                                ui.close();
                            }
                        }
                        ui.separator();
                        if ui
                            .add_enabled_ui(self.operation.is_none(), |ui| {
                                kit::button(ui, "browser.rescan", "Rescan plugins")
                            })
                            .inner
                            .clicked()
                        {
                            ui.close();
                            let engine = engine.clone();
                            self.message = "Scanning plugins…".into();
                            self.operation = Some(Job::spawn("rescan plugins", move || {
                                let count = engine.rescan.run(&engine.registry, || {
                                    registry::refresh(&engine.helper, &engine.data_dir)
                                })?;
                                Ok(format!("{count} plugins"))
                            }));
                        }
                        if kit::button(ui, "browser.audio", "Audio setup").clicked() {
                            ui.close();
                            studio.open_audio();
                            state.view = View::Studio;
                        }
                    })
                    .response
                    .accessible_name("Browser menu")
                    .on_hover_text("Sort, rescan or set up audio");
                probe::identify(&menu, "browser.menu");
            });
        });
    }
}

fn folded_icon(ui: &mut Ui, id: &str, name: &str, icon: Icon) -> egui::Response {
    let (_, rect) = ui.allocate_space(Vec2::splat(tokens::BUTTON_HEIGHT));
    let button = ui.interact(rect, ui.scope_id().with(id), egui::Sense::click());
    button.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    probe::identify(&button, id);
    paint_icon(ui, icon, &button, matches!(icon, Icon::Search));
    button
}

fn paint_tab(ui: &Ui, group: Group, button: &egui::Response, active: bool) {
    button.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, button.enabled(), active, group.name())
    });
    button.ctx.accesskit_node_builder(button.id, |node| {
        node.set_role(egui::accesskit::Role::Tab);
        node.set_selected(active);
    });
    paint_icon(ui, group.icon(), button, active);
}

fn paint_icon(ui: &Ui, glyph: Icon, button: &egui::Response, active: bool) {
    let rect = button.rect;
    let painter = ui.painter_at(rect);
    if active || button.hovered() {
        painter.rect_filled(
            rect,
            tokens::RADIUS_PILL,
            if active {
                tokens::CONTROL
            } else {
                tokens::RAISED
            },
        );
    }
    if button.has_focus() {
        painter.rect_stroke(
            rect,
            tokens::RADIUS_PILL,
            egui::Stroke::new(tokens::HAIRLINE, tokens::TEXT),
            egui::StrokeKind::Inside,
        );
    }
    let ink = if active {
        tokens::TEXT
    } else {
        tokens::TEXT_MUTED
    };
    let icon = egui::WidgetText::from(glyph.text().color(ink)).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        rect.width(),
        egui::TextStyle::Button,
    );
    painter.galley(rect.center() - icon.size() / 2.0, icon, ink);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::next::screen_tests::{Screen, press, release};
    use egui::accesskit::Toggled::{False, True};

    #[test]
    fn only_exact_library_shortcuts_take_a_key_press() {
        use egui::{Event, Key, Modifiers as Mods};
        for (key, modifiers, open, expected) in [
            (Key::F, Mods::COMMAND, false, true),
            (Key::F, Mods::COMMAND.plus(Mods::SHIFT), false, false),
            (Key::F, Mods::COMMAND.plus(Mods::ALT), true, false),
            (Key::F, Mods::NONE, true, false),
            (Key::Slash, Mods::NONE, false, false),
            (Key::Slash, Mods::NONE, true, true),
            (Key::Slash, Mods::SHIFT, true, false),
            (Key::Slash, Mods::ALT, true, false),
        ] {
            let screen = Screen::new(vec2(tokens::BROWSER_WIDTH, 480.0));
            let mut browser = Browser::default();
            let press = Event::Key {
                key,
                modifiers,
                physical_key: None,
                pressed: true,
                repeat: false,
            };
            screen.frame(vec![press.clone()], |ui| {
                assert_eq!(
                    browser.search_requested(ui, open, false),
                    expected,
                    "{press:?}"
                );
                assert_eq!(browser.focus_search, expected);
                assert_eq!(ui.input(|i| i.events.contains(&press)), !expected);
            });
        }
    }

    #[test]
    fn each_release_has_one_active_kind_and_its_matching_heading() {
        let screen = Screen::new(vec2(tokens::BROWSER_WIDTH, 480.0));
        let mut browser = Browser::default();
        let mut window = WindowState::default();
        let mut studio = Studio::default();
        let engine = EngineApi::default();
        let mut draw = |events| {
            screen.frame(events, |ui| {
                browser.tabs(ui);
                browser.heading(ui, 0, &mut window, &mut studio, &engine);
            })
        };
        let id = |group: Group| format!("browser.group.{}", group.name().to_ascii_lowercase());
        for selected in Group::ALL.into_iter().rev() {
            let at = draw(vec![])[&id(selected)].rect.center();
            draw(press(at));
            let released = draw(release(at));
            assert_eq!(
                released["browser.heading"].label.as_deref(),
                Some(selected.name())
            );
            for group in Group::ALL {
                let active = if group == selected { True } else { False };
                assert_eq!(
                    released[&id(group)].toggled,
                    Some(active),
                    "{}",
                    group.name()
                );
            }
        }
    }
}

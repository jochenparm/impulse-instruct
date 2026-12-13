//! The workspace frame. A view owns its content; the frame owns the navigation and splitters.

use crate::conductor;
use std::{ops::RangeInclusive, sync::Arc};

use egui::{CentralPanel, Panel, Ui};

use super::{
    Workspace, browser, detail, kit, scenes, stage,
    state::{BAND_WIDTH, BROWSER_WIDTH, DETAIL_HEIGHT, View, WindowState},
    studio, style, timeline, tokens,
};
use crate::ui::probe;

pub(super) fn show(
    root: &mut Ui,
    state: &mut WindowState,
    workspace: &mut Workspace,
    projects: &mut super::Projects,
    frame_view: &Arc<conductor::View>,
) {
    // Leave room for the center even when both side panels are pulled wide.
    let side_limit = root.available_width() / 3.0;
    let folded_frame = style::panel().inner_margin(tokens::SPACE_XS as i8);
    let folded_width = tokens::BUTTON_HEIGHT + folded_frame.total_margin().sum().x;
    workspace.browser.poll(&workspace.engine);
    workspace.browser.confirm_audio(root, &workspace.engine);
    let active = state.view;
    let on_stage = active == View::Stage;
    let library = if on_stage {
        &mut state.stage.browser
    } else {
        &mut state.browser
    };
    if workspace.browser.search_requested(
        root,
        *library && !(on_stage && state.stage.focus),
        projects.has_dialog(),
    ) {
        if on_stage {
            state.stage.focus = false;
        }
        *library = true;
    }
    let focus = on_stage && state.stage.focus;
    if *library && !focus {
        let panel = if on_stage { "stage.library" } else { "browser" };
        let response = Panel::left(panel)
            .default_size(state.browser_width)
            .size_range(fitted(BROWSER_WIDTH, side_limit))
            .frame(style::panel())
            .show(root, |ui| {
                ui.set_min_width(ui.available_width());
                browser::show(ui, workspace, state, projects, frame_view);
            });
        if !on_stage {
            state.browser_width = response.response.rect.width();
        }
        identify_splitter(root, panel, "Resize browser", "panel.browser.resize");
    } else if !focus {
        Panel::left("browser.folded")
            .exact_size(folded_width)
            .frame(folded_frame)
            .show(root, |ui| {
                *library |= workspace.browser.folded(ui);
            });
    }

    let region = root.available_rect_before_wrap();
    let hover_width = if workspace.band.hovering {
        state.band_width.min(side_limit)
    } else {
        folded_width
    };
    let hover_area = region.with_min_x(region.right() - hover_width);
    let hovering = !on_stage
        && root
            .ctx()
            .pointer_hover_pos()
            .is_some_and(|p| hover_area.contains(p));
    // Keep ownership while a temporary rail's splitter is being dragged or its menu is open.
    workspace.band.hovering = hovering
        || (!on_stage
            && workspace.band.hovering
            && (egui::Popup::is_any_open(root.ctx()) || root.input(|i| i.pointer.primary_down())));
    let jamming = workspace.agent.status(|s| s.jam);
    // At the minimum width Stage has space for one expanded rail and the
    // performance controls. Opening the other rail swaps the two.
    let room_for_band = !state.stage.browser || region.width() >= tokens::STAGE_HERO_MIN;
    if on_stage && !focus && room_for_band && (state.stage.band || jamming) {
        Panel::right("stage.band")
            .exact_size(tokens::BAND_WIDTH.min(side_limit))
            .frame(style::panel())
            .show(root, |ui| {
                ui.set_min_width(ui.available_width());
                workspace.band.on_stage(
                    ui,
                    &workspace.handle,
                    &workspace.agent,
                    frame_view,
                    &mut state.stage.band,
                );
            });
    } else if !on_stage && (state.band || workspace.band.hovering || jamming) {
        let response = Panel::right("band")
            .default_size(state.band_width)
            .size_range(fitted(BAND_WIDTH, side_limit))
            .frame(style::panel())
            .show(root, |ui| {
                ui.set_min_width(ui.available_width());
                workspace
                    .band
                    .show(ui, &workspace.handle, &workspace.agent, frame_view);
            });
        state.band_width = response.response.rect.width();
        identify_splitter(root, "band", "Resize band rail", "panel.band.resize");
    } else if !focus {
        Panel::right("band.folded")
            .exact_size(folded_width)
            .frame(folded_frame)
            .show(root, |ui| {
                let open = super::band::Band::folded(ui, &workspace.agent, frame_view);
                if on_stage {
                    if open {
                        state.stage.band = true;
                        if !room_for_band {
                            state.stage.browser = false;
                        }
                    }
                } else {
                    state.band |= open;
                }
            });
    }

    if state.mixer && active.supports_detail() {
        let response = Panel::bottom("mixer")
            .resizable(true)
            .default_size(
                state
                    .mixer_height
                    .unwrap_or_else(|| root.ctx().content_rect().height() * 0.35),
            )
            .size_range(fitted(DETAIL_HEIGHT, root.available_height() * 0.6))
            .frame(style::panel())
            .show(root, |ui| {
                scenes::mixer(ui, workspace, frame_view, state.mixer_devices)
            });
        state.mixer_height = Some(response.response.rect.height());
        identify_splitter(root, "mixer", "Resize mixer", "panel.mixer.resize");
    } else if state.detail && active.supports_detail() {
        let response = Panel::bottom("detail")
            .resizable(true)
            .default_size(
                state
                    .detail_height
                    .unwrap_or_else(|| root.ctx().content_rect().height() * 0.45),
            )
            .size_range(fitted(DETAIL_HEIGHT, root.available_height() * 0.6))
            .frame(style::panel())
            .show(root, |ui| {
                ui.set_min_height(ui.available_height());
                detail::show(ui, state, workspace, frame_view);
            });
        state.detail_height = Some(response.response.rect.height());
        identify_splitter(root, "detail", "Resize detail area", "panel.detail.resize");
    }

    let panel = CentralPanel::default();
    let panel = if active == View::Studio {
        panel.frame(style::panel())
    } else {
        panel
    };
    panel.show(root, |ui| {
        let tick = super::transport::position(&workspace.handle, frame_view)
            .1
            .max(0.0);
        ui.horizontal_wrapped(|ui| {
            for (view, label, id) in [
                (View::Scenes, "Scenes", "view.scenes"),
                (View::Timeline, "Timeline", "view.timeline"),
                (View::Stage, "Stage", "view.stage"),
                (View::Studio, "Studio", "view.studio"),
            ] {
                // Each named pill draws in its own scope. Wrap in the parent row
                // before entering that scope so the text and hit target stay whole.
                let text = egui::WidgetText::from(label).into_galley(
                    ui,
                    None,
                    f32::INFINITY,
                    egui::TextStyle::Button,
                );
                if text.size().x + 2.0 * ui.spacing().button_padding.x
                    > ui.available_size_before_wrap().x
                {
                    ui.end_row();
                }
                if kit::pill(ui, id, label, active == view).clicked() {
                    state.view = view;
                }
            }
            if active == View::Scenes {
                scenes::launch_picker(ui, frame_view.epoch());
            }
            if active == View::Timeline {
                if ui.available_size_before_wrap().x < tokens::TIMELINE_TOOLS_WIDTH {
                    ui.end_row();
                }
                let space = ui.available_size_before_wrap().x - tokens::TIMELINE_TOOLS_WIDTH;
                if space > 0. {
                    ui.add_space(space);
                }
                workspace.timeline.toolbar(
                    ui,
                    &workspace.handle,
                    frame_view.project_at(tick),
                    frame_view,
                    &mut workspace.selection,
                );
            }
            if active == View::Studio {
                studio::header(ui, workspace, frame_view);
            }
            if on_stage {
                let width = ui.available_size_before_wrap().x;
                if width < tokens::BUTTON_HEIGHT {
                    ui.end_row();
                }
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_size_before_wrap().x, tokens::BUTTON_HEIGHT),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        use kit::icon::Icon;
                        let (name, icon) = if focus {
                            ("Show Stage rails", Icon::Restore)
                        } else {
                            ("Focus Stage", Icon::FullScreen)
                        };
                        let action = kit::icon_button(ui, "stage.focus", name, icon, focus);
                        if kit::clicked_on(&action, focus) {
                            state.stage.focus = !focus;
                        }
                    },
                );
            }
        });
        ui.separator();
        // A view change takes effect with its panels on the next frame.
        match active {
            View::Scenes => scenes::show(ui, state, workspace, frame_view),
            View::Timeline => timeline::show(ui, state, workspace, frame_view, tick),
            View::Stage => stage::show(ui, workspace, frame_view),
            View::Studio => studio::show(ui, workspace, frame_view),
        }
    });
}

fn fitted(range: RangeInclusive<f32>, available: f32) -> RangeInclusive<f32> {
    let max = range.end().min(available.max(0.0));
    range.start().min(max)..=max
}

fn identify_splitter(ui: &Ui, panel: &str, name: &str, id: &str) {
    // egui 0.37 registers the native splitter as this child of the panel.
    // Label that same node so keyboard actions and pointer drags use the real splitter.
    let splitter = ui.make_persistent_id(panel).with("__resize");
    if let Some(response) = ui.ctx().read_response(splitter) {
        probe::identify(&response.accessible_name(name), id);
    }
}

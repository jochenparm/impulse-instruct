//! Named controls shared by the Soft machine views.

mod click_input;
pub mod font;
pub mod icon;
mod keycap;
mod levels;
pub(crate) mod shortcuts;
mod stat;
#[cfg(test)]
mod tests;

use super::tokens;
use crate::ui::probe;
pub(super) use click_input::press_serial;
pub(in crate::ui) use click_input::{DragButtons, guarded_targets};
use egui::{
    Button, Color32, Id, Response, Role, Sense, Shape, Stroke, StrokeKind, Ui, UiBuilder, Vec2,
    WidgetInfo, vec2,
};
use icon::Icon;
pub use keycap::{keycap, keycap_width};
pub use levels::{
    KnobFace, channel_level, fader, knob, meter, meter_with_length, parameter_knob, stereo_levels,
};
pub use stat::stat;

/// Give the widget a stable egui identity as well as a public accessibility id.
/// This preserves keyboard focus if surrounding controls move or gain siblings.
fn named(ui: &mut Ui, id: &str, name: &str, draw: impl FnOnce(&mut Ui) -> Response) -> Response {
    let scope = UiBuilder::new().scope_id(Id::unique(("next.kit", id)));
    let response = ui.scope_builder(scope, draw).inner;
    probe::identify(&response, id);
    response
        .ctx
        .accesskit_node_builder(response.id, |node| node.set_label(name));
    response
}

/// Shared outline for an empty slot or a pending cell.
pub fn dashed(ui: &Ui, rect: egui::Rect, color: Color32) {
    let r = rect.shrink(tokens::HAIRLINE);
    ui.painter().extend(Shape::dashed_line(
        &[
            r.left_top(),
            r.right_top(),
            r.right_bottom(),
            r.left_bottom(),
            r.left_top(),
        ],
        Stroke::new(tokens::HAIRLINE, color),
        tokens::SPACE_SM,
        tokens::SPACE_XS,
    ));
}

fn outline(ui: &Ui, response: &Response, radius: u8) {
    if response.enabled() && (response.has_focus() || response.hovered()) {
        let mut rect = response.rect;
        let color = if response.has_focus() {
            // The dark edge remains visible on selected cream controls, the light edge on dark ones.
            ui.painter().rect_stroke(
                rect,
                radius,
                Stroke::new(tokens::STROKE_WIDTH, tokens::GROUND),
                StrokeKind::Inside,
            );
            rect = rect.shrink(tokens::STROKE_WIDTH);
            tokens::TEXT
        } else {
            tokens::LINE_STRONG
        };
        ui.painter().rect_stroke(
            rect,
            radius,
            Stroke::new(tokens::STROKE_WIDTH, color),
            StrokeKind::Inside,
        );
    }
}

fn press(ui: &mut Ui, id: &str, name: &str, button: Button<'_>, radius: u8) -> Response {
    named(ui, id, name, |ui| {
        let shadow = ui.painter().add(Shape::Noop);
        let response = ui.add(button.corner_radius(radius));
        ui.painter().set(
            shadow,
            tokens::CONTROL_SHADOW.as_shape(response.rect, radius),
        );
        outline(ui, &response, radius);
        response
    })
}

#[derive(Clone)]
struct PressTarget<T> {
    last_pass: u64,
    generation: u64,
    frame: u64,
    previous: Option<T>,
    current: Option<T>,
    pressed: Option<T>,
}

pub fn clicked_on<T: Clone + PartialEq + Send + Sync + 'static>(
    response: &Response,
    shown: T,
) -> bool {
    press_target(response, shown, egui::PointerButton::Primary).is_some() && response.clicked()
}

/// Call on every paint. A click returns the target the user pressed.
pub fn clicked_target<T: Clone + PartialEq + Send + Sync + 'static>(
    response: &Response,
    epoch: u64,
    shown: T,
) -> Option<T> {
    press_target(response, (epoch, shown), egui::PointerButton::Primary)
        .map(|(_, target)| target)
        .filter(|_| response.clicked())
}

/// Pointer events hit the last painted frame. Keep its target through release,
/// even if egui receives both edges while painting a replacement.
pub(super) fn press_target<T: Clone + PartialEq + Send + Sync + 'static>(
    response: &Response,
    shown: T,
    button: egui::PointerButton,
) -> Option<T> {
    let ctx = &response.ctx;
    let frame = ctx.cumulative_frame_nr();
    // A release can be followed by the next press in the same frame. Egui
    // reports both the completed click and the new button-down owner.
    let (fresh_click, fresh_down, held, released) = ctx.input(|i| {
        let mut down = false;
        let mut click = false;
        let mut released = false;
        for event in &i.events {
            if let egui::Event::PointerButton {
                button: edge,
                pressed,
                ..
            } = event
                && *edge == button
            {
                if !pressed {
                    // Egui keeps the earlier widget's click if a subsequent
                    // click in the batch hits empty space.
                    click = down && (!released || response.contains_pointer());
                    released = true;
                }
                down = *pressed;
            }
        }
        (click, down, i.pointer.button_down(button), released)
    });
    let non_pointer_click =
        response.clicked() && !response.clicked_by(egui::PointerButton::Primary);
    let from_hold = !non_pointer_click
        && !fresh_click
        && (response.clicked_by(button)
            || response.drag_stopped_by(button)
            || (!fresh_down && (held || released)));
    let pass = ctx.cumulative_pass_nr();
    let cancelled = click_input::cancelled(ctx);
    let (captured, generation) = ctx.data_mut(|d| {
        let target =
            d.get_temp_mut_or_insert_with(response.id.with("press target"), || PressTarget {
                frame,
                generation: pass,
                last_pass: pass,
                previous: None,
                current: None,
                pressed: None,
            });
        if target.current.as_ref() != Some(&shown) || target.last_pass + 1 < pass {
            target.generation = pass;
        }
        target.last_pass = pass;
        if target.frame != frame {
            target.previous = target.current.take().filter(|_| target.frame + 1 == frame);
            target.frame = frame;
            if target.previous.is_none() {
                target.pressed = None;
            }
        }
        target.current = response.enabled().then_some(shown);
        if cancelled {
            target.pressed = None;
        }
        let origin = if from_hold {
            &target.pressed
        } else {
            // A fresh press or click, or keyboard/accessibility activation.
            &target.previous
        };
        let captured = if (non_pointer_click || !cancelled) && origin == &target.current {
            origin.clone()
        } else {
            None
        };
        // Egui identifies the pressed widget on release. Remember what each
        // control displayed, including when another release shared this frame.
        if fresh_down && !cancelled {
            target.pressed = target.previous.clone();
        }
        if !held || target.pressed != target.current {
            target.pressed = None;
        }
        (captured, target.generation)
    });
    click_input::painted(response, generation, button);
    captured
}

pub fn button(ui: &mut Ui, id: &str, name: &str) -> Response {
    let button = Button::new(name).min_size(vec2(tokens::BUTTON_HEIGHT, tokens::BUTTON_HEIGHT));
    press(ui, id, name, button, tokens::RADIUS_PILL)
}

pub fn icon_button(ui: &mut Ui, id: &str, name: &str, icon: Icon, selected: bool) -> Response {
    ui.scope(|ui| {
        // The text button's horizontal padding would turn a round icon into an oval.
        ui.spacing_mut().button_padding = Vec2::ZERO;
        selection(ui, id, name, icon.text(), selected).on_hover_text(name)
    })
    .inner
}

/// An icon for an immediate action, without the pressed state of an icon toggle.
pub fn icon_action(ui: &mut Ui, id: &str, name: &str, icon: Icon) -> Response {
    ui.scope(|ui| {
        ui.spacing_mut().button_padding = Vec2::ZERO;
        let button = Button::new(icon.text()).min_size(Vec2::splat(tokens::BUTTON_HEIGHT));
        press(ui, id, name, button, tokens::RADIUS_PILL)
    })
    .inner
}

/// Large, labelled actions for a performance at a distance.
pub fn stage_action(ui: &mut Ui, id: &str, name: &str, icon: Icon, held: Option<bool>) -> Response {
    let active = held.unwrap_or(false);
    let (ink, fill) = if active {
        (tokens::GROUND, tokens::TEXT)
    } else {
        (tokens::TEXT, tokens::CONTROL)
    };
    let mut button = Button::new(icon.text().size(tokens::HEADING).color(ink))
        .fill(fill)
        .min_size(Vec2::splat(tokens::STAGE_ACTION));
    if let Some(selected) = held {
        button = button.selected(selected);
    }
    let response = press(ui, id, name, button, tokens::RADIUS_PILL);
    ui.add(egui::Label::new(egui::RichText::new(name).small()).truncate());
    response.on_hover_text(name)
}

pub fn pill(ui: &mut Ui, id: &str, name: &str, selected: bool) -> Response {
    selection(ui, id, name, egui::RichText::new(name), selected)
}

/// One icon and its label form a single tab stop, also in icon-only mode.
pub fn segment(
    ui: &mut Ui,
    id: &str,
    name: &str,
    icon: Icon,
    selected: bool,
    labelled: bool,
) -> Response {
    let ink = if selected {
        tokens::TEXT
    } else {
        tokens::TEXT_MUTED
    };
    let mut job = egui::text::LayoutJob::default();
    let mut append = |text: egui::RichText| {
        text.color(ink).append_to(
            &mut job,
            ui.style(),
            egui::FontSelection::Style(egui::TextStyle::Button),
            egui::Align::Center,
        );
    };
    append(icon.text());
    if labelled {
        append(egui::RichText::new(format!(" {name}")));
    }
    let button = Button::new(job)
        .selected(selected)
        .fill(if selected {
            tokens::CONTROL
        } else {
            tokens::GROUND
        })
        .stroke(Stroke::NONE)
        .min_size(Vec2::splat(tokens::BUTTON_HEIGHT));
    ui.scope(|ui| {
        if !labelled {
            ui.spacing_mut().button_padding = Vec2::ZERO;
        }
        press(ui, id, name, button, tokens::RADIUS_PILL).on_hover_text(name)
    })
    .inner
}

/// A checked filter is raised. An unchecked filter stays visible as an outline.
pub fn filter_chip(ui: &mut Ui, id: &str, name: &str, on: bool, icon: Option<Icon>) -> Response {
    let (ink, fill, border) = if on {
        (tokens::TEXT, tokens::CONTROL, Stroke::NONE)
    } else {
        (
            tokens::TEXT_MUTED,
            tokens::PANEL,
            Stroke::new(tokens::HAIRLINE, tokens::LINE_STRONG),
        )
    };
    let text = egui::RichText::new(name).small().color(ink);
    let button = match icon {
        Some(i) => Button::new((i.text().size(tokens::CAPTION).color(ink), text)),
        None => Button::new(text),
    }
    .selected(on)
    .fill(fill)
    .stroke(border)
    .min_size(vec2(tokens::SPACE_XL, tokens::HISTORY_CHIP_HEIGHT));
    press(ui, id, name, button, tokens::RADIUS_PILL)
}

pub fn more_filters(ui: &mut Ui) -> Response {
    named(ui, "monitor.filter.more", "More filters", |ui| {
        let response = ui.add_sized(
            Vec2::splat(tokens::BUTTON_HEIGHT),
            Button::new(Icon::Add.text()).frame(false),
        );
        let centre = response.rect.center();
        let radius = response.rect.height() * 0.5 - tokens::HAIRLINE;
        let ring: Vec<_> = (0..=48)
            .map(|i| centre + Vec2::angled(std::f32::consts::TAU * i as f32 / 48.0) * radius)
            .collect();
        let color = if response.has_focus() || response.hovered() {
            tokens::TEXT
        } else {
            tokens::LINE_STRONG
        };
        ui.painter().extend(Shape::dashed_line(
            &ring,
            Stroke::new(tokens::HAIRLINE, color),
            tokens::SPACE_XS,
            tokens::SPACE_XS,
        ));
        response.on_hover_text("More filters")
    })
}

pub(super) fn selection(
    ui: &mut Ui,
    id: &str,
    name: &str,
    text: egui::RichText,
    selected: bool,
) -> Response {
    let (ink, fill) = if selected {
        (tokens::GROUND, tokens::TEXT)
    } else {
        (tokens::TEXT, tokens::CONTROL)
    };
    let button = Button::new(text.color(ink))
        .selected(selected)
        .fill(fill)
        .stroke(Stroke::NONE)
        .min_size(Vec2::splat(tokens::BUTTON_HEIGHT));
    press(ui, id, name, button, tokens::RADIUS_PILL)
}

/// Keep the native slider's range, input handling and accessibility while giving
/// both sides of the thumb a visible rail. egui draws the fill along its axis.
pub fn slider(ui: &mut Ui, slider: egui::Slider<'_>, accent: Color32) -> Response {
    ui.scope(|ui| {
        ui.spacing_mut().slider_rail_height = tokens::FADER_RAIL_WIDTH;
        let visuals = ui.visuals_mut();
        let focus_stroke = visuals.selection.stroke;
        visuals.widgets.inactive.bg_fill =
            tokens::LINE_STRONG.lerp_to_gamma(tokens::TEXT_MUTED, 0.5);
        visuals.selection.bg_fill = accent;
        // The native value editor also draws its selection on this light rail accent.
        visuals.selection.stroke.color = tokens::GROUND;
        let response = ui.add(slider.trailing_fill(true));
        if response.has_focus()
            && ui.ctx().text_edit_focused()
            && let Some(field) = ui.ctx().read_response(response.id)
        {
            // The focused value editor lends the slider its id, but its own rect
            // covers only the number. Retain the shell's visible focus outline.
            ui.painter().rect_stroke(
                field.rect,
                ui.visuals().widgets.active.corner_radius,
                focus_stroke,
                StrokeKind::Inside,
            );
        }
        response
    })
    .inner
}

pub fn toggle(ui: &mut Ui, id: &str, name: &str, on: &mut bool) -> Response {
    named(ui, id, name, |ui| {
        let (rect, mut response) = ui.allocate_exact_size(
            vec2(tokens::TOGGLE_WIDTH, tokens::BUTTON_HEIGHT),
            Sense::click(),
        );
        if response.clicked() {
            *on = !*on;
            response.mark_changed();
        }
        let track = egui::Rect::from_center_size(
            rect.center(),
            vec2(tokens::TOGGLE_WIDTH, tokens::TOGGLE_HEIGHT),
        );
        ui.painter().rect_filled(
            track,
            tokens::RADIUS_PILL,
            if *on { tokens::TEXT } else { tokens::CONTROL },
        );
        let radius = track.height() * 0.5;
        let x = if *on {
            track.right() - radius
        } else {
            track.left() + radius
        };
        ui.painter().circle_filled(
            egui::pos2(x, track.center().y),
            tokens::TOGGLE_THUMB_SIZE * 0.5,
            if *on {
                tokens::GROUND
            } else {
                tokens::TEXT_MUTED
            },
        );
        outline(ui, &response, tokens::RADIUS_PILL);
        response.widget_info(|| WidgetInfo::selected(Role::Switch, response.enabled(), *on, name));
        response
    })
    .on_hover_text(name)
}

pub fn track_chip(ui: &mut Ui, id: &str, name: &str, color: Color32, selected: bool) -> Response {
    let swatch = egui::Atom::paint(Vec2::splat(tokens::SPACE_SM), move |ui, atom| {
        ui.painter()
            .rect_filled(atom.rect, tokens::RADIUS_MARKER, color);
    });
    let button = Button::new((swatch, name))
        .selected(selected)
        .min_size(vec2(tokens::BUTTON_HEIGHT, tokens::BUTTON_HEIGHT));
    press(ui, id, name, button, tokens::RADIUS_PILL)
}

/// A player's initial, painted as a circle with the full name available to readers.
pub fn avatar(ui: &mut Ui, id: &str, name: &str, color: Color32) -> Response {
    sized_avatar(ui, id, name, color, tokens::BUTTON_HEIGHT, tokens::BODY)
}

pub(super) fn stage_avatar(ui: &mut Ui, id: &str, name: &str, color: Color32) -> Response {
    sized_avatar(ui, id, name, color, tokens::STAGE_ACTION, tokens::HEADING)
}

fn sized_avatar(
    ui: &mut Ui,
    id: &str,
    name: &str,
    color: Color32,
    diameter: f32,
    font_size: f32,
) -> Response {
    named(ui, id, name, |ui| {
        let (rect, r) = ui.allocate_exact_size(Vec2::splat(diameter), Sense::hover());
        let radius = rect.width() * 0.5;
        ui.painter().circle(
            rect.center(),
            radius - tokens::HAIRLINE,
            tokens::CONTROL,
            Stroke::new(tokens::STROKE_WIDTH, color),
        );
        if let Some(initial) = name.trim().chars().next() {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                initial.to_uppercase().collect::<String>(),
                egui::FontId::proportional(font_size),
                tokens::TEXT,
            );
        }
        r.widget_info(|| WidgetInfo::labeled(Role::Label, r.enabled(), name));
        r
    })
}

fn paint_light(ui: &Ui, center: egui::Pos2, active: bool) {
    let radius = (tokens::SPACE_SM - tokens::HAIRLINE) * 0.5;
    if active {
        ui.painter()
            .circle_filled(center, radius, tokens::METER_SAFE);
    } else {
        ui.painter().circle_stroke(
            center,
            radius,
            Stroke::new(tokens::HAIRLINE, tokens::TEXT_MUTED),
        );
    }
}

/// A compact status light for routing rows with their own text labels.
pub fn activity_light(ui: &mut Ui, id: &str, active: bool) -> Response {
    let name = if active { "Active" } else { "Inactive" };
    named(ui, id, name, |ui| {
        let (rect, r) = ui.allocate_exact_size(Vec2::splat(tokens::SPACE_SM), Sense::hover());
        paint_light(ui, rect.center(), active);
        r.widget_info(|| WidgetInfo::labeled(Role::Label, r.enabled(), name));
        r
    })
}

#[derive(Clone, Copy, Default)]
pub struct RouteMark {
    pub enabled: Option<bool>,
    pub studio: bool,
    pub missing: bool,
    pub selected: bool,
}

pub fn route_button(ui: &mut Ui, id: &str, from: &str, to: &str, mark: RouteMark) -> Response {
    let action = match mark.enabled {
        Some(true) => "Remove enabled route",
        Some(false) => "Remove disabled route",
        None => "Add route",
    };
    let scope = if mark.studio { " (studio)" } else { "" };
    let name = format!("{action} from {from} to {to}{scope}");
    let button = Button::new("")
        .fill(tokens::GROUND)
        .min_size(vec2(tokens::MONITOR_TIME, tokens::SPACE_XXXL));
    let response = press(ui, id, &name, button, tokens::RADIUS_INNER);
    let center = response.rect.center();
    if mark.selected {
        ui.painter().rect_stroke(
            response.rect,
            tokens::RADIUS_INNER,
            Stroke::new(tokens::STROKE_WIDTH, tokens::TEXT),
            StrokeKind::Inside,
        );
    }
    if let Some(on) = mark.enabled {
        let rect = egui::Rect::from_center_size(center, Vec2::splat(tokens::ICON_SIZE));
        if mark.missing {
            dashed(ui, rect, tokens::METER_HOT);
        } else if mark.studio {
            let fill = if on { tokens::TEXT } else { tokens::CLEAR };
            ui.painter().rect(
                rect,
                tokens::FADER_CAP_RADIUS,
                fill,
                Stroke::new(tokens::STROKE_WIDTH, tokens::TEXT_MUTED),
                StrokeKind::Inside,
            );
        } else if on {
            ui.painter()
                .circle_filled(center, tokens::ICON_SIZE * 0.5, tokens::TEXT);
        } else {
            ui.painter().circle_stroke(
                center,
                tokens::ICON_SIZE * 0.5,
                Stroke::new(tokens::STROKE_WIDTH, tokens::TEXT_MUTED),
            );
        }
    } else {
        ui.painter()
            .circle_filled(center, tokens::HAIRLINE, tokens::TEXT_MUTED);
    }
    response.on_hover_text(name)
}

pub fn status_pill(ui: &mut Ui, id: &str, name: &str, color: Color32) -> Response {
    named(ui, id, name, |ui| {
        let text = ui.painter().layout_no_wrap(
            name.into(),
            egui::FontId::proportional(tokens::CAPTION),
            color,
        );
        let dot = tokens::SPACE_SM;
        let size = text.size()
            + vec2(
                dot + tokens::SPACE_XS + tokens::SPACE_SM * 2.0,
                tokens::SPACE_XS * 2.0,
            );
        let (rect, r) = ui.allocate_exact_size(size, Sense::hover());
        ui.painter()
            .rect_filled(rect, tokens::RADIUS_PILL, tokens::CONTROL);
        let x = rect.left() + tokens::SPACE_SM;
        ui.painter()
            .circle_filled(egui::pos2(x + dot * 0.5, rect.center().y), dot * 0.5, color);
        ui.painter().galley(
            egui::pos2(
                x + dot + tokens::SPACE_XS,
                rect.center().y - text.size().y * 0.5,
            ),
            text,
            color,
        );
        r.widget_info(|| WidgetInfo::labeled(Role::Label, r.enabled(), name));
        r
    })
}

pub fn format_badge(ui: &mut Ui, id: &str, name: &str) -> Response {
    named(ui, id, name, |ui| {
        let text = ui.painter().layout_no_wrap(
            name.into(),
            egui::FontId::monospace(tokens::CAPTION),
            tokens::TEXT_MUTED,
        );
        let size = text.size() + vec2(tokens::SPACE_XS * 2.0, tokens::HAIRLINE * 2.0);
        let (rect, r) = ui.allocate_exact_size(size, Sense::hover());
        ui.painter().rect_stroke(
            rect,
            tokens::RADIUS_SMALL,
            Stroke::new(tokens::HAIRLINE, tokens::LINE_STRONG),
            StrokeKind::Inside,
        );
        ui.painter()
            .galley(rect.center() - text.size() * 0.5, text, tokens::TEXT_MUTED);
        r.widget_info(|| WidgetInfo::labeled(Role::Label, r.enabled(), name));
        r
    })
}

pub fn section_label(ui: &mut Ui, id: &str, name: &str) -> Response {
    named(ui, id, name, |ui| {
        ui.label(
            egui::RichText::new(name)
                .color(tokens::TEXT_MUTED)
                .size(tokens::CAPTION),
        )
    })
}

pub fn agent_badge(ui: &mut Ui, id: &str, name: &str) -> Response {
    named(ui, id, name, |ui| {
        let text = ui.painter().layout_no_wrap(
            name.into(),
            egui::FontId::proportional(tokens::CAPTION),
            tokens::AGENT_TEXT,
        );
        let size = text.size() + vec2(tokens::SPACE_SM, tokens::SPACE_XS) * 2.0;
        let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
        ui.painter().rect(
            rect,
            tokens::RADIUS_PILL,
            tokens::RAISED,
            Stroke::new(tokens::STROKE_WIDTH, tokens::AGENT),
            StrokeKind::Inside,
        );
        ui.painter()
            .galley(rect.center() - text.size() * 0.5, text, tokens::AGENT_TEXT);
        response.widget_info(|| WidgetInfo::labeled(Role::Label, response.enabled(), name));
        response
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ClipState {
    Empty,
    Stopped,
    Playing,
    Queued,
    Locked,
    Preview,
}

impl ClipState {
    fn description(self) -> &'static str {
        match self {
            Self::Empty => "Empty",
            Self::Stopped => "Stopped",
            Self::Playing => "Playing",
            Self::Queued => "Queued",
            Self::Locked => "Locked",
            Self::Preview => "Agent preview",
        }
    }
}

pub fn clip_cell(ui: &mut Ui, id: &str, name: &str, color: Color32, state: ClipState) -> Response {
    let resting = tokens::RAISED.lerp_to_gamma(color, 0.13);
    let (button, fill, border) = match state {
        ClipState::Empty => (
            Button::new(""),
            tokens::GROUND,
            Stroke::new(tokens::STROKE_WIDTH, tokens::CONTROL_SHADOW.color),
        ),
        ClipState::Stopped => (
            Button::new((Icon::Play.text().color(color), name)),
            resting,
            Stroke::NONE,
        ),
        ClipState::Playing => (
            Button::new((Icon::Play.text().color(color), name)),
            tokens::RAISED.lerp_to_gamma(color, 0.27),
            Stroke::NONE,
        ),
        ClipState::Queued => (
            Button::new((name, "Queued")),
            resting,
            Stroke::new(tokens::STROKE_WIDTH, color),
        ),
        ClipState::Locked => (
            Button::new((Icon::Lock.text(), name)),
            resting,
            Stroke::NONE,
        ),
        ClipState::Preview => (
            Button::new((Icon::Preview.text().color(tokens::AGENT_TEXT), name)),
            tokens::RAISED.lerp_to_gamma(tokens::AGENT, 0.09),
            Stroke::new(tokens::STROKE_WIDTH, tokens::AGENT),
        ),
    };
    let width = ui
        .available_width()
        .clamp(tokens::BUTTON_HEIGHT, tokens::CLIP_WIDTH);
    let button = button
        .fill(fill)
        .min_size(vec2(width, tokens::CLIP_HEIGHT))
        .stroke(border);
    let response = if state == ClipState::Empty {
        named(ui, id, name, |ui| {
            let response = ui.add(button.corner_radius(tokens::RADIUS_MEDIUM));
            outline(ui, &response, tokens::RADIUS_MEDIUM);
            response
        })
    } else {
        press(ui, id, name, button, tokens::RADIUS_MEDIUM)
    };
    if state == ClipState::Empty {
        let marker =
            egui::Rect::from_center_size(response.rect.center(), Vec2::splat(tokens::SPACE_SM));
        ui.painter().rect_stroke(
            marker,
            tokens::RADIUS_MARKER,
            Stroke::new(tokens::HAIRLINE, tokens::LINE_STRONG),
            StrokeKind::Inside,
        );
    }
    if state == ClipState::Playing {
        let inner = response.rect.shrink(tokens::SPACE_XS);
        ui.painter().line_segment(
            [inner.left_bottom(), inner.right_bottom()],
            Stroke::new(tokens::STROKE_WIDTH, color),
        );
    }
    response
        .ctx
        .accesskit_node_builder(response.id, |node| node.set_value(state.description()));
    response
}

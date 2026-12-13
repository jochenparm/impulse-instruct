//! Modulation belongs under its device. A hidden knob has no cable until it scrolls into view.

use super::{
    Actions, Chain, Device, Parameters, Place, card, devices, identify, kit, modulation, prefix,
    tokens as t,
};
use crate::model::{ModTarget, Modulator};
use egui::{Color32, FontId, Pos2, Rect, ScrollArea, Sense, Shape, Stroke, Ui, pos2, vec2};

/// Leave space for the first row. Further modulators scroll with the chain.
pub(super) fn height(devices: &[Device]) -> f32 {
    let control = if devices.iter().any(|d| !d.modulators.is_empty()) {
        t::SPACE_XXXL + t::CAPTION + 2.0 * t::SPACE_LG
    } else {
        t::BUTTON_HEIGHT
    };
    t::SPACE_LG + control
}

pub(super) fn show(
    ui: &mut Ui,
    chain: &Chain<'_>,
    device: &Device,
    bank: Option<&Parameters>,
    origins: &[(u32, Pos2)],
    status: Rect,
    actions: &mut Actions,
) {
    let name = prefix(device.place);
    let insert = match device.place {
        Place::Instrument(_) => None,
        Place::Insert(id) => Some(id),
    };
    ui.add_space(t::SPACE_SM);
    if device.modulators.is_empty() {
        let Some(bank) = bank else { return };
        if !bank.info.iter().any(|p| p.automatable && p.max > p.min) {
            return;
        }
        let epoch = chain.view.epoch();
        let id = format!("{name}.mod.add");
        ui.push_id(
            (&id, epoch, chain.track.id, chain.view.session.project.rev),
            |ui| {
                let button = add_button(ui, &id, chain.color);
                egui::Popup::menu(&button).show(|ui| {
                    ui.label("Modulate a parameter");
                    let params: Vec<_> = bank
                        .info
                        .iter()
                        .filter(|p| p.automatable && p.max > p.min)
                        .collect();
                    ScrollArea::vertical()
                        .max_height(ui.ctx().content_rect().height() * 0.5)
                        .show_rows(ui, t::BUTTON_HEIGHT, params.len(), |ui, rows| {
                            for p in &params[rows] {
                                let target = ModTarget::Param { insert, id: p.id };
                                let owner = modulation::Owner::of(chain.track, target);
                                let row = kit::button(ui, &format!("{id}.{}", p.id), &p.name);
                                if kit::clicked_on(&row, (epoch, owner, target)) {
                                    let value = bank.current(p.id).unwrap_or(p.value);
                                    actions.modulation = Some(modulation::Edit::parameter(
                                        chain.track,
                                        device,
                                        p.id,
                                        p.name.clone(),
                                        devices::parameter_range(p, value),
                                    ));
                                    ui.close();
                                }
                            }
                        });
                });
            },
        );
        return;
    }
    let top = ui.cursor().top();
    for (index, (param, m)) in device.modulators.iter().enumerate() {
        let label = bank
            .and_then(|b| b.get(*param))
            .map_or_else(|| format!("parameter {param}"), |p| p.name.clone());
        let target = ModTarget::Param { insert, id: *param };
        let owner = modulation::Owner::of(chain.track, target);
        let response = card::modulator(ui, &format!("{name}.mod.{param}"), &label, m, chain.color);
        if let Some((_, point)) = origins.iter().find(|(id, _)| id == param) {
            let path = cable(*point, status, top, response.rect, index);
            ui.painter()
                .circle_filled(*path.last().unwrap(), t::SPACE_XS, chain.color);
            ui.painter()
                .add(Shape::line(path, Stroke::new(t::STROKE_WIDTH, chain.color)));
        }
        if kit::clicked_on(&response, (chain.view.epoch(), owner, target, m.clone())) {
            actions.modulation = Some(modulation::Edit::parameter(
                chain.track,
                device,
                *param,
                label,
                m.clone(),
            ));
        }
    }
}

/// Run between columns of knobs, around the status pill and outside any
/// earlier modulation cards on this device.
fn cable(from: Pos2, status: Rect, top: f32, card: Rect, index: usize) -> Vec<Pos2> {
    let gutter = from.x + t::SPACE_LG;
    let mut path = vec![from, pos2(gutter, from.y)];
    let clear = gutter
        .min(status.left() - t::SPACE_XS)
        .min(card.right() - t::SPACE_LG);
    if clear < gutter {
        let bend = status.top() - t::SPACE_XS;
        path.extend([pos2(gutter, bend), pos2(clear, bend)]);
    }
    if index == 0 {
        path.push(pos2(clear, card.top()));
    } else {
        let above = top - t::SPACE_XS;
        let right = card.right() + t::SPACE_LG;
        path.extend([
            pos2(clear, above),
            pos2(right, above),
            pos2(right, card.center().y),
            card.right_center(),
        ]);
    }
    path
}

fn add_button(ui: &mut Ui, id: &str, color: Color32) -> egui::Response {
    let (rect, button) =
        ui.allocate_exact_size(vec2(t::DEVICE_ADD_WIDTH, t::BUTTON_HEIGHT), Sense::click());
    let ink = if button.hovered() || button.has_focus() {
        color
    } else {
        t::TEXT_MUTED
    };
    kit::dashed(
        ui,
        rect,
        if button.hovered() {
            color
        } else {
            t::LINE_STRONG
        },
    );
    ui.painter().text(
        rect.left_center() + egui::Vec2::X * t::SPACE_XL,
        egui::Align2::CENTER_CENTER,
        "+",
        FontId::proportional(t::HEADING),
        ink,
    );
    let trace = Rect::from_min_max(
        rect.min + vec2(t::SPACE_XXXL, t::SPACE_SM),
        rect.max - vec2(t::SPACE_LG, t::SPACE_SM),
    );
    let points = card::waveform(&Modulator::default(), trace, ui.ctx().pixels_per_point());
    ui.painter()
        .add(Shape::line(points, Stroke::new(t::STROKE_WIDTH, ink)));
    button.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Add modulation"));
    identify(&button, id, "Add modulation");
    button.on_hover_text("Add modulation")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_knobs_connect_around_the_status_and_earlier_modulators() {
        let first = Rect::from_min_max(pos2(0.0, 280.0), pos2(236.0, 360.0));
        let second = first.translate(egui::Vec2::Y * 88.0);
        for left in [154.0, 242.0] {
            let status = Rect::from_min_max(pos2(left, 228.0), pos2(310.0, 254.0));
            for col in 0..4 {
                let knob = pos2(64.0 + 77.0 * col as f32, 63.0);
                for (i, card) in [first, second].into_iter().enumerate() {
                    let line = cable(knob, status, first.top(), card, i);
                    assert_eq!(line[0], knob);
                    assert!(card.contains(*line.last().unwrap()));
                    for pair in line.windows(2) {
                        let segment = Rect::from_two_pos(pair[0], pair[1]);
                        assert!(!segment.intersects(status));
                        assert!(i == 0 || !segment.intersects(first));
                    }
                }
            }
        }
    }
}

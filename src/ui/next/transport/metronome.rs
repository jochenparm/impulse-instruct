//! The musician's click and recording lead-in.
use super::{kit, probe, tokens as t};
use crate::engine::metronome::{Metronome, Progress};
use egui::{ComboBox, Popup, PopupCloseBehavior, Response, Sense, Slider, Stroke, Ui, vec2};
use std::sync::atomic::Ordering::Relaxed;

const COUNTS: [&str; 3] = ["Off", "1 bar", "2 bars"];

pub(super) fn button(ui: &mut Ui, click: &Metronome, compact: bool) {
    let enabled = click.enabled.load(Relaxed);
    let response = kit::selection(ui, "transport.metronome", "Metronome", "".into(), enabled);
    symbol(ui, &response, enabled);
    if response.clicked() {
        click.enabled.store(!enabled, Relaxed);
    }

    let held = response.is_pointer_button_down_on()
        && ui.input(|i| !i.pointer.could_any_button_be_click());
    let open = held
        || response.secondary_clicked()
        || (response.has_focus()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)));
    let popup = Popup::from_response(&response)
        .open_memory(open.then_some(egui::SetOpenCommand::Bool(true)))
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside);
    if popup.show(|ui| settings(ui, click, compact)).is_none() {
        response.on_hover_ui(|ui| settings(ui, click, compact));
    }
}

fn symbol(ui: &Ui, button: &Response, enabled: bool) {
    let ink = if enabled { t::GROUND } else { t::TEXT };
    let pen = Stroke::new(t::STROKE_WIDTH, ink);
    let p = |x, y| button.rect.center() + vec2(x, y) * t::ICON_SIZE;
    ui.painter().add(egui::Shape::closed_line(
        vec![p(-0.4, 0.4), p(-0.1, -0.45), p(0.1, -0.45), p(0.4, 0.4)],
        pen,
    ));
    ui.painter().line_segment([p(0., 0.2), p(0.5, -0.4)], pen);
}

fn settings(ui: &mut Ui, click: &Metronome, compact: bool) {
    ui.strong("Metronome");
    for (name, id, setting, range) in [
        (
            "Volume",
            "transport.metronome.volume",
            &click.volume,
            -48..=0,
        ),
        (
            "Accent",
            "transport.metronome.accent",
            &click.accent,
            0..=12,
        ),
    ] {
        ui.horizontal(|ui| {
            ui.label(name);
            let mut db = setting.load(Relaxed);
            let slider = kit::slider(ui, Slider::new(&mut db, range).suffix(" dB"), t::HEAT)
                .accessible_name(name);
            probe::identify(&slider, id);
            if slider.changed() {
                setting.store(db, Relaxed);
            }
        });
    }
    if compact {
        ui.horizontal(|ui| {
            ui.label("Count-in");
            for (i, label) in COUNTS.into_iter().enumerate() {
                let id = format!("transport.count_in.{i}");
                if kit::pill(ui, &id, label, click.count_bars() == i as u8).clicked() {
                    click.set_count_bars(i as u8);
                }
            }
        });
    }
    ui.weak("Monitor only");
}

pub(super) fn count_bars(ui: &mut Ui, click: &Metronome) {
    let mut bars = click.count_bars();
    let picker = ComboBox::from_id_salt("transport.count_in")
        .width(t::BUTTON_HEIGHT * 2.)
        .selected_text(COUNTS[usize::from(bars)])
        .show_ui(ui, |ui| {
            for (i, label) in COUNTS.into_iter().enumerate() {
                let item = ui.selectable_value(&mut bars, i as u8, label);
                probe::identify(&item, &format!("transport.count_in.{i}"));
                if item.changed() {
                    click.set_count_bars(bars);
                }
            }
        });
    probe::identify(
        &picker.response.accessible_name("Count-in"),
        "transport.count_in",
    );
}

pub(super) fn progress(ui: &mut Ui, p: Progress) {
    kit::stat(ui, "Count-in", |ui| {
        let name = format!(
            "Bar {} of {}, beat {} of {}",
            p.bar, p.bars, p.beat, p.beats
        );
        let id = "transport.count_in.progress";
        if p.beats > 8 {
            probe::identify(
                &ui.label(format!("{}/{} · {}/{}", p.bar, p.bars, p.beat, p.beats))
                    .accessible_name(name),
                id,
            );
            return;
        }
        let step = t::HISTORY_DOT_SIZE + t::SPACE_XS;
        let (rect, dots) =
            ui.allocate_exact_size(vec2(step * f32::from(p.beats), t::BODY), Sense::hover());
        for i in 0..p.beats {
            let at = rect.left_center() + egui::Vec2::X * ((f32::from(i) + 0.5) * step);
            let color = if i < p.beat { t::HEAT } else { t::LINE_STRONG };
            ui.painter()
                .circle_filled(at, t::HISTORY_DOT_SIZE * 0.5, color);
        }
        dots.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &name));
        probe::identify(&dots, id);
    });
}

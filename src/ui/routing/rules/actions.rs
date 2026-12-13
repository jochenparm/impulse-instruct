//! MIDI action chips use the same zero-based channel numbers as the rule engine.
use super::{
    Icon, Popup, Sense, Stroke, Ui, chip, edit, key_name, kit, probe, range_control, tokens, vec2,
};
use crate::model::routing::{Action, Msg};
use egui::{DragValue, pos2};

fn label(action: &Action) -> String {
    match action {
        Action::Drop => "Drop".into(),
        Action::Channel { channel } => format!("To channel {}", channel + 1),
        Action::Transpose { semitones } => format!("Transpose {semitones:+}"),
        Action::MapNote { from, to } => format!("Map {} → {}", key_name(*from), key_name(*to)),
        Action::Velocity { min, max, .. } => format!("Velocity {min}–{max}"),
        Action::ToControl { controller } => format!("To controller {controller}"),
        Action::ToNote { key } => format!("To note {}", key_name(*key)),
        Action::ToPitchBend => "To pitch bend".into(),
        Action::ToProgram => "To program".into(),
        Action::ToNrpn { parameter } => format!("To NRPN {parameter}"),
        Action::Emit { message } => format!("Also send {}", crate::ui::monitor::describe(message)),
    }
}

fn channel(ui: &mut Ui, value: &mut u8) {
    let mut display = *value + 1;
    if ui
        .add(
            DragValue::new(&mut display)
                .range(1..=16)
                .prefix("Channel "),
        )
        .changed()
    {
        *value = display - 1;
    }
}

fn byte(ui: &mut Ui, name: &str, value: &mut u8) {
    ui.add(
        DragValue::new(value)
            .range(0..=127)
            .prefix(format!("{name} ")),
    );
}

fn emit(ui: &mut Ui, message: &mut Msg) {
    let ch = message.channel().unwrap_or_default();
    ui.menu_button("Message type", |ui| {
        for (name, value) in [
            (
                "Note on",
                Msg::NoteOn {
                    channel: ch,
                    key: 60,
                    velocity: 100,
                },
            ),
            (
                "Note off",
                Msg::NoteOff {
                    channel: ch,
                    key: 60,
                    velocity: 0,
                },
            ),
            (
                "Controller",
                Msg::Control {
                    channel: ch,
                    controller: 1,
                    value: 64,
                },
            ),
            (
                "Program",
                Msg::Program {
                    channel: ch,
                    program: 0,
                },
            ),
            (
                "Aftertouch",
                Msg::ChannelPressure {
                    channel: ch,
                    value: 64,
                },
            ),
            (
                "Key pressure",
                Msg::PolyPressure {
                    channel: ch,
                    key: 60,
                    value: 64,
                },
            ),
            (
                "Pitch bend",
                Msg::PitchBend {
                    channel: ch,
                    value: 0,
                },
            ),
            ("Clock", Msg::Clock),
            ("Start", Msg::Start),
            ("Stop", Msg::Stop),
            ("Continue", Msg::Continue),
            ("Song position", Msg::SongPosition { sixteenths: 0 }),
        ] {
            if ui.button(name).clicked() {
                *message = value;
                ui.close();
            }
        }
    });
    if let Some(mut ch) = message.channel() {
        channel(ui, &mut ch);
        *message = message.on_channel(ch);
    }
    match message {
        Msg::NoteOn { key, velocity, .. } | Msg::NoteOff { key, velocity, .. } => {
            byte(ui, "Key", key);
            byte(ui, "Velocity", velocity);
        }
        Msg::Control {
            controller, value, ..
        } => {
            byte(ui, "Controller", controller);
            byte(ui, "Value", value);
        }
        Msg::PolyPressure { key, value, .. } => {
            byte(ui, "Key", key);
            byte(ui, "Pressure", value);
        }
        Msg::ChannelPressure { value, .. } => byte(ui, "Pressure", value),
        Msg::Program { program, .. } => byte(ui, "Program", program),
        Msg::PitchBend { value, .. } => {
            ui.add(DragValue::new(value).range(-8192..=8191).prefix("Bend "));
        }
        Msg::SongPosition { sixteenths } => {
            ui.add(
                DragValue::new(sixteenths)
                    .range(0..=16383)
                    .prefix("Sixteenths "),
            );
        }
        Msg::Start | Msg::Stop | Msg::Continue | Msg::Clock => {}
    }
}

fn velocity(ui: &mut Ui, id: &str, min: &mut u8, max: &mut u8, gamma: &mut f32) {
    range_control(ui, id, min, max);
    let (rect, r) = ui.allocate_exact_size(
        vec2(ui.available_width(), tokens::MONITOR_TIME),
        Sense::click_and_drag(),
    );
    let plot = rect.shrink(tokens::SPACE_SM);
    if let Some(p) = r.interact_pointer_pos() {
        let y = ((plot.bottom() - p.y) / plot.height()).clamp(0.001, 0.99);
        *gamma = y.log(0.5).clamp(0.05, 8.0);
    }
    ui.painter()
        .rect_filled(rect, tokens::RADIUS_INNER, tokens::GROUND);
    let point = |input: f32| {
        pos2(
            plot.left() + plot.width() * input,
            plot.bottom() - plot.height() * input.powf(*gamma),
        )
    };
    let points = (0..=64).map(|i| point(i as f32 / 64.)).collect();
    ui.painter().add(egui::Shape::line(
        points,
        Stroke::new(tokens::STROKE_WIDTH, tokens::TRACKS[7].1),
    ));
    ui.painter()
        .circle_filled(point(0.5), tokens::SPACE_SM, tokens::TEXT);
    probe::identify(
        &r.accessible_name("Drag to shape velocity"),
        &format!("{id}.curve"),
    );
    probe::identify(
        &ui.add(
            DragValue::new(gamma)
                .range(0.01..=100.)
                .speed(0.01)
                .prefix("Curve "),
        ),
        &format!("{id}.gamma"),
    );
}

pub(super) fn show(ui: &mut Ui, id: &str, actions: &mut Vec<Action>) {
    let mut remove = None;
    for (i, action) in actions.iter_mut().enumerate() {
        let key = format!("{id}.action.{i}");
        let button = chip(ui, &key, &label(action), true);
        edit(&button, |ui| {
            ui.strong(label(action));
            match action {
                Action::Drop | Action::ToPitchBend | Action::ToProgram => (),
                Action::Transpose { semitones } => {
                    probe::identify(
                        &ui.add(
                            DragValue::new(semitones)
                                .range(-127..=127)
                                .suffix(" semitones"),
                        ),
                        &format!("{key}.transpose"),
                    );
                }
                Action::Channel { channel: ch } => channel(ui, ch),
                Action::MapNote { from, to } => {
                    byte(ui, "From", from);
                    byte(ui, "To", to);
                }
                Action::ToControl { controller } => byte(ui, "Controller", controller),
                Action::ToNote { key } => byte(ui, "Note", key),
                Action::ToNrpn { parameter } => {
                    ui.add(
                        DragValue::new(parameter)
                            .range(0..=16383)
                            .prefix("Parameter "),
                    );
                }
                Action::Velocity { min, max, gamma } => velocity(ui, &key, min, max, gamma),
                Action::Emit { message } => emit(ui, message),
            }
            if kit::button(ui, &format!("{key}.remove"), "Remove action").clicked() {
                remove = Some(i);
                ui.close();
            }
        });
    }
    if let Some(i) = remove {
        actions.remove(i);
    }
    let add = kit::icon_action(ui, &format!("{id}.then"), "Add action", Icon::Add);
    Popup::menu(&add).show(|ui| {
        for (name, action) in [
            ("Transpose", Action::Transpose { semitones: 12 }),
            (
                "Velocity",
                Action::Velocity {
                    min: 1,
                    max: 127,
                    gamma: 1.,
                },
            ),
            ("Channel", Action::Channel { channel: 0 }),
            ("Map note", Action::MapNote { from: 36, to: 38 }),
            ("To controller", Action::ToControl { controller: 74 }),
            ("To note", Action::ToNote { key: 60 }),
            ("To pitch bend", Action::ToPitchBend),
            ("To program", Action::ToProgram),
            ("To NRPN", Action::ToNrpn { parameter: 0 }),
            (
                "Also send",
                Action::Emit {
                    message: Msg::Control {
                        channel: 0,
                        controller: 1,
                        value: 64,
                    },
                },
            ),
            ("Drop", Action::Drop),
        ] {
            if kit::button(ui, &format!("{id}.then.{name}"), name).clicked() {
                actions.push(action);
                ui.close();
            }
        }
    });
}

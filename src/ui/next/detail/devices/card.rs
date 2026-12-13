//! The pieces of the chain around the parameters: a device's header and
//! status, arrows, the add tile, modulator cards and the chain's latency.

use super::{Chain, Device, Gesture, Place, devices, identify, kit, parameters, tokens};
use crate::{
    engine::supervisor::{SlotKey, SlotState, StripInfo},
    model::{
        Modulator, PPQ, StripRef, Track, TrackId, mixer::InsertInstance, modulation::NoteGate,
        modulation::Shape,
    },
    ui::next::kit::icon::Icon,
};
use egui::{
    Align, Button, FontId, Frame, Layout, Response, RichText, ScrollArea, Sense, Shape as Paint,
    Stroke, StrokeKind, Ui, pos2, vec2,
};
use std::sync::Arc;

// Keep both ends of a full MIDI CC range clear of the row label.
const MODULATOR_WIDTH: f32 = tokens::DEVICE_CARD_WIDTH - 2.0 * tokens::SPACE_XXL;

fn mono(text: impl Into<String>) -> RichText {
    RichText::new(text).font(FontId::new(tokens::CAPTION, kit::font::numeric_medium()))
}

fn caption(text: impl Into<String>) -> RichText {
    RichText::new(text)
        .size(tokens::CAPTION)
        .color(tokens::TEXT_MUTED)
}

/// A muted label at the left, its value in mono at the right.
fn row(ui: &mut Ui, label: &str, value: &str) {
    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = tokens::CAPTION + tokens::SPACE_XS;
        ui.horizontal(|ui| {
            ui.label(caption(label));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(egui::Label::new(mono(value)).truncate());
            });
        });
    });
}

/// A menu behind a round glyph button, shaped like the kit's icon buttons.
fn menu(ui: &mut Ui, text: RichText, content: impl FnOnce(&mut Ui)) -> Response {
    let button = Button::new(text)
        .fill(tokens::CONTROL)
        .stroke(Stroke::NONE)
        .corner_radius(tokens::RADIUS_PILL)
        .min_size(egui::Vec2::splat(tokens::BUTTON_HEIGHT));
    ui.scope(|ui| {
        ui.spacing_mut().button_padding = egui::Vec2::ZERO;
        egui::containers::menu::MenuButton::from_button(button)
            .ui(ui, content)
            .0
    })
    .inner
}

pub(super) fn arrow(ui: &mut Ui, height: f32) {
    ui.add_sized(
        vec2(tokens::SPACE_MD, height),
        egui::Label::new(Icon::Expand.text().color(tokens::TEXT_MUTED)),
    );
}

/// A slot number and plugin name can both be reused after Undo. A button
/// press belongs to the allocation shown, including the direction of Bypass.
#[derive(Clone, PartialEq)]
struct Target {
    track: TrackId,
    place: Place,
    instance: InsertInstance,
    bypass: bool,
}

impl Target {
    fn on(track: &Track, place: Place) -> Option<Self> {
        let (instance, bypass) = match place {
            Place::Instrument(_) => {
                let instrument = track.instrument.as_ref()?;
                (instrument.instance(), instrument.bypass)
            }
            Place::Insert(id) => {
                let effect = track.inserts.iter().find(|i| i.id == id)?;
                (effect.instance(), effect.bypass)
            }
        };
        Some(Self {
            track: track.id,
            place,
            instance,
            bypass,
        })
    }

    fn guard(&self) -> impl Fn(&crate::model::Project) -> bool + use<> {
        let shown = self.clone();
        move |project| {
            project
                .track(shown.track)
                .and_then(|track| Self::on(track, shown.place))
                .as_ref()
                == Some(&shown)
        }
    }

    fn submit(&self, chain: &Chain<'_>, gesture: Option<Gesture>) {
        let Some(gesture) = gesture else { return };
        drop(chain.handle.submit_checked(
            chain.view.epoch(),
            gesture.transaction(),
            "The device changed",
            self.guard(),
        ));
    }
}

pub(super) fn header(
    ui: &mut Ui,
    chain: &Chain<'_>,
    d: &Device,
    name: &str,
    (index, len): (usize, usize),
    params: &mut parameters::Panel,
    presets: &mut super::presets::Presets,
) {
    let status = status_of(chain, d);
    let Some(target) = Target::on(chain.track, d.place) else {
        return;
    };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = tokens::SPACE_XS;
        if let Place::Insert(insert) = d.place {
            let grip = ui
                .add_sized(
                    vec2(tokens::ICON_SIZE, tokens::BUTTON_HEIGHT),
                    egui::Label::new(Icon::Grip.text().color(tokens::TEXT_MUTED))
                        .sense(Sense::drag()),
                )
                .on_hover_cursor(egui::CursorIcon::Grab)
                .on_hover_text("Drag to move this device");
            identify(&grip, &format!("{name}.grip"), &format!("Move {}", d.name));
            grip.dnd_set_drag_payload(insert);
        }
        let button = kit::icon_button(
            ui,
            &format!("{name}.bypass"),
            "Bypass",
            Icon::Power,
            d.bypass,
        );
        if kit::clicked_on(&button, (chain.view.epoch(), target.clone())) {
            target.submit(chain, devices::bypass(&chain.engine.registry, d));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            options(ui, chain, d, name, (index, len), &target);
            editor(ui, chain, d, name, status, &target);
            params.all_button(ui, d);
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let ink = if d.bypass {
                    tokens::TEXT_MUTED
                } else {
                    tokens::TEXT
                };
                ui.vertical(|ui| {
                    // Leave the format badge its room when a long name is cut short.
                    ui.set_max_width(ui.available_width() - tokens::SPACE_XXXL - tokens::SPACE_SM);
                    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                    ui.spacing_mut().interact_size.y = tokens::CAPTION;
                    let title = ui.add(
                        egui::Label::new(RichText::new(&d.name).strong().color(ink))
                            .truncate()
                            .sense(Sense::click_and_drag()),
                    );
                    identify(&title, &format!("{name}.title"), &d.name);
                    if let Place::Insert(insert) = d.place {
                        title.dnd_set_drag_payload(insert);
                    }
                    if let (Some(sup), Some(info)) = (&chain.engine.supervisor, status)
                        && info.state == SlotState::Running
                    {
                        presets.show(ui, name, sup, info, chain.view.epoch(), &target.instance);
                    }
                });
                let format = d.plugin.split(':').next().unwrap_or_default();
                kit::format_badge(ui, &format!("{name}.format"), &format.to_uppercase());
            });
        });
    });
}

fn status_of<'a>(chain: &Chain<'a>, d: &Device) -> Option<&'a StripInfo> {
    chain
        .slots
        .iter()
        .find(|s| s.slot == d.place.slot() && s.plugin == d.plugin)
}

// A relative move needs the same neighbours at press, release and apply.
#[derive(Clone)]
struct Order(Arc<Track>);

impl PartialEq for Order {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || super::same_chain(&self.0, &other.0)
    }
}

fn options(
    ui: &mut Ui,
    chain: &Chain<'_>,
    d: &Device,
    name: &str,
    (index, len): (usize, usize),
    target: &Target,
) {
    let epoch = chain.view.epoch();
    let menu = menu(ui, Icon::More.text(), |ui| {
        let strip = StripRef::Track {
            track: chain.track.id,
        };
        if let Place::Insert(insert) = d.place {
            for (suffix, label, at) in [
                ("up", "Move earlier", index.saturating_sub(1)),
                ("down", "Move later", (index + 2).min(len)),
            ] {
                let gesture = devices::move_insert(
                    &chain.view.session.project,
                    &chain.engine.registry,
                    strip,
                    insert,
                    at,
                );
                let button = ui
                    .add_enabled_ui(gesture.is_some(), |ui| {
                        kit::button(ui, &format!("{name}.{suffix}"), label)
                    })
                    .inner;
                if kit::clicked_on(
                    &button,
                    (epoch, target.clone(), at, Order(chain.track.clone())),
                ) {
                    chain.install(gesture);
                    ui.close();
                }
            }
        }
        let remove = kit::button(ui, &format!("{name}.remove"), "Remove device");
        if kit::clicked_on(&remove, (epoch, target.clone())) {
            target.submit(
                chain,
                devices::remove(&chain.view.session.project, &chain.engine.registry, d),
            );
            ui.close();
        }
    });
    identify(&menu, &format!("{name}.options"), "Device options");
}

fn editor(
    ui: &mut Ui,
    chain: &Chain<'_>,
    d: &Device,
    name: &str,
    status: Option<&StripInfo>,
    target: &Target,
) {
    let (Some(sup), Some(info)) = (&chain.engine.supervisor, status) else {
        return;
    };
    let epoch = chain.view.epoch();
    if info.state == SlotState::Running && d.has_editor {
        let open = !info.editor;
        let label = if open { "Open editor" } else { "Close editor" };
        let button = kit::icon_button(
            ui,
            &format!("{name}.editor"),
            label,
            Icon::OpenEditor,
            info.editor,
        );
        if kit::clicked_on(&button, (epoch, target.clone(), info.pid, open)) {
            let sup = sup.clone();
            let device = info.clone();
            std::thread::spawn(move || {
                if let Err(why) = sup.slot_editor_for(device, epoch, open) {
                    log::warn!("device editor: {why}");
                }
            });
        }
    } else if matches!(info.state, SlotState::Failed | SlotState::Crashed)
        && kit::clicked_on(
            &kit::button(ui, &format!("{name}.reload"), "Reload"),
            (epoch, target.clone(), info.pid),
        )
    {
        let sup = sup.clone();
        let device = info.clone();
        std::thread::spawn(move || {
            if let Err(why) = sup.slot_reload_for(device, epoch) {
                log::warn!("device reload: {why}");
            }
        });
    }
}

/// The plugin's state at the foot of its card.
pub(super) fn status(ui: &mut Ui, chain: &Chain<'_>, d: &Device, name: &str) -> Response {
    let status = status_of(chain, d);
    let mut text = match status {
        Some(info) if d.bypass && info.state == SlotState::Running => "Bypassed".into(),
        Some(info) => format!("{:?} · {} frames", info.state, info.latency),
        None if !d.installed => "Plugin not installed".into(),
        None if chain.engine.supervisor.is_none() => "Audio offline".into(),
        None => "Waiting for plugin".into(),
    };
    let mut color = match status.map(|s| s.state) {
        Some(SlotState::Running) if !d.bypass => tokens::METER_SAFE,
        Some(SlotState::Failed | SlotState::Crashed) => tokens::METER_CLIP,
        None if !d.installed => tokens::METER_CLIP,
        _ => tokens::TEXT_MUTED,
    };
    if let Some(info) = status {
        if info.late {
            text.push_str(" · Late");
            color = tokens::METER_HOT;
        }
        if let Some(why) = &info.message {
            text.push_str(" · ");
            text.push_str(why);
        }
    }
    let pill = |ui: &mut Ui| kit::status_pill(ui, &format!("{name}.status"), &text, color);
    let Place::Insert(id) = d.place else {
        return pill(ui);
    };
    let Some(effect) = chain
        .track
        .inserts
        .iter()
        .find(|i| i.id == id && !i.midi_effect)
    else {
        return pill(ui);
    };
    if !status.is_some_and(|s| s.state == SlotState::Running && !s.late && s.message.is_none()) {
        return pill(ui);
    }
    let key = chain
        .keys
        .iter()
        .find(|k| k.insert == id && k.instance == effect.instance());
    // Keep the modulation cable clear of both the input and status pill.
    let row = ui
        .allocate_ui_with_layout(
            vec2(ui.available_width(), tokens::SPACE_XL),
            Layout::right_to_left(Align::Center),
            |ui| {
                ui.spacing_mut().interact_size.y = tokens::SPACE_XL;
                let status = pill(ui);
                let input =
                    crate::ui::next::sidechain::button(ui, chain.handle, chain.view, effect, key);
                identify(&input, &format!("{name}.sidechain"), "Sidechain");
                status.union(input)
            },
        )
        .inner;
    match (key, effect.sidechain) {
        (Some(key), Some(route)) => row.union(crate::ui::next::sidechain::summary(
            ui,
            &chain.view.session.project,
            route,
            key,
        )),
        _ => row,
    }
}

/// The recessed end of the chain: drop a plugin here, or pick one.
pub(super) fn add_tile(ui: &mut Ui, chain: &Chain<'_>, height: f32) -> Response {
    let (rect, end) =
        ui.allocate_exact_size(vec2(tokens::DEVICE_ADD_WIDTH, height), Sense::hover());
    let epoch = chain.view.epoch();
    let track = chain.track.id;
    let add = ui.interact(rect, end.id.with((epoch, track)), Sense::click());
    let color = if add.hovered() || add.has_focus() {
        chain.color
    } else {
        tokens::LINE_STRONG
    };
    kit::dashed(ui, rect, color);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "+",
        FontId::proportional(tokens::HEADING),
        tokens::TEXT_MUTED,
    );
    add.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Add device"));
    identify(&add, "device.add", "Add device");
    let add = add.on_hover_text("Choose a device or drop one from the library");
    egui::Popup::menu(&add).show(|ui| {
        ScrollArea::vertical()
            .max_height(ui.ctx().content_rect().height() * 0.6)
            .show(ui, |ui| {
                for entry in chain.engine.registry.list().iter() {
                    let id = format!("device.add.{}", entry.key);
                    let name = format!(
                        "{} · {}",
                        entry.desc.name,
                        crate::engine::registry::format_name(entry.format)
                    );
                    let button = kit::button(ui, &id, &name);
                    if kit::clicked_on(&button, (epoch, track, chain.view.session.project.rev, id))
                    {
                        chain.install(devices::drop_on_track(
                            &chain.view.session.project,
                            &chain.engine.registry,
                            track,
                            &entry.key,
                        ));
                        ui.close();
                    }
                }
            });
    });
    end.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Group, end.enabled(), "End of device chain")
    });
    identify(&end, "device.chain.end", "End of device chain");
    add
}

/// The delay the track's running plugins add, in frames.
pub(super) fn latency(track: &crate::model::Track, slots: &[StripInfo]) -> u32 {
    let instrument = track.instrument.as_ref().is_some_and(|i| !i.bypass);
    slots
        .iter()
        .filter(|s| s.state == SlotState::Running)
        .filter(|s| match s.slot {
            SlotKey::Instrument { track: t } => t == track.id && instrument,
            SlotKey::Insert { insert } => track
                .inserts
                .iter()
                .any(|i| i.id == insert && !i.bypass && (!i.midi_effect || instrument)),
        })
        .map(|s| s.latency)
        .sum()
}

/// Two cycles of a periodic shape, or one envelope, as unit levels.
fn curve(m: &Modulator, points: usize) -> Vec<f64> {
    let unit = Modulator {
        min: 0.0,
        max: 1.0,
        ..m.clone()
    };
    let e = &m.envelope;
    let held = (f64::from(e.attack_ticks) + f64::from(e.decay_ticks)).max(1.0);
    let period = f64::from(m.period_ticks.max(1));
    let (span, gate) = match m.shape {
        Shape::Envelope => {
            let gate = NoteGate {
                triggered_at: 0.0,
                released_at: Some(held * 2.0),
            };
            (held * 2.0 + f64::from(e.release_ticks), Some(gate))
        }
        _ => (period * 2.0, None),
    };
    (0..points)
        .map(|i| unit.value_with_gate(span * i as f64 / (points - 1) as f64, gate))
        .collect()
}

pub(super) fn waveform(m: &Modulator, rect: egui::Rect, pixels_per_point: f32) -> Vec<egui::Pos2> {
    let point = |x: f32, value: f64| pos2(x, rect.bottom() - rect.height() * value as f32);
    if m.shape != Shape::Step || m.steps.is_empty() {
        let levels = curve(m, 48);
        return levels
            .iter()
            .enumerate()
            .map(|(i, v)| {
                point(
                    rect.left() + rect.width() * i as f32 / (levels.len() - 1) as f32,
                    *v,
                )
            })
            .collect();
    }

    let start = f64::from(rect.left() * pixels_per_point);
    let stop = f64::from(rect.right() * pixels_per_point);
    let width = stop - start;
    if width <= 0.0 {
        return Vec::new();
    }
    let count = m.steps.len() as f64;
    let mut line = Vec::new();
    if count <= width.ceil() {
        let x =
            |index: usize| egui::lerp(rect.left()..=rect.right(), (index as f64 / count) as f32);
        for (i, &v) in m.steps.iter().enumerate() {
            line.push(point(x(i), v));
            line.push(point(x(i + 1), v));
        }
        return line;
    }

    // A card can start and end partway through a physical pixel. Include each
    // step touching the visible part of that column and keep its extrema in order.
    let step_at = |pixel| (pixel - start) / width * count;
    let pixel_at = |i: usize| start + i as f64 / count * width;
    let x = |pixel: f64| {
        ((pixel / f64::from(pixels_per_point)) as f32).clamp(rect.left(), rect.right())
    };
    for column in start.floor() as i64..stop.ceil() as i64 {
        let left = start.max(column as f64);
        let right = stop.min(column as f64 + 1.0);
        let first = (step_at(left).floor() as usize).min(m.steps.len() - 1);
        let end = (step_at(right).ceil() as usize).clamp(first + 1, m.steps.len());
        let (mut low, mut high) = (first, first);
        for i in first + 1..end {
            if m.steps[i] < m.steps[low] {
                low = i;
            }
            if m.steps[i] > m.steps[high] {
                high = i;
            }
        }
        line.push(point(x(left), m.steps[first]));
        if low != high {
            for i in [low.min(high), low.max(high)] {
                let center = f64::midpoint(left.max(pixel_at(i)), right.min(pixel_at(i + 1)));
                line.push(point(x(center), m.steps[i]));
            }
        }
        line.push(point(x(right), m.steps[end - 1]));
    }
    line
}

/// A note value when the period is one, else beats or ticks.
fn period_text(ticks: u32) -> String {
    let whole = PPQ * 4;
    match ticks {
        0 => "0 ticks".into(),
        t if whole.is_multiple_of(t) => format!("1/{}", whole / t),
        t if (whole * 3 / 2).is_multiple_of(t) => format!("1/{} dotted", whole * 3 / 2 / t),
        t if t % PPQ == 0 => format!("{} beats", t / PPQ),
        t => format!("{t} ticks"),
    }
}

/// A modulator as a small card: its shape drawn, its rate and range, its target.
pub(super) fn modulator(
    ui: &mut Ui,
    id: &str,
    target: &str,
    m: &Modulator,
    color: egui::Color32,
) -> Response {
    let frame = Frame::new()
        .fill(tokens::RAISED)
        .shadow(tokens::CONTROL_SHADOW)
        .corner_radius(tokens::RADIUS_INNER)
        .inner_margin(tokens::SPACE_SM as i8)
        .show(ui, |ui| {
            ui.set_width(MODULATOR_WIDTH - tokens::SPACE_SM * 2.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.spacing_mut().interact_size.y = tokens::CAPTION + tokens::SPACE_XS;
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{:?}", m.shape)).strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        Frame::new()
                            .fill(tokens::CONTROL)
                            .corner_radius(tokens::RADIUS_PILL)
                            .inner_margin(egui::Margin::symmetric(
                                tokens::SPACE_SM as i8,
                                tokens::HAIRLINE as i8,
                            ))
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!("to {target}")).size(tokens::CAPTION),
                                    )
                                    .truncate(),
                                )
                            });
                    });
                });
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(
                        vec2(2.0 * tokens::SPACE_XXL, tokens::SPACE_XXXL),
                        Sense::hover(),
                    );
                    ui.painter()
                        .rect_filled(rect, tokens::RADIUS_INNER, tokens::GROUND);
                    let points = waveform(
                        m,
                        rect.shrink(tokens::SPACE_XS),
                        ui.ctx().pixels_per_point(),
                    );
                    ui.painter().add(Paint::line(
                        points,
                        Stroke::new(tokens::STROKE_WIDTH, color),
                    ));
                    ui.vertical(|ui| {
                        if m.shape != Shape::Envelope {
                            row(ui, "Rate", &period_text(m.period_ticks));
                        }
                        row(ui, "Range", &format!("{:.2} to {:.2}", m.min, m.max));
                    });
                });
            });
        });
    let name = format!("{:?} · {target}", m.shape);
    let r = ui.interact(
        frame.response.rect,
        ui.make_persistent_id(id),
        Sense::click(),
    );
    if r.hovered() {
        ui.painter().rect_stroke(
            r.rect,
            tokens::RADIUS_INNER,
            Stroke::new(tokens::HAIRLINE, tokens::LINE_STRONG),
            StrokeKind::Inside,
        );
    }
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, r.enabled(), &name));
    identify(&r, id, &name);
    r.on_hover_text("Edit modulator")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_refuses_the_same_plugin_reinstalled_before_the_command_lands() {
        use crate::command::{Command, Session};
        use crate::model::{Instrument, Role};

        let id = TrackId(0);
        let mut track = Track::new(id, "Bass".into(), Role::Other);
        track.instrument = Some(Instrument::new("A".into()));
        let old = Target::on(&track, Place::Instrument(id)).unwrap();
        track.instrument = Some(Instrument::new("A".into()));
        let new = Target::on(&track, Place::Instrument(id)).unwrap();
        track.name = "Lead".into();
        let mut session = Session::default();
        session.project.tracks.push(track.into());
        session.project.next_id = 1;
        let (handle, _clock, _) = crate::conductor::spawn(session, Box::new(|_| true));
        let remove = |target: Target| {
            let tx = Gesture {
                label: "Remove instrument".into(),
                cmds: vec![Command::SetInstrument {
                    track: id,
                    plugin: None,
                }],
            }
            .transaction();
            handle
                .submit_checked(
                    handle.view().epoch(),
                    tx,
                    "The device changed",
                    target.guard(),
                )
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
        };
        let rev = handle.view().session.project.rev;
        assert!(remove(old).is_err());
        assert_eq!(handle.view().session.project.rev, rev);
        remove(new).unwrap();
        let now = handle.view();
        assert!(now.session.project.track(id).unwrap().instrument.is_none());
        assert_eq!(now.session.project.rev, rev + 1);
    }

    #[test]
    fn a_sine_curve_rises_and_falls_twice_and_an_envelope_ends_silent() {
        let sine = curve(&Modulator::default(), 9);
        assert_eq!(sine.len(), 9);
        assert!(sine[0] < 0.01 && sine[2] > 0.99 && sine[4] < 0.01 && sine[6] > 0.99);
        let envelope = curve(
            &Modulator {
                shape: Shape::Envelope,
                min: 10.0,
                max: 20.0,
                ..Modulator::default()
            },
            16,
        );
        assert_eq!(envelope[0], 0.0);
        assert!(envelope.iter().all(|v| (0.0..=1.0).contains(v)));
        assert!(
            envelope.iter().any(|v| *v > 0.8),
            "the attack rises towards full"
        );
        assert!(envelope[15] < 0.01);
    }

    #[test]
    fn steps_hold_their_levels_until_the_next_step() {
        let line = step_line(vec![0.25, 1.0], 8.0);
        assert_eq!(
            line,
            [
                pos2(0.0, 0.75),
                pos2(4.0, 0.75),
                pos2(4.0, 0.0),
                pos2(8.0, 0.0)
            ]
        );
    }

    fn step_line(steps: Vec<f64>, width: f32) -> Vec<egui::Pos2> {
        let m = Modulator {
            shape: Shape::Step,
            steps,
            ..Default::default()
        };
        waveform(
            &m,
            egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(width, 1.0)),
            1.0,
        )
    }

    #[test]
    fn step_preview_preserves_a_single_pulse() {
        let mut steps = vec![0.0; 49];
        steps[24] = 1.0;
        let points = step_line(steps, 98.0);
        assert!(
            points
                .windows(2)
                .any(|p| p == [pos2(48.0, 0.0), pos2(50.0, 0.0)])
        );
    }

    #[test]
    fn subpixel_steps_keep_both_extremes_in_their_column() {
        let mut steps = vec![0.5; 1024];
        steps[513] = 1.0;
        steps[514] = 0.0;
        let line = step_line(steps, 8.0);
        let in_column = |y| line.iter().any(|p| (4.0..5.0).contains(&p.x) && p.y == y);
        assert!(in_column(0.0) && in_column(1.0));
        assert!(
            line.len() <= 4 * 8,
            "one column needs at most four vertices"
        );
    }

    #[test]
    fn subpixel_steps_follow_the_native_pixel_grid_and_keep_time_order() {
        let scale = 1.25;
        let rect = egui::Rect::from_min_max(pos2(0.6, 0.0), pos2(7.0, 1.0));
        // Physical x is 0.75 to 8.75. Both excursions fall inside
        // the clipped first pixel, before the boundary at physical x = 1.
        let mut steps = vec![0.5; 128];
        steps[1] = 1.0;
        steps[2] = 0.0;
        let m = Modulator {
            shape: Shape::Step,
            steps,
            ..Default::default()
        };
        let line = waveform(&m, rect, scale);
        let extrema: Vec<_> = line
            .iter()
            .filter(|p| p.y == 0.0 || p.y == 1.0)
            .map(|p| ((p.x * scale).floor() as u32, p.y))
            .collect();
        assert_eq!(extrema, [(0, 0.0), (0, 1.0)]);
        assert_eq!(line.first().unwrap().x, rect.left());
        assert_eq!(line.last().unwrap().x, rect.right());
        assert!(line.windows(2).all(|p| p[0].x <= p[1].x));
        // The clipped first and last columns meet the same integer-pixel grid
        // as the seven full columns between them.
        for boundary in 1..=8 {
            assert!(line.iter().any(|p| p.x * scale == boundary as f32));
        }
    }

    #[test]
    fn long_envelope_stages_do_not_overflow() {
        let mut long = Modulator {
            shape: Shape::Envelope,
            ..Modulator::default()
        };
        long.envelope.attack_ticks = u32::MAX;
        long.envelope.decay_ticks = u32::MAX;
        assert!(curve(&long, 8).iter().all(|v| (0.0..=1.0).contains(v)));
    }

    #[test]
    fn only_running_plugins_add_latency() {
        use crate::model::{Insert, InsertId, Role, Track, TrackId};
        let mut track = Track::new(TrackId(0), "Lead".into(), Role::Other);
        track.instrument = Some(crate::model::Instrument::new("clap:sine".into()));
        track.inserts = [1, 2]
            .map(|id| Insert {
                allocation: Default::default(),
                knob_players: Default::default(),
                midi_effect: false,
                sidechain: None,
                id: InsertId(id),
                plugin: "clap:delay".into(),
                params: Default::default(),
                bypass: false,
            })
            .to_vec();
        let slot = |slot, state, latency| StripInfo {
            slot,
            strip: StripRef::Track { track: track.id },
            plugin: "clap:delay".into(),
            name: "Delay".into(),
            state,
            message: None,
            late: false,
            editor: false,
            realtime: false,
            pid: None,
            latency,
        };
        let slots = [
            slot(
                SlotKey::Instrument { track: track.id },
                SlotState::Running,
                8,
            ),
            slot(
                SlotKey::Insert {
                    insert: InsertId(1),
                },
                SlotState::Running,
                64,
            ),
            slot(
                SlotKey::Insert {
                    insert: InsertId(2),
                },
                SlotState::Crashed,
                32,
            ),
        ];
        assert_eq!(latency(&track, &slots), 72);
        track.instrument.as_mut().unwrap().bypass = true;
        assert_eq!(latency(&track, &slots), 64);
        track.inserts[0].midi_effect = true;
        assert_eq!(latency(&track, &slots), 0);
    }

    #[test]
    fn periods_read_as_note_values() {
        assert_eq!(period_text(PPQ), "1/4");
        assert_eq!(period_text(PPQ / 2 * 3 / 2), "1/8 dotted");
        assert_eq!(period_text(PPQ * 4), "1/1");
        assert_eq!(period_text(PPQ * 8), "8 beats");
        assert_eq!(period_text(100), "100 ticks");
    }
}

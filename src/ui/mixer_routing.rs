//! The mixer's routing, for the window to mount: the selected track's insert
//! chain and sends, every bus (its fader, pan, mute and inserts), and the
//! master (its gain and inserts).  Effects come from the plugins this
//! machine has.  An insert can be moved, bypassed, removed, opened in its
//! own window, reloaded after a crash, and its parameters set.  A dragged
//! slider is heard (or shown) at once and becomes one undoable command when
//! it is let go; everything else is a command at once.

mod slider_handoff;

use std::sync::Arc;

use egui::{ComboBox, Frame, Response, RichText, ScrollArea, Slider, TextEdit, Ui};

use crate::api::EngineApi;
use crate::command::{At, Author, Command, Transaction};
use crate::conductor::{BusMixEdit, Handle, InsertParamTarget};
use crate::engine::registry::Entry;
use crate::engine::supervisor::{SlotKey, SlotState, StripInfo, Supervisor};
use crate::model::{
    Bus, Insert, InsertId, MAX_INSERTS, Project, Send, SendTap, StripRef, Track, TrackId,
};
use crate::ui::{
    next::{kit, tokens},
    probe::identified,
};

/// A slider being dragged, committed once when it is let go.
enum Drag {
    Send {
        epoch: u64,
        track: TrackId,
        target: Send,
        button: Option<egui::PointerButton>,
        level: Option<f32>,
    },
    Bus {
        epoch: u64,
        target: Arc<Bus>,
        edit: Option<BusMixEdit>,
    },
    MasterGain(f32),
    /// A parameter is heard while it moves: `before` is where it started.
    Param {
        target: InsertParamTarget,
        button: Option<egui::PointerButton>,
        id: u32,
        name: String,
        before: f64,
        value: f64,
    },
}

/// A control can add a connection, so retain the two ends even before a send exists.
#[derive(Clone)]
pub(super) struct SendSlot(pub Arc<Track>, pub Arc<Bus>);

impl PartialEq for SendSlot {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) && Arc::ptr_eq(&self.1.allocation, &other.1.allocation)
    }
}

impl SendSlot {
    pub(super) fn submit(&self, handle: &Handle, epoch: u64, label: &str, cmds: Vec<Command>) {
        let Self(track, bus) = self.clone();
        let tx = Transaction {
            author: Author::User,
            label: label.into(),
            at: At::Now,
            cmds,
        };
        handle.submit_checked(epoch, tx, "The send changed. Try again.", move |project| {
            project
                .track(track.id)
                .is_some_and(|t| Arc::ptr_eq(t, &track))
                && project
                    .bus(bus.id)
                    .is_some_and(|b| Arc::ptr_eq(&b.allocation, &bus.allocation))
        });
    }

    pub(super) fn tap_button(&self, ui: &mut Ui, handle: &Handle, epoch: u64, send: Option<&Send>) {
        let Self(tr, dest) = self;
        let (track, bus) = (tr.id, dest.id);
        let id = format!("mixer.track.{}.send.{}.tap", track.0, bus.0);
        let pre = send.is_some_and(|s| s.tap == SendTap::Pre);
        let name = if pre { "Pre" } else { "Post" };
        let button = egui::Button::new(RichText::new(name).size(tokens::CAPTION))
            .selected(pre)
            .small()
            .wrap_mode(egui::TextWrapMode::Extend)
            .min_size(egui::vec2(
                tokens::SPACE_XXXL,
                tokens::CAPTION + tokens::SPACE_SM,
            ))
            .corner_radius(tokens::RADIUS_PILL);
        let response = identified(ui.add(button), &id).on_hover_text(if pre {
            format!(
                "Before gain and pan. {} hears {} even with the fader down.",
                dest.name, tr.name
            )
        } else {
            format!(
                "After gain and pan. {} follows the {} fader.",
                dest.name, tr.name
            )
        });
        if kit::clicked_on(&response, (epoch, self.clone())) {
            let mut cmds = Vec::new();
            if send.is_none() {
                cmds.push(Command::SetSend {
                    track,
                    bus,
                    level: Some(0.),
                });
            }
            cmds.push(Command::SetSendTap {
                track,
                bus,
                tap: if pre { SendTap::Post } else { SendTap::Pre },
            });
            self.submit(handle, epoch, "Change send tap", cmds);
        }
    }
}

/// Keep a held send control bound to the connection it first displayed.
pub(super) fn submit_send_level(
    handle: &Handle,
    epoch: u64,
    track: TrackId,
    target: Send,
    level: f32,
) {
    let bus = target.bus;
    let tx = Transaction {
        author: Author::User,
        at: At::Now,
        label: "Set send".into(),
        cmds: vec![Command::SetSendLevel { track, bus, level }],
    };
    handle.submit_checked(epoch, tx, "The send was disconnected", move |project| {
        project
            .send(track, bus)
            .is_some_and(|send| Arc::ptr_eq(&target.allocation, &send.allocation))
    });
}

/// A button that began a press on this slider during the current frame.
fn pressed_slider_button(
    rail: &Response,
    handle: &Handle,
    epoch: u64,
) -> Option<egui::PointerButton> {
    let rect = slider_handoff::painted(rail, handle, epoch);
    rail.interact_pointer_pos()?;
    rail.ctx.input(|input| {
        let mut presses = input.events.iter().filter_map(|event| match event {
            egui::Event::PointerButton {
                pos,
                button,
                pressed: true,
                ..
            } if rect.contains(*pos) => Some(*button),
            _ => None,
        });
        presses
            .clone()
            .find(|&button| input.pointer.button_down(button))
            .or_else(|| presses.find(|&button| input.pointer.button_clicked(button)))
    })
}

/// What every part of the panel reads.
struct Seen<'a> {
    view: &'a crate::conductor::View,
    keys: Vec<crate::engine::supervisor::KeyInfo>,
    plugins: &'a [Entry],
    status: &'a [StripInfo],
    supervisor: Option<&'a Supervisor>,
    handle: &'a Handle,
}

fn bus_pan(ui: &mut Ui, pan: &mut f32) -> Response {
    ui.horizontal(|ui| {
        ui.label("Pan");
        ui.weak("L");
        let rail = pan_rail(ui, pan);
        ui.weak("R");
        rail
    })
    .inner
}

/// Drag to pan, or double-click the rail to return to the center.
pub(super) fn pan_rail(ui: &mut Ui, pan: &mut f32) -> Response {
    // A click can still become half of a double-click. Only a drag sets a
    // pointer value, so Undo of a center reset restores the original pan.
    let click_pending = ui.input(|input| input.pointer.could_any_button_be_click());
    let slider = Slider::from_get_set(-1.0..=1.0, |value| {
        if !click_pending && let Some(value) = value {
            *pan = value as f32;
        }
        f64::from(*pan)
    })
    .show_value(false);
    let mut rail = kit::slider(ui, slider, tokens::TEXT)
        .accessible_name("Pan")
        .on_hover_text("Drag to pan. Double-click to center.");
    if pan_double_click(&rail) && *pan != 0.0 {
        *pan = 0.0;
        rail.mark_changed();
    }
    rail
}

/// A retired or rejected first click cannot count toward a replacement's reset.
pub(super) fn forget_pan_click(rail: &Response) {
    rail.ctx
        .data_mut(|d| d.remove::<bool>(rail.id.with("previous_pan_click")));
}

/// Hit-test the two releases. The final hover can come from a later move and
/// egui also counts nearby clicks on opposite sides of a control boundary.
fn pan_double_click(rail: &Response) -> bool {
    use egui::{Event, PointerButton::Primary};
    let (double, last, prior) = rail.ctx.input(|input| {
        if !input.pointer.primary_clicked() {
            return (false, None, None);
        }
        let mut releases = input
            .raw
            .events
            .iter()
            .rev()
            .filter_map(|event| match event {
                Event::PointerButton {
                    pos,
                    button: Primary,
                    pressed: false,
                    ..
                } => Some(*pos),
                _ => None,
            });
        (
            input.pointer.button_double_clicked(Primary),
            releases.next(),
            releases.next(),
        )
    });
    let Some(last) = last else {
        return false;
    };
    let rect = rail
        .ctx
        .layer_transform_to_global(rail.layer_id)
        .unwrap_or_default()
        * rail.interact_rect;
    let on_rail = |pos| {
        rail.enabled() && rect.contains(pos) && rail.ctx.layer_id_at(pos) == Some(rail.layer_id)
    };
    let last_here = on_rail(last);
    if last_here {
        rail.request_focus();
    }
    let prior_here = prior.map(on_rail);
    rail.ctx.data_mut(|data| {
        let previous = data.get_temp_mut_or_default::<bool>(rail.id.with("previous_pan_click"));
        let reset = double && last_here && prior_here.unwrap_or(*previous);
        *previous = last_here;
        reset
    })
}

#[derive(Default)]
pub struct MixerRouting {
    /// The insert whose parameters are open.
    open: Option<InsertId>,
    /// The name for the next bus.
    new_bus: String,
    drag: Option<Drag>,
    /// Keep the last painted connection addresses unique while egui hit-tests them.
    painted_send_track: Option<Arc<Track>>,
    /// egui routes pointer presses using the previous frame's widget IDs.
    /// A new insert or parameter bank starts a fresh set of IDs.
    param_widgets: Option<(InsertParamTarget, u64)>,
}

fn section(ui: &mut Ui, card: Frame, name: &str, draw: impl FnOnce(&mut Ui)) {
    card.show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.heading(name);
        draw(ui);
    });
}

impl MixerRouting {
    /// The routing of the `selected` track, then every bus, then the master.
    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        view: &crate::conductor::View,
        selected: Option<TrackId>,
        engine: &EngineApi,
        handle: &Handle,
        card: Frame,
    ) {
        let project = &view.session.project;
        let plugins = engine.registry.list();
        let status = engine
            .supervisor
            .as_ref()
            .map(Supervisor::status)
            .unwrap_or_default();
        let seen = Seen {
            view,
            keys: engine
                .supervisor
                .as_ref()
                .map(Supervisor::keys)
                .unwrap_or_default(),
            plugins: &plugins,
            status: &status,
            supervisor: engine.supervisor.as_ref(),
            handle,
        };
        let track = selected.and_then(|id| project.track(id));
        if ui.available_width() >= 2.0 * tokens::DEVICE_CARD_WIDTH + tokens::PANEL_GAP {
            ui.columns(2, |cols| {
                self.track_route(&mut cols[0], card, &seen, project, track);
                section(&mut cols[0], card, "Master", |ui| {
                    self.master(ui, &seen, project)
                });
                section(&mut cols[1], card, "Buses", |ui| {
                    self.buses(ui, &seen, project)
                });
            });
        } else {
            self.track_route(ui, card, &seen, project, track);
            section(ui, card, "Buses", |ui| self.buses(ui, &seen, project));
            section(ui, card, "Master", |ui| self.master(ui, &seen, project));
        }
        self.finish_drag(ui, handle);
    }

    fn track_route(
        &mut self,
        ui: &mut Ui,
        card: Frame,
        seen: &Seen<'_>,
        project: &Project,
        track: Option<&Arc<Track>>,
    ) {
        if let Some(track) = track {
            section(ui, card, "Inserts", |ui| {
                self.chain(
                    ui,
                    seen,
                    StripRef::Track { track: track.id },
                    &track.inserts,
                )
            });
            section(ui, card, "Sends", |ui| self.sends(ui, project, track, seen));
        }
    }

    fn buses(&mut self, ui: &mut Ui, seen: &Seen<'_>, project: &Project) {
        for bus in &project.buses {
            ui.push_id(
                (
                    "bus",
                    seen.view.epoch(),
                    bus.id,
                    Arc::as_ptr(&bus.allocation),
                ),
                |ui| self.bus(ui, seen, bus),
            );
            ui.separator();
        }
        ui.horizontal(|ui| {
            let name = TextEdit::singleline(&mut self.new_bus)
                .hint_text("Bus name")
                .desired_width(110.0);
            identified(ui.add(name), "mixer.bus.name");
            if identified(ui.small_button("+ Bus"), "mixer.bus.add").clicked() {
                let name = match self.new_bus.trim() {
                    "" => format!("Bus {}", project.buses.len() + 1),
                    typed => typed.to_string(),
                };
                seen.handle.user("Add bus", Command::AddBus { name });
                self.new_bus.clear();
            }
        });
    }

    fn master(&mut self, ui: &mut Ui, seen: &Seen<'_>, project: &Project) {
        let mut gain = match self.drag {
            Some(Drag::MasterGain(gain)) => gain,
            _ => project.master.gain,
        };
        let fader = Slider::new(&mut gain, 0.0..=2.0).text("Gain");
        if identified(kit::slider(ui, fader, tokens::TEXT), "mixer.master.gain").changed() {
            self.drag = Some(Drag::MasterGain(gain));
        }
        self.chain(ui, seen, StripRef::Master, &project.master.inserts);
    }

    /// A strip's inserts, and a menu of effects to add.
    fn chain(&mut self, ui: &mut Ui, seen: &Seen<'_>, strip: StripRef, inserts: &[Insert]) {
        for (at, insert) in inserts.iter().enumerate() {
            ui.push_id(("insert", insert.id), |ui| {
                self.insert(ui, seen, strip, at, inserts);
            });
        }
        if inserts.len() >= MAX_INSERTS {
            return;
        }
        let prefix = match strip {
            StripRef::Track { track } => format!("mixer.track.{}", track.0),
            StripRef::Bus { bus } => format!("mixer.bus.{}", bus.0),
            StripRef::Master => "mixer.master".into(),
        };
        let menu = ComboBox::from_id_salt(("add_insert", strip))
            .width(ui.available_width().min(200.0))
            .selected_text("+ Effect")
            .show_ui(ui, |ui| {
                for e in seen.plugins.iter().filter(|e| !e.desc.is_instrument) {
                    if e.desc.is_midi_effect && !matches!(strip, StripRef::Track { .. }) {
                        continue;
                    }
                    let name = if e.desc.is_midi_effect {
                        format!("MIDI · {}", e.desc.name)
                    } else {
                        e.desc.name.clone()
                    };
                    if identified(
                        ui.selectable_label(false, name),
                        &format!("{prefix}.effect.{}", e.key),
                    )
                    .clicked()
                        && let Some(add) = crate::ui::next::devices::add_effect(
                            strip,
                            &e.key,
                            e.desc.is_midi_effect,
                            None,
                        )
                    {
                        seen.handle.user("Add insert", add);
                    }
                }
            });
        crate::ui::probe::identify(&menu.response, &format!("{prefix}.insert.add"));
    }

    fn insert(
        &mut self,
        ui: &mut Ui,
        seen: &Seen<'_>,
        strip: StripRef,
        at: usize,
        inserts: &[Insert],
    ) {
        let insert = &inserts[at];
        let handle = seen.handle;
        let entry = seen.plugins.iter().find(|e| e.key == insert.plugin);
        let name = entry.map_or(insert.plugin.as_str(), |e| e.desc.name.as_str());
        let slot = SlotKey::Insert { insert: insert.id };
        let info = seen
            .status
            .iter()
            .find(|i| i.strip == strip && i.slot == slot && i.plugin == insert.plugin);
        let running = info.is_some_and(|i| i.state == SlotState::Running);
        let open = self.open == Some(insert.id);
        let id = insert.id;
        let control = |r, suffix| identified(r, &format!("mixer.insert.{}.{suffix}", id.0));
        ui.horizontal(|ui| {
            kit::activity_light(
                ui,
                &format!("mixer.insert.{}.activity", id.0),
                running && !insert.bypass,
            );
            if control(ui.selectable_label(open, name), "expand").clicked() {
                self.open = (!open).then_some(id);
            }
            if at > 0
                && inserts[at - 1].midi_effect == insert.midi_effect
                && control(ui.small_button("Up"), "up").clicked()
            {
                let to = (at - 1) as u32;
                handle.user("Move insert", Command::MoveInsert { insert: id, to });
            }
            if at + 1 < inserts.len()
                && inserts[at + 1].midi_effect == insert.midi_effect
                && control(ui.small_button("Down"), "down").clicked()
            {
                let to = (at + 1) as u32;
                handle.user("Move insert", Command::MoveInsert { insert: id, to });
            }
            if control(ui.selectable_label(insert.bypass, "Bypass"), "bypass").clicked() {
                let bypass = !insert.bypass;
                handle.user(
                    "Bypass insert",
                    Command::BypassInsert { insert: id, bypass },
                );
            }
            if control(ui.small_button("Remove"), "remove").clicked() {
                handle.user("Remove insert", Command::RemoveInsert { insert: id });
            }
        });
        let (Some(supervisor), Some(info)) = (seen.supervisor, info) else {
            let why = match seen.supervisor {
                Some(_) => "Loading…",
                None => "Audio offline",
            };
            ui.label(RichText::new(why).color(ui.visuals().weak_text_color()));
            return;
        };
        match info.state {
            SlotState::Loading => {
                ui.label(RichText::new("Loading…").color(ui.visuals().weak_text_color()));
            }
            SlotState::Crashed | SlotState::Failed => {
                ui.horizontal(|ui| {
                    let why = info.message.as_deref().unwrap_or("unavailable");
                    ui.label(RichText::new(why).color(ui.visuals().error_fg_color));
                    if control(ui.small_button("Reload"), "reload").clicked() {
                        let supervisor = supervisor.clone();
                        let device = info.clone();
                        let epoch = seen.view.epoch();
                        std::thread::spawn(move || {
                            if let Err(e) = supervisor.slot_reload_for(device, epoch) {
                                log::warn!("insert: {e}");
                            }
                        });
                    }
                });
            }
            SlotState::Running => {
                ui.horizontal(|ui| {
                    if let Some(key) = seen
                        .keys
                        .iter()
                        .find(|k| k.insert == id && k.instance == insert.instance())
                    {
                        control(
                            super::next::sidechain::button(
                                ui,
                                handle,
                                seen.view,
                                insert,
                                Some(key),
                            ),
                            "sidechain",
                        );
                    }
                    if info.latency > 0 {
                        ui.small(format!("{} fr latency", info.latency));
                    }
                    if info.late {
                        ui.label("Late");
                    }
                    if entry.is_some_and(|e| e.desc.has_editor) {
                        let show = !info.editor;
                        let label = if show { "Open editor" } else { "Close editor" };
                        if control(ui.small_button(label), "editor").clicked() {
                            let supervisor = supervisor.clone();
                            let device = info.clone();
                            let epoch = seen.view.epoch();
                            std::thread::spawn(move || {
                                if let Err(e) = supervisor.slot_editor_for(device, epoch, show) {
                                    log::warn!("editor: {e}");
                                }
                            });
                        }
                    }
                });
                if open
                    && supervisor.epoch() == seen.view.epoch()
                    && let Some(bank) = handle.shared().insert_controls_for(insert)
                {
                    let target = InsertParamTarget {
                        epoch: seen.view.epoch(),
                        strip,
                        insert: id,
                        instance: insert.instance(),
                        bank,
                    };
                    self.params(ui, handle, target);
                }
            }
        }
    }

    /// An open insert's parameters, in plugin units.
    fn params(&mut self, ui: &mut Ui, handle: &Handle, target: InsertParamTarget) {
        let bank = &target.bank;
        let insert = target.insert;
        if bank.info.is_empty() {
            ui.label(RichText::new("No parameters.").color(ui.visuals().weak_text_color()));
            return;
        }
        let generation = match &self.param_widgets {
            Some((shown, pass)) if shown.same_instance(&target) => *pass,
            _ => {
                let pass = ui.ctx().cumulative_pass_nr();
                self.param_widgets = Some((target.clone(), pass));
                pass
            }
        };
        ScrollArea::vertical()
            .id_salt(("insert_params", insert))
            .max_height(160.0)
            .show(ui, |ui| {
                for (i, p) in bank.info.iter().enumerate() {
                    let (held, owner) = match &mut self.drag {
                        Some(Drag::Param {
                            target: start,
                            id,
                            value,
                            button,
                            ..
                        }) if *id == p.id && start.same_instance(&target) => (Some(value), *button),
                        _ => (None, None),
                    };
                    let before = bank.value(i);
                    let mut value = held.as_deref().copied().unwrap_or(before);
                    let mut slider = Slider::new(&mut value, p.min..=p.max).text(&p.name);
                    if p.steps > 0 {
                        slider = slider.step_by((p.max - p.min) / f64::from(p.steps));
                    }
                    if !p.unit.is_empty() {
                        slider = slider.suffix(format!(" {}", p.unit));
                    }
                    let rail = identified(
                        ui.push_id((generation, p.id), |ui| ui.add(slider)).inner,
                        &format!("mixer.insert.{}.param.{}", insert.0, p.id),
                    );
                    let button = pressed_slider_button(&rail, handle, target.epoch);
                    if let Some(draft) = held {
                        slider_handoff::continue_drag(&rail, owner);
                        if rail.changed() && target.preview(handle, p.id, value) {
                            *draft = value;
                        }
                    } else if self.drag.is_none() {
                        // Pressing the thumb can leave the value unchanged until the first motion.
                        let nonpointer_edit =
                            rail.changed() && rail.interact_pointer_pos().is_none();
                        if button.is_some() || nonpointer_edit {
                            let previewed = rail.changed() && target.preview(handle, p.id, value);
                            self.drag = Some(Drag::Param {
                                target: target.clone(),
                                button,
                                id: p.id,
                                name: p.name.clone(),
                                before,
                                value: if previewed { value } else { before },
                            });
                        }
                    }
                }
            });
    }

    /// The selected track's send to each bus.
    fn sends(&mut self, ui: &mut Ui, project: &Project, track: &Arc<Track>, seen: &Seen<'_>) {
        self.painted_send_track = Some(track.clone());
        if project.buses.is_empty() {
            ui.label(RichText::new("No buses.").color(ui.visuals().weak_text_color()));
            return;
        }
        for bus in &project.buses {
            let send = track.sends.iter().find(|s| s.bus == bus.id);
            let id = (
                "send",
                seen.view.epoch(),
                track.id,
                bus.id,
                send.map(|s| Arc::as_ptr(&s.allocation)),
            );
            ui.push_id(id, |ui| {
                ui.horizontal(|ui| {
                    let mut on = send.is_some();
                    let prefix = format!("mixer.track.{}.send.{}", track.id.0, bus.id.0);
                    if identified(ui.checkbox(&mut on, &bus.name), &prefix).changed() {
                        let label = if on { "Add send" } else { "Remove send" };
                        let level = on.then_some(1.0);
                        let (track, bus) = (track.id, bus.id);
                        seen.handle
                            .user(label, Command::SetSend { track, bus, level });
                    }
                    let Some(send) = send else {
                        return;
                    };
                    let (held, owner) = match &mut self.drag {
                        Some(Drag::Send {
                            epoch,
                            track: t,
                            target,
                            level,
                            button,
                            ..
                        }) if *epoch == seen.view.epoch()
                            && *t == track.id
                            && Arc::ptr_eq(&target.allocation, &send.allocation) =>
                        {
                            (Some(level), *button)
                        }
                        _ => (None, None),
                    };
                    let mut level = held.as_deref().copied().flatten().unwrap_or(send.level);
                    let fader = Slider::new(&mut level, 0.0..=2.0).show_value(false);
                    let rail = identified(
                        kit::slider(ui, fader, tokens::TEXT),
                        &format!("{prefix}.level"),
                    );
                    let button = pressed_slider_button(&rail, seen.handle, seen.view.epoch());
                    if let Some(draft) = held {
                        slider_handoff::continue_drag(&rail, owner);
                        if rail.changed() {
                            *draft = Some(level);
                        }
                    } else if self.drag.is_none() {
                        let nonpointer_edit =
                            rail.changed() && rail.interact_pointer_pos().is_none();
                        if button.is_some() || nonpointer_edit {
                            self.drag = Some(Drag::Send {
                                epoch: seen.view.epoch(),
                                track: track.id,
                                target: send.clone(),
                                button,
                                level: rail.changed().then_some(level),
                            });
                        }
                    }
                    ui.label(format!("{:.0}%", level * 100.0));
                    SendSlot(track.clone(), bus.clone()).tap_button(
                        ui,
                        seen.handle,
                        seen.view.epoch(),
                        Some(send),
                    );
                });
            });
        }
    }

    /// A bus: its fader, pan and mute, and its inserts.
    fn bus(&mut self, ui: &mut Ui, seen: &Seen<'_>, bus: &Arc<Bus>) {
        let handle = seen.handle;
        let id = bus.id;
        let control = |r, suffix| identified(r, &format!("mixer.bus.{}.{suffix}", id.0));
        ui.horizontal(|ui| {
            ui.strong(&bus.name);
            let mute = bus.mix.mute;
            if control(ui.selectable_label(mute, "Mute"), "mute").clicked() {
                handle.submit_bus_mix(seen.view.epoch(), bus.clone(), BusMixEdit::Mute(!mute));
            }
            if control(ui.small_button("Remove"), "remove").clicked() {
                handle.user("Remove bus", Command::RemoveBus { bus: id });
            }
        });
        let (mut gain, mut pan) = (bus.mix.gain, bus.mix.pan);
        let held = match &self.drag {
            Some(Drag::Bus {
                target,
                edit,
                epoch,
            }) if *epoch == seen.view.epoch()
                && Arc::ptr_eq(&target.allocation, &bus.allocation) =>
            {
                Some(*edit)
            }
            _ => None,
        };
        match held.flatten() {
            Some(BusMixEdit::Gain(value)) => gain = value,
            Some(BusMixEdit::Pan(value)) => pan = value,
            Some(BusMixEdit::Mute(_)) | None => {}
        }
        let gain_rail = control(
            kit::slider(
                ui,
                Slider::new(&mut gain, 0.0..=2.0).text("Gain"),
                tokens::TEXT,
            ),
            "gain",
        );
        let pan_rail = control(bus_pan(ui, &mut pan), "pan");
        let edit = if gain_rail.changed() {
            Some(BusMixEdit::Gain(gain))
        } else if pan_rail.changed() {
            Some(BusMixEdit::Pan(pan))
        } else {
            None
        };
        // Claim the pointer before the first movement can be reported on a replacement bus.
        let pressed = gain_rail.is_pointer_button_down_on() || pan_rail.is_pointer_button_down_on();
        if (self.drag.is_none() && pressed)
            || (edit.is_some() && (self.drag.is_none() || held.is_some()))
        {
            self.drag = Some(Drag::Bus {
                epoch: seen.view.epoch(),
                target: bus.clone(),
                edit,
            });
        }
        self.chain(ui, seen, StripRef::Bus { bus: id }, &bus.inserts);
    }

    /// Commit a slider once it is let go.
    fn finish_drag(&mut self, ui: &Ui, handle: &Handle) {
        let button = match &self.drag {
            Some(Drag::Send { button, .. } | Drag::Param { button, .. }) => *button,
            _ => Some(egui::PointerButton::Primary),
        };
        if let Some(button) = button
            && ui.input(|i| i.pointer.button_down(button))
        {
            let epoch = match &self.drag {
                Some(Drag::Send { epoch, .. }) => Some(*epoch),
                Some(Drag::Param { target, .. }) => Some(target.epoch),
                _ => None,
            };
            if let Some(epoch) = epoch {
                slider_handoff::watch(ui, button, handle, epoch);
            }
            return;
        }
        let Some(drag) = self.drag.take() else {
            return;
        };
        match drag {
            Drag::Send {
                epoch,
                track,
                target,
                level,
                ..
            } => {
                if let Some(level) = level {
                    submit_send_level(handle, epoch, track, target, level);
                }
            }
            Drag::Bus {
                epoch,
                target,
                edit,
            } => {
                if let Some(edit) = edit {
                    handle.submit_bus_mix(epoch, target, edit);
                }
            }
            Drag::MasterGain(gain) => {
                handle.user("Set master gain", Command::SetMasterGain { gain })
            }
            Drag::Param {
                target,
                id,
                name,
                before,
                value,
                ..
            } if before != value => {
                handle.finish_insert_param(target, id, value, before, name);
            }
            Drag::Param { .. } => {}
        }
    }
}

#[cfg(test)]
mod insert_slider_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::BusId;
    use egui::{Context, Event, Modifiers, PointerButton, Pos2, RawInput, vec2};

    #[test]
    fn a_fresh_fader_reaches_both_snapshots_after_a_scheduled_allocation() {
        let wait = std::time::Duration::from_secs(2);
        let mut session = crate::command::Session::default();
        session.perf.playing = true;
        let (handle, _ports, _thread) = crate::conductor::spawn(session, Box::new(|_| true));
        handle.shared().clock.set(true, 3648.0);
        let add = |name: &str, at| {
            handle
                .submit(Transaction {
                    author: Author::User,
                    at,
                    label: name.to_string(),
                    cmds: vec![Command::AddBus { name: name.into() }],
                })
                .recv_timeout(wait)
                .unwrap()
                .unwrap();
        };
        add("Scheduled", At::NextBar);
        add("Return", At::Now);
        let view = handle.view();
        let bus = |project: &Project, name: &str| {
            project
                .buses
                .iter()
                .find(|b| b.name == name)
                .unwrap()
                .clone()
        };
        let audible = bus(view.project_at(3648.0), "Return");
        let prepared = bus(view.project_at(3840.0), "Return");
        let scheduled = bus(view.project_at(3840.0), "Scheduled");
        assert_eq!(audible.id, prepared.id);
        assert!(Arc::ptr_eq(&audible.allocation, &prepared.allocation));
        assert_ne!(audible.id, scheduled.id);
        assert!(
            view.project_at(3648.0)
                .buses
                .iter()
                .all(|b| b.id != scheduled.id)
        );

        let submit = |target, edit| {
            handle
                .submit_bus_mix(view.epoch(), target, edit)
                .recv_timeout(wait)
                .unwrap()
                .unwrap()
        };
        // The fader still holds Return's allocation, but its earlier ID now names Scheduled.
        let mut held = audible.clone();
        Arc::make_mut(&mut held).id = scheduled.id;
        submit(scheduled, BusMixEdit::Pan(-0.3));
        assert_eq!(bus(handle.view().project_at(3648.0), "Return").mix.pan, 0.0);
        submit(held, BusMixEdit::Gain(1.3));
        let moved = handle.view();
        for tick in [3648.0, 3840.0] {
            assert_eq!(bus(moved.project_at(tick), "Return").mix.gain, 1.3);
        }
        assert_eq!(bus(moved.project_at(3840.0), "Scheduled").mix.gain, 1.0);

        submit(prepared, BusMixEdit::Gain(1.7));
        submit(audible.clone(), BusMixEdit::Pan(0.65));
        submit(audible, BusMixEdit::Mute(true));

        let edited = handle.view();
        for tick in [3648.0, 3840.0] {
            let b = bus(edited.project_at(tick), "Return");
            assert_eq!((b.mix.gain, b.mix.pan, b.mix.mute), (1.7, 0.65, true));
        }
        let other = bus(edited.project_at(3840.0), "Scheduled");
        assert_eq!(
            (other.mix.gain, other.mix.pan, other.mix.mute),
            (1.0, -0.3, false)
        );
        assert_eq!(edited.history_cursor, view.history_cursor + 5);
        assert_eq!(
            handle.undo().recv_timeout(wait).unwrap().as_deref(),
            Some("Mute bus")
        );
        let restored = bus(&handle.view().session.project, "Return");
        assert_eq!(
            (restored.mix.gain, restored.mix.pan, restored.mix.mute),
            (1.7, 0.65, false)
        );
        assert_eq!(
            handle.redo().recv_timeout(wait).unwrap().as_deref(),
            Some("Mute bus")
        );
        assert!(bus(&handle.view().session.project, "Return").mix.mute);
    }

    #[test]
    fn a_released_bus_fader_only_edits_the_bus_that_owned_the_gesture() {
        let wait = std::time::Duration::from_secs(2);
        let (handle, _ports, _thread) =
            crate::conductor::spawn(Default::default(), Box::new(|_| true));
        let add = || {
            handle
                .submit(Transaction {
                    author: Author::Api,
                    at: At::Now,
                    label: "Create bus".into(),
                    cmds: vec![Command::AddBus {
                        name: "Return".into(),
                    }],
                })
                .recv_timeout(wait)
                .unwrap()
                .unwrap();
            handle.view().session.project.buses[0].clone()
        };
        let original = add();
        let epoch = handle.view().epoch();
        handle.undo().recv_timeout(wait).unwrap().unwrap();
        let replacement = add();
        assert_eq!(
            original, replacement,
            "even an identical bus is a new allocation"
        );
        let before = handle.view();
        for level in [
            BusMixEdit::Gain(1.7),
            BusMixEdit::Pan(0.5),
            BusMixEdit::Mute(true),
        ] {
            assert!(
                handle
                    .submit_bus_mix(epoch, original.clone(), level)
                    .recv_timeout(wait)
                    .unwrap()
                    .is_err()
            );
        }
        let after = handle.view();
        assert_eq!(after.history_cursor, before.history_cursor);
        assert_eq!(after.session.project.rev, before.session.project.rev);
        assert_eq!(after.session.project.buses[0].mix, replacement.mix);

        // A rename clones the bus but keeps its allocation.
        handle.user(
            "Rename",
            Command::RenameBus {
                bus: replacement.id,
                name: "FX".into(),
            },
        );
        for level in [
            BusMixEdit::Gain(1.7),
            BusMixEdit::Pan(0.5),
            BusMixEdit::Mute(true),
        ] {
            handle
                .submit_bus_mix(epoch, replacement.clone(), level)
                .recv_timeout(wait)
                .unwrap()
                .unwrap();
        }
        let view = handle.view();
        assert_eq!(view.session.project.buses[0].name, "FX");
        assert_eq!(view.session.project.buses[0].mix.gain, 1.7);
        assert_eq!(view.session.project.buses[0].mix.pan, 0.5);
    }

    #[test]
    fn studio_bus_pan_resets_only_on_a_double_click_inside_its_rail() {
        let ctx = Context::default();
        let mut pan = 0.5;
        let frame = |pan: &mut f32, time, events| {
            let mut rail = None;
            let mut output = ctx.run_ui(
                RawInput {
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| rail = Some(bus_pan(ui, pan)),
            );
            output.textures_delta.clear();
            rail.unwrap()
        };
        let rail = frame(&mut pan, 0.0, vec![]).rect;
        let inside = rail.center() + vec2(rail.width() * 0.25, 0.0);
        let outside = inside + vec2(0.0, rail.height() + 16.0);
        let button = |at: Pos2, pressed| Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let double_click = |at: Pos2| {
            let mut events = vec![Event::PointerMoved(at)];
            events.extend([true, false, true, false].map(|pressed| button(at, pressed)));
            events
        };

        let mut events = double_click(outside);
        events.push(Event::PointerMoved(inside));
        frame(&mut pan, 1.0, events);
        assert_eq!(pan, 0.5);
        frame(&mut pan, 2.0, double_click(inside));
        assert_eq!(pan, 0.0);

        // The mixer stages changed values during a press and commits on release.
        // Separate frames expose changes that a batched double-click can hide.
        pan = 0.5;
        let left = rail.center() - vec2(rail.width() * 0.25, 0.0);
        let mut pending = None;
        let mut commits = Vec::new();
        for (i, pressed) in [true, false, true, false].into_iter().enumerate() {
            let mut events = vec![Event::PointerMoved(left), button(left, pressed)];
            if i == 3 {
                // The reset belongs to the release on the rail, even after moving away.
                events.push(Event::PointerMoved(outside));
            }
            if frame(&mut pan, 3.0 + i as f64 * 0.04, events).changed() {
                pending = Some(pan);
            }
            if !pressed && let Some(value) = pending.take() {
                commits.push(value);
            }
        }
        assert_eq!(commits, [0.0], "the reset must be one undo step");

        // A single click focuses the rail so the arrow keys can fine-tune the pan.
        let unfocused = frame(&mut pan, 3.8, vec![]);
        unfocused.surrender_focus();
        assert!(!unfocused.has_focus());
        for (i, pressed) in [true, false].into_iter().enumerate() {
            frame(
                &mut pan,
                4.0 + i as f64 * 0.04,
                vec![Event::PointerMoved(left), button(left, pressed)],
            );
        }
        assert_eq!(pan, 0.0);
        frame(
            &mut pan,
            4.1,
            vec![Event::Key {
                key: egui::Key::ArrowRight,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
        assert!(pan > 0.0);
    }

    #[test]
    fn a_send_fader_release_belongs_to_the_original_connection() {
        #[derive(PartialEq)]
        enum Change {
            Disconnect,
            Reconnect,
            ReplaceBeforePressFrame,
        }
        use Change::*;
        use PointerButton::{Primary, Secondary};
        for (change, press_fraction, initiator) in [
            (Disconnect, 0.75, Primary),
            (Reconnect, 0.75, Primary),
            (Reconnect, 0.5, Primary),
            (Reconnect, 0.75, Secondary),
            (ReplaceBeforePressFrame, 0.5, Primary),
        ] {
            let (handle, _ports, _thread) =
                crate::conductor::spawn(Default::default(), Box::new(|_| true));
            let submit = |label: &str, cmds: Vec<Command>| {
                handle
                    .submit(Transaction {
                        author: Author::Api,
                        at: At::Now,
                        label: label.into(),
                        cmds,
                    })
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap()
                    .unwrap();
            };
            let connection = |level| Command::SetSend {
                track: TrackId(0),
                bus: BusId(1),
                level,
            };
            submit(
                "Set up",
                vec![
                    Command::AddTrack {
                        name: "Bass".into(),
                        role: None,
                    },
                    Command::AddBus {
                        name: "Hall".into(),
                    },
                    connection(Some(1.0)),
                ],
            );
            let ctx = Context::default();
            ctx.enable_accesskit();
            let mut mixer = MixerRouting::default();
            let mut frame = |events| {
                let view = handle.view();
                let project = &view.session.project;
                let seen = Seen {
                    view: &view,
                    keys: vec![],
                    plugins: &[],
                    status: &[],
                    supervisor: None,
                    handle: &handle,
                };
                let mut out = ctx.run_ui(
                    RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        mixer.sends(ui, project, &project.tracks[0], &seen);
                        mixer.finish_drag(ui, &handle);
                    },
                );
                out.textures_delta.clear();
                let tree = out.platform_output.accesskit_update.unwrap();
                tree.nodes.iter().find_map(|(_, node)| {
                    (node.author_id() == Some("mixer.track.0.send.1.level"))
                        .then(|| Some((node.bounds()?, node.numeric_value()? as f32)))
                        .flatten()
                })
            };
            let button = |pos, button, pressed| Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Modifiers::NONE,
            };
            let (bounds, _) = frame(vec![]).unwrap();
            let point = |fraction| {
                Pos2::new(
                    (bounds.x0 + (bounds.x1 - bounds.x0) * fraction) as f32,
                    ((bounds.y0 + bounds.y1) / 2.0) as f32,
                )
            };
            let start = point(press_fraction);
            let end = point(0.9);
            if change == ReplaceBeforePressFrame {
                // Both commands land while the old slider is still on screen.
                submit("Replace", vec![connection(None), connection(Some(0.4))]);
            }
            let prior = handle.view();
            frame(vec![
                Event::PointerMoved(start),
                button(start, initiator, true),
            ]);
            submit("Read barrier", vec![]);
            assert_eq!(handle.view().history_cursor, prior.history_cursor);

            if change != ReplaceBeforePressFrame {
                submit("Disconnect", vec![connection(None)]);
                assert!(frame(vec![]).is_none());
                if change == Reconnect {
                    submit("Reconnect", vec![connection(Some(0.4))]);
                    assert!(frame(vec![]).is_some());
                }
            }
            let before = handle.view();
            frame(vec![Event::PointerMoved(end)]);
            frame(vec![button(end, initiator, false)]);
            // Wait behind the release in the conductor queue without editing the project.
            submit("Read barrier", vec![]);
            let after = handle.view();
            let sends = &after.session.project.tracks[0].sends;
            assert_eq!(
                sends.first().map(|s| s.level),
                (change != Disconnect).then_some(0.4)
            );
            assert_eq!(after.history_cursor, before.history_cursor);
            assert_eq!(after.session.project.rev, before.session.project.rev);

            if change != Disconnect {
                let preview = if initiator == Secondary {
                    // In one input frame the primary button hits elsewhere, then the
                    // secondary button hits this rail. Only the latter owns the drag.
                    let outside = Pos2::new(end.x, bounds.y1 as f32 + 20.0);
                    let preview = frame(vec![
                        Event::PointerMoved(outside),
                        button(outside, Primary, true),
                        Event::PointerMoved(end),
                        button(end, Secondary, true),
                    ]);
                    frame(vec![button(end, Primary, false)]);
                    submit("Read barrier", vec![]);
                    assert_eq!(handle.view().history_cursor, after.history_cursor);
                    preview
                } else {
                    frame(vec![Event::PointerMoved(end), button(end, initiator, true)])
                };
                let (_, level) = preview.unwrap();
                assert!(level > 1.5);
                frame(vec![button(end, initiator, false)]);
                submit("Read barrier", vec![]);
                let fresh = handle.view();
                assert_eq!(fresh.session.project.tracks[0].sends[0].level, level);
                assert_eq!(fresh.history_cursor, after.history_cursor + 1);
                assert_eq!(fresh.session.project.rev, after.session.project.rev + 1);
            }
        }
    }
}

#[cfg(test)]
mod send_handoff_tests;

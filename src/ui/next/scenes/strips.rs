//! Bottom mixer shared by Scenes and Timeline. A strip edits the object it showed on press.
use super::kit::icon::Icon;
use super::*;
use crate::model::LaneTarget;
use crate::ui::next::writing::Control as LaneControl;
use crate::{
    conductor::BusMixEdit,
    engine::supervisor::{Level, ListenPoint},
    model::{Bus, Send, SendTap},
    ui::mixer_routing::{SendSlot, pan_rail, submit_send_level},
};
use egui::{PointerButton, RichText, Sense};

#[derive(Clone)]
enum Owner {
    Master,
    Allocation(Arc<()>),
    Track(Arc<Track>),
    FreeSend(SendSlot),
}

impl PartialEq for Owner {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Master, Self::Master) => true,
            (Self::Allocation(a), Self::Allocation(b)) => Arc::ptr_eq(a, b),
            (Self::Track(a), Self::Track(b)) => Arc::ptr_eq(a, b),
            (Self::FreeSend(a), Self::FreeSend(b)) => a == b,
            _ => false,
        }
    }
}

#[derive(Clone)]
struct Drag {
    widget: Id,
    button: PointerButton,
    owner: Owner,
    value: f32,
}

#[derive(Clone, Default)]
struct Edits {
    epoch: u64,
    drag: Option<Drag>,
    frame: u64,
}

impl Edits {
    fn adjust(
        &mut self,
        ui: &mut Ui,
        current: f32,
        owner: Owner,
        automation: Option<LaneControl<'_>>,
        scale: f32,
        draw: impl FnOnce(&mut Ui, &mut f32) -> Response,
    ) -> Option<f32> {
        // Each control has its own persistent scope; the kit returns the real gesture widget.
        let key = ui.scope_id();
        let held = self.drag.as_ref().filter(|d| d.widget == key);
        let current = automation
            .as_ref()
            .and_then(|a| a.value)
            .map_or(current, |v| v as f32 / scale);
        let mut value = current;
        if let Some(held) = held {
            if held.owner != owner {
                // A replacement may have the old widget's ID, but must show its own live value.
                ui.add_enabled_ui(false, |ui| draw(ui, &mut value));
                return None;
            }
            value = held.value;
        }
        let response = draw(ui, &mut value);
        let recorded = automation
            .as_ref()
            .is_some_and(|a| a.gesture(&response, f64::from(value * scale)));
        let pointer_down = response.is_pointer_button_down_on();
        let finished = response.drag_stopped() || response.clicked() || response.changed();
        let button = held.map(|d| d.button).unwrap_or_else(|| {
            ui.input(|i| {
                i.events
                    .iter()
                    .find_map(|e| match e {
                        egui::Event::PointerButton { button, .. } => Some(*button),
                        _ => None,
                    })
                    .unwrap_or(PointerButton::Primary)
            })
        });
        let Some((_, owner)) = kit::press_target(&response, (self.epoch, owner), button) else {
            crate::ui::mixer_routing::forget_pan_click(&response);
            return None;
        };
        let (pressed, down, released) = ui.input(|i| {
            (
                i.pointer.button_pressed(button),
                i.pointer.any_down(),
                i.pointer.button_released(button),
            )
        });
        if pressed && pointer_down {
            self.drag = Some(Drag {
                widget: key,
                button,
                owner,
                value,
            });
            return None;
        }
        if let Some(held) = self.drag.as_mut().filter(|d| d.widget == key) {
            held.value = value;
            if released && finished && !recorded {
                return (value != current).then_some(value);
            }
            return None;
        }
        // A complete click may arrive between frames, with no draft to finish.
        // An unmatched release by itself must never apply an abandoned gesture.
        (!recorded && !down && (!released || pressed) && response.changed() && value != current)
            .then_some(value)
    }
}

#[derive(Clone, Copy)]
enum Channel<'a> {
    Track(&'a Arc<Track>),
    Bus(&'a Arc<Bus>),
    Master,
}

struct Mixer<'a> {
    project: &'a Project,
    view: &'a View,
    levels: Vec<Level>,
    workspace: &'a mut Workspace,
    edits: Edits,
    devices: bool,
    grouped: bool,
    audio: bool,
    tree: &'a crate::model::TrackTree,
}

pub(in super::super) fn mixer(
    ui: &mut Ui,
    workspace: &mut Workspace,
    frame_view: &Arc<View>,
    devices: bool,
) {
    let epoch = frame_view.epoch();
    let key = ui.make_persistent_id("channel-gestures");
    let frame = ui.ctx().cumulative_frame_nr();
    let mut edits = ui
        .data_mut(|d| d.remove_temp::<Edits>(key))
        .unwrap_or_default();
    if epoch != edits.epoch || frame.saturating_sub(edits.frame) > 1 {
        edits.drag = None;
    }
    edits.epoch = epoch;
    edits.frame = frame;
    let project = frame_view.project_at(workspace.handle.clock().1);
    let order = workspace.groups.rows(project);
    let channels = order.tracks.len() + project.buses.len();
    let mut mixer = Mixer {
        project,
        view: frame_view,
        levels: workspace
            .engine
            .supervisor
            .as_ref()
            .map(|s| s.levels())
            .unwrap_or_default(),
        workspace,
        edits,
        grouped: project.tracks.iter().any(|t| t.is_group()),
        audio: project.tracks.iter().any(|t| t.is_audio()),
        devices: devices
            && (project
                .tracks
                .iter()
                .any(|t| t.instrument.is_some() || !t.inserts.is_empty())
                || project.buses.iter().any(|b| !b.inserts.is_empty())
                || !project.master.inserts.is_empty()),
        tree: &order.tree,
    };
    let area = ui.available_rect_before_wrap();
    let gap = t::SPACE_XS;
    let min_width = t::BUTTON_HEIGHT * 3.0 + gap * 4.0;
    let width = ((area.width() - gap * channels as f32) / (channels + 1) as f32)
        .clamp(min_width, t::SCENE_TRACK_WIDTH)
        .min(area.width());
    let pitch = width + gap;
    let master_x = (area.left() + channels as f32 * pitch).min(area.right() - width);
    let body = area.with_max_x(master_x - gap);
    let extent = (pitch * channels as f32 - gap).max(0.0);
    let scrollbar = if extent > body.width() && channels > 0 {
        ui.spacing().scroll.allocated_width()
    } else {
        0.0
    };
    let strip_size = vec2(width, area.height() - scrollbar).max(egui::Vec2::ZERO);
    let master = Rect::from_min_size(pos2(master_x, area.top()), strip_size);
    let mut selected = None;
    if body.is_positive() {
        let mut row = child(ui, "channels", body, body);
        let scrolled = ScrollArea::horizontal()
            .id_salt(("mix", epoch))
            .auto_shrink([false, false])
            .show_viewport(&mut row, |ui, viewport| {
                let origin = ui.max_rect().min;
                ui.set_min_size(vec2(extent, strip_size.y));
                for index in visible(viewport.left(), viewport.width(), pitch, channels) {
                    let channel =
                        order
                            .tracks
                            .get(index)
                            .map(Channel::Track)
                            .unwrap_or_else(|| {
                                Channel::Bus(&project.buses[index - order.tracks.len()])
                            });
                    let rect = Rect::from_min_size(
                        origin + egui::Vec2::X * pitch * index as f32,
                        strip_size,
                    );
                    if let Some(track) = mixer.strip(ui, rect, channel) {
                        selected = Some(track);
                    }
                }
                order.brackets(ui, origin, pitch);
            });
        probe::mark(
            &row,
            "mixer-scroll",
            format_args!("Mixer channels"),
            scrolled.inner_rect,
        );
    }
    mixer.strip(ui, master, Channel::Master);
    if let Some(drag) = &mixer.edits.drag
        && !ui.input(|i| i.pointer.button_down(drag.button))
    {
        mixer.edits.drag = None;
    }
    ui.data_mut(|d| d.insert_temp(key, mixer.edits));
    if let Some(track) = selected.and_then(|id| project.track(id)) {
        workspace.selection.header(ui, track);
    }
    ui.advance_cursor_after_rect(area);
}

impl Mixer<'_> {
    fn devices_row(&self, ui: &mut Ui, base: &str, channel: Channel<'_>) {
        let (instrument, inserts) = match channel {
            Channel::Track(t) => (t.instrument.as_ref().map(|s| s.plugin.as_str()), &t.inserts),
            Channel::Bus(b) => (None, &b.inserts),
            Channel::Master => (None, &self.project.master.inserts),
        };
        let plugins = self.workspace.engine.registry.list();
        let mut names = instrument
            .into_iter()
            .chain(inserts.iter().map(|i| i.plugin.as_str()))
            .map(|key| {
                plugins
                    .iter()
                    .find(|p| p.key == key)
                    .map_or(key, |p| p.desc.name.as_str())
            })
            .collect::<Vec<_>>()
            .join(" · ");
        if names.is_empty() {
            names.push('—');
        }
        let frozen = matches!(channel,Channel::Track(t) if t.frozen.is_some());
        let row = ui.add_enabled(
            !frozen,
            egui::Label::new(RichText::new(&names).size(t::CAPTION)).truncate(),
        );
        named(row, &format!("{base}.devices")).on_hover_text(names);
    }

    fn destination(&mut self, ui: &mut Ui, tr: &Arc<Track>, base: &str) {
        let project = self.project;
        let span = &self.tree[&tr.id].range;
        let dest = tr
            .parent
            .and_then(|id| project.track(id))
            .map_or("Master", |t| t.name.as_str());
        let target = format!("{base}.output");
        let mut change = None;
        let menu = egui::ComboBox::from_id_salt(&target)
            .width(ui.available_width())
            .truncate()
            .selected_text(format!("→ {dest}"))
            .show_ui(ui, |ui| {
                let mut item = |group: Option<&Arc<Track>>| {
                    let id = group.map(|t| t.id);
                    let name = group.map_or("Master", |t| t.name.as_str());
                    let tag = id.map_or_else(|| "master".to_owned(), |id| id.0.to_string());
                    let click = named(
                        ui.selectable_label(id == tr.parent, name),
                        &format!("{target}.{tag}"),
                    );
                    if kit::clicked_on(
                        &click,
                        (
                            self.view.epoch(),
                            Owner::Track(tr.clone()),
                            group.map(|g| Owner::Track(g.clone())),
                        ),
                    ) && id != tr.parent
                    {
                        change = Some(id);
                        ui.close();
                    }
                };
                item(None);
                for group in project
                    .tracks
                    .iter()
                    .enumerate()
                    .filter(|(i, g)| g.is_group() && !span.contains(i))
                    .map(|(_, g)| g)
                {
                    item(Some(group));
                }
            });
        probe::identify(&menu.response, &target);
        if let Some(group) = change {
            self.workspace.group_edit(
                self.view,
                project,
                "Route track",
                Command::SetTrackGroup {
                    track: tr.id,
                    group,
                },
            );
        }
    }

    fn strip(&mut self, ui: &mut Ui, rect: Rect, channel: Channel<'_>) -> Option<TrackId> {
        let (base, name, accent, gain, source, owner) = match channel {
            Channel::Track(tr) => (
                format!("mixer.track.{}", tr.id.0),
                tr.name.as_str(),
                color(tr),
                tr.mix.gain,
                ListenPoint::Track(tr.id),
                Owner::Track((*tr).clone()),
            ),
            Channel::Bus(b) => (
                format!("mixer.bus.{}", b.id.0),
                b.name.as_str(),
                t::TEXT_MUTED,
                b.mix.gain,
                ListenPoint::Bus(b.id),
                Owner::Allocation(b.allocation.clone()),
            ),
            Channel::Master => (
                "mixer.master".into(),
                "Master",
                t::TEXT,
                self.project.master.gain,
                ListenPoint::Master,
                Owner::Master,
            ),
        };
        let level = self
            .levels
            .iter()
            .find(|l| l.point == source)
            .map(|l| (l.level, l.held));
        let surface = super::super::style::inner_card().shadow(t::CONTROL_SHADOW);
        ui.painter()
            .add(surface.paint(rect - surface.total_margin()));
        let inner = rect.shrink(t::SPACE_XS);
        let mut panel = child(ui, &base, inner, rect);
        let title = inner.with_min_y((inner.bottom() - t::BUTTON_HEIGHT).max(inner.top()));
        let controls = inner.with_max_y(title.top() - t::SPACE_XS);
        let mut controls_ui = child(&mut panel, "strip-scroll", controls, inner);
        ScrollArea::vertical()
            .id_salt("mixer-controls")
            .auto_shrink([false, false])
            .show(&mut controls_ui, |ui| {
                ui.spacing_mut().item_spacing.y = t::SPACE_XS;
                // Each section has the same height on all strips, including ones with no sends.
                let has_buses = !self.project.buses.is_empty();
                let top = if has_buses {
                    t::SPACE_XL + t::CAPTION + t::SPACE_SM + t::SPACE_XL + t::SPACE_XS
                } else {
                    t::SPACE_XL
                };
                let perf = &self.view.session.perf;
                let show_inputs = !perf.arming.tracks.is_empty() || self.audio;
                let top = if show_inputs {
                    top + t::CAPTION + t::SPACE_SM
                } else {
                    top
                };
                let grouped = self.grouped;
                let top =
                    top + if self.devices {
                        t::CAPTION + t::SPACE_SM
                    } else {
                        0.
                    } + if grouped {
                        t::BUTTON_HEIGHT + t::SPACE_XS
                    } else {
                        0.
                    };
                let top = if perf.writing.is_some() && has_buses {
                    top + t::CAPTION + t::SPACE_SM
                } else {
                    top
                };
                let fixed = top + t::BUTTON_HEIGHT + t::SPACE_XL + t::SPACE_XS * 3.0;
                let fader = (controls.height() - fixed)
                    .max(t::FADER_CAP_HEIGHT + t::SPACE_XXL + t::CAPTION + t::SPACE_SM);
                let section = |ui: &mut Ui, height: f32| {
                    ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover())
                        .0
                };
                let top_rect = section(ui, top);
                let mut first = child(ui, "sends", top_rect, top_rect);
                if self.devices {
                    self.devices_row(&mut first, &base, channel);
                }
                if grouped && let Channel::Track(tr) = channel {
                    self.destination(&mut first, tr, &base);
                }
                if let Channel::Track(tr) = channel
                    && tr.is_audio()
                    && tr.frozen.is_none()
                {
                    let r = section(&mut first, t::CAPTION + t::SPACE_XS);
                    super::super::inputs::button(
                        &mut first,
                        r,
                        &base,
                        &self.workspace.handle,
                        self.view,
                        tr,
                    );
                } else if let Channel::Track(tr) = channel
                    && perf.arming.tracks.contains(&tr.id)
                {
                    let source = super::super::transport::input_name(perf.arming.input(tr.id));
                    let row = first.add(
                        egui::Label::new(
                            RichText::new(source).size(t::CAPTION).color(t::METER_CLIP),
                        )
                        .truncate(),
                    );
                    named(row, &format!("{base}.input")).on_hover_text(source);
                }
                if let Channel::Track(tr) = channel
                    && let Some(text) =
                        super::super::writing::strip_label(&self.workspace.handle, self.view, tr)
                {
                    let row = first.add(
                        egui::Label::new(RichText::new(text).size(t::CAPTION).color(t::METER_CLIP))
                            .truncate(),
                    );
                    named(row, &format!("{base}.automation"));
                }
                match channel {
                    Channel::Track(tr) if has_buses => self.sends(&mut first, tr, accent),
                    Channel::Bus(b) => {
                        let sends = self
                            .project
                            .tracks
                            .iter()
                            .flat_map(|tr| &tr.sends)
                            .filter(|s| s.bus == b.id);
                        let count = sends.clone().count();
                        let pre = sends.filter(|s| s.tap == SendTap::Pre).count();
                        let label = if count == 1 { "send" } else { "sends" };
                        let sources = first.label(
                            RichText::new(format!("{count} {label} in · {pre} Pre"))
                                .size(t::CAPTION),
                        );
                        named(sources, &format!("{base}.sources"));
                    }
                    Channel::Master => {
                        if let Some(stats) = &self.workspace.engine.stats {
                            first.label(format!("Limiter {:.1} dB", stats.line().limiter_db));
                        }
                    }
                    _ => {}
                }
                let lane = |target| match channel {
                    Channel::Track(tr) => {
                        LaneControl::new(&self.workspace.handle, self.view, tr, target)
                    }
                    _ => None,
                };
                let level_rect = section(ui, fader);
                let mut gain_ui = child(ui, "gain", level_rect, level_rect);
                let gain = gain_ui
                    .with_layout(Layout::top_down(Align::Center), |ui| {
                        self.edits.adjust(
                            ui,
                            gain * 0.5,
                            owner.clone(),
                            lane(LaneTarget::Volume),
                            2.,
                            |ui, v| kit::channel_level(ui, &base, name, v, accent, level),
                        )
                    })
                    .inner;
                if let Some(gain) = gain {
                    let gain = gain * 2.0;
                    match channel {
                        Channel::Track(tr) => {
                            self.controls(tr)
                                .mix("Adjust gain", Some(gain), None, None, None)
                        }
                        Channel::Bus(b) => {
                            self.workspace.handle.submit_bus_mix(
                                self.view.epoch(),
                                (*b).clone(),
                                BusMixEdit::Gain(gain),
                            );
                        }
                        Channel::Master => self
                            .workspace
                            .handle
                            .user("Adjust gain", Command::SetMasterGain { gain }),
                    }
                }
                if level.is_some_and(|(v, _)| v.iter().any(|&v| v > 0.0)) {
                    ui.ctx().request_repaint_after(crate::ui::PLAYING_FRAME);
                }
                let pan_rect = section(ui, t::SPACE_XL);
                let mut pan_ui = child(ui, "pan", pan_rect, pan_rect);
                let pan = match channel {
                    Channel::Track(tr) => Some(tr.mix.pan),
                    Channel::Bus(b) => Some(b.mix.pan),
                    Channel::Master => None,
                };
                if let Some(pan) = pan
                    && let Some(pan) = self.edits.adjust(
                        &mut pan_ui,
                        pan,
                        owner.clone(),
                        lane(LaneTarget::Pan),
                        1.,
                        |ui, v| pan_slider(ui, v, &base),
                    )
                {
                    match channel {
                        Channel::Track(tr) => {
                            self.controls(tr)
                                .mix("Adjust pan", None, Some(pan), None, None)
                        }
                        Channel::Bus(b) => {
                            self.workspace.handle.submit_bus_mix(
                                self.view.epoch(),
                                (*b).clone(),
                                BusMixEdit::Pan(pan),
                            );
                        }
                        Channel::Master => {}
                    }
                }
                let buttons = section(ui, t::BUTTON_HEIGHT);
                let mut switches = child(ui, "switches", buttons, buttons);
                switches.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = t::SPACE_XS;
                    match channel {
                        Channel::Track(tr) => self.controls(tr).switches(ui, &base, None),
                        Channel::Bus(b) => {
                            let button = kit::icon_button(
                                ui,
                                &format!("{base}.mute"),
                                &format!("Mute {name}"),
                                Icon::Mute,
                                b.mix.mute,
                            );
                            if let Some((_, on)) = kit::clicked_target(
                                &button,
                                self.view.epoch(),
                                (owner.clone(), b.mix.mute),
                            ) {
                                let mute = !on;
                                self.workspace.handle.submit_bus_mix(
                                    self.view.epoch(),
                                    (*b).clone(),
                                    BusMixEdit::Mute(mute),
                                );
                            }
                        }
                        Channel::Master => {}
                    }
                });
            });
        probe::mark(
            &panel,
            "viewport",
            format_args!("{name} mixer viewport"),
            inner,
        );
        let mut tag = child(&mut panel, "title", title, title);
        tag.horizontal_centered(|ui| {
            if let Channel::Track(tr) = channel {
                if tr.is_group() {
                    let (rect, _) =
                        ui.allocate_exact_size(vec2(t::SPACE_LG, t::BUTTON_HEIGHT), Sense::hover());
                    self.workspace.groups.chevron(ui, tr, rect, &base);
                }
                if tr.frozen.is_some() {
                    let (rect, _) =
                        ui.allocate_exact_size(vec2(t::SPACE_XL, t::BUTTON_HEIGHT), Sense::hover());
                    super::super::freeze::snowflake(ui, rect, self.view, tr, &base);
                } else if let Some(who) = &tr.owner {
                    let activity = self
                        .workspace
                        .agent
                        .status(|s| format!("{:?}", s.activity(who)).to_lowercase());
                    let label = format!("{who} · {activity}");
                    let avatar = kit::avatar(ui, &format!("{base}.avatar"), who, t::AGENT);
                    let owner = ui.interact(avatar.rect, avatar.id.with("owner"), Sense::hover());
                    owner
                        .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &label));
                    named(owner.accessible_name(&label), &format!("{base}.owner"))
                        .on_hover_text(label);
                }
                let face = egui::Button::new(RichText::new(name).color(t::GROUND).strong())
                    .corner_radius(t::RADIUS_PILL)
                    .fill(accent);
                let response =
                    ui.add_sized(vec2(ui.available_width(), ui.available_height()), face);
                let response = named(response, &format!("{base}.select"));
                if !tr.is_group() {
                    egui::Popup::context_menu(&response)
                        .id(response
                            .id
                            .with((self.view.epoch(), Arc::as_ptr(&tr.allocation))))
                        .show(|ui| super::super::freeze::menu(ui, self.view, tr, &base));
                }
                return kit::clicked_target(&response, self.view.epoch(), owner.clone())
                    .map(|_| tr.id);
            }
            if matches!(channel, Channel::Master)
                && let Some(engine) = &self.workspace.engine.supervisor
            {
                let face = egui::Button::new(RichText::new(name).color(t::GROUND).strong())
                    .corner_radius(t::RADIUS_PILL)
                    .fill(t::TEXT);
                let menu = named(ui.put(title, face), "mixer.master.name")
                    .on_hover_text("Master menu · Reset held peaks on all strips");
                egui::Popup::menu(&menu).show(|ui| {
                    let reset = kit::button(ui, "mixer.peaks.reset", "Reset peaks");
                    if kit::clicked_on(&reset, self.view.epoch()) {
                        engine.reset_levels();
                        ui.close();
                    }
                });
                return None;
            }
            let (fill, ink) = match channel {
                Channel::Master => (t::TEXT, t::GROUND),
                _ => (t::CONTROL, t::TEXT),
            };
            ui.painter().rect_filled(title, t::RADIUS_PILL, fill);
            let label = ui.put(
                title,
                egui::Label::new(RichText::new(name).color(ink).strong())
                    .halign(Align::Center)
                    .truncate(),
            );
            named(label, &format!("{base}.name"));
            None
        })
        .inner
    }

    fn controls<'a>(&'a self, track: &'a Arc<Track>) -> TrackControls<'a> {
        TrackControls {
            track,
            view: self.view,
            handle: &self.workspace.handle,
        }
    }

    fn sends(&mut self, ui: &mut Ui, tr: &Arc<Track>, accent: Color32) {
        ScrollArea::horizontal()
            .id_salt("send-knobs")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for bus in &self.project.buses {
                        let id = format!("mixer.track.{}.send.{}.level", tr.id.0, bus.id.0);
                        ui.push_id(&id, |ui| {
                            ui.allocate_ui_with_layout(
                                vec2(t::SPACE_XXXL, ui.available_height()),
                                Layout::top_down(Align::Center),
                                |ui| self.send_control(ui, &id, tr, bus, accent),
                            );
                        });
                    }
                })
            });
    }

    fn send_control(
        &mut self,
        ui: &mut Ui,
        id: &str,
        tr: &Arc<Track>,
        bus: &Arc<Bus>,
        accent: Color32,
    ) {
        ui.spacing_mut().item_spacing.y = t::SPACE_XS;
        ui.spacing_mut().button_padding.x = t::SPACE_XS;
        let send = tr.sends.iter().find(|s| s.bus == bus.id);
        let current = send.map_or(0.0, |s| s.level) * 0.5;
        let slot = SendSlot(tr.clone(), bus.clone());
        let owner = send.map_or_else(
            || Owner::FreeSend(slot.clone()),
            |s| Owner::Allocation(s.allocation.clone()),
        );
        let lane = LaneControl::new(
            &self.workspace.handle,
            self.view,
            tr,
            LaneTarget::Send { bus: bus.id },
        );
        let value = self.edits.adjust(ui, current, owner, lane, 2., |ui, v| {
            kit::parameter_knob(
                ui,
                id,
                &bus.name,
                v,
                accent,
                kit::KnobFace {
                    compact: true,
                    ..Default::default()
                },
            )
            .on_hover_text(format!("{} to {}: {:.0}%", tr.name, bus.name, *v * 200.0))
        });
        if let Some(value) = value {
            self.send_level(&slot, send, value * 2.0);
        }
        slot.tap_button(ui, &self.workspace.handle, self.view.epoch(), send);
    }

    fn send_level(&self, slot: &SendSlot, send: Option<&Send>, level: f32) {
        let SendSlot(tr, bus) = slot;
        if let Some(target) = send {
            submit_send_level(
                &self.workspace.handle,
                self.view.epoch(),
                tr.id,
                target.clone(),
                level,
            );
        } else {
            let cmd = Command::SetSend {
                track: tr.id,
                bus: bus.id,
                level: Some(level),
            };
            slot.submit(
                &self.workspace.handle,
                self.view.epoch(),
                "Add send",
                vec![cmd],
            );
        }
    }
}

pub(in crate::ui::next) struct TrackControls<'a> {
    pub track: &'a Arc<Track>,
    pub view: &'a View,
    pub handle: &'a Handle,
}

impl TrackControls<'_> {
    fn submit(&self, label: &str, cmd: Command) {
        let tr = self.track.clone();
        self.handle.submit_checked(
            self.view.epoch(),
            user_tx(label, cmd),
            "The track owning this control changed",
            move |p| p.track(tr.id).is_some_and(|live| Arc::ptr_eq(live, &tr)),
        );
    }

    fn mix(
        &self,
        label: &str,
        gain: Option<f32>,
        pan: Option<f32>,
        mute: Option<bool>,
        solo: Option<bool>,
    ) {
        self.submit(
            label,
            Command::SetMix {
                track: self.track.id,
                gain,
                pan,
                mute,
                solo,
            },
        );
    }

    pub fn switches(&self, ui: &mut Ui, base: &str, locked: Option<bool>) {
        let tr = self.track;
        let input = self.view.session.perf.arming.audio.get(&tr.id);
        let mut toggle = |suffix: &str, verb: &str, icon: Icon, state: bool| {
            let response = kit::icon_button(
                ui,
                &format!("{base}.{suffix}"),
                &format!("{verb} {}", tr.name),
                icon,
                state,
            );
            if icon == Icon::Arm
                && (state
                    || ui.data(|d| {
                        d.get_temp::<bool>(egui::Id::unique("record.arm_hint"))
                            .unwrap_or_default()
                    }))
            {
                ui.painter().circle_stroke(
                    response.rect.center(),
                    response.rect.width() * 0.5 - t::STROKE_WIDTH,
                    egui::Stroke::new(t::STROKE_WIDTH, t::METER_CLIP),
                );
            }
            kit::clicked_on(
                &response,
                (
                    self.view.epoch(),
                    Owner::Track(tr.clone()),
                    state,
                    input.cloned(),
                ),
            )
        };
        if toggle("mute", "Mute", Icon::Mute, tr.mix.mute) {
            self.mix("Mute track", None, None, Some(!tr.mix.mute), None);
        }
        if toggle("solo", "Solo", Icon::Solo, tr.mix.solo) {
            self.mix("Solo track", None, None, None, Some(!tr.mix.solo));
        }
        let armed = self.view.session.perf.armed(tr.id);
        let arm = !tr.is_group() && tr.frozen.is_none() && toggle("arm", "Arm", Icon::Arm, armed);
        let lock = locked.is_some_and(|state| toggle("lock", "Lock for agents", Icon::Lock, state));
        if arm {
            if tr.is_audio() && !armed && input.is_none() {
                super::super::inputs::choose(ui, base);
            } else {
                self.submit(
                    "Arm recording",
                    Command::ArmTrack {
                        track: tr.id,
                        armed: !armed,
                    },
                );
            }
        }
        if let Some(locked) = locked
            && lock
        {
            let target = crate::model::LockTarget::Track(tr.id);
            if locked {
                self.submit("Unlock", Command::Unlock { target });
            } else {
                self.submit("Lock", Command::Lock { target });
            }
        }
    }
}

fn user_tx(label: &str, cmd: Command) -> Transaction {
    Transaction {
        label: label.into(),
        author: Author::User,
        at: At::Now,
        cmds: vec![cmd],
    }
}

fn pan_text(pan: f32) -> String {
    if pan.abs() < 0.005 {
        "C".to_string()
    } else {
        format!(
            "{}{:.0}",
            if pan < 0.0 { "L" } else { "R" },
            pan.abs() * 100.0
        )
    }
}

fn pan_slider(ui: &mut Ui, pan: &mut f32, base: &str) -> Response {
    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
        ui.spacing_mut().slider_width = (ui.available_width() - t::SPACE_XXXL).max(t::SPACE_XL);
        let r = pan_rail(ui, pan);
        ui.weak(pan_text(*pan));
        named(r.accessible_name("Pan"), &format!("{base}.pan"))
    })
    .inner
}

#[cfg(test)]
mod tests;

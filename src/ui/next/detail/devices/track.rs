use super::{Chain, Gesture, identify, kit, tokens};
use crate::{
    command::Command,
    library::Destination,
    model::{Role, TrackId},
};
use egui::{Button, RichText, Ui};

const SETTINGS: &str = "Track settings";

#[derive(Clone, PartialEq)]
struct Fields {
    name: String,
    role: Role,
    owner: String,
    style: String,
    port: String,
    channel: u8,
}

pub(super) struct Settings {
    target: (u64, Destination),
    original: Fields,
    edit: Fields,
}

impl Settings {
    fn new(chain: &Chain<'_>) -> Self {
        let track = chain.track;
        let owner = track.owner.clone().unwrap_or_default();
        let style = chain
            .view
            .session
            .project
            .styles
            .get(&owner)
            .cloned()
            .unwrap_or_default();
        let original = Fields {
            name: track.name.clone(),
            role: track.role,
            owner,
            style,
            port: track
                .midi_out
                .as_ref()
                .map(|p| p.port.clone())
                .unwrap_or_default(),
            channel: track.midi_out.as_ref().map_or(1, |p| p.channel + 1),
        };
        Self {
            target: (chain.view.epoch(), Destination::new(track)),
            edit: original.clone(),
            original,
        }
    }
    fn commands(&self, track: TrackId) -> Vec<Command> {
        let e = &self.edit;
        let old = &self.original;
        let optional = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_owned());
        let mut cmds = Vec::new();
        if e.name != old.name {
            cmds.push(Command::RenameTrack {
                track,
                name: e.name.trim().into(),
            });
        }
        if e.role != old.role {
            cmds.push(Command::SetRole {
                track,
                role: e.role,
            });
        }
        if e.owner != old.owner {
            cmds.push(Command::SetOwner {
                track,
                owner: optional(&e.owner),
            });
        }
        if !e.owner.trim().is_empty() && e.style != old.style {
            cmds.push(Command::SetStyle {
                player: e.owner.trim().into(),
                style: optional(&e.style),
            });
        }
        if e.port != old.port || e.channel != old.channel {
            cmds.push(Command::SetMidiOut {
                track,
                port: optional(&e.port),
                channel: Some(e.channel - 1),
            });
        }
        cmds
    }
}

pub(super) fn settings(ui: &mut Ui, chain: &Chain<'_>, state: &mut Option<Settings>) {
    let track = chain.track;
    let base = format!("track.{}", track.id.0);
    let target = (chain.view.epoch(), Destination::new(track));
    let button = ui
        .scope(|ui| {
            ui.set_max_width(tokens::CLIP_WIDTH);
            ui.add(
                Button::new((
                    kit::icon::Icon::Draw.text(),
                    RichText::new(&track.name).strong(),
                ))
                .truncate()
                .corner_radius(tokens::RADIUS_PILL),
            )
        })
        .inner
        .on_hover_text(format!("{SETTINGS} · {}", track.name));
    identify(&button, &format!("{base}.settings"), SETTINGS);
    if kit::clicked_on(&button, target.clone()) {
        *state = Some(Settings::new(chain));
    }
    let Some(settings) = state else {
        return;
    };
    if settings.target != target {
        *state = None;
        return;
    }
    let mut open = true;
    let mut saved = false;
    egui::Window::new(SETTINGS)
        .id(egui::Id::unique("next.track-settings"))
        .open(&mut open)
        .show(ui.ctx(), |ui| {
            let text = |ui: &mut Ui, suffix: &str, label: &str, value: &mut String| {
                ui.label(label);
                let field = ui.text_edit_singleline(value);
                identify(&field, &format!("{base}.{suffix}"), label);
                field
            };
            let e = &mut settings.edit;
            text(ui, "rename", "Track name", &mut e.name);
            let role = egui::ComboBox::from_label("Role")
                .selected_text(format!("{:?}", e.role))
                .show_ui(ui, |ui| {
                    for r in [
                        Role::Drums,
                        Role::Bass,
                        Role::Chords,
                        Role::Lead,
                        Role::Pad,
                        Role::Percussion,
                        Role::Fx,
                        Role::Other,
                    ] {
                        let name = format!("{r:?}");
                        let choice = ui.selectable_value(&mut e.role, r, &name);
                        identify(&choice, &format!("{base}.role.{name}"), &name);
                    }
                });
            identify(&role.response, &format!("{base}.role"), "Role");
            if text(ui, "owner", "Player", &mut e.owner).changed() {
                e.style = chain
                    .view
                    .session
                    .project
                    .styles
                    .get(e.owner.trim())
                    .cloned()
                    .unwrap_or_default();
                settings.original.style = e.style.clone();
            }
            ui.add_enabled_ui(!e.owner.trim().is_empty(), |ui| {
                text(ui, "style", "Player style", &mut e.style);
            });
            let routing = chain.handle.shared().routing();
            let dest = egui::ComboBox::from_label("MIDI output")
                .selected_text(if e.port.is_empty() { "Off" } else { &e.port })
                .show_ui(ui, |ui| {
                    let off = ui.selectable_value(&mut e.port, String::new(), "Off");
                    identify(&off, &format!("{base}.midi.off"), "Off");
                    for p in routing.ports.iter().filter(|p| p.output) {
                        let (label, destination) =
                            crate::ui::midi_panel::output_choice(&routing.ports, p);
                        let id = format!("{base}.midi.port.{}.{}", p.client, p.port);
                        let select = ui
                            .push_id(&id, |ui| {
                                ui.selectable_value(&mut e.port, destination, &label)
                            })
                            .inner;
                        identify(&select, &id, &label);
                    }
                });
            identify(
                &dest.response,
                &format!("{base}.midi.output"),
                "MIDI output",
            );
            if !e.port.is_empty() {
                let channel = ui.add(
                    egui::DragValue::new(&mut e.channel)
                        .range(1..=16)
                        .prefix("Channel "),
                );
                identify(&channel, &format!("{base}.midi.channel"), "MIDI channel");
                if crate::midi::router::find(routing.ports.iter().filter(|p| p.output), &e.port)
                    .is_none()
                {
                    ui.label(format!("MIDI output {} is unavailable.", e.port));
                }
            }
            let cmds = settings.commands(track.id);
            let ready = !cmds.is_empty() && !settings.edit.name.trim().is_empty();
            if ui
                .add_enabled_ui(ready, |ui| {
                    kit::button(ui, &format!("{base}.apply"), "Apply track settings")
                })
                .inner
                .clicked()
            {
                let (epoch, destination) = settings.target.clone();
                let edit = Gesture {
                    label: format!("Edit {}", track.name),
                    cmds,
                };
                drop(chain.handle.submit_checked(
                    epoch,
                    edit.transaction(),
                    "The track changed",
                    move |project| destination.matches(project),
                ));
                saved = true;
            }
        });
    if saved || !open {
        *state = None;
    }
}

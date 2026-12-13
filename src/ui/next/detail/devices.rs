//! The selected track's instrument and insert chain, in signal order.

mod card;
mod modulation;
mod parameters;
mod track;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::{
    agent::profile::{Profile, Profiles},
    api::EngineApi,
    conductor::{Handle, View},
    engine::{params::Parameters, supervisor::StripInfo},
    model::{InsertId, ModTarget, StripRef, Track, TrackId},
    ui::{
        next::{
            devices::{self, Device, Gesture, Place},
            kit,
            selection::EditSelection,
            state::DragPayload,
            style, tokens,
        },
        probe,
    },
};
use egui::{Align, Color32, Layout, Response, RichText, ScrollArea, Ui};

#[derive(Default)]
pub(in crate::ui::next) struct Devices {
    params: parameters::Panel,
    actions: Actions,
    settings: Option<track::Settings>,
    profiles: ProfileCache,
    drop_target: DropTarget,
}

#[derive(Default)]
struct ProfileCache {
    entries: BTreeMap<String, Option<Profile>>,
    refresh: Option<Instant>,
}

impl ProfileCache {
    fn get(&mut self, home: &std::path::Path, plugin: &str, now: Instant) -> Option<&Profile> {
        if self.refresh.is_none_or(|deadline| now >= deadline) {
            self.entries.clear();
            self.refresh = Some(now + Duration::from_secs(2));
        }
        self.entries
            .entry(plugin.to_owned())
            .or_insert_with(|| Profiles::at(home).load(plugin))
            .as_ref()
    }
}

#[derive(Default)]
struct Actions {
    modulation: Option<modulation::Edit>,
    message: Option<String>,
}

struct Chain<'a> {
    handle: &'a Handle,
    engine: &'a EngineApi,
    view: &'a View,
    track: &'a Arc<Track>,
    slots: &'a [StripInfo],
    color: Color32,
}

impl Chain<'_> {
    /// Adding or moving at a gap depends on the order of the chain and its owner.
    fn install(&self, gesture: Option<Gesture>) {
        let Some(gesture) = gesture else { return };
        let shown = self.track.clone();
        drop(self.handle.submit_checked(
            self.view.epoch(),
            gesture.transaction(),
            "The device chain changed",
            move |project| {
                project
                    .track(shown.id)
                    .is_some_and(|track| same_chain(&shown, track))
            },
        ));
    }

    fn edit_device(&self, device: &Device, gesture: Gesture) {
        let insert = match device.place {
            Place::Instrument(_) => None,
            Place::Insert(id) => Some(id),
        };
        drop(self.handle.submit_device_edit(
            self.view.epoch(),
            self.track.id,
            insert,
            Some(device.plugin.clone()),
            gesture.transaction(),
        ));
    }
}

fn same_chain(a: &Track, b: &Track) -> bool {
    Arc::ptr_eq(&a.allocation, &b.allocation)
        && a.instrument.as_ref().map(|d| d.instance())
            == b.instrument.as_ref().map(|d| d.instance())
        && a.inserts
            .iter()
            .map(|d| d.instance())
            .eq(b.inserts.iter().map(|d| d.instance()))
}

/// egui hands over a payload on release. Keep the chain painted before
/// the press, even if a replacement would draw at exactly the same position.
#[derive(Default)]
struct DropTarget {
    frame: u64,
    displayed: Option<(u64, Arc<Track>)>,
}

impl DropTarget {
    fn accepts(&mut self, ui: &Ui, chain: &Chain<'_>) -> bool {
        let frame = ui.ctx().cumulative_frame_nr();
        let (held, cancelled) = ui.input(|i| {
            (
                i.pointer.any_down(),
                !i.focused || i.key_pressed(egui::Key::Escape),
            )
        });
        let epoch = chain.view.epoch();
        let matches = !cancelled
            && frame <= self.frame + 1
            && self.displayed.as_ref().is_some_and(|(project, track)| {
                *project == epoch
                    && (Arc::ptr_eq(track, chain.track) || same_chain(track, chain.track))
            });
        self.frame = frame;
        if cancelled || (held && !matches) {
            self.displayed = None;
        } else if !held {
            self.displayed = Some((epoch, chain.track.clone()));
        }
        matches
    }
}

fn controls(handle: &Handle, d: &Device) -> Option<Arc<Parameters>> {
    match d.place {
        Place::Instrument(track) => handle.shared().controls(track, &d.plugin),
        Place::Insert(insert) => handle
            .shared()
            .insert_controls(insert)
            .filter(|b| b.plugin == d.plugin),
    }
}

fn prefix(place: Place) -> String {
    match place {
        Place::Instrument(track) => format!("device.{}", track.0),
        Place::Insert(insert) => format!("insert.{}", insert.0),
    }
}

fn identify(response: &Response, id: &str, name: &str) {
    probe::identify(&response.clone().accessible_name(name), id);
}

fn submit(handle: &Handle, gesture: Option<Gesture>) {
    if let Some(gesture) = gesture {
        drop(handle.submit(gesture.transaction()));
    }
}

impl Devices {
    pub(in crate::ui::next) fn finish(&mut self, ui: &Ui, handle: &Handle) {
        self.params.finish(ui, handle);
    }
    pub(in crate::ui::next) fn show(
        &mut self,
        ui: &mut Ui,
        handle: &Handle,
        engine: &EngineApi,
        id: TrackId,
        view: &View,
        selection: &mut EditSelection,
    ) {
        let project = &view.session.project;
        let Some(track) = project.track(id) else {
            return;
        };
        let strip = StripRef::Track { track: id };
        let slots = engine
            .supervisor
            .as_ref()
            .map(|s| s.status())
            .unwrap_or_default();
        let chain = Chain {
            handle,
            engine,
            view,
            track,
            slots: &slots,
            color: tokens::TRACKS[usize::from(track.color) % tokens::TRACKS.len()].1,
        };
        let can_drop = self.drop_target.accepts(ui, &chain);
        let devices = devices::chain(project, strip, &engine.registry);
        ui.horizontal_wrapped(|ui| {
            let first_row = ui.cursor().top();
            super::tabs(ui, selection, view, track, handle.clock().1);
            ui.label(RichText::new(&track.name).strong());
            let count = match devices.len() {
                0 => "no devices".to_owned(),
                1 => "1 device".to_owned(),
                n => format!("{n} devices"),
            };
            let summary = super::note(
                ui,
                track
                    .owner
                    .as_ref()
                    .map_or(count.clone(), |owner| format!("played by {owner}, {count}")),
            );
            if let Some(message) = &self.actions.message {
                super::note(ui, message);
            }
            const MODULATE: &str = "Modulate MIDI CC";
            let button_width = |label: &str| {
                let text = egui::WidgetText::from(label).into_galley(
                    ui,
                    None,
                    f32::INFINITY,
                    egui::TextStyle::Button,
                );
                let padding =
                    ui.spacing().button_padding.x + ui.visuals().widgets.inactive.bg_stroke.width;
                text.size().x + 2.0 * padding
            };
            let settings_width = button_width(track::SETTINGS);
            let actions_width =
                settings_width + ui.spacing().item_spacing.x + button_width(MODULATE);
            let latency = format!("Latency {} frames", card::latency(track, &slots));
            if ui.available_size_before_wrap().x >= actions_width + button_width(&latency) {
                let delay = super::note(ui, &latency);
                identify(&delay, "device.chain.latency", &latency);
            } else {
                summary.on_hover_text(latency);
            }
            if ui.cursor().top() > first_row || ui.available_size_before_wrap().x < actions_width {
                ui.end_row();
            }
            let actions = Layout::right_to_left(Align::Center).with_main_wrap(true);
            ui.with_layout(actions, |ui| {
                if kit::button(ui, "modulator.midi", MODULATE).clicked() {
                    self.actions.modulation =
                        Some(modulation::Edit::cc(track, &view.session.project, 1));
                }
                if ui.available_size_before_wrap().x < settings_width {
                    ui.end_row();
                }
                track::settings(ui, &chain, &mut self.settings);
            });
        });
        let height = ui.available_height().clamp(
            tokens::DEVICE_CARD_HEIGHT - tokens::PARAM_ROW_HEIGHT,
            tokens::DEVICE_CARD_HEIGHT,
        );
        ScrollArea::both()
            .id_salt(("device-chain", id))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    for (i, d) in devices.iter().enumerate() {
                        if i > 0 {
                            card::arrow(ui, height);
                        }
                        let response = self.card(ui, &chain, d, (i, devices.len()), height);
                        let at = ui
                            .input(|input| input.pointer.hover_pos())
                            .map_or(i, |p| devices::drop_gap(i, p.x, response.rect.center().x));
                        if can_drop {
                            accept_drop(&response, &chain, at);
                        }
                    }
                    if !devices.is_empty() {
                        card::arrow(ui, height);
                    }
                    let end = card::add_tile(ui, &chain, height);
                    if can_drop {
                        accept_drop(&end, &chain, devices.len());
                    }
                });
                self.loose_modulators(ui, &chain, &devices);
            });
        modulation::show(ui, &chain, &mut self.actions.modulation);
    }

    /// One device: its header, knobs and modulators, and its plugin's state at the foot.
    fn card(
        &mut self,
        ui: &mut Ui,
        chain: &Chain<'_>,
        d: &Device,
        place: (usize, usize),
        height: f32,
    ) -> Response {
        let profile = self
            .profiles
            .get(&chain.engine.data_dir, &d.plugin, Instant::now());
        let name = prefix(d.place);
        // As wide as its knobs and modulators, and never narrower than its header needs.
        let modulators = if d.modulators.is_empty() {
            0.0
        } else {
            card::MODULATOR_WIDTH + tokens::SPACE_SM
        };
        let width = (self.params.grid_width(ui, d) + modulators).max(tokens::DEVICE_CARD_WIDTH);
        let card = style::inner_card()
            .shadow(tokens::CONTROL_SHADOW)
            .show(ui, |ui| {
                ui.set_width(width);
                ui.set_height(height - (tokens::SPACE_SM + tokens::HAIRLINE) * 2.0);
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    card::header(ui, chain, d, &name, place, &mut self.params);
                    ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                        card::status(ui, chain, d, &name);
                        ui.with_layout(Layout::left_to_right(Align::Min), |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(width - modulators);
                                if let Some(bank) = controls(chain.handle, d) {
                                    self.params.show(
                                        ui,
                                        chain,
                                        d,
                                        &bank,
                                        profile,
                                        &mut self.actions,
                                    );
                                }
                            });
                            if d.modulators.is_empty() {
                                return;
                            }
                            ScrollArea::vertical()
                                .id_salt((&name, "modulators"))
                                .show(ui, |ui| {
                                    for (param, m) in &d.modulators {
                                        let bank = controls(chain.handle, d);
                                        let label =
                                            bank.as_ref().and_then(|b| b.get(*param)).map_or_else(
                                                || format!("parameter {param}"),
                                                |p| p.name.clone(),
                                            );
                                        if card::modulator(
                                            ui,
                                            &format!("{name}.mod.{param}"),
                                            &label,
                                            m,
                                            chain.color,
                                        )
                                        .clicked()
                                        {
                                            self.actions.modulation =
                                                Some(modulation::Edit::parameter(
                                                    chain.track.id,
                                                    d,
                                                    *param,
                                                    label,
                                                    m.clone(),
                                                ));
                                        }
                                    }
                                });
                        });
                    });
                });
            })
            .response;
        card.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Group, card.enabled(), &d.name));
        identify(&card, &format!("{name}.card"), &d.name);
        card
    }

    /// Modulators on a MIDI controller or on a device that is not on the track.
    fn loose_modulators(&mut self, ui: &mut Ui, chain: &Chain<'_>, devices: &[Device]) {
        let track = chain.track;
        for m in chain.view.session.project.modulators.iter() {
            if m.track != track.id {
                continue;
            }
            let name = match m.target {
                ModTarget::Cc { controller } => format!("MIDI CC {controller}"),
                ModTarget::Param { insert, id }
                    if !devices.iter().any(|d| {
                        d.place == insert.map_or(Place::Instrument(track.id), Place::Insert)
                    }) =>
                {
                    format!(
                        "Unavailable {} parameter {id}",
                        insert.map_or_else(|| "instrument".to_owned(), |i| i.to_string())
                    )
                }
                _ => continue,
            };
            let id = format!("modulator.{}", modulation::key(m.target));
            if card::modulator(ui, &id, &name, &m.modulator, chain.color).clicked() {
                self.actions.modulation = Some(modulation::Edit::saved(
                    track,
                    m.target,
                    name,
                    m.modulator.clone(),
                ));
            }
        }
    }
}

fn accept_drop(response: &Response, chain: &Chain<'_>, at: usize) {
    let project = &chain.view.session.project;
    let strip = StripRef::Track {
        track: chain.track.id,
    };
    if egui::DragAndDrop::has_payload_of_type::<InsertId>(&response.ctx)
        && let Some(insert) = response.dnd_release_payload::<InsertId>()
    {
        chain.install(devices::move_insert(
            project,
            &chain.engine.registry,
            strip,
            *insert,
            at,
        ));
    } else if egui::DragAndDrop::has_payload_of_type::<DragPayload>(&response.ctx)
        && let Some(payload) = response.dnd_release_payload::<DragPayload>()
        && let DragPayload::Plugin(key) = &*payload
    {
        chain.install(devices::drop_plugin(
            project,
            &chain.engine.registry,
            strip,
            key,
            at,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installing_from_the_picker_keeps_the_displayed_chain() {
        use crate::model::{Insert, InsertId, Instrument, Role};

        let mut track = Track::new(TrackId(4), "Lead".into(), Role::Other);
        track.instrument = Some(Instrument::new("clap:keys".into()));
        track.inserts = [1, 2]
            .map(|id| Insert {
                id: InsertId(id),
                allocation: Default::default(),
                plugin: "clap:delay".into(),
                params: Default::default(),
                midi_effect: false,
                bypass: false,
            })
            .to_vec();
        let mut changed = track.clone();
        changed.name = "Solo".into();
        changed.inserts[0].bypass = true;
        assert!(same_chain(&track, &changed));
        changed.inserts.swap(0, 1);
        assert!(!same_chain(&track, &changed));
        let mut changed = track.clone();
        changed.inserts[1].allocation = Default::default();
        assert!(!same_chain(&track, &changed));
        let mut changed = track.clone();
        changed.instrument = Some(Instrument::new("clap:keys".into()));
        assert!(!same_chain(&track, &changed));
        let mut changed = track.clone();
        changed.allocation = Default::default();
        assert!(!same_chain(&track, &changed));
    }

    #[test]
    fn a_profile_written_after_the_chain_opens_reaches_the_cache() {
        let home = std::env::temp_dir().join(format!("km-v4-profile-{}", std::process::id()));
        let mut cache = ProfileCache::default();
        let now = Instant::now();
        assert!(cache.get(&home, "clap:gain", now).is_none());
        let profile = Profile {
            plugin: "clap:gain".into(),
            name: "Gain".into(),
            summary: "Level".into(),
            groups: vec![],
        };
        Profiles::at(&home).save_new(&profile).unwrap();
        assert!(cache.get(&home, "clap:gain", now).is_none());
        assert_eq!(
            cache.get(&home, "clap:gain", now + Duration::from_secs(2)),
            Some(&profile)
        );
        std::fs::remove_dir_all(home).unwrap();
    }
}

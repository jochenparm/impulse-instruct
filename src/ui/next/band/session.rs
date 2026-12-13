use egui::{RichText, Ui};

use super::{card, kit, line, segments, tokens};
use crate::{
    agent::{
        self,
        jam::{Adjustment, Sections},
    },
    conductor,
    ui::probe,
};

pub(in crate::ui::next) struct JamCard {
    pub(in crate::ui::next) running: bool,
    pub(in crate::ui::next) generation: u64,
    pub(in crate::ui::next) heat: f32,
    pub(in crate::ui::next) sections: Option<Sections>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::ui::next) enum Delivery {
    Draft,
    Owed,
    Ready,
    NoPart,
}

impl JamCard {
    pub(in crate::ui::next) fn delivery(
        &self,
        player: &str,
        draft: bool,
        prepared: bool,
    ) -> Delivery {
        if draft {
            Delivery::Draft
        } else if self
            .sections
            .as_ref()
            .is_some_and(|s| s.owed.iter().any(|name| name == player))
        {
            Delivery::Owed
        } else if prepared {
            Delivery::Ready
        } else {
            Delivery::NoPart
        }
    }
}

impl From<&agent::Status> for JamCard {
    fn from(s: &agent::Status) -> Self {
        Self {
            running: s.jam,
            generation: s.jam_generation,
            heat: s.heat,
            sections: s.sections.clone(),
        }
    }
}

pub(super) fn show(
    ui: &mut Ui,
    handle: &conductor::Handle,
    agent: &agent::Handle,
    view: &conductor::View,
    jam: &JamCard,
) {
    let running = jam.running;
    let generation = jam.generation;
    let sections = jam.sections.as_ref();
    card(ui, false, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Jam").strong());
            line(
                ui,
                "band.jam.state",
                if running { "Running" } else { "Stopped" },
            );
            let action = if running { "Stop jam" } else { "Start jam" };
            super::wrap_action(ui, action);
            let jam = kit::pill(ui, "band.jam", action, running);
            if let Some((generation, running)) =
                kit::clicked_target(&jam, view.epoch(), (generation, running))
                && handle.view().epoch() == view.epoch()
            {
                agent.jam_when(view.epoch(), generation, !running);
            }
        });
        let project = &view.session.project;
        if let Some(section) = sections.filter(|_| running) {
            let current = section
                .current
                .and_then(|id| project.scene(id))
                .map(|s| s.name.as_str());
            let next = section
                .next
                .and_then(|id| project.scene(id))
                .map(|s| s.name.as_str());
            ui.columns(2, |cols| {
                cols[0].weak("Now");
                line(
                    &mut cols[0],
                    "band.jam.current",
                    RichText::new(current.unwrap_or("Opening")).strong(),
                );
                cols[1].weak("Next");
                line(
                    &mut cols[1],
                    "band.jam.next",
                    RichText::new(next.unwrap_or("Planning")).strong(),
                );
                let landing = if section.held {
                    "Held".into()
                } else {
                    format!("At bar {}", section.switch_bar.saturating_add(1))
                };
                line(
                    &mut cols[1],
                    "band.jam.landing",
                    RichText::new(landing).small().color(tokens::TEXT_MUTED),
                );
            });
            let (_, tick) = handle.clock();
            let bar = view.bars(tick).bar_of(tick.max(0.0) as u64) as u32;
            let position = bar.saturating_sub(section.start_bar).saturating_add(1);
            let length = section.switch_bar.saturating_sub(section.start_bar).max(1);
            let text = if section.held {
                format!("Held · bar {position}")
            } else {
                format!("Bar {} of {length}", position.min(length))
            };
            line(
                ui,
                "band.jam.progress",
                RichText::new(text).monospace().small(),
            );
            if !section.held {
                segments(ui, position.min(length), length);
            }
            let owed = if !section.owed.is_empty() {
                format!("Waiting for {}", section.owed.join(", "))
            } else if next.is_some() {
                "All parts ready".into()
            } else {
                "Preparing the next section".into()
            };
            // One line, so a long band cannot push Extend and Hold out of the rail.
            let text = RichText::new(&owed).color(tokens::AGENT_TEXT);
            let label = ui.add(egui::Label::new(text).truncate());
            probe::identify(&label.on_hover_text(owed), "band.jam.owed");
        }
        let mut percent = (jam.heat * 100.0).round();
        ui.horizontal_wrapped(|ui| {
            ui.label("Heat");
            ui.spacing_mut().slider_width = (ui.available_width() - tokens::SPACE_XXXL)
                .clamp(tokens::SPACE_XL, tokens::METER_LENGTH);
            let slider = egui::Slider::new(&mut percent, 0.0..=100.0)
                .step_by(1.0)
                .show_value(false);
            let response = kit::slider(ui, slider, tokens::HEAT).accessible_name("Heat");
            probe::identify(&response, "band.heat");
            if response.changed() && handle.view().epoch() == view.epoch() {
                agent.set_heat(percent / 100.0);
            }
            line(
                ui,
                "band.heat.value",
                RichText::new(format!("{percent:.0} %")).monospace().small(),
            );
        });
        ui.horizontal_wrapped(|ui| adjustments(ui, agent, view, jam, Controls::Band));
    });
}

pub(in crate::ui::next) enum Controls<'a> {
    Band,
    Stage(Option<&'a crate::model::Scene>),
}

/// Both the pinned Jam card and the performance controls bind actions to
/// the exact section and generation that were visible when pressed.
pub(in crate::ui::next) fn adjustments(
    ui: &mut Ui,
    agent: &agent::Handle,
    view: &conductor::View,
    jam: &JamCard,
    controls: Controls<'_>,
) {
    let section = jam
        .sections
        .as_ref()
        .filter(|s| jam.running && s.can_adjust);
    let held = section.is_some_and(|s| s.held);
    // A manual launch can change what Stage is playing while the leader
    // still schedules the same section. Use its displayed scene for both
    // the label and the press, without invalidating a press on a tempo edit.
    let (stage, sounding) = match controls {
        Controls::Band => (false, None),
        Controls::Stage(scene) => (true, scene),
    };
    let shown = section.map(|s| {
        (
            view.epoch(),
            jam.generation,
            s.start_bar,
            s.current,
            held,
            sounding.map(|scene| (scene.id, view.cursor_revision)),
        )
    });
    let extend = ui
        .add_enabled_ui(section.is_some() && !held, |ui| {
            if stage {
                action(
                    ui,
                    "stage.jam.extend",
                    "Extend 4 bars",
                    kit::icon::Icon::Extend,
                    None,
                )
            } else {
                kit::button(ui, "band.jam.extend", "Extend 4 bars")
            }
        })
        .inner;
    if kit::clicked_on(&extend, shown)
        && let Some(s) = section
    {
        agent.adjust_section_when(
            view.epoch(),
            jam.generation,
            s.start_bar,
            Adjustment::Extend,
        );
    }
    let label = if held { "Release hold" } else { "Hold section" };
    if !stage {
        super::wrap_action(ui, label);
    }
    let hold = ui
        .add_enabled_ui(section.is_some(), |ui| {
            if stage {
                let name = sounding.map_or("", |s| s.name.as_str());
                let text = if held || name.is_empty() {
                    label.into()
                } else {
                    format!("Hold {name}")
                };
                action(
                    ui,
                    "stage.jam.hold",
                    &text,
                    kit::icon::Icon::Hold,
                    Some(held),
                )
            } else {
                kit::pill(ui, "band.jam.hold", label, held)
            }
        })
        .inner;
    if kit::clicked_on(&hold, shown)
        && let Some(s) = section
    {
        agent.adjust_section_when(
            view.epoch(),
            jam.generation,
            s.start_bar,
            Adjustment::Hold(!held),
        );
    }
}

fn action(
    ui: &mut Ui,
    id: &str,
    name: &str,
    icon: kit::icon::Icon,
    selected: Option<bool>,
) -> egui::Response {
    ui.allocate_ui_with_layout(
        egui::vec2(tokens::STAGE_ACTION_WIDTH, tokens::STAGE_ACTION_ROW),
        egui::Layout::top_down(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.y = tokens::SPACE_XS;
            kit::stage_action(ui, id, name, icon, selected)
        },
    )
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        agent::Input,
        command::Session,
        model::SceneId,
        ui::next::screen_tests::{Screen, press, release},
    };

    fn section(start_bar: u32, scene: u32) -> Sections {
        Sections {
            current: Some(SceneId(scene)),
            start_bar,
            can_adjust: true,
            switch_bar: start_bar + 8,
            ..Sections::default()
        }
    }

    #[test]
    fn extend_and_stop_act_only_on_what_was_shown_when_pressed() {
        let (handle, _ports, _thread) = conductor::spawn(Session::default(), Box::new(|_| true));
        let view = handle.view();
        let (agent, sent) = agent::Handle::detached();
        let screen = Screen::new(egui::vec2(400.0, 500.0));
        let draw = |events, running, sections: Option<&Sections>| {
            screen.frame(events, |ui| {
                let jam = JamCard {
                    running,
                    generation: 1,
                    heat: 0.5,
                    sections: sections.cloned(),
                };
                show(ui, &handle, &agent, &view, &jam)
            })
        };
        let (first, next) = (section(0, 1), section(8, 2));
        let at = draw(vec![], true, Some(&first))["band.jam.extend"]
            .rect
            .center();
        draw(press(at), true, Some(&first));
        draw(release(at), true, Some(&next));
        assert!(
            sent.try_recv().is_err(),
            "extended a section it was not pressed on"
        );
        draw(press(at), true, Some(&next));
        draw(release(at), true, Some(&next));
        assert!(matches!(
            sent.try_recv(),
            Ok(Input::Section {
                start: 8,
                action: Adjustment::Extend,
                ..
            })
        ));

        let at = draw(vec![], true, Some(&next))["band.jam"].rect.center();
        draw(press(at), true, Some(&next));
        draw(release(at), false, None);
        assert!(sent.try_recv().is_err(), "a Stop press started the jam");
        draw(press(at), false, None);
        draw(release(at), false, None);
        assert!(matches!(
            sent.try_recv(),
            Ok(Input::Jam(true, Some((epoch, 1)))) if epoch == view.epoch()
        ));
    }
}

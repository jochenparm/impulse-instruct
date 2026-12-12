//! Full-width performance view of the conductor clock and the band leader's published state.

use egui::{
    Align, Color32, Direction, Frame, Layout, Rect, RichText, Sense, Stroke, Ui, pos2, vec2,
};

use super::{Workspace, kit, style, tokens as t};
use crate::{
    agent::{self, Activity, PRODUCER, jam::Sections},
    command::Author,
    conductor::View,
    engine::supervisor::{Level, ListenPoint},
    model::{Clip, Project, Scene, SceneId, Track},
    ui::probe,
};

struct Band {
    jam: bool,
    jam_generation: u64,
    heat: f32,
    sections: Option<Sections>,
    agents: Vec<(String, Activity)>,
}

struct Stage<'a> {
    band: Band,
    view: &'a View,
    project: &'a Project,
    tick: u64,
    playing: bool,
    bpm: f64,
    levels: Vec<Level>,
}

pub(super) fn show(ui: &mut Ui, workspace: &Workspace, view: &View) {
    let (playing, tick) = workspace.handle.clock();
    let project = view.project_at(tick);
    let band = workspace.agent.status(|s| Band {
        jam: s.jam,
        jam_generation: s.jam_generation,
        heat: s.heat,
        sections: s.sections.clone(),
        agents: std::iter::once(PRODUCER.to_owned())
            .chain(s.players.iter().filter(|name| *name != PRODUCER).cloned())
            .map(|name| {
                let activity = s.activity(&name);
                (name, activity)
            })
            .collect(),
    });
    let bpm = super::transport::tempo_source(&workspace.handle, view)
        .map_or(project.tempo.bpm, |(_, bpm)| bpm);
    let stage = Stage {
        bpm,
        band,
        view,
        project,
        tick: tick as u64,
        playing,
        levels: workspace
            .engine
            .supervisor
            .as_ref()
            .map(|s| s.levels())
            .unwrap_or_default(),
    };
    let room = ui.available_rect_before_wrap();
    let height = room.height();
    let warmth = warmth(
        stage.band.heat,
        stage.playing && stage.band.jam,
        ui.input(|i| i.time),
    );
    let mut mesh = egui::Mesh::default();
    let glow = t::GROUND.lerp_to_gamma(t::HEAT, warmth);
    for (point, color) in [
        (room.left_top(), t::GROUND),
        (room.right_top(), t::GROUND),
        (room.left_bottom(), glow),
        (room.right_bottom(), glow),
    ] {
        mesh.colored_vertex(point, color);
    }
    mesh.indices.extend([0, 1, 2, 1, 3, 2]);
    ui.painter().add(mesh);

    egui::ScrollArea::vertical()
        .id_salt("stage.room")
        .show(ui, |ui| {
            Frame::new().inner_margin(t::SPACE_XL as i8).show(ui, |ui| {
                let width = ui.available_width();
                ui.style_mut().text_styles.insert(
                    egui::TextStyle::Body,
                    egui::FontId::proportional(t::STAGE_BODY),
                );
                ui.style_mut().text_styles.insert(
                    egui::TextStyle::Monospace,
                    egui::FontId::monospace(t::STAGE_BODY),
                );
                ui.spacing_mut().item_spacing = vec2(t::SPACE_LG, t::SPACE_SM);
                let header_top = ui.cursor().top();
                if width >= t::STAGE_HERO_MIN {
                    ui.columns(3, |cols| {
                        stage.current(&mut cols[0]);
                        stage.clock(&mut cols[1]);
                        cols[2].with_layout(Layout::top_down(Align::RIGHT), |ui| stage.next(ui));
                    });
                } else {
                    stage.current(ui);
                    stage.clock(ui);
                    stage.next(ui);
                }
                ui.add_space(t::SPACE_LG);
                let across =
                    ((width + t::SPACE_LG) / (t::STAGE_CARD_MIN + t::SPACE_LG)).floor() as usize;
                let across = across.clamp(1, stage.band.agents.len());
                let card_height = if stage.band.agents.len() == across {
                    // The title, status chips and clock can wrap. Reserve their
                    // actual height so a single row of cards leaves the heat
                    // and jam controls fully inside the viewport.
                    let header = ui.cursor().top() - header_top;
                    let card_margins = style::panel()
                        .inner_margin(t::SPACE_LG as i8)
                        .total_margin()
                        .sum()
                        .y;
                    let footer = t::SPACE_MD + t::BUTTON_HEIGHT + 3.0 * t::SPACE_SM;
                    let reserved = 2.0 * t::SPACE_XL + header + card_margins + footer;
                    (height - reserved.max(t::STAGE_VERTICAL_CHROME))
                        .clamp(t::STAGE_CARD_SHORT, t::STAGE_CARD_TALL)
                } else {
                    t::STAGE_CARD_SHORT
                };
                for row in stage.band.agents.chunks(across) {
                    ui.columns(across, |cols| {
                        for ((name, activity), ui) in row.iter().zip(cols) {
                            ui.push_id(name, |ui| {
                                stage.card(ui, name, *activity, card_height, warmth)
                            });
                        }
                    });
                }
                ui.add_space(t::SPACE_MD);
                ui.horizontal_wrapped(|ui| {
                    ui.label("Heat");
                    let mut pct = stage.band.heat * 100.0;
                    ui.scope(|ui| {
                        ui.spacing_mut().slider_width = t::STAGE_HEAT_LENGTH;
                        ui.visuals_mut().selection.bg_fill = t::HEAT;
                        let response = ui.add(
                            egui::Slider::new(&mut pct, 0.0..=100.0)
                                .integer()
                                .show_value(false)
                                .trailing_fill(true),
                        );
                        probe::identify(
                            &response.clone().accessible_name("Jam heat"),
                            "stage.heat",
                        );
                        let value = ui.add(
                            egui::DragValue::new(&mut pct)
                                .range(0.0..=100.0)
                                .fixed_decimals(0)
                                .suffix("%")
                                .update_while_editing(false),
                        );
                        probe::identify(
                            &value.clone().accessible_name("Jam heat percent"),
                            "stage.heat.value",
                        );
                        if response.changed() || value.changed() {
                            workspace.agent.set_heat(pct / 100.0);
                        }
                    });
                    stage.ribbon(ui);
                    let jam = kit::pill(ui, "stage.jam", "Jam", stage.band.jam);
                    let generation = stage.band.jam_generation;
                    if let Some((generation, running)) =
                        kit::clicked_on(&jam, view.epoch(), (generation, stage.band.jam))
                    {
                        workspace.agent.jam_when(view.epoch(), generation, !running);
                    }
                    stage.performer(ui);
                });
            });
        });
}

/// At zero heat the room is neutral. During a jam the accent breathes faster and further as heat rises.
fn warmth(heat: f32, running: bool, time: f64) -> f32 {
    let phase = time * std::f64::consts::TAU * f64::from(heat) / f64::from(t::PULSE_SECONDS);
    let pulse = if running {
        phase.sin() as f32 * heat
    } else {
        0.0
    };
    heat * (t::STAGE_WARMTH + t::STAGE_BREATH * pulse)
}

fn named(ui: &mut Ui, id: &str, text: RichText) {
    probe::identify(&ui.label(text), id);
}

fn scene_name<'a>(scene: Option<&'a Scene>, fallback: &'a str) -> &'a str {
    scene.map_or(fallback, |s| s.name.as_str())
}

impl Stage<'_> {
    fn current_scene(&self) -> Option<&Scene> {
        let jam = self.band.sections.as_ref()?.current;
        self.project
            .scene(sounding(self.view, self.project, self.tick, jam)?)
    }

    fn next_scene(&self) -> Option<&Scene> {
        self.project.scene(self.band.sections.as_ref()?.next?)
    }

    fn bar(&self) -> u64 {
        self.project.bars(&self.view.session.perf).bar_of(self.tick)
    }

    fn countdown(&self) -> String {
        match &self.band.sections {
            Some(s) if s.held => "Section held".into(),
            Some(_) if self.band.heat == 0.0 => "Heat at zero · section parked".into(),
            Some(s) => {
                let left = u64::from(s.switch_bar).saturating_sub(self.bar());
                let unit = if left == 1 { "bar" } else { "bars" };
                format!("in {left} {unit}, at bar {}", u64::from(s.switch_bar) + 1)
            }
            None => "Jam stopped".into(),
        }
    }

    fn current(&self, ui: &mut Ui) {
        ui.weak("Now playing");
        let text = scene_name(
            self.current_scene(),
            if self.band.jam {
                "Live clips"
            } else {
                "Jam off"
            },
        );
        named(
            ui,
            "stage.current",
            RichText::new(text)
                .size(t::DISPLAY)
                .variation(b"wght", t::WEIGHT_BOLD),
        );
        if let Some(section) = &self.band.sections {
            let elapsed = self.bar().saturating_sub(u64::from(section.start_bar));
            let bars = section.switch_bar.saturating_sub(section.start_bar).max(1);
            let progress = if section.held {
                format!("Held · bar {}", elapsed + 1)
            } else {
                let current = elapsed.min(u64::from(bars - 1)) as u32 + 1;
                super::band::segments(ui, current, bars);
                format!("bar {current} of {bars}")
            };
            named(ui, "stage.progress", RichText::new(progress).monospace());
        }
    }

    fn clock(&self, ui: &mut Ui) {
        let bars = self.project.bars(&self.view.session.perf);
        let bar = bars.bar_of(self.tick);
        let (num, den) = bars.signature_at(self.tick);
        let beats = u64::from(num);
        let beat = (self.tick - bars.tick_of_bar(bar)) * beats / bars.ticks_per_bar(bar) + 1;
        style::panel()
            .inner_margin(t::SPACE_MD as i8)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    named(
                        ui,
                        "stage.position",
                        RichText::new(format!("{}.{}", self.bar() + 1, beat))
                            .family(kit::font::numeric_medium())
                            .size(t::NUMERAL_DISPLAY),
                    );
                    named(
                        ui,
                        "stage.tempo",
                        RichText::new(format!("{:.1} BPM   {num}/{den}", self.bpm)).monospace(),
                    );
                    ui.weak(if self.playing {
                        "Transport playing"
                    } else {
                        "Transport stopped"
                    });
                });
            });
    }

    fn next(&self, ui: &mut Ui) {
        ui.weak("Next");
        named(
            ui,
            "stage.next",
            RichText::new(scene_name(self.next_scene(), "Waiting"))
                .size(t::DISPLAY)
                .color(t::TEXT_MUTED)
                .variation(b"wght", t::WEIGHT_BOLD),
        );
        named(
            ui,
            "stage.countdown",
            RichText::new(self.countdown()).monospace(),
        );
        if self.next_scene().is_some() {
            ui.horizontal_wrapped(|ui| {
                for (name, _) in &self.band.agents {
                    if name != PRODUCER {
                        badge(
                            ui,
                            &format!("{name} {}", self.delivery(name)),
                            t::AGENT_TEXT,
                            t::CONTROL,
                        );
                    }
                }
            });
        }
    }

    fn delivery(&self, name: &str) -> &'static str {
        if self
            .band
            .sections
            .as_ref()
            .is_some_and(|s| s.owed.iter().any(|who| who == name))
        {
            "owes a part"
        } else if self
            .next_scene()
            .is_some_and(|scene| agent::jam::composed(self.project, scene.id, name))
        {
            "ready"
        } else {
            "no part"
        }
    }

    fn ribbon(&self, ui: &mut Ui) {
        for scene in &self.project.scenes {
            let current = self.current_scene().is_some_and(|s| s.id == scene.id);
            let next = self.next_scene().is_some_and(|s| s.id == scene.id);
            let (fg, bg) = if current {
                (t::GROUND, t::TEXT)
            } else {
                (t::TEXT, t::PANEL)
            };
            Frame::new()
                .corner_radius(t::RADIUS_PILL)
                .fill(bg)
                .stroke(Stroke::new(t::HAIRLINE, if next { t::AGENT } else { bg }))
                .inner_margin(egui::Margin::symmetric(
                    t::SPACE_LG as i8,
                    t::SPACE_XS as i8,
                ))
                .show(ui, |ui| {
                    ui.colored_label(fg, &scene.name);
                });
        }
    }

    fn performer(&self, ui: &mut Ui) {
        let session = &self.view.session;
        let armed = session.perf.record.and_then(|id| session.project.track(id));
        let state = armed.map_or_else(
            || "No track armed".into(),
            |track| format!("{} armed", track.name),
        );
        if ui.available_size_before_wrap().x < t::STAGE_CARD_MIN {
            ui.end_row();
        }
        ui.allocate_ui_with_layout(
            vec2(ui.available_size_before_wrap().x, t::BUTTON_HEIGHT),
            Layout::right_to_left(Align::Center),
            |ui| {
                let response = ui.add(egui::Label::new(format!("You · {state}")).truncate());
                probe::identify(&response, "stage.performer");
            },
        );
    }

    fn card(&self, ui: &mut Ui, name: &str, activity: Activity, height: f32, warmth: f32) {
        let busy = activity != Activity::Idle;
        let frame = style::panel()
            .fill(t::RAISED.lerp_to_gamma(t::HEAT, warmth * t::STAGE_CARD_TINT))
            .stroke(Stroke::new(t::HAIRLINE, t::LINE))
            .inner_margin(t::SPACE_LG as i8);
        let card = frame.show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(height);
            let tracks: Vec<_> = self
                .project
                .tracks
                .iter()
                .filter(|tr| tr.owner.as_deref() == Some(name))
                .map(AsRef::as_ref)
                .collect();
            ui.horizontal(|ui| {
                Frame::new()
                    .fill(t::CONTROL)
                    .corner_radius(t::RADIUS_PILL)
                    .inner_margin(t::SPACE_MD as i8)
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(name.chars().next().unwrap_or_default().to_string())
                                .strong(),
                        );
                    });
                ui.vertical(|ui| {
                    ui.label(RichText::new(name).strong().size(t::HEADING));
                    ui.weak(if name == PRODUCER {
                        "Leads the band".to_owned()
                    } else {
                        tracks
                            .iter()
                            .map(|tr| tr.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    });
                });
            });
            let work = match activity {
                Activity::Idle => "Idle",
                Activity::Answering => "Answering",
                Activity::Planning => "Planning",
                Activity::Composing => "Writing",
                Activity::Touching => "Adjusting",
                Activity::Listening => "Listening",
            };
            named(
                ui,
                &format!("stage.agent.{name}.activity"),
                RichText::new(work)
                    .strong()
                    .color(if busy { t::AGENT_TEXT } else { t::TEXT }),
            );
            let next = self.next_scene();
            if name == PRODUCER {
                ui.weak("Section plan");
                Frame::new()
                    .fill(t::PANEL)
                    .corner_radius(t::RADIUS_MEDIUM)
                    .inner_margin(t::SPACE_MD as i8)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.set_min_height(height * t::STAGE_PREVIEW_SHARE);
                        ui.label("Up next");
                        ui.label(
                            RichText::new(scene_name(next, "No scene planned")).size(t::HEADING),
                        );
                        if next.is_some() {
                            ui.monospace(self.countdown());
                        }
                    });
            } else {
                self.player_part(ui, name, &tracks, height * t::STAGE_PREVIEW_SHARE);
                for tr in &tracks {
                    ui.horizontal_wrapped(|ui| {
                        badge(ui, &tr.name, t::GROUND, track_color(tr));
                        if let Some(level) = self
                            .levels
                            .iter()
                            .find(|m| m.point == ListenPoint::Track(tr.id))
                        {
                            let peak = level.level[0].max(level.level[1]);
                            kit::meter(
                                ui,
                                &format!("stage.track.{}.level", tr.id.0),
                                &format!("{} level", tr.name),
                                Direction::LeftToRight,
                                peak,
                            );
                            ui.monospace(if peak > 0.0 {
                                format!("{:.1} dB", 20.0 * peak.log10())
                            } else {
                                "−∞ dB".into()
                            });
                        }
                    });
                }
            }
            if let Some(label) = last_change(self.view, name) {
                named(
                    ui,
                    &format!("stage.agent.{name}.change"),
                    RichText::new(format!("Last change · {label}")).color(t::TEXT_MUTED),
                );
            }
        });
        if busy {
            // Paint inside the card so turn transitions cannot move its neighbours or the footer.
            ui.painter().rect_stroke(
                card.response.rect - frame.outer_margin,
                frame.corner_radius,
                Stroke::new(t::STAGE_WORK_STROKE, t::AGENT),
                egui::StrokeKind::Inside,
            );
        }
    }

    fn player_part(&self, ui: &mut Ui, name: &str, tracks: &[&Track], height: f32) {
        let next = self.next_scene();
        let owed = self
            .band
            .sections
            .as_ref()
            .is_some_and(|s| s.owed.iter().any(|who| who == name));
        let prepared =
            next.is_some_and(|scene| tracks.iter().any(|t| scene.clips.contains_key(&t.id)));
        if let Some(scene) = next {
            named(
                ui,
                &format!("stage.agent.{name}.delivery"),
                RichText::new(format!("{} · {}", scene.name, self.delivery(name)))
                    .color(t::AGENT_TEXT),
            );
        }
        let parts: Vec<_> = tracks
            .iter()
            .filter_map(|&track| {
                let id = if prepared || owed {
                    *next?.clips.get(&track.id)?
                } else {
                    self.view.active_at(track.id, self.tick)?.clip
                };
                let clip = track.clips.iter().find(|c| c.id == id)?;
                Some((track, clip.as_ref()))
            })
            .collect();
        Frame::new()
            .fill(t::PANEL)
            .corner_radius(t::RADIUS_MEDIUM)
            .inner_margin(t::SPACE_MD as i8)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.weak(if prepared {
                        "Next part"
                    } else if owed {
                        "Waiting for part"
                    } else if self.playing {
                        "Playing clips"
                    } else {
                        "Current clips"
                    });
                    if let Some(s) = &self.band.sections
                        && (owed || prepared)
                    {
                        let when = if s.held {
                            "Section held".into()
                        } else if self.band.heat == 0.0 {
                            "Section parked".into()
                        } else {
                            format!(
                                "{} bar {}",
                                if owed { "Due by" } else { "Lands at" },
                                u64::from(s.switch_bar) + 1
                            )
                        };
                        named(
                            ui,
                            &format!("stage.agent.{name}.landing"),
                            RichText::new(when).small().color(t::AGENT_TEXT),
                        );
                    }
                });
                notes(ui, &parts, height);
            });
    }
}

/// Prefer the latest launch, then the fullest scene, then the jam's own scene.
/// Keep the jam title until clips land. An unresolved tie has no scene name.
fn sounding(view: &View, project: &Project, tick: u64, jam: Option<SceneId>) -> Option<SceneId> {
    let mut best = None;
    let mut current = jam;
    for scene in project
        .scenes
        .iter()
        .filter(|scene| !scene.clips.is_empty())
    {
        let last = scene.clips.iter().try_fold(0, |last, (track, clip)| {
            let active = view.active_at(*track, tick)?;
            (active.clip == *clip && active.launch <= tick).then(|| last.max(active.launch))
        });
        let Some(last) = last else { continue };
        let rank = (last, scene.clips.len(), jam == Some(scene.id));
        if best.is_none_or(|previous| rank > previous) {
            best = Some(rank);
            current = Some(scene.id);
        } else if best == Some(rank) {
            current = None;
        }
    }
    current
}

fn last_change<'a>(view: &'a View, name: &str) -> Option<&'a str> {
    view.history[..view.history_cursor]
        .iter()
        .rev()
        .find(|step| matches!(&step.author, Author::Agent(who) if who == name))
        .map(|step| step.label.as_str())
}

fn badge(ui: &mut Ui, text: &str, ink: Color32, fill: Color32) {
    Frame::new()
        .fill(fill)
        .corner_radius(t::RADIUS_PILL)
        .inner_margin(egui::Margin::symmetric(
            t::SPACE_SM as i8,
            t::SPACE_XS as i8,
        ))
        .show(ui, |ui| {
            ui.colored_label(ink, text);
        });
}

fn track_color(track: &Track) -> Color32 {
    t::TRACKS[usize::from(track.color) % t::TRACKS.len()].1
}

/// Miniature piano rolls use the clip's actual timing and pitch, with one lane per track.
fn notes(ui: &mut Ui, parts: &[(&Track, &Clip)], height: f32) {
    if parts.is_empty() {
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), height),
            Layout::centered_and_justified(Direction::TopDown),
            |ui| {
                ui.weak("No clip");
            },
        );
        return;
    }
    let lane = height / parts.len() as f32;
    for &(track, clip) in parts {
        ui.label(RichText::new(&clip.name).color(track_color(track)).small());
        let (rect, _) = ui.allocate_exact_size(
            vec2(
                ui.available_width(),
                (lane - t::BODY - t::SPACE_SM).max(t::SPACE_LG),
            ),
            Sense::hover(),
        );
        let min = clip.notes.iter().map(|n| n.pitch).min().unwrap_or(0);
        let max = clip.notes.iter().map(|n| n.pitch).max().unwrap_or(min);
        for n in clip.notes.iter() {
            let pitch = f32::from(n.pitch - min + 1) / (f32::from(max - min) + 2.0);
            let x = |tick: u32| {
                egui::lerp(
                    rect.x_range(),
                    (tick as f32 / clip.len.max(1) as f32).clamp(0.0, 1.0),
                )
            };
            let x0 = x(n.start);
            let x1 = x(n.start.saturating_add(n.len))
                .max(x0 + t::HAIRLINE)
                .min(rect.right());
            let y = rect.bottom() - pitch * rect.height();
            ui.painter().rect_filled(
                Rect::from_min_max(pos2(x0, y), pos2(x1, y + t::SPACE_XS)),
                t::RADIUS_MARKER,
                track_color(track),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopping_and_resuming_keeps_the_clip_preview_and_changes_its_caption() {
        use crate::command::{At, Command, Session, Transaction};
        use crate::model::SceneId;

        let (handle, _ports, _thread) =
            crate::conductor::spawn(Session::default(), Box::new(|_| true));
        let submit = |cmds| {
            handle
                .submit(Transaction {
                    author: Author::User,
                    label: "Stage transport".into(),
                    at: At::Now,
                    cmds,
                })
                .recv_timeout(std::time::Duration::from_secs(3))
                .unwrap()
                .unwrap();
        };
        submit(
            serde_json::from_value(serde_json::json!([
                {"cmd":"add_track","name":"Bass"},
                {"cmd":"set_owner","track":0,"owner":"Bassist"},
                {"cmd":"add_clip","track":0,"bars":1,"name":"Pulse 24"},
                {"cmd":"add_scene","name":"Verse"},
                {"cmd":"set_scene_clip","scene":2,"track":0,"clip":1}
            ]))
            .unwrap(),
        );

        let (agent, _inputs) = agent::Handle::detached();
        agent.show(|s| s.players = vec!["Bassist".into()]);
        let workspace = workspace(&handle, agent);
        for (command, playing) in [
            (Command::LaunchScene { scene: SceneId(2) }, true),
            (Command::Stop, false),
            (Command::Play, true),
        ] {
            submit(vec![command]);
            let view = handle.view();
            assert_eq!(view.session.perf.playing, playing);
            handle.shared().clock.set(view.session.perf.playing, 0.0);
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            kit::font::install(&ctx);
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(1280.0, 720.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| show(ui, &workspace, &view));
            output.textures_delta.clear();
            let tree = output.platform_output.accesskit_update.unwrap();
            let shows = |text| {
                tree.nodes
                    .iter()
                    .any(|(_, node)| node.label() == Some(text) || node.value() == Some(text))
            };
            assert!(shows("Pulse 24"));
            assert_eq!(shows("Playing clips"), playing);
            assert_eq!(shows("Current clips"), !playing);
        }
    }

    #[test]
    fn zero_heat_is_neutral_and_a_stopped_jam_does_not_pulse() {
        assert_eq!(warmth(0.0, true, 9.0), 0.0);
        assert_eq!(warmth(0.8, false, 0.0), warmth(0.8, false, 9.0));
        assert!(warmth(0.8, true, 0.5) > warmth(0.8, true, 1.5));
        assert!(warmth(0.8, true, 1.5) > warmth(0.2, true, 0.5));
    }
    #[test]
    fn last_change_follows_the_applied_history_of_the_open_project() {
        use crate::command::{At, Command, Session, Transaction};
        let (handle, _ports, _thread) =
            crate::conductor::spawn(Session::default(), Box::new(|_| true));
        let set_tempo = |bpm, label: &str| {
            handle
                .submit(Transaction {
                    author: Author::Agent("Keys".into()),
                    label: label.into(),
                    at: At::Now,
                    cmds: vec![Command::SetTempo { bpm }],
                })
                .recv()
                .unwrap()
                .unwrap();
        };
        set_tempo(110.0, "First change");
        set_tempo(111.0, "Second change");
        assert_eq!(last_change(&handle.view(), "Keys"), Some("Second change"));
        handle.undo().recv().unwrap().unwrap();
        assert_eq!(last_change(&handle.view(), "Keys"), Some("First change"));
        handle
            .open(Session::default(), vec![], Author::User, "Next project")
            .recv()
            .unwrap();
        assert_eq!(last_change(&handle.view(), "Keys"), None);
    }

    fn workspace(handle: &crate::conductor::Handle, agent: agent::Handle) -> Workspace {
        Workspace {
            handle: handle.clone(),
            engine: crate::api::EngineApi::default(),
            agent,
            selection: Default::default(),
            clipboard: Default::default(),
            editors: Default::default(),
            gallery: Default::default(),
            studio: Default::default(),
            timeline: Default::default(),
            browser: Default::default(),
            devices: Default::default(),
            band: Default::default(),
        }
    }

    #[test]
    fn the_current_section_is_what_sounds_once_its_bar_line_passes() {
        use crate::{
            agent::jam::Sections,
            command::{At, Session, Transaction},
            ui::next::screen_tests::Screen,
        };
        use serde_json::json;
        const BAR: f64 = 3840.0;
        let (handle, _ports, _thread) =
            crate::conductor::spawn(Session::default(), Box::new(|_| true));
        let submit = |at, cmds| {
            let cmds = serde_json::from_value(cmds).unwrap();
            let label = "test".into();
            let tx = Transaction {
                author: Author::User,
                label,
                at,
                cmds,
            };
            handle.submit(tx).recv().unwrap().unwrap();
        };
        // Drums 0 plays clip 1 of scene A 4; B 5 and C 6 hold clips 2 and 3, D 7 nothing.
        // Full 10 holds C's clip and clip 9 of Bass 8.
        submit(
            At::Now,
            json!([
                { "cmd": "add_track", "name": "Drums" },
                { "cmd": "add_clip", "track": 0 },
                { "cmd": "add_clip", "track": 0 },
                { "cmd": "add_clip", "track": 0 },
                { "cmd": "add_scene", "name": "A" },
                { "cmd": "set_scene_clip", "scene": 4, "track": 0, "clip": 1 },
                { "cmd": "add_scene", "name": "B" },
                { "cmd": "set_scene_clip", "scene": 5, "track": 0, "clip": 2 },
                { "cmd": "add_scene", "name": "C" },
                { "cmd": "set_scene_clip", "scene": 6, "track": 0, "clip": 3 },
                { "cmd": "add_scene", "name": "D" },
                { "cmd": "add_track", "name": "Bass" },
                { "cmd": "add_clip", "track": 8 },
                { "cmd": "add_scene", "name": "Full" },
                { "cmd": "set_scene_clip", "scene": 10, "track": 0, "clip": 3 },
                { "cmd": "set_scene_clip", "scene": 10, "track": 8, "clip": 9 },
                { "cmd": "launch_scene", "scene": 4 },
                { "cmd": "play" },
            ]),
        );
        // The jam switches to B on the bar line; the user launches C for the same one.
        handle.shared().clock.set(true, BAR - 100.0);
        submit(At::NextBar, json!([{ "cmd": "launch_scene", "scene": 5 }]));
        submit(At::NextBar, json!([{ "cmd": "launch_scene", "scene": 6 }]));
        let (agent, _sent) = agent::Handle::detached();
        let workspace = workspace(&handle, agent);
        let screen = Screen::new(vec2(1000.0, 700.0));
        let stage = |tick, current: Option<_>, next| {
            handle.shared().clock.set(true, tick);
            workspace.agent.show(|s| {
                s.jam = true;
                s.sections = Some(Sections {
                    current: current.map(SceneId),
                    next: Some(SceneId(next)),
                    switch_bar: 1,
                    ..Sections::default()
                });
            });
            let view = handle.view();
            let shown = screen.frame(vec![], |ui| show(ui, &workspace, &view));
            let name = |id: &str| shown[id].label.clone().unwrap();
            (name("stage.current"), name("stage.next"))
        };
        assert_eq!(stage(BAR - 50.0, Some(4), 5), ("A".into(), "B".into()));
        assert_eq!(stage(BAR + 10.0, Some(5), 7), ("C".into(), "D".into()));
        // The user's scene holds the jam's section and more: the fuller one sounds.
        handle.shared().clock.set(true, 2.0 * BAR - 100.0);
        submit(At::NextBar, json!([{ "cmd": "launch_scene", "scene": 10 }]));
        let tick = 2.0 * BAR + 10.0;
        assert_eq!(stage(tick, Some(6), 7), ("Full".into(), "D".into()));

        // Both scenes now describe exactly the same playing clips.
        submit(
            At::Now,
            json!([
                { "cmd": "add_scene", "name": "Full copy" },
                { "cmd": "set_scene_clip", "scene": 11, "track": 0, "clip": 3 },
                { "cmd": "set_scene_clip", "scene": 11, "track": 8, "clip": 9 }
            ]),
        );
        assert_eq!(stage(tick, None, 7), ("Live clips".into(), "D".into()));
        assert_eq!(stage(tick, Some(4), 7), ("Live clips".into(), "D".into()));
        assert_eq!(stage(tick, Some(10), 7), ("Full".into(), "D".into()));
    }

    #[test]
    fn a_stop_pressed_before_a_jam_restart_does_not_stop_the_replacement() {
        use crate::{
            agent::Input,
            command::Session,
            ui::next::screen_tests::{Screen, press, release},
        };
        let (handle, _ports, _thread) =
            crate::conductor::spawn(Session::default(), Box::new(|_| true));
        let view = handle.view();
        let (agent, sent) = agent::Handle::detached();
        agent.show(|s| {
            s.jam = true;
            s.jam_generation = 1;
        });
        let workspace = workspace(&handle, agent);
        let screen = Screen::new(vec2(1000.0, 700.0));
        let draw = |events| screen.frame(events, |ui| show(ui, &workspace, &view));
        let at = draw(vec![])["stage.jam"].rect.center();
        draw(press(at));
        workspace.agent.show(|s| s.jam_generation = 3);
        draw(release(at));
        assert!(sent.try_recv().is_err(), "stopped the replacement jam");

        for combined in [false, true] {
            let mut events = press(at);
            workspace.agent.show(|s| s.jam_generation += 2);
            if combined {
                events.extend(release(at));
            }
            draw(events);
            if !combined {
                draw(release(at));
            }
            assert!(sent.try_recv().is_err(), "queued press stopped the new jam");
        }

        // Egui can still report Stop as clicked when a second, complete
        // click on empty Stage space follows the old release in the batch.
        draw(press(at));
        workspace.agent.show(|s| s.jam_generation = 9);
        draw(vec![]);
        let empty = at - vec2(0.0, 100.0);
        let mut events = release(at);
        events.extend(press(empty));
        events.extend(release(empty));
        draw(events);
        assert!(
            sent.try_recv().is_err(),
            "click in empty space stopped the jam"
        );

        draw(press(at));
        draw(release(at));
        assert!(matches!(
            sent.try_recv(),
            Ok(Input::Jam(false, Some((epoch, 9)))) if epoch == view.epoch()
        ));
    }

    #[test]
    fn a_jam_press_released_after_another_project_opened_does_nothing() {
        use crate::{
            agent::Input,
            command::Session,
            ui::next::screen_tests::{Screen, press, release},
        };
        let (handle, _ports, _thread) =
            crate::conductor::spawn(Session::default(), Box::new(|_| true));
        let (agent, sent) = agent::Handle::detached();
        let workspace = workspace(&handle, agent);
        let screen = Screen::new(vec2(1000.0, 700.0));
        let draw = |events, view: &View| screen.frame(events, |ui| show(ui, &workspace, view));
        let first = handle.view();
        let at = draw(vec![], &first)["stage.jam"].rect.center();
        draw(press(at), &first);
        handle
            .open(Session::default(), vec![], Author::User, "Open B")
            .recv()
            .unwrap();
        let opened = handle.view();
        draw(release(at), &opened);
        assert!(
            sent.try_recv().is_err(),
            "the jam started in the project opened since"
        );
        draw(press(at), &opened);
        draw(release(at), &opened);
        assert!(matches!(
            sent.try_recv(),
            Ok(Input::Jam(true, Some((epoch, 0)))) if epoch == opened.epoch()
        ));
    }
}

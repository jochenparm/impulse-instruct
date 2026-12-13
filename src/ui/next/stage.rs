//! Full-width performance view of the conductor clock and the band leader's published state.

use std::sync::Arc;

use egui::{
    Align, Color32, Direction, Frame, Layout, Rect, RichText, Sense, Stroke, Ui, pos2, vec2,
};

use super::{
    Workspace,
    band::{
        self,
        session::{Delivery, JamCard},
    },
    kit, style, tokens as t,
};
use crate::{
    agent::{Activity, PRODUCER},
    command::Author,
    conductor::View,
    engine::supervisor::{Level, ListenPoint},
    model::{Clip, Project, Scene, SceneId, Track, TrackId},
    ui::probe,
};

struct Member {
    name: String,
    activity: Activity,
    draft: Vec<(TrackId, Arc<Clip>)>,
}

struct Part<'a> {
    track: &'a Track,
    clip: &'a Clip,
    draft: bool,
}

struct Stage<'a> {
    band: JamCard,
    agents: Vec<Member>,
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
    let (band, agents) = workspace.agent.status(|s| {
        let agents = std::iter::once(PRODUCER.to_owned())
            .chain(s.players.iter().filter(|name| *name != PRODUCER).cloned())
            .map(|name| Member {
                activity: s.activity(&name),
                draft: s.draft(&name, view, project),
                name,
            })
            .collect();
        (JamCard::from(s), agents)
    });
    let bpm = super::transport::tempo_source(&workspace.handle, view)
        .map_or(project.tempo.bpm, |(_, bpm)| bpm);
    let stage = Stage {
        bpm,
        band,
        agents,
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
    let warmth = warmth(
        stage.band.heat,
        stage.playing && stage.band.running,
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

    ui.style_mut().text_styles.insert(
        egui::TextStyle::Body,
        egui::FontId::proportional(t::STAGE_BODY),
    );
    ui.style_mut().text_styles.insert(
        egui::TextStyle::Monospace,
        egui::FontId::monospace(t::STAGE_BODY),
    );
    ui.spacing_mut().item_spacing = vec2(t::SPACE_LG, t::SPACE_SM);
    // Reserve the actual rows on the first frame too. An auto-sized bottom
    // panel moves the Jam button between the press and the release.
    let compact = room.width() - 2.0 * t::SPACE_LG < t::STAGE_HERO_MIN;
    let heat_row = if compact {
        t::BUTTON_HEIGHT + t::SPACE_SM
    } else {
        0.0
    };
    egui::Panel::bottom("stage.controls")
        .resizable(false)
        .exact_size(t::STAGE_ACTION_ROW + heat_row + 2.0 * t::SPACE_SM)
        .frame(Frame::NONE.inner_margin(egui::Margin::symmetric(
            t::SPACE_LG as i8,
            t::SPACE_SM as i8,
        )))
        .show_separator_line(false)
        .show(ui, |ui| stage.controls(ui, workspace, compact));

    let height = ui.available_height();
    egui::ScrollArea::vertical()
        .id_salt("stage.room")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let start = ui.cursor().top();
            let margin = if ui.available_width() < t::STAGE_HERO_MIN {
                t::SPACE_SM
            } else {
                t::SPACE_LG
            };
            Frame::new().inner_margin(margin as i8).show(ui, |ui| {
                let width = ui.available_width();
                stage.hero(ui, height < t::STAGE_CARD_MIN);
                ui.add_space(t::SPACE_SM);
                let across = (((width + t::SPACE_LG) / (t::STAGE_CARD_MIN + t::SPACE_LG)).floor()
                    as usize)
                    .clamp(1, stage.agents.len());
                let rows = stage.agents.len().div_ceil(across);
                let left = height - (ui.cursor().top() - start) - margin;
                let card_height = ((left + t::SPACE_SM) / rows as f32 - t::SPACE_SM)
                    .clamp(t::STAGE_CARD_SHORT, t::STAGE_CARD_TALL);
                for row in stage.agents.chunks(across) {
                    ui.columns(across, |cols| {
                        for (member, ui) in row.iter().zip(cols) {
                            ui.push_id(&member.name, |ui| {
                                stage.card(ui, workspace, member, card_height, warmth)
                            });
                        }
                    });
                }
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
        self.view.bars(self.tick as f64).bar_of(self.tick)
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

    fn hero(&self, ui: &mut Ui, short: bool) {
        let width = ui.available_width();
        let compact = width < t::STAGE_HERO_MIN;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.y = t::SPACE_XS;
            let (display, numeral) = if short {
                ui.style_mut()
                    .text_styles
                    .insert(egui::TextStyle::Body, egui::FontId::proportional(t::BODY));
                (t::STAGE_COMPACT_DISPLAY, t::STAGE_COMPACT_NUMERAL)
            } else {
                (t::DISPLAY, t::NUMERAL_DISPLAY)
            };
            let (clock, next) = if compact {
                ui.spacing_mut().item_spacing.x = t::SPACE_SM;
                ui.style_mut().text_styles.insert(
                    egui::TextStyle::Monospace,
                    egui::FontId::monospace(t::CAPTION),
                );
                (width / 3.0, width * 0.30)
            } else {
                ((width * 0.235).max(t::STAGE_CLOCK_MIN), width * 0.25)
            };
            let gap = ui.spacing().item_spacing.x;
            let size = |w| vec2(w, t::BUTTON_HEIGHT);
            ui.allocate_ui_with_layout(
                size(width - clock - next - gap * 2.0),
                Layout::top_down(Align::LEFT),
                |ui| self.current(ui, display),
            );
            ui.allocate_ui_with_layout(size(clock), Layout::top_down(Align::Center), |ui| {
                self.clock(ui, numeral)
            });
            ui.allocate_ui_with_layout(size(next), Layout::top_down(Align::RIGHT), |ui| {
                self.next(ui, display)
            });
        });
    }

    fn segments(&self, ui: &mut Ui, current: u32, length: u32) {
        let bars = self.view.bars(self.tick as f64);
        let bar = bars.bar_of(self.tick);
        let within = (self.tick - bars.tick_of_bar(bar)) as f32 / bars.ticks_per_bar(bar) as f32;
        let progress = (current.saturating_sub(1) as f32 + within) / length as f32;
        let (rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), t::STAGE_BODY), Sense::hover());
        let count = length.min((rect.width() / t::SPACE_MD).max(1.0) as u32);
        let gap = t::SPACE_XS;
        let stride = (rect.width() + gap) / count as f32;
        for i in 0..count {
            let fill = (progress * count as f32 - i as f32).clamp(0.0, 1.0);
            let bounds = Rect::from_min_size(
                rect.left_top() + egui::Vec2::RIGHT * (stride * i as f32),
                vec2((stride - gap).max(t::HAIRLINE), rect.height()),
            );
            ui.painter().rect_filled(bounds, t::RADIUS_PILL, t::CONTROL);
            if fill > 0.0 {
                let slice = bounds.with_max_x(bounds.left() + bounds.width() * fill);
                ui.painter()
                    .with_clip_rect(slice)
                    .rect_filled(bounds, t::RADIUS_PILL, t::TEXT);
            }
        }
    }

    fn current(&self, ui: &mut Ui, display: f32) {
        ui.weak("Now");
        let text = scene_name(
            self.current_scene(),
            if self.band.running {
                "Live clips"
            } else {
                "Jam off"
            },
        );
        heading(ui, "stage.current", text, t::TEXT, display);
        if let Some(section) = &self.band.sections {
            let elapsed = self.bar().saturating_sub(u64::from(section.start_bar));
            let bars = section.switch_bar.saturating_sub(section.start_bar).max(1);
            let progress = if section.held {
                format!("Held · bar {}", elapsed + 1)
            } else {
                let current = elapsed.min(u64::from(bars - 1)) as u32 + 1;
                self.segments(ui, current, bars);
                format!("bar {current} of {bars}")
            };
            named(ui, "stage.progress", RichText::new(progress).monospace());
        }
    }

    fn clock(&self, ui: &mut Ui, numeral: f32) {
        let bars = self.view.bars(self.tick as f64);
        let (num, den) = bars.signature_at(self.tick);
        let beat = bars.beat_at(self.tick);
        style::panel()
            .fill(t::RAISED)
            .inner_margin(t::SPACE_SM as i8)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    let position = format!("{}.{}", self.bar() + 1, beat);
                    let size = (ui.available_width() / (position.len() as f32 * 0.62)).min(numeral);
                    named(
                        ui,
                        "stage.position",
                        RichText::new(position)
                            .family(kit::font::numeric_medium())
                            .size(size),
                    );
                    named(
                        ui,
                        "stage.tempo",
                        RichText::new(format!("{:.1} BPM   {num}/{den}", self.bpm)).monospace(),
                    );
                    ui.label(
                        RichText::new(if self.playing {
                            "Transport playing"
                        } else {
                            "Transport stopped"
                        })
                        .small()
                        .color(t::TEXT_MUTED),
                    );
                });
            });
    }

    fn next(&self, ui: &mut Ui, display: f32) {
        ui.weak("Next");
        heading(
            ui,
            "stage.next",
            scene_name(self.next_scene(), "Waiting"),
            t::TEXT_MUTED,
            display,
        );
        named(
            ui,
            "stage.countdown",
            RichText::new(self.countdown()).monospace(),
        );
    }

    fn next_clip<'a>(&'a self, track: &'a Track) -> Option<&'a Clip> {
        let next = self.next_scene()?;
        // A part can be queued for the next bar while the old scene is still
        // sounding. Only preview contributions from this same assignment.
        let projected = self.view.upcoming.as_ref().and_then(|pending| {
            let name = track.owner.as_ref()?;
            if pending.landing_bar <= self.tick
                || !pending
                    .authors
                    .iter()
                    .any(|a| matches!(a, Author::Agent(player) if player == name))
            {
                return None;
            }
            let candidate = pending.project.track_by_allocation(&track.allocation)?;
            if !std::sync::Arc::ptr_eq(&candidate.assignment, &track.assignment) {
                return None;
            }
            Some((candidate.as_ref(), pending.project.scene(next.id)?))
        });
        let (track, next) = projected.unwrap_or((track, next));
        let clip = next.clips.get(&track.id)?;
        track
            .clips
            .iter()
            .find(|c| c.id == *clip)
            .map(AsRef::as_ref)
    }

    fn ribbon(&self, ui: &mut Ui, height: f32) {
        let scenes = &self.project.scenes;
        let next = self.next_scene();
        let focus = next.or_else(|| self.current_scene());
        let index = focus
            .and_then(|focus| scenes.iter().position(|scene| focus.id == scene.id))
            .unwrap_or(0);
        // Keep the planned scene and its neighbours in sight in a long project.
        let first = index.saturating_sub(1).min(scenes.len().saturating_sub(3));
        let shown = &scenes[first..(first + 3).min(scenes.len())];
        Frame::new()
            .fill(t::PANEL)
            .corner_radius(t::RADIUS_MEDIUM)
            .inner_margin(t::SPACE_SM as i8)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.set_min_height(height);
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width(), height),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        if shown.is_empty() {
                            ui.weak("No scenes yet");
                            return;
                        }
                        ui.spacing_mut().item_spacing.x = t::SPACE_XS;
                        let slack = (height - t::STAGE_ACTION - t::SPACE_XXL).max(0.0);
                        ui.columns(shown.len(), |cols| {
                            for (scene, ui) in shown.iter().zip(cols) {
                                ui.add_space(slack * 0.5);
                                let planned = next.is_some_and(|s| s.id == scene.id);
                                let current =
                                    self.current_scene().is_some_and(|s| s.id == scene.id);
                                let stroke = if planned {
                                    t::AGENT
                                } else if current {
                                    t::TEXT
                                } else {
                                    t::LINE
                                };
                                Frame::new()
                                    .fill(t::CONTROL)
                                    .corner_radius(t::RADIUS_SMALL)
                                    .stroke(Stroke::new(t::STROKE_WIDTH, stroke))
                                    .inner_margin(t::SPACE_XS as i8)
                                    .show(ui, |ui| {
                                        ui.set_min_width(ui.available_width());
                                        ui.add_space(t::SPACE_XXL);
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&scene.name).strong().small(),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_text(&scene.name);
                                        let label = if planned {
                                            "Next"
                                        } else if current {
                                            "Now"
                                        } else {
                                            ""
                                        };
                                        ui.label(RichText::new(label).small().color(t::TEXT_MUTED));
                                    });
                            }
                        });
                    },
                );
            });
    }

    fn controls(&self, ui: &mut Ui, workspace: &Workspace, compact: bool) {
        let width = ui.available_width();
        let jam = |ui: &mut Ui| {
            let jam = kit::pill(ui, "stage.jam", "Jam", self.band.running);
            let generation = self.band.generation;
            if kit::clicked_on(&jam, (self.view.epoch(), generation, self.band.running)) {
                workspace
                    .agent
                    .jam_when(self.view.epoch(), generation, !self.band.running);
            }
        };
        if compact {
            ui.horizontal(|ui| {
                jam(ui);
                self.heat(ui, workspace, ui.available_width());
            });
        }
        ui.allocate_ui_with_layout(
            vec2(width, t::STAGE_ACTION_ROW),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = t::SPACE_SM;
                if !compact {
                    let reserved =
                        2.0 * t::STAGE_ACTION_WIDTH + t::STAGE_CLOCK_MIN + 3.0 * t::BUTTON_HEIGHT;
                    self.heat(ui, workspace, width - reserved);
                    jam(ui);
                }
                band::session::adjustments(
                    ui,
                    &workspace.agent,
                    self.view,
                    &self.band,
                    band::session::Controls::Stage(self.current_scene()),
                );
                self.performer(ui);
            },
        );
    }

    fn heat(&self, ui: &mut Ui, workspace: &Workspace, width: f32) {
        let mut pct = self.band.heat * 100.0;
        ui.label(RichText::new("Heat").variation(b"wght", t::WEIGHT_SEMIBOLD));
        ui.scope(|ui| {
            let spacing = ui.spacing_mut();
            spacing.slider_width = (width - t::STAGE_ACTION_WIDTH - 2.0 * t::SPACE_XXL)
                .clamp(t::STAGE_HEAT_MIN, t::STAGE_HEAT_LENGTH);
            spacing.interact_size.y = t::BUTTON_HEIGHT;
            spacing.slider_rail_height = t::SPACE_MD;
            ui.visuals_mut().selection.bg_fill = t::HEAT;
            let response = ui.add(
                egui::Slider::new(&mut pct, 0.0..=100.0)
                    .integer()
                    .show_value(false)
                    .trailing_fill(true),
            );
            probe::identify(&response.clone().accessible_name("Jam heat"), "stage.heat");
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
            if (response.changed() || value.changed())
                && workspace.handle.view().epoch() == self.view.epoch()
            {
                workspace.agent.set_heat(pct / 100.0);
            }
        });
    }

    fn performer(&self, ui: &mut Ui) {
        let session = &self.view.session;
        let mut armed = session
            .project
            .tracks
            .iter()
            .filter(|t| session.perf.armed(t.id));
        let state = match armed.next() {
            None => "No track armed".into(),
            Some(first) => match armed.count() {
                0 => format!("{} armed", first.name),
                n => format!("{} tracks armed", n + 1),
            },
        };
        ui.allocate_ui_with_layout(
            vec2(ui.available_size_before_wrap().x, t::BUTTON_HEIGHT),
            Layout::right_to_left(Align::Center),
            |ui| {
                let text =
                    RichText::new(format!("You · {state}")).variation(b"wght", t::WEIGHT_SEMIBOLD);
                let response = ui
                    .add(egui::Label::new(text).truncate())
                    .on_hover_text(state);
                probe::identify(&response, "stage.performer");
            },
        );
    }

    fn card(&self, ui: &mut Ui, workspace: &Workspace, member: &Member, height: f32, warmth: f32) {
        let name = member.name.as_str();
        let activity = member.activity;
        let busy = activity != Activity::Idle;
        let frame = style::panel()
            .fill(t::RAISED.lerp_to_gamma(t::HEAT, warmth * t::STAGE_CARD_TINT))
            .stroke(Stroke::new(t::HAIRLINE, t::LINE))
            .inner_margin(t::SPACE_MD as i8);
        let card = frame.show(ui, |ui| {
            let start = ui.cursor().top();
            let inner = height - frame.total_margin().sum().y;
            ui.set_min_width(ui.available_width());
            ui.set_min_height(inner);
            let id = format!("stage.agent.{name}");
            let accent = if busy { t::AGENT } else { t::LINE_STRONG };
            let tracks: Vec<_> = self
                .project
                .tracks
                .iter()
                .filter(|tr| tr.owner.as_deref() == Some(name))
                .map(AsRef::as_ref)
                .collect();
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = t::SPACE_SM;
                let avatar = kit::stage_avatar(ui, &format!("{id}.avatar"), name, accent);
                let dot = avatar.rect.right_bottom() - egui::Vec2::splat(t::SPACE_SM);
                ui.painter().circle(
                    dot,
                    t::SPACE_XS,
                    accent,
                    Stroke::new(t::STROKE_WIDTH, t::PANEL),
                );
                let meter_space = (tracks.len() as f32 * (t::METER_THICKNESS + t::SPACE_XS))
                    .min(ui.available_width() / 2.0);
                let label = ui.available_width() - meter_space - t::SPACE_SM;
                ui.allocate_ui_with_layout(
                    vec2(label, t::STAGE_ACTION),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(name)
                                    .size(t::HEADING)
                                    .variation(b"wght", t::WEIGHT_BOLD),
                            )
                            .truncate(),
                        )
                        .on_hover_text(name);
                    },
                );
                if !tracks.is_empty() {
                    self.track_levels(ui, &tracks);
                }
            });
            let next = self.next_scene();
            let parts: Vec<_> = tracks
                .iter()
                .filter_map(|&track| {
                    let draft = member.draft.iter().find(|(id, _)| *id == track.id);
                    let clip = draft
                        .map(|(_, clip)| clip.as_ref())
                        .or_else(|| self.next_clip(track))?;
                    Some(Part {
                        track,
                        clip,
                        draft: draft.is_some(),
                    })
                })
                .collect();
            let delivery = self
                .band
                .delivery(name, !member.draft.is_empty(), !parts.is_empty());
            let scene = scene_name(next, "the next part");
            let work = match activity {
                Activity::Answering => "Answering".to_owned(),
                Activity::Planning => "Planning the next section".to_owned(),
                Activity::Composing => format!("Writing {scene}"),
                Activity::Touching => "Adjusting the sound".to_owned(),
                Activity::Listening => "Listening".to_owned(),
                Activity::Idle if name == PRODUCER && next.is_some() => format!("{scene} is next"),
                Activity::Idle if name == PRODUCER => "Leading the band".to_owned(),
                Activity::Idle if next.is_some() => match delivery {
                    Delivery::Ready => format!("{scene} is ready"),
                    Delivery::Owed => format!("Owes {scene}"),
                    Delivery::Draft => format!("Writing {scene}"),
                    Delivery::NoPart => format!("No part in {scene}"),
                },
                Activity::Idle if self.playing => "Playing".to_owned(),
                Activity::Idle => "Idle".to_owned(),
            };
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = t::SPACE_SM;
                let mut ink = t::TEXT;
                if name != PRODUCER
                    && let Some(scene) = next
                {
                    use kit::icon::Icon;
                    let (status, icon) = match delivery {
                        Delivery::Draft => ("draft", Icon::Draw),
                        Delivery::Ready => ("ready", Icon::Ready),
                        Delivery::Owed => ("owes a part", Icon::Waiting),
                        Delivery::NoPart => ("no part", Icon::More),
                    };
                    ink = match delivery {
                        Delivery::Draft => t::AGENT,
                        Delivery::Ready => t::TEXT,
                        _ => t::TEXT_MUTED,
                    };
                    let status = format!("{} · {status}", scene.name);
                    let badge = ui
                        .label(icon.text().color(ink))
                        .accessible_name(&status)
                        .on_hover_text(status);
                    probe::identify(&badge, &format!("{id}.delivery"));
                }
                let activity = ui
                    .add(
                        egui::Label::new(
                            RichText::new(&work)
                                .size(t::HEADING)
                                .color(if busy { t::AGENT_TEXT } else { ink })
                                .variation(b"wght", t::WEIGHT_SEMIBOLD),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&work);
                probe::identify(&activity, &format!("{id}.activity"));
            });

            let change = band::history::latest(self.view, name).is_some();
            let footer = if change {
                t::SPACE_XXXL + t::SPACE_MD
            } else {
                0.0
            };
            // Both previews have the same inset. Keep the final row available for Undo.
            let preview = (start + inner - ui.cursor().top() - footer - 2.0 * t::SPACE_SM)
                .max(t::STAGE_ACTION + t::SPACE_XXL);
            if name == PRODUCER {
                self.ribbon(ui, preview);
            } else {
                self.player_part(ui, name, &tracks, parts, delivery, preview);
            }
            if change {
                band::history::last_change(ui, &workspace.handle, self.view, name, "stage");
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

    fn track_levels(&self, ui: &mut Ui, tracks: &[&Track]) {
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), t::STAGE_ACTION),
            Layout::right_to_left(Align::Center).with_main_wrap(true),
            |ui| {
                ui.spacing_mut().item_spacing = egui::Vec2::splat(t::SPACE_XS);
                for track in tracks.iter().rev() {
                    let Some(level) = self
                        .levels
                        .iter()
                        .find(|m| m.point == ListenPoint::Track(track.id))
                    else {
                        continue;
                    };
                    let peak = level.level[0].max(level.level[1]);
                    let reading = if peak > 0.0 {
                        format!("{:.1} dB", 20.0 * peak.log10())
                    } else {
                        "−∞ dB".into()
                    };
                    kit::meter_with_length(
                        ui,
                        &format!("stage.track.{}.level", track.id.0),
                        &format!("{} level", track.name),
                        Direction::BottomUp,
                        peak,
                        t::SPACE_XXXL,
                    )
                    .on_hover_text(format!("{} · {reading}", track.name));
                }
            },
        );
    }

    fn player_part<'a>(
        &'a self,
        ui: &mut Ui,
        name: &str,
        tracks: &[&'a Track],
        mut parts: Vec<Part<'a>>,
        delivery: Delivery,
        height: f32,
    ) {
        let owed = matches!(delivery, Delivery::Draft | Delivery::Owed);
        let prepared = !parts.is_empty();
        if !prepared && !owed {
            parts.extend(tracks.iter().filter_map(|&track| {
                let id = self.view.active_at(track.id, self.tick)?.clip;
                let clip = track.clips.iter().find(|c| c.id == id)?;
                Some(Part {
                    track,
                    clip,
                    draft: false,
                })
            }));
        }
        Frame::new()
            .fill(t::PANEL)
            .corner_radius(t::RADIUS_MEDIUM)
            .inner_margin(t::SPACE_SM as i8)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.set_min_height(height);
                ui.spacing_mut().item_spacing = egui::Vec2::splat(t::SPACE_XS);
                let top = ui.cursor().top();
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().interact_size.y = t::SPACE_LG;
                    ui.label(
                        RichText::new(if delivery == Delivery::Draft {
                            "Draft"
                        } else if prepared {
                            "Next part"
                        } else if owed {
                            "Waiting for part"
                        } else if self.playing {
                            "Playing clips"
                        } else {
                            "Current clips"
                        })
                        .small()
                        .color(t::TEXT_MUTED),
                    );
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
                let available = (height - (ui.cursor().top() - top)).max(t::SPACE_LG);
                if owed && parts.is_empty() {
                    let tracks = tracks
                        .iter()
                        .map(|t| t.name.as_str())
                        .collect::<Vec<_>>()
                        .join(" and ");
                    let message = if tracks.is_empty() {
                        "Waiting for a track".to_owned()
                    } else {
                        format!("{tracks} not yet written")
                    };
                    let r = ui.allocate_ui_with_layout(
                        vec2(ui.available_width(), available),
                        Layout::centered_and_justified(Direction::TopDown),
                        |ui| {
                            ui.weak(message);
                        },
                    );
                    kit::dashed(ui, r.response.rect, t::LINE_STRONG);
                } else {
                    notes(ui, &parts, available);
                }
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

fn heading(ui: &mut Ui, id: &str, text: &str, color: Color32, display: f32) {
    let title = |size| {
        RichText::new(text)
            .size(size)
            .color(color)
            .variation(b"wght", t::WEIGHT_BOLD)
    };
    let measured = egui::WidgetText::from(title(display)).into_galley(
        ui,
        None,
        f32::INFINITY,
        egui::TextStyle::Heading,
    );
    let ratio = (ui.available_width() / measured.size().x.max(t::HAIRLINE)).min(1.0);
    let title = title(
        (display * ratio)
            .min(ui.available_width() / 3.0)
            .max(t::HEADING),
    );
    let label = ui
        .add(egui::Label::new(title).truncate())
        .on_hover_text(text);
    probe::identify(&label, id);
}

fn track_color(track: &Track) -> Color32 {
    t::TRACKS[usize::from(track.color) % t::TRACKS.len()].1
}

/// Miniature piano rolls use the clip's actual timing and pitch, with one lane per track.
fn notes(ui: &mut Ui, parts: &[Part<'_>], height: f32) {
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
    for &Part { track, clip, draft } in parts {
        let label = ui.add(
            egui::Label::new(RichText::new(&clip.name).color(track_color(track)).small())
                .truncate(),
        );
        probe::identify(&label, &format!("stage.track.{}.clip", track.id.0));
        label.on_hover_text(&clip.name);
        let (rect, _) = ui.allocate_exact_size(
            vec2(
                ui.available_width(),
                (lane - t::BODY - t::SPACE_SM).max(t::SPACE_LG),
            ),
            Sense::hover(),
        );
        let min = clip.notes.iter().map(|n| n.pitch).min().unwrap_or(0);
        let max = clip.notes.iter().map(|n| n.pitch).max().unwrap_or(min);
        let step = rect.height() / (f32::from(max - min) + 2.0);
        let half = step.clamp(t::SPACE_XS, t::SPACE_LG) * 0.5;
        let x = |tick: u32| {
            egui::lerp(
                rect.x_range(),
                (tick as f32 / clip.len.max(1) as f32).clamp(0.0, 1.0),
            )
        };
        if draft {
            let end = clip
                .notes
                .iter()
                .map(|n| n.start.saturating_add(n.len))
                .max()
                .unwrap_or(0);
            ui.painter().vline(
                x(end),
                rect.y_range(),
                Stroke::new(t::STAGE_WORK_STROKE, t::AGENT),
            );
            probe::mark(
                ui,
                ("stage.draft", track.id),
                format_args!("{} draft · {} notes", track.name, clip.notes.len()),
                rect,
            );
        }
        for n in clip.notes.iter() {
            let pitch = f32::from(n.pitch - min + 1) / (f32::from(max - min) + 2.0);
            let x0 = x(n.start);
            let x1 = x(n.start.saturating_add(n.len))
                .max(x0 + t::HAIRLINE)
                .min(rect.right());
            let y = rect.bottom() - pitch * rect.height();
            ui.painter().rect_filled(
                Rect::from_min_max(pos2(x0, y - half), pos2(x1, y + half)),
                t::RADIUS_MARKER,
                track_color(track),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent;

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
        let last_change =
            |view: &View, name: &str| band::history::latest(view, name).map(|s| s.label.clone());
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
        assert_eq!(
            last_change(&handle.view(), "Keys").as_deref(),
            Some("Second change")
        );
        handle.undo().recv().unwrap().unwrap();
        assert_eq!(
            last_change(&handle.view(), "Keys").as_deref(),
            Some("First change")
        );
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
            groups: Default::default(),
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
    fn stage_previews_a_queued_part_only_for_the_assignment_that_wrote_it() {
        use crate::{
            agent::jam::Sections,
            command::{At, Session, Transaction},
            ui::next::screen_tests::Screen,
        };
        use serde_json::json;

        for rehire in [false, true] {
            let (handle, _ports, _thread) =
                crate::conductor::spawn(Session::default(), Box::new(|_| true));
            let submit = |author, at, cmds| {
                handle
                    .submit(Transaction {
                        author,
                        at,
                        label: "Build a fill".into(),
                        cmds: serde_json::from_value(cmds).unwrap(),
                    })
                    .recv()
                    .unwrap()
                    .unwrap();
            };
            submit(
                Author::User,
                At::Now,
                json!([
                    {"cmd":"add_track","name":"Snare"},
                    {"cmd":"set_owner","track":0,"owner":"Drummer"},
                    {"cmd":"add_scene","name":"Drop"},
                    {"cmd":"play"}
                ]),
            );
            handle.shared().clock.set(true, 3740.0);
            let mut cmds = vec![
                json!({"cmd":"add_clip","track":0,"name":"Queued fill"}),
                json!({"cmd":"set_scene_clip","track":0,"scene":1,"clip":2}),
            ];
            if rehire {
                cmds.extend([
                    json!({"cmd":"set_owner","track":0,"owner":null}),
                    json!({"cmd":"set_owner","track":0,"owner":"Drummer"}),
                ]);
            }
            submit(Author::Agent("Drummer".into()), At::NextBar, json!(cmds));
            let view = handle.view();
            assert!(view.project_at(3740.0).tracks[0].clips.is_empty());
            assert_eq!(view.upcoming.as_ref().unwrap().landing_bar, 3840);
            let (agent, _sent) = agent::Handle::detached();
            agent.show(|s| {
                s.players = vec!["Drummer".into()];
                s.jam = true;
                s.sections = Some(Sections {
                    next: Some(crate::model::SceneId(1)),
                    switch_bar: 4,
                    ..Sections::default()
                });
            });
            let workspace = workspace(&handle, agent);
            let screen = Screen::new(vec2(1150.0, 680.0));
            let shown = screen.frame(vec![], |ui| show(ui, &workspace, &view));
            assert_eq!(
                shown["stage.agent.Drummer.delivery"].label.as_deref(),
                Some(if rehire {
                    "Drop · no part"
                } else {
                    "Drop · ready"
                })
            );
            assert_eq!(
                shown
                    .get("stage.track.0.clip")
                    .and_then(|n| n.label.as_deref()),
                (!rehire).then_some("Queued fill")
            );
            handle.shared().clock.set(true, 3840.0);
            let shown = screen.frame(vec![], |ui| show(ui, &workspace, &view));
            assert_eq!(
                shown["stage.track.0.clip"].label.as_deref(),
                Some("Queued fill")
            );
            assert_eq!(
                shown["stage.agent.Drummer.change"].label.as_deref(),
                Some("Build a fill")
            );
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
    fn stage_adjustments_follow_a_manual_launch_only_on_a_fresh_press() {
        use crate::{
            agent::{
                Input,
                jam::{Adjustment, Sections},
            },
            command::{At, Session, Transaction},
            model::SceneId,
            ui::next::screen_tests::{Screen, press, release},
        };
        use serde_json::json;

        for id in ["stage.jam.hold", "stage.jam.extend"] {
            let (handle, _ports, _thread) =
                crate::conductor::spawn(Session::default(), Box::new(|_| true));
            let edit = |at, cmds| {
                handle
                    .submit(Transaction {
                        author: Author::User,
                        label: "Play a scene".into(),
                        at,
                        cmds: serde_json::from_value(cmds).unwrap(),
                    })
                    .recv()
                    .unwrap()
                    .unwrap();
            };
            edit(
                At::Now,
                json!([
                    {"cmd":"add_track","name":"Bass"},
                    {"cmd":"add_clip","track":0,"name":"Verse part"},
                    {"cmd":"add_clip","track":0,"name":"Chorus part"},
                    {"cmd":"add_scene","name":"Verse"},
                    {"cmd":"set_scene_clip","track":0,"scene":3,"clip":1},
                    {"cmd":"add_scene","name":"Chorus"},
                    {"cmd":"set_scene_clip","track":0,"scene":4,"clip":2},
                    {"cmd":"launch_scene","scene":3},
                    {"cmd":"play"}
                ]),
            );
            handle.shared().clock.set(true, 3740.0);
            let (agent, sent) = agent::Handle::detached();
            agent.show(|s| {
                s.jam = true;
                s.sections = Some(Sections {
                    current: Some(SceneId(3)),
                    can_adjust: true,
                    switch_bar: 8,
                    ..Default::default()
                });
            });
            let workspace = workspace(&handle, agent);
            let screen = Screen::new(vec2(1200.0, 800.0));
            let draw = |events| screen.frame(events, |ui| show(ui, &workspace, &handle.view()));
            let shown = draw(vec![]);
            assert_eq!(shown["stage.jam.hold"].label.as_deref(), Some("Hold Verse"));
            let at = shown[id].rect.center();
            draw(press(at));
            // The leader still plans Verse when a manual launch lands.
            edit(At::NextBar, json!([{"cmd":"launch_scene","scene":4}]));
            handle.shared().clock.set(true, 3856.0);
            let shown = draw(vec![]);
            assert_eq!(
                shown["stage.jam.hold"].label.as_deref(),
                Some("Hold Chorus")
            );
            assert!(shown[id].rect.contains(at));
            draw(release(at));
            assert!(sent.try_recv().is_err(), "{id} affected the new scene");

            draw(press(at));
            edit(At::Now, json!([{"cmd":"set_tempo","bpm":131}]));
            draw(release(at));
            let Input::Section { action, .. } = sent.try_recv().unwrap() else {
                panic!("expected section adjustment")
            };
            assert!(matches!(
                (id, action),
                ("stage.jam.hold", Adjustment::Hold(true))
                    | ("stage.jam.extend", Adjustment::Extend)
            ));
        }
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

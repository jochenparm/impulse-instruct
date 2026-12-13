//! Detail views edit a clip through one time viewport and submit commands to the conductor.
mod audio;
mod automation;
mod ghosts;
mod header;
mod keyboard;
mod roll;
mod scale;
mod steps;
mod time;

use super::super::{selection::EditSelection, time_axis::Axis};
use super::{WindowState, Workspace};
use crate::{
    command::{At, Author, Command, Transaction},
    conductor::{Handle, View},
    model::{Clip, ClipId, Project, SIXTEENTH, Track, TrackId},
    ui::{
        next::{clip_meter::ClipMeter, kit, kit::shortcuts::GridAction, tokens},
        piano_roll::GRIDS,
        probe,
    },
};
use egui::{Color32, Rect, Stroke, Ui};
use std::sync::Arc;
use time::Viewport;

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Mode {
    #[default]
    Roll,
    Steps,
    Audio,
    Automation,
}

#[derive(Clone, Copy)]
struct Grid {
    step: u32,
    snap: bool,
}

impl Grid {
    fn ticks(self) -> u32 {
        if self.snap { self.step } else { 1 }
    }

    fn choose(&mut self, ticks: u32) {
        self.snap = ticks != 1;
        if self.snap {
            self.step = ticks;
        }
    }

    fn adjust(&mut self, action: GridAction) {
        let next = match action {
            GridAction::Toggle => {
                self.snap = !self.snap;
                return;
            }
            GridAction::Narrow => self.step / 2,
            GridAction::Widen => self.step * 2,
        };
        // Keep straight divisions straight and triplets in the triplet family.
        if GRIDS.iter().any(|&(_, ticks)| ticks == next) {
            self.step = next;
        }
        self.snap = true;
    }
}

pub(in crate::ui::next) struct Editors {
    active: Option<(u64, Arc<()>)>,
    mode: Mode,
    viewport: Viewport,
    grid: Grid,
    ghosts: ghosts::Ghosts,
    roll: roll::Roll,
    steps: steps::Steps,
    audio: audio::Editor,
    automation: automation::Automation,
    header: header::Header,
    /// Last frame's editor was taller than the panel, so the panel scrolls.
    crowded: bool,
    auditions: keyboard::Outbox,
}

impl Default for Editors {
    fn default() -> Self {
        Self {
            active: None,
            mode: Mode::Roll,
            viewport: Viewport::new(48),
            grid: Grid {
                step: SIXTEENTH,
                snap: true,
            },
            ghosts: Default::default(),
            roll: Default::default(),
            steps: Default::default(),
            audio: Default::default(),
            automation: Default::default(),
            header: Default::default(),
            crowded: false,
            auditions: Default::default(),
        }
    }
}

impl Editors {
    pub(in crate::ui::next) fn shows_notes(&self) -> bool {
        matches!(self.mode, Mode::Roll | Mode::Steps)
    }

    pub(in crate::ui::next) fn piano_roll(&self) -> bool {
        self.mode == Mode::Roll
    }

    pub(in crate::ui::next) fn note_step(&self) -> u32 {
        if self.piano_roll() {
            self.grid.ticks()
        } else {
            SIXTEENTH
        }
    }

    pub(in crate::ui::next) fn adjust_grid(&mut self, action: GridAction) {
        self.grid.adjust(action);
    }

    pub(in crate::ui::next) fn toggle_draw(&mut self) {
        self.roll.toggle_draw();
    }
}

struct ClipView<'a> {
    project: &'a crate::model::Project,
    clip: &'a Clip,
    track: &'a Track,
    handle: &'a Handle,
    meter: ClipMeter<'a>,
    key: Option<crate::model::Key>,
    epoch: u64,
    color: Color32,
    playhead: Option<u32>,
    upcoming: Option<&'a Clip>,
    ghost_notes: &'a [(crate::model::Note, ghosts::Change)],
    auditions: &'a keyboard::Outbox,
    agent_preview: bool,
    /// The panel scrolls with the vertical wheel; the canvases leave it alone.
    crowded: bool,
}

impl Editors {
    /// After each frame: a held key ends when its keyboard is no longer shown, and the
    /// MIDI thread takes what it can of the auditions. True while some still wait.
    pub(in crate::ui::next) fn finish(&mut self, shared: &crate::conductor::Shared) -> bool {
        self.roll.finish();
        self.auditions.flush(shared)
    }
}

impl ClipView<'_> {
    /// Another edit can land between the last paint and the conductor reading the command.
    fn submit(
        &self,
        label: &str,
        cmd: Command,
        unchanged: impl Fn(&Project, &Clip) -> bool + Send + 'static,
    ) -> crossbeam_channel::Receiver<Result<crate::conductor::Done, crate::command::Refusal>> {
        let id = self.clip.id;
        let allocation = self.clip.allocation.clone();
        self.handle.submit_checked(
            self.epoch,
            Transaction {
                author: Author::User,
                at: At::Now,
                label: label.into(),
                cmds: vec![cmd],
            },
            "The clip or the edited field changed",
            move |project| {
                project.clip(id).is_some_and(|(_, live)| {
                    Arc::ptr_eq(&live.allocation, &allocation) && unchanged(project, live)
                })
            },
        )
    }

    fn id(&self, suffix: &str) -> String {
        format!("clip.{}.{}", self.clip.id.0, suffix)
    }

    fn preview_color(&self) -> Color32 {
        if self.agent_preview {
            tokens::AGENT
        } else {
            self.color
        }
    }

    fn send(&self, label: &str, cmds: Vec<Command>) {
        if !cmds.is_empty() {
            self.handle.send(Transaction {
                at: At::Now,
                author: Author::User,
                label: label.into(),
                cmds,
            });
        }
    }

    /// The roll adds pitch rows and its note snap grid to the musical beat lines.
    fn grid_lines(&self, ui: &Ui, area: Rect, axis: Axis, roll: Option<(&time::Rows, u32)>) {
        let painter = ui.painter_at(area);
        painter.rect_filled(area, tokens::RADIUS_MARKER, tokens::GROUND);
        let end = (axis.first + axis.span).ceil() as u32;
        let first = axis.first.ceil() as u32;
        let line = |tick, ink| {
            painter.vline(
                axis.x(tick),
                area.y_range(),
                Stroke::new(tokens::HAIRLINE, ink),
            );
        };
        if let Some((rows, grid)) = roll {
            for (pitch, row) in rows.iter() {
                let fill = scale::row_color(self, pitch);
                if fill != tokens::GROUND {
                    painter.rect_filled(row, egui::CornerRadius::ZERO, fill);
                }
            }
            let divisions = axis.span * f64::from(tokens::SPACE_SM / area.width());
            let hop = (divisions / f64::from(grid)).ceil().max(1.0) as u32 * grid;
            let start = u64::from(first).div_ceil(u64::from(hop)) * u64::from(hop);
            for tick in (start..u64::from(end)).step_by(hop as usize) {
                line(tick as u32, tokens::LINE);
            }
        }
        // Meter lines can fall between snap lines, including inside the first partial bar.
        for (tick, bar) in meter_lines(self.meter, first, end) {
            line(
                tick,
                if bar {
                    tokens::TEXT_MUTED
                } else {
                    tokens::LINE_STRONG
                },
            );
        }
    }

    fn playhead(&self, ui: &Ui, rect: Rect, axis: Axis) {
        if let Some(tick) = self.playhead {
            let x = axis.x(tick);
            ui.painter_at(rect).vline(
                x,
                rect.y_range(),
                Stroke::new(tokens::STROKE_WIDTH, tokens::TEXT),
            );
            let bounds = Rect::from_center_size(
                egui::pos2(x, rect.center().y),
                egui::vec2(tokens::STROKE_WIDTH, rect.height()),
            )
            .intersect(rect);
            time::described(
                ui,
                ("clip.playhead", self.clip.id),
                format_args!("clip.{}.playhead", self.clip.id.0),
                || format!("Clip tick {tick}"),
                bounds,
                |node| node.set_role(egui::accesskit::Role::Label),
            );
        }
    }
}

/// Beat lines in the visible range, with the downbeats marked.
fn meter_lines(meter: ClipMeter<'_>, first: u32, end: u32) -> impl Iterator<Item = (u32, bool)> {
    let first = match first.checked_sub(1) {
        Some(prev) => meter.next_beat(u64::from(prev)),
        None => 0,
    };
    std::iter::successors(Some(first), move |&tick| Some(meter.next_beat(tick)))
        .take_while(move |&tick| tick < u64::from(end))
        .map(move |tick| (tick as u32, tick == meter.tick_of_bar(meter.bar_of(tick))))
}

fn control(response: egui::Response, id: &str, name: &str) -> egui::Response {
    let response = response.accessible_name(name);
    probe::identify(&response, id);
    response
}

/// Keep the roll usable when the side panels leave little room for its toolbar.
/// A narrow toolbar scrolls sideways rather than growing by one line per word.
fn toolbar(ui: &mut Ui, id: &str, controls: impl FnOnce(&mut Ui)) {
    egui::ScrollArea::horizontal()
        .id_salt(id)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let row = ui.horizontal(|ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                controls(ui);
            });
            if let Some(focus) = ui
                .memory(|m| m.focused())
                .and_then(|id| ui.ctx().read_response(id))
                && focus.gained_focus()
                && row.response.rect.contains(focus.rect.center())
                && !ui.clip_rect().contains_rect(focus.rect)
            {
                focus.scroll_to_me(Some(egui::Align::Center));
            }
        });
}

pub(super) fn show(
    ui: &mut Ui,
    state: &mut WindowState,
    workspace: &mut Workspace,
    track_id: TrackId,
    clip_id: ClipId,
    view: &View,
) {
    let (playing, tick) = workspace.handle.clock();
    let project = view.project_at(tick);
    let Some((track, clip)) = project.clip(clip_id).filter(|(t, _)| t.id == track_id) else {
        return;
    };
    let (meter, playhead) =
        workspace.clip_meter(state, view, project, track, clip, (playing, tick as u64));
    let selection = &mut workspace.selection;
    let editors = &mut workspace.editors;
    if !editors.active.as_ref().is_some_and(|(epoch, allocation)| {
        *epoch == view.epoch() && Arc::ptr_eq(allocation, &clip.allocation)
    }) {
        // A clip opens at its first note; an empty one where the editors were.
        if let Some(note) = clip.notes.first() {
            state.roll_low = note.pitch.saturating_sub(3);
        }
        let mut viewport = Viewport::new(state.roll_low);
        if editors
            .active
            .as_ref()
            .is_some_and(|(epoch, _)| *epoch == view.epoch())
        {
            viewport.first = editors.viewport.first;
        }
        let draw = editors.roll.draw;
        *editors = Editors {
            active: Some((view.epoch(), clip.allocation.clone())),
            mode: if clip.audio.is_some() {
                Mode::Audio
            } else if editors.mode == Mode::Audio {
                Mode::Roll
            } else {
                editors.mode
            },
            grid: editors.grid,
            viewport,
            auditions: editors.auditions.clone(),
            ..Default::default()
        };
        editors.roll.draw = draw;
        editors.roll.open_lanes(clip);
    }
    let upcoming = view
        .upcoming
        .as_ref()
        .filter(|u| tick < u.landing_bar as f64);
    let after = match upcoming {
        Some(u) => u.project.clip(clip_id).map(|(_, c)| c),
        None => Some(clip),
    };
    editors.ghosts.update(clip, after);
    let upcoming = upcoming.filter(|_| editors.ghosts.clip_changed);
    let ctx = ClipView {
        project,
        clip,
        track,
        meter,
        key: project.key,
        epoch: view.epoch(),
        handle: &workspace.handle,
        color: tokens::TRACKS[usize::from(track.color) % tokens::TRACKS.len()].1,
        playhead,
        agent_preview: upcoming
            .is_some_and(|u| u.authors.iter().any(|a| matches!(a, Author::Agent(_)))),
        ghost_notes: &editors.ghosts.notes,
        auditions: &editors.auditions,
        upcoming: upcoming.and(after.map(AsRef::as_ref)),
        crowded: editors.crowded,
    };
    let viewport = &mut editors.viewport;
    let grid = &mut editors.grid;
    let identity = (
        "clip.detail",
        view.epoch(),
        clip_id,
        Arc::as_ptr(&clip.allocation),
    );
    ui.push_id(identity, |ui| {
        // A shallow Detail needs the pitch-toolbar row for its keys even if the
        // folded side rails leave plenty of horizontal room for the controls.
        let compact_audio =
            clip.audio.is_some() && ui.available_width() < tokens::DEVICE_CARD_WIDTH * 3.;
        let compact_pitch = ui.available_height() < tokens::DETAIL_HEIGHT
            || ui.available_width() < ui.spacing().combo_width * 4.0 + tokens::SPACE_XXL;
        // A short panel scrolls, so the canvas keeps its minimum and the inspector stays reachable.
        let scroll = egui::ScrollArea::vertical()
            .id_salt("clip.scroll")
            .auto_shrink([false, false])
            .scroll_source(egui::scroll_area::ScrollSource {
                mouse_wheel: ctx.crowded,
                ..Default::default()
            })
            .show(ui, |ui| {
                toolbar(ui, "clip.header", |ui| {
                    if compact_pitch || compact_audio {
                        ui.spacing_mut().item_spacing.x = tokens::SPACE_XS;
                    }
                    if compact_pitch && editors.mode == Mode::Roll {
                        editors.roll.tools.launcher(ui, &ctx);
                    }
                    super::tabs(ui, selection, view, track, tick);
                    if compact_pitch && editors.mode == Mode::Roll {
                        editors.roll.tool_buttons(ui, &ctx);
                    }
                    editors.header.name(ui, &ctx);
                    workspace
                        .browser
                        .locate_button(ui, state, &workspace.engine, view, clip);
                    if !compact_audio {
                        if let Some(audio) = &clip.audio {
                            let m = &audio.media;
                            super::note(
                                ui,
                                format!(
                                    "{} · {} Hz · {:.2} s",
                                    m.ext.to_ascii_uppercase(),
                                    m.sample_rate,
                                    m.frames as f64 / f64::from(m.sample_rate)
                                ),
                            );
                        } else {
                            editors.header.length(ui, &ctx);
                        }
                        let owner = track.owner.as_ref().map_or_else(
                            || track.name.clone(),
                            |player| format!("{} · {player}", track.name),
                        );
                        super::note(ui, owner);
                    }
                    let modes: &[_] = if clip.audio.is_some() {
                        &[
                            (Mode::Audio, "Audio", "audio"),
                            (Mode::Automation, "Automation", "automation"),
                        ]
                    } else {
                        &[
                            (Mode::Roll, "Piano roll", "roll"),
                            (Mode::Steps, "Steps", "steps"),
                            (Mode::Automation, "Automation", "automation"),
                        ]
                    };
                    for &(mode, label, suffix) in modes {
                        if kit::pill(ui, &ctx.id(suffix), label, editors.mode == mode).clicked()
                            && editors.mode != mode
                        {
                            editors.roll.cancel_gesture();
                            editors.steps.cancel_gesture();
                            editors.automation.select_on_open = mode == Mode::Automation;
                            editors.mode = mode;
                        }
                    }
                    if !compact_pitch && editors.mode == Mode::Roll {
                        editors.roll.tool_buttons(ui, &ctx);
                    }
                    // Ahead of the view controls: they wrap, the badge's group cannot.
                    if let Some(u) = upcoming {
                        let authors = u
                            .authors
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", ");
                        let transport = view.bars(tick);
                        let bar = transport.bar_of(u.landing_bar) + 1;
                        let remaining = crate::ui::next::preview::countdown_between(
                            transport,
                            tick as u64,
                            u.landing_bar,
                        );
                        let label = format!("{authors} · bar {bar} · in {remaining}");
                        if ctx.agent_preview {
                            kit::agent_badge(ui, &ctx.id("upcoming"), &label);
                        } else {
                            probe::identify(&ui.label(label), &ctx.id("upcoming"));
                        }
                    }
                    // The piano roll scrolls its pitches on its keyboard.
                    if editors.mode == Mode::Steps {
                        control(
                            ui.add(
                                egui::DragValue::new(&mut viewport.low)
                                    .prefix("Lowest key ")
                                    .range(0..=127),
                            ),
                            &ctx.id("steps.range"),
                            "Lowest key",
                        );
                    }
                    if editors.mode == Mode::Roll {
                        let name = GRIDS
                            .into_iter()
                            .find(|&(_, n)| n == grid.ticks())
                            .unwrap()
                            .0;
                        let combo = egui::ComboBox::from_id_salt("snap")
                            .selected_text(format!("Grid {name}"))
                            .show_ui(ui, |ui| {
                                for (n, ticks) in GRIDS {
                                    if control(
                                        ui.selectable_label(grid.ticks() == ticks, n),
                                        &ctx.id(&format!("view.grid.{ticks}")),
                                        n,
                                    )
                                    .clicked()
                                    {
                                        grid.choose(ticks);
                                    }
                                }
                            });
                        control(combo.response, &ctx.id("view.grid"), "Snap grid");
                    }
                });
                match editors.mode {
                    Mode::Roll => {
                        editors.roll.tools.poll();
                        if compact_pitch || editors.roll.tools.open {
                            editors.roll.tools.dialog(ui, &ctx);
                        } else {
                            toolbar(ui, "clip.pitch_tools", |ui| {
                                editors.roll.tools.show(ui, &ctx)
                            });
                        }
                        if !editors.roll.tools.open {
                            editors.roll.tools.feedback(ui, &ctx);
                        }
                        editors.roll.show(
                            ui,
                            &ctx,
                            viewport,
                            &mut state.roll_zoom,
                            grid.ticks(),
                            selection,
                        )
                    }
                    Mode::Steps => {
                        editors
                            .steps
                            .show(ui, &ctx, viewport, &mut state.roll_zoom, selection)
                    }
                    Mode::Audio => editors.audio.show(ui, &ctx),
                    Mode::Automation => {
                        editors
                            .automation
                            .show(ui, &ctx, viewport, &mut state.roll_zoom, selection)
                    }
                }
                state.roll_low = viewport.low;
            });
        editors.crowded = scroll.content_size.y > scroll.inner_rect.height().ceil();
    });
}

#[cfg(test)]
mod tests;

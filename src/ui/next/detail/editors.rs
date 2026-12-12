//! Detail views edit a clip through one time viewport and submit commands to the conductor.
mod automation;
mod ghosts;
mod header;
mod keyboard;
mod roll;
mod scale;
mod steps;
mod time;

use super::{WindowState, Workspace};
use crate::{
    command::{At, Author, Command, Transaction},
    conductor::{Handle, View},
    model::{Clip, ClipId, SIXTEENTH, Track, TrackId},
    ui::{
        next::{clip_meter::ClipMeter, kit, tokens},
        piano_roll::GRIDS,
        probe,
    },
};
use egui::{Color32, Rect, Stroke, Ui};
use time::{Axis, Viewport};

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Mode {
    #[default]
    Roll,
    Steps,
    Automation,
}

pub(in crate::ui::next) struct Editors {
    active: Option<(u64, ClipId)>,
    mode: Mode,
    viewport: Viewport,
    grid: u32,
    ghosts: ghosts::Ghosts,
    roll: roll::Roll,
    steps: steps::Steps,
    automation: automation::Automation,
    header: header::Header,
    /// Last frame's editor was taller than the panel, so the panel scrolls.
    crowded: bool,
}

impl Default for Editors {
    fn default() -> Self {
        Self {
            active: None,
            mode: Mode::Roll,
            viewport: Viewport::new(48),
            grid: SIXTEENTH,
            ghosts: Default::default(),
            roll: Default::default(),
            steps: Default::default(),
            automation: Default::default(),
            header: Default::default(),
            crowded: false,
        }
    }
}

struct ClipView<'a> {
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
    agent_preview: bool,
    /// The panel scrolls with the vertical wheel; the canvases leave it alone.
    crowded: bool,
}

impl ClipView<'_> {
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
                axis.x(area, tick),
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
            ui.painter_at(rect).vline(
                axis.x(rect, tick),
                rect.y_range(),
                Stroke::new(tokens::STROKE_WIDTH, tokens::TEXT),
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
    if editors.active != Some((view.epoch(), clip_id)) {
        // A clip opens at its first note; an empty one where the editors were.
        if let Some(note) = clip.notes.first() {
            state.roll_low = note.pitch.saturating_sub(3);
        }
        *editors = Editors {
            active: Some((view.epoch(), clip_id)),
            mode: editors.mode,
            grid: editors.grid,
            viewport: Viewport::new(state.roll_low),
            ..Default::default()
        };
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
        upcoming: upcoming.and(after.map(AsRef::as_ref)),
        crowded: editors.crowded,
    };
    let viewport = &mut editors.viewport;
    let grid = &mut editors.grid;
    ui.push_id(("clip.detail", view.epoch(), clip_id), |ui| {
        // A short panel scrolls, so the canvas keeps its minimum and the inspector stays reachable.
        let scroll = egui::ScrollArea::vertical()
            .id_salt("clip.scroll")
            .auto_shrink([false, false])
            .scroll_source(egui::scroll_area::ScrollSource {
                mouse_wheel: ctx.crowded,
                ..Default::default()
            })
            .show(ui, |ui| {
                // Three pickers plus Fold need roughly four combo widths.
                let compact_pitch =
                    ui.available_width() < ui.spacing().combo_width * 4.0 + tokens::SPACE_XXL;
                toolbar(ui, "clip.header", |ui| {
                    if compact_pitch && editors.mode == Mode::Roll {
                        editors.roll.tools.launcher(ui, &ctx);
                    }
                    super::tabs(ui, selection, view, track, tick);
                    editors.header.name(ui, &ctx);
                    super::note(ui, &track.name);
                    editors.header.length(ui, &ctx);
                    for (mode, label, suffix) in [
                        (Mode::Roll, "Piano roll", "roll"),
                        (Mode::Steps, "Steps", "steps"),
                        (Mode::Automation, "Automation", "automation"),
                    ] {
                        if kit::pill(ui, &ctx.id(suffix), label, editors.mode == mode).clicked()
                            && editors.mode != mode
                        {
                            editors.roll.cancel_gesture();
                            editors.steps.cancel_gesture();
                            editors.mode = mode;
                        }
                    }
                    // Ahead of the view controls: they wrap, the badge's group cannot.
                    if let Some(u) = upcoming {
                        let authors = u
                            .authors
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", ");
                        let transport = view.bars(project);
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
                    let page = if editors.mode == Mode::Steps {
                        "steps.page"
                    } else {
                        "view.bar"
                    };
                    let mut bar = 1 + meter.bar_of(viewport.first as u64);
                    if control(
                        ui.add(
                            egui::DragValue::new(&mut bar)
                                .prefix("Bar ")
                                .range(1..=1 + meter.bar_of(u64::from(clip.len - 1))),
                        ),
                        &ctx.id(page),
                        "First bar",
                    )
                    .changed()
                    {
                        viewport.first = meter.tick_of_bar(bar - 1) as f64;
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
                        let name = GRIDS.into_iter().find(|(_, n)| n == grid).unwrap().0;
                        let combo = egui::ComboBox::from_id_salt("snap")
                            .selected_text(format!("Grid {name}"))
                            .show_ui(ui, |ui| {
                                for (n, ticks) in GRIDS {
                                    control(
                                        ui.selectable_value(grid, ticks, n),
                                        &ctx.id(&format!("view.grid.{ticks}")),
                                        n,
                                    );
                                }
                            });
                        control(combo.response, &ctx.id("view.grid"), "Snap grid");
                    }
                    let zoom = &mut state.roll_zoom;
                    control(
                        ui.add(
                            egui::DragValue::new(zoom)
                                .speed(0.02)
                                .range(crate::ui::next::state::ZOOM)
                                .prefix("Zoom ")
                                .suffix("×"),
                        ),
                        &ctx.id("view.zoom"),
                        "Time zoom",
                    )
                    .on_hover_text("Ctrl+wheel zooms at the pointer. Shift+wheel scrolls in time.");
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
                        editors
                            .roll
                            .show(ui, &ctx, viewport, &mut state.roll_zoom, *grid)
                    }
                    Mode::Steps => editors.steps.show(ui, &ctx, viewport, &mut state.roll_zoom),
                    Mode::Automation => {
                        editors
                            .automation
                            .show(ui, &ctx, viewport, &mut state.roll_zoom)
                    }
                }
                state.roll_low = viewport.low;
            });
        editors.crowded = scroll.content_size.y > scroll.inner_rect.height().ceil();
    });
}

#[cfg(test)]
mod tests;

//! Detail views edit a clip through one time viewport and submit commands to the conductor.
mod automation;
mod ghosts;
mod header;
mod roll;
mod scale;
mod steps;
mod time;

use super::super::{selection::EditSelection, time_axis::Axis};
use super::{WindowState, Workspace};
use crate::{
    command::{At, Author, Command, Transaction},
    conductor::{Handle, View},
    model::{Clip, ClipId, SIXTEENTH, Track, TrackId},
    ui::{
        next::{kit, tokens},
        piano_roll::GRIDS,
        probe,
    },
};
use egui::{Color32, Rect, Stroke, Ui};
use time::Viewport;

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
    project: &'a crate::model::Project,
    clip: &'a Clip,
    track: &'a Track,
    handle: &'a Handle,
    bar: u32,
    key: Option<crate::model::Key>,
    epoch: u64,
    tempo: crate::model::Tempo,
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

    /// The edit grid over the canvas; with `keys`, white-key rows are lighter.
    fn grid_lines(&self, ui: &Ui, area: Rect, axis: Axis, grid: u32, keys: Option<&time::Rows>) {
        let painter = ui.painter_at(area);
        painter.rect_filled(area, tokens::RADIUS_MARKER, tokens::GROUND);
        for (pitch, row) in keys.into_iter().flat_map(|rows| rows.iter()) {
            let fill = scale::row_color(self, pitch, false);
            if fill != tokens::GROUND {
                painter.rect_filled(row, egui::CornerRadius::ZERO, fill);
            }
        }
        let divisions = axis.span * f64::from(tokens::SPACE_SM / area.width());
        let hop = (divisions / f64::from(grid)).ceil().max(1.0) as u32 * grid;
        let end = (axis.first + axis.span).ceil() as u32;
        for tick in ((axis.first as u32).div_ceil(hop) * hop..end).step_by(hop as usize) {
            let ink = if tick.is_multiple_of(self.bar) {
                tokens::TEXT_MUTED
            } else if tick.is_multiple_of(crate::model::PPQ) {
                tokens::LINE_STRONG
            } else {
                tokens::LINE
            };
            painter.vline(
                axis.x(tick),
                area.y_range(),
                Stroke::new(tokens::HAIRLINE, ink),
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
    let playhead = if playing {
        view.clip_phase_at(track_id, clip, tick.max(0.0) as u64)
    } else {
        None
    };
    let selection = &mut workspace.selection;
    let editors = &mut workspace.editors;
    if editors.active != Some((view.epoch(), clip_id)) {
        let mut viewport =
            Viewport::new(clip.notes.first().map_or(48, |n| n.pitch.saturating_sub(3)));
        if editors
            .active
            .is_some_and(|(epoch, _)| epoch == view.epoch())
        {
            viewport.first = editors.viewport.first;
        }
        *editors = Editors {
            active: Some((view.epoch(), clip_id)),
            mode: editors.mode,
            grid: editors.grid,
            viewport,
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
        project,
        clip,
        track,
        bar: project.tempo.bar_ticks(),
        key: project.key,
        epoch: view.epoch(),
        tempo: project.tempo,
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
        // A shallow Detail needs the pitch-toolbar row for its keys even if the
        // folded side rails leave plenty of horizontal room for the controls.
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
                            editors.automation.select_on_open = mode == Mode::Automation;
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
                        let bar = 1 + u.landing_bar / u64::from(ctx.bar);
                        let remaining = crate::ui::next::preview::countdown(
                            u.landing_bar.saturating_sub(tick as u64),
                            ctx.bar,
                            project.tempo.num,
                        );
                        let label = format!("{authors} · bar {bar} · in {remaining}");
                        if ctx.agent_preview {
                            kit::agent_badge(ui, &ctx.id("upcoming"), &label);
                        } else {
                            probe::identify(&ui.label(label), &ctx.id("upcoming"));
                        }
                    }
                    let (page, range) = if editors.mode == Mode::Steps {
                        ("steps.page", "steps.range")
                    } else {
                        ("view.bar", "view.range")
                    };
                    let mut bar = 1 + (viewport.first as u32) / ctx.bar;
                    if control(
                        ui.add(
                            egui::DragValue::new(&mut bar)
                                .prefix("Bar ")
                                .range(1..=clip.len.div_ceil(ctx.bar)),
                        ),
                        &ctx.id(page),
                        "First bar",
                    )
                    .changed()
                    {
                        viewport.first = f64::from((bar - 1) * ctx.bar);
                    }
                    if editors.mode != Mode::Automation {
                        control(
                            ui.add(
                                egui::DragValue::new(&mut viewport.low)
                                    .prefix("Lowest key ")
                                    .range(0..=127),
                            ),
                            &ctx.id(range),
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
                        editors.roll.show(
                            ui,
                            &ctx,
                            viewport,
                            &mut state.roll_zoom,
                            *grid,
                            selection,
                        )
                    }
                    Mode::Steps => {
                        editors
                            .steps
                            .show(ui, &ctx, viewport, &mut state.roll_zoom, selection)
                    }
                    Mode::Automation => {
                        editors
                            .automation
                            .show(ui, &ctx, viewport, &mut state.roll_zoom, selection)
                    }
                }
            });
        editors.crowded = scroll.content_size.y > scroll.inner_rect.height().ceil();
    });
}

#[cfg(test)]
mod tests;

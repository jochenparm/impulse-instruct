use super::{
    Axis, ClipView, Viewport, control,
    ghosts::Change,
    kit, scale,
    time::{Rows, described, marked, primary_press},
    tokens,
};
use crate::{
    command::{At, Author, Command, Refusal, Transaction, digest::note_name},
    conductor::Done,
    model::{Clip, Note},
    music,
    ui::piano_roll::{Drag, Field, Gesture, note_edit},
};
use crossbeam_channel::{Receiver, TryRecvError};
use egui::{
    Align2, DragValue, FontId, PointerButton, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};
use std::{cell::Cell, collections::BTreeSet};

enum Motion {
    Notes(Drag),
    Box { origin: Pos2, additive: bool },
}

struct PitchEdit {
    reply: Receiver<Result<Done, Refusal>>,
    select_created: bool,
}

#[derive(Default)]
pub(super) struct Roll {
    pub tools: scale::Tools,
    pub draw: bool,
    last_key: Option<(Option<crate::model::Key>, bool)>,
    previous_pitch_rows: Option<(u8, u8)>,
    motion: Option<Motion>,
    empty_click: bool,
    show_inspector: bool,
    pending: Option<(Field, f64)>,
    edits: Vec<PitchEdit>,
    drawn_note: Option<(u64, u32)>,
    draw_error: Option<String>,
}

fn note_rect(rows: &Rows, axis: Axis, note: &Note) -> Option<Rect> {
    let mut r = rows.rect(note.pitch)?;
    r.min.x = axis.x(note.start).max(r.left());
    r.max.x = axis.x(note.start.saturating_add(note.len)).min(r.right());
    r.is_positive().then_some(r)
}

pub(super) fn black(pitch: u8) -> bool {
    matches!(pitch % 12, 1 | 3 | 6 | 8 | 10)
}

/// Louder notes are brighter: velocity 1 is a third of the way from the ground.
pub(super) fn shade(color: egui::Color32, vel: u8) -> egui::Color32 {
    tokens::GROUND.lerp_to_gamma(color, 0.35 + 0.65 * f32::from(vel) / 127.0)
}

/// Piano keys beside the rows, with the Cs and Fs named.
fn keyboard(ui: &Ui, ctx: &ClipView<'_>, rows: &Rows, x: std::ops::RangeInclusive<f32>) {
    let painter = ui.painter();
    let right = *x.end() - tokens::SPACE_XS;
    for (pitch, row) in rows.iter() {
        let key = Rect::from_x_y_ranges(*x.start()..=right, row.y_range());
        described(
            ui,
            ("pitch", pitch),
            format_args!("clip.{}.roll.pitch.{pitch}", ctx.clip.id.0),
            || scale::row_name(ctx.key, pitch),
            key,
            |node| node.set_role(egui::accesskit::Role::Label),
        );
        let fill = scale::row_color(ctx, pitch, true);
        painter.rect_filled(key, egui::CornerRadius::ZERO, fill);
        painter.hline(
            key.x_range(),
            key.bottom(),
            Stroke::new(tokens::HAIRLINE, tokens::PANEL),
        );
        let ink = if ctx.key.is_some_and(|k| pitch % 12 == k.root) {
            tokens::GROUND
        } else {
            match pitch % 12 {
                0 => tokens::TEXT,
                5 => tokens::TEXT_MUTED,
                _ => continue,
            }
        };
        painter.text(
            pos2(right - tokens::SPACE_XS, key.center().y),
            Align2::RIGHT_CENTER,
            note_name(pitch),
            FontId::monospace(tokens::CAPTION),
            ink,
        );
    }
}

fn resize_handle(axis: Axis, note: &Note, visible: Rect) -> Option<Rect> {
    let end = f64::from(note.start.saturating_add(note.len));
    if end > axis.first + axis.span {
        return None;
    }
    let mut handle = visible;
    handle.min.x = visible.right() - tokens::SPACE_SM.min(visible.width() / 3.0);
    Some(handle)
}

fn still_editable(drag: &Drag, clip: &Clip) -> bool {
    drag.from.0 < clip.len
        && match drag.gesture {
            Gesture::Draw => true,
            Gesture::Move(n) | Gesture::Resize(n) => n.start < clip.len && clip.notes.contains(&n),
        }
}

fn box_notes(clip: &Clip, rows: &Rows, axis: Axis, selection: Rect) -> BTreeSet<u32> {
    clip.notes
        .iter()
        .filter(|n| note_rect(rows, axis, n).is_some_and(|r| r.intersects(selection)))
        .map(|n| n.id)
        .collect()
}

fn movement(
    clip: &Clip,
    selected: &BTreeSet<u32>,
    mut ticks: i64,
    semitones: i32,
    scale_anchor: Option<(u8, crate::model::Key)>,
) -> (i64, i32) {
    let mut lowest_move = -127;
    let mut highest_move = 127;
    for n in clip.notes.iter().filter(|n| selected.contains(&n.id)) {
        ticks = ticks.clamp(
            -i64::from(n.start),
            i64::from(clip.len - 1) - i64::from(n.start),
        );
        lowest_move = lowest_move.max(-i32::from(n.pitch));
        highest_move = highest_move.min(127 - i32::from(n.pitch));
    }
    let mut movement = semitones.clamp(lowest_move, highest_move);
    if movement != 0
        && let Some((anchor, key)) = scale_anchor
    {
        // Keep the grabbed note on a scale row while the entire selection fits in MIDI.
        // Ascending candidates give the lower pitch precedence for a tie.
        movement = (lowest_move..=highest_move)
            .filter(|offset| {
                u8::try_from(i32::from(anchor) + offset)
                    .is_ok_and(|pitch| music::note_in_scale(pitch, key.root, key.scale))
            })
            .min_by_key(|offset| offset.abs_diff(movement))
            .unwrap_or(0);
    }
    (ticks, movement)
}

impl Roll {
    pub fn tool_buttons(&mut self, ui: &mut Ui, ctx: &ClipView<'_>) {
        use kit::icon::Icon;
        let draw = self.draw;
        let pointer =
            kit::icon_button(ui, &ctx.id("roll.pointer"), "Pointer", Icon::Pointer, !draw);
        let pen = kit::icon_button(ui, &ctx.id("roll.draw"), "Draw (B)", Icon::Draw, draw);
        if (pointer.clicked() && draw) || (pen.clicked() && !draw) {
            self.toggle_draw();
        }
        kit::keycap(ui, "B");
    }

    pub fn toggle_draw(&mut self) {
        self.cancel_gesture();
        self.draw = !self.draw;
    }

    pub fn cancel_gesture(&mut self) {
        self.motion = None;
        self.empty_click = false;
    }
    pub fn show(
        &mut self,
        ui: &mut Ui,
        ctx: &ClipView<'_>,
        view: &mut Viewport,
        zoom: &mut f32,
        snap: u32,
        selection: &mut super::EditSelection,
    ) {
        let clip = ctx.clip;
        selection.retain_clip_items(clip);
        let layout_key = (ctx.key, self.tools.folded);
        if self.last_key.replace(layout_key) != Some(layout_key) {
            self.cancel_gesture();
            self.previous_pitch_rows = None;
        }
        if matches!(self.motion.as_ref(), Some(Motion::Notes(drag)) if !still_editable(drag, clip))
        {
            self.motion = None;
        }
        self.edits.retain(|edit| {
            match edit.reply.try_recv() {
                Ok(Ok(done)) => {
                    if edit.select_created {
                        self.drawn_note = done.added_note.map(|id| (done.rev, id));
                    }
                }
                Ok(Err(reason)) => self.draw_error = Some(reason.to_string()),
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => {
                    self.draw_error =
                        Some("The conductor closed before confirming the edit.".into())
                }
            }
            false
        });
        // A draw can finish after this frame captured the clip. Wait for its
        // revision before reading the note's position for selection and Paste.
        if let Some((rev, id)) = self.drawn_note
            && ctx.project.rev >= rev
        {
            self.drawn_note = None;
            if let Some(note) = clip.notes.iter().find(|n| n.id == id) {
                selection.reconcile(|s| {
                    s.notes(ctx.track.id, clip.id, note.start, BTreeSet::from([id]))
                });
            }
        }
        if let Some(reason) = &self.draw_error {
            crate::ui::probe::identify(
                &ui.colored_label(tokens::METER_HOT, reason),
                &ctx.id("draw.error"),
            );
        }
        let original = selection.note_ids(clip.id);
        let mut selected_ids = original.clone();
        let mut cursor = None;
        // The inspector's card sits below; the canvas takes every other point.
        let keys = tokens::SPACE_XXXL.min(ui.available_width() / 4.0);
        view.ruler(ui, ctx, zoom, keys, 0.0);
        let inspector = tokens::ROW_HEIGHT
            + (tokens::SPACE_SM + tokens::HAIRLINE) * 2.0
            + ui.spacing().item_spacing.y;
        // In a short Detail, give empty inspector space to the keys. The canvas
        // tooltip also explains selection, and selecting a note brings its fields back.
        let available = ui.available_height();
        let octave = tokens::SPACE_XL + tokens::SPACE_MD * 8.0;
        // A press can change the selection. Keep the keys under the pointer
        // until release, then give the inspector its new space.
        if self.motion.is_none() {
            self.show_inspector = !selected_ids.is_empty() || available >= inspector + octave;
        }
        let height = if self.show_inspector {
            (available - inspector).max(octave.min(available))
        } else {
            available
        }
        .max(tokens::ROW_HEIGHT);
        let (outer, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click_and_drag());
        let velocity_height = tokens::SPACE_XL.min(outer.height() / 4.0);
        let rect = Rect::from_min_max(
            pos2(outer.left() + keys, outer.top()),
            pos2(outer.right(), outer.bottom() - velocity_height),
        );
        if !rect.is_positive() {
            return;
        }
        let folded = ctx
            .key
            .filter(|_| self.tools.folded)
            .map(|key| music::scale_notes(key.root, key.scale));
        let axis = view.navigate(&response, rect, ctx, zoom, true, folded.as_deref());
        let mut rows = Rows::for_pitches(rect, view.low, tokens::SPACE_MD, folded.as_deref());
        // A shorter grid keeps the highest formerly visible selected pitch in view.
        // Old and new bounds are MIDI pitches, even when the display skips scale degrees.
        let high = rows.pitch(rect.left_top());
        if let Some((old_low, old_high)) = self.previous_pitch_rows
            && rows.low == old_low
            && high < old_high
            && let Some(pitch) = clip
                .notes
                .iter()
                .filter(|n| selected_ids.contains(&n.id))
                .map(|n| n.pitch)
                .filter(|&p| p > high && p <= old_high)
                .filter(|p| {
                    folded
                        .as_ref()
                        .is_none_or(|all| all.binary_search(p).is_ok())
                })
                .max()
        {
            let below = rows.count - 1;
            let low = folded.as_ref().map_or_else(
                || pitch - below,
                |all| {
                    let index = all.partition_point(|&p| p < pitch);
                    all[index - usize::from(below)]
                },
            );
            rows = Rows::for_pitches(rect, low, tokens::SPACE_MD, folded.as_deref());
        }
        self.previous_pitch_rows = Some((rows.low, rows.pitch(rect.left_top())));
        view.low = rows.low;
        control(response.clone(), &ctx.id("note.add"), "Piano roll").on_hover_text(if self.draw {
            "Click or drag to draw. Shift+drag adds notes to the selection. B switches to Pointer."
        } else {
            "Drag to select, move or resize notes. Double-click empty space to add a note. B switches to Draw."
        });
        let painter = ui.painter_at(outer);
        ctx.grid_lines(ui, rect, axis, snap, Some(&rows));
        keyboard(ui, ctx, &rows, outer.left()..=rect.left());
        let velocity = Rect::from_min_max(pos2(rect.left(), rect.bottom()), outer.max);
        painter.rect_filled(velocity, tokens::RADIUS_MARKER, tokens::PANEL);
        painter.hline(
            velocity.x_range(),
            velocity.top(),
            Stroke::new(tokens::HAIRLINE, tokens::LINE),
        );
        painter.text(
            pos2(rect.left() - tokens::SPACE_XS, velocity.center().y),
            Align2::RIGHT_CENTER,
            "Vel",
            FontId::proportional(tokens::CAPTION),
            tokens::TEXT_MUTED,
        );
        let (position, released, two_clicks, mods) = ui.input(|i| {
            let mut releases = i.events.iter().filter_map(|e| match e {
                egui::Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: false,
                    ..
                } => Some(*pos),
                _ => None,
            });
            let first = releases.next();
            (
                first.or_else(|| i.pointer.interact_pos()),
                first.is_some(),
                releases.next().is_some(),
                i.modifiers,
            )
        });
        let hit = |pos: Pos2| {
            clip.notes.iter().rev().find_map(|n| {
                note_rect(&rows, axis, n)
                    .filter(|r| r.contains(pos))
                    .map(|r| (*n, r))
            })
        };
        let cell = |pos: Pos2| (axis.tick(pos.x, clip.len), rows.pitch(pos));
        let draw = |p| {
            let (tick, pitch) = cell(p);
            let pitch = ctx
                .key
                .map_or(pitch, |k| music::snap_to_scale(pitch, k.root, k.scale));
            Motion::Notes(Drag {
                from: (tick, pitch),
                gesture: Gesture::Draw,
                grid: snap,
            })
        };
        if let Some(p) = primary_press(&response).filter(|p| rect.contains(*p)) {
            // A new gesture owns selection. Retain all earlier replies so a
            // refused pitch edit can still explain why no notes were changed.
            for edit in &mut self.edits {
                edit.select_created = false;
            }
            self.drawn_note = None;
            self.pending = None;
            self.motion = if let Some((n, r)) = hit(p) {
                cursor = Some(n.start);
                if mods.command || mods.shift {
                    if !selected_ids.remove(&n.id) {
                        selected_ids.insert(n.id);
                    }
                    None
                } else {
                    if !selected_ids.contains(&n.id) {
                        selected_ids = BTreeSet::from([n.id]);
                    }
                    let gesture = if resize_handle(axis, &n, r).is_some_and(|edge| edge.contains(p))
                    {
                        Gesture::Resize(n)
                    } else {
                        Gesture::Move(n)
                    };
                    Some(Motion::Notes(Drag {
                        from: cell(p),
                        gesture,
                        grid: snap,
                    }))
                }
            } else {
                cursor = Some(cell(p).0 / snap * snap);
                if !mods.shift {
                    selected_ids.clear();
                }
                Some(if self.draw && !mods.shift {
                    draw(p)
                } else {
                    Motion::Box {
                        origin: p,
                        additive: mods.shift,
                    }
                })
            };
        }
        if released {
            let previous = std::mem::take(&mut self.empty_click);
            if let Some(Motion::Box {
                origin,
                additive: false,
            }) = self.motion
                && response.clicked_by(PointerButton::Primary)
            {
                // egui can count a recent click elsewhere as the first of a triple.
                let repeated = response.double_clicked_by(PointerButton::Primary)
                    || response.triple_clicked_by(PointerButton::Primary);
                if repeated && (previous || two_clicks) {
                    self.motion = Some(draw(origin));
                } else {
                    self.empty_click = true;
                }
            }
        }
        crate::ui::next::context::show(
            &response,
            ctx.project,
            |p| {
                hit(p).map(|(n, _)| {
                    crate::ui::next::context::Target::Note(ctx.track.id, clip.id, n.id, n.start)
                })
            },
            |ui, open| open.notes(ui),
        );

        for n in clip.notes.iter() {
            let Some(r) = note_rect(&rows, axis, n) else {
                continue;
            };
            let selected = selected_ids.contains(&n.id);
            let shape = r.shrink2(vec2(
                tokens::HAIRLINE.min(r.width() / 4.0),
                tokens::HAIRLINE,
            ));
            let fill = shade(ctx.color, n.vel);
            painter.rect(
                shape,
                tokens::RADIUS_MARKER * 2,
                fill,
                Stroke::new(tokens::HAIRLINE, tokens::GROUND),
                StrokeKind::Inside,
            );
            if selected {
                painter.rect_stroke(
                    shape,
                    tokens::RADIUS_MARKER * 2,
                    Stroke::new(tokens::STROKE_WIDTH, tokens::TEXT),
                    StrokeKind::Outside,
                );
            }
            // A stem and head in the velocity lane, white for the selection.
            let ink = if selected { tokens::TEXT } else { fill };
            let top = velocity.bottom()
                - f32::from(n.vel) / 127.0 * (velocity.height() - tokens::SPACE_XS);
            let x = r.left() + tokens::HAIRLINE;
            painter.vline(
                x,
                top..=velocity.bottom(),
                Stroke::new(tokens::STROKE_WIDTH, ink),
            );
            painter.circle_filled(pos2(x, top), tokens::SPACE_XS * 0.75, ink);
            let clip_id = clip.id.0;
            let note_id = n.id;
            marked(
                ui,
                (note_id, "select"),
                format_args!("clip.{clip_id}.note.{note_id}.select"),
                || format!("Note {}", n.id),
                r,
                Some(selected),
            );
            let mut body = r;
            if let Some(end) = resize_handle(axis, n, r) {
                marked(
                    ui,
                    (note_id, "resize"),
                    format_args!("clip.{clip_id}.note.{note_id}.resize"),
                    || format!("Resize note {}", n.id),
                    end,
                    None,
                );
                body.max.x = end.left();
            }
            marked(
                ui,
                (note_id, "move"),
                format_args!("clip.{clip_id}.note.{note_id}.move"),
                || format!("Move note {}", n.id),
                body,
                None,
            );
            marked(
                ui,
                (note_id, "remove"),
                format_args!("clip.{clip_id}.note.{note_id}.remove"),
                || format!("Actions for note {}", n.id),
                body,
                None,
            );
        }
        for &(n, change) in ctx.ghost_notes {
            let Some(r) = note_rect(&rows, axis, &n) else {
                continue;
            };
            let stroke = Stroke::new(
                tokens::STROKE_WIDTH,
                if ctx.agent_preview {
                    tokens::AGENT_TEXT
                } else {
                    tokens::TEXT
                },
            );
            if change == Change::Remove {
                // Strike the committed note without covering its selection outline.
                painter.line_segment([r.left_center(), r.right_center()], stroke);
            } else {
                painter.rect_filled(
                    r,
                    tokens::RADIUS_MARKER,
                    ctx.preview_color()
                        .gamma_multiply(tokens::PULSE_MIN_OPACITY),
                );
                painter.rect_stroke(r, tokens::RADIUS_MARKER, stroke, StrokeKind::Inside);
                let top = velocity.bottom() - f32::from(n.vel) / 127.0 * velocity.height();
                painter.vline(r.left() + tokens::HAIRLINE, top..=velocity.bottom(), stroke);
            }
            described(
                ui,
                (n.id, "preview"),
                format_args!("clip.{}.note.{}.preview", clip.id.0, n.id),
                || {
                    format!(
                        "{} {} at tick {}, length {}, velocity {}",
                        change.verb(),
                        note_name(n.pitch),
                        n.start,
                        n.len,
                        n.vel
                    )
                },
                r,
                |node| node.set_role(egui::accesskit::Role::Label),
            );
        }
        ctx.playhead(ui, rect, axis);
        if let (Some(motion), Some(p)) = (&self.motion, position) {
            match motion {
                Motion::Box { origin, .. } => {
                    let border = Rect::from_two_pos(*origin, rect.clamp(p));
                    painter.rect_stroke(
                        border,
                        tokens::RADIUS_MARKER,
                        Stroke::new(tokens::HAIRLINE, tokens::TEXT),
                        StrokeKind::Inside,
                    );
                    if released {
                        selected_ids.extend(box_notes(clip, &rows, axis, border));
                    }
                }
                Motion::Notes(drag) => {
                    let to = cell(rect.clamp(p));
                    if let Some(mut cmd) = drag.edit(clip, to) {
                        let mut preview = None;
                        match &mut cmd {
                            Command::MoveNotes {
                                ids,
                                ticks,
                                semitones,
                                ..
                            } => {
                                *ids = selected_ids.iter().copied().collect();
                                let anchor = match drag.gesture {
                                    Gesture::Move(note) => ctx.key.map(|key| (note.pitch, key)),
                                    _ => None,
                                };
                                (*ticks, *semitones) =
                                    movement(clip, &selected_ids, *ticks, *semitones, anchor);
                                for n in clip.notes.iter().filter(|n| selected_ids.contains(&n.id))
                                {
                                    let moved = Note {
                                        start: (i64::from(n.start) + *ticks) as u32,
                                        pitch: (i32::from(n.pitch) + *semitones) as u8,
                                        ..*n
                                    };
                                    if let Some(r) = note_rect(&rows, axis, &moved) {
                                        painter.rect_stroke(
                                            r,
                                            tokens::RADIUS_MARKER,
                                            Stroke::new(tokens::STROKE_WIDTH, tokens::TEXT),
                                            StrokeKind::Inside,
                                        );
                                    }
                                }
                            }
                            Command::EditNotes { len: Some(len), .. } => {
                                if let Gesture::Resize(n) = drag.gesture {
                                    preview = Some((n.start, *len, n.pitch));
                                }
                            }
                            Command::AddNotes { notes, .. } => {
                                let note = &notes[0];
                                preview = Some((note.start, note.len, note.pitch));
                                if let Some(quality) = self.tools.chord {
                                    cmd = Command::StampChord {
                                        clip: clip.id,
                                        at: note.start,
                                        len: note.len,
                                        root: note.pitch,
                                        quality,
                                        velocity: note.vel.unwrap_or(100),
                                    };
                                }
                            }
                            _ => {}
                        }
                        if let Some((start, len, pitch)) = preview
                            && !matches!(&cmd, Command::StampChord { quality, .. }
                                if music::chord(pitch, *quality).iter().any(|&p| p > 127))
                        {
                            let intervals: &[i8] = match &cmd {
                                Command::StampChord { quality, .. } => quality.intervals(),
                                _ => &[0],
                            };
                            for row in intervals.iter().filter_map(|&offset| {
                                rows.rect(pitch.saturating_add_signed(offset))
                            }) {
                                let r = Rect::from_min_max(
                                    pos2(axis.x(start), row.top()),
                                    pos2(axis.x(start + len), row.bottom()),
                                )
                                .intersect(rect);
                                painter.rect_stroke(
                                    r,
                                    tokens::RADIUS_MARKER,
                                    Stroke::new(tokens::STROKE_WIDTH, tokens::TEXT),
                                    StrokeKind::Inside,
                                );
                            }
                        }
                        if released
                            && (matches!(drag.gesture, Gesture::Draw) || response.drag_stopped())
                            && !matches!(
                                cmd,
                                Command::MoveNotes {
                                    ticks: 0,
                                    semitones: 0,
                                    ..
                                }
                            )
                        {
                            let drawing = matches!(drag.gesture, Gesture::Draw);
                            let pitch_edit = drawing
                                || matches!(drag.gesture, Gesture::Move(_)) && to.1 != drag.from.1;
                            let key = ctx.key;
                            let id = clip.id;
                            let target = clip.allocation.clone();
                            let label = match cmd {
                                Command::StampChord { .. } => "Stamp chord",
                                Command::AddNotes { .. } => "Draw note",
                                _ => "Edit piano roll",
                            };
                            let reply = ctx.handle.submit_checked(
                                ctx.epoch,
                                Transaction {
                                    author: Author::User,
                                    at: At::Now,
                                    label: label.into(),
                                    cmds: vec![cmd],
                                },
                                "The clip or project key changed. Repeat the note edit.",
                                move |project| {
                                    (!pitch_edit || project.key == key)
                                        && project.clip(id).is_some_and(|(_, c)| {
                                            std::sync::Arc::ptr_eq(&target, &c.allocation)
                                        })
                                },
                            );
                            self.draw_error = None;
                            self.edits.push(PitchEdit {
                                reply,
                                select_created: drawing,
                            });
                        }
                    }
                }
            }
        }
        if released || !ui.input(|i| i.pointer.primary_down()) {
            self.motion = None;
        }
        if selected_ids != original || cursor.is_some() {
            let at = cursor
                .or_else(|| {
                    clip.notes
                        .iter()
                        .find(|n| selected_ids.contains(&n.id))
                        .map(|n| n.start)
                })
                .unwrap_or(0);
            selection.notes(ctx.track.id, clip.id, at, selected_ids.clone());
        }
        if self.show_inspector {
            self.inspector(ui, ctx, &selected_ids);
        }
    }

    fn inspector(&mut self, ui: &mut Ui, ctx: &ClipView<'_>, selected_ids: &BTreeSet<u32>) {
        let notes: Vec<_> = ctx
            .clip
            .notes
            .iter()
            .filter(|n| selected_ids.contains(&n.id))
            .collect();
        crate::ui::next::style::inner_card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let Some(first) = notes.first() else {
                ui.horizontal(|ui| {
                    ui.set_min_height(tokens::ROW_HEIGHT);
                    ui.weak(if self.draw {
                        "Shift+drag to select notes"
                    } else {
                        "Drag to select notes"
                    });
                });
                return;
            };
            self.fields(ui, ctx, &notes, first);
        });
    }

    fn fields(&mut self, ui: &mut Ui, ctx: &ClipView<'_>, notes: &[&Note], first: &Note) {
        egui::ScrollArea::horizontal()
            .id_salt("notes.inspector")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (prefix, label) = if notes.len() == 1 {
                        (format!("note.{}", first.id), note_name(first.pitch))
                    } else {
                        (
                            "notes.selection".into(),
                            format!("{} notes selected", notes.len()),
                        )
                    };
                    control(
                        ui.strong(label),
                        &ctx.id("note.selection"),
                        "Selected notes",
                    );
                    for (field, key, label, min, max, speed) in [
                        (Field::Vel, "velocity", "Velocity", 1.0, 127.0, 0.5),
                        (Field::Len, "length", "Length", 1.0, 1e6, 8.0),
                        (Field::Prob, "probability", "Probability %", 0.0, 100.0, 0.5),
                        (Field::Ratchet, "ratchet", "Ratchet", 1.0, 8.0, 0.05),
                        (
                            Field::Pass,
                            "condition.pass",
                            "Pass",
                            1.0,
                            f64::from(notes.iter().map(|n| n.cond.b).min().unwrap()),
                            0.05,
                        ),
                        (Field::Every, "condition.period", "Every", 1.0, 16.0, 0.05),
                    ] {
                        let read = |n: &Note| match field {
                            Field::Len => f64::from(n.len),
                            Field::Vel => f64::from(n.vel),
                            Field::Prob => (f64::from(n.prob) * 100.0).round(),
                            Field::Ratchet => f64::from(n.ratchet),
                            Field::Pass => f64::from(n.cond.a),
                            Field::Every => f64::from(n.cond.b),
                        };
                        let original = read(first);
                        let mixed = notes.iter().any(|n| read(n) != original);
                        let mut value = self
                            .pending
                            .filter(|(f, _)| *f == field)
                            .map_or(original, |(_, v)| v);
                        ui.add_space(tokens::SPACE_SM);
                        kit::section_label(ui, &format!("{prefix}.{key}.label"), label);
                        let pending = self.pending.is_some_and(|(f, _)| f == field);
                        let parsed_mixed = Cell::new(false);
                        let mut widget = DragValue::new(&mut value)
                            .range(min..=max)
                            .clamp_existing_to_range(false)
                            .speed(speed)
                            .fixed_decimals(0)
                            .update_while_editing(false);
                        if mixed && !pending {
                            widget = widget
                                .custom_formatter(|_, _| "Mixed".into())
                                .custom_parser(|text| {
                                    let entered =
                                        text.trim().parse::<f64>().ok().filter(|v| v.is_finite());
                                    parsed_mixed.set(entered.is_some());
                                    entered
                                });
                        }
                        let r = control(ui.add(widget), &format!("{prefix}.{key}"), label);
                        if r.changed() || parsed_mixed.get() {
                            self.pending = Some((field, value));
                        }
                        if !r.dragged() && self.pending.is_some_and(|(f, _)| f == field) {
                            self.pending = None;
                            let changed: Vec<_> =
                                notes.iter().copied().filter(|n| read(n) != value).collect();
                            let cmds = if matches!(field, Field::Pass | Field::Every) {
                                // Each note keeps the other half of its own pass condition.
                                changed
                                    .into_iter()
                                    .map(|n| note_edit(ctx.clip.id, n, field, value))
                                    .collect()
                            } else if let Some(first) = changed.first() {
                                let mut edit = note_edit(ctx.clip.id, first, field, value);
                                if let Command::EditNotes { ids, .. } = &mut edit {
                                    *ids = changed.into_iter().map(|n| n.id).collect();
                                }
                                vec![edit]
                            } else {
                                Vec::new()
                            };
                            ctx.send("Edit selected notes", cmds);
                        }
                    }
                })
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ClipId, Cond};

    #[test]
    fn notes_and_pointer_share_the_scrolled_time_and_pitch_axes() {
        let area = Rect::from_min_max(pos2(40.0, 20.0), pos2(200.0, 260.0));
        let rows = Rows::sized(area, 48, 10.0);
        let len = 7680;
        let axis = crate::ui::next::time_axis::Scale::clip(3840, len).axis(3840.0, 1.0, area);
        let cell = |p: Pos2| (axis.tick(p.x, len), rows.pitch(p));
        assert_eq!(cell(area.left_top()), (3840, 71));
        assert_eq!(cell(pos2(120.0, 259.9)), (5760, 48));
        assert_eq!(cell(area.right_bottom()), (len - 1, 48));

        let note = Note {
            id: 3,
            start: 4800,
            len: 480,
            pitch: 60,
            vel: 100,
            prob: 1.0,
            ratchet: 1,
            cond: Cond::ALWAYS,
        };
        let draw = |start, pitch| {
            note_rect(
                &rows,
                axis,
                &Note {
                    start,
                    pitch,
                    ..note
                },
            )
        };
        let visible = draw(note.start, note.pitch).unwrap();
        assert_eq!(visible.left(), axis.x(note.start));
        assert_eq!(cell(visible.center()), (5040, 60));
        for pitch in [47, 72] {
            assert_eq!(draw(note.start, pitch), None);
        }
        assert_eq!(draw(3360, note.pitch), None); // Ends exactly at the viewport start.
        assert_eq!(draw(7680, note.pitch), None);
        assert_eq!(draw(3600, note.pitch).unwrap().left(), area.left());
        assert_eq!(draw(7640, note.pitch).unwrap().right(), area.right());
    }

    #[test]
    fn scale_snap_respects_the_other_selected_notes_at_the_midi_limits() {
        let c_major = crate::model::Key {
            root: 0,
            scale: music::Scale::Major,
        };
        let selected = BTreeSet::from([1, 2]);
        for (anchor, other, requested, expected) in [(119, 125, 3, 1), (12, 2, -3, -1)] {
            let note = Note {
                id: 1,
                start: 0,
                len: 240,
                pitch: anchor,
                vel: 100,
                prob: 1.0,
                ratchet: 1,
                cond: Cond::ALWAYS,
            };
            let clip = Clip {
                allocation: Default::default(),
                id: ClipId(1),
                name: "Pair".into(),
                len: 1920,
                next_note: 3,
                automation: vec![],
                notes: vec![
                    note,
                    Note {
                        id: 2,
                        pitch: other,
                        ..note
                    },
                ]
                .into(),
            };
            assert_eq!(
                movement(&clip, &selected, 0, requested, Some((anchor, c_major))).1,
                expected
            );
        }
    }

    #[test]
    fn box_selects_partial_intersections_and_the_group_stays_in_range() {
        let note = Note {
            id: 1,
            start: 240,
            len: 480,
            pitch: 61,
            vel: 96,
            prob: 1.0,
            ratchet: 1,
            cond: Cond::ALWAYS,
        };
        let clip = Clip {
            allocation: Default::default(),
            id: ClipId(1),
            name: "Answer".into(),
            len: 1920,
            next_note: 4,
            automation: vec![],
            notes: vec![
                note,
                Note {
                    id: 2,
                    start: 1200,
                    pitch: 63,
                    ..note
                },
                Note {
                    id: 3,
                    start: 1680,
                    pitch: 60,
                    ..note
                },
            ]
            .into(),
        };
        let rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(192.0, 64.0));
        let axis = crate::ui::next::time_axis::Scale::clip(1920, 1920).axis(0.0, 1.0, rect);
        let rows = Rows::new(rect, 60);
        let selected = box_notes(
            &clip,
            &rows,
            axis,
            Rect::from_two_pos(pos2(48.0, 42.0), pos2(132.0, 9.0)),
        );
        assert_eq!(selected, BTreeSet::from([1, 2]));
        assert_eq!(movement(&clip, &selected, -9000, 900, None), (-240, 64));
    }
}

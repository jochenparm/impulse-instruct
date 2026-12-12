//! A press owns its gesture until the corresponding release.
use super::*;

impl Roll {
    pub(super) fn pointer(
        &mut self,
        response: &egui::Response,
        ctx: &ClipView<'_>,
        rows: &Rows,
        axis: Axis,
        snap: u32,
        selected_ids: &mut BTreeSet<u32>,
    ) -> (Option<u32>, Option<Pos2>) {
        let clip = ctx.clip;
        let rect = rows.area;
        let mut cursor = None;
        let cell = |pos: Pos2| (axis.tick(pos.x, clip.len), rows.pitch(pos));
        let draw = |p| {
            let (tick, pitch) = cell(p);
            let pitch = ctx
                .key
                .map_or(pitch, |k| music::snap_to_scale(pitch, k.root, k.scale));
            Drag {
                from: (tick, pitch),
                gesture: Gesture::Draw,
                grid: snap,
            }
        };
        let stopped = response.drag_stopped_by(PointerButton::Primary);
        let accepts_press = response.is_pointer_button_down_on()
            || response.clicked_by(PointerButton::Primary)
            || stopped;
        let options = response.ctx.options(|o| o.input_options);
        // A release can be followed by another press in this pass. Consume each
        // edge once, using its own position and the tool that received its press.
        let position = response.ctx.input(|i| {
            use egui::Event;
            for event in &i.events {
                let (p, pressed, mods) = match *event {
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers,
                    } => (pos, pressed, modifiers),
                    Event::PointerMoved(pos) => {
                        if let Some(Motion::Box {
                            origin,
                            click_start,
                        }) = &mut self.motion
                            && origin.distance(pos) > options.max_click_dist
                        {
                            *click_start = None;
                        }
                        continue;
                    }
                    Event::WindowFocused(false)
                    | Event::PointerGone
                    | Event::Key {
                        key: egui::Key::Escape,
                        pressed: true,
                        ..
                    } => {
                        self.cancel_gesture();
                        continue;
                    }
                    _ => continue,
                };
                if pressed {
                    if !accepts_press || !rect.contains(p) || !response.interact_rect.contains(p) {
                        // A press on a piano key belongs to the keyboard.
                        self.motion = None;
                        self.empty_click = None;
                        continue;
                    }
                    // A new gesture owns selection. Retain all earlier replies so a
                    // refused pitch edit can still explain why no notes were changed.
                    for edit in &mut self.edits {
                        edit.select_created = false;
                    }
                    self.drawn_note = None;
                    self.pending = None;
                    self.motion = if let Some((n, r)) = note_at(clip, rows, axis, p) {
                        cursor = Some(n.start);
                        if mods.command || mods.shift {
                            if !selected_ids.remove(&n.id) {
                                selected_ids.insert(n.id);
                            }
                            None
                        } else {
                            if !selected_ids.contains(&n.id) {
                                *selected_ids = BTreeSet::from([n.id]);
                            }
                            let gesture = if resize_handle(axis, &n, r)
                                .is_some_and(|edge| edge.contains(p))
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
                            Motion::Notes(draw(p))
                        } else {
                            Motion::Box {
                                origin: p,
                                click_start: (!mods.shift).then_some(i.time),
                            }
                        })
                    };
                    continue;
                }

                let previous = self.empty_click.take();
                let drag = match self.motion.take() {
                    Some(Motion::Box {
                        origin,
                        click_start,
                    }) => {
                        let click = click_start
                            .is_some_and(|t| i.time - t <= options.max_click_duration)
                            && origin.distance(p) <= options.max_click_dist;
                        if click
                            && previous.is_some_and(|(last, time)| {
                                i.time - time < options.max_double_click_delay
                                    && p.distance(last) < options.max_click_dist
                            })
                        {
                            draw(origin)
                        } else {
                            self.empty_click = click.then_some((p, i.time));
                            let area = Rect::from_two_pos(origin, rect.clamp(p));
                            selected_ids.extend(box_notes(clip, rows, axis, area));
                            continue;
                        }
                    }
                    Some(Motion::Notes(drag)) => drag,
                    None => continue,
                };
                if matches!(drag.gesture, Gesture::Draw) || stopped {
                    self.commit_drag(ctx, &drag, cell(rect.clamp(p)), selected_ids);
                }
            }
            if !i.pointer.primary_down() {
                self.motion = None;
            }
            i.pointer.interact_pos()
        });
        (cursor, position)
    }

    pub(super) fn command(
        &self,
        ctx: &ClipView<'_>,
        drag: &Drag,
        to: (u32, u8),
        selected: &BTreeSet<u32>,
    ) -> Option<Command> {
        let mut cmd = drag.edit(ctx.clip, to)?;
        match &mut cmd {
            Command::MoveNotes {
                ids,
                ticks,
                semitones,
                ..
            } => {
                *ids = selected.iter().copied().collect();
                let anchor = match drag.gesture {
                    Gesture::Move(note) => ctx.key.map(|key| (note.pitch, key)),
                    _ => None,
                };
                (*ticks, *semitones) = movement(ctx.clip, selected, *ticks, *semitones, anchor);
                if *ticks == 0 && *semitones == 0 {
                    return None;
                }
            }
            Command::AddNotes { notes, .. } => {
                let Some(quality) = self.tools.chord else {
                    return Some(cmd);
                };
                let note = &notes[0];
                cmd = Command::StampChord {
                    clip: ctx.clip.id,
                    at: note.start,
                    len: note.len,
                    root: note.pitch,
                    quality,
                    velocity: note.vel.unwrap_or(100),
                };
            }
            _ => {}
        }
        Some(cmd)
    }

    fn commit_drag(
        &mut self,
        ctx: &ClipView<'_>,
        drag: &Drag,
        to: (u32, u8),
        selected: &BTreeSet<u32>,
    ) {
        let Some(cmd) = self.command(ctx, drag, to, selected) else {
            return;
        };
        let clip = ctx.clip;
        let drawing = matches!(drag.gesture, Gesture::Draw);
        let pitch_edit = drawing || matches!(drag.gesture, Gesture::Move(_)) && to.1 != drag.from.1;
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
                    && project
                        .clip(id)
                        .is_some_and(|(_, c)| std::sync::Arc::ptr_eq(&target, &c.allocation))
            },
        );
        self.draw_error = None;
        self.edits.push(PitchEdit {
            reply,
            select_created: drawing,
        });
    }
}

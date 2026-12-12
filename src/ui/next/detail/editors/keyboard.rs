//! The piano roll's keyboard names the pitch rows, scrolls them and sounds a pressed key.
use super::{
    ClipView, Viewport, control,
    roll::black,
    scale,
    time::{Rows, described, primary_press},
    tokens,
};
use crate::{
    command::digest::note_name,
    conductor::Shared,
    midi::io::MidiRequest,
    model::{
        TrackId,
        routing::{Endpoint, Msg},
    },
};
use egui::{Align2, FontId, Key, Rect, Response, Stroke, Ui, accesskit::Action, pos2};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Keyboard {
    audition: Option<Audition>,
}

/// A key held on the keyboard, sounding through the track's instrument until dropped.
struct Audition {
    shared: Arc<Shared>,
    track: TrackId,
    pitch: u8,
}

impl Audition {
    fn start(shared: &Arc<Shared>, track: TrackId, pitch: u8) -> Option<Self> {
        let on = Msg::NoteOn {
            channel: 0,
            key: pitch,
            velocity: 100,
        };
        // Without the MIDI thread there is nothing to hear.
        shared.midi(play(track, on)).ok()?;
        Some(Self {
            shared: shared.clone(),
            track,
            pitch,
        })
    }
}

impl Drop for Audition {
    fn drop(&mut self) {
        let off = Msg::NoteOff {
            channel: 0,
            key: self.pitch,
            velocity: 0,
        };
        if let Err(why) = self.shared.midi(play(self.track, off)) {
            log::warn!("Could not end the auditioned note: {why}");
        }
    }
}

fn play(track: TrackId, msg: Msg) -> MidiRequest {
    MidiRequest::Send {
        to: Endpoint::Track { track },
        msgs: vec![msg],
    }
}

impl Keyboard {
    pub fn release(&mut self) {
        self.audition = None;
    }

    /// The pitch rows of `area` after this frame's drag, arrow keys and scroll actions on
    /// `piano`. A press sounds its key until release or a drag.
    pub fn rows<'a>(
        &mut self,
        ui: &Ui,
        ctx: &ClipView<'_>,
        piano: &Response,
        view: &mut Viewport,
        area: Rect,
        folded: Option<&'a [u8]>,
    ) -> Rows<'a> {
        let rows = Rows::for_pitches(area, view.low, tokens::SPACE_MD, folded);
        if let Some(p) = primary_press(piano) {
            self.audition = Audition::start(ctx.handle.shared(), ctx.track.id, rows.pitch(p));
        }
        let mut moved = piano.drag_delta().y / rows.row_height();
        if moved != 0.0 || !piano.is_pointer_button_down_on() {
            self.audition = None;
        }
        let focused = piano.has_focus();
        if focused {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    piano.id,
                    egui::EventFilter {
                        vertical_arrows: true,
                        ..Default::default()
                    },
                )
            });
        }
        ui.input(|i| {
            let mut up = i.num_accesskit_action_requests(piano.id, Action::Increment);
            let mut down = i.num_accesskit_action_requests(piano.id, Action::Decrement);
            if focused {
                up += i.num_presses(Key::ArrowUp);
                down += i.num_presses(Key::ArrowDown);
            }
            moved += up as f32 - down as f32;
        });
        view.scroll_pitch(moved, folded);
        let rows = Rows::for_pitches(area, view.low, tokens::SPACE_MD, folded);
        view.low = rows.low;
        let top = rows.iter().last().map_or(rows.low, |(pitch, _)| pitch);
        control(piano.clone(), &ctx.id("roll.keyboard"), "Piano keyboard")
            .on_hover_text("Drag or scroll to reach other octaves. Press a key to hear it.")
            .widget_info(|| egui::WidgetInfo {
                current_text_value: Some(format!("{} to {}", note_name(rows.low), note_name(top))),
                ..egui::WidgetInfo::labeled(
                    egui::accesskit::Role::ScrollBar,
                    true,
                    "Piano keyboard",
                )
            });
        ui.ctx().accesskit_node_builder(piano.id, |node| {
            node.add_action(Action::Increment);
            node.add_action(Action::Decrement);
        });
        rows
    }
}

/// A piano beside the rows. A black key covers the left of its row and the white keys
/// on either side meet behind it; C and the key's root are named.
pub(super) fn paint(ui: &Ui, ctx: &ClipView<'_>, rows: &Rows, keys: Rect) {
    let painter = ui.painter_at(keys);
    let edge = Stroke::new(tokens::HAIRLINE, tokens::LINE_STRONG);
    let fill = |pitch| scale::key_color(ctx.key, ctx.color, pitch);
    let mut below = None;
    for (pitch, row) in rows.iter() {
        let key = Rect::from_x_y_ranges(keys.x_range(), row.y_range());
        described(
            ui,
            ("pitch", pitch),
            format_args!("clip.{}.roll.pitch.{pitch}", ctx.clip.id.0),
            || scale::row_name(ctx.key, pitch),
            key,
            |node| node.set_role(egui::accesskit::Role::Label),
        );
        let root = ctx.key.is_some_and(|k| pitch % 12 == k.root);
        if black(pitch) && !root {
            let (upper, lower) = key.split_top_bottom_at_y(key.center().y);
            painter.rect_filled(upper, egui::CornerRadius::ZERO, fill(pitch + 1));
            painter.rect_filled(lower, egui::CornerRadius::ZERO, fill(pitch - 1));
            painter.hline(key.x_range(), key.center().y, edge);
            let body = key.with_max_x(key.left() + key.width() * tokens::BLACK_KEY_SHARE);
            painter.rect_filled(body, tokens::RADIUS_MARKER, fill(pitch));
        } else {
            painter.rect_filled(key, egui::CornerRadius::ZERO, fill(pitch));
            if below.is_some_and(|b| !black(b)) {
                painter.hline(key.x_range(), key.bottom(), edge);
            }
        }
        below = Some(pitch);
        if pitch % 12 == 0 || root {
            painter.text(
                pos2(key.right() - tokens::SPACE_XS, key.center().y),
                Align2::RIGHT_CENTER,
                note_name(pitch),
                FontId::monospace(tokens::CAPTION),
                tokens::GROUND,
            );
        }
    }
}

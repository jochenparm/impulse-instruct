//! The piano roll's keyboard names the pitch rows, scrolls them and sounds a pressed key.
use super::{
    ClipView, Viewport, control,
    roll::black,
    scale,
    time::{Rows, described},
    tokens,
};
use crate::{
    command::digest::note_name, conductor::Shared, midi::io::MidiRequest, model::routing::Msg,
};
use egui::{Align2, FontId, Key, Pos2, Rect, Response, Stroke, Ui, accesskit::Action, pos2};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard},
};

#[derive(Default)]
pub(super) struct Keyboard {
    audition: Option<Audition>,
    /// The keyboard was drawn since the last `finish`.
    drawn: bool,
    /// The track allocation the keyboard was last drawn for: a press is aimed at it.
    shown: Option<Arc<()>>,
    /// The keys as last drawn: a press plays the one it landed on, whatever the same
    /// frame scrolls before the press is handled.
    painted: Vec<(u8, Rect)>,
}

/// Audition messages in the order they were played, until the MIDI thread takes
/// them: a release waits here while its queue is full. The editors keep it from clip
/// to clip and the window flushes it every frame, so a release outlives its editor.
#[derive(Clone, Default)]
pub(super) struct Outbox(Arc<Mutex<VecDeque<MidiRequest>>>);

impl Outbox {
    fn lock(&self) -> MutexGuard<'_, VecDeque<MidiRequest>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn send(&self, shared: &Shared, request: MidiRequest) {
        self.lock().push_back(request);
        self.flush(shared);
    }

    /// Hand the MIDI thread what it takes now, in order, without waiting. True while
    /// something waits for a later frame.
    pub fn flush(&self, shared: &Shared) -> bool {
        let mut queue = self.lock();
        if shared.routing().client.is_none() {
            // Without the MIDI thread nothing sounds, so nothing needs to end.
            queue.clear();
        }
        while let Some(request) = queue.front() {
            if shared.midi(request.clone()).is_err() {
                break;
            }
            queue.pop_front();
        }
        !queue.is_empty()
    }
}

/// A key held on the keyboard, sounding through the instrument of the track it was
/// pressed on, in the project it was pressed in, until dropped.
struct Audition {
    outbox: Outbox,
    shared: Arc<Shared>,
    epoch: u64,
    track: Arc<()>,
    pitch: u8,
}

impl Audition {
    fn start(ctx: &ClipView<'_>, pitch: u8) -> Option<Self> {
        let shared = ctx.handle.shared();
        // Without the MIDI thread there is nothing to hear.
        shared.routing().client?;
        let audition = Self {
            outbox: ctx.auditions.clone(),
            shared: shared.clone(),
            epoch: ctx.epoch,
            track: ctx.track.allocation.clone(),
            pitch,
        };
        audition.play(Msg::NoteOn {
            channel: 0,
            key: pitch,
            velocity: 100,
        });
        Some(audition)
    }

    fn play(&self, msg: Msg) {
        let request = MidiRequest::Audition {
            epoch: self.epoch,
            track: self.track.clone(),
            msg,
        };
        self.outbox.send(&self.shared, request);
    }
}

impl Drop for Audition {
    fn drop(&mut self) {
        self.play(Msg::NoteOff {
            channel: 0,
            key: self.pitch,
            velocity: 0,
        });
    }
}

/// The keys painted on a row of the keyboard, the one on top last. A black key covers
/// the left of its row, and the white keys on either side show to its right, above
/// and below its middle. A root's row, and any row folded to a scale, is one key.
fn row_keys(pitch: u8, row: Rect, whole: bool) -> Vec<(u8, Rect)> {
    if whole || !black(pitch) {
        return vec![(pitch, row)];
    }
    let (upper, lower) = row.split_top_bottom_at_y(row.center().y);
    let body = row.with_max_x(row.left() + row.width() * tokens::BLACK_KEY_SHARE);
    vec![(pitch + 1, upper), (pitch - 1, lower), (pitch, body)]
}

/// The keys `pitch`'s row of the keyboard `keys` paints.
fn painted(rows: &Rows, key: Option<crate::model::Key>, keys: Rect, pitch: u8) -> Vec<(u8, Rect)> {
    let Some(row) = rows.rect(pitch) else {
        return Vec::new();
    };
    let whole = !rows.chromatic() || key.is_some_and(|k| pitch % 12 == k.root);
    row_keys(
        pitch,
        Rect::from_x_y_ranges(keys.x_range(), row.y_range()),
        whole,
    )
}

/// Every key the keyboard `keys` paints for `rows`, the one on top last in each row.
fn mapping(rows: &Rows, key: Option<crate::model::Key>, keys: Rect) -> Vec<(u8, Rect)> {
    rows.iter()
        .flat_map(|(pitch, _)| painted(rows, key, keys, pitch))
        .collect()
}

/// The key painted at `at`: the topmost under it.
fn key_under(mapping: &[(u8, Rect)], at: Pos2) -> Option<u8> {
    mapping
        .iter()
        .rev()
        .find(|(_, shape)| shape.contains(at))
        .map(|&(pitch, _)| pitch)
}

impl Keyboard {
    pub fn release(&mut self) {
        self.audition = None;
    }

    /// End an audition whose keyboard was not drawn since the last call: Detail is
    /// hidden, or another selection, view, editor or project shows.
    pub fn finish(&mut self) {
        if !std::mem::take(&mut self.drawn) {
            self.release();
            self.shown = None;
            self.painted.clear();
        }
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
        self.drawn = true;
        let rows = Rows::for_pitches(area, view.low, tokens::SPACE_MD, folded);
        // A drag belongs to the key held as the frame began, and ends it.
        let mut moved = piano.drag_delta().y / rows.row_height();
        if moved != 0.0 {
            self.audition = None;
        }
        // Then this frame's releases and presses in order: each ends the held key, and
        // a press on the keys starts the next, which a later release alone ends.
        let buttons: Vec<_> = ui.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        ..
                    } => Some((*pos, *pressed)),
                    _ => None,
                })
                .collect()
        });
        // A press was aimed at the keys drawn last: not at a track that took their place.
        let aimed = self
            .shown
            .replace(ctx.track.allocation.clone())
            .is_some_and(|shown| Arc::ptr_eq(&shown, &ctx.track.allocation));
        for (at, pressed) in buttons {
            self.audition = None;
            if pressed
                && aimed
                && ui.ctx().layer_id_at(at) == Some(piano.layer_id)
                && let Some(pitch) = key_under(&self.painted, at)
            {
                self.audition = Audition::start(ctx, pitch);
            }
        }
        if !ui.input(|i| i.pointer.primary_down()) {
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
        self.painted = mapping(&rows, ctx.key, piano.rect);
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
        let parts = painted(rows, ctx.key, keys, pitch);
        for &(part, shape) in &parts {
            painter.rect_filled(shape, egui::CornerRadius::ZERO, fill(part));
        }
        if let [_, _, (_, body)] = parts[..] {
            // The two white keys meet behind the black one.
            painter.hline(body.right()..=key.right(), key.center().y, edge);
        } else if below.is_some_and(|b| !black(b)) {
            painter.hline(key.x_range(), key.bottom(), edge);
        }
        below = Some(pitch);
        if pitch % 12 == 0 || ctx.key.is_some_and(|k| pitch % 12 == k.root) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::Key,
        music::{Scale, scale_notes},
    };

    #[test]
    fn a_press_plays_the_key_painted_under_it() {
        // Twelve rows of twelve points from C3: A#3 is the third row from the top.
        let keys = Rect::from_min_max(pos2(0.0, 0.0), pos2(60.0, 144.0));
        let rows = Rows::sized(keys, 48, 12.0);
        let row = rows.rect(58).unwrap();
        let (upper, lower) = (row.top() + 1.0, row.bottom() - 1.0);
        let shoulder = keys.width() * tokens::BLACK_KEY_SHARE + 1.0;
        let key_at = |rows: &Rows, key, at| key_under(&mapping(rows, key, keys), at).unwrap();
        let at = |key, x, y| key_at(&rows, key, pos2(x, y));
        assert_eq!(at(None, 1.0, upper), 58);
        assert_eq!(at(None, shoulder, upper), 59, "B3 shows above A#3's middle");
        assert_eq!(at(None, shoulder, lower), 57, "A3 shows below it");
        let a_sharp = Some(Key {
            root: 10,
            scale: Scale::Major,
        });
        assert_eq!(
            at(a_sharp, shoulder, upper),
            58,
            "the root's row is its key"
        );

        // Across MIDI, a white key's shoulder above a black row plays that white key.
        for low in [0, 40, 116] {
            let rows = Rows::sized(keys, low, 12.0);
            for (pitch, row) in rows.iter() {
                let expected = if black(pitch) { pitch + 1 } else { pitch };
                let point = pos2(keys.right() - 1.0, row.top() + 1.0);
                assert_eq!(key_at(&rows, None, point), expected, "{pitch}");
                assert_eq!(key_at(&rows, None, pos2(1.0, row.center().y)), pitch);
            }
        }

        // Folded to E major, every row is its own key, black or white.
        let e_major = scale_notes(4, Scale::Major);
        let rows = Rows::for_pitches(keys, 60, 12.0, Some(&e_major));
        for (pitch, row) in rows.iter() {
            let point = pos2(keys.right() - 1.0, row.top() + 1.0);
            assert_eq!(key_at(&rows, None, point), pitch);
        }
    }
}

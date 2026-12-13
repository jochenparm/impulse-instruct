//! The clip's name and length in the editor's header.
use super::{ClipView, control, tokens};
use crate::{
    command::{At, Author, Command, MAX_CLIP_TICKS, Transaction},
    model::{Clip, Project, SIXTEENTH},
};
use egui::{DragValue, Id, Key, TextEdit, Ui};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Header {
    // Key both the widget and its draft by the field it started on. A repaint
    // after a rename cancels just the name edit, leaving a length drag alone.
    name: Option<(Id, String)>,
    length: Option<(Id, f64)>,
}

/// Another edit can land between the last paint and the conductor reading the command.
fn submit(
    ctx: &ClipView<'_>,
    label: &str,
    cmd: Command,
    unchanged: impl Fn(&Project, &Clip) -> bool + Send + 'static,
) {
    let id = ctx.clip.id;
    let allocation = ctx.clip.allocation.clone();
    ctx.handle.submit_checked(
        ctx.epoch,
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
    );
}

/// A length in bars as clip ticks, on the sixteenth grid and at least one sixteenth.
fn ticks(bars: f64, bar: u32) -> u32 {
    let sixteenths = (bars * f64::from(bar) / f64::from(SIXTEENTH)).round();
    sixteenths.clamp(1.0, f64::from(MAX_CLIP_TICKS / SIXTEENTH)) as u32 * SIXTEENTH
}

impl Header {
    /// The name as a field; Enter or leaving it renames the clip, Escape keeps the name.
    pub fn name(&mut self, ui: &mut Ui, ctx: &ClipView<'_>) {
        let clip = ctx.clip;
        let id = ui.make_persistent_id(("name", &clip.name));
        let mut name = self
            .name
            .take()
            .filter(|(key, _)| *key == id)
            .map_or_else(|| clip.name.clone(), |(_, draft)| draft);
        let field = control(
            ui.add(
                TextEdit::singleline(&mut name)
                    .id(id)
                    .desired_width(tokens::CLIP_WIDTH)
                    .align(egui::Align2::LEFT_CENTER),
            ),
            &ctx.id("name"),
            "Clip name",
        );
        if name == clip.name {
            return;
        }
        if field.lost_focus() {
            let typed = name.trim();
            if !ui.input(|i| i.key_pressed(Key::Escape)) && !typed.is_empty() && typed != clip.name
            {
                let original = clip.name.clone();
                submit(
                    ctx,
                    "Rename clip",
                    Command::RenameClip {
                        clip: clip.id,
                        name: typed.into(),
                    },
                    move |_, live| live.name == original,
                );
            }
        } else if field.has_focus() {
            self.name = Some((id, name));
        }
    }

    /// The loop length in bars; a drag is sent once, when it ends.
    pub fn length(&mut self, ui: &mut Ui, ctx: &ClipView<'_>) {
        let clip = ctx.clip;
        let id = ui.make_persistent_id(("length", clip.len, ctx.bar));
        let bar = f64::from(ctx.bar);
        // DragValue selects the displayed text on click and parses it on blur.
        // Give it the same compact value in both modes; the clip keeps its exact ticks
        // until the user actually changes that value.
        self.length = self.length.filter(|(key, _)| *key == id);
        let mut bars = self
            .length
            .map(|(_, draft)| draft)
            .unwrap_or_else(|| egui::emath::round_to_decimals(f64::from(clip.len) / bar, 2));
        let range =
            bars.min(f64::from(SIXTEENTH) / bar)..=bars.max(f64::from(MAX_CLIP_TICKS) / bar);
        let unit = if bars == 1.0 { " bar" } else { " bars" };
        let input = DragValue::new(&mut bars)
            .range(range)
            .speed(0.05)
            .custom_formatter(|v, _| egui::emath::format_with_decimals_in_range(v, 0..=2))
            .prefix("Length ")
            .suffix(unit)
            .update_while_editing(false);
        let length = control(
            ui.push_id(id, |ui| ui.add(input)).inner,
            &ctx.id("length"),
            "Clip length",
        );
        if length.changed() {
            self.length = Some((id, bars));
        }
        if !length.dragged()
            && let Some((_, bars)) = self.length.take()
        {
            let len = ticks(bars, ctx.bar);
            if len != clip.len {
                let original = clip.len;
                let bar = ctx.bar;
                submit(
                    ctx,
                    "Set clip length",
                    Command::SetClipLength { clip: clip.id, len },
                    move |p, live| live.len == original && p.tempo.bar_ticks() == bar,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_land_on_sixteenths_within_the_clip_limit() {
        assert_eq!(ticks(1.5, 3840), 5760);
        assert_eq!(ticks(0.01, 3840), SIXTEENTH);
        assert_eq!(ticks(1.03, 3840), 3840);
        assert_eq!(ticks(1e9, 3840), MAX_CLIP_TICKS);
    }
}

//! The clip's name and length in the editor's header.
use super::{ClipMeter, ClipView, control, tokens};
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

/// Whole bars end on the song's bar line, including for trimmed placements.
fn length_ticks(meter: ClipMeter<'_>, bars: f64) -> u32 {
    let ticks = meter.tick_at_bars(bars);
    if bars.fract() == 0.0 {
        return (ticks as u32).clamp(1, MAX_CLIP_TICKS);
    }
    // A trim can put bar lines between the clip's sixteenths. Snapping a fraction
    // must not take it past either of its neighbouring whole-bar lengths.
    let bar = bars as u64;
    let step = f64::from(SIXTEENTH);
    let snapped = (ticks / step).round().max(1.0) * step;
    (snapped as u64)
        .clamp(meter.tick_of_bar(bar), meter.tick_of_bar(bar + 1))
        .clamp(1, u64::from(MAX_CLIP_TICKS)) as u32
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
        let id = ui.make_persistent_id(("length", clip.len, ctx.meter));
        let bars_at = |tick| ctx.meter.bars_at_tick(f64::from(tick));
        // DragValue selects the displayed text on click and parses it on blur.
        // Give it the same compact value in both modes; the clip keeps its exact ticks
        // until the user actually changes that value.
        self.length = self.length.filter(|(key, _)| *key == id);
        let mut bars = self
            .length
            .map(|(_, draft)| draft)
            .unwrap_or_else(|| egui::emath::round_to_decimals(bars_at(clip.len), 2));
        let range = bars.min(bars_at(SIXTEENTH)).min(1.0)..=bars.max(bars_at(MAX_CLIP_TICKS));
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
            let len = length_ticks(ctx.meter, bars);
            if len != clip.len {
                let original = clip.len;
                let signature = (ctx.project.tempo.num, ctx.project.tempo.den);
                let changes = ctx.project.meter_changes.clone();
                submit(
                    ctx,
                    "Set clip length",
                    Command::SetClipLength { clip: clip.id, len },
                    move |p, live| {
                        live.len == original
                            && (p.tempo.num, p.tempo.den) == signature
                            && p.meter_changes == changes
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn length_uses_the_changed_meter_and_keeps_trimmed_bar_ends_exact() {
        let meter = super::super::tests::changing_meter(0);
        assert_eq!(length_ticks(meter, 2.0), 5280);
        assert_eq!(length_ticks(meter, 1.5), 4560);
        assert_eq!(length_ticks(meter, 0.01), SIXTEENTH);
        assert_eq!(length_ticks(meter, 1.03), 3840);
        assert_eq!(length_ticks(meter, 1e9), MAX_CLIP_TICKS);
        let trimmed = super::super::tests::changing_meter(3830);
        assert_eq!(length_ticks(trimmed, 1.0), 10);
        assert_eq!(length_ticks(trimmed, 2.0), 1450);
    }

    #[test]
    fn increasing_the_length_in_bars_never_shortens_a_trimmed_clip() {
        for origin in [0, 3700, 3830, 3890] {
            let meter = super::super::tests::changing_meter(origin);
            let mut previous = 0;
            for step in 1..=400 {
                let bars = f64::from(step) / 100.0;
                let ticks = length_ticks(meter, bars);
                assert!(
                    ticks >= previous,
                    "origin {origin}, {bars} bars: {previous} to {ticks}"
                );
                previous = ticks;
            }
        }
    }
}

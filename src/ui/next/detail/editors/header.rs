//! The clip's name and length in the editor's header.
use super::{ClipView, control, tokens};
use crate::{
    command::{Command, MAX_CLIP_TICKS},
    model::SIXTEENTH,
};
use egui::{DragValue, Key, TextEdit, Ui};

#[derive(Default)]
pub(super) struct Header {
    /// The name being typed, while its field has focus.
    name: Option<String>,
    /// A length in bars being dragged; it is sent when the drag ends.
    length: Option<f64>,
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
        let name = self.name.get_or_insert_with(|| clip.name.clone());
        let field = control(
            ui.add(
                TextEdit::singleline(name)
                    .desired_width(tokens::CLIP_WIDTH)
                    .align(egui::Align2::LEFT_CENTER),
            ),
            &ctx.id("name"),
            "Clip name",
        );
        if field.lost_focus() {
            let typed = self.name.take().unwrap_or_default();
            let typed = typed.trim();
            if !ui.input(|i| i.key_pressed(Key::Escape)) && !typed.is_empty() && typed != clip.name
            {
                ctx.handle.user(
                    "Rename clip",
                    Command::RenameClip {
                        clip: clip.id,
                        name: typed.into(),
                    },
                );
            }
        } else if !field.has_focus() {
            self.name = None;
        }
    }

    /// The loop length in bars; a drag is sent once, when it ends.
    pub fn length(&mut self, ui: &mut Ui, ctx: &ClipView<'_>) {
        let clip = ctx.clip;
        let bar = f64::from(ctx.bar);
        let mut bars = self.length.unwrap_or(f64::from(clip.len) / bar);
        let unit = if bars == 1.0 { " bar" } else { " bars" };
        let length = control(
            ui.add(
                DragValue::new(&mut bars)
                    .range(f64::from(SIXTEENTH) / bar..=f64::from(MAX_CLIP_TICKS) / bar)
                    .speed(0.05)
                    .custom_formatter(|v, _| egui::emath::format_with_decimals_in_range(v, 0..=2))
                    .prefix("Length ")
                    .suffix(unit)
                    .update_while_editing(false),
            ),
            &ctx.id("length"),
            "Clip length",
        );
        if length.changed() {
            self.length = Some(bars);
        }
        if !length.dragged()
            && let Some(bars) = self.length.take()
        {
            let len = ticks(bars, ctx.bar);
            if len != clip.len {
                ctx.handle.user(
                    "Set clip length",
                    Command::SetClipLength { clip: clip.id, len },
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

//! Material Symbols Rounded used by the window.

use egui::{Context, RichText};
use egui_material_icons::icons::{ICON_LOCK, ICON_PLAY_ARROW, ICON_PREVIEW, ICON_STOP};

use crate::ui::next::tokens::ICON_SIZE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Play,
    Stop,
    Lock,
    Preview,
}

impl Icon {
    pub fn text(self) -> RichText {
        let glyph = match self {
            Self::Play => ICON_PLAY_ARROW,
            Self::Stop => ICON_STOP,
            Self::Lock => ICON_LOCK,
            Self::Preview => ICON_PREVIEW,
        };
        glyph.rich_text().size(ICON_SIZE)
    }
}

pub(super) fn install(ctx: &Context) {
    egui_material_icons::initialize(ctx);
}

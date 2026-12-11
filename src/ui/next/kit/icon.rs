//! Material Symbols Rounded used by the window.

use egui::{Context, RichText};
use egui_material_icons::icons::{
    ICON_CHEVRON_RIGHT, ICON_DESCRIPTION, ICON_EXPAND_MORE, ICON_FOLDER_OPEN, ICON_GRAPHIC_EQ,
    ICON_HEADPHONES, ICON_HISTORY, ICON_LIBRARY_MUSIC, ICON_LOCK, ICON_OPEN_IN_NEW, ICON_PIANO,
    ICON_PLAY_ARROW, ICON_POWER_SETTINGS_NEW, ICON_PREVIEW, ICON_QUEUE_MUSIC,
    ICON_RADIO_BUTTON_CHECKED, ICON_REDO, ICON_SEARCH, ICON_STOP, ICON_TUNE, ICON_UNDO,
    ICON_VOLUME_OFF,
};

use crate::ui::next::tokens::ICON_SIZE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Play,
    Stop,
    Mute,
    Solo,
    Arm,
    Power,
    OpenEditor,
    Lock,
    Preview,
    Search,
    Instrument,
    Effect,
    Sound,
    Preset,
    Style,
    Project,
    Folder,
    Expand,
    Collapse,
    Undo,
    Redo,
    History,
}

impl Icon {
    pub fn text(self) -> RichText {
        let glyph = match self {
            Self::Play => ICON_PLAY_ARROW,
            Self::Stop => ICON_STOP,
            Self::Mute => ICON_VOLUME_OFF,
            Self::Solo => ICON_HEADPHONES,
            Self::Arm => ICON_RADIO_BUTTON_CHECKED,
            Self::Power => ICON_POWER_SETTINGS_NEW,
            Self::OpenEditor => ICON_OPEN_IN_NEW,
            Self::Lock => ICON_LOCK,
            Self::Preview => ICON_PREVIEW,
            Self::Search => ICON_SEARCH,
            Self::Instrument => ICON_PIANO,
            Self::Effect => ICON_TUNE,
            Self::Sound => ICON_GRAPHIC_EQ,
            Self::Preset => ICON_LIBRARY_MUSIC,
            Self::Style => ICON_QUEUE_MUSIC,
            Self::Project => ICON_DESCRIPTION,
            Self::Folder => ICON_FOLDER_OPEN,
            Self::Expand => ICON_CHEVRON_RIGHT,
            Self::Collapse => ICON_EXPAND_MORE,
            Self::Undo => ICON_UNDO,
            Self::Redo => ICON_REDO,
            Self::History => ICON_HISTORY,
        };
        glyph.rich_text().size(ICON_SIZE)
    }
}

pub(super) fn install(ctx: &Context) {
    egui_material_icons::initialize(ctx);
}

//! Material Symbols Rounded used by the window.

use egui::{Context, RichText};
use egui_material_icons::icons::{
    ICON_BOTTOM_PANEL_OPEN, ICON_CALL_SPLIT, ICON_CHAT, ICON_CHECK, ICON_CHEVRON_RIGHT,
    ICON_DESCRIPTION, ICON_DRAG_INDICATOR, ICON_EXPAND_MORE, ICON_FLAG, ICON_FOLDER_OPEN,
    ICON_FULLSCREEN, ICON_FULLSCREEN_EXIT, ICON_GRAPHIC_EQ, ICON_HEADPHONES, ICON_HISTORY,
    ICON_LEFT_PANEL_OPEN, ICON_LIBRARY_MUSIC, ICON_LOCK, ICON_MIC, ICON_MORE_HORIZ,
    ICON_MUSIC_NOTE, ICON_NOTES, ICON_OPEN_IN_NEW, ICON_PERSON_REMOVE, ICON_PIANO, ICON_PLAY_ARROW,
    ICON_POWER_SETTINGS_NEW, ICON_PREVIEW, ICON_PUSH_PIN, ICON_QUEUE_MUSIC,
    ICON_RADIO_BUTTON_CHECKED, ICON_REDO, ICON_RIGHT_PANEL_OPEN, ICON_SCHEDULE, ICON_SEARCH,
    ICON_SETTINGS, ICON_START, ICON_STOP, ICON_STOP_CIRCLE, ICON_TUNE, ICON_UNDO, ICON_VOLUME_OFF,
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
    Grip,
    OpenEditor,
    More,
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
    Branch,
    Checkpoint,
    Chat,
    Mic,
    Logo,
    Log,
    Cancel,
    Settings,
    Dismiss,
    BrowserPanel,
    DetailPanel,
    BandPanel,
    Extend,
    Hold,
    FullScreen,
    Restore,
    Ready,
    Waiting,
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
            Self::Grip => ICON_DRAG_INDICATOR,
            Self::OpenEditor => ICON_OPEN_IN_NEW,
            Self::More => ICON_MORE_HORIZ,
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
            Self::Branch => ICON_CALL_SPLIT,
            Self::Checkpoint => ICON_FLAG,
            Self::Chat => ICON_CHAT,
            Self::Mic => ICON_MIC,
            Self::Logo => ICON_MUSIC_NOTE,
            Self::Log => ICON_NOTES,
            Self::Cancel => ICON_STOP_CIRCLE,
            Self::Settings => ICON_SETTINGS,
            Self::Dismiss => ICON_PERSON_REMOVE,
            Self::BrowserPanel => ICON_LEFT_PANEL_OPEN,
            Self::DetailPanel => ICON_BOTTOM_PANEL_OPEN,
            Self::BandPanel => ICON_RIGHT_PANEL_OPEN,
            Self::Extend => ICON_START,
            Self::Hold => ICON_PUSH_PIN,
            Self::FullScreen => ICON_FULLSCREEN,
            Self::Restore => ICON_FULLSCREEN_EXIT,
            Self::Ready => ICON_CHECK,
            Self::Waiting => ICON_SCHEDULE,
        };
        glyph.rich_text().size(ICON_SIZE)
    }
}

pub(super) fn install(ctx: &Context) {
    egui_material_icons::initialize(ctx);
}

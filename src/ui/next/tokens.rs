//! Soft machine. Dimensions are egui points; colours are sRGB.
//! The palette index is what a project stores, so keep its order stable.

use std::ops::RangeInclusive;

use egui::{Color32, Shadow};

pub const GROUND: Color32 = Color32::from_rgb(0x16, 0x14, 0x12);
pub const PANEL: Color32 = Color32::from_rgb(0x21, 0x1e, 0x1b);
pub const RAISED: Color32 = Color32::from_rgb(0x2a, 0x27, 0x23);
pub const CONTROL: Color32 = Color32::from_rgb(0x35, 0x31, 0x2c);
pub const TEXT: Color32 = Color32::from_rgb(0xf3, 0xee, 0xe7);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(0xb5, 0xac, 0x9f);
pub const LINE: Color32 = Color32::from_rgb(0x3a, 0x35, 0x30);
pub const LINE_STRONG: Color32 = Color32::from_rgb(0x4a, 0x44, 0x3d);

pub const AGENT: Color32 = Color32::from_rgb(0xad, 0x66, 0xef);
pub const AGENT_TEXT: Color32 = Color32::from_rgb(0xd7, 0xa8, 0xff);
pub const METER_SAFE: Color32 = Color32::from_rgb(0x7b, 0xc7, 0x7e);
pub const METER_HOT: Color32 = Color32::from_rgb(0xe6, 0xc1, 0x5a);
pub const METER_CLIP: Color32 = Color32::from_rgb(0xe2, 0x67, 0x5a);
pub const HEAT: Color32 = Color32::from_rgb(0xf0, 0x8a, 0x4b);

pub const TRACKS: [(&str, Color32); 12] = [
    ("Terracotta", Color32::from_rgb(0xd9, 0x78, 0x5b)),
    ("Apricot", Color32::from_rgb(0xe5, 0xa0, 0x6e)),
    ("Ochre", Color32::from_rgb(0xd6, 0xb2, 0x5c)),
    ("Olive", Color32::from_rgb(0xb3, 0xae, 0x55)),
    ("Sage", Color32::from_rgb(0x98, 0xb2, 0x7e)),
    ("Moss", Color32::from_rgb(0x7d, 0xa8, 0x60)),
    ("Jade", Color32::from_rgb(0x48, 0xa9, 0x8c)),
    ("Petrol", Color32::from_rgb(0x3e, 0x9d, 0xb4)),
    ("Mist", Color32::from_rgb(0x8d, 0xbb, 0xd0)),
    ("Clay", Color32::from_rgb(0xb9, 0x8a, 0x74)),
    ("Rosewood", Color32::from_rgb(0xd9, 0x8c, 0x8a)),
    ("Oat", Color32::from_rgb(0xcd, 0xb8, 0x9c)),
];
/// Kick, Hats, Bass, Chords, Lead and Voice in the reference project.
pub const DEMO_TRACKS: [usize; 6] = [0, 2, 7, 6, 8, 10];

// DM Sans for words; DM Mono for measured values. Both share the small sizes.
pub const CAPTION: f32 = 12.0;
pub const BODY: f32 = 14.0;
pub const HEADING: f32 = 24.0;
pub const DISPLAY: f32 = 80.0;
pub const NUMERAL_DISPLAY: f32 = 104.0;
pub const WEIGHT_SEMIBOLD: f32 = 600.0;
pub const WEIGHT_BOLD: f32 = 700.0;

pub const SPACE_XS: f32 = 4.0;
pub const SPACE_SM: f32 = 8.0;
pub const SPACE_MD: f32 = 12.0;
pub const SPACE_LG: f32 = 16.0;
pub const SPACE_XL: f32 = 24.0;
pub const SPACE_XXL: f32 = 32.0;
pub const SPACE_XXXL: f32 = 40.0;

pub const PANEL_GAP: f32 = 10.0;
pub const PANEL_MARGIN: i8 = 5;
pub const RADIUS_PANEL: u8 = 16;
pub const RADIUS_INNER: u8 = 10;
pub const FADER_CAP_WIDTH: f32 = 34.0;
pub const FADER_CAP_RADIUS: u8 = 6;
pub const FADER_CAP_TOP: Color32 = Color32::from_rgb(0x4d, 0x48, 0x42);
pub const FADER_CAP_BOTTOM: Color32 = Color32::from_rgb(0x2e, 0x2a, 0x26);
pub const PANEL_INSET: f32 = 10.0;
/// The top bar's two rows; its panel adds its frame's margins.
pub const TOP_HEIGHT: f32 = TOP_ROW_HEIGHT + BUTTON_HEIGHT;
pub const TOP_ROW_HEIGHT: f32 = 58.0;
pub const BROWSER_WIDTH: f32 = 340.0;
pub const LIBRARY_ROW_HEIGHT: f32 = 48.0;
pub const LIBRARY_MENU_WIDTH: f32 = 80.0;
pub const LIBRARY_SEARCH_HEIGHT: f32 = 26.0;
pub const BAND_WIDTH: f32 = 340.0;
pub const DETAIL_HEIGHT: f32 = 280.0;
pub const BROWSER_LIMITS: RangeInclusive<f32> = 216.0..=560.0;
pub const BAND_LIMITS: RangeInclusive<f32> = 256.0..=560.0;
pub const DETAIL_LIMITS: RangeInclusive<f32> = 100.0..=840.0;
pub const SCENE_LABEL_WIDTH: f32 = 164.0;
pub const SCENE_TRACK_WIDTH: f32 = 176.0;
pub const TIMELINE_TOOLS_WIDTH: f32 = 234.0 + 3.0 * (BUTTON_HEIGHT + SPACE_SM);
pub const TIMELINE_TRACK_HEIGHT: f32 = 82.0;
pub const TIMELINE_LABEL_WIDTH: f32 = 208.0;
pub const VIEW_BAR_HEIGHT: f32 = 44.0;
pub const AUDIO_CARD_WIDTH: f32 = 530.0;
pub const BUFFER_SLIDER_WIDTH: f32 = 400.0;
pub const BUFFER_LABEL_WIDTH: f32 = 155.0;
pub const LOAD_PLOT_HEIGHT: f32 = 110.0;
pub const STUDIO_TABS_WIDTH: f32 = 468.0;
pub const MONITOR_SIDEBAR: f32 = 346.0;
pub const MONITOR_LOG_MIN: f32 = 504.0;
pub const MONITOR_ROW: f32 = 32.0;
pub const MONITOR_TIME: f32 = 108.0;
pub const MONITOR_CHANNEL: f32 = 48.0;
pub const MONITOR_PORT: f32 = 168.0;
pub const SHORTCUT_SHEET_WIDTH: f32 = 1000.0;
pub const SHORTCUT_COLUMN_WIDTH: f32 = 345.0;
pub const SHORTCUT_ROW_HEIGHT: f32 = 28.0;
pub const LAUNCH_WIDTH: f32 = 88.0;
pub const SHORTCUT_SCRIM: Color32 = Color32::from_black_alpha(170);
/// Move the recording group up a row before it can crowd out the meter.
pub const RECORD_INLINE_WIDTH: f32 = 960.0;

pub const ASK_WIDTH: f32 = 540.0;
/// The ask line's least width: hold-to-talk, a cancel and a field to type in.
pub const ASK_MIN_WIDTH: f32 = 300.0;
pub const ASK_HEIGHT: f32 = BUTTON_HEIGHT + PANEL_GAP;
/// The project card keeps its width, so the transport beside it never moves.
pub const PROJECT_CARD_WIDTH: f32 = 200.0;
/// The project card's mark in the top bar.
pub const LOGO_SIZE: f32 = 30.0;
/// A stat tile: a caption above a value.
pub const STAT_HEIGHT: f32 = BUTTON_HEIGHT + SPACE_SM;
pub const HISTORY_CHIP_HEIGHT: f32 = 26.0;
pub const HISTORY_DOT_SIZE: f32 = 6.0;
pub const LOAD_BAR_WIDTH: f32 = 64.0;
pub const LOAD_BAR_HEIGHT: f32 = 6.0;
/// Lines of the console log its popup shows before it scrolls.
pub const LOG_HEIGHT: f32 = 420.0;
pub const LOG_WIDTH: f32 = 640.0;

/// The reference system board has 46-point colour samples and a more compact track strip.
pub const SWATCH_HEIGHT: f32 = 46.0;
pub const TRACK_SWATCH_HEIGHT: f32 = 40.0;

pub const ROW_HEIGHT: f32 = 34.0;
pub const BUTTON_HEIGHT: f32 = 34.0;
pub const ICON_SIZE: f32 = 18.0;
pub const KNOB_SIZE: f32 = 44.0;
pub const DEVICE_CARD_WIDTH: f32 = 300.0;
pub const DEVICE_ADD_WIDTH: f32 = 112.0;
/// Two rows of controls, the header and the plugin's status.
pub const DEVICE_CARD_HEIGHT: f32 = 272.0;
pub const PARAM_ROW_HEIGHT: f32 = 76.0;
pub const CLIP_HEIGHT: f32 = 56.0;
/// Sample width on the sheet; scene cells fill the width of their track column.
pub const CLIP_WIDTH: f32 = 150.0;
pub const METER_LENGTH: f32 = 120.0;
pub const METER_THICKNESS: f32 = 8.0;
pub const FADER_CAP_HEIGHT: f32 = 24.0;
pub const FADER_RAIL_WIDTH: f32 = 6.0;
pub const PAN_THUMB_SIZE: f32 = 14.0;
pub const TOGGLE_WIDTH: f32 = 36.0;
pub const TOGGLE_HEIGHT: f32 = 20.0;
pub const TOGGLE_THUMB_SIZE: f32 = 16.0;
/// The piano roll's keyboard; a black key covers this share of it.
pub const KEYBOARD_WIDTH: f32 = 64.0;
pub const BLACK_KEY_SHARE: f32 = 0.6;

// The Stage expands its hero and cards on a performance display.
pub const STAGE_HERO_MIN: f32 = 760.0;
pub const STAGE_BODY: f32 = 18.0;
pub const STAGE_COMPACT_DISPLAY: f32 = 40.0;
pub const STAGE_COMPACT_NUMERAL: f32 = 48.0;
pub const STAGE_CARD_MIN: f32 = 248.0;
pub const STAGE_CARD_SHORT: f32 = 312.0;
pub const STAGE_CARD_TALL: f32 = 560.0;
pub const STAGE_CLOCK_MIN: f32 = 206.0;
pub const STAGE_ACTION: f32 = 56.0;
pub const STAGE_ACTION_ROW: f32 = STAGE_ACTION + SPACE_XL;
pub const STAGE_ACTION_WIDTH: f32 = 104.0;
pub const STAGE_HEAT_LENGTH: f32 = 420.0;
pub const STAGE_HEAT_MIN: f32 = 120.0;
pub const STAGE_WARMTH: f32 = 0.30;
pub const STAGE_BREATH: f32 = 0.07;
pub const STAGE_CARD_TINT: f32 = 0.14;
pub const STAGE_WORK_STROKE: f32 = 2.5;

pub const HAIRLINE: f32 = 1.0;
pub const STROKE_WIDTH: f32 = 2.0;
pub const RADIUS_MARKER: u8 = 2;
pub const RADIUS_SMALL: u8 = 8;
pub const RADIUS_MEDIUM: u8 = 12;
pub const RADIUS_LARGE: u8 = 20;
/// egui clamps the corner radius to half of the shorter side when painting.
pub const RADIUS_PILL: u8 = u8::MAX;

pub const PANEL_SHADOW: Shadow = Shadow {
    offset: [0, 6],
    blur: 18,
    spread: 0,
    color: Color32::from_black_alpha(82),
};
pub const CONTROL_SHADOW: Shadow = Shadow {
    offset: [0, 2],
    blur: 4,
    spread: 0,
    color: Color32::from_black_alpha(89),
};
pub const PANEL_HIGHLIGHT: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 10);
pub const CONTROL_HIGHLIGHT: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 18);
/// The shaded upper edge inside a recessed field or tile.
pub const WELL_EDGE: Color32 = Color32::from_black_alpha(115);
pub const CLEAR: Color32 = Color32::TRANSPARENT;

pub const TRANSITION_SECONDS: f32 = 0.12;
pub const PULSE_SECONDS: f32 = 1.60;
pub const PULSE_MIN_OPACITY: f32 = 0.35;

#[cfg(test)]
mod tests {
    use super::*;

    fn linear_rgb(color: Color32) -> [f64; 3] {
        [color.r(), color.g(), color.b()].map(|channel| {
            let c = f64::from(channel) / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        })
    }

    fn oklab(color: Color32) -> [f64; 3] {
        let [r, g, b] = linear_rgb(color);
        let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
        let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
        let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
        [
            0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
            1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
            0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
        ]
    }

    fn distance(a: Color32, b: Color32) -> f64 {
        oklab(a)
            .into_iter()
            .zip(oklab(b))
            .map(|(x, y)| (x - y).powi(2))
            .sum::<f64>()
            .sqrt()
    }

    fn contrast(a: Color32, b: Color32) -> f64 {
        let luminance = |color| {
            let [r, g, b] = linear_rgb(color);
            0.2126 * r + 0.7152 * g + 0.0722 * b
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn agent_colour_stands_apart_from_every_track() {
        for (name, color) in TRACKS {
            let separation = distance(AGENT, color);
            assert!(
                separation >= 0.20,
                "{name} is only {separation:.3} from the agent colour"
            );
        }
    }

    #[test]
    fn kick_and_lead_are_distinguishable_in_the_reference_project() {
        let [kick, _, _, _, lead, _] = DEMO_TRACKS;
        assert!(distance(TRACKS[kick].1, TRACKS[lead].1) >= 0.20);
    }

    #[test]
    fn text_on_surfaces_and_track_strips_stays_legible() {
        for text in [TEXT, TEXT_MUTED, AGENT_TEXT] {
            for surface in [GROUND, PANEL, RAISED, CONTROL] {
                assert!(contrast(text, surface) >= 4.5, "{text:?} on {surface:?}");
            }
        }
        for (name, colour) in TRACKS {
            assert!(contrast(GROUND, colour) >= 4.5, "track label on {name}");
        }
    }
}

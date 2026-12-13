//! Preferences shared by the new window's views and the items they can drag.

use std::{fs, io, ops::RangeInclusive, path::Path};

use serde::{Deserialize, Serialize};

use crate::model::{ClipId, SceneId, TrackId};

use super::tokens;
pub use super::tokens::{
    BAND_LIMITS as BAND_WIDTH, BROWSER_LIMITS as BROWSER_WIDTH, DETAIL_LIMITS as DETAIL_HEIGHT,
};
pub const ZOOM: RangeInclusive<f32> = 0.125..=16.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum View {
    #[default]
    Scenes,
    Timeline,
    Stage,
    Studio,
}

impl View {
    pub fn supports_detail(self) -> bool {
        matches!(self, Self::Scenes | Self::Timeline)
    }
}

/// A browser plugin carries the registry key accepted by instrument and insert
/// commands. Clips, scenes and tracks each have a project-wide id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DragPayload {
    Clip(ClipId),
    Scene(SceneId),
    Track(TrackId),
    Plugin(String),
}

/// Temporary rail choices on Stage don't change the editing layout.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct StagePanels {
    pub browser: bool,
    pub band: bool,
    pub focus: bool,
}

/// Dimensions are in egui points. A hidden panel keeps its expanded size.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct WindowState {
    pub view: View,
    #[serde(skip)]
    pub(super) stage: StagePanels,
    pub browser: bool,
    pub detail: bool,
    pub mixer: bool,
    pub mixer_devices: bool,
    pub band: bool,
    pub browser_width: f32,
    pub detail_height: Option<f32>,
    pub mixer_height: Option<f32>,
    pub band_width: f32,
    pub timeline_zoom: f32,
    pub roll_zoom: f32,
    /// The lowest pitch row the clip editors show.
    pub roll_low: u8,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            view: View::Scenes,
            stage: StagePanels::default(),
            browser: false,
            detail: false,
            mixer: false,
            mixer_devices: true,
            band: false,
            browser_width: tokens::BROWSER_WIDTH,
            detail_height: None,
            mixer_height: None,
            band_width: tokens::BAND_WIDTH,
            timeline_zoom: 1.0,
            roll_zoom: 1.0,
            roll_low: 48,
        }
    }
}

impl WindowState {
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("window.json");
        let read = fs::read(&path)
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).map_err(io::Error::from));
        match read {
            Ok(state) => state.bounded(),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(err) => {
                log::warn!("Cannot read {}: {err}", path.display());
                Self::default()
            }
        }
    }

    pub fn save(&self, data_dir: &Path) -> io::Result<()> {
        fs::create_dir_all(data_dir)?;
        let bytes = serde_json::to_vec_pretty(&self.bounded())?;
        crate::paths::write_file(&data_dir.join("window.json"), &bytes, true)
    }

    fn bounded(mut self) -> Self {
        fn bound(value: f32, range: RangeInclusive<f32>, default: f32) -> f32 {
            if value.is_finite() {
                value.clamp(*range.start(), *range.end())
            } else {
                default
            }
        }
        let defaults = Self::default();
        self.browser_width = bound(self.browser_width, BROWSER_WIDTH, defaults.browser_width);
        self.detail_height = self
            .detail_height
            .filter(|h| h.is_finite())
            .map(|h| h.clamp(*DETAIL_HEIGHT.start(), *DETAIL_HEIGHT.end()));
        self.mixer_height = self
            .mixer_height
            .filter(|h| h.is_finite())
            .map(|h| h.clamp(*DETAIL_HEIGHT.start(), *DETAIL_HEIGHT.end()));
        self.band_width = bound(self.band_width, BAND_WIDTH, defaults.band_width);
        self.timeline_zoom = bound(self.timeline_zoom, ZOOM, defaults.timeline_zoom);
        self.roll_zoom = bound(self.roll_zoom, ZOOM, defaults.roll_zoom);
        self.roll_low = self.roll_low.min(127);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_fields_take_defaults_and_newer_fields_are_ignored() {
        let state: WindowState =
            serde_json::from_str(r#"{"view":"stage","band":false,"future_field":true}"#).unwrap();
        assert_eq!(
            state,
            WindowState {
                view: View::Stage,
                band: false,
                ..WindowState::default()
            }
        );
    }

    #[test]
    fn unusable_panel_sizes_and_zoom_are_bounded_independently() {
        let defaults = WindowState::default();
        let state = WindowState {
            browser_width: f32::NAN,
            detail_height: Some(f32::MAX),
            band_width: -1.0,
            timeline_zoom: -10.0,
            roll_zoom: f32::INFINITY,
            roll_low: 200,
            ..defaults
        }
        .bounded();
        assert_eq!(state.roll_low, 127);
        assert_eq!(state.browser_width, defaults.browser_width);
        assert_eq!(state.detail_height, Some(*DETAIL_HEIGHT.end()));
        assert_eq!(state.band_width, *BAND_WIDTH.start());
        assert_eq!(state.timeline_zoom, *ZOOM.start());
        assert_eq!(state.roll_zoom, defaults.roll_zoom);
    }

    #[test]
    fn distinct_panel_sizes_and_zoom_survive_a_round_trip() {
        let expected = WindowState {
            view: View::Timeline,
            stage: StagePanels::default(),
            browser: false,
            detail: true,
            band: false,
            browser_width: 271.5,
            detail_height: Some(301.25),
            mixer_height: Some(247.0),
            mixer: false,
            mixer_devices: false,
            band_width: 279.0,
            timeline_zoom: 2.0,
            roll_zoom: 1.5,
            roll_low: 67,
        };
        let directory = std::env::temp_dir().join(format!(
            "km-window-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert_eq!(WindowState::load(&directory), WindowState::default());
        let mut live = expected;
        live.stage = StagePanels {
            browser: true,
            band: true,
            focus: true,
        };
        live.save(&directory).unwrap();
        assert_eq!(WindowState::load(&directory), expected);
        fs::write(directory.join("window.json"), "{").unwrap();
        assert_eq!(WindowState::load(&directory), WindowState::default());
        fs::remove_dir_all(directory).unwrap();
    }
}

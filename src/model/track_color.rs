use std::sync::Arc;

use serde::{Deserialize, Deserializer, de::Error};

use super::Track;

/// Number of track colours, separate from the colour reserved for agents.
pub const TRACK_COLORS: u8 = 12;

pub(crate) fn missing() -> u8 {
    // Only a missing field in an old project can produce this marker.
    u8::MAX
}

pub(crate) fn read<'de, D: Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
    let color = u8::deserialize(d)?;
    Track::check_color(color).map_err(D::Error::custom)?;
    Ok(color)
}

impl Track {
    pub(crate) fn check_color(color: u8) -> Result<(), String> {
        if color < TRACK_COLORS {
            Ok(())
        } else {
            Err(format!("track colour {color} is outside 0..{TRACK_COLORS}"))
        }
    }
}

pub(crate) struct TrackColors([usize; TRACK_COLORS as usize]);

impl TrackColors {
    pub(crate) fn of(tracks: &[Arc<Track>]) -> Self {
        let mut counts = [0; TRACK_COLORS as usize];
        for track in tracks {
            if let Some(count) = counts.get_mut(usize::from(track.color)) {
                *count += 1;
            }
        }
        Self(counts)
    }

    /// Take the first unused colour; when all are in use, the first least used one.
    pub(crate) fn take(&mut self) -> u8 {
        let color = (0..TRACK_COLORS)
            .min_by_key(|&index| self.0[usize::from(index)])
            .expect("the track palette has colours");
        self.0[usize::from(color)] += 1;
        color
    }
}

pub(crate) fn fill_missing(tracks: &mut [Arc<Track>]) {
    if tracks.iter().any(|t| t.color == missing()) {
        let mut colors = TrackColors::of(tracks);
        for track in tracks.iter_mut().filter(|t| t.color == missing()) {
            Arc::make_mut(track).color = colors.take();
        }
    }
}

pub(super) fn read_tracks<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Arc<Track>>, D::Error> {
    let mut tracks = Vec::<Arc<Track>>::deserialize(d)?;
    fill_missing(&mut tracks);
    Ok(tracks)
}

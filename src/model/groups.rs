//! Tracks are stored in display order. A group is followed by all its
//! children, including each nested group's children.
use super::{Project, Track, TrackId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ops::Range;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackKind {
    #[default]
    Midi,
    Audio,
    Group,
}

impl Track {
    pub fn is_midi(&self) -> bool {
        self.kind == TrackKind::Midi
    }

    pub fn is_audio(&self) -> bool {
        self.kind == TrackKind::Audio
    }

    pub fn is_group(&self) -> bool {
        self.kind == TrackKind::Group
    }

    pub(crate) fn check_kind(&self) -> Result<(), String> {
        if let Some(frozen) = &self.frozen {
            frozen.check(self)?;
        }
        if self.is_group() && (!self.clips.is_empty() || !self.timeline.is_empty()) {
            return Err("a group sums its members and cannot hold clips".into());
        }
        if !self.is_midi()
            && (self.instrument.is_some()
                || self.midi_out.is_some()
                || !self.drums.is_empty()
                || self.inserts.iter().any(|i| i.midi_effect))
        {
            return Err(
                "only a MIDI track accepts instruments, MIDI effects and MIDI output".into(),
            );
        }
        if self
            .clips
            .iter()
            .any(|clip| self.is_audio() != clip.audio.is_some())
        {
            return Err("audio and MIDI clips need matching tracks".into());
        }
        Ok(())
    }
}

pub struct Branch {
    /// This track and all its descendants, up to the next sibling.
    pub range: Range<usize>,
    pub depth: usize,
    pub audible: bool,
}

pub type TrackTree = BTreeMap<TrackId, Branch>;

impl Project {
    /// Only these tracks can own live MIDI notes or be armed for MIDI input.
    pub fn midi_tracks(&self) -> impl Iterator<Item = &std::sync::Arc<Track>> {
        self.tracks
            .iter()
            .filter(|t| t.is_midi() && t.frozen.is_none())
    }

    pub fn track_tree(&self) -> TrackTree {
        self.checked_tree()
            .expect("group order validated on load and edit")
    }

    pub(crate) fn checked_tree(&self) -> Result<TrackTree, String> {
        let any_solo = self.tracks.iter().any(|t| t.mix.solo);
        let mut tree = TrackTree::new();
        // Keep only groups that can still receive a child. A parent
        // outside this stack is missing, a cycle, or out of order.
        let mut open: Vec<(TrackId, bool, bool)> = Vec::new();
        for (i, track) in self.tracks.iter().enumerate() {
            while open.last().map(|g| g.0) != track.parent {
                let Some((id, _, _)) = open.pop() else {
                    return Err(format!("{} is outside its group", track.id));
                };
                tree.get_mut(&id).unwrap().range.end = i;
            }
            let mute = track.mix.mute || open.last().is_some_and(|g| g.1);
            let solo = track.mix.solo || open.last().is_some_and(|g| g.2);
            let end = if track.is_group() {
                self.tracks.len()
            } else {
                i + 1
            };
            tree.insert(
                track.id,
                Branch {
                    range: i..end,
                    depth: open.len(),
                    audible: !mute && (!any_solo || solo),
                },
            );
            if track.is_group() {
                open.push((track.id, mute, solo));
            }
        }
        // A soloed member needs its ancestors, never the other children.
        for track in self.tracks.iter().rev() {
            if let Some(id) = track.parent
                && tree[&track.id].audible
            {
                tree.get_mut(&id).unwrap().audible = true;
            }
        }
        Ok(tree)
    }
}

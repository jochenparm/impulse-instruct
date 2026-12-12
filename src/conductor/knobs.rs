//! Retain who set a parameter on the device and value the listener hears.
use super::{Author, InsertInstance, Project, SlotKey};
use crate::model::mixer::KnobPlayers;
use km_ipc::wire::ParamInfo;
use std::{collections::BTreeMap, sync::Arc, time::Instant};

/// Read the initial value once, alongside the conductor's live range check.
/// The playing and prepared projects may have different explicit values.
pub(super) struct Knob {
    slot: SlotKey,
    id: u32,
    start: Start,
}

enum Start {
    Press(f64),
    Reported(f64),
    Unknown,
}

impl Knob {
    pub fn new(slot: SlotKey, p: &ParamInfo, press: super::ParameterStart) -> Self {
        use super::ParameterStart;
        let start = match press {
            ParameterStart::Known(value) if (p.min..=p.max).contains(&value) => Start::Press(value),
            ParameterStart::Bank if p.value.is_finite() && !p.assumed => Start::Reported(p.value),
            _ => Start::Unknown,
        };
        Self {
            slot,
            id: p.id,
            start,
        }
    }

    /// Keep a known press or the first reported value for Undo.
    pub fn remember(&self, params: &mut BTreeMap<u32, f64>, players: &mut KnobPlayers) {
        match self.start {
            Start::Press(value) => {
                // A player can have edited the knob after the press.
                if params.insert(self.id, value) != Some(value) {
                    players.record(self.id, None);
                }
            }
            Start::Reported(value) => {
                params.entry(self.id).or_insert(value);
            }
            Start::Unknown => {}
        }
    }

    fn state<'a>(
        &self,
        project: &'a Project,
    ) -> Option<(InsertInstance, Option<f64>, &'a KnobPlayers)> {
        let (instance, params, players) = match self.slot {
            SlotKey::Instrument { track } => {
                let slot = project.instrument(track)?;
                (slot.instance(), &slot.params, &slot.knob_players)
            }
            SlotKey::Insert { insert } => {
                let slot = project.insert(insert)?.2;
                (slot.instance(), &slot.params, &slot.knob_players)
            }
        };
        Some((instance, params.get(&self.id).copied(), players))
    }

    fn record(&self, project: &mut Project, player: Option<(&str, Instant)>) {
        let players = match self.slot {
            SlotKey::Instrument { track } => project
                .tracks
                .iter_mut()
                .find(|t| t.id == track)
                .and_then(|t| Arc::make_mut(t).instrument.as_mut())
                .map(|s| &mut s.knob_players),
            SlotKey::Insert { insert } => project.insert_mut(insert).map(|s| &mut s.knob_players),
        };
        if let Some(players) = players {
            players.record(self.id, player);
        }
    }
}

/// A change audible immediately owns the same knob at the bar line. For a
/// no-op both snapshots keep the original credit and its timestamp.
pub(super) fn credit(
    knobs: &[Knob],
    author: &Author,
    before: &Project,
    after: &mut Project,
    mut prepared: Option<&mut Project>,
) {
    let player = match author {
        Author::Agent(name) => Some((name.as_str(), Instant::now())),
        _ => None,
    };
    for knob in knobs {
        let Some((device, Some(value), _)) = knob.state(after) else {
            continue;
        };
        let credit = match knob.state(before) {
            Some((original, stored, players)) if original == device => {
                let start = match knob.start {
                    Start::Press(v) => Some(v),
                    Start::Reported(v) => stored.or(Some(v)),
                    Start::Unknown => stored,
                };
                if start != Some(value) {
                    player
                } else if stored == start {
                    players.get(knob.id)
                } else {
                    None
                }
            }
            _ => player,
        };
        knob.record(after, credit);
        if let Some(other) = prepared.as_deref_mut()
            && let Some((future, Some(next), _)) = knob.state(other)
            && future == device
            && next == value
        {
            knob.record(other, credit);
        }
    }
}

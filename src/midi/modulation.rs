//! Send a controller when its quantized oscillator value or destination changes.

use std::collections::BTreeMap;

use crate::model::{MidiOut, ModTarget, Project, TrackId};

#[derive(Default)]
pub struct ControllerOutput {
    last: BTreeMap<(TrackId, u8), (MidiOut, u8)>,
    revision: Option<u64>,
}

impl ControllerOutput {
    /// Forget destinations after a port rescan. A reconnected synth needs its value again.
    pub fn reset(&mut self) {
        self.last.clear();
    }

    /// Called by the MIDI I/O thread at the heard song tick (None while stopped).
    pub fn update(
        &mut self,
        project: &Project,
        tick: Option<f64>,
        mut send: impl FnMut(&MidiOut, u8, u8),
    ) {
        let Some(tick) = tick else {
            self.reset();
            return;
        };
        if self.revision != Some(project.rev) {
            self.reset();
            self.revision = Some(project.rev);
        }
        if project.modulators.is_empty() {
            return;
        }
        let solo = project.tracks.iter().any(|t| t.mix.solo);
        for lane in &project.modulators {
            let ModTarget::Cc { controller } = lane.target else {
                continue;
            };
            if lane.modulator.check(lane.target).is_err() {
                continue;
            }
            let Some(dest) = project
                .track(lane.track)
                .filter(|t| t.mix.audible(solo))
                .and_then(|t| t.midi_out.as_ref())
                .filter(|d| d.channel < 16)
            else {
                continue;
            };
            let value = lane.modulator.value_at(tick).round() as u8;
            let key = (lane.track, controller);
            if let Some((old_dest, old_value)) = self.last.get_mut(&key)
                && old_dest == dest
            {
                if *old_value != value {
                    *old_value = value;
                    send(dest, controller, value);
                }
            } else {
                self.last.insert(key, (dest.clone(), value));
                send(dest, controller, value);
            }
        }
    }
}

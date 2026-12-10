//! Deliver the renderer's quantized controllers once per value and destination.

use std::collections::BTreeMap;

use super::seq::Addr;
use crate::model::TrackId;

#[derive(Default)]
pub struct ControllerOutput {
    last: BTreeMap<(TrackId, u8), (Addr, u8, u8)>,
}

impl ControllerOutput {
    pub fn reset(&mut self) {
        self.last.clear();
    }

    /// Keep a controller pending when the send failed. A newly connected
    /// synth must receive its value even if the old synth took that value.
    pub fn update(
        &mut self,
        track: TrackId,
        controller: u8,
        value: Option<u8>,
        dest: Option<(Addr, u8)>,
        send: impl FnOnce(Addr, u8, u8) -> bool,
    ) {
        let key = (track, controller);
        let (Some(value), Some((addr, channel))) = (value, dest) else {
            self.last.remove(&key);
            return;
        };
        let delivery = (addr, channel, value);
        if self.last.get(&key) != Some(&delivery) && send(addr, channel, value) {
            self.last.insert(key, delivery);
        }
    }
}

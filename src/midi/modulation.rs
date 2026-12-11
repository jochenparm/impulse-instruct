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

    /// A replugged endpoint may reuse the same ALSA address.
    pub fn forget_port(&mut self, client: i32, port: Option<i32>) {
        self.last.retain(|_, (addr, _, _)| {
            addr.client != client || port.is_some_and(|p| p != addr.port)
        });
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

/// Clock-only playback renders ahead of real time. Keep these controls here
/// until due so a project switch can still abandon the previous song.
pub(super) struct Pending(Vec<crate::clock::Timed>);

/// Room for a whole block's events from the start, so playback does not grow
/// this on the MIDI thread.
impl Default for Pending {
    fn default() -> Self {
        Self(Vec::with_capacity(crate::clock::EVENTS))
    }
}

impl Pending {
    pub(super) fn push(&mut self, event: crate::clock::Timed) {
        use crate::sequencer::render::EventKind::ModCc;
        if let ModCc {
            controller,
            value: None,
        } = event.kind
        {
            // A stop or seek can arrive before events already rendered ahead.
            self.0.retain(|p| {
                !(p.epoch == event.epoch
                    && p.track == event.track
                    && p.due >= event.due
                    && matches!(p.kind,ModCc{controller:c,..} if c==controller))
            });
        }
        self.0.push(event);
    }

    pub(super) fn due(
        &mut self,
        now: std::time::Instant,
        epoch: u64,
        mut send: impl FnMut(crate::clock::Timed),
    ) {
        self.0.retain(|ev| {
            if ev.epoch != epoch {
                return false;
            }
            if ev.due > now {
                return true;
            }
            send(*ev);
            false
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{clock::Timed, sequencer::render::EventKind};
    use std::time::{Duration, Instant};

    #[test]
    fn old_or_discontinued_lookahead_cannot_reach_the_port() {
        let start = Instant::now();
        let event = |epoch, ms, value| Timed {
            epoch,
            due: start + Duration::from_millis(ms),
            track: TrackId(0),
            kind: EventKind::ModCc {
                controller: 74,
                value,
            },
        };
        let mut pending = Pending::default();
        pending.push(event(2, 5, Some(12)));
        pending.due(start, 2, |_| panic!("ahead of its timestamp"));
        pending.push(event(3, 10, Some(50)));
        pending.push(event(3, 15, Some(70)));
        pending.push(event(3, 12, None));
        let mut sent = vec![];
        pending.due(start + Duration::from_millis(16), 3, |ev| sent.push(ev));
        assert_eq!(sent, [event(3, 10, Some(50)), event(3, 12, None)]);
    }
}

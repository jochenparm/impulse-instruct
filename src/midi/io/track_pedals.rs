//! A track's MIDI output can move while the old instrument still holds notes.

use super::{Addr, Msg, TrackId};
use std::collections::BTreeMap;
use std::time::Instant;

type Destination = (Addr, u8);

struct Scheduled {
    down: bool,
    due: Instant,
}

#[derive(Default)]
pub(super) struct Pedals {
    // None consumes the physical release after this track's output was retired.
    held: BTreeMap<(TrackId, u8), Option<Destination>>,
    // Keep press, reset and the next press ordered across the clock's lookahead.
    scheduled: BTreeMap<(Destination, u8), Scheduled>,
}

impl Pedals {
    /// End pedals on the old port and channel when the project or output changes.
    pub(super) fn retire(
        &mut self,
        all: bool,
        mut current: impl FnMut(TrackId) -> Option<Destination>,
    ) {
        for (&(track, _), held) in &mut self.held {
            if held.is_some() && (all || current(track) != *held) {
                *held = None;
            }
        }
    }

    pub(super) fn flush(
        &mut self,
        now: Instant,
        mut send: impl FnMut(Instant, Addr, Msg) -> bool,
    ) -> bool {
        let mut sent = false;
        self.scheduled.retain(|&(dest, cc), last| {
            if !last.down {
                return last.due > now;
            }
            if self
                .held
                .iter()
                .any(|(&(_, other_cc), held)| cc == other_cc && *held == Some(dest))
            {
                return true;
            }
            // The clock may already have scheduled the down in its lookahead.
            let (addr, channel) = dest;
            if send(last.due.max(now), addr, control(channel, cc, 0)) {
                sent = true;
                last.down = false;
            }
            last.down || last.due > now
        });
        sent
    }

    pub(super) fn forget_port(&mut self, client: i32, port: Option<i32>) {
        let gone = |addr: Addr| addr.client == client && port.is_none_or(|p| p == addr.port);
        for held in self.held.values_mut() {
            if held.is_some_and(|(addr, _)| gone(addr)) {
                *held = None;
            }
        }
        self.scheduled.retain(|&((addr, _), _), _| !gone(addr));
    }

    pub(super) fn send(
        &mut self,
        track: TrackId,
        cc: u8,
        value: u8,
        dest: Option<Destination>,
        due: Instant,
        send: impl FnOnce(Instant, Addr, Msg) -> bool,
    ) -> bool {
        let key = (track, cc);
        let Some((addr, channel)) = dest else {
            if value >= 64 {
                self.held.insert(key, None);
            } else {
                self.held.remove(&key);
            }
            return false;
        };
        let endpoint = ((addr, channel), cc);
        let at = self
            .scheduled
            .get(&endpoint)
            .map_or(due, |last| last.due.max(due));
        let down = value >= 64;
        if !down
            && (self.held.remove(&key) == Some(None)
                || self
                    .held
                    .iter()
                    .any(|(&(_, other_cc), held)| other_cc == cc && *held == dest))
        {
            return false;
        }
        let ok = send(at, addr, control(channel, cc, value));
        if ok {
            self.scheduled.insert(endpoint, Scheduled { down, due: at });
            if down {
                self.held.insert(key, dest);
            }
        } else if down {
            self.held.entry(key).or_insert(None);
        }
        ok
    }
}

fn control(channel: u8, controller: u8, value: u8) -> Msg {
    Msg::Control {
        channel,
        controller,
        value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn project_change_releases_the_last_owner_even_when_track_and_address_are_reused() {
        let mut pedals = Pedals::default();
        let addr = Addr {
            client: 20,
            port: 0,
        };
        let dest = Some((addr, 4));
        let now = Instant::now();
        let due = now + Duration::from_millis(20);
        for track in [TrackId(1), TrackId(2)] {
            assert!(pedals.send(track, 69, 100, dest, due, |_, _, _| true));
        }
        pedals.retire(false, |track| if track == TrackId(1) { None } else { dest });
        assert!(!pedals.flush(now, |_, _, _| panic!("the second track still holds")));
        pedals.retire(true, |_| dest);
        assert!(!pedals.flush(now, |_, _, _| false));
        assert!(pedals.flush(now, |at, to, msg| {
            assert_eq!((at, to, msg), (due, addr, control(4, 69, 0)));
            true
        }));
        assert!(!pedals.send(TrackId(2), 69, 0, dest, due, |_, _, _| panic!("stale up")));
        assert!(pedals.send(TrackId(2), 69, 127, dest, now, |at, _, _| at == due));
        assert!(pedals.send(TrackId(2), 69, 12, dest, due, |_, _, msg| msg
            == control(4, 69, 12)));
    }
}

//! Release controls and centre the pitch wheel at the output that heard them.

use super::{Addr, Msg, TrackId};
use crate::midi::rules::HeldControl;
use std::collections::BTreeMap;
use std::time::Instant;

type Destination = (Addr, u8);

struct Scheduled {
    down: bool,
    due: Instant,
}

#[derive(Default)]
pub(super) struct TrackControls {
    // None consumes the physical release after this track's output was retired.
    held: BTreeMap<(TrackId, HeldControl), Option<Destination>>,
    // Keep press, reset and the next press ordered across the clock's lookahead.
    scheduled: BTreeMap<(Destination, HeldControl), Scheduled>,
}

impl TrackControls {
    /// Release controls on the old port and channel when the project or output changes.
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
            if send(last.due.max(now), addr, cc.release(channel)) {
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

    /// None leaves ordinary messages to track_output. A suppressed release is handled.
    pub(super) fn send(
        &mut self,
        track: TrackId,
        msg: Msg,
        dest: Option<Destination>,
        due: Instant,
        send: impl FnOnce(Instant, Addr, Msg) -> bool,
    ) -> Option<bool> {
        let (_, cc, down) = HeldControl::of(msg)?;
        let key = (track, cc);
        let Some((addr, channel)) = dest else {
            if down {
                self.held.insert(key, None);
            } else {
                self.held.remove(&key);
            }
            return Some(false);
        };
        let endpoint = ((addr, channel), cc);
        let at = self
            .scheduled
            .get(&endpoint)
            .map_or(due, |last| last.due.max(due));
        if !down
            && (self.held.remove(&key) == Some(None)
                || self
                    .held
                    .iter()
                    .any(|(&(_, other_cc), held)| other_cc == cc && *held == dest))
        {
            return Some(false);
        }
        let ok = send(at, addr, msg.on_channel(channel));
        if ok {
            self.scheduled.insert(endpoint, Scheduled { down, due: at });
            if down {
                self.held.insert(key, dest);
            }
        } else if down {
            self.held.entry(key).or_insert(None);
        }
        Some(ok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn control(channel: u8, controller: u8, value: u8) -> Msg {
        Msg::Control {
            channel,
            controller,
            value,
        }
    }

    #[test]
    fn a_shared_bend_centres_on_the_old_channel_only_after_the_last_track_moves() {
        let mut controls = TrackControls::default();
        let addr = Addr {
            client: 20,
            port: 0,
        };
        let now = Instant::now();
        let due = now + Duration::from_millis(20);
        for track in [TrackId(1), TrackId(2)] {
            assert_eq!(
                controls.send(
                    track,
                    Msg::PitchBend {
                        channel: 1,
                        value: -315
                    },
                    Some((addr, 4)),
                    due,
                    |at, port, msg| (at, port, msg)
                        == (
                            due,
                            addr,
                            Msg::PitchBend {
                                channel: 4,
                                value: -315
                            }
                        )
                ),
                Some(true)
            );
        }
        controls.retire(false, |track| {
            Some((addr, if track == TrackId(1) { 5 } else { 4 }))
        });
        assert!(!controls.flush(now, |_, _, _| panic!("the other track still bends")));
        controls.retire(false, |_| Some((addr, 5)));
        assert!(controls.flush(now, |at, to, msg| {
            assert_eq!(
                (at, to, msg),
                (
                    due,
                    addr,
                    Msg::PitchBend {
                        channel: 4,
                        value: 0
                    }
                )
            );
            true
        }));
        assert!(!controls.flush(due, |_, _, _| panic!("duplicate centre")));
        assert_eq!(
            controls.send(
                TrackId(2),
                Msg::PitchBend {
                    channel: 1,
                    value: 0
                },
                Some((addr, 5)),
                due,
                |_, _, _| panic!("stale centre reached the new channel")
            ),
            Some(false)
        );
    }

    #[test]
    fn project_change_releases_the_last_owner_even_when_track_and_address_are_reused() {
        let mut controls = TrackControls::default();
        let addr = Addr {
            client: 20,
            port: 0,
        };
        let dest = Some((addr, 4));
        let now = Instant::now();
        let due = now + Duration::from_millis(20);
        for track in [TrackId(1), TrackId(2)] {
            assert_eq!(
                controls.send(track, control(0, 69, 100), dest, due, |_, _, _| true),
                Some(true)
            );
        }
        controls.retire(false, |track| if track == TrackId(1) { None } else { dest });
        assert!(!controls.flush(now, |_, _, _| panic!("the second track still holds")));
        controls.retire(true, |_| dest);
        assert!(!controls.flush(now, |_, _, _| false));
        assert!(controls.flush(now, |at, to, msg| {
            assert_eq!((at, to, msg), (due, addr, control(4, 69, 0)));
            true
        }));
        assert_eq!(
            controls.send(TrackId(2), control(0, 69, 0), dest, due, |_, _, _| panic!(
                "stale up"
            )),
            Some(false)
        );
        assert_eq!(
            controls.send(TrackId(2), control(0, 69, 127), dest, now, |at, _, _| at
                == due),
            Some(true)
        );
        assert_eq!(
            controls.send(TrackId(2), control(0, 69, 12), dest, due, |_, _, msg| msg
                == control(4, 69, 12)),
            Some(true)
        );
    }
}

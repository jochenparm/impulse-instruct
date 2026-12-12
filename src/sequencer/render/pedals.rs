//! A cut owes a lift only for pedals the clip actually put down.

use super::{ClipId, EventKind, Events, Msg, OutEvent, PlaybackSnapshot, Queued, TrackId};
use crate::model::MidiLane;

pub(super) const MAX_PEDALS: usize = super::MAX_SOUNDING;

struct Pedal {
    track: TrackId,
    clip: ClipId,
    launch: u64,
    cc: u8,
    // Number of deferred controls that must fit for this change to sound.
    // Zero is already sent. A lift that misses admission is retried next block.
    down: usize,
    up: Option<usize>,
}

impl Pedal {
    fn lift(&self, frame: u32) -> Queued {
        let mut entry = Queued::from(OutEvent {
            frame,
            track: self.track,
            kind: EventKind::from_midi(Msg::Control {
                channel: 0,
                controller: self.cc,
                value: 0,
            })
            .unwrap(),
        });
        // Lift the previous clip before restoring the new one on the same frame.
        entry.restored = self.down == 0;
        entry
    }

    fn release(&mut self, event: Queued, out: &mut Events) {
        // A down and up in the same block must be admitted in that order.
        let defer = self.down != 0;
        let before = out.list.len();
        let queued = out.controls.len();
        out.admit(event, defer);
        self.up = Some(if out.list.len() > before {
            0
        } else if out.controls.len() > queued {
            queued + 1
        } else {
            usize::MAX
        });
    }

    fn active(&self, snap: &PlaybackSnapshot, tick: u64) -> bool {
        let playing = snap
            .song
            .as_ref()
            .and_then(|song| song.active(song.lanes.get(&self.track)?, tick))
            .or_else(|| {
                let t = snap.tracks.iter().find(|t| t.track == self.track)?;
                Some((t, t.launch))
            });
        playing.is_some_and(|(t, launch)| {
            t.clip == self.clip
                && launch == self.launch
                && t.midi.contains_key(&MidiLane::Control {
                    controller: self.cc,
                })
        })
    }
}

pub(super) struct Pedals {
    // Clip lifetimes are tracked before event admission. Shared ownership follows
    // the messages that actually reach the instrument, in wire order.
    tracked: Vec<Pedal>,
    clips: Vec<(TrackId, u8)>,
    live: Vec<(TrackId, u8)>,
}

impl Default for Pedals {
    fn default() -> Self {
        Self {
            tracked: Vec::with_capacity(MAX_PEDALS),
            clips: Vec::with_capacity(MAX_PEDALS),
            live: Vec::with_capacity(MAX_PEDALS),
        }
    }
}

impl Pedals {
    /// Input channels merge onto the instrument and the track's output channel.
    /// Only the last owner of a pedal can release it on that destination.
    pub(super) fn keep(&mut self, track: TrackId, msg: Msg, live: bool) -> bool {
        if matches!(
            msg,
            Msg::Control {
                controller: 121,
                ..
            }
        ) {
            self.live.retain(|(t, _)| *t != track);
            self.clips.retain(|(t, _)| *t != track);
        }
        let Some((_, cc, value)) = msg.pedal() else {
            return true;
        };
        let key = (track, cc);
        let (own, other) = if live {
            (&mut self.live, &self.clips)
        } else {
            (&mut self.clips, &self.live)
        };
        if value < 64 {
            if let Some(i) = own.iter().position(|k| *k == key) {
                own.swap_remove(i);
            }
            return !other.contains(&key);
        }
        if !own.contains(&key) {
            if own.len() == own.capacity() {
                return false;
            }
            own.push(key);
        }
        true
    }

    pub(super) fn send(
        &mut self,
        entry: Queued,
        clip: ClipId,
        launch: u64,
        cc: u8,
        value: u8,
        out: &mut Events,
    ) {
        let track = entry.event.track;
        if let Some(held) = self
            .tracked
            .iter_mut()
            .find(|p| p.track == track && p.cc == cc && p.up.is_none())
        {
            if value < 64 {
                held.release(entry, out);
            } else {
                out.admit(entry, false);
            }
        } else if value < 64 {
            out.admit(entry, false);
        } else if self.tracked.len() < MAX_PEDALS {
            let down = out.controls.len() + 1;
            out.admit(entry, false);
            if out.controls.len() == down {
                self.tracked.push(Pedal {
                    track,
                    clip,
                    launch,
                    cc,
                    down,
                    up: None,
                });
            }
        } else {
            out.dropped += 1;
        }
    }

    pub(super) fn finish(&mut self, admitted: usize) {
        self.tracked.retain_mut(|p| {
            let held = p.down <= admitted && p.up.is_none_or(|up| up > admitted);
            p.down = 0;
            held
        });
    }

    pub(super) fn locate(&mut self) {
        for p in &mut self.tracked {
            p.up = Some(usize::MAX);
        }
    }

    pub(super) fn begin(&mut self, playing: bool, out: &mut Events) {
        for p in &mut self.tracked {
            if !playing || p.up.is_some() {
                p.release(p.lift(0), out);
            }
        }
    }

    pub(super) fn stop(&mut self, frame: u32, out: &mut Events) {
        for p in &mut self.tracked {
            if p.up.is_none() {
                p.release(p.lift(frame), out);
            }
        }
    }

    pub(super) fn changed(
        &mut self,
        snap: &PlaybackSnapshot,
        tick: u64,
        frame: u32,
        out: &mut Events,
    ) {
        for p in &mut self.tracked {
            if p.up.is_none() && (snap.muted.contains(&p.track) || !p.active(snap, tick)) {
                p.release(p.lift(frame), out);
            }
        }
    }

    pub(super) fn retire(&mut self, epoch: u64, frame: u32, out: &mut Events) {
        self.live.clear();
        self.clips.clear();
        for p in self.tracked.drain(..) {
            if p.up.is_none() || p.up == Some(usize::MAX) {
                out.retire(epoch, p.lift(frame).event);
            }
        }
    }
}

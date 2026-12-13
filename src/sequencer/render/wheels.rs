//! A solo may leave a track bent even when its replacement has no bend lane.
//! Track only delivered events: a live wheel still belongs to the musician.
use super::{EventKind, Events, MAX_SOUNDING, Msg, OutEvent, Queued, TrackId};

struct Wheel {
    track: TrackId,
    live: Option<Msg>,
    sequenced: bool,
    retry: bool,
}

pub(super) struct Wheels {
    active: Vec<Wheel>,
    cut: Option<u32>,
}

impl Default for Wheels {
    fn default() -> Self {
        Self {
            active: Vec::with_capacity(MAX_SOUNDING),
            cut: None,
        }
    }
}

impl Wheels {
    pub(super) fn clear(&mut self) {
        self.active.clear();
        self.cut = None;
    }

    pub(super) fn cut(&mut self, frame: u32) {
        self.cut = Some(frame);
    }

    fn observe(&mut self, events: &[Queued]) {
        for entry in events {
            let EventKind::Expression(e) = entry.event.kind else {
                continue;
            };
            let msg = e.message();
            let held = match msg {
                Msg::PitchBend { value, .. } => value != 0,
                Msg::Control {
                    controller: 121, ..
                } => false,
                _ => continue,
            };
            let track = entry.event.track;
            let index = self.active.iter().position(|w| w.track == track);
            // A centred value in the take can also mask a bent live wheel.
            let masks = !entry.is_live()
                && matches!(msg, Msg::PitchBend { .. })
                && index.is_some_and(|i| self.active[i].live.is_some());
            if !held && !masks {
                if let Some(i) = index {
                    self.active.swap_remove(i);
                }
            } else if let Some(i) = index {
                let w = &mut self.active[i];
                w.sequenced = !entry.is_live();
                w.retry = false;
                if entry.is_live() {
                    w.live = Some(msg);
                }
            } else if self.active.len() < self.active.capacity() {
                self.active.push(Wheel {
                    track,
                    retry: false,
                    live: entry.is_live().then_some(msg),
                    sequenced: !entry.is_live(),
                });
            }
        }
    }

    pub(super) fn finish(&mut self, out: &mut Events, first: u32) {
        let start = out.list.partition_point(|e| e.event.frame < first);
        let cut = self.cut.take();
        if cut.is_none() && !self.active.iter().any(|w| w.retry) {
            self.observe(&out.list[start..]);
            return;
        }
        let frame = cut.unwrap_or(0);
        let at = out
            .list
            .partition_point(|e| e.event.frame < frame)
            .max(start);
        self.observe(&out.list[start..at]);
        let next = &out.list[at..];
        self.active.retain_mut(|w| {
            if !w.sequenced || (cut.is_none() && !w.retry) {
                return true;
            }
            // An incoming wheel or reset on the cut frame already takes over.
            if next.iter().take_while(|e| e.event.frame == frame).any(|e| {
                e.event.track == w.track
                    && matches!(e.event.kind, EventKind::Expression(x)
                    if matches!(x.message(), Msg::PitchBend{..} | Msg::Control{controller:121,..}))
            }) {
                return true;
            }
            if out.list.len() + out.controls.len() == out.list.capacity() {
                w.retry = true;
                return true;
            }
            let msg = w.live.unwrap_or(Msg::PitchBend {
                channel: 0,
                value: 0,
            });
            let mut release = Queued::from(OutEvent {
                frame,
                track: w.track,
                kind: EventKind::from_live_midi(msg, true).unwrap(),
            });
            release.restored = true;
            out.controls.push(release);
            w.sequenced = false;
            w.retry = false;
            w.live.is_some()
        });
        self.observe(next);
    }
}

//! Channel events emitted by a plugin in the current audio block.
use km_ipc::shm::{
    EV_CC, EV_CHANNEL_PRESSURE, EV_NOTE_OFF, EV_NOTE_ON, EV_PITCH_BEND, EV_POLY_PRESSURE,
    EV_PROGRAM_CHANGE, Event, MAX_EVENTS,
};

pub struct MidiOutput {
    frames: u32,
    events: Vec<Event>,
}

fn release(e: &Event) -> bool {
    e.kind == EV_NOTE_OFF
        || (e.kind == EV_CC
            && (matches!(e.key, 120 | 121 | 123..=127)
                || (matches!(e.key, 64 | 66 | 67 | 69) && e.value < 0.5)))
}

impl MidiOutput {
    pub fn new() -> Self {
        Self {
            frames: 0,
            events: Vec::with_capacity(MAX_EVENTS),
        }
    }

    pub fn begin(&mut self, frames: u32) {
        self.events.clear();
        self.frames = frames;
    }

    pub fn enabled(&self) -> bool {
        self.frames != 0
    }

    pub fn events(&self) -> &[Event] {
        &self.events
    }

    pub fn push(&mut self, e: Event) -> bool {
        if e.offset >= self.frames || e.chan > 15 || e.key > 127 || !e.value.is_finite() {
            return false;
        }
        if self.events.len() == MAX_EVENTS {
            if !release(&e) {
                return false;
            }
            let Some(i) = self.events.iter().rposition(|old| !release(old)) else {
                return false;
            };
            self.events.remove(i);
        }
        // Some effects have multiple event ports. Preserve order at the same sample.
        if self
            .events
            .last()
            .is_some_and(|last| last.offset > e.offset)
        {
            let at = self.events.partition_point(|old| old.offset <= e.offset);
            self.events.insert(at, e);
        } else {
            self.events.push(e);
        }
        true
    }

    pub fn midi(&mut self, offset: u32, bytes: &[u8]) -> bool {
        let &[status, a, ref rest @ ..] = bytes else {
            return false;
        };
        if a > 127 {
            return false;
        }
        let unit = |v| f64::from(v) / 127.;
        let (kind, key, value) = match status & 0xf0 {
            0xc0 => (EV_PROGRAM_CHANGE, 0, f64::from(a)),
            0xd0 => (EV_CHANNEL_PRESSURE, 0, unit(a)),
            status => {
                let Some(b @ 0..=127) = rest.first().copied() else {
                    return false;
                };
                match status {
                    0x80 => (EV_NOTE_OFF, a, unit(b)),
                    0x90 if b == 0 => (EV_NOTE_OFF, a, 0.),
                    0x90 => (EV_NOTE_ON, a, unit(b)),
                    0xa0 => (EV_POLY_PRESSURE, a, unit(b)),
                    0xb0 => (EV_CC, a, unit(b)),
                    0xe0 => (
                        EV_PITCH_BEND,
                        0,
                        f64::from(u16::from(a) | (u16::from(b) << 7)) / 8192. - 1.,
                    ),
                    _ => return false,
                }
            }
        };
        self.push(Event {
            offset,
            kind,
            chan: status & 15,
            key,
            value,
            ..Event::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_offsets_and_release_order_survive_the_merge() {
        let mut out = MidiOutput::new();
        out.begin(32);
        assert!(out.midi(7, &[0x96, 60, 127]));
        assert!(out.midi(2, &[0xe6, 0, 64]));
        assert!(out.midi(2, &[0xc6, 37]));
        assert!(out.midi(9, &[0x96, 60, 0]));
        assert!(!out.midi(32, &[0x86, 60, 45]));
        assert!(!out.midi(12, &[0x90, 60]));
        assert!(!out.midi(12, &[0xb0, 23, 255]));
        assert!(!out.midi(12, &[0xf0, 21, 16]));
        assert_eq!(
            out.events()
                .iter()
                .map(|e| (e.offset, e.kind, e.chan, e.key, e.value))
                .collect::<Vec<_>>(),
            [
                (2, EV_PITCH_BEND, 6, 0, 0.),
                (2, EV_PROGRAM_CHANGE, 6, 0, 37.),
                (7, EV_NOTE_ON, 6, 60, 1.),
                (9, EV_NOTE_OFF, 6, 60, 0.)
            ]
        );
        out.begin(0);
        assert!(!out.enabled());
        assert!(!out.midi(0, &[0x90, 81, 127]));
        assert!(out.events().is_empty());
    }

    #[test]
    fn a_full_block_preserves_releases_without_growing() {
        let mut out = MidiOutput::new();
        out.begin(64);
        let buffer = out.events().as_ptr();
        for _ in 0..MAX_EVENTS {
            assert!(out.midi(12, &[0xa3, 5, 127]));
        }
        assert!(!out.midi(13, &[0xd2, 9]));
        assert!(out.midi(13, &[0x83, 5, 0]));
        assert!(out.midi(14, &[0xb3, 64, 0]));
        assert_eq!(out.events().as_ptr(), buffer);
        assert_eq!(out.events().len(), MAX_EVENTS);
        assert_eq!(out.events()[MAX_EVENTS - 2].kind, EV_NOTE_OFF);
        assert_eq!(out.events()[MAX_EVENTS - 1].key, 64);
    }
}

//! A MIDI effect can move notes to channels the sequencer never sees.
//! Remember them at the receiving plugin, which can outlive that effect.

use km_ipc::shm::{EV_NOTE_ON, EV_PARAM, Event, MAX_STAGE_EVENTS, RESET_CONTROLS, release_channel};

// Channel 0 is already released by the app. A path change can add one
// controller reset and up to 128 note-offs per additional channel.
const EXTRA_CHANNELS: usize = 15;
pub(crate) const MAX_CONTROLS: usize = MAX_STAGE_EVENTS + EXTRA_CHANNELS * RESET_CONTROLS;
pub(crate) const MAX_INPUT_EVENTS: usize = MAX_CONTROLS + EXTRA_CHANNELS * 128;

pub(crate) struct MidiInput {
    channels: u16,
    keys: [u128; 16],
    merged: Vec<Event>,
}

impl MidiInput {
    pub(crate) fn new() -> Self {
        Self {
            channels: 0,
            keys: [0; 16],
            merged: Vec::with_capacity(MAX_INPUT_EVENTS),
        }
    }

    pub(crate) fn prepare<'a>(&'a mut self, events: &'a [Event], reset: bool) -> &'a [Event] {
        let retire = reset && self.channels != 0;
        if retire {
            self.merged.clear();
            while self.channels != 0 {
                let chan = self.channels.trailing_zeros() as u8;
                self.channels &= self.channels - 1;
                let keys = std::mem::take(&mut self.keys[chan as usize]);
                self.merged.extend(release_channel(chan, keys));
            }
        }
        // Keep the set until the path changes, even for overlapping voices
        // and for notes which were released while a pedal was down.
        for e in events {
            if e.chan == 0 || e.chan >= 16 || e.kind == EV_PARAM {
                continue;
            }
            self.channels |= 1 << e.chan;
            if e.kind == EV_NOTE_ON && e.key < 128 {
                self.keys[e.chan as usize] |= 1 << e.key;
            }
        }
        if !retire {
            return events;
        }
        debug_assert!(self.merged.len() + events.len() <= self.merged.capacity());
        self.merged.extend_from_slice(events);
        &self.merged
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use km_ipc::shm::{EV_CC, EV_NOTE_OFF, EV_PITCH_BEND};

    fn on(chan: u8, key: u8) -> Event {
        Event {
            chan,
            key,
            kind: EV_NOTE_ON,
            value: 1.0,
            ..Event::default()
        }
    }

    #[test]
    fn retire_the_old_channels_before_a_new_attack_at_the_same_address() {
        let mut input = MidiInput::new();
        let notes = [
            on(0, 60),
            on(9, 72),
            on(9, 72),
            on(15, 127),
            Event {
                chan: 2,
                kind: EV_PITCH_BEND,
                value: 0.5,
                ..Event::default()
            },
        ];
        assert!(std::ptr::eq(input.prepare(&notes, false), notes.as_slice()));
        assert!(input.prepare(&[], false).is_empty());
        let new = [on(9, 72)];
        let block = input.prepare(&new, true);
        let messages: Vec<_> = block
            .iter()
            .filter(|e| e.kind != EV_CC && e.kind != EV_PITCH_BEND)
            .map(|e| (e.kind, e.chan, e.key))
            .collect();
        assert_eq!(
            messages,
            [
                (EV_NOTE_OFF, 9, 72),
                (EV_NOTE_OFF, 15, 127),
                (EV_NOTE_ON, 9, 72)
            ]
        );
        for chan in [2, 9, 15] {
            assert!(
                block
                    .iter()
                    .any(|e| e.chan == chan && e.kind == EV_PITCH_BEND && e.value == 0.0)
            );
            assert!(
                block
                    .iter()
                    .any(|e| e.chan == chan && e.kind == EV_CC && e.key == 64 && e.value == 0.0)
            );
        }
        let next = input.prepare(&[], true);
        assert_eq!(next.len(), RESET_CONTROLS + 1);
        assert!(next.iter().all(|e| e.chan == 9));
        assert!(input.prepare(&[], true).is_empty());
    }

    #[test]
    fn all_keys_and_a_full_destination_block_fit_without_reallocating() {
        let mut input = MidiInput::new();
        let before = input.merged.as_ptr();
        for chan in 1..16 {
            let notes: Vec<_> = (0..128).map(|key| on(chan, key)).collect();
            input.prepare(&notes, false);
        }
        let fresh = vec![on(0, 36); MAX_STAGE_EVENTS];
        let block = input.prepare(&fresh, true);
        assert_eq!(block.as_ptr(), before);
        assert_eq!(block.len(), MAX_INPUT_EVENTS);
        assert_eq!(
            block.iter().filter(|e| e.kind == EV_NOTE_OFF).count(),
            15 * 128
        );
        assert_eq!(
            block.iter().filter(|e| e.kind == EV_NOTE_ON).count(),
            MAX_STAGE_EVENTS
        );
    }
}

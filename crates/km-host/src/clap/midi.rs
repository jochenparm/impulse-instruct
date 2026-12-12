//! Separate generated notes from parameter edits on the process output bus.
use super::*;
use crate::midi_output::MidiOutput;

pub(super) struct ProcessEvents<'a, 'b> {
    pub edits: &'a mut OutputEvents<'b>,
    pub midi: &'a mut MidiOutput,
    pub voices: &'a mut Voices,
}

impl OutputEventBuffer for ProcessEvents<'_, '_> {
    fn try_push(&mut self, event: &UnknownEvent) -> Result<(), TryPushError> {
        if !self.midi.enabled() {
            return self.edits.try_push(event);
        }
        let offset = event.header().time();
        let (kind, address, value) = match event.as_core_event() {
            Some(CoreEventSpace::Midi(e)) => {
                // The chain connects one note port, as it does on input.
                if e.port_index() != 0 {
                    return Ok(());
                }
                return MidiOutput::decode(offset, &e.data())
                    .is_some_and(|e| self.voices.raw(self.midi, e))
                    .then_some(())
                    .ok_or_else(TryPushError::new);
            }
            Some(CoreEventSpace::NoteOn(e)) => (EV_NOTE_ON, e.pckn(), e.velocity()),
            Some(CoreEventSpace::NoteOff(e)) => (EV_NOTE_OFF, e.pckn(), e.velocity()),
            Some(CoreEventSpace::NoteChoke(e)) => (EV_NOTE_OFF, e.pckn(), 0.),
            Some(CoreEventSpace::NoteExpression(e))
                if e.expression_type() == Some(NoteExpressionType::Pressure) =>
            {
                (EV_POLY_PRESSURE, e.pckn(), e.value())
            }
            _ => return self.edits.try_push(event),
        };
        let e = shm::Event {
            offset,
            kind,
            value: value.clamp(0., 1.),
            ..Default::default()
        };
        self.voices
            .note(self.midi, address, e)
            .then_some(())
            .ok_or_else(TryPushError::new)
    }
}

/// CLAP can address a set of notes by port, channel, key and note id.
/// Remember the addresses actually sent to the next stage across blocks,
/// so each wildcard can be expanded to concrete MIDI channel/key pairs.
pub(super) struct Voices(Vec<Pckn>);

impl Voices {
    pub fn new(effect: bool) -> Self {
        Self(Vec::with_capacity(if effect { shm::MAX_EVENTS } else { 0 }))
    }

    fn forget_one(&mut self, e: &shm::Event) {
        let address = Pckn::new(0u8, e.chan, e.key, Match::All);
        if let Some(i) = self.0.iter().rposition(|v| v.matches(&address)) {
            self.0.remove(i);
        }
    }

    fn attack(&mut self, out: &mut MidiOutput, address: Pckn, e: shm::Event) -> bool {
        if self.0.len() == self.0.capacity() || !out.push(e) {
            return false;
        }
        self.0.push(address);
        true
    }

    fn raw(&mut self, out: &mut MidiOutput, e: shm::Event) -> bool {
        if e.kind == EV_NOTE_ON {
            return self.attack(out, Pckn::new(0u8, e.chan, e.key, Match::All), e);
        }
        if !out.reserve(1, &e, |dropped| self.forget_one(dropped)) || !out.push(e) {
            return false;
        }
        match e.kind {
            EV_NOTE_OFF => self.forget_one(&e),
            EV_CC if matches!(e.key, 120 | 123..=127) => {
                self.0
                    .retain(|voice| !voice.channel.matches(u16::from(e.chan)));
            }
            _ => {}
        }
        true
    }

    fn note(&mut self, out: &mut MidiOutput, address: Pckn, mut e: shm::Event) -> bool {
        if !address.port_index.matches(0u16) {
            return true;
        }
        let channel = address.channel.as_specific().copied();
        let key = address.key.as_specific().copied();
        if channel.is_some_and(|n| n > 15) || key.is_some_and(|n| n > 127) {
            return false;
        }
        if e.kind == EV_NOTE_ON {
            let (Some(chan), Some(key)) = (channel, key) else {
                return false;
            };
            e.chan = chan as u8;
            e.key = key as u8;
            return self.attack(out, address, e);
        }
        if e.kind == EV_POLY_PRESSURE
            && address.note_id == Match::All
            && let Some(chan) = channel
        {
            // Inverse of push_event for a CLAP-only input, including a
            // pressure change before any key on this channel goes down.
            e.chan = chan as u8;
            if let Some(key) = key {
                e.key = key as u8;
            } else {
                e.kind = EV_CHANNEL_PRESSURE;
            }
            return out.push(e);
        }
        let count = self.0.iter().filter(|v| v.matches(&address)).count();
        if count == 0
            && address.note_id == Match::All
            && let (Some(chan), Some(key)) = (channel, key)
        {
            // Preserve explicit stand-alone releases, including a reset.
            e.chan = chan as u8;
            e.key = key as u8;
            return self.raw(out, e);
        }
        if !out.reserve(count, &e, |dropped| self.forget_one(dropped)) {
            return false;
        }
        self.0.retain(|voice| {
            if !voice.matches(&address) {
                return true;
            }
            e.chan = *voice.channel.as_specific().unwrap() as u8;
            e.key = *voice.key.as_specific().unwrap() as u8;
            let sent = out.push(e);
            debug_assert!(sent);
            e.kind != EV_NOTE_OFF
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: u16) -> shm::Event {
        shm::Event {
            offset: 17,
            kind,
            value: 0.25,
            ..Default::default()
        }
    }

    #[test]
    fn releases_match_the_notes_sent_on_the_connected_port_across_blocks() {
        let mut voices = Voices::new(true);
        let mut out = MidiOutput::new();
        out.begin(64);
        for (port, channel, key, id) in [
            (0u8, 9u8, 69u8, 1u32),
            (0, 10, 69, 2),
            (0, 9, 65, 3),
            (0, 2, 60, 4),
            (1, 9, 68, 5),
        ] {
            assert!(voices.note(
                &mut out,
                Pckn::new(port, channel, key, id),
                event(EV_NOTE_ON)
            ));
        }
        assert_eq!(out.events().len(), 4);
        out.begin(64);
        for address in [
            Pckn::new(0u8, 9u8, Match::All, Match::All),
            Pckn::new(0u8, Match::All, 69u8, Match::All),
            Pckn::new(0u8, Match::All, Match::All, 4u32),
            Pckn::match_all(),
        ] {
            assert!(voices.note(&mut out, address, event(EV_NOTE_OFF)));
        }
        let releases: Vec<_> = out
            .events()
            .iter()
            .map(|e| (e.offset, e.chan, e.key))
            .collect();
        assert_eq!(
            releases,
            [(17, 9, 69), (17, 9, 65), (17, 10, 69), (17, 2, 60)]
        );
        assert!(voices.0.is_empty());
    }

    #[test]
    fn pressure_preserves_channel_and_key_even_before_a_note() {
        let mut voices = Voices::new(true);
        let mut out = MidiOutput::new();
        out.begin(64);
        for key in [Match::All, Match::Specific(69u16)] {
            assert!(voices.note(
                &mut out,
                Pckn::new(0u8, 7u8, key, Match::All),
                event(EV_POLY_PRESSURE)
            ));
        }
        assert_eq!(
            out.events(),
            [
                shm::Event {
                    chan: 7,
                    ..event(EV_CHANNEL_PRESSURE)
                },
                shm::Event {
                    chan: 7,
                    key: 69,
                    ..event(EV_POLY_PRESSURE)
                }
            ]
        );
    }

    #[test]
    fn wildcard_releases_are_atomic_and_retire_only_delivered_attacks() {
        let mut voices = Voices::new(true);
        let mut out = MidiOutput::new();
        out.begin(64);
        for key in [60u8, 64] {
            assert!(voices.note(
                &mut out,
                Pckn::new(0u8, 9u8, key, Match::All),
                event(EV_NOTE_ON)
            ));
        }
        out.begin(64);
        for _ in 1..shm::MAX_EVENTS {
            assert!(voices.raw(&mut out, event(EV_NOTE_OFF)));
        }
        assert!(!voices.note(&mut out, Pckn::match_all(), event(EV_NOTE_OFF)));
        assert_eq!(out.events().len(), shm::MAX_EVENTS - 1);
        assert!(voices.raw(
            &mut out,
            shm::Event {
                chan: 4,
                key: 61,
                ..event(EV_NOTE_ON)
            }
        ));
        assert!(voices.raw(&mut out, event(EV_NOTE_OFF)));
        out.begin(64);
        assert!(voices.note(&mut out, Pckn::match_all(), event(EV_NOTE_OFF)));
        assert_eq!(out.events().len(), 2);
        assert!(out.events().iter().all(|e| e.chan == 9));
    }
}

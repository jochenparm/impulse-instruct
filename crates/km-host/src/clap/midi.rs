//! Separate generated notes from parameter edits on the process output bus.
use super::*;
use crate::midi_output::MidiOutput;

pub(super) struct ProcessEvents<'a> {
    pub edits: Edits<'a>,
    pub midi: &'a mut MidiOutput,
}

impl OutputEventBuffer for ProcessEvents<'_> {
    fn try_push(&mut self, event: &UnknownEvent) -> Result<(), TryPushError> {
        if !self.midi.enabled() {
            return self.edits.try_push(event);
        }
        let offset = event.header().time();
        let (kind, address, value) = match event.as_core_event() {
            Some(CoreEventSpace::Midi(e)) => {
                return self
                    .midi
                    .midi(offset, &e.data())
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
        let Some(&key) = address.key.as_specific() else {
            return Err(TryPushError::new());
        };
        let chan = address.channel.as_specific().copied().unwrap_or(0);
        self.midi
            .push(shm::Event {
                offset,
                kind,
                chan: chan.try_into().map_err(|_| TryPushError::new())?,
                key: key.try_into().map_err(|_| TryPushError::new())?,
                value: value.clamp(0., 1.),
                ..Default::default()
            })
            .then_some(())
            .ok_or_else(TryPushError::new)
    }
}

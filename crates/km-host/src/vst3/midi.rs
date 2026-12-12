//! Decode the first VST3 event output bus.
use crate::midi_output::MidiOutput;
use km_ipc::shm::{EV_NOTE_OFF, EV_NOTE_ON, EV_POLY_PRESSURE};
use vst3::Steinberg::Vst::ControllerNumbers_ as cc;
use vst3::Steinberg::Vst::Event;
use vst3::Steinberg::Vst::Event_::EventTypes_ as kind;

pub(super) fn emit(midi: &mut MidiOutput, event: Event) {
    if event.busIndex != 0 || event.sampleOffset < 0 {
        return;
    }
    let offset = event.sampleOffset as u32;
    // SAFETY: the event type selects a numeric union member. Pointer events
    // and unsupported types are ignored.
    let (kind, channel, pitch, value) = unsafe {
        match u32::from(event.r#type) {
            kind::kNoteOnEvent => {
                let e = event.__field0.noteOn;
                (EV_NOTE_ON, e.channel, e.pitch, e.velocity)
            }
            kind::kNoteOffEvent => {
                let e = event.__field0.noteOff;
                (EV_NOTE_OFF, e.channel, e.pitch, e.velocity)
            }
            kind::kPolyPressureEvent => {
                let e = event.__field0.polyPressure;
                (EV_POLY_PRESSURE, e.channel, e.pitch, e.pressure)
            }
            kind::kLegacyMIDICCOutEvent => {
                let e = event.__field0.midiCCOut;
                let ch = e.channel as u8;
                if ch > 15 {
                    return;
                }
                let (a, b) = (e.value as u8, e.value2 as u8);
                let bytes = match u32::from(e.controlNumber) {
                    0..=127 => [0xb0 | ch, e.controlNumber, a],
                    cc::kAfterTouch => [0xd0 | ch, a, 0],
                    cc::kPitchBend => [0xe0 | ch, a, b],
                    cc::kCtrlProgramChange => [0xc0 | ch, a, 0],
                    cc::kCtrlPolyPressure => [0xa0 | ch, a, b],
                    _ => return,
                };
                midi.midi(offset, &bytes);
                return;
            }
            _ => return,
        }
    };
    if let (Ok(chan), Ok(key)) = (channel.try_into(), pitch.try_into()) {
        midi.push(km_ipc::shm::Event {
            offset,
            kind,
            chan,
            key,
            value: f64::from(value.clamp(0., 1.)),
            ..Default::default()
        });
    }
}

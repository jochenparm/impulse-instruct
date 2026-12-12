//! A CLAP note effect with no audio ports.
use clack_extensions::note_ports::{
    NoteDialect, NoteDialects, NotePortInfo, NotePortInfoWriter, PluginNotePorts,
    PluginNotePortsImpl,
};
use clack_plugin::events::spaces::CoreEventSpace;
use clack_plugin::plugin::features::NOTE_EFFECT;
use clack_plugin::prelude::*;

pub struct Octave;

impl Plugin for Octave {
    type AudioProcessor<'a> = Octave;
    type Shared<'a> = ();
    type MainThread<'a> = Octave;

    fn declare_extensions(builder: &mut PluginExtensions<Self>, _shared: Option<&()>) {
        builder.register::<PluginNotePorts>();
    }
}

impl DefaultPluginFactory for Octave {
    fn get_descriptor() -> PluginDescriptor {
        PluginDescriptor::new("kapellmeister.test.octave", "KM Test Octave")
            .with_features([NOTE_EFFECT])
    }

    fn new_shared(_host: HostSharedHandle<'_>) -> Result<(), PluginError> {
        Ok(())
    }

    fn new_main_thread<'a>(_: HostMainThreadHandle<'a>, _: &'a ()) -> Result<Octave, PluginError> {
        Ok(Octave)
    }
}

impl PluginMainThread<'_, ()> for Octave {}

impl PluginNotePortsImpl for Octave {
    fn count(&self, _: bool) -> u32 {
        1
    }

    fn get(&self, index: u32, _: bool, writer: &mut NotePortInfoWriter) {
        if index == 0 {
            writer.set(&NotePortInfo {
                id: ClapId::new(0),
                name: b"notes",
                supported_dialects: NoteDialects::CLAP,
                preferred_dialect: Some(NoteDialect::Clap),
            });
        }
    }
}

impl<'a> PluginAudioProcessor<'a, (), Octave> for Octave {
    fn activate(
        _: HostAudioProcessorHandle<'a>,
        _: &Octave,
        _: &'a (),
        _: PluginAudioConfiguration,
    ) -> Result<Self, PluginError> {
        Ok(Octave)
    }

    fn process(
        &mut self,
        _: Process,
        audio: Audio,
        events: Events,
    ) -> Result<ProcessStatus, PluginError> {
        for event in events.input {
            if event.header().time() >= audio.frames_count() {
                return Err(PluginError::Message("event beyond block"));
            }
            match event.as_core_event() {
                Some(CoreEventSpace::NoteOn(e)) => {
                    if let Some(&key @ 0..=115) = e.pckn().key.as_specific() {
                        let _ = events.output.try_push(e.with_key((key + 12).into()));
                    }
                }
                Some(CoreEventSpace::NoteOff(e)) => {
                    if let Some(&key @ 0..=115) = e.pckn().key.as_specific() {
                        let _ = events.output.try_push(e.with_key((key + 12).into()));
                    }
                }
                Some(CoreEventSpace::NoteExpression(e)) => match e.pckn().key.as_specific() {
                    Some(&key @ 0..=115) => {
                        let _ = events.output.try_push(e.with_key((key + 12).into()));
                    }
                    None => {
                        let _ = events.output.try_push(e);
                    }
                    _ => {}
                },
                Some(CoreEventSpace::Midi(e)) => {
                    let _ = events.output.try_push(e);
                }
                _ => {}
            }
        }
        Ok(ProcessStatus::Continue)
    }
}

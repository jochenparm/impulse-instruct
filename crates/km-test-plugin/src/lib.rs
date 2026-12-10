//! KM Test Sine: a tiny CLAP instrument for the plugin-host tests.
//!
//! A note is a cosine without an envelope that starts at phase 0 on the exact
//! frame of its note-on, so a test can predict every sample.

use std::f64::consts::TAU;
use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use clack_extensions::audio_ports::{
    AudioPortFlags, AudioPortInfo, AudioPortInfoWriter, AudioPortType, PluginAudioPorts,
    PluginAudioPortsImpl,
};
use clack_extensions::note_ports::{
    NoteDialect, NoteDialects, NotePortInfo, NotePortInfoWriter, PluginNotePorts,
    PluginNotePortsImpl,
};
use clack_extensions::params::{
    ParamDisplayWriter, ParamInfo, ParamInfoFlags, ParamInfoWriter, PluginAudioProcessorParams,
    PluginMainThreadParams, PluginParams,
};
use clack_extensions::state::{PluginState, PluginStateImpl};
use clack_plugin::events::spaces::CoreEventSpace;
use clack_plugin::plugin::features::{INSTRUMENT, STEREO, SYNTHESIZER};
use clack_plugin::prelude::*;
use clack_plugin::stream::{InputStream, OutputStream};
use clack_plugin::utils::Cookie;

struct Param {
    name: &'static [u8],
    min: f64,
    max: f64,
    default: f64,
    stepped: bool,
}

/// Parameter `i` has the CLAP id `i + 1`.
const PARAMS: [Param; 2] = [
    Param {
        name: b"gain",
        min: 0.0,
        max: 1.0,
        default: 0.5,
        stepped: false,
    },
    Param {
        name: b"octave",
        min: -2.0,
        max: 2.0,
        default: 0.0,
        stepped: true,
    },
];
const GAIN: usize = 0;
const OCTAVE: usize = 1;
const MAX_VOICES: usize = 16;

/// The parameter values (as `f64` bits): written by events on the audio
/// thread or by a flush or a state load on the main thread, read by both.
pub struct Shared {
    values: [AtomicU64; PARAMS.len()],
}

impl Shared {
    fn get(&self, index: usize) -> f64 {
        f64::from_bits(self.values[index].load(Relaxed))
    }

    /// Set the parameter with CLAP id `id`, limited to its range.  An
    /// unknown id is ignored.
    fn set(&self, id: u32, value: f64) {
        let index = id.wrapping_sub(1) as usize;
        let Some(param) = PARAMS.get(index) else {
            return;
        };
        let value = if param.stepped { value.round() } else { value };
        let value = value.clamp(param.min, param.max);
        self.values[index].store(value.to_bits(), Relaxed);
    }

    fn apply(&self, events: &InputEvents) {
        for event in events {
            if let Some(CoreEventSpace::ParamValue(e)) = event.as_core_event()
                && let Some(id) = e.param_id()
            {
                self.set(id.get(), e.value());
            }
        }
    }
}

impl PluginShared<'_> for Shared {}

pub struct Sine;

impl Plugin for Sine {
    type AudioProcessor<'a> = Processor<'a>;
    type Shared<'a> = Shared;
    type MainThread<'a> = MainThread<'a>;

    fn declare_extensions(builder: &mut PluginExtensions<Self>, _shared: Option<&Shared>) {
        builder
            .register::<PluginAudioPorts>()
            .register::<PluginNotePorts>()
            .register::<PluginParams>()
            .register::<PluginState>();
    }
}

impl DefaultPluginFactory for Sine {
    fn get_descriptor() -> PluginDescriptor {
        PluginDescriptor::new("kapellmeister.test.sine", "KM Test Sine")
            .with_vendor("Kapellmeister")
            .with_version(env!("CARGO_PKG_VERSION"))
            .with_features([INSTRUMENT, SYNTHESIZER, STEREO])
    }

    fn new_shared(_host: HostSharedHandle<'_>) -> Result<Shared, PluginError> {
        Ok(Shared {
            values: PARAMS
                .each_ref()
                .map(|p| AtomicU64::new(p.default.to_bits())),
        })
    }

    fn new_main_thread<'a>(
        _host: HostMainThreadHandle<'a>,
        shared: &'a Shared,
    ) -> Result<MainThread<'a>, PluginError> {
        Ok(MainThread { shared })
    }
}

pub struct MainThread<'a> {
    shared: &'a Shared,
}

impl<'a> PluginMainThread<'a, Shared> for MainThread<'a> {}

impl PluginAudioPortsImpl for MainThread<'_> {
    fn count(&self, is_input: bool) -> u32 {
        u32::from(!is_input)
    }

    fn get(&self, index: u32, is_input: bool, writer: &mut AudioPortInfoWriter) {
        if !is_input && index == 0 {
            writer.set(&AudioPortInfo {
                id: ClapId::new(0),
                name: b"main",
                channel_count: 2,
                flags: AudioPortFlags::IS_MAIN,
                port_type: Some(AudioPortType::STEREO),
                in_place_pair: None,
            });
        }
    }
}

impl PluginNotePortsImpl for MainThread<'_> {
    fn count(&self, is_input: bool) -> u32 {
        u32::from(is_input)
    }

    fn get(&self, index: u32, is_input: bool, writer: &mut NotePortInfoWriter) {
        if is_input && index == 0 {
            writer.set(&NotePortInfo {
                id: ClapId::new(0),
                name: b"notes",
                supported_dialects: NoteDialects::CLAP,
                preferred_dialect: Some(NoteDialect::Clap),
            });
        }
    }
}

impl PluginMainThreadParams for MainThread<'_> {
    fn count(&self) -> u32 {
        PARAMS.len() as u32
    }

    fn get_info(&self, param_index: u32, info: &mut ParamInfoWriter) {
        let Some(param) = PARAMS.get(param_index as usize) else {
            return;
        };
        let mut flags = ParamInfoFlags::IS_AUTOMATABLE;
        flags.set(ParamInfoFlags::IS_STEPPED, param.stepped);
        info.set(&ParamInfo {
            id: ClapId::new(param_index + 1),
            flags,
            cookie: Cookie::empty(),
            name: param.name,
            module: b"",
            min_value: param.min,
            max_value: param.max,
            default_value: param.default,
        });
    }

    fn get_value(&self, param_id: ClapId) -> Option<f64> {
        let index = param_id.get().wrapping_sub(1) as usize;
        (index < PARAMS.len()).then(|| self.shared.get(index))
    }

    fn value_to_text(
        &self,
        param_id: ClapId,
        value: f64,
        writer: &mut ParamDisplayWriter,
    ) -> std::fmt::Result {
        match PARAMS.get(param_id.get().wrapping_sub(1) as usize) {
            Some(param) if param.stepped => write!(writer, "{value:+.0}"),
            Some(_) => write!(writer, "{value:.2}"),
            None => Err(std::fmt::Error),
        }
    }

    fn text_to_value(&self, _param_id: ClapId, text: &std::ffi::CStr) -> Option<f64> {
        text.to_str().ok()?.trim().parse().ok()
    }

    fn flush(&self, input: &InputEvents, _output: &mut OutputEvents) {
        self.shared.apply(input);
    }
}

impl PluginStateImpl for MainThread<'_> {
    fn save(&self, output: &mut OutputStream) -> Result<(), PluginError> {
        for index in 0..PARAMS.len() {
            output.write_all(&self.shared.get(index).to_le_bytes())?;
        }
        Ok(())
    }

    fn load(&self, input: &mut InputStream) -> Result<(), PluginError> {
        let mut bytes = Vec::new();
        input.read_to_end(&mut bytes)?;
        if bytes.len() != 8 * PARAMS.len() {
            return Err(PluginError::Message("state is not 16 bytes"));
        }
        for (index, value) in bytes.as_chunks::<8>().0.iter().enumerate() {
            self.shared
                .set(index as u32 + 1, f64::from_le_bytes(*value));
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Voice {
    pckn: Pckn,
    key: f64,
    velocity: f64,
    phase: f64,
}

pub struct Processor<'a> {
    shared: &'a Shared,
    sample_rate: f64,
    voices: [Option<Voice>; MAX_VOICES],
}

impl Processor<'_> {
    fn event(&mut self, event: &UnknownEvent) {
        match event.as_core_event() {
            Some(CoreEventSpace::NoteOn(e)) => {
                let free = self.voices.iter_mut().find(|v| v.is_none());
                if let (Some(&key), Some(voice)) = (e.key().as_specific(), free) {
                    *voice = Some(Voice {
                        pckn: e.pckn(),
                        key: f64::from(key),
                        velocity: e.velocity(),
                        phase: 0.0,
                    });
                }
            }
            Some(CoreEventSpace::NoteOff(e)) => {
                for voice in &mut self.voices {
                    if voice.is_some_and(|v| e.pckn().matches(&v.pckn)) {
                        *voice = None;
                    }
                }
            }
            Some(CoreEventSpace::ParamValue(e)) => {
                if let Some(id) = e.param_id() {
                    self.shared.set(id.get(), e.value());
                }
            }
            _ => {}
        }
    }

    /// Render the stretch between two events, during which nothing changes.
    fn render(&mut self, out: &mut [f32]) {
        let (gain, octave) = (self.shared.get(GAIN), self.shared.get(OCTAVE));
        out.fill(0.0);
        for voice in self.voices.iter_mut().flatten() {
            let frequency = 440.0 * 2f64.powf((voice.key - 69.0 + 12.0 * octave) / 12.0);
            let step = TAU * frequency / self.sample_rate;
            for sample in out.iter_mut() {
                *sample += (gain * voice.velocity * voice.phase.cos()) as f32;
                voice.phase += step;
            }
        }
    }
}

impl<'a> PluginAudioProcessor<'a, Shared, MainThread<'a>> for Processor<'a> {
    fn activate(
        _host: HostAudioProcessorHandle<'a>,
        _main_thread: &MainThread<'a>,
        shared: &'a Shared,
        audio_config: PluginAudioConfiguration,
    ) -> Result<Self, PluginError> {
        Ok(Processor {
            shared,
            sample_rate: audio_config.sample_rate,
            voices: [None; MAX_VOICES],
        })
    }

    fn process(
        &mut self,
        _process: Process,
        mut audio: Audio,
        events: Events,
    ) -> Result<ProcessStatus, PluginError> {
        let mut port = audio
            .output_port(0)
            .ok_or(PluginError::Message("no output port"))?;
        let mut channels = port
            .channels()?
            .into_f32()
            .ok_or(PluginError::Message("output is not 32-bit"))?;
        let mut channels = channels.iter_mut();
        let left = channels
            .next()
            .ok_or(PluginError::Message("no output channel"))?;
        let frames = left.len();
        for batch in events.input.batch() {
            for event in batch.events() {
                self.event(event);
            }
            // A host's event times are not trusted to be in the block.
            let start = batch.first_sample().min(frames);
            let end = batch.next_batch_first_sample().unwrap_or(frames);
            self.render(&mut left[start..end.clamp(start, frames)]);
        }
        for other in channels {
            other.copy_from_slice(left);
        }
        Ok(ProcessStatus::Continue)
    }
}

impl PluginAudioProcessorParams for Processor<'_> {
    fn flush(&mut self, input: &InputEvents, _output: &mut OutputEvents) {
        self.shared.apply(input);
    }
}

clack_export_entry!(SinglePluginEntry<Sine>);

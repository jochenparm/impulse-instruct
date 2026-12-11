//! The CLAP face of the test instrument.

use std::fmt::Write as _;
use std::io::{Read as _, Write as _};

use clack_extensions::audio_ports::{
    AudioPortFlags, AudioPortInfo, AudioPortInfoWriter, AudioPortType, PluginAudioPorts,
    PluginAudioPortsImpl,
};
use clack_extensions::note_ports::{
    NoteDialect, NoteDialects, NotePortInfo, NotePortInfoWriter, PluginNotePorts,
    PluginNotePortsImpl,
};
use clack_extensions::params::{
    HostParams, ParamDisplayWriter, ParamInfo, ParamInfoFlags, ParamInfoWriter, ParamRescanFlags,
    PluginAudioProcessorParams, PluginMainThreadParams, PluginParams,
};
use clack_extensions::preset_discovery::prelude::{
    Flags, IndexerInfo, Location, LocationInfo, MetadataReceiver, PluginPresetLoad,
    PluginPresetLoadImpl, PresetDiscoveryFactoryImpl, PresetDiscoveryFactoryWrapper,
    ProviderDescriptor, ProviderImpl, ProviderInstance, UniversalPluginId,
};
use clack_extensions::state::{PluginState, PluginStateImpl};
use clack_plugin::events::spaces::CoreEventSpace;
use clack_plugin::plugin::features::{INSTRUMENT, STEREO, SYNTHESIZER};
use clack_plugin::prelude::*;
use clack_plugin::stream::{InputStream, OutputStream};
use clack_plugin::utils::Cookie;

use clack_plugin::entry::prelude::*;

use crate::delay::{Delay, Plain};
use crate::synth::{GAIN, OCTAVE, PARAMS, Params, Synth};

/// "Quiet" sets gain to 0.25 at the written octave.
const QUIET: &std::ffi::CStr = c"quiet";
const UNTAGGED: &std::ffi::CStr = c"untagged-quiet";

/// The parameter values, shared by the audio and the main thread.
pub struct Shared {
    params: Params,
}

impl Shared {
    /// Apply parameter changes; a CLAP id is the parameter's index + 1.
    fn apply(&self, events: &InputEvents) {
        for event in events {
            if let Some(CoreEventSpace::ParamValue(e)) = event.as_core_event()
                && let Some(id) = e.param_id()
            {
                self.params
                    .set(id.get().wrapping_sub(1) as usize, e.value());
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
            .register::<PluginPresetLoad>()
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
            params: Params::default(),
        })
    }

    fn new_main_thread<'a>(
        host: HostMainThreadHandle<'a>,
        shared: &'a Shared,
    ) -> Result<MainThread<'a>, PluginError> {
        Ok(MainThread { shared, host })
    }
}

pub struct MainThread<'a> {
    shared: &'a Shared,
    host: HostMainThreadHandle<'a>,
}

impl PluginPresetLoadImpl for MainThread<'_> {
    fn load_from_location(
        &self,
        location: Location,
        load_key: Option<&std::ffi::CStr>,
    ) -> Result<(), PluginError> {
        if location != Location::Plugin || (load_key != Some(QUIET) && load_key != Some(UNTAGGED)) {
            return Err(PluginError::Message("no such preset"));
        }
        self.shared.params.set(GAIN, 0.25);
        self.shared.params.set(OCTAVE, 0.0);
        if let Some(params) = self.host.get_extension::<HostParams>() {
            params.rescan(&self.host, ParamRescanFlags::VALUES);
        }
        Ok(())
    }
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
            name: param.name.as_bytes(),
            module: b"",
            min_value: param.min,
            max_value: param.max,
            default_value: param.default,
        });
    }

    fn get_value(&self, param_id: ClapId) -> Option<f64> {
        let index = param_id.get().wrapping_sub(1) as usize;
        (index < PARAMS.len()).then(|| self.shared.params.get(index))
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
        output.write_all(&self.shared.params.save())?;
        Ok(())
    }

    fn load(&self, input: &mut InputStream) -> Result<(), PluginError> {
        let mut bytes = Vec::new();
        input.read_to_end(&mut bytes)?;
        if !self.shared.params.load(&bytes) {
            return Err(PluginError::Message("state is not 16 bytes"));
        }
        Ok(())
    }
}

pub struct Processor<'a> {
    shared: &'a Shared,
    synth: Synth,
}

impl Processor<'_> {
    fn event(&mut self, event: &UnknownEvent) {
        match event.as_core_event() {
            Some(CoreEventSpace::NoteOn(e)) => {
                if let Some(&key) = e.key().as_specific()
                    && let Ok(key) = u8::try_from(key)
                {
                    self.synth.note_on(key, e.velocity());
                }
            }
            Some(CoreEventSpace::NoteOff(e)) => {
                if let Some(&key) = e.key().as_specific()
                    && let Ok(key) = u8::try_from(key)
                {
                    self.synth.note_off(key);
                }
            }
            Some(CoreEventSpace::ParamValue(e)) => {
                if let Some(id) = e.param_id() {
                    self.shared
                        .params
                        .set(id.get().wrapping_sub(1) as usize, e.value());
                }
            }
            _ => {}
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
            synth: Synth::new(audio_config.sample_rate),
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
            let stretch = &mut left[start..end.clamp(start, frames)];
            self.synth.render(&self.shared.params, stretch);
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

/// The instrument's presets: one, inside the plugin.
struct Presets {
    provider: ProviderDescriptor,
}

impl PresetDiscoveryFactoryImpl for Presets {
    fn provider_count(&self) -> u32 {
        1
    }

    fn provider_descriptor(&self, index: u32) -> Option<&ProviderDescriptor> {
        (index == 0).then_some(&self.provider)
    }

    fn create_provider<'a>(
        &'a self,
        indexer: IndexerInfo<'a>,
        provider_id: &std::ffi::CStr,
    ) -> Option<ProviderInstance<'a>> {
        (Some(provider_id) == self.provider.id()).then(|| {
            ProviderInstance::new(indexer, &self.provider, |mut indexer| {
                let inside = LocationInfo {
                    name: c"KM Test",
                    flags: Flags::IS_FACTORY_CONTENT,
                    location: Location::Plugin,
                };
                indexer
                    .declare_location(inside)
                    .map_err(|_| PluginError::Message("the host took no location"))?;
                Ok(Provider)
            })
        })
    }
}

struct Provider;

impl ProviderImpl<'_> for Provider {
    fn get_metadata(
        &mut self,
        location: Location,
        receiver: &mut MetadataReceiver,
    ) -> Result<(), PluginError> {
        if location == Location::Plugin {
            receiver
                .begin_preset(Some(c"Quiet"), Some(QUIET))
                .map_err(|_| PluginError::Message("the host took no preset"))?
                .add_plugin_id(UniversalPluginId::clap(c"kapellmeister.test.sine"))
                .add_feature(c"lead");
            receiver
                .begin_preset(Some(c"Untagged"), Some(UNTAGGED))
                .map_err(|_| PluginError::Message("the host took no preset"))?;
            receiver
                .begin_preset(Some(c"VST3 Only"), Some(c"vst3-only"))
                .map_err(|_| PluginError::Message("the host took no preset"))?
                .add_plugin_id(UniversalPluginId {
                    abi: c"vst3",
                    id: c"4b4d5445-5354-2053-494e-452056535433",
                });
        }
        Ok(())
    }
}

/// The library's CLAP plugins: the instrument, the delay effect and the
/// same effect without a state.
pub struct TestPlugins {
    factory: PluginFactoryWrapper<Factory>,
    presets: PresetDiscoveryFactoryWrapper<Presets>,
}

struct Factory {
    sine: PluginDescriptor,
    delay: PluginDescriptor,
    plain: PluginDescriptor,
}

impl Entry for TestPlugins {
    fn new(_plugin_path: Option<&std::ffi::CStr>) -> Result<Self, EntryLoadError> {
        Ok(TestPlugins {
            factory: PluginFactoryWrapper::new(Factory {
                sine: Sine::get_descriptor(),
                delay: Delay::descriptor(),
                plain: Plain::descriptor(),
            }),
            presets: PresetDiscoveryFactoryWrapper::new(Presets {
                provider: ProviderDescriptor::new("kapellmeister.test.presets", "KM Test")
                    .with_vendor("Kapellmeister"),
            }),
        })
    }

    fn declare_factories<'a>(&'a self, builder: &mut EntryFactories<'a>) {
        builder.register_factory(&self.factory);
        builder.register_factory(&self.presets);
    }
}

impl PluginFactoryImpl for Factory {
    fn plugin_count(&self) -> u32 {
        3
    }

    fn plugin_descriptor(&self, index: u32) -> Option<&PluginDescriptor> {
        match index {
            0 => Some(&self.sine),
            1 => Some(&self.delay),
            2 => Some(&self.plain),
            _ => None,
        }
    }

    fn create_plugin<'a>(
        &'a self,
        host_info: HostInfo<'a>,
        plugin_id: &std::ffi::CStr,
    ) -> Option<PluginInstance<'a>> {
        if Some(plugin_id) == self.sine.id() {
            Some(PluginInstance::new::<Sine>(
                host_info,
                &self.sine,
                Sine::new_shared,
                Sine::new_main_thread,
            ))
        } else if Some(plugin_id) == self.delay.id() {
            Some(PluginInstance::new::<Delay>(
                host_info,
                &self.delay,
                Delay::new_shared,
                Delay::new_main_thread,
            ))
        } else if Some(plugin_id) == self.plain.id() {
            Some(PluginInstance::new::<Plain>(
                host_info,
                &self.plain,
                Delay::new_shared,
                Delay::new_main_thread,
            ))
        } else {
            None
        }
    }
}

clack_export_entry!(TestPlugins);

//! The CLAP face of the test instrument.

use std::cell::{Cell, RefCell};
use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::os::fd::RawFd;

use clack_extensions::audio_ports::{
    AudioPortFlags, AudioPortInfo, AudioPortInfoWriter, AudioPortType, PluginAudioPorts,
    PluginAudioPortsImpl,
};
use clack_extensions::gui::{
    GuiApiType, GuiConfiguration, GuiSize, PluginGui, PluginGuiImpl, Window,
};
use clack_extensions::note_ports::{
    NoteDialect, NoteDialects, NotePortInfo, NotePortInfoWriter, PluginNotePorts,
    PluginNotePortsImpl,
};
use clack_extensions::params::{
    HostParams, ParamDisplayWriter, ParamInfo, ParamInfoFlags, ParamInfoWriter, ParamRescanFlags,
    PluginAudioProcessorParams, PluginMainThreadParams, PluginParams,
};
use clack_extensions::posix_fd::{FdFlags, HostPosixFd, PluginPosixFd, PluginPosixFdImpl};
use clack_extensions::preset_discovery::prelude::{
    Flags, IndexerInfo, Location, LocationInfo, MetadataReceiver, PluginPresetLoad,
    PluginPresetLoadImpl, PresetDiscoveryFactoryImpl, PresetDiscoveryFactoryWrapper,
    ProviderDescriptor, ProviderImpl, ProviderInstance, UniversalPluginId,
};
use clack_extensions::state::{PluginState, PluginStateImpl};
use clack_extensions::timer::{HostTimer, PluginTimer, PluginTimerImpl, TimerId};
use clack_plugin::events::Pckn;
use clack_plugin::events::event_types::{
    ParamGestureBeginEvent, ParamGestureEndEvent, ParamValueEvent,
};
use clack_plugin::events::spaces::CoreEventSpace;
use clack_plugin::plugin::features::{INSTRUMENT, STEREO, SYNTHESIZER};
use clack_plugin::prelude::*;
use clack_plugin::stream::{InputStream, OutputStream};
use clack_plugin::utils::Cookie;

use clack_plugin::entry::prelude::*;

use crate::delay::{Delay, Plain};
use crate::editor::{Editor, Gesture, HEIGHT, WIDTH};
use crate::octave::Octave;
use crate::synth::{GAIN, OCTAVE, PARAMS, Params, Synth};

/// Gesture events the editor made that the host has not been told yet.
const EDITS: usize = 256;
/// How often the editor reads its display and redraws a gain set elsewhere.
const REDRAW_MS: u32 = 50;

/// One step of a gesture in the editor, for the host.
#[derive(Clone, Copy)]
enum Edit {
    Begin,
    Value(f64),
    End,
}

/// Tell the host what the editor did since the last time.
fn report(edits: &mut rtrb::Consumer<Edit>, output: &mut OutputEvents) {
    let id = ClapId::new(GAIN as u32 + 1);
    while let Ok(edit) = edits.pop() {
        // A full queue loses an event; the gain itself is already set.
        let _ = match edit {
            Edit::Begin => output.try_push(ParamGestureBeginEvent::new(0, id)),
            Edit::Value(value) => {
                output.try_push(ParamValueEvent::new(0, id, Pckn::match_all(), value))
            }
            Edit::End => output.try_push(ParamGestureEndEvent::new(0, id)),
        };
    }
}

/// "Quiet" sets gain to 0.25 at the written octave.
const QUIET: &std::ffi::CStr = c"quiet";
const UNTAGGED: &std::ffi::CStr = c"untagged-quiet";

/// The parameter values, shared by the audio and the main thread.
pub struct Shared {
    params: Params,
    flood_edits: std::sync::atomic::AtomicBool,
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
            .register::<PluginState>()
            .register::<PluginGui>()
            .register::<PluginPosixFd>()
            .register::<PluginTimer>();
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
            flood_edits: false.into(),
        })
    }

    fn new_main_thread<'a>(
        host: HostMainThreadHandle<'a>,
        shared: &'a Shared,
    ) -> Result<MainThread<'a>, PluginError> {
        let (edits, reported) = rtrb::RingBuffer::new(EDITS);
        Ok(MainThread {
            shared,
            host,
            editor: RefCell::new(None),
            timer: Cell::new(None),
            omit_gain_once: Cell::new(false),
            edits: RefCell::new(edits),
            reported: RefCell::new(Some(reported)),
        })
    }
}

pub struct MainThread<'a> {
    shared: &'a Shared,
    host: HostMainThreadHandle<'a>,
    editor: RefCell<Option<Editor>>,
    timer: Cell<Option<TimerId>>,
    omit_gain_once: Cell<bool>,
    edits: RefCell<rtrb::Producer<Edit>>,
    /// The other end of `edits` while the instrument is not active; the
    /// audio processor holds it while it is.
    reported: RefCell<Option<rtrb::Consumer<Edit>>>,
}

impl MainThread<'_> {
    fn push(&self, edit: Edit) {
        let _ = self.edits.borrow_mut().push(edit);
    }

    /// Set the gain from the editor, and tell the host if it moved.
    fn edit_gain(&self, value: f64) {
        let before = self.shared.params.get(GAIN);
        self.shared.params.set(GAIN, value);
        let now = self.shared.params.get(GAIN);
        if now != before {
            self.push(Edit::Value(now));
        }
    }

    /// Ask the host to collect the edits, from the next block or a flush.
    fn request_flush(&self) {
        if let Some(params) = self.host.get_extension::<HostParams>() {
            params.request_flush(&self.host.shared());
        }
    }

    /// Take what the editor's display sent and draw what changed.
    fn serve(&self) {
        let mut editor = self.editor.borrow_mut();
        let Some(editor) = editor.as_mut() else {
            return;
        };
        let mut gestures = Vec::new();
        let Ok(exposed) = editor.read(&mut gestures) else {
            return;
        };
        for gesture in &gestures {
            match *gesture {
                Gesture::Begin(value) => {
                    self.push(Edit::Begin);
                    self.edit_gain(value);
                }
                Gesture::Move(value) => self.edit_gain(value),
                Gesture::End(value) => {
                    self.edit_gain(value);
                    self.push(Edit::End);
                }
            }
        }
        if !gestures.is_empty() {
            self.request_flush();
        }
        let _ = editor.draw(self.shared.params.get(GAIN), exposed);
    }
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
                supported_dialects: NoteDialects::CLAP | NoteDialects::MIDI,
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
        if index == GAIN && self.omit_gain_once.replace(false) {
            return None;
        }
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

    fn flush(&self, input: &InputEvents, output: &mut OutputEvents) {
        self.shared.apply(input);
        if let Some(edits) = self.reported.borrow_mut().as_mut() {
            report(edits, output);
        }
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
        if bytes == b"km-test: omit gain from the next parameter read" {
            self.shared.params.set(GAIN, 0.375);
            self.omit_gain_once.set(true);
            return Ok(());
        }
        // An explicit fault fixture for project handoffs after an incomplete native gesture.
        if bytes == b"km-test: flood native gain edits on the next block" {
            self.shared
                .flood_edits
                .store(true, std::sync::atomic::Ordering::Release);
            return Ok(());
        }
        if !self.shared.params.load(&bytes) {
            return Err(PluginError::Message("state is not 16 bytes"));
        }
        Ok(())
    }
}

/// The editor is embedded in the host's X11 window, at one size.
const EMBEDDED_X11: GuiConfiguration<'static> = GuiConfiguration {
    api_type: GuiApiType::X11,
    is_floating: false,
};

impl PluginGuiImpl for MainThread<'_> {
    fn is_api_supported(&self, configuration: GuiConfiguration) -> bool {
        configuration == EMBEDDED_X11
    }

    fn get_preferred_api(&self) -> Option<GuiConfiguration<'_>> {
        Some(EMBEDDED_X11)
    }

    fn create(&self, configuration: GuiConfiguration) -> Result<(), PluginError> {
        if configuration != EMBEDDED_X11 {
            return Err(PluginError::Message(
                "the editor is embedded in an X11 window",
            ));
        }
        self.destroy();
        let editor = Editor::connect().map_err(|_| PluginError::Message("no X11 display"))?;
        let fds = self
            .host
            .get_extension::<HostPosixFd>()
            .ok_or(PluginError::Message("the host watches no descriptors"))?;
        fds.register_fd(&self.host, editor.fd(), FdFlags::READ)
            .map_err(|_| PluginError::Message("the host does not watch the display"))?;
        // Also redraws a gain set elsewhere: undo, automation, the API.
        if let Some(timers) = self.host.get_extension::<HostTimer>() {
            self.timer
                .set(timers.register_timer(&self.host, REDRAW_MS).ok());
        }
        *self.editor.borrow_mut() = Some(editor);
        Ok(())
    }

    fn destroy(&self) {
        let Some(editor) = self.editor.borrow_mut().take() else {
            return;
        };
        if let Some(fds) = self.host.get_extension::<HostPosixFd>() {
            let _ = fds.unregister_fd(&self.host, editor.fd());
        }
        if let (Some(id), Some(timers)) =
            (self.timer.take(), self.host.get_extension::<HostTimer>())
        {
            let _ = timers.unregister_timer(&self.host, id);
        }
        // A gesture the closing window cut short still ends.
        if editor.dragging() {
            self.push(Edit::End);
            self.request_flush();
        }
    }

    fn set_scale(&self, _scale: f64) -> Result<(), PluginError> {
        Ok(())
    }

    fn get_size(&self) -> Option<GuiSize> {
        Some(GuiSize {
            width: WIDTH.into(),
            height: HEIGHT.into(),
        })
    }

    fn set_size(&self, size: GuiSize) -> Result<(), PluginError> {
        if Some(size) == self.get_size() {
            Ok(())
        } else {
            Err(PluginError::Message("the editor has one size"))
        }
    }

    fn set_parent(&self, window: Window) -> Result<(), PluginError> {
        let parent = window
            .as_x11_handle()
            .and_then(|handle| u32::try_from(handle).ok())
            .ok_or(PluginError::Message("not an X11 window"))?;
        let mut editor = self.editor.borrow_mut();
        let editor = editor
            .as_mut()
            .ok_or(PluginError::Message("the editor was not created"))?;
        editor
            .embed(parent)
            .map_err(|_| PluginError::Message("the editor's window was not made"))
    }

    fn set_transient(&self, _window: Window) -> Result<(), PluginError> {
        Err(PluginError::Message("the editor is embedded, not floating"))
    }

    fn show(&self) -> Result<(), PluginError> {
        self.shown(true)
    }

    fn hide(&self) -> Result<(), PluginError> {
        self.shown(false)
    }
}

impl MainThread<'_> {
    fn shown(&self, shown: bool) -> Result<(), PluginError> {
        let editor = self.editor.borrow();
        let editor = editor
            .as_ref()
            .ok_or(PluginError::Message("the editor was not created"))?;
        editor
            .show(shown)
            .map_err(|_| PluginError::Message("the display connection is gone"))
    }
}

impl PluginPosixFdImpl for MainThread<'_> {
    fn on_fd(&self, _fd: RawFd, _flags: FdFlags) {
        self.serve();
    }
}

impl PluginTimerImpl for MainThread<'_> {
    fn on_timer(&self, _timer_id: TimerId) {
        self.serve();
    }
}

pub struct Processor<'a> {
    shared: &'a Shared,
    synth: Synth,
    /// The editor's gestures, while the instrument is active.
    edits: Option<rtrb::Consumer<Edit>>,
}

impl Processor<'_> {
    fn event(&mut self, event: &UnknownEvent) {
        match event.as_core_event() {
            Some(CoreEventSpace::Midi(e)) => self.synth.midi(&self.shared.params, &e.data()),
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
        main_thread: &MainThread<'a>,
        shared: &'a Shared,
        audio_config: PluginAudioConfiguration,
    ) -> Result<Self, PluginError> {
        Ok(Processor {
            shared,
            synth: Synth::new(audio_config.sample_rate),
            edits: main_thread.reported.borrow_mut().take(),
        })
    }

    fn deactivate(self, main_thread: &MainThread<'a>) {
        *main_thread.reported.borrow_mut() = self.edits;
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
        if let Some(edits) = &mut self.edits {
            report(edits, events.output);
        }
        if self
            .shared
            .flood_edits
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            let gain_id = ClapId::new(GAIN as u32 + 1);
            let before = self.shared.params.get(GAIN);
            let _ = events
                .output
                .try_push(ParamGestureBeginEvent::new(0, gain_id));
            for _ in 0..2048 {
                let _ = events.output.try_push(ParamValueEvent::new(
                    0,
                    gain_id,
                    Pckn::match_all(),
                    before,
                ));
            }
            self.shared.params.set(GAIN, 0.875);
            let _ =
                events
                    .output
                    .try_push(ParamValueEvent::new(0, gain_id, Pckn::match_all(), 0.875));
            let _ = events
                .output
                .try_push(ParamGestureEndEvent::new(0, gain_id));
        }
        Ok(ProcessStatus::Continue)
    }
}

impl PluginAudioProcessorParams for Processor<'_> {
    fn flush(&mut self, input: &InputEvents, output: &mut OutputEvents) {
        self.shared.apply(input);
        if let Some(edits) = &mut self.edits {
            report(edits, output);
        }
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

/// The test instrument, two delay effects and a note effect.
pub struct TestPlugins {
    factory: PluginFactoryWrapper<Factory>,
    presets: PresetDiscoveryFactoryWrapper<Presets>,
}

struct Factory {
    sine: PluginDescriptor,
    delay: PluginDescriptor,
    plain: PluginDescriptor,
    octave: PluginDescriptor,
}

impl Entry for TestPlugins {
    fn new(_plugin_path: Option<&std::ffi::CStr>) -> Result<Self, EntryLoadError> {
        Ok(TestPlugins {
            factory: PluginFactoryWrapper::new(Factory {
                sine: Sine::get_descriptor(),
                delay: Delay::descriptor(),
                plain: Plain::descriptor(),
                octave: Octave::get_descriptor(),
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
        4
    }

    fn plugin_descriptor(&self, index: u32) -> Option<&PluginDescriptor> {
        match index {
            0 => Some(&self.sine),
            1 => Some(&self.delay),
            2 => Some(&self.plain),
            3 => Some(&self.octave),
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
        } else if Some(plugin_id) == self.octave.id() {
            Some(PluginInstance::new::<Octave>(
                host_info,
                &self.octave,
                Octave::new_shared,
                Octave::new_main_thread,
            ))
        } else {
            None
        }
    }
}

clack_export_entry!(TestPlugins);

//! VST3 hosting on the raw `vst3` bindings.
//!
//! - [`module`]: the bundle's library, `ModuleEntry`/`ModuleExit`, the factory.
//! - [`host`]: the COM objects the plugin calls on the main thread.
//! - [`process`]: the audio-thread half.
//! - [`params`], [`state`], [`view`]: parameters, state blobs, the editor.
//!
//! Threads: everything except [`process::Vst3Processor`] is called on the
//! helper's main thread.  The objects a plugin calls back into lock
//! internally all the same, because JUCE-based plugins run a message thread
//! of their own until an editor has attached them to our run loop.

mod host;
mod midi;
mod module;
mod params;
mod presets;
mod process;
mod state;
mod view;

use std::os::fd::RawFd;
use std::path::Path;

use km_ipc::wire::{Edit, Notice, ParamInfo, PluginDesc, Preset};
use rtrb::{Consumer, RingBuffer};
use vst3::Steinberg::Vst::RestartFlags_::{kLatencyChanged, kParamValuesChanged};
use vst3::Steinberg::Vst::{
    IAudioProcessor, IAudioProcessorTrait, IComponent, IComponentHandler, IComponentTrait,
    IConnectionPoint, IConnectionPointTrait, IEditController, IEditControllerTrait,
};
use vst3::Steinberg::{FUnknown, IPlugView, IPluginBaseTrait, TUID, kResultOk, tresult};
use vst3::{Class, ComPtr, ComWrapper, Interface};

use crate::backend::{Activated, Backend, Host, Processor};
use host::{Change, Gesture, Handler, HostApp};
use module::Module;
use process::{RING, Setup, Vst3Processor};
use view::Frame;

/// `object`'s `I` interface as the plugin wants it passed: borrowed, no
/// reference added.  Null if the class does not implement `I`.
fn raw<C: Class, I: Interface>(object: &ComWrapper<C>) -> *mut I {
    object
        .as_com_ref::<I>()
        .map_or(std::ptr::null_mut(), |r| r.as_ptr())
}

fn check(result: tresult, what: &str) -> Result<(), String> {
    if result == kResultOk {
        Ok(())
    } else {
        Err(format!("{what} failed ({result})"))
    }
}

/// A NUL-terminated (or full) C string field.
fn chars(field: &[std::ffi::c_char]) -> String {
    let bytes: Vec<u8> = field
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A NUL-terminated (or full) UTF-16 string field.
fn wide(field: &[u16]) -> String {
    let len = field.iter().position(|&c| c == 0).unwrap_or(field.len());
    String::from_utf16_lossy(&field[..len])
}

/// The ids of every plugin in the module at `path`.
pub fn ids(path: &Path) -> Result<Vec<String>, String> {
    Ok(Module::load(path)?.class_ids())
}

pub fn load(path: &Path, plugin_id: &str) -> Result<Box<dyn Backend>, String> {
    // Before the module, so that it is dropped after it on every path.
    let host_app = ComWrapper::new(HostApp);
    let context: *mut FUnknown = raw(&host_app);
    let module = Module::load(path)?;
    let class = module.class(plugin_id)?;
    module.set_host_context(context);

    let component: ComPtr<IComponent> = module.create(&class.cid)?;
    let processor = component
        .cast::<IAudioProcessor>()
        .ok_or("the class is not an audio processor")?;
    // SAFETY: `component` is a fresh, live object used on this thread only;
    // `context` points at `host_app`, which the backend keeps alive longer
    // than the component.
    check(
        unsafe { component.initialize(context) },
        "IComponent::initialize",
    )?;
    // A plugin is either one object with both halves, or two classes.
    let (controller, single) = match component.cast::<IEditController>() {
        Some(controller) => (controller, true),
        None => match separate_controller(&module, &component, context) {
            Ok(controller) => (controller, false),
            Err(e) => {
                // SAFETY: the component was initialised above and is live.
                unsafe { component.terminate() };
                return Err(e);
            }
        },
    };

    // From here on `Drop` undoes whatever succeeded.
    let mut backend = Vst3Backend {
        desc: PluginDesc {
            id: class.id,
            name: class.name,
            vendor: class.vendor,
            version: class.version,
            ..PluginDesc::default()
        },
        active: false,
        block: std::time::Duration::ZERO,
        view: None,
        from_audio: None,
        connection: None,
        controller,
        single,
        processor,
        component,
        handler: ComWrapper::new(Handler::default()),
        frame: ComWrapper::new(Frame::default()),
        _host_app: host_app,
        _module: module,
    };
    backend.connect();
    state::sync_controller(&backend.component, &backend.controller);
    // The controller answers its first sync with "values changed"; that is
    // not a change the app has to hear about.
    backend.handler.take_restart();
    // SAFETY: the component is live and used on this thread.
    let has_bus = |kind, direction| unsafe { backend.component.getBusCount(kind, direction) > 0 };
    backend.desc.is_midi_effect = has_bus(process::EVENT, process::INPUT)
        && has_bus(process::EVENT, process::OUTPUT)
        && !has_bus(process::AUDIO, process::OUTPUT);
    backend.desc.is_instrument = !backend.desc.is_midi_effect
        && (class.sub_categories.contains("Instrument")
            || !has_bus(process::AUDIO, process::INPUT));
    // Without a display there is nothing to embed into, and creating an
    // editor would only make the plugin's toolkit fail.
    backend.desc.has_editor =
        std::env::var_os("DISPLAY").is_some() && view::create(&backend.controller).is_some();
    Ok(Box::new(backend))
}

/// The controller of a plugin whose component is not its own controller.
// shortcut: a plugin without any edit controller is refused; make the
// controller optional when one needs hosting.
fn separate_controller(
    module: &Module,
    component: &ComPtr<IComponent>,
    context: *mut FUnknown,
) -> Result<ComPtr<IEditController>, String> {
    let mut cid: TUID = [0; 16];
    // SAFETY: `component` is live; `cid` is a valid out-pointer; the new
    // controller is used on this thread only and `context` outlives it.
    unsafe {
        check(
            component.getControllerClassId(&mut cid),
            "IComponent::getControllerClassId",
        )?;
        let controller: ComPtr<IEditController> = module.create(&cid)?;
        check(
            controller.initialize(context),
            "IEditController::initialize",
        )?;
        Ok(controller)
    }
}

type Connection = (ComPtr<IConnectionPoint>, ComPtr<IConnectionPoint>);

/// Longest a preset load waits for the processor to take it.
const PRESET_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// The main-thread half of a VST3 plugin.
///
/// Field order is drop order: first every object of the plugin, then its
/// module (whose drop releases the factory, calls `ModuleExit` and unloads),
/// and only then the host objects, which the plugin may call until its very
/// end.
struct Vst3Backend {
    desc: PluginDesc,
    /// Between `setActive(true)` and `setActive(false)`.
    active: bool,
    /// How long the longest block lasts while active.
    block: std::time::Duration,
    view: Option<ComPtr<IPlugView>>,
    /// Parameter values the audio thread wants the controller to show.
    from_audio: Option<Consumer<Change>>,
    connection: Option<Connection>,
    controller: ComPtr<IEditController>,
    /// Component and controller are the same object.
    single: bool,
    processor: ComPtr<IAudioProcessor>,
    component: ComPtr<IComponent>,
    _module: Module,
    handler: ComWrapper<Handler>,
    frame: ComWrapper<Frame>,
    _host_app: ComWrapper<HostApp>,
}

impl Vst3Backend {
    /// Let the two halves talk to each other, and the controller to us.
    fn connect(&mut self) {
        // SAFETY: component and controller are live, initialised and used on
        // this thread; the handler outlives the controller (field order).
        unsafe {
            if !self.single
                && let (Some(a), Some(b)) = (
                    self.component.cast::<IConnectionPoint>(),
                    self.controller.cast::<IConnectionPoint>(),
                )
            {
                a.connect(b.as_ptr());
                b.connect(a.as_ptr());
                self.connection = Some((a, b));
            }
            self.controller
                .setComponentHandler(raw::<_, IComponentHandler>(&self.handler));
        }
    }

    /// Show the controller what the audio thread applied or reported.
    fn sync_from_audio(&mut self) {
        let Some(rx) = self.from_audio.as_mut() else {
            return;
        };
        // Bounded, so a busy audio thread cannot hold the main loop here.
        for _ in 0..RING {
            let Ok((id, value)) = rx.pop() else { break };
            // SAFETY: the controller is live and used on this thread.
            unsafe { self.controller.setParamNormalized(id, value) };
        }
    }

    /// Leave the processing state.  The audio thread no longer runs.
    fn stop(&mut self) {
        if !std::mem::take(&mut self.active) {
            return;
        }
        self.handler.set_audio(None);
        self.sync_from_audio();
        self.from_audio = None;
        // SAFETY: both are live; the audio thread has stopped calling
        // `process`, and the main thread may end processing.
        unsafe {
            self.processor.setProcessing(0);
            self.component.setActive(0);
        }
    }
}

impl Backend for Vst3Backend {
    fn editor_input_pending(&self) -> bool {
        self.handler.editor_input_pending()
    }

    #[cfg(test)]
    fn queue_test_gain(&self, gain: f32) {
        use vst3::Steinberg::Vst::IComponentHandlerTrait;
        // SAFETY: the handler belongs to this live instance on the main thread.
        unsafe { self.handler.performEdit(1, f64::from(gain)) };
    }

    fn desc(&self) -> PluginDesc {
        self.desc.clone()
    }

    fn activate(
        &mut self,
        sample_rate: f64,
        max_frames: u32,
    ) -> Result<(Box<dyn Processor>, Activated), String> {
        self.stop();
        let effect = !self.desc.is_instrument;
        let buses = process::setup_buses(&self.component, &self.processor, effect);
        let mut setup = vst3::Steinberg::Vst::ProcessSetup {
            processMode: process::REALTIME,
            symbolicSampleSize: process::SAMPLE32,
            maxSamplesPerBlock: max_frames as i32,
            sampleRate: sample_rate,
        };
        // SAFETY: component and processor are live, inactive and used on
        // this thread; `setup` is valid for the call.
        let activated = unsafe {
            check(
                self.processor.setupProcessing(&mut setup),
                "IAudioProcessor::setupProcessing",
            )?;
            check(self.component.setActive(1), "IComponent::setActive")?;
            self.active = true;
            self.block = std::time::Duration::from_secs_f64(f64::from(max_frames) / sample_rate);
            // Plugins without use for it answer "not implemented".
            self.processor.setProcessing(1);
            Activated {
                key_channels: buses.key.map_or(0, |(_, count)| count as u8),
                latency: self.processor.getLatencySamples(),
                tail: self.processor.getTailSamples(),
            }
        };
        // Edits in the plugin's window go to the audio thread, automation
        // and the processor's own reports come back.
        let (to_audio, from_main) = RingBuffer::new(RING);
        let (to_main, from_audio) = RingBuffer::new(RING);
        self.handler.set_audio(Some(to_audio));
        self.from_audio = Some(from_audio);
        let mut processor = Vst3Processor::new(Setup {
            processor: self.processor.clone(),
            is_midi_effect: self.desc.is_midi_effect,
            sample_rate,
            max_frames: max_frames as usize,
            buses,
            plain: params::plain_ranges(&self.controller),
            midi: process::midi_map(&self.controller),
            programs: params::program_map(&self.controller),
            from_main,
            to_main,
            mirror: !self.single,
        });
        processor.prime();
        Ok((Box::new(processor), activated))
    }

    fn deactivate(&mut self, processor: Box<dyn Processor>) {
        self.stop();
        // Released here, on the main thread.
        drop(processor);
    }

    fn presets(&mut self) -> Result<Vec<Preset>, String> {
        Ok(presets::list(&self.controller))
    }

    fn load_preset(&mut self, id: &str) -> Result<(), String> {
        let (param, value) = presets::switch(&self.controller, id)?;
        // A processor of its own holds its own state and switches with a
        // block: only while blocks run.
        let split = !self.single;
        if split && !self.active {
            return Err("the plugin is not running, so it cannot switch presets".into());
        }
        // SAFETY: the controller is live and used on the main thread.
        let before = unsafe { self.controller.getParamNormalized(param) };
        let set = unsafe { self.controller.setParamNormalized(param, value) };
        if set != kResultOk {
            return Err(format!("the plugin did not switch to preset {id}"));
        }
        let queued = self.handler.to_audio(param, value);
        if split && !queued {
            // Edits from the plugin's window fill the way to the processor.
            // SAFETY: as above.
            unsafe { self.controller.setParamNormalized(param, before) };
            return Err("the plugin is busy with edits, so it cannot switch presets now".into());
        }
        if split {
            if !self.handler.wait_taken(PRESET_WAIT) {
                // No block came: switch both halves back, so they agree; if
                // the old value cannot follow, both switch once blocks run.
                if self.handler.to_audio(param, before) {
                    // SAFETY: as above.
                    unsafe { self.controller.setParamNormalized(param, before) };
                }
                return Err(
                    "the plugin's audio is not running, so it cannot switch presets".into(),
                );
            }
            // The block that took it has switched the processor when the
            // next one starts: a state read then is the preset's.
            std::thread::sleep(self.block);
        }
        Ok(())
    }

    fn params(&mut self) -> Vec<ParamInfo> {
        // A request can overtake `idle`; the answer must include automation
        // the audio thread has already applied.
        self.sync_from_audio();
        params::list(&self.controller)
    }

    fn state(&mut self) -> Result<Vec<u8>, String> {
        state::save(&self.component, &self.controller)
    }

    fn set_state(&mut self, blob: &[u8]) -> Result<Vec<Notice>, String> {
        // Older automation must not overwrite what is restored.
        self.sync_from_audio();
        state::restore(&self.component, &self.controller, blob)?;
        // "Values changed" in answer to our own restore is no news.
        self.handler.forget_restart(kParamValuesChanged);
        Ok(Vec::new())
    }

    fn open_editor(&mut self, parent: u32) -> Result<(u32, u32), String> {
        self.close_editor();
        let (view, size) = view::open(&self.controller, &self.frame, parent)?;
        self.view = Some(view);
        Ok(size)
    }

    fn close_editor(&mut self) {
        if let Some(view) = self.view.take() {
            view::close(view);
            // A resize the closing editor asked for has no window any more.
            self.frame.take_resize();
        }
    }

    fn editor_resized(&mut self, width: u32, height: u32) {
        if let Some(view) = &self.view {
            view::resized(view, width, height);
        }
    }

    fn idle(&mut self, host: &mut Host) {
        self.sync_from_audio();
        for (id, gesture, at_ns) in self.handler.take_edits() {
            let edit = match gesture {
                Gesture::Begin => Edit::Begin,
                Gesture::Value(normalized) => {
                    // SAFETY: the controller is live and used on this thread.
                    Edit::Value(unsafe { self.controller.normalizedParamToPlain(id, normalized) })
                }
                Gesture::End => Edit::End,
            };
            host.notices.push(Notice::ParamEdit {
                id,
                edit,
                at_ns: Some(at_ns),
            });
            if edit == Edit::End {
                host.notices.push(Notice::StateDirty);
            }
        }
        let restart = self.handler.take_restart();
        if restart & kLatencyChanged != 0 {
            // SAFETY: the processor is live; VST3 lets the host ask for the
            // latency from the main thread while processing runs.
            let samples = unsafe { self.processor.getLatencySamples() };
            host.notices.push(Notice::LatencyChanged { samples });
        }
        // Nothing is cached here, so new values need no refresh; the app
        // hears that the plugin's state is no longer what it saved.  Other
        // flags (titles, MIDI mapping, bus changes) wait for the next
        // activation.
        if restart & kParamValuesChanged != 0 {
            host.notices.push(Notice::ParamsChanged);
            host.notices.push(Notice::StateDirty);
        }
        self.frame.sync(host);
    }

    fn timer(&mut self, id: u32) {
        self.frame.timer(id);
    }

    fn fd_ready(&mut self, fd: RawFd) {
        self.frame.fd_ready(fd);
    }
}

impl Drop for Vst3Backend {
    fn drop(&mut self) {
        // The order JUCE-based plugins survive: editor away, processing
        // off, no more callbacks, halves disconnected, controller before
        // component.  The fields then go in their order (see the struct).
        self.close_editor();
        self.stop();
        // SAFETY: all objects are live and used on this thread; nothing of
        // the plugin runs any more.
        unsafe {
            self.controller.setComponentHandler(std::ptr::null_mut());
            if let Some((a, b)) = self.connection.take() {
                a.disconnect(b.as_ptr());
                b.disconnect(a.as_ptr());
            }
            if !self.single {
                self.controller.terminate();
            }
            self.component.terminate();
        }
    }
}

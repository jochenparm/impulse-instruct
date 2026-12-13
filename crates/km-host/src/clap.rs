//! CLAP hosting, on top of `clack-host`.
//!
//! [`ClapBackend`] owns the plugin instance on the main thread and
//! [`ClapProcessor`] runs it on the audio thread.  What the plugin asks of
//! its host arrives in callbacks: those any thread may make set atomic flags
//! in [`Shared`], those of the main thread queue up in [`MainThread`], and
//! [`Backend::idle`] acts on both.

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_ulong};
use std::os::fd::RawFd;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};
use std::thread;
use std::time::{Duration, Instant};

use clack_extensions::audio_ports::{AudioPortInfoBuffer, PluginAudioPorts};
use clack_extensions::gui::{
    GuiApiType, GuiConfiguration, GuiSize, HostGui, HostGuiImpl, PluginGui, Window,
};
use clack_extensions::latency::{HostLatency, HostLatencyImpl, PluginLatency};
use clack_extensions::log::{HostLog, HostLogImpl, LogSeverity};
use clack_extensions::note_ports::{NoteDialects, NotePortInfoBuffer, PluginNotePorts};
use clack_extensions::params::{
    HostParams, HostParamsImplMainThread, HostParamsImplShared, ParamClearFlags, ParamInfoBuffer,
    ParamInfoFlags, ParamRescanFlags, PluginParams,
};
use clack_extensions::posix_fd::{FdFlags, HostPosixFd, HostPosixFdImpl, PluginPosixFd};
use clack_extensions::preset_discovery::HostPresetLoadImpl;
use clack_extensions::preset_discovery::prelude::{HostPresetLoad, Location, PluginPresetLoad};
use clack_extensions::state::{HostState, HostStateImpl, PluginState};
use clack_extensions::tail::PluginTail;
use clack_extensions::thread_check::{HostThreadCheck, HostThreadCheckImpl};
use clack_extensions::timer::{HostTimer, HostTimerImpl, PluginTimer, TimerId};
use clack_host::events::Match;
use clack_host::events::event_types::{
    MidiEvent, NoteExpressionEvent, NoteExpressionType, NoteOffEvent, NoteOnEvent, ParamValueEvent,
    TransportEvent, TransportFlags,
};
use clack_host::events::io::{OutputEventBuffer, TryPushError};
use clack_host::events::spaces::CoreEventSpace;
use clack_host::plugin::features::{INSTRUMENT, NOTE_EFFECT};
use clack_host::prelude::*;
use clack_host::utils::BeatTime;
use km_ipc::handover::Block;
use km_ipc::shm::{
    self, EV_CC, EV_CHANNEL_PRESSURE, EV_NOTE_OFF, EV_NOTE_ON, EV_PARAM, EV_PITCH_BEND,
    EV_POLY_PRESSURE, EV_PROGRAM_CHANGE, TRANSPORT_PLAYING,
};
use km_ipc::wire::{self, Edit, Notice, PluginDesc, Preset};

use crate::backend::{Activated, Backend, EditFlush, Host, Processor, TimerRequest};
use crate::clap_presets::{self, Found};
use crate::midi_output::MidiOutput;

mod midi;

mod flush;

/// The only kind of editor the helper's window can hold.
const EMBEDDED_X11: GuiConfiguration<'static> = GuiConfiguration {
    api_type: GuiApiType::X11,
    is_floating: false,
};

/// Parameter edits the audio thread can hold until the main loop's next turn.
const EDIT_RING: usize = 1024;

/// A value unique to the calling thread for as long as it lives.
fn thread_token() -> usize {
    thread_local!(static MARK: u8 = const { 0 });
    MARK.with(|mark| std::ptr::from_ref(mark) as usize)
}

// ── host side: what the plugin may call ─────────────────────────────────────

/// Requests the plugin may make from any thread.
struct Shared {
    main_thread: usize,
    /// Token of the thread that has the audio thread's role; 0 = none.
    audio_thread: AtomicUsize,
    callback: AtomicBool,
    restart: AtomicBool,
    flushes: flush::Requests,
    /// The main thread requests a final params.flush after destroying an editor.
    editor_flush: AtomicU32,
    /// The worker returned from params.flush; EditInbox separately confirms
    /// that every event the plugin offered could be retained.
    editor_flush_finished: AtomicU32,
    main: thread::Thread,
    /// A `GuiSize::pack_to_u64` the plugin wants its editor to get; 0 = none.
    resize: AtomicU64,
    editor_closed: AtomicBool,
}

impl SharedHandler<'_> for Shared {
    fn request_restart(&self) {
        self.restart.store(true, Relaxed);
    }

    // The app runs every cycle anyway.
    fn request_process(&self) {}

    fn request_callback(&self) {
        self.callback.store(true, Relaxed);
    }
}

impl HostParamsImplShared for Shared {
    fn request_flush(&self) {
        self.flushes.push(km_ipc::handover::now_ns());
    }
}

impl HostGuiImpl for Shared {
    fn resize_hints_changed(&self) {}

    fn request_resize(&self, new_size: GuiSize) -> Result<(), HostError> {
        self.resize.store(new_size.pack_to_u64(), Relaxed);
        Ok(())
    }

    fn request_show(&self) -> Result<(), HostError> {
        Err(HostError::Message("only the app shows the editor"))
    }

    fn request_hide(&self) -> Result<(), HostError> {
        Err(HostError::Message("only the app hides the editor"))
    }

    fn closed(&self, _was_destroyed: bool) {
        self.editor_closed.store(true, Relaxed);
    }
}

impl HostLogImpl for Shared {
    fn log(&self, severity: LogSeverity, message: &str) {
        eprintln!("km-host: plugin [{severity}] {message}");
    }
}

impl HostThreadCheckImpl for Shared {
    fn is_main_thread(&self) -> bool {
        thread_token() == self.main_thread
    }

    fn is_audio_thread(&self) -> bool {
        thread_token() == self.audio_thread.load(Relaxed)
    }
}

/// Requests the plugin makes on the main thread.
#[derive(Default)]
struct MainThread {
    /// What the main loop has not been told yet.
    pending: RefCell<Host>,
    /// The timers and descriptors the plugin has registered right now.
    timers: RefCell<Vec<u32>>,
    fds: RefCell<Vec<RawFd>>,
    latency_changed: Cell<bool>,
    /// Why the last preset did not load, if the plugin said.
    preset_error: RefCell<Option<String>>,
}

impl MainThreadHandler<'_> for MainThread {}

impl MainThread {
    /// Whether the plugin has timer `id`.  If not, the main loop still runs
    /// it (it was unregistered a moment ago, or belongs to a plugin this
    /// process hosted before) and is told to stop.
    fn has_timer(&self, id: u32) -> bool {
        let known = self.timers.borrow().contains(&id);
        if !known {
            self.pending.borrow_mut().remove_timers.push(id);
        }
        known
    }

    /// Like [`Self::has_timer`], for a watched descriptor.
    fn has_fd(&self, fd: RawFd) -> bool {
        let known = self.fds.borrow().contains(&fd);
        if !known {
            self.pending.borrow_mut().remove_fds.push(fd);
        }
        known
    }
}

impl HostTimerImpl for MainThread {
    fn register_timer(&self, period_ms: u32) -> Result<TimerId, HostError> {
        // One counter for the process: an id never names two timers, even
        // after another plugin is loaded into this helper.
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let id = NEXT.fetch_add(1, Relaxed);
        self.timers.borrow_mut().push(id);
        self.pending.borrow_mut().add_timers.push(TimerRequest {
            id,
            // A period of zero would spin the main loop.
            period: Duration::from_millis(period_ms.max(1).into()),
        });
        Ok(TimerId(id))
    }

    fn unregister_timer(&self, TimerId(id): TimerId) -> Result<(), HostError> {
        self.timers.borrow_mut().retain(|&t| t != id);
        let mut pending = self.pending.borrow_mut();
        pending.add_timers.retain(|t| t.id != id);
        pending.remove_timers.push(id);
        Ok(())
    }
}

impl HostPosixFdImpl for MainThread {
    /// Also replaces an earlier registration of `fd`.
    fn register_fd(&self, fd: RawFd, flags: FdFlags) -> Result<(), HostError> {
        self.unregister_fd(fd)?;
        if !flags.contains(FdFlags::READ) {
            return Err(HostError::Message(
                "descriptors are only watched for reading",
            ));
        }
        self.fds.borrow_mut().push(fd);
        self.pending.borrow_mut().add_fds.push(fd);
        Ok(())
    }

    fn modify_fd(&self, fd: RawFd, flags: FdFlags) -> Result<(), HostError> {
        self.register_fd(fd, flags)
    }

    fn unregister_fd(&self, fd: RawFd) -> Result<(), HostError> {
        self.fds.borrow_mut().retain(|&f| f != fd);
        let mut pending = self.pending.borrow_mut();
        pending.add_fds.retain(|&f| f != fd);
        pending.remove_fds.push(fd);
        Ok(())
    }
}

impl HostParamsImplMainThread for MainThread {
    fn rescan(&self, _flags: ParamRescanFlags) {
        let notices = &mut self.pending.borrow_mut().notices;
        if !notices.contains(&Notice::ParamsChanged) {
            notices.push(Notice::ParamsChanged);
        }
    }

    // The helper keeps no automation or modulation that could be cleared.
    fn clear(&self, _param_id: ClapId, _flags: ParamClearFlags) {}
}

impl HostStateImpl for MainThread {
    fn mark_dirty(&self) {
        let notices = &mut self.pending.borrow_mut().notices;
        if !notices.contains(&Notice::StateDirty) {
            notices.push(Notice::StateDirty);
        }
    }
}

impl HostLatencyImpl for MainThread {
    fn changed(&self) {
        self.latency_changed.set(true);
    }
}

impl HostPresetLoadImpl for MainThread {
    fn on_error(
        &self,
        _location: Location,
        _load_key: Option<&CStr>,
        os_error: i32,
        message: Option<&CStr>,
    ) {
        let why = message.map_or_else(
            || format!("error {os_error}"),
            |m| m.to_string_lossy().into_owned(),
        );
        *self.preset_error.borrow_mut() = Some(why);
    }

    fn loaded(&self, _location: Location, _load_key: Option<&CStr>) {}
}

struct KmHost;

impl HostHandlers for KmHost {
    type Shared<'a> = Shared;
    type MainThread<'a> = MainThread;
    type AudioProcessor<'a> = ();

    fn declare_extensions(builder: &mut HostExtensions<Self>, _shared: &Shared) {
        builder
            .register::<HostGui>()
            .register::<HostTimer>()
            .register::<HostPosixFd>()
            .register::<HostParams>()
            .register::<HostState>()
            .register::<HostLatency>()
            .register::<HostLog>()
            .register::<HostPresetLoad>()
            .register::<HostThreadCheck>();
    }
}

/// The parameter edit in an event a plugin sent out, if it is one.
fn edit_of(event: &UnknownEvent) -> Option<(u32, Edit)> {
    let (id, edit) = match event.as_core_event()? {
        CoreEventSpace::ParamValue(e) => (e.param_id(), Edit::Value(e.value())),
        CoreEventSpace::ParamGestureBegin(e) => (e.param_id(), Edit::Begin),
        CoreEventSpace::ParamGestureEnd(e) => (e.param_id(), Edit::End),
        _ => return None,
    };
    Some((id?.get(), edit))
}

type StampedEdit = (u64, u32, Edit, u64);

struct EditStream {
    generation: AtomicU64,
    last_drop: AtomicU64,
}

impl Default for EditStream {
    fn default() -> Self {
        Self {
            generation: AtomicU64::new(1),
            last_drop: AtomicU64::new(0),
        }
    }
}

/// A process or flush owns one generation for its entire invocation.
enum Edits<'a> {
    Main(&'a mut Vec<Notice>, u64),
    Audio(
        &'a mut rtrb::Producer<StampedEdit>,
        &'a EditStream,
        u64,
        u64,
    ),
}

impl<'a> Edits<'a> {
    fn audio(
        ring: &'a mut rtrb::Producer<StampedEdit>,
        stream: &'a EditStream,
        flush_ns: u64,
    ) -> Self {
        Self::Audio(ring, stream, stream.generation.load(Acquire), flush_ns)
    }
}

impl OutputEventBuffer for Edits<'_> {
    fn try_push(&mut self, event: &UnknownEvent) -> Result<(), TryPushError> {
        if let Some((id, edit)) = edit_of(event) {
            let at_ns = match *self {
                Self::Main(_, 0) | Self::Audio(_, _, _, 0) => km_ipc::handover::now_ns(),
                Self::Main(_, t) | Self::Audio(_, _, _, t) => t,
            };
            self.push(id, edit, at_ns)?;
        }
        Ok(())
    }
}

impl Edits<'_> {
    fn incomplete(&self) {
        if let Self::Audio(_, stream, generation, _) = self {
            stream.last_drop.fetch_max(*generation, Release);
        }
    }

    fn push(&mut self, id: u32, edit: Edit, at_ns: u64) -> Result<(), TryPushError> {
        match self {
            Self::Main(notices, _) => notices.push(Notice::ParamEdit {
                id,
                edit,
                at_ns: Some(at_ns),
            }),
            Self::Audio(ring, _, generation, _) => {
                if ring.push((*generation, id, edit, at_ns)).is_err() {
                    self.incomplete();
                    return Err(TryPushError::new());
                }
            }
        }
        Ok(())
    }
}

/// The main thread keeps notices received before a close in order with the
/// final flush. A plugin may discard an event even when try_push returns false.
#[derive(Default)]
struct EditInbox {
    receiver: Option<rtrb::Consumer<StampedEdit>>,
    notices: Vec<Notice>,
    stream: Arc<EditStream>,
    /// Last generation superseded by a successful explicit replacement.
    retired: u64,
    load_started: u64,
    loading_gestures: std::collections::BTreeSet<u32>,
}

impl EditInbox {
    fn collect(&mut self) {
        if let Some(receiver) = &mut self.receiver {
            let queued = receiver
                .read_chunk(receiver.slots())
                .expect("sole edit consumer");
            for (generation, id, edit, at_ns) in queued {
                if generation < self.retired {
                    continue;
                }
                if generation == self.retired {
                    // A value alone can be the plugin echoing the load. A knob
                    // turn started during that same load is still user input.
                    let keep = match edit {
                        Edit::Begin if at_ns >= self.load_started => {
                            self.loading_gestures.insert(id);
                            true
                        }
                        Edit::Begin => false,
                        Edit::Value(_) => self.loading_gestures.contains(&id),
                        Edit::End => self.loading_gestures.remove(&id),
                    };
                    if !keep {
                        continue;
                    }
                }
                self.notices.push(Notice::ParamEdit {
                    id,
                    edit,
                    at_ns: Some(at_ns),
                });
            }
        }
    }

    /// DSP can still read the old sound while the plugin loads its replacement.
    /// Start the next generation only after the load returns successfully.
    fn retire_source(&mut self, load_started: u64) {
        self.loading_gestures.clear();
        self.load_started = load_started;
        self.retired = self.stream.generation.fetch_add(1, Release);
        self.notices.retain(|n| {
            !matches!(
                n,
                Notice::ParamEdit { .. } | Notice::ParamsChanged | Notice::StateDirty
            )
        });
    }

    fn complete(&self) -> bool {
        self.stream.last_drop.load(Acquire) <= self.retired
    }
}

// ── main-thread half ────────────────────────────────────────────────────────

struct ClapBackend {
    batch: flush::Batch,
    instance: PluginInstance<KmHost>,
    /// The plugin's file, for its preset providers.
    entry: PluginEntry,
    desc: PluginDesc,
    preset_load: Option<PluginPresetLoad>,
    /// Its presets, once listed.
    presets: Option<Vec<(Preset, Found)>>,
    audio_ports: Option<PluginAudioPorts>,
    params: Option<PluginParams>,
    state: Option<PluginState>,
    /// `None` also if the plugin has an editor of a kind we cannot embed.
    gui: Option<PluginGui>,
    timer: Option<PluginTimer>,
    posix_fd: Option<PluginPosixFd>,
    latency: Option<PluginLatency>,
    /// Edits seen by the processor of the last activation.
    edits: EditInbox,
    /// The latency the app knows of.
    reported_latency: u32,
    editor_open: bool,
    closed_edits: bool,
}

/// The ids of every plugin in the CLAP file at `path`.
pub fn ids(path: &Path) -> Result<Vec<String>, String> {
    // SAFETY: as in `load`.
    let entry =
        unsafe { PluginEntry::load(path) }.map_err(|e| format!("{}: {e}", path.display()))?;
    let factory = entry
        .get_plugin_factory()
        .ok_or("the file has no CLAP plugin factory")?;
    let ids = factory
        .plugin_descriptors()
        .filter_map(|d| d.id().map(|id| id.to_string_lossy().into_owned()))
        .collect();
    Ok(ids)
}

fn host_info() -> Result<HostInfo, String> {
    HostInfo::new(
        "Kapellmeister",
        "Kapellmeister",
        "",
        env!("CARGO_PKG_VERSION"),
    )
    .map_err(|e| e.to_string())
}

pub fn load(path: &Path, plugin_id: &str) -> Result<Box<dyn Backend>, String> {
    // SAFETY: loading a plugin runs its code, which can do anything; keeping
    // that out of the app is what this helper process is for.
    let entry =
        unsafe { PluginEntry::load(path) }.map_err(|e| format!("{}: {e}", path.display()))?;
    let factory = entry
        .get_plugin_factory()
        .ok_or("the file has no CLAP plugin factory")?;
    let has_id = |id: Option<&CStr>| id.is_some_and(|id| id.to_bytes() == plugin_id.as_bytes());
    let descriptor = factory
        .plugin_descriptors()
        .find(|d| plugin_id.is_empty() || has_id(d.id()))
        .ok_or_else(|| format!("no plugin `{plugin_id}` in {}", path.display()))?;
    let id = descriptor.id().ok_or("the plugin has no id")?;
    let info = host_info()?;
    let main_thread = thread_token();
    let mut instance = PluginInstance::<KmHost>::new(
        move |_| Shared {
            main_thread,
            audio_thread: AtomicUsize::new(0),
            callback: AtomicBool::new(false),
            restart: AtomicBool::new(false),
            flushes: flush::Requests::default(),
            editor_flush: AtomicU32::new(0),
            editor_flush_finished: AtomicU32::new(0),
            main: thread::current(),
            resize: AtomicU64::new(0),
            editor_closed: AtomicBool::new(false),
        },
        |_| MainThread::default(),
        &entry,
        id,
        &info,
    )
    .map_err(|e| e.to_string())?;

    let plugin = instance.plugin_handle();
    let audio_ports: Option<PluginAudioPorts> = plugin.get_extension();
    let is_midi_effect = plugin
        .get_extension::<PluginNotePorts>()
        .is_some_and(|ports| {
            ports.count(&plugin, true) > 0
                && ports.count(&plugin, false) > 0
                && (descriptor.features().any(|f| f == NOTE_EFFECT)
                    || audio_ports.is_none_or(|audio| audio.count(&plugin, false) == 0))
        });
    let gui = plugin
        .get_extension()
        .filter(|gui: &PluginGui| gui.is_api_supported(&plugin, EMBEDDED_X11));
    let text = |s: Option<&CStr>| s.map(|s| s.to_string_lossy().into_owned());
    let desc = PluginDesc {
        id: text(Some(id)).unwrap_or_default(),
        name: text(descriptor.name()).unwrap_or_default(),
        vendor: text(descriptor.vendor()).unwrap_or_default(),
        version: text(descriptor.version()).unwrap_or_default(),
        is_midi_effect,
        is_instrument: !is_midi_effect
            && (descriptor.features().any(|f| f == INSTRUMENT)
                || audio_ports.is_none_or(|ports| ports.count(&plugin, true) == 0)),
        has_editor: gui.is_some(),
    };
    Ok(Box::new(ClapBackend {
        batch: flush::Batch::default(),
        entry: entry.clone(),
        preset_load: plugin.get_extension(),
        presets: None,
        desc,
        audio_ports,
        params: plugin.get_extension(),
        state: plugin.get_extension(),
        gui,
        timer: plugin.get_extension(),
        posix_fd: plugin.get_extension(),
        latency: plugin.get_extension(),
        edits: EditInbox::default(),
        reported_latency: 0,
        editor_open: false,
        closed_edits: false,
        instance,
    }))
}

impl ClapBackend {
    fn flush_inactive(&mut self, force: bool) {
        let asked = self
            .instance
            .access_shared_handler(|h| h.flushes.take(&mut self.batch));
        if (force || asked)
            && let (Some(params), Some(mut plugin)) =
                (self.params, self.instance.inactive_plugin_handle())
        {
            self.batch
                .deliver(Edits::Main(&mut self.edits.notices, 0), |output| {
                    params.flush(&mut plugin, &InputEvents::empty(), output);
                });
        }
    }

    fn flush_audio_edits(&self) -> Result<(), String> {
        self.instance.access_shared_handler(|shared| {
            let serial = shared.editor_flush.fetch_add(1, Release).wrapping_add(1);
            let deadline = Instant::now() + Duration::from_secs(2);
            while shared.editor_flush_finished.load(Acquire) != serial {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                    return Err(
                        "audio worker did not flush pending CLAP parameter edits".to_owned()
                    );
                };
                thread::park_timeout(left);
            }
            Ok(())
        })
    }

    /// The main thread owns the plugin UI while a replacement is in flight.
    /// Flush outstanding UI work, then stamp new audio invocations separately.
    /// An older invocation can finish late without changing the new sound.
    fn replace_sound(
        &mut self,
        apply: impl FnOnce(&mut Self) -> Result<(), String>,
    ) -> Result<Vec<Notice>, String> {
        self.edits.collect();
        if self.instance.is_active() {
            self.flush_audio_edits()?;
            self.edits.collect();
        } else {
            self.flush_inactive(true);
        }
        // Separate pending rescans/dirty reports too: a rescan triggered by
        // the load must not be deduplicated against an old pending rescan.
        self.instance.access_handler(|h| {
            self.edits
                .notices
                .append(&mut h.pending.borrow_mut().notices)
        });
        let started = km_ipc::handover::now_ns();
        apply(self)?;
        // A gesture can arrive after the supervisor's initial flush. Only
        // the supervisor knows which side of a history move it belongs to.
        let flushed = self
            .edits
            .notices
            .extract_if(.., |n| matches!(n, Notice::ParamEdit { .. }))
            .collect();
        self.edits.retire_source(started);
        Ok(flushed)
    }

    /// Silent buffers for every channel of every audio port on one side:
    /// a plugin is free to touch all the ports it declares.
    fn port_buffers(&mut self, is_input: bool, frames: usize) -> Vec<Vec<Vec<f32>>> {
        let plugin = self.instance.plugin_handle();
        let channels: Vec<u32> = match self.audio_ports {
            Some(ports) => (0..ports.count(&plugin, is_input))
                .map(|index| {
                    ports
                        .get(&plugin, index, is_input, &mut AudioPortInfoBuffer::new())
                        .map_or(0, |info| info.channel_count)
                })
                .collect(),
            // No ports declared: the chain's stereo output is all there is.
            None if is_input || self.desc.is_midi_effect => Vec::new(),
            None => vec![2],
        };
        channels
            .into_iter()
            .map(|count| vec![vec![0.0; frames]; count as usize])
            .collect()
    }
}

impl Backend for ClapBackend {
    fn desc(&self) -> PluginDesc {
        self.desc.clone()
    }

    fn activate(
        &mut self,
        sample_rate: f64,
        max_frames: u32,
    ) -> Result<(Box<dyn Processor>, Activated), String> {
        if max_frames == 0 || sample_rate <= 0.0 {
            return Err("cannot activate without a sample rate and a block size".into());
        }
        // A processor that died with a panicking audio thread never came
        // back through `deactivate`.
        let _ = self.instance.try_deactivate();
        let frames = max_frames as usize;
        let inputs = self.port_buffers(true, frames);
        let outputs = self.port_buffers(false, frames);
        let main = self.instance.plugin_handle();
        let dialects = main
            .get_extension::<PluginNotePorts>()
            .filter(|ports| ports.count(&main, true) > 0)
            .and_then(|ports| {
                let mut buf = NotePortInfoBuffer::new();
                ports
                    .get(&main, 0, true, &mut buf)
                    .map(|p| p.supported_dialects)
            })
            .unwrap_or_else(NoteDialects::empty);
        let config = PluginAudioConfiguration {
            sample_rate,
            min_frames_count: 1,
            max_frames_count: max_frames,
        };
        let mut plugin = self
            .instance
            .activate(|_, _| (), config)
            .map_err(|e| e.to_string())?;
        let audio = plugin.plugin_handle();
        let tail = audio
            .get_extension::<PluginTail>()
            .map_or(0, |ext| ext.get(&audio).to_raw());
        let main = self.instance.plugin_handle();
        self.reported_latency = self.latency.map_or(0, |ext| ext.get(&main));
        let (edits, consumer) = rtrb::RingBuffer::new(EDIT_RING);
        self.edits.collect();
        self.edits.receiver = Some(consumer);
        let channels = |ports: &[Vec<Vec<f32>>]| ports.iter().map(Vec::len).sum();
        // The main port comes first. Keep other auxiliary inputs silent.
        let key = if self.desc.is_instrument || self.desc.is_midi_effect {
            None
        } else {
            inputs
                .iter()
                .enumerate()
                .skip(1)
                .find_map(|(i, port)| matches!(port.len(), 1 | 2).then_some(i))
        };
        let key_channels = key.map_or(0, |i| inputs[i].len() as u8);
        let processor = ClapProcessor {
            key,
            batch: flush::Batch::default(),
            plugin: plugin.into(),
            is_instrument: self.desc.is_instrument,
            max_frames: frames,
            input_ports: AudioPorts::with_capacity(channels(&inputs), inputs.len()),
            output_ports: AudioPorts::with_capacity(channels(&outputs), outputs.len()),
            inputs,
            outputs,
            events: EventBuffer::with_capacity(crate::midi_input::MAX_INPUT_EVENTS),
            voices: midi::Voices::new(self.desc.is_midi_effect),
            dialects,
            edits,
            edit_stream: self.edits.stream.clone(),
            params: self.params,
        };
        let activated = Activated {
            key_channels,
            latency: self.reported_latency,
            tail,
        };
        Ok((Box::new(processor), activated))
    }

    fn deactivate(&mut self, processor: Box<dyn Processor>) {
        // Dropping it stops processing and lets go of the instance.
        drop(processor);
        let _ = self.instance.try_deactivate();
    }

    fn params(&mut self) -> Vec<wire::ParamInfo> {
        let Some(params) = self.params else {
            return Vec::new();
        };
        let plugin = self.instance.plugin_handle();
        let mut buffer = ParamInfoBuffer::new();
        (0..params.count(&plugin))
            .filter_map(|index| {
                let info = params.get_info(&plugin, index, &mut buffer)?;
                let stepped = info.flags.contains(ParamInfoFlags::IS_STEPPED);
                let range = info.max_value - info.min_value;
                let value = params.get_value(&plugin, info.id);
                Some(wire::ParamInfo {
                    id: info.id.get(),
                    name: String::from_utf8_lossy(info.name).into_owned(),
                    group: String::from_utf8_lossy(info.module).into_owned(),
                    min: info.min_value,
                    max: info.max_value,
                    default: info.default_value,
                    value: value.unwrap_or(info.default_value),
                    unit: String::new(),
                    steps: if stepped { (range as u32).max(1) } else { 0 },
                    automatable: info.flags.contains(ParamInfoFlags::IS_AUTOMATABLE),
                    assumed: value.is_none(),
                })
            })
            .collect()
    }

    fn state(&mut self) -> Result<Vec<u8>, String> {
        // Without the state extension there is nothing to keep.
        let Some(state) = self.state else {
            return Ok(Vec::new());
        };
        let mut bytes = Vec::new();
        state
            .save(&self.instance.plugin_handle(), &mut bytes)
            .map_err(|e| e.to_string())?;
        Ok(bytes)
    }

    fn set_state(&mut self, mut state: &[u8]) -> Result<Vec<Notice>, String> {
        let ext = self.state.ok_or("the plugin has no state")?;
        self.replace_sound(|host| {
            ext.load(&host.instance.plugin_handle(), &mut state)
                .map_err(|e| e.to_string())
        })
    }

    fn presets(&mut self) -> Result<Vec<Preset>, String> {
        if self.presets.is_none() {
            let info = host_info()?;
            let found = clap_presets::discover(&self.entry, &self.desc.id, &info);
            self.presets = Some(found);
        }
        let listed = self.presets.as_deref().unwrap_or_default();
        Ok(listed.iter().map(|(preset, _)| preset.clone()).collect())
    }

    fn load_preset(&mut self, id: &str) -> Result<(), String> {
        let ext = self.preset_load.ok_or("the plugin cannot load presets")?;
        let at = Found::from_id(id)?;
        let (path, key) = at.raw()?;
        let location = match &path {
            None => Location::Plugin,
            Some(path) => Location::File { path },
        };
        self.replace_sound(|host| {
            host.instance
                .access_handler(|h| h.preset_error.borrow_mut().take());
            ext.load_from_location(&host.instance.plugin_handle(), location, key.as_deref())
                .map_err(|_| {
                    let why = host
                        .instance
                        .access_handler(|h| h.preset_error.borrow_mut().take());
                    why.unwrap_or_else(|| format!("the plugin did not load preset {id}"))
                })
        })
        .map(drop)
    }

    fn open_editor(&mut self, parent: u32) -> Result<(u32, u32), String> {
        let gui = self.gui.ok_or("the plugin has no X11 editor")?;
        self.close_editor();
        let plugin = self.instance.plugin_handle();
        gui.create(&plugin, EMBEDDED_X11)
            .map_err(|e| e.to_string())?;
        // A plugin that does not scale its editor refuses; that is fine.
        let _ = gui.set_scale(&plugin, 1.0);
        let opened = (|| {
            let size = gui.get_size(&plugin).ok_or("the editor has no size")?;
            let parent = Window::from_x11_handle(c_ulong::from(parent));
            // SAFETY: `parent` is the helper's editor window, which lives
            // until the main loop has closed this editor again.
            unsafe { gui.set_parent(&plugin, parent) }.map_err(|e| e.to_string())?;
            gui.show(&plugin).map_err(|e| e.to_string())?;
            Ok((size.width, size.height))
        })();
        match opened {
            Ok(_) => self.editor_open = true,
            Err(_) => gui.destroy(&plugin),
        }
        opened
    }

    fn close_editor(&mut self) {
        if let (true, Some(gui)) = (std::mem::take(&mut self.editor_open), self.gui) {
            let plugin = self.instance.plugin_handle();
            let _ = gui.hide(&plugin);
            gui.destroy(&plugin);
            self.closed_edits = self.params.is_some();
        }
    }

    fn finish_editor_edits(&mut self) -> Result<EditFlush, String> {
        if !self.closed_edits {
            return Ok(if self.edits.complete() {
                EditFlush::Idle
            } else {
                EditFlush::Incomplete
            });
        }
        // Make the whole ring available for the closing Value/End. Only the
        // main thread consumes it, including while device DSP is stopped.
        self.flush_editor_edits()?;
        self.closed_edits = false;
        Ok(if self.edits.complete() {
            EditFlush::Delivered
        } else {
            EditFlush::Incomplete
        })
    }

    fn flush_editor_edits(&mut self) -> Result<(), String> {
        self.edits.collect();
        if self.instance.is_active() {
            self.flush_audio_edits()?;
        } else {
            self.flush_inactive(true);
        }
        Ok(())
    }

    fn editor_resized(&mut self, width: u32, height: u32) {
        let (true, Some(gui)) = (self.editor_open, self.gui) else {
            return;
        };
        let plugin = self.instance.plugin_handle();
        if gui.can_resize(&plugin) {
            let size = GuiSize { width, height };
            let size = gui.adjust_size(&plugin, size).unwrap_or(size);
            let _ = gui.set_size(&plugin, size);
        }
    }

    fn idle(&mut self, host: &mut Host) {
        let callback = |shared: &Shared| shared.callback.swap(false, Relaxed);
        if self.instance.access_shared_handler(callback) {
            self.instance.call_on_main_thread_callback();
        }
        let (restart, closed, resize) = self.instance.access_shared_handler(|shared| {
            (
                shared.restart.swap(false, Relaxed),
                shared.editor_closed.swap(false, Relaxed),
                shared.resize.swap(0, Relaxed),
            )
        });
        // Edits left in the ring at deactivation precede an inactive flush.
        self.edits.collect();
        if !self.instance.is_active() {
            self.flush_inactive(false);
        }
        host.notices.append(&mut self.edits.notices);
        // Restarting is the app's business; what can be told from here is a
        // latency the plugin already reports differently.
        let latency_changed = self.instance.access_handler(|h| h.latency_changed.take());
        if (restart || latency_changed)
            && let Some(latency) = self.latency
        {
            let samples = latency.get(&self.instance.plugin_handle());
            if samples != self.reported_latency {
                self.reported_latency = samples;
                host.notices.push(Notice::LatencyChanged { samples });
            }
        }
        if resize != 0 {
            let size = GuiSize::unpack_from_u64(resize);
            host.resize = Some((size.width, size.height));
        }
        if closed && self.editor_open {
            self.close_editor();
            host.close_editor = true;
            host.notices.push(Notice::EditorClosed);
        }

        let pending = self.instance.access_handler(|h| h.pending.take());
        host.notices.extend(pending.notices);
        host.add_timers.extend(pending.add_timers);
        host.remove_timers.extend(pending.remove_timers);
        host.add_fds.extend(pending.add_fds);
        host.remove_fds.extend(pending.remove_fds);
    }

    fn timer(&mut self, id: u32) {
        if let Some(timer) = self.timer
            && self.instance.access_handler(|h| h.has_timer(id))
        {
            timer.on_timer(&self.instance.plugin_handle(), TimerId(id));
        }
    }

    fn fd_ready(&mut self, fd: RawFd) {
        if let Some(posix_fd) = self.posix_fd
            && self.instance.access_handler(|h| h.has_fd(fd))
        {
            posix_fd.on_fd(&self.instance.plugin_handle(), fd, FdFlags::READ);
        }
    }
}

impl Drop for ClapBackend {
    fn drop(&mut self) {
        self.close_editor();
        // `instance` goes next: it deactivates the plugin if it still is
        // active and destroys it, here on the main thread.
    }
}

// ── audio-thread half ───────────────────────────────────────────────────────

struct ClapProcessor {
    key: Option<usize>,
    batch: flush::Batch,
    plugin: PluginAudioProcessor<KmHost>,
    is_instrument: bool,
    /// The block size the plugin was activated with.
    max_frames: usize,
    /// One buffer per channel of every audio port the plugin declares.
    inputs: Vec<Vec<Vec<f32>>>,
    outputs: Vec<Vec<Vec<f32>>>,
    input_ports: AudioPorts,
    output_ports: AudioPorts,
    events: EventBuffer,
    voices: midi::Voices,
    dialects: NoteDialects,
    edits: rtrb::Producer<StampedEdit>,
    edit_stream: Arc<EditStream>,
    params: Option<PluginParams>,
}

fn push_event(events: &mut EventBuffer, e: &shm::Event, last: u32, dialects: NoteDialects) {
    let time = e.offset.min(last);
    let (chan, key) = (e.chan & 0x0F, e.key & 0x7F);
    let pckn = Pckn::new(0u8, chan, key, Match::All);
    let midi = dialects.intersects(NoteDialects::MIDI | NoteDialects::MIDI_MPE);
    match e.kind {
        EV_NOTE_ON | EV_NOTE_OFF if midi && !dialects.contains(NoteDialects::CLAP) => {
            let velocity = (e.value.clamp(0.0, 1.0) * 127.0).round() as u8;
            let data = if e.kind == EV_NOTE_ON {
                [0x90 | chan, key, velocity.max(1)]
            } else {
                [0x80 | chan, key, velocity]
            };
            events.push(&MidiEvent::new(time, 0, data));
        }
        EV_NOTE_ON => events.push(&NoteOnEvent::new(time, pckn, e.value)),
        EV_NOTE_OFF => events.push(&NoteOffEvent::new(time, pckn, e.value)),
        EV_PARAM => {
            if let Some(id) = ClapId::from_raw(e.id) {
                let all = Pckn::match_all();
                events.push(&ParamValueEvent::new(time, id, all, e.value));
            }
        }
        EV_CC => {
            let value = (e.value.clamp(0.0, 1.0) * 127.0).round() as u8;
            let data = [0xB0 | chan, key, value];
            events.push(&MidiEvent::new(time, 0, data));
        }
        EV_PITCH_BEND => {
            // 14 bits, centre 8192.
            let bend = ((e.value.clamp(-1.0, 1.0) + 1.0) * 8192.0).min(16383.0) as u16;
            let data = [0xE0 | chan, (bend & 0x7F) as u8, (bend >> 7) as u8];
            events.push(&MidiEvent::new(time, 0, data));
        }
        EV_CHANNEL_PRESSURE | EV_POLY_PRESSURE | EV_PROGRAM_CHANGE => {
            let pressure = e.value.clamp(0.0, 1.0);
            if midi {
                let seven = (pressure * 127.0).round() as u8;
                let bytes = match e.kind {
                    EV_CHANNEL_PRESSURE => [0xD0 | chan, seven, 0],
                    EV_POLY_PRESSURE => [0xA0 | chan, key, seven],
                    _ => [0xC0 | chan, e.value.round().clamp(0.0, 127.0) as u8, 0],
                };
                events.push(&MidiEvent::new(time, 0, bytes));
            } else if dialects.contains(NoteDialects::CLAP) && e.kind != EV_PROGRAM_CHANGE {
                let target = if e.kind == EV_CHANNEL_PRESSURE {
                    Pckn::new(0u8, chan, Match::All, Match::All)
                } else {
                    pckn
                };
                events.push(&NoteExpressionEvent::new(
                    time,
                    target,
                    NoteExpressionType::Pressure,
                    pressure,
                ));
            }
        }
        _ => {}
    }
}

impl ClapProcessor {
    fn set_audio_thread(&self, token: usize) {
        self.plugin
            .access_shared_handler(|shared| shared.audio_thread.store(token, Relaxed));
    }

    /// Run the plugin for one block.  `None`: it failed, nothing was written.
    fn render(&mut self, block: &mut Block<'_>, midi: &mut MidiOutput) -> Option<()> {
        let frames = block.output[0].len().min(self.max_frames);
        if frames == 0 {
            return Some(());
        }
        self.set_audio_thread(thread_token());
        self.plugin
            .access_shared_handler(|h| h.flushes.take(&mut self.batch));
        let plugin = self.plugin.ensure_processing_started().ok()?;

        self.events.clear();
        let last = frames as u32 - 1;
        for e in block.events {
            push_event(&mut self.events, e, last, self.dialects);
        }

        let t = block.transport;
        let mut flags = TransportFlags::empty();
        flags.set(
            TransportFlags::HAS_TEMPO | TransportFlags::HAS_BEATS_TIMELINE,
            t.tempo > 0.0,
        );
        flags.set(
            TransportFlags::HAS_TIME_SIGNATURE,
            t.sig_num > 0 && t.sig_den > 0,
        );
        flags.set(TransportFlags::IS_PLAYING, t.flags & TRANSPORT_PLAYING != 0);
        let transport = TransportEvent {
            header: EventHeader::default(),
            flags,
            song_pos_beats: BeatTime::from_float(t.beat),
            song_pos_seconds: Default::default(),
            tempo: t.tempo,
            tempo_inc: 0.0,
            loop_start_beats: Default::default(),
            loop_end_beats: Default::default(),
            loop_start_seconds: Default::default(),
            loop_end_seconds: Default::default(),
            bar_start: BeatTime::from_float(t.bar_beat),
            bar_number: t.bar,
            time_signature_numerator: t.sig_num,
            time_signature_denominator: t.sig_den,
        };

        // An instrument's inputs (if it has any) stay silent.
        // shortcut: a mono main input gets the left channel only; mix down
        // here once a mono effect matters.
        if !self.is_instrument
            && let Some(main) = self.inputs.first_mut()
        {
            for (channel, input) in main.iter_mut().zip(block.input) {
                channel[..frames].copy_from_slice(&input[..frames]);
            }
        }
        if let Some(i) = self.key {
            let mono = self.inputs[i].len() == 1;
            for (ch, out) in self.inputs[i].iter_mut().enumerate() {
                crate::backend::copy_input(&mut out[..frames], block.key, mono, ch);
            }
        }
        let inputs = self
            .input_ports
            .with_input_buffers(self.inputs.iter_mut().map(|port| {
                AudioPortBuffer {
                    latency: 0,
                    channels: AudioPortBufferType::f32_input_only(
                        port.iter_mut()
                            .map(|channel| InputChannel::variable(&mut channel[..frames])),
                    ),
                }
            }));
        let mut outputs = self
            .output_ports
            .with_output_buffers(self.outputs.iter_mut().map(|port| AudioPortBuffer {
                latency: 0,
                channels: AudioPortBufferType::f32_output_only(
                    port.iter_mut().map(|channel| &mut channel[..frames]),
                ),
            }));
        // A note-only plugin still needs the block length. Clack otherwise
        // infers zero frames when both lists of audio ports are empty.
        let inputs = if inputs.frames_count().is_none() && outputs.frames_count().is_none() {
            // SAFETY: the empty list contains no sample buffers to overrun.
            unsafe { InputAudioBuffers::from_raw_buffers(&[], frames as u32) }
        } else {
            inputs
        };
        let edits = Edits::audio(&mut self.edits, &self.edit_stream, 0);
        self.batch
            .deliver(edits, |events| {
                let mut out_events = midi::ProcessEvents {
                    edits: events,
                    midi,
                    voices: &mut self.voices,
                };
                plugin.process(
                    &inputs,
                    &mut outputs,
                    &self.events.as_input(),
                    &mut OutputEvents::from_buffer(&mut out_events),
                    None,
                    Some(&transport),
                )
            })
            .ok()?;

        // The chain is stereo: a mono main output goes to both sides.
        let Some(main) = self.outputs.first().filter(|port| !port.is_empty()) else {
            for out in &mut block.output {
                out.fill(0.);
            }
            return Some(());
        };
        for (side, out) in block.output.iter_mut().enumerate() {
            let channel = &main[side.min(main.len() - 1)];
            out[..frames].copy_from_slice(&channel[..frames]);
            out[frames..].fill(0.0);
        }
        Some(())
    }
}

impl Processor for ClapProcessor {
    fn service_control(&mut self) {
        let (pending, flush) = self.plugin.access_shared_handler(|h| {
            let requested = h.editor_flush.load(Acquire);
            (
                (requested != h.editor_flush_finished.load(Relaxed)).then_some(requested),
                h.flushes.take(&mut self.batch),
            )
        });
        if flush || pending.is_some() {
            self.set_audio_thread(thread_token());
            if let Some(params) = self.params {
                let edits = Edits::audio(&mut self.edits, &self.edit_stream, 0);
                self.batch.deliver(edits, |output| {
                    params.flush_active(
                        &mut self.plugin.plugin_handle(),
                        &InputEvents::empty(),
                        output,
                    );
                });
            }
            if let Some(serial) = pending {
                self.plugin.access_shared_handler(|h| {
                    h.editor_flush_finished.store(serial, Release);
                    h.main.unpark();
                });
            }
        }
    }

    fn process(&mut self, block: &mut Block<'_>, midi: &mut MidiOutput) -> bool {
        let ok = self.render(block, midi).is_some();
        if !ok {
            midi.begin(0);
            for out in &mut block.output {
                out.fill(0.0);
            }
        }
        ok
    }

    fn stop(&mut self) {
        self.set_audio_thread(thread_token());
        self.plugin.ensure_processing_stopped();
        self.set_audio_thread(0);
    }
}

impl Drop for ClapProcessor {
    /// Normally `stop` has already run on the audio thread and this does
    /// nothing.  If that thread died instead, whoever drops the processor
    /// has its role for the moment.
    fn drop(&mut self) {
        self.set_audio_thread(thread_token());
        self.plugin.ensure_processing_stopped();
        self.set_audio_thread(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clack_host::events::event_types::{ParamGestureBeginEvent, ParamGestureEndEvent};

    #[test]
    fn pressure_and_program_use_the_input_ports_dialect() {
        let input = [
            (3, EV_CHANNEL_PRESSURE, 4, 17, 0.5),
            (3, EV_POLY_PRESSURE, 15, 70, 2.0),
            (10, EV_PROGRAM_CHANGE, 0, 17, 126.0),
        ];
        let translated = |dialects| {
            let mut out = EventBuffer::with_capacity(input.len());
            for (offset, kind, chan, key, value) in input {
                let event = shm::Event {
                    offset,
                    kind,
                    chan,
                    key,
                    value,
                    ..Default::default()
                };
                push_event(&mut out, &event, 8, dialects);
            }
            out
        };
        for dialects in [
            NoteDialects::MIDI,
            NoteDialects::CLAP | NoteDialects::MIDI_MPE,
        ] {
            let out = translated(dialects);
            let messages: Vec<_> = out
                .iter()
                .map(|event| {
                    let CoreEventSpace::Midi(midi) = event.as_core_event().unwrap() else {
                        panic!("expected MIDI");
                    };
                    (event.header().time(), midi.data())
                })
                .collect();
            assert_eq!(
                messages,
                [
                    (3, [0xD4, 64, 0]),
                    (3, [0xAF, 70, 127]),
                    (8, [0xC0, 126, 0])
                ]
            );
        }
        let native = translated(NoteDialects::CLAP);
        let expression: Vec<_> = native
            .iter()
            .map(|event| {
                let CoreEventSpace::NoteExpression(pressure) = event.as_core_event().unwrap()
                else {
                    panic!("expected pressure");
                };
                assert_eq!(
                    pressure.expression_type(),
                    Some(NoteExpressionType::Pressure)
                );
                (event.header().time(), pressure.pckn(), pressure.value())
            })
            .collect();
        assert_eq!(
            expression,
            [
                (3, Pckn::new(0u8, 4u8, Match::All, Match::All), 0.5),
                (3, Pckn::new(0u8, 15u8, 70u8, Match::All), 1.0),
            ]
        );
        assert!(translated(NoteDialects::empty()).is_empty());

        for (dialects, raw_notes) in [
            (NoteDialects::MIDI, true),
            (NoteDialects::MIDI_MPE, true),
            (NoteDialects::CLAP | NoteDialects::MIDI, false),
            (NoteDialects::CLAP, false),
            (NoteDialects::empty(), false),
        ] {
            let mut out = EventBuffer::with_capacity(2);
            for (offset, kind, value) in [(1, EV_NOTE_ON, 0.0), (3, EV_NOTE_OFF, 0.5)] {
                let note = shm::Event {
                    offset,
                    kind,
                    chan: 12,
                    key: 74,
                    value,
                    ..Default::default()
                };
                push_event(&mut out, &note, 8, dialects);
            }
            let on = out.get(0).unwrap();
            let off = out.get(1).unwrap();
            assert_eq!((on.header().time(), off.header().time()), (1, 3));
            if raw_notes {
                let CoreEventSpace::Midi(on) = on.as_core_event().unwrap() else {
                    panic!("expected MIDI note on")
                };
                let CoreEventSpace::Midi(off) = off.as_core_event().unwrap() else {
                    panic!("expected MIDI note off")
                };
                assert_eq!(on.data(), [0x9C, 74, 1]);
                assert_eq!(off.data(), [0x8C, 74, 64]);
            } else {
                assert!(matches!(
                    on.as_core_event(),
                    Some(CoreEventSpace::NoteOn(_))
                ));
                assert!(matches!(
                    off.as_core_event(),
                    Some(CoreEventSpace::NoteOff(_))
                ));
            }
        }
    }

    #[test]
    fn a_full_ring_refuses_the_final_clap_value_and_end() {
        let (mut ring, reader) = rtrb::RingBuffer::new(1);
        let mut inbox = EditInbox {
            receiver: Some(reader),
            ..Default::default()
        };
        let mut edits = Edits::audio(&mut ring, &inbox.stream, 42);
        let mut output = OutputEvents::from_buffer(&mut edits);
        let id = ClapId::new(1);
        assert!(output.try_push(ParamGestureBeginEvent::new(0, id)).is_ok());
        assert!(
            output
                .try_push(ParamValueEvent::new(0, id, Pckn::match_all(), 0.75))
                .is_err(),
            "CLAP reported that the rejected final value fit"
        );
        assert!(output.try_push(ParamGestureEndEvent::new(0, id)).is_err());
        // The plugin swallowed both errors. Draining the surviving Begin or
        // finishing a later empty flush cannot certify this incomplete batch.
        assert!(!inbox.complete());
        inbox.collect();
        assert_eq!(
            inbox.notices,
            [Notice::ParamEdit {
                id: 1,
                edit: Edit::Begin,
                at_ns: Some(42),
            }]
        );
        assert!(!inbox.complete());
    }

    #[test]
    fn a_real_gesture_survives_the_state_load_but_a_parameter_echo_does_not() {
        let (mut ring, reader) = rtrb::RingBuffer::new(8);
        let mut inbox = EditInbox {
            receiver: Some(reader),
            ..Default::default()
        };
        let stream = inbox.stream.clone();
        let mut call = Edits::audio(&mut ring, &stream, 0);
        let mut out = OutputEvents::from_buffer(&mut call);
        let id = ClapId::new(1);
        let value = |v| ParamValueEvent::new(0, id, Pckn::match_all(), v);
        out.try_push(value(0.5)).unwrap();
        out.try_push(ParamGestureBeginEvent::new(0, id)).unwrap();
        out.try_push(value(0.75)).unwrap();
        // The DSP invocation finishes after the loading thread has returned.
        inbox.retire_source(0);
        inbox.collect();
        out.try_push(ParamGestureEndEvent::new(0, id)).unwrap();
        out.try_push(value(0.5)).unwrap();
        inbox.collect();
        assert!(matches!(
            inbox.notices.as_slice(),
            [
                Notice::ParamEdit {
                    edit: Edit::Begin,
                    ..
                },
                Notice::ParamEdit {
                    edit: Edit::Value(0.75),
                    ..
                },
                Notice::ParamEdit {
                    edit: Edit::End,
                    ..
                }
            ]
        ));
    }

    #[test]
    fn a_late_source_event_keeps_its_generation_across_replacement() {
        for success in [false, true] {
            let (mut ring, reader) = rtrb::RingBuffer::new(4);
            let mut inbox = EditInbox {
                receiver: Some(reader),
                ..Default::default()
            };
            let stream = inbox.stream.clone();
            let id = ClapId::new(1);
            let value = |v| ParamValueEvent::new(0, id, Pckn::match_all(), v);
            let mut old_call = Edits::audio(&mut ring, &stream, 0);
            OutputEvents::from_buffer(&mut old_call)
                .try_push(value(0.375))
                .unwrap();
            // This callback starts inside the load and emits after it returns.
            let mut during_load = Edits::audio(&mut ring, &stream, 0);
            if success {
                inbox.retire_source(0);
            }
            OutputEvents::from_buffer(&mut during_load)
                .try_push(value(0.5))
                .unwrap();
            let mut next_call = Edits::audio(&mut ring, &stream, 0);
            OutputEvents::from_buffer(&mut next_call)
                .try_push(value(0.875))
                .unwrap();
            inbox.collect();
            let reported = |v| {
                inbox.notices.iter().any(|n| {
                    matches!(n,
                    Notice::ParamEdit {id: 1, edit: Edit::Value(value), at_ns: Some(_)}
                        if *value == v)
                })
            };
            assert_eq!(reported(0.375), !success);
            assert_eq!(reported(0.5), !success);
            assert!(reported(0.875));
        }
    }

    #[test]
    fn failed_and_successful_replacements_account_for_drops_by_invocation() {
        for success in [false, true] {
            for new_drop in [false, true] {
                let mut inbox = EditInbox::default();
                let stream = inbox.stream.clone();
                let (mut old_ring, _old_reader) = rtrb::RingBuffer::new(1);
                let mut old_call = Edits::audio(&mut old_ring, &stream, 0);
                if success {
                    inbox.retire_source(0);
                }
                let id = ClapId::new(1);
                let reject = |call: &mut Edits<'_>| {
                    let mut out = OutputEvents::from_buffer(call);
                    out.try_push(ParamGestureBeginEvent::new(0, id)).unwrap();
                    assert!(out.try_push(ParamGestureEndEvent::new(0, id)).is_err());
                };
                if new_drop {
                    let (mut new_ring, _new_reader) = rtrb::RingBuffer::new(1);
                    reject(&mut Edits::audio(&mut new_ring, &stream, 0));
                }
                // A late old drop cannot overwrite a newer recorded loss.
                reject(&mut old_call);
                assert_eq!(inbox.complete(), success && !new_drop);
            }
        }
    }

    #[test]
    fn collecting_the_full_ring_preserves_the_final_value_and_end_in_order() {
        let (mut ring, reader) = rtrb::RingBuffer::new(EDIT_RING);
        let mut inbox = EditInbox {
            receiver: Some(reader),
            ..Default::default()
        };
        let id = ClapId::new(1);
        {
            let mut edits = Edits::audio(&mut ring, &inbox.stream, 0);
            let mut output = OutputEvents::from_buffer(&mut edits);
            output.try_push(ParamGestureBeginEvent::new(0, id)).unwrap();
            for _ in 1..EDIT_RING {
                output
                    .try_push(ParamValueEvent::new(0, id, Pckn::match_all(), 0.25))
                    .unwrap();
            }
        }
        inbox.collect();
        let mut edits = Edits::audio(&mut ring, &inbox.stream, 0);
        let mut output = OutputEvents::from_buffer(&mut edits);
        output
            .try_push(ParamValueEvent::new(0, id, Pckn::match_all(), 0.75))
            .unwrap();
        output.try_push(ParamGestureEndEvent::new(0, id)).unwrap();
        assert!(inbox.complete());
        inbox.collect();
        assert_eq!(inbox.notices.len(), EDIT_RING + 2);
        assert!(matches!(
            inbox.notices[0],
            Notice::ParamEdit {
                id: 1,
                edit: Edit::Begin,
                at_ns: Some(_)
            }
        ));
        assert!(matches!(
            &inbox.notices[EDIT_RING..],
            [
                Notice::ParamEdit {
                    id: 1,
                    edit: Edit::Value(0.75),
                    at_ns: Some(_)
                },
                Notice::ParamEdit {
                    id: 1,
                    edit: Edit::End,
                    at_ns: Some(_)
                }
            ]
        ));
    }
}

//! The sound card: the output stream the engine renders into, and the
//! audio settings.
//!
//! The engine runs at the selected rate or the device's own rate.  Its callback thread is
//! pinned to one core, which the helpers' audio threads share (see
//! docs/p0-probe-results.md), and asks for real-time priority on its first
//! call.  With parallel chains (opt-in) each strip's helpers run on a core
//! of their own, which only pays while cores are kept out of deep sleep.

use std::fs::File;
use std::io::Write;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, mpsc};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    BufferSize, SampleFormat, StreamConfig, SupportedBufferSize, SupportedStreamConfigRange,
};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use rustix::thread::{CpuSet, sched_getaffinity, sched_setaffinity};
use serde::{Deserialize, Serialize};

use super::Engine;
use super::meter::EngineStats;

/// Frames per callback asked of a sound card opened directly unless set
/// otherwise.
pub const DEFAULT_FRAMES: u32 = 128;
/// Frames per callback through a sound server's bridge unless set
/// otherwise: its callbacks come no closer than about 5 ms whatever is asked
/// (docs/p0-probe-results.md), and a smaller buffer only underruns more.
pub const BRIDGE_FRAMES: u32 = 256;
/// Frames per callback the app asks a device for.
pub const FRAMES: std::ops::RangeInclusive<u32> = 16..=2048;
/// Repeats of one stream error closer together than this are one burst.
const BURST: Duration = Duration::from_secs(1);
/// How long the audio system may take to describe a device (PipeWire can
/// hang here when it is unwell).
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const SETTINGS_FILE: &str = "settings.json";

/// The audio part of `~/.kapellmeister/settings.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    /// Output device id or name (see `GET /api/audio/devices`); `None` =
    /// the system's default.
    pub audio_device: Option<String>,
    /// Frames per callback: 64, 128 or 256 are sensible; `None` = what
    /// suits the device ([`default_frames`]).
    pub frames: Option<u32>,
    /// A rate offered by the preferred output. None follows the device default.
    pub sample_rate: Option<u32>,
    /// The core for the engine and its helpers; `None` = chosen at start.
    pub audio_cpu: Option<u16>,
    /// Run the strips' plugin chains side by side on several cores, kept
    /// awake while the app runs.
    pub parallel_chains: bool,
    /// Empty selects all eligible cores. Keep only available cores at startup.
    pub chain_cores: Vec<u16>,
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

/// The root command that lets the app keep cores awake, for a machine
/// where `/dev/cpu_dma_latency` is root's alone.
pub const KEEP_AWAKE_RULE: &str = "echo 'KERNEL==\"cpu_dma_latency\", MODE=\"0666\"' \
| sudo tee /etc/udev/rules.d/70-kapellmeister.rules >/dev/null \
&& sudo udevadm control --reload && sudo udevadm trigger --name-match=cpu_dma_latency";

/// Keep every core out of deep sleep while the returned file is open, so
/// a helper on another core wakes in microseconds instead of up to a
/// millisecond.
pub fn keep_cores_awake() -> Result<File, String> {
    const PATH: &str = "/dev/cpu_dma_latency";
    let refused = |e: std::io::Error| {
        format!(
            "cannot keep cores awake ({PATH}: {e}); one root command allows it: {KEEP_AWAKE_RULE}"
        )
    };
    let mut file = File::options().write(true).open(PATH).map_err(refused)?;
    file.write_all(&0i32.to_ne_bytes()).map_err(refused)?;
    Ok(file)
}

/// The cores for parallel chains: the fast ones of `allowed` (the
/// `performance` cores, if any of them are allowed), without cores 0 and 1
/// when there are others (the system's housekeeping), the engine's own
/// (`audio`) first.
pub fn pick_chain_cores(
    allowed: &[usize],
    performance: Option<&[usize]>,
    audio: Option<u16>,
) -> Vec<u16> {
    let fast: Vec<usize> = match performance {
        Some(p) if allowed.iter().any(|c| p.contains(c)) => {
            allowed.iter().copied().filter(|c| p.contains(c)).collect()
        }
        _ => allowed.to_vec(),
    };
    let quiet: Vec<usize> = fast.iter().copied().filter(|&c| c >= 2).collect();
    let pool = if quiet.is_empty() { fast } else { quiet };
    let mut cores: Vec<u16> = pool
        .into_iter()
        .filter_map(|c| u16::try_from(c).ok())
        .collect();
    if let Some(audio) = audio
        && let Some(at) = cores.iter().position(|&c| c == audio)
    {
        cores.remove(at);
        cores.insert(0, audio);
    }
    cores
}

/// [`pick_chain_cores`] for this machine.
pub fn chain_cores(audio: Option<u16>) -> Vec<u16> {
    let Ok(set) = sched_getaffinity(None) else {
        return Vec::new();
    };
    let allowed: Vec<usize> = (0..CpuSet::MAX_CPU).filter(|&c| set.is_set(c)).collect();
    let performance = std::fs::read_to_string("/sys/devices/cpu_core/cpus")
        .ok()
        .map(|list| parse_cpu_list(&list));
    pick_chain_cores(&allowed, performance.as_deref(), audio)
}

/// Where the chains run when parallel chains are `wanted`, and the file
/// that keeps the cores awake meanwhile: on one core (the engine's), with
/// why, when the cores cannot be kept awake or there is only one.
pub fn parallel_chains(
    wanted: bool,
    audio: Option<u16>,
    selected: &[u16],
) -> (Chains, Option<File>) {
    if !wanted {
        return (Chains::default(), None);
    }
    let (awake, file) = match keep_cores_awake() {
        Ok(file) => (Ok(()), Some(file)),
        Err(why) => (Err(why), None),
    };
    let mut cores = chain_cores(audio);
    if !selected.is_empty() {
        cores.retain(|c| selected.contains(c));
    }
    let chains = chains_for(wanted, awake, cores);
    match &chains.refused {
        Some(why) => log::warn!("audio: parallel chains are off: {why}"),
        None => log::info!(
            "audio: plugin chains run on cores {:?}, kept awake",
            chains.cores
        ),
    }
    // Back on one core, nothing needs to stay awake.
    let file = file.filter(|_| chains.refused.is_none());
    (chains, file)
}

/// The decision of [`parallel_chains`]: whether the cores could be kept
/// awake (or why not), and the cores this machine offers the chains.
pub fn chains_for(wanted: bool, awake: Result<(), String>, cores: Vec<u16>) -> Chains {
    let refused = |why: String| Chains {
        cores: Vec::new(),
        refused: Some(why),
    };
    match awake {
        _ if !wanted => Chains::default(),
        Err(why) => refused(why),
        Ok(()) if cores.len() < 2 => refused("fewer than two selected cores are available".into()),
        Ok(()) => Chains {
            cores,
            refused: None,
        },
    }
}

/// Where the plugin chains run, for the API and the window.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Chains {
    /// The cores the strips' chains spread over; empty: one after another
    /// on the engine's core.
    pub cores: Vec<u16>,
    /// Why parallel chains were asked for and are off.
    pub refused: Option<String>,
}

fn read_settings(data_dir: &Path) -> Result<AudioSettings, String> {
    let path = data_dir.join(SETTINGS_FILE);
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(AudioSettings::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// The settings in `data_dir`; defaults when the file is missing.
pub fn load_settings(data_dir: &Path) -> AudioSettings {
    read_settings(data_dir).unwrap_or_else(|e| {
        log::warn!("audio: ignoring {e}");
        AudioSettings::default()
    })
}

/// CPU numbers in the kernel's list format, e.g. `0-3,8,10-11`.
pub fn parse_cpu_list(list: &str) -> Vec<usize> {
    let mut cpus = Vec::new();
    for part in list.trim().split(',').filter(|p| !p.is_empty()) {
        let range: Option<(usize, usize)> = match part.split_once('-') {
            Some((a, b)) => a.trim().parse().ok().zip(b.trim().parse().ok()),
            None => part.trim().parse().ok().map(|a| (a, a)),
        };
        if let Some((a, b)) = range {
            cpus.extend(a..=b);
        }
    }
    cpus
}

/// The core for the engine and its helpers: among the cores this process
/// may use (and the performance cores, on a hybrid CPU), the first one
/// after the first two, which take most interrupts; else the first.
pub fn pick_cpu(allowed: &[usize], performance: Option<&[usize]>) -> Option<u16> {
    let fast: Vec<usize> = match performance {
        Some(p) if allowed.iter().any(|c| p.contains(c)) => {
            allowed.iter().copied().filter(|c| p.contains(c)).collect()
        }
        _ => allowed.to_vec(),
    };
    let cpu = fast
        .iter()
        .copied()
        .find(|&c| c >= 2)
        .or(fast.first().copied())?;
    u16::try_from(cpu).ok()
}

/// [`pick_cpu`] for this machine.
pub fn default_cpu() -> Option<u16> {
    let set = sched_getaffinity(None).ok()?;
    let allowed: Vec<usize> = (0..CpuSet::MAX_CPU).filter(|&c| set.is_set(c)).collect();
    let performance = std::fs::read_to_string("/sys/devices/cpu_core/cpus")
        .ok()
        .map(|list| parse_cpu_list(&list));
    pick_cpu(&allowed, performance.as_deref())
}

/// An output device: `id` is stable and unique (for ALSA the PCM name,
/// e.g. `alsa:hw:CARD=PCH,DEV=0`); `name` is for people.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
}

/// Frames per callback for `device` when neither `--frames` nor the
/// settings say: [`BRIDGE_FRAMES`] through a sound server's bridge (ALSA's
/// `pulse` or `pipewire`, or a device that names PulseAudio or PipeWire, as
/// `default` does when it goes there), [`DEFAULT_FRAMES`] on a card.
pub fn default_frames(device: &DeviceInfo) -> u32 {
    let id = device.id.strip_prefix("alsa:").unwrap_or(&device.id);
    let name = device.name.to_lowercase();
    let bridge = matches!(id, "pulse" | "pipewire")
        || name.contains("pulseaudio")
        || name.contains("pipewire");
    if bridge {
        BRIDGE_FRAMES
    } else {
        DEFAULT_FRAMES
    }
}

pub(crate) fn device_info(device: &cpal::Device) -> DeviceInfo {
    let name = device.to_string();
    let id = device
        .id()
        .map_or_else(|_| name.clone(), |id| id.to_string());
    DeviceInfo { id, name }
}

/// Whether `wanted` names this device: its id, its id without the host
/// (`hw:CARD=PCH,DEV=0`), or its name.
pub fn names_device(info: &DeviceInfo, wanted: &str) -> bool {
    info.id == wanted
        || info.id.split_once(':').is_some_and(|(_, id)| id == wanted)
        || info.name == wanted
}

/// The output devices.
pub fn devices() -> Vec<DeviceInfo> {
    match cpal::default_host().output_devices() {
        Ok(devices) => devices.map(|d| device_info(&d)).collect(),
        Err(e) => {
            log::warn!("audio: cannot list devices: {e}");
            Vec::new()
        }
    }
}

/// The input devices (microphones and line inputs).
pub fn input_devices() -> Vec<DeviceInfo> {
    match cpal::default_host().input_devices() {
        Ok(devices) => devices.map(|d| device_info(&d)).collect(),
        Err(e) => {
            log::warn!("audio: cannot list input devices: {e}");
            Vec::new()
        }
    }
}

/// Choices for the output shown in Studio. Keep the driver's preferred rate
/// even for cards with a non-standard clock.
pub(crate) struct Rates {
    pub device: DeviceInfo,
    pub default: u32,
    pub choices: Vec<u32>,
}

pub(crate) fn rates(wanted: Option<&str>) -> Result<Rates, String> {
    let device = find_device(wanted)?;
    let own = probe(&device, |d| d.default_output_config())?;
    let offered = output_configs(&device)?;
    let default = own.sample_rate();
    let mut choices = vec![44_100, 48_000, 88_200, 96_000, 176_400, 192_000, default];
    choices.sort_unstable();
    choices.dedup();
    choices.retain(|&hz| offered_at(&offered, hz, own.channels()).is_some());
    Ok(Rates {
        device: device_info(&device),
        default,
        choices,
    })
}

fn output_configs(device: &cpal::Device) -> Result<Vec<SupportedStreamConfigRange>, String> {
    probe(device, |d| {
        d.supported_output_configs().map(Iterator::collect)
    })
}

/// What the engine needs to know before it can be built.
pub struct Prepared {
    device: cpal::Device,
    config: StreamConfig,
    pub info: DeviceInfo,
}

impl Prepared {
    pub fn sample_rate(&self) -> u32 {
        self.config.sample_rate
    }
}

/// What is playing.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AudioInfo {
    pub device: DeviceInfo,
    pub sample_rate: u32,
    /// Frames per callback, when the device took the size asked for.
    pub frames: Option<u32>,
    pub channels: u16,
    pub cpu: Option<u16>,
    pub chains: Chains,
}

/// An open output stream; dropping it stops the sound.
pub struct Output {
    // First: the callbacks have stopped before the engine goes with `slot`.
    stream: cpal::Stream,
    pub info: AudioInfo,
    /// Keeps the cores awake for parallel chains while it is open.
    pub awake: Option<File>,
    slot: Arc<Slot<Engine>>,
    /// The turn of `stream` in `slot`.
    turn: u32,
    stats: Arc<EngineStats>,
    errors: Option<mpsc::Sender<String>>,
}

/// The output device `wanted` names, or the system's default.
fn find_device(wanted: Option<&str>) -> Result<cpal::Device, String> {
    let host = cpal::default_host();
    match wanted {
        None => host
            .default_output_device()
            .ok_or_else(|| "no audio output device".into()),
        Some(wanted) => host
            .output_devices()
            .map_err(|e| format!("cannot list audio devices: {e}"))?
            .find(|d| names_device(&device_info(d), wanted))
            .ok_or_else(|| format!("no audio output device {wanted}")),
    }
}

/// Ask `device` something on a thread of its own, giving up after
/// [`PROBE_TIMEOUT`]: an unwell PipeWire can hang there.
fn probe<T: Send + 'static, E: std::fmt::Display + Send + 'static>(
    device: &cpal::Device,
    ask: impl FnOnce(cpal::Device) -> Result<T, E> + Send + 'static,
) -> Result<T, String> {
    let name = device.to_string();
    let (tx, rx) = mpsc::channel();
    let device = device.clone();
    std::thread::spawn(move || {
        let _ = tx.send(ask(device).map_err(|e| e.to_string()));
    });
    match rx.recv_timeout(PROBE_TIMEOUT) {
        Ok(answer) => answer.map_err(|e| format!("{name}: {e}")),
        Err(_) => Err(format!(
            "{name} did not answer within {} s; is the audio server running?",
            PROBE_TIMEOUT.as_secs()
        )),
    }
}

/// [`BufferSize::Fixed`] `frames` if `offered` allows it, else the
/// device's own.
fn buffer_size(name: &str, offered: &SupportedBufferSize, frames: u32) -> BufferSize {
    match offered {
        SupportedBufferSize::Range { min, max } if !(*min..=*max).contains(&frames) => {
            log::warn!("audio: {name} takes {min}..={max} frames, not {frames}");
            BufferSize::Default
        }
        _ => BufferSize::Fixed(frames),
    }
}

/// Find the output device (`wanted`, or the default) and settle its
/// format: 32-bit float at the chosen or default rate, `frames` per callback (or
/// what suits the device, [`default_frames`]) if the device allows it.
pub fn prepare(
    wanted: Option<&str>,
    frames: Option<u32>,
    rate: Option<u32>,
) -> Result<Prepared, String> {
    if let Some(rate) = rate {
        match prepare_at(wanted, frames, rate) {
            Ok(prepared) => return Ok(prepared),
            Err(Unready::Failed(why)) => return Err(why),
            Err(Unready::Rate(why)) => log::warn!("audio: {why}, using device default"),
        }
    }
    let device = find_device(wanted)?;
    let info = device_info(&device);
    let frames = frames.unwrap_or_else(|| default_frames(&info));
    let supported = probe(&device, |d| d.default_output_config())?;
    if supported.sample_format() != SampleFormat::F32 {
        log::info!(
            "audio: {} prefers {:?}; asking for 32-bit float",
            info.name,
            supported.sample_format()
        );
    }
    Ok(Prepared {
        config: StreamConfig {
            channels: supported.channels().max(1),
            sample_rate: supported.sample_rate(),
            buffer_size: buffer_size(&info.name, supported.buffer_size(), frames),
        },
        device,
        info,
    })
}

/// Why a device cannot take the engine over now.
#[derive(Debug, PartialEq)]
pub enum Unready {
    /// It does not play at the engine's rate: only from the next start on.
    Rate(String),
    Failed(String),
}

/// The channel count and buffer sizes a device offers at `rate`, its own
/// channel count (`channels`) and 32-bit float first; `None` when it does
/// not play at `rate`.
pub fn offered_at(
    offered: &[SupportedStreamConfigRange],
    rate: u32,
    channels: u16,
) -> Option<(u16, SupportedBufferSize)> {
    offered
        .iter()
        .filter(|r| (r.min_sample_rate()..=r.max_sample_rate()).contains(&rate))
        .max_by_key(|r| {
            (
                r.channels() == channels,
                r.sample_format() == SampleFormat::F32,
            )
        })
        .map(|r| (r.channels().max(1), *r.buffer_size()))
}

/// [`prepare`] for a device that takes over a running engine: at the
/// engine's `rate`.
fn prepare_at(wanted: Option<&str>, frames: Option<u32>, rate: u32) -> Result<Prepared, Unready> {
    let device = find_device(wanted).map_err(Unready::Failed)?;
    let info = device_info(&device);
    let own = probe(&device, |d| d.default_output_config()).map_err(Unready::Failed)?;
    let offered = output_configs(&device).map_err(Unready::Failed)?;
    let Some((channels, buffers)) = offered_at(&offered, rate, own.channels()) else {
        return Err(Unready::Rate(format!(
            "{} does not play at {rate} Hz, the rate the plugins run at",
            info.name
        )));
    };
    let frames = frames.unwrap_or_else(|| default_frames(&info));
    Ok(Prepared {
        config: StreamConfig {
            channels,
            sample_rate: rate,
            buffer_size: buffer_size(&info.name, &buffers, frames),
        },
        device,
        info,
    })
}

/// The engine between blocks.  A stream's callback borrows it for the
/// block it renders, if it is that stream's turn; a stream whose turn has
/// passed plays silence and leaves it alone.  No lock: a borrow swaps the
/// engine out and gives it back.
pub(crate) struct Slot<E> {
    engine: AtomicPtr<E>,
    /// The stream that renders, by the number it was opened with.
    turn: AtomicU32,
    /// Shared between threads as a `Mutex<E>` would be.
    _owns: PhantomData<Mutex<E>>,
}

impl<E> Slot<E> {
    pub(crate) fn new(engine: E, turn: u32) -> Self {
        Slot {
            engine: AtomicPtr::new(Box::into_raw(Box::new(engine))),
            turn: AtomicU32::new(turn),
            _owns: PhantomData,
        }
    }

    /// The engine for one block of the stream of `turn`: `None` when it is
    /// another stream's turn, or while a callback still has it.
    pub(crate) fn borrow(&self, turn: u32) -> Option<Borrowed<'_, E>> {
        if self.turn.load(Ordering::Acquire) != turn {
            return None;
        }
        let engine = self.engine.swap(ptr::null_mut(), Ordering::AcqRel);
        Some(Borrowed {
            slot: self,
            engine: NonNull::new(engine)?,
        })
    }

    /// The stream of `turn` renders from its next block on.
    pub(crate) fn hand_to(&self, turn: u32) {
        self.turn.store(turn, Ordering::Release);
    }

    /// The engine back for good, when no stream renders it any more.
    pub(crate) fn take(&self) -> Option<Box<E>> {
        let engine = NonNull::new(self.engine.swap(ptr::null_mut(), Ordering::AcqRel))?;
        // SAFETY: a pointer in the slot came from `Box::into_raw` in `new`
        // and is not lent: a borrow swaps it out and puts it back whole.
        Some(unsafe { Box::from_raw(engine.as_ptr()) })
    }
}

impl<E> Drop for Slot<E> {
    fn drop(&mut self) {
        drop(self.take());
    }
}

/// The engine, lent to one callback until this is dropped.
pub(crate) struct Borrowed<'a, E> {
    slot: &'a Slot<E>,
    engine: NonNull<E>,
}

impl<E> Deref for Borrowed<'_, E> {
    type Target = E;
    fn deref(&self) -> &E {
        // SAFETY: swapped out of the slot, so no one else reaches it.
        unsafe { self.engine.as_ref() }
    }
}

impl<E> DerefMut for Borrowed<'_, E> {
    fn deref_mut(&mut self) -> &mut E {
        // SAFETY: as in `deref`.
        unsafe { self.engine.as_mut() }
    }
}

impl<E> Drop for Borrowed<'_, E> {
    fn drop(&mut self) {
        self.slot
            .engine
            .store(self.engine.as_ptr(), Ordering::Release);
    }
}

/// A stream on the prepared device that renders the engine in `slot` while
/// it is turn `turn`, and plays silence otherwise.  Also whether its
/// callback has run yet.
fn open(
    prepared: Prepared,
    slot: Arc<Slot<Engine>>,
    turn: u32,
    cpu: Option<u16>,
    stats: Arc<EngineStats>,
    errors: Option<mpsc::Sender<String>>,
) -> Result<(cpal::Stream, AudioInfo, Arc<AtomicBool>), String> {
    let Prepared {
        device,
        config,
        info: device_info,
    } = prepared;
    let name = device_info.name.clone();
    let channels = usize::from(config.channels);
    let frames = match config.buffer_size {
        BufferSize::Fixed(frames) => Some(frames),
        BufferSize::Default => None,
    };
    let sample_rate = config.sample_rate;
    let called = Arc::new(AtomicBool::new(false));
    let calls = called.clone();
    let (mut realtime, mut reported) = (None, false);
    let built = device.build_output_stream(
        config,
        move |out: &mut [f32], info: &cpal::OutputCallbackInfo| {
            let realtime = *realtime
                .get_or_insert_with(|| settle_thread(cpu, out.len() / channels, sample_rate));
            calls.store(true, Ordering::Release);
            let Some(mut engine) = slot.borrow(turn) else {
                out.fill(0.0);
                return;
            };
            if !reported {
                engine.report_realtime(realtime);
                reported = true;
            }
            let at = info.timestamp();
            let latency = at.playback.saturating_duration_since(at.callback);
            engine.process(out, channels, latency);
        },
        move |e| {
            stats.device_error();
            match &errors {
                Some(errors) => {
                    let _ = errors.send(e.to_string());
                }
                None => log::error!("audio: {e}"),
            }
        },
        Some(PROBE_TIMEOUT),
    );
    let stream = built.map_err(|e| format!("cannot open {name}: {e}"))?;
    stream
        .play()
        .map_err(|e| format!("cannot start {name}: {e}"))?;
    let info = AudioInfo {
        device: device_info,
        sample_rate,
        frames,
        channels: channels as u16,
        cpu,
        chains: Chains::default(),
    };
    Ok((stream, info, called))
}

fn log_playing(info: &AudioInfo) {
    log::info!(
        "audio: {} ({}) at {} Hz, {} frames per callback{}",
        info.device.name,
        info.device.id,
        info.sample_rate,
        info.frames
            .map_or_else(|| "default".into(), |f| f.to_string()),
        info.cpu.map_or_else(String::new, |c| format!(", core {c}"))
    );
}

/// Start playing `engine` on the prepared device.  On failure the engine
/// comes back, so the caller can fall back to the clock.
pub fn start(
    prepared: Prepared,
    engine: Engine,
    cpu: Option<u16>,
) -> Result<Output, (String, Option<Box<Engine>>)> {
    let stats = engine.stats();
    let slot = Arc::new(Slot::new(engine, 0));
    let errors = error_log();
    let opened = open(
        prepared,
        slot.clone(),
        0,
        cpu,
        stats.clone(),
        errors.clone(),
    );
    match opened {
        Ok((stream, info, _)) => {
            log_playing(&info);
            Ok(Output {
                stream,
                info,
                awake: None,
                slot,
                turn: 0,
                stats,
                errors,
            })
        }
        // The stream is closed: no callback has the engine.
        Err(why) => Err((why, slot.take())),
    }
}

/// How long a device may take to call back the first time: through ALSA's
/// pulse plugin to an idle PulseAudio sink that is about two seconds.
const STARTS: Duration = Duration::from_secs(5);

/// What plays the engine, shared by the API and the window: which device,
/// and moving the engine to another one while it plays.
#[derive(Clone, Default)]
pub struct Audio(Arc<Playing>);

#[derive(Default)]
struct Playing {
    /// Held by a switch from start to end, so that switches take turns.
    output: Mutex<Option<Output>>,
    /// What plays, for readers who must not wait for a switch.
    info: RwLock<Option<AudioInfo>>,
    /// Successful preference writes, including switches saved for the next start.
    settings_revision: AtomicU64,
}

/// How a switch went.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "switched", rename_all = "snake_case")]
pub enum Switched {
    /// The engine plays there now.
    Now { audio: AudioInfo },
    /// The device is kept for the next start: it cannot take over now.
    NextStart { why: String },
}

impl Audio {
    pub fn new(output: Output) -> Audio {
        let info = RwLock::new(Some(output.info.clone()));
        Audio(Arc::new(Playing {
            output: Mutex::new(Some(output)),
            info,
            settings_revision: AtomicU64::default(),
        }))
    }

    /// What plays; `None` without a device.
    pub fn info(&self) -> Option<AudioInfo> {
        self.0
            .info
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn settings_revision(&self) -> u64 {
        self.0.settings_revision.load(Ordering::Acquire)
    }

    fn keep_device(
        &self,
        dir: &Path,
        saved: &AudioSettings,
        settings: &AudioSettings,
    ) -> Result<(), String> {
        let path = dir.join(SETTINGS_FILE);
        let bytes = serde_json::to_vec_pretty(settings).map_err(|e| e.to_string())?;
        // A probe may take seconds. Serialize the final check and atomic replacement
        // across windows on the directory, whose inode survives renaming the file.
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let directory = File::open(dir).map_err(|e| e.to_string())?;
        directory
            .try_lock()
            .map_err(|e| format!("Could not lock audio settings: {e}"))?;
        if read_settings(dir)? != *saved {
            return Err("Audio settings changed while the output was being prepared. Check them and apply again.".into());
        }
        crate::paths::write_file(&path, &bytes, true)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        self.0.settings_revision.fetch_add(1, Ordering::Release);
        Ok(())
    }

    /// Move the engine to the device `wanted` names (the system's default
    /// for `None`), at `frames` per callback (what suits the device for
    /// `None`), and keep that choice in the settings in `data_dir`.  The
    /// new stream has called back before the old one stops; until then
    /// anything that goes wrong leaves the old one playing.  A device that
    /// does not play at the engine's rate is kept for the next start, as is
    /// another size for a sound card that cannot be opened twice.
    /// Takes up to some seconds: not for the window's thread.
    pub fn switch(
        &self,
        wanted: Option<&str>,
        frames: Option<u32>,
        data_dir: &Path,
    ) -> Result<Switched, String> {
        self.switch_with(data_dir, |settings| {
            if settings.audio_device.as_deref() != wanted {
                settings.sample_rate = None;
            }
            settings.audio_device = wanted.map(str::to_owned);
            settings.frames = frames;
        })
    }

    /// Resolve a preference change while holding the same lock as the stream swap and save.
    /// This lets Studio apply just its edited fields on top of any earlier switch.
    pub(crate) fn switch_with(
        &self,
        data_dir: &Path,
        choose: impl FnOnce(&mut AudioSettings),
    ) -> Result<Switched, String> {
        let mut output = self.0.output.lock().unwrap_or_else(PoisonError::into_inner);
        let saved = read_settings(data_dir)?;
        let mut settings = saved.clone();
        choose(&mut settings);
        let wanted = settings.audio_device.as_deref();
        let frames = settings.frames;
        if let Some(frames) = frames.filter(|f| !FRAMES.contains(f)) {
            let (min, max) = (FRAMES.start(), FRAMES.end());
            return Err(format!("frames must be {min} to {max}, not {frames}"));
        }
        let Some(old) = output.as_mut() else {
            self.keep_device(data_dir, &saved, &settings)?;
            let why = "no audio device plays now".into();
            return Ok(Switched::NextStart { why });
        };
        let rate = settings.sample_rate.unwrap_or(old.info.sample_rate);
        let chains_changed = settings.parallel_chains != saved.parallel_chains
            || settings.chain_cores != saved.chain_cores;
        if chains_changed
            && settings.audio_device == saved.audio_device
            && frames == saved.frames
            && settings.sample_rate == saved.sample_rate
        {
            self.keep_device(data_dir, &saved, &settings)?;
            return Ok(Switched::NextStart {
                why: "The plugin chains are assigned at startup".into(),
            });
        }
        let prepared = match prepare_at(wanted, frames, rate) {
            Ok(_) if rate != old.info.sample_rate => {
                self.keep_device(data_dir, &saved, &settings)?;
                return Ok(Switched::NextStart {
                    why: "The plugin sample rate is set at startup".into(),
                });
            }
            Err(Unready::Rate(why)) if settings.sample_rate.is_some() => return Err(why),
            Ok(prepared) => prepared,
            Err(Unready::Rate(why)) => {
                self.keep_device(data_dir, &saved, &settings)?;
                return Ok(Switched::NextStart { why });
            }
            Err(Unready::Failed(why)) => return Err(why),
        };
        let turn = old.turn.wrapping_add(1);
        let same = prepared.info.id == old.info.device.id;
        let (slot, stats, errors) = (old.slot.clone(), old.stats.clone(), old.errors.clone());
        let (stream, info, called) = match open(prepared, slot, turn, old.info.cpu, stats, errors) {
            Ok(opened) => opened,
            // A sound card opened directly cannot be opened twice: in
            // another size it plays from the next start.
            Err(why) if same => {
                self.keep_device(data_dir, &saved, &settings)?;
                let why = format!("{why}; it is open now, so the change applies at the next start");
                return Ok(Switched::NextStart { why });
            }
            Err(why) => return Err(why),
        };
        let deadline = Instant::now() + STARTS;
        while !called.load(Ordering::Acquire) {
            if Instant::now() >= deadline {
                return Err(format!("{} did not start playing", info.device.name));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // The new callback is ready. A failed preference write can still leave the old stream playing.
        self.keep_device(data_dir, &saved, &settings)?;
        old.slot.hand_to(turn);
        drop(std::mem::replace(&mut old.stream, stream));
        old.turn = turn;
        old.info = AudioInfo {
            chains: old.info.chains.clone(),
            ..info
        };
        let info = old.info.clone();
        *self.0.info.write().unwrap_or_else(PoisonError::into_inner) = Some(info.clone());
        log_playing(&info);
        Ok(Switched::Now { audio: info })
    }
}

/// One log line per burst of the same stream error: the first at once, and
/// how many more came when the burst ends. cpal retries a failing ALSA call
/// in a loop; after an underrun through ALSA's pulse plugin that is about
/// 1,200 errors in 30 ms.
#[derive(Default)]
pub struct Burst {
    /// The error being repeated, how many more times it came, and when last.
    open: Option<(String, u64, Instant)>,
}

impl Burst {
    /// The lines to log for `error`, come at `now`.
    pub fn error(&mut self, error: String, now: Instant) -> Vec<String> {
        if let Some((open, more, last)) = &mut self.open
            && *open == error
            && now.saturating_duration_since(*last) < BURST
        {
            *more += 1;
            *last = now;
            return Vec::new();
        }
        let mut lines: Vec<String> = self.close().into_iter().collect();
        lines.push(error.clone());
        self.open = Some((error, 0, now));
        lines
    }

    /// When the burst has ended if nothing more comes.
    pub fn ends(&self) -> Option<Instant> {
        self.open.as_ref().map(|&(_, _, last)| last + BURST)
    }

    /// End the burst: the line saying how many more came, if any did.
    pub fn close(&mut self) -> Option<String> {
        let (error, more, _) = self.open.take()?;
        match more {
            0 => None,
            1 => Some(format!("{error} (once more)")),
            _ => Some(format!("{error} ({more} more times)")),
        }
    }
}

/// A thread that logs the stream's errors, one line per burst, so the
/// audio thread does not write a thousand lines; `None` if it cannot start.
fn error_log() -> Option<mpsc::Sender<String>> {
    let (errors, inbox) = mpsc::channel::<String>();
    let spawned = std::thread::Builder::new()
        .name("audio errors".into())
        .spawn(move || {
            let mut burst = Burst::default();
            loop {
                let next = match burst.ends() {
                    Some(at) => inbox.recv_timeout(at.saturating_duration_since(Instant::now())),
                    None => inbox
                        .recv()
                        .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
                };
                let lines = match next {
                    Ok(error) => burst.error(error, Instant::now()),
                    Err(mpsc::RecvTimeoutError::Timeout) => burst.close().into_iter().collect(),
                    // The stream is gone.
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        if let Some(line) = burst.close() {
                            log::error!("audio: {line}");
                        }
                        return;
                    }
                };
                for line in lines {
                    log::error!("audio: {line}");
                }
            }
        });
    match spawned {
        Ok(_) => Some(errors),
        Err(e) => {
            log::warn!("audio: cannot start the error log: {e}");
            None
        }
    }
}

/// Once, on the callback thread: pin it, give it real-time priority, and
/// raise its real-time CPU-time soft limit to the hard one, as the helpers
/// do, so one slow block cannot get the app killed.  Whether it got
/// real-time priority.
fn settle_thread(cpu: Option<u16>, frames: usize, sample_rate: u32) -> bool {
    if let Some(cpu) = cpu {
        let mut set = CpuSet::new();
        set.set(usize::from(cpu));
        if let Err(e) = sched_setaffinity(None, &set) {
            log::warn!("audio: cannot pin the audio thread to core {cpu}: {e}");
        }
    }
    let promoted =
        audio_thread_priority::promote_current_thread_to_real_time(frames as u32, sample_rate);
    if let Err(e) = &promoted {
        log::warn!("audio: no real-time priority for the audio thread: {e}");
    }
    let limit = getrlimit(Resource::Rttime);
    if limit.current != limit.maximum {
        let _ = setrlimit(
            Resource::Rttime,
            Rlimit {
                current: limit.maximum,
                maximum: limit.maximum,
            },
        );
    }
    promoted.is_ok()
}

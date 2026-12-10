//! The sound card: the output stream the engine renders into, and the
//! audio settings.
//!
//! The engine runs at the device's own sample rate.  Its callback thread is
//! pinned to one core, which the helpers' audio threads share (see
//! docs/p0-probe-results.md), and asks for real-time priority on its first
//! call.

use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, SampleFormat, StreamConfig, SupportedBufferSize};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use rustix::thread::{CpuSet, sched_getaffinity, sched_setaffinity};
use serde::{Deserialize, Serialize};

use super::Engine;

/// Frames per callback asked of the device unless set otherwise.
pub const DEFAULT_FRAMES: u32 = 128;
/// How long the audio system may take to describe a device (PipeWire can
/// hang here when it is unwell).
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const SETTINGS_FILE: &str = "settings.json";

/// The audio part of `~/.kapellmeister/settings.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    /// Output device id or name (see `GET /api/audio/devices`); `None` =
    /// the system's default.
    pub audio_device: Option<String>,
    /// Frames per callback: 64, 128 or 256 are sensible.
    pub frames: u32,
    /// The core for the engine and its helpers; `None` = chosen at start.
    pub audio_cpu: Option<u16>,
}

impl Default for AudioSettings {
    fn default() -> Self {
        AudioSettings {
            audio_device: None,
            frames: DEFAULT_FRAMES,
            audio_cpu: None,
        }
    }
}

/// The settings in `data_dir`; defaults when the file is missing.
pub fn load_settings(data_dir: &Path) -> AudioSettings {
    let path = data_dir.join(SETTINGS_FILE);
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            log::warn!("audio: ignoring {}: {e}", path.display());
            AudioSettings::default()
        }),
        Err(_) => AudioSettings::default(),
    }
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
#[derive(Clone, Debug, Serialize)]
pub struct AudioInfo {
    pub device: DeviceInfo,
    pub sample_rate: u32,
    /// Frames per callback, when the device took the size asked for.
    pub frames: Option<u32>,
    pub channels: u16,
    pub cpu: Option<u16>,
}

/// An open output stream; dropping it stops the sound.
pub struct Output {
    _stream: cpal::Stream,
    pub info: AudioInfo,
}

/// Find the output device (`wanted`, or the default) and settle its
/// format: 32-bit float at the device's own rate, `frames` per callback if
/// the device allows it.
pub fn prepare(wanted: Option<&str>, frames: u32) -> Result<Prepared, String> {
    let host = cpal::default_host();
    let device = match wanted {
        None => host
            .default_output_device()
            .ok_or("no audio output device")?,
        Some(wanted) => host
            .output_devices()
            .map_err(|e| format!("cannot list audio devices: {e}"))?
            .find(|d| names_device(&device_info(d), wanted))
            .ok_or_else(|| format!("no audio output device {wanted}"))?,
    };
    let info = device_info(&device);
    let device_name = info.name.clone();
    let (tx, rx) = mpsc::channel();
    let probe = device.clone();
    std::thread::spawn(move || {
        let _ = tx.send(probe.default_output_config());
    });
    let supported = match rx.recv_timeout(PROBE_TIMEOUT) {
        Ok(Ok(supported)) => supported,
        Ok(Err(e)) => return Err(format!("{device_name}: {e}")),
        Err(_) => {
            return Err(format!(
                "{device_name} did not answer within {} s; is the audio server running?",
                PROBE_TIMEOUT.as_secs()
            ));
        }
    };
    if supported.sample_format() != SampleFormat::F32 {
        log::info!(
            "audio: {device_name} prefers {:?}; asking for 32-bit float",
            supported.sample_format()
        );
    }
    let buffer_size = match supported.buffer_size() {
        SupportedBufferSize::Range { min, max } if !(*min..=*max).contains(&frames) => {
            log::warn!("audio: {device_name} takes {min}..={max} frames, not {frames}");
            BufferSize::Default
        }
        _ => BufferSize::Fixed(frames),
    };
    Ok(Prepared {
        device,
        config: StreamConfig {
            channels: supported.channels().max(1),
            sample_rate: supported.sample_rate(),
            buffer_size,
        },
        info,
    })
}

/// Start playing `engine` on the prepared device.  On failure the engine
/// comes back if the callback never took it, so the caller can fall back
/// to the clock.
pub fn start(
    prepared: Prepared,
    engine: Engine,
    cpu: Option<u16>,
) -> Result<Output, (String, Option<Box<Engine>>)> {
    let Prepared {
        device,
        config,
        info: device_info,
    } = prepared;
    let name = device_info.name.clone();
    // The callback takes the engine on its first call (the only lock it
    // ever takes); until then it stays here to be taken back.
    let handoff = Arc::new(Mutex::new(Some(engine)));
    let take_back = || handoff.lock().ok().and_then(|mut e| e.take()).map(Box::new);
    let cell = handoff.clone();
    let mut engine: Option<Engine> = None;
    let channels = usize::from(config.channels);
    let frames = match config.buffer_size {
        BufferSize::Fixed(frames) => Some(frames),
        BufferSize::Default => None,
    };
    let sample_rate = config.sample_rate;
    let stats = handoff
        .lock()
        .ok()
        .and_then(|e| e.as_ref().map(Engine::stats));
    let built = device.build_output_stream(
        config,
        move |out: &mut [f32], info: &cpal::OutputCallbackInfo| {
            if engine.is_none() {
                engine = cell.lock().ok().and_then(|mut e| e.take());
                let realtime = settle_thread(cpu, out.len() / channels, sample_rate);
                if let Some(engine) = &engine {
                    engine.report_realtime(realtime);
                }
            }
            let Some(engine) = engine.as_mut() else {
                out.fill(0.0);
                return;
            };
            let at = info.timestamp();
            let latency = at.playback.saturating_duration_since(at.callback);
            engine.process(out, channels, latency);
        },
        move |e| {
            log::error!("audio: {e}");
            if let Some(stats) = &stats {
                stats.device_error();
            }
        },
        Some(PROBE_TIMEOUT),
    );
    let stream = match built {
        Ok(stream) => stream,
        Err(e) => return Err((format!("cannot open {name}: {e}"), take_back())),
    };
    if let Err(e) = stream.play() {
        drop(stream);
        return Err((format!("cannot start {name}: {e}"), take_back()));
    }
    let info = AudioInfo {
        device: device_info,
        sample_rate,
        frames,
        channels: channels as u16,
        cpu,
    };
    log::info!(
        "audio: {} ({}) at {} Hz, {} frames per callback{}",
        info.device.name,
        info.device.id,
        info.sample_rate,
        frames.map_or_else(|| "default".into(), |f| f.to_string()),
        cpu.map_or_else(String::new, |c| format!(", core {c}"))
    );
    Ok(Output {
        _stream: stream,
        info,
    })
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

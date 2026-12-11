//! The sound card: the output stream the engine renders into, and the
//! audio settings.
//!
//! The engine runs at the device's own sample rate.  Its callback thread is
//! pinned to one core, which the helpers' audio threads share (see
//! docs/p0-probe-results.md), and asks for real-time priority on its first
//! call.  With parallel chains (opt-in) each strip's helpers run on a core
//! of their own, which only pays while cores are kept out of deep sleep.

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, SampleFormat, StreamConfig, SupportedBufferSize};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use rustix::thread::{CpuSet, sched_getaffinity, sched_setaffinity};
use serde::{Deserialize, Serialize};

use super::Engine;

/// Frames per callback asked of a sound card opened directly unless set
/// otherwise.
pub const DEFAULT_FRAMES: u32 = 128;
/// Frames per callback through a sound server's bridge unless set
/// otherwise: its callbacks come no closer than about 5 ms whatever is asked
/// (docs/p0-probe-results.md), and a smaller buffer only underruns more.
pub const BRIDGE_FRAMES: u32 = 256;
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
    /// The core for the engine and its helpers; `None` = chosen at start.
    pub audio_cpu: Option<u16>,
    /// Run the strips' plugin chains side by side on several cores, kept
    /// awake while the app runs.
    pub parallel_chains: bool,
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
pub fn parallel_chains(wanted: bool, audio: Option<u16>) -> (Chains, Option<File>) {
    if !wanted {
        return (Chains::default(), None);
    }
    let (awake, file) = match keep_cores_awake() {
        Ok(file) => (Ok(()), Some(file)),
        Err(why) => (Err(why), None),
    };
    let chains = chains_for(wanted, awake, chain_cores(audio));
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
        Ok(()) if cores.len() < 2 => refused("this machine offers one core for them".into()),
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
    pub chains: Chains,
}

/// An open output stream; dropping it stops the sound.
pub struct Output {
    _stream: cpal::Stream,
    pub info: AudioInfo,
    /// Keeps the cores awake for parallel chains while it is open.
    pub awake: Option<File>,
}

/// Find the output device (`wanted`, or the default) and settle its
/// format: 32-bit float at the device's own rate, `frames` per callback (or
/// what suits the device, [`default_frames`]) if the device allows it.
pub fn prepare(wanted: Option<&str>, frames: Option<u32>) -> Result<Prepared, String> {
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
    let frames = frames.unwrap_or_else(|| default_frames(&info));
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
    let errors = error_log();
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
            if let Some(stats) = &stats {
                stats.device_error();
            }
            match &errors {
                Some(errors) => {
                    let _ = errors.send(e.to_string());
                }
                None => log::error!("audio: {e}"),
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
        chains: Chains::default(),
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
        awake: None,
    })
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

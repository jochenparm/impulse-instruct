//! Measures the buffering of cpal's ALSA host on this machine: the default output device
//! (the `pulse` ALSA plugin into pipewire-pulse) versus sound card PCH device 0 opened directly.
//!
//! Every stream plays digital silence: the callback writes zero bytes and nothing else.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Device, Error, ErrorKind, SampleFormat, StreamConfig};
use km_probe_io::percentile;

const RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
const SIZES: [u32; 5] = [64, 128, 256, 512, 1024];
const RUN: Duration = Duration::from_secs(4);
/// PCM names of card PCH device 0, most direct first.
const DIRECT: [&str; 3] = [
    "hw:CARD=PCH,DEV=0",
    "front:CARD=PCH",
    "plughw:CARD=PCH,DEV=0",
];
/// Only formats in which all-zero bytes are silence.
const FORMATS: [SampleFormat; 3] = [SampleFormat::F32, SampleFormat::I32, SampleFormat::I16];
/// Room for every callback of a run (750 per second at 64 frames), so the callback never allocates.
const LOG_CAPACITY: usize = 16_384;

struct Callback {
    at: Instant,
    frames: usize,
    latency: Duration,
}

struct Run {
    format: SampleFormat,
    callbacks: Vec<Callback>,
    errors: Vec<String>,
}

fn main() -> Result<(), Error> {
    let host = cpal::host_from_id(cpal::HostId::Alsa)?;
    let outputs: Vec<Device> = host.output_devices()?.collect();
    println!("cpal ALSA output devices:");
    for device in &outputs {
        println!("  {:<30} {device}", pcm_name(device));
    }

    let default = host.default_output_device();
    let direct = DIRECT.iter().find_map(|want| {
        outputs
            .iter()
            .find(|device| pcm_name(device).starts_with(want))
    });
    match direct {
        Some(device) => println!("\ndirect target: {}", pcm_name(device)),
        None => println!("\ndirect target: cpal offers none of {DIRECT:?}"),
    }

    println!(
        "\n{RATE} Hz, {CHANNELS} channels, {} s of silence per row; times in ms",
        RUN.as_secs()
    );
    println!(
        "{:<18} {:>5} {:>4} | {:>14} | {:>21} | {:>13} | {:>5} {:>4}",
        "target",
        "req",
        "fmt",
        "frames/callback",
        "callback interval",
        "out latency",
        "calls",
        "errs"
    );
    println!(
        "{:<18} {:>5} {:>4} | {:>15} | {:>6} {:>6} {:>7} | {:>6} {:>6} |",
        "", "", "", "min/common/max", "p50", "p99", "max", "p50", "max"
    );
    // Direct first: probing the default path makes PipeWire open the card and keep it a while.
    for device in direct.into_iter().chain(default.as_ref()) {
        for frames in SIZES {
            print_row(&pcm_name(device), frames, probe(device, frames));
        }
    }
    Ok(())
}

/// The ALSA PCM name; cpal's `Display` shows the card description instead.
fn pcm_name(device: &Device) -> String {
    device
        .id()
        .map_or_else(|e| e.to_string(), |id| id.id().to_owned())
}

/// Plays silence for `RUN` with the requested callback size and records every callback.
fn probe(device: &Device, frames: u32) -> Result<Run, Error> {
    let format = pick_format(device)?;
    let config = StreamConfig {
        channels: CHANNELS,
        sample_rate: RATE,
        buffer_size: BufferSize::Fixed(frames),
    };
    // Only the audio thread takes these locks while the stream lives, so it never waits.
    let callbacks = Arc::new(Mutex::new(Vec::with_capacity(LOG_CAPACITY)));
    let errors = Arc::new(Mutex::new(Vec::new()));
    let (log, error_log) = (callbacks.clone(), errors.clone());
    let stream = device.build_output_stream_raw(
        config,
        format,
        move |data, info| {
            data.bytes_mut().fill(0);
            let stamp = info.timestamp();
            let mut log = log.lock().unwrap();
            if log.len() < LOG_CAPACITY {
                log.push(Callback {
                    at: Instant::now(),
                    frames: data.len() / CHANNELS as usize,
                    latency: stamp.playback.saturating_duration_since(stamp.callback),
                });
            }
        },
        move |e| error_log.lock().unwrap().push(e.to_string()),
        None,
    )?;
    stream.play()?;
    sleep(RUN);
    drop(stream); // stops and joins the audio thread
    Ok(Run {
        format,
        callbacks: std::mem::take(&mut callbacks.lock().unwrap()),
        errors: std::mem::take(&mut errors.lock().unwrap()),
    })
}

/// The first of `FORMATS` the device offers for stereo at `RATE`.
fn pick_format(device: &Device) -> Result<SampleFormat, Error> {
    let offered: Vec<SampleFormat> = device
        .supported_output_configs()?
        .filter(|c| c.channels() == CHANNELS && c.contains_rate(RATE))
        .map(|c| c.sample_format())
        .collect();
    FORMATS
        .into_iter()
        .find(|format| offered.contains(format))
        .ok_or_else(|| {
            Error::with_message(
                ErrorKind::UnsupportedConfig,
                format!("no f32, i32 or i16 format for {CHANNELS} channels at {RATE} Hz"),
            )
        })
}

fn print_row(target: &str, requested: u32, run: Result<Run, Error>) {
    let run = match run {
        Ok(run) => run,
        Err(e) => {
            println!(
                "{target:<18} {requested:>5} not opened: {:?}: {e}",
                e.kind()
            );
            return;
        }
    };
    let calls = &run.callbacks;
    let mut sizes = BTreeMap::new();
    for call in calls {
        *sizes.entry(call.frames).or_insert(0usize) += 1;
    }
    let common = sizes.iter().max_by_key(|&(_, n)| *n).map_or(0, |(f, _)| *f);
    let (min, max) = (
        sizes.keys().next().copied().unwrap_or(0),
        sizes.keys().next_back().copied().unwrap_or(0),
    );
    let ms = |d: Duration| d.as_secs_f64() * 1e3;
    let mut interval: Vec<f64> = calls.windows(2).map(|w| ms(w[1].at - w[0].at)).collect();
    let mut latency: Vec<f64> = calls.iter().map(|c| ms(c.latency)).collect();
    interval.sort_by(f64::total_cmp);
    latency.sort_by(f64::total_cmp);
    println!(
        "{target:<18} {requested:>5} {:>4} | {:>15} | {:>6.2} {:>6.2} {:>7.2} | {:>6.2} {:>6.2} | {:>5} {:>4}{}",
        run.format,
        format!("{min}/{common}/{max}"),
        percentile(&interval, 50.0),
        percentile(&interval, 99.0),
        percentile(&interval, 100.0),
        percentile(&latency, 50.0),
        percentile(&latency, 100.0),
        calls.len(),
        run.errors.len(),
        run.errors
            .first()
            .map_or(String::new(), |e| format!("  first error: {e}")),
    );
}

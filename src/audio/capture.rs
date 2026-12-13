//! The microphone stays open only while the caller owns a Capture.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Data, FromSample, Sample, SampleFormat, SizedSample};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::engine::device::{device_info, names_device};

pub const MAX_SECONDS: u32 = 60;

#[derive(Debug)]
pub struct Recording {
    pub sample_rate: u32,
    pub samples: Vec<f32>,
}

#[derive(Clone)]
pub(crate) struct Meter(Arc<[AtomicU32]>);

impl Meter {
    pub(crate) fn new(rate: u32) -> Self {
        Self(
            (0..rate.div_ceil(20).max(1))
                .map(|_| AtomicU32::new(0))
                .collect(),
        )
    }

    pub(crate) fn peak(&self) -> f32 {
        self.0
            .iter()
            .map(|v| f32::from_bits(v.load(Ordering::Relaxed)))
            .fold(0.0, f32::max)
    }
}

pub(crate) struct Input {
    channels: usize,
    samples: Producer<f32>,
    meter: Meter,
    next: usize,
}

impl Input {
    pub(crate) fn new(channels: usize, capacity: usize, meter: Meter) -> (Self, Consumer<f32>) {
        let (samples, reader) = RingBuffer::new(capacity);
        (
            Self {
                channels,
                samples,
                meter,
                next: 0,
            },
            reader,
        )
    }

    pub(crate) fn write<T: Sample>(&mut self, data: &[T])
    where
        f32: FromSample<T>,
    {
        for frame in data.chunks_exact(self.channels) {
            let mono =
                frame.iter().map(|&v| f32::from_sample(v)).sum::<f32>() / self.channels as f32;
            let mono = if mono.is_finite() { mono } else { 0.0 };
            // A full take keeps its first 60 seconds. The meter stays live until release.
            let _ = self.samples.push(mono);
            self.meter.0[self.next].store(mono.abs().to_bits(), Ordering::Relaxed);
            self.next += 1;
            if self.next == self.meter.0.len() {
                self.next = 0;
            }
        }
    }
}

fn input_block<T: SizedSample>(input: &mut Input, data: &Data)
where
    f32: FromSample<T>,
{
    input.write(data.as_slice::<T>().expect("CPAL stream format"));
}

pub struct Capture {
    stream: cpal::Stream,
    rate: u32,
    reader: Consumer<f32>,
    meter: Meter,
    fault: Arc<AtomicBool>,
}

/// Open the default input, or one of the IDs or names returned by input_devices.
pub fn start(device: Option<&str>) -> Result<Capture, String> {
    let host = cpal::default_host();
    let device = match device {
        Some(wanted) => host
            .input_devices()
            .map_err(|e| e.to_string())?
            .find(|d| names_device(&device_info(d), wanted))
            .ok_or_else(|| format!("no audio input device {wanted}"))?,
        None => host
            .default_input_device()
            .ok_or("no default audio input device")?,
    };
    let config = device
        .default_input_config()
        .map_err(|e| format!("cannot configure microphone: {e}"))?;
    let format = config.sample_format();
    let decode: fn(&mut Input, &Data) = match format {
        SampleFormat::I8 => input_block::<i8>,
        SampleFormat::I16 => input_block::<i16>,
        SampleFormat::I24 => input_block::<cpal::I24>,
        SampleFormat::I32 => input_block::<i32>,
        SampleFormat::I64 => input_block::<i64>,
        SampleFormat::U8 => input_block::<u8>,
        SampleFormat::U16 => input_block::<u16>,
        SampleFormat::U24 => input_block::<cpal::U24>,
        SampleFormat::U32 => input_block::<u32>,
        SampleFormat::U64 => input_block::<u64>,
        SampleFormat::F32 => input_block::<f32>,
        SampleFormat::F64 => input_block::<f64>,
        _ => return Err(format!("unsupported microphone sample format {format}")),
    };
    let rate = config.sample_rate();
    let channels = usize::from(config.channels());
    if rate == 0 || channels == 0 {
        return Err("microphone reports an empty input format".into());
    }
    let frames = rate
        .checked_mul(MAX_SECONDS)
        .filter(|n| *n <= (u32::MAX - 36) / 2)
        .ok_or("microphone sample rate exceeds the WAV size limit")?;
    let meter = Meter::new(rate);
    let (mut input, reader) = Input::new(channels, frames as usize, meter.clone());
    let fault = Arc::new(AtomicBool::new(false));
    let on_error = fault.clone();
    let on_data = fault.clone();
    let stream = device
        .build_input_stream_raw(
            config.config(),
            format,
            move |block, _| {
                decode(&mut input, block);
                on_data.store(false, Ordering::Relaxed);
            },
            move |_| on_error.store(true, Ordering::Relaxed),
            None,
        )
        .map_err(|e| format!("cannot open microphone: {e}"))?;
    stream
        .play()
        .map_err(|e| format!("cannot start microphone: {e}"))?;
    Ok(Capture {
        stream,
        rate,
        reader,
        meter,
        fault,
    })
}

impl Capture {
    #[cfg(test)]
    pub(crate) fn recorded(&self) -> std::time::Duration {
        std::time::Duration::from_secs_f64(self.reader.slots() as f64 / f64::from(self.rate))
    }

    /// Peak amplitude in the last 50 ms of input.
    pub fn level(&self) -> f32 {
        if self.fault.load(Ordering::Relaxed) {
            0.0
        } else {
            self.meter.peak()
        }
    }

    /// Close the input before collecting the mono samples recorded at its native rate.
    pub fn stop(mut self) -> Recording {
        drop(self.stream);
        if self.fault.load(Ordering::Relaxed) {
            log::warn!("microphone reported a stream error during capture");
        }
        let count = self.reader.slots();
        let samples = self
            .reader
            .read_chunk(count)
            .expect("one reader on a closed stream")
            .into_iter()
            .collect();
        Recording {
            sample_rate: self.rate,
            samples,
        }
    }
}

/// Encode a captured take as mono, signed 16-bit PCM in a RIFF/WAVE file.
pub fn wav(recording: &Recording) -> Vec<u8> {
    let bytes = u32::try_from(recording.samples.len() * 2).expect("capture fits in a WAV file");
    let mut out = Vec::with_capacity(bytes as usize + 44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(bytes + 36).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&recording.sample_rate.to_le_bytes());
    out.extend_from_slice(&(recording.sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&bytes.to_le_bytes());
    for sample in &recording.samples {
        out.extend_from_slice(&((sample.clamp(-1.0, 1.0) * 32768.0).round() as i16).to_le_bytes());
    }
    out
}

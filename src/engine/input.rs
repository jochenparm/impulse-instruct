//! Open each chosen device once off the audio thread. Its callback fans out
//! the selected channels. Only the live output consumes monitor samples.
pub(crate) mod capture;
use super::{MixPlan, device, mix::Input};
use crate::{
    conductor::{Handle, View},
    model::{AudioInput, Track, TrackId},
};
use cpal::{
    Data, FromSample, Sample, SampleFormat, SizedSample,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use rtrb::{Consumer, Producer, RingBuffer};
use std::collections::BTreeMap;
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use std::time::Duration;

#[derive(Default)]
pub struct Inputs {
    running: AtomicBool,
    refresh: AtomicBool,
    devices: RwLock<Arc<Vec<device::DeviceInfo>>>,
    active: RwLock<BTreeMap<TrackId, Status>>,
}

impl Inputs {
    pub fn running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    pub fn refresh(&self) {
        self.refresh.store(true, Ordering::Release);
    }

    pub fn devices(&self) -> Arc<Vec<device::DeviceInfo>> {
        self.devices.read().unwrap().clone()
    }

    pub(crate) fn recording(
        &self,
        track: &Track,
        source: &AudioInput,
    ) -> Result<Arc<capture::Tape>, String> {
        let status = self
            .status(track, source)
            .ok_or_else(|| format!("{}: wait for the audio input to open", track.name))?;
        if let Some(err) = status.error() {
            return Err(format!("{}: {err}", track.name));
        }
        status
            .tape
            .ok_or_else(|| format!("{}: audio input is not armed", track.name))
    }

    pub fn status(&self, track: &Track, source: &AudioInput) -> Option<Status> {
        self.active
            .read()
            .unwrap()
            .get(&track.id)
            .filter(|s| Arc::ptr_eq(&s.owner, &track.allocation) && s.source == *source)
            .cloned()
    }
}

#[derive(Clone)]
pub struct Status {
    owner: Arc<()>,
    source: AudioInput,
    meter: Arc<Meter>,
    pub(crate) tape: Option<Arc<capture::Tape>>,
    error: Option<String>,
}

impl Status {
    pub fn error(&self) -> Option<&str> {
        if self.meter.missing.load(Ordering::Relaxed) {
            return Some("Input channel unavailable at this sample rate");
        }
        self.error.as_deref().or_else(|| {
            self.meter
                .fault
                .load(Ordering::Relaxed)
                .then_some("Audio input interrupted")
        })
    }
    pub fn level(&self) -> f32 {
        f32::from_bits(self.meter.peak.load(Ordering::Relaxed))
    }
    pub fn latency(&self) -> Duration {
        Duration::from_micros(self.meter.latency.load(Ordering::Relaxed).into())
    }
}

#[derive(Default)]
struct Meter {
    peak: AtomicU32,
    latency: AtomicU32,
    period: AtomicU32,
    overrun: AtomicBool,
    missing: AtomicBool,
    fault: AtomicBool,
}

#[derive(Clone)]
struct Route {
    epoch: u64,
    track: TrackId,
    owner: Arc<()>,
    source: AudioInput,
    listen: bool,
    armed: bool,
}

impl PartialEq for Route {
    fn eq(&self, other: &Self) -> bool {
        self.epoch == other.epoch
            && self.track == other.track
            && Arc::ptr_eq(&self.owner, &other.owner)
            && self.source == other.source
            && self.listen == other.listen
            && self.armed == other.armed
    }
}

fn routes(view: &View) -> Vec<Route> {
    let perf = &view.session.perf;
    perf.arming
        .audio
        .iter()
        .filter_map(|(&id, source)| {
            let armed = perf.armed(id);
            let listen = source.monitored(armed);
            let track = view.session.project.track(id)?;
            (track.is_audio() && track.frozen.is_none() && (listen || armed)).then(|| Route {
                epoch: view.epoch(),
                track: id,
                owner: track.allocation.clone(),
                source: source.clone(),
                listen,
                armed,
            })
        })
        .collect()
}

struct Sink {
    channel: [usize; 2],
    meter: Arc<Meter>,
    samples: Option<Producer<[f32; 2]>>,
    capture: Option<capture::Writer>,
}

struct Feed {
    route: Route,
    meter: Arc<Meter>,
    samples: Consumer<[f32; 2]>,
}

pub(super) struct Player {
    active: Vec<Feed>,
    next: Consumer<Vec<Feed>>,
    retire: Producer<Vec<Feed>>,
}

fn fresh<'a>(
    samples: &'a mut Consumer<[f32; 2]>,
    meter: &Meter,
    frames: usize,
) -> Option<rtrb::chunks::ReadChunk<'a, [f32; 2]>> {
    // Bridge one period of skew between device clocks. A full ring has
    // missed input, so start over at the next callback instead of replaying it.
    let available = samples.slots();
    let keep = if meter.overrun.swap(false, Ordering::Acquire) {
        0
    } else {
        frames.saturating_add(meter.period.load(Ordering::Relaxed) as usize)
    };
    if available > keep {
        samples.read_chunk(available - keep).ok()?.commit_all();
    }
    let n = available.min(keep).min(frames);
    if n == 0 {
        return None;
    }
    samples.read_chunk(n).ok()
}

impl Player {
    pub fn mix(&mut self, plan: &mut MixPlan, epoch: u64, frames: usize) {
        if self.retire.slots() > 0
            && let Ok(next) = self.next.pop()
        {
            let _ = self.retire.push(std::mem::replace(&mut self.active, next));
        }
        for feed in &mut self.active {
            let route = &feed.route;
            if feed.samples.is_abandoned() {
                continue;
            }
            let Some(block) = fresh(&mut feed.samples, &feed.meter, frames) else {
                continue;
            };
            if epoch == plan.epoch
                && route.epoch == epoch
                && let Some(&index) = plan.audio.get(&route.track)
                && Arc::ptr_eq(&plan.strips[index].owner, &route.owner)
                && let Input::Audio(voice) = &mut plan.strips[index].input
            {
                let [left, right] = &mut voice.samples;
                let (front, back) = block.as_slices();
                for (i, [l, r]) in front.iter().chain(back).enumerate() {
                    left[i] += l;
                    right[i] += r;
                }
            }
            block.commit_all();
        }
    }
}

struct Callback {
    channels: usize,
    outputs: Vec<Sink>,
}

impl Callback {
    fn write<T: SizedSample>(&mut self, data: &Data, latency: Duration)
    where
        f32: FromSample<T>,
    {
        let data = data.as_slice::<T>().expect("configured input format");
        let now = std::time::Instant::now();
        let captured = now.checked_sub(latency).unwrap_or(now);
        for send in &mut self.outputs {
            let mut peak = 0f32;
            let mut missed = false;
            send.meter
                .period
                .store((data.len() / self.channels) as u32, Ordering::Relaxed);
            let samples = data.chunks_exact(self.channels).map(|frame| {
                let pair = send.channel.map(|i| {
                    let s = f32::from_sample(frame[i]);
                    if s.is_finite() { s } else { 0. }
                });
                peak = peak.max(pair[0].abs()).max(pair[1].abs());
                if let Some(tx) = &mut send.samples {
                    missed |= tx.push(pair).is_err();
                }
                pair
            });
            if let Some(writer) = &mut send.capture {
                writer.write(captured, samples);
            } else {
                samples.for_each(drop);
            }
            if missed {
                send.meter.overrun.store(true, Ordering::Release);
            }
            send.meter.peak.store(peak.to_bits(), Ordering::Relaxed);
            send.meter.latency.store(
                latency.as_micros().min(u128::from(u32::MAX)) as u32,
                Ordering::Relaxed,
            );
            send.meter.fault.store(false, Ordering::Relaxed);
        }
    }
}

type Write = fn(&mut Callback, &Data, Duration);
fn writer(format: SampleFormat) -> Option<Write> {
    Some(match format {
        SampleFormat::I8 => Callback::write::<i8>,
        SampleFormat::I16 => Callback::write::<i16>,
        SampleFormat::I24 => Callback::write::<cpal::I24>,
        SampleFormat::I32 => Callback::write::<i32>,
        SampleFormat::I64 => Callback::write::<i64>,
        SampleFormat::U8 => Callback::write::<u8>,
        SampleFormat::U16 => Callback::write::<u16>,
        SampleFormat::U24 => Callback::write::<cpal::U24>,
        SampleFormat::U32 => Callback::write::<u32>,
        SampleFormat::U64 => Callback::write::<u64>,
        SampleFormat::F32 => Callback::write::<f32>,
        SampleFormat::F64 => Callback::write::<f64>,
        _ => return None,
    })
}

fn open(id: &str, rate: u32, mut outputs: Vec<Sink>) -> Result<cpal::Stream, String> {
    let device = cpal::default_host()
        .input_devices()
        .map_err(|e| e.to_string())?
        .find(|dev| device::device_info(dev).id == id)
        .ok_or_else(|| format!("Input {id} is not available"))?;
    let required = outputs.iter().map(|o| o.channel[1] + 1).min().unwrap();
    let (range, write) = device
        .supported_input_configs()
        .map_err(|e| e.to_string())?
        .filter(|c| {
            (c.min_sample_rate()..=c.max_sample_rate()).contains(&rate)
                && usize::from(c.channels()) >= required
        })
        .filter_map(|c| writer(c.sample_format()).map(|write| (c, write)))
        .min_by_key(|(c, _)| {
            let unavailable = outputs
                .iter()
                .filter(|o| o.channel[1] >= usize::from(c.channels()))
                .count();
            (
                unavailable,
                c.channels(),
                c.sample_format() != SampleFormat::F32,
            )
        })
        .ok_or_else(|| format!("{id} needs {required} channels at {rate} Hz"))?;
    let mut config = range.with_sample_rate(rate).config();
    config.buffer_size = device::buffer_size(
        id,
        range.buffer_size(),
        device::default_frames(&device::device_info(&device)),
    );
    // A missing channel on one track must not take its neighbours offline.
    outputs.retain(|o| {
        let missing = o.channel[1] >= usize::from(config.channels);
        o.meter.missing.store(missing, Ordering::Relaxed);
        !missing
    });
    let meters: Vec<_> = outputs.iter().map(|o| o.meter.clone()).collect();
    let mut input = Callback {
        channels: usize::from(config.channels),
        outputs,
    };
    let stream = device
        .build_input_stream_raw(
            config,
            range.sample_format(),
            move |data, info| {
                let times = info.timestamp();
                write(
                    &mut input,
                    data,
                    times.callback.saturating_duration_since(times.capture),
                );
            },
            move |_| {
                for meter in &meters {
                    meter.fault.store(true, Ordering::Relaxed);
                }
            },
            Some(device::PROBE_TIMEOUT),
        )
        .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

fn connect(
    inputs: &Inputs,
    routes: &[Route],
    rate: u32,
    streams: &mut Vec<cpal::Stream>,
) -> Vec<Feed> {
    streams.clear();
    let mut status = BTreeMap::new();
    let mut devices: BTreeMap<&str, Vec<Sink>> = BTreeMap::new();
    let mut feeds = Vec::new();
    for route in routes {
        let source = &route.source;
        let meter = Arc::<Meter>::default();
        let left = usize::from(source.channel - 1);
        let samples = route.listen.then(|| {
            let (send, samples) = RingBuffer::new(rate as usize / 4);
            feeds.push(Feed {
                route: route.clone(),
                meter: meter.clone(),
                samples,
            });
            send
        });
        let (capture, tape) = route.armed.then(|| capture::channel(rate)).unzip();
        devices.entry(&source.device).or_default().push(Sink {
            capture,
            channel: [left, left + usize::from(source.stereo)],
            meter: meter.clone(),
            samples,
        });
        status.insert(
            route.track,
            Status {
                owner: route.owner.clone(),
                source: source.clone(),
                meter,
                tape,
                error: None,
            },
        );
    }
    for (id, outputs) in devices {
        match open(id, rate, outputs) {
            Ok(stream) => streams.push(stream),
            Err(error) => {
                for s in status.values_mut().filter(|s| s.source.device == id) {
                    s.error = Some(error.clone());
                }
            }
        }
    }
    *inputs.active.write().unwrap() = status;
    feeds
}

pub(super) fn start(handle: Handle, rate: u32) -> Player {
    let (mut send, next) = RingBuffer::new(1);
    let (retire, mut retired) = RingBuffer::new(1);
    std::thread::Builder::new()
        .name("audio inputs".into())
        .spawn(move || {
            let inputs = &handle.shared().inputs;
            let mut streams = Vec::new();
            let mut active = Vec::new();
            let mut prior = std::sync::Weak::new();
            let mut pending = None;
            inputs.running.store(true, Ordering::Release);
            while !send.is_abandoned() {
                while retired.pop().is_ok() {}
                let view = handle.view();
                let this = Arc::downgrade(&view);
                let refresh = inputs.refresh.swap(false, Ordering::Acquire);
                let retry = refresh
                    && inputs
                        .active
                        .read()
                        .unwrap()
                        .values()
                        .any(|s| s.error().is_some());
                if !this.ptr_eq(&prior) || retry {
                    let requested = routes(&view);
                    if requested != active || retry {
                        pending = Some(connect(inputs, &requested, rate, &mut streams));
                        active = requested;
                    }
                    prior = this;
                }
                if send.slots() > 0
                    && let Some(feeds) = pending.take()
                {
                    let _ = send.push(feeds);
                }
                for status in inputs.active.read().unwrap().values() {
                    if let Some(tape) = &status.tape {
                        tape.trim();
                    }
                }
                if refresh {
                    *inputs.devices.write().unwrap() = Arc::new(device::input_devices());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            inputs.running.store(false, Ordering::Release);
            inputs.active.write().unwrap().clear();
        })
        .expect("start audio inputs");
    Player {
        active: Vec::new(),
        next,
        retire,
    }
}

#[test]
fn the_monitor_discards_a_backlog_after_drift_or_an_output_pause() {
    let (mut send, mut receive) = RingBuffer::new(32);
    let meter = Meter::default();
    meter.period.store(4, Ordering::Relaxed);
    for i in 0..28 {
        send.push([i as f32; 2]).unwrap();
    }
    let block = fresh(&mut receive, &meter, 4).unwrap();
    assert_eq!(block.as_slices().0[0], [20.; 2]);
    block.commit_all();
    assert_eq!(receive.slots(), 4);
    for _ in 0..28 {
        send.push([0.; 2]).unwrap();
    }
    assert!(send.push([1.; 2]).is_err());
    meter.overrun.store(true, Ordering::Release);
    assert!(fresh(&mut receive, &meter, 4).is_none());
    send.push([0.75; 2]).unwrap();
    let block = fresh(&mut receive, &meter, 4).unwrap();
    assert_eq!(block.as_slices().0, &[[0.75; 2]]);
}

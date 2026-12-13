//! KM Test Delay: a CLAP effect for the delay compensation and insert
//! tests.  It delays its input by exactly [`LATENCY`] frames, reports that
//! latency, and scales its output by `gain` (id 1, 0..=2, default 1).
//! Each channel ducks by the absolute sidechain level before the delay.

use std::io::{Read as _, Write as _};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use clack_extensions::audio_ports::{
    AudioPortFlags, AudioPortInfo, AudioPortInfoWriter, AudioPortType, PluginAudioPorts,
    PluginAudioPortsImpl,
};
use clack_extensions::latency::{PluginLatency, PluginLatencyImpl};
use clack_extensions::params::{
    ParamDisplayWriter, ParamInfo, ParamInfoFlags, ParamInfoWriter, PluginAudioProcessorParams,
    PluginMainThreadParams, PluginParams,
};
use clack_extensions::state::{PluginState, PluginStateImpl};
use clack_plugin::events::spaces::CoreEventSpace;
use clack_plugin::plugin::features::{AUDIO_EFFECT, DELAY, STEREO};
use clack_plugin::prelude::*;
use clack_plugin::stream::{InputStream, OutputStream};
use clack_plugin::utils::Cookie;

/// Frames between a sample going in and coming out.
pub const LATENCY: usize = 100;
const GAIN_ID: u32 = 1;

pub struct Shared {
    gain: AtomicU64,
}

impl Shared {
    fn gain(&self) -> f64 {
        f64::from_bits(self.gain.load(Relaxed))
    }

    fn set_gain(&self, value: f64) {
        self.gain.store(value.clamp(0.0, 2.0).to_bits(), Relaxed);
    }

    fn apply(&self, event: &UnknownEvent) {
        if let Some(CoreEventSpace::ParamValue(e)) = event.as_core_event()
            && e.param_id().map(|id| id.get()) == Some(GAIN_ID)
        {
            self.set_gain(e.value());
        }
    }
}

impl PluginShared<'_> for Shared {}

pub struct Delay;

impl Plugin for Delay {
    type AudioProcessor<'a> = Processor<'a>;
    type Shared<'a> = Shared;
    type MainThread<'a> = MainThread<'a>;

    fn declare_extensions(builder: &mut PluginExtensions<Self>, _shared: Option<&Shared>) {
        builder
            .register::<PluginAudioPorts>()
            .register::<PluginLatency>()
            .register::<PluginParams>()
            .register::<PluginState>();
    }
}

/// KM Test Plain: the same effect without the state extension, like a
/// plugin that keeps nothing between sessions.
pub struct Plain;

impl Plugin for Plain {
    type AudioProcessor<'a> = Processor<'a>;
    type Shared<'a> = Shared;
    type MainThread<'a> = MainThread<'a>;

    fn declare_extensions(builder: &mut PluginExtensions<Self>, _shared: Option<&Shared>) {
        builder
            .register::<PluginAudioPorts>()
            .register::<PluginLatency>()
            .register::<PluginParams>();
    }
}

impl Plain {
    pub fn descriptor() -> PluginDescriptor {
        PluginDescriptor::new("kapellmeister.test.plain", "KM Test Plain")
            .with_vendor("Kapellmeister")
            .with_version(env!("CARGO_PKG_VERSION"))
            .with_features([AUDIO_EFFECT, STEREO])
    }
}

impl Delay {
    pub fn descriptor() -> PluginDescriptor {
        PluginDescriptor::new("kapellmeister.test.delay", "KM Test Delay")
            .with_vendor("Kapellmeister")
            .with_version(env!("CARGO_PKG_VERSION"))
            .with_features([AUDIO_EFFECT, DELAY, STEREO])
    }

    pub fn new_shared(_host: HostSharedHandle<'_>) -> Result<Shared, PluginError> {
        Ok(Shared {
            gain: AtomicU64::new(1f64.to_bits()),
        })
    }

    pub fn new_main_thread<'a>(
        _host: HostMainThreadHandle<'a>,
        shared: &'a Shared,
    ) -> Result<MainThread<'a>, PluginError> {
        Ok(MainThread { shared })
    }
}

pub struct MainThread<'a> {
    shared: &'a Shared,
}

impl<'a> PluginMainThread<'a, Shared> for MainThread<'a> {}

impl PluginAudioPortsImpl for MainThread<'_> {
    fn count(&self, is_input: bool) -> u32 {
        if is_input { 2 } else { 1 }
    }

    fn get(&self, index: u32, is_input: bool, writer: &mut AudioPortInfoWriter) {
        if index == 0 {
            writer.set(&AudioPortInfo {
                id: ClapId::new(0),
                name: if is_input { b"in" } else { b"out" },
                channel_count: 2,
                flags: AudioPortFlags::IS_MAIN,
                port_type: Some(AudioPortType::STEREO),
                in_place_pair: None,
            });
        } else if index == 1 && is_input {
            writer.set(&AudioPortInfo {
                id: ClapId::new(1),
                name: b"Sidechain",
                channel_count: 2,
                flags: AudioPortFlags::empty(),
                port_type: Some(AudioPortType::STEREO),
                in_place_pair: None,
            });
        }
    }
}

impl PluginLatencyImpl for MainThread<'_> {
    fn get(&self) -> u32 {
        LATENCY as u32
    }
}

impl PluginMainThreadParams for MainThread<'_> {
    fn count(&self) -> u32 {
        1
    }

    fn get_info(&self, param_index: u32, info: &mut ParamInfoWriter) {
        if param_index == 0 {
            info.set(&ParamInfo {
                id: ClapId::new(GAIN_ID),
                flags: ParamInfoFlags::IS_AUTOMATABLE,
                cookie: Cookie::empty(),
                name: b"gain",
                module: b"",
                min_value: 0.0,
                max_value: 2.0,
                default_value: 1.0,
            });
        }
    }

    fn get_value(&self, param_id: ClapId) -> Option<f64> {
        (param_id.get() == GAIN_ID).then(|| self.shared.gain())
    }

    fn value_to_text(
        &self,
        _param_id: ClapId,
        value: f64,
        writer: &mut ParamDisplayWriter,
    ) -> std::fmt::Result {
        use std::fmt::Write as _;
        write!(writer, "{value:.2}")
    }

    fn text_to_value(&self, _param_id: ClapId, text: &std::ffi::CStr) -> Option<f64> {
        text.to_str().ok()?.trim().parse().ok()
    }

    fn flush(&self, input: &InputEvents, _output: &mut OutputEvents) {
        for event in input {
            self.shared.apply(event);
        }
    }
}

impl PluginStateImpl for MainThread<'_> {
    fn save(&self, output: &mut OutputStream) -> Result<(), PluginError> {
        output.write_all(&self.shared.gain().to_le_bytes())?;
        Ok(())
    }

    fn load(&self, input: &mut InputStream) -> Result<(), PluginError> {
        let mut bytes = [0; 8];
        input.read_exact(&mut bytes)?;
        self.shared.set_gain(f64::from_le_bytes(bytes));
        Ok(())
    }
}

pub struct Processor<'a> {
    shared: &'a Shared,
    /// The last `LATENCY` frames of input per channel, oldest first.
    lines: [Vec<f32>; 2],
    at: usize,
}

impl<'a> PluginAudioProcessor<'a, Shared, MainThread<'a>> for Processor<'a> {
    fn activate(
        _host: HostAudioProcessorHandle<'a>,
        _main_thread: &MainThread<'a>,
        shared: &'a Shared,
        _audio_config: PluginAudioConfiguration,
    ) -> Result<Self, PluginError> {
        Ok(Processor {
            shared,
            lines: [vec![0.0; LATENCY], vec![0.0; LATENCY]],
            at: 0,
        })
    }

    fn process(
        &mut self,
        _process: Process,
        mut audio: Audio,
        events: Events,
    ) -> Result<ProcessStatus, PluginError> {
        let mut ports = audio.port_pairs();
        let mut port = ports
            .next()
            .ok_or(PluginError::Message("no audio port pair"))?;
        let key = ports.next();
        let side = key
            .as_ref()
            .and_then(|p| p.input())
            .ok_or(PluginError::Message("no key port"))?;
        let key = side
            .channels()?
            .into_f32()
            .ok_or(PluginError::Message("key is not 32-bit"))?;
        let frames = port.frames_count() as usize;
        let mut at = self.at;
        // Between two events nothing changes: each batch runs whole.
        for batch in events.input.batch() {
            for event in batch.events() {
                self.shared.apply(event);
            }
            let start = batch.first_sample().min(frames);
            let end = batch
                .next_batch_first_sample()
                .unwrap_or(frames)
                .clamp(start, frames);
            let gain = self.shared.gain() as f32;
            let mut channels = port
                .channels()?
                .into_f32()
                .ok_or(PluginError::Message("audio is not 32-bit"))?;
            for ((line, pair), side) in self
                .lines
                .iter_mut()
                .zip(channels.iter_mut())
                .zip(key.iter())
            {
                let mut pos = at;
                let mut frame = start;
                let mut step = |input: f32| {
                    let out = line[pos] * gain;
                    line[pos] = input * (1. - side[frame].abs().min(1.));
                    frame += 1;
                    pos = (pos + 1) % LATENCY;
                    out
                };
                match pair {
                    ChannelPair::InputOutput(input, output) => {
                        for (out, &sample) in output[start..end].iter_mut().zip(&input[start..end])
                        {
                            *out = step(sample);
                        }
                    }
                    ChannelPair::InPlace(buffer) => {
                        for sample in &mut buffer[start..end] {
                            *sample = step(*sample);
                        }
                    }
                    ChannelPair::OutputOnly(output) => {
                        for out in &mut output[start..end] {
                            *out = step(0.0);
                        }
                    }
                    ChannelPair::InputOnly(_) => {}
                }
            }
            at = (at + end - start) % LATENCY;
        }
        self.at = at;
        Ok(ProcessStatus::Continue)
    }
}

impl PluginAudioProcessorParams for Processor<'_> {
    fn flush(&mut self, input: &InputEvents, _output: &mut OutputEvents) {
        for event in input {
            self.shared.apply(event);
        }
    }
}

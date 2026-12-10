//! The audio-thread half: one `IAudioProcessor::process` call per block.
//!
//! Everything a block needs is allocated when the plugin is activated; the
//! event list and the parameter-change objects are fixed-size, so neither
//! we nor the plugin can make them allocate.

use std::cell::Cell;

use km_ipc::handover::Block;
use km_ipc::shm::{
    self, EV_CC, EV_NOTE_OFF, EV_NOTE_ON, EV_PARAM, EV_PITCH_BEND, MAX_EVENTS, TRANSPORT_PLAYING,
    Transport,
};
use rtrb::{Consumer, Producer};
use vst3::Steinberg::Vst::BusDirections_::{kInput, kOutput};
use vst3::Steinberg::Vst::ControllerNumbers_::{kCountCtrlNumber, kPitchBend};
use vst3::Steinberg::Vst::Event_::EventTypes_::{kNoteOffEvent, kNoteOnEvent};
use vst3::Steinberg::Vst::MediaTypes_::{kAudio, kEvent};
use vst3::Steinberg::Vst::ProcessContext_::StatesAndFlags_::{
    kBarPositionValid, kPlaying, kProjectTimeMusicValid, kTempoValid, kTimeSigValid,
};
use vst3::Steinberg::Vst::ProcessModes_::kRealtime;
use vst3::Steinberg::Vst::SpeakerArr::kStereo;
use vst3::Steinberg::Vst::SymbolicSampleSizes_::kSample32;
use vst3::Steinberg::Vst::{
    AudioBusBuffers, AudioBusBuffers__type0, BusInfo, Event, IAudioProcessor, IAudioProcessorTrait,
    IComponent, IComponentTrait, IEditController, IEventList, IEventListTrait, IMidiMapping,
    IMidiMappingTrait, IParamValueQueue, IParamValueQueueTrait, IParameterChanges,
    IParameterChangesTrait, NoteOffEvent, NoteOnEvent, ParamID, ProcessContext, ProcessData,
    SpeakerArrangement, kNoParamId,
};
use vst3::Steinberg::{TBool, kInvalidArgument, kResultFalse, kResultOk, tresult};
use vst3::{Class, ComPtr, ComWrapper};

use super::host::Change;
use super::params::PlainRange;
use super::raw;
use crate::backend::Processor;

pub const AUDIO: i32 = kAudio as i32;
pub const INPUT: i32 = kInput as i32;
const OUTPUT: i32 = kOutput as i32;
pub const REALTIME: i32 = kRealtime as i32;
pub const SAMPLE32: i32 = kSample32 as i32;

/// Parameter changes each ring between the threads can hold.
pub const RING: usize = 4096;
/// A block's events can touch at most this many parameters.
const QUEUES: usize = MAX_EVENTS;
/// Values one parameter keeps per block; later ones replace the last.
const POINTS: usize = 16;
/// MIDI controllers a plugin can map: 0..=127, aftertouch, pitch bend.
const CONTROLLERS: usize = kCountCtrlNumber as usize;

/// Parameter id per MIDI channel and controller, `kNoParamId` if unmapped.
pub type MidiMap = [[ParamID; CONTROLLERS]; 16];

/// `IEventList` with room for one block's events.
pub struct EventList {
    events: Box<[Cell<Event>]>,
    len: Cell<usize>,
}

impl EventList {
    fn new() -> ComWrapper<EventList> {
        // SAFETY: `Event` is plain C data (numbers, and a raw pointer in one
        // arm of its union) for which all-zero bytes are a valid value.
        let blank: Event = unsafe { std::mem::zeroed() };
        ComWrapper::new(EventList {
            events: (0..MAX_EVENTS).map(|_| Cell::new(blank)).collect(),
            len: Cell::new(0),
        })
    }

    /// `false` if the list is full.
    fn push(&self, event: Event) -> bool {
        let Some(slot) = self.events.get(self.len.get()) else {
            return false;
        };
        slot.set(event);
        self.len.set(self.len.get() + 1);
        true
    }
}

impl Class for EventList {
    type Interfaces = (IEventList,);
}

impl IEventListTrait for EventList {
    unsafe fn getEventCount(&self) -> i32 {
        self.len.get() as i32
    }

    unsafe fn getEvent(&self, index: i32, e: *mut Event) -> tresult {
        // SAFETY: the plugin's out-pointer, or null.
        let out = unsafe { e.as_mut() };
        let event = self.events[..self.len.get()].get(index as usize);
        let (Some(event), Some(out)) = (event, out) else {
            return kInvalidArgument;
        };
        *out = event.get();
        kResultOk
    }

    unsafe fn addEvent(&self, e: *mut Event) -> tresult {
        // SAFETY: the plugin passes an event to copy, or null.
        match unsafe { e.as_ref() } {
            Some(event) if self.push(*event) => kResultOk,
            _ => kResultFalse,
        }
    }
}

/// `IParamValueQueue`: the values of one parameter in one block.
pub struct ParamQueue {
    id: Cell<ParamID>,
    len: Cell<usize>,
    points: Box<[Cell<(i32, f64)>]>,
}

impl ParamQueue {
    /// Append a value; a full queue keeps the newest value in its last
    /// point.  Returns the point's index.
    fn add(&self, offset: i32, value: f64) -> usize {
        let index = self.len.get().min(POINTS - 1);
        self.points[index].set((offset, value));
        self.len.set(index + 1);
        index
    }
}

impl Class for ParamQueue {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for ParamQueue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id.get()
    }

    unsafe fn getPointCount(&self) -> i32 {
        self.len.get() as i32
    }

    unsafe fn getPoint(&self, index: i32, sample_offset: *mut i32, value: *mut f64) -> tresult {
        // SAFETY: the plugin's out-pointers, or nulls.
        let out = unsafe { (sample_offset.as_mut(), value.as_mut()) };
        let point = self.points[..self.len.get()].get(index as usize);
        let (Some(point), (Some(offset_out), Some(value_out))) = (point, out) else {
            return kInvalidArgument;
        };
        (*offset_out, *value_out) = point.get();
        kResultOk
    }

    unsafe fn addPoint(&self, sample_offset: i32, value: f64, index: *mut i32) -> tresult {
        let at = self.add(sample_offset, value);
        // SAFETY: an optional out-pointer of the plugin.
        if let Some(index) = unsafe { index.as_mut() } {
            *index = at as i32;
        }
        kResultOk
    }
}

/// `IParameterChanges`: a fixed pool of queues, the first `used` of which
/// belong to the current block.
pub struct ParamChanges {
    queues: Box<[ComWrapper<ParamQueue>]>,
    used: Cell<usize>,
}

impl ParamChanges {
    fn new() -> ComWrapper<ParamChanges> {
        let queue = || {
            ComWrapper::new(ParamQueue {
                id: Cell::new(kNoParamId),
                len: Cell::new(0),
                points: (0..POINTS).map(|_| Cell::new((0, 0.0))).collect(),
            })
        };
        ComWrapper::new(ParamChanges {
            queues: (0..QUEUES).map(|_| queue()).collect(),
            used: Cell::new(0),
        })
    }

    /// The queue of `id` and its index, taking a free one if `id` has none
    /// yet.  `None` if the pool is used up.
    fn queue(&self, id: ParamID) -> Option<(usize, &ComWrapper<ParamQueue>)> {
        let used = self.used.get();
        // Newest first: successive changes mostly hit the same parameter.
        if let Some(index) = self.queues[..used].iter().rposition(|q| q.id.get() == id) {
            return Some((index, &self.queues[index]));
        }
        let queue = self.queues.get(used)?;
        queue.id.set(id);
        queue.len.set(0);
        self.used.set(used + 1);
        Some((used, queue))
    }

    /// Record a value; dropped if the pool is used up.
    fn add(&self, id: ParamID, offset: i32, value: f64) {
        if let Some((_, queue)) = self.queue(id) {
            queue.add(offset, value);
        }
    }

    /// The last value of every parameter in this block.
    fn each_last(&self, mut f: impl FnMut(ParamID, f64)) {
        for queue in &self.queues[..self.used.get()] {
            if let Some(last) = queue.len.get().checked_sub(1) {
                f(queue.id.get(), queue.points[last].get().1);
            }
        }
    }
}

impl Class for ParamChanges {
    type Interfaces = (IParameterChanges,);
}

impl IParameterChangesTrait for ParamChanges {
    unsafe fn getParameterCount(&self) -> i32 {
        self.used.get() as i32
    }

    unsafe fn getParameterData(&self, index: i32) -> *mut IParamValueQueue {
        self.queues[..self.used.get()]
            .get(index as usize)
            .map_or(std::ptr::null_mut(), raw)
    }

    unsafe fn addParameterData(
        &self,
        id: *const ParamID,
        index: *mut i32,
    ) -> *mut IParamValueQueue {
        // SAFETY: the plugin passes the id by pointer, or null.
        let Some((at, queue)) = unsafe { id.as_ref() }.and_then(|&id| self.queue(id)) else {
            return std::ptr::null_mut();
        };
        // SAFETY: an optional out-pointer of the plugin.
        if let Some(index) = unsafe { index.as_mut() } {
            *index = at as i32;
        }
        raw(queue)
    }
}

/// The audio buses of a plugin as `setup_buses` left them.
pub struct Buses {
    pub inputs: usize,
    pub outputs: usize,
    /// Channels of the main input bus, 0 if it is not fed.
    pub in_channels: usize,
    /// Channels of the main output bus, 0 if there is none.
    pub out_channels: usize,
}

/// Ask for stereo main buses, switch the main buses on and every other
/// audio bus off, and report what the plugin settled on.  Called on the
/// main thread while the component is inactive.
pub fn setup_buses(
    component: &ComPtr<IComponent>,
    processor: &ComPtr<IAudioProcessor>,
    effect: bool,
) -> Buses {
    // SAFETY: both are live, inactive and used on this thread; every
    // pointer is to a local that outlives its call, and `BusInfo` is plain
    // data for which all-zero bytes are valid.
    unsafe {
        let inputs = component.getBusCount(AUDIO, INPUT).max(0);
        let outputs = component.getBusCount(AUDIO, OUTPUT).max(0);
        // One arrangement per bus: stereo for a main bus we use, every
        // other bus as it is.
        let wanted = |dir: i32, count: i32, main: bool| -> Vec<SpeakerArrangement> {
            (0..count)
                .map(|index| {
                    let mut arrangement = kStereo;
                    if index > 0 || !main {
                        processor.getBusArrangement(dir, index, &mut arrangement);
                    }
                    arrangement
                })
                .collect()
        };
        let mut ins = wanted(INPUT, inputs, effect);
        let mut outs = wanted(OUTPUT, outputs, true);
        // A refusal leaves the plugin's own arrangement, read back below.
        processor.setBusArrangements(ins.as_mut_ptr(), inputs, outs.as_mut_ptr(), outputs);
        for index in 0..inputs {
            component.activateBus(AUDIO, INPUT, index, TBool::from(index == 0 && effect));
        }
        for index in 0..outputs {
            component.activateBus(AUDIO, OUTPUT, index, TBool::from(index == 0));
        }
        // Notes arrive on the first event bus.
        if component.getBusCount(kEvent as i32, INPUT) > 0 {
            component.activateBus(kEvent as i32, INPUT, 0, 1);
        }
        let channels = |dir: i32, used: bool| {
            let mut info: BusInfo = std::mem::zeroed();
            if used && component.getBusInfo(AUDIO, dir, 0, &mut info) == kResultOk {
                info.channelCount.max(0) as usize
            } else {
                0
            }
        };
        Buses {
            inputs: inputs as usize,
            outputs: outputs as usize,
            in_channels: channels(INPUT, effect && inputs > 0),
            out_channels: channels(OUTPUT, outputs > 0),
        }
    }
}

/// The plugin's MIDI-controller-to-parameter mapping, if it offers one.
/// Looked up on the main thread; the audio thread only reads the table.
pub fn midi_map(controller: &ComPtr<IEditController>) -> Option<Box<MidiMap>> {
    let mapping = controller.cast::<IMidiMapping>()?;
    let mut map: Box<MidiMap> = Box::new([[kNoParamId; CONTROLLERS]; 16]);
    for (channel, row) in map.iter_mut().enumerate() {
        for (number, id) in row.iter_mut().enumerate() {
            let mut mapped = kNoParamId;
            // SAFETY: the controller is live and used on this thread;
            // `mapped` is a valid out-pointer.
            let result = unsafe {
                mapping.getMidiControllerAssignment(0, channel as i16, number as i16, &mut mapped)
            };
            if result == kResultOk {
                *id = mapped;
            }
        }
    }
    Some(map)
}

/// What `activate` hands to the audio thread.
pub struct Setup {
    pub processor: ComPtr<IAudioProcessor>,
    pub sample_rate: f64,
    pub max_frames: usize,
    pub buses: Buses,
    /// Sorted by id.
    pub plain: Vec<PlainRange>,
    pub midi: Option<Box<MidiMap>>,
    /// Edits from the plugin's window.
    pub from_main: Consumer<Change>,
    /// Automation and the processor's own reports, for the controller.
    pub to_main: Producer<Change>,
    /// Whether the controller is an object of its own, to be told of them.
    pub mirror: bool,
}

pub struct Vst3Processor {
    processor: ComPtr<IAudioProcessor>,
    events: ComWrapper<EventList>,
    /// Nothing reads it; some plugins write without asking.
    out_events: ComWrapper<EventList>,
    changes: ComWrapper<ParamChanges>,
    out_changes: ComWrapper<ParamChanges>,
    from_main: Consumer<Change>,
    to_main: Producer<Change>,
    mirror: bool,
    plain: Vec<PlainRange>,
    midi: Option<Box<MidiMap>>,
    context: ProcessContext,
    max_frames: usize,
    /// One entry per audio bus; only the main buses carry channels.
    inputs: Vec<AudioBusBuffers>,
    outputs: Vec<AudioBusBuffers>,
    /// Channel pointers of the main buses, rewritten every block.
    in_ptrs: Vec<*mut f32>,
    out_ptrs: Vec<*mut f32>,
    /// Our copy of the input, so the plugin never gets a pointer into
    /// memory we only borrowed for reading.
    in_bufs: Vec<Vec<f32>>,
    /// Output channels beyond the two the chain carries.
    out_extra: Vec<Vec<f32>>,
}

// SAFETY: the processor is built on the main thread, moved to the audio
// thread once and moved back only after that thread has ended, so one
// thread at a time uses what is in it:
// - `processor`: VST3 defines `IAudioProcessor::process` as the audio
//   thread's call while component and controller are used from the main
//   thread.  The main thread's own reference is only used for what the
//   interface allows meanwhile (`getLatencySamples`) or after the audio
//   thread has stopped (`setProcessing`, `setActive`).
// - the event lists and parameter-change objects are ours; the plugin sees
//   them as arguments of `process` and may not keep them, so their `Cell`s
//   are only touched on the thread that owns this struct.
// - the raw channel pointers are rewritten before every use.
unsafe impl Send for Vst3Processor {}

impl Vst3Processor {
    pub fn new(setup: Setup) -> Vst3Processor {
        let bus = |channels: usize| AudioBusBuffers {
            numChannels: channels as i32,
            silenceFlags: 0,
            __field0: AudioBusBuffers__type0 {
                channelBuffers32: std::ptr::null_mut(),
            },
        };
        // An unused bus has no channels and no buffers.
        let buses = |count: usize, main: usize| -> Vec<AudioBusBuffers> {
            (0..count)
                .map(|i| bus(if i == 0 { main } else { 0 }))
                .collect()
        };
        let Buses {
            inputs,
            outputs,
            in_channels,
            out_channels,
        } = setup.buses;
        // SAFETY: `ProcessContext` is plain C data for which all-zero bytes
        // are a valid value.
        let mut context: ProcessContext = unsafe { std::mem::zeroed() };
        context.sampleRate = setup.sample_rate;
        Vst3Processor {
            processor: setup.processor,
            events: EventList::new(),
            out_events: EventList::new(),
            changes: ParamChanges::new(),
            out_changes: ParamChanges::new(),
            from_main: setup.from_main,
            to_main: setup.to_main,
            mirror: setup.mirror,
            plain: setup.plain,
            midi: setup.midi,
            context,
            max_frames: setup.max_frames,
            inputs: buses(inputs, in_channels),
            outputs: buses(outputs, out_channels),
            in_ptrs: vec![std::ptr::null_mut(); in_channels],
            out_ptrs: vec![std::ptr::null_mut(); out_channels],
            in_bufs: vec![vec![0.0; setup.max_frames]; in_channels],
            out_extra: vec![vec![0.0; setup.max_frames]; out_channels.saturating_sub(2)],
        }
    }

    /// Run one silent block on the calling thread, before the audio thread
    /// gets the processor.  Plugins put costly setup off to their first
    /// block (Surge XT builds its wavetables there), and a real-time thread
    /// must not pay for that.
    pub fn prime(&mut self) {
        let transport = Transport {
            frames: self.max_frames as u32,
            ..Transport::default()
        };
        let silence = vec![0.0; self.max_frames];
        let (mut left, mut right) = (silence.clone(), silence.clone());
        let mut block = Block {
            transport: &transport,
            events: &[],
            input: [&silence, &silence],
            output: [&mut left, &mut right],
        };
        self.render(&mut block);
    }

    /// The plain value of parameter `id` as the normalized value VST3
    /// carries.
    fn normalized(&self, id: ParamID, plain: f64) -> f64 {
        match self.plain.binary_search_by_key(&id, |range| range.id) {
            Ok(index) => self.plain[index].normalized(plain),
            // Not in the table: the plain range is 0..1 already.
            Err(_) => plain.clamp(0.0, 1.0),
        }
    }

    /// A MIDI controller becomes a change of the parameter mapped to it.
    fn controller(&self, channel: u8, number: usize, offset: i32, value: f64) {
        let id = self
            .midi
            .as_ref()
            .and_then(|map| map.get(usize::from(channel))?.get(number).copied())
            .unwrap_or(kNoParamId);
        if id != kNoParamId {
            self.changes.add(id, offset, value.clamp(0.0, 1.0));
        }
    }

    fn fill_events(&mut self, events: &[shm::Event], frames: usize) {
        self.events.len.set(0);
        self.out_events.len.set(0);
        self.changes.used.set(0);
        self.out_changes.used.set(0);
        // Edits from the plugin's own window, which the host passes on.
        while let Ok((id, value)) = self.from_main.pop() {
            self.changes.add(id, 0, value);
        }
        let last = frames.saturating_sub(1) as u32;
        for event in events {
            let offset = event.offset.min(last) as i32;
            match event.kind {
                EV_NOTE_ON | EV_NOTE_OFF => {
                    self.events.push(note(event, offset));
                }
                EV_PARAM => {
                    let value = self.normalized(event.id, event.value);
                    self.changes.add(event.id, offset, value);
                }
                EV_CC => self.controller(event.chan, usize::from(event.key), offset, event.value),
                EV_PITCH_BEND => {
                    let value = (event.value + 1.0) / 2.0;
                    self.controller(event.chan, kPitchBend as usize, offset, value);
                }
                _ => {}
            }
        }
    }

    fn fill_context(&mut self, transport: &Transport) {
        let context = &mut self.context;
        context.state = kProjectTimeMusicValid | kBarPositionValid;
        if transport.flags & TRANSPORT_PLAYING != 0 {
            context.state |= kPlaying;
        }
        context.projectTimeSamples = transport.sample_pos;
        context.projectTimeMusic = transport.beat;
        context.barPositionMusic = transport.bar_beat;
        if transport.tempo > 0.0 {
            context.tempo = transport.tempo;
            context.state |= kTempoValid;
        }
        if transport.sig_num > 0 && transport.sig_den > 0 {
            context.timeSigNumerator = i32::from(transport.sig_num);
            context.timeSigDenominator = i32::from(transport.sig_den);
            context.state |= kTimeSigValid;
        }
    }

    /// Point the main buses at this block's audio.  `false` if the plugin
    /// has no audio output.
    fn fill_buffers(&mut self, block: &mut Block<'_>) -> bool {
        match self.in_bufs.as_mut_slice() {
            [] => {}
            [mono] => {
                let stereo = block.input[0].iter().zip(block.input[1]);
                for (sample, (left, right)) in mono.iter_mut().zip(stereo) {
                    *sample = (left + right) * 0.5;
                }
            }
            [left, right, ..] => {
                left[..block.input[0].len()].copy_from_slice(block.input[0]);
                right[..block.input[1].len()].copy_from_slice(block.input[1]);
            }
        }
        for (pointer, buffer) in self.in_ptrs.iter_mut().zip(&mut self.in_bufs) {
            *pointer = buffer.as_mut_ptr();
        }
        match self.out_ptrs.as_mut_slice() {
            [] => return false,
            [mono] => *mono = block.output[0].as_mut_ptr(),
            [left, right, extra @ ..] => {
                *left = block.output[0].as_mut_ptr();
                *right = block.output[1].as_mut_ptr();
                for (pointer, buffer) in extra.iter_mut().zip(&mut self.out_extra) {
                    *pointer = buffer.as_mut_ptr();
                }
            }
        }
        if let (Some(bus), false) = (self.inputs.first_mut(), self.in_ptrs.is_empty()) {
            bus.__field0.channelBuffers32 = self.in_ptrs.as_mut_ptr();
        }
        if let Some(bus) = self.outputs.first_mut() {
            bus.silenceFlags = 0;
            bus.__field0.channelBuffers32 = self.out_ptrs.as_mut_ptr();
        }
        true
    }

    /// `false` if the block has to be silence.
    fn render(&mut self, block: &mut Block<'_>) -> bool {
        let frames = block.output[0].len();
        // More than the plugin was set up for would overrun its buffers
        // (and ours).
        if frames > self.max_frames {
            return false;
        }
        self.fill_events(block.events, frames);
        self.fill_context(block.transport);
        if !self.fill_buffers(block) {
            return false;
        }
        let mut data = ProcessData {
            processMode: REALTIME,
            symbolicSampleSize: SAMPLE32,
            numSamples: frames as i32,
            numInputs: self.inputs.len() as i32,
            numOutputs: self.outputs.len() as i32,
            inputs: self.inputs.as_mut_ptr(),
            outputs: self.outputs.as_mut_ptr(),
            inputParameterChanges: raw(&self.changes),
            outputParameterChanges: raw(&self.out_changes),
            inputEvents: raw(&self.events),
            outputEvents: raw(&self.out_events),
            processContext: &mut self.context,
        };
        // SAFETY: the plugin is active and processing, and whoever holds
        // this struct is the one thread that calls `process` (the main
        // thread in `prime`, the audio thread after it).  Every pointer in
        // `data` is valid for the call: each used bus has as many channel
        // pointers as it has channels, each to at least `frames` samples
        // (the chain's block, or a buffer of `max_frames`), and the COM
        // objects live in `self`.
        let ok = unsafe { self.processor.process(&mut data) } == kResultOk;
        if ok && self.out_ptrs.len() == 1 {
            let [left, right] = &mut block.output;
            right.copy_from_slice(left);
        }
        // A controller of its own (so the editor, and `GetParams`) hears of
        // automation and the processor's reports through the main thread,
        // once the block is done: a plugin whose controller shares the
        // processor's values would otherwise take a value from the main
        // thread before its frame.  The same object knows them already.
        if self.mirror {
            for event in block.events.iter().filter(|e| e.kind == EV_PARAM) {
                let value = self.normalized(event.id, event.value);
                let _ = self.to_main.push((event.id, value));
            }
            let to_main = &mut self.to_main;
            self.out_changes.each_last(|id, value| {
                let _ = to_main.push((id, value));
            });
        }
        ok
    }
}

/// A note-on or note-off of the chain as a VST3 event.
fn note(event: &shm::Event, offset: i32) -> Event {
    // SAFETY: all-zero bytes are a valid `Event` (see `EventList::new`).
    let mut out: Event = unsafe { std::mem::zeroed() };
    out.sampleOffset = offset;
    let (channel, pitch, velocity) = (
        i16::from(event.chan),
        i16::from(event.key),
        event.value as f32,
    );
    if event.kind == EV_NOTE_ON {
        out.r#type = kNoteOnEvent as u16;
        out.__field0.noteOn = NoteOnEvent {
            channel,
            pitch,
            tuning: 0.0,
            velocity,
            length: 0,
            noteId: -1,
        };
    } else {
        out.r#type = kNoteOffEvent as u16;
        out.__field0.noteOff = NoteOffEvent {
            channel,
            pitch,
            velocity,
            noteId: -1,
            tuning: 0.0,
        };
    }
    out
}

impl Processor for Vst3Processor {
    fn process(&mut self, block: &mut Block<'_>) {
        if !self.render(block) {
            for channel in &mut block.output {
                channel.fill(0.0);
            }
        }
    }
}

#[cfg(test)]
#[path = "process_tests.rs"]
mod tests;

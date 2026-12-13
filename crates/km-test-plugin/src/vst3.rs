//! The VST3 test instrument in single-component and split-controller forms.
//! A bundle is a folder `KM Test Sine.vst3/Contents/x86_64-linux/` holding
//! this library as `KM Test Sine.so`.

use std::ffi::{CString, c_char, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::{ptr, slice};

use vst3::Steinberg::Vst::BusDirections_::{kInput, kOutput};
use vst3::Steinberg::Vst::Event_::EventTypes;
use vst3::Steinberg::Vst::Event_::EventTypes_::{kNoteOffEvent, kNoteOnEvent, kPolyPressureEvent};
use vst3::Steinberg::Vst::MediaTypes_::{kAudio, kEvent};
use vst3::Steinberg::Vst::SymbolicSampleSizes_::kSample32;
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComRef, ComWrapper, uid};

use crate::synth::{GAIN, PARAMS, PROGRAMS, Params, STATE_BYTES, Synth};

const NAME: &str = "KM Test Sine";
// The SDK's constants, under names a pattern can use.
const AUDIO: MediaTypes = kAudio;
const EVENT: MediaTypes = kEvent;
const INPUT: BusDirections = kInput;
const OUTPUT: BusDirections = kOutput;
const NOTE_ON: EventTypes = kNoteOnEvent;
const NOTE_OFF: EventTypes = kNoteOffEvent;
const POLY_PRESSURE: EventTypes = kPolyPressureEvent;
const CID: TUID = uid(0x4B4D5445, 0x53542053, 0x494E4520, 0x56535433);
const SPLIT_CID: TUID = uid(0x4B4D5445, 0x53542053, 0x494E4520, 0x53504C54);
const CONTROLLER_CID: TUID = uid(0x4B4D5445, 0x53542053, 0x494E4520, 0x4354524C);
const KEY_CID: TUID = uid(0x4B4D5445, 0x5354204B, 0x45592020, 0x56535433);
const OCTAVE_CID: TUID = uid(0x4B4D5445, 0x5354204F, 0x43544156, 0x56535433);

const COMBINED: u8 = 0;
const COMPONENT: u8 = 1;
const CONTROLLER: u8 = 2;
const OCTAVE: u8 = 3;
const KEY: u8 = 4;

/// Room for a full block of notes and a full block of parameter points.
const MAX_CHANGES: usize = 2 * 1024;
/// The program-change parameter, after the sound's parameters.
const PROGRAM: ParamID = PARAMS.len() as ParamID + 1;
/// The one program list, of the root unit.
const PROGRAM_LIST: ProgramListID = 1;

fn copy_cstring(src: &str, dst: &mut [c_char]) {
    let src = CString::new(src).unwrap_or_default();
    let bytes = src.as_bytes_with_nul();
    let n = bytes.len().min(dst.len());
    for (d, s) in dst[..n].iter_mut().zip(bytes) {
        *d = *s as c_char;
    }
    if let Some(last) = dst.last_mut() {
        *last = 0;
    }
}

fn copy_wstring(src: &str, dst: &mut [TChar]) {
    let mut n = 0;
    for (d, s) in dst.iter_mut().zip(src.encode_utf16()) {
        *d = s as TChar;
        n += 1;
    }
    if let Some(end) = dst.get_mut(n.min(dst.len().saturating_sub(1))) {
        *end = 0;
    }
}

/// Parameter `id` (the index + 1).
fn param(id: ParamID) -> Option<usize> {
    let index = id.wrapping_sub(1) as usize;
    (index < PARAMS.len()).then_some(index)
}

fn to_plain(index: usize, normalized: f64) -> f64 {
    let p = &PARAMS[index];
    let plain = p.min + normalized.clamp(0.0, 1.0) * (p.max - p.min);
    if p.stepped { plain.round() } else { plain }
}

fn to_normalized(index: usize, plain: f64) -> f64 {
    let p = &PARAMS[index];
    ((plain - p.min) / (p.max - p.min)).clamp(0.0, 1.0)
}

#[derive(Clone, Copy, Default)]
enum What {
    #[default]
    Nothing,
    /// A parameter index and its plain value.
    Param(usize, f64),
    /// The program-change parameter's normalized value.
    Program(f64),
    Pressure(u8, f64),
    Off(u8),
    On(u8, f64),
}

#[derive(Clone, Copy, Default)]
struct Change {
    offset: i32,
    sequence: usize,
    what: What,
}

impl Change {
    /// Apply programs and parameter points first. Keep equal-frame notes
    /// in input order so an effect can release a key it just played.
    fn order(&self) -> (i32, u8, usize) {
        let rank = match self.what {
            What::Nothing | What::Program(_) => 0,
            What::Param(..) => 1,
            What::Off(_) | What::On(..) | What::Pressure(..) => 2,
        };
        (self.offset, rank, self.sequence)
    }
}

struct Sine<const ROLE: u8> {
    params: Params,
    /// The program-change parameter's normalized value, as `f64` bits.
    program: AtomicU64,
    key_active: AtomicBool,
    sample_rate: AtomicU64,
    /// The audio thread's; the main thread replaces it only while the
    /// plugin is inactive.
    synth: Mutex<Synth>,
}

impl Class for Sine<COMBINED> {
    type Interfaces = (
        IComponent,
        IAudioProcessor,
        IEditController,
        IUnitInfo,
        IMidiMapping,
    );
}

impl Class for Sine<COMPONENT> {
    type Interfaces = (IComponent, IAudioProcessor);
}

impl Class for Sine<KEY> {
    type Interfaces = (IComponent, IAudioProcessor, IEditController);
}

impl Class for Sine<OCTAVE> {
    type Interfaces = (IComponent, IAudioProcessor, IEditController);
}

/// The test MIDI effect has no audio buffers or parameters.
unsafe fn transpose(data: &ProcessData) {
    // SAFETY: the host keeps both event lists alive throughout process.
    let (Some(input), Some(output)) = (unsafe { ComRef::from_raw(data.inputEvents) }, unsafe {
        ComRef::from_raw(data.outputEvents)
    }) else {
        return;
    };
    for index in 0..unsafe { input.getEventCount() } {
        // SAFETY: getEvent fills one event. Only access the union member
        // identified by its type, and pass the copied event back by value.
        unsafe {
            let mut e: Event = std::mem::zeroed();
            if input.getEvent(index, &mut e) != kResultOk {
                continue;
            }
            let key = match EventTypes::from(e.r#type) {
                NOTE_ON => &mut e.__field0.noteOn.pitch,
                NOTE_OFF => &mut e.__field0.noteOff.pitch,
                POLY_PRESSURE => &mut e.__field0.polyPressure.pitch,
                _ => continue,
            };
            if (0..=115).contains(key) {
                *key += 12;
                output.addEvent(&mut e);
            }
        }
    }
}

impl Class for Sine<CONTROLLER> {
    type Interfaces = (IEditController, IUnitInfo, IMidiMapping);
}

impl<const ROLE: u8> Sine<ROLE> {
    fn new() -> Self {
        Sine {
            params: Params::default(),
            program: AtomicU64::new(0),
            key_active: AtomicBool::new(false),
            sample_rate: AtomicU64::new(48_000f64.to_bits()),
            synth: Mutex::new(Synth::new(48_000.0)),
        }
    }

    /// Switch to the program the program-change parameter's `normalized`
    /// value selects.
    fn load_program(&self, normalized: f64) {
        let last = (PROGRAMS.len() - 1) as f64;
        let index = (normalized.clamp(0.0, 1.0) * last).round() as usize;
        self.params.program(index);
        self.program.store(normalized.to_bits(), Relaxed);
    }

    /// Notes and parameter points of the block, in the order they apply.
    unsafe fn changes(&self, data: &ProcessData, out: &mut [Change; MAX_CHANGES]) -> usize {
        let mut n = 0;
        // SAFETY (whole function): the host passes live event and change
        // lists for the length of `process`.
        if let Some(list) = unsafe { ComRef::from_raw(data.inputEvents) } {
            for index in 0..unsafe { list.getEventCount() } {
                let mut e: Event = unsafe { std::mem::zeroed() };
                if n == MAX_CHANGES || unsafe { list.getEvent(index, &mut e) } != kResultOk {
                    continue;
                }
                let what = match EventTypes::from(e.r#type) {
                    NOTE_ON => {
                        let on = unsafe { e.__field0.noteOn };
                        What::On(on.pitch as u8, f64::from(on.velocity))
                    }
                    NOTE_OFF => What::Off(unsafe { e.__field0.noteOff }.pitch as u8),
                    POLY_PRESSURE => {
                        let event = unsafe { e.__field0.polyPressure };
                        What::Pressure(event.pitch as u8, f64::from(event.pressure))
                    }
                    _ => continue,
                };
                out[n] = Change {
                    offset: e.sampleOffset,
                    sequence: n,
                    what,
                };
                n += 1;
            }
        }
        if let Some(changes) = unsafe { ComRef::from_raw(data.inputParameterChanges) } {
            for index in 0..unsafe { changes.getParameterCount() } {
                let Some(queue) = (unsafe { ComRef::from_raw(changes.getParameterData(index)) })
                else {
                    continue;
                };
                let id = unsafe { queue.getParameterId() };
                let what = |value: f64| match param(id) {
                    Some(param) => Some(What::Param(param, to_plain(param, value))),
                    None => (id == PROGRAM).then_some(What::Program(value)),
                };
                for point in 0..unsafe { queue.getPointCount() } {
                    let (mut offset, mut value) = (0, 0.0);
                    if n < MAX_CHANGES
                        && unsafe { queue.getPoint(point, &mut offset, &mut value) } == kResultOk
                        && let Some(what) = what(value)
                    {
                        out[n] = Change {
                            offset,
                            sequence: n,
                            what,
                        };
                        n += 1;
                    }
                }
            }
        }
        out[..n].sort_unstable_by_key(Change::order);
        n
    }
}

impl<const ROLE: u8> IPluginBaseTrait for Sine<ROLE> {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        kResultOk
    }

    unsafe fn terminate(&self) -> tresult {
        kResultOk
    }
}

impl<const ROLE: u8> IComponentTrait for Sine<ROLE> {
    unsafe fn getControllerClassId(&self, class_id: *mut TUID) -> tresult {
        if ROLE != COMPONENT {
            return kNotImplemented;
        }
        // SAFETY: the host supplies room for one class id.
        unsafe { *class_id = CONTROLLER_CID };
        kResultOk
    }

    unsafe fn setIoMode(&self, _mode: IoMode) -> tresult {
        kResultOk
    }

    unsafe fn getBusCount(&self, media: MediaType, dir: BusDirection) -> int32 {
        match (media as MediaTypes, dir as BusDirections) {
            (AUDIO, INPUT) if ROLE == KEY => 2,
            (AUDIO, OUTPUT) if ROLE != OCTAVE => 1,
            (EVENT, OUTPUT) if ROLE == OCTAVE => 1,
            (EVENT, INPUT) if ROLE != KEY => 1,
            _ => 0,
        }
    }

    unsafe fn getBusInfo(
        &self,
        media: MediaType,
        dir: BusDirection,
        index: int32,
        bus: *mut BusInfo,
    ) -> tresult {
        let (name, channels) = match (media as MediaTypes, dir as BusDirections, index) {
            (AUDIO, INPUT, 0) if ROLE == KEY => ("Main", 2),
            (AUDIO, INPUT, 1) if ROLE == KEY => ("Key", 1),
            (AUDIO, OUTPUT, 0) if ROLE != OCTAVE => ("Output", 2),
            (EVENT, OUTPUT, 0) if ROLE == OCTAVE => ("Output", 1),
            (EVENT, INPUT, 0) if ROLE != KEY => ("Notes", 1),
            _ => return kInvalidArgument,
        };
        // SAFETY: the host passes a valid out-pointer.
        let bus = unsafe { &mut *bus };
        bus.mediaType = media;
        bus.direction = dir;
        bus.channelCount = channels;
        copy_wstring(name, &mut bus.name);
        if index == 1 {
            bus.busType = BusTypes_::kAux as BusType;
            bus.flags = 0;
        } else {
            bus.busType = BusTypes_::kMain as BusType;
            bus.flags = BusInfo_::BusFlags_::kDefaultActive as uint32;
        }
        kResultOk
    }

    unsafe fn getRoutingInfo(&self, _in: *mut RoutingInfo, _out: *mut RoutingInfo) -> tresult {
        kNotImplemented
    }

    unsafe fn activateBus(
        &self,
        media: MediaType,
        dir: BusDirection,
        index: int32,
        state: TBool,
    ) -> tresult {
        if ROLE == KEY
            && media as MediaTypes == AUDIO
            && dir as BusDirections == INPUT
            && index == 1
        {
            self.key_active.store(state != 0, Relaxed);
        }
        kResultOk
    }

    unsafe fn setActive(&self, state: TBool) -> tresult {
        if state != 0
            && let Ok(mut synth) = self.synth.lock()
        {
            *synth = Synth::new(f64::from_bits(self.sample_rate.load(Relaxed)));
        }
        kResultOk
    }

    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        let mut bytes = [0; STATE_BYTES];
        // SAFETY: the host passes a live stream for the length of the call.
        if unsafe { read_all(state, &mut bytes) } && self.params.load(&bytes) {
            kResultOk
        } else {
            kResultFalse
        }
    }

    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        // SAFETY: as in `setState`.
        match unsafe { write_all(state, &self.params.save()) } {
            true => kResultOk,
            false => kResultFalse,
        }
    }
}

/// Read exactly `bytes.len()` bytes from `stream`.
unsafe fn read_all(stream: *mut IBStream, bytes: &mut [u8]) -> bool {
    // SAFETY: the caller passes a live stream or null.
    let Some(stream) = (unsafe { ComRef::from_raw(stream) }) else {
        return false;
    };
    let mut done = 0;
    while done < bytes.len() {
        let mut read = 0;
        let left = (bytes.len() - done) as int32;
        let buffer = bytes[done..].as_mut_ptr().cast();
        // SAFETY: `buffer` holds `left` writable bytes.
        if unsafe { stream.read(buffer, left, &mut read) } != kResultOk || read <= 0 {
            return false;
        }
        done += read as usize;
    }
    true
}

/// Write all of `bytes` to `stream`.
unsafe fn write_all(stream: *mut IBStream, bytes: &[u8]) -> bool {
    // SAFETY: the caller passes a live stream or null.
    let Some(stream) = (unsafe { ComRef::from_raw(stream) }) else {
        return false;
    };
    let mut done = 0;
    while done < bytes.len() {
        let mut written = 0;
        let left = (bytes.len() - done) as int32;
        let buffer = bytes[done..].as_ptr().cast_mut().cast();
        // SAFETY: `buffer` holds `left` readable bytes; streams only read it.
        if unsafe { stream.write(buffer, left, &mut written) } != kResultOk || written <= 0 {
            return false;
        }
        done += written as usize;
    }
    true
}

impl<const ROLE: u8> IAudioProcessorTrait for Sine<ROLE> {
    unsafe fn setBusArrangements(
        &self,
        _inputs: *mut SpeakerArrangement,
        num_ins: int32,
        outputs: *mut SpeakerArrangement,
        num_outs: int32,
    ) -> tresult {
        // SAFETY: the host passes `num_outs` arrangements.
        let stereo = num_outs == 1 && unsafe { *outputs } == SpeakerArr::kStereo;
        if (ROLE == KEY && num_ins == 2 && stereo)
            || (num_ins == 0 && (stereo || (ROLE == OCTAVE && num_outs == 0)))
        {
            kResultTrue
        } else {
            kResultFalse
        }
    }

    unsafe fn getBusArrangement(
        &self,
        dir: BusDirection,
        index: int32,
        arrangement: *mut SpeakerArrangement,
    ) -> tresult {
        if ROLE == KEY && dir as BusDirections == INPUT && matches!(index, 0 | 1) {
            // SAFETY: the host passes a valid out-pointer.
            unsafe {
                *arrangement = if index == 0 {
                    SpeakerArr::kStereo
                } else {
                    SpeakerArr::kMono
                };
            }
            return kResultOk;
        }
        if ROLE == OCTAVE || dir as BusDirections != OUTPUT || index != 0 {
            return kInvalidArgument;
        }
        // SAFETY: the host passes a valid out-pointer.
        unsafe { *arrangement = SpeakerArr::kStereo };
        kResultOk
    }

    unsafe fn canProcessSampleSize(&self, size: int32) -> tresult {
        if size as SymbolicSampleSizes == kSample32 {
            kResultOk
        } else {
            kNotImplemented
        }
    }

    unsafe fn getLatencySamples(&self) -> uint32 {
        0
    }

    unsafe fn setupProcessing(&self, setup: *mut ProcessSetup) -> tresult {
        // SAFETY: the host passes a valid setup.
        let rate = unsafe { (*setup).sampleRate };
        self.sample_rate.store(rate.to_bits(), Relaxed);
        kResultOk
    }

    unsafe fn setProcessing(&self, _state: TBool) -> tresult {
        kResultOk
    }

    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        // SAFETY: the host passes valid process data for the call.
        let data = unsafe { &*data };
        if ROLE == OCTAVE {
            // SAFETY: same lifetime as the host's data.
            unsafe { transpose(data) };
            return kResultOk;
        }
        let mut changes = [Change::default(); MAX_CHANGES];
        let n = unsafe { self.changes(data, &mut changes) };
        let frames = data.numSamples.max(0) as usize;
        let outputs = data.numOutputs > 0 && !data.outputs.is_null();
        // SAFETY: the host passes `numOutputs` buses, each with
        // `numChannels` buffers of `numSamples` samples.
        let channels: &[*mut Sample32] = if outputs && unsafe { (*data.outputs).numChannels } > 0 {
            let bus = unsafe { &*data.outputs };
            unsafe {
                slice::from_raw_parts(bus.__field0.channelBuffers32, bus.numChannels as usize)
            }
        } else {
            &[]
        };
        if ROLE == KEY {
            if frames == 0 || data.numInputs != 2 || channels.len() != 2 {
                return kResultOk;
            }
            // SAFETY: both input buses and the output are valid for this block.
            // A disabled key contributes zero, including on an in-place call.
            unsafe {
                let main = &*data.inputs;
                let key = &*data.inputs.add(1);
                if main.numChannels != 2 {
                    return kResultOk;
                }
                for i in 0..frames {
                    let k = if self.key_active.load(Relaxed) && key.numChannels == 1 {
                        *(*key.__field0.channelBuffers32).add(i)
                    } else {
                        0.
                    };
                    for (ch, out) in channels.iter().enumerate() {
                        *out.add(i) = *(*main.__field0.channelBuffers32.add(ch)).add(i)
                            * (1. - k.abs().min(1.));
                    }
                }
            }
            return kResultOk;
        }
        let Ok(mut synth) = self.synth.try_lock() else {
            return kResultOk;
        };
        let Some((&left, rest)) = channels.split_first() else {
            // No audio: parameters only (a flush).
            for change in &changes[..n] {
                match change.what {
                    What::Param(index, value) => self.params.set(index, value),
                    What::Program(value) => self.load_program(value),
                    _ => {}
                }
            }
            return kResultOk;
        };
        // SAFETY: see above; the output buffers do not overlap the events.
        let left = unsafe { slice::from_raw_parts_mut(left, frames) };
        let mut at = 0;
        for change in &changes[..n] {
            let offset = (change.offset.max(0) as usize).min(frames);
            if offset > at {
                synth.render(&self.params, &mut left[at..offset]);
                at = offset;
            }
            match change.what {
                What::Nothing => {}
                What::Param(index, value) => self.params.set(index, value),
                What::Program(value) => self.load_program(value),
                What::Pressure(key, value) => synth.pressure(key, value),
                What::Off(key) => synth.note_off(key),
                What::On(key, velocity) => synth.note_on(key, velocity),
            }
        }
        synth.render(&self.params, &mut left[at..]);
        for &channel in rest {
            if channel != left.as_mut_ptr() {
                // SAFETY: a distinct buffer of `frames` samples.
                unsafe { slice::from_raw_parts_mut(channel, frames) }.copy_from_slice(left);
            }
        }
        kResultOk
    }

    unsafe fn getTailSamples(&self) -> uint32 {
        0
    }
}

impl<const ROLE: u8> IMidiMappingTrait for Sine<ROLE> {
    unsafe fn getMidiControllerAssignment(
        &self,
        bus: int32,
        _channel: int16,
        number: CtrlNumber,
        id: *mut ParamID,
    ) -> tresult {
        let gain = [
            ControllerNumbers_::kAfterTouch as CtrlNumber,
            ControllerNumbers_::kCtrlVolume as CtrlNumber,
        ];
        if bus != 0 || !gain.contains(&number) {
            return kResultFalse;
        }
        // SAFETY: the host supplies a writable parameter ID.
        unsafe { *id = GAIN as ParamID + 1 };
        kResultOk
    }
}

impl<const ROLE: u8> IEditControllerTrait for Sine<ROLE> {
    unsafe fn setComponentState(&self, state: *mut IBStream) -> tresult {
        if ROLE == CONTROLLER {
            // The split controller mirrors the component on a state restore.
            // SAFETY: the host passes a live state stream for the call.
            unsafe { IComponentTrait::setState(self, state) }
        } else {
            kResultOk
        }
    }

    unsafe fn setState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getState(&self, _state: *mut IBStream) -> tresult {
        // No state of the controller's own.
        kNotImplemented
    }

    unsafe fn getParameterCount(&self) -> int32 {
        if ROLE == OCTAVE || ROLE == KEY {
            0
        } else {
            PARAMS.len() as int32 + 1
        }
    }

    unsafe fn getParameterInfo(&self, index: int32, info: *mut ParameterInfo) -> tresult {
        if index == PARAMS.len() as int32 {
            // SAFETY: the host passes a valid out-pointer.
            let info = unsafe { &mut *info };
            info.id = PROGRAM;
            copy_wstring("Program", &mut info.title);
            copy_wstring("Program", &mut info.shortTitle);
            copy_wstring("", &mut info.units);
            info.stepCount = PROGRAMS.len() as int32 - 1;
            info.defaultNormalizedValue = 0.0;
            info.unitId = kRootUnitId;
            info.flags = (ParameterInfo_::ParameterFlags_::kIsProgramChange
                | ParameterInfo_::ParameterFlags_::kIsList) as int32;
            return kResultOk;
        }
        let Some(p) = usize::try_from(index).ok().and_then(|i| PARAMS.get(i)) else {
            return kInvalidArgument;
        };
        // SAFETY: the host passes a valid out-pointer.
        let info = unsafe { &mut *info };
        info.id = index as ParamID + 1;
        copy_wstring(p.name, &mut info.title);
        copy_wstring(p.name, &mut info.shortTitle);
        copy_wstring("", &mut info.units);
        info.stepCount = if p.stepped {
            (p.max - p.min) as int32
        } else {
            0
        };
        info.defaultNormalizedValue = to_normalized(index as usize, p.default);
        info.unitId = kRootUnitId;
        info.flags = ParameterInfo_::ParameterFlags_::kCanAutomate as int32;
        kResultOk
    }

    unsafe fn getParamStringByValue(
        &self,
        id: ParamID,
        normalized: ParamValue,
        string: *mut String128,
    ) -> tresult {
        let Some(index) = param(id) else {
            return kInvalidArgument;
        };
        let text = format!("{:.2}", to_plain(index, normalized));
        // SAFETY: the host passes a valid out-pointer.
        copy_wstring(&text, unsafe { &mut *string });
        kResultOk
    }

    unsafe fn getParamValueByString(
        &self,
        id: ParamID,
        string: *mut TChar,
        normalized: *mut ParamValue,
    ) -> tresult {
        let Some(index) = param(id) else {
            return kInvalidArgument;
        };
        // SAFETY: the host passes a NUL-terminated string.
        let len = (0..)
            .take_while(|&i| unsafe { *string.add(i) } != 0)
            .count();
        let text = String::from_utf16_lossy(unsafe { slice::from_raw_parts(string.cast(), len) });
        match text.trim().parse::<f64>() {
            Ok(plain) => {
                // SAFETY: the host passes a valid out-pointer.
                unsafe { *normalized = to_normalized(index, plain) };
                kResultOk
            }
            Err(_) => kResultFalse,
        }
    }

    unsafe fn normalizedParamToPlain(&self, id: ParamID, normalized: ParamValue) -> ParamValue {
        param(id).map_or(0.0, |index| to_plain(index, normalized))
    }

    unsafe fn plainParamToNormalized(&self, id: ParamID, plain: ParamValue) -> ParamValue {
        param(id).map_or(0.0, |index| to_normalized(index, plain))
    }

    unsafe fn getParamNormalized(&self, id: ParamID) -> ParamValue {
        if id == PROGRAM {
            return f64::from_bits(self.program.load(Relaxed));
        }
        param(id).map_or(0.0, |index| to_normalized(index, self.params.get(index)))
    }

    unsafe fn setParamNormalized(&self, id: ParamID, value: ParamValue) -> tresult {
        match param(id) {
            Some(index) => {
                self.params.set(index, to_plain(index, value));
                kResultOk
            }
            None if id == PROGRAM => {
                self.load_program(value);
                kResultOk
            }
            None => kInvalidArgument,
        }
    }

    unsafe fn setComponentHandler(&self, _handler: *mut IComponentHandler) -> tresult {
        kResultOk
    }

    unsafe fn createView(&self, _name: FIDString) -> *mut IPlugView {
        ptr::null_mut()
    }
}

impl<const ROLE: u8> IUnitInfoTrait for Sine<ROLE> {
    unsafe fn getUnitCount(&self) -> int32 {
        1
    }

    unsafe fn getUnitInfo(&self, index: int32, info: *mut UnitInfo) -> tresult {
        if index != 0 {
            return kInvalidArgument;
        }
        // SAFETY: the host passes a valid out-pointer.
        let info = unsafe { &mut *info };
        info.id = kRootUnitId;
        info.parentUnitId = kNoParentUnitId;
        copy_wstring("Root", &mut info.name);
        info.programListId = PROGRAM_LIST;
        kResultOk
    }

    unsafe fn getProgramListCount(&self) -> int32 {
        1
    }

    unsafe fn getProgramListInfo(&self, index: int32, info: *mut ProgramListInfo) -> tresult {
        if index != 0 {
            return kInvalidArgument;
        }
        // SAFETY: the host passes a valid out-pointer.
        let info = unsafe { &mut *info };
        info.id = PROGRAM_LIST;
        copy_wstring("Factory", &mut info.name);
        info.programCount = PROGRAMS.len() as int32;
        kResultOk
    }

    unsafe fn getProgramName(
        &self,
        list: ProgramListID,
        index: int32,
        name: *mut String128,
    ) -> tresult {
        let program = usize::try_from(index).ok().and_then(|i| PROGRAMS.get(i));
        match program.filter(|_| list == PROGRAM_LIST) {
            Some((text, ..)) => {
                // SAFETY: the host passes a valid out-pointer.
                copy_wstring(text, unsafe { &mut *name });
                kResultOk
            }
            None => kInvalidArgument,
        }
    }

    unsafe fn getProgramInfo(
        &self,
        _list: ProgramListID,
        _index: int32,
        _attribute: *const c_char,
        _value: *mut String128,
    ) -> tresult {
        kResultFalse
    }

    unsafe fn hasProgramPitchNames(&self, _list: ProgramListID, _index: int32) -> tresult {
        kResultFalse
    }

    unsafe fn getProgramPitchName(
        &self,
        _list: ProgramListID,
        _index: int32,
        _pitch: int16,
        _name: *mut String128,
    ) -> tresult {
        kResultFalse
    }

    unsafe fn getSelectedUnit(&self) -> UnitID {
        kRootUnitId
    }

    unsafe fn selectUnit(&self, _unit: UnitID) -> tresult {
        kResultOk
    }

    unsafe fn getUnitByBus(
        &self,
        _type: MediaType,
        _dir: BusDirection,
        _bus: int32,
        _channel: int32,
        _unit: *mut UnitID,
    ) -> tresult {
        kResultFalse
    }

    unsafe fn setUnitProgramData(
        &self,
        _list_or_unit: int32,
        _index: int32,
        _data: *mut IBStream,
    ) -> tresult {
        kResultFalse
    }
}

struct Factory;

impl Class for Factory {
    type Interfaces = (IPluginFactory,);
}

impl IPluginFactoryTrait for Factory {
    unsafe fn getFactoryInfo(&self, info: *mut PFactoryInfo) -> tresult {
        // SAFETY: the host passes a valid out-pointer.
        let info = unsafe { &mut *info };
        copy_cstring("Kapellmeister", &mut info.vendor);
        copy_cstring("", &mut info.url);
        copy_cstring("", &mut info.email);
        info.flags = PFactoryInfo_::FactoryFlags_::kUnicode as int32;
        kResultOk
    }

    unsafe fn countClasses(&self) -> int32 {
        5
    }

    unsafe fn getClassInfo(&self, index: int32, info: *mut PClassInfo) -> tresult {
        let (cid, category, name) = match index {
            0 => (CID, "Audio Module Class", NAME),
            1 => (SPLIT_CID, "Audio Module Class", "KM Test Split Sine"),
            2 => (
                CONTROLLER_CID,
                "Component Controller Class",
                "KM Test Split Controller",
            ),
            3 => (OCTAVE_CID, "Audio Module Class", "KM Test Octave"),
            4 => (KEY_CID, "Audio Module Class", "KM Test Key"),
            _ => return kInvalidArgument,
        };
        // SAFETY: the host passes a valid out-pointer.
        let info = unsafe { &mut *info };
        info.cid = cid;
        info.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as int32;
        copy_cstring(category, &mut info.category);
        copy_cstring(name, &mut info.name);
        kResultOk
    }

    unsafe fn createInstance(
        &self,
        cid: FIDString,
        iid: FIDString,
        obj: *mut *mut c_void,
    ) -> tresult {
        // SAFETY: the host passes a class id and an interface id of 16
        // bytes each, and a valid out-pointer.
        unsafe {
            let instance = match *(cid as *const TUID) {
                CID => ComWrapper::new(Sine::<COMBINED>::new()).to_com_ptr::<FUnknown>(),
                KEY_CID => ComWrapper::new(Sine::<KEY>::new()).to_com_ptr::<FUnknown>(),
                OCTAVE_CID => ComWrapper::new(Sine::<OCTAVE>::new()).to_com_ptr::<FUnknown>(),
                SPLIT_CID => ComWrapper::new(Sine::<COMPONENT>::new()).to_com_ptr::<FUnknown>(),
                CONTROLLER_CID => {
                    ComWrapper::new(Sine::<CONTROLLER>::new()).to_com_ptr::<FUnknown>()
                }
                _ => {
                    *obj = ptr::null_mut();
                    return kInvalidArgument;
                }
            }
            .expect("every class is an FUnknown");
            let ptr = instance.as_ptr();
            ((*(*ptr).vtbl).queryInterface)(ptr, iid as *const TUID, obj)
        }
    }
}

#[unsafe(no_mangle)]
extern "system" fn ModuleEntry(_library: *mut c_void) -> bool {
    true
}

#[unsafe(no_mangle)]
extern "system" fn ModuleExit() -> bool {
    true
}

#[unsafe(no_mangle)]
extern "system" fn GetPluginFactory() -> *mut IPluginFactory {
    ComWrapper::new(Factory)
        .to_com_ptr::<IPluginFactory>()
        .map_or(ptr::null_mut(), |factory| factory.into_raw())
}

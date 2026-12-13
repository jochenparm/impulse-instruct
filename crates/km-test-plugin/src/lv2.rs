//! The LV2 face of the test instrument.  Its bundle's Turtle files are in
//! `lv2/` beside this crate; a bundle is a folder holding them and this
//! library.  It has no state extension: its state is its control ports.

use std::ffi::{CStr, c_char, c_void};
use std::{ptr, slice};

use lv2_sys::{
    LV2_Atom, LV2_Atom_Event, LV2_Atom_Sequence, LV2_Atom_Sequence_Body, LV2_Descriptor,
    LV2_Feature, LV2_Handle, LV2_URID_Map,
};

use crate::synth::{GAIN, OCTAVE, Params, Synth};

const URI: &CStr = c"urn:kapellmeister:test-sine";
const URID_MAP: &CStr = c"http://lv2plug.in/ns/ext/urid#map";
const MIDI_EVENT: &CStr = c"http://lv2plug.in/ns/ext/midi#MidiEvent";

// Port indices, as in `lv2/km-test-sine.ttl`.
const NOTES: u32 = 0;
const LEFT: u32 = 1;
const RIGHT: u32 = 2;
const PORT_GAIN: u32 = 3;
const PORT_OCTAVE: u32 = 4;

struct Instance {
    params: Params,
    synth: Synth,
    midi_event: u32,
    notes: *const LV2_Atom_Sequence,
    transposed: *mut LV2_Atom_Sequence,
    out: [*mut f32; 2],
    in_key: [*const f32; 4],
    /// Gain and octave.
    controls: [*const f32; 2],
    last_controls: [Option<f32>; 2],
}

/// The host's `urid:map`, from the feature list.
unsafe fn urid_map(mut features: *const *const LV2_Feature) -> Option<&'static LV2_URID_Map> {
    // SAFETY: the host passes a NULL-terminated array of live features.
    unsafe {
        while !features.is_null() && !(*features).is_null() {
            let feature = &**features;
            if !feature.URI.is_null() && CStr::from_ptr(feature.URI) == URID_MAP {
                return feature.data.cast::<LV2_URID_Map>().as_ref();
            }
            features = features.add(1);
        }
    }
    None
}

unsafe extern "C" fn instantiate(
    _descriptor: *const LV2_Descriptor,
    sample_rate: f64,
    _bundle: *const c_char,
    features: *const *const LV2_Feature,
) -> LV2_Handle {
    // SAFETY: as in `urid_map`; `map` is the host's live function.
    let Some(map) = (unsafe { urid_map(features) }) else {
        return ptr::null_mut();
    };
    let Some(map_uri) = map.map else {
        return ptr::null_mut();
    };
    let midi_event = unsafe { map_uri(map.handle, MIDI_EVENT.as_ptr()) };
    let instance = Instance {
        params: Params::default(),
        synth: Synth::new(sample_rate),
        midi_event,
        notes: ptr::null(),
        transposed: ptr::null_mut(),
        out: [ptr::null_mut(); 2],
        in_key: [ptr::null(); 4],
        controls: [ptr::null(); 2],
        last_controls: [None; 2],
    };
    Box::into_raw(Box::new(instance)).cast()
}

unsafe extern "C" fn connect_port(handle: LV2_Handle, port: u32, data: *mut c_void) {
    // SAFETY: `handle` is an instance from `instantiate`.
    let instance = unsafe { &mut *handle.cast::<Instance>() };
    match port {
        NOTES => instance.notes = data.cast(),
        LEFT => instance.out[0] = data.cast(),
        RIGHT => instance.out[1] = data.cast(),
        PORT_GAIN => instance.controls[GAIN] = data.cast(),
        PORT_OCTAVE => instance.controls[OCTAVE] = data.cast(),
        _ => {}
    }
}

unsafe extern "C" fn activate(handle: LV2_Handle) {
    // SAFETY: as in `connect_port`.
    unsafe { &mut *handle.cast::<Instance>() }.synth.all_off();
}

unsafe extern "C" fn run(handle: LV2_Handle, frames: u32) {
    // SAFETY: as in `connect_port`; the host connected every port to a
    // live buffer of `frames` samples (or a valid sequence) for this call.
    let instance = unsafe { &mut *handle.cast::<Instance>() };
    let frames = frames as usize;
    let [left, right] = instance.out;
    if left.is_null() || right.is_null() {
        return;
    }
    // A steady host port must leave changes made by MIDI in effect.
    for index in [GAIN, OCTAVE] {
        let port = instance.controls[index];
        if !port.is_null() {
            let value = unsafe { *port };
            if instance.last_controls[index].replace(value) != Some(value) {
                instance.params.set(index, f64::from(value));
            }
        }
    }
    let out = unsafe { slice::from_raw_parts_mut(left, frames) };
    let mut at = 0;
    if !instance.notes.is_null() {
        // The events follow the sequence's header, each padded to 8 bytes.
        let body = unsafe { instance.notes.cast::<u8>().add(size_of::<LV2_Atom>()) };
        let end = unsafe { body.add((*instance.notes).atom.size as usize) };
        let mut event = unsafe { body.add(size_of::<LV2_Atom_Sequence_Body>()) };
        while event < end {
            let e = unsafe { &*event.cast::<LV2_Atom_Event>() };
            let frame = (unsafe { e.time.frames }.max(0) as usize).min(frames);
            if frame > at {
                instance.synth.render(&instance.params, &mut out[at..frame]);
                at = frame;
            }
            if e.body.type_ == instance.midi_event && matches!(e.body.size, 2 | 3) {
                let midi = unsafe {
                    slice::from_raw_parts(
                        event.add(size_of::<LV2_Atom_Event>()),
                        e.body.size as usize,
                    )
                };
                instance.synth.midi(&instance.params, midi);
            }
            let size = size_of::<LV2_Atom_Event>() + e.body.size as usize;
            event = unsafe { event.add(size.next_multiple_of(8)) };
        }
    }
    instance.synth.render(&instance.params, &mut out[at..]);
    if right != left {
        // SAFETY: a distinct buffer of `frames` samples.
        unsafe { slice::from_raw_parts_mut(right, frames) }.copy_from_slice(out);
    }
}

unsafe extern "C" fn deactivate(_handle: LV2_Handle) {}

unsafe extern "C" fn cleanup(handle: LV2_Handle) {
    // SAFETY: `handle` came from `Box::into_raw` in `instantiate` and is
    // not used again.
    drop(unsafe { Box::from_raw(handle.cast::<Instance>()) });
}

unsafe extern "C" fn extension_data(_uri: *const c_char) -> *const c_void {
    ptr::null()
}

struct Descriptor(LV2_Descriptor);

// SAFETY: the descriptor is immutable and its pointers are to static data
// and functions.
unsafe impl Sync for Descriptor {}

static DESCRIPTOR: Descriptor = Descriptor(LV2_Descriptor {
    URI: URI.as_ptr(),
    instantiate: Some(instantiate),
    connect_port: Some(connect_port),
    activate: Some(activate),
    run: Some(run),
    deactivate: Some(deactivate),
    cleanup: Some(cleanup),
    extension_data: Some(extension_data),
});

unsafe extern "C" fn connect_octave(handle: LV2_Handle, port: u32, data: *mut c_void) {
    // SAFETY: both ports are atom sequences, connected on the live instance.
    let instance = unsafe { &mut *handle.cast::<Instance>() };
    match port {
        0 => instance.notes = data.cast(),
        1 => instance.transposed = data.cast(),
        _ => {}
    }
}

unsafe extern "C" fn transpose(handle: LV2_Handle, _frames: u32) {
    // SAFETY: the two connected sequence buffers have a valid header, an
    // input payload and room for at least an empty output sequence. Copy
    // only complete padded events within the advertised output capacity.
    unsafe {
        let instance = &*handle.cast::<Instance>();
        let input = instance.notes;
        let output = instance.transposed;
        let len = (*input).atom.size as usize;
        let capacity = (*output).atom.size as usize;
        (*output).atom.type_ = (*input).atom.type_;
        (*output).body = (*input).body;
        let src = input.cast::<u8>().add(size_of::<LV2_Atom>());
        let dst = output.cast::<u8>().add(size_of::<LV2_Atom>());
        let mut read = size_of::<LV2_Atom_Sequence_Body>();
        let mut written = read;
        let header = size_of::<LV2_Atom_Event>();
        while read + header <= len {
            let atom = (*src.add(read).cast::<LV2_Atom_Event>()).body;
            let size = (header + atom.size as usize).next_multiple_of(8);
            if read + size > len || written + size > capacity {
                break;
            }
            if atom.type_ == instance.midi_event && atom.size == 3 {
                let midi = src.add(read + header);
                let key = *midi.add(1);
                if matches!(*midi & 0xf0, 0x80 | 0x90 | 0xa0) && key <= 115 {
                    ptr::copy(src.add(read), dst.add(written), size);
                    *dst.add(written + header + 1) = key + 12;
                    written += size;
                }
            }
            read += size;
        }
        (*output).atom.size = written as u32;
    }
}

unsafe extern "C" fn connect_key(handle: LV2_Handle, port: u32, data: *mut c_void) {
    // SAFETY: the host passes the handle from instantiate.
    let instance = unsafe { &mut *handle.cast::<Instance>() };
    match port {
        // The descriptor lists the right main/key pair first.
        0..=3 => instance.in_key[(port ^ 2) as usize] = data.cast(),
        4..=5 => instance.out[port as usize - 4] = data.cast(),
        6 => instance.controls[GAIN] = data.cast(),
        _ => {}
    }
}

unsafe extern "C" fn duck(handle: LV2_Handle, frames: u32) {
    // SAFETY: all seven ports are required and connected throughout run.
    unsafe {
        let instance = &*handle.cast::<Instance>();
        let gain = *instance.controls[GAIN];
        for (pair, output) in instance.in_key.as_chunks::<2>().0.iter().zip(instance.out) {
            for i in 0..frames as usize {
                *output.add(i) = *pair[0].add(i) * gain * (1. - (*pair[1].add(i)).abs().min(1.));
            }
        }
    }
}

static DUCK: Descriptor = Descriptor(LV2_Descriptor {
    URI: c"urn:kapellmeister:test-zkey".as_ptr(),
    instantiate: Some(instantiate),
    connect_port: Some(connect_key),
    activate: None,
    run: Some(duck),
    deactivate: None,
    cleanup: Some(cleanup),
    extension_data: Some(extension_data),
});

static OCTAVE_EFFECT: Descriptor = Descriptor(LV2_Descriptor {
    URI: c"urn:kapellmeister:test-transpose".as_ptr(),
    instantiate: Some(instantiate),
    connect_port: Some(connect_octave),
    activate: None,
    run: Some(transpose),
    deactivate: None,
    cleanup: Some(cleanup),
    extension_data: Some(extension_data),
});

#[unsafe(no_mangle)]
pub extern "C" fn lv2_descriptor(index: u32) -> *const LV2_Descriptor {
    match index {
        0 => &DESCRIPTOR.0,
        1 => &OCTAVE_EFFECT.0,
        2 => &DUCK.0,
        _ => ptr::null(),
    }
}

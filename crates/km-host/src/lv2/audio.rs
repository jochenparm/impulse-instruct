//! The audio-thread half of an LV2 plugin, and the byte rings that tie it to
//! the main-thread half.

use std::ffi::CStr;
use std::sync::{Arc, Mutex};

use crate::midi_output::MidiOutput;
use km_ipc::handover::Block;
use km_ipc::shm::{
    self, EV_CC, EV_CHANNEL_PRESSURE, EV_NOTE_OFF, EV_NOTE_ON, EV_PARAM, EV_PITCH_BEND,
    EV_POLY_PRESSURE, EV_PROGRAM_CHANGE, TRANSPORT_PLAYING, Transport,
};
use livi::event::{LV2AtomEventBuilder, LV2AtomSequence};
use livi::{PortConnections, PortIndex};
use rtrb::{Consumer, Producer};

use crate::backend::Processor;

/// Largest object this host forges itself (a `time:Position`).
const OBJECT_BYTES: usize = 216;
/// Largest atom an editor can send to the plugin in one message.
// shortcut: livi only appends events of a compile-time maximum size, so
// larger messages from an editor are dropped; append by hand if a UI needs more.
const UI_ATOM_BYTES: usize = 4096;

/// The URIDs both halves need, mapped once per instance.
pub struct Urids {
    pub object: u32,
    pub urid: u32,
    pub float: u32,
    pub double: u32,
    pub int: u32,
    pub long: u32,
    pub bool: u32,
    pub midi: u32,
    pub event_transfer: u32,
    pub patch_set: u32,
    pub patch_property: u32,
    pub patch_value: u32,
    pub state_changed: u32,
    time_position: u32,
    time_frame: u32,
    time_speed: u32,
    time_bar: u32,
    time_bar_beat: u32,
    time_beat: u32,
    time_beat_unit: u32,
    time_beats_per_bar: u32,
    time_bpm: u32,
}

impl Urids {
    pub fn new(map: impl Fn(&CStr) -> u32) -> Urids {
        Urids {
            object: map(c"http://lv2plug.in/ns/ext/atom#Object"),
            urid: map(c"http://lv2plug.in/ns/ext/atom#URID"),
            float: map(c"http://lv2plug.in/ns/ext/atom#Float"),
            double: map(c"http://lv2plug.in/ns/ext/atom#Double"),
            int: map(c"http://lv2plug.in/ns/ext/atom#Int"),
            long: map(c"http://lv2plug.in/ns/ext/atom#Long"),
            bool: map(c"http://lv2plug.in/ns/ext/atom#Bool"),
            midi: map(c"http://lv2plug.in/ns/ext/midi#MidiEvent"),
            event_transfer: map(c"http://lv2plug.in/ns/ext/atom#eventTransfer"),
            patch_set: map(c"http://lv2plug.in/ns/ext/patch#Set"),
            patch_property: map(c"http://lv2plug.in/ns/ext/patch#property"),
            patch_value: map(c"http://lv2plug.in/ns/ext/patch#value"),
            state_changed: map(c"http://lv2plug.in/ns/ext/state#StateChanged"),
            time_position: map(c"http://lv2plug.in/ns/ext/time#Position"),
            time_frame: map(c"http://lv2plug.in/ns/ext/time#frame"),
            time_speed: map(c"http://lv2plug.in/ns/ext/time#speed"),
            time_bar: map(c"http://lv2plug.in/ns/ext/time#bar"),
            time_bar_beat: map(c"http://lv2plug.in/ns/ext/time#barBeat"),
            time_beat: map(c"http://lv2plug.in/ns/ext/time#beat"),
            time_beat_unit: map(c"http://lv2plug.in/ns/ext/time#beatUnit"),
            time_beats_per_bar: map(c"http://lv2plug.in/ns/ext/time#beatsPerBar"),
            time_bpm: map(c"http://lv2plug.in/ns/ext/time#beatsPerMinute"),
        }
    }
}

/// The atom type a `patch:writable` parameter is declared with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Float,
    Double,
    Int,
    Long,
    Bool,
}

impl Kind {
    /// `value` as an atom body of this type: type URID, bytes, length.
    fn atom(self, value: f64, u: &Urids) -> (u32, [u8; 8], usize) {
        let four = |bytes: [u8; 4]| {
            let mut out = [0; 8];
            out[..4].copy_from_slice(&bytes);
            (out, 4)
        };
        let (kind, (bytes, len)) = match self {
            Kind::Float => (u.float, four((value as f32).to_ne_bytes())),
            Kind::Double => (u.double, (value.to_ne_bytes(), 8)),
            Kind::Int => (u.int, four((value.round() as i32).to_ne_bytes())),
            Kind::Long => (u.long, ((value.round() as i64).to_ne_bytes(), 8)),
            Kind::Bool => (u.bool, four(i32::from(value >= 0.5).to_ne_bytes())),
        };
        (kind, bytes, len)
    }
}

/// How a parameter reaches the plugin.  `P` names a property: its URI
/// before there is an instance, its URID afterwards.
pub enum Target<P> {
    /// A control input port, by port index.
    Port(usize),
    /// A `patch:writable` property, set with a `patch:Set` message.
    Property(P, Kind),
}

/// The body of an `atom:Object` with numeric properties, built in place.
struct Object {
    bytes: [u8; OBJECT_BYTES],
    len: usize,
}

impl Object {
    fn new(otype: u32) -> Object {
        let mut object = Object {
            bytes: [0; OBJECT_BYTES],
            len: 0,
        };
        object.put(&0u32.to_ne_bytes()); // id: none
        object.put(&otype.to_ne_bytes());
        object
    }

    fn put(&mut self, bytes: &[u8]) {
        self.bytes[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
    }

    /// One property: key, context (none), then the value atom, padded to
    /// the 8 bytes every atom is aligned to.
    fn prop(&mut self, key: u32, kind: u32, value: &[u8]) {
        for word in [key, 0, value.len() as u32, kind] {
            self.put(&word.to_ne_bytes());
        }
        self.put(value);
        self.len = self.len.next_multiple_of(8);
    }

    fn body(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// The property and numeric value of a `patch:Set` atom (header and body),
/// or `None` for anything else.
pub fn patch_set(atom: &[u8], u: &Urids) -> Option<(u32, f64)> {
    if word(atom, 4)? != u.object || word(atom, 12)? != u.patch_set {
        return None;
    }
    let end = (8 + word(atom, 0)? as usize).min(atom.len());
    let (mut at, mut property, mut value) = (16, None, None);
    while at + 16 <= end {
        let (key, size, kind) = (word(atom, at)?, word(atom, at + 8)?, word(atom, at + 12)?);
        let body = atom.get(at + 16..at + 16 + size as usize)?;
        if key == u.patch_property && kind == u.urid {
            property = word(body, 0);
        } else if key == u.patch_value {
            value = Some(if kind == u.float {
                f64::from(f32::from_ne_bytes(body.try_into().ok()?))
            } else if kind == u.double {
                f64::from_ne_bytes(body.try_into().ok()?)
            } else if kind == u.int || kind == u.bool {
                f64::from(i32::from_ne_bytes(body.try_into().ok()?))
            } else if kind == u.long {
                i64::from_ne_bytes(body.try_into().ok()?) as f64
            } else {
                return None;
            });
        }
        at += 16 + (size as usize).next_multiple_of(8);
    }
    Some((property?, value?))
}

/// Whether an atom (header and body) is a `state:StateChanged` object: the
/// plugin's state changed in a way its parameters do not show.
pub fn is_state_changed(atom: &[u8], u: &Urids) -> bool {
    word(atom, 4) == Some(u.object) && word(atom, 12) == Some(u.state_changed)
}

/// Put one frame, `[port: u32][len: u32][payload]`, on a byte ring.  The
/// frame appears whole or, if the ring is full, not at all.  The payload is
/// a float for a control port and an atom (header and body) for an atom port.
pub fn send(ring: &mut Producer<u8>, port: u32, payload: &[&[u8]]) -> bool {
    let len: usize = payload.iter().map(|part| part.len()).sum();
    let Ok(chunk) = ring.write_chunk_uninit(8 + len) else {
        return false;
    };
    let head = [port.to_ne_bytes(), (len as u32).to_ne_bytes()];
    let payload = payload.iter().copied().flatten();
    chunk.fill_from_iter(head.iter().flatten().chain(payload).copied());
    true
}

/// Take the next frame off a byte ring into `buf`: its port and payload.
pub fn recv<'a>(ring: &mut Consumer<u8>, buf: &'a mut [u8]) -> Option<(u32, &'a [u8])> {
    let mut head = [0; 8];
    ring.pop_entire_slice(&mut head).ok()?;
    let (port, len) = (word(&head, 0)?, word(&head, 4)? as usize);
    // Frames are published whole and `buf` is as large as the ring, so the
    // payload is there and fits.
    let payload = buf.get_mut(..len)?;
    ring.pop_entire_slice(payload).ok()?;
    Some((port, payload))
}

/// What the two halves of one plugin instance share.  Everything but
/// `audio` is fixed once the instance exists.
pub struct Shared {
    pub audio: Mutex<Audio>,
    /// The URID table the instance, its atom buffers and its editor use.
    pub features: Arc<livi::Features>,
    pub urid: Urids,
    /// By parameter id.
    pub targets: Vec<Target<u32>>,
    /// `(property URID, parameter id)`, sorted.
    pub by_urid: Vec<(u32, u32)>,
    /// By port index: the parameter a control input is.
    pub port_param: Vec<Option<u32>>,
    /// Port indices of the atom ports, in the order of their buffers.
    pub atom_in: Vec<u32>,
    pub atom_out: Vec<u32>,
    /// Which atom input takes MIDI, `patch:Set` and the transport.
    pub midi: Option<usize>,
    pub midi_out: Option<usize>,
    pub patch: Option<usize>,
    pub time: Option<usize>,
    pub inputs: Vec<Input>,
}

#[derive(Clone, Copy)]
pub enum Input {
    Main(usize),
    Key(usize),
    Silent,
}

/// The plugin instance and the buffers one cycle works with.
pub struct Audio {
    pub instance: livi::Instance,
    pub seq_in: Vec<LV2AtomSequence>,
    pub seq_out: Vec<LV2AtomSequence>,
    pub sample_rate: f64,
    /// Every audio output of the plugin, `max_frames` each.
    pub outs: Vec<f32>,
    pub quiet: Vec<f32>,
    /// Left and right mixed, for a plugin with one input.
    pub mono: Vec<f32>,
    pub mono_key: Vec<f32>,
    pub max_frames: usize,
    /// The control output values the main thread has been told.
    pub seen: Vec<f32>,
    pub to_main: Producer<u8>,
    pub from_ui: Consumer<u8>,
    /// Holds one frame from `from_ui`; as large as that ring.
    pub scratch: Vec<u8>,
}

/// Pieces one block runs in at most (see [`Audio::run`]).
const MAX_PIECES: usize = 32;

/// An event's frame, inside a block of `frames`.
fn at_frame(offset: u32, frames: usize) -> usize {
    (offset as usize).min(frames.saturating_sub(1))
}

fn push(seq: &mut LV2AtomSequence, frame: i64, kind: u32, body: &[u8]) -> bool {
    LV2AtomEventBuilder::<OBJECT_BYTES>::new(frame, kind, body)
        .is_ok_and(|event| seq.push_event(&event).is_ok())
}

/// Append one MIDI message at its offset within the current run.
fn push_midi(seq: &mut LV2AtomSequence, urid: u32, at: i64, e: &shm::Event) {
    let seven = (e.value.clamp(0.0, 1.0) * 127.0).round() as u8;
    let key = e.key & 0x7F;
    let chan = e.chan & 0x0F;
    let (bytes, len) = match e.kind {
        // Velocity 0 would read as a note-off.
        EV_NOTE_ON => ([0x90 | chan, key, seven.max(1)], 3),
        EV_NOTE_OFF => ([0x80 | chan, key, seven], 3),
        EV_CC => ([0xB0 | chan, key, seven], 3),
        EV_PITCH_BEND => {
            let bend = ((e.value.clamp(-1.0, 1.0) * 8192.0) as i32 + 8192).min(16383);
            ([0xE0 | chan, bend as u8 & 0x7F, (bend >> 7) as u8], 3)
        }
        EV_CHANNEL_PRESSURE => ([0xD0 | chan, seven, 0], 2),
        EV_POLY_PRESSURE => ([0xA0 | chan, key, seven], 3),
        EV_PROGRAM_CHANGE => ([0xC0 | chan, e.value.round().clamp(0.0, 127.0) as u8, 0], 2),
        _ => return,
    };
    let _ = seq.push_midi_event::<3>(at, urid, &bytes[..len]);
}

impl Audio {
    /// One cycle: events and transport in, audio and the plugin's reports
    /// out.  A control port holds one value per `run()`, so the block runs
    /// in pieces, split where a parameter on a control port changes.
    /// Allocates nothing and waits for nothing.
    pub fn run(&mut self, s: &Shared, block: &mut Block<'_>, midi: &mut MidiOutput) -> bool {
        let frames = block.output[0].len();
        if frames > self.max_frames {
            let [left, right] = &mut block.output;
            left.fill(0.0);
            right.fill(0.0);
            return false;
        }
        for (mono, input) in [
            (&mut self.mono, block.input),
            (&mut self.mono_key, block.key),
        ] {
            if !mono.is_empty() {
                crate::backend::copy_input(&mut mono[..frames], input, true, 0);
            }
        }

        // Where each piece starts; changes past the last split apply at
        // the start of the piece they fall in.
        let mut starts = [0; MAX_PIECES];
        let mut pieces = 1;
        for e in block.events {
            let frame = at_frame(e.offset, frames);
            let on_port = matches!(s.targets.get(e.id as usize), Some(Target::Port(_)));
            if e.kind == EV_PARAM
                && on_port
                && frame > 0
                && pieces < MAX_PIECES
                && !starts[..pieces].contains(&frame)
            {
                starts[pieces] = frame;
                pieces += 1;
            }
        }
        starts[..pieces].sort_unstable();
        for piece in 0..pieces {
            let to = if piece + 1 < pieces {
                starts[piece + 1]
            } else {
                frames
            };
            if !self.run_piece(s, block, starts[piece], to, midi) {
                midi.begin(0);
                let [left, right] = &mut block.output;
                left.fill(0.0);
                right.fill(0.0);
                return false;
            }
        }

        let [left, right] = &mut block.output;
        match self.outs.len() / self.max_frames {
            0 => {
                left.fill(0.0);
                right.fill(0.0);
            }
            1 => {
                left.copy_from_slice(&self.outs[..frames]);
                right.copy_from_slice(&self.outs[..frames]);
            }
            _ => {
                left.copy_from_slice(&self.outs[..frames]);
                right.copy_from_slice(&self.outs[self.max_frames..][..frames]);
            }
        }

        // Report control outputs that moved to the main thread.  A full
        // ring drops the report; the value is then offered again next cycle.
        let outputs = self.instance.iter_control_outputs();
        for (seen, port) in self.seen.iter_mut().zip(outputs) {
            if seen.to_bits() != port.value.to_bits()
                && send(
                    &mut self.to_main,
                    port.port_index.0 as u32,
                    &[&port.value.to_ne_bytes()],
                )
            {
                *seen = port.value;
            }
        }
        true
    }

    /// Run frames `from..to` of the block; `false` if the plugin failed.
    fn run_piece(
        &mut self,
        s: &Shared,
        block: &Block<'_>,
        from: usize,
        to: usize,
        midi: &mut MidiOutput,
    ) -> bool {
        let frames = block.output[0].len();
        let u = &s.urid;
        for seq in &mut self.seq_in {
            seq.clear();
        }
        // A JUCE plugin forgets the transport after every run, so send it
        // with every piece (if the app gave one).
        self.push_transport(s, block.transport, from);

        if from == 0 {
            // What the editor wrote since the last cycle.
            while let Some((port, data)) = recv(&mut self.from_ui, &mut self.scratch) {
                if let Some(seq) = s.atom_in.iter().position(|&p| p == port) {
                    if let (Some(kind), Some(body)) = (word(data, 4), data.get(8..))
                        && let Ok(event) = LV2AtomEventBuilder::<UI_ATOM_BYTES>::new(0, kind, body)
                    {
                        let _ = self.seq_in[seq].push_event(&event);
                    }
                } else if let Ok(value) = data.try_into().map(f32::from_ne_bytes) {
                    self.instance
                        .set_control_input(PortIndex(port as usize), value);
                }
            }
        }

        for e in block.events {
            let frame = at_frame(e.offset, frames);
            if frame < from || frame >= to {
                continue;
            }
            let at = (frame - from) as i64;
            if e.kind == EV_PARAM {
                self.set_param(s, e.id, e.value, at);
            } else if let Some(seq) = s.midi {
                push_midi(&mut self.seq_in[seq], u.midi, at, e);
            }
        }

        let ports = PortConnections {
            audio_inputs: s.inputs.iter().map(|&port| match port {
                Input::Main(ch) => self
                    .mono
                    .get(from..to)
                    .unwrap_or(&block.input[ch][from..to]),
                Input::Key(ch) => self
                    .mono_key
                    .get(from..to)
                    .unwrap_or(&block.key[ch][from..to]),
                Input::Silent => &self.quiet[..to - from],
            }),
            audio_outputs: self
                .outs
                .chunks_exact_mut(self.max_frames)
                .map(|out| &mut out[from..to]),
            atom_sequence_inputs: self.seq_in.iter(),
            atom_sequence_outputs: self.seq_out.iter_mut(),
            cv_inputs: std::iter::empty(),
            cv_outputs: std::iter::empty(),
        };
        // SAFETY: each iterator yields exactly one buffer per port of its
        // kind, in port order (the counts were taken from this plugin's
        // ports, and plugins with CV ports are refused at load); every
        // buffer holds `to - from` samples and outlives the call; the atom
        // buffers were made with the instance's own URID table.  Nothing
        // else runs the instance: `self` is only reachable through
        // `Shared::audio`'s lock.
        if unsafe { self.instance.run(to - from, ports) }.is_err() {
            return false;
        }

        // The chain connects one MIDI port. All Atom ports still feed the editor.
        for (index, (seq, &port)) in self.seq_out.iter().zip(&s.atom_out).enumerate() {
            for e in seq.iter() {
                let atom = e.event.body;
                if midi.enabled()
                    && Some(index) == s.midi_out
                    && atom.type_ == u.midi
                    && let Ok(frame) = usize::try_from(e.event.time_in_frames)
                    && frame < to - from
                {
                    midi.midi((from + frame) as u32, e.data);
                }
                let head = [atom.size.to_ne_bytes(), atom.type_.to_ne_bytes()];
                send(&mut self.to_main, port, &[&head[0], &head[1], e.data]);
            }
        }
        true
    }

    /// The transport as `time:Position`, `from` frames into the block.
    fn push_transport(&mut self, s: &Shared, t: &Transport, from: usize) {
        let Some(seq) = s.time else {
            return;
        };
        if t.tempo <= 0.0 || t.sig_num == 0 || t.sig_den == 0 {
            return;
        }
        let u = &s.urid;
        let playing = t.flags & TRANSPORT_PLAYING != 0;
        // Quarter notes per bar; `from` advances the position only while
        // playing, as the app's own numbers do.
        let per_bar = 4.0 * f64::from(t.sig_num) / f64::from(t.sig_den);
        let (frame, beat, bar, bar_start) = if from == 0 || !playing {
            (t.sample_pos, t.beat, i64::from(t.bar), t.bar_beat)
        } else {
            let beat = t.beat + from as f64 * t.tempo / 60.0 / self.sample_rate;
            let bar = (beat / per_bar).floor();
            (t.sample_pos + from as i64, beat, bar as i64, bar * per_bar)
        };
        // LV2 counts beats of the signature's unit, the app quarter notes.
        let per_quarter = f64::from(t.sig_den) / 4.0;
        let speed = f32::from(u8::from(playing));
        let mut position = Object::new(u.time_position);
        position.prop(u.time_frame, u.long, &frame.to_ne_bytes());
        position.prop(u.time_speed, u.float, &speed.to_ne_bytes());
        position.prop(u.time_bar, u.long, &bar.to_ne_bytes());
        let bar_beat = ((beat - bar_start) * per_quarter) as f32;
        position.prop(u.time_bar_beat, u.float, &bar_beat.to_ne_bytes());
        position.prop(u.time_beat, u.double, &(beat * per_quarter).to_ne_bytes());
        position.prop(u.time_beat_unit, u.int, &i32::from(t.sig_den).to_ne_bytes());
        let beats_per_bar = f32::from(t.sig_num);
        position.prop(u.time_beats_per_bar, u.float, &beats_per_bar.to_ne_bytes());
        position.prop(u.time_bpm, u.float, &(t.tempo as f32).to_ne_bytes());
        push(&mut self.seq_in[seq], 0, u.object, position.body());
    }

    /// Run one silent block on the calling thread, the main thread, while
    /// no cycle can run.  Plugins put off heavy work to their next `run()`
    /// (Surge XT builds its wavetables in the first one and loads a restored
    /// patch there); done here, that work makes no real-time cycle late.  It
    /// also makes the plugin report its latency.
    pub fn settle(&mut self, s: &Shared) {
        let silence = vec![0.0; self.max_frames];
        let (mut left, mut right) = (silence.clone(), silence.clone());
        let mut block = Block {
            transport: &Transport::default(),
            events: &[],
            input: [&silence, &silence],
            key: [&silence, &silence],
            output: [&mut left, &mut right],
        };
        self.run(s, &mut block, &mut MidiOutput::new());
    }

    /// Apply an `EV_PARAM` and tell the main thread the value in effect.
    fn set_param(&mut self, s: &Shared, id: u32, value: f64, frame: i64) {
        match s.targets.get(id as usize) {
            Some(&Target::Port(port)) => {
                // `run` starts a piece at this frame, so it holds from here.
                let set = self
                    .instance
                    .set_control_input(PortIndex(port), value as f32);
                if let Some(value) = set {
                    send(&mut self.to_main, port as u32, &[&value.to_ne_bytes()]);
                }
            }
            Some(&Target::Property(property, kind)) => {
                let Some(seq) = s.patch else { return };
                let (value_kind, bytes, len) = kind.atom(value, &s.urid);
                let mut set = Object::new(s.urid.patch_set);
                set.prop(s.urid.patch_property, s.urid.urid, &property.to_ne_bytes());
                set.prop(s.urid.patch_value, value_kind, &bytes[..len]);
                if push(&mut self.seq_in[seq], frame, s.urid.object, set.body()) {
                    let head = [(set.len as u32).to_ne_bytes(), s.urid.object.to_ne_bytes()];
                    let atom: [&[u8]; 3] = [&head[0], &head[1], set.body()];
                    send(&mut self.to_main, s.atom_in[seq], &atom);
                }
            }
            None => {}
        }
    }
}

pub struct Lv2Processor(pub Arc<Shared>);

impl Processor for Lv2Processor {
    fn process(&mut self, block: &mut Block<'_>, midi: &mut MidiOutput) -> bool {
        // `try_lock` never waits.  The main thread holds the lock only where
        // LV2 forbids `run()` anyway: while it restores state.  Those blocks
        // are silent and their events are lost.
        match self.0.audio.try_lock() {
            Ok(mut audio) => audio.run(&self.0, block, midi),
            Err(_) => {
                for channel in &mut block.output {
                    channel.fill(0.0);
                }
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urids() -> Urids {
        let next = std::cell::Cell::new(0);
        Urids::new(|_| {
            next.set(next.get() + 1);
            next.get()
        })
    }

    #[test]
    fn midi_atoms_keep_their_length_channel_offset_and_order() {
        let world = livi::World::new();
        let features = world
            .try_build_features(livi::FeaturesBuilder::default())
            .unwrap();
        let mut seq = LV2AtomSequence::new(&features, 512);
        let midi = features.urid(c"http://lv2plug.in/ns/ext/midi#MidiEvent");
        for (at, kind, chan, key, value) in [
            (0, EV_CC, 3, 74, 0.5),
            (2, EV_POLY_PRESSURE, 15, 127, 2.0),
            (2, EV_CHANNEL_PRESSURE, 7, 42, -1.0),
            (2, EV_PROGRAM_CHANGE, 0, 99, 13.0),
            (5, EV_PITCH_BEND, 2, 0, 0.0),
        ] {
            let e = shm::Event {
                kind,
                chan,
                key,
                value,
                ..Default::default()
            };
            push_midi(&mut seq, midi, at, &e);
        }
        let got: Vec<_> = seq
            .iter()
            .map(|atom| {
                assert_eq!(atom.event.body.type_, midi);
                (atom.event.time_in_frames, atom.data)
            })
            .collect();
        assert_eq!(
            got,
            [
                (0, &[0xB3, 74, 64][..]),
                (2, &[0xAF, 127, 127][..]),
                (2, &[0xD7, 0][..]),
                (2, &[0xC0, 13][..]),
                (5, &[0xE2, 0, 64][..]),
            ]
        );
    }

    #[test]
    fn a_forged_patch_set_parses_back_for_every_value_type() {
        let u = urids();
        for (kind, sent, got) in [
            (Kind::Float, 0.25, 0.25),
            (Kind::Double, -3.5, -3.5),
            (Kind::Int, 6.6, 7.0),
            (Kind::Long, 1e12, 1e12),
            (Kind::Bool, 0.9, 1.0),
        ] {
            let (value_kind, bytes, len) = kind.atom(sent, &u);
            let mut set = Object::new(u.patch_set);
            set.prop(u.patch_property, u.urid, &77u32.to_ne_bytes());
            set.prop(u.patch_value, value_kind, &bytes[..len]);
            let mut atom = Vec::new();
            atom.extend((set.len as u32).to_ne_bytes());
            atom.extend(u.object.to_ne_bytes());
            atom.extend(set.body());
            assert_eq!(set.len, 56, "{kind:?}");
            assert_eq!(patch_set(&atom, &u), Some((77, got)), "{kind:?}");
            // Not a patch:Set, and cut short: no value, no panic.
            assert_eq!(patch_set(&atom[..40], &u), None);
            atom[12..16].copy_from_slice(&u.time_position.to_ne_bytes());
            assert_eq!(patch_set(&atom, &u), None);
            assert!(!is_state_changed(&atom, &u));
            atom[12..16].copy_from_slice(&u.state_changed.to_ne_bytes());
            assert!(is_state_changed(&atom, &u));
        }
    }

    #[test]
    fn frames_cross_a_ring_whole_or_not_at_all() {
        let (mut tx, mut rx) = rtrb::RingBuffer::new(32);
        let mut buf = [0; 32];
        assert!(send(&mut tx, 9, &[&[1, 2], &[3]]));
        assert!(send(&mut tx, 4, &[&0.5f32.to_ne_bytes()]));
        // 8 + 3 + 8 + 4 bytes are in; another 8 + 4 do not fit.
        assert!(!send(&mut tx, 5, &[&[0; 4]]));
        assert_eq!(recv(&mut rx, &mut buf), Some((9, &[1u8, 2, 3][..])));
        assert_eq!(
            recv(&mut rx, &mut buf),
            Some((4, &0.5f32.to_ne_bytes()[..]))
        );
        assert_eq!(recv(&mut rx, &mut buf), None);
    }
}

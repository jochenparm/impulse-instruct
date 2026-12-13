//! The audio half without a plugin: the host's event and parameter objects
//! as a plugin reads them, and whole blocks against a stand-in processor.

use std::cell::RefCell;
use std::rc::Rc;

use vst3::ComRef;
use vst3::Steinberg::Vst::{Event_::EventTypes, ProcessSetup};

use super::*;

#[test]
fn parameter_changes_group_by_id_and_keep_the_newest_value_when_full() {
    let changes = ParamChanges::new(0);
    changes.add(5, 0, 0.1);
    changes.add(9, 3, 0.2);
    for step in 0..POINTS as i32 + 4 {
        changes.add(5, 10 + step, f64::from(step));
    }
    let c: ComPtr<IParameterChanges> = changes.to_com_ptr().unwrap();
    let (mut offset, mut value, mut index) = (0, 0.0, -1);
    let newest = (10 + POINTS as i32 + 3, POINTS as f64 + 3.0);
    // SAFETY: the objects are live; the out-pointers are locals;
    // `getParameterData` lends its queue, so it is only borrowed here.
    unsafe {
        assert_eq!(c.getParameterCount(), 2);
        let queue = ComRef::from_raw(c.getParameterData(0)).unwrap();
        assert_eq!(queue.getParameterId(), 5);
        assert_eq!(queue.getPointCount(), POINTS as i32);
        let last = POINTS as i32 - 1;
        assert_eq!(queue.getPoint(last, &mut offset, &mut value), kResultOk);
        assert_eq!((offset, value), newest);
        let past = queue.getPoint(last + 1, &mut offset, &mut value);
        assert_eq!(past, kInvalidArgument);
        assert!(c.getParameterData(2).is_null());
        // The plugin's side: an existing id gets its queue back.
        assert!(!c.addParameterData(&9, &mut index).is_null());
        assert_eq!(index, 1);
    }
    let mut last = Vec::new();
    changes.each_last(|id, value| last.push((id, value)));
    assert_eq!(last, [(5, newest.1), (9, 0.2)]);
    // A new block starts empty without giving anything back.
    changes.used.set(0);
    // SAFETY: as above.
    assert_eq!(unsafe { c.getParameterCount() }, 0);
}

#[test]
fn a_used_up_queue_pool_refuses_instead_of_growing() {
    let changes = ParamChanges::new(0);
    for id in 0..QUEUES as u32 {
        changes.add(id, 0, 0.5);
    }
    assert!(changes.queue(QUEUES as u32).is_none());
    assert!(changes.queue(3).is_some());
}

fn event(kind: u16, offset: u32, chan: u8, key: u8, id: u32, value: f64) -> shm::Event {
    shm::Event {
        offset,
        kind,
        chan,
        key,
        id,
        value,
    }
}

#[test]
fn the_event_list_holds_one_block_and_then_refuses() {
    let list = EventList::new(MAX_STAGE_EVENTS);
    let on = note(&event(EV_NOTE_ON, 0, 2, 69, 0, 0.5), 7);
    for _ in 0..MAX_STAGE_EVENTS {
        assert!(list.push(on));
    }
    assert!(!list.push(on));
    let l: ComPtr<IEventList> = list.to_com_ptr().unwrap();
    // SAFETY: the list is live; `out` is a local; a note-on was stored, so
    // that is the arm of the union to read.
    unsafe {
        let mut out: Event = std::mem::zeroed();
        assert_eq!(l.getEventCount(), MAX_STAGE_EVENTS as i32);
        assert_eq!(l.getEvent(0, &mut out), kResultOk);
        assert_eq!((out.sampleOffset, out.r#type), (7, kNoteOnEvent as u16));
        let on = out.__field0.noteOn;
        assert_eq!((on.channel, on.pitch, on.velocity), (2, 69, 0.5));
        assert_eq!(
            l.getEvent(MAX_STAGE_EVENTS as i32, &mut out),
            kInvalidArgument
        );
        assert_eq!(l.addEvent(&mut out), kResultFalse);
    }
}

/// A stand-in for a plugin's processor: records what one `process` call was
/// given, answers every output channel with its input plus one plus the
/// channel number, and reports a value for parameter 99.
#[derive(Default)]
struct Probe {
    fail: Cell<bool>,
    /// Offset, event type, channel, pitch.
    notes: RefCell<Vec<(i32, u16, i16, i16)>>,
    /// Parameter, offset, normalized value.
    changes: RefCell<Vec<(ParamID, i32, f64)>>,
    /// State flags, tempo, position in samples.
    context: Cell<(u32, f64, i64)>,
    /// What the controller is shown, and how much of it had arrived while
    /// the last block was processed.
    mirrored: RefCell<Option<Rc<RefCell<Consumer<Change>>>>>,
    mirrored_in_process: Cell<Option<usize>>,
}

impl Class for Probe {
    type Interfaces = (IAudioProcessor,);
}

type Arrangements = *mut SpeakerArrangement;

impl IAudioProcessorTrait for Probe {
    unsafe fn setBusArrangements(
        &self,
        _: Arrangements,
        _: i32,
        _: Arrangements,
        _: i32,
    ) -> tresult {
        kResultOk
    }

    unsafe fn getBusArrangement(&self, _: i32, _: i32, _: Arrangements) -> tresult {
        kResultOk
    }

    unsafe fn canProcessSampleSize(&self, _: i32) -> tresult {
        kResultOk
    }

    unsafe fn getLatencySamples(&self) -> u32 {
        0
    }

    unsafe fn setupProcessing(&self, _: *mut ProcessSetup) -> tresult {
        kResultOk
    }

    unsafe fn setProcessing(&self, _: TBool) -> tresult {
        kResultOk
    }

    unsafe fn getTailSamples(&self) -> u32 {
        0
    }

    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        if self.fail.get() {
            return kResultFalse;
        }
        // SAFETY: the processor under test passes a `ProcessData` that is
        // valid as VST3 defines it, and that is all this reads and writes.
        unsafe {
            let data = &*data;
            let events = ComRef::from_raw(data.inputEvents).unwrap();
            for index in 0..events.getEventCount() {
                let mut event: Event = std::mem::zeroed();
                events.getEvent(index, &mut event);
                use vst3::Steinberg::Vst::Event_::EventTypes_::{
                    kNoteOffEvent as NOTE_OFF, kNoteOnEvent as NOTE_ON,
                    kPolyPressureEvent as POLY_PRESSURE,
                };
                let (channel, pitch) = match EventTypes::from(event.r#type) {
                    NOTE_ON => {
                        let on = event.__field0.noteOn;
                        (on.channel, on.pitch)
                    }
                    NOTE_OFF => {
                        let off = event.__field0.noteOff;
                        (off.channel, off.pitch)
                    }
                    POLY_PRESSURE => {
                        let pressure = event.__field0.polyPressure;
                        (pressure.channel, pressure.pitch)
                    }
                    other => panic!("unexpected VST3 event {other}"),
                };
                let seen = (event.sampleOffset, event.r#type, channel, pitch);
                self.notes.borrow_mut().push(seen);
            }
            let changes = ComRef::from_raw(data.inputParameterChanges).unwrap();
            for index in 0..changes.getParameterCount() {
                let queue = ComRef::from_raw(changes.getParameterData(index)).unwrap();
                for point in 0..queue.getPointCount() {
                    let (mut offset, mut value) = (0, 0.0);
                    queue.getPoint(point, &mut offset, &mut value);
                    let seen = (queue.getParameterId(), offset, value);
                    self.changes.borrow_mut().push(seen);
                }
            }
            let context = &*data.processContext;
            self.context
                .set((context.state, context.tempo, context.projectTimeSamples));
            if let Some(ring) = self.mirrored.borrow().as_ref() {
                let arrived = ring.borrow().slots();
                self.mirrored_in_process.set(Some(arrived));
            }

            let frames = data.numSamples as usize;
            let channel = |bus: &AudioBusBuffers, index: usize| {
                std::slice::from_raw_parts_mut(*bus.__field0.channelBuffers32.add(index), frames)
            };
            let input = (data.numInputs > 0).then(|| &*data.inputs);
            let output = &*data.outputs;
            for index in 0..output.numChannels as usize {
                let source = input
                    .filter(|bus| bus.numChannels > 0)
                    .map(|bus| channel(bus, index.min(bus.numChannels as usize - 1))[0])
                    .unwrap_or(0.0);
                channel(output, index).fill(source + 1.0 + index as f32);
            }
            let reports = ComRef::from_raw(data.outputParameterChanges).unwrap();
            let mut index = 0;
            let queue = ComRef::from_raw(reports.addParameterData(&99, &mut index)).unwrap();
            queue.addPoint(0, 0.5, &mut index);
        }
        kResultOk
    }
}

struct Bench {
    probe: ComWrapper<Probe>,
    processor: Vst3Processor,
    /// What the plugin's window would send.
    edits: Producer<Change>,
    /// What the controller would be shown.
    mirrored: Rc<RefCell<Consumer<Change>>>,
}

/// A processor activated for blocks of up to 64 frames, with main buses of
/// the given widths and an unused second output bus.
fn bench(in_channels: usize, out_channels: usize) -> Bench {
    bench_with(in_channels, out_channels, true)
}

/// As [`bench`]; `mirror` when the controller is an object of its own.
fn bench_with(in_channels: usize, out_channels: usize, mirror: bool) -> Bench {
    let probe = ComWrapper::new(Probe::default());
    let (edits, from_main) = rtrb::RingBuffer::new(8);
    let (to_main, mirrored) = rtrb::RingBuffer::new(8);
    let mirrored = Rc::new(RefCell::new(mirrored));
    probe.mirrored.replace(Some(mirrored.clone()));
    let mut midi: Box<MidiMap> = Box::new([[kNoParamId; CONTROLLERS]; 16]);
    midi[1][7] = 700;
    midi[1][kPitchBend as usize] = 800;
    midi[1][kAfterTouch as usize] = 900;
    let mut programs = [None; 16];
    programs[2] = Some((1000, 3));
    programs[8] = Some((1001, 0));
    let processor = Vst3Processor::new(Setup {
        processor: probe.to_com_ptr().unwrap(),
        is_midi_effect: false,
        sample_rate: 48_000.0,
        max_frames: 64,
        buses: Buses {
            key: None,
            inputs: usize::from(in_channels > 0),
            outputs: 2,
            in_channels,
            out_channels,
        },
        // Parameter 42 runs from -24 to 24.
        plain: vec![PlainRange {
            id: 42,
            min: -24.0,
            low: 0.0,
            slope: 1.0 / 48.0,
        }],
        midi: Some(midi),
        programs,
        from_main,
        to_main,
        mirror,
    });
    Bench {
        probe,
        processor,
        edits,
        mirrored,
    }
}

/// One block with `input` on the left and right input; returns the output.
fn run(
    processor: &mut Vst3Processor,
    events: &[shm::Event],
    transport: Transport,
    input: [f32; 2],
) -> [Vec<f32>; 2] {
    let frames = transport.frames as usize;
    let (in_left, in_right) = (vec![input[0]; frames], vec![input[1]; frames]);
    let (mut left, mut right) = (vec![9.0; frames], vec![9.0; frames]);
    let mut block = Block {
        transport: &transport,
        events,
        input: [&in_left, &in_right],
        key: [&in_left, &in_right],
        output: [&mut left, &mut right],
    };
    processor.process(&mut block, &mut crate::midi_output::MidiOutput::new());
    [left, right]
}

fn frames(frames: u32) -> Transport {
    Transport {
        frames,
        ..Transport::default()
    }
}

fn silent(output: [Vec<f32>; 2]) -> bool {
    output.iter().flatten().all(|&sample| sample == 0.0)
}

#[test]
fn a_block_reaches_the_plugin_as_notes_changes_context_and_audio() {
    let mut b = bench(2, 2);
    b.edits.push((5, 0.25)).unwrap();
    let events = [
        event(EV_NOTE_ON, 3, 2, 69, 0, 0.8),
        // Plain 12 of -24..24, and a parameter whose range is 0..1.
        event(EV_PARAM, 10, 0, 0, 42, 12.0),
        event(EV_PARAM, 11, 0, 0, 43, 0.3),
        // Controller 7 is mapped on channel 1 only.
        event(EV_CC, 20, 1, 7, 0, 0.5),
        event(EV_CC, 21, 0, 7, 0, 0.5),
        event(EV_PITCH_BEND, 30, 1, 0, 0, -1.0),
        // Past the block: moved to its last frame.
        event(EV_NOTE_OFF, 200, 2, 69, 0, 0.0),
    ];
    let transport = Transport {
        flags: TRANSPORT_PLAYING,
        frames: 64,
        sample_pos: 4800,
        tempo: 120.0,
        beat: 0.2,
        bar_beat: 0.0,
        bar: 0,
        sig_num: 3,
        sig_den: 4,
    };
    let [left, right] = run(&mut b.processor, &events, transport, [0.5, 0.25]);
    assert_eq!(
        *b.probe.notes.borrow(),
        [
            (3, kNoteOnEvent as u16, 2, 69),
            (63, kNoteOffEvent as u16, 2, 69)
        ]
    );
    // The edit from the plugin's window comes first, at the block start.
    assert_eq!(
        *b.probe.changes.borrow(),
        [
            (5, 0, 0.25),
            (42, 10, 0.75),
            (43, 11, 0.3),
            (700, 20, 0.5),
            (800, 30, 0.0)
        ]
    );
    let all = kPlaying | kTempoValid | kTimeSigValid | kProjectTimeMusicValid | kBarPositionValid;
    assert_eq!(b.probe.context.get(), (all, 120.0, 4800));
    assert!(left.iter().all(|&s| s == 1.5) && right.iter().all(|&s| s == 2.25));
    // The controller is shown automation and the processor's report, not
    // its own edit again, and only once the block is done.
    assert_eq!(b.probe.mirrored_in_process.get(), Some(0));
    let mut ring = b.mirrored.borrow_mut();
    let mirrored: Vec<Change> = std::iter::from_fn(|| ring.pop().ok()).collect();
    drop(ring);
    assert_eq!(mirrored, [(42, 0.75), (43, 0.3), (99, 0.5)]);

    // Stopped, without tempo and signature: only what is known is valid.
    run(&mut b.processor, &[], frames(64), [0.0, 0.0]);
    let known = kProjectTimeMusicValid | kBarPositionValid;
    assert_eq!(b.probe.context.get().0, known);
}

#[test]
fn pressure_and_program_changes_follow_their_channel_and_sample_offset() {
    let mut b = bench(0, 2);
    let events = [
        event(EV_CHANNEL_PRESSURE, 1, 0, 0, 0, 0.6), // unmapped
        event(EV_CHANNEL_PRESSURE, 2, 1, 0, 0, 0.75),
        event(EV_POLY_PRESSURE, 3, 5, 64, 0, 0.5),
        event(EV_POLY_PRESSURE, 3, 5, 65, 0, 0.25),
        event(EV_PROGRAM_CHANGE, 4, 1, 0, 0, 1.0), // unmapped
        event(EV_PROGRAM_CHANGE, 5, 2, 0, 0, 4.0), // four programs: 0..3
        event(EV_PROGRAM_CHANGE, 6, 2, 0, 0, -1.0),
        event(EV_PROGRAM_CHANGE, 7, 2, 0, 0, 1.5),
        event(EV_PROGRAM_CHANGE, 8, 2, 0, 0, 1.0),
        event(EV_PROGRAM_CHANGE, 9, 8, 0, 0, 0.0), // single program
        event(EV_CHANNEL_PRESSURE, 80, 1, 0, 0, 2.0),
    ];
    run(&mut b.processor, &events, frames(64), [0.0, 0.0]);
    assert_eq!(
        *b.probe.changes.borrow(),
        [
            (900, 2, 0.75),
            (900, 63, 1.0),
            (1000, 8, 1.0 / 3.0),
            (1001, 9, 0.0)
        ]
    );
    assert_eq!(
        *b.probe.notes.borrow(),
        [
            (3, kPolyPressureEvent as u16, 5, 64),
            (3, kPolyPressureEvent as u16, 5, 65)
        ]
    );
    for (event, expected) in b.processor.events.events.iter().zip([0.5, 0.25]) {
        // SAFETY: the two event tags were read by the probe above.
        let pressure = unsafe { event.get().__field0.polyPressure };
        assert_eq!((pressure.pressure, pressure.noteId), (expected, -1));
    }
}

#[test]
fn a_full_block_of_pressure_keeps_every_point_and_its_order_across_queues() {
    let mut b = bench(0, 2);
    b.edits.push((900, 0.25)).unwrap();
    // Two changes per frame, mostly to the same pressure mapping, with
    // other parameter points interleaved in the same block.
    let events: Vec<_> = (0..MAX_STAGE_EVENTS)
        .map(|i| {
            let (kind, key) = if i % 7 == 0 {
                (EV_CC, 7)
            } else {
                (EV_CHANNEL_PRESSURE, 0)
            };
            event(kind, (i / 2) as u32, 1, key, 0, (i % 128) as f64 / 127.0)
        })
        .collect();
    b.processor.fill_events(&events, MAX_STAGE_EVENTS / 2);
    let list: ComPtr<IParameterChanges> = b.processor.changes.to_com_ptr().unwrap();
    // SAFETY: the list and both queues are live, and the out-pointers are locals.
    unsafe {
        assert_eq!(list.getParameterCount(), 2);
        for (index, id, kind) in [(0, 900, EV_CHANNEL_PRESSURE), (1, 700, EV_CC)] {
            let queue = ComRef::from_raw(list.getParameterData(index)).unwrap();
            assert_eq!(queue.getParameterId(), id);
            let mut expected = Vec::new();
            if id == 900 {
                expected.push((0, 0.25)); // editor edit is still first
            }
            expected.extend(
                events
                    .iter()
                    .filter(|e| e.kind == kind)
                    .map(|e| (e.offset as i32, e.value)),
            );
            assert_eq!(queue.getPointCount() as usize, expected.len());
            for (i, expected) in expected.into_iter().enumerate() {
                let (mut offset, mut value) = (-1, -1.0);
                assert_eq!(queue.getPoint(i as i32, &mut offset, &mut value), kResultOk);
                assert_eq!((offset, value), expected);
            }
        }
    }
}

#[test]
fn a_controller_that_is_the_processor_is_not_told_what_it_did() {
    let mut b = bench_with(0, 2, false);
    let events = [event(EV_PARAM, 10, 0, 0, 43, 0.3)];
    run(&mut b.processor, &events, frames(64), [0.0, 0.0]);
    assert_eq!(*b.probe.changes.borrow(), [(43, 10, 0.3)]);
    assert!(b.mirrored.borrow_mut().pop().is_err());
}

#[test]
fn a_refused_or_oversized_block_is_silence() {
    let mut b = bench(0, 2);
    b.processor.prime();
    let [left, right] = run(&mut b.processor, &[], frames(64), [0.5, 0.5]);
    // An instrument is not fed the chain's input.
    assert!(left.iter().all(|&s| s == 1.0) && right.iter().all(|&s| s == 2.0));
    b.probe.fail.set(true);
    assert!(silent(run(&mut b.processor, &[], frames(64), [0.5, 0.5])));
    b.probe.fail.set(false);
    // More frames than the plugin was activated for never reach it.
    b.probe.context.set((0, 0.0, -1));
    assert!(silent(run(&mut b.processor, &[], frames(65), [0.5, 0.5])));
    assert_eq!(b.probe.context.get().2, -1);
    // Nor does a block for a plugin without audio output.
    let mut b = bench(0, 0);
    b.probe.context.set((0, 0.0, -1));
    assert!(silent(run(&mut b.processor, &[], frames(64), [0.5, 0.5])));
    assert_eq!(b.probe.context.get().2, -1);
}

#[test]
fn mono_buses_get_the_mix_and_fill_both_channels() {
    let mut b = bench(1, 1);
    let [left, right] = run(&mut b.processor, &[], frames(64), [0.5, 0.25]);
    assert!(left.iter().all(|&s| s == 1.375) && left == right);
    // Wider than stereo: the chain carries the first two channels.
    let mut b = bench(3, 3);
    let [left, right] = run(&mut b.processor, &[], frames(64), [0.5, 0.25]);
    assert!(left.iter().all(|&s| s == 1.5) && right.iter().all(|&s| s == 2.25));
}

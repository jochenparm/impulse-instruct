// ─── tests/midi_io_tests.rs ──────────────────────────────────────────────────
// MIDI output routing: port names, where note-offs go, and clock mapping.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::midi::io::{Port, find_port, queue_time, route};
use crate::midi::seq::{Addr, Message};
use crate::model::TrackId;
use crate::model::routing::Msg;
use crate::sequencer::render::EventKind;

fn ports() -> Vec<Port> {
    let port = |name: &str, client, port| Port {
        name: name.into(),
        addr: Addr { client, port },
    };
    vec![
        port("Midi Through:Midi Through Port-0", 14, 0),
        port("Surge XT:Surge XT MIDI In", 128, 0),
        port("Surge XT:Second", 128, 1),
    ]
}

#[test]
fn ports_are_found_by_full_name_client_name_or_numbers() {
    let ports = ports();
    let addr = |client, port| Some(Addr { client, port });
    assert_eq!(
        find_port(&ports, "Midi Through:Midi Through Port-0"),
        addr(14, 0)
    );
    assert_eq!(find_port(&ports, "surge xt:second"), addr(128, 1));
    assert_eq!(find_port(&ports, "Surge XT"), addr(128, 0));
    assert_eq!(find_port(&ports, "20:3"), addr(20, 3));
    assert_eq!(find_port(&ports, "Nothing"), None);
}

#[test]
fn a_note_off_follows_its_note_on_even_after_the_output_changed() {
    let mut sounding = HashMap::new();
    let track = TrackId(1);
    let a = Addr {
        client: 14,
        port: 0,
    };
    let b = Addr {
        client: 128,
        port: 0,
    };
    let on = EventKind::NoteOn { pitch: 60, vel: 90 };
    assert_eq!(
        route(&mut sounding, track, on, Some((a, 2))),
        Some((
            a,
            Message::NoteOn {
                channel: 2,
                pitch: 60,
                vel: 90
            }
        ))
    );
    // The track now sends elsewhere; the note still ends where it began.
    let off = EventKind::NoteOff { pitch: 60 };
    assert_eq!(
        route(&mut sounding, track, off, Some((b, 5))),
        Some((
            a,
            Message::NoteOff {
                channel: 2,
                pitch: 60
            }
        ))
    );
    // No note-on was sent: no note-off either.
    assert_eq!(route(&mut sounding, track, off, Some((b, 5))), None);
    // A track without an output sends nothing.
    assert_eq!(route(&mut sounding, track, on, None), None);
}

#[test]
fn a_delayed_old_key_up_spares_the_new_projects_hardware_note() {
    use crate::midi::io::{track_notes_in, track_output};

    let a = Addr {
        client: 20,
        port: 0,
    };
    let b = Addr {
        client: 21,
        port: 0,
    };
    let press = |velocity| Msg::NoteOn {
        channel: 2,
        key: 60,
        velocity,
    };
    let lift = Msg::NoteOff {
        channel: 2,
        key: 60,
        velocity: 0,
    };
    for dest in [b, a] {
        let mut epoch = 7;
        let mut sounding = HashMap::new();
        let mut send = |owner, message, addr| {
            let mut sent = Vec::new();
            if track_notes_in(&mut epoch, &mut sounding, owner, |addr, msg| {
                sent.push((addr, msg))
            }) {
                let kind = EventKind::from_midi(message).unwrap();
                sent.extend(track_output(
                    &mut sounding,
                    TrackId(0),
                    kind,
                    Some((addr, 2)),
                ));
            }
            sent
        };
        assert_eq!(send(7, press(90), a), [(a, press(90))]);
        assert_eq!(send(8, press(75), dest), [(a, lift), (dest, press(75))]);
        assert!(send(7, lift, dest).is_empty());
        assert_eq!(send(8, lift, dest), [(dest, lift)]);
    }
}

#[test]
fn instants_map_onto_queue_time() {
    let now = Instant::now();
    let origin = (now, Duration::from_secs(10));
    assert_eq!(
        queue_time(origin, now + Duration::from_millis(250)),
        Duration::from_millis(10_250)
    );
    assert_eq!(
        queue_time(origin, now - Duration::from_millis(250)),
        Duration::from_millis(9_750)
    );
    assert_eq!(
        queue_time((now, Duration::ZERO), now - Duration::from_secs(1)),
        Duration::ZERO
    );
}

#[test]
fn expressive_midi_keeps_bank_program_and_controller_order_on_the_tracks_output_channel() {
    use crate::sequencer::render::{
        Events, OutEvent, RenderState, compile_playback, render_with_live,
    };
    let cc = |controller, value| Msg::Control {
        channel: 9,
        controller,
        value,
    };
    let program = Msg::Program {
        channel: 9,
        program: 14,
    };
    let bend = Msg::PitchBend {
        channel: 9,
        value: -5789,
    };
    let pressure = Msg::ChannelPressure {
        channel: 9,
        value: 95,
    };
    let poly = Msg::PolyPressure {
        channel: 9,
        key: 67,
        value: 72,
    };
    let on = Msg::NoteOn {
        channel: 9,
        key: 67,
        velocity: 100,
    };
    let input = [on, bend, pressure, program, poly, cc(32, 4), cc(0, 3)];
    let track = TrackId(3);
    let at = |msg| OutEvent {
        frame: 0,
        track,
        kind: EventKind::from_midi(msg).unwrap(),
    };
    let snap = compile_playback(&Default::default(), &Default::default(), None);
    let live = std::iter::once((snap.epoch + 1, at(cc(44, 99)))).chain(
        input
            .into_iter()
            .chain((0..40).map(|v| cc(7, v)))
            .map(|msg| (snap.epoch, at(msg))),
    );
    let mut out = Events::with_capacity(64);
    render_with_live(
        &snap,
        None,
        &mut RenderState::default(),
        64,
        48_000.,
        &mut out,
        live,
    );
    let (mut ring, mut timed) = rtrb::RingBuffer::new(128);
    let now = Instant::now();
    crate::clock::send_midi(&mut ring, &out, now, 48_000., snap.epoch, None);
    let mut sounding = HashMap::new();
    let dest = Addr {
        client: 20,
        port: 1,
    };
    let mut messages = vec![];
    while let Ok(event) = timed.pop() {
        assert_eq!(
            (event.due, event.epoch, event.track),
            (now, snap.epoch, track)
        );
        assert_eq!(
            crate::midi::io::track_output(&mut sounding, track, event.kind, None),
            None
        );
        let (addr, message) =
            crate::midi::io::track_output(&mut sounding, track, event.kind, Some((dest, 4)))
                .unwrap();
        assert_eq!(addr, dest);
        messages.push(message);
    }
    let expected = [cc(0, 3), cc(32, 4), program, bend, pressure, poly]
        .into_iter()
        .chain((0..40).map(|v| cc(7, v)))
        .chain([on])
        .map(|msg| msg.on_channel(4))
        .collect::<Vec<_>>();
    assert_eq!(messages, expected);
    assert_eq!(EventKind::from_midi(Msg::Clock), None);
}

#[test]
fn expressive_flood_leaves_room_for_note_and_pedal_releases() {
    use crate::sequencer::render::{Events, RenderState, compile_playback, render_with_live};
    let track = TrackId(0);
    let kind = |cc, value| {
        EventKind::from_midi(Msg::Control {
            channel: 0,
            controller: cc,
            value,
        })
        .unwrap()
    };
    let on = kind(64, 127);
    let up = kind(64, 0);
    let off = EventKind::NoteOff { pitch: 60 };
    let snap = compile_playback(&Default::default(), &Default::default(), None);
    let (mut input, mut live) = rtrb::RingBuffer::new(16);
    for kind in [on]
        .into_iter()
        .chain((0..127).map(|value| kind(1, value)))
        .chain([up, off])
    {
        crate::midi::io::queue_live(&mut input, snap.epoch, track, kind);
    }
    let mut out = Events::with_capacity(8);
    render_with_live(
        &snap,
        None,
        &mut RenderState::default(),
        64,
        48_000.,
        &mut out,
        std::iter::from_fn(|| live.pop().ok()),
    );
    assert!(out.dropped > 0);
    let (mut ring, mut timed) = rtrb::RingBuffer::new(4);
    crate::clock::send_midi(&mut ring, &out, Instant::now(), 48_000., snap.epoch, None);
    let mut pedal = vec![];
    let mut released = false;
    while let Ok(e) = timed.pop() {
        match e.kind {
            EventKind::Expression(expression) => {
                if let Msg::Control {
                    controller: 64,
                    value,
                    ..
                } = expression.message()
                {
                    pedal.push(value);
                }
            }
            EventKind::NoteOff { pitch: 60 } => released = true,
            _ => {}
        }
    }
    assert_eq!(pedal, [127, 0]);
    assert!(released);
}

#[test]
fn wheel_resets_get_through_dense_controls_without_crowding_out_key_ups() {
    use crate::sequencer::render::{
        Events, OutEvent, RenderState, compile_playback, render_with_live,
    };
    let snap = compile_playback(&Default::default(), &Default::default(), None);
    let track = TrackId(3);
    let cc = |controller, value| {
        EventKind::from_midi(Msg::Control {
            channel: 0,
            controller,
            value,
        })
        .unwrap()
    };
    let bend = |value| EventKind::from_midi(Msg::PitchBend { channel: 0, value }).unwrap();
    let reset = EventKind::from_live_midi(
        Msg::PitchBend {
            channel: 0,
            value: 0,
        },
        true,
    )
    .unwrap();
    let lifts = [
        EventKind::NoteOff { pitch: 60 },
        EventKind::NoteOff { pitch: 62 },
    ];
    let (mut input, mut live) = rtrb::RingBuffer::new(16);
    let (mut output, mut timed) = rtrb::RingBuffer::new(16);
    let mut block = Events::with_capacity(1);
    for kind in [bend(4096), cc(64, 127)]
        .into_iter()
        .chain(std::iter::repeat_n(cc(1, 25), 10))
        .chain(std::iter::repeat_n(bend(0), 32))
        .chain([cc(64, 0), reset])
        .chain(lifts)
    {
        let track = if kind == bend(0) { TrackId(4) } else { track };
        crate::midi::io::queue_live(&mut input, snap.epoch, track, kind);
        block.clear();
        block.add(OutEvent {
            frame: 0,
            track,
            kind,
        });
        block.sort();
        crate::clock::send_midi(
            &mut output,
            &block,
            Instant::now(),
            48_000.,
            snap.epoch,
            None,
        );
    }

    let mut out = Events::with_capacity(8);
    render_with_live(
        &snap,
        None,
        &mut RenderState::default(),
        64,
        48_000.,
        &mut out,
        std::iter::from_fn(|| live.pop().ok()),
    );
    let rendered = out.as_slice().iter().map(|e| e.kind).collect::<Vec<_>>();
    let wire = std::iter::from_fn(|| timed.pop().ok().map(|e| e.kind)).collect::<Vec<_>>();
    for events in [rendered, wire] {
        assert!(events.contains(&cc(64, 0)));
        assert!(lifts.iter().all(|off| events.contains(off)));
        let bends: Vec<_> = events
            .into_iter()
            .filter(|e| matches!(e, EventKind::Expression(x) if matches!(x.message(), Msg::PitchBend { .. })))
            .collect();
        assert_eq!(bends, [bend(4096), reset]);
    }
}

#[test]
fn a_late_control_release_reaches_only_the_mix_plan_that_held_it() {
    use crate::sequencer::render::{
        Events, OutEvent, RenderState, compile_playback, render_with_live,
    };
    let mut snapshot = compile_playback(&Default::default(), &Default::default(), None);
    snapshot.epoch = 8;
    let cc = |controller, value| Msg::Control {
        channel: 0,
        controller,
        value,
    };
    let bend = |value| Msg::PitchBend { channel: 0, value };
    for plan in [7, 8] {
        let mut out = Events::with_capacity(3);
        out.set_mix_plan(plan);
        let old = [
            cc(64, 127),
            bend(4096),
            cc(64, 0),
            bend(0),
            bend(0),
            cc(123, 0),
        ];
        let live = old.into_iter().enumerate().map(|(index, message)| {
            (
                7,
                OutEvent {
                    frame: 0,
                    track: TrackId(0),
                    kind: EventKind::from_live_midi(message, index == 3).unwrap(),
                },
            )
        });
        render_with_live(
            &snapshot,
            None,
            &mut RenderState::default(),
            64,
            48_000.,
            &mut out,
            live,
        );
        assert!(out.as_slice().is_empty(), "old messages leaked to MIDI out");
        assert_eq!(out.midi_release_reserve(2), 3);
        let events = out.for_mix_plan(plan, snapshot.epoch, None);
        if plan == 7 {
            let expected = [cc(64, 0), bend(0), cc(123, 0)]
                .map(|m| EventKind::from_live_midi(m, true).unwrap());
            assert_eq!(events.iter().map(|e| e.kind).collect::<Vec<_>>(), expected);
        } else {
            assert!(events.is_empty(), "late release cut the replacement");
        }
    }
}

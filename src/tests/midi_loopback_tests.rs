// ─── tests/midi_loopback_tests.rs ────────────────────────────────────────────
// The whole path, from a transaction to notes arriving on a MIDI port:
// conductor, clock, MIDI output, the kernel's queue and the loopback port.
// Needs the ALSA sequencer and its "Midi Through" port (snd-seq-dummy):
//   cargo test midi_loopback -- --ignored --nocapture

use std::time::{Duration, Instant};

use alsa::seq::{
    Addr, ClientIter, EvNote, EventType, PortCap, PortInfo, PortSubscribe, PortSubscribeIter,
    PortType, QuerySubsType, Seq,
};

use crate::command::{At, Author, Command, NoteSpec, Session, Transaction};
use crate::model::TrackId;

const THROUGH: &str = "Midi Through:Midi Through Port-0";

/// A client listening on Midi Through port 0, stamping arrivals with its
/// own queue's real time.
fn listen() -> (Seq, Addr, Addr) {
    let seq = Seq::open(None, None, false).expect("ALSA sequencer");
    seq.set_client_name(c"km loopback test").unwrap();
    let through = ClientIter::new(&seq)
        .find(|c| c.get_name().is_ok_and(|n| n == "Midi Through"))
        .expect("Midi Through (snd-seq-dummy)");
    let through = Addr {
        client: through.get_client(),
        port: 0,
    };
    assert!(
        PortSubscribeIter::new(&seq, through, QuerySubsType::READ)
            .next()
            .is_none(),
        "something listens on Midi Through port 0; not sending test notes there"
    );
    let queue = seq.alloc_named_queue(c"km loopback test").unwrap();
    seq.control_queue(queue, EventType::Start, 0, None).unwrap();
    seq.drain_output().unwrap();
    let mut input = PortInfo::empty().unwrap();
    input.set_name(c"in");
    input.set_capability(PortCap::WRITE | PortCap::SUBS_WRITE);
    input.set_type(PortType::MIDI_GENERIC | PortType::APPLICATION);
    input.set_timestamping(true);
    input.set_timestamp_real(true);
    input.set_timestamp_queue(queue);
    seq.create_port(&input).unwrap();
    let me = Addr {
        client: seq.client_id().unwrap(),
        port: input.get_port(),
    };
    let sub = PortSubscribe::empty().unwrap();
    sub.set_sender(through);
    sub.set_dest(me);
    seq.subscribe_port(&sub).unwrap();
    (seq, through, me)
}

#[test]
#[ignore = "needs the ALSA sequencer and its Midi Through port"]
fn midi_loopback_notes_keep_time_within_a_millisecond() {
    let (seq, through, me) = listen();
    let (handle, ports, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let (to_midi, from_clock) = rtrb::RingBuffer::new(4096);
    crate::clock::spawn(ports, handle.shared().clone(), to_midi);
    crate::midi::io::spawn(from_clock, handle.clone());

    // Sixteen sixteenths at 120 BPM: one every 125 ms, pitches 60..76.
    let notes = (0..16)
        .map(|i| NoteSpec {
            start: i * 240,
            len: 120,
            pitch: 60 + i as u8,
            vel: Some(100),
            prob: None,
            ratchet: None,
            cond: None,
        })
        .collect();
    let setup = Transaction {
        author: Author::User,
        label: "loopback".into(),
        at: At::Now,
        cmds: vec![
            Command::AddTrack {
                name: "Out".into(),
                role: None,
            },
            Command::SetMidiOut {
                track: TrackId(0),
                port: Some(THROUGH.into()),
                channel: Some(0),
            },
            Command::AddClip {
                track: TrackId(0),
                name: None,
                bars: None,
                notes: Some(notes),
                launch: Some(true),
            },
            Command::Play,
        ],
    };
    handle
        .submit(setup)
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();

    let mut ons: Vec<(Duration, u8)> = Vec::new();
    let mut offs = 0;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut input = seq.input();
    while ons.len() < 20 && Instant::now() < deadline {
        if input.event_input_pending(true).unwrap_or(0) == 0 {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        let ev = input.event_input().unwrap();
        let (Some(note), Some(at)) = (ev.get_data::<EvNote>(), ev.get_time()) else {
            continue;
        };
        match ev.get_type() {
            EventType::Noteon if note.velocity > 0 => ons.push((at, note.note)),
            EventType::Noteoff | EventType::Noteon => offs += 1,
            _ => {}
        }
    }
    handle.user("Stop", Command::Stop);
    super::wait_until("the clock to stop", Duration::from_secs(2), || {
        !handle.clock().0
    });
    seq.unsubscribe_port(through, me).unwrap();

    assert!(ons.len() >= 20, "only {} notes arrived", ons.len());
    assert!(offs >= 19, "only {offs} note-offs arrived");
    let pitches: Vec<u8> = ons.iter().map(|o| o.1).collect();
    assert_eq!(
        &pitches[..17],
        &(60..76).chain([60]).collect::<Vec<u8>>()[..]
    );
    let worst = ons
        .windows(2)
        .map(|w| (w[1].0.as_secs_f64() - w[0].0.as_secs_f64() - 0.125).abs())
        .fold(0.0, f64::max);
    println!(
        "{} notes, worst deviation from 125 ms: {:.0} µs",
        ons.len(),
        worst * 1e6
    );
    assert!(worst <= 0.001, "worst deviation {:.0} µs", worst * 1e6);
}

#[test]
#[ignore = "needs the ALSA sequencer"]
fn midi_loopback_port_scans_do_not_retransmit_a_held_step() {
    use crate::midi::seq::{Client, Input};
    use crate::model::routing::Msg;
    use serde_json::json;

    let peer = Client::open("km held step").unwrap();
    let (handle, ports, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let (to_midi, events) = rtrb::RingBuffer::new(4096);
    crate::clock::spawn(ports, handle.shared().clone(), to_midi);
    crate::midi::io::spawn(events, handle.clone());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !handle
        .shared()
        .routing()
        .ports
        .iter()
        .any(|p| p.name == "km held step:in")
    {
        assert!(Instant::now() < deadline, "MIDI port unavailable");
        std::thread::sleep(Duration::from_millis(2));
    }
    let cmds = [
        json!({"cmd":"add_track", "name":"Steps"}),
        json!({"cmd":"set_midi_out", "track":0, "port":"km held step:in", "channel":0}),
        json!({"cmd":"set_modulator","track":0,"target":{"kind":"cc","controller":74},
            "modulator":{"shape":"step","steps":[0,1],"period_ticks":240,"min":10,"max":110}}),
        json!({"cmd":"play"}),
    ]
    .into_iter()
    .map(|c| serde_json::from_value(c).unwrap())
    .collect();
    handle
        .submit(Transaction {
            author: Author::User,
            label: "Steps".into(),
            at: At::Now,
            cmds,
        })
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    let mut heard = Vec::new();
    while heard.len() < 4 {
        assert!(Instant::now() < deadline, "received {heard:?}");
        if let Some(Input::Midi {
            msg:
                Msg::Control {
                    controller: 74,
                    value,
                    ..
                },
            ..
        }) = peer.read()
        {
            heard.push(value);
            crate::midi::io::scan_ports(None).unwrap();
        } else {
            peer.wait(Duration::from_millis(2));
        }
    }
    handle.user("Stop", Command::Stop);
    assert_eq!(heard, [10, 110, 10, 110]);
}

#[test]
#[ignore = "needs the ALSA sequencer"]
fn midi_loopback_a_long_sysex_is_read_as_far_as_the_monitor_shows_it() {
    use crate::midi::monitor::SYSEX_SHOWN;
    use crate::midi::seq::{Addr as Port, Client, Input};

    let sender = Client::open("km sysex out").unwrap();
    let receiver = Client::open("km sysex in").unwrap();
    let to = Port {
        client: receiver.client(),
        port: receiver.input_port(),
    };
    // A patch dump far longer than the monitor keeps.
    let mut dump = vec![0xF0];
    dump.extend((0..598u32).map(|i| (i % 128) as u8));
    dump.push(0xF7);
    sender.send_sysex(to, &dump).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        assert!(Instant::now() < deadline, "no SysEx arrived");
        receiver.wait(Duration::from_millis(10));
        if let Some(Input::SysEx { bytes, len, .. }) = receiver.read() {
            assert_eq!(len, dump.len());
            assert_eq!(bytes, dump[..SYSEX_SHOWN]);
            break;
        }
    }
}

#[test]
#[ignore = "needs the ALSA sequencer"]
fn midi_loopback_track_pedals_retire_on_the_original_output() {
    use crate::clock::Timed;
    use crate::midi::seq::{Client, Input};
    use crate::model::routing::Msg;
    use crate::sequencer::render::EventKind;

    let peer = Client::open("km track pedals").unwrap();
    let a = peer.input_port();
    let b = peer.create_port("B").unwrap();
    let track = TrackId(0);
    let (handle, _clock, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let (mut tx, rx) = rtrb::RingBuffer::new(32);
    let edit = |cmds| {
        handle
            .submit(Transaction {
                author: Author::User,
                label: "outputs".into(),
                at: At::Now,
                cmds,
            })
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
    };
    let output = |port, channel| Command::SetMidiOut {
        track,
        channel: Some(channel),
        port: Some(format!("{}:{port}", peer.client())),
    };
    edit(vec![
        Command::AddTrack {
            name: "keys".into(),
            role: None,
        },
        output(a, 2),
    ]);
    crate::midi::io::spawn(rx, handle.clone());
    let cc = |channel, controller, value| Msg::Control {
        channel,
        controller,
        value,
    };
    let on = |channel, key| Msg::NoteOn {
        channel,
        key,
        velocity: 90,
    };
    let off = |channel, key| Msg::NoteOff {
        channel,
        key,
        velocity: 0,
    };
    let mut play = |due, msg| {
        tx.push(Timed {
            epoch: 0,
            track,
            due,
            kind: EventKind::from_midi(msg).unwrap(),
        })
        .unwrap();
    };
    let hear = || {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            assert!(Instant::now() < deadline, "no track MIDI arrived");
            if let Some(Input::Midi { at, msg, .. }) = peer.read() {
                return (at, msg);
            }
            peer.wait(Duration::from_millis(1));
        }
    };

    play(Instant::now(), on(0, 60));
    play(Instant::now(), on(0, 61));
    play(Instant::now(), cc(0, 64, 105));
    play(Instant::now(), cc(0, 66, 127));
    assert_eq!(hear(), (a, on(2, 60)));
    assert_eq!(hear(), (a, on(2, 61)));
    assert_eq!(hear(), (a, cc(2, 64, 105)));
    assert_eq!(hear(), (a, cc(2, 66, 127)));

    edit(vec![output(b, 5)]);
    assert_eq!(hear(), (a, cc(2, 64, 0)));
    assert_eq!(hear(), (a, cc(2, 66, 0)));
    play(Instant::now(), cc(0, 64, 12));
    play(Instant::now(), cc(0, 66, 0));
    play(Instant::now(), off(0, 60));
    assert_eq!(hear(), (a, off(2, 60)));

    // Both an up already queued to B and releases still to come must miss its replacement.
    play(Instant::now(), on(0, 62));
    play(Instant::now(), cc(0, 64, 100));
    play(Instant::now(), cc(0, 66, 127));
    let queued = Instant::now() + Duration::from_millis(500);
    play(queued, cc(0, 64, 0));
    play(queued, off(0, 61));
    play(Instant::now(), cc(0, 1, 23));
    assert_eq!(hear(), (b, on(5, 62)));
    assert_eq!(hear(), (b, cc(5, 64, 100)));
    assert_eq!(hear(), (b, cc(5, 66, 127)));
    assert_eq!(hear(), (b, cc(5, 1, 23)));
    peer.delete_port(b).unwrap();
    assert_eq!(peer.create_port("replacement").unwrap(), b);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !handle
        .shared()
        .routing()
        .ports
        .iter()
        .any(|p| p.name == "km track pedals:replacement")
    {
        assert!(Instant::now() < deadline, "replacement port undiscovered");
        std::thread::sleep(Duration::from_millis(2));
    }
    play(Instant::now(), off(0, 62));
    play(Instant::now(), cc(0, 66, 0));
    play(queued + Duration::from_millis(10), cc(0, 1, 24));
    assert_eq!(hear(), (a, off(2, 61)));
    assert_eq!(hear(), (b, cc(5, 1, 24)));
}

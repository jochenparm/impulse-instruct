// ─── tests/midi_thru_tests.rs ────────────────────────────────────────────────
// Routes end to end through the ALSA sequencer with the song stopped: a
// studio route whose ports appear only after it was made, and a project
// route from one of Kapellmeister's virtual ports.  Needs the sequencer:
//   cargo test midi_thru -- --ignored

use std::time::{Duration, Instant};

use alsa::seq::{Addr, EvNote, Event, EventType, PortCap, PortIter, PortType, Seq};

use crate::command::{At, Author, Command, Session, Transaction};
use crate::conductor::Shared;
use crate::midi::studio;
use crate::model::routing::{Action, Endpoint, Match, Route, RouteId, Rule};

/// These tests run one at a time: learning listens to every port, so
/// another test's MIDI would reach it.
static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn alone() -> std::sync::MutexGuard<'static, ()> {
    ALONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn rule(action: Action) -> Vec<Rule> {
    vec![Rule {
        when: Match::default(),
        then: vec![action],
    }]
}

fn wait_for(shared: &Shared, what: &str, ok: impl Fn(&crate::midi::router::RouterStatus) -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    while !ok(&shared.routing()) {
        assert!(Instant::now() < until, "no {what}: {:?}", shared.routing());
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The next note-on or note-off arriving at the test client: (channel,
/// key, velocity), velocity 0 for a note-off.
fn next_note(seq: &Seq) -> (u8, u8, u8) {
    let until = Instant::now() + Duration::from_secs(2);
    let mut input = seq.input();
    loop {
        assert!(Instant::now() < until, "no note arrived");
        if input.event_input_pending(true).unwrap_or(0) == 0 {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        let ev = input.event_input().unwrap();
        let Some(note) = ev.get_data::<EvNote>() else {
            continue;
        };
        match ev.get_type() {
            EventType::Noteon => return (note.channel, note.note, note.velocity),
            EventType::Noteoff => return (note.channel, note.note, 0),
            _ => {}
        }
    }
}

fn send_note(seq: &Seq, from: i32, to: Option<Addr>, key: u8, velocity: u8) {
    let kind = match velocity {
        0 => EventType::Noteoff,
        _ => EventType::Noteon,
    };
    let note = EvNote {
        channel: 0,
        note: key,
        velocity,
        off_velocity: 0,
        duration: 0,
    };
    let mut ev = Event::new(kind, &note);
    ev.set_source(from);
    match to {
        Some(addr) => ev.set_dest(addr),
        None => ev.set_subs(),
    }
    ev.set_direct();
    seq.event_output_direct(&mut ev).unwrap();
}

#[test]
#[ignore = "needs the ALSA sequencer"]
fn midi_thru_runs_routes_with_the_song_stopped_and_follows_new_ports() {
    let _alone = alone();
    let (handle, _clock, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let shared = handle.shared().clone();
    let port = |name: &str| Endpoint::Port { name: name.into() };
    let octave_up = Route {
        id: RouteId(0),
        from: port("km thru test:source"),
        to: port("km thru test:sink"),
        rules: rule(Action::Transpose { semitones: 12 }),
        enabled: true,
    };
    studio::update(&shared, vec![octave_up]).unwrap();
    let (_events, from_clock) = rtrb::RingBuffer::new(16);
    crate::midi::io::spawn(from_clock, handle.clone());
    wait_for(&shared, "waiting studio route", |s| {
        s.client.is_some() && s.routes.first().is_some_and(|r| r.missing.len() == 2)
    });

    // The ports appear after the route was made.
    let seq = Seq::open(None, None, false).expect("ALSA sequencer");
    seq.set_client_name(c"km thru test").unwrap();
    let kind = PortType::MIDI_GENERIC | PortType::APPLICATION;
    let source = seq
        .create_simple_port(c"source", PortCap::READ | PortCap::SUBS_READ, kind)
        .unwrap();
    let sink = seq
        .create_simple_port(c"sink", PortCap::WRITE | PortCap::SUBS_WRITE, kind)
        .unwrap();
    wait_for(&shared, "live studio route", |s| s.routes[0].live);
    assert!(!handle.view().session.perf.playing, "the song is stopped");

    send_note(&seq, source, None, 60, 100);
    assert_eq!(next_note(&seq), (0, 72, 100));
    // Replace the source immediately, reusing its address before waiting for
    // any notification. The old note must end and the new port must be wired.
    seq.delete_port(source).unwrap();
    let replacement = seq
        .create_simple_port(c"source", PortCap::READ | PortCap::SUBS_READ, kind)
        .unwrap();
    assert_eq!(source, replacement);
    assert_eq!(next_note(&seq), (0, 72, 0));
    let source_addr = Addr {
        client: seq.client_id().unwrap(),
        port: replacement,
    };
    wait_for(&shared, "replacement source subscription", |s| {
        alsa::seq::PortSubscribeIter::new(&seq, source_addr, alsa::seq::QuerySubsType::READ)
            .any(|sub| Some(sub.get_dest().client) == s.client)
    });
    send_note(&seq, replacement, None, 62, 90);
    assert_eq!(next_note(&seq), (0, 74, 90));
    send_note(&seq, replacement, None, 62, 0);
    assert_eq!(next_note(&seq), (0, 74, 0));

    let add = Command::AddRoute {
        from: Endpoint::Virtual {
            name: "km thru in".into(),
        },
        to: port("km thru test:sink"),
        rules: Some(rule(Action::Channel { channel: 3 })),
    };
    let tx = Transaction {
        author: Author::User,
        label: "route".into(),
        at: At::Now,
        cmds: vec![add],
    };
    handle
        .submit(tx)
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    wait_for(&shared, "live project route", |s| {
        s.routes.iter().any(|r| !r.studio && r.live)
    });
    let ours = shared.routing().client.unwrap();
    let virtual_port = PortIter::new(&seq, ours)
        .find(|p| p.get_name().is_ok_and(|n| n == "km thru in"))
        .expect("the virtual port");
    let to_virtual = Addr {
        client: ours,
        port: virtual_port.get_port(),
    };
    send_note(&seq, source, Some(to_virtual), 64, 90);
    assert_eq!(next_note(&seq), (3, 64, 90));

    // The ports go: the routes wait for them again.
    seq.delete_port(source).unwrap();
    seq.delete_port(sink).unwrap();
    wait_for(&shared, "waiting routes", |s| {
        s.routes.iter().all(|r| !r.live)
    });
}

/// Every note and controller message arriving at the test client within
/// `wait`: (channel, key or controller, velocity or value), velocity 0 for
/// a note-off.
fn arrivals(seq: &Seq, wait: Duration) -> Vec<(u8, u8, u8)> {
    use alsa::seq::EvCtrl;
    let until = Instant::now() + wait;
    let mut input = seq.input();
    let mut got = Vec::new();
    while Instant::now() < until {
        if input.event_input_pending(true).unwrap_or(0) == 0 {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        let ev = input.event_input().unwrap();
        match ev.get_type() {
            EventType::Noteon | EventType::Noteoff => {
                let n = ev.get_data::<EvNote>().unwrap();
                let velocity = if ev.get_type() == EventType::Noteon {
                    n.velocity
                } else {
                    0
                };
                got.push((n.channel, n.note, velocity));
            }
            EventType::Controller => {
                let c = ev.get_data::<EvCtrl>().unwrap();
                got.push((c.channel, c.param as u8, c.value as u8));
            }
            _ => {}
        }
    }
    got
}

#[test]
#[ignore = "needs the ALSA sequencer"]
fn midi_thru_injects_into_routes_and_panic_ends_what_they_hold() {
    let _alone = alone();
    use crate::midi::io::MidiRequest;
    use crate::model::routing::Msg;
    let (handle, _clock, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let shared = handle.shared().clone();
    let seq = Seq::open(None, None, false).expect("ALSA sequencer");
    seq.set_client_name(c"km inject test").unwrap();
    let kind = PortType::MIDI_GENERIC | PortType::APPLICATION;
    seq.create_simple_port(c"sink", PortCap::WRITE | PortCap::SUBS_WRITE, kind)
        .unwrap();
    let keys = Endpoint::Virtual {
        name: "km inject keys".into(),
    };
    let sink = Endpoint::Port {
        name: "km inject test:sink".into(),
    };
    let up_one = Route {
        id: RouteId(0),
        from: keys.clone(),
        to: sink.clone(),
        rules: rule(Action::Transpose { semitones: 1 }),
        enabled: true,
    };
    studio::update(&shared, vec![up_one]).unwrap();
    let (_events, from_clock) = rtrb::RingBuffer::new(16);
    crate::midi::io::spawn(from_clock, handle.clone());
    wait_for(&shared, "live route", |s| {
        s.routes.first().is_some_and(|r| r.live)
    });

    let note = |key| Msg::NoteOn {
        channel: 2,
        key,
        velocity: 99,
    };
    let arrive = MidiRequest::Arrive {
        from: keys,
        msgs: vec![note(60)],
        at: None,
    };
    shared.midi(arrive).unwrap();
    assert_eq!(next_note(&seq), (2, 61, 99));
    shared
        .midi(MidiRequest::Send {
            to: sink,
            msgs: vec![note(70)],
        })
        .unwrap();
    assert_eq!(next_note(&seq), (2, 70, 99));

    shared.midi(MidiRequest::Panic).unwrap();
    let got = arrivals(&seq, Duration::from_millis(300));
    assert_eq!(got.first(), Some(&(2, 61, 0)), "the held note ends first");
    for channel in 0..16 {
        for controller in [120, 123, 64] {
            assert!(
                got.contains(&(channel, controller, 0)),
                "{channel}/{controller}: {got:?}"
            );
        }
    }
    let records = shared.monitor.since(0, &Default::default(), 100);
    let ins = records
        .iter()
        .filter(|r| r.dir == crate::midi::monitor::Dir::In)
        .count();
    assert_eq!(ins, 1, "the injected note, as it arrived");
}

#[test]
#[ignore = "needs the ALSA sequencer"]
fn midi_thru_plays_a_port_into_a_track() {
    let _alone = alone();
    use crate::midi::monitor::{Dir, TRACK_CLIENT};
    use crate::model::TrackId;
    use crate::sequencer::render::EventKind;
    let (handle, mut clock, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let shared = handle.shared().clone();
    let route = Command::AddRoute {
        from: Endpoint::Port {
            name: "km live test:keys".into(),
        },
        to: Endpoint::Track { track: TrackId(0) },
        rules: None,
    };
    let add = Command::AddTrack {
        name: "Lead".into(),
        role: None,
    };
    let tx = Transaction {
        author: Author::User,
        label: "live".into(),
        at: At::Now,
        cmds: vec![add, route],
    };
    handle
        .submit(tx)
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    let seq = Seq::open(None, None, false).expect("ALSA sequencer");
    seq.set_client_name(c"km live test").unwrap();
    let kind = PortType::MIDI_GENERIC | PortType::APPLICATION;
    let keys = seq
        .create_simple_port(c"keys", PortCap::READ | PortCap::SUBS_READ, kind)
        .unwrap();
    let (_events, from_clock) = rtrb::RingBuffer::new(16);
    crate::midi::io::spawn(from_clock, handle.clone());
    wait_for(&shared, "live route to the track", |s| {
        s.routes.first().is_some_and(|r| r.live)
    });

    send_note(&seq, keys, None, 60, 100);
    let until = Instant::now() + Duration::from_secs(2);
    let note = loop {
        if let Ok((epoch, note)) = clock.live.pop() {
            assert_eq!(epoch, handle.view().epoch());
            break note;
        }
        assert!(Instant::now() < until, "no live note");
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(note.track, TrackId(0));
    assert_eq!(
        note.kind,
        EventKind::NoteOn {
            pitch: 60,
            vel: 100
        }
    );
    std::thread::sleep(Duration::from_millis(20));
    let records = shared.monitor.since(0, &Default::default(), 100);
    let to_track = records
        .iter()
        .any(|r| r.dir == Dir::Out && (r.client, r.port) == (TRACK_CLIENT, 0));
    assert!(to_track, "{records:?}");
}

#[test]
#[ignore = "needs the ALSA sequencer"]
fn midi_thru_records_notes_on_the_ticks_they_were_played() {
    let _alone = alone();
    use crate::conductor::Anchor;
    use crate::midi::io::MidiRequest;
    use crate::model::routing::Msg;
    use crate::model::{MidiLane, MidiPoint, MidiShape, TrackId};
    use crate::sequencer::render::EventKind;
    let (handle, mut clock, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let shared = handle.shared().clone();
    let submit = |cmds: Vec<Command>| {
        let tx = Transaction {
            author: Author::User,
            label: "record".into(),
            at: At::Now,
            cmds,
        };
        let done = handle.submit(tx).recv_timeout(Duration::from_secs(2));
        done.unwrap().unwrap();
    };
    let keys = Endpoint::Virtual {
        name: "km record keys".into(),
    };
    submit(vec![
        Command::AddTrack {
            name: "Lead".into(),
            role: None,
        },
        Command::AddRoute {
            from: keys.clone(),
            to: Endpoint::Track { track: TrackId(0) },
            rules: None,
        },
        Command::Record {
            track: Some(TrackId(0)),
        },
    ]);
    let (_events, from_clock) = rtrb::RingBuffer::new(16);
    // Let Play land after the worker sampled the stopped transport but
    // before it drains the first input. Do not subscribe to real keyboards.
    let (scanning, entered) = crossbeam_channel::bounded(1);
    let (resume, wait) = crossbeam_channel::bounded(1);
    let mut first = Some(scanning);
    crate::midi::io::spawn_with_ports(from_clock, handle.clone(), move |_| {
        if let Some(scanning) = first.take() {
            scanning.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        Ok(Vec::new())
    });
    entered.recv_timeout(Duration::from_secs(5)).unwrap();

    // No engine here: the song is anchored by hand, bar 1 heard from t0.
    let t0 = Instant::now() + Duration::from_millis(100);
    shared.clock.set_anchor(Anchor {
        at: t0,
        tick: 0.0,
        rate: 1_920.0,
        end: None,
    });
    submit(vec![Command::Play]);
    let pending = || {
        shared
            .take_pending
            .load(std::sync::atomic::Ordering::Acquire)
    };
    assert!(!pending(), "the worker is still scanning ports");
    let play = |msg: Msg, ms: u64| MidiRequest::Arrive {
        from: keys.clone(),
        msgs: vec![msg],
        at: Some(t0 + Duration::from_millis(ms)),
    };
    let (on, off) = (
        |key| Msg::NoteOn {
            channel: 0,
            key,
            velocity: 100,
        },
        |key| Msg::NoteOff {
            channel: 0,
            key,
            velocity: 0,
        },
    );
    let events = [
        (
            Msg::Program {
                channel: 2,
                program: 9,
            },
            125,
        ),
        (
            Msg::Control {
                channel: 1,
                controller: 11,
                value: 96,
            },
            250,
        ),
        (on(60), 500),
        (
            Msg::PolyPressure {
                channel: 0,
                key: 60,
                value: 36,
            },
            625,
        ),
        (off(60), 750),
        (
            Msg::PitchBend {
                channel: 0,
                value: -4096,
            },
            875,
        ),
        (on(64), 1_000),
        (off(64), 1_125),
        (
            Msg::ChannelPressure {
                channel: 3,
                value: 72,
            },
            1_250,
        ),
    ];
    let (first, rest) = events.split_first().unwrap();
    shared.midi(play(first.0, first.1)).unwrap();
    resume.send(()).unwrap();
    wait_for(&shared, "live route", |s| {
        s.routes.first().is_some_and(|r| r.live)
    });
    wait_for(&shared, "armed take", |_| pending());
    for &(msg, ms) in rest {
        shared.midi(play(msg, ms)).unwrap();
    }
    // Stop only after the real router has forwarded the final controller.
    let until = Instant::now() + Duration::from_secs(2);
    for (msg, _) in events {
        let event = loop {
            if let Ok((_, event)) = clock.live.pop() {
                break event;
            }
            assert!(Instant::now() < until, "missing {msg:?}");
            std::thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(event.track, TrackId(0));
        assert_eq!(Some(event.kind), EventKind::from_midi(msg));
    }
    assert!(pending(), "the take holds notes");
    // Stop, and open another project before the MIDI thread can look:
    // the open waits for the take.  A stop leaves the revision as it is.
    let rev = handle.view().session.project.rev;
    handle.send(Transaction {
        author: Author::User,
        label: "record".into(),
        at: At::Now,
        cmds: vec![Command::Stop],
    });
    let (journal, _events) = crossbeam_channel::unbounded();
    let open = handle.open_folder(
        rev,
        Session::default(),
        Vec::new(),
        Author::Api,
        "Open",
        journal,
        None,
    );
    let refused = open.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(refused, Err(crate::conductor::TAKE_PENDING));

    let until = Instant::now() + Duration::from_secs(2);
    let clip = loop {
        let view = handle.view();
        let track = view.session.project.track(TrackId(0)).unwrap();
        if let Some(clip) = track.clips.iter().find(|c| c.name == "Take 1") {
            break clip.clone();
        }
        assert!(Instant::now() < until, "no take");
        std::thread::sleep(Duration::from_millis(5));
    };
    let notes: Vec<(u32, u32, u8, u8)> = clip
        .notes
        .iter()
        .map(|n| (n.start, n.len, n.pitch, n.vel))
        .collect();
    assert_eq!(notes, [(960, 480, 60, 100), (1_920, 240, 64, 100)]);
    assert_eq!(clip.len, 3_840, "one bar");
    for (lane, tick, value) in [
        (MidiLane::Program, 240, 9),
        (MidiLane::Control { controller: 11 }, 480, 96),
        (MidiLane::PolyPressure { key: 60 }, 1_200, 36),
        (MidiLane::PitchBend, 1_680, -4_096),
        (MidiLane::ChannelPressure, 2_400, 72),
    ] {
        assert_eq!(
            clip.midi_lane(lane).collect::<Vec<_>>(),
            [MidiPoint::new(tick, value, MidiShape::Step)]
        );
    }
    while pending() {
        assert!(Instant::now() < until, "the landed take stayed pending");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "needs the ALSA sequencer"]
fn midi_thru_learns_a_controller_and_rides_its_parameter() {
    let _alone = alone();
    use std::sync::Arc;

    use alsa::seq::EvCtrl;
    use km_ipc::wire::ParamInfo;

    use crate::engine::params::Parameters;
    use crate::midi::io::MidiRequest;
    use crate::model::{ParamTarget, TrackId, routing::Msg};
    let (handle, _clock, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let shared = handle.shared().clone();
    let setup = Transaction {
        author: Author::User,
        label: "learn".into(),
        at: At::Now,
        cmds: vec![
            Command::AddTrack {
                name: "Lead".into(),
                role: None,
            },
            Command::SetInstrument {
                track: TrackId(0),
                plugin: Some("clap:test".into()),
            },
        ],
    };
    handle
        .submit(setup)
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    let cutoff = ParamInfo {
        id: 7,
        min: 0.0,
        max: 10.0,
        ..ParamInfo::default()
    };
    let seq = Seq::open(None, None, false).expect("ALSA sequencer");
    seq.set_client_name(c"km learn test").unwrap();
    let kind = PortType::MIDI_GENERIC | PortType::APPLICATION;
    let knobs = seq
        .create_simple_port(
            c"knobs",
            PortCap::READ | PortCap::SUBS_READ | PortCap::WRITE | PortCap::SUBS_WRITE,
            kind,
        )
        .unwrap();
    let (_events, from_clock) = rtrb::RingBuffer::new(16);
    crate::midi::io::spawn(from_clock, handle.clone());
    wait_for(&shared, "the MIDI thread", |s| {
        s.client.is_some() && s.ports.iter().any(|p| p.name == "km learn test:knobs")
    });
    let turn = |value: i32| {
        let ctrl = EvCtrl {
            channel: 1,
            param: 74,
            value,
        };
        let mut ev = Event::new(EventType::Controller, &ctrl);
        ev.set_source(knobs);
        ev.set_subs();
        ev.set_direct();
        seq.event_output_direct(&mut ev).unwrap();
    };

    let target = ParamTarget {
        insert: None,
        id: 7,
    };
    let port = Endpoint::Port {
        name: "km learn test:knobs".into(),
    };
    let learn = |epoch| {
        shared
            .midi(MidiRequest::Learn {
                epoch,
                target: Some(
                    crate::midi::router::LearnTarget::capture(
                        &handle.view().session.project,
                        TrackId(0),
                        target,
                    )
                    .unwrap(),
                ),
            })
            .unwrap();
    };
    let turn_in_queue = |controller| {
        shared
            .midi(MidiRequest::Arrive {
                from: port.clone(),
                msgs: vec![Msg::Control {
                    channel: 1,
                    controller,
                    value: 64,
                }],
                at: None,
            })
            .unwrap();
    };
    // A note delivered back to our port acknowledges all earlier MIDI requests.
    let drain = || {
        shared
            .midi(MidiRequest::Send {
                to: port.clone(),
                msgs: vec![Msg::NoteOn {
                    channel: 0,
                    key: 60,
                    velocity: 100,
                }],
            })
            .unwrap();
        assert_eq!(next_note(&seq), (0, 60, 100));
    };

    let first = handle.view();
    learn(first.epoch());
    drain();
    handle
        .open(first.session.clone(), Vec::new(), Author::Api, "Open B")
        .recv_timeout(Duration::from_secs(2))
        .unwrap();

    // Open retires A's banks. Publish B's as the plugin supervisor would.
    let bank = Arc::new(Parameters::new("clap:test".into(), vec![cutoff.clone()]));
    shared.publish_controls([(TrackId(0), bank.clone())].into_iter());

    turn_in_queue(71); // A's armed learner must not bind B.
    learn(first.epoch()); // A's delayed request must not arm B.
    turn_in_queue(72);
    learn(handle.view().epoch());
    learn(first.epoch()); // Nor may it replace B's current learner.
    drain();
    assert_eq!(
        handle.redo().recv_timeout(Duration::from_secs(2)).unwrap(),
        None
    );
    assert!(handle.view().session.project.bindings.is_empty());

    turn(64);
    let until = Instant::now() + Duration::from_secs(2);
    while handle.view().session.project.bindings.is_empty() {
        assert!(Instant::now() < until, "nothing learned");
        std::thread::sleep(Duration::from_millis(5));
    }
    let binding = handle.view().session.project.bindings[0].clone();
    assert_eq!(binding.from, port);
    assert_eq!(binding.when.channels, Some(vec![1]));
    assert_eq!(binding.target, target);

    let ride = |value, bank: &Parameters, expected| {
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            turn(value);
            if bank.current(7) == Some(expected) {
                break;
            }
            assert!(
                Instant::now() < until,
                "the knob did not ride {}",
                bank.plugin
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    ride(127, &bank, 10.0);

    // Keep the binding and track ID but open a different instrument on that track.
    let mut other = handle.view().session.clone();
    let track = Arc::make_mut(&mut other.project.tracks[0]);
    let replacement = "clap:replacement";
    track.instrument.as_mut().unwrap().plugin = replacement.into();
    handle
        .open(other, Vec::new(), Author::Api, "Open C")
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    let next = Arc::new(Parameters::new(
        replacement.into(),
        vec![ParamInfo {
            value: 5.0,
            ..cutoff
        }],
    ));
    shared.publish_controls([(TrackId(0), next.clone())].into_iter());
    assert_eq!(next.current(7), Some(5.0));
    ride(0, &next, 0.0);
    assert_eq!(bank.current(7), Some(10.0));
}

#[test]
#[ignore = "needs the ALSA sequencer"]
fn midi_open_does_not_finish_the_previous_projects_take_in_the_new_project() {
    use crate::conductor::Anchor;
    use crate::midi::io::MidiRequest;
    use crate::model::{TrackId, routing::Msg};
    use crate::sequencer::render::EventKind;

    let _alone = alone();
    let (handle, mut clock, _) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    let shared = handle.shared();
    let keys = Endpoint::Virtual {
        name: "km project A keys".into(),
    };
    let track = TrackId(0);
    let route = Command::AddRoute {
        from: keys.clone(),
        to: Endpoint::Track { track },
        rules: None,
    };
    let apply = |cmds| {
        handle
            .submit(Transaction {
                author: Author::User,
                label: "setup".into(),
                at: At::Now,
                cmds,
            })
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
    };
    apply(vec![
        Command::AddTrack {
            name: "A".into(),
            role: None,
        },
        route.clone(),
        Command::Record { track: Some(track) },
        Command::Play,
    ]);
    let source_epoch = handle.view().epoch();
    let mut other = handle.view().session.clone();
    std::sync::Arc::make_mut(&mut other.project.tracks[0]).name = "B".into();
    other.project.routes.clear();
    shared.clock.set_anchor(Anchor {
        at: Instant::now(),
        tick: 0.0,
        rate: 1_920.0,
        end: None,
    });
    let (_events, from_clock) = rtrb::RingBuffer::new(16);
    crate::midi::io::spawn_with_ports(from_clock, handle.clone(), |_| Ok(Vec::new()));
    wait_for(shared, "A's recording route", |s| {
        s.routes.first().is_some_and(|r| r.live)
    });
    shared
        .midi(MidiRequest::Arrive {
            from: keys,
            msgs: vec![Msg::NoteOn {
                channel: 0,
                key: 67,
                velocity: 93,
            }],
            at: None,
        })
        .unwrap();
    let mut next_key = || {
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            if let Ok((epoch, event)) = clock.live.pop() {
                return (epoch, event.track, event.kind);
            }
            assert!(Instant::now() < until, "missing routed key");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    assert_eq!(
        next_key(),
        (
            source_epoch,
            track,
            EventKind::NoteOn { pitch: 67, vel: 93 }
        )
    );

    handle
        .open(other, Vec::new(), Author::Api, "Open B")
        .recv_timeout(Duration::from_secs(2))
        .unwrap();

    // Observe two successive MIDI-worker updates after Open, then drain any
    // transaction it sent to the conductor. Open retires A's held key.
    wait_for(shared, "B's empty routing table", |s| s.routes.is_empty());
    assert_eq!(
        next_key(),
        (source_epoch, track, EventKind::NoteOff { pitch: 67 })
    );
    apply(vec![route]);
    wait_for(shared, "B's new route", |s| {
        s.routes.first().is_some_and(|r| r.live)
    });
    assert_eq!(
        handle.redo().recv_timeout(Duration::from_secs(2)).unwrap(),
        None
    );

    let view = handle.view();
    let b = view.session.project.track(track).unwrap();
    assert_eq!(b.name, "B");
    assert!(
        b.clips.is_empty(),
        "A's recorded take entered B: {:?}",
        b.clips
    );
}

use std::time::{Duration, Instant};

use crate::conductor::{self, Anchor, ClockMsg, ClockSource};
use crate::midi::clock_sync::{Follower, Motion, Sender};
use crate::midi::studio::{self, ClockPortsConfig};
use crate::model::routing::Msg;

#[test]
fn pulse_clock_loop_keeps_phase_and_follows_a_tempo_change() {
    let origin = Instant::now();
    let mut sender = Sender::default();
    let mut follower = Follower::default();
    let mut pulses = Vec::new();
    let mut starts = Vec::new();
    let mut speeds = Vec::new();
    for ms in 0..1000 {
        let now = origin + Duration::from_millis(ms);
        // 120 BPM for one quarter, then 60 BPM.
        let anchor = if ms < 500 {
            Anchor {
                at: origin,
                tick: 0.0,
                rate: 1920.0,
                end: None,
            }
        } else {
            Anchor {
                at: origin + Duration::from_millis(500),
                tick: 960.0,
                rate: 960.0,
                end: None,
            }
        };
        sender.schedule(now, anchor, |at, msg| {
            if msg == Msg::Clock {
                pulses.push(at.duration_since(origin));
            }
            let change = follower.receive(at, msg, Some(anchor));
            starts.extend(change.transport);
            speeds.extend(change.tempo);
        });
    }
    assert_eq!(starts, [Motion::Play(0)]);
    assert_eq!(pulses.len(), 37);
    assert_eq!(pulses[24], Duration::from_millis(500));
    assert_eq!(pulses[36], Duration::from_secs(1));
    assert_eq!(speeds, [120.0, 60.0]);
}

#[test]
fn song_position_continue_stop_start_and_timeout() {
    let mut f = Follower::default();
    let t = Instant::now();
    let mut pulse = |ms, msg| {
        f.receive(t + Duration::from_millis(ms), msg, None)
            .transport
    };
    assert_eq!(pulse(0, Msg::SongPosition { sixteenths: 23 }), None);
    assert_eq!(pulse(1, Msg::Continue), None);
    assert_eq!(pulse(2, Msg::Clock), Some(Motion::Play(5520)));
    assert_eq!(pulse(22, Msg::Clock), None);
    assert_eq!(pulse(25, Msg::Stop), Some(Motion::Stop));
    assert_eq!(pulse(42, Msg::Clock), None);
    assert_eq!(pulse(61, Msg::Continue), None);
    assert_eq!(pulse(62, Msg::Clock), Some(Motion::Play(5600)));
    assert_eq!(pulse(70, Msg::Start), None);
    assert_eq!(pulse(82, Msg::Clock), Some(Motion::Play(0)));
    assert!(!f.expired(t + Duration::from_millis(581)));
    assert!(f.expired(t + Duration::from_millis(582)));
    assert!(!f.expired(t + Duration::from_secs(1)));
}

#[test]
fn continue_keeps_the_song_position_across_a_silent_stop() {
    let origin = Instant::now();
    let at = |ms| origin + Duration::from_millis(ms);
    for continue_before_timeout in [false, true] {
        let mut f = Follower::default();
        f.receive(at(0), Msg::SongPosition { sixteenths: 23 }, None);
        f.receive(at(1), Msg::Continue, None);
        assert_eq!(
            f.receive(at(2), Msg::Clock, None).transport,
            Some(Motion::Play(5520))
        );
        f.receive(at(3), Msg::Stop, None);
        if continue_before_timeout {
            f.receive(at(490), Msg::Continue, None);
        }
        assert!(f.expired(at(510)));
        if !continue_before_timeout {
            assert_eq!(f.receive(at(580), Msg::Clock, None).transport, None);
            f.receive(at(590), Msg::Continue, None);
        }
        assert_eq!(
            f.receive(at(600), Msg::Clock, None).transport,
            Some(Motion::Play(5560))
        );
    }
}

#[test]
fn opening_a_project_keeps_clock_measurements_but_needs_fresh_transport() {
    let origin = Instant::now();
    let at = |pulse: u64| origin + Duration::from_millis(pulse * 25);
    let mut f = Follower::default();
    f.receive(at(0), Msg::Start, None);
    for pulse in 0..6 {
        f.receive(at(pulse), Msg::Clock, None);
    }
    // A locate issued while the old project is playing arms its next pulse.
    f.receive(at(5), Msg::SongPosition { sixteenths: 8 }, None);
    f.project_opened();
    let first = f.receive(at(6), Msg::Clock, None);
    assert_eq!(first.tempo, Some(100.0));
    assert_eq!(first.transport, None);
    f.receive(at(6), Msg::Continue, None);
    assert_eq!(
        f.receive(at(7), Msg::Clock, None).transport,
        Some(Motion::Play(0))
    );

    f.project_opened();
    f.receive(at(8), Msg::SongPosition { sixteenths: 23 }, None);
    assert_eq!(f.receive(at(8), Msg::Clock, None).transport, None);
    f.receive(at(8), Msg::Continue, None);
    assert_eq!(
        f.receive(at(9), Msg::Clock, None).transport,
        Some(Motion::Play(5520))
    );
    f.receive(at(9), Msg::Start, None);
    assert_eq!(
        f.receive(at(10), Msg::Clock, None).transport,
        Some(Motion::Play(0))
    );
}

#[test]
fn transport_prepared_before_open_cannot_start_stop_or_locate_the_new_project() {
    let (h, mut ports, _) = conductor::spawn(Default::default(), Box::new(|_| true));
    let clock = ClockPortsConfig {
        input: Some("source".into()),
        output: None,
    };
    studio::update_settings(h.shared(), None, Some(clock)).unwrap();
    let old = h.view().epoch();
    h.open(
        Default::default(),
        vec![],
        crate::command::Author::Api,
        "Open B",
    )
    .recv_timeout(Duration::from_secs(2))
    .unwrap();

    let barrier = || assert_eq!(h.redo().recv_timeout(Duration::from_secs(2)).unwrap(), None);
    h.external_transport_in(old, ClockSource::Midi, Some(960));
    barrier();
    assert!(!h.view().session.perf.playing);
    h.external_play_from(ClockSource::Midi, 240);
    h.external_transport_in(old, ClockSource::Midi, None);
    barrier();
    assert!(h.view().session.perf.playing);

    studio::update_settings(h.shared(), None, Some(ClockPortsConfig::default())).unwrap();
    h.external_transport_in(old, ClockSource::Link, Some(1920));
    h.external_play_from(ClockSource::Link, 480);
    barrier();
    let starts: Vec<_> = std::iter::from_fn(|| ports.from_conductor.pop().ok())
        .filter_map(|msg| match msg {
            ClockMsg::Play {
                from_tick,
                count_in: None,
            } => Some(from_tick),
            _ => None,
        })
        .collect();
    assert_eq!(starts, [240.0, 480.0]);
}

#[test]
fn output_locates_and_stops_once_at_a_loop_or_transport_boundary() {
    let t = Instant::now();
    let mut clock = Sender::default();
    let mut events = Vec::new();
    let mut update = |ms, tick, rate| {
        let at = t + Duration::from_millis(ms);
        clock.schedule(
            at,
            Anchor {
                at,
                tick,
                rate,
                end: None,
            },
            |_, msg| events.push(msg),
        );
    };
    update(0, 1920.0, 1920.0);
    update(1, 1921.92, 1920.0);
    update(2, 960.0, 1920.0);
    update(3, 961.92, 0.0);
    update(4, 961.92, 0.0);
    assert_eq!(
        events,
        [
            Msg::SongPosition { sixteenths: 8 },
            Msg::Continue,
            Msg::Clock,
            Msg::Stop,
            Msg::SongPosition { sixteenths: 4 },
            Msg::Continue,
            Msg::Clock,
            Msg::Stop,
        ]
    );
}

#[test]
fn external_transport_and_tempo_reach_renderer_without_editing_project() {
    let (h, mut ports, _) = conductor::spawn(Default::default(), Box::new(|_| true));
    let local = h.view().session.project.tempo.bpm;
    let clock = ClockPortsConfig {
        input: Some("Input".into()),
        output: None,
    };
    studio::update_settings(h.shared(), None, Some(clock.clone())).unwrap();
    // Saving routes from the pre-clock UI keeps the selected source.
    assert_eq!(studio::update(h.shared(), vec![]).unwrap().clock, clock);
    h.external_tempo(ClockSource::Midi, Some(93.0));
    h.external_tempo(ClockSource::Link, Some(222.0));
    h.external_tempo(ClockSource::Link, None);
    h.external_play_from(ClockSource::Midi, 1200);
    // FIFO barrier: no undo entry exists to undo.
    assert_eq!(h.undo().recv_timeout(Duration::from_secs(1)).unwrap(), None);
    let view = h.view();
    assert!(view.session.perf.playing);
    assert_eq!(view.effective_bpm, 93.0);
    assert_eq!(view.tempo_source, Some(ClockSource::Midi));
    assert_eq!(view.session.project.tempo.bpm, local);
    assert_eq!(view.session.project.rev, 0);
    let mut tempos = Vec::new();
    let mut starts = Vec::new();
    while let Ok(msg) = ports.from_conductor.pop() {
        match msg {
            ClockMsg::Snapshot(s) => tempos.push(s.tempo.bpm),
            ClockMsg::Play {
                from_tick,
                count_in: None,
            } => starts.push(from_tick),
            _ => {}
        }
    }
    assert_eq!(tempos.last(), Some(&93.0));
    assert_eq!(starts, [1200.0]);
    h.external_stop(ClockSource::Midi);
    h.external_tempo(ClockSource::Midi, None);
    assert_eq!(h.undo().recv_timeout(Duration::from_secs(1)).unwrap(), None);
    assert!(!h.view().session.perf.playing);
    assert_eq!(h.view().effective_bpm, local);
    assert_eq!(h.view().tempo_source, None);
    h.external_play_from(ClockSource::Midi, 960);
    h.user("Stop", crate::command::Command::Stop);
    h.user("Play", crate::command::Command::Play);
    h.clock_lost(ClockSource::Midi);
    assert_eq!(h.undo().recv_timeout(Duration::from_secs(1)).unwrap(), None);
    assert!(
        h.view().session.perf.playing,
        "clock loss must preserve a subsequent local start"
    );
    h.external_play_from(ClockSource::Midi, 1920);
    h.clock_lost(ClockSource::Midi);
    assert_eq!(h.undo().recv_timeout(Duration::from_secs(1)).unwrap(), None);
    assert!(!h.view().session.perf.playing);
}

#[test]
#[ignore = "needs the ALSA sequencer"]
fn midi_clock_alsa_loop_carries_spp_continue_pulses_and_stop() {
    use crate::midi::seq::{Client, Input};
    let peer = Client::open("km clock test").unwrap();
    let (h, mut ports, _) = conductor::spawn(Default::default(), Box::new(|_| true));
    let config = ClockPortsConfig {
        input: Some("km clock test:out".into()),
        output: Some("km clock test:in".into()),
    };
    studio::update_settings(h.shared(), None, Some(config)).unwrap();
    let (_events, clock_events) = rtrb::RingBuffer::new(32);
    crate::midi::io::spawn(clock_events, h.clone());
    let deadline = Instant::now() + Duration::from_secs(4);
    while h.shared().routing().client.is_none() {
        assert!(Instant::now() < deadline, "MIDI ports unavailable");
        std::thread::sleep(Duration::from_millis(1));
    }
    for msg in [
        Msg::SongPosition { sixteenths: 12 },
        Msg::Continue,
        Msg::Clock,
    ] {
        peer.send_now(peer.addr().port, None, msg).unwrap();
    }
    let mut next_play = || loop {
        if let Ok(ClockMsg::Play {
            from_tick,
            count_in: None,
        }) = ports.from_conductor.pop()
        {
            break from_tick;
        }
        assert!(Instant::now() < deadline, "external clock did not start");
        std::thread::sleep(Duration::from_millis(1));
    };
    let from_tick = next_play();
    assert_eq!(from_tick, 2880.0);
    let at = Instant::now() + Duration::from_millis(15);
    h.shared().clock.set_anchor(Anchor {
        at,
        tick: from_tick,
        rate: 1920.0,
        end: None,
    });
    let mut received = Vec::new();
    while received.len() < 5 {
        if let Some(Input::Midi { msg, .. }) = peer.read() {
            received.push(msg);
        } else {
            peer.wait(Duration::from_millis(1));
        }
        assert!(
            Instant::now() < deadline,
            "missing output clock: {received:?}"
        );
    }
    assert_eq!(
        received,
        [
            Msg::SongPosition { sixteenths: 12 },
            Msg::Continue,
            Msg::Clock,
            Msg::Clock,
            Msg::Clock
        ]
    );
    h.shared().clock.set_anchor(Anchor {
        at: Instant::now(),
        tick: from_tick + 100.0,
        rate: 0.0,
        end: None,
    });
    loop {
        if let Some(Input::Midi { msg: Msg::Stop, .. }) = peer.read() {
            break;
        }
        peer.wait(Duration::from_millis(1));
        assert!(Instant::now() < deadline, "missing output stop");
    }

    // The source is still clocking. In the new project an SPP alone must not
    // cause a Play; the first Play is the later location followed by Continue.
    h.open(
        Default::default(),
        vec![],
        crate::command::Author::Api,
        "Open on the clock",
    )
    .recv_timeout(Duration::from_secs(2))
    .unwrap();
    for msg in [
        Msg::SongPosition { sixteenths: 8 },
        Msg::Clock,
        Msg::SongPosition { sixteenths: 23 },
        Msg::Continue,
        Msg::Clock,
    ] {
        peer.send_now(peer.addr().port, None, msg).unwrap();
    }
    assert_eq!(next_play(), 5520.0);
}

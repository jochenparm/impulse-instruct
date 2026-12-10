// ─── tests/midi_io_tests.rs ──────────────────────────────────────────────────
// MIDI output routing: port names, where note-offs go, and clock mapping.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::midi::alsa_out::{Addr, Message};
use crate::midi::io::{Port, find_port, queue_time, route};
use crate::model::TrackId;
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

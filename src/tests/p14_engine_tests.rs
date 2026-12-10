// The engine's part of live MIDI: the anchor every block publishes, and
// notes routed to a track's instrument.

use super::p9::{assert_cosine, first_sound};
use super::*;
use crate::model::PPQ;

#[test]
fn every_block_anchors_the_song_where_it_is_heard() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    rig.run(1);
    let stopped = rig.handle.shared().clock.anchor().unwrap();
    assert_eq!(stopped.rate, 0.0, "stopped");
    rig.play(10);
    let before = Instant::now();
    rig.run(1);
    let anchor = rig.handle.shared().clock.anchor().unwrap();
    // 120 BPM: two quarter notes a second.
    assert_eq!(anchor.rate, 2.0 * f64::from(PPQ));
    // The last block started 10 blocks into the song.
    assert_eq!(anchor.tick, (10 * 128) as f64 / SAMPLES_PER_TICK as f64);
    // Heard after the limiter's delay, from when the block ran.
    let soonest = before + Duration::from_secs_f64(LIMITER_DELAY as f64 / f64::from(RATE));
    assert!(anchor.at >= soonest);
}

#[test]
fn a_note_routed_to_a_track_plays_from_the_next_block() {
    use crate::sequencer::render::{EventKind, OutEvent};
    let Some(mut rig) = Rig::start(128, 50.0, vec![]) else {
        return;
    };
    let mut live = rig.handle.shared().take_live_in().expect("the live ring");
    assert!(rig.run(4).iter().all(|s| *s == 0.0), "nothing plays yet");
    let note = |kind| OutEvent {
        frame: 0,
        track: TRACK,
        kind,
    };
    let on = EventKind::NoteOn {
        pitch: 69,
        vel: 127,
    };
    live.push((0, note(on))).unwrap();
    let left = rig.run(8);
    // Stopped, and on the block's first frame (behind the limiter).
    assert_eq!(first_sound(&left), Some(LIMITER_DELAY));
    assert_cosine(&left, LIMITER_DELAY, 0.5);
    live.push((0, note(EventKind::NoteOff { pitch: 69 })))
        .unwrap();
    rig.run(1);
    assert!(rig.run(4).iter().all(|s| *s == 0.0), "the note ended");
}

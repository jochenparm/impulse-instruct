// The engine's part of live MIDI: the anchor every block publishes.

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

// ─── tests/recording_tests.rs ────────────────────────────────────────────────
// Where the song is in time: the clock's anchor.

use std::time::{Duration, Instant};

use crate::conductor::{Anchor, ClockStatus};

#[test]
fn an_anchor_tells_the_tick_heard_before_and_after_it() {
    let at = Instant::now() + Duration::from_secs(1);
    let anchor = Anchor {
        at,
        tick: 3_840.0,
        rate: 1_920.0,
    };
    assert_eq!(anchor.tick_at(at), 3_840.0);
    assert_eq!(anchor.tick_at(at + Duration::from_millis(500)), 4_800.0);
    assert_eq!(anchor.tick_at(at - Duration::from_millis(250)), 3_360.0);
    let stopped = Anchor {
        rate: 0.0,
        ..anchor
    };
    assert_eq!(stopped.tick_at(at + Duration::from_secs(9)), 3_840.0);
}

#[test]
fn the_clock_publishes_its_anchor_whole() {
    let clock = ClockStatus::default();
    assert_eq!(clock.anchor(), None, "before the first block");
    let anchor = Anchor {
        at: Instant::now() + Duration::from_millis(20),
        tick: 1_234.5,
        rate: 1_920.0,
    };
    clock.set_anchor(anchor);
    let read = clock.anchor().unwrap();
    assert_eq!((read.tick, read.rate), (1_234.5, 1_920.0));
    let off = read.at.max(anchor.at) - read.at.min(anchor.at);
    assert!(off < Duration::from_micros(1), "{off:?}");
}

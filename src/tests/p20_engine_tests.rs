// Meters and the engine line: what the callback leaves in atomics for the
// window and the API.

use super::*;
use crate::engine::meter::{EngineStats, Meter, fall};
use crate::engine::supervisor::ListenPoint;

#[test]
fn a_level_holds_its_peak_and_falls_20_db_a_second() {
    let meter = Meter::default();
    meter.write(&[0.25, -0.5, 0.0], &[0.1, f32::NAN, 0.25], fall(0.01));
    assert_eq!(meter.level(), [0.5, 0.25]);
    for _ in 0..100 {
        meter.write(&[0.0; 4], &[0.0; 4], fall(0.01));
    }
    let [left, right] = meter.level();
    assert!(
        (left - 0.05).abs() < 1e-4 && (right - 0.025).abs() < 1e-4,
        "{left} {right}"
    );
    assert_eq!(meter.held(), [0.5, 0.25]);
    meter.write(&[1.25], &[0.0], fall(0.01));
    assert_eq!(meter.held(), [1.25, 0.25]);
    meter.reset();
    assert_eq!(meter.held(), [0.0, 0.0]);
}

#[test]
fn the_engine_line_averages_its_load_over_a_second_and_counts_late_blocks() {
    let stats = EngineStats::default();
    stats.block(0.5, 0.01, false, 1.0);
    let line = stats.line();
    assert_eq!((line.load, line.peak, line.blocks), (0.5, 0.5, 1));
    // A second later the average has gone most of the way (1 - 1/e)...
    for _ in 0..100 {
        stats.block(0.1, 0.01, false, 1.0);
    }
    let line = stats.line();
    assert!((line.load - 0.246).abs() < 0.005, "{line:?}");
    assert!(
        (line.peak - 0.1).abs() < 1e-6,
        "the peak fell 20 dB: {line:?}"
    );
    // ...and five seconds later all of it.
    for _ in 0..500 {
        stats.block(0.1, 0.01, false, 1.0);
    }
    assert!(
        (stats.line().load - 0.1).abs() < 0.005,
        "{:?}",
        stats.line()
    );
    stats.block(f32::INFINITY, 0.01, true, 0.5);
    let line = stats.line();
    assert_eq!(line.late_blocks, 1);
    assert!((line.limiter_db + 6.0206).abs() < 1e-3, "{line:?}");
    assert!(line.load.is_finite() && !line.realtime);
    stats.set_realtime(true);
    stats.device_error();
    assert!(stats.line().realtime && stats.line().device_errors == 1);
}

#[test]
fn every_strip_and_the_master_show_their_level_and_the_engine_its_load() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    let stats = rig.engine.stats();
    rig.play(BAR / 128);
    let levels = rig.supervisor.levels();
    let points: Vec<ListenPoint> = levels.iter().map(|l| l.point).collect();
    assert_eq!(points, [ListenPoint::Track(TRACK), ListenPoint::Master]);
    for level in &levels {
        // A4 at full velocity and gain 0.5, held all bar.
        for side in 0..2 {
            assert!((level.level[side] - 0.5).abs() < 1e-3, "{level:?}");
            assert!((level.held[side] - 0.5).abs() < 1e-3, "{level:?}");
        }
    }
    let line = stats.line();
    assert!(line.blocks as usize >= BAR / 128, "{line:?}");
    assert!(
        line.load > 0.0 && line.late_blocks == 0 && line.limiter_db == 0.0,
        "{line:?}"
    );
    rig.supervisor.reset_levels();
    assert!(rig.supervisor.levels().iter().all(|l| l.held == [0.0, 0.0]));
}

#[test]
fn a_strip_that_leaves_the_mix_shows_silence() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    rig.play(BAR / 128);
    let track = |rig: &Rig| {
        let levels = rig.supervisor.levels();
        levels
            .into_iter()
            .find(|l| l.point == ListenPoint::Track(TRACK))
    };
    assert!(track(&rig).is_some_and(|l| l.level[0] > 0.1));
    rig.submit(vec![Command::SetInstrument {
        track: TRACK,
        plugin: None,
    }]);
    // Once the supervisor sends the mix without it and the engine takes it.
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while !track(&rig).is_some_and(|l| l.level == [0.0, 0.0]) {
        assert!(std::time::Instant::now() < until, "{:?}", track(&rig));
        rig.play(4);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        track(&rig).is_some_and(|l| l.held[0] > 0.4),
        "the peak stays"
    );
}

#[test]
fn an_opened_project_starts_with_empty_meters() {
    let Some(mut rig) = Rig::start(128, 50.0, a4_all_bar()) else {
        return;
    };
    rig.play(BAR / 128);
    assert!(rig.supervisor.levels().iter().all(|l| l.held[0] > 0.4));

    let session = rig.handle.view().session.clone();
    let rev = rig.open(session, Vec::new());
    rig.supervisor.project_states(rev).unwrap();
    let levels = rig.supervisor.levels();
    assert_eq!(levels.len(), 2);
    assert!(levels.iter().all(|l| l.held == [0.0, 0.0]), "{levels:?}");
}

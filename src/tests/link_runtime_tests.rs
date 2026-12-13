use crate::model::{PPQ, bar_ticks};
use crate::sync::runtime::{phase_error, seek_tick};

#[test]
fn phase_alignment_uses_the_short_way_across_a_seven_eight_downbeat() {
    let q = f64::from(PPQ);
    let quantum = f64::from(bar_ticks(7, 8)) / q;
    let tick = (3.0 * quantum - 0.125) * q;
    let error = phase_error(tick, 0.125, quantum);
    assert_eq!(error, q / 4.0);
    assert_eq!(
        seek_tick(tick + 40.0, error, quantum),
        ((3.0 * quantum + 0.125) * q + 40.0) as u64
    );
    assert_eq!(phase_error(3.0 * quantum * q, 0.0, quantum), 0.0);
}

#[test]
fn a_late_start_matches_the_phase_without_seeking_before_the_song() {
    let q = f64::from(PPQ);
    let error = phase_error(0.0, 3.75, 4.0);
    assert_eq!(error, -q / 4.0);
    assert_eq!(seek_tick(20.0, error, 4.0), (3.75 * q + 20.0) as u64);
}

#[test]
fn link_observations_drive_the_conductor_without_changing_the_project_or_undo() {
    use crate::{
        command::Session,
        conductor::{self, Anchor, ClockMsg},
        sync::runtime::Follower,
    };
    use std::time::{Duration, Instant};
    let mut initial = Session::default();
    initial.perf.playing = true;
    let stored = initial.project.tempo.bpm;
    let rev = initial.project.rev;
    let (handle, mut ports, thread) = conductor::spawn(initial, Box::new(|_| false));
    let now = Instant::now();
    let rate = stored * f64::from(PPQ) / 60.0;
    handle.shared().clock.set_anchor(Anchor {
        at: now,
        tick: 0.0,
        rate,
        end: None,
    });
    handle.shared().clock.set(true, 64.0);
    let mut follower = Follower::default();
    follower.update(&handle, &handle.view(), now, Some(99.0), 1.0);
    let wait = Duration::from_secs(2);
    assert_eq!(handle.undo().recv_timeout(wait).unwrap(), None);
    assert_eq!(handle.view().effective_bpm, 99.0);
    assert_eq!(handle.view().session.project.rev, rev);
    assert_eq!(handle.view().session.project.tempo.bpm, stored);
    assert!(std::iter::from_fn(|| ports.from_conductor.pop().ok()).any(
        |msg| matches!(msg, ClockMsg::Play {from_tick, count_in: None} if from_tick == 64.0 + f64::from(PPQ))
    ));
    let later = now + Duration::from_secs(1);
    let beat = follower.update(&handle, &handle.view(), later, None, 1.0);
    assert_eq!(beat, Some(rate / f64::from(PPQ)));
    assert_eq!(handle.undo().recv_timeout(wait).unwrap(), None);
    assert_eq!(handle.view().effective_bpm, stored);
    drop(handle);
    thread.join().unwrap();
}

#[test]
#[cfg(feature = "link")]
#[ignore = "requires a private network namespace with only loopback up"]
fn link_peers_exchange_tempo() {
    use crate::{
        command::{Command, Session},
        conductor,
        sync::{LinkSync, runtime},
    };
    use std::time::{Duration, Instant};

    let interfaces = std::fs::read_to_string("/proc/net/dev").unwrap();
    let names: Vec<_> = interfaces
        .lines()
        .filter_map(|line| line.split_once(':').map(|(name, _)| name.trim()))
        .collect();
    assert_eq!(
        names,
        ["lo"],
        "run in an isolated loopback network namespace"
    );
    let (handle, _ports, thread) = conductor::spawn(Session::default(), Box::new(|_| false));
    let mut node = runtime::Session::default();
    let mut peer = LinkSync::new(120.0);
    peer.enable(true);
    fn wait(mut ready: impl FnMut() -> bool) {
        let start = Instant::now();
        while !ready() {
            assert!(
                start.elapsed() < Duration::from_secs(12),
                "Link update timed out"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    wait(|| {
        node.update(&handle);
        peer.num_peers() == 1
    });
    peer.push_tempo(111.0);
    wait(|| {
        node.update(&handle);
        (handle.view().effective_bpm - 111.0).abs() < 0.01
    });
    assert_eq!(handle.view().session.project.tempo.bpm, 120.0);
    handle.user("Local tempo", Command::SetTempo { bpm: 132.0 });
    wait(|| {
        node.update(&handle);
        peer.pull_tempo(120.0)
            .is_some_and(|b| (b - 132.0).abs() < 0.01)
    });
    drop(handle);
    thread.join().unwrap();
}

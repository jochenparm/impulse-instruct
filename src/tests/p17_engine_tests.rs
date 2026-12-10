// Sound from outside the plugins into a track's strip: the ring and the
// resampler alone, then through the engine with real helpers.

use super::*;
use crate::command::Created;
use crate::engine::pcm::{Resampler, channel};

#[test]
fn equal_rates_pass_every_sample_unchanged_two_samples_late() {
    let mut resampler = Resampler::new(48_000, 48_000);
    let mut out = Vec::new();
    for sample in [0.5, -0.25, 1.0, 0.125, f32::NAN, 0.75] {
        resampler.feed(sample, &mut out);
    }
    assert_eq!(out, [0.0, 0.0, 0.5, -0.25, 1.0, 0.125]);
}

#[test]
fn speech_at_24_khz_plays_at_48_khz_twice_as_long_and_close() {
    let tone = |rate: f64, n: usize| (std::f64::consts::TAU * 440.0 * n as f64 / rate).sin();
    let mut resampler = Resampler::new(24_000, 48_000);
    let mut out = Vec::new();
    for n in 0..2_400 {
        resampler.feed(tone(24_000.0, n) as f32, &mut out);
    }
    assert_eq!(out.len(), 4_800);
    // Two input samples late: four output samples.
    for (n, sample) in out.iter().enumerate().skip(8) {
        let want = tone(48_000.0, n - 4);
        assert!(
            (f64::from(*sample) - want).abs() < 1e-3,
            "sample {n}: {sample} against {want}"
        );
    }
}

#[test]
fn a_ring_plays_what_fits_then_silence_and_drops_what_is_cleared() {
    // A ring of 10 s at 100 Hz holds 1000 samples.
    let (mut input, ring) = channel(100);
    let ramp: Vec<f32> = (1..=300).map(|n| n as f32).collect();
    assert_eq!(input.push(&ramp, 100), 300);
    assert_eq!(input.queued(), 300);
    let mut out = vec![1.0; 400];
    // The resampler holds back the last two.
    assert_eq!(ring.read_into(&mut out), 300);
    assert_eq!(out[..2], [0.0, 0.0]);
    assert_eq!(out[2..300], ramp[..298]);
    assert!(out[300..].iter().all(|s| *s == 0.0));

    let taken = input.push(&vec![0.5; 2_000], 100);
    assert!(taken < 1_000 && input.queued() <= 1_000, "{taken}");
    input.clear();
    assert_eq!((input.queued(), ring.read_into(&mut out)), (0, 0));
    assert!(ring.is_open());
    drop(input);
    assert!(!ring.is_open());
}

impl Rig {
    /// Add a track with no instrument, fed through a sound input.
    fn voice(&mut self) -> (TrackId, crate::engine::pcm::PcmInput) {
        let done = self.submit(vec![Command::AddTrack {
            name: "Voice".into(),
            role: None,
        }]);
        let Some(Created::Track(voice)) = done.created.first().copied() else {
            panic!("no track created: {:?}", done.created);
        };
        let input = self.supervisor.pcm_input(voice).expect("a sound input");
        self.sync();
        (voice, input)
    }
}

#[test]
fn a_fed_track_plays_through_its_inserts_and_leaves_once_its_input_goes() {
    let Some(mut rig) = Rig::start(128, 50.0, Vec::new()) else {
        return;
    };
    let (voice, mut input) = rig.voice();
    assert!(
        rig.supervisor.pcm_input(voice).is_err(),
        "one input a track"
    );
    let ramp: Vec<f32> = (1..=256).map(|n| n as f32 / 1024.0).collect();
    assert_eq!(input.push(&ramp, RATE), 256);
    let heard = rig.run(4);
    let at = 2 + LIMITER_DELAY;
    assert!(heard[..at].iter().all(|s| *s == 0.0));
    assert_eq!(heard[at..at + 254], ramp[..254]);

    // Through the test delay: 100 frames later.
    let strip = StripRef::Track { track: voice };
    let done = rig.submit(vec![Command::AddInsert {
        strip,
        plugin: DELAY.into(),
        at: None,
    }]);
    let Some(Created::Insert(insert)) = done.created.first().copied() else {
        panic!("no insert created: {:?}", done.created);
    };
    let slot = supervisor::SlotKey::Insert { insert };
    rig.wait_for("the delay to run", |s| {
        s.iter()
            .any(|i| i.slot == slot && i.state == SlotState::Running)
    });
    rig.sync();
    rig.run(2);
    assert_eq!(input.push(&ramp, RATE), 256);
    let heard = rig.run(4);
    let at = 100 + LIMITER_DELAY;
    assert!(heard[..at].iter().all(|s| *s == 0.0), "{:?}", &heard[..at]);
    // The two samples the resampler held back come first.
    let held = [ramp[254], ramp[255]];
    assert_eq!(heard[at..at + 2], held);
    assert_eq!(heard[at + 2..at + 256], ramp[..254]);

    drop(input);
    rig.run(2);
    rig.wait_for("the voice's insert to stop", |s| {
        s.iter().all(|i| i.slot != slot)
    });
    assert!(rig.supervisor.pcm_input(voice).is_ok(), "the track is free");
}

#[test]
fn a_spoken_line_plays_on_its_track_and_the_next_one_follows() {
    use crate::agent::voice::{Speech, player};
    let Some(mut rig) = Rig::start(128, 50.0, Vec::new()) else {
        return;
    };
    let done = rig.submit(vec![Command::AddTrack {
        name: "Voice".into(),
        role: None,
    }]);
    let Some(Created::Track(voice)) = done.created.first().copied() else {
        panic!("no track created: {:?}", done.created);
    };
    // A tenth of a second of speech as the speech model delivers it.
    let line = Speech {
        samples: vec![0.25; 2_400],
        rate: 24_000,
    };
    let speak = player(Some(rig.supervisor.clone()));
    speak(voice, line.clone(), None).expect("the first line");
    rig.sync();
    let heard = rig.run(48);
    assert!((peak(&heard) - 0.25).abs() < 1e-3, "peak {}", peak(&heard));
    let sounding = heard.iter().filter(|s| **s > 0.2).count();
    // A tenth of a second at the engine's rate, less the ramps at its ends.
    assert!((4_600..=4_800).contains(&sounding), "{sounding} frames");

    // The track's input is kept: the next line goes through it.
    speak(voice, line, None).expect("the second line");
    let heard = rig.run(48);
    assert!((peak(&heard) - 0.25).abs() < 1e-3, "peak {}", peak(&heard));
}

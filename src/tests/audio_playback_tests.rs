//! Native audio in the window engine, the sequencer and offline stems.
use super::*;
use std::sync::Arc;

fn audio_song(effect: bool) -> Session {
    use crate::model::{
        AudioClip, TrackKind,
        audio::{MediaRef, Pcm},
    };
    let mut session = song(1, vec![], effect.then_some(0));
    let track = Arc::make_mut(&mut session.project.tracks[0]);
    track.kind = TrackKind::Audio;
    track.instrument = None;
    let clip = Arc::make_mut(&mut track.clips[0]);
    let samples: Vec<_> = (0..107)
        .map(|i| [i as f32 / 256., -(i as f32) / 512.])
        .collect();
    let mut audio = AudioClip::new(MediaRef {
        sha256: "ab".repeat(32),
        ext: "wav".into(),
        frames: samples.len() as u64,
        sample_rate: RATE,
        channels: 2,
        pcm: Some(Arc::new(Pcm::new(RATE, samples))),
    });
    clip.len = 4;
    audio.start = 2;
    audio.end = 102;
    audio.gain = 0.5;
    audio.reverse = true;
    clip.audio = Some(Arc::new(audio));
    session
}

#[test]
fn an_audio_clip_alone_and_through_an_insert_reaches_the_mix_and_stem() {
    for delay in [false, true] {
        let mut job = job(audio_song(delay), 1, 25, 0.);
        job.stems.push(ListenPoint::Track(TRACK));
        let Some(rendered) = bounce(&job) else { return };
        assert_eq!(rendered.master.len(), 24 * SAMPLES_PER_TICK);
        for (frame, (master, stem)) in rendered.master.iter().zip(&rendered.stems[0].1).enumerate()
        {
            let at = (101 - (frame + SAMPLES_PER_TICK) % 100) as f32;
            let expected = [at / 512., -at / 1024.];
            assert_eq!(*master, expected, "frame {frame}, delay {delay}");
            assert_eq!(*stem, expected, "stem at {frame}, delay {delay}");
        }
    }
}

fn rendered_audio(session: &Session, from: f64, frames: usize, block: usize) -> Vec<f32> {
    use crate::sequencer::render::{
        Events, RenderState, audio::Voice, compile_playback, render_into,
    };
    let snap = compile_playback(&session.project, &session.perf, None);
    let mut state = RenderState::default();
    state.play_from(from);
    let mut events = Events::with_capacity(256);
    let mut voice = Voice::new(block);
    let mut left = Vec::new();
    while left.len() < frames {
        let start = state.sample();
        for output in &mut voice.samples {
            output.fill(0.);
        }
        render_into(
            (&snap, None),
            &mut state,
            block as u32,
            f64::from(RATE),
            &mut events,
            std::iter::empty(),
            &mut |piece| voice.write(piece, start, block, RATE),
        );
        left.extend_from_slice(&voice.samples[0]);
    }
    left.truncate(frames);
    left
}

fn placed_audio() -> Session {
    use crate::model::{Placement, SongTransport};
    let mut session = audio_song(false);
    let track = Arc::make_mut(&mut session.project.tracks[0]);
    track.timeline.push(Placement {
        clip: track.clips[0].id,
        start: 3,
        len: 200,
        offset: 1,
    });
    session.perf.active.clear();
    session.perf.song = Some(SongTransport {
        timeline: true,
        ..Default::default()
    });
    session
}

#[test]
fn native_audio_keeps_pitch_and_phase_across_tempo_changes_and_seeks() {
    use crate::model::{
        TempoChange,
        tempo::{seconds_between, tick_after},
    };
    let mut session = placed_audio();
    let changes = vec![
        TempoChange {
            tick: 41,
            bpm: 96.,
            ramp: true,
        },
        TempoChange {
            tick: 73,
            bpm: 180.,
            ramp: false,
        },
        TempoChange {
            tick: 117,
            bpm: 120.,
            ramp: true,
        },
    ];
    session.project.tempo_changes = changes.clone();
    let at = (seconds_between(&changes, 120., 0., 3.) * f64::from(RATE)).ceil() as usize;
    let full = rendered_audio(&session, 0., 4000, 127);
    assert_eq!(first_sound(&full), Some(at));
    for (i, &sample) in full[at..].iter().enumerate() {
        assert_eq!(sample, (101 - (i + 25) % 100) as f32 / 512., "sample {i}");
    }
    for i in [433, 1466, 2547, 3379] {
        let tick = tick_after(&changes, 120., 0., i as f64 / f64::from(RATE));
        let restart = rendered_audio(&session, tick, 512, 64);
        assert_eq!(restart, full[i..i + 512], "seek to frame {i}");
    }
}

#[test]
fn splitting_unwarped_audio_during_a_ramp_does_not_change_the_samples() {
    use crate::model::TempoChange;
    for offset in [1, 12] {
        let mut session = placed_audio();
        Arc::make_mut(&mut session.project.tracks[0]).timeline[0].offset = offset;
        session.project.tempo_changes = vec![TempoChange {
            tick: 70,
            bpm: 73.,
            ramp: true,
        }];
        let split = Transaction {
            author: Author::User,
            label: "Split".into(),
            at: At::Now,
            cmds: vec![Command::SplitPlacement {
                track: TRACK,
                start: 3,
                at: 47,
            }],
        };
        let sliced = apply_tx(session.clone(), &split, 0).unwrap().session;
        for from in [0., 51.5] {
            let original = rendered_audio(&session, from, 3000, 71);
            let edited = rendered_audio(&sliced, from, 3000, 127);
            assert!(original.iter().any(|&v| v != 0.));
            assert_eq!(
                original.iter().zip(edited).position(|(&a, b)| a != b),
                None,
                "offset {offset}, start {from}"
            );
        }
    }
}

#[test]
fn a_loop_start_inside_audio_restores_the_placement_phase_and_stops_at_its_end() {
    use crate::model::LoopRegion;
    let mut session = placed_audio();
    session.project.loop_region = Some(LoopRegion { start: 9, end: 16 });
    let samples = rendered_audio(&session, 0., 750, 93);
    assert_eq!(samples[225..400], samples[400..575]);
    assert_eq!(samples[225..400], samples[575..750]);
    session.project.loop_region = None;
    let end = rendered_audio(&session, 202., 128, 64);
    assert!(end[..25].iter().all(|&x| x != 0.));
    assert!(end[25..].iter().all(|&x| x == 0.));
}

#[test]
fn native_one_shots_fade_in_playback_order_and_leave_no_repeated_data() {
    use crate::model::audio::Fade;
    let mut session = audio_song(false);
    let track = Arc::make_mut(&mut session.project.tracks[0]);
    let clip = Arc::make_mut(&mut track.clips[0]);
    let audio = Arc::make_mut(clip.audio.as_mut().unwrap());
    audio.looped = false;
    audio.reverse = false;
    audio.fade_in = Fade {
        ticks: 2,
        curve: -1.,
    };
    audio.fade_out = Fade {
        ticks: 2,
        curve: 1.,
    };
    let samples = rendered_audio(&session, 0., 300, 64);
    assert_eq!(samples[0], 0.);
    assert_eq!(samples[25], 27. / 512. * 0.25);
    assert_eq!(samples[50], 52. / 512.);
    assert_eq!(samples[75], 77. / 512. * 0.75);
    assert!(samples[100..].iter().all(|&x| x == 0.));
}

#[test]
fn short_audio_trims_always_reach_the_decoded_buffer() {
    use crate::model::audio::Pcm;
    for (trim, expected) in [(0..1, 0..1), (3..4, 0..1), (4..5, 1..2), (39..40, 9..10)] {
        let mut session = audio_song(false);
        let track = Arc::make_mut(&mut session.project.tracks[0]);
        let audio = Arc::make_mut(Arc::make_mut(&mut track.clips[0]).audio.as_mut().unwrap());
        audio.media.sample_rate = 192_000;
        audio.media.frames = 40;
        audio.media.pcm = Some(Arc::new(Pcm::new(
            RATE,
            (1..=10).map(|i| [i as f32 / 16.; 2]).collect(),
        )));
        audio.start = trim.start;
        audio.end = trim.end;
        assert_eq!(
            audio.region(192_000),
            trim.start as usize..trim.end as usize
        );
        assert_eq!(audio.region(RATE), expected);
        assert_eq!(
            rendered_audio(&session, 0., 8, 8),
            vec![(expected.start + 1) as f32 / 32.; 8]
        );
    }
    let mut session = audio_song(false);
    let track = Arc::make_mut(&mut session.project.tracks[0]);
    let audio = Arc::make_mut(Arc::make_mut(&mut track.clips[0]).audio.as_mut().unwrap());
    for (native, output, edge) in [(44_100, 48_000, 54), (48_000, 44_100, 46)] {
        audio.media.sample_rate = native;
        (audio.start, audio.end) = (0, 50);
        assert_eq!(audio.region(output), 0..edge);
        (audio.start, audio.end) = (50, 100);
        assert_eq!(audio.region(output).start, edge);
    }
}

#[test]
fn an_export_at_the_source_rate_uses_the_original_recording() {
    let mut device = audio_song(false);
    device.project = crate::projects::media::at_rate(&device.project, 44_100).unwrap();
    let Some(rendered) = bounce(&job(device, 0, 4, 0.)) else {
        return;
    };
    assert_eq!(rendered.master.len(), 100);
    for (i, &sample) in rendered.master.iter().enumerate() {
        let v = (101 - i) as f32;
        assert_eq!(sample, [v / 512., -v / 1024.], "source frame {}", 101 - i);
    }
}

fn playing_audio() -> (Handle, Engine, crate::engine::PlanSender) {
    let (handle, ports, _thread) = conductor::spawn(audio_song(false), Box::new(|_| true));
    let (plans, plan_ports) = plan_rings();
    let (midi, _) = rtrb::RingBuffer::new(32);
    let engine = Engine::new(
        f64::from(RATE),
        ports,
        handle.shared().clone(),
        plan_ports,
        midi,
    );
    handle
        .submit(Transaction {
            author: Author::User,
            label: "Play".into(),
            at: At::Now,
            cmds: vec![Command::Play],
        })
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    // The following request is served after the Play snapshot was flushed.
    handle
        .set_closing(false)
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    (handle, engine, plans)
}

#[test]
fn live_audio_runs_on_its_own_mix_plan_and_survives_a_fader_change() {
    let (handle, mut engine, mut plans) = playing_audio();
    let view = handle.view();
    let mut install = |project: &crate::model::Project, epoch| {
        let mut plan = supervisor::mix_plan(project, &[], &Default::default(), &Default::default());
        plan.epoch = epoch;
        assert!(plans.plans.push(Box::new(plan)).is_ok());
    };
    install(&view.session.project, view.epoch());
    let mut out = [0.; 128];
    engine.process(&mut out, 2, Duration::ZERO);
    let first = out;
    let mut changed = view.session.project.clone();
    Arc::make_mut(&mut changed.tracks[0]).mix.gain = 0.5;
    install(&changed, view.epoch());
    engine.process(&mut out, 2, Duration::ZERO);
    for (sample, &frame) in first
        .as_chunks::<2>()
        .0
        .iter()
        .chain(out.as_chunks::<2>().0)
        .enumerate()
    {
        let Some(at) = sample.checked_sub(LIMITER_DELAY) else {
            assert_eq!(frame, [0.; 2]);
            continue;
        };
        let gain = if at >= 64 { 0.5 } else { 1. };
        let value = (101 - at % 100) as f32 * gain;
        assert_eq!(frame, [value / 512., -value / 1024.], "sample {sample}");
    }
    install(&changed, view.epoch() + 1);
    engine.process(&mut out, 2, Duration::ZERO);
    assert!(out[2 * LIMITER_DELAY..].iter().all(|v| *v == 0.));
}

#[test]
fn neither_dry_nor_delayed_audio_can_cross_a_reused_track_id() {
    // After Undo and adding a track the snapshot or the plan can arrive first.
    let mut leaks = Vec::new();
    for (snapshot_first, delay) in [(true, 0), (false, 0), (false, 64)] {
        let (handle, mut engine, mut plans) = playing_audio();
        let view = handle.view();
        let mut install = |project| {
            let mut plan =
                supervisor::mix_plan(project, &[], &Default::default(), &Default::default());
            plan.epoch = view.epoch();
            plan.strips[0].delay = crate::engine::Delay::new(delay, delay);
            assert!(plans.plans.push(Box::new(plan)).is_ok());
        };
        let mut out = [0.; 128];
        if !snapshot_first {
            install(&view.session.project);
            engine.process(&mut out, 2, Duration::ZERO);
        }
        install(&audio_song(false).project);
        engine.process(&mut out, 2, Duration::ZERO);
        if out[2 * LIMITER_DELAY..].iter().any(|v| *v != 0.) {
            leaks.push((snapshot_first, delay));
        }
    }
    assert!(leaks.is_empty(), "leaks (snapshot first, delay) {leaks:?}");
}

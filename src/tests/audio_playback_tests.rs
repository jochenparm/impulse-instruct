//! Native and warped audio in the window engine, the sequencer and offline stems.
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

fn warped_song(mode: crate::model::audio::WarpMode) -> Session {
    with_warp(audio_song(false), mode)
}

fn with_warp(mut session: Session, mode: crate::model::audio::WarpMode) -> Session {
    use crate::model::audio::{Pcm, Warp, WarpMarker};
    let track = Arc::make_mut(&mut session.project.tracks[0]);
    let clip = Arc::make_mut(&mut track.clips[0]);
    let a = Arc::make_mut(clip.audio.as_mut().unwrap());
    let mut samples = vec![[0.; 2]; 60000];
    for frame in [0, 33000] {
        samples[frame] = [0.75, -0.75];
    }
    a.media.frames = 60000;
    a.media.pcm = Some(Arc::new(Pcm::new(RATE, samples)));
    a.start = 0;
    a.end = 60000;
    a.gain = 1.;
    a.reverse = false;
    let mut w = Warp::new(96.);
    w.mode = mode;
    w.markers.push(WarpMarker {
        frame: 33000,
        tick: 960,
    });
    a.warp = Some(w);
    clip.len = 1920;
    session
}

#[test]
fn warp_pins_a_late_hit_to_beat_two_and_repeats_in_musical_time() {
    use crate::model::audio::WarpMode;
    for mode in [WarpMode::Beats, WarpMode::Repitch] {
        let session = warped_song(mode);
        for block in [127, 512] {
            let frames = rendered_audio(&session, 0., 74000, block);
            for i in [0, 24000, 48000, 72000] {
                assert!(
                    (frames[i] - 0.75).abs() < 0.0001,
                    "{mode:?} at {i}: {}",
                    frames[i]
                );
            }
            assert_eq!(frames[33000], 0.);
            let seek = rendered_audio(&session, 959., 1200, block);
            assert_eq!(seek, &frames[23975..25175]);
        }
    }
}

#[test]
fn warped_repeats_reach_the_mix_and_stem_at_the_same_time_through_a_delayed_insert() {
    use crate::model::audio::WarpMode;
    for mode in [WarpMode::Beats, WarpMode::Repitch] {
        let mut session = with_warp(audio_song(true), mode);
        let t = Arc::make_mut(&mut session.project.tracks[0]);
        let c = Arc::make_mut(&mut t.clips[0]);
        Arc::make_mut(c.audio.as_mut().unwrap()).gain = 0.5;
        let mut job = job(session, 0, 2900, 0.);
        job.stems.push(ListenPoint::Track(TRACK));
        let Some(rendered) = bounce(&job) else { return };
        for at in [0, 24000, 48000, 72000] {
            let expected = [0.375, -0.375];
            assert_eq!(rendered.master[at], expected, "{mode:?} at {at}");
            assert_eq!(rendered.stems[0].1[at], expected, "stem {mode:?} at {at}");
        }
    }
}

fn sine_warp(mode: crate::model::audio::WarpMode) -> Session {
    use crate::model::audio::Pcm;
    let mut session = warped_song(mode);
    let t = Arc::make_mut(&mut session.project.tracks[0]);
    let c = Arc::make_mut(&mut t.clips[0]);
    let a = Arc::make_mut(c.audio.as_mut().unwrap());
    a.warp.as_mut().unwrap().markers.clear();
    let signal = (0..60000)
        .map(|i| {
            let x = (i as f32 * std::f32::consts::TAU * 330. / RATE as f32).sin() * 0.5;
            [x, -x]
        })
        .collect();
    a.media.pcm = Some(Arc::new(Pcm::new(RATE, signal)));
    session
}

#[test]
fn tones_and_texture_keep_pitch_at_a_different_tempo_with_optional_transposition() {
    use crate::model::audio::WarpMode;
    for (mode, transpose, detune, expected) in [
        (WarpMode::Tones, 0, 0, 330.),
        (WarpMode::Tones, 12, 0, 660.),
        (WarpMode::Texture, 0, -50, 330. * 2f64.powf(-0.5 / 12.)),
        (WarpMode::Texture, -12, 0, 165.),
        (WarpMode::Repitch, 0, 0, 412.5),
    ] {
        let mut session = sine_warp(mode);
        let t = Arc::make_mut(&mut session.project.tracks[0]);
        let c = Arc::make_mut(&mut t.clips[0]);
        let a = Arc::make_mut(c.audio.as_mut().unwrap());
        let w = a.warp.as_mut().unwrap();
        w.transpose = transpose;
        w.detune = detune;
        a.looped = false;
        for (start, block) in [(0., 64), (80., 511)] {
            let frames = rendered_audio(&session, start, 48100, block);
            let tone = &frames[10000..42000];
            assert!(tone.iter().all(|s| s.is_finite()));
            let crossings = tone.windows(2).filter(|z| z[0] < 0. && z[1] >= 0.).count();
            let hz = crossings as f64 * f64::from(RATE) / tone.len() as f64;
            assert!(
                (hz - expected).abs() < 3.,
                "{mode:?} at {start}, expected {expected}, heard {hz}"
            );
            let silent = 48000 - (start * 25.) as usize;
            assert!(frames[silent..].iter().all(|&x| x == 0.));
        }
    }
}

#[test]
fn warped_timeline_pins_stay_put_through_a_ramp_split_offset_and_seek() {
    use crate::model::{
        Placement, SongTransport, TempoChange,
        audio::WarpMode,
        tempo::{seconds_between, tick_after},
    };
    let mut session = warped_song(WarpMode::Repitch);
    let t = Arc::make_mut(&mut session.project.tracks[0]);
    t.timeline.push(Placement {
        clip: t.clips[0].id,
        start: 240,
        len: 4800,
        offset: 480,
    });
    session.perf.active.clear();
    session.perf.song = Some(SongTransport {
        timeline: true,
        ..Default::default()
    });
    let changes = vec![
        TempoChange {
            tick: 1920,
            bpm: 96.,
            ramp: true,
        },
        TempoChange {
            tick: 3000,
            bpm: 150.,
            ramp: false,
        },
    ];
    session.project.tempo_changes = changes.clone();
    let split = Transaction {
        author: Author::User,
        label: "Split".into(),
        at: At::Now,
        cmds: vec![Command::SplitPlacement {
            track: TRACK,
            start: 240,
            at: 612,
        }],
    };
    let sliced = apply_tx(session.clone(), &split, 0).unwrap().session;
    let rate = f64::from(RATE);
    let full = rendered_audio(&session, 0., 131000, 113);
    let edited = rendered_audio(&sliced, 0., full.len(), 512);
    for tick in [720., 1680., 2640., 3600.] {
        let at = (seconds_between(&changes, 120., 0., tick) * rate).round() as usize;
        assert!(
            full[at] > 0.1,
            "expected pin at {tick}, frame {at}: {}",
            full[at]
        );
        let from = tick_after(&changes, 120., 0., (at - 70) as f64 / rate);
        let restart = rendered_audio(&sliced, from, 140, 64);
        for (j, &sample) in restart.iter().enumerate() {
            let i = at - 70 + j;
            assert!(
                (full[i] - edited[i]).abs() < 0.0001 && (full[i] - sample).abs() < 0.0001,
                "frame {i} after split: {} {} {sample}",
                full[i],
                edited[i]
            );
        }
    }
}

#[test]
fn the_stretcher_follows_the_strip_but_never_a_replaced_recording() {
    use crate::model::audio::{Pcm, WarpMode};
    use crate::sequencer::render::{
        Events, RenderState, audio::Voice, compile_playback, render_into,
    };
    const N: usize = 512;
    let mut session = warped_song(WarpMode::Tones);
    let source = |s: &mut Session, value: f32, hash: &str| {
        let t = Arc::make_mut(&mut s.project.tracks[0]);
        let c = Arc::make_mut(&mut t.clips[0]);
        let a = Arc::make_mut(c.audio.as_mut().unwrap());
        a.media.sha256 = hash.repeat(32);
        a.media.pcm = Some(Arc::new(Pcm::new(RATE, vec![[value; 2]; 60000])));
    };
    source(&mut session, 0.25, "11");
    let full = rendered_audio(&session, 0., N * 12, N);
    let mut state = RenderState::default();
    state.play_from(0.);
    let mut events = Events::with_capacity(256);
    let mut voice = Voice::new(N);
    for block in 0..15 {
        if block == 6 {
            let mut next = Voice::new(N);
            next.adopt(&mut voice);
            voice = next;
        }
        if block == 12 {
            source(&mut session, 0., "22");
        }
        let snap = compile_playback(&session.project, &session.perf, None);
        let sample = state.sample();
        render_into(
            (&snap, None),
            &mut state,
            N as u32,
            f64::from(RATE),
            &mut events,
            std::iter::empty(),
            &mut |piece| voice.write(piece, sample, N, RATE),
        );
        if block < 12 {
            assert!(
                voice.samples[0]
                    .iter()
                    .zip(&full[block * N..])
                    .all(|(a, b)| (a - b).abs() < 0.0001)
            );
        } else {
            assert!(
                voice.samples.iter().flatten().all(|&x| x == 0.),
                "old data in block {block}"
            );
        }
    }
}

fn sustained_warp(mode: crate::model::audio::WarpMode) -> Session {
    use crate::model::{Placement, SongTransport};
    let mut session = sine_warp(mode);
    let t = Arc::make_mut(&mut session.project.tracks[0]);
    let c = &t.clips[0];
    t.timeline.push(Placement {
        clip: c.id,
        start: 0,
        len: 1920,
        offset: 72,
    });
    session.perf.active.clear();
    session.perf.song = Some(SongTransport {
        timeline: true,
        ..Default::default()
    });
    session
}

#[test]
fn splitting_a_sustained_warp_preserves_phase_at_the_seam_and_after_it() {
    use crate::model::{TempoChange, audio::WarpMode, tempo::seconds_between};
    for mode in [WarpMode::Tones, WarpMode::Texture] {
        for ramp in [false, true] {
            let mut session = sustained_warp(mode);
            if ramp {
                session.project.tempo_changes = vec![TempoChange {
                    tick: 1200,
                    bpm: 153.25,
                    ramp: true,
                }];
            }
            let at = 557;
            let split = Transaction {
                author: Author::User,
                label: "Split".into(),
                at: At::Now,
                cmds: vec![Command::SplitPlacement {
                    track: TRACK,
                    start: 0,
                    at,
                }],
            };
            let sliced = apply_tx(session.clone(), &split, 0).unwrap().session;
            for block in [127, 512] {
                let original = rendered_audio(&session, 0., 32768, block);
                let edited = rendered_audio(&sliced, 0., 32768, block);
                let seam =
                    (seconds_between(&session.project.tempo_changes, 120., 0., f64::from(at))
                        * f64::from(RATE))
                    .ceil() as usize;
                let peak = |range: std::ops::Range<usize>| {
                    range
                        .map(|i| (original[i] - edited[i]).abs())
                        .fold(0., f32::max)
                };
                let boundary = peak(seam - 2..seam + 2);
                let all = peak(0..original.len());
                assert!(
                    boundary < 0.0001 && all < 0.0001,
                    "{mode:?} ramp={ramp} at {seam} / {block}: seam {boundary} peak {all}"
                );
            }
        }
    }
}

#[test]
fn short_retriggers_use_tuned_grains_regardless_of_block_size() {
    use crate::model::{Placement, audio::WarpMode};
    for mode in [WarpMode::Tones, WarpMode::Texture] {
        let mut session = sustained_warp(mode);
        session.project.tempo.bpm = 120.;
        let t = Arc::make_mut(&mut session.project.tracks[0]);
        let c = Arc::make_mut(&mut t.clips[0]);
        let audio = Arc::make_mut(c.audio.as_mut().unwrap());
        audio.warp.as_mut().unwrap().transpose = 12;
        let pcm = audio.media.pcm().unwrap().clone();
        t.timeline = (0..128)
            .map(|i| Placement {
                clip: c.id,
                start: i,
                len: 1,
                offset: 0,
            })
            .collect();
        let full = rendered_audio(&session, 0., 3200, 256);
        for block in [16, 64, 256] {
            let signal = rendered_audio(&session, 0., 3200, block);
            for (i, &sample) in signal.iter().enumerate() {
                let expected = pcm.samples[2 * (i % 25)][0];
                assert!(
                    (sample - expected).abs() < 0.00001,
                    "{mode:?} at {i} / {block}: expected {expected}, heard {sample}"
                );
                assert!((full[i] - sample).abs() < 0.00001);
            }
        }
    }
}

#[test]
fn short_loop_tail_uses_the_loop_start_on_each_return() {
    use crate::model::{LoopRegion, audio::WarpMode};
    let mut session = sustained_warp(WarpMode::Tones);
    session.project.loop_region = Some(LoopRegion { start: 80, end: 81 });
    let t = Arc::make_mut(&mut session.project.tracks[0]);
    t.timeline[0].offset = 0;
    let pcm = t.clips[0]
        .audio
        .as_ref()
        .unwrap()
        .media
        .pcm()
        .unwrap()
        .clone();
    for block in [16, 64, 256] {
        let signal = rendered_audio(&session, 0., 4000, block);
        // The first pass has a sustained intro. Subsequent passes retrigger
        // from source sample 2500 (80 ticks at 96 BPM).
        for (i, &sample) in signal[81 * 25..].iter().enumerate() {
            assert!(
                (sample - pcm.samples[2500 + i % 25][0]).abs() < 0.00001,
                "{block} at {i}: {sample}"
            );
        }
    }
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

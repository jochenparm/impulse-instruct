// Bouncing against real helpers: the test plugin's instrument, whose note
// is a cosine from phase 0, and its 100-frame delay as an insert.

use std::cell::Cell;

use super::p9::{assert_cosine, first_sound};
use super::*;
use crate::command::apply_tx;
use crate::engine::bounce::{
    Job, Patch, Rendered, file_name, render, render_phrase, stamp, write_wav,
};
use crate::engine::supervisor::{ListenPoint, SlotKey};

#[path = "audio_playback_tests.rs"]
mod audio;
#[path = "freeze_tests.rs"]
mod freeze;

/// `tracks` tracks of the test instrument, each playing `notes` from a
/// launched clip, with the test delay on track `delayed`.
fn song(tracks: u32, notes: Vec<NoteSpec>, delayed: Option<u32>) -> Session {
    let mut cmds: Vec<Command> = (0..tracks)
        .map(|t| Command::AddTrack {
            name: format!("Lead {t}"),
            role: None,
        })
        .collect();
    for t in 0..tracks {
        let track = TrackId(t);
        cmds.push(Command::SetInstrument {
            track,
            plugin: Some(SINE.into()),
        });
        cmds.push(Command::AddClip {
            track,
            name: None,
            bars: Some(4),
            notes: Some(notes.clone()),
            launch: Some(true),
        });
    }
    if let Some(t) = delayed {
        cmds.push(Command::AddInsert {
            strip: StripRef::Track { track: TrackId(t) },
            plugin: DELAY.into(),
            at: None,
        });
    }
    let tx = Transaction {
        author: Author::User,
        label: "test".into(),
        at: At::Now,
        cmds,
    };
    apply_tx(Session::default(), &tx, 0).unwrap().session
}

fn job(session: Session, from: u64, to: u64, tail: f32) -> Job {
    Job {
        session,
        from,
        to,
        tail,
        sample_rate: RATE,
        stems: Vec::new(),
        seeds: Vec::new(),
        presets: Vec::new(),
    }
}

/// `job` rendered, or `None` when the helper is missing.
fn bounce(job: &Job) -> Option<Rendered> {
    let (helper, plugin) = fixtures()?;
    let registry = Registry::with(vec![sine_entry(plugin.clone()), delay_entry(plugin)]);
    Some(render(job, &helper, &registry, &|_| {}).expect("the bounce renders"))
}

fn left(frames: &[[f32; 2]]) -> Vec<f32> {
    frames.iter().map(|[l, _]| *l).collect()
}

fn note(start: u32, len: u32, pitch: u8) -> NoteSpec {
    NoteSpec {
        start,
        len,
        pitch,
        vel: Some(127),
        prob: None,
        ratchet: None,
        cond: None,
    }
}

#[test]
fn a_live_solo_never_substitutes_a_take_in_the_exported_mix_or_stem() {
    use crate::{
        command::TakeSpec,
        model::{ClipId, TakeId},
    };
    let session = song(1, vec![], None);
    let clip = ClipId(session.project.next_id);
    let tx = Transaction {
        author: Author::User,
        label: "Preview".into(),
        at: At::Now,
        cmds: vec![
            Command::RecordTakes {
                track: TRACK,
                name: "Hook".into(),
                len: 960,
                takes: [0, 240]
                    .map(|start| TakeSpec {
                        notes: vec![note(start, 120, 69)],
                        midi: vec![],
                    })
                    .into(),
            },
            Command::PlaceClip {
                clip,
                start: 0,
                len: 960,
                offset: None,
            },
            Command::PlayTimeline,
            Command::AuditionTake {
                clip,
                take: Some(TakeId(1)),
            },
        ],
    };
    let live = apply_tx(session, &tx, 0).unwrap().session;
    assert_eq!(live.perf.audition.unwrap().take, TakeId(1));
    let mut job = job(live, 0, 960, 0.);
    job.stems = vec![ListenPoint::Track(TRACK)];
    let Some(rendered) = bounce(&job) else { return };
    for frames in [&rendered.master, &rendered.stems[0].1] {
        assert_eq!(first_sound(&left(frames)), Some(240 * SAMPLES_PER_TICK));
    }
}

#[test]
fn a_bypassed_instrument_keeps_a_silent_stem_and_leaves_other_tracks_alone() {
    let mut session = song(2, a4_all_bar(), Some(0));
    std::sync::Arc::make_mut(&mut session.project.tracks[0])
        .instrument
        .as_mut()
        .unwrap()
        .bypass = true;
    let mut job = job(session, 0, 960, 0.);
    job.stems = vec![ListenPoint::Track(TRACK)];
    let Some(rendered) = bounce(&job) else { return };
    let stem = &rendered.stems[0].1;
    assert_eq!(stem.len(), rendered.master.len());
    assert_eq!(first_sound(&left(stem)), None);
    assert_cosine(&left(&rendered.master), 0, 0.5);
}

#[test]
fn a_bounce_starts_on_its_first_tick_and_comes_out_the_same_twice() {
    let job = job(song(1, a4_on_the_second_sixteenth(), None), 0, 1_920, 0.25);
    let Some((helper, plugin)) = fixtures() else {
        return;
    };
    let registry = Registry::with(vec![sine_entry(plugin)]);
    let done = Cell::new(0.0);
    let first = render(&job, &helper, &registry, &|p| done.set(p)).unwrap();
    assert_eq!(done.get(), 1.0);
    assert_eq!(first.master.len(), 1_920 * SAMPLES_PER_TICK + 12_000);
    let sound = left(&first.master);
    assert_eq!(first_sound(&sound), Some(240 * SAMPLES_PER_TICK));
    assert_cosine(&sound, 240 * SAMPLES_PER_TICK, 0.5);
    assert_eq!(first_sound(&sound[1_200 * SAMPLES_PER_TICK..]), None);

    let second = render(&job, &helper, &registry, &|_| {}).unwrap();
    assert!(first == second, "two bounces of one song differ");
}

#[test]
fn a_bounce_from_a_later_tick_starts_there() {
    let job = job(song(1, a4_on_the_second_sixteenth(), None), 240, 1_920, 0.0);
    let Some(rendered) = bounce(&job) else {
        return;
    };
    let sound = left(&rendered.master);
    assert_eq!(sound.len(), (1_920 - 240) * SAMPLES_PER_TICK);
    assert_eq!(first_sound(&sound), Some(0));
    assert_cosine(&sound, 0, 0.5);
}

#[test]
fn stems_line_up_with_the_master_whatever_their_plugins_delay() {
    let mut job = job(
        song(2, a4_on_the_second_sixteenth(), Some(1)),
        0,
        1_920,
        0.0,
    );
    job.stems = vec![
        ListenPoint::Track(TrackId(0)),
        ListenPoint::Track(TrackId(1)),
    ];
    // Both instruments start at a quarter of full scale.
    job.seeds = (0..2)
        .map(|t| {
            let slot = SlotKey::Instrument { track: TrackId(t) };
            (slot, SINE.to_string(), sine_state(0.25, 0.0))
        })
        .collect();
    let Some(rendered) = bounce(&job) else {
        return;
    };
    let at = 240 * SAMPLES_PER_TICK;
    assert_eq!(rendered.stems.len(), 2);
    for (point, stem) in &rendered.stems {
        assert_eq!(stem.len(), rendered.master.len(), "{point:?}");
        assert_eq!(first_sound(&left(stem)), Some(at), "{point:?}");
        assert_cosine(&left(stem), at, 0.25);
    }
    assert_cosine(&left(&rendered.master), at, 0.5);
    for (n, frame) in rendered.master.iter().enumerate() {
        let sum: f32 = rendered.stems.iter().map(|(_, s)| s[n][0]).sum();
        assert!(
            (frame[0] - sum).abs() < 1e-6,
            "frame {n}: {frame:?} against {sum}"
        );
    }
}

#[test]
fn a_pre_send_waits_for_the_slowest_track_in_both_bus_stem_and_bounce() {
    use crate::model::{BusId, SendTap};
    let session = song(2, a4_on_the_second_sixteenth(), Some(1));
    let bus = BusId(session.project.next_id);
    let tx = Transaction {
        author: Author::User,
        label: "Headphone mix".into(),
        at: At::Now,
        cmds: vec![
            Command::AddBus {
                name: "Monitor".into(),
            },
            Command::AddInsert {
                strip: StripRef::Bus { bus },
                plugin: DELAY.into(),
                at: None,
            },
            Command::SetMix {
                track: TRACK,
                gain: Some(0.5),
                pan: Some(1.),
                mute: None,
                solo: None,
            },
            Command::SetMix {
                track: TrackId(1),
                gain: Some(0.),
                pan: None,
                mute: None,
                solo: None,
            },
            Command::SetSend {
                track: TRACK,
                bus,
                level: Some(0.5),
            },
            Command::SetSendTap {
                track: TRACK,
                bus,
                tap: SendTap::Pre,
            },
        ],
    };
    let session = apply_tx(session, &tx, 0).unwrap().session;
    let mut job = job(session, 0, 960, 0.);
    job.stems = vec![ListenPoint::Track(TRACK), ListenPoint::Bus(bus)];
    let Some(rendered) = bounce(&job) else { return };
    let at = 240 * SAMPLES_PER_TICK;
    assert_eq!(rendered.stems.len(), 2);
    for (point, stem) in &rendered.stems {
        let l = left(stem);
        if *point == ListenPoint::Track(TRACK) {
            assert_eq!(first_sound(&l), None);
        } else {
            assert_eq!(first_sound(&l), Some(at));
            assert_cosine(&l, at, 0.25);
        }
    }
    let mix = left(&rendered.master);
    assert_eq!(first_sound(&mix), Some(at));
    assert_cosine(&mix, at, 0.25);
    assert_cosine(
        &rendered.master.iter().map(|f| f[1]).collect::<Vec<_>>(),
        at,
        0.5,
    );
}

#[test]
fn the_tail_rings_out_what_sounds_and_starts_nothing() {
    let end = 960 * SAMPLES_PER_TICK;
    // A note held over the end stops on it; one on the end never starts.
    let notes = vec![note(0, 3_840, 69), note(960, 480, 81)];
    let Some(rendered) = bounce(&job(song(1, notes, None), 0, 960, 0.5)) else {
        return;
    };
    let sound = left(&rendered.master);
    assert_eq!(sound.len(), end + 24_000);
    assert_cosine(&sound, 0, 0.5);
    assert_eq!(first_sound(&sound[end..]), None, "the tail starts nothing");

    let late = job(song(1, vec![note(960, 480, 69)], None), 0, 960, 0.5);
    let silent = bounce(&late).unwrap();
    assert_eq!(first_sound(&left(&silent.master)), None);
}

#[test]
fn a_bounce_without_a_plugin_or_a_range_is_refused() {
    let Some((helper, plugin)) = fixtures() else {
        return;
    };
    let registry = Registry::with(vec![sine_entry(plugin)]);
    let quiet = job(Session::default(), 0, 960, 0.0);
    let refused = render(&quiet, &helper, &registry, &|_| {});
    assert_eq!(
        refused,
        Err("nothing to bounce: no track plays a plugin".into())
    );
    let backwards = job(song(1, Vec::new(), None), 960, 960, 0.0);
    let refused = render(&backwards, &helper, &registry, &|_| {});
    assert_eq!(
        refused,
        Err("a bounce from tick 960 cannot end on tick 960".into())
    );
}

#[test]
fn a_phrase_renders_through_one_plugin_from_its_state() {
    let Some((helper, plugin)) = fixtures() else {
        return;
    };
    let registry = Registry::with(vec![sine_entry(plugin)]);
    let state = sine_state(0.25, 0.0);
    let notes = vec![note(0, 480, 69)];
    let patch = Patch::State(&state);
    let phrase = render_phrase(SINE, patch, notes, 0.5, RATE, &helper, &registry);
    let sound = left(&phrase.unwrap());
    assert_eq!(sound.len(), 24_000);
    assert_cosine(&sound, 0, 0.25);
    assert_eq!(first_sound(&sound[480 * SAMPLES_PER_TICK..]), None);
}

#[test]
fn a_wav_file_holds_32_bit_float_stereo() {
    let path = std::env::temp_dir().join(format!("km-bounce-{}.wav", std::process::id()));
    write_wav(&path, 44_100, &[[0.5, -0.25], [1.0, 0.0]]).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    let u16_at = |i: usize| u16::from_le_bytes([bytes[i], bytes[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
    assert_eq!(bytes.len(), 44 + 16);
    assert_eq!((&bytes[0..4], u32_at(4)), (&b"RIFF"[..], 36 + 16));
    assert_eq!((&bytes[8..16], u32_at(16)), (&b"WAVEfmt "[..], 16));
    // IEEE float, two channels.
    assert_eq!((u16_at(20), u16_at(22)), (3, 2));
    assert_eq!((u32_at(24), u32_at(28)), (44_100, 44_100 * 8));
    assert_eq!((u16_at(32), u16_at(34)), (8, 32));
    assert_eq!((&bytes[36..40], u32_at(40)), (&b"data"[..], 16));
    let samples: Vec<f32> = bytes[44..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    assert_eq!(samples, [0.5, -0.25, 1.0, 0.0]);
}

#[test]
fn export_names_are_safe_and_stamped_in_utc() {
    assert_eq!(file_name("Song: take 2/3"), "Song_ take 2_3");
    assert_eq!(file_name("../.."), "_..");
    assert_eq!(file_name(" ... "), "bounce");
    assert_eq!(file_name(&"x".repeat(60)).len(), 48);
    assert_eq!(stamp(0), "19700101-000000");
    assert_eq!(stamp(951_782_400), "20000229-000000");
    assert_eq!(stamp(1_765_396_512), "20251210-195512");
}

#[test]
fn repeated_export_names_preserve_both_folders() {
    let root = std::env::temp_dir().join(format!(
        "km-bounce-folders-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let first = crate::engine::bounce::reserve_folder(&root, "song").unwrap();
    std::fs::write(first.join("master.wav"), b"original").unwrap();
    let second = crate::engine::bounce::reserve_folder(&root, "song").unwrap();
    assert_ne!(first, second);
    assert!(second.is_dir());
    assert_eq!(
        std::fs::read(first.join("master.wav")).unwrap(),
        b"original"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "needs Surge XT installed"]
fn surge_xt_bounces_through_fresh_helpers() {
    let (helper, _) = fixtures().expect("the helper is built");
    let data = std::env::temp_dir().join(format!("km-bounce-surge-{}", std::process::id()));
    let entries = registry::refresh(&helper, &data).expect("the helper lists its formats");
    let _ = std::fs::remove_dir_all(&data);
    let surge: Vec<Entry> = entries
        .into_iter()
        .filter(|e| e.desc.name == "Surge XT")
        .collect();
    assert!(!surge.is_empty(), "Surge XT is scanned");
    for entry in surge {
        let key = entry.key.clone();
        let mut session = song(1, a4_all_bar(), None);
        let lead = std::sync::Arc::make_mut(&mut session.project.tracks[0]);
        lead.instrument = Some(crate::model::Instrument::new(key.clone()));
        let job = job(session, 0, 3_840, 1.0);
        let registry = Registry::with(vec![entry]);
        // Surge XT starts its oscillators on random phases and drifts
        // them, so its bounces differ in their samples, not in time.
        let first = render(&job, &helper, &registry, &|_| {}).unwrap();
        let second = render(&job, &helper, &registry, &|_| {}).unwrap();
        let (a, b) = (left(&first.master), left(&second.master));
        let (peak_a, peak_b) = (peak(&a), peak(&b));
        eprintln!("{key}: peaks {peak_a:.3} and {peak_b:.3}");
        assert_eq!(a.len(), 3_840 * SAMPLES_PER_TICK + 48_000, "{key}");
        assert!(
            peak_a > 0.05 && (peak_a - peak_b).abs() < 0.1 * peak_a,
            "{key}"
        );
        // Settled from the start, as live: no overshoot in the attack.
        let attack = peak(&a[..12_000]);
        assert!(
            attack < 1.1 * peak(&a[12_000..24_000]),
            "{key}: attack {attack}"
        );
        let end = 3_840 * SAMPLES_PER_TICK;
        assert!(
            peak(&a[end - 4_800..end]) > 0.05,
            "{key}: sounds up to the end"
        );
    }
}

#[test]
fn post_fader_group_and_track_keys_reach_the_same_frames_in_the_mix_and_stems() {
    use crate::model::Sidechain;
    let s = song(2, a4_on_the_second_sixteenth(), None);
    let source = TrackId(1);
    let group = TrackId(s.project.next_id);
    let a = InsertId(group.0 + 2);
    let b = InsertId(group.0 + 3);
    let effect = |track| Command::AddInsert {
        strip: StripRef::Track { track },
        plugin: DELAY.into(),
        at: None,
    };
    let bind = |insert, track| Command::SetSidechain {
        insert,
        sidechain: Some(Sidechain {
            source: StripRef::Track { track },
            enabled: true,
        }),
    };
    let tx = Transaction {
        author: Author::User,
        label: "Duck".into(),
        at: At::Now,
        cmds: vec![
            Command::GroupTracks {
                tracks: vec![source],
                name: "Rhythm".into(),
            },
            Command::SetMix {
                track: group,
                gain: Some(0.5),
                pan: Some(-1.),
                mute: None,
                solo: None,
            },
            effect(group),
            effect(TRACK),
            effect(TRACK),
            bind(a, group),
            bind(b, source),
        ],
    };
    let mut job = job(apply_tx(s, &tx, 0).unwrap().session, 0, 960, 0.);
    let lead = ListenPoint::Track(TRACK);
    let rhythm = ListenPoint::Track(group);
    job.stems = vec![lead, rhythm];
    let Some(rendered) = bounce(&job) else { return };
    assert_eq!(rendered.stems.len(), 2);
    let at = 240 * SAMPLES_PER_TICK;
    assert_eq!(first_sound(&left(&rendered.master)), Some(at));
    // The first key has group pan and gain, the second is the member
    // itself. Both must match the note phase despite both insert delays.
    for i in 0..400 {
        let x = 0.5 * (std::f64::consts::TAU * 440. * i as f64 / f64::from(RATE)).cos();
        let k = [0.5 * x, 0.];
        for (c, &side) in k.iter().enumerate() {
            let ducked = x * (1. - side.abs()) * (1. - x.abs());
            for (point, stem) in &rendered.stems {
                let want = if *point == lead {
                    ducked
                } else {
                    assert_eq!(*point, rhythm);
                    side
                };
                assert!(
                    (f64::from(stem[at + i][c]) - want).abs() < 1e-4,
                    "{point:?} frame {i} channel {c}"
                );
            }
            assert!(
                (f64::from(rendered.master[at + i][c]) - ducked - side).abs() < 1e-4,
                "mix frame {i} channel {c}"
            );
        }
    }
}

#[test]
fn group_stems_align_siblings_before_their_shared_inserts_and_returns() {
    use crate::model::{BusId, LanePoint, LaneTarget};
    let session = song(2, a4_all_bar(), Some(1));
    let group = TrackId(session.project.next_id);
    let bus = BusId(group.0 + 1);
    let pan = |track, pan| Command::SetMix {
        track,
        gain: None,
        pan: Some(pan),
        mute: None,
        solo: None,
    };
    let mut cmds = vec![
        Command::GroupTracks {
            tracks: vec![TRACK, TrackId(1)],
            name: "Pair".into(),
        },
        Command::AddBus {
            name: "Monitor".into(),
        },
        Command::AddInsert {
            strip: StripRef::Track { track: group },
            plugin: DELAY.into(),
            at: None,
        },
        Command::SetSend {
            track: group,
            bus,
            level: Some(0.5),
        },
        pan(TRACK, -1.),
        pan(TrackId(1), 1.),
        Command::SetTimelineAutomation {
            track: group,
            target: LaneTarget::Volume,
            points: Some(vec![
                LanePoint {
                    tick: 0,
                    value: 0.25,
                    curve: 0.,
                },
                LanePoint {
                    tick: 60,
                    value: 0.75,
                    curve: 0.,
                },
            ]),
            enabled: None,
            mode: None,
        },
    ];
    for track in &session.project.tracks {
        cmds.push(Command::PlaceClip {
            clip: track.clips[0].id,
            start: 0,
            len: 960,
            offset: None,
        });
    }
    cmds.push(Command::PlayTimeline);
    let tx = Transaction {
        author: Author::User,
        label: "Route".into(),
        at: At::Now,
        cmds,
    };
    let mut job = job(apply_tx(session, &tx, 0).unwrap().session, 0, 60, 0.);
    let pair = ListenPoint::Track(group);
    let member = ListenPoint::Track(TRACK);
    job.stems = vec![member, pair, ListenPoint::Bus(bus)];
    let Some(rendered) = bounce(&job) else { return };
    assert_eq!(rendered.stems.len(), 3);
    assert_eq!(rendered.master.len(), 60 * SAMPLES_PER_TICK);
    for (i, mix) in rendered.master.iter().enumerate() {
        let signal = 0.5 * (std::f64::consts::TAU * 440.0 * i as f64 / f64::from(RATE)).cos();
        let sum = signal * (0.25 + 0.5 * i as f64 / rendered.master.len() as f64);
        let check = |frame: [f32; 2], l: f64, r: f64| {
            for (got, want) in frame.into_iter().zip([l, r]) {
                assert!(
                    (f64::from(got) - want).abs() < 1e-4,
                    "frame {i}: {got} vs {want}"
                );
            }
        };
        check(*mix, 1.5 * sum, 1.5 * sum);
        for (tap, samples) in &rendered.stems {
            if *tap == member {
                check(samples[i], signal, 0.);
            } else {
                let level = if *tap == pair { sum } else { sum * 0.5 };
                check(samples[i], level, level);
            }
        }
    }
}

#[test]
fn timeline_mixer_automation_meets_the_same_samples_in_the_mix_and_stems() {
    use crate::model::{BusId, LanePoint, LaneTarget, SendTap};
    for (delayed, tap) in [(0, SendTap::Post), (1, SendTap::Pre)] {
        let session = song(2, a4_all_bar(), Some(delayed));
        let clip = session.project.tracks[0].clips[0].id;
        let bus = BusId(session.project.next_id);
        let lane = |target, start, end| Command::SetTimelineAutomation {
            track: TRACK,
            target,
            enabled: None,
            mode: None,
            points: Some(vec![
                LanePoint {
                    tick: 0,
                    value: start,
                    curve: 0.,
                },
                LanePoint {
                    tick: 60,
                    value: end,
                    curve: 0.,
                },
            ]),
        };
        let tx = Transaction {
            author: Author::User,
            label: "Ride".into(),
            at: At::Now,
            cmds: vec![
                Command::PlaceClip {
                    clip,
                    start: 0,
                    len: 960,
                    offset: None,
                },
                Command::AddBus { name: "Cue".into() },
                Command::SetSend {
                    track: TRACK,
                    bus,
                    level: Some(0.),
                },
                Command::SetSendTap {
                    track: TRACK,
                    bus,
                    tap,
                },
                Command::SetMix {
                    track: TRACK,
                    gain: Some(0.),
                    pan: None,
                    mute: None,
                    solo: None,
                },
                lane(LaneTarget::Volume, 0., 0.6),
                lane(LaneTarget::Pan, -1., 1.),
                lane(LaneTarget::Send { bus }, 0.5, 0.),
                Command::PlayTimeline,
            ],
        };
        let mut job = job(apply_tx(session, &tx, 0).unwrap().session, 0, 60, 0.);
        let dry = ListenPoint::Track(TRACK);
        job.stems = vec![dry, ListenPoint::Bus(bus)];
        let Some(rendered) = bounce(&job) else { return };
        assert_eq!(rendered.master.len(), 60 * SAMPLES_PER_TICK);
        for (frame, mix) in rendered.master.iter().enumerate() {
            let at = frame as f64 / (60 * SAMPLES_PER_TICK) as f64;
            let source =
                0.5 * (std::f64::consts::TAU * 440.0 * frame as f64 / f64::from(RATE)).cos();
            let gain = 0.6 * at;
            let pan = 2. * at - 1.;
            for (ch, balance) in [1. - pan.max(0.), 1. + pan.min(0.)].into_iter().enumerate() {
                let track = source * gain * balance;
                let send = if tap == SendTap::Pre { source } else { track } * 0.5 * (1. - at);
                let check = |got: f32, want: f64| {
                    assert!(
                        (f64::from(got) - want).abs() < 1e-4,
                        "{tap:?} at {frame} channel {ch}: {got} vs {want}"
                    )
                };
                check(mix[ch], track + send);
                for (point, stem) in &rendered.stems {
                    check(stem[frame][ch], if *point == dry { track } else { send });
                }
            }
        }
    }
}

//! Freeze runs through the offline helpers. Playback must skip the original strip.
use super::*;
use crate::{
    command::{apply, check},
    engine::bounce::{Studio, render_track},
    model::{ClipId, Frozen, Placement, SongTransport},
    projects::{file::Content, folder},
};
use std::sync::Arc;

fn print(s: &Session) -> Option<Arc<Frozen>> {
    let (helper, plugin) = fixtures()?;
    let studio = Studio {
        helper,
        registry: Registry::with(vec![sine_entry(plugin.clone()), delay_entry(plugin)]),
        exports: PathBuf::new(),
        live: None,
    };
    Some(render_track(s, TRACK, &studio, RATE, vec![]).unwrap())
}
fn commit(s: &Session, print: &Arc<Frozen>, replace: bool) -> Session {
    let cmd = Command::CommitRender {
        track: TRACK,
        render: print.clone(),
        replace,
    };
    let (s, _) = apply(s.clone(), &cmd, &Author::User, 0).unwrap();
    check::check(&s.project).unwrap();
    s
}
fn play(s: &Session, ticks: u64) -> Rendered {
    let mut j = job(s.clone(), 0, ticks, 0.);
    j.stems.push(ListenPoint::Track(TRACK));
    bounce(&j).unwrap()
}

#[test]
fn scene_audio_keeps_trimmed_cycles_and_one_shot_ends_across_render() {
    use crate::model::{
        AudioClip, TrackKind,
        audio::{MediaRef, Warp, WarpMarker, WarpMode},
    };
    for (looped, warped, frames) in [(true, false, 96), (false, false, 111), (true, true, 150)] {
        let mut s = song(1, vec![], Some(0));
        let track = Arc::make_mut(&mut s.project.tracks[0]);
        track.kind = TrackKind::Audio;
        track.instrument = None;
        let clip = Arc::make_mut(&mut track.clips[0]);
        clip.len = 4;
        let samples = (1..=200).map(|i| [i as f32 / 256.; 2]).collect();
        let mut audio = AudioClip::new(MediaRef::recorded(RATE, samples).unwrap());
        audio.start = 4;
        audio.end = if looped { 100 } else { 115 };
        audio.looped = looped;
        if warped {
            audio.start = 0;
            let mut warp = Warp::new(120.);
            warp.mode = WarpMode::Repitch;
            warp.markers.push(WarpMarker {
                frame: 100,
                tick: 6,
            });
            audio.warp = Some(warp);
        }
        clip.audio = Some(Arc::new(audio));
        let Some(print) = print(&s) else { return };
        let original = play(&s, 18);
        assert_ne!(original.master[frames - 1], [0.; 2]);
        for replace in [false, true] {
            let result = play(&commit(&s, &print, replace), 18);
            let mismatch = original
                .master
                .iter()
                .zip(&result.master)
                .position(|(a, b)| a != b);
            assert_eq!(
                mismatch, None,
                "looped={looped} warped={warped} replace={replace}"
            );
        }
    }
}

#[test]
fn shared_clips_cannot_silently_change_their_sidechain() {
    use crate::model::{Scene, SceneId, mixer::Sidechain};
    let Some((helper, plugin)) = fixtures() else {
        return;
    };
    let studio = Studio {
        helper,
        registry: Registry::with(vec![sine_entry(plugin.clone()), delay_entry(plugin)]),
        exports: PathBuf::new(),
        live: None,
    };
    let mut s = song(2, vec![note(0, 8, 64)], Some(0));
    for t in &mut s.project.tracks {
        Arc::make_mut(&mut Arc::make_mut(t).clips[0]).len = 16;
    }
    let key = TrackId(1);
    let target = s.project.tracks[0].clips[0].id;
    Arc::make_mut(&mut s.project.tracks[0]).inserts[0].sidechain = Some(Sidechain {
        source: StripRef::Track { track: key },
        enabled: true,
    });
    let t = Arc::make_mut(&mut s.project.tracks[1]);
    let first = t.clips[0].id;
    let mut other = t.clips[0].as_ref().clone();
    other.id = ClipId(10);
    other.notes = Arc::default();
    t.clips.push(Arc::new(other));
    s.project.next_id = 13;
    for (id, clip) in [(11, first), (12, ClipId(10))] {
        s.project.scenes.push(Arc::new(Scene {
            id: SceneId(id),
            allocation: Arc::default(),
            name: format!("Scene {id}"),
            clips: [(TRACK, target), (key, clip)].into(),
        }));
    }
    let result = render_track(&s, TRACK, &studio, RATE, vec![]);
    assert!(matches!(result,Err(why) if why.contains("sidechain")));
    let mut group = key;
    for name in ["Keys", "Band"] {
        let outer = TrackId(s.project.next_id);
        s = apply(
            s,
            &Command::GroupTracks {
                tracks: vec![group],
                name: name.into(),
            },
            &Author::User,
            0,
        )
        .unwrap()
        .0;
        group = outer;
    }
    Arc::make_mut(&mut s.project.tracks[0]).inserts[0]
        .sidechain
        .as_mut()
        .unwrap()
        .source = StripRef::Track { track: group };
    let nested = render_track(&s, TRACK, &studio, RATE, vec![]);
    assert!(
        matches!(nested,Err(why) if why.contains("sidechain")),
        "the source is inside a subgroup"
    );
    let bus = crate::model::BusId(s.project.next_id);
    for cmd in [
        Command::AddBus {
            name: "Return".into(),
        },
        Command::SetSend {
            track: group,
            bus,
            level: Some(1.),
        },
    ] {
        s = apply(s, &cmd, &Author::User, 0).unwrap().0;
    }
    Arc::make_mut(&mut s.project.tracks[0]).inserts[0]
        .sidechain
        .as_mut()
        .unwrap()
        .source = StripRef::Bus { bus };
    let sent = render_track(&s, TRACK, &studio, RATE, vec![]);
    assert!(
        matches!(sent,Err(why) if why.contains("sidechain")),
        "the subgroup also feeds the return"
    );
    Arc::make_mut(&mut s.project.scenes[1])
        .clips
        .insert(key, first);
    assert!(render_track(&s, TRACK, &studio, RATE, vec![]).is_ok());
    // An upstream frozen render can be absent while the target remains available.
    let mut media = crate::model::audio::MediaRef::recorded(RATE, vec![[1.; 2]; 400]).unwrap();
    media.pcm = None;
    let audio = Arc::new(crate::model::AudioClip::new(media));
    Arc::make_mut(&mut s.project.tracks[3]).frozen = Some(Arc::new(Frozen {
        allocation: Arc::default(),
        clips: [(first, audio.clone()), (ClipId(10), audio)].into(),
        timeline: None,
    }));
    check::check(&s.project).unwrap();
    let result = render_track(&s, TRACK, &studio, RATE, vec![]);
    assert!(matches!(result,Err(why) if why.contains("missing sidechain")));
    Arc::make_mut(&mut s.project.tracks[0]).inserts[0].bypass = true;
    assert!(render_track(&s, TRACK, &studio, RATE, vec![]).is_ok());
}

#[test]
fn freeze_keeps_the_mix_live_and_releases_the_original_instrument_and_inserts() {
    let mut s = song(1, vec![note(0, 8, 64)], Some(0));
    let t = Arc::make_mut(&mut s.project.tracks[0]);
    Arc::make_mut(&mut t.clips[0]).len = 16;
    t.mix.gain = 0.25;
    t.mix.pan = -0.5;
    let Some(print) = print(&s) else { return };
    let frozen = commit(&s, &print, false);
    let source = play(&s, 16);
    assert!(source.master.iter().any(|f| f[0] != 0.));
    let result = play(&frozen, 16);
    assert_eq!(result.master, source.master);
    assert_eq!(result.stems, source.stems);
    // A cold replay must work even when none of the original devices is installed.
    let cold = render(
        &job(frozen.clone(), 0, 16, 0.),
        std::path::Path::new("no-plugin-helper"),
        &Registry::default(),
        &|_| {},
    )
    .unwrap();
    assert_eq!(cold.master, source.master);
    assert_eq!(supervisor::all_slots(&frozen.project).len(), 2);
    let content = Content::of(&frozen.project, &frozen.perf, vec![]);
    let restored = folder::read(&folder::files(&content).unwrap()).unwrap();
    assert_eq!(restored, content);
    let edit = Command::SetMix {
        track: TRACK,
        gain: Some(0.),
        pan: None,
        mute: None,
        solo: None,
    };
    let (quiet, _) = apply(frozen.clone(), &edit, &Author::User, 0).unwrap();
    assert!(play(&quiet, 16).master.iter().all(|f| *f == [0.; 2]));
    let (thawed, _) = apply(
        frozen.clone(),
        &Command::UnfreezeTrack { track: TRACK },
        &Author::User,
        0,
    )
    .unwrap();
    assert_eq!(thawed.project.tracks, s.project.tracks);
    let audio = commit(&frozen, &print, true);
    let track = &audio.project.tracks[0];
    assert!(track.is_audio());
    assert!(track.instrument.is_none() && track.inserts.is_empty() && track.frozen.is_none());
    assert_eq!(track.clips[0].id, ClipId(1));
    assert!(track.clips[0].notes.is_empty());
    assert_eq!(play(&audio, 16).master, source.master);
}

#[test]
fn group_and_return_process_the_print_exactly_once() {
    use crate::model::{BusId, SendTap};
    let mut s = song(1, vec![note(3, 5, 69)], Some(0));
    let t = Arc::make_mut(&mut s.project.tracks[0]);
    Arc::make_mut(&mut t.clips[0]).len = 16;
    t.mix.gain = 0.25;
    t.mix.pan = -1.;
    let group = TrackId(s.project.next_id);
    let bus = BusId(group.0 + 1);
    for cmd in [
        Command::GroupTracks {
            tracks: vec![TRACK],
            name: "Group".into(),
        },
        Command::AddBus {
            name: "Return".into(),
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
        Command::AddInsert {
            strip: StripRef::Track { track: group },
            plugin: DELAY.into(),
            at: None,
        },
        Command::AddInsert {
            strip: StripRef::Bus { bus },
            plugin: DELAY.into(),
            at: None,
        },
    ] {
        s = apply(s, &cmd, &Author::User, 0).unwrap().0;
    }
    let Some(print) = print(&s) else { return };
    let routed = |s| {
        let mut j = job(s, 0, 16, 0.);
        j.stems = vec![ListenPoint::Track(group), ListenPoint::Bus(bus)];
        bounce(&j).unwrap()
    };
    let original = routed(s.clone());
    assert!(
        original
            .stems
            .iter()
            .all(|(_, samples)| first_sound(&left(samples)) == Some(3 * SAMPLES_PER_TICK))
    );
    for replace in [false, true] {
        let result = routed(commit(&s, &print, replace));
        assert_eq!(result.stems, original.stems);
        assert_eq!(result.master, original.master);
    }
}

#[test]
fn long_arrangements_keep_one_source_with_contiguous_nonlooping_slices() {
    use crate::{
        command::MAX_CLIP_TICKS as LIMIT,
        model::{AudioClip, TimelinePrint, audio::MediaRef},
    };
    let mut s = song(1, vec![], None);
    let t = Arc::make_mut(&mut s.project.tracks[0]);
    t.timeline = vec![Placement {
        clip: ClipId(1),
        start: LIMIT,
        len: 12,
        offset: 8,
    }];
    let mut clip = AudioClip::new(MediaRef::recorded(RATE, vec![[1.; 2]; 100]).unwrap());
    clip.looped = false;
    let audio = Arc::new(clip);
    let print = Arc::new(Frozen {
        allocation: Arc::default(),
        clips: [(ClipId(1), audio.clone())].into(),
        timeline: Some(TimelinePrint {
            len: LIMIT + 18,
            audio,
        }),
    });
    let s = commit(&s, &print, true);
    let t = &s.project.tracks[0];
    assert_eq!(t.timeline.len(), 2);
    assert_eq!(t.timeline[0].end(), LIMIT);
    let clip = t.timeline[0].clip;
    assert_eq!(
        t.timeline[1],
        Placement {
            clip,
            start: LIMIT,
            len: 18,
            offset: LIMIT
        }
    );
    assert!(
        !s.project
            .clip(clip)
            .unwrap()
            .1
            .audio
            .as_ref()
            .unwrap()
            .looped
    );
}

#[test]
fn freeze_preserves_arranged_gaps_offsets_and_tempo_changes_through_bounce_in_place() {
    let mut s = song(1, vec![note(3, 3, 69)], Some(0));
    let t = Arc::make_mut(&mut s.project.tracks[0]);
    Arc::make_mut(&mut t.clips[0]).len = 12;
    t.timeline = vec![
        Placement {
            clip: ClipId(1),
            start: 5,
            len: 10,
            offset: 2,
        },
        Placement {
            clip: ClipId(1),
            start: 27,
            len: 14,
            offset: 0,
        },
    ];
    s.project.tempo_changes.push(crate::model::TempoChange {
        tick: 19,
        bpm: 140.,
        ramp: true,
    });
    s.perf.song = Some(SongTransport {
        timeline: true,
        ..Default::default()
    });
    let Some(print) = print(&s) else { return };
    let source = play(&s, 41);
    assert!(
        source.master[..5 * SAMPLES_PER_TICK]
            .iter()
            .all(|f| *f == [0.; 2])
    );
    assert!(source.master.iter().any(|f| f[0] != 0.));
    for replace in [false, true] {
        let after = commit(&s, &print, replace);
        let result = play(&after, 41);
        assert_eq!(source.master.len(), result.master.len());
        let delta = source
            .master
            .iter()
            .zip(&result.master)
            .map(|(x, y)| (x[0] - y[0]).abs())
            .fold(0., f32::max);
        assert!(
            delta < 0.00001,
            "assembled print changed the mix by {delta} (replace={replace})"
        );
    }
}
#[test]
fn frozen_devices_clips_and_recording_destinations_are_protected_for_every_writer() {
    let s = song(1, vec![], Some(0));
    let Some(print) = print(&s) else { return };
    let frozen = commit(&s, &print, false);
    let edits = [
        Command::SetInstrument {
            track: TRACK,
            plugin: None,
        },
        Command::SetParam {
            track: TRACK,
            plugin: SINE.into(),
            id: 0,
            value: 0.25,
        },
        Command::SetMidiOut {
            track: TRACK,
            port: Some("keys".into()),
            channel: None,
        },
        Command::RenameClip {
            clip: ClipId(1),
            name: "Changed".into(),
        },
        Command::ArmTrack {
            track: TRACK,
            armed: true,
        },
        Command::Record { track: Some(TRACK) },
    ];
    for author in [
        Author::Agent("Keys".into()),
        Author::Mcp,
        Author::Api,
        Author::User,
    ] {
        for edit in &edits {
            assert!(
                apply(frozen.clone(), edit, &author, 0).is_err(),
                "{author:?} {edit:?}"
            );
        }
    }
    let mut armed = s;
    armed.perf.arming.tracks.insert(TRACK);
    assert!(
        apply(
            armed,
            &Command::CommitRender {
                track: TRACK,
                render: print,
                replace: false
            },
            &Author::User,
            0
        )
        .is_err()
    );
}

#[test]
fn stop_writes_frozen_volume_but_keeps_the_device_envelope() {
    use crate::model::{AutomationMode, LanePoint, LaneTarget, TimelineLane};
    let mut s = song(1, vec![note(0, 8, 64)], None);
    let t = Arc::make_mut(&mut s.project.tracks[0]);
    Arc::make_mut(&mut t.clips[0]).len = 16;
    t.timeline = vec![Placement {
        clip: ClipId(1),
        start: 0,
        len: 16,
        offset: 0,
    }];
    let write = |target| {
        Arc::new(TimelineLane {
            target,
            enabled: true,
            mode: AutomationMode::Write,
            points: vec![
                LanePoint {
                    tick: 0,
                    value: 0.25,
                    curve: 0.,
                },
                LanePoint {
                    tick: 12,
                    value: 0.75,
                    curve: 0.,
                },
            ],
        })
    };
    let device = write(LaneTarget::Parameter {
        insert: None,
        id: 0,
    });
    let volume = write(LaneTarget::Volume);
    t.automation_lanes = vec![volume.clone(), device.clone()];
    let Some(print) = print(&s) else { return };
    let mut session = commit(&s, &print, false);
    for cmd in [
        Command::ArmAutomation {
            armed: true,
            punch_in: false,
            punch_out: false,
        },
        Command::PlayTimeline,
    ] {
        session = apply(session, &cmd, &Author::User, 0).unwrap().0;
    }
    assert!(session.perf.writing.is_some());
    let (stopped, _) = apply(session, &Command::Stop, &Author::User, 8).unwrap();
    assert!(!stopped.perf.playing);
    let lanes = &stopped.project.tracks[0].automation_lanes;
    assert_eq!(lanes[1], device);
    assert_ne!(lanes[0], volume);
}

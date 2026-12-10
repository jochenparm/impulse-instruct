use crate::command::{
    At, Author, Command, NoteSpec, Refusal, Session, Transaction, apply, apply_tx,
};
use crate::model::{ClipId, LockTarget, SceneId, SongSlot, TrackId};
use crate::sequencer::render::{EventKind, Events, RenderState, compile_playback, render_block};
use crate::ui::step_grid::edit_cells;

const LEAD: TrackId = TrackId(0);
const PAD: TrackId = TrackId(3);
const INTRO: SceneId = SceneId(5);
const VERSE: SceneId = SceneId(6);
const BAR: u64 = 3840;

fn note(pitch: u8, len: u32) -> NoteSpec {
    NoteSpec {
        start: 0,
        len,
        pitch,
        vel: None,
        prob: None,
        ratchet: None,
        cond: None,
    }
}

fn transaction(cmds: Vec<Command>) -> Transaction {
    Transaction {
        author: Author::User,
        label: "Arrange".into(),
        at: At::Now,
        cmds,
    }
}

fn setup(looped: bool) -> Session {
    let clip = |track, name: &str, pitch, len| Command::AddClip {
        track,
        name: Some(name.into()),
        bars: Some(2),
        notes: Some(vec![note(pitch, len)]),
        launch: None,
    };
    let cell = |scene, track, id| Command::SetSceneClip {
        scene,
        track,
        clip: Some(ClipId(id)),
    };
    let tx = transaction(vec![
        Command::AddTrack {
            name: "Lead".into(),
            role: None,
        },
        clip(LEAD, "A", 60, 6000),
        clip(LEAD, "B", 67, 6000),
        Command::AddTrack {
            name: "Pad".into(),
            role: None,
        },
        clip(PAD, "Held", 48, 6000),
        Command::AddScene {
            name: "Intro".into(),
        },
        Command::AddScene {
            name: "Verse".into(),
        },
        cell(INTRO, LEAD, 1),
        cell(INTRO, PAD, 4),
        cell(VERSE, LEAD, 2),
        Command::SetSong {
            slots: vec![
                SongSlot {
                    scene: INTRO,
                    bars: 1,
                },
                SongSlot {
                    scene: VERSE,
                    bars: 1,
                },
            ],
            looped,
        },
        Command::PlaySong,
    ]);
    apply_tx(Session::default(), &tx, 0).unwrap().session
}

#[test]
fn a_project_saved_before_scenes_loads_with_an_empty_chain() {
    let mut json = serde_json::to_value(setup(false).project).unwrap();
    let object = json.as_object_mut().unwrap();
    object.remove("scenes");
    object.remove("song");
    let project: crate::model::Project = serde_json::from_value(json).unwrap();
    assert!(project.scenes.is_empty() && project.song.slots.is_empty());
    assert_eq!(project.track(LEAD).unwrap().clips.len(), 2);
}

#[test]
fn empty_repeat_wrap_and_final_slot_match_the_song_chain_rules() {
    let mut s = setup(false).project.song.as_ref().clone();
    s.slots[0].bars = 2;
    assert_eq!(
        (0..4).map(|bar| s.slot_at(bar)).collect::<Vec<_>>(),
        [Some(0), Some(0), Some(1), None]
    );
    s.looped = true;
    assert_eq!(s.slot_at(3), Some(0));
    s.slots.swap(0, 1);
    assert_eq!(
        s.slots[1],
        SongSlot {
            scene: INTRO,
            bars: 2
        }
    );
    s.slots.clear();
    assert_eq!(s.slot_at(0), None);
}

#[test]
fn cells_validate_their_track_and_locks_and_removal_cleans_references() {
    let s = setup(false);
    let wrong = Command::SetSceneClip {
        scene: INTRO,
        track: LEAD,
        clip: Some(ClipId(4)),
    };
    assert!(matches!(
        apply(s.clone(), &wrong, &Author::User, 0),
        Err(Refusal::Invalid(_))
    ));
    let missing = Command::SetSong {
        slots: vec![SongSlot {
            scene: SceneId(45),
            bars: 1,
        }],
        looped: false,
    };
    assert_eq!(
        apply(s.clone(), &missing, &Author::User, 0).unwrap_err(),
        Refusal::NoScene(SceneId(45))
    );
    let zero = Command::SetSong {
        slots: vec![SongSlot {
            scene: INTRO,
            bars: 0,
        }],
        looped: false,
    };
    assert!(apply(s.clone(), &zero, &Author::User, 0).is_err());
    let lock = LockTarget::Clip(ClipId(1));
    let (s, _) = apply(s, &Command::Lock { target: lock }, &Author::User, 0).unwrap();
    assert_eq!(
        apply(
            s.clone(),
            &Command::LaunchScene { scene: INTRO },
            &Author::Agent("Producer".into()),
            BAR
        )
        .unwrap_err(),
        Refusal::Locked(lock)
    );
    let (s, _) = apply(
        s,
        &Command::RemoveClip { clip: ClipId(1) },
        &Author::User,
        0,
    )
    .unwrap();
    assert!(!s.project.scene(INTRO).unwrap().clips.contains_key(&LEAD));
    let (s, _) = apply(s, &Command::RemoveTrack { track: PAD }, &Author::User, 0).unwrap();
    assert!(s.project.scene(INTRO).unwrap().clips.is_empty());
    let (s, _) = apply(s, &Command::RemoveScene { scene: VERSE }, &Author::User, 0).unwrap();
    assert_eq!(
        s.project.song.slots,
        [SongSlot {
            scene: INTRO,
            bars: 1
        }]
    );
}

#[test]
fn a_live_scene_takes_over_only_its_assigned_tracks() {
    let (s, _) = apply(
        setup(true),
        &Command::LaunchScene { scene: VERSE },
        &Author::User,
        BAR,
    )
    .unwrap();
    assert_eq!(s.perf.active[&LEAD].clip, ClipId(2));
    assert_eq!(s.perf.active[&LEAD].launch, BAR);
    let snap = compile_playback(&s.project, &s.perf, Some(BAR));
    let song = snap.song.unwrap();
    assert!(!song.lanes.contains_key(&LEAD));
    assert_eq!(song.active(&song.lanes[&PAD], BAR).unwrap().1, 0);
}

#[test]
fn a_track_carries_its_last_launch_across_a_loop_with_an_empty_first_cell() {
    let (s, _) = apply(
        setup(true),
        &Command::SetSceneClip {
            scene: INTRO,
            track: LEAD,
            clip: None,
        },
        &Author::User,
        0,
    )
    .unwrap();
    let song = compile_playback(&s.project, &s.perf, None).song.unwrap();
    assert!(song.active(&song.lanes[&LEAD], 0).is_none());
    assert_eq!(
        song.active(&song.lanes[&LEAD], BAR * 2)
            .map(|(p, launch)| (p.clip, launch)),
        Some((ClipId(2), BAR))
    );
    assert_eq!(song.next_boundary(BAR * 2), Some(BAR * 3));
}

fn song_events(
    session: &Session,
    block: u32,
    frames: u64,
) -> (Vec<(u64, TrackId, EventKind)>, RenderState) {
    let snap = compile_playback(&session.project, &session.perf, None);
    let mut state = RenderState::default();
    state.play_from(0.0);
    let mut out = Events::with_capacity(256);
    let mut events = Vec::new();
    let mut elapsed = 0;
    while elapsed < frames {
        let n = u64::from(block).min(frames - elapsed) as u32;
        // At this sample rate and tempo, every tick is one sample.
        render_block(&snap, None, &mut state, n, 1920.0, &mut out);
        events.extend(
            out.as_slice()
                .iter()
                .map(|e| (elapsed + u64::from(e.frame), e.track, e.kind)),
        );
        elapsed += u64::from(n);
    }
    (events, state)
}

#[test]
fn scenes_switch_on_the_bar_sample_and_a_one_shot_stops_without_a_phantom_restart() {
    for block in [64, 127, 256, 5000] {
        let (events, state) = song_events(&setup(false), block, BAR * 2 + 30);
        let on = |pitch| EventKind::NoteOn { pitch, vel: 100 };
        let off = |pitch| EventKind::NoteOff { pitch };
        assert_eq!(
            events,
            vec![
                (0, LEAD, on(60)),
                (0, PAD, on(48)),
                (BAR, LEAD, off(60)),
                (BAR, LEAD, on(67)),
                (6000, PAD, off(48)),
                (BAR * 2, LEAD, off(67))
            ],
            "block size {block}"
        );
        assert!(!state.playing);
        assert_eq!(state.tick(), (BAR * 2) as f64);
    }
}

#[test]
fn a_loop_restarts_the_first_scene_at_the_terminal_bar() {
    let (events, state) = song_events(&setup(true), 127, BAR * 2 + 30);
    assert!(state.playing);
    assert!(events.contains(&(
        BAR * 2,
        LEAD,
        EventKind::NoteOn {
            pitch: 60,
            vel: 100
        }
    )));
    assert!(events.contains(&(
        BAR * 2,
        PAD,
        EventKind::NoteOn {
            pitch: 48,
            vel: 100
        }
    )));
}

#[test]
fn step_edits_preserve_unpainted_notes_and_clip_a_partial_last_cell() {
    let mut clip = (*setup(false).project.clip(ClipId(1)).unwrap().1)
        .as_ref()
        .clone();
    clip.len = 300;
    let cmds = edit_cells(
        &clip,
        &[((0, 60), false), ((1, 61), true), ((2, 62), true)]
            .into_iter()
            .collect(),
    );
    assert!(matches!(&cmds[0], Command::RemoveNotes{ids,..} if ids == &[clip.notes[0].id]));
    assert!(
        matches!(&cmds[1], Command::AddNotes{notes,..} if notes.len()==1 && (notes[0].start,notes[0].len,notes[0].pitch)==(240,60,61))
    );
}

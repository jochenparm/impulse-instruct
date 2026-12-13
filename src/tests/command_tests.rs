// ─── tests/command_tests.rs ──────────────────────────────────────────────────
// The command set: transactions are all-or-nothing, locks refuse everyone but
// the user, players write only their own tracks, notes are checked, and undo
// is keeping the old project.

use crate::command::{
    Applied, At, Author, Command, Created, NoteSpec, Refusal, Session, Transaction, apply, apply_tx,
};
use crate::history::History;
use crate::model::{ClipId, Cond, LockTarget, Role, TrackId};

fn tx(author: Author, cmds: Vec<Command>) -> Transaction {
    Transaction {
        author,
        label: "test".into(),
        at: At::Now,
        cmds,
    }
}

fn run(session: Session, author: Author, cmds: Vec<Command>) -> Result<Applied, Refusal> {
    apply_tx(session, &tx(author, cmds), 0)
}

fn note(start: u32, pitch: u8) -> NoteSpec {
    NoteSpec {
        start,
        len: 240,
        pitch,
        vel: None,
        prob: None,
        ratchet: None,
        cond: None,
    }
}

/// A session with track 0 "Bass" and its one-bar clip 1.
fn bass() -> Session {
    let cmds = vec![
        Command::AddTrack {
            name: "Bass".into(),
            role: Some(Role::Bass),
        },
        Command::AddClip {
            track: TrackId(0),
            name: Some("A".into()),
            bars: None,
            notes: Some(vec![note(480, 36), note(0, 36)]),
            launch: Some(true),
        },
    ];
    run(Session::default(), Author::User, cmds).unwrap().session
}

#[test]
fn arming_another_track_preserves_the_first_and_never_starts_a_take_on_play() {
    use crate::model::RecordInput;
    let [a, b] = [TrackId(0), TrackId(2)];
    let single = run(
        bass(),
        Author::User,
        vec![
            Command::AddTrack {
                name: "Keys".into(),
                role: None,
            },
            Command::Record { track: Some(a) },
        ],
    )
    .unwrap()
    .session;
    let arm = Command::ArmTrack {
        track: b,
        armed: true,
    };
    let set = |name: &str| Command::SetRecordInput {
        track: b,
        input: RecordInput::Port { name: name.into() },
    };
    for author in [Author::Agent("Producer".into()), Author::Mcp] {
        for cmd in [arm.clone(), set("Keyboard")] {
            assert!(run(single.clone(), author.clone(), vec![cmd]).is_err());
        }
    }
    for name in ["  ", &"x".repeat(crate::model::routing::MAX_NAME + 1)] {
        assert!(run(single.clone(), Author::Api, vec![set(name)]).is_err());
    }
    let playing = run(single.clone(), Author::User, vec![Command::Play])
        .unwrap()
        .session;
    assert!(run(playing, Author::User, vec![arm.clone()]).is_err());
    let both = run(
        single,
        Author::Api,
        vec![arm, set("Keyboard"), Command::Play],
    )
    .unwrap()
    .session;
    assert_eq!(both.perf.arming.tracks, [a, b].into());
    assert_eq!(both.perf.record, None);
    assert!(both.perf.playing);
    assert!(
        run(
            both.clone(),
            Author::Mcp,
            vec![Command::RemoveTrack { track: b }]
        )
        .is_err()
    );
    let one = run(
        both,
        Author::User,
        vec![Command::ArmTrack {
            track: b,
            armed: false,
        }],
    )
    .unwrap()
    .session;
    assert!(one.perf.armed(a));
    assert!(!one.perf.armed(b));
    assert_eq!(
        one.perf.arming.input(b),
        &RecordInput::Port {
            name: "Keyboard".into()
        }
    );
    let off = run(one, Author::User, vec![Command::Record { track: None }]).unwrap();
    assert!(!off.session.perf.has_armed());
}

#[test]
fn recording_is_controlled_by_the_musician_while_other_tracks_remain_editable() {
    let arm = Command::Record {
        track: Some(TrackId(0)),
    };
    let s = bass();
    let armed = run(s.clone(), Author::User, vec![arm.clone()])
        .unwrap()
        .session;
    for author in [Author::Agent("Producer".into()), Author::Mcp] {
        assert!(run(s.clone(), author.clone(), vec![arm.clone()]).is_err());
        for cmd in [
            Command::Record { track: None },
            Command::Play,
            Command::PlayTimeline,
            Command::RemoveTrack { track: TrackId(0) },
        ] {
            assert!(run(armed.clone(), author.clone(), vec![cmd]).is_err());
        }
        let playing = run(armed.clone(), Author::User, vec![Command::Play])
            .unwrap()
            .session;
        assert!(run(playing.clone(), author.clone(), vec![Command::Stop]).is_err());
        run(
            playing,
            author,
            vec![Command::AddTrack {
                name: "Chords".into(),
                role: None,
            }],
        )
        .unwrap();
    }
    let removed = run(
        armed,
        Author::User,
        vec![Command::RemoveTrack { track: TrackId(0) }],
    )
    .unwrap();
    assert_eq!(removed.session.perf.record, None);
}

#[test]
fn a_transaction_creates_ids_and_bumps_the_revision_once() {
    let applied = run(
        Session::default(),
        Author::User,
        vec![
            Command::AddTrack {
                name: "Drums".into(),
                role: Some(Role::Drums),
            },
            Command::AddClip {
                track: TrackId(0),
                name: None,
                bars: Some(2),
                notes: None,
                launch: None,
            },
        ],
    )
    .unwrap();
    assert_eq!(
        applied.created,
        [Created::Track(TrackId(0)), Created::Clip(ClipId(1))]
    );
    let p = &applied.session.project;
    assert_eq!(p.rev, 1);
    assert_eq!(p.tracks[0].clips[0].len, 2 * 3840);
    assert_eq!(p.tracks[0].clips[0].name, "Clip 1");
}

#[test]
fn a_failing_command_leaves_the_whole_transaction_unapplied() {
    let before = bass();
    let result = run(
        before.clone(),
        Author::User,
        vec![
            Command::SetTempo { bpm: 140.0 },
            Command::RemoveClip { clip: ClipId(99) },
        ],
    );
    assert_eq!(result.unwrap_err(), Refusal::NoClip(ClipId(99)));
    // The caller still holds `before`: nothing changed it.
    assert_eq!(before.project.tempo.bpm, 120.0);
}

#[test]
fn notes_are_sorted_and_numbered_in_order_of_writing() {
    let s = bass();
    let clip = &s.project.tracks[0].clips[0];
    let starts: Vec<(u32, u32)> = clip.notes.iter().map(|n| (n.id, n.start)).collect();
    assert_eq!(starts, [(2, 0), (1, 480)]);
    let s = run(
        s,
        Author::User,
        vec![Command::AddNotes {
            clip: ClipId(1),
            notes: vec![note(240, 38)],
        }],
    )
    .unwrap()
    .session;
    let ids: Vec<u32> = s.project.tracks[0].clips[0]
        .notes
        .iter()
        .map(|n| n.id)
        .collect();
    assert_eq!(ids, [2, 3, 1]);
}

#[test]
fn bad_notes_are_refused_with_a_reason() {
    let bad = [
        NoteSpec {
            pitch: 128,
            ..note(0, 0)
        },
        NoteSpec {
            vel: Some(0),
            ..note(0, 60)
        },
        NoteSpec {
            prob: Some(1.5),
            ..note(0, 60)
        },
        NoteSpec {
            ratchet: Some(9),
            ..note(0, 60)
        },
        NoteSpec {
            cond: Some(Cond { a: 3, b: 2 }),
            ..note(0, 60)
        },
        NoteSpec {
            len: 0,
            ..note(0, 60)
        },
        note(3840, 60),
    ];
    for spec in bad {
        let result = run(
            bass(),
            Author::User,
            vec![Command::AddNotes {
                clip: ClipId(1),
                notes: vec![spec],
            }],
        );
        assert!(matches!(result, Err(Refusal::Invalid(_))), "{spec:?}");
    }
}

#[test]
fn locks_refuse_every_author_but_the_user() {
    let s = run(
        bass(),
        Author::User,
        vec![Command::Lock {
            target: LockTarget::Clip(ClipId(1)),
        }],
    )
    .unwrap()
    .session;
    let write = Command::WriteNotes {
        clip: ClipId(1),
        notes: vec![],
    };
    for author in [Author::Agent("Producer".into()), Author::Api, Author::Mcp] {
        let refused = run(s.clone(), author, vec![write.clone()]);
        assert_eq!(
            refused.unwrap_err(),
            Refusal::Locked(LockTarget::Clip(ClipId(1)))
        );
    }
    assert!(run(s.clone(), Author::User, vec![write]).is_ok());
    // Nobody but the user may unlock either.
    let unlock = Command::Unlock {
        target: LockTarget::Clip(ClipId(1)),
    };
    assert_eq!(
        run(s, Author::Api, vec![unlock]).unwrap_err(),
        Refusal::UserOnly
    );
}

#[test]
fn a_locked_track_also_refuses_launching_and_removing() {
    let s = run(
        bass(),
        Author::User,
        vec![Command::Lock {
            target: LockTarget::Track(TrackId(0)),
        }],
    )
    .unwrap()
    .session;
    let agent = Author::Agent("Producer".into());
    for cmd in [
        Command::StopClip { track: TrackId(0) },
        Command::LaunchClip { clip: ClipId(1) },
        Command::RemoveTrack { track: TrackId(0) },
        Command::RenameTrack {
            track: TrackId(0),
            name: "x".into(),
        },
        Command::SetTrackColor {
            track: TrackId(0),
            color: 3,
        },
    ] {
        assert!(
            matches!(
                run(s.clone(), agent.clone(), vec![cmd.clone()]),
                Err(Refusal::Locked(_))
            ),
            "{cmd:?}"
        );
    }
}

#[test]
fn players_write_only_their_own_tracks() {
    let mut s = bass();
    let mut track = crate::model::Track::clone(&s.project.tracks[0]);
    track.owner = Some("Bassist".into());
    s.project.tracks[0] = std::sync::Arc::new(track);
    let write = vec![Command::WriteNotes {
        clip: ClipId(1),
        notes: vec![note(0, 40)],
    }];
    let refused = run(s.clone(), Author::Agent("Drummer".into()), write.clone());
    assert_eq!(
        refused.unwrap_err(),
        Refusal::NotYours {
            track: TrackId(0),
            owner: "Bassist".into()
        }
    );
    assert!(run(s.clone(), Author::Agent("Bassist".into()), write.clone()).is_ok());
    assert!(run(s, Author::User, write).is_ok());
}

#[test]
fn moving_notes_stays_inside_the_clip_and_the_midi_range() {
    let s = bass();
    let up = |semitones, ticks| Command::MoveNotes {
        clip: ClipId(1),
        ids: vec![1],
        ticks,
        semitones,
    };
    let moved = run(s.clone(), Author::User, vec![up(12, -480)])
        .unwrap()
        .session;
    let notes = &moved.project.tracks[0].clips[0].notes;
    let n = *notes.iter().find(|n| n.id == 1).unwrap();
    assert_eq!((n.id, n.start, n.pitch), (1, 0, 48));
    assert!(run(s.clone(), Author::User, vec![up(100, 0)]).is_err());
    assert!(run(s, Author::User, vec![up(0, -481)]).is_err());
}

#[test]
fn editing_notes_keeps_their_ids_and_changes_only_the_given_fields() {
    let s = bass();
    let edit = |ids: Vec<u32>, vel, cond| Command::EditNotes {
        clip: ClipId(1),
        ids,
        len: None,
        vel,
        prob: None,
        ratchet: None,
        cond,
    };
    let all = Command::EditNotes {
        clip: ClipId(1),
        ids: vec![1],
        len: Some(120),
        vel: Some(64),
        prob: Some(0.5),
        ratchet: Some(3),
        cond: Some(Cond { a: 2, b: 4 }),
    };
    let edited = run(s.clone(), Author::User, vec![all]).unwrap().session;
    let find = |s: &Session, id| {
        *s.project.tracks[0].clips[0]
            .notes
            .iter()
            .find(|n| n.id == id)
            .unwrap()
    };
    let one = find(&edited, 1);
    assert_eq!(
        (
            one.start,
            one.pitch,
            one.len,
            one.vel,
            one.prob,
            one.ratchet
        ),
        (480, 36, 120, 64, 0.5, 3)
    );
    assert_eq!(one.cond, Cond { a: 2, b: 4 });
    assert_eq!(find(&edited, 2), find(&s, 2));

    let again = run(
        edited.clone(),
        Author::User,
        vec![edit(vec![1], Some(90), None)],
    )
    .unwrap()
    .session;
    let one = find(&again, 1);
    assert_eq!((one.len, one.vel, one.ratchet), (120, 90, 3));
    assert_eq!(one.cond, Cond { a: 2, b: 4 });

    for bad in [
        edit(vec![1], Some(0), None),
        edit(vec![1], None, Some(Cond { a: 3, b: 2 })),
        edit(vec![1, 9], Some(90), None),
    ] {
        assert!(run(s.clone(), Author::User, vec![bad]).is_err());
    }
    let locked = run(
        s,
        Author::User,
        vec![Command::Lock {
            target: LockTarget::Clip(ClipId(1)),
        }],
    )
    .unwrap()
    .session;
    let soft = vec![edit(vec![1], Some(30), None)];
    assert_eq!(
        run(
            locked.clone(),
            Author::Agent("Bassist".into()),
            soft.clone()
        )
        .unwrap_err(),
        Refusal::Locked(LockTarget::Clip(ClipId(1)))
    );
    assert!(run(locked, Author::User, soft).is_ok());
}

#[test]
fn audio_edits_are_atomic_and_keep_the_recording_and_clip_identity() {
    use crate::command::catalog::from_named;
    use crate::model::{
        AudioClip,
        audio::{MediaRef, Pcm},
    };
    use serde_json::{Value, json};
    use std::sync::Arc;

    let pcm = Arc::new(Pcm::new(48000, vec![[0.25; 2]; 500]));
    let audio = AudioClip::new(MediaRef {
        ext: "wav".into(),
        sha256: "af".repeat(32),
        frames: 500,
        sample_rate: 48000,
        channels: 2,
        pcm: Some(pcm.clone()),
    });
    let before = Session {
        project: crate::tests::project_folder_tests::with_audio(audio).project,
        ..Default::default()
    };
    let edit = |mut args: Value| {
        args["clip"] = json!(1);
        from_named("edit_audio_clip", args.as_object().unwrap().clone()).unwrap()
    };
    let patch = edit(
        json!({"start":50,"end":450,"gain":0.5,"reverse":true,"looped":false,"fade_in":{"ticks":3,"curve":-1.0},"fade_out":{"ticks":5,"curve":0.5}}),
    );
    assert!(matches!(
        run(bass(), Author::User, vec![patch.clone()]),
        Err(Refusal::Invalid(_))
    ));
    let applied = run(before.clone(), Author::Api, vec![patch.clone()]).unwrap();
    let after = applied.session;
    assert_eq!(after.project.rev, before.project.rev + 1);
    let old = &before.project.tracks[0].clips[0];
    let new = &after.project.tracks[0].clips[0];
    assert!(old.same_instance(new));
    assert_eq!(old.audio.as_ref().unwrap().start, 0);
    let a = new.audio.as_ref().unwrap();
    assert!(Arc::ptr_eq(&pcm, a.media.pcm().unwrap()));
    assert_eq!(
        (a.start, a.end, a.gain, a.looped, a.reverse),
        (50, 450, 0.5, false, true)
    );
    assert_eq!((a.fade_in.ticks, a.fade_out.curve), (3, 0.5));
    let pins = |tick: u32| {
        let args = json!({"clip":1, "warp":{"enabled":true, "mode":"tones", "bpm":120., "transpose":-1, "detune":-50, "markers":[{"frame":200,"tick":tick}]}});
        from_named("set_audio_warp", args.as_object().unwrap().clone()).unwrap()
    };
    assert!(matches!(
        run(after.clone(), Author::Api, vec![pins(20)]),
        Err(Refusal::Invalid(_))
    ));
    let warped = run(after.clone(), Author::Api, vec![pins(10)])
        .unwrap()
        .session;
    let shifted = warped.project.tracks[0].clips[0].audio.as_ref().unwrap();
    assert!(Arc::ptr_eq(&pcm, shifted.media.pcm().unwrap()));
    assert_eq!(shifted.warped().unwrap().warp.semitones(), -1.5);
    assert!(a.warp.is_none());
    let changed = run(
        after.clone(),
        Author::User,
        vec![edit(json!({"gain":1.0,"reverse":null}))],
    )
    .unwrap()
    .session;
    let clip = changed.project.tracks[0].clips[0].audio.as_ref().unwrap();
    assert_eq!(
        (clip.gain, clip.reverse, clip.start, clip.fade_out),
        (1., true, 50, a.fade_out)
    );
    for args in [
        json!({"start":450}),
        json!({"end":501}),
        json!({"gain":-1.0}),
        json!({"fade_out":{"ticks":21,"curve":0.0}}),
        json!({"fade_in":{"ticks":1,"curve":1.01}}),
    ] {
        assert!(matches!(
            run(after.clone(), Author::User, vec![edit(args)]),
            Err(Refusal::Invalid(_))
        ));
    }
    let locked = run(
        after,
        Author::User,
        vec![Command::Lock {
            target: LockTarget::Clip(ClipId(1)),
        }],
    )
    .unwrap()
    .session;
    assert!(matches!(
        run(
            locked.clone(),
            Author::Agent("Producer".into()),
            vec![pins(10)]
        ),
        Err(Refusal::Locked(_))
    ));
    assert!(matches!(
        run(locked, Author::Agent("Producer".into()), vec![patch]),
        Err(Refusal::Locked(_))
    ));
}

#[test]
fn shortening_a_clip_drops_the_notes_past_its_end() {
    let s = run(
        bass(),
        Author::User,
        vec![Command::SetClipLength {
            clip: ClipId(1),
            len: 480,
        }],
    )
    .unwrap()
    .session;
    let clip = &s.project.tracks[0].clips[0];
    assert_eq!(clip.len, 480);
    assert_eq!(clip.notes.len(), 1);
}

#[test]
fn removing_a_track_takes_its_locks_and_playing_clip_with_it() {
    let s = run(
        bass(),
        Author::User,
        vec![
            Command::Lock {
                target: LockTarget::Clip(ClipId(1)),
            },
            Command::RemoveTrack { track: TrackId(0) },
        ],
    )
    .unwrap()
    .session;
    assert!(s.project.tracks.is_empty());
    assert!(s.project.locks.is_empty());
    assert!(s.perf.active.is_empty());
}

#[test]
fn playing_and_launching_change_no_revision() {
    let s = bass();
    let rev = s.project.rev;
    let applied = apply_tx(
        s,
        &tx(
            Author::User,
            vec![Command::Play, Command::LaunchClip { clip: ClipId(1) }],
        ),
        7680,
    )
    .unwrap();
    assert!(!applied.edited);
    assert_eq!(applied.session.project.rev, rev);
    assert!(applied.session.perf.playing);
    assert_eq!(applied.session.perf.active[&TrackId(0)].launch, 7680);
}

#[test]
fn global_settings_are_checked() {
    for cmd in [
        Command::SetTempo { bpm: 10.0 },
        Command::SetMeter { num: 4, den: 3 },
        Command::SetSwing { swing: 1.5 },
        Command::SetMidiOut {
            track: TrackId(0),
            port: Some("x:0".into()),
            channel: Some(16),
        },
    ] {
        assert!(matches!(
            apply(bass(), &cmd, &Author::User, 0),
            Err(Refusal::Invalid(_))
        ));
    }
}

#[test]
fn undo_restores_the_project_before_a_transaction() {
    let before = bass();
    let mut history = History::new(50);
    let applied = run(
        before.clone(),
        Author::User,
        vec![Command::SetTempo { bpm: 90.0 }],
    )
    .unwrap();
    history.push("Set tempo", before.project.clone());
    let restored = history.undo(applied.session.project.clone()).unwrap();
    assert_eq!(restored.label, "Set tempo");
    assert_eq!(restored.state.tempo.bpm, 120.0);
    assert_eq!(restored.state, before.project);
}

#[test]
fn commands_read_from_json_with_optional_fields_left_out() {
    let cmd: Command = serde_json::from_str(
        r#"{"cmd": "add_notes", "clip": 1, "notes": [{"start": 0, "len": 240, "pitch": 60}]}"#,
    )
    .unwrap();
    assert_eq!(
        cmd,
        Command::AddNotes {
            clip: ClipId(1),
            notes: vec![note(0, 60)]
        }
    );
    let lock: Command =
        serde_json::from_str(r#"{"cmd": "lock", "target": {"kind": "track", "id": 3}}"#).unwrap();
    assert_eq!(
        lock,
        Command::Lock {
            target: LockTarget::Track(TrackId(3))
        }
    );
}

#[test]
fn strip_changes_keep_other_controls_and_validate_permission_and_ranges() {
    use crate::model::StripMix;
    let track = TrackId(0);
    let gain = Command::SetMix {
        track,
        gain: Some(1.5),
        pan: None,
        mute: None,
        solo: None,
    };
    let pan = Command::SetMix {
        track,
        gain: None,
        pan: Some(-0.5),
        mute: None,
        solo: Some(true),
    };
    let session = run(bass(), Author::Api, vec![gain.clone(), pan])
        .unwrap()
        .session;
    let mix = session.project.track(track).unwrap().mix;
    assert_eq!(mix.channel_gains(true), [1.5, 0.75]);
    assert!(mix.solo);
    assert_eq!(StripMix::default().channel_gains(false), [1.0, 1.0]);
    assert_eq!(StripMix::default().channel_gains(true), [0.0; 2]);
    assert_eq!(
        StripMix { mute: true, ..mix }.channel_gains(false),
        [0.0; 2]
    );
    for (gain, pan) in [(2.1, 0.0), (1.0, 1.1), (f32::NAN, 0.0)] {
        let cmd = Command::SetMix {
            track,
            gain: Some(gain),
            pan: Some(pan),
            mute: None,
            solo: None,
        };
        assert!(run(session.clone(), Author::Api, vec![cmd]).is_err());
    }
    let session = run(
        session,
        Author::User,
        vec![Command::Lock {
            target: LockTarget::Track(track),
        }],
    )
    .unwrap()
    .session;
    assert_eq!(
        run(session, Author::Api, vec![gain]).unwrap_err(),
        Refusal::Locked(LockTarget::Track(track))
    );
    let old_track = serde_json::json!({"id":1,"name":"Old track","role":"bass","owner":null,"midi_out":null,"clips":[]});
    assert_eq!(
        serde_json::from_value::<crate::model::Track>(old_track)
            .unwrap()
            .mix,
        StripMix::default()
    );
}

// ─── who a track belongs to ───────────────────────────────────────────────────

fn give(track: u32, owner: Option<&str>) -> Vec<Command> {
    vec![Command::SetOwner {
        track: TrackId(track),
        owner: owner.map(str::to_string),
    }]
}

fn owner_of(session: &Session) -> Option<String> {
    session.project.tracks[0].owner.clone()
}

#[test]
fn an_unowned_track_can_be_given_to_a_player_and_released_by_it() {
    let producer = Author::Agent("Producer".into());
    let given = run(bass(), producer.clone(), give(0, Some(" Bassist "))).unwrap();
    assert_eq!(
        owner_of(&given.session).as_deref(),
        Some("Bassist"),
        "the name is trimmed"
    );
    assert!(given.edited, "one undo step");
    // From now on the Producer cannot write it or take it back ...
    let taken = run(
        given.session.clone(),
        producer.clone(),
        give(0, Some("Producer")),
    );
    assert!(matches!(taken.unwrap_err(), Refusal::NotYours { .. }));
    let released = run(given.session.clone(), producer, give(0, None));
    assert!(matches!(released.unwrap_err(), Refusal::NotYours { .. }));
    // ... but the player can hand it back, and the user can always decide.
    let back = run(
        given.session.clone(),
        Author::Agent("Bassist".into()),
        give(0, None),
    )
    .unwrap();
    assert_eq!(owner_of(&back.session), None);
    let user = run(given.session, Author::User, give(0, Some("Drummer"))).unwrap();
    assert_eq!(owner_of(&user.session).as_deref(), Some("Drummer"));
}

#[test]
fn ownership_respects_locks_and_needs_a_real_name_and_track() {
    let producer = Author::Agent("Producer".into());
    let lock = vec![Command::Lock {
        target: LockTarget::Track(TrackId(0)),
    }];
    let locked = run(bass(), Author::User, lock).unwrap().session;
    assert_eq!(
        run(locked, producer.clone(), give(0, Some("Bassist"))).unwrap_err(),
        Refusal::Locked(LockTarget::Track(TrackId(0)))
    );
    assert!(matches!(
        run(bass(), producer.clone(), give(0, Some("  "))).unwrap_err(),
        Refusal::Invalid(_)
    ));
    assert_eq!(
        run(bass(), producer, give(7, Some("Bassist"))).unwrap_err(),
        Refusal::NoTrack(TrackId(7))
    );
}

#[test]
fn giving_a_track_away_is_a_named_command_with_a_readable_log_line() {
    use crate::command::catalog::{COMMAND_TOOLS, from_named};
    use crate::command::digest::describe;
    let args = serde_json::json!({ "track": 0, "owner": "Bassist" });
    let cmd = from_named("set_owner", args.as_object().unwrap().clone()).unwrap();
    assert_eq!(cmd, give(0, Some("Bassist"))[0]);
    assert!(COMMAND_TOOLS["set_owner"].description.contains("player"));
    let project = bass().project;
    assert_eq!(describe(&cmd, &project), "gave track 0 \"Bass\" to Bassist");
    assert_eq!(
        describe(&give(0, None)[0], &project),
        "released track 0 \"Bass\""
    );
}

#[test]
fn a_players_style_is_part_of_the_project() {
    let style = |player: &str, style: Option<&str>| {
        vec![Command::SetStyle {
            player: player.into(),
            style: style.map(str::to_owned),
        }]
    };
    let agent = Author::Agent("Producer".into());
    let set = style(" Drummer ", Some("  Tight and sparse.  "));
    let done = run(bass(), agent.clone(), set).unwrap();
    let styles = &done.session.project.styles;
    assert_eq!(
        styles.get("Drummer").map(String::as_str),
        Some("Tight and sparse.")
    );
    assert_eq!(
        done.session.project.rev, 2,
        "it is an edit, so it is undone and saved"
    );
    // It is saved with the project, and a project without styles still reads.
    let json = serde_json::to_value(&done.session.project).unwrap();
    assert_eq!(json["styles"]["Drummer"], "Tight and sparse.");
    assert!(
        serde_json::to_value(bass().project)
            .unwrap()
            .get("styles")
            .is_none()
    );
    // No style, or an empty one, removes it.
    for gone in [None, Some("  ")] {
        let cleared = run(done.session.clone(), agent.clone(), style("Drummer", gone)).unwrap();
        assert!(cleared.session.project.styles.is_empty());
    }
    let long = "x".repeat(crate::command::STYLE_MAX + 1);
    for bad in [style(" ", Some("Loud.")), style("Drummer", Some(&long))] {
        assert!(matches!(
            run(bass(), agent.clone(), bad),
            Err(Refusal::Invalid(_))
        ));
    }
    let said = &style("Drummer", Some("Loud."))[0];
    let line = crate::command::digest::describe(said, &bass().project);
    assert_eq!(line, "told Drummer how to play: Loud.");
}

#[test]
fn note_commands_publish_the_limits_they_enforce() {
    let schema = serde_json::to_value(schemars::schema_for!(Command)).unwrap();
    let range = |field: &serde_json::Value| (field["minimum"].as_f64(), field["maximum"].as_f64());
    let edit = schema["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["properties"]["cmd"]["const"] == "edit_notes")
        .unwrap();
    let edit = &edit["properties"];
    assert_eq!(range(&edit["ratchet"]), (Some(1.0), Some(8.0)));
    assert_eq!(range(&edit["vel"]), (Some(1.0), Some(127.0)));
    assert_eq!(range(&edit["prob"]), (Some(0.0), Some(1.0)));
    assert_eq!(range(&edit["len"]), (Some(1.0), None));
    let spec = &schema["$defs"]["NoteSpec"]["properties"];
    assert_eq!(range(&spec["ratchet"]), (Some(1.0), Some(8.0)));
    assert_eq!(range(&spec["pitch"]), (Some(0.0), Some(127.0)));
    let cond = &schema["$defs"]["Cond"]["properties"];
    assert_eq!(range(&cond["a"]), (Some(1.0), Some(16.0)));
    assert_eq!(range(&cond["b"]), (Some(1.0), Some(16.0)));
}

#[test]
fn a_drum_map_names_pitches_in_order_and_the_agents_read_it() {
    use crate::command::digest::summarize;
    use crate::model::DrumName;
    let set = |drums: &[(u8, &str)]| Command::SetDrumMap {
        track: TrackId(0),
        drums: drums
            .iter()
            .map(|&(pitch, name)| DrumName {
                pitch,
                name: name.into(),
            })
            .collect(),
    };
    let s = bass();
    let mapped = run(
        s.clone(),
        Author::User,
        vec![set(&[(42, " Closed hat "), (36, "Kick")])],
    )
    .unwrap()
    .session;
    let track = &mapped.project.tracks[0];
    let names: Vec<(u8, &str)> = track
        .drums
        .iter()
        .map(|d| (d.pitch, d.name.as_str()))
        .collect();
    assert_eq!(names, [(36, "Kick"), (42, "Closed hat")]);
    assert_eq!(track.drum_name(42), Some("Closed hat"));
    assert_eq!(track.drum_name(38), None);
    let summary = summarize(&mapped.project, &mapped.perf, None);
    assert!(
        summary.contains("drum map: 36 Kick, 42 Closed hat"),
        "{summary}"
    );

    let long = "x".repeat(41);
    for bad in [
        vec![(36, "Kick"), (36, "Kick 2")],
        vec![(128, "Too high")],
        vec![(38, "  ")],
        vec![(38, long.as_str())],
    ] {
        assert!(run(s.clone(), Author::User, vec![set(&bad)]).is_err());
    }
    let mut unordered = mapped.project.clone();
    let mut t = crate::model::Track::clone(&unordered.tracks[0]);
    t.drums.reverse();
    unordered.tracks[0] = std::sync::Arc::new(t);
    assert!(crate::command::check::check(&mapped.project).is_ok());
    assert!(crate::command::check::check(&unordered).is_err());

    let cleared = run(mapped, Author::User, vec![set(&[])]).unwrap().session;
    assert!(cleared.project.tracks[0].drums.is_empty());
}

#[test]
fn the_step_grid_names_one_pitch_at_a_time_and_offers_the_general_midi_names() {
    use crate::model::DrumName;
    use crate::ui::step_grid::{general_midi, renamed};
    let set = |s: Session, drums: Vec<DrumName>| {
        run(
            s,
            Author::User,
            vec![Command::SetDrumMap {
                track: TrackId(0),
                drums,
            }],
        )
        .unwrap()
        .session
    };
    let names = |s: &Session| -> Vec<(u8, String)> {
        let drums = &s.project.tracks[0].drums;
        drums.iter().map(|d| (d.pitch, d.name.clone())).collect()
    };
    let s = set(bass(), renamed(&[], 38, " Snare "));
    let drums = s.project.tracks[0].drums.clone();
    let s = set(s, renamed(&drums, 36, "Kick"));
    assert_eq!(names(&s), [(36, "Kick".into()), (38, "Snare".into())]);
    let drums = s.project.tracks[0].drums.clone();
    let s = set(s, renamed(&drums, 38, "Rim"));
    assert_eq!(names(&s), [(36, "Kick".into()), (38, "Rim".into())]);
    let drums = s.project.tracks[0].drums.clone();
    let s = set(s, renamed(&drums, 36, "  "));
    assert_eq!(names(&s), [(38, "Rim".into())]);

    // Every General MIDI name fits a drum map.
    let s = set(s, general_midi());
    let track = &s.project.tracks[0];
    assert_eq!(track.drums.len(), 47);
    assert_eq!(track.drum_name(36), Some("Bass Drum 1"));
    assert_eq!(track.drum_name(42), Some("Closed Hi-Hat"));
    assert_eq!(track.drum_name(81), Some("Open Triangle"));
}

#[test]
fn track_colors_fill_gaps_then_share_the_least_used_color() {
    use crate::model::TRACK_COLORS;

    let add = Command::AddTrack {
        name: "Part".into(),
        role: None,
    };
    let palette = run(
        Session::default(),
        Author::User,
        vec![add.clone(); usize::from(TRACK_COLORS)],
    )
    .unwrap()
    .session;
    let tracks = &palette.project.tracks;
    assert!(tracks.iter().map(|t| t.color).eq(0..TRACK_COLORS));

    let repeat = Command::SetTrackColor {
        track: TrackId(1),
        color: 0,
    };
    let shared = run(palette, Author::User, vec![repeat, add.clone(), add])
        .unwrap()
        .session;
    let tracks = &shared.project.tracks;
    assert_eq!(tracks[1].color, 0);
    // First fill the freed slot 1. Now every colour is used once except 0, used twice.
    assert_eq!(tracks[usize::from(TRACK_COLORS)].color, 1);
    assert_eq!(tracks[usize::from(TRACK_COLORS) + 1].color, 1);
}

#[test]
fn a_color_outside_the_palette_is_refused_by_command_and_project_check() {
    use crate::model::TRACK_COLORS;

    let mut session = bass();
    let outside = Command::SetTrackColor {
        track: TrackId(0),
        color: TRACK_COLORS,
    };
    let why = run(session.clone(), Author::User, vec![outside]).unwrap_err();
    std::sync::Arc::make_mut(&mut session.project.tracks[0]).color = TRACK_COLORS;
    let broken = crate::command::check::check(&session.project).unwrap_err();
    let Refusal::Invalid(reason) = why else {
        panic!("expected an invalid colour");
    };
    assert!(reason.contains("colour"));
    assert!(broken.contains(&reason));
}

#[test]
fn the_musician_chooses_independent_audio_inputs_and_monitor_modes() {
    use crate::model::{AudioInput, InputMonitor, RecordInput};
    let audio = TrackId(2);
    let midi = TrackId(0);
    let song = run(
        bass(),
        Author::User,
        vec![Command::AddAudioTrack {
            name: "Voice".into(),
            role: None,
        }],
    )
    .unwrap()
    .session;
    let input = AudioInput {
        device: "Interface".into(),
        channel: 2,
        stereo: true,
        monitor: InputMonitor::Auto,
    };
    let choose = |track, source| Command::SetAudioInput {
        track,
        input: source,
    };
    let arm = Command::ArmTrack {
        track: audio,
        armed: true,
    };
    let set = choose(audio, Some(input.clone()));
    for who in [Author::Agent("Producer".into()), Author::Mcp] {
        assert!(run(song.clone(), who, vec![set.clone()]).is_err());
    }
    for bad in [
        choose(midi, Some(input.clone())),
        choose(
            audio,
            Some(AudioInput {
                channel: 0,
                ..input.clone()
            }),
        ),
        choose(
            audio,
            Some(AudioInput {
                channel: u16::MAX,
                ..input.clone()
            }),
        ),
        choose(
            audio,
            Some(AudioInput {
                device: " ".into(),
                ..input.clone()
            }),
        ),
        Command::SetRecordInput {
            track: audio,
            input: RecordInput::Free,
        },
        arm.clone(),
    ] {
        assert!(run(song.clone(), Author::User, vec![bad]).is_err());
    }
    let armed = run(
        song.clone(),
        Author::Api,
        vec![
            Command::ArmTrack {
                track: midi,
                armed: true,
            },
            set,
            arm,
        ],
    )
    .unwrap()
    .session;
    assert_eq!(song.project, armed.project);
    assert_eq!(armed.perf.arming.audio[&audio], input);
    assert!(input.monitored(armed.perf.armed(audio)));
    assert!(!input.monitored(false));
    let off = run(armed, Author::User, vec![choose(audio, None)])
        .unwrap()
        .session;
    assert!(!off.perf.armed(audio));
    assert!(off.perf.armed(midi));
    assert!(off.perf.arming.audio.is_empty());
}

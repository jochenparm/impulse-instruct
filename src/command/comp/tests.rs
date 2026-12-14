use super::TakeSpec;
use crate::command::{
    At, Author, Command, Created, NoteSpec, Session, Transaction, apply, apply_tx, check,
};
use crate::model::{ClipId, MidiEvent, MidiLane, MidiPoint, MidiShape, TrackId};
use crate::projects::{file::Content, folder};

const TRACK: TrackId = TrackId(0);
const CLIP: ClipId = ClipId(1);

fn take(pitch: u8, value: i16) -> TakeSpec {
    TakeSpec {
        notes: vec![NoteSpec {
            pitch,
            start: 5,
            len: 150,
            vel: Some(87),
            prob: None,
            ratchet: None,
            cond: None,
        }],
        midi: vec![MidiEvent {
            lane: MidiLane::PitchBend,
            point: MidiPoint::new(0, value, MidiShape::Step),
        }],
    }
}

fn record(takes: Vec<TakeSpec>) -> Command {
    Command::RecordTakes {
        track: TRACK,
        name: "Chorus".into(),
        len: 100,
        takes,
    }
}

fn track() -> Session {
    apply(
        Session::default(),
        &Command::AddTrack {
            name: "Voice".into(),
            role: None,
        },
        &Author::User,
        0,
    )
    .unwrap()
    .0
}

fn transaction(cmds: Vec<Command>) -> Transaction {
    Transaction {
        author: Author::User,
        label: "Record".into(),
        at: At::Now,
        cmds,
    }
}

#[test]
fn record_and_place_share_one_edit_and_the_newest_pass_survives_reopen() {
    let tx = transaction(vec![
        record(vec![take(60, -456), take(62, 123)]),
        Command::PlaceClip {
            clip: CLIP,
            start: 1000,
            len: 100,
            offset: None,
        },
    ]);
    let s = track();
    let rev = s.project.rev;
    let applied = apply_tx(s, &tx, 0).unwrap();
    assert_eq!(applied.created, [Created::Clip(CLIP)]);
    let session = applied.session;
    assert_eq!(session.project.rev, rev + 1);
    let data = Content::of(&session.project, &session.perf, vec![]);
    let restored = folder::read(&folder::files(&data).unwrap()).unwrap();
    assert_eq!(restored, data);
    let (track, clip) = restored.project.clip(CLIP).unwrap();
    assert_eq!(track.timeline[0].clip, CLIP);
    assert_eq!((clip.notes[0].pitch, clip.notes[0].len), (62, 95));
    assert_eq!(clip.midi[0].point.value, 123);
    let takes = &clip.comp.as_ref().unwrap().takes;
    assert_eq!(takes.len(), 2);
    assert_eq!(takes[0].notes[0].pitch, 60);
    assert_eq!(takes[0].midi[0].point.value, -456);
}

#[test]
fn hidden_passes_need_valid_notes_and_unambiguous_expression_and_cannot_be_recorded_by_tools() {
    let s = track();
    let valid = take(64, 123);
    for author in [Author::Mcp, Author::Agent("Producer".into())] {
        assert!(apply(s.clone(), &record(vec![valid.clone()]), &author, 0).is_err());
    }
    let mut duplicates = valid.clone();
    duplicates.midi.push(duplicates.midi[0]);
    let mut late = valid.clone();
    late.midi[0].point.tick = 100;
    for invalid in [take(128, 0), take(64, 8192), duplicates, late] {
        assert!(
            apply(
                s.clone(),
                &record(vec![invalid, valid.clone()]),
                &Author::User,
                0
            )
            .is_err()
        );
    }
    assert!(apply(s, &record(vec![]), &Author::User, 0).is_err());
}

#[test]
fn flatten_keeps_the_audible_clip_and_enables_direct_edits() {
    let (s, _) = apply(
        track(),
        &record(vec![take(60, -456), take(62, 123)]),
        &Author::User,
        0,
    )
    .unwrap();
    let clip = s.project.clip(CLIP).unwrap().1;
    let flatten = Command::FlattenComp { clip: CLIP };
    for cmd in [
        Command::SetClipLength {
            clip: CLIP,
            len: 90,
        },
        Command::SetMidiLane {
            clip: CLIP,
            lane: MidiLane::PitchBend,
            points: vec![],
            allow_tail: false,
        },
        Command::SplitClip { clip: CLIP, at: 50 },
        Command::WriteNotes {
            clip: CLIP,
            notes: vec![],
        },
    ] {
        assert!(apply(s.clone(), &cmd, &Author::User, 0).is_err(), "{cmd:?}");
        apply_tx(s.clone(), &transaction(vec![flatten.clone(), cmd]), 0).unwrap();
    }
    let flat = apply(s.clone(), &flatten, &Author::User, 0).unwrap().0;
    let heard = flat.project.clip(CLIP).unwrap().1;
    assert!(heard.comp.is_none());
    assert!(heard.same_instance(clip));
    assert_eq!(heard.notes, clip.notes);
    assert_eq!(heard.midi, clip.midi);
    assert!(clip.comp.is_some());
    let mut stale = s.project.clone();
    let t = std::sync::Arc::make_mut(&mut stale.tracks[0]);
    std::sync::Arc::make_mut(&mut t.clips[0]).midi = Default::default();
    assert!(check::check(&stale).is_err());
}

fn multi() -> Session {
    apply(
        track(),
        &record(vec![take(60, -456), take(62, 123), take(64, 500)]),
        &Author::User,
        0,
    )
    .unwrap()
    .0
}

fn hear(take: Option<u32>) -> Command {
    Command::AuditionTake {
        clip: CLIP,
        take: take.map(crate::model::TakeId),
    }
}

#[test]
fn audition_preserves_the_performance_and_does_not_start_the_arrangement() {
    let s = multi();
    let content = Content::of(&s.project, &s.perf, vec![]);
    let audition = hear(Some(1));
    for author in [Author::Mcp, Author::Agent("Producer".into())] {
        assert!(apply(s.clone(), &audition, &author, 0).is_err());
    }
    let mut armed = s.clone();
    armed.perf.record = Some(TRACK);
    assert!(apply(armed, &audition, &Author::User, 0).is_err());
    let result = apply_tx(s.clone(), &transaction(vec![audition]), 900).unwrap();
    let a = result.session;
    assert!(!result.edited);
    assert!(a.perf.playing);
    assert_eq!(a.perf.audition.unwrap().launch, 0);
    assert_eq!(Content::of(&a.project, &a.perf, vec![]), content);
    assert!(apply(a.clone(), &Command::Play, &Author::Mcp, 0).is_err());
    let (b, _) = apply(a.clone(), &hear(Some(2)), &Author::User, 100).unwrap();
    assert_eq!(b.perf.audition.unwrap().launch, 100);
    let (stopped, _) = apply(b, &hear(None), &Author::User, 200).unwrap();
    assert_eq!(stopped, s);
    let (cancelled, _) = apply(
        a.clone(),
        &Command::StopClip { track: TRACK },
        &Author::User,
        50,
    )
    .unwrap();
    assert!(!cancelled.perf.playing);
    let deleted = edit(a, delete(1));
    assert!(deleted.perf.audition.is_none());
    assert!(!deleted.perf.playing);
}

#[test]
fn ending_a_solo_started_at_rest_stops_the_clock_before_restoring_the_mix() {
    use crate::conductor::{ClockMsg, spawn};
    let (handle, mut ports, _thread) = spawn(multi(), Box::new(|_| true));
    for cmd in [hear(Some(1)), hear(None)] {
        handle
            .submit(transaction(vec![cmd]))
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
    }
    // A block can start after any one of these messages.
    let mut messages = std::iter::from_fn(|| ports.from_conductor.pop().ok());
    assert!(messages.any(|m| matches!(m, ClockMsg::Play { .. })));
    assert!(matches!(messages.next(), Some(ClockMsg::Stop)));
    assert!(matches!(messages.next(), Some(ClockMsg::Snapshot(s)) if s.audition.is_none()));
}

#[test]
fn switching_passes_and_returning_to_the_comp_releases_notes_and_sustain() {
    use crate::model::routing::Msg;
    use crate::sequencer::render::{
        EventKind, Events, RenderState, compile_playback, render_block,
    };
    let mut held = take(60, 4000);
    held.midi.push(MidiEvent {
        lane: MidiLane::Control { controller: 64 },
        point: MidiPoint::new(0, 127, MidiShape::Step),
    });
    let mut other = held.clone();
    other.notes[0].pitch = 62;
    let mut plain = take(64, 0);
    plain.midi.clear();
    let s = apply_tx(
        track(),
        &transaction(vec![
            record(vec![held, other, plain]),
            Command::LaunchClip { clip: CLIP },
            Command::Play,
        ]),
        0,
    )
    .unwrap()
    .session;
    let mut state = RenderState::default();
    state.play_from(0.0);
    let mut events = Events::with_capacity(64);
    let (a, _) = apply(s.clone(), &hear(Some(1)), &Author::User, 0).unwrap();
    let mut snap = compile_playback(&a.project, &a.perf, None);
    render_block(&snap, None, &mut state, 250, 48_000., &mut events);
    let pedal = |event: EventKind, value| matches!(event, EventKind::Expression(e) if matches!(e.message(), Msg::Control{controller:64,value:v,..} if v==value));
    assert!(events.as_slice().iter().any(|e| pedal(e.kind, 127)));
    let (b, _) = apply(a, &hear(Some(2)), &Author::User, 10).unwrap();
    let (comp, _) = apply(b.clone(), &hear(None), &Author::User, 20).unwrap();
    assert_eq!(comp, s);
    for (session, pitch) in [(b, 60), (comp, 62)] {
        let next = compile_playback(&session.project, &session.perf, None);
        if session.perf.audition.is_some() {
            assert_eq!(
                render_block(&snap, Some(&next), &mut state, 250, 48_000., &mut events),
                Some(0)
            );
        } else {
            // BeforeBar replaces the current snapshot before a pending edit.
            render_block(&next, None, &mut state, 250, 48_000., &mut events);
            assert_eq!(bends(&events), [0], "the plain comp must be in tune");
        }
        assert!(
            events
                .as_slice()
                .iter()
                .any(|e| e.frame == 0 && e.kind == EventKind::NoteOff { pitch }),
            "{:?}",
            events.as_slice()
        );
        assert!(
            events
                .as_slice()
                .iter()
                .any(|e| e.frame == 0 && pedal(e.kind, 0)),
            "{:?}",
            events.as_slice()
        );
        snap = next;
    }
    assert_eq!(snap.tracks[0].notes[0].pitch, 64);
}

fn bends(events: &crate::sequencer::render::Events) -> Vec<i16> {
    use crate::{model::routing::Msg, sequencer::render::EventKind};
    events
        .as_slice()
        .iter()
        .filter_map(|e| {
            if let EventKind::Expression(x) = e.kind
                && let Msg::PitchBend { value, .. } = x.message()
            {
                return Some(value);
            }
            None
        })
        .collect()
}

#[test]
fn stopping_audition_returns_the_wheel_to_the_musician() {
    use crate::{
        model::routing::Msg,
        sequencer::render::{
            EventKind, Events, OutEvent, RenderState, compile_playback, render_block,
            render_with_live,
        },
    };
    let wheel = |value| {
        (
            0,
            OutEvent {
                frame: 0,
                track: TRACK,
                kind: EventKind::from_midi(Msg::PitchBend { channel: 3, value }).unwrap(),
            },
        )
    };
    for (bend, before, during, expected) in [
        (-456, None, None, vec![0]),
        (-456, Some(1024), None, vec![1024]),
        (0, Some(1024), None, vec![1024]),
        (-456, None, Some(1234), vec![]),
    ] {
        let a = apply_tx(
            track(),
            &transaction(vec![record(vec![take(60, bend)]), hear(Some(1))]),
            0,
        )
        .unwrap()
        .session;
        let snap = compile_playback(&a.project, &a.perf, None);
        let mut state = RenderState::default();
        let mut out = Events::with_capacity(64);
        render_with_live(
            &snap,
            None,
            &mut state,
            250,
            48_000.,
            &mut out,
            before.into_iter().map(wheel),
        );
        state.play_from(0.);
        render_block(&snap, None, &mut state, 250, 48_000., &mut out);
        assert_eq!(bends(&out), [bend]);
        render_with_live(
            &snap,
            None,
            &mut state,
            250,
            48_000.,
            &mut out,
            during.into_iter().map(wheel),
        );
        state.stop();
        // A held note has priority in a full block. Restore any wheel on the next one.
        let mut small = Events::with_capacity(1);
        render_block(&snap, None, &mut state, 250, 48_000., &mut small);
        assert!(matches!(
            small.as_slice()[0].kind,
            EventKind::NoteOff { pitch: 60 }
        ));
        render_block(&snap, None, &mut state, 250, 48_000., &mut out);
        assert_eq!(bends(&out), expected);
        render_block(&snap, None, &mut state, 250, 48_000., &mut out);
        assert!(bends(&out).is_empty());
    }
}

fn pick(take: u32, from: u32, to: u32) -> Command {
    Command::PickTake {
        clip: CLIP,
        take: crate::model::TakeId(take),
        from,
        to,
    }
}

fn delete(take: u32) -> Command {
    Command::DeleteTake {
        clip: CLIP,
        take: crate::model::TakeId(take),
    }
}

fn edit(session: Session, cmd: Command) -> Session {
    let before = session.project.rev;
    let applied = apply_tx(session, &transaction(vec![cmd]), 0).unwrap();
    assert_eq!(applied.session.project.rev, before + 1);
    applied.session
}

#[test]
fn picked_ranges_cut_sustains_rejoin_neighbors_and_follow_the_newest_remaining_pass() {
    let old = multi();
    let first = edit(old.clone(), pick(1, 20, 80));
    let middle = edit(first.clone(), pick(2, 40, 60));
    let c = middle.project.clip(CLIP).unwrap().1;
    let notes = |s: &Session| {
        s.project
            .clip(CLIP)
            .unwrap()
            .1
            .notes
            .iter()
            .map(|n| (n.pitch, n.start, n.len))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        notes(&middle),
        [
            (64, 5, 15),
            (60, 20, 20),
            (62, 40, 20),
            (60, 60, 20),
            (64, 80, 20)
        ]
    );
    assert_eq!(
        c.midi
            .iter()
            .map(|e| (e.point.tick, e.point.value))
            .collect::<Vec<_>>(),
        [(0, 500), (20, -456), (40, 123), (60, -456), (80, 500)]
    );
    assert!(
        c.notes
            .iter()
            .all(|n| n.id >= first.project.clip(CLIP).unwrap().1.next_note)
    );
    assert_eq!(notes(&old), [(64, 5, 95)]);
    assert_eq!(notes(&first), [(64, 5, 15), (60, 20, 60), (64, 80, 20)]);
    let joined = edit(middle.clone(), pick(1, 40, 60));
    assert_eq!(notes(&joined), notes(&first));
    assert_eq!(
        joined
            .project
            .clip(CLIP)
            .unwrap()
            .1
            .comp
            .as_ref()
            .unwrap()
            .picks
            .len(),
        1
    );
    let restored = edit(joined, pick(3, 10, 90));
    assert_eq!(notes(&restored), notes(&old));
    let remaining = edit(middle.clone(), delete(2));
    assert_eq!(
        notes(&remaining),
        [
            (64, 5, 15),
            (60, 20, 20),
            (64, 40, 20),
            (60, 60, 20),
            (64, 80, 20)
        ]
    );
    let comp = remaining
        .project
        .clip(CLIP)
        .unwrap()
        .1
        .comp
        .as_ref()
        .unwrap();
    assert_eq!(comp.takes[1].id.0, 3);
    let only = edit(remaining, delete(3));
    assert_eq!(notes(&only), [(60, 5, 95)]);
    assert!(apply(only, &delete(1), &Author::User, 0).is_err());
    let data = Content::of(&middle.project, &middle.perf, vec![]);
    let restored = folder::read(&folder::files(&data).unwrap()).unwrap();
    assert_eq!(restored, data);
}

#[test]
fn a_pitch_bend_cut_has_the_original_value_at_every_tick_and_does_not_ramp_through_other_takes() {
    let mut rising = take(60, 0);
    rising.midi[0].point = MidiPoint::new(0, -8192, MidiShape::Linear);
    rising.midi.push(MidiEvent {
        lane: MidiLane::PitchBend,
        point: MidiPoint::new(99, 8191, MidiShape::Step),
    });
    let original = rising.midi.iter().map(|e| e.point).collect::<Vec<_>>();
    let s = apply(
        track(),
        &record(vec![take(62, 55), rising]),
        &Author::User,
        0,
    )
    .unwrap()
    .0;
    let s = edit(s, pick(1, 26, 49));
    let points = s
        .project
        .clip(CLIP)
        .unwrap()
        .1
        .midi_lane(MidiLane::PitchBend)
        .collect::<Vec<_>>();
    for tick in 0..100 {
        let value = if (26..49).contains(&tick) {
            55
        } else {
            MidiPoint::at(&original, tick).unwrap().value
        };
        assert_eq!(
            MidiPoint::at(&points, tick).unwrap().value,
            value,
            "tick {tick}"
        );
    }
}

#[test]
fn unknown_takes_and_empty_or_overlapping_ranges_are_refused() {
    use std::sync::Arc;
    let s = multi();
    for cmd in [
        pick(0, 0, 1),
        pick(9, 0, 1),
        pick(1, 4, 4),
        pick(1, 5, 4),
        pick(1, 99, 101),
        delete(7),
    ] {
        assert!(apply(s.clone(), &cmd, &Author::User, 0).is_err());
    }
    let mut project = edit(s, pick(1, 10, 20)).project;
    let track = Arc::make_mut(&mut project.tracks[0]);
    let c = Arc::make_mut(&mut track.clips[0]);
    let picks = &mut Arc::make_mut(c.comp.as_mut().unwrap()).picks;
    picks.push(picks[0]);
    assert!(check::check(&project).unwrap_err().contains("overlapping"));
}

#[test]
fn a_cut_releases_only_the_previous_pass_pedals_and_bend_unless_the_next_takes_over() {
    let sustain = MidiLane::Control { controller: 64 };
    let event = |lane, tick, value| MidiEvent {
        lane,
        point: MidiPoint::new(tick, value, MidiShape::Step),
    };
    let mut held = take(60, 1000);
    held.midi.extend([
        event(sustain, 10, 127),
        event(sustain, 80, 0),
        event(MidiLane::PitchBend, 80, 0),
    ]);
    let mut plain = take(62, 0);
    plain.midi.clear();
    let mut pedal = plain.clone();
    pedal.midi.push(event(sustain, 0, 100));
    let s = apply(track(), &record(vec![held, pedal, plain]), &Author::User, 0)
        .unwrap()
        .0;
    let s = edit(s, pick(1, 0, 20));
    let clip = s.project.clip(CLIP).unwrap().1;
    assert!(
        clip.midi.contains(&event(sustain, 20, 0)),
        "sustain stuck past the cut"
    );
    assert!(clip.midi.contains(&event(MidiLane::PitchBend, 20, 0)));
    let s = edit(s, pick(2, 20, 50));
    let clip = s.project.clip(CLIP).unwrap().1;
    assert!(clip.midi.contains(&event(sustain, 20, 100)));
    assert!(!clip.midi.contains(&event(sustain, 20, 0)));
    assert!(clip.midi.contains(&event(sustain, 50, 0)));
    let s = edit(s, pick(2, 90, 100));
    assert!(
        s.project
            .clip(CLIP)
            .unwrap()
            .1
            .midi
            .contains(&event(sustain, 0, 0))
    );
}

#[test]
fn the_scene_refuses_a_comp_before_any_notes_can_be_recorded_into_it() {
    use crate::model::SceneId;
    let scene = SceneId(2);
    let s = apply_tx(
        multi(),
        &transaction(vec![
            Command::AddScene {
                name: "Chorus".into(),
            },
            Command::SetSceneClip {
                scene,
                track: TRACK,
                clip: Some(CLIP),
            },
            Command::ArmTrack {
                track: TRACK,
                armed: true,
            },
            Command::LaunchScene { scene },
        ]),
        0,
    )
    .unwrap()
    .session;
    let record = Command::RecordScene { scene: Some(scene) };
    assert!(
        matches!(apply(s.clone(), &record, &Author::User, 0), Err(crate::command::Refusal::Invalid(reason)) if reason.contains("flatten"))
    );
    let flat = edit(s, Command::FlattenComp { clip: CLIP });
    assert!(
        apply(flat, &record, &Author::User, 0)
            .unwrap()
            .0
            .perf
            .recording()
    );
}

#[test]
fn take_edits_follow_clip_locks_and_ownership_and_the_player_can_see_the_pass_numbers() {
    use crate::{
        command::{Refusal, digest::summarize},
        model::LockTarget,
    };
    let owned = edit(
        multi(),
        Command::SetOwner {
            track: TRACK,
            owner: Some("Keys".into()),
        },
    );
    let locked = edit(
        owned.clone(),
        Command::Lock {
            target: LockTarget::Clip(CLIP),
        },
    );
    let player = Author::Agent("Keys".into());
    for cmd in [
        pick(2, 20, 50),
        delete(1),
        Command::FlattenComp { clip: CLIP },
    ] {
        assert!(matches!(
            apply(owned.clone(), &cmd, &Author::Agent("Other".into()), 0),
            Err(Refusal::NotYours { .. })
        ));
        assert!(matches!(
            apply(locked.clone(), &cmd, &player, 0),
            Err(Refusal::Locked(_))
        ));
        assert!(apply(owned.clone(), &cmd, &player, 0).is_ok());
    }
    let s = edit(edit(owned, delete(2)), pick(1, 20, 50));
    let text = summarize(&s.project, &s.perf, Some(TRACK));
    assert!(text.contains("takes 1, 3") && text.contains("take 1 at ticks 20..50"));
}

#[test]
fn audio_takes_share_one_reversible_edit_and_use_half_open_source_ranges() {
    use crate::model::{TakeId, audio::MediaRef};
    let pass = |v: f32| MediaRef::recorded(48000, vec![[v, -v]; 10]).unwrap();
    let command = |takes| Command::RecordAudioTakes {
        timing: None,
        track: TRACK,
        name: "Lead".into(),
        len: 4,
        takes,
    };
    let newest = pass(0.75);
    let first = pass(0.25);
    let setup = Command::AddAudioTrack {
        name: "Voice".into(),
        role: None,
    };
    let recorded = apply_tx(
        Session::default(),
        &transaction(vec![
            setup.clone(),
            command(vec![first.clone(), newest.clone()]),
        ]),
        0,
    )
    .unwrap()
    .session;
    let clip = |session: &Session| session.project.clip(CLIP).unwrap().1.clone();
    assert_eq!(clip(&recorded).audio.as_ref().unwrap().media, newest);
    let select = Command::PickTake {
        clip: CLIP,
        take: TakeId(1),
        from: 1,
        to: 3,
    };
    let mixed = apply(recorded.clone(), &select, &Author::User, 0)
        .unwrap()
        .0;
    let current = clip(&mixed);
    let media = &current.audio.as_ref().unwrap().media;
    let samples = &media.pcm().unwrap().samples;
    assert_eq!(samples[0..3], [[0.75, -0.75]; 3]);
    assert_eq!(samples[3..8], [[0.25, -0.25]; 5]);
    assert_eq!(samples[8..], [[0.75, -0.75]; 2]);
    assert_eq!(clip(&recorded).audio.as_ref().unwrap().media, newest);
    let content = Content::of(&mixed.project, &mixed.perf, vec![]);
    let restored = folder::read(&folder::files(&content).unwrap()).unwrap();
    assert_eq!(restored, content);
    let deleted = apply(
        mixed.clone(),
        &Command::DeleteTake {
            clip: CLIP,
            take: TakeId(2),
        },
        &Author::User,
        0,
    )
    .unwrap()
    .0;
    assert_eq!(clip(&deleted).audio.as_ref().unwrap().media, first);
    let flat = apply(
        mixed,
        &Command::FlattenComp { clip: CLIP },
        &Author::User,
        0,
    )
    .unwrap()
    .0;
    assert!(!clip(&flat).has_takes());
    assert_eq!(clip(&flat).audio.as_ref().unwrap().media, *media);
    let short = MediaRef::recorded(48000, vec![[0.; 2]; 9]).unwrap();
    assert!(
        apply_tx(
            Session::default(),
            &transaction(vec![setup, command(vec![first, short])]),
            0
        )
        .is_err()
    );
    assert!(apply(track(), &command(vec![newest]), &Author::User, 0).is_err());
}

fn audio_passes() -> Session {
    let tracks = Command::AddAudioTrack {
        name: "Voice".into(),
        role: None,
    };
    let pass = |v: f32| crate::model::audio::MediaRef::recorded(48000, vec![[v, -v]; 10]).unwrap();
    let record = Command::RecordAudioTakes {
        timing: None,
        track: TRACK,
        name: "Lead".into(),
        len: 4,
        takes: vec![pass(0.25), pass(0.75)],
    };
    apply_tx(Session::default(), &transaction(vec![tracks, record]), 0)
        .unwrap()
        .session
}

#[test]
fn recording_over_a_playing_audio_slot_requires_explicit_replace() {
    use crate::model::{AudioInput, RecordSettings, SceneId};
    let scene = SceneId(2);
    let s = apply_tx(
        audio_passes(),
        &transaction(vec![
            Command::FlattenComp { clip: CLIP },
            Command::AddScene {
                name: "Voices".into(),
            },
            Command::SetSceneClip {
                scene,
                track: TRACK,
                clip: Some(CLIP),
            },
            Command::SetAudioInput {
                track: TRACK,
                input: Some(AudioInput {
                    device: "Mic".into(),
                    channel: 1,
                    stereo: false,
                    monitor: Default::default(),
                }),
            },
            Command::ArmTrack {
                track: TRACK,
                armed: true,
            },
            Command::LaunchScene { scene },
        ]),
        0,
    )
    .unwrap()
    .session;
    let record = Command::RecordScene { scene: Some(scene) };
    assert!(
        matches!(apply(s.clone(),&record,&Author::User,0),Err(crate::command::Refusal::Invalid(reason)) if reason.contains("Replace"))
    );
    let replace = apply(
        s,
        &Command::SetRecordSettings {
            settings: RecordSettings {
                grid: None,
                replace: true,
            },
        },
        &Author::User,
        0,
    )
    .unwrap()
    .0;
    let pass = apply(replace, &record, &Author::User, 0).unwrap().0;
    assert_eq!(
        pass.perf.scene_pass.as_ref().unwrap().new_clip_bar,
        Some(pass.project.tempo.bar_ticks())
    );
}

#[test]
fn no_edit_can_promote_a_missing_audio_take() {
    use std::sync::Arc;
    let mut s = audio_passes();
    let track = Arc::make_mut(&mut s.project.tracks[0]);
    let c = Arc::make_mut(&mut track.clips[0]);
    Arc::make_mut(c.comp.as_mut().unwrap()).takes[0]
        .audio
        .as_mut()
        .unwrap()
        .pcm = None;
    assert!(apply(s.clone(), &delete(2), &Author::User, 0).is_err());
    assert!(apply(s.clone(), &pick(1, 1, 2), &Author::User, 0).is_err());
    assert!(apply(s.clone(), &hear(Some(1)), &Author::User, 0).is_err());
    assert!(apply(s, &delete(1), &Author::User, 0).is_ok());
}

#[test]
fn audition_uses_the_original_audio_take_before_clip_edits() {
    use crate::sequencer::render::compile_playback;
    use std::sync::Arc;
    let mut s = apply(audio_passes(), &hear(Some(1)), &Author::User, 0)
        .unwrap()
        .0;
    let original = compile_playback(&s.project, &s.perf, None).tracks[0]
        .audio
        .clone();
    assert!(original.is_some());
    let track = Arc::make_mut(&mut s.project.tracks[0]);
    let clip = Arc::make_mut(&mut track.clips[0]);
    let audio = Arc::make_mut(clip.audio.as_mut().unwrap());
    audio.reverse = true;
    audio.start = 1;
    assert_eq!(
        original,
        compile_playback(&s.project, &s.perf, None).tracks[0].audio
    );
}

#[test]
fn cuts_keep_the_recorded_timing_across_a_ramp_even_if_the_song_tempo_changes() {
    use crate::model::{TempoChange, audio::TakeTiming};
    use std::sync::Arc;
    let mut s = audio_passes();
    s.project.tempo.bpm = 120.;
    s.project.tempo_changes = vec![TempoChange {
        tick: 4,
        bpm: 30.,
        ramp: true,
    }];
    let timing = TakeTiming::at(&s.project, 0, 4);
    let at = (timing.fraction(2., 4) * 10.).round() as usize;
    assert_eq!(at, 3);
    let track = Arc::make_mut(&mut s.project.tracks[0]);
    let c = Arc::make_mut(&mut track.clips[0]);
    Arc::make_mut(c.comp.as_mut().unwrap()).timing = Some(timing);
    s.project.tempo_changes.clear();
    let s = edit(s, pick(1, 0, 2));
    let samples = &s
        .project
        .clip(CLIP)
        .unwrap()
        .1
        .audio
        .as_ref()
        .unwrap()
        .media
        .pcm()
        .unwrap()
        .samples;
    assert_eq!(samples[at - 1], [0.25, -0.25]);
    assert_eq!(samples[at], [0.75, -0.75]);
}

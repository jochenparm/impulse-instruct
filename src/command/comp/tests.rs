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

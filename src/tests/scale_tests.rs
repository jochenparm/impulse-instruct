// ─── tests/scale_tests.rs ───────────────────────────────────────────────────
// The project's key and the commands that use it, as the window, HTTP, MCP
// and the agents send them.

use serde_json::json;

use crate::agent::tools::{player_tools, producer_tools};
use crate::command::catalog::{COMMAND_TOOLS, from_named};
use crate::command::digest::{describe, log_entry, summarize};
use crate::command::{
    Applied, At, Author, Command, NoteSpec, Refusal, Session, Transaction, apply_tx,
};
use crate::model::{ClipId, Key, LockTarget, Project, TrackId};
use crate::music::{ChordQuality, Scale};
use crate::projects::file::Content;
use crate::projects::folder;

fn run(session: Session, author: Author, cmds: Vec<Command>) -> Result<Applied, Refusal> {
    let tx = Transaction {
        author,
        label: "test".into(),
        at: At::Now,
        cmds,
    };
    apply_tx(session, &tx, 0)
}

fn key(root: u8, scale: Scale) -> Key {
    Key { root, scale }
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

/// Track 0 and its clip 1 "A" holding `pitches` a sixteenth apart (notes 1,
/// 2, ...), in `key`.
fn clip_in(key: Option<Key>, pitches: &[u8]) -> Session {
    let notes = (0..).step_by(240).zip(pitches).map(|(t, &p)| note(t, p));
    let cmds = vec![
        Command::AddTrack {
            name: "Keys".into(),
            role: None,
        },
        Command::AddClip {
            track: TrackId(0),
            name: Some("A".into()),
            bars: None,
            notes: Some(notes.collect()),
            launch: None,
        },
        Command::SetKey { key },
    ];
    run(Session::default(), Author::User, cmds).unwrap().session
}

/// Clip 1's notes as (id, pitch), by id.
fn pitches(session: &Session) -> Vec<(u32, u8)> {
    let (_, clip) = session.project.clip(ClipId(1)).unwrap();
    let mut notes: Vec<_> = clip.notes.iter().map(|n| (n.id, n.pitch)).collect();
    notes.sort_unstable();
    notes
}

fn fold(ids: Option<Vec<u32>>) -> Command {
    Command::FoldToScale {
        clip: ClipId(1),
        ids,
    }
}

#[test]
fn a_key_is_set_and_removed_one_step_each() {
    let a = key(9, Scale::HarmonicMinor);
    let set = Command::SetKey { key: Some(a) };
    assert_eq!(
        describe(&set, &Project::default()),
        "set the key to A harmonic minor"
    );
    let done = run(
        Session::default(),
        Author::Agent("Producer".into()),
        vec![set],
    )
    .unwrap();
    assert!(done.edited);
    assert_eq!(done.session.project.key, Some(a));
    assert_eq!(done.session.project.rev, 1);
    let none = Command::SetKey { key: None };
    assert_eq!(describe(&none, &done.session.project), "removed the key");
    let removed = run(done.session, Author::User, vec![none]).unwrap();
    assert_eq!(removed.session.project.key, None);
    assert_eq!(removed.session.project.rev, 2);
}

#[test]
fn a_key_needs_a_pitch_class_for_its_root() {
    let twelve = Some(key(12, Scale::Major));
    let refused = run(
        Session::default(),
        Author::User,
        vec![Command::SetKey { key: twelve }],
    );
    assert!(
        matches!(&refused, Err(Refusal::Invalid(why)) if why.contains("0..=11")),
        "{refused:?}"
    );
    // A file holding such a key is refused as well.
    let project = Project {
        key: twelve,
        ..Project::default()
    };
    assert!(crate::command::check::check(&project).is_err());
}

#[test]
fn a_project_without_a_key_reads_and_writes_as_before() {
    let saved = serde_json::to_value(Project::default()).unwrap();
    assert!(saved.get("key").is_none(), "{saved}");
    let read: Project = serde_json::from_value(saved).unwrap();
    assert_eq!(read.key, None);
}

#[test]
fn named_clients_send_a_key_by_its_scale_name() {
    let args = json!({ "key": { "root": 2, "scale": "melodic_minor" } });
    assert_eq!(
        from_named("set_key", args.as_object().unwrap().clone()),
        Ok(Command::SetKey {
            key: Some(key(2, Scale::MelodicMinor))
        })
    );
    let schema = serde_json::to_string(&COMMAND_TOOLS["set_key"].parameters).unwrap();
    assert!(schema.contains("\"maximum\":11"), "{schema}");
    assert!(schema.contains("major_pentatonic"), "{schema}");
}

#[test]
fn every_expected_scale_is_there_with_its_degrees() {
    let expected: [(&str, &[u8]); 12] = [
        ("major", &[0, 2, 4, 5, 7, 9, 11]),
        ("natural_minor", &[0, 2, 3, 5, 7, 8, 10]),
        ("dorian", &[0, 2, 3, 5, 7, 9, 10]),
        ("phrygian", &[0, 1, 3, 5, 7, 8, 10]),
        ("lydian", &[0, 2, 4, 6, 7, 9, 11]),
        ("mixolydian", &[0, 2, 4, 5, 7, 9, 10]),
        ("locrian", &[0, 1, 3, 5, 6, 8, 10]),
        ("harmonic_minor", &[0, 2, 3, 5, 7, 8, 11]),
        ("melodic_minor", &[0, 2, 3, 5, 7, 9, 11]),
        ("major_pentatonic", &[0, 2, 4, 7, 9]),
        ("minor_pentatonic", &[0, 3, 5, 7, 10]),
        ("blues", &[0, 3, 5, 6, 7, 10]),
    ];
    for (name, degrees) in expected {
        let scale: Scale = serde_json::from_value(json!(name)).unwrap();
        assert_eq!(scale.intervals(), degrees, "{name}");
        assert_eq!(scale.name(), name.replace('_', " "));
    }
}

#[test]
fn folding_moves_each_note_to_the_nearest_pitch_of_the_scale() {
    // C major pentatonic: C D E G A.  F is nearer E, F# nearer G, B nearer
    // the C above.
    let s = clip_in(Some(key(0, Scale::MajorPentatonic)), &[65, 66, 71, 60]);
    assert_eq!(
        describe(&fold(None), &s.project),
        "folded every note of clip 1 \"A\" into C major pentatonic"
    );
    let done = run(s, Author::User, vec![fold(None)]).unwrap();
    assert!(done.edited);
    assert_eq!(pitches(&done.session), [(1, 64), (2, 67), (3, 72), (4, 60)]);
}

#[test]
fn a_note_halfway_between_two_goes_down() {
    // D major: D E F# G A B C#.  F, C and D# each lie halfway.
    let s = clip_in(Some(key(2, Scale::Major)), &[65, 60, 63]);
    let done = run(s, Author::User, vec![fold(None)]).unwrap();
    assert_eq!(pitches(&done.session), [(1, 64), (2, 59), (3, 62)]);
}

#[test]
fn only_the_named_notes_fold_and_an_unknown_one_is_refused() {
    let s = clip_in(Some(key(0, Scale::Major)), &[61, 63]);
    let done = run(s.clone(), Author::User, vec![fold(Some(vec![2]))]).unwrap();
    assert_eq!(pitches(&done.session), [(1, 61), (2, 62)]);
    assert_eq!(
        describe(&fold(Some(vec![2])), &s.project),
        "folded 1 notes of clip 1 \"A\" into C major"
    );
    let refused = run(s, Author::User, vec![fold(Some(vec![2, 9]))]);
    assert_eq!(
        refused.unwrap_err(),
        Refusal::Invalid("clip 1 has no note 9".into())
    );
}

#[test]
fn folding_without_a_key_is_refused_with_why() {
    let s = clip_in(None, &[61]);
    let refused = run(s, Author::User, vec![fold(None)]);
    assert!(
        matches!(&refused, Err(Refusal::Invalid(why)) if why.contains("no key")),
        "{refused:?}"
    );
}

/// `s` with track 0 given to the player "Keys".
fn owned(mut s: Session) -> Session {
    let mut track = crate::model::Track::clone(&s.project.tracks[0]);
    track.owner = Some("Keys".into());
    s.project.tracks[0] = std::sync::Arc::new(track);
    s
}

#[test]
fn a_player_folds_only_its_own_clips_and_no_locked_one() {
    let s = owned(clip_in(Some(key(0, Scale::Major)), &[61]));
    for other in ["Bass", "Producer"] {
        let refused = run(s.clone(), Author::Agent(other.into()), vec![fold(None)]);
        assert!(matches!(refused, Err(Refusal::NotYours { .. })), "{other}");
    }
    let done = run(s.clone(), Author::Agent("Keys".into()), vec![fold(None)]).unwrap();
    assert_eq!(pitches(&done.session), [(1, 60)]);
    let lock = Command::Lock {
        target: LockTarget::Clip(ClipId(1)),
    };
    let locked = run(s, Author::User, vec![lock]).unwrap().session;
    let refused = run(locked, Author::Agent("Keys".into()), vec![fold(None)]);
    assert_eq!(
        refused.unwrap_err(),
        Refusal::Locked(LockTarget::Clip(ClipId(1)))
    );
}

fn stamp(at: u32, root: u8, quality: ChordQuality) -> Command {
    Command::StampChord {
        clip: ClipId(1),
        at,
        len: 480,
        root,
        quality,
        velocity: 90,
    }
}

/// Clip 1's notes as (id, start, len, pitch, velocity), by id.
fn notes(session: &Session) -> Vec<(u32, u32, u32, u8, u8)> {
    let (_, clip) = session.project.clip(ClipId(1)).unwrap();
    let mut notes: Vec<_> = clip
        .notes
        .iter()
        .map(|n| (n.id, n.start, n.len, n.pitch, n.vel))
        .collect();
    notes.sort_unstable();
    notes
}

#[test]
fn a_chord_lands_as_its_notes_beside_the_others() {
    let s = clip_in(None, &[48]);
    let cmd = stamp(960, 60, ChordQuality::Maj7);
    assert_eq!(
        describe(&cmd, &s.project),
        "stamped a C4 maj7 chord at tick 960 into clip 1 \"A\""
    );
    let done = run(s, Author::User, vec![cmd]).unwrap();
    assert!(done.edited);
    assert_eq!(
        notes(&done.session),
        [
            (1, 0, 240, 48, 100),
            (2, 960, 480, 60, 90),
            (3, 960, 480, 64, 90),
            (4, 960, 480, 67, 90),
            (5, 960, 480, 71, 90),
        ]
    );
}

#[test]
fn a_chord_that_does_not_fit_is_refused_whole() {
    let s = clip_in(None, &[]);
    let high = run(
        s.clone(),
        Author::User,
        vec![stamp(0, 125, ChordQuality::Major)],
    );
    assert_eq!(
        high.unwrap_err(),
        Refusal::Invalid("pitch 129 is above 127".into())
    );
    // One bar of 4/4 is 3840 ticks.
    let late = run(
        s.clone(),
        Author::User,
        vec![stamp(3840, 60, ChordQuality::Minor)],
    );
    assert!(matches!(late, Err(Refusal::Invalid(why)) if why.contains("past the clip")));
    for bad in [
        Command::StampChord {
            clip: ClipId(1),
            at: 0,
            len: 0,
            root: 60,
            quality: ChordQuality::Sus4,
            velocity: 90,
        },
        Command::StampChord {
            clip: ClipId(1),
            at: 0,
            len: 240,
            root: 60,
            quality: ChordQuality::Sus4,
            velocity: 0,
        },
    ] {
        assert!(
            run(s.clone(), Author::User, vec![bad.clone()]).is_err(),
            "{bad:?}"
        );
    }
}

#[test]
fn a_player_stamps_chords_only_into_its_own_clips() {
    let s = owned(clip_in(None, &[]));
    let cmd = stamp(0, 57, ChordQuality::Minor);
    let refused = run(s.clone(), Author::Agent("Bass".into()), vec![cmd.clone()]);
    assert!(matches!(refused, Err(Refusal::NotYours { .. })));
    let done = run(s, Author::Agent("Keys".into()), vec![cmd]).unwrap();
    assert_eq!(notes(&done.session).len(), 3);
}

#[test]
fn a_stamped_chord_is_one_undo_step_through_the_conductor() {
    let wait = std::time::Duration::from_secs(2);
    let (handle, _clock, _) = crate::conductor::spawn(clip_in(None, &[]), Box::new(|_| true));
    let tx = Transaction {
        author: Author::Mcp,
        label: "Stamp".into(),
        at: At::Now,
        cmds: vec![stamp(0, 62, ChordQuality::Dom7)],
    };
    handle.submit(tx).recv_timeout(wait).unwrap().unwrap();
    let stamped = handle.view();
    assert_eq!(notes(&stamped.session).len(), 4);
    assert_eq!(stamped.undo.as_deref(), Some("Stamp"));
    assert_eq!(
        handle.undo().recv_timeout(wait).unwrap().as_deref(),
        Some("Stamp")
    );
    let undone = handle.view();
    assert!(notes(&undone.session).is_empty());
    assert_eq!(undone.undo, None, "the chord was one step");
}

#[test]
fn the_project_folder_keeps_the_key() {
    let project = Project {
        key: Some(key(4, Scale::Phrygian)),
        ..Project::default()
    };
    let content = Content::of(&project, &Default::default(), Vec::new());
    let files = folder::files(&content).unwrap();
    let saved = String::from_utf8_lossy(&files["project.json"]).into_owned();
    assert!(saved.contains("\"key\""), "{saved}");
    assert_eq!(folder::read(&files).unwrap(), content);
}

#[test]
fn agents_are_told_the_key_once_there_is_one() {
    let mut project = Project::default();
    let perf = Default::default();
    assert!(!summarize(&project, &perf, None).contains("Key"));
    project.key = Some(key(4, Scale::Phrygian));
    assert!(summarize(&project, &perf, None).contains("Key: E phrygian.\n"));
}

#[test]
fn the_producer_has_every_key_command_and_a_player_those_for_its_clips() {
    let names = |tools: Vec<crate::llm::chat::ToolDef>| -> Vec<String> {
        tools.into_iter().map(|t| t.name).collect()
    };
    let producer = names(producer_tools());
    let player = names(player_tools());
    for name in ["set_key", "fold_to_scale", "stamp_chord"] {
        assert!(
            producer.iter().any(|n| n == name),
            "the Producer lacks {name}"
        );
    }
    for name in ["fold_to_scale", "stamp_chord"] {
        assert!(player.iter().any(|n| n == name), "a player lacks {name}");
    }
    assert!(
        !player.iter().any(|n| n == "set_key"),
        "the key is the Producer's"
    );
}

#[test]
fn a_fold_after_a_key_change_is_logged_with_the_new_key() {
    let s = clip_in(Some(key(0, Scale::Major)), &[61]);
    let tx = Transaction {
        author: Author::Agent("Producer".into()),
        label: "Dorian".into(),
        at: At::Now,
        cmds: vec![
            Command::SetKey {
                key: Some(key(2, Scale::Dorian)),
            },
            fold(None),
        ],
    };
    let entry = log_entry(&tx, &s.project, 3);
    assert_eq!(
        entry.lines,
        [
            "set the key to D dorian",
            "folded every note of clip 1 \"A\" into D dorian"
        ]
    );
}

#[test]
fn every_scale_a_style_suggests_reads_and_minor_is_written_in_full() {
    for style in crate::llm::styles::StyleCatalog::get().styles() {
        if let Some(name) = &style.suggested_scale {
            let read = serde_json::from_value::<Scale>(json!(name));
            assert!(read.is_ok(), "{}: {name}", style.id);
        }
    }
    let minor: Scale = serde_json::from_value(json!("minor")).unwrap();
    assert_eq!(minor, Scale::NaturalMinor);
    assert_eq!(serde_json::to_value(minor).unwrap(), json!("natural_minor"));
    let args = json!({ "key": { "root": 9, "scale": "minor" } });
    assert_eq!(
        from_named("set_key", args.as_object().unwrap().clone()),
        Ok(Command::SetKey {
            key: Some(key(9, Scale::NaturalMinor))
        })
    );
}

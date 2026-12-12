// ─── tests/digest_tests.rs ───────────────────────────────────────────────────
// What agents read: note names, positions, the digest of others' edits, and
// the project summary.

use crate::command::digest::{LogEntry, digest_since, log_entry, note_name, position, summarize};
use crate::command::{At, Author, Command, NoteSpec, Session, Transaction, apply_tx};
use crate::model::{ClipId, LockTarget, TrackId};

#[test]
fn notes_are_named_with_c4_at_60() {
    assert_eq!(note_name(60), "C4");
    assert_eq!(note_name(69), "A4");
    assert_eq!(note_name(0), "C-1");
    assert_eq!(note_name(127), "G9");
}

#[test]
fn positions_count_bars_and_beats_from_one() {
    assert_eq!(position(0, 3840), "1.1.000");
    assert_eq!(position(3840 + 960 + 5, 3840), "2.2.005");
    // 6/8: a bar is three quarters long.
    assert_eq!(position(2880, 2880), "2.1.000");
}

fn entry(rev: u64, author: Author, label: &str) -> LogEntry {
    LogEntry {
        rev,
        author,
        label: label.into(),
        lines: vec![format!("did {label}")],
    }
}

#[test]
fn the_digest_lists_what_others_did_after_a_revision() {
    let log = [
        entry(1, Author::User, "first"),
        entry(2, Author::Agent("Producer".into()), "second"),
        entry(3, Author::User, "third"),
    ];
    let digest = digest_since(&log, 1, &Author::Agent("Producer".into()));
    assert_eq!(digest, "rev 3 by you: third (did third)\n");
    assert_eq!(digest_since(&log, 3, &Author::Api), "");
}

fn session() -> Session {
    let tx = Transaction {
        author: Author::User,
        label: "setup".into(),
        at: At::Now,
        cmds: vec![
            Command::AddTrack {
                name: "Bass".into(),
                role: None,
            },
            Command::AddClip {
                track: TrackId(0),
                name: Some("Verse".into()),
                bars: Some(2),
                notes: Some(vec![NoteSpec {
                    start: 960,
                    len: 240,
                    pitch: 36,
                    vel: Some(90),
                    prob: Some(0.5),
                    ratchet: None,
                    cond: None,
                }]),
                launch: Some(true),
            },
            Command::Lock {
                target: LockTarget::Clip(ClipId(1)),
            },
        ],
    };
    apply_tx(Session::default(), &tx, 0).unwrap().session
}

#[test]
fn the_summary_names_tracks_clips_and_what_plays() {
    let s = session();
    let text = summarize(&s.project, &s.perf, None);
    assert!(
        text.starts_with("Tempo 120 BPM, 4/4, swing 0.00, stopped. Revision 1.\n"),
        "{text}"
    );
    assert!(text.contains("track 0 \"Bass\" (Other)\n"), "{text}");
    assert!(
        text.contains("clip 1 \"Verse\": 7680 ticks (2.00 bars), 1 notes [playing] [locked]"),
        "{text}"
    );
    assert!(!text.contains("note 1"), "notes only with focus");
    let focused = summarize(&s.project, &s.perf, Some(TrackId(0)));
    assert!(
        focused.contains("note 1 at 1.2.000 C2 len 240 vel 90 prob 0.50"),
        "{focused}"
    );
}

#[test]
fn a_log_entry_describes_each_command() {
    let s = session();
    let tx = Transaction {
        author: Author::Agent("Producer".into()),
        label: "Darker".into(),
        at: At::NextBar,
        cmds: vec![
            Command::SetTempo { bpm: 128.0 },
            Command::WriteNotes {
                clip: ClipId(1),
                notes: vec![],
            },
        ],
    };
    let e = log_entry(&tx, &s.project, 2);
    assert_eq!(e.rev, 2);
    assert_eq!(
        e.lines,
        [
            "set the tempo to 128 BPM",
            "wrote 0 notes into clip 1 \"Verse\""
        ]
    );
}

#[test]
fn the_summary_names_each_marker_by_id_tick_and_name() {
    let marked = |first: &str, second: &str| {
        let tx = Transaction {
            author: Author::User,
            label: "markers".into(),
            at: At::Now,
            cmds: vec![
                Command::AddMarker {
                    tick: 0,
                    name: first.into(),
                },
                Command::AddMarker {
                    tick: 3840,
                    name: second.into(),
                },
            ],
        };
        let s = apply_tx(session(), &tx, 0).unwrap().session;
        summarize(&s.project, &s.perf, None)
    };
    let text = marked("Intro", "Chorus");
    assert!(
        text.contains(
            "Markers: marker 2 \"Intro\" at 1.1.000 (tick 0), \
             marker 3 \"Chorus\" at 2.1.000 (tick 3840).\n"
        ),
        "{text}"
    );
    assert_ne!(marked("Chorus", "Intro"), text, "names tell markers apart");
    assert!(!summarize(&session().project, &session().perf, None).contains("Markers"));
}

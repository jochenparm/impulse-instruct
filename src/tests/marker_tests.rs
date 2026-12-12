// ─── tests/marker_tests.rs ───────────────────────────────────────────────────
// Markers: named points of the timeline that every author may set, kept in
// order, moved and cut with the time around them, saved with the project
// and named again when a turn is replayed.

use serde_json::json;

use super::editing_tests::{agent, edit, refusal, run, song, time, times};
use crate::agent::tools::{PluginInfo, Stage, World, player_tools, producer_tools, replay};
use crate::command::digest::describe;
use crate::command::{Author, Command, Created, Session};
use crate::model::{Marker, MarkerId};

fn markers(s: &Session) -> Vec<(u32, u32, &str)> {
    s.project
        .markers
        .iter()
        .map(|m| (m.id.0, m.tick, m.name.as_str()))
        .collect()
}

#[test]
fn markers_keep_the_order_of_their_ticks_through_every_edit() {
    let done = run(
        Session::default(),
        Author::User,
        json!([
            { "cmd": "add_marker", "tick": 3840, "name": " Verse " },
            { "cmd": "add_marker", "tick": 0, "name": "Intro" },
        ]),
    )
    .unwrap();
    assert_eq!(
        done.created,
        [Created::Marker(MarkerId(0)), Created::Marker(MarkerId(1))]
    );
    let s = done.session;
    assert_eq!(markers(&s), [(1, 0, "Intro"), (0, 3840, "Verse")]);
    let s = edit(s, json!([{ "cmd": "move_marker", "marker": 0, "tick": 0 }]));
    assert_eq!(markers(&s), [(0, 0, "Verse"), (1, 0, "Intro")]);
    let s = edit(
        s,
        json!([
            { "cmd": "rename_marker", "marker": 1, "name": "Start" },
            { "cmd": "remove_marker", "marker": 0 },
        ]),
    );
    assert_eq!(markers(&s), [(1, 0, "Start")]);
    assert_eq!(
        s.project.next_id, 2,
        "a marker's id comes from the one counter"
    );
}

#[test]
fn markers_refuse_an_empty_name_and_one_that_is_not_there() {
    let s = edit(
        Session::default(),
        json!([{ "cmd": "add_marker", "tick": 0, "name": "A" }]),
    );
    let add = json!([{ "cmd": "add_marker", "tick": 0, "name": "  " }]);
    assert_eq!(refusal(&s, Author::User, add), "a marker needs a name");
    let rename = json!([{ "cmd": "rename_marker", "marker": 0, "name": "" }]);
    assert_eq!(refusal(&s, Author::User, rename), "a marker needs a name");
    for cmd in [
        json!({ "cmd": "move_marker", "marker": 9, "tick": 0 }),
        json!({ "cmd": "rename_marker", "marker": 9, "name": "B" }),
        json!({ "cmd": "remove_marker", "marker": 9 }),
    ] {
        assert_eq!(
            refusal(&s, Author::User, json!([cmd])),
            "there is no marker 9"
        );
    }
}

/// `song()` with markers 2, 3 and 4 at 1920, 3840 and 9600.
fn marked() -> Session {
    edit(
        song(),
        json!([
            { "cmd": "add_marker", "tick": 1920, "name": "A" },
            { "cmd": "add_marker", "tick": 3840, "name": "B" },
            { "cmd": "add_marker", "tick": 9600, "name": "C" },
        ]),
    )
}

#[test]
fn inserted_time_moves_the_markers_after_it_and_deleted_time_drops_those_inside() {
    assert_eq!(
        markers(&time(marked(), "insert_time", 1920, 960)),
        [(2, 2880, "A"), (3, 4800, "B"), (4, 10560, "C")]
    );
    assert_eq!(
        markers(&time(marked(), "insert_time", 2000, 960)),
        [(2, 1920, "A"), (3, 4800, "B"), (4, 10560, "C")]
    );
    assert_eq!(
        markers(&time(marked(), "delete_time", 1920, 7680)),
        [(4, 1920, "C")]
    );
    assert_eq!(
        markers(&time(marked(), "delete_time", 0, 1920)),
        [(2, 0, "A"), (3, 1920, "B"), (4, 7680, "C")]
    );
    // The rest of the timeline moves as without markers.
    assert_eq!(
        times(&time(marked(), "delete_time", 1920, 7680)),
        times(&time(song(), "delete_time", 1920, 7680))
    );
}

#[test]
fn markers_and_placement_offsets_are_saved_in_a_project_folder() {
    let s = edit(
        marked(),
        json!([{ "cmd": "split_placement", "track": 0, "start": 0, "at": 1000 }]),
    );
    use crate::projects::{file::Content, folder};
    let content = Content::of(&s.project, &s.perf, Vec::new());
    let files = folder::files(&content).unwrap();
    let read = folder::read(&files).unwrap();
    assert_eq!(read, content);
    assert_eq!(read.project.markers.len(), 3);
    assert_eq!(read.project.tracks[0].timeline[1].offset, 1000);
}

#[test]
fn every_author_may_mark_the_timeline_and_the_log_names_each_marker() {
    let s = song();
    let add = json!([{ "cmd": "add_marker", "tick": 0, "name": "Drop" }]);
    let s = run(s, agent("Producer"), add).unwrap().session;
    let names: Vec<String> = producer_tools().into_iter().map(|t| t.name).collect();
    for name in [
        "add_marker",
        "move_marker",
        "rename_marker",
        "remove_marker",
    ] {
        assert!(names.iter().any(|n| n == name), "{name}");
        assert!(!player_tools().iter().any(|t| t.name == name), "{name}");
    }
    let id = s.project.markers[0].id;
    let lines: Vec<String> = [
        Command::MoveMarker {
            marker: id,
            tick: 960,
        },
        Command::RenameMarker {
            marker: id,
            name: "Break".into(),
        },
        Command::RemoveMarker { marker: id },
    ]
    .iter()
    .map(|cmd| describe(cmd, &s.project))
    .collect();
    assert_eq!(
        lines,
        [
            "moved marker 2 \"Drop\" to tick 960",
            "renamed marker 2 \"Drop\" to \"Break\"",
            "removed marker 2 \"Drop\""
        ]
    );
}

#[test]
fn a_replayed_turn_renames_the_marker_it_added_under_its_new_id() {
    let base = song();
    let first = MarkerId(base.project.next_id);
    let cmds = vec![
        Command::AddMarker {
            tick: 0,
            name: "Intro".into(),
        },
        Command::RenameMarker {
            marker: first,
            name: "Start".into(),
        },
    ];
    // Meanwhile someone else took the id the turn's marker had.
    let fresh = edit(base, json!([{ "cmd": "add_scene", "name": "S" }]));
    let world = World {
        device_dir: std::path::Path::new("unused-device-profiles"),
        plugins: &[] as &[PluginInfo],
        params: &|_, _| None,
        players: &[],
        listen: &|_, _| Err("no engine".into()),
        insert_params: &|_| None,
        sounds: &[],
        projects: None,
    };
    let stage = Stage::new(fresh, agent("Producer"));
    let created = [Created::Marker(first)];
    let (stage, _) = replay(stage, &world, &cmds, &created).unwrap();
    assert_eq!(
        stage.session.project.markers,
        [Marker {
            id: MarkerId(first.0 + 1),
            tick: 0,
            name: "Start".into()
        }]
    );
}

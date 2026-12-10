// ─── tests/projects_tests.rs ────────────────────────────────────────────────
// Saving, opening and autosaving projects (src/projects/mod.rs) against a
// real conductor and a folder of the test's own.  No engine: plugin states
// come from a stand-in.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use crate::command::{Author, Command, Session};
use crate::conductor::{Handle as Conductor, spawn};
use crate::projects::{Handle, UNSAVED};

const WAIT: Duration = Duration::from_secs(2);

#[test]
fn a_confirmation_from_another_project_cannot_replace_or_write_the_current_song() {
    let conductor = conductor();
    let dir = home("old-confirmation");
    let projects = Handle::start(conductor.clone(), dir.clone());
    let first = projects.in_epoch(conductor.view().epoch());
    add_track(&conductor, "First track");
    first.save_as("First", false).unwrap();
    let copy = dir.join("copy.kmproj");
    first.export(&copy, false).unwrap();
    let original = std::fs::read(&copy).unwrap();

    projects.new_project(false, Author::User).unwrap();
    add_track(&conductor, "Second track");
    projects.save_as("Second", false).unwrap();
    add_track(&conductor, "Unsaved track");
    let view = conductor.view();
    let status = projects.status();
    for error in [
        first.save().unwrap_err(),
        first.save_as("First", true).unwrap_err(),
        first.export(&copy, true).unwrap_err(),
        first.new_project(true, Author::User).unwrap_err(),
        first.open("First", true, Author::User).unwrap_err(),
        first.import(&copy, true).unwrap_err(),
    ] {
        assert_eq!(error, crate::conductor::REPLACED);
    }
    assert_eq!(projects.status(), status);
    assert_eq!(conductor.view().epoch(), view.epoch());
    assert_eq!(conductor.view().session.project, view.session.project);
    assert_eq!(std::fs::read(copy).unwrap(), original);
}

/// A data folder of this test's own.
pub(super) fn home(test: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "km-projects-test-{}-{test}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

pub(super) fn conductor() -> Conductor {
    spawn(Session::default(), Box::new(|_| true)).0
}

/// Add a track as the user and wait until it is there.
pub(super) fn add_track(conductor: &Conductor, name: &str) {
    let tx = crate::command::Transaction {
        author: Author::User,
        label: "add".into(),
        at: crate::command::At::Now,
        cmds: vec![Command::AddTrack {
            name: name.into(),
            role: None,
        }],
    };
    conductor.submit(tx).recv_timeout(WAIT).unwrap().unwrap();
}

/// A is dirty. Change it in the engine's capture callback, after the file
/// service has checked permission to replace A but before it asks the conductor.
fn refused_during_capture(
    cmds: Vec<Command>,
    replace: impl FnOnce(&Handle) -> Result<u64, String>,
) -> String {
    use std::sync::{Arc, OnceLock};

    let conductor = conductor();
    let dir = home("replace-during-capture");
    let discarded = dir.join("discarded.kmproj");
    let projects = Handle::start(conductor.clone(), dir);
    projects.save_as("B", false).unwrap();
    projects.save_as("A", false).unwrap();
    add_track(&conductor, "Keep this track");
    std::fs::write(&discarded, b"previous discard").unwrap();

    let epoch = conductor.view().epoch();
    let changed = Arc::new(OnceLock::new());
    let saved = changed.clone();
    let editing = conductor.clone();
    let caller = std::thread::current().id();
    projects.engine(Arc::new(move |_| {
        if std::thread::current().id() == caller {
            saved.get_or_init(|| {
                let edit = crate::command::Transaction {
                    author: Author::User,
                    label: "edit during capture".into(),
                    at: crate::command::At::Now,
                    cmds: cmds.clone(),
                };
                editing.submit(edit).recv_timeout(WAIT).unwrap().unwrap();
                editing.view().session.clone()
            });
        }
        Ok(Vec::new())
    }));

    let error = replace(&projects).expect_err("the project changed during capture");
    let view = conductor.view();
    assert_eq!(view.epoch(), epoch);
    assert_eq!(&view.session, changed.get().expect("capture ran"));
    assert_eq!(projects.status().name.as_deref(), Some("A"));
    assert_eq!(std::fs::read(discarded).unwrap(), b"previous discard");
    error
}

#[test]
fn open_preserves_a_recording_started_during_discard_capture() {
    let cmds = vec![
        Command::Record {
            track: Some(crate::model::TrackId(0)),
        },
        Command::Play,
    ];
    let error = refused_during_capture(cmds, |p| p.open("B", true, Author::User));
    assert_eq!(error, crate::projects::RECORDING);
}

#[test]
fn new_preserves_an_edit_made_during_discard_capture() {
    refused_during_capture(vec![Command::SetTempo { bpm: 187.0 }], |p| {
        p.new_project(true, Author::User)
    });
}

#[test]
fn a_project_is_saved_under_a_name_and_opened_again() {
    let conductor = conductor();
    let projects = Handle::start(conductor.clone(), home("save-open"));
    assert!(projects.autosaves());
    let status = projects.status();
    assert_eq!((status.name, status.dirty), (None, false));
    add_track(&conductor, "Bass");
    assert!(projects.status().dirty);
    assert!(projects.save().unwrap_err().contains("no name yet"));
    assert_eq!(projects.save_as("First", false).unwrap(), "First");
    let status = projects.status();
    assert_eq!(
        (status.name.as_deref(), status.dirty),
        (Some("First"), false)
    );
    assert_eq!(projects.list().unwrap()[0].name, "First");

    // A new project replaces it; opening brings it back under its name.
    projects.new_project(false, Author::User).unwrap();
    assert!(conductor.view().session.project.tracks.is_empty());
    add_track(&conductor, "Lead");
    let refused = projects.open("First", false, Author::User).unwrap_err();
    assert_eq!(refused, UNSAVED);
    let rev = projects.open("First", true, Author::User).unwrap();
    let view = conductor.view();
    assert_eq!(view.epoch(), rev);
    assert_eq!(view.session.project.tracks[0].name, "Bass");
    let status = projects.status();
    assert_eq!(
        (status.name.as_deref(), status.dirty),
        (Some("First"), false)
    );
}

// ─── the Producer's project tools ─────────────────────────────────────────────

mod producer {
    use serde_json::{Value, json};

    use super::*;
    use crate::agent::project_files;
    use crate::agent::tools::{Effect, PluginInfo, Stage, World, run_tool};
    use crate::llm::chat::ToolCall;

    fn tool(stage: &mut Stage, projects: &Handle, name: &str, args: Value) -> (bool, String) {
        let world = World {
            plugins: &[] as &[PluginInfo],
            params: &|_, _| None,
            players: &[],
            listen: &|_, _| Err("no engine".into()),
            insert_params: &|_| None,
            sounds: &[],
            device_dir: std::path::Path::new("/nonexistent"),
            projects: Some(projects),
        };
        let call = ToolCall {
            id: "c".into(),
            name: name.into(),
            args,
        };
        let result = run_tool(stage, &world, &call);
        (result.ok, result.content)
    }

    #[test]
    fn the_producer_saves_and_opens_projects_once_its_turn_is_over() {
        let conductor = conductor();
        let projects = Handle::start(conductor.clone(), home("producer"));
        add_track(&conductor, "Bass");
        let producer = Author::Agent(crate::agent::PRODUCER.into());
        let mut stage = Stage::new(conductor.view().session.clone(), producer);

        let (ok, said) = tool(
            &mut stage,
            &projects,
            "open_project",
            json!({"name": "Song"}),
        );
        assert!(!ok && said.contains("no project named"), "{said}");
        let (ok, said) = tool(
            &mut stage,
            &projects,
            "save_project",
            json!({"name": "../x"}),
        );
        assert!(!ok, "{said}");
        let (ok, _) = tool(
            &mut stage,
            &projects,
            "save_project",
            json!({"name": "Song"}),
        );
        assert!(ok);
        let (ok, _) = tool(&mut stage, &projects, "new_project", json!({}));
        assert!(ok);
        let (ok, said) = tool(&mut stage, &projects, "save_project", json!({"name": null}));
        assert!(!ok && said.contains("already replaces"), "{said}");
        let (ok, said) = tool(&mut stage, &projects, "add_track", json!({"name": "Late"}));
        assert!(!ok && said.contains("already replaces"), "{said}");
        assert_eq!(
            stage.effects,
            [
                Effect::SaveProject {
                    name: Some("Song".into())
                },
                Effect::NewProject
            ]
        );
        let mut player = Stage::for_player(conductor.view().session.clone(), "Drummer");
        let (ok, _) = tool(
            &mut player,
            &projects,
            "save_project",
            json!({"name": null}),
        );
        assert!(!ok, "a player has no project tools");

        // Once the turn is over: in order, for the project it was for.
        let epoch = conductor.view().epoch();
        let lines = project_files(&projects.in_epoch(epoch), stage.effects.clone());
        let said: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            said,
            [
                "Did save the project as \"Song\".",
                "Did start a new project."
            ]
        );
        assert!(conductor.view().session.project.tracks.is_empty());
        let (ok, listed) = tool(&mut stage, &projects, "list_projects", json!({}));
        assert!(ok && listed.contains("Song"), "{listed}");
        // What was asked for the project before does nothing now.
        let save = vec![Effect::SaveProject { name: None }];
        let lines = project_files(&projects.in_epoch(epoch), save);
        assert!(
            lines[0].text.starts_with("Could not save"),
            "{:?}",
            lines[0]
        );
    }
}

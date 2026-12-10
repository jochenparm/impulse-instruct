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

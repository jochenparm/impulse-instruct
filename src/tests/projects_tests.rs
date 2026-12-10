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

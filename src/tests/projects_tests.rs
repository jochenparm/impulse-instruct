// Project folders through the same handle used by the window, HTTP and the
// Producer. Each test owns its conductor and data directory.
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::journal_tests::{have_git, test_dir, tx_by};
use crate::command::{Author, Command, Session};
use crate::conductor::{self, Handle as Conductor};
use crate::engine::supervisor::{Seed, SlotKey};
use crate::model::TrackId;
use crate::projects::file::{Content, decode, encode};
use crate::projects::journal::{Journal, reopen_repo};
use crate::projects::{Handle, TAKE_PENDING};

const WAIT: Duration = Duration::from_secs(8);

fn start(home: &Path) -> (Conductor, Handle) {
    let conductor = conductor::spawn(Session::default(), Box::new(|_| true)).0;
    let projects = Handle::start(conductor.clone(), home.to_owned()).unwrap();
    (conductor, projects)
}

fn edit(conductor: &Conductor, cmds: Vec<Command>) {
    conductor
        .submit(tx_by(Author::User, "Edit", cmds))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
}

fn add(conductor: &Conductor, name: &str) {
    edit(
        conductor,
        vec![Command::AddTrack {
            name: name.into(),
            role: None,
        }],
    );
}

fn patch(byte: u8) -> Vec<Seed> {
    vec![(
        SlotKey::Instrument { track: TrackId(0) },
        "clap:test.synth".into(),
        vec![byte],
    )]
}

fn full_content(byte: u8) -> Content {
    let session = super::project_file_tests::full();
    Content::of(&session.project, &session.perf, patch(byte))
}

#[test]
fn commands_from_a_previous_epoch_leave_the_current_folder_and_export_untouched() {
    let home = test_dir("folder-epoch");
    let (conductor, projects) = start(&home);
    projects.rename("First").unwrap();
    let first = projects.in_epoch(conductor.view().epoch());
    projects.new_project(Author::User).unwrap();
    let status = projects.status();
    let file = home.join("copy.kmproj");
    projects.export(&file, false).unwrap();
    let bytes = std::fs::read(&file).unwrap();
    let epoch = conductor.view().epoch();
    for error in [
        first.checkpoint("Stale", Author::User).unwrap_err(),
        first.duplicate("Stale", Author::User).unwrap_err(),
        first.rename("Stale").unwrap_err(),
        first.open("First", Author::User).unwrap_err(),
        first.new_project(Author::User).unwrap_err(),
        first.import(&file).unwrap_err(),
        first.export(&file, true).unwrap_err(),
    ] {
        assert_eq!(error, conductor::REPLACED);
    }
    assert_eq!(conductor.view().epoch(), epoch);
    assert_eq!(projects.status(), status);
    assert_eq!(std::fs::read(file).unwrap(), bytes);
    assert!(!home.join("projects/Stale").exists());
    projects.close(WAIT).unwrap();
}

#[test]
fn a_named_folder_reopens_with_its_latest_edits_and_duplicates_keep_its_history() {
    if !have_git() {
        return;
    }
    let home = test_dir("folder-names");
    let (conductor, projects) = start(&home);
    assert_eq!(projects.status().name, "Untitled");
    add(&conductor, "Bass");
    projects.rename("First").unwrap();
    let rev = projects.checkpoint("Verse", Author::User).unwrap();
    assert_eq!(rev, conductor.view().session.project.rev);
    projects.duplicate("Copy", Author::User).unwrap();
    assert_eq!(projects.status().checkpoints, ["Verse"]);
    add(&conductor, "Drums");
    projects.rename("Beat").unwrap();
    assert!(!home.join("projects/Copy").exists());
    assert!(projects.rename("First").is_err());
    assert!(projects.open("../First", Author::Api).is_err());
    projects.open("First", Author::User).unwrap();
    assert_eq!(conductor.view().session.project.tracks.len(), 1);
    edit(&conductor, vec![Command::SetTempo { bpm: 142.0 }]);
    projects.close(WAIT).unwrap();
    let (conductor, projects) = start(&home);
    assert_eq!(projects.status().name, "First");
    assert_eq!(projects.status().checkpoints, ["Verse"]);
    assert_eq!(conductor.view().session.project.tempo.bpm, 142.0);
    projects.open("Beat", Author::User).unwrap();
    assert_eq!(conductor.view().session.project.tracks[1].name, "Drums");
    projects.close(WAIT).unwrap();
}

#[test]
fn a_second_instance_or_locked_destination_cannot_replace_the_open_project() {
    let home = test_dir("folder-ownership");
    let (conductor, projects) = start(&home);
    projects.rename("Source").unwrap();
    projects.duplicate("Target", Author::User).unwrap();
    projects.open("Source", Author::User).unwrap();
    let contender = conductor::spawn(Session::default(), Box::new(|_| true)).0;
    assert!(Handle::start(contender, home.clone()).is_err());
    let other = Journal::start(home.join("projects/Target"));
    other.flush(WAIT).unwrap();
    let epoch = conductor.view().epoch();
    assert!(projects.open("Target", Author::User).is_err());
    assert_eq!(conductor.view().epoch(), epoch);
    assert_eq!(
        std::fs::read_to_string(home.join("current-project")).unwrap(),
        "Source"
    );
    add(&conductor, "Survives refusal");
    projects.close(WAIT).unwrap();
    other.close(None, WAIT);
    let song = reopen_repo(&home.join("projects/Source")).unwrap().unwrap();
    assert_eq!(song.content.project.tracks[0].name, "Survives refusal");
}

#[test]
fn export_import_and_restart_keep_the_complete_project_and_sound() {
    let home = test_dir("folder-portable");
    let (conductor, projects) = start(&home);
    let content = full_content(7);
    let original = home.join("Song.kmproj");
    let bytes = encode(&content, None, false).unwrap();
    std::fs::write(&original, &bytes).unwrap();
    projects.import(&original).unwrap();
    assert_eq!(projects.status().name, "Song");
    assert_eq!(
        conductor.view().opened.as_ref().unwrap().states,
        content.states
    );
    let copy = home.join("copy.kmproj");
    projects.export(&copy, false).unwrap();
    assert!(projects.export(&copy, false).is_err());
    assert_eq!(
        decode(&std::fs::read(&copy).unwrap()).unwrap().content,
        content
    );
    projects.engine(Arc::new(|_, _| Ok(patch(9))));
    projects.export(&copy, true).unwrap();
    assert_eq!(
        decode(&std::fs::read(copy).unwrap())
            .unwrap()
            .content
            .states,
        patch(9)
    );
    projects.close(WAIT).unwrap();
    let (conductor, projects) = start(&home);
    assert_eq!(conductor.view().opened.as_ref().unwrap().states, patch(9));
    assert_eq!(std::fs::read(original).unwrap(), bytes);
    projects.close(WAIT).unwrap();
}

#[test]
fn legacy_projects_convert_by_name_once_and_invalid_files_stay_listed() {
    let home = test_dir("folder-legacy");
    let root = home.join("projects");
    std::fs::create_dir(&root).unwrap();
    let source = root.join("Song.kmproj");
    let bytes = encode(&full_content(3), Some("Song"), false).unwrap();
    std::fs::write(&source, &bytes).unwrap();
    std::fs::write(root.join("Broken.kmproj"), b"broken").unwrap();
    let (conductor, projects) = start(&home);
    assert!(!root.join("Song").exists());
    assert!(
        projects
            .list()
            .unwrap()
            .iter()
            .any(|p| p.name == "Broken" && p.error.is_some())
    );
    assert!(projects.open("Broken", Author::Api).is_err());
    assert!(!root.join("Broken").exists());
    projects.open("Song", Author::Api).unwrap();
    assert_eq!(std::fs::read(&source).unwrap(), bytes);
    assert_eq!(conductor.view().opened.as_ref().unwrap().states, patch(3));
    projects.new_project(Author::User).unwrap();
    std::fs::write(&source, b"old file is no longer used").unwrap();
    projects.open("Song", Author::Api).unwrap();
    assert_eq!(conductor.view().opened.as_ref().unwrap().states, patch(3));
    assert!(
        projects
            .list()
            .unwrap()
            .iter()
            .find(|p| p.name == "Song")
            .unwrap()
            .error
            .is_none()
    );
    projects.close(WAIT).unwrap();
}

#[test]
fn an_old_autosave_is_recovered_once_and_discarded_files_require_explicit_import() {
    let home = test_dir("folder-old-autosave");
    let root = home.join("projects");
    std::fs::create_dir(&root).unwrap();
    let auto = encode(&full_content(2), Some("Earlier"), true).unwrap();
    let discarded = encode(&full_content(8), None, false).unwrap();
    std::fs::write(home.join("autosave.kmproj"), &auto).unwrap();
    std::fs::write(root.join("Recovered.kmproj"), &auto).unwrap();
    let discarded_file = home.join("discarded.kmproj");
    std::fs::write(&discarded_file, &discarded).unwrap();
    let (conductor, projects) = start(&home);
    assert_eq!(projects.status().name, "Recovered 2");
    assert_eq!(conductor.view().opened.as_ref().unwrap().states, patch(2));
    projects.new_project(Author::User).unwrap();
    let fresh = projects.status().name;
    projects.close(WAIT).unwrap();
    let (conductor, projects) = start(&home);
    assert_eq!(projects.status().name, fresh);
    assert!(conductor.view().session.project.tracks.is_empty());
    projects.import(&discarded_file).unwrap();
    assert_eq!(conductor.view().opened.as_ref().unwrap().states, patch(8));
    assert_eq!(std::fs::read(home.join("autosave.kmproj")).unwrap(), auto);
    assert_eq!(std::fs::read(discarded_file).unwrap(), discarded);
    projects.close(WAIT).unwrap();
}

#[test]
fn an_edit_during_checkpoint_capture_leaves_the_newer_revision_untagged() {
    let home = test_dir("folder-checkpoint-race");
    let (conductor, projects) = start(&home);
    let once = Arc::new(std::sync::Once::new());
    let editor = conductor.clone();
    projects.engine(Arc::new(move |_, _| {
        once.call_once(|| add(&editor, "Landed during capture"));
        Ok(Vec::new())
    }));
    assert!(projects.checkpoint("Earlier", Author::User).is_err());
    assert!(projects.status().checkpoints.is_empty());
    let name = projects.status().name;
    projects.close(WAIT).unwrap();
    let song = reopen_repo(&home.join("projects").join(name))
        .unwrap()
        .unwrap();
    assert_eq!(song.content.project.tracks[0].name, "Landed during capture");
}

#[test]
fn a_forced_capture_failure_preserves_the_source_and_selected_folder() {
    let home = test_dir("folder-refusal");
    let (conductor, projects) = start(&home);
    projects.rename("Source").unwrap();
    projects.duplicate("Target", Author::User).unwrap();
    projects.open("Source", Author::User).unwrap();
    let epoch = conductor.view().epoch();
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let capture = failing.clone();
    projects.engine(Arc::new(move |_, _| {
        if capture.load(Ordering::Acquire) {
            Err("cannot read the sound".into())
        } else {
            Ok(Vec::new())
        }
    }));
    assert_eq!(
        projects.open("Target", Author::User).unwrap_err(),
        "cannot read the sound"
    );
    assert_eq!(conductor.view().epoch(), epoch);
    assert_eq!(projects.status().name, "Source");
    assert_eq!(
        std::fs::read_to_string(home.join("current-project")).unwrap(),
        "Source"
    );
    failing.store(false, Ordering::Release);
    add(&conductor, "Still editable");
    projects.close(WAIT).unwrap();
}

#[test]
fn a_selection_write_failure_keeps_the_outgoing_project_available() {
    let home = test_dir("folder-selection-error");
    let (conductor, projects) = start(&home);
    projects.rename("Source").unwrap();
    projects.duplicate("Target", Author::User).unwrap();
    projects.open("Source", Author::User).unwrap();
    let epoch = conductor.view().epoch();
    let selection = home.join("current-project");
    std::fs::remove_file(&selection).unwrap();
    std::fs::create_dir(&selection).unwrap();
    assert!(projects.open("Target", Author::User).is_err());
    assert_eq!(conductor.view().epoch(), epoch);
    assert_eq!(projects.status().name, "Source");
    std::fs::remove_dir(&selection).unwrap();
    add(&conductor, "After refusal");
    projects.open("Target", Author::User).unwrap();
    let source = reopen_repo(&home.join("projects/Source")).unwrap().unwrap();
    assert_eq!(source.content.project.tracks[0].name, "After refusal");
    projects.close(WAIT).unwrap();
}

#[test]
fn closing_or_checkpointing_an_open_project_cannot_reuse_sound_from_a_previous_epoch() {
    let home = test_dir("folder-late-sound");
    let (conductor, projects) = start(&home);
    let file = home.join("Song.kmproj");
    std::fs::write(&file, encode(&full_content(1), None, false).unwrap()).unwrap();
    projects.import(&file).unwrap();
    let old = conductor.view().session.clone();
    projects.new_project(Author::User).unwrap();
    projects.before_plugin_load(&old, patch(9));
    if have_git() {
        projects.checkpoint("Fresh", Author::User).unwrap();
    }
    let name = projects.status().name;
    projects.close(WAIT).unwrap();
    let fresh = reopen_repo(&home.join("projects").join(name))
        .unwrap()
        .unwrap();
    assert!(fresh.content.states.is_empty());
    let first = reopen_repo(&home.join("projects/Song")).unwrap().unwrap();
    assert_eq!(first.content.states, patch(1));
}

#[test]
fn pending_midi_takes_and_active_recording_keep_the_outgoing_project_selected() {
    let home = test_dir("folder-pending-take");
    let (conductor, projects) = start(&home);
    projects.rename("Empty").unwrap();
    projects.new_project(Author::User).unwrap();
    let source = projects.status().name;
    add(&conductor, "Piano");
    let pending = &conductor.shared().take_pending;
    pending.store(true, Ordering::Release);
    assert_eq!(
        projects.open("Empty", Author::User).unwrap_err(),
        TAKE_PENDING
    );
    assert_eq!(projects.status().name, source);
    pending.store(false, Ordering::Release);
    edit(
        &conductor,
        vec![
            Command::Record {
                track: Some(TrackId(0)),
            },
            Command::Play,
        ],
    );
    assert_eq!(
        projects.open("Empty", Author::User).unwrap_err(),
        crate::projects::RECORDING
    );
    edit(&conductor, vec![Command::Stop]);
    pending.store(true, Ordering::Release);
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            add(&conductor, "Final take");
            pending.store(false, Ordering::Release);
        });
        projects.open("Empty", Author::User).unwrap();
    });
    let old = reopen_repo(&home.join("projects").join(source))
        .unwrap()
        .unwrap();
    assert_eq!(old.content.project.tracks[1].name, "Final take");
    projects.close(WAIT).unwrap();
}

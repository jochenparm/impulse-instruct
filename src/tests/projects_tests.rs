// Project folders through the same handle used by the window, HTTP and the
// Producer. Each test owns its conductor and data directory.
use super::wait_until;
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

const ENGINE: u64 = 9151;

fn capture_with(
    projects: &Handle,
    read: impl Fn(u64, crate::engine::supervisor::CaptureAt) -> Result<Vec<Seed>, String>
    + Send
    + Sync
    + 'static,
) {
    projects.bind_capture(
        ENGINE,
        Arc::new(move |epoch, revision, at, _timeout| {
            Ok(crate::engine::supervisor::CapturedStates {
                epoch,
                revision,
                engine_instance: ENGINE,
                sequence: 0,
                states: read(revision, at)?,
                unavailable: Vec::new(),
                _hold: None,
            })
        }),
    );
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
fn an_unreadable_remembered_project_starts_empty_and_stays_listed() {
    for name in ["Untitled", "Broken", "Damaged"] {
        let home = test_dir("remembered-project-fallback");
        let root = home.join("projects");
        std::fs::create_dir(&root).unwrap();
        let original = match name {
            "Broken" => Some(root.join("Broken.kmproj")),
            "Damaged" => {
                std::fs::create_dir(root.join(name)).unwrap();
                Some(root.join(name).join("kapellmeister.json"))
            }
            _ => None,
        };
        if let Some(path) = &original {
            std::fs::write(path, b"unreadable project").unwrap();
        }
        std::fs::write(home.join("current-project"), name).unwrap();
        let (conductor, projects) = start(&home);
        let status = projects.status();
        assert_ne!(status.name, name);
        assert!(status.error.is_none());
        assert!(status.warning.unwrap().contains(name));
        assert!(conductor.view().session.project.tracks.is_empty());
        assert!(
            projects
                .list()
                .unwrap()
                .iter()
                .any(|p| p.name == name && p.error.is_some())
        );
        assert_eq!(root.join(name).is_dir(), name == "Damaged");
        if let Some(path) = original {
            assert_eq!(std::fs::read(path).unwrap(), b"unreadable project");
        }
        add(&conductor, "Recovered session");
        projects.close(WAIT).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join("current-project")).unwrap(),
            status.name
        );
        let (conductor, projects) = start(&home);
        assert_eq!(
            conductor.view().session.project.tracks[0].name,
            "Recovered session"
        );
        projects.close(WAIT).unwrap();
    }
}

#[test]
fn the_remembered_open_error_is_listed_until_the_project_can_open() {
    let home = test_dir("offline-revision-startup");
    let (_, projects) = start(&home);
    let broken = projects.status().name;
    projects.close(WAIT).unwrap();
    let receipt = home
        .join("projects")
        .join(&broken)
        .join("local/offline-revision.json");
    std::fs::write(&receipt, b"damaged receipt").unwrap();
    let (_, fallback) = start(&home);
    let row = |projects: &Handle| {
        projects
            .list()
            .unwrap()
            .into_iter()
            .find(|p| p.name == broken)
            .unwrap()
    };
    assert!(
        row(&fallback).error.is_some(),
        "the model is valid but full recovery failed"
    );
    let selected = fallback.status().name;
    fallback.close(WAIT).unwrap();
    let (_, reopened) = start(&home);
    assert_eq!(reopened.status().name, selected);
    assert!(
        row(&reopened)
            .error
            .is_some_and(|why| why.contains("offline-revision.json")),
        "the unrepaired project must still show its error after restarting"
    );
    assert_eq!(std::fs::read(&receipt).unwrap(), b"damaged receipt");
    std::fs::remove_file(receipt).unwrap();
    reopened.open(&broken, Author::User).unwrap();
    assert!(row(&reopened).error.is_none());
    reopened.close(WAIT).unwrap();
}

#[test]
fn a_malformed_remembered_name_can_start_a_new_project() {
    let home = test_dir("invalid-remembered-name");
    std::fs::write(home.join("current-project"), [0xff]).unwrap();
    let (_, projects) = start(&home);
    assert_eq!(projects.status().name, "Untitled");
    assert!(
        projects
            .status()
            .warning
            .unwrap()
            .contains("current-project")
    );
    projects.close(WAIT).unwrap();
}

#[test]
fn cursor_moves_while_a_checkpoint_is_stuck() {
    use crate::engine::supervisor::CaptureAt;
    if !have_git() {
        return;
    }
    let home = test_dir("cursor-without-writer");
    let (conductor, projects) = start(&home);
    projects
        .checkpoint("Before the stall", Author::User)
        .unwrap();
    let local = home.join("projects/Untitled/local");
    let git_guard = std::fs::File::open(local.join("git-errors")).unwrap();
    git_guard.lock().unwrap();
    add(&conductor, "First");
    let first = conductor.view().history.last().unwrap().id;
    add(&conductor, "Second");
    wait_until("writer is inside the Git transaction", WAIT, || {
        local.join("write-set/intent.json").is_file()
    });
    let (arrived, waiting) = crossbeam_channel::bounded(1);
    let (release, stalled) = crossbeam_channel::bounded::<()>(0);
    capture_with(&projects, move |_, at| {
        if at == CaptureAt::Checkpoint {
            arrived.send(()).unwrap();
            let _ = stalled.recv_timeout(WAIT);
        }
        Err("plugin unavailable".into())
    });
    let busy = projects.clone();
    let checkpoint = std::thread::spawn(move || busy.checkpoint("Verse", Author::User));
    waiting.recv_timeout(WAIT).unwrap();
    let quick = Duration::from_millis(500);
    let moves = (|| {
        conductor.undo().recv_timeout(quick)?.expect("Undo");
        assert_eq!(conductor.view().session.project.tracks.len(), 1);
        conductor.redo().recv_timeout(quick)?.expect("Redo");
        assert_eq!(conductor.view().session.project.tracks.len(), 2);
        conductor.go_to(first).recv_timeout(quick)?.expect("Go To");
        Ok::<_, crossbeam_channel::RecvTimeoutError>(())
    })();
    drop(git_guard);
    drop(release);
    assert!(checkpoint.join().unwrap().is_err());
    moves.expect("history waits for a checkpoint or plugin");
    assert_eq!(conductor.view().session.project.tracks.len(), 1);
}

#[test]
fn live_retry_requires_reopening_a_changed_project_model() {
    use super::journal_tests::git_out;
    if !have_git() {
        return;
    }
    for (commit_brief, remove_brief) in [(true, false), (false, false), (true, true), (false, true)]
    {
        let home = test_dir("live-external-model");
        let (conductor, projects) = start(&home);
        let rescue_sound = commit_brief && !remove_brief;
        if rescue_sound {
            let file = home.join("Pad.kmproj");
            std::fs::write(&file, encode(&full_content(1), None, false).unwrap()).unwrap();
            projects.import(&file).unwrap();
        }
        if remove_brief {
            edit(
                &conductor,
                vec![Command::SetBrief {
                    text: "previous brief".into(),
                }],
            );
        }
        projects.checkpoint("Start", Author::User).unwrap();
        let name = projects.status().name;
        let dir = home.join("projects").join(&name);
        std::fs::write(dir.join("notes"), "score").unwrap();
        git_out(&dir, &["add", "notes"]);
        edit(&conductor, vec![Command::SetTempo { bpm: 151.0 }]);
        assert!(projects.checkpoint("Waiting", Author::User).is_err());
        let wanted = if remove_brief {
            std::fs::remove_file(dir.join("brief.md")).unwrap();
            ""
        } else {
            std::fs::write(dir.join("brief.md"), "external brief").unwrap();
            "external brief"
        };
        if commit_brief {
            git_out(&dir, &["add", "brief.md"]);
        }
        git_out(
            &dir,
            &[
                "-c",
                "user.name=Writer",
                "-c",
                "user.email=w@x",
                "commit",
                "-qm",
                "Score",
            ],
        );
        add(&conductor, "Stale edit");
        let why = projects.checkpoint("Stale", Author::User).unwrap_err();
        assert!(why.to_lowercase().contains("reopen"), "{why}");
        let assert_brief = || {
            assert_eq!(dir.join("brief.md").exists(), !remove_brief);
            let name = git_out(&dir, &["ls-tree", "--name-only", "main", "brief.md"]);
            assert_eq!(name.trim().is_empty(), remove_brief);
            if !remove_brief {
                assert_eq!(
                    std::fs::read_to_string(dir.join("brief.md")).unwrap(),
                    wanted
                );
                assert_eq!(git_out(&dir, &["show", "main:brief.md"]), wanted);
            }
        };
        assert_brief();
        let status = projects.status().error.unwrap();
        assert!(
            status.contains("not saved since the folder changed outside"),
            "{status}"
        );
        if rescue_sound {
            let model = dir.join("project.json");
            let valid = std::fs::read(&model).unwrap();
            std::fs::write(&model, b"broken outside").unwrap();
            assert!(projects.open(&name, Author::User).is_err());
            assert!(
                conductor
                    .view()
                    .session
                    .project
                    .tracks
                    .iter()
                    .any(|t| t.name == "Stale edit")
            );
            git_out(&dir, &["branch", "writers-score", "HEAD"]);
            git_out(&dir, &["symbolic-ref", "HEAD", "refs/heads/writers-score"]);
            std::fs::write(dir.join("notes"), "staged score").unwrap();
            git_out(&dir, &["add", "notes"]);
            let index = std::fs::read(dir.join(".git/index")).unwrap();
            capture_with(&projects, |_, _| Ok(patch(8)));
            let source_head = git_out(&dir, &["rev-parse", "HEAD"]);
            assert!(projects.duplicate(&name, Author::User).is_err());
            assert_eq!(projects.status().name, name);
            projects.duplicate("Keep my edits", Author::User).unwrap();
            assert_eq!(projects.status().name, "Keep my edits");
            assert!(projects.status().error.is_none());
            assert!(projects.status().checkpoints.iter().any(|n| n == "Start"));
            assert!(
                conductor
                    .view()
                    .session
                    .project
                    .tracks
                    .iter()
                    .any(|t| t.name == "Stale edit")
            );
            projects.checkpoint("My edits", Author::User).unwrap();
            let copy = home.join("projects/Keep my edits");
            git_out(
                &copy,
                &["merge-base", "--is-ancestor", source_head.trim(), "HEAD"],
            );
            assert_eq!(
                std::fs::read(copy.join("states/instrument-0.state")).unwrap(),
                [8]
            );
            assert_eq!(
                std::fs::read(dir.join("states/instrument-0.state")).unwrap(),
                [1]
            );
            assert_eq!(git_out(&dir, &["rev-parse", "HEAD"]), source_head);
            assert_eq!(
                git_out(&copy, &["symbolic-ref", "HEAD"]).trim(),
                "refs/heads/main"
            );
            assert_eq!(
                git_out(&dir, &["symbolic-ref", "HEAD"]).trim(),
                "refs/heads/writers-score"
            );
            assert_eq!(std::fs::read(dir.join(".git/index")).unwrap(), index);
            assert!(
                git_out(&copy, &["diff", "--cached", "--name-only"])
                    .trim()
                    .is_empty()
            );
            assert_eq!(git_out(&dir, &["show", ":notes"]), "staged score");
            git_out(&dir, &["restore", "--staged", "--worktree", "notes"]);
            assert_eq!(std::fs::read(&model).unwrap(), b"broken outside");
            std::fs::write(&model, valid).unwrap();
            assert_brief();
        }
        if !commit_brief && remove_brief {
            use crate::engine::supervisor::CaptureAt;
            let source = conductor.clone();
            let first = std::sync::atomic::AtomicBool::new(true);
            capture_with(&projects, move |_, at| {
                if at == CaptureAt::Switch && first.swap(false, Ordering::AcqRel) {
                    add(&source, "Edit during reopen");
                }
                Ok(Vec::new())
            });
            assert!(
                projects
                    .open(&name, Author::User)
                    .unwrap_err()
                    .contains("changed")
            );
            projects
                .duplicate("Keep the later edit", Author::User)
                .unwrap();
            assert!(
                conductor
                    .view()
                    .session
                    .project
                    .tracks
                    .iter()
                    .any(|t| t.name == "Edit during reopen")
            );
            assert_brief();
        }
        projects.open(&name, Author::User).unwrap();
        assert_eq!(conductor.view().session.project.brief, wanted);
        assert_eq!(conductor.view().session.project.tempo.bpm, 151.0);
        add(&conductor, "Fresh edit");
        projects.checkpoint("Fresh", Author::User).unwrap();
        assert_brief();
        projects.close(WAIT).unwrap();
        std::fs::remove_dir_all(home).unwrap();
    }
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
    capture_with(&projects, |_, _| Ok(patch(9)));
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
    capture_with(&projects, move |_, _| {
        once.call_once(|| add(&editor, "Landed during capture"));
        Ok(Vec::new())
    });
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
    capture_with(&projects, move |_, _| {
        if capture.load(Ordering::Acquire) {
            Err("cannot read the sound".into())
        } else {
            Ok(Vec::new())
        }
    });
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
    edit(
        &conductor,
        vec![
            Command::AddTrack {
                name: "Reused ID".into(),
                role: None,
            },
            Command::SetInstrument {
                track: TrackId(0),
                plugin: Some("clap:test.synth".into()),
            },
        ],
    );
    assert!(
        conductor
            .persist_sounds(old.project.rev, None, Some(patch(9)), None)
            .recv_timeout(WAIT)
            .unwrap()
            .is_err()
    );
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
fn automation_arm_protects_the_project_without_arming_midi() {
    let home = test_dir("folder-automation-arm");
    let (conductor, projects) = start(&home);
    projects.rename("Empty").unwrap();
    projects.new_project(Author::User).unwrap();
    let source = projects.status().name;
    edit(
        &conductor,
        vec![Command::ArmAutomation {
            armed: true,
            punch_in: false,
            punch_out: false,
        }],
    );
    for author in [Author::Agent("Producer".into()), Author::Mcp] {
        assert!(
            projects
                .open("Empty", author)
                .unwrap_err()
                .contains("armed")
        );
        assert_eq!(projects.status().name, source);
        let view = conductor.view();
        assert!(!view.session.perf.has_armed());
        assert!(view.session.perf.automation_arm.is_some());
    }
    projects.open("Empty", Author::User).unwrap();
    assert!(conductor.view().session.perf.automation_arm.is_none());
    projects.close(WAIT).unwrap();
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
        vec![Command::Record {
            track: Some(TrackId(0)),
        }],
    );
    for author in [Author::Agent("Producer".into()), Author::Mcp] {
        assert!(
            projects
                .open("Empty", author)
                .unwrap_err()
                .contains("armed")
        );
        assert_eq!(projects.status().name, source);
    }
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
            wait_until("the project switch to start", WAIT, || {
                projects.status().busy
            });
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

#[test]
fn startup_claims_the_project_selection_before_opening_a_writer() {
    let home = test_dir("folder-startup-owner");
    let (_, projects) = start(&home);
    projects.rename("First").unwrap();
    projects.duplicate("Second", Author::User).unwrap();
    // Even a changed selection cannot give a second launcher authority over this home.
    std::fs::write(home.join("current-project"), "First").unwrap();
    let other = conductor::spawn(Session::default(), Box::new(|_| true)).0;
    assert!(Handle::start(other.clone(), home.clone()).is_err());
    assert_eq!(other.view().epoch(), 0);
    projects.close(WAIT).unwrap();
    let (_, reopened) = start(&home);
    assert_eq!(reopened.status().name, "First");
    reopened.close(WAIT).unwrap();
}

#[test]
fn an_unusable_legacy_autosave_starts_a_fresh_epoch_and_preserves_the_original() {
    let home = test_dir("folder-unreadable-autosave");
    let old = home.join("autosave.kmproj");
    std::fs::write(&old, b"unfinished legacy autosave").unwrap();
    let (conductor, projects) = start(&home);
    assert!(conductor.view().epoch() > 0);
    assert!(conductor.view().opened.as_ref().unwrap().states.is_empty());
    assert_eq!(projects.status().name, "Untitled");
    assert_eq!(std::fs::read(old).unwrap(), b"unfinished legacy autosave");
    projects.close(WAIT).unwrap();
}

#[test]
fn undo_captures_the_live_source_sound_before_the_cursor_moves() {
    check_departing_sound(false);
}

#[test]
fn undo_keeps_the_captured_source_sound_behind_a_queued_parent() {
    check_departing_sound(true);
}

fn check_departing_sound(block_parent: bool) {
    use super::journal_tests::git_out;
    if !have_git() {
        return;
    }
    let home = test_dir("folder-cursor-sound");
    let (conductor, projects) = start(&home);
    let file = home.join("Pad.kmproj");
    std::fs::write(&file, encode(&full_content(1), None, false).unwrap()).unwrap();
    projects.import(&file).unwrap();
    let mut live = patch(7);
    live[0]
        .2
        .resize(crate::projects::journal::LARGE_STATE_BYTES + 1, 7);
    let source = live.clone();
    capture_with(&projects, move |_, at| {
        Ok(if at == crate::engine::supervisor::CaptureAt::CursorMove {
            source.clone()
        } else {
            patch(1)
        })
    });
    let folder = home.join("projects/Pad");
    projects.checkpoint("Source", Author::User).unwrap();
    let lock = folder.join(".git/index.lock");
    if block_parent {
        std::fs::File::create_new(&lock).unwrap();
    }
    edit(&conductor, vec![Command::SetTempo { bpm: 149.0 }]);
    if block_parent {
        wait_until("parent write is queued", WAIT, || {
            projects.status().error.is_some()
        });
        std::fs::remove_file(lock).unwrap();
    }
    conductor.undo().recv_timeout(WAIT).unwrap().unwrap();
    projects.close(WAIT).unwrap();
    let captured = git_out(
        &folder,
        &[
            "rev-list",
            "--glob=refs/kapellmeister/lines/*",
            "--grep=^Capture plugin sounds$",
            "-1",
        ],
    );
    assert!(
        !captured.is_empty(),
        "source capture remains reachable from a leaf"
    );
    let at_source = format!("{}:states/instrument-0.state", captured.trim());
    let size = git_out(&folder, &["cat-file", "-s", &at_source]);
    assert_eq!(
        std::fs::read(folder.join("states/instrument-0.state")).unwrap(),
        [1]
    );
    assert_eq!(size.trim().parse::<usize>().unwrap(), live[0].2.len());
}

#[test]
fn a_late_cursor_capture_cannot_replace_either_sound() {
    use super::journal_tests::git_out;
    use crate::engine::supervisor::{CaptureAt, CapturedStates, SettledState};
    if !have_git() {
        return;
    }
    let home = test_dir("late-cursor-sound");
    let (conductor, projects) = start(&home);
    let file = home.join("Pad.kmproj");
    std::fs::write(&file, encode(&full_content(1), None, false).unwrap()).unwrap();
    projects.import(&file).unwrap();
    let (began, sampling) = crossbeam_channel::bounded(1);
    let (release, stalled) = crossbeam_channel::bounded(0);
    let (returned, finished) = crossbeam_channel::bounded(1);
    projects.bind_capture(
        ENGINE,
        Arc::new(move |epoch, revision, at, _| {
            if at == CaptureAt::CursorMove {
                began.send(()).unwrap();
                let _ = stalled.recv_timeout(WAIT);
                let _ = returned.send(());
            }
            let (slot, plugin, _) = patch(1).pop().unwrap();
            Ok(CapturedStates {
                epoch,
                revision,
                engine_instance: ENGINE,
                sequence: if at == CaptureAt::CursorMove { 1 } else { 3 },
                states: if at == CaptureAt::CursorMove {
                    patch(99)
                } else {
                    Vec::new()
                },
                unavailable: if at == CaptureAt::CursorMove {
                    Vec::new()
                } else {
                    vec![(slot, plugin)]
                },
                _hold: None,
            })
        }),
    );
    edit(&conductor, vec![Command::SetTempo { bpm: 149.0 }]);
    let departing = conductor.view().current_step;
    let moved = conductor.undo().recv_timeout(Duration::from_secs(1));
    if moved.is_err() {
        drop(release);
        panic!("Undo waited for the plugin");
    }
    moved.unwrap().expect("Undo");
    sampling.recv_timeout(WAIT).unwrap();
    let view = conductor.view();
    let (slot, plugin, bytes) = patch(8).pop().unwrap();
    conductor.settled_sound(SettledState {
        previous: None,
        engine_instance: ENGINE,
        sequence: 2,
        epoch: view.epoch(),
        revision: view.session.project.rev,
        slot,
        plugin,
        slot_instance: 17,
        bytes: Some(bytes),
        deferred: None,
    });
    projects.checkpoint("Destination", Author::User).unwrap();
    release.send(()).unwrap();
    finished.recv_timeout(WAIT).unwrap();
    projects.close(WAIT).unwrap();
    let folder = home.join("projects/Pad");
    let at_source = format!("refs/kapellmeister/lines/{departing}:states/instrument-0.state");
    assert_eq!(git_out(&folder, &["show", &at_source]).as_bytes(), &[1]);
    assert_eq!(
        std::fs::read(folder.join("states/instrument-0.state")).unwrap(),
        [8]
    );
}

#[test]
fn a_missed_cursor_capture_keeps_only_the_last_confirmed_deferred_sound() {
    use super::journal_tests::{git_ok, git_out};
    use crate::engine::supervisor::{CaptureAt, CapturedStates, SettledState};
    if !have_git() {
        return;
    }
    for clear in [false, true] {
        let home = test_dir("confirmed-cursor-sound");
        let (conductor, projects) = start(&home);
        let file = home.join("Pad.kmproj");
        std::fs::write(&file, encode(&full_content(1), None, false).unwrap()).unwrap();
        projects.import(&file).unwrap();
        let (slot, plugin, _) = patch(1).pop().unwrap();
        let owner = plugin.clone();
        projects.bind_capture(
            ENGINE,
            Arc::new(move |epoch, revision, at, _| {
                if at == CaptureAt::CursorMove {
                    return Err("source is no longer live".into());
                }
                Ok(CapturedStates {
                    epoch,
                    revision,
                    engine_instance: ENGINE,
                    sequence: 3,
                    states: Vec::new(),
                    unavailable: vec![(slot, owner.clone())],
                    _hold: None,
                })
            }),
        );
        let view = conductor.view();
        let send = |sequence, bytes, deferred| {
            conductor.settled_sound(SettledState {
                previous: None,
                engine_instance: ENGINE,
                sequence,
                epoch: view.epoch(),
                revision: view.session.project.rev,
                slot,
                slot_instance: 17,
                plugin: plugin.clone(),
                bytes,
                deferred,
            })
        };
        let length = crate::projects::journal::LARGE_STATE_BYTES + 1;
        send(2, None, Some(Arc::from(vec![7; length])));
        if clear {
            send(3, Some(Vec::new()), None);
        }
        send(1, None, Some(Arc::from(vec![9; length + 2])));
        edit(&conductor, vec![Command::SetTempo { bpm: 149.0 }]);
        let folder = home.join("projects/Pad");
        wait_until("ordinary edit committed", WAIT, || {
            git_out(&folder, &["log", "-1", "--format=%s"]).trim() == "Edit"
        });
        let sound = folder.join("states/instrument-0.state");
        if clear {
            assert!(!sound.exists());
        } else {
            assert_eq!(std::fs::read(&sound).unwrap(), [1]);
        }
        conductor.undo().recv_timeout(WAIT).unwrap().unwrap();
        projects.close(WAIT).unwrap();
        let source = git_out(
            &folder,
            &[
                "for-each-ref",
                "--format=%(objectname)",
                "refs/kapellmeister/lines",
            ],
        );
        assert_eq!(source.lines().count(), 1);
        let parent = format!("{}:states/instrument-0.state", source.trim());
        if clear {
            assert!(!git_ok(&folder, &["cat-file", "-e", &parent]));
            assert!(!sound.exists());
        } else {
            assert_eq!(
                git_out(&folder, &["cat-file", "-s", &parent])
                    .trim()
                    .parse::<usize>()
                    .unwrap(),
                length
            );
            assert!(
                std::fs::read(&sound).unwrap() == [1],
                "Undo restores the sound preceding the grouped change"
            );
        }
    }
}

#[test]
fn large_states_wait_for_a_checkpoint_an_undo_or_close() {
    use super::journal_tests::git_out;
    use crate::engine::supervisor::{CapturedStates, SettledState};
    use crate::projects::journal::LARGE_STATE_BYTES;
    if !have_git() {
        return;
    }
    let home = test_dir("folder-native-sound");
    let (conductor, projects) = start(&home);
    let file = home.join("Pad.kmproj");
    std::fs::write(&file, encode(&full_content(1), None, false).unwrap()).unwrap();
    projects.import(&file).unwrap();
    let folder = home.join("projects/Pad");
    let sound = folder.join("states/instrument-0.state");
    let current = Arc::new(std::sync::Mutex::new((0, patch(1))));
    let read = current.clone();
    projects.bind_capture(
        ENGINE,
        Arc::new(move |epoch, revision, _, _| {
            let (sequence, states) = read.lock().unwrap().clone();
            Ok(CapturedStates {
                epoch,
                revision,
                engine_instance: ENGINE,
                sequence,
                states,
                unavailable: Vec::new(),
                _hold: None,
            })
        }),
    );
    let change = |bytes: Vec<u8>| {
        let mut current = current.lock().unwrap();
        current.0 += 1;
        current.1[0].2.clone_from(&bytes);
        let view = conductor.view();
        conductor.settled_sound(SettledState {
            previous: None,
            engine_instance: ENGINE,
            sequence: current.0,
            epoch: view.epoch(),
            revision: view.session.project.rev,
            slot: current.1[0].0,
            plugin: current.1[0].1.clone(),
            slot_instance: 17,
            deferred: (bytes.len() > LARGE_STATE_BYTES).then(|| Arc::from(bytes.as_slice())),
            bytes: (bytes.len() <= LARGE_STATE_BYTES).then_some(bytes),
        });
    };
    change(vec![2]);
    wait_until("a settled native edit on disk", WAIT, || {
        std::fs::read(&sound).is_ok_and(|s| s == [2])
    });
    let big = vec![3; LARGE_STATE_BYTES + 1];
    change(big.clone());
    edit(&conductor, vec![Command::SetTempo { bpm: 141.0 }]);
    assert_eq!(std::fs::read(&sound).unwrap(), [2]);
    conductor.undo().recv_timeout(WAIT).unwrap().unwrap();
    wait_until("the outgoing sound step is reachable", WAIT, || {
        let oid = git_out(
            &folder,
            &[
                "for-each-ref",
                "--format=%(objectname)",
                "refs/kapellmeister/lines",
            ],
        );
        !oid.trim().is_empty()
            && git_out(
                &folder,
                &[
                    "cat-file",
                    "-s",
                    &format!("{}:states/instrument-0.state", oid.trim()),
                ],
            )
            .trim()
                == big.len().to_string()
    });
    let checkpoint = vec![4; LARGE_STATE_BYTES + 2];
    change(checkpoint.clone());
    projects.checkpoint("Verse", Author::User).unwrap();
    assert_eq!(std::fs::read(&sound).unwrap(), checkpoint);
    let tagged = git_out(&folder, &["tag", "--list"]);
    assert!(!tagged.trim().is_empty());
    let last = vec![5; LARGE_STATE_BYTES + 3];
    change(last.clone());
    projects.close(WAIT).unwrap();
    assert_eq!(std::fs::read(sound).unwrap(), last);
}

#[test]
fn an_unavailable_plugin_keeps_its_sound_and_warns_after_switching() {
    use crate::engine::supervisor::CapturedStates;
    let home = test_dir("capture-fallback-warning");
    let (conductor, projects) = start(&home);
    let file = home.join("Pad.kmproj");
    std::fs::write(&file, encode(&full_content(1), None, false).unwrap()).unwrap();
    projects.import(&file).unwrap();
    let (slot, plugin, _) = patch(1).pop().unwrap();
    projects.bind_capture(
        ENGINE,
        Arc::new(move |epoch, revision, _, _| {
            Ok(CapturedStates {
                epoch,
                revision,
                engine_instance: ENGINE,
                sequence: 0,
                states: Vec::new(),
                unavailable: vec![
                    (slot, plugin.clone()),
                    (
                        SlotKey::Insert {
                            insert: crate::model::InsertId(0),
                        },
                        "clap:fx".into(),
                    ),
                    (
                        SlotKey::Insert {
                            insert: crate::model::InsertId(1),
                        },
                        "clap:fx".into(),
                    ),
                ],
                _hold: None,
            })
        }),
    );
    projects.checkpoint("Held", Author::User).unwrap();
    projects.duplicate("Fallback copy", Author::User).unwrap();
    let status = projects.status();
    assert!(status.error.is_none());
    let json = serde_json::to_value(&status).unwrap();
    let warning = json["warning"].as_str().expect("show the sound fallback");
    for detail in [
        "Pad",
        "track 0",
        "clap:test.synth",
        "clap:fx (insert 0)",
        "clap:fx (insert 1)",
        "last known sound",
    ] {
        assert!(warning.contains(detail), "{warning}");
    }
    assert_eq!(conductor.view().opened.as_ref().unwrap().states, patch(1));
    projects.close(WAIT).unwrap();
}

#[test]
fn a_later_native_edit_at_the_same_revision_keeps_its_sound_and_refuses_a_stale_tag() {
    use crate::engine::supervisor::{CaptureAt, CapturedStates, SettledState};
    let home = test_dir("folder-same-revision");
    let (conductor, projects) = start(&home);
    let file = home.join("Pad.kmproj");
    std::fs::write(&file, encode(&full_content(1), None, false).unwrap()).unwrap();
    projects.import(&file).unwrap();
    let editor = conductor.clone();
    projects.bind_capture(
        ENGINE,
        Arc::new(move |epoch, revision, at, _| {
            let (slot, plugin, bytes) = patch(9).pop().unwrap();
            if at == CaptureAt::Checkpoint {
                editor.settled_sound(SettledState {
                    previous: None,
                    engine_instance: ENGINE,
                    sequence: 2,
                    epoch,
                    revision,
                    slot,
                    plugin,
                    slot_instance: 17,
                    bytes: Some(bytes),
                    deferred: None,
                });
            }
            let (sequence, states) = if at == CaptureAt::Checkpoint {
                (1, patch(3))
            } else {
                (2, patch(9))
            };
            Ok(CapturedStates {
                epoch,
                revision,
                engine_instance: ENGINE,
                sequence,
                states,
                unavailable: Vec::new(),
                _hold: None,
            })
        }),
    );
    let revision = conductor.view().session.project.rev;
    assert!(
        projects
            .checkpoint("Stale", Author::User)
            .unwrap_err()
            .contains("changed")
    );
    assert_eq!(conductor.view().session.project.rev, revision + 1);
    assert_eq!(
        conductor.view().undo.as_deref(),
        Some("Update plugin sounds")
    );
    assert!(projects.status().checkpoints.is_empty());
    projects.close(WAIT).unwrap();
    assert_eq!(
        std::fs::read(home.join("projects/Pad/states/instrument-0.state")).unwrap(),
        [9]
    );
}

#[test]
fn an_unavailable_replacement_cannot_inherit_the_previous_instruments_sound() {
    use crate::engine::supervisor::{CapturedStates, SettledState};
    let home = test_dir("replacement-folder-sound");
    let (conductor, projects) = start(&home);
    let input = home.join("Pad.kmproj");
    std::fs::write(&input, encode(&full_content(1), None, false).unwrap()).unwrap();
    let old = projects.import(&input).unwrap();
    let epoch = conductor.view().epoch();
    let (slot, plugin, _) = patch(1).pop().unwrap();
    let missing = (slot, plugin.clone());
    projects.bind_capture(
        ENGINE,
        Arc::new(move |epoch, revision, _, _| {
            Ok(CapturedStates {
                epoch,
                revision,
                engine_instance: ENGINE,
                sequence: 1,
                states: Vec::new(),
                unavailable: vec![missing.clone()],
                _hold: None,
            })
        }),
    );
    edit(
        &conductor,
        vec![
            Command::SetInstrument {
                track: TrackId(0),
                plugin: None,
            },
            Command::SetInstrument {
                track: TrackId(0),
                plugin: Some(plugin.clone()),
            },
        ],
    );
    conductor.settled_sound(SettledState {
        previous: None,
        engine_instance: ENGINE,
        sequence: 1,
        epoch,
        revision: old,
        slot,
        plugin,
        slot_instance: 17,
        bytes: Some(vec![9]),
        deferred: None,
    });
    let export = home.join("new-sound.kmproj");
    projects.export(&export, false).unwrap();
    let content = decode(&std::fs::read(export).unwrap()).unwrap().content;
    assert!(
        content.states.is_empty(),
        "old sound in the replacement: {:?}",
        content.states
    );
    projects.close(WAIT).unwrap();
    assert!(!home.join("projects/Pad/states/instrument-0.state").exists());
}

#[test]
fn a_sound_loaded_across_a_tempo_edit_is_undoable_as_soon_as_it_is_acknowledged() {
    use super::journal_tests::WRITER_WAIT;
    use crate::engine::supervisor::SettledState;
    use crate::projects::git::{git_supported, probe};
    use crate::projects::journal::{JournalOpts, reopen_repo_with};

    let root = test_dir("loaded-sound");
    let mut modes = vec![("plain", root.join("missing-git"))];
    let git = std::path::PathBuf::from("git");
    if probe(&git, WRITER_WAIT, &|| false).is_ok_and(git_supported) {
        modes.push(("tracked", git));
    }
    for (mode, git_bin) in modes {
        let dir = root.join(mode);
        let journal = Journal::start_with(
            dir.clone(),
            JournalOpts {
                git_bin: git_bin.clone(),
                ..Default::default()
            },
        );
        let (h, _ports, _thread) = conductor::spawn(Session::default(), Box::new(|_| true));
        h.open_folder(
            0,
            super::project_file_tests::full(),
            patch(1),
            Author::User,
            "Pad",
            journal.sender(),
            None,
        )
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
        h.sound_engine(ENGINE);
        let start = h.view();
        let (slot, plugin, bytes) = patch(2).pop().unwrap();
        let load = SettledState {
            engine_instance: ENGINE,
            sequence: 1,
            epoch: start.epoch(),
            revision: start.session.project.rev,
            slot,
            slot_instance: 17,
            plugin,
            previous: None,
            bytes: Some(bytes),
            deferred: None,
        };
        edit(&h, vec![Command::SetTempo { bpm: 131.0 }]);
        let tempo = h.view().current_step;
        h.loaded_sound(load.clone(), start.cursor_revision)
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap();
        let loaded = h.view().current_step;
        assert_ne!(loaded, tempo);
        assert_eq!(h.view().history_sounds.seeds(), patch(2));
        h.undo().recv_timeout(WAIT).unwrap().unwrap();
        assert_eq!(h.view().current_step, tempo);
        assert_eq!(h.view().session.project.tempo.bpm, 131.0);
        assert_eq!(h.view().history_sounds.seeds(), patch(1));

        // Even a new observation of this same helper cannot cross a cursor move.
        let late = SettledState {
            sequence: 2,
            revision: h.view().session.project.rev,
            ..load
        };
        h.loaded_sound(late, start.cursor_revision)
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap_err();
        h.redo().recv_timeout(WAIT).unwrap().unwrap();
        assert_eq!(h.view().current_step, loaded);
        assert_eq!(h.view().history_sounds.seeds(), patch(2));
        journal.flush(WRITER_WAIT).unwrap();
        let head = journal.status().head_oid;
        assert_eq!(head.is_some(), mode == "tracked", "{mode} writer");
        journal.close(None, WRITER_WAIT);
        let reopened = reopen_repo_with(&dir, &git_bin).unwrap().unwrap();
        assert_eq!(reopened.head_oid, head);
        assert_eq!(reopened.content.project.tempo.bpm, 131.0);
        assert_eq!(reopened.content.states, patch(2));
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_delayed_settled_edit_survives_tempo_changes_and_retired_helpers_cannot_replace_it() {
    use crate::engine::supervisor::SettledState;
    let home = test_dir("folder-delayed-slot");
    let (conductor, projects) = start(&home);
    let file = home.join("Pad.kmproj");
    std::fs::write(&file, encode(&full_content(1), None, false).unwrap()).unwrap();
    projects.import(&file).unwrap();
    let view = conductor.view();
    let epoch = view.epoch();
    let old = view.session.project.rev;
    projects.bind_capture(
        ENGINE,
        Arc::new(|epoch, revision, _, _| {
            Ok(crate::engine::supervisor::CapturedStates {
                epoch,
                revision,
                engine_instance: ENGINE,
                sequence: 4,
                states: Vec::new(),
                unavailable: Vec::new(),
                _hold: None,
            })
        }),
    );
    edit(&conductor, vec![Command::SetTempo { bpm: 149.0 }]);
    let rev = conductor.view().session.project.rev;
    let publish = |sequence, revision, slot_instance, bytes| {
        let (slot, plugin, _) = patch(1).pop().unwrap();
        conductor.settled_sound(SettledState {
            previous: None,
            engine_instance: ENGINE,
            sequence,
            epoch,
            revision,
            slot,
            plugin,
            slot_instance,
            bytes: Some(bytes),
            deferred: None,
        });
    };
    let flush = |sequence| {
        conductor
            .persist_sounds(
                conductor
                    .prepare_boundary(Some(epoch))
                    .recv_timeout(WAIT)
                    .unwrap()
                    .unwrap()
                    .session
                    .project
                    .rev,
                Some((ENGINE, sequence)),
                None,
                None,
            )
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap()
    };
    let sound = home.join("projects/Pad/states/instrument-0.state");
    publish(1, old, 17, vec![4]);
    flush(1);
    assert_eq!(std::fs::read(&sound).unwrap(), [4]);
    publish(2, rev, 25, vec![9]);
    publish(3, rev, 17, vec![7]);
    flush(2);
    assert_eq!(std::fs::read(&sound).unwrap(), [9]);
    publish(4, rev, 25, Vec::new());
    flush(4);
    assert!(!sound.exists());
    projects.close(WAIT).unwrap();
}

#[test]
fn an_admitted_load_finishes_before_close_and_later_loads_leave_the_sound_untouched() {
    use super::engine_tests::{SINE, sine_rig, sine_state};
    use crate::engine::supervisor::CaptureAt;
    use crossbeam_channel::bounded;

    let Some(mut rig) = sine_rig() else { return };
    let home = test_dir("close-during-load");
    let projects = Handle::start(rig.handle.clone(), home.clone()).unwrap();
    let folder = home.join("projects").join(projects.status().name);
    let (closing, capture_queued) = bounded(1);
    let supervisor = rig.supervisor.clone();
    projects.bind_capture(
        supervisor.engine_instance(),
        Arc::new(move |epoch, revision, at, timeout| {
            let result = supervisor.capture_boundary(epoch, revision, at)?;
            if at == CaptureAt::Close {
                closing.send(()).unwrap();
            }
            result.recv_timeout(timeout).unwrap()
        }),
    );
    projects.attach_engine(&rig.supervisor);
    let track = TrackId(0);
    let slot = SlotKey::Instrument { track };
    rig.submit(vec![
        Command::AddTrack {
            name: "Part".into(),
            role: None,
        },
        Command::SetInstrument {
            track,
            plugin: Some(SINE.into()),
        },
    ]);
    crate::agent::wait_for_instrument(&rig.handle, track, SINE, WAIT).unwrap();
    rig.run(4);
    rig.supervisor
        .slot_set_state(slot, sine_state(0.375, 0.))
        .unwrap();
    projects.checkpoint("Before", Author::User).unwrap();
    let before = rig.handle.view();

    // Pause after the real helper applied the sound, until Close has queued
    // its final capture at the previous revision.
    let (applied, load) = bounded(1);
    let h = rig.handle.clone();
    rig.supervisor
        .on_sound_change(Arc::new(move |event, cursor| {
            if let Some(cursor) = cursor {
                if event.bytes == Some(sine_state(0.25, 0.)) {
                    applied.send(()).unwrap();
                    capture_queued.recv_timeout(WAIT).unwrap();
                }
                h.loaded_sound(event, cursor).recv_timeout(WAIT).unwrap()
            } else {
                h.settled_sound(event);
                Ok(())
            }
        }));
    let loader = rig.supervisor.clone();
    let worker = std::thread::spawn(move || loader.slot_set_state(slot, sine_state(0.25, 0.)));
    load.recv_timeout(WAIT).unwrap();
    projects.close(WAIT).unwrap();
    worker.join().unwrap().unwrap();

    let after = rig.handle.view();
    let expected = vec![(slot, SINE.to_owned(), sine_state(0.25, 0.))];
    assert_ne!(after.current_step, before.current_step);
    assert_eq!(after.history_sounds.seeds(), expected);
    assert_eq!(
        reopen_repo(&folder).unwrap().unwrap().content.states,
        expected
    );

    // Only the final capture can follow the load, and only from this Close.
    for (at, rev) in [
        (CaptureAt::Checkpoint, before.session.project.rev),
        (CaptureAt::Close, before.session.project.rev - 1),
    ] {
        assert!(
            rig.supervisor
                .capture_boundary(after.epoch(), rev, at)
                .unwrap()
                .recv_timeout(WAIT)
                .unwrap()
                .is_err()
        );
    }

    // After the capture guard drops, a new load still stops before SetState.
    assert_eq!(
        rig.supervisor
            .slot_set_state(slot, sine_state(0.75, 0.))
            .unwrap_err(),
        conductor::CLOSING
    );
    assert_eq!(
        rig.supervisor.slot_state(slot).unwrap(),
        sine_state(0.25, 0.)
    );
    assert_eq!(rig.handle.view().current_step, after.current_step);
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn a_close_rejects_later_edits_before_awaiting_the_final_plugin_bytes() {
    use crate::engine::supervisor::CaptureAt;
    use crossbeam_channel::bounded;
    let home = test_dir("folder-close-admission");
    let (conductor, projects) = start(&home);
    add(&conductor, "Before close");
    let (entered, waiting) = bounded(1);
    let (release, resume) = bounded(1);
    capture_with(&projects, move |_, at| {
        if at == CaptureAt::Close {
            entered.send(()).unwrap();
            resume.recv_timeout(WAIT).unwrap();
        }
        Ok(Vec::new())
    });
    let closing = std::thread::spawn(move || projects.close(WAIT));
    waiting.recv_timeout(WAIT).unwrap();
    let attempt = conductor
        .submit(tx_by(
            Author::Api,
            "Late",
            vec![Command::SetTempo { bpm: 159.0 }],
        ))
        .recv_timeout(WAIT)
        .unwrap();
    release.send(()).unwrap();
    let result = closing.join().unwrap();
    assert!(attempt.is_err(), "late edit was acknowledged");
    result.unwrap();
    let recovered = reopen_repo(&home.join("projects/Untitled"))
        .unwrap()
        .unwrap();
    assert_eq!(recovered.content.project.tracks[0].name, "Before close");
    assert_ne!(recovered.content.project.tempo.bpm, 159.0);
}

#[test]
fn a_refused_new_or_import_never_publishes_its_destination() {
    let home = test_dir("folder-unpublished-destination");
    let (_, projects) = start(&home);
    let file = home.join("Keys.kmproj");
    std::fs::write(&file, encode(&full_content(1), None, false).unwrap()).unwrap();
    capture_with(&projects, |_, _| Err("capture unavailable".into()));
    assert!(projects.new_project(Author::User).is_err());
    assert!(projects.import(&file).is_err());
    assert!(projects.duplicate("Copy", Author::User).is_err());
    assert_eq!(
        projects
            .list()
            .unwrap()
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        ["Untitled"]
    );
}

#[test]
fn a_refused_rename_keeps_the_same_project_folder_and_name() {
    let home = test_dir("folder-rename-refusal");
    let (_, projects) = start(&home);
    let pointer = home.join("current-project");
    std::fs::remove_file(&pointer).unwrap();
    std::fs::create_dir(&pointer).unwrap();
    assert!(projects.rename("Renamed").is_err());
    assert_eq!(projects.status().name, "Untitled");
    assert!(home.join("projects/Untitled").is_dir());
    assert!(!home.join("projects/Renamed").exists());
}

#[test]
fn startup_finishes_an_interrupted_rename_before_considering_legacy_files() {
    for moved in [false, true] {
        let home = test_dir("folder-rename-interrupted");
        let (conductor, projects) = start(&home);
        add(&conductor, "Keep this track");
        projects.close(WAIT).unwrap();
        let root = home.join("projects");
        std::fs::write(
            root.join("Untitled.kmproj"),
            encode(&full_content(7), None, false).unwrap(),
        )
        .unwrap();
        std::fs::write(
            home.join("pending-project-rename"),
            br#"["Untitled","Quartet"]"#,
        )
        .unwrap();
        if moved {
            std::fs::rename(root.join("Untitled"), root.join("Quartet")).unwrap();
        }
        let (loaded, projects) = start(&home);
        assert_eq!(
            loaded.view().session.project.tracks[0].name,
            "Keep this track"
        );
        let expected = if moved { "Quartet" } else { "Untitled" };
        assert_eq!(projects.status().name, expected);
        assert_eq!(
            std::fs::read_to_string(home.join("current-project")).unwrap(),
            expected
        );
        assert!(!home.join("pending-project-rename").exists());
        projects.close(WAIT).unwrap();
    }
}

#[test]
fn close_spends_its_budget_waiting_for_an_existing_operation() {
    use crossbeam_channel::bounded;
    let home = test_dir("folder-close-budget");
    let (conductor, projects) = start(&home);
    let (entered, waiting) = bounded(1);
    let (release, resume) = bounded(1);
    let once = std::sync::Once::new();
    capture_with(&projects, move |_, _| {
        once.call_once(|| {
            entered.send(()).unwrap();
            resume.recv_timeout(WAIT).unwrap();
        });
        Ok(Vec::new())
    });
    let checkpoint = projects.clone();
    let writing = std::thread::spawn(move || checkpoint.checkpoint("Before close", Author::User));
    waiting.recv_timeout(WAIT).unwrap();
    let close = projects.clone();
    let (send, received) = bounded(1);
    let closing =
        std::thread::spawn(move || send.send(close.close(Duration::from_millis(40))).unwrap());
    let refused = received.recv_timeout(Duration::from_millis(500));
    release.send(()).unwrap();
    writing.join().unwrap().unwrap();
    closing.join().unwrap();
    assert!(matches!(refused, Ok(Err(_))));
    add(&conductor, "Still editable");
    projects.close(WAIT).unwrap();
}

#[test]
fn an_unavailable_helper_preserves_the_checkpoint_sound_in_export_and_close() {
    use crate::engine::supervisor::CapturedStates;
    let home = test_dir("folder-down-helper");
    let (conductor, projects) = start(&home);
    let input = home.join("Pad.kmproj");
    std::fs::write(&input, encode(&full_content(1), None, false).unwrap()).unwrap();
    projects.import(&input).unwrap();
    let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let unavailable = down.clone();
    projects.bind_capture(
        ENGINE,
        Arc::new(move |epoch, revision, _, _| {
            let down = unavailable.load(Ordering::Acquire);
            let states = patch(if down { 1 } else { 9 });
            Ok(CapturedStates {
                epoch,
                revision,
                engine_instance: ENGINE,
                sequence: 0,
                unavailable: if down {
                    vec![(states[0].0, states[0].1.clone())]
                } else {
                    Vec::new()
                },
                states,
                _hold: None,
            })
        }),
    );
    projects.checkpoint("Live sound", Author::User).unwrap();
    down.store(true, Ordering::Release);
    projects.checkpoint("Helper offline", Author::User).unwrap();
    edit(&conductor, vec![Command::SetTempo { bpm: 149.0 }]);
    conductor.undo().recv_timeout(WAIT).unwrap().unwrap();
    let exported = home.join("Portable.kmproj");
    projects.export(&exported, false).unwrap();
    assert_eq!(
        decode(&std::fs::read(exported).unwrap())
            .unwrap()
            .content
            .states,
        patch(9)
    );
    projects.close(WAIT).unwrap();
    assert_eq!(
        reopen_repo(&home.join("projects/Pad"))
            .unwrap()
            .unwrap()
            .content
            .states,
        patch(9)
    );
}

#[test]
fn loading_another_plugin_applies_only_the_small_slot_updates() {
    use crate::projects::journal::LARGE_STATE_BYTES;
    use crate::projects::sound::SoundUpdate;
    let home = test_dir("folder-before-load-sparse");
    let (conductor, projects) = start(&home);
    let mut pad = full_content(1);
    let insert = SlotKey::Insert {
        insert: crate::model::InsertId(5),
    };
    pad.states.push((insert, "clap:fx".into(), vec![7]));
    let input = home.join("Pad.kmproj");
    std::fs::write(&input, encode(&pad, None, false).unwrap()).unwrap();
    projects.import(&input).unwrap();
    let update = |seeds| {
        conductor
            .persist_sounds(
                conductor.view().session.project.rev,
                None,
                SoundUpdate::BeforeLoad(seeds),
                None,
            )
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap();
    };
    let folder = home.join("projects/Pad/states");
    let mut big = patch(8);
    big[0].2.resize(LARGE_STATE_BYTES + 1, 8);
    update(big);
    assert_eq!(
        std::fs::read(folder.join("instrument-0.state")).unwrap(),
        [1]
    );
    assert_eq!(std::fs::read(folder.join("insert-5.state")).unwrap(), [7]);
    update(vec![(insert, "clap:fx".into(), Vec::new())]);
    assert!(!folder.join("insert-5.state").exists());
    assert_eq!(
        std::fs::read(folder.join("instrument-0.state")).unwrap(),
        [1]
    );
    update(patch(3));
    projects.close(WAIT).unwrap();
    assert_eq!(
        std::fs::read(folder.join("instrument-0.state")).unwrap(),
        [3]
    );
}

#[test]
fn undo_uses_the_first_known_fallback_after_an_unavailable_empty_capture() {
    use crate::engine::supervisor::CapturedStates;
    let home = test_dir("folder-first-known-fallback");
    let (conductor, projects) = start(&home);
    let mut pad = full_content(1);
    pad.states.clear();
    let input = home.join("Pad.kmproj");
    std::fs::write(&input, encode(&pad, None, false).unwrap()).unwrap();
    projects.import(&input).unwrap();
    let known = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let helper = known.clone();
    projects.bind_capture(
        ENGINE,
        Arc::new(move |epoch, revision, _, _| {
            let mut states = patch(47);
            if !helper.load(Ordering::Acquire) {
                states[0].2.clear();
            }
            Ok(CapturedStates {
                epoch,
                revision,
                engine_instance: ENGINE,
                sequence: 0,
                unavailable: vec![(states[0].0, states[0].1.clone())],
                states,
                _hold: None,
            })
        }),
    );
    projects
        .checkpoint("Helper unavailable", Author::User)
        .unwrap();
    known.store(true, Ordering::Release);
    projects
        .checkpoint("Fallback available", Author::User)
        .unwrap();
    edit(&conductor, vec![Command::SetTempo { bpm: 149.0 }]);
    conductor.undo().recv_timeout(WAIT).unwrap().unwrap();
    let view = conductor.view();
    let restored = view
        .restored_sounds
        .as_ref()
        .unwrap()
        .seeds_for(&view.session.project);
    let expected = patch(47).pop().unwrap();
    assert_eq!(
        restored.iter().find(|seed| seed.0 == expected.0),
        Some(&expected)
    );
    projects.close(WAIT).unwrap();
    assert_eq!(
        std::fs::read(home.join("projects/Pad/states/instrument-0.state")).unwrap(),
        [47]
    );
}

#[test]
fn a_confirmed_empty_checkpoint_stays_empty_when_the_helper_later_fails() {
    use crate::engine::supervisor::CapturedStates;
    let home = test_dir("folder-confirmed-empty");
    let (_, projects) = start(&home);
    let input = home.join("Pad.kmproj");
    std::fs::write(&input, encode(&full_content(1), None, false).unwrap()).unwrap();
    projects.import(&input).unwrap();
    let failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let down = failed.clone();
    projects.bind_capture(
        ENGINE,
        Arc::new(move |epoch, revision, _, _| {
            let fallback = if down.load(Ordering::Acquire) {
                patch(1)
            } else {
                Vec::new()
            };
            Ok(CapturedStates {
                epoch,
                revision,
                engine_instance: ENGINE,
                sequence: 0,
                unavailable: fallback.iter().map(|s| (s.0, s.1.clone())).collect(),
                states: fallback,
                _hold: None,
            })
        }),
    );
    projects.checkpoint("Empty patch", Author::User).unwrap();
    failed.store(true, Ordering::Release);
    let export = home.join("Empty.kmproj");
    projects.export(&export, false).unwrap();
    assert!(
        decode(&std::fs::read(export).unwrap())
            .unwrap()
            .content
            .states
            .is_empty()
    );
    projects.close(WAIT).unwrap();
    assert!(
        reopen_repo(&home.join("projects/Pad"))
            .unwrap()
            .unwrap()
            .content
            .states
            .is_empty()
    );
}

#[test]
fn switching_folders_retires_a_completed_rename_before_selecting_the_next_project() {
    let home = test_dir("folder-stale-rename-selection");
    let (_, projects) = start(&home);
    projects.rename("Renamed").unwrap();
    let intent = home.join("pending-project-rename");
    std::fs::write(&intent, br#"["Untitled","Renamed"]"#).unwrap();
    projects.duplicate("Selected", Author::User).unwrap();
    assert!(!intent.exists());
    projects.close(WAIT).unwrap();
    let (_, reopened) = start(&home);
    assert_eq!(reopened.status().name, "Selected");
    reopened.close(WAIT).unwrap();
}

#[test]
fn duplicate_uses_the_live_model_when_the_working_file_is_unreadable() {
    let home = test_dir("duplicate-live-model");
    let (conductor, projects) = start(&home);
    add(&conductor, "Keep this track");
    projects.checkpoint("Before copy", Author::User).unwrap();
    let root = home.join("projects");
    let file = root.join("Untitled/project.json");
    std::fs::write(&file, b"broken outside").unwrap();
    projects.duplicate("Copy", Author::User).unwrap();
    assert_eq!(
        conductor.view().session.project.tracks[0].name,
        "Keep this track"
    );
    assert!(
        projects
            .status()
            .checkpoints
            .iter()
            .any(|tag| tag == "Before copy")
    );
    assert_eq!(std::fs::read(file).unwrap(), b"broken outside");
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 2);
    projects.close(WAIT).unwrap();
}

#[test]
fn duplicate_refuses_foreign_history_and_withdraws_its_stage() {
    let home = test_dir("foreign-duplicate");
    let (_, projects) = start(&home);
    projects.checkpoint("Before copy", Author::User).unwrap();
    let root = home.join("projects");
    let marker = root.join("Untitled/.git/kapellmeister-journal");
    let ours = std::fs::read(&marker).unwrap();
    std::fs::write(&marker, b"foreign").unwrap();
    assert!(projects.duplicate("Copy", Author::User).is_err());
    assert_eq!(std::fs::read(&marker).unwrap(), b"foreign");
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 1);
    std::fs::write(marker, ours).unwrap();
    projects.close(WAIT).unwrap();
}

#[test]
fn a_newly_started_take_rolls_back_the_duplicate_and_reopens_the_source() {
    let home = test_dir("folder-guarded-duplicate");
    let (conductor, projects) = start(&home);
    let at_boundary = conductor.clone();
    capture_with(&projects, move |_, at| {
        if at == crate::engine::supervisor::CaptureAt::Switch {
            at_boundary
                .shared()
                .take_pending
                .store(true, Ordering::Release);
        }
        Ok(Vec::new())
    });
    assert!(projects.duplicate("Guarded copy", Author::User).is_err());
    assert_eq!(projects.status().name, "Untitled");
    assert!(!home.join("projects/Guarded copy").exists());
    conductor
        .shared()
        .take_pending
        .store(false, Ordering::Release);
    projects.close(WAIT).unwrap();
    let (_, restored) = start(&home);
    assert_eq!(restored.status().name, "Untitled");
    restored.close(WAIT).unwrap();
}

#[test]
fn an_unwritable_home_does_not_publish_a_refused_project_next_to_its_source() {
    use std::os::unix::fs::PermissionsExt;
    let home = test_dir("folder-unwritable-selector");
    let (_, projects) = start(&home);
    let initial = std::fs::metadata(&home).unwrap().permissions();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o555)).unwrap();
    let probe = home.join("write-probe");
    if std::fs::File::create_new(&probe).is_ok() {
        std::fs::set_permissions(&home, initial).unwrap();
        std::fs::remove_file(probe).unwrap();
        return;
    }
    let result = projects.duplicate("Attempt", Author::User);
    std::fs::set_permissions(&home, initial).unwrap();
    assert!(result.is_err());
    assert_eq!(
        std::fs::read_to_string(home.join("current-project")).unwrap(),
        "Untitled"
    );
    assert!(!home.join("projects/Attempt").exists());
    projects.close(WAIT).unwrap();
}

#[test]
fn an_overlong_checkpoint_lock_cannot_strand_a_saved_project() {
    let home = test_dir("folder-long-checkpoint");
    let (_, projects) = start(&home);
    let name = "é".repeat(42);
    assert!(projects.checkpoint(&name, Author::User).is_err());
    let dir = home.join("projects/Untitled");
    let receipt = dir.join("local/git-publication");
    assert!(!receipt.exists());
    projects.close(WAIT).unwrap();
    // An older writer could have durably recorded this impossible lock name.
    std::fs::create_dir(&receipt).unwrap();
    let encoded = "%C3%A9".repeat(42);
    std::fs::write(
        receipt.join("target"),
        format!("refs/tags/checkpoints/{encoded}"),
    )
    .unwrap();
    std::fs::write(receipt.join("payload"), b"pending").unwrap();
    let (_, reopened) = start(&home);
    reopened.checkpoint("Take", Author::User).unwrap();
    assert!(!receipt.exists());
    reopened.close(WAIT).unwrap();
}

#[test]
fn undoing_track_removal_restores_its_last_confirmed_large_sound() {
    use crate::engine::supervisor::{CaptureAt, CapturedStates, SettledState};
    use crate::projects::journal::LARGE_STATE_BYTES;

    let home = test_dir("large-sound-before-removal");
    let (conductor, projects) = start(&home);
    let file = home.join("Pad.kmproj");
    std::fs::write(&file, encode(&full_content(1), None, false).unwrap()).unwrap();
    projects.import(&file).unwrap();
    projects.checkpoint("Original sound", Author::User).unwrap();
    let original = conductor.view().current_step;
    let (slot, plugin, _) = patch(1).pop().unwrap();
    let owner = plugin.clone();
    projects.bind_capture(
        ENGINE,
        Arc::new(move |epoch, revision, at, _| {
            if at == CaptureAt::CursorMove {
                return Err("removed slot is no longer live".into());
            }
            Ok(CapturedStates {
                epoch,
                revision,
                engine_instance: ENGINE,
                sequence: 1,
                states: Vec::new(),
                unavailable: vec![(slot, owner.clone())],
                _hold: None,
            })
        }),
    );
    let view = conductor.view();
    conductor.settled_sound(SettledState {
        engine_instance: ENGINE,
        sequence: 1,
        epoch: view.epoch(),
        revision: view.session.project.rev,
        slot,
        slot_instance: 17,
        plugin,
        previous: Some(Arc::from([1_u8])),
        bytes: None,
        deferred: Some(Arc::from(vec![9; LARGE_STATE_BYTES + 1])),
    });
    edit(&conductor, vec![Command::RemoveTrack { track: TrackId(0) }]);
    assert!(conductor.view().session.project.track(TrackId(0)).is_none());
    conductor.undo().recv_timeout(WAIT).unwrap().expect("Undo");
    let undone = conductor.view();
    assert!(undone.session.project.track(TrackId(0)).is_some());
    let (_, _, bytes) = undone
        .restored_sounds
        .as_ref()
        .unwrap()
        .seeds_for(&undone.session.project)
        .into_iter()
        .find(|(key, _, _)| *key == slot)
        .expect("restored instrument sound");
    assert_eq!(
        (bytes.len(), bytes.first().copied()),
        (LARGE_STATE_BYTES + 1, Some(9)),
        "Undo of track removal must restore the sound confirmed before removal"
    );
    conductor
        .undo()
        .recv_timeout(WAIT)
        .unwrap()
        .expect("Undo sound");
    let earlier = conductor.view();
    assert_eq!(earlier.current_step, original);
    assert_eq!(earlier.checkpoints["Original sound"], original);
    assert_eq!(
        earlier
            .restored_sounds
            .as_ref()
            .unwrap()
            .seeds_for(&earlier.session.project),
        patch(1)
    );
    projects.close(WAIT).unwrap();
}

#[test]
fn the_first_observed_knob_value_survives_reopen_without_moving_its_checkpoint() {
    use super::journal_tests::git_out;
    use crate::engine::params::Parameters;
    use km_ipc::wire::ParamInfo;
    if !have_git() {
        return;
    }
    let home = test_dir("durable-knob-before");
    let (h, p) = start(&home);
    let folder = home.join("projects").join(p.status().name);
    edit(
        &h,
        vec![
            Command::AddTrack {
                name: "Lead".into(),
                role: None,
            },
            Command::SetInstrument {
                track: TrackId(0),
                plugin: Some("clap:lead".into()),
            },
        ],
    );
    let earlier = h.view().current_step;
    p.checkpoint("First take", Author::User).unwrap();
    let head = git_out(&folder, &["rev-parse", "HEAD"]);
    let bank = Arc::new(Parameters::new(
        "clap:lead".into(),
        vec![ParamInfo {
            id: 9,
            min: 0.0,
            max: 100.0,
            value: 25.0,
            automatable: true,
            ..Default::default()
        }],
    ));
    h.shared()
        .publish_controls(std::iter::once((TrackId(0), bank)));
    edit(
        &h,
        vec![Command::SetParam {
            track: TrackId(0),
            plugin: "clap:lead".into(),
            id: 9,
            value: 85.0,
        }],
    );
    let edited = h.view().current_step;
    p.close(WAIT).unwrap();
    let (h, p) = start(&home);
    assert_eq!(h.view().current_step, edited);
    let knob = |h: &Conductor| {
        h.view().session.project.tracks[0]
            .instrument
            .as_ref()
            .unwrap()
            .params
            .get(&9)
            .copied()
    };
    assert_eq!(knob(&h), Some(85.0));
    h.undo().recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(h.view().current_step, earlier);
    assert_eq!(knob(&h), Some(25.0));
    p.checkpoint("Heard", Author::User).unwrap();
    assert_eq!(git_out(&folder, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        git_out(&folder, &["rev-list", "--all", "--count"]).trim(),
        "3"
    );
    assert_eq!(git_out(&folder, &["status", "--porcelain"]), "");
    p.close(WAIT).unwrap();
    let (h, p) = start(&home);
    assert_eq!(knob(&h), Some(25.0));
    assert_eq!(h.view().checkpoints["First take"], earlier);
    p.close(WAIT).unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn the_first_observed_previous_sound_survives_cold_undo_and_a_folder_only_reopen() {
    use super::journal_tests::git_out;
    use crate::engine::supervisor::{CaptureAt, CapturedStates, SettledState};
    if !have_git() {
        return;
    }
    for size in [1, crate::projects::journal::LARGE_STATE_BYTES + 1] {
        let home = test_dir("durable-sound-before");
        let (h, p) = start(&home);
        let folder = home.join("projects").join(p.status().name);
        let (slot, plugin, _) = patch(7).pop().unwrap();
        edit(
            &h,
            vec![
                Command::AddTrack {
                    name: "Lead".into(),
                    role: None,
                },
                Command::SetInstrument {
                    track: TrackId(0),
                    plugin: Some(plugin.clone()),
                },
            ],
        );
        let earlier = h.view().current_step;
        p.checkpoint("Instrument", Author::User).unwrap();
        let first = git_out(&folder, &["rev-parse", "HEAD"]);
        let previous = vec![7u8; size];
        let expected = vec![(slot, plugin.clone(), previous.clone())];
        let owner = plugin.clone();
        p.bind_capture(
            ENGINE,
            Arc::new(move |epoch, revision, at, _| {
                if at == CaptureAt::CursorMove {
                    return Err("source is no longer live".into());
                }
                Ok(CapturedStates {
                    epoch,
                    revision,
                    engine_instance: ENGINE,
                    sequence: 1,
                    states: vec![],
                    unavailable: vec![(slot, owner.clone())],
                    _hold: None,
                })
            }),
        );
        let v = h.view();
        h.settled_sound(SettledState {
            previous: Some(Arc::from(previous)),
            engine_instance: ENGINE,
            sequence: 1,
            epoch: v.epoch(),
            revision: v.session.project.rev,
            slot,
            slot_instance: 1,
            plugin,
            bytes: Some(vec![8]),
            deferred: None,
        });
        wait_until("reported sound", WAIT, || h.view().current_step != earlier);
        wait_until("reported sound written", WAIT, || {
            git_out(&folder, &["log", "-1", "--format=%s"]).trim() == "Update plugin sounds"
        });
        let recorded = git_out(
            &folder,
            &[
                "for-each-ref",
                "--format=%(refname)",
                "refs/kapellmeister/before",
            ],
        );
        assert_eq!(
            recorded.is_empty(),
            size > crate::projects::journal::LARGE_STATE_BYTES
        );
        p.close(WAIT).unwrap();
        let (h, p) = start(&home);
        assert_eq!(h.view().history_sounds.seeds(), patch(8));
        h.undo().recv_timeout(WAIT).unwrap().unwrap();
        assert_eq!(h.view().current_step, earlier);
        assert!(
            h.view().history_sounds.seeds() == expected,
            "previous sound was not restored"
        );
        p.close(WAIT).unwrap();
        let plain = crate::projects::journal::reopen_repo_with(&folder, &home.join("missing-git"))
            .unwrap()
            .unwrap();
        assert!(
            plain.content.states == expected,
            "the folder lost the previous sound"
        );
        assert_eq!(git_out(&folder, &["rev-parse", "HEAD"]), first);
        assert_eq!(
            git_out(&folder, &["rev-list", "--all", "--count"]).trim(),
            "3"
        );
        let (h, p) = start(&home);
        assert!(
            h.view().history_sounds.seeds() == expected,
            "previous sound was not restored"
        );
        p.close(WAIT).unwrap();
        std::fs::write(folder.join("brief.md"), "Outside edit").unwrap();
        let plain = crate::projects::journal::reopen_repo_with(&folder, &home.join("missing-git"))
            .unwrap()
            .unwrap();
        assert_eq!(plain.content.project.brief, "Outside edit");
        assert!(
            plain.content.states == expected,
            "outside brief masked the folder's sound"
        );
        if size == 1 {
            // Older projects stored a whole-tree digest. Authenticate that actual format in Git.
            let file = folder.join("local/history-baseline.json");
            let mut image: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            image.as_object_mut().unwrap().remove("paths").unwrap();
            std::fs::write(&file, serde_json::to_vec(&image).unwrap()).unwrap();
            let blob = git_out(
                &folder,
                &["hash-object", "-w", "local/history-baseline.json"],
            );
            git_out(
                &folder,
                &[
                    "update-ref",
                    &format!("refs/kapellmeister/before/{}", first.trim()),
                    blob.trim(),
                ],
            );
        }
        let (h, p) = start(&home);
        assert_eq!(h.view().session.project.brief, "Outside edit");
        assert!(
            h.view().history_sounds.seeds() == expected,
            "outside brief masked the Git step's sound"
        );
        p.close(WAIT).unwrap();
        assert_eq!(
            git_out(&folder, &["log", "-1", "--format=%s"]).trim(),
            "Edited outside"
        );
        let (h, p) = start(&home);
        h.go_to(earlier).recv_timeout(WAIT).unwrap().unwrap();
        p.close(WAIT).unwrap();
        let state = folder.join("states/instrument-0.state");
        if size == 1 {
            let path = folder.join("tracks/0/track.json");
            let mut track: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            track["instrument"]["plugin"] = serde_json::json!("clap:different");
            std::fs::write(path, serde_json::to_vec(&track).unwrap()).unwrap();
            assert!(!state.exists());
        } else {
            std::fs::create_dir_all(state.parent().unwrap()).unwrap();
            std::fs::write(&state, [99]).unwrap();
        }
        let (h, p) = start(&home);
        let sounds = h.view().history_sounds.seeds();
        if size == 1 {
            assert!(
                sounds.is_empty(),
                "a replacement plugin inherited the previous plugin's sound"
            );
        } else {
            assert_eq!(
                sounds,
                patch(99),
                "an outside edit to the state file must win"
            );
        }
        p.close(WAIT).unwrap();
        std::fs::remove_dir_all(home).unwrap();
    }
}

#[test]
fn branches_checkpoints_and_redo_choices_survive_a_restart() {
    use super::journal_tests::git_out;
    if !have_git() {
        return;
    }
    let home = test_dir("durable-history-lines");
    let (h, p) = start(&home);
    let folder = home.join("projects").join(p.status().name);
    let tempo = |bpm| edit(&h, vec![Command::SetTempo { bpm }]);
    tempo(101.0);
    let fork = h.view().current_step;
    tempo(111.0);
    let b = h.view().current_step;
    p.checkpoint("Take B", Author::User).unwrap();
    let b_oid = git_out(&folder, &["rev-parse", "HEAD"]);
    assert_eq!(
        git_out(
            &folder,
            &["cat-file", "-t", "refs/tags/checkpoint/Take%20B"]
        )
        .trim(),
        "tag"
    );
    assert_eq!(
        git_out(&folder, &["rev-parse", "refs/tags/checkpoint/Take%20B^{}"]),
        b_oid
    );
    h.undo().recv_timeout(WAIT).unwrap().unwrap();
    tempo(119.0);
    let c = h.view().current_step;
    p.checkpoint("Take C", Author::User).unwrap();
    let c_oid = git_out(&folder, &["rev-parse", "HEAD"]);
    assert_eq!(
        git_out(
            &folder,
            &["rev-parse", &format!("refs/kapellmeister/lines/{b}")]
        ),
        b_oid
    );
    h.go_to(b).recv_timeout(WAIT).unwrap().unwrap();
    h.undo().recv_timeout(WAIT).unwrap().unwrap();
    p.close(WAIT).unwrap();
    assert_eq!(
        git_out(&folder, &["rev-list", "--all", "--count"]).trim(),
        "4"
    );
    assert_eq!(
        git_out(
            &folder,
            &["rev-parse", &format!("refs/kapellmeister/lines/{c}")]
        ),
        c_oid
    );
    assert_eq!(
        git_out(&folder, &["rev-parse", "HEAD"]),
        git_out(&folder, &["rev-parse", &format!("{}^", c_oid.trim())])
    );
    drop(p);
    git_out(
        &folder,
        &["update-ref", "refs/tags/checkpoints/Legacy", b_oid.trim()],
    );
    let (h, p) = start(&home);
    let v = h.view();
    assert_eq!(v.current_step, fork);
    assert_eq!(v.checkpoints["Legacy"], b);
    assert!(p.checkpoint("Legacy", Author::User).is_err());
    assert_eq!((v.checkpoints["Take B"], v.checkpoints["Take C"]), (b, c));
    assert_eq!(
        v.history_tree
            .iter()
            .find(|s| s.id == fork)
            .unwrap()
            .last_child,
        Some(b)
    );
    h.redo().recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(h.view().session.project.tempo.bpm, 111.0);
    h.go_to(c).recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(h.view().session.project.tempo.bpm, 119.0);
    p.close(WAIT).unwrap();
    assert_eq!(git_out(&folder, &["rev-parse", "HEAD"]), c_oid);
    assert_eq!(
        git_out(&folder, &["rev-list", "--all", "--count"]).trim(),
        "4"
    );
}

#[test]
fn an_unreadable_past_step_leaves_the_checked_cursor_available() {
    use super::journal_tests::git_out;
    use crate::conductor::CursorAction;
    if !have_git() {
        return;
    }
    let home = test_dir("cold-damaged-step");
    let (h, p) = start(&home);
    let folder = home.join("projects").join(p.status().name);
    let root = h.view().current_step;
    edit(&h, vec![Command::SetTempo { bpm: 101.0 }]);
    let old = h.view().current_step;
    p.checkpoint("Old", Author::User).unwrap();
    let blob = git_out(&folder, &["rev-parse", "HEAD:project.json"]);
    edit(&h, vec![Command::SetTempo { bpm: 111.0 }]);
    let cursor = h.view().current_step;
    p.close(WAIT).unwrap();
    drop((h, p));
    let blob = blob.trim();
    std::fs::remove_file(
        folder
            .join(".git/objects")
            .join(&blob[..2])
            .join(&blob[2..]),
    )
    .unwrap();

    let (h, p) = start(&home);
    let v = h.view();
    assert_eq!(v.current_step, cursor);
    assert_eq!(v.session.project.tempo.bpm, 111.0);
    assert_eq!(v.checkpoints["Old"], old);
    assert!(
        v.history_tree
            .iter()
            .all(|s| s.has_snapshot == (s.id == cursor))
    );
    let reason = h
        .move_history(CursorAction::GoTo(old))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap_err();
    assert!(reason.contains(&format!("History step {old} could not be loaded")));
    assert!(reason.contains("project.json"), "{reason}");
    assert_eq!(h.view().history_notice.as_deref(), Some(reason.as_str()));
    assert_eq!(h.view().current_step, cursor);
    assert_eq!(h.view().session.project.tempo.bpm, 111.0);
    assert!(
        h.move_history(CursorAction::GoTo(root))
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap()
            .is_some()
    );
    assert_eq!(h.view().current_step, root);
    p.close(WAIT).unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn a_before_load_observation_updates_only_the_current_step() {
    use super::journal_tests::git_out;
    use crate::projects::sound::SoundUpdate;
    if !have_git() {
        return;
    }
    let home = test_dir("passive-sound");
    let (h, p) = start(&home);
    let folder = home.join("projects").join(p.status().name);
    edit(
        &h,
        vec![
            Command::AddTrack {
                name: "Lead".into(),
                role: None,
            },
            Command::SetInstrument {
                track: TrackId(0),
                plugin: Some("clap:test.synth".into()),
            },
        ],
    );
    p.checkpoint("Before loading", Author::User).unwrap();
    let head = git_out(&folder, &["rev-parse", "HEAD"]);
    let state = |h: &Conductor| {
        let v = h.view();
        (
            v.session.project.rev,
            v.current_step,
            v.history_tree.len(),
            v.undo.clone(),
        )
    };
    let observe = |h: &Conductor, bytes: Vec<u8>| {
        let (slot, plugin, _) = patch(1).pop().unwrap();
        h.persist_sounds(
            h.view().session.project.rev,
            None,
            SoundUpdate::BeforeLoad(vec![(slot, plugin, bytes)]),
            None,
        )
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    };
    let before = state(&h);
    observe(&h, vec![7]);
    assert_eq!(state(&h), before);
    assert_eq!(h.view().history_sounds.seeds(), patch(7));
    assert_eq!(
        std::fs::read(folder.join("states/instrument-0.state")).unwrap(),
        [7]
    );
    p.close(WAIT).unwrap();
    drop((h, p));
    let (h, p) = start(&home);
    assert_eq!(h.view().checkpoints["Before loading"], before.1);
    assert_eq!(h.view().current_step, before.1);
    assert_eq!(h.view().history_sounds.seeds(), patch(7));
    let reopened = state(&h);
    observe(&h, Vec::new());
    assert_eq!(state(&h), reopened);
    assert!(!folder.join("states/instrument-0.state").exists());
    p.close(WAIT).unwrap();
    drop((h, p));
    let (h, p) = start(&home);
    assert_eq!(h.view().current_step, before.1);
    assert!(h.view().history_sounds.seeds().is_empty());
    assert_eq!(git_out(&folder, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        git_out(&folder, &["rev-list", "--all", "--count"]).trim(),
        before.2.to_string()
    );
    observe(&h, vec![4]);
    p.close(WAIT).unwrap();
    drop((h, p));
    std::fs::write(folder.join("states/instrument-0.state"), [5]).unwrap();
    let (h, p) = start(&home);
    assert_eq!(h.view().history_sounds.seeds(), patch(5));
    assert_ne!(h.view().current_step, before.1);
    assert_eq!(h.view().undo.as_deref(), Some("Edited outside"));
    p.close(WAIT).unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn retrying_a_blocked_journal_preserves_each_landed_step() {
    use super::journal_tests::git_out;
    if !have_git() {
        return;
    }
    let home = test_dir("blocked-history");
    let (h, p) = start(&home);
    let folder = home.join("projects").join(p.status().name);
    p.checkpoint("Start", Author::User).unwrap();
    let pending = folder.join("local/write-set");
    std::fs::write(&pending, b"blocked").unwrap();
    let mut steps = Vec::new();
    for bpm in [101.0, 111.0, 121.0] {
        edit(&h, vec![Command::SetTempo { bpm }]);
        steps.push((h.view().current_step, bpm));
    }
    wait_until("writer error", WAIT, || p.status().error.is_some());
    assert_eq!(h.view().session.project.tempo.bpm, 121.0);
    h.undo().recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(h.view().session.project.tempo.bpm, 111.0);
    edit(&h, vec![Command::SetTempo { bpm: 131.0 }]);
    let branch = h.view().current_step;
    // The failed checkpoint is ordered after every edit above. Repairing the
    // folder must let Close acknowledge the retry even if no more edits arrive.
    let blocked = p.checkpoint("Blocked", Author::User).unwrap_err();
    assert!(
        blocked.contains("Invalid project write-set folder"),
        "{blocked}"
    );
    std::fs::remove_file(pending).unwrap();
    p.close(WAIT).unwrap();
    drop((h, p));
    let (h, p) = start(&home);
    assert_eq!(h.view().current_step, branch);
    assert_eq!(
        git_out(&folder, &["rev-list", "--all", "--count"]).trim(),
        "5"
    );
    for (id, bpm) in steps {
        h.go_to(id).recv_timeout(WAIT).unwrap().unwrap();
        assert_eq!(h.view().session.project.tempo.bpm, bpm);
    }
    p.close(WAIT).unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn a_new_small_observation_supersedes_a_pending_large_sound_at_the_same_step() {
    use crate::engine::supervisor::SettledState;
    use crate::projects::{journal::LARGE_STATE_BYTES, sound::SoundUpdate};
    let home = test_dir("passive-after-deferred");
    let (h, p) = start(&home);
    let input = home.join("Pad.kmproj");
    std::fs::write(&input, encode(&full_content(1), None, false).unwrap()).unwrap();
    p.import(&input).unwrap();
    p.bind_capture(
        ENGINE,
        Arc::new(|epoch, revision, _, _| {
            Ok(crate::engine::supervisor::CapturedStates {
                epoch,
                revision,
                engine_instance: ENGINE,
                sequence: 3,
                states: patch(1),
                unavailable: Vec::new(),
                _hold: None,
            })
        }),
    );
    let view = h.view();
    let (slot, plugin, _) = patch(1).pop().unwrap();
    h.settled_sound(SettledState {
        engine_instance: ENGINE,
        slot_instance: 17,
        slot,
        plugin,
        sequence: 1,
        epoch: view.epoch(),
        revision: view.session.project.rev,
        previous: Some(Arc::from([1])),
        bytes: None,
        deferred: Some(Arc::from(vec![9; LARGE_STATE_BYTES + 1])),
    });
    h.persist_sounds(
        view.session.project.rev,
        Some((ENGINE, 2)),
        SoundUpdate::BeforeLoad(patch(1)),
        None,
    )
    .recv_timeout(WAIT)
    .unwrap()
    .unwrap();
    let boundary = h
        .prepare_boundary(Some(view.epoch()))
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    assert_eq!(boundary.current_step, view.current_step);
    assert_eq!(boundary.history_sounds.seeds(), patch(1));
    p.close(WAIT).unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn a_reopened_leaf_remains_the_redo_choice_after_undo_and_another_reopen() {
    if !have_git() {
        return;
    }
    let home = test_dir("redo-after-second-restart");
    let fork;
    let latest;
    {
        let (h, p) = start(&home);
        edit(&h, vec![Command::SetTempo { bpm: 101.0 }]);
        fork = h.view().current_step;
        edit(&h, vec![Command::SetTempo { bpm: 111.0 }]);
        h.undo().recv_timeout(WAIT).unwrap().unwrap();
        edit(&h, vec![Command::SetTempo { bpm: 119.0 }]);
        h.undo().recv_timeout(WAIT).unwrap().unwrap();
        assert_eq!(h.view().current_step, fork);
        edit(&h, vec![Command::SetTempo { bpm: 123.0 }]);
        latest = h.view().current_step;
        p.close(WAIT).unwrap();
    }
    {
        let (h, p) = start(&home);
        assert_eq!(h.view().current_step, latest);

        h.undo().recv_timeout(WAIT).unwrap().unwrap();
        assert_eq!(h.view().current_step, fork);
        let view = h.view();
        assert_eq!(
            view.history_tree
                .iter()
                .find(|step| step.id == fork)
                .unwrap()
                .last_child,
            Some(latest)
        );
        p.close(WAIT).unwrap();
    }
    let (h, p) = start(&home);
    assert_eq!(h.view().current_step, fork);
    h.redo().recv_timeout(WAIT).unwrap().unwrap();
    let after = (h.view().current_step, h.view().session.project.tempo.bpm);
    p.close(WAIT).unwrap();
    assert_eq!(after, (latest, 123.0));
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn a_cold_redo_restores_its_chosen_edit_when_a_capture_adds_a_sibling() {
    use crate::conductor::{CursorAction, history::Snapshot};
    use crate::projects::journal::JournalEvent;

    let (h, _ports, _) = conductor::spawn(super::project_file_tests::full(), Box::new(|_| true));
    let (journal, events) = crossbeam_channel::unbounded();
    h.attach_journal(journal);
    h.sound_engine(1);
    h.set_closing(false).recv_timeout(WAIT).unwrap();
    let root = h.view().current_step;
    edit(&h, vec![Command::SetTempo { bpm: 151.0 }]);
    let chosen = h.view();
    let snapshot = Snapshot::new(
        chosen.session.project.clone(),
        chosen.history_sounds.seeds(),
    );
    for i in 0..=crate::conductor::UNDO_DEPTH {
        edit(
            &h,
            vec![Command::SetTempo {
                bpm: 105.0 + (i % 40) as f64,
            }],
        );
    }
    let leaf = h.view().current_step;
    h.go_to(root).recv_timeout(WAIT).unwrap().unwrap();
    let source = h.view().session.project.clone();

    // Start a real departing-capture request, then return to the still-warm root
    // while the journal is handling earlier writes. Its original Redo is cold.
    let (writer, _captures) = crossbeam_channel::unbounded();
    h.cursor_writer(writer);
    h.go_to(leaf).recv_timeout(WAIT).unwrap().unwrap();
    h.go_to(root).recv_timeout(WAIT).unwrap().unwrap();
    let redo = h.move_history(CursorAction::Redo);
    let mut capture = None;
    let load = loop {
        match events.recv_timeout(WAIT).unwrap() {
            JournalEvent::Departing { extra, .. } if extra.parent == root => capture = Some(extra),
            JournalEvent::LoadStep(id, done) => {
                assert_eq!(id, chosen.current_step);
                break done;
            }
            _ => {}
        }
    };
    // The writer returns replies in its original FIFO order. Only the new
    // capture is warm; its project has the root's tempo, not the chosen edit.
    let capture = capture.unwrap();
    let different_child = capture.id;
    (capture.done)(Snapshot::new(source, patch(7)));
    load(Ok(snapshot));
    let label = chosen
        .history_tree
        .iter()
        .find(|step| step.id == chosen.current_step)
        .unwrap()
        .label
        .clone();
    assert_eq!(redo.recv_timeout(WAIT).unwrap().unwrap(), Some(label));
    let view = h.view();
    assert_eq!(view.current_step, chosen.current_step);
    assert_eq!(view.session.project.tempo.bpm, 151.0);
    assert_eq!(
        view.history_tree
            .iter()
            .find(|step| step.id == different_child)
            .unwrap()
            .parent,
        Some(root)
    );
    h.go_to(different_child)
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    assert_eq!(h.view().history_sounds.seeds(), patch(7));
}

const VOICE_WAVE: &[u8] = b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\xbb\0\0\0\x77\x01\0\x02\0\x10\0data\x04\0\0\0\0\x40\0\xc0";

#[test]
fn timeline_import_warps_a_regular_pulse_to_the_song_and_keeps_source_frames() {
    use crate::projects::media::{Destination, Prepared};
    let home = test_dir("audio-tempo");
    let (h, projects) = start(&home);
    edit(&h, vec![Command::SetTempo { bpm: 124. }]);
    let frames = 120000u32;
    let mut bytes = VOICE_WAVE[..44].to_vec();
    bytes.resize(44 + 2 * frames as usize, 0);
    bytes[4..8].copy_from_slice(&(36 + 2 * frames).to_le_bytes());
    bytes[40..44].copy_from_slice(&(2 * frames).to_le_bytes());
    for frame in [0, 30000, 60000, 90000] {
        bytes[45 + 2 * frame] = 64;
    }
    let prepared = Prepared::from_bytes(bytes, projects.sample_rate()).unwrap();
    let added = projects
        .import_audio(
            h.view().epoch(),
            Destination::Timeline {
                track: None,
                start: 960,
            },
            "Break".into(),
            prepared,
            false,
        )
        .unwrap();
    let view = h.view();
    let (track, clip) = view.session.project.clip(added.clip).unwrap();
    assert_eq!((clip.len, track.timeline[0].len), (3840, 3840));
    let a = clip.audio.as_ref().unwrap();
    assert_eq!(a.end, 120000);
    assert_eq!(a.warped().unwrap().warp.bpm, 96.);
    assert!(added.message.contains("96 BPM"));
    projects.close(WAIT).unwrap();
}

#[test]
fn timeline_import_keeps_the_final_sample_without_looping_rounding_slack() {
    use crate::projects::media::{Destination, Prepared};
    let home = test_dir("audio-end");
    let (h, projects) = start(&home);
    edit(&h, vec![Command::SetTempo { bpm: 120.0 }]);
    for (frames, expected) in [(26_u32, 2), (25, 1), (1, 1), (100, 4)] {
        let mut bytes = VOICE_WAVE.to_vec();
        bytes.resize(44 + 2 * frames as usize, 0);
        bytes[4..8].copy_from_slice(&(36 + 2 * frames).to_le_bytes());
        bytes[40..44].copy_from_slice(&(2 * frames).to_le_bytes());
        let prepared = Prepared::from_bytes(bytes, projects.sample_rate()).unwrap();
        let added = projects
            .import_audio(
                h.view().epoch(),
                Destination::Timeline {
                    track: None,
                    start: 960,
                },
                "Hit".into(),
                prepared,
                false,
            )
            .unwrap();
        let view = h.view();
        let (track, clip) = view.session.project.clip(added.clip).unwrap();
        assert_eq!((clip.len, track.timeline[0].len), (expected, expected));
        assert!(clip.audio.as_ref().unwrap().warp.is_none());
        assert!(!clip.audio.as_ref().unwrap().looped);
    }
    projects.close(WAIT).unwrap();
}

#[test]
fn an_audio_drop_is_one_edit_bound_to_the_project_and_destination() {
    use crate::projects::media::{Destination, Prepared};
    let home = test_dir("audio-drop");
    let (h, projects) = start(&home);
    let epoch = h.view().epoch();
    let prepared = Prepared::from_bytes(VOICE_WAVE.to_vec(), projects.sample_rate()).unwrap();
    let import =
        |target| projects.import_audio(epoch, target, "Track".into(), prepared.clone(), false);
    let new = || Destination::Timeline {
        track: None,
        start: 960,
    };
    let first = import(new()).unwrap();
    let view = h.view();
    let t = &view.session.project.tracks[0];
    assert!(t.is_audio());
    assert_eq!(
        (
            t.id,
            t.timeline[0].clip,
            t.timeline[0].start,
            t.timeline[0].len
        ),
        (first.track, first.clip, 960, 1)
    );
    let drop = |start| Destination::Timeline {
        track: Some(t.clone()),
        start,
    };
    assert!(import(drop(960)).is_err());
    assert_eq!(h.view().session.project.tracks[0].clips.len(), 1);
    h.undo().recv_timeout(WAIT).unwrap().unwrap();
    assert!(h.view().session.project.tracks.is_empty());
    let second = import(new()).unwrap();
    assert_eq!(second.track, first.track);
    assert!(import(drop(1920)).is_err());
    edit(
        &h,
        vec![Command::AddScene {
            name: "Bridge".into(),
        }],
    );
    let view = h.view();
    let t = &view.session.project.tracks[0];
    let cell = Destination::Cell {
        track: t.clone(),
        scene: view.session.project.scenes[0].clone(),
    };
    let added = import(cell.clone()).unwrap();
    assert!(import(cell).is_err());
    assert!(
        h.view()
            .session
            .project
            .clip(added.clip)
            .unwrap()
            .1
            .audio
            .as_ref()
            .unwrap()
            .looped
    );
    assert_eq!(h.view().session.project.scenes[0].clips[&t.id], added.clip);
    projects.new_project(Author::User).unwrap();
    assert!(import(new()).is_err());
    assert!(
        !home
            .join("projects")
            .join(projects.status().name)
            .join("media")
            .exists()
    );
    projects.close(WAIT).unwrap();
}

#[test]
fn locating_audio_distinguishes_recovery_from_an_undoable_replacement() {
    use crate::projects::media::{Destination, Prepared, digest};
    let home = test_dir("audio-locate");
    let (h, projects) = start(&home);
    let source = Prepared::from_bytes(VOICE_WAVE.to_vec(), projects.sample_rate()).unwrap();
    let added = projects
        .import_audio(
            h.view().epoch(),
            Destination::Timeline {
                track: None,
                start: 0,
            },
            "Voice".into(),
            source.clone(),
            false,
        )
        .unwrap();
    let file = home
        .join("projects")
        .join(projects.status().name)
        .join("media")
        .join(format!("{}.wav", digest(VOICE_WAVE)));
    projects.close(WAIT).unwrap();
    std::fs::remove_file(&file).unwrap();
    let (h, projects) = start(&home);
    let epoch = h.view().epoch();
    let clip = || h.view().session.project.tracks[0].clips[0].clone();
    assert!(clip().audio.as_ref().unwrap().media.pcm().is_none());
    let locate = |source, replace| {
        projects.import_audio(
            epoch,
            Destination::Locate(clip()),
            "Voice".into(),
            source,
            replace,
        )
    };
    let mut other = VOICE_WAVE.to_vec();
    *other.last_mut().unwrap() = 0x40;
    let other = Prepared::from_bytes(other, projects.sample_rate()).unwrap();
    let rev = h.view().session.project.rev;
    assert!(locate(other.clone(), false).is_err());
    assert!(!file.exists());
    assert_eq!(h.view().session.project.rev, rev);
    locate(other, true).unwrap();
    assert_eq!(
        clip().audio.as_ref().unwrap().media.pcm().unwrap().samples,
        [[0.5; 2]; 2]
    );
    h.undo().recv_timeout(WAIT).unwrap().unwrap();
    assert!(clip().audio.as_ref().unwrap().media.pcm().is_none());
    edit(&h, vec![Command::DuplicateClip { clip: added.clip }]);
    let step = h.view().current_step;
    locate(source, false).unwrap();
    assert_eq!(h.view().current_step, step);
    assert_eq!(std::fs::read(&file).unwrap(), VOICE_WAVE);
    assert!(
        h.view().session.project.tracks[0].clips.iter().all(|c| c
            .audio
            .as_ref()
            .unwrap()
            .media
            .pcm()
            .is_some())
    );
    h.undo().recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(
        clip().audio.as_ref().unwrap().media.pcm().unwrap().samples,
        [[0.5; 2], [-0.5; 2]]
    );
    projects.close(WAIT).unwrap();
}

#[test]
fn original_media_stays_out_of_git_and_follows_history_copies_and_exports() {
    use super::journal_tests::{git_ok, git_out};
    use crate::model::{AudioClip, ClipId, audio::MediaRef};
    use crate::projects::media;
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde_json::{Value, json};
    use std::fs;

    if !have_git() {
        return;
    }
    let home = test_dir("audio-project");
    let (conductor, projects) = start(&home);
    let wave = VOICE_WAVE;
    let digest = media::digest(wave);
    let file = format!("{digest}.wav");
    let path = format!("media/{file}");
    let source = MediaRef {
        sha256: digest,
        ext: "wav".into(),
        frames: 2,
        sample_rate: 48000,
        channels: 1,
        pcm: None,
    };
    let content = super::project_folder_tests::with_audio(AudioClip::new(source.clone()));
    let archive = home.join("Vocal.kmproj");
    let mut doc = json!({
        "format": 2, "project": content.project,
        "media": {&file: STANDARD.encode(wave)},
    });
    let bad = home.join("Broken.kmproj");
    for invalid in [
        json!({}),
        json!({&file: "AAAA"}),
        json!({"../x": "AAAA", &file: STANDARD.encode(wave)}),
    ] {
        let mut copy = doc.clone();
        copy["media"] = invalid;
        fs::write(&bad, copy.to_string()).unwrap();
        assert!(projects.import(&bad).is_err());
        assert!(!home.join("projects/Broken").exists());
    }
    fs::write(&archive, doc.to_string()).unwrap();
    projects.import(&archive).unwrap();
    let original = home.join("projects/Vocal");
    assert_eq!(fs::read(original.join(&path)).unwrap(), wave);
    // A project may no longer have space for a second copy, even temporarily.
    use rustix::fs::inotify::{self, CreateFlags, Reader, WatchFlags};
    let watch = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).unwrap();
    inotify::add_watch(&watch, original.join("media"), WatchFlags::CREATE).unwrap();
    media::store(&original, &source, wave).unwrap();
    let mut buf = [std::mem::MaybeUninit::uninit(); 512];
    let mut events = Reader::new(watch, &mut buf);
    assert!(matches!(events.next(), Err(rustix::io::Errno::AGAIN)));
    let oid = git_out(&original, &["hash-object", &path]);
    edit(&conductor, vec![Command::DuplicateClip { clip: ClipId(1) }]);
    edit(&conductor, vec![Command::RemoveClip { clip: ClipId(1) }]);
    conductor.undo().recv_timeout(WAIT).unwrap().unwrap();
    projects.checkpoint("Verse", Author::User).unwrap();
    assert!(git_ok(&original, &["check-ignore", &path]));
    assert!(!git_ok(&original, &["cat-file", "-e", oid.trim()]));
    assert_eq!(conductor.view().session.project.tracks[0].clips.len(), 2);

    projects.duplicate("Copy", Author::User).unwrap();
    let copy = home.join("projects/Copy");
    fs::remove_file(original.join(&path)).unwrap();
    assert_eq!(fs::read(copy.join(&path)).unwrap(), wave);
    projects.rename("New name").unwrap();
    projects.export(&archive, true).unwrap();
    doc = serde_json::from_slice::<Value>(&fs::read(&archive).unwrap()).unwrap();
    assert_eq!(doc["format"], 2);
    assert_eq!(doc["media"], json!({&file: STANDARD.encode(wave)}));
    let renamed = home.join("projects/New name");
    fs::write(renamed.join(&path), b"changed outside the app").unwrap();
    assert!(media::store(&renamed, &source, wave).is_err());
    assert!(projects.export(&archive, true).is_err());
    assert_eq!(
        fs::read(renamed.join(&path)).unwrap(),
        b"changed outside the app"
    );
    projects.import(&archive).unwrap();
    let reopened = home.join("projects").join(projects.status().name);
    assert_eq!(fs::read(reopened.join(&path)).unwrap(), wave);
    let clips = &conductor.view().session.project.tracks[0].clips;
    let pcm = |i: usize| clips[i].audio.as_ref().unwrap().media.pcm().unwrap();
    assert!(Arc::ptr_eq(pcm(0), pcm(1)));
    assert_eq!(pcm(0).samples, [[0.5; 2], [-0.5; 2]]);
    edit(
        &conductor,
        vec![
            Command::RemoveClip { clip: ClipId(1) },
            Command::RemoveClip { clip: ClipId(2) },
        ],
    );
    projects.close(WAIT).unwrap();

    let (conductor, projects) = start(&home);
    assert!(conductor.view().session.project.tracks[0].clips.is_empty());
    conductor.undo().recv_timeout(WAIT).unwrap().unwrap();
    let clips = &conductor.view().session.project.tracks[0].clips;
    assert_eq!(clips.len(), 2);
    let restored = &clips[0].audio.as_ref().unwrap().media;
    assert_eq!(restored.pcm().unwrap().samples, [[0.5; 2], [-0.5; 2]]);
    projects.close(WAIT).unwrap();

    fs::remove_file(reopened.join(&path)).unwrap();
    let (conductor, projects) = start(&home);
    let view = conductor.view();
    let missing = &view.session.project.tracks[0].clips[0]
        .audio
        .as_ref()
        .unwrap()
        .media;
    assert_eq!(missing, &source);
    assert!(missing.pcm().is_none());
    let saved = fs::read(&archive).unwrap();
    assert!(projects.export(&archive, true).is_err());
    assert_eq!(fs::read(&archive).unwrap(), saved);
    projects.close(WAIT).unwrap();
}

#[test]
fn recorded_sources_reach_disk_before_their_reference_and_reopen_bit_exactly() {
    use crate::model::{AudioClip, audio::MediaRef};
    let home = test_dir("recorded-source");
    let (h, projects) = start(&home);
    let rate = projects.sample_rate();
    let frames = vec![[1.25, -0.5], [-0.0, 0.0], [0.123456, -0.75]];
    let source = MediaRef::recorded(rate, frames.clone()).unwrap();
    let file = home
        .join("projects")
        .join(projects.status().name)
        .join("media")
        .join(format!("{}.wav", source.sha256));
    assert!(!file.exists());
    edit(
        &h,
        vec![
            Command::AddAudioTrack {
                name: "Voice".into(),
                role: None,
            },
            Command::AddAudioClip {
                track: TrackId(0),
                name: "Pass".into(),
                len: 1,
                audio: Arc::new(AudioClip::new(source.clone())),
            },
        ],
    );
    projects.close(WAIT).unwrap();
    assert_eq!(
        crate::projects::media::digest(&std::fs::read(&file).unwrap()),
        source.sha256
    );
    let (h, projects) = start(&home);
    let current = h.view();
    let loaded = &current.session.project.tracks[0].clips[0]
        .audio
        .as_ref()
        .unwrap()
        .media;
    assert_eq!(*loaded, source);
    let reopened = &loaded.pcm().unwrap().samples;
    assert_eq!(
        reopened
            .iter()
            .map(|frame| frame.map(f32::to_bits))
            .collect::<Vec<_>>(),
        frames
            .iter()
            .map(|frame| frame.map(f32::to_bits))
            .collect::<Vec<_>>()
    );
    projects.close(WAIT).unwrap();
    for invalid in [vec![], vec![[f32::NAN, 0.]]] {
        assert!(MediaRef::recorded(rate, invalid).is_err());
    }
}

#[test]
fn freeze_accepts_its_own_checkpoint_but_refuses_a_later_native_sound() {
    use super::engine_tests::{SINE, fixtures, sine_entry, sine_state};
    use crate::engine::{bounce::Studio, registry::Registry, supervisor::CaptureAt};
    use std::sync::atomic::AtomicBool;

    let Some((helper, plugin)) = fixtures() else {
        return;
    };
    let (h, projects) = start(&test_dir("freeze-capture"));
    projects.attach_renderer(Studio {
        helper,
        registry: Registry::with(vec![sine_entry(plugin)]),
        exports: Default::default(),
        live: None,
    });
    let track = TrackId(0);
    add(&h, "Keys");
    edit(
        &h,
        vec![
            Command::SetInstrument {
                track,
                plugin: Some(SINE.into()),
            },
            Command::AddClip {
                track,
                name: None,
                bars: Some(1),
                notes: None,
                launch: None,
            },
        ],
    );
    // The editor moves after the first checkpoint, before the next change notification.
    let moved = AtomicBool::new(false);
    capture_with(&projects, move |_, at| {
        if at == CaptureAt::CursorMove {
            moved.store(true, Ordering::Relaxed);
        }
        let octave = if moved.load(Ordering::Relaxed) {
            1.
        } else {
            0.
        };
        Ok(vec![(
            SlotKey::Instrument { track },
            SINE.into(),
            sine_state(0.5, octave),
        )])
    });
    let current = || h.view().session.project.tracks[0].clone();
    let freeze = || projects.render_track(&current(), false, Author::User);
    let why = freeze().unwrap_err();
    assert!(why.contains("changed while rendering"), "{why}");
    assert!(current().frozen.is_none());
    freeze().unwrap();
    assert!(current().frozen.is_some());
    projects.close(WAIT).unwrap();
}

#[test]
fn a_portable_frozen_comp_keeps_the_print_mix_and_original_passes() {
    use crate::model::{AudioClip, ClipId, Frozen, TakeId, audio::MediaRef};
    let home = test_dir("portable-frozen-comp");
    let (h, projects) = start(&home);
    let pass = |level| MediaRef::recorded(projects.sample_rate(), vec![[level; 2]; 100]).unwrap();
    let track = TrackId(0);
    let clip = ClipId(1);
    edit(
        &h,
        vec![
            Command::AddAudioTrack {
                name: "Voice".into(),
                role: None,
            },
            Command::RecordAudioTakes {
                track,
                name: "Line".into(),
                len: 4,
                timing: None,
                takes: vec![pass(0.25), pass(0.75)],
            },
            Command::PickTake {
                clip,
                take: TakeId(1),
                from: 0,
                to: 2,
            },
        ],
    );
    edit(
        &h,
        vec![Command::CommitRender {
            track,
            render: Arc::new(Frozen {
                allocation: Arc::default(),
                clips: [(clip, Arc::new(AudioClip::new(pass(0.5))))].into(),
                timeline: None,
            }),
            replace: false,
        }],
    );
    let archive = home.join("Comp.kmproj");
    projects.export(&archive, false).unwrap();
    let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(&archive).unwrap()).unwrap();
    assert_eq!(doc["media"].as_object().unwrap().len(), 4);
    projects.import(&archive).unwrap();
    let loaded = h.view();
    let t = &loaded.session.project.tracks[0];
    let print = t.playback_audio(&t.clips[0]).unwrap();
    assert_eq!(print.media.pcm().unwrap().samples, [[0.5; 2]; 100]);
    edit(&h, vec![Command::UnfreezeTrack { track }]);
    let editable = h.view();
    let mut sources = editable.session.project.tracks[0].clips[0]
        .recordings()
        .map(|m| &m.pcm().unwrap().samples);
    let assembled = sources.next().unwrap();
    assert_eq!(assembled[..50], [[0.25; 2]; 50]);
    assert_eq!(assembled[50..], [[0.75; 2]; 50]);
    assert_eq!(sources.next().unwrap().as_slice(), [[0.25; 2]; 100]);
    assert_eq!(sources.next().unwrap().as_slice(), [[0.75; 2]; 100]);
    projects.close(WAIT).unwrap();
}

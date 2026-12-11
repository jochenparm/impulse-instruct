// ─── tests/projects_tests.rs ────────────────────────────────────────────────
// Saving, opening and autosaving projects (src/projects/mod.rs) against a
// real conductor and a folder of the test's own.  No engine: plugin states
// come from a stand-in.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use crate::command::{Author, Command, Session};
use crate::conductor::{Handle as Conductor, spawn};
use crate::projects::{Handle, TAKE_PENDING, UNSAVED};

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

/// An engine whose plugins never change their state on their own.
fn unchanged() -> crate::projects::Changes {
    std::sync::Arc::new(|| 0)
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
    let side = dir.join("discarded.next.kmproj");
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
    projects.engine(
        Arc::new(move |_, _| {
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
        }),
        unchanged(),
    );

    let error = replace(&projects).expect_err("the project changed during capture");
    let view = conductor.view();
    assert_eq!(view.epoch(), epoch);
    assert_eq!(&view.session, changed.get().expect("capture ran"));
    assert_eq!(projects.status().name.as_deref(), Some("A"));
    assert_eq!(std::fs::read(discarded).unwrap(), b"previous discard");
    assert!(!side.exists(), "a refused open leaves no copy behind");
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

fn set_tempo(conductor: &Conductor, bpm: f64) {
    let tx = crate::command::Transaction {
        author: Author::User,
        label: "tempo".into(),
        at: crate::command::At::Now,
        cmds: vec![Command::SetTempo { bpm }],
    };
    conductor.submit(tx).recv_timeout(WAIT).unwrap().unwrap();
}

#[test]
fn an_import_counts_as_unsaved_and_a_new_project_does_not() {
    let conductor = conductor();
    let data = home("import");
    let projects = Handle::start(conductor.clone(), data.clone());
    assert!(!projects.status().dirty);
    let empty = data.join("empty.kmproj");
    projects.export(&empty, false).unwrap();
    projects.import(&empty, false).unwrap();
    assert!(projects.status().dirty, "an import is saved nowhere yet");
    let refused = projects.new_project(false, Author::User).unwrap_err();
    assert_eq!(refused, UNSAVED);
    projects.new_project(true, Author::User).unwrap();
    assert!(!projects.status().dirty);
}

#[test]
fn a_save_does_not_write_over_what_another_instance_saved() {
    let data = home("two-writers");
    let (first, second) = (conductor(), conductor());
    let a = Handle::start(first.clone(), data.clone());
    let b = Handle::start(second.clone(), data.clone());
    add_track(&first, "Bass");
    a.save_as("Shared", false).unwrap();
    b.open("Shared", false, Author::User).unwrap();
    add_track(&second, "Drums");
    b.save().unwrap();

    set_tempo(&first, 135.0);
    let refused = a.save().unwrap_err();
    assert!(refused.contains("saved elsewhere"), "{refused}");
    let bytes = std::fs::read(data.join("projects/Shared.kmproj")).unwrap();
    let kept = crate::projects::file::decode(&bytes)
        .unwrap()
        .content
        .project;
    assert_eq!(kept.tracks.len(), 2, "the other instance's track stays");
    a.save_as("Shared", true).unwrap();
}

/// Start an instance on `data` as after a restart: the autosave reopens.
/// The instance before lets go of the autosave once its autosave thread
/// next looks, so this waits for that.
fn restart(data: &std::path::Path) -> (Conductor, Handle) {
    let until = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let conductor = conductor();
        let projects = Handle::start(conductor.clone(), data.to_path_buf());
        if projects.autosaves() {
            return (conductor, projects);
        }
        assert!(
            std::time::Instant::now() < until,
            "the autosave stayed taken"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn replacing_a_project_checkpoints_the_selected_content_before_returning() {
    use crate::projects::file::{Content, decode, encode};

    let data = home("replace-checkpoint");
    let (_, projects) = restart(&data);
    let session = super::project_file_tests::full();
    let track = crate::engine::supervisor::SlotKey::Instrument {
        track: crate::model::TrackId(0),
    };
    let patch = (track, "clap:test.synth".into(), vec![0, 7, 255]);
    let song = Content::of(&session.project, &session.perf, vec![patch]);
    let outside = data.join("outside.kmproj");
    std::fs::write(&outside, encode(&song, None, false).unwrap()).unwrap();
    let recovery = || decode(&std::fs::read(data.join("autosave.kmproj")).unwrap()).unwrap();

    projects.import(&outside, false).unwrap();
    let imported = recovery();
    assert!(imported.name.is_none() && imported.unsaved);
    assert_eq!(imported.content, song);
    projects.save_as("First", false).unwrap();

    projects.new_project(false, Author::User).unwrap();
    let empty = recovery();
    assert!(empty.name.is_none() && !empty.unsaved);
    assert_eq!(empty.content, Content::default());

    projects.open("First", false, Author::User).unwrap();
    let opened = recovery();
    assert_eq!(opened.name.as_deref(), Some("First"));
    assert!(!opened.unsaved);
    assert_eq!(opened.content, song);
}

#[test]
fn a_delayed_preload_checkpoint_cannot_replace_the_opened_song() {
    let data = home("retired-checkpoint");
    let (conductor, projects) = restart(&data);
    add_track(&conductor, "Old keys");
    projects.save_as("First", false).unwrap();
    let previous = conductor.view();
    projects.new_project(false, Author::User).unwrap();
    let path = data.join("autosave.kmproj");
    let selected = std::fs::read(&path).unwrap();

    projects.checkpoint(&previous.session, Vec::new());
    assert_eq!(std::fs::read(path).unwrap(), selected);
}

#[test]
fn a_preload_checkpoint_keeps_an_edit_made_during_save_as() {
    let data = home("save-preload");
    let (conductor, projects) = restart(&data);
    projects.save_as("First", false).unwrap();
    let (capture, captured) = crossbeam_channel::bounded(1);
    let (resume, resumed) = crossbeam_channel::bounded(1);
    projects.engine(
        std::sync::Arc::new(move |_, _| {
            capture.send(()).unwrap();
            resumed.recv_timeout(WAIT).unwrap();
            Ok(Vec::new())
        }),
        unchanged(),
    );

    let recovery = || {
        crate::projects::file::decode(&std::fs::read(data.join("autosave.kmproj")).unwrap())
            .unwrap()
    };
    std::thread::scope(|scope| {
        let save = scope.spawn(|| projects.save_as("Second", false));
        captured.recv_timeout(WAIT).unwrap();
        add_track(&conductor, "Incoming keys");
        projects.checkpoint(&conductor.view().session, Vec::new());
        let during = recovery();
        resume.send(()).unwrap();
        save.join().unwrap().unwrap();
        assert_eq!(during.name.as_deref(), Some("First"));
        assert_eq!(during.content.project.tracks[0].name, "Incoming keys");
    });
    let after = recovery();
    assert_eq!(after.name.as_deref(), Some("Second"));
    assert!(after.unsaved);
    assert_eq!(after.content.project.tracks[0].name, "Incoming keys");
    let named = std::fs::read(data.join("projects/Second.kmproj")).unwrap();
    assert!(
        crate::projects::file::decode(&named)
            .unwrap()
            .content
            .project
            .tracks
            .is_empty()
    );
}

#[test]
fn a_newer_plugin_checkpoint_at_the_same_revision_survives_save_as() {
    use crate::engine::supervisor::SlotKey;
    use crate::model::TrackId;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU8};

    let data = home("save-preload-patch");
    let session = super::project_file_tests::full();
    let conductor = spawn(session, Box::new(|_| true)).0;
    let projects = Handle::start(conductor.clone(), data.clone());
    projects.save_as("First", false).unwrap();
    let patch = |v| {
        vec![(
            SlotKey::Instrument { track: TrackId(0) },
            "clap:test.synth".into(),
            vec![v],
        )]
    };
    let (capture, captured) = crossbeam_channel::bounded(1);
    let (resume, resumed) = crossbeam_channel::bounded(1);
    let first = AtomicBool::new(true);
    let value = Arc::new(AtomicU8::new(1));
    let live = value.clone();
    projects.engine(
        Arc::new(move |_, _| {
            let captured = patch(live.load(Ordering::Relaxed));
            if first.swap(false, Ordering::Relaxed) {
                capture.send(()).unwrap();
                resumed.recv_timeout(WAIT).unwrap();
            }
            Ok(captured)
        }),
        unchanged(),
    );

    std::thread::scope(|scope| {
        let save = scope.spawn(|| projects.save_as("Second", false));
        captured.recv_timeout(WAIT).unwrap();
        value.store(2, Ordering::Relaxed);
        projects.checkpoint(&conductor.view().session, patch(2));
        resume.send(()).unwrap();
        save.join().unwrap().unwrap();
    });
    let bytes = std::fs::read(data.join("autosave.kmproj")).unwrap();
    let recovered = crate::projects::file::decode(&bytes).unwrap();
    assert_eq!(recovered.name.as_deref(), Some("Second"));
    assert_eq!(recovered.content.states, patch(2));
}

#[test]
fn an_open_reports_when_only_the_recovery_write_failed() {
    let data = home("open-recovery-error");
    let (conductor, projects) = restart(&data);
    projects.save_as("First", false).unwrap();
    add_track(&conductor, "Second");
    projects.save_as("Second", false).unwrap();
    let path = data.join("autosave.kmproj");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();

    let error = projects.open("First", false, Author::User).unwrap_err();
    assert!(error.contains("took effect"), "{error}");
    assert_eq!(projects.status().name.as_deref(), Some("First"));
    assert!(conductor.view().session.project.tracks.is_empty());
    std::fs::remove_dir(&path).unwrap();
    projects.autosave().unwrap();
    let saved = crate::projects::file::decode(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(saved.name.as_deref(), Some("First"));
}

#[test]
fn a_restart_keeps_unsaved_changes_unsaved() {
    let data = home("restart-unsaved");
    {
        let (conductor, projects) = restart(&data);
        add_track(&conductor, "Bass");
        projects.save_as("Song", false).unwrap();
        set_tempo(&conductor, 140.0);
        projects.autosave().unwrap();
    }
    let (conductor, projects) = restart(&data);
    assert_eq!(conductor.view().session.project.tempo.bpm, 140.0);
    let status = projects.status();
    assert_eq!((status.name.as_deref(), status.dirty), (Some("Song"), true));
    let refused = projects.new_project(false, Author::User).unwrap_err();
    assert_eq!(refused, UNSAVED);
}

/// While the instance on `data` runs, another one saves "Song" with a
/// second track (it does not have the autosave, which the first holds).
fn saved_elsewhere(data: &std::path::Path) {
    let other = conductor();
    let second = Handle::start(other.clone(), data.to_path_buf());
    assert!(!second.autosaves());
    second.open("Song", true, Author::User).unwrap();
    add_track(&other, "Drums");
    second.save().unwrap();
}

#[test]
fn a_restart_takes_up_what_another_instance_saved_since() {
    let data = home("restart-moved");
    {
        let (conductor, projects) = restart(&data);
        add_track(&conductor, "Bass");
        projects.save_as("Song", false).unwrap();
        saved_elsewhere(&data);
    }
    let (conductor, projects) = restart(&data);
    assert_eq!(conductor.view().session.project.tracks.len(), 2);
    assert!(!projects.status().dirty);
    projects.save().unwrap();
}

#[test]
fn a_clean_restart_keeps_the_newest_plugin_patch() {
    use crate::engine::supervisor::SlotKey;
    use crate::model::TrackId;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU8;

    let slot = SlotKey::Instrument { track: TrackId(0) };
    let patch = move |byte| vec![(slot, "clap:test.synth".into(), vec![byte])];

    for saved_elsewhere in [false, true] {
        let data = home("restart-patch");
        {
            let session = super::project_file_tests::full();
            let first = Handle::start(spawn(session, Box::new(|_| true)).0, data.clone());
            let byte = Arc::new(AtomicU8::new(1));
            let live = byte.clone();
            first.engine(
                Arc::new(move |_, _| Ok(patch(live.load(Ordering::Relaxed)))),
                unchanged(),
            );
            first.save_as("Song", false).unwrap();
            if saved_elsewhere {
                let second = Handle::start(conductor(), data.clone());
                assert!(!second.autosaves());
                second.open("Song", false, Author::User).unwrap();
                second.engine(Arc::new(move |_, _| Ok(patch(2))), unchanged());
                second.save().unwrap();
            } else {
                byte.store(2, Ordering::Relaxed);
                first.autosave().unwrap();
            }
        }
        let (conductor, projects) = restart(&data);
        assert_eq!(conductor.view().opened.as_ref().unwrap().states, patch(2));
        projects.save().unwrap();
        let bytes = std::fs::read(data.join("projects/Song.kmproj")).unwrap();
        assert_eq!(
            crate::projects::file::decode(&bytes)
                .unwrap()
                .content
                .states,
            patch(2)
        );
    }
}

#[test]
fn unsaved_changes_from_before_a_restart_do_not_write_over_a_newer_save() {
    let data = home("restart-conflict");
    {
        let (conductor, projects) = restart(&data);
        add_track(&conductor, "Bass");
        projects.save_as("Song", false).unwrap();
        set_tempo(&conductor, 140.0);
        projects.autosave().unwrap();
        saved_elsewhere(&data);
    }
    let (conductor, projects) = restart(&data);
    assert_eq!(conductor.view().session.project.tempo.bpm, 140.0);
    assert!(projects.status().dirty);
    let refused = projects.save().unwrap_err();
    assert!(refused.contains("saved elsewhere"), "{refused}");
}

#[test]
fn a_checkpoint_keeps_the_session_for_the_next_start() {
    let data = home("checkpoint");
    {
        let (conductor, projects) = restart(&data);
        add_track(&conductor, "Bass");
        let view = conductor.view();
        projects.checkpoint(&view.session, Vec::new());
    }
    let (conductor, _) = restart(&data);
    assert_eq!(conductor.view().session.project.tracks[0].name, "Bass");
}

/// An engine whose instrument on track 0 has the patch `byte` and changed
/// its state `changes` times; it does not answer a save (`strict`).
fn engine_on(
    projects: &Handle,
) -> (
    std::sync::Arc<std::sync::atomic::AtomicU64>,
    Vec<crate::engine::supervisor::Seed>,
) {
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;
    let slot = crate::engine::supervisor::SlotKey::Instrument {
        track: crate::model::TrackId(0),
    };
    let patch = vec![(slot, "clap:test.synth".to_string(), vec![7])];
    let last = patch.clone();
    let changes = Arc::new(AtomicU64::new(0));
    let count = changes.clone();
    projects.engine(
        Arc::new(move |_, strict| match strict {
            true => Err("the synth did not answer".into()),
            false => Ok(last.clone()),
        }),
        Arc::new(move || count.load(Ordering::Relaxed)),
    );
    (changes, patch)
}

fn recovered(data: &std::path::Path, file: &str) -> crate::projects::file::Read {
    crate::projects::file::decode(&std::fs::read(data.join(file)).unwrap()).unwrap()
}

#[test]
fn a_plugin_change_alone_is_unsaved_work_also_after_a_restart() {
    let data = home("plugin-change");
    {
        let (conductor, projects) = restart(&data);
        add_track(&conductor, "Bass");
        projects.save_as("Song", false).unwrap();
        let (changes, patch) = engine_on(&projects);
        assert!(!projects.status().dirty);
        changes.fetch_add(1, Ordering::Relaxed);
        assert!(projects.status().dirty, "a patch picked in the plugin");
        let refused = projects.new_project(false, Author::User).unwrap_err();
        assert_eq!(refused, UNSAVED);
        // The autosave takes the last known patch when the plugin is silent.
        assert!(projects.save().is_err());
        projects.autosave().unwrap();
        let autosave = recovered(&data, "autosave.kmproj");
        assert!(autosave.unsaved);
        assert_eq!(autosave.content.states, patch);
    }
    let (_, projects) = restart(&data);
    let status = projects.status();
    assert_eq!((status.name.as_deref(), status.dirty), (Some("Song"), true));
    let refused = projects.new_project(false, Author::User).unwrap_err();
    assert_eq!(refused, UNSAVED);
}

#[test]
fn a_discarded_project_is_kept_before_the_open_takes_effect() {
    let data = home("discard-first");
    let (conductor, projects) = restart(&data);
    projects.save_as("Empty", false).unwrap();
    let (_, patch) = engine_on(&projects);
    add_track(&conductor, "Bass");
    std::fs::create_dir(data.join("discarded.next.kmproj")).unwrap();
    let refused = projects.open("Empty", true, Author::User).unwrap_err();
    assert!(refused.contains("could not be kept"), "{refused}");
    assert_eq!(conductor.view().session.project.tracks.len(), 1);

    std::fs::remove_dir(data.join("discarded.next.kmproj")).unwrap();
    projects.open("Empty", true, Author::User).unwrap();
    assert!(conductor.view().session.project.tracks.is_empty());
    let discarded = recovered(&data, "discarded.kmproj").content;
    assert_eq!(discarded.project.tracks[0].name, "Bass");
    assert_eq!(discarded.states, patch, "with the last known patch");
    assert!(!data.join("discarded.next.kmproj").exists());
}

#[test]
fn an_open_waits_a_moment_for_a_take_that_just_ended() {
    let data = home("take-pending");
    let conductor = conductor();
    let projects = Handle::start(conductor.clone(), data.clone());
    projects.save_as("Empty", false).unwrap();
    let pending = &conductor.shared().take_pending;
    pending.store(true, Ordering::Release);
    let refused = projects.open("Empty", false, Author::User).unwrap_err();
    assert_eq!(
        refused, TAKE_PENDING,
        "a take that never lands holds it off"
    );

    // The MIDI thread lands the take, then says it is done.
    let land = |name: &'static str| {
        let midi = conductor.clone();
        pending.store(true, Ordering::Release);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            add_track(&midi, name);
            midi.shared().take_pending.store(false, Ordering::Release);
        })
    };
    let landing = land("Take 1");
    let refused = projects.open("Empty", false, Author::User).unwrap_err();
    assert_eq!(refused, UNSAVED, "the take is judged with the project");
    landing.join().unwrap();
    let landing = land("Take 2");
    projects.open("Empty", true, Author::User).unwrap();
    landing.join().unwrap();
    assert!(conductor.view().session.project.tracks.is_empty());
    let discarded = recovered(&data, "discarded.kmproj").content;
    let names: Vec<_> = discarded.project.tracks.iter().map(|t| &t.name).collect();
    assert_eq!(names, ["Take 1", "Take 2"]);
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
        // A sound put in place after the turn could be missed by a save in it.
        let mut loading = Stage::new(conductor.view().session.clone(), Author::User);
        loading.effects.push(Effect::LoadSound {
            track: crate::model::TrackId(0),
            plugin: "clap:synth".into(),
            id: "s1".into(),
        });
        let (ok, said) = tool(
            &mut loading,
            &projects,
            "save_project",
            json!({"name": null}),
        );
        assert!(!ok && said.contains("separate turns"), "{said}");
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

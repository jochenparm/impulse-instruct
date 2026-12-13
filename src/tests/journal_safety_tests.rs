// ─── tests/journal_safety_tests.rs ───────────────────────────────────────────
// The journal never harms anything outside its own folder and never makes
// the app wait: git tied to its own repository whatever the environment,
// foreign and unfinished repositories, no real identity in `.git`, a git that
// never answers, a git a killed app left running, a failed read at start,
// and a folder of thousands of files.

use super::wait_until;
use std::path::Path;
use std::process::{Command as ProcessCommand, Stdio};
use std::time::{Duration, Instant};

use super::journal_tests::{
    WRITER_WAIT, git_ok, git_out, have_git, known_none, landed, tempo_sessions, test_dir, tx_by,
    write_script,
};
use crate::command::{Author, Command, Session, apply_tx};
use crate::conductor;
use crate::engine::supervisor::SlotKey;
use crate::model::TrackId;
use crate::projects::file::Content;
use crate::projects::journal::{Journal, JournalEvent, JournalHandle, JournalOpts, reopen_repo};

fn project_with_sound() -> (Session, Vec<crate::engine::supervisor::Seed>) {
    let setup = tx_by(
        Author::User,
        "Keys",
        vec![
            Command::AddTrack {
                name: "Keys".into(),
                role: None,
            },
            Command::SetInstrument {
                track: TrackId(0),
                plugin: Some("clap:keys".into()),
            },
            Command::AddClip {
                track: TrackId(0),
                name: Some("Loop".into()),
                bars: Some(1),
                notes: None,
                launch: None,
            },
        ],
    );
    let mut session = apply_tx(Session::default(), &setup, 0).unwrap().session;
    let clip = session.project.tracks[0].clips[0].id;
    session
        .perf
        .active
        .insert(TrackId(0), crate::model::Active { clip, launch: 0 });
    (
        session,
        vec![(
            SlotKey::Instrument { track: TrackId(0) },
            "clap:keys".into(),
            b"my sound".to_vec(),
        )],
    )
}

fn save_project_step(
    dir: &Path,
    git: &Path,
    session: &Session,
    rev: u64,
    sounds: Option<Vec<crate::engine::supervisor::Seed>>,
) {
    let journal = Journal::start_with(
        dir.into(),
        JournalOpts {
            git_bin: git.into(),
            ..Default::default()
        },
    );
    let mut event = landed(session.clone(), rev, "Edit");
    if let JournalEvent::Landed { opened, .. } = &mut event {
        *opened = sounds;
    }
    journal.sender().send(event).unwrap();
    journal.flush(Duration::from_secs(10)).unwrap();
    journal.close(None, Duration::from_secs(5));
}

#[test]
fn recovery_bootstraps_the_whole_offline_folder_even_with_an_unborn_branch() {
    if !have_git() {
        return;
    }
    let root = test_dir("offline-first");
    for interrupted in [false, true] {
        let dir = root.join(format!("project-{interrupted}"));
        let (mut session, states) = project_with_sound();
        save_project_step(
            &dir,
            &root.join("missing-git"),
            &session,
            1,
            Some(states.clone()),
        );
        if interrupted {
            git_out(&dir, &["init", "--quiet", "-b", "main"]);
            std::fs::write(
                dir.join(crate::projects::git::MARKER),
                b"kapellmeister journal\n",
            )
            .unwrap();
        }
        session.project.tempo.bpm = 117.0;
        save_project_step(&dir, Path::new("git"), &session, 2, None);
        let recovered = reopen_repo(&dir).unwrap().unwrap();
        assert_eq!(
            recovered.content,
            Content::of(&session.project, &session.perf, states)
        );
        assert_eq!(
            git_out(&dir, &["show", "main:states/instrument-0.state"]),
            "my sound"
        );
        assert!(git_ok(
            &dir,
            &["cat-file", "-e", "main:tracks/0/track.json"]
        ));
        assert!(!git_ok(
            &dir,
            &["cat-file", "-e", "main:local/performance.json"]
        ));
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn returning_git_keeps_the_complete_current_step_and_saves_moves_to_older_offline_edits() {
    if !have_git() {
        return;
    }
    let root = test_dir("live-history-return");
    let dir = root.join("project");
    let wait = Duration::from_secs(15);
    let journal = Journal::start_with(
        dir.clone(),
        JournalOpts {
            git_bin: root.join("journal-git"),
            ..Default::default()
        },
    );
    let (h, _ports, _) = conductor::spawn(Session::default(), Box::new(|_| true));
    h.attach_journal(journal.sender());
    let (source, states) = project_with_sound();
    h.open(source, states.clone(), Author::User, "Keys")
        .recv_timeout(wait)
        .unwrap();
    let tempo = |bpm| {
        h.submit(tx_by(
            Author::User,
            "Tempo",
            vec![Command::SetTempo { bpm }],
        ))
        .recv_timeout(wait)
        .unwrap()
        .unwrap();
        h.view().current_step
    };
    let first = tempo(111.0);
    let second = tempo(122.0);
    journal.flush(wait).unwrap();
    assert!(!journal.status().history_enabled);
    write_script(&root, "journal-git", "#!/bin/sh\nexec git \"$@\"\n");
    wait_until("full history root", wait, || {
        journal.status().history_enabled
    });
    assert_eq!(
        git_out(&dir, &["show", "main:states/instrument-0.state"]),
        "my sound"
    );
    assert!(git_ok(
        &dir,
        &["cat-file", "-e", "main:tracks/0/track.json"]
    ));
    assert!(git_out(&dir, &["log", "-1", "--format=%B"]).contains(&format!("Step: {second}")));
    tempo(133.0);
    journal.flush(wait).unwrap();
    assert_eq!(git_out(&dir, &["rev-list", "--count", "main"]).trim(), "2");
    h.go_to(first).recv_timeout(wait).unwrap().unwrap();
    journal.flush(wait).unwrap();
    assert_eq!(h.view().session.project.tempo.bpm, 111.0);
    assert!(
        journal
            .status()
            .history_off_reason
            .as_deref()
            .is_some_and(|why| why.contains("Reopen"))
    );
    assert!(!journal.status().history_enabled);
    tempo(144.0);
    journal.flush(wait).unwrap();
    journal.close(None, wait);
    let rec = reopen_repo(&dir).unwrap().unwrap();
    assert_eq!(rec.content.project.tempo.bpm, 144.0);
    assert_eq!(rec.content.states, states);
    assert_eq!(git_out(&dir, &["rev-list", "--count", "main"]).trim(), "3");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn recovery_keeps_offline_edits_and_git_ancestry_when_history_returns() {
    if !have_git() {
        return;
    }
    let dir = test_dir("history-returns");
    let (mut session, states) = project_with_sound();
    save_project_step(&dir, Path::new("git"), &session, 1, Some(states.clone()));
    let before = git_out(&dir, &["rev-parse", "main"]);
    assert!(dir.join("local/performance.json").is_file());
    session.project.tempo.bpm = 127.0;
    session.perf.active.clear();
    save_project_step(&dir, &dir.join("missing-git"), &session, 2, None);
    assert!(!dir.join("local/performance.json").exists());
    let recovered = reopen_repo(&dir).unwrap().unwrap();
    assert_eq!(
        recovered.content,
        Content::of(&session.project, &session.perf, states)
    );
    assert_eq!(recovered.label, "History resumed");
    let head = recovered.head_oid.unwrap();
    assert_eq!(git_out(&dir, &["rev-parse", "main^"]).trim(), before.trim());
    assert_eq!(
        reopen_repo(&dir).unwrap().unwrap().head_oid.as_deref(),
        Some(head.as_str())
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn recovery_leaves_unfinished_init_in_place_while_another_git_holds_its_lock() {
    let dir = test_dir("busy-init");
    std::fs::create_dir_all(dir.join(".git/objects")).unwrap();
    std::fs::create_dir(dir.join("local")).unwrap();
    std::fs::write(dir.join(crate::projects::git::INIT_PENDING), b"").unwrap();
    let lock = std::fs::File::create(dir.join("local/git-errors")).unwrap();
    lock.try_lock().unwrap();
    let journal = Journal::start_with(
        dir.clone(),
        JournalOpts {
            git_timeout: Duration::from_millis(100),
            ..Default::default()
        },
    );
    assert!(journal.flush(WRITER_WAIT).is_err());
    assert!(dir.join(".git/objects").is_dir());
    assert!(dir.join(crate::projects::git::INIT_PENDING).is_file());
    journal.close(None, Duration::from_secs(5));
    drop(lock);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn recovery_requires_a_regular_recognized_marker_and_manifest() {
    use crate::projects::git::{MARKER, Owner, owner};
    use std::os::unix::fs::symlink;
    let root = test_dir("ownership");
    let dir = root.join("project");
    std::fs::create_dir(&dir).unwrap();
    let manifest = dir.join("kapellmeister.json");
    std::fs::write(&manifest, b"{}").unwrap();
    assert!(matches!(owner(&dir), Owner::Foreign(_)));
    std::fs::remove_file(&manifest).unwrap();
    std::fs::write(root.join("manifest"), br#"{"format":2}"#).unwrap();
    symlink(root.join("manifest"), &manifest).unwrap();
    assert!(matches!(owner(&dir), Owner::Foreign(_)));
    std::fs::remove_file(&manifest).unwrap();
    std::fs::create_dir(dir.join(".git")).unwrap();
    let marker = dir.join(MARKER);
    std::fs::write(&marker, b"another application").unwrap();
    assert!(matches!(owner(&dir), Owner::Foreign(_)));
    std::fs::remove_file(&marker).unwrap();
    std::fs::write(root.join("marker"), b"kapellmeister journal\n").unwrap();
    symlink(root.join("marker"), &marker).unwrap();
    assert!(matches!(owner(&dir), Owner::Foreign(_)));
    std::fs::remove_file(&marker).unwrap();
    std::fs::write(&marker, b"kapellmeister journal\n").unwrap();
    symlink(root.join("manifest"), &manifest).unwrap();
    assert!(matches!(owner(&dir), Owner::Foreign(_)));
    std::fs::remove_file(&manifest).unwrap();
    symlink(&root, dir.join(".git/refs")).unwrap();
    assert!(matches!(owner(&dir), Owner::Foreign(_)));
    assert!(!dir.join("local").exists());
    std::fs::remove_dir_all(root).unwrap();
}

/// Release a blocked writer only when its successor has opened the same lock file.
fn on_open(path: &Path, release: impl FnOnce() + Send + 'static) -> std::thread::JoinHandle<()> {
    use rustix::fs::inotify::{self, CreateFlags, Reader, WatchFlags};

    let watch = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).unwrap();
    inotify::add_watch(&watch, path, WatchFlags::OPEN).unwrap();
    std::thread::spawn(move || {
        let mut buf = [std::mem::MaybeUninit::uninit(); 512];
        let mut events = Reader::new(watch, &mut buf);
        wait_until("Git to open the lock file", WRITER_WAIT, || {
            match events.next() {
                Ok(event) => event.events().contains(inotify::ReadFlags::OPEN),
                Err(rustix::io::Errno::AGAIN) => false,
                Err(e) => panic!("watching the lock file: {e}"),
            }
        });
        release();
    })
}

#[test]
fn recovery_refuses_a_git_lock_conflict_and_incomplete_output() {
    use crate::projects::git::{Fail, Git};
    let root = test_dir("git-deadline");
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join("local")).unwrap();
    let bin = write_script(&root, "late-output", "#!/bin/sh\nsleep 1 &\nexit 0\n");
    let git = Git {
        dir: repo.clone(),
        bin,
        timeout: Duration::from_millis(100),
        cancelled: Default::default(),
    };
    let errors = repo.join("local/git-errors");
    std::fs::write(&errors, b"other git").unwrap();
    let lock = std::fs::File::open(&errors).unwrap();
    lock.try_lock().unwrap();
    assert!(git.run(&["version"]).is_err());
    assert_eq!(std::fs::read(&errors).unwrap(), b"other git");
    let quick = Git {
        bin: write_script(&root, "quick-git", "#!/bin/sh\nprintf ready\n"),
        timeout: Duration::from_secs(2),
        ..git.clone()
    };
    let release = on_open(&errors, move || drop(lock));
    assert_eq!(quick.run(&["version"]).unwrap(), b"ready");
    release.join().unwrap();
    assert!(matches!(git.run(&["version"]), Err(Fail::Stalled(_))));
    let detached_output = write_script(
        &root,
        "closed-output",
        "#!/bin/sh\nsleep 1 >/dev/null 2>&1 &\nexit 0\n",
    );
    let git = Git {
        bin: detached_output,
        ..git
    };
    assert!(matches!(git.run(&["version"]), Err(Fail::Stalled(_))));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn recovery_replays_first_write_before_the_manifest_was_installed() {
    let dir = test_dir("first-write");
    let missing_git = dir.join("no-such-git");
    let journal = Journal::start_with(
        dir.clone(),
        JournalOpts {
            git_bin: missing_git.clone(),
            ..Default::default()
        },
    );
    journal.flush(WRITER_WAIT).unwrap();
    let (mut session, states) = project_with_sound();
    session.project.brief = "Opening bars".into();
    // The redo log is durable, but installing its files cannot finish.
    let blocked = dir.join("local/performance.json");
    std::fs::create_dir(&blocked).unwrap();
    let mut event = landed(session.clone(), 1, "First write");
    if let JournalEvent::Landed { opened, .. } = &mut event {
        *opened = Some(states.clone());
    }
    journal.sender().send(event).unwrap();
    assert!(journal.flush(WRITER_WAIT).is_err());
    journal.close(None, Duration::from_secs(5));
    std::fs::remove_dir(blocked).unwrap();
    std::fs::write(dir.join("brief.md"), b"Opening bars").unwrap();
    assert!(!dir.join("kapellmeister.json").exists());
    let recovered = crate::projects::journal::reopen_repo_with(&dir, &missing_git)
        .unwrap()
        .unwrap();
    assert_eq!(
        recovered.content,
        Content::of(&session.project, &session.perf, states)
    );
    assert!(!dir.join("local/write-set").exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn recovery_resuming_after_the_first_ref_move_creates_only_one_commit() {
    if !have_git() {
        return;
    }
    for remove_brief in [false, true] {
        let root = test_dir("bootstrap-ref");
        let dir = root.join("project");
        let (mut session, states) = project_with_sound();
        session.project.brief = "First brief".into();
        save_project_step(
            &dir,
            &root.join("missing-git"),
            &session,
            1,
            Some(states.clone()),
        );
        let marker = root.join("moved");
        let slow = write_script(
            &root,
            "pause-after-ref",
            &format!(
                "#!/bin/sh\nfor arg in \"$@\"; do\n  if [ \"$arg\" = for-each-ref ] && [ -f \"$GIT_DIR/refs/heads/main\" ]; then\n    git \"$@\" || exit 1\n    touch '{}'\n    exec sleep 15\n  fi\ndone\nexec git \"$@\"\n",
                marker.display()
            ),
        );
        let journal = Journal::start_with(
            dir.clone(),
            JournalOpts {
                git_bin: slow,
                ..Default::default()
            },
        );
        wait_until("the first history ref", WRITER_WAIT, || marker.exists());
        let first = git_out(&dir, &["rev-parse", "main"]);
        journal.close(None, Duration::from_millis(100));
        let sound = dir.join("states/instrument-0.state");
        let bytes = std::fs::read(&sound).unwrap();
        std::fs::remove_file(&sound).unwrap();
        assert!(
            crate::projects::journal::reopen_repo_with(&dir, &root.join("missing-git")).is_err()
        );
        assert_eq!(git_out(&dir, &["rev-parse", "main"]), first);
        std::fs::write(&sound, bytes).unwrap();
        if remove_brief {
            std::fs::remove_file(dir.join("brief.md")).unwrap();
            session.project.brief.clear();
        }
        let recovered = reopen_repo(&dir).unwrap().unwrap();
        assert_eq!(
            recovered.content,
            Content::of(&session.project, &session.perf, states)
        );
        if remove_brief {
            assert_eq!(recovered.label, "Edited outside");
            assert_eq!(git_out(&dir, &["rev-parse", "main^"]), first);
        } else {
            assert_eq!(recovered.head_oid.as_deref(), Some(first.trim()));
            assert_eq!(git_out(&dir, &["rev-list", "--count", "main"]).trim(), "1");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn recovery_preserves_external_edits_and_records_only_a_valid_folder() {
    if !have_git() {
        return;
    }
    let dir = test_dir("external-edit");
    let (mut session, states) = project_with_sound();
    save_project_step(&dir, Path::new("git"), &session, 1, Some(states.clone()));
    let original = git_out(&dir, &["rev-parse", "main"]);
    let project = dir.join("project.json");
    std::fs::write(&project, b"{").unwrap();
    assert!(reopen_repo(&dir).is_err());
    assert_eq!(std::fs::read(&project).unwrap(), b"{");
    assert_eq!(git_out(&dir, &["rev-parse", "main"]), original);
    session.project.tempo.bpm = 112.0;
    let content = Content::of(&session.project, &session.perf, states);
    let edited = &crate::projects::folder::files(&content).unwrap()["project.json"];
    std::fs::write(&project, edited).unwrap();
    let recovered = reopen_repo(&dir).unwrap().unwrap();
    assert_eq!(recovered.content, content);
    assert_eq!(recovered.label, "Edited outside");
    assert_eq!(git_out(&dir, &["rev-parse", "main^"]), original);
    assert_eq!(&std::fs::read(project).unwrap(), edited);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A repository of someone else's: a commit, a change not committed and a
/// file not tracked.
fn foreign_repo(repo: &Path) {
    std::fs::create_dir_all(repo).unwrap();
    git_out(repo, &["init", "--quiet", "-b", "main"]);
    std::fs::write(repo.join("notes.txt"), "committed\n").unwrap();
    git_out(repo, &["add", "notes.txt"]);
    git_out(repo, &["commit", "--quiet", "-m", "theirs"]);
    std::fs::write(repo.join("notes.txt"), "work not committed\n").unwrap();
    std::fs::write(repo.join("untracked.txt"), "not tracked\n").unwrap();
}

/// Everything of a repository a stray git call could change.
fn snapshot(repo: &Path) -> Vec<Vec<u8>> {
    // Filesystems can update allocated block counts after Git has finished writing.
    let counts = git_out(repo, &["count-objects", "-v"]);
    vec![
        std::fs::read(repo.join(".git/index")).unwrap(),
        git_out(repo, &["rev-parse", "refs/heads/main"]).into_bytes(),
        git_out(
            repo,
            &["--no-optional-locks", "status", "--porcelain", "-uall"],
        )
        .into_bytes(),
        counts
            .lines()
            .filter(|line| !line.starts_with("size"))
            .collect::<Vec<_>>()
            .join("\n")
            .into_bytes(),
        git_out(
            repo,
            &[
                "cat-file",
                "--batch-all-objects",
                "--batch-check=%(objectname)",
            ],
        )
        .into_bytes(),
        std::fs::read(repo.join("notes.txt")).unwrap(),
        std::fs::read(repo.join("untracked.txt")).unwrap(),
        std::fs::read(repo.join(".git/config")).unwrap(),
    ]
}

fn this_test(name: &str) -> ProcessCommand {
    let mut cmd = ProcessCommand::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", &format!("tests::journal_safety_tests::{name}")])
        .arg("--quiet");
    cmd
}

/// Three edits, a gc and a reopen in `dir`, as a child process does it.
fn three_edits(dir: &Path) {
    let journal = Journal::start_with(
        dir.into(),
        JournalOpts {
            gc_threshold: 1,
            ..JournalOpts::default()
        },
    );
    for (i, session) in tempo_sessions(3).into_iter().enumerate() {
        let rev = i as u64 + 1;
        journal
            .sender()
            .send(landed(session, rev, &format!("Step {rev}")))
            .unwrap();
    }
    journal.flush(Duration::from_secs(10)).unwrap();
    journal.close(None, Duration::from_secs(10));
    assert_eq!(reopen_repo(dir).unwrap().unwrap().rev, 3);
}

#[test]
fn git_never_leaves_the_journal_repository_whatever_the_environment() {
    if let Some(dir) = std::env::var_os("KM_JOURNAL_ENV_CHILD") {
        three_edits(Path::new(&dir));
        return;
    }
    if !have_git() {
        return;
    }
    let root = test_dir("env");
    let victim = root.join("victim");
    foreign_repo(&victim);
    let before = snapshot(&victim);
    let dir = root.join("journal");
    let status = this_test("git_never_leaves_the_journal_repository_whatever_the_environment")
        .env("KM_JOURNAL_ENV_CHILD", &dir)
        .env("GIT_DIR", victim.join(".git"))
        .env("GIT_WORK_TREE", &victim)
        .env("GIT_INDEX_FILE", victim.join(".git/index"))
        .env("GIT_OBJECT_DIRECTORY", victim.join(".git/objects"))
        .env(
            "GIT_CONFIG_PARAMETERS",
            format!("'core.worktree'='{}'", victim.display()),
        )
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.worktree")
        .env("GIT_CONFIG_VALUE_0", &victim)
        .status()
        .unwrap();
    assert!(
        status.success(),
        "the journal failed under a foreign GIT_DIR"
    );
    assert_eq!(snapshot(&victim), before, "the other repository changed");
    assert_eq!(git_out(&dir, &["rev-list", "--count", "HEAD"]).trim(), "3");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_journal_inside_another_repository_never_touches_it() {
    if !have_git() {
        return;
    }
    let root = test_dir("parent");
    let parent = root.join("parent");
    foreign_repo(&parent);
    std::fs::write(parent.join(".git/info/exclude"), "/journal*/\n").unwrap();
    let before = snapshot(&parent);

    // A first `git init` that was killed: no HEAD, the journal's note that
    // it began one.  Without GIT_DIR, git would have found the parent.
    let unfinished = parent.join("journal");
    std::fs::create_dir_all(unfinished.join(".git/objects")).unwrap();
    std::fs::create_dir_all(unfinished.join("local")).unwrap();
    std::fs::write(unfinished.join("local/git-init"), "").unwrap();
    three_edits(&unfinished);
    let set_aside = std::fs::read_dir(unfinished.join("local"))
        .unwrap()
        .flatten()
        .any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("unfinished-git-")
        });
    assert!(set_aside, "the unfinished repository was set aside");

    // A `.git` without HEAD the journal did not begin: left alone.
    let strange = parent.join("journal-strange");
    std::fs::create_dir_all(strange.join(".git/objects")).unwrap();
    std::fs::write(strange.join("keep.txt"), "mine\n").unwrap();
    let journal = Journal::start(strange.clone());
    let why = journal.flush(WRITER_WAIT).unwrap_err();
    assert!(why.contains("did not make"), "{why}");
    journal.close(None, Duration::from_secs(5));
    assert!(!strange.join(".git/HEAD").exists());
    assert!(!strange.join("local").exists());
    assert_eq!(std::fs::read(strange.join("keep.txt")).unwrap(), b"mine\n");
    assert!(reopen_repo(&strange).is_err());

    assert_eq!(snapshot(&parent), before, "the parent repository changed");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_foreign_folder_where_the_journal_would_be_is_left_alone() {
    if !have_git() {
        return;
    }
    // The data folder is a home folder that holds a `journal` repository.
    let home = test_dir("home");
    let theirs = home.join("journal");
    foreign_repo(&theirs);
    let before = snapshot(&theirs);
    let journal = Journal::start(theirs.clone());
    let (handle, _ports, _thread) = conductor::spawn(Session::default(), known_none());
    handle.attach_journal(journal.sender());
    handle
        .submit(tx_by(
            Author::User,
            "Tempo",
            vec![Command::SetTempo { bpm: 90.0 }],
        ))
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    let why = journal.flush(WRITER_WAIT).unwrap_err();
    assert!(why.contains("did not make"), "{why}");
    assert_eq!(journal.status().stalled, Some(why));
    journal.close(None, Duration::from_secs(5));
    assert!(reopen_repo(&theirs).is_err());
    assert_eq!(snapshot(&theirs), before);
    assert!(!theirs.join("local").exists());

    // A folder of other files, no repository: also not the journal's.
    let photos = home.join("photos");
    std::fs::create_dir_all(&photos).unwrap();
    std::fs::write(photos.join("holiday.jpg"), "jpeg").unwrap();
    let journal = Journal::start(photos.clone());
    assert!(journal.flush(WRITER_WAIT).is_err());
    journal.close(None, Duration::from_secs(5));
    let names: Vec<_> = std::fs::read_dir(&photos)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(names, ["holiday.jpg"]);
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn no_file_under_git_names_the_login_or_the_host() {
    if !have_git() {
        return;
    }
    let login = std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_default();
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let names: Vec<&str> = [login.trim(), host.trim()]
        .into_iter()
        .filter(|name| name.len() >= 3)
        .collect();
    if names.is_empty() {
        eprintln!("skipped: no login or host name to look for");
        return;
    }
    let dir = test_dir("privacy");
    let journal = Journal::start_with(
        dir.clone(),
        JournalOpts {
            gc_threshold: 1,
            ..JournalOpts::default()
        },
    );
    let (handle, _ports, _thread) = conductor::spawn(Session::default(), known_none());
    handle.attach_journal(journal.sender());
    for bpm in [100.0, 110.0] {
        handle
            .submit(tx_by(
                Author::User,
                "Tempo",
                vec![Command::SetTempo { bpm }],
            ))
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
    }
    handle.undo().recv_timeout(Duration::from_secs(5)).unwrap();
    journal.flush(Duration::from_secs(10)).unwrap();
    journal.close(None, Duration::from_secs(10));
    // Recovery resets the work tree: no reflog may take an identity then.
    reopen_repo(&dir).unwrap().unwrap();

    assert!(!dir.join(".git/logs").exists(), "a reflog was written");
    let mut stack = vec![dir.join(".git")];
    while let Some(path) = stack.pop() {
        if path.is_dir() {
            stack.extend(
                std::fs::read_dir(&path)
                    .unwrap()
                    .flatten()
                    .map(|e| e.path()),
            );
            continue;
        }
        let bytes = std::fs::read(&path).unwrap();
        for name in &names {
            let found = bytes.windows(name.len()).any(|w| w == name.as_bytes());
            assert!(!found, "{} names {name}", path.display());
        }
    }
    let people = git_out(&dir, &["log", "--format=%an %ae %cn %ce"]);
    for name in &names {
        assert!(!people.contains(name), "{people}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_git_that_never_answers_delays_neither_start_nor_close() {
    let dir = test_dir("hung");
    let hung = write_script(&dir, "hung-git", "#!/bin/sh\nexec sleep 1000\n");
    let started = Instant::now();
    let journal = Journal::start_with(
        dir.join("repo"),
        JournalOpts {
            git_bin: hung,
            ..JournalOpts::default()
        },
    );
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "start waited {:?} for git",
        started.elapsed()
    );
    let (handle, _ports, _thread) = conductor::spawn(Session::default(), known_none());
    handle.attach_journal(journal.sender());
    handle
        .submit(tx_by(
            Author::User,
            "Tempo",
            vec![Command::SetTempo { bpm: 90.0 }],
        ))
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    let closing = Instant::now();
    journal.close(None, Duration::from_millis(500));
    assert!(
        closing.elapsed() < Duration::from_millis(1500),
        "close waited {:?} for git",
        closing.elapsed()
    );

    // A git that answers its version but nothing else: stopped and reported.
    let mute = write_script(
        &dir,
        "mute-git",
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  echo 'git version 2.56.1'\n  exit 0\nfi\nexec sleep 1000\n",
    );
    let journal = Journal::start_with(
        dir.join("repo2"),
        JournalOpts {
            git_bin: mute,
            git_timeout: Duration::from_millis(300),
            ..JournalOpts::default()
        },
    );
    journal
        .sender()
        .send(landed(tempo_sessions(1).remove(0), 1, "One"))
        .unwrap();
    let why = journal.flush(WRITER_WAIT).unwrap_err();
    assert!(why.contains("gave no answer"), "{why}");
    assert_eq!(journal.status().stalled, Some(why));
    let closing = Instant::now();
    journal.close(None, Duration::from_secs(5));
    assert!(closing.elapsed() < Duration::from_secs(2));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_folder_of_3000_files_and_a_large_early_file_reads_back() {
    if !have_git() {
        return;
    }
    let mut cmds: Vec<Command> = (0..30)
        .map(|t| Command::AddTrack {
            name: format!("Track {t}"),
            role: None,
        })
        .collect();
    for t in 0..30 {
        for c in 0..100 {
            cmds.push(Command::AddClip {
                track: TrackId(t),
                name: Some(format!("Clip {c}")),
                bars: Some(1),
                notes: None,
                launch: None,
            });
        }
    }
    cmds.push(Command::SetInstrument {
        track: TrackId(0),
        plugin: Some("clap:big".into()),
    });
    let big = apply_tx(Session::default(), &tx_by(Author::User, "Big", cmds), 0)
        .unwrap()
        .session;
    // `states/` comes before `tracks/`: 2 MiB early in what git lists.
    let slot = SlotKey::Instrument { track: TrackId(0) };
    let states = vec![(slot, "clap:big".to_string(), vec![7u8; 2 * 1024 * 1024])];
    let dir = test_dir("many-files");
    let journal = Journal::start(dir.clone());
    let JournalEvent::Landed { session, entry, .. } = landed(big.clone(), 1, "Big") else {
        unreachable!()
    };
    // Opened, so the large state is kept at once.
    let opened = JournalEvent::Landed {
        session,
        entry,
        opened: Some(states.clone()),
        restored: false,
        step: None,
    };
    journal.sender().send(opened).unwrap();
    journal.flush(Duration::from_secs(120)).unwrap();
    journal.close(None, Duration::from_secs(10));
    let tracked = git_out(&dir, &["ls-files"]).lines().count();
    assert!(tracked > 3000, "{tracked}");

    let expected = Content::of(&big.project, &big.perf, states);
    let rec = reopen_repo(&dir).unwrap().unwrap();
    assert_eq!(rec.content, expected);
    // Also read back on the journal thread at start.
    let again = Journal::start(dir.clone());
    again.flush(Duration::from_secs(120)).unwrap();
    assert_eq!(again.recovered().unwrap().content, expected);
    again.close(None, Duration::from_secs(10));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn recovery_waits_for_a_git_a_killed_app_left_running() {
    if let Some(dir) = std::env::var_os("KM_JOURNAL_ORPHAN_CHILD") {
        let git = std::env::var_os("KM_JOURNAL_GIT").unwrap();
        let journal = Journal::start_with(
            dir.into(),
            JournalOpts {
                git_bin: git.into(),
                ..JournalOpts::default()
            },
        );
        let session = tempo_sessions(1).remove(0);
        journal.sender().send(landed(session, 1, "One")).unwrap();
        // The parent kills this process while its Git child holds the ref lock.
        let result = journal.flush(WRITER_WAIT);
        panic!("journal finished before the simulated crash: {result:?}");
    }
    if !have_git() {
        return;
    }
    let root = test_dir("orphan");
    let entered = root.join("checking-locked-ref");
    let slow_ref = write_script(
        &root,
        "slow-ref-git",
        &format!(
            "#!/bin/sh
for arg in \"$@\"; do
  if [ \"$arg\" = \"for-each-ref\" ] && [ -f \"$GIT_DIR/refs/heads/main.lock\" ]; then
    gate='{}'
    touch \"$gate\"
    i=0
    while [ -e \"$gate\" ] && [ \"$i\" -lt 1000 ]; do
      i=$((i + 1))
      sleep 0.01
    done
    [ ! -e \"$gate\" ] || exit 1
  fi
done
exec git \"$@\"
",
            entered.display()
        ),
    );
    let dir = root.join("journal");
    let mut child = this_test("recovery_waits_for_a_git_a_killed_app_left_running")
        .env("KM_JOURNAL_ORPHAN_CHILD", &dir)
        .env("KM_JOURNAL_GIT", &slow_ref)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until("git to move the branch", Duration::from_secs(30), || {
        entered.exists()
    });
    use std::os::unix::fs::MetadataExt;
    let lock = dir.join(".git/refs/heads/main.lock");
    let payload = dir.join("local/git-publication/payload");
    assert_eq!(
        lock.metadata().unwrap().ino(),
        payload.metadata().unwrap().ino()
    );
    // Only the app dies: its git goes on.
    child.kill().unwrap();
    child.wait().unwrap();
    let release = on_open(&dir.join("local/git-errors"), move || {
        std::fs::remove_file(entered).unwrap();
    });
    let rec = reopen_repo(&dir)
        .unwrap()
        .expect("the commit the left git finished");
    release.join().unwrap();
    assert!(!lock.exists());
    assert!(!payload.exists());
    assert_eq!(rec.rev, 1);
    let head = rec.head_oid.unwrap();
    assert_eq!(
        git_out(&dir, &["rev-parse", "refs/heads/main"]).trim(),
        head
    );
    assert!(dir.join("project.json").exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_failed_read_at_start_keeps_the_history_and_waits() {
    if !have_git() {
        return;
    }
    for failing in ["for-each-ref", "cat-file"] {
        let dir = test_dir("transient");
        let repo = dir.join("repo");
        // A project with a plugin state, then three edits of it.
        let keys = vec![
            Command::AddTrack {
                name: "Keys".into(),
                role: None,
            },
            Command::SetInstrument {
                track: TrackId(0),
                plugin: Some("clap:x".into()),
            },
        ];
        let mut session = apply_tx(Session::default(), &tx_by(Author::User, "Keys", keys), 0)
            .unwrap()
            .session;
        let sessions: Vec<Session> = (0..4)
            .map(|i| {
                let bpm = 100.0 + f64::from(i);
                let tx = tx_by(Author::User, "Tempo", vec![Command::SetTempo { bpm }]);
                session = apply_tx(session.clone(), &tx, 0).unwrap().session;
                session.clone()
            })
            .collect();
        let slot = SlotKey::Instrument { track: TrackId(0) };
        let states = vec![(slot, "clap:x".to_string(), b"sound".to_vec())];
        let first = Journal::start(repo.clone());
        for (i, session) in sessions.iter().take(3).enumerate() {
            let rev = i as u64 + 1;
            let JournalEvent::Landed { session, entry, .. } =
                landed(session.clone(), rev, &format!("Step {rev}"))
            else {
                unreachable!()
            };
            let opened = (rev == 1).then(|| states.clone());
            first
                .sender()
                .send(JournalEvent::Landed {
                    session,
                    entry,
                    opened,
                    restored: false,
                    step: None,
                })
                .unwrap();
        }
        first.flush(Duration::from_secs(10)).unwrap();
        first.close(None, Duration::from_secs(10));
        let old_head = git_out(&repo, &["rev-parse", "refs/heads/main"]);
        let old_head = old_head.trim();
        let project_before = std::fs::read(repo.join("project.json")).unwrap();

        let flag = dir.join("refuse-read");
        std::fs::write(&flag, "").unwrap();
        let flaky = write_script(
            &dir,
            "flaky-git",
            &format!(
                "#!/bin/sh
for arg in \"$@\"; do
  if [ \"$arg\" = \"{failing}\" ] && [ -f '{flag}' ]; then
    echo 'fatal: could not read' >&2
    exit 128
  fi
done
exec git \"$@\"
",
                flag = flag.display()
            ),
        );
        wait_until(
            "the injected Git executable",
            Duration::from_secs(8),
            || crate::projects::git::probe(&flaky, Duration::from_secs(2), &|| false).is_ok(),
        );
        let journal = Journal::start_with(
            repo.clone(),
            JournalOpts {
                git_bin: flaky,
                ..JournalOpts::default()
            },
        );
        let why = journal.flush(Duration::from_secs(10)).unwrap_err();
        assert!(why.contains("could not be read back"), "{failing}: {why}");
        assert_eq!(
            std::fs::read(repo.join("project.json")).unwrap(),
            project_before,
            "{failing}: the folder was not kept"
        );
        journal
            .sender()
            .send(landed(sessions[3].clone(), 4, "After"))
            .unwrap();
        std::fs::remove_file(flag).unwrap();
        wait_until("the journal to recover", Duration::from_secs(15), || {
            let status = journal.status();
            status.stalled.is_none() && status.committed == 1
        });
        let new_head = git_out(&repo, &["rev-parse", "refs/heads/main"]);
        let new_head = new_head.trim();
        assert_ne!(new_head, old_head);
        assert!(
            git_ok(&repo, &["merge-base", "--is-ancestor", old_head, new_head]),
            "{failing}: history was replaced"
        );
        journal.close(None, Duration::from_secs(10));
        let rec = reopen_repo(&repo).unwrap().unwrap();
        assert_eq!(rec.rev, 4);
        assert_eq!(
            rec.content.states, states,
            "{failing}: the plugin state was lost"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn a_branch_that_cannot_be_read_is_not_taken_for_a_new_one() {
    if !have_git() {
        return;
    }
    let dir = test_dir("broken-ref");
    let first = Journal::start(dir.clone());
    for (i, session) in tempo_sessions(3).into_iter().enumerate() {
        let rev = i as u64 + 1;
        first.sender().send(landed(session, rev, "Step")).unwrap();
    }
    first.flush(Duration::from_secs(10)).unwrap();
    first.close(None, Duration::from_secs(10));
    let branch = dir.join(".git/refs/heads/main");
    let head = std::fs::read(&branch).unwrap();
    let project = std::fs::read(dir.join("project.json")).unwrap();

    std::fs::write(&branch, "garbage\n").unwrap();
    let journal = Journal::start(dir.clone());
    let why = journal.flush(Duration::from_secs(10)).unwrap_err();
    assert!(why.contains("cannot be read"), "{why}");
    assert_eq!(std::fs::read(dir.join("project.json")).unwrap(), project);
    // Mended, the next attempt reads it back.
    std::fs::write(&branch, &head).unwrap();
    wait_until("the journal to recover", Duration::from_secs(15), || {
        journal.status().stalled.is_none()
    });
    journal.close(None, Duration::from_secs(10));
    assert_eq!(reopen_repo(&dir).unwrap().unwrap().rev, 3);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_open_worker_keeps_saving_when_git_disappears_and_resumes_the_whole_history() {
    if !have_git() {
        return;
    }
    let root = test_dir("live-git");
    let repo = root.join("project");
    let binary = write_script(&root, "project-git", "#!/bin/sh\nexec git \"$@\"\n");
    let journal = Journal::start_with(
        repo.clone(),
        JournalOpts {
            git_bin: binary.clone(),
            ..Default::default()
        },
    );
    let (mut session, sounds) = project_with_sound();
    let mut first = landed(session.clone(), 1, "First");
    if let JournalEvent::Landed { opened, .. } = &mut first {
        *opened = Some(sounds.clone());
    }
    let tx = journal.sender();
    tx.send(first).unwrap();
    journal.flush(WRITER_WAIT).unwrap();
    // A folder-only write can finish while the worker is still retrying its first Git probe.
    wait_until("the first Git history step", WRITER_WAIT, || {
        journal.status().history_enabled
            && git_ok(&repo, &["rev-parse", "--verify", "refs/heads/main"])
    });
    let parent = git_out(&repo, &["rev-parse", "main"]);
    std::fs::rename(&binary, root.join("away")).unwrap();
    for (rev, bpm) in [(2, 151.0), (3, 152.0)] {
        session.project.tempo.bpm = bpm;
        tx.send(landed(session.clone(), rev, "Offline")).unwrap();
        journal.flush(WRITER_WAIT).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(
                &std::fs::read(repo.join("project.json")).unwrap()
            )
            .unwrap()["tempo"]["bpm"],
            bpm
        );
    }
    assert!(!journal.status().history_enabled);
    std::fs::rename(root.join("away"), &binary).unwrap();
    wait_until(
        "Git history to resume in the open project",
        WRITER_WAIT,
        || journal.status().history_enabled,
    );
    journal.close(None, Duration::from_secs(8));
    assert_eq!(git_out(&repo, &["rev-parse", "main^"]), parent);
    let recovered = reopen_repo(&repo).unwrap().unwrap();
    assert_eq!(
        recovered.content,
        Content::of(&session.project, &session.perf, sounds)
    );
}

#[test]
fn reopening_a_journal_preserves_external_git_locks_and_refuses_shared_storage() {
    if !have_git() {
        return;
    }
    use crate::projects::git::{Owner, owner};
    let root = test_dir("git-storage-ownership");
    let dir = root.join("project");
    let (session, sounds) = project_with_sound();
    save_project_step(&dir, Path::new("git"), &session, 1, Some(sounds));
    let lock = dir.join(".git/index.lock");
    std::fs::write(&lock, "another writer").unwrap();
    reopen_repo(&dir).unwrap();
    assert_eq!(std::fs::read(&lock).unwrap(), b"another writer");
    for rel in ["commondir", "objects/info/alternates"] {
        let marker = dir.join(".git").join(rel);
        std::fs::write(&marker, "shared").unwrap();
        assert!(matches!(owner(&dir), Owner::Foreign(_)), "accepted {rel}");
        std::fs::remove_file(marker).unwrap();
    }
}

#[test]
fn an_invalid_folder_on_git_return_stays_intact_until_it_is_repaired() {
    if !have_git() {
        return;
    }
    let root = test_dir("offline-invalid-resume");
    let dir = root.join("project");
    let exe = root.join("git-for-project");
    let journal = Journal::start_with(
        dir.clone(),
        JournalOpts {
            git_bin: exe.clone(),
            ..Default::default()
        },
    );
    let (mut session, _) = project_with_sound();
    let tx = journal.sender();
    tx.send(landed(session.clone(), 1, "First")).unwrap();
    journal.flush(Duration::from_secs(8)).unwrap();
    let file = dir.join("project.json");
    let valid = std::fs::read(&file).unwrap();
    std::fs::write(&file, b"repair this document").unwrap();
    write_script(&root, "git-for-project", "#!/bin/sh\nexec git \"$@\"\n");
    wait_until(
        "invalid document to block Git resumption",
        Duration::from_secs(8),
        || journal.status().last_error.is_some(),
    );
    session.project.tempo.bpm = 157.0;
    tx.send(landed(session, 2, "Later edit")).unwrap();
    assert!(journal.flush(Duration::from_secs(8)).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), b"repair this document");
    std::fs::write(&file, valid).unwrap();
    wait_until(
        "queued edit to follow the repaired root",
        Duration::from_secs(8),
        || {
            journal.status().history_enabled
                && serde_json::from_slice::<serde_json::Value>(&std::fs::read(&file).unwrap())
                    .is_ok_and(|doc| doc["tempo"]["bpm"] == 157.0)
        },
    );
    journal.close(None, Duration::from_secs(8));
}

#[test]
fn recovery_retires_only_the_git_lock_linked_to_the_journal_receipt() {
    if !have_git() {
        return;
    }
    let root = test_dir("own-git-lock");
    let dir = root.join("project");
    let (session, sounds) = project_with_sound();
    save_project_step(&dir, Path::new("git"), &session, 1, Some(sounds));
    let before = git_out(&dir, &["rev-parse", "main"]);
    for rel in ["index", "refs/heads/main", "refs/tags/checkpoints/Take"] {
        let lock = dir.join(".git").join(format!("{rel}.lock"));
        std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
        for owned in [true, false] {
            let receipt = dir.join("local/git-publication");
            std::fs::create_dir(&receipt).unwrap();
            std::fs::write(receipt.join("target"), rel).unwrap();
            std::fs::write(receipt.join("payload"), b"prepared").unwrap();
            if owned {
                std::fs::hard_link(receipt.join("payload"), &lock).unwrap();
            } else {
                std::fs::write(&lock, b"prepared").unwrap();
            }
            reopen_repo(&dir).unwrap();
            assert!(!receipt.exists());
            if owned {
                assert!(!lock.exists());
            } else {
                assert_eq!(std::fs::read(&lock).unwrap(), b"prepared");
                std::fs::remove_file(&lock).unwrap();
            }
        }
    }
    assert_eq!(git_out(&dir, &["rev-parse", "main"]), before);
}

#[test]
fn an_external_index_survives_journal_edits_and_a_changed_parent() {
    if !have_git() {
        return;
    }
    for commit_first in [true, false] {
        let root = test_dir("git-user-index");
        let dir = root.join("project");
        let journal = Journal::start(dir.clone());
        let tx = journal.sender();
        let mut edits = tempo_sessions(3).into_iter();
        tx.send(landed(edits.next().unwrap(), 1, "Start")).unwrap();
        journal.flush(Duration::from_secs(8)).unwrap();
        let note = dir.join("score-notes.txt");
        std::fs::write(&note, b"first draft").unwrap();
        git_out(&dir, &["add", "score-notes.txt"]);
        if commit_first {
            git_out(
                &dir,
                &[
                    "-c",
                    "user.name=Writer",
                    "-c",
                    "user.email=writer@example.invalid",
                    "commit",
                    "-qm",
                    "External",
                ],
            );
            std::fs::write(&note, b"second draft").unwrap();
            git_out(&dir, &["add", "score-notes.txt"]);
        }
        let head = git_out(&dir, &["rev-parse", "main"]);
        let external_index = std::fs::read(dir.join(".git/index")).unwrap();
        let staged = git_out(&dir, &["diff", "--cached", "--binary"]);
        let previous_project = git_out(&dir, &["show", "main:project.json"]);
        tx.send(landed(edits.next().unwrap(), 2, "Change tempo"))
            .unwrap();
        let result = journal.flush(Duration::from_secs(8));
        assert_eq!(git_out(&dir, &["diff", "--cached", "--binary"]), staged);
        assert!(result.is_err());
        assert_eq!(
            std::fs::read(dir.join(".git/index")).unwrap(),
            external_index
        );
        assert_eq!(git_out(&dir, &["rev-parse", "main"]), head);
        journal.close(None, Duration::from_secs(8));
        git_out(
            &dir,
            &[
                "-c",
                "user.name=Writer",
                "-c",
                "user.email=writer@example.invalid",
                "commit",
                "-qm",
                "Score notes",
            ],
        );
        assert_eq!(
            git_out(&dir, &["show", "main:project.json"]),
            previous_project
        );
        assert_eq!(
            git_out(&dir, &["show", "main:score-notes.txt"]),
            std::fs::read_to_string(&note).unwrap()
        );
        assert_ne!(
            std::fs::read_to_string(dir.join("project.json")).unwrap(),
            previous_project
        );
        let external_head = git_out(&dir, &["rev-parse", "main"]);
        let recovered = reopen_repo(&dir).unwrap().unwrap();
        assert_eq!(recovered.content.project.tempo.bpm, 61.0);
        assert_eq!(git_out(&dir, &["rev-parse", "main^"]), external_head);
        assert!(git_out(&dir, &["diff", "--cached"]).is_empty());
        // The next full synchronization also inherits files that belong to the user.
        save_project_step(
            &dir,
            &dir.join("missing-git"),
            &edits.next().unwrap(),
            3,
            None,
        );
        assert_eq!(
            reopen_repo(&dir)
                .unwrap()
                .unwrap()
                .content
                .project
                .tempo
                .bpm,
            62.0
        );
        assert_eq!(
            git_out(&dir, &["show", "main:score-notes.txt"]),
            std::fs::read_to_string(&note).unwrap()
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn history_resumption_commits_the_validated_snapshot_when_the_working_file_changes() {
    if !have_git() {
        return;
    }
    let root = test_dir("frozen-working-model");
    let dir = root.join("project");
    let (session, states) = project_with_sound();
    save_project_step(&dir, &root.join("missing-git"), &session, 1, Some(states));
    let expected = std::fs::read_to_string(dir.join("project.json")).unwrap();
    let git = write_script(
        &root,
        "change-after-validation",
        r#"#!/bin/sh
for arg in "$@"; do
    if [ "$arg" = read-tree ] && [ ! -e "$GIT_WORK_TREE/local/changed" ]; then
        cp "$GIT_WORK_TREE/project.json" "$GIT_WORK_TREE/local/captured-project"
        touch "$GIT_WORK_TREE/local/changed"
        printf 'external unfinished save' > "$GIT_WORK_TREE/project.json"
    elif [ "$arg" = hash-object ] && [ ! -e "$GIT_WORK_TREE/local/payload-changed" ]; then
        for stored in "$GIT_WORK_TREE"/local/write-set/[0-9]*; do
            if cmp -s "$stored" "$GIT_WORK_TREE/local/captured-project"; then
                printf 'other file contents' > "$GIT_WORK_TREE/local/replacement"
                mv "$GIT_WORK_TREE/local/replacement" "$stored"
                touch "$GIT_WORK_TREE/local/payload-changed"
                break
            fi
        done
    fi
done
exec git "$@"
"#,
    );
    wait_until(
        "the controlled history resumption",
        Duration::from_secs(10),
        || {
            let result = crate::projects::journal::reopen_repo_with(&dir, &git);
            if dir.join("local/changed").exists() {
                return true;
            }
            assert!(result.is_ok(), "{}", result.unwrap_err());
            false
        },
    );
    assert!(dir.join("local/payload-changed").is_file());
    assert_eq!(git_out(&dir, &["show", "main:project.json"]), expected);
    assert_eq!(
        std::fs::read_to_string(dir.join("project.json")).unwrap(),
        "external unfinished save"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_old_pending_write_without_its_git_base_preserves_an_external_deletion() {
    if !have_git() {
        return;
    }
    let dir = test_dir("unknown-preimage");
    let mut edits = tempo_sessions(2).into_iter();
    let journal = Journal::start(dir.clone());
    journal
        .sender()
        .send(landed(edits.next().unwrap(), 1, "Start"))
        .unwrap();
    journal.flush(Duration::from_secs(8)).unwrap();
    std::fs::write(dir.join("score"), "staged").unwrap();
    git_out(&dir, &["add", "score"]);
    journal
        .sender()
        .send(landed(edits.next().unwrap(), 2, "Pending"))
        .unwrap();
    assert!(journal.flush(Duration::from_secs(8)).is_err());
    journal.close(None, Duration::from_secs(8));
    let manifest = dir.join("local/write-set/intent.json");
    let mut old: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    old["format"] = 1.into();
    old.as_object_mut().unwrap().remove("before");
    std::fs::write(&manifest, serde_json::to_vec(&old).unwrap()).unwrap();
    assert!(old["parent"].is_string());
    // Format 1 had no displaced-file records.
    for entry in std::fs::read_dir(manifest.parent().unwrap()).unwrap() {
        let entry = entry.unwrap();
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("displaced-")
        {
            std::fs::remove_file(entry.path()).unwrap();
        }
    }
    let project = dir.join("project.json");
    std::fs::remove_file(&project).unwrap();
    assert!(crate::projects::journal::reopen_repo_with(&dir, &dir.join("missing-git")).is_err());
    assert!(!project.exists());
    assert!(manifest.is_file());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn pending_tempo_leaves_overlapping_external_commits_and_working_edits_intact() {
    if !have_git() {
        return;
    }
    for commit_tempo in [true, false] {
        let dir = test_dir("overlapping-git-edit");
        let mut edits = tempo_sessions(3).into_iter();
        let journal = Journal::start(dir.clone());
        let tx = journal.sender();
        tx.send(landed(edits.next().unwrap(), 1, "Start")).unwrap();
        journal.flush(Duration::from_secs(8)).unwrap();
        std::fs::write(dir.join("notes"), b"keep me").unwrap();
        git_out(&dir, &["add", "notes"]);
        tx.send(landed(edits.next().unwrap(), 2, "Pending"))
            .unwrap();
        assert!(journal.flush(Duration::from_secs(8)).is_err());
        journal.close(None, Duration::from_secs(8));
        let path = dir.join("project.json");
        if commit_tempo {
            let session = edits.next().unwrap();
            let files = crate::projects::folder::files(&Content::of(
                &session.project,
                &session.perf,
                vec![],
            ))
            .unwrap();
            std::fs::write(&path, &files["project.json"]).unwrap();
            git_out(&dir, &["add", "project.json"]);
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
                "External",
            ],
        );
        let external = git_out(&dir, &["rev-parse", "main"]);
        std::fs::write(&path, b"uncommitted external work").unwrap();
        assert!(reopen_repo(&dir).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"uncommitted external work");
        assert_eq!(git_out(&dir, &["rev-parse", "main"]), external);
        assert!(dir.join("local/write-set/intent.json").is_file());
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn failed_checkpoint_enumeration_holds_offline_edits_until_history_is_ready() {
    retry_history_read("refs/tags/checkpoints/");
}

#[test]
fn failed_branch_enumeration_retries_queued_edits_and_checkpoints() {
    retry_history_read("--glob=refs/kapellmeister/lines/*");
}

fn retry_history_read(blocked_arg: &str) {
    if !have_git() {
        return;
    }
    let wait = Duration::from_secs(8);
    let root = test_dir("git-resume-history");
    let dir = root.join("project");
    let binary = root.join("returning-git");
    let journal = Journal::start_with(
        dir.clone(),
        JournalOpts {
            git_bin: binary,
            ..Default::default()
        },
    );
    let tx = journal.sender();
    let mut edits = tempo_sessions(2).into_iter();
    tx.send(landed(edits.next().unwrap(), 1, "Offline"))
        .unwrap();
    journal.flush(wait).unwrap();
    let file = dir.join("project.json");
    let before = std::fs::read(&file).unwrap();
    let fault = block_history_read(&root, &journal, blocked_arg);
    let queued = edits.next().unwrap();
    tx.send(landed(queued.clone(), 2, "Queued")).unwrap();
    assert!(journal.flush(wait).is_err());
    assert!(!journal.status().history_enabled);
    assert_eq!(std::fs::read(&file).unwrap(), before);

    std::fs::remove_file(fault).unwrap();
    wait_until("queued edit saved after history inspection", wait, || {
        journal.status().history_enabled && std::fs::read(&file).unwrap() != before
    });
    journal.flush(wait).unwrap();
    assert!(git_out(&dir, &["log", "-1", "--format=%s", "main"]).contains("Queued"));
    checkpoint_after_recovery(&journal, queued);
    journal.close(None, wait);
    std::fs::remove_dir_all(root).unwrap();
}

fn block_history_read(
    root: &Path,
    journal: &JournalHandle,
    blocked_arg: &str,
) -> std::path::PathBuf {
    let fault = root.join("blocked-argument");
    std::fs::write(&fault, format!("{blocked_arg}\n")).unwrap();
    write_script(
        root,
        "returning-git",
        r#"#!/bin/sh
fault="${0%/*}/blocked-argument"
if [ -f "$fault" ]; then
    IFS= read -r blocked < "$fault"
    for arg in "$@"; do
        if [ "$arg" = "$blocked" ]; then
            echo "history read failed" >&2
            exit 7
        fi
    done
fi
exec git "$@"
"#,
    );
    wait_until(
        "injected history read failure",
        Duration::from_secs(8),
        || {
            journal
                .status()
                .last_error
                .is_some_and(|why| why.contains("history read failed"))
        },
    );
    fault
}

fn checkpoint_after_recovery(journal: &JournalHandle, session: Session) {
    let (reply, result) = crossbeam_channel::bounded(1);
    journal
        .sender()
        .send(JournalEvent::Persist {
            session: Box::new(session),
            states: crate::projects::sound::SoundUpdate::Stored,
            checkpoint: Some(("Saved again".into(), Author::User)),
            reply,
        })
        .unwrap();
    result
        .recv_timeout(Duration::from_secs(8))
        .unwrap()
        .unwrap();
    assert!(
        journal
            .status()
            .checkpoints
            .iter()
            .any(|name| name == "Saved again")
    );
}

#[test]
fn recovering_history_replays_each_conductor_step_in_order() {
    for query in [
        "refs/tags/checkpoints/",
        "--glob=refs/kapellmeister/lines/*",
    ] {
        queue_conductor_steps(query, false);
    }
}

#[test]
fn recovering_history_rejects_an_unrelated_cursor_with_identical_files() {
    queue_conductor_steps("--glob=refs/kapellmeister/lines/*", true);
}

fn queue_conductor_steps(query: &str, change_head: bool) {
    if !have_git() {
        return;
    }
    let root = test_dir("git-resume-steps");
    let dir = root.join("project");
    let wait = Duration::from_secs(10);
    let journal = Journal::start_with(
        dir.clone(),
        JournalOpts {
            git_bin: root.join("returning-git"),
            ..Default::default()
        },
    );
    let (h, _ports, _) = conductor::spawn(Session::default(), Box::new(|_| true));
    h.attach_journal(journal.sender());
    h.open(Session::default(), Vec::new(), Author::Api, "Open")
        .recv_timeout(wait)
        .unwrap();
    let tempo = |bpm| {
        h.submit(tx_by(
            Author::User,
            "Tempo",
            vec![Command::SetTempo { bpm }],
        ))
        .recv_timeout(wait)
        .unwrap()
        .unwrap();
        h.view().current_step
    };
    let base = tempo(111.0);
    journal.flush(wait).unwrap();
    let file = dir.join("project.json");
    let disk_tempo = || {
        let project: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        project["tempo"]["bpm"].as_f64().unwrap()
    };
    assert_eq!(disk_tempo(), 111.0);
    let saved = std::fs::read(&file).unwrap();
    let fault = block_history_read(&root, &journal, query);
    let first = tempo(122.0);
    let last = tempo(133.0);
    assert!(
        journal
            .flush(wait)
            .unwrap_err()
            .contains("history read failed")
    );
    assert_eq!(std::fs::read(&file).unwrap(), saved);

    if change_head {
        // Even a step numbered like the newest queued edit is not the base we saved.
        git_out(
            &dir,
            &[
                "-c",
                "user.name=Writer",
                "-c",
                "user.email=w@x",
                "commit",
                "--allow-empty",
                "-qm",
                &format!("External change\n\nExternal change\n\nRevision: 70\nStep: {last}"),
            ],
        );
    }
    let head = git_out(&dir, &["rev-parse", "main"]);
    std::fs::remove_file(fault).unwrap();
    wait_until("history inspected again", wait, || {
        let status = journal.status();
        status.history_enabled
            || status
                .history_off_reason
                .is_some_and(|s| s.contains("Reopen"))
    });
    if change_head {
        assert!(!journal.status().history_enabled);
        assert_eq!(git_out(&dir, &["rev-parse", "main"]), head);
        assert_eq!(std::fs::read(&file).unwrap(), saved);
    } else {
        journal.flush(wait).unwrap();
        assert_eq!(disk_tempo(), 133.0);
        assert_eq!(git_out(&dir, &["rev-parse", "main~2"]), head);
        for (reference, id) in [("main~2", base), ("main~1", first), ("main", last)] {
            let message = git_out(&dir, &["log", "-1", "--format=%B", reference]);
            assert!(
                message.trim_end().ends_with(&format!("Step: {id}")),
                "{message}"
            );
        }
        checkpoint_after_recovery(&journal, h.view().session.clone());
        assert_eq!(
            git_out(
                &dir,
                &["rev-parse", "refs/tags/checkpoint/Saved%20again^{}"]
            ),
            git_out(&dir, &["rev-parse", "main"])
        );
        for (id, bpm) in [(first, 122.0), (last, 133.0)] {
            h.go_to(id).recv_timeout(wait).unwrap().unwrap();
            journal.flush(wait).unwrap();
            assert_eq!(disk_tempo(), bpm);
        }
    }
    journal.close(None, wait);
    let recovered = reopen_repo(&dir).unwrap().unwrap();
    assert_eq!(
        recovered.content.project.tempo.bpm,
        if change_head { 111.0 } else { 133.0 }
    );
    std::fs::remove_dir_all(root).unwrap();
}

// ─── tests/journal_tests.rs ───────────────────────────────────────────────────
// Git-backed project journal (src/projects/journal.rs): pure helpers,
// non-blocking conductor attachment, old/missing/failing git fallbacks,
// stall resilience, stopped-only git gc, and 50-kill crash recovery.

use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process_group};

use crate::command::{At, Author, Command, NoteSpec, Session, Transaction, apply_tx};
use crate::conductor::{self, Known};
use crate::engine::supervisor::SlotKey;
use crate::model::{ClipId, Performance, Role, TrackId};
use crate::projects::file::Content;
use crate::projects::folder::{Files, files};
use crate::projects::journal::{
    Journal, JournalEvent, JournalOpts, LARGE_STATE_BYTES, author_identity, commit_message,
    diff_non_local, git_supported, keep_state, merge_states, parse_commit_message,
    parse_git_version, reopen_repo, should_gc,
};

fn test_dir(tag: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "km-journal-test-{}-{tag}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn known_none() -> Known {
    Box::new(|_| false)
}

fn tx_by(author: Author, label: &str, cmds: Vec<Command>) -> Transaction {
    Transaction {
        author,
        label: label.into(),
        at: At::Now,
        cmds,
    }
}

fn git_out(repo: &Path, args: &[&str]) -> String {
    let out = ProcessCommand::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    path
}

#[test]
fn pure_journal_helpers_cover_versions_identities_messages_gc_and_states() {
    assert_eq!(parse_git_version("git version 2.56.1\n"), Some((2, 56)));
    assert_eq!(
        parse_git_version("git version 2.36.0.windows.1"),
        Some((2, 36))
    );
    assert_eq!(parse_git_version("not git"), None);
    assert!(!git_supported((2, 35)));
    assert!(git_supported((2, 36)));
    assert!(git_supported((2, 56)));

    assert_eq!(
        author_identity(&Author::User),
        ("You".into(), "you@kapellmeister.invalid".into())
    );
    assert_eq!(
        author_identity(&Author::Agent("Producer".into())),
        (
            "Producer".into(),
            "producer@agents.kapellmeister.invalid".into()
        )
    );
    assert_eq!(
        author_identity(&Author::Agent("Lead Synth".into())),
        (
            "Lead Synth".into(),
            "lead-synth@agents.kapellmeister.invalid".into()
        )
    );
    assert_eq!(author_identity(&Author::Api).1, "api@kapellmeister.invalid");
    assert_eq!(author_identity(&Author::Mcp).1, "mcp@kapellmeister.invalid");
    assert_eq!(author_identity(&Author::Osc).1, "osc@kapellmeister.invalid");

    let msg = commit_message(
        "Add track",
        &["Added track Drums".into(), "Set tempo 128".into()],
        42,
    );
    assert_eq!(
        parse_commit_message(&msg),
        Some((
            "Add track".into(),
            vec!["Added track Drums".into(), "Set tempo 128".into()],
            42
        ))
    );
    assert_eq!(
        parse_commit_message(&commit_message("Undo", &[], 7)),
        Some(("Undo".into(), Vec::new(), 7))
    );

    assert!(!should_gc(true, 500, 500));
    assert!(!should_gc(false, 499, 500));
    assert!(should_gc(false, 500, 500));
    assert!(!should_gc(false, 100, 0));

    assert!(keep_state(LARGE_STATE_BYTES, false));
    assert!(!keep_state(LARGE_STATE_BYTES + 1, false));
    assert!(keep_state(LARGE_STATE_BYTES + 1, true));

    let s1 = merge_states(
        &[],
        SlotKey::Instrument { track: TrackId(0) },
        "k:a",
        b"one",
    );
    let s2 = merge_states(
        &s1,
        SlotKey::Instrument { track: TrackId(0) },
        "k:a",
        b"two",
    );
    assert_eq!(s2.len(), 1);
    assert_eq!(s2[0].2, b"two");

    let mut prev = Files::new();
    prev.insert("project.json".into(), b"a".to_vec());
    prev.insert("local/performance.json".into(), b"p1".to_vec());
    let mut next = Files::new();
    next.insert("project.json".into(), b"b".to_vec());
    next.insert("local/performance.json".into(), b"p2".to_vec());
    let diff = diff_non_local(&prev, &next);
    assert_eq!(diff.writes, vec![("project.json".into(), b"b".to_vec())]);
    assert!(diff.removals.is_empty());
}

#[test]
fn conductor_commits_edits_undo_redo_and_open_with_synthetic_authors() {
    let dir = test_dir("conductor");
    let journal = Journal::start(dir.clone());
    let (handle, _ports, _thread) = conductor::spawn(Session::default(), known_none());
    handle.attach_journal(journal.sender());

    let done1 = handle
        .submit(tx_by(
            Author::User,
            "Add Drums",
            vec![Command::AddTrack {
                name: "Drums".into(),
                role: Some(Role::Drums),
            }],
        ))
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    assert_eq!(done1.rev, 1);

    let done2 = handle
        .submit(tx_by(
            Author::Agent("Producer".into()),
            "Producer pattern",
            vec![Command::AddClip {
                track: TrackId(0),
                name: Some("Beat".into()),
                bars: Some(1),
                notes: Some(vec![NoteSpec {
                    start: 0,
                    len: 240,
                    pitch: 36,
                    vel: Some(100),
                    prob: None,
                    ratchet: None,
                    cond: None,
                }]),
                launch: None,
            }],
        ))
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    assert_eq!(done2.rev, 2);

    assert_eq!(
        handle.undo().recv_timeout(Duration::from_secs(5)).unwrap(),
        Some("Producer pattern".into())
    );
    assert_eq!(
        handle.redo().recv_timeout(Duration::from_secs(5)).unwrap(),
        Some("Producer pattern".into())
    );

    let mut fresh_session = Session::default();
    let tx = tx_by(Author::Api, "Tempo", vec![Command::SetTempo { bpm: 135.0 }]);
    fresh_session = apply_tx(fresh_session, &tx, 0).unwrap().session;
    let rev = handle
        .open(fresh_session, Vec::new(), Author::User, "Open another")
        .recv_timeout(Duration::from_secs(5))
        .unwrap();

    journal.flush(Duration::from_secs(5)).unwrap();
    let st = journal.status();
    assert!(st.history_enabled);
    assert_eq!(st.last_error, None);
    assert_eq!(st.committed, 5);

    let log = git_out(&dir, &["log", "--format=%an <%ae> | %s"]);
    let rows: Vec<&str> = log.lines().collect();
    assert_eq!(rows.len(), 5, "{log}");
    assert_eq!(rows[0], "You <you@kapellmeister.invalid> | Open another");
    assert_eq!(
        rows[1],
        "You <you@kapellmeister.invalid> | redo Producer pattern"
    );
    assert_eq!(
        rows[2],
        "You <you@kapellmeister.invalid> | undo Producer pattern"
    );
    assert_eq!(
        rows[3],
        "Producer <producer@agents.kapellmeister.invalid> | Producer pattern"
    );
    assert_eq!(rows[4], "You <you@kapellmeister.invalid> | Add Drums");

    let tracked = git_out(&dir, &["ls-files"]);
    assert!(!tracked.lines().any(|p| p.starts_with("local/")));

    journal.close(Vec::new(), Duration::from_secs(5));
    let reopened = reopen_repo(&dir).unwrap().unwrap();
    assert_eq!(reopened.rev, rev);
    assert_eq!(reopened.content.project.tempo.bpm, 135.0);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn missing_or_old_git_writes_folder_with_history_off() {
    let dir_missing = test_dir("no-git");
    let j1 = Journal::start_with(
        dir_missing.clone(),
        JournalOpts {
            git_bin: dir_missing.join("no-such-git"),
            ..JournalOpts::default()
        },
    );
    assert!(!j1.status().history_enabled);
    assert!(j1.status().history_off_reason.is_some());

    let (h1, _p1, _t1) = conductor::spawn(Session::default(), known_none());
    h1.attach_journal(j1.sender());
    h1.submit(tx_by(
        Author::User,
        "Tempo",
        vec![Command::SetTempo { bpm: 142.0 }],
    ))
    .recv_timeout(Duration::from_secs(5))
    .unwrap()
    .unwrap();
    j1.flush(Duration::from_secs(5)).unwrap();
    assert!(dir_missing.join("kapellmeister.json").exists());
    assert!(dir_missing.join("project.json").exists());
    assert!(!dir_missing.join(".git").exists());
    j1.close(Vec::new(), Duration::from_secs(5));
    let rec = reopen_repo(&dir_missing).unwrap().unwrap();
    assert_eq!(rec.content.project.tempo.bpm, 142.0);
    let _ = std::fs::remove_dir_all(dir_missing);

    let dir_old = test_dir("old-git");
    let fake_old = write_script(
        &dir_old,
        "fake-old-git",
        "#!/bin/sh\necho 'git version 2.30.0'\n",
    );
    let repo_old = dir_old.join("repo");
    let j2 = Journal::start_with(
        repo_old.clone(),
        JournalOpts {
            git_bin: fake_old,
            ..JournalOpts::default()
        },
    );
    let st = j2.status();
    assert!(!st.history_enabled);
    assert_eq!(st.git_version, Some((2, 30)));
    assert!(st.history_off_reason.unwrap().contains("2.30"));
    let (h2, _p2, _t2) = conductor::spawn(Session::default(), known_none());
    h2.attach_journal(j2.sender());
    h2.submit(tx_by(
        Author::User,
        "Add",
        vec![Command::AddTrack {
            name: "Lead".into(),
            role: Some(Role::Lead),
        }],
    ))
    .recv_timeout(Duration::from_secs(5))
    .unwrap()
    .unwrap();
    j2.flush(Duration::from_secs(5)).unwrap();
    assert!(repo_old.join("tracks/0/track.json").exists());
    j2.close(Vec::new(), Duration::from_secs(5));
    let _ = std::fs::remove_dir_all(dir_old);
}

#[test]
fn failing_git_reports_error_and_leaves_conductor_undo_working() {
    let dir = test_dir("fail-git");
    let flag = dir.join("fail");
    std::fs::write(&flag, b"1").unwrap();
    let fail_git = write_script(
        &dir,
        "fail-git",
        &format!(
            "#!/bin/sh
if [ \"$1\" = \"--version\" ]; then
  echo 'git version 2.56.1'
  exit 0
fi
if [ -f '{}' ]; then
  for arg in \"$@\"; do
    if [ \"$arg\" = \"commit-tree\" ]; then
      echo 'fatal: write error: No space left on device' >&2
      exit 1
    fi
  done
fi
exec git \"$@\"
",
            flag.display()
        ),
    );
    let repo = dir.join("repo");
    let journal = Journal::start_with(
        repo.clone(),
        JournalOpts {
            git_bin: fail_git,
            ..JournalOpts::default()
        },
    );
    let (handle, _ports, _thread) = conductor::spawn(Session::default(), known_none());
    handle.attach_journal(journal.sender());

    handle
        .submit(tx_by(
            Author::User,
            "Tempo 1",
            vec![Command::SetTempo { bpm: 133.0 }],
        ))
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    handle
        .submit(tx_by(
            Author::User,
            "Tempo 2",
            vec![Command::SetTempo { bpm: 144.0 }],
        ))
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();

    let flush_err = journal.flush(Duration::from_secs(5)).unwrap_err();
    assert!(flush_err.contains("No space left on device"), "{flush_err}");
    assert!(
        journal
            .status()
            .last_error
            .unwrap()
            .contains("No space left on device")
    );
    assert_eq!(handle.view().session.project.tempo.bpm, 144.0);
    // Clear the transient failure and undo back to 133.0: disk and HEAD catch up.
    std::fs::remove_file(&flag).unwrap();
    assert_eq!(
        handle.undo().recv_timeout(Duration::from_secs(5)).unwrap(),
        Some("Tempo 2".into())
    );
    assert_eq!(handle.view().session.project.tempo.bpm, 133.0);
    journal.flush(Duration::from_secs(5)).unwrap();
    assert_eq!(journal.status().last_error, None);

    journal.close(Vec::new(), Duration::from_secs(5));
    let rec = reopen_repo(&repo).unwrap().unwrap();
    assert_eq!(rec.content.project.tempo.bpm, 133.0);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn stalled_journal_never_blocks_conductor_or_drops_commits() {
    let dir = test_dir("stall");
    let slow_git = write_script(
        &dir,
        "slow-git",
        "#!/bin/sh
if [ \"$1\" = \"--version\" ]; then
  echo 'git version 2.56.1'
  exit 0
fi
for arg in \"$@\"; do
  if [ \"$arg\" = \"commit-tree\" ]; then
    sleep 0.15
  fi
done
exec git \"$@\"
",
    );
    let repo = dir.join("repo");
    let journal = Journal::start_with(
        repo.clone(),
        JournalOpts {
            git_bin: slow_git,
            ..JournalOpts::default()
        },
    );
    let (handle, _ports, _thread) = conductor::spawn(Session::default(), known_none());
    handle.attach_journal(journal.sender());

    let started = Instant::now();
    for step in 0..10 {
        handle
            .submit(tx_by(
                Author::User,
                &format!("Tempo {step}"),
                vec![Command::SetTempo {
                    bpm: 100.0 + f64::from(step),
                }],
            ))
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
    }
    assert_eq!(
        handle.undo().recv_timeout(Duration::from_secs(5)).unwrap(),
        Some("Tempo 9".into())
    );
    assert_eq!(
        handle.redo().recv_timeout(Duration::from_secs(5)).unwrap(),
        Some("Tempo 9".into())
    );
    // 12 commits * 150 ms = 1.8 s on the journal thread; conductor stays instant.
    assert!(
        started.elapsed() < Duration::from_millis(250),
        "conductor waited {:?} on a stalled journal",
        started.elapsed()
    );

    journal.flush(Duration::from_secs(15)).unwrap();
    assert_eq!(journal.status().committed, 12);
    let count = git_out(&repo, &["rev-list", "--count", "HEAD"]);
    assert_eq!(count.trim(), "12");

    journal.close(Vec::new(), Duration::from_secs(5));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn gc_runs_only_while_stopped_never_while_playing() {
    let dir = test_dir("gc-stopped");
    let journal = Journal::start_with(
        dir.clone(),
        JournalOpts {
            gc_threshold: 4,
            ..JournalOpts::default()
        },
    );
    let (handle, _ports, _thread) = conductor::spawn(Session::default(), known_none());
    handle.attach_journal(journal.sender());

    handle
        .submit(tx_by(Author::User, "Play", vec![Command::Play]))
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    for i in 0..6 {
        handle
            .submit(tx_by(
                Author::User,
                &format!("Edit {i}"),
                vec![Command::SetTempo {
                    bpm: 110.0 + f64::from(i),
                }],
            ))
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
    }
    journal.flush(Duration::from_secs(5)).unwrap();
    assert_eq!(journal.status().commits_since_gc, 6);
    let stats_playing = git_out(&dir, &["count-objects", "-v"]);
    assert!(
        stats_playing.contains("in-pack: 0"),
        "gc ran while playing:\n{stats_playing}"
    );

    handle
        .submit(tx_by(Author::User, "Stop", vec![Command::Stop]))
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    journal.flush(Duration::from_secs(10)).unwrap();
    assert_eq!(journal.status().commits_since_gc, 0);
    let stats_stopped = git_out(&dir, &["count-objects", "-v"]);
    assert!(
        stats_stopped.contains("count: 0"),
        "expected gc after stop:\n{stats_stopped}"
    );
    handle
        .submit(tx_by(
            Author::User,
            "Post stop",
            vec![Command::SetTempo { bpm: 125.0 }],
        ))
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    journal.flush(Duration::from_secs(5)).unwrap();
    assert_eq!(journal.status().commits_since_gc, 1);

    journal.close(Vec::new(), Duration::from_secs(5));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn large_states_above_one_mib_wait_for_checkpoint_and_close() {
    let dir = test_dir("large-state");
    let journal = Journal::start(dir.clone());
    let (handle, _ports, _thread) = conductor::spawn(Session::default(), known_none());
    handle.attach_journal(journal.sender());

    handle
        .submit(tx_by(
            Author::User,
            "Add track",
            vec![Command::AddTrack {
                name: "Big".into(),
                role: Some(Role::Pad),
            }],
        ))
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();

    let big_blob = vec![0xABu8; LARGE_STATE_BYTES + 64];
    let slot = SlotKey::Instrument { track: TrackId(0) };
    journal
        .sender()
        .send(JournalEvent::SlotState {
            rev: 1,
            slot,
            plugin: "clap:big.pad".into(),
            bytes: big_blob.clone(),
            force: false,
        })
        .unwrap();
    journal.flush(Duration::from_secs(5)).unwrap();
    assert!(!dir.join("states/instrument-0.state").exists());
    assert_eq!(journal.status().committed, 1);

    // Put the instrument on the track so `kept()` keeps the state at checkpoint.
    let mut s = handle.view().session.clone();
    let mut track = (*s.project.tracks[0]).clone();
    track.instrument = Some(crate::model::Instrument {
        plugin: "clap:big.pad".into(),
        params: Default::default(),
    });
    s.project.tracks[0] = std::sync::Arc::new(track);
    let rev = handle
        .open(s.clone(), Vec::new(), Author::User, "With instrument")
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    journal
        .sender()
        .send(JournalEvent::Checkpoint {
            rev,
            label: "Checkpoint big".into(),
            session: s,
            states: vec![(slot, "clap:big.pad".into(), big_blob.clone())],
        })
        .unwrap();
    journal.flush(Duration::from_secs(5)).unwrap();
    assert_eq!(
        std::fs::read(dir.join("states/instrument-0.state")).unwrap(),
        big_blob
    );

    journal.close(Vec::new(), Duration::from_secs(5));
    let _ = std::fs::remove_dir_all(dir);
}

fn deterministic_sessions(count: usize) -> Vec<Session> {
    let mut out = Vec::with_capacity(count);
    let mut s = Session::default();
    let setup = tx_by(
        Author::User,
        "Track 0",
        vec![
            Command::AddTrack {
                name: "Drums".into(),
                role: Some(Role::Drums),
            },
            Command::AddClip {
                track: TrackId(0),
                name: Some("Loop".into()),
                bars: Some(2),
                notes: Some(vec![NoteSpec {
                    start: 0,
                    len: 240,
                    pitch: 36,
                    vel: Some(110),
                    prob: None,
                    ratchet: None,
                    cond: None,
                }]),
                launch: None,
            },
        ],
    );
    s = apply_tx(s, &setup, 0).unwrap().session;
    out.push(s.clone());

    for idx in 1..count {
        let tx = match idx % 4 {
            0 => tx_by(
                Author::Agent("Producer".into()),
                &format!("Tempo {idx}"),
                vec![Command::SetTempo {
                    bpm: 100.0 + ((idx % 40) as f64),
                }],
            ),
            1 => tx_by(
                Author::User,
                &format!("Brief {idx}"),
                vec![Command::SetBrief {
                    text: format!("Section step {idx}"),
                }],
            ),
            2 => tx_by(
                Author::User,
                &format!("Note {idx}"),
                vec![Command::AddNotes {
                    clip: ClipId(1),
                    notes: vec![NoteSpec {
                        start: ((idx % 8) as u32) * 240,
                        len: 180,
                        pitch: 36 + ((idx % 24) as u8),
                        vel: Some(80),
                        prob: None,
                        ratchet: None,
                        cond: None,
                    }],
                }],
            ),
            _ => tx_by(
                Author::User,
                &format!("Rename {idx}"),
                vec![Command::RenameClip {
                    clip: ClipId(1),
                    name: format!("Loop {idx}"),
                }],
            ),
        };
        s = apply_tx(s, &tx, 0).unwrap().session;
        out.push(s.clone());
    }
    out
}

fn run_crash_child(repo: &str) {
    let dir = PathBuf::from(repo);
    let journal = Journal::start(dir);
    let start_idx = journal.recovered().map_or(0, |rec| rec.rev as usize);
    let sessions = deterministic_sessions(300);
    let tx = journal.sender();
    for (idx, session) in sessions.into_iter().enumerate().skip(start_idx) {
        let rev = (idx + 1) as u64;
        let _ = tx.send(JournalEvent::Landed {
            session,
            entry: crate::command::digest::LogEntry {
                rev,
                author: Author::User,
                label: format!("Step {rev}"),
                lines: vec![format!("Step {rev}")],
            },
            opened: None,
        });
        // Small trickle after the first burst so kills catch both mid-commit and idle moments.
        if idx > start_idx + 2 {
            std::thread::sleep(Duration::from_millis(8));
        }
    }
    let _ = journal.flush(Duration::from_secs(5));
    journal.close(Vec::new(), Duration::from_secs(5));
}

#[test]
fn reopens_cleanly_to_a_prefix_after_50_kills() {
    if let Ok(repo) = std::env::var("KM_G1_CRASH_REPO") {
        run_crash_child(&repo);
        return;
    }

    let dir = test_dir("50-kills");
    let sessions = deterministic_sessions(300);
    let expected: Vec<Content> = sessions
        .iter()
        .map(|s| Content::of(&s.project, &Performance::default(), Vec::new()))
        .collect();
    let exe = std::env::current_exe().unwrap();
    let mut last_rev = 0usize;

    for crash in 0..50 {
        let mut child = unsafe {
            ProcessCommand::new(&exe)
                .args([
                    "--exact",
                    "tests::journal_tests::reopens_cleanly_to_a_prefix_after_50_kills",
                    "--quiet",
                ])
                .env("KM_G1_CRASH_REPO", &dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .pre_exec(|| {
                    // Own process group so SIGKILL hits both Rust and any in-flight `git` child.
                    let _ = rustix::process::setsid();
                    Ok(())
                })
                .spawn()
                .unwrap()
        };

        let wait_ms = 25 + ((crash * 7) % 45) as u64;
        std::thread::sleep(Duration::from_millis(wait_ms));
        if let Some(pgid) = Pid::from_raw(child.id() as i32) {
            let _ = kill_process_group(pgid, Signal::KILL);
        }
        let _ = child.kill();
        let _ = child.wait();

        let recovered = reopen_repo(&dir)
            .unwrap_or_else(|why| panic!("crash #{crash} left unrecoverable repo: {why}"));
        if let Some(rec) = recovered {
            let rev = rec.rev as usize;
            assert!(
                rev >= last_rev && rev >= 1 && rev <= expected.len(),
                "crash #{crash}: rev {rev} moved backwards from {last_rev}"
            );
            assert_eq!(
                rec.content,
                expected[rev - 1],
                "crash #{crash} reopened torn project at rev {rev}"
            );
            last_rev = rev;
        }
    }

    assert!(
        last_rev >= 10,
        "expected progress across 50 kills, reached rev {last_rev}"
    );
    let fsck = git_out(&dir, &["fsck", "--strict", "--no-progress"]);
    assert!(!fsck.contains("error"), "{fsck}");

    // Confirm a resumed Journal continues cleanly on the post-crash repo.
    let resumed = Journal::start(dir.clone());
    assert_eq!(resumed.recovered().map(|r| r.rev as usize), Some(last_rev));
    let next_idx = last_rev;
    resumed
        .sender()
        .send(JournalEvent::Landed {
            session: sessions[next_idx].clone(),
            entry: crate::command::digest::LogEntry {
                rev: (next_idx + 1) as u64,
                author: Author::User,
                label: "Post crash".into(),
                lines: vec!["Post crash".into()],
            },
            opened: None,
        })
        .unwrap();
    resumed.flush(Duration::from_secs(5)).unwrap();
    assert_eq!(resumed.status().last_error, None);
    resumed.close(Vec::new(), Duration::from_secs(5));

    let final_rec = reopen_repo(&dir).unwrap().unwrap();
    assert_eq!(final_rec.rev as usize, next_idx + 1);
    assert_eq!(final_rec.content, expected[next_idx]);
    let _ = files(&final_rec.content).unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

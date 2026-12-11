// ─── tests/journal_tests.rs ───────────────────────────────────────────────────
// Git-backed project journal (src/projects/journal.rs, src/projects/git.rs):
// pure helpers, non-blocking conductor attachment, old/missing/failing git
// fallbacks, stall resilience, gc by loose objects, large plugin states and
// folded backlogs.  Safety tests: journal_safety_tests.rs; kills:
// journal_crash_tests.rs.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command as ProcessCommand;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::command::digest::LogEntry;
use crate::command::{At, Author, Command, NoteSpec, Session, Transaction, apply_tx};
use crate::conductor::{self, Known};
use crate::engine::supervisor::{Seed, SlotKey};
use crate::model::{Role, TrackId};
use crate::projects::folder::Files;
use crate::projects::git::{
    COMMITTER, env, git_supported, parse_batch, parse_git_version, parse_ls_tree,
};
use crate::projects::journal::{
    Journal, JournalEvent, JournalOpts, LARGE_STATE_BYTES, author_identity, commit_message,
    diff_non_local, fold_entries, keep_state, parse_commit_message, pick_states, reopen_repo,
    should_gc,
};

pub(super) fn test_dir(tag: &str) -> PathBuf {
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

/// Whether a `git` binary runs; a test that needs one skips without it.
pub(super) fn have_git() -> bool {
    let ok = ProcessCommand::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success());
    if !ok {
        eprintln!("skipped: no git binary found");
    }
    ok
}

pub(super) fn known_none() -> Known {
    Box::new(|_| false)
}

pub(super) fn tx_by(author: Author, label: &str, cmds: Vec<Command>) -> Transaction {
    Transaction {
        author,
        label: label.into(),
        at: At::Now,
        cmds,
    }
}

/// A git call in the repository at `repo` and nowhere else, whatever this
/// process's environment holds.
fn git_call(repo: &Path, args: &[&str]) -> std::process::Output {
    let mut cmd = ProcessCommand::new("git");
    cmd.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    cmd.envs(env(repo))
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap()
}

pub(super) fn git_out(repo: &Path, args: &[&str]) -> String {
    let out = git_call(repo, args);
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Whether `git args` succeeds in `repo`.
pub(super) fn git_ok(repo: &Path, args: &[&str]) -> bool {
    git_call(repo, args).status.success()
}

pub(super) fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    path
}

/// Wait up to `limit` for `ok`.
pub(super) fn wait_until(what: &str, limit: Duration, ok: impl Fn() -> bool) {
    let until = Instant::now() + limit;
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(super) fn landed(session: Session, rev: u64, label: &str) -> JournalEvent {
    JournalEvent::Landed {
        session: Box::new(session),
        entry: LogEntry {
            rev,
            author: Author::User,
            label: label.into(),
            lines: vec![label.into()],
        },
        opened: None,
        restored: false,
    }
}

fn seed(track: u32, plugin: &str, bytes: Vec<u8>) -> Seed {
    (
        SlotKey::Instrument {
            track: TrackId(track),
        },
        plugin.into(),
        bytes,
    )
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

    // gc counts loose objects, only while stopped.
    assert!(!should_gc(true, 5000, 2000));
    assert!(!should_gc(false, 1999, 2000));
    assert!(should_gc(false, 2000, 2000));
    assert!(!should_gc(false, 100, 0));

    assert!(keep_state(LARGE_STATE_BYTES, false));
    assert!(!keep_state(LARGE_STATE_BYTES + 1, false));
    assert!(keep_state(LARGE_STATE_BYTES + 1, true));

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
fn large_states_lag_until_a_checkpoint_and_small_ones_never_do() {
    let big = vec![1u8; LARGE_STATE_BYTES + 1];
    let bigger = vec![2u8; LARGE_STATE_BYTES + 2];
    let committed = vec![seed(0, "k:a", big.clone()), seed(1, "k:b", b"old".to_vec())];
    let known = vec![
        seed(0, "k:a", bigger.clone()),
        seed(1, "k:b", b"new".to_vec()),
        seed(2, "k:c", big.clone()),
    ];
    // A large change waits; a new large one has nothing to wait with.
    assert_eq!(
        pick_states(&committed, &known, false),
        vec![seed(0, "k:a", big.clone()), seed(1, "k:b", b"new".to_vec())]
    );
    assert_eq!(pick_states(&committed, &known, true), known);
    // Another plugin in the slot does not keep the old one's bytes.
    let other = vec![seed(0, "k:z", bigger)];
    assert!(pick_states(&committed, &other, false).is_empty());
}

#[test]
fn folded_edits_list_every_label_revision_and_author() {
    let entry = |rev, author: Author, label: &str| LogEntry {
        rev,
        author,
        label: label.into(),
        lines: vec![label.into()],
    };
    let same = fold_entries(&[
        entry(4, Author::Agent("Bass".into()), "Line"),
        entry(5, Author::Agent("Bass".into()), "Fill"),
    ]);
    assert_eq!(same.rev, 5);
    assert_eq!(same.author, Author::Agent("Bass".into()));
    assert_eq!(same.label, "2 changes, revisions 4 to 5");
    assert_eq!(same.lines, ["4: Line (Bass)", "5: Fill (Bass)"]);
    let mixed = fold_entries(&[entry(1, Author::Api, "A"), entry(2, Author::Mcp, "B")]);
    assert_eq!(mixed.author, Author::User);
    assert_eq!(mixed.lines, ["1: A (API)", "2: B (MCP)"]);
}

#[test]
fn every_git_call_names_the_journal_repository_and_a_synthetic_identity() {
    let dir = Path::new("/data/journal");
    let vars = env(dir);
    let get = |name: &str| {
        vars.iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.to_string_lossy().into_owned())
    };
    assert_eq!(get("GIT_DIR").as_deref(), Some("/data/journal/.git"));
    assert_eq!(get("GIT_WORK_TREE").as_deref(), Some("/data/journal"));
    assert_eq!(get("GIT_CONFIG_GLOBAL").as_deref(), Some("/dev/null"));
    assert_eq!(get("GIT_COMMITTER_NAME").as_deref(), Some(COMMITTER.0));
    assert_eq!(get("GIT_AUTHOR_EMAIL").as_deref(), Some(COMMITTER.1));
    for gone in [
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
    ] {
        assert_eq!(get(gone), None, "{gone}");
    }
}

#[test]
fn git_listings_parse_and_a_cut_batch_is_refused() {
    let listing = b"100644 blob aaaa\tproject.json\x00100644 blob bbbb\ttracks/0/track.json\x00";
    let entries = parse_ls_tree(listing).unwrap();
    assert_eq!(
        entries,
        [
            ("aaaa".to_string(), "project.json".to_string()),
            ("bbbb".to_string(), "tracks/0/track.json".to_string())
        ]
    );
    let batch = b"aaaa blob 2\nhi\nbbbb blob 3\nabc\n";
    let paths = vec!["a".to_string(), "b".to_string()];
    let files = parse_batch(batch, paths.clone()).unwrap();
    assert_eq!(files["a"], b"hi");
    assert_eq!(files["b"], b"abc");
    assert!(parse_batch(&batch[..20], paths.clone()).is_err());
    assert!(parse_batch(b"aaaa missing\n", paths).is_err());
}

#[test]
fn conductor_commits_edits_undo_redo_and_open_with_synthetic_authors() {
    if !have_git() {
        return;
    }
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

    handle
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

    let log = git_out(&dir, &["log", "--format=%an <%ae> %cn | %s"]);
    let rows: Vec<&str> = log.lines().collect();
    assert_eq!(rows.len(), 5, "{log}");
    assert_eq!(
        rows[0],
        "You <you@kapellmeister.invalid> Kapellmeister | Open another"
    );
    assert_eq!(
        rows[1],
        "You <you@kapellmeister.invalid> Kapellmeister | redo Producer pattern"
    );
    assert_eq!(
        rows[3],
        "Producer <producer@agents.kapellmeister.invalid> Kapellmeister | Producer pattern"
    );
    assert_eq!(
        rows[4],
        "You <you@kapellmeister.invalid> Kapellmeister | Add Drums"
    );

    let tracked = git_out(&dir, &["ls-files"]);
    assert!(!tracked.lines().any(|p| p.starts_with("local/")));

    journal.close(None, Duration::from_secs(5));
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
    assert!(!j1.status().history_enabled);
    assert!(j1.status().history_off_reason.is_some());
    assert!(dir_missing.join("kapellmeister.json").exists());
    assert!(dir_missing.join("project.json").exists());
    assert!(!dir_missing.join(".git").exists());
    j1.close(None, Duration::from_secs(5));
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
    let st = j2.status();
    assert!(!st.history_enabled);
    assert_eq!(st.git_version, Some((2, 30)));
    assert!(st.history_off_reason.unwrap().contains("2.30"));
    assert!(repo_old.join("tracks/0/track.json").exists());
    j2.close(None, Duration::from_secs(5));
    let _ = std::fs::remove_dir_all(dir_old);
}

#[test]
fn failing_git_reports_error_and_leaves_conductor_undo_working() {
    if !have_git() {
        return;
    }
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

    for (label, bpm) in [("Tempo 1", 133.0), ("Tempo 2", 144.0)] {
        handle
            .submit(tx_by(Author::User, label, vec![Command::SetTempo { bpm }]))
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
    }

    let flush_err = journal.flush(Duration::from_secs(5)).unwrap_err();
    assert!(flush_err.contains("No space left on device"), "{flush_err}");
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

    journal.close(None, Duration::from_secs(5));
    let rec = reopen_repo(&repo).unwrap().unwrap();
    assert_eq!(rec.content.project.tempo.bpm, 133.0);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn stalled_journal_never_blocks_conductor_or_drops_commits() {
    if !have_git() {
        return;
    }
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

    journal.close(None, Duration::from_secs(5));
    let _ = std::fs::remove_dir_all(dir);
}

pub(super) fn tempo_sessions(count: usize) -> Vec<Session> {
    let mut s = Session::default();
    (0..count)
        .map(|i| {
            let bpm = 60.0 + (i % 100) as f64 + (i / 100) as f64 * 0.5;
            let tx = tx_by(Author::User, "Tempo", vec![Command::SetTempo { bpm }]);
            s = apply_tx(s.clone(), &tx, 0).unwrap().session;
            s.clone()
        })
        .collect()
}

#[test]
fn gc_counts_loose_objects_runs_only_stopped_and_also_in_a_short_session() {
    if !have_git() {
        return;
    }
    let dir = test_dir("gc-stopped");
    let opts = JournalOpts {
        gc_threshold: 10,
        ..JournalOpts::default()
    };
    let journal = Journal::start_with(dir.clone(), opts.clone());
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
    let stats_playing = git_out(&dir, &["count-objects", "-v"]);
    assert!(
        stats_playing.contains("in-pack: 0"),
        "gc ran while playing:\n{stats_playing}"
    );
    journal.close(None, Duration::from_secs(5));

    // A new, short session: nothing to commit, but the loose objects pack
    // once it is idle and stopped.
    let short = Journal::start_with(dir.clone(), opts);
    short.flush(Duration::from_secs(10)).unwrap();
    wait_until("gc after start", Duration::from_secs(10), || {
        short.status().loose_objects == 0
            && git_out(&dir, &["count-objects", "-v"]).contains("count: 0")
    });
    // One commit is under the threshold: it stays loose.
    let last = tempo_sessions(1).remove(0);
    short.sender().send(landed(last, 100, "Post stop")).unwrap();
    short.flush(Duration::from_secs(5)).unwrap();
    wait_until("loose objects counted", Duration::from_secs(5), || {
        short.status().loose_objects > 0
    });
    let loose = short.status().loose_objects;
    assert!(loose < 10, "{loose}");
    short.close(None, Duration::from_secs(5));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_running_gc_makes_way_for_the_next_event() {
    if !have_git() {
        return;
    }
    let dir = test_dir("gc-yield");
    let started = dir.join("gc-started");
    let slow_gc = write_script(
        &dir,
        "slow-gc-git",
        &format!(
            "#!/bin/sh
for arg in \"$@\"; do
  if [ \"$arg\" = \"gc\" ]; then
    touch '{}'
    exec sleep 30
  fi
done
exec git \"$@\"
",
            started.display()
        ),
    );
    let repo = dir.join("repo");
    let journal = Journal::start_with(
        repo.clone(),
        JournalOpts {
            git_bin: slow_gc,
            gc_threshold: 1,
            ..JournalOpts::default()
        },
    );
    let sessions = tempo_sessions(2);
    let tx = journal.sender();
    tx.send(landed(sessions[0].clone(), 1, "One")).unwrap();
    wait_until("gc to start", Duration::from_secs(10), || started.exists());
    // Play starts: gc stops for it at once.
    let asked = Instant::now();
    tx.send(JournalEvent::Transport { playing: true }).unwrap();
    tx.send(landed(sessions[1].clone(), 2, "Two")).unwrap();
    journal.flush(Duration::from_secs(5)).unwrap();
    assert!(
        asked.elapsed() < Duration::from_secs(2),
        "gc held the journal for {:?}",
        asked.elapsed()
    );
    assert_eq!(journal.status().committed, 2);
    assert!(journal.status().loose_objects > 0);
    journal.close(None, Duration::from_secs(5));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_backlog_folds_into_one_commit_listing_every_change() {
    if !have_git() {
        return;
    }
    let dir = test_dir("fold");
    let slow_git = write_script(
        &dir,
        "slow-git",
        "#!/bin/sh
for arg in \"$@\"; do
  if [ \"$arg\" = \"commit-tree\" ]; then
    sleep 0.5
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
    let sessions = tempo_sessions(600);
    let tx = journal.sender();
    for (i, session) in sessions.iter().enumerate() {
        let rev = i as u64 + 1;
        tx.send(landed(session.clone(), rev, &format!("Step {rev}")))
            .unwrap();
    }
    journal.flush(Duration::from_secs(60)).unwrap();
    let commits: usize = git_out(&repo, &["rev-list", "--count", "HEAD"])
        .trim()
        .parse()
        .unwrap();
    assert!(commits < 20, "{commits} commits for a backlog");
    let msg = git_out(&repo, &["log", "-1", "--format=%B"]);
    let (label, lines, rev) = parse_commit_message(&msg).unwrap();
    assert_eq!(rev, 600);
    assert!(label.ends_with("to 600"), "{label}");
    assert_eq!(lines.last().unwrap(), "600: Step 600 (You)");
    journal.close(None, Duration::from_secs(5));
    let rec = reopen_repo(&repo).unwrap().unwrap();
    assert_eq!(
        rec.content.project.tempo.bpm,
        sessions[599].project.tempo.bpm
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// The plugin states a fake engine knows, the count of their changes, and
/// how often the journal asked.
struct FakeEngine {
    states: Arc<Mutex<Vec<Seed>>>,
    changes: Arc<AtomicU64>,
    asked: Arc<AtomicU64>,
}

impl FakeEngine {
    fn attach(journal: &crate::projects::journal::JournalHandle) -> FakeEngine {
        let engine = FakeEngine {
            states: Arc::default(),
            changes: Arc::default(),
            asked: Arc::default(),
        };
        let (states, changes, asked) = (
            engine.states.clone(),
            engine.changes.clone(),
            engine.asked.clone(),
        );
        journal.engine(
            Arc::new(move |_, _| {
                asked.fetch_add(1, Ordering::AcqRel);
                Ok(states.lock().unwrap().clone())
            }),
            Arc::new(move || changes.load(Ordering::Acquire)),
        );
        engine
    }

    /// A plugin's state changes; returns once the journal has read it.
    fn change(&self, states: Vec<Seed>) {
        *self.states.lock().unwrap() = states;
        let asked = self.asked.load(Ordering::Acquire);
        self.changes.fetch_add(1, Ordering::AcqRel);
        wait_until(
            "the journal to read the states",
            Duration::from_secs(10),
            || self.asked.load(Ordering::Acquire) > asked,
        );
    }
}

#[test]
fn large_states_wait_for_a_save_an_undo_or_close() {
    if !have_git() {
        return;
    }
    let dir = test_dir("large-state");
    let home = test_dir("large-state-home");
    let journal = Journal::start(dir.clone());
    let known: Known = Box::new(|key| key == "clap:big.pad");
    let (handle, _ports, _thread) = conductor::spawn(Session::default(), known);
    handle.attach_journal(journal.sender());
    let engine = FakeEngine::attach(&journal);
    let submit = |label: &str, cmds| {
        handle
            .submit(tx_by(Author::User, label, cmds))
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap()
    };
    submit(
        "Add track",
        vec![
            Command::AddTrack {
                name: "Big".into(),
                role: Some(Role::Pad),
            },
            Command::SetInstrument {
                track: TrackId(0),
                plugin: Some("clap:big.pad".into()),
            },
        ],
    );
    let state_file = dir.join("states/instrument-0.state");
    let state = |bytes: Vec<u8>| vec![seed(0, "clap:big.pad", bytes)];

    // A small change commits when the plugin has settled.
    engine.change(state(b"small".to_vec()));
    journal.flush(Duration::from_secs(5)).unwrap();
    assert_eq!(std::fs::read(&state_file).unwrap(), b"small");

    // A large one waits, also through the next edit.
    let big = vec![0xAB; LARGE_STATE_BYTES + 64];
    engine.change(state(big.clone()));
    submit("Tempo", vec![Command::SetTempo { bpm: 99.0 }]);
    journal.flush(Duration::from_secs(5)).unwrap();
    assert_eq!(std::fs::read(&state_file).unwrap(), b"small");

    // An undo keeps it first.
    handle.undo().recv_timeout(Duration::from_secs(5)).unwrap();
    journal.flush(Duration::from_secs(5)).unwrap();
    assert_eq!(std::fs::read(&state_file).unwrap(), big);
    let log = git_out(&dir, &["log", "-2", "--format=%s"]);
    assert_eq!(log, "undo Tempo\nKeep plugin sounds\n");

    // A save is a checkpoint.
    let projects = crate::projects::Handle::start(handle.clone(), home.clone());
    projects.journal(journal.sender());
    let bigger = vec![0xCD; LARGE_STATE_BYTES + 128];
    engine.change(state(bigger.clone()));
    let saved = state(bigger.clone());
    projects.engine(Arc::new(move |_, _| Ok(saved.clone())), Arc::new(|| 0));
    journal.flush(Duration::from_secs(5)).unwrap();
    assert_eq!(std::fs::read(&state_file).unwrap(), big);
    projects.save_as("Song", false).unwrap();
    journal.flush(Duration::from_secs(5)).unwrap();
    assert_eq!(std::fs::read(&state_file).unwrap(), bigger);
    assert_eq!(
        git_out(&dir, &["log", "-1", "--format=%s"]),
        "Save \"Song\"\n"
    );

    // Close takes the last states of the revision it is at.
    let biggest = vec![0xEF; LARGE_STATE_BYTES + 256];
    engine.change(state(biggest.clone()));
    let rev = handle.view().session.project.rev;
    journal.close(Some((rev, state(biggest.clone()))), Duration::from_secs(5));
    assert_eq!(std::fs::read(&state_file).unwrap(), biggest);
    assert_eq!(
        git_out(&dir, &["log", "-1", "--format=%s"]),
        "Close session\n"
    );
    let rec = reopen_repo(&dir).unwrap().unwrap();
    assert_eq!(rec.content.states, state(biggest));
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn close_keeps_plugin_states_of_another_project_out() {
    if !have_git() {
        return;
    }
    let dir = test_dir("close-race");
    let journal = Journal::start(dir.clone());
    let known: Known = Box::new(|key| key == "clap:x");
    let (handle, _ports, _thread) = conductor::spawn(Session::default(), known);
    handle.attach_journal(journal.sender());
    let setup = vec![
        Command::AddTrack {
            name: "Keys".into(),
            role: None,
        },
        Command::SetInstrument {
            track: TrackId(0),
            plugin: Some("clap:x".into()),
        },
    ];
    let a = handle
        .submit(tx_by(Author::User, "Song A", setup.clone()))
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    let a_states = vec![seed(0, "clap:x", b"sound of A".to_vec())];

    // Song B opens with the same slot and plugin before the close arrives.
    let b = apply_tx(Session::default(), &tx_by(Author::User, "B", setup), 0)
        .unwrap()
        .session;
    let b_states = vec![seed(0, "clap:x", b"sound of B".to_vec())];
    handle
        .open(b, b_states.clone(), Author::User, "Open B")
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    journal
        .sender()
        .send(JournalEvent::Checkpoint {
            rev: a.rev,
            label: "Save A".into(),
            states: a_states.clone(),
        })
        .unwrap();
    journal.close(Some((a.rev, a_states)), Duration::from_secs(5));
    let state_file = dir.join("states/instrument-0.state");
    assert_eq!(std::fs::read(&state_file).unwrap(), b"sound of B");
    let rec = reopen_repo(&dir).unwrap().unwrap();
    assert_eq!(rec.content.states, b_states);
    let _ = std::fs::remove_dir_all(dir);
}

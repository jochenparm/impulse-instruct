// ─── tests/journal_crash_tests.rs ────────────────────────────────────────────
// 50 kills of an app writing the journal, the first `git init` included:
// every reopen gives a prefix of the history, with the folder on disk as the
// last commit holds it, whatever the kill left behind.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process_group};

use super::journal_tests::{git_out, have_git, landed, test_dir, tx_by, wait_until, write_script};
use crate::command::{Author, Command, NoteSpec, Session, apply_tx};
use crate::model::{ClipId, Performance, Role, TrackId};
use crate::projects::file::Content;
use crate::projects::folder::{Files, files, is_local};
use crate::projects::journal::{Journal, JournalOpts, reopen_repo};

const SESSIONS: usize = 600;
const KILLS: usize = 50;
const NAME: &str = "tests::journal_crash_tests::reopens_cleanly_to_a_prefix_after_50_kills";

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
    let git =
        std::env::var_os("KM_G1_CRASH_GIT").map_or_else(|| PathBuf::from("git"), PathBuf::from);
    let journal = Journal::start_with(
        PathBuf::from(repo),
        JournalOpts {
            git_bin: git,
            ..JournalOpts::default()
        },
    );
    let _ = journal.flush(Duration::from_secs(30));
    let start_idx = journal.recovered().map_or(0, |rec| rec.rev as usize);
    let tx = journal.sender();
    for (idx, session) in deterministic_sessions(SESSIONS)
        .into_iter()
        .enumerate()
        .skip(start_idx)
    {
        let rev = (idx + 1) as u64;
        let _ = tx.send(landed(session, rev, &format!("Step {rev}")));
        // A trickle after the first burst, so kills catch commits and idle moments.
        if idx > start_idx + 2 {
            std::thread::sleep(Duration::from_millis(8));
        }
    }
    let _ = journal.flush(Duration::from_secs(30));
    journal.close(None, Duration::from_secs(30));
}

fn spawn_child(repo: &Path, git: Option<&Path>) -> std::process::Child {
    let mut cmd = ProcessCommand::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", NAME, "--quiet"])
        .env("KM_G1_CRASH_REPO", repo)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // A group of its own, so a kill takes git with the app.
        .process_group(0);
    if let Some(git) = git {
        cmd.env("KM_G1_CRASH_GIT", git);
    }
    cmd.spawn().unwrap()
}

fn kill(mut child: std::process::Child) {
    if let Some(group) = Pid::from_raw(child.id() as i32) {
        let _ = kill_process_group(group, Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// The branch's commit, `None` before the first.
fn main_ref(dir: &Path) -> Option<String> {
    if !dir.join(".git/kapellmeister-journal").exists() {
        return None;
    }
    let oid = git_out(
        dir,
        &["for-each-ref", "--format=%(objectname)", "refs/heads/main"],
    );
    Some(oid.trim().to_owned()).filter(|oid| !oid.is_empty())
}

/// What a kill can leave: a tracked file cut short, a change never
/// committed, a temporary file of a write under way.
fn leave_debris(dir: &Path) {
    std::fs::write(dir.join("project.json"), b"{\"tempo\":").unwrap();
    std::fs::create_dir_all(dir.join("tracks/99")).unwrap();
    std::fs::write(dir.join("tracks/99/track.json"), b"{}").unwrap();
    std::fs::write(dir.join(".kapellmeister-1-1.tmp"), b"half").unwrap();
}

/// The folder's files on disk, `.git` and `local/` left out.
fn on_disk(dir: &Path) -> Files {
    fn walk(root: &Path, cur: &Path, out: &mut Files) {
        for entry in std::fs::read_dir(cur).unwrap().flatten() {
            let path = entry.path();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if rel == ".git" || is_local(&rel) {
                continue;
            }
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = Files::new();
    walk(dir, dir, &mut out);
    out
}

/// A first `git init` that is killed half done: the next start sets it
/// aside and makes a repository anew.
fn kill_during_first_init(root: &Path, crash: usize) {
    let dir = root.join(format!("init-{crash}"));
    let entered = root.join(format!("in-init-{crash}"));
    let slow_init = write_script(
        root,
        &format!("slow-init-git-{crash}"),
        &format!(
            "#!/bin/sh
for arg in \"$@\"; do
  if [ \"$arg\" = \"init\" ]; then
    mkdir -p \"$GIT_DIR/objects\"
    touch '{}'
    sleep 30
  fi
done
exec git \"$@\"
",
            entered.display()
        ),
    );
    let child = spawn_child(&dir, Some(&slow_init));
    wait_until("git init to begin", Duration::from_secs(60), || {
        entered.exists()
    });
    kill(child);
    assert!(dir.join(".git").exists() && !dir.join(".git/HEAD").exists());
    assert_eq!(
        reopen_repo(&dir).unwrap(),
        None,
        "kill #{crash} during init"
    );

    let journal = Journal::start(dir.clone());
    let session = deterministic_sessions(1).remove(0);
    journal.sender().send(landed(session, 1, "Step 1")).unwrap();
    journal.flush(Duration::from_secs(10)).unwrap();
    journal.close(None, Duration::from_secs(10));
    assert_eq!(reopen_repo(&dir).unwrap().unwrap().rev, 1);
}

#[test]
fn reopens_cleanly_to_a_prefix_after_50_kills() {
    if let Ok(repo) = std::env::var("KM_G1_CRASH_REPO") {
        run_crash_child(&repo);
        return;
    }
    if !have_git() {
        return;
    }
    let root = test_dir("50-kills");
    let dir = root.join("journal");
    let sessions = deterministic_sessions(SESSIONS);
    let expected: Vec<Content> = sessions
        .iter()
        .map(|s| Content::of(&s.project, &Performance::default(), Vec::new()))
        .collect();
    let mut last_rev = 0usize;

    for crash in 0..KILLS {
        if crash % 10 == 5 {
            kill_during_first_init(&root, crash);
            continue;
        }
        let before = main_ref(&dir);
        let child = spawn_child(&dir, None);
        // However slow the machine: a kill once the child has committed,
        // a varied moment later.
        wait_until("a commit", Duration::from_secs(60), || {
            main_ref(&dir) != before
        });
        std::thread::sleep(Duration::from_millis(((crash * 7) % 13) as u64));
        kill(child);
        leave_debris(&dir);

        let rec = reopen_repo(&dir)
            .unwrap_or_else(|why| panic!("crash #{crash} left unrecoverable repo: {why}"))
            .unwrap_or_else(|| panic!("crash #{crash}: nothing to reopen"));
        let rev = rec.rev as usize;
        assert!(
            rev > last_rev && rev <= expected.len(),
            "crash #{crash}: rev {rev} after {last_rev}"
        );
        assert_eq!(
            rec.content,
            expected[rev - 1],
            "crash #{crash} reopened torn project at rev {rev}"
        );
        let mut wanted = files(&expected[rev - 1]).unwrap();
        wanted.retain(|path, _| !is_local(path));
        assert_eq!(
            on_disk(&dir),
            wanted,
            "crash #{crash}: the folder is not its commit"
        );
        last_rev = rev;
    }

    assert!(last_rev >= KILLS * 4 / 5, "reached rev {last_rev}");
    let fsck = git_out(&dir, &["fsck", "--strict", "--no-progress"]);
    assert!(!fsck.contains("error"), "{fsck}");

    // A journal started on the folder continues where it was.
    let resumed = Journal::start(dir.clone());
    resumed.flush(Duration::from_secs(10)).unwrap();
    assert_eq!(resumed.recovered().map(|r| r.rev as usize), Some(last_rev));
    resumed
        .sender()
        .send(landed(
            sessions[last_rev].clone(),
            (last_rev + 1) as u64,
            "Post crash",
        ))
        .unwrap();
    resumed.flush(Duration::from_secs(10)).unwrap();
    resumed.close(None, Duration::from_secs(10));

    let final_rec = reopen_repo(&dir).unwrap().unwrap();
    assert_eq!(final_rec.rev as usize, last_rev + 1);
    assert_eq!(final_rec.content, expected[last_rev]);
    let _ = std::fs::remove_dir_all(root);
}

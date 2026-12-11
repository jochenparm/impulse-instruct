//! Git plumbing operations with user config and hooks masked.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kapellmeister::projects::file::Content;
use kapellmeister::projects::folder::{Files, is_local, read};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsyncMode {
    None,
    Default,
    Batch,
    Fsync,
}

impl FsyncMode {
    pub const ALL: [FsyncMode; 4] = [
        FsyncMode::None,
        FsyncMode::Default,
        FsyncMode::Batch,
        FsyncMode::Fsync,
    ];

    pub fn name(self) -> &'static str {
        match self {
            FsyncMode::None => "none",
            FsyncMode::Default => "default",
            FsyncMode::Batch => "all+batch",
            FsyncMode::Fsync => "all+fsync",
        }
    }

    pub fn config_args(self) -> &'static [&'static str] {
        match self {
            FsyncMode::None => &["-c", "core.fsync=none"],
            FsyncMode::Default => &[],
            FsyncMode::Batch => &["-c", "core.fsync=all", "-c", "core.fsyncMethod=batch"],
            FsyncMode::Fsync => &["-c", "core.fsync=all", "-c", "core.fsyncMethod=fsync"],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RepoStats {
    pub work_bytes: u64,
    pub work_files: u64,
    pub git_bytes: u64,
    pub loose_count: u64,
    pub loose_kib: u64,
    pub pack_count: u64,
    pub pack_kib: u64,
}

pub struct CommitMeta<'a> {
    pub name: &'a str,
    pub email: &'a str,
    pub timestamp: u64,
    pub message: &'a str,
    pub tag: Option<&'a str>,
}

/// A git command isolated from the user's global/system config and hooks.
fn git_cmd(repo: &Path, fsync: FsyncMode, extra: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .args(["-c", "core.hooksPath=/dev/null", "-c", "gc.auto=0"])
        .args(fsync.config_args())
        .args(extra)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("XDG_CONFIG_HOME", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

fn run_git(mut cmd: Command, stdin_bytes: Option<&[u8]>) -> Result<Vec<u8>, String> {
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("git spawn: {e}"))?;
    if let Some(input) = stdin_bytes {
        let mut stdin = child.stdin.take().ok_or("missing git stdin")?;
        stdin
            .write_all(input)
            .map_err(|e| format!("git stdin: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("git wait: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git failed ({}): {}", out.status, err.trim()));
    }
    Ok(out.stdout)
}

pub fn init(repo: &Path) -> Result<(), String> {
    std::fs::create_dir_all(repo).map_err(|e| format!("mkdir {}: {e}", repo.display()))?;
    run_git(
        git_cmd(repo, FsyncMode::None, &["init", "--quiet", "-b", "main"]),
        None,
    )?;
    let exclude = repo.join(".git/info/exclude");
    if let Some(parent) = exclude.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(exclude, b"local/\n").map_err(|e| format!("exclude: {e}"))?;
    Ok(())
}

/// Write only changed files, remove deleted files, and commit through git
/// plumbing (`update-index`, `write-tree`, `commit-tree`, `update-ref`).
pub fn commit_step(
    repo: &Path,
    prev: &mut Files,
    next: &Files,
    parent: Option<&str>,
    meta: CommitMeta<'_>,
    fsync: FsyncMode,
) -> Result<(String, Duration), String> {
    let started = Instant::now();
    let mut index_paths = Vec::new();
    for (path, bytes) in next {
        if is_local(path) {
            continue;
        }
        if prev.get(path) != Some(bytes) {
            let full = repo.join(path);
            if let Some(dir) = full.parent() {
                std::fs::create_dir_all(dir)
                    .map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
            }
            std::fs::write(&full, bytes).map_err(|e| format!("write {}: {e}", full.display()))?;
            index_paths.extend_from_slice(path.as_bytes());
            index_paths.push(0);
        }
    }
    for path in prev.keys() {
        if !is_local(path) && !next.contains_key(path) {
            let full = repo.join(path);
            let _ = std::fs::remove_file(&full);
            index_paths.extend_from_slice(path.as_bytes());
            index_paths.push(0);
        }
    }
    if !index_paths.is_empty() {
        run_git(
            git_cmd(
                repo,
                fsync,
                &["update-index", "--add", "--remove", "-z", "--stdin"],
            ),
            Some(&index_paths),
        )?;
    }

    let tree_raw = run_git(git_cmd(repo, fsync, &["write-tree"]), None)?;
    let tree = String::from_utf8_lossy(&tree_raw).trim().to_owned();

    let date = format!("{} +0000", meta.timestamp);
    let mut commit_cmd = git_cmd(repo, fsync, &["commit-tree", &tree]);
    if let Some(p) = parent {
        commit_cmd.args(["-p", p]);
    }
    commit_cmd
        .args(["-m", meta.message])
        .env("GIT_AUTHOR_NAME", meta.name)
        .env("GIT_AUTHOR_EMAIL", meta.email)
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_NAME", "Kapellmeister")
        .env("GIT_COMMITTER_EMAIL", "journal@kapellmeister.invalid")
        .env("GIT_COMMITTER_DATE", &date);
    let commit_raw = run_git(commit_cmd, None)?;
    let commit = String::from_utf8_lossy(&commit_raw).trim().to_owned();

    let mut ref_cmd = git_cmd(repo, fsync, &["update-ref", "refs/heads/main", &commit]);
    if let Some(p) = parent {
        ref_cmd.arg(p);
    }
    run_git(ref_cmd, None)?;

    if let Some(tag_name) = meta.tag {
        let ref_name = format!("refs/tags/{tag_name}");
        run_git(
            git_cmd(repo, fsync, &["update-ref", &ref_name, &commit]),
            None,
        )?;
    }

    *prev = next
        .iter()
        .filter(|(k, _)| !is_local(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    Ok((commit, started.elapsed()))
}

fn dir_usage(path: &Path, skip_git: bool) -> (u64, u64) {
    let mut bytes = 0u64;
    let mut files = 0u64;
    let Ok(entries) = std::fs::read_dir(path) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if skip_git && entry.file_name() == ".git" {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            let (b, f) = dir_usage(&p, false);
            bytes += b;
            files += f;
        } else if meta.is_file() {
            bytes += meta.len();
            files += 1;
        }
    }
    (bytes, files)
}

pub fn measure_repo(repo: &Path) -> Result<RepoStats, String> {
    let (work_bytes, work_files) = dir_usage(repo, true);
    let (git_bytes, _) = dir_usage(&repo.join(".git"), false);
    let out = run_git(
        git_cmd(repo, FsyncMode::None, &["count-objects", "-v"]),
        None,
    )?;
    let text = String::from_utf8_lossy(&out);
    let val = |key: &str| -> u64 {
        text.lines()
            .find_map(|line| line.strip_prefix(key)?.trim().parse().ok())
            .unwrap_or(0)
    };
    Ok(RepoStats {
        work_bytes,
        work_files,
        git_bytes,
        loose_count: val("count:"),
        loose_kib: val("size:"),
        pack_count: val("in-pack:"),
        pack_kib: val("size-pack:"),
    })
}

pub fn run_gc(repo: &Path) -> Result<Duration, String> {
    let started = Instant::now();
    run_git(git_cmd(repo, FsyncMode::Default, &["gc", "--quiet"]), None)?;
    Ok(started.elapsed())
}

/// Load commit `rev` from git (`ls-tree` + `cat-file --batch`) and validate via `folder::read`.
pub fn load_commit(repo: &Path, rev: &str) -> Result<(Duration, Content), String> {
    let started = Instant::now();
    let tree = run_git(
        git_cmd(repo, FsyncMode::None, &["ls-tree", "-r", "-z", rev]),
        None,
    )?;
    let mut oids_paths = Vec::new();
    let mut batch_in = Vec::new();
    for entry in tree.split(|&b| b == 0).filter(|e| !e.is_empty()) {
        let tab = entry
            .iter()
            .position(|&b| b == b'\t')
            .ok_or("malformed ls-tree line")?;
        let header = std::str::from_utf8(&entry[..tab]).map_err(|e| e.to_string())?;
        let path = std::str::from_utf8(&entry[tab + 1..])
            .map_err(|e| e.to_string())?
            .to_owned();
        let oid = header
            .split_whitespace()
            .nth(2)
            .ok_or("missing oid in ls-tree")?;
        batch_in.extend_from_slice(oid.as_bytes());
        batch_in.push(b'\n');
        oids_paths.push(path);
    }

    let blobs = run_git(
        git_cmd(repo, FsyncMode::None, &["cat-file", "--batch"]),
        Some(&batch_in),
    )?;
    let mut files = Files::new();
    let mut cursor = 0usize;
    for path in oids_paths {
        let nl = blobs[cursor..]
            .iter()
            .position(|&b| b == b'\n')
            .ok_or("truncated cat-file header")?;
        let hdr = std::str::from_utf8(&blobs[cursor..cursor + nl]).map_err(|e| e.to_string())?;
        let size: usize = hdr
            .split_whitespace()
            .nth(2)
            .ok_or("missing blob size")?
            .parse()
            .map_err(|e| format!("bad blob size: {e}"))?;
        cursor += nl + 1;
        let data = blobs[cursor..cursor + size].to_vec();
        cursor += size + 1;
        files.insert(path, data);
    }
    let content = read(&files)?;
    Ok((started.elapsed(), content))
}

/// Load the working tree directly from disk and validate via `folder::read`.
pub fn load_worktree(repo: &Path) -> Result<(Duration, Content), String> {
    fn collect(root: &Path, cur: &Path, out: &mut Files) -> Result<(), String> {
        let entries = std::fs::read_dir(cur).map_err(|e| format!("readdir: {e}"))?;
        for entry in entries.flatten() {
            let p = entry.path();
            if entry.file_name() == ".git" {
                continue;
            }
            let meta = entry.metadata().map_err(|e| format!("stat: {e}"))?;
            if meta.is_dir() {
                collect(root, &p, out)?;
            } else if meta.is_file() {
                let rel = p
                    .strip_prefix(root)
                    .map_err(|e| e.to_string())?
                    .to_string_lossy()
                    .replace('\\', "/");
                let bytes = std::fs::read(&p).map_err(|e| format!("read {}: {e}", p.display()))?;
                out.insert(rel, bytes);
            }
        }
        Ok(())
    }
    let started = Instant::now();
    let mut files = Files::new();
    collect(repo, repo, &mut files)?;
    let content = read(&files)?;
    Ok((started.elapsed(), content))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fsync_mode_args_match_git_plumbing() {
        assert_eq!(FsyncMode::None.config_args(), ["-c", "core.fsync=none"]);
        assert!(FsyncMode::Default.config_args().is_empty());
        assert_eq!(
            FsyncMode::Batch.config_args(),
            ["-c", "core.fsync=all", "-c", "core.fsyncMethod=batch"]
        );
        assert_eq!(
            FsyncMode::Fsync.config_args(),
            ["-c", "core.fsync=all", "-c", "core.fsyncMethod=fsync"]
        );
    }

    #[test]
    fn plumbing_commits_and_reads_back_head_and_earlier_step() {
        let dir = std::env::temp_dir().join(format!("km-probe-git-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        init(&dir).unwrap();
        let mut prev = Files::new();
        let mut session = kapellmeister::command::Session::default();
        let tx1 = kapellmeister::command::Transaction {
            author: kapellmeister::command::Author::User,
            label: "track".into(),
            at: kapellmeister::command::At::Now,
            cmds: vec![kapellmeister::command::Command::AddTrack {
                name: "Kick".into(),
                role: Some(kapellmeister::model::Role::Drums),
            }],
        };
        session = kapellmeister::command::apply_tx(session, &tx1, 0)
            .unwrap()
            .session;
        let f1 = kapellmeister::projects::folder::files(&Content::of(
            &session.project,
            &session.perf,
            Vec::new(),
        ))
        .unwrap();
        let (c1, _) = commit_step(
            &dir,
            &mut prev,
            &f1,
            None,
            CommitMeta {
                name: "You",
                email: "you@kapellmeister.invalid",
                timestamp: 1_796_900_000,
                message: "Add track",
                tag: None,
            },
            FsyncMode::None,
        )
        .unwrap();

        let tx2 = kapellmeister::command::Transaction {
            author: kapellmeister::command::Author::Agent("Producer".into()),
            label: "tempo".into(),
            at: kapellmeister::command::At::Now,
            cmds: vec![kapellmeister::command::Command::SetTempo { bpm: 132.0 }],
        };
        session = kapellmeister::command::apply_tx(session, &tx2, 0)
            .unwrap()
            .session;
        let f2 = kapellmeister::projects::folder::files(&Content::of(
            &session.project,
            &session.perf,
            Vec::new(),
        ))
        .unwrap();
        commit_step(
            &dir,
            &mut prev,
            &f2,
            Some(&c1),
            CommitMeta {
                name: "Producer",
                email: "producer@agents.kapellmeister.invalid",
                timestamp: 1_796_900_010,
                message: "Set tempo",
                tag: Some("cp-1"),
            },
            FsyncMode::None,
        )
        .unwrap();

        let (_, head) = load_commit(&dir, "HEAD").unwrap();
        assert_eq!(head.project.tempo.bpm, 132.0);
        let (_, prev_step) = load_commit(&dir, "HEAD~1").unwrap();
        assert_eq!(prev_step.project.tempo.bpm, 120.0);
        let (_, wt) = load_worktree(&dir).unwrap();
        assert_eq!(wt, head);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

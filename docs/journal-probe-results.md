# Journal probe results (G0)

Machine: Ubuntu 22.04.5 LTS, Intel Core i7-13850HX (28 logical CPUs 0-27;
performance cores 0-15; CPU 2 pinned for the audio driver and plugin helper,
all 28 cores open to git workers), Git 2.56.1, ZFS `rpool/USERDATA/jochen_4vpivp`
(`$HOME/.cache`). Real plugin: Surge XT 1.3.4 CLAP
(`clap:org.surge-synth-team.surge-xt`, 12 distinct captured `.state` blobs of
50,208 bytes each). Measurements were taken with `km-probe-journal` on a quiet
host (`2026-12-11T10:23:48Z` to `10:26:02Z`) on commit `667a6739` (with
`Track.color` in every `track.json`).

## Gate: proposed decision

| Question | Measurement | Gate | Outcome |
|---|---|---|---|
| Commit latency (2-hour jam, default `core.fsync`) | p50 = 9.52 ms, p99 = 17.05 ms, max = 19.51 ms (2,880 commits) | p99 < 50 ms | pass |
| 128-frame Surge XT audio during 5 commits/s and `git gc` | 0 late slots of 34,119 scheduled slots (0 of 758 commit-overlapping, 0 of 369 GC-overlapping) | no added late blocks | pass |
| Repo growth over 2 hours (3 Surge XT tracks) | worktree 247.3 KiB; `.git` 52.6 MiB on disk pre-GC (3,081.2 KiB logical), 2.49 MiB post-GC | bounded growth | pass |
| Load times (`HEAD`, `HEAD~2000`, worktree) | worktree 1.00 ms; `HEAD` 8.18 / 6.34 ms; `HEAD~2000` 37.57 / 6.87 ms | fast enough for UI scrub/open | pass |

Decision: use system `git` plumbing with default Linux `core.fsync`
(`committed,-loose-object` in Git 2.56.1) on one background journal thread and
proceed to G1, running `git gc` only while playback is stopped (about 1 s for
10,788 loose objects). Even `core.fsync=all` (`batch` or `fsync`) stayed under
50 ms on this ZFS dataset, so checkpoints or explicit user syncs can use
stricter sync settings if desired without blocking the background queue.

## 1. Commit latency by `core.fsync` mode and change kind (240 steps)

Four `core.fsync` settings over the first 240 steps of the seeded jam (same
sequence of `small`, `clip`, `state` and `checkpoint` changes):

| Mode | Kind | Count | p50 (ms) | p99 (ms) | max (ms) |
|---|---|---|---|---|---|
| `none` (`core.fsync=none`) | `small` | 140 | 9.69 | 17.28 | 18.62 |
| `none` | `clip` | 71 | 11.08 | 18.01 | 18.01 |
| `none` | `state` | 22 | 10.79 | 19.18 | 19.18 |
| `none` | `checkpoint` | 7 | 16.89 | 20.26 | 20.26 |
| `none` | **all** | **240** | **10.44** | **19.31** | **20.26** |
| `default` (Git default) | `small` | 140 | 9.58 | 16.88 | 17.03 |
| `default` | `clip` | 71 | 10.06 | 18.50 | 18.50 |
| `default` | `state` | 22 | 9.65 | 16.63 | 16.63 |
| `default` | `checkpoint` | 7 | 11.74 | 17.15 | 17.15 |
| `default` | **all** | **240** | **9.85** | **17.15** | **18.50** |
| `all+batch` (`core.fsync=all`, `batch`) | `small` | 140 | 13.79 | 21.86 | 24.28 |
| `all+batch` | `clip` | 71 | 15.12 | 33.65 | 33.65 |
| `all+batch` | `state` | 22 | 13.92 | 21.64 | 21.64 |
| `all+batch` | `checkpoint` | 7 | 17.97 | 19.52 | 19.52 |
| `all+batch` | **all** | **240** | **14.41** | **21.86** | **33.65** |
| `all+fsync` (`core.fsync=all`, `fsync`) | `small` | 140 | 14.42 | 26.45 | 26.85 |
| `all+fsync` | `clip` | 71 | 16.54 | 40.09 | 40.09 |
| `all+fsync` | `state` | 22 | 15.57 | 21.82 | 21.82 |
| `all+fsync` | `checkpoint` | 7 | 21.90 | 30.24 | 30.24 |
| `all+fsync` | **all** | **240** | **15.75** | **26.85** | **40.09** |

## 2. Two-hour jam growth and commit latency (2,880 commits)

Seeded 4-track project (`Drums`, `Bass`, `Chords`, `Lead`) with three Surge XT
instances and 12 distinct 50,208-byte `.state` blobs, replayed through
`command::apply_tx` and `projects::folder::files` at ~2.5 s simulated spacing:

| Simulated min | Commits | Worktree (KiB) | `.git` bytes (KiB) | Loose objects | Loose `count-objects` size (KiB) | Packed objects | Pack (KiB) |
|---|---|---|---|---|---|---|---|
| 0 | 1 | 154.6 | 38.5 | 25 | 25 | 0 | 0 |
| 30 | 720 | 234.1 | 919.1 | 3,087 | 10,275 | 0 | 0 |
| 60 | 1,440 | 239.5 | 1,641.7 | 5,703 | 27,043 | 0 | 0 |
| 90 | 2,160 | 243.5 | 2,353.2 | 8,250 | 36,394 | 0 | 0 |
| 120 | 2,880 | 247.3 | 3,077.4 | 10,788 | 52,676 | 0 | 0 |

While logical file bytes inside `.git` total 3,077.4 KiB (3.01 MiB) before
GC, loose objects allocate roughly 51.4 MiB (52,676 KiB) on disk on ZFS
mid-session because each small loose file takes a filesystem block; that is
what a user's disk meter sees until `git gc` runs (while stopped) and packs
the 10,788 objects down to 2,549.5 KiB (2.49 MiB).

Full 2,880-commit latency breakdown (default `core.fsync`):

| Kind | Count | p50 (ms) | p99 (ms) | max (ms) |
|---|---|---|---|---|
| `small` | 1,680 | 9.54 | 17.57 | 44.22 |
| `clip` | 841 | 10.38 | 18.17 | 38.93 |
| `state` | 270 | 10.07 | 17.98 | 18.65 |
| `checkpoint` | 89 | 13.09 | 26.62 | 26.62 |
| **all** | **2,880** | **9.92** | **18.26** | **44.22** |

## 3. Garbage collection and project load times

| Operation | Pre-GC (ms) | Post-GC (ms) |
|---|---|---|
| `git gc --quiet` (10,788 loose objects) | 985.3 | - |
| Load working tree (`folder::read` + `check`) | 0.95 | - |
| Load `HEAD` (`ls-tree` + `cat-file --batch` + `folder::read`) | 6.87 | 6.02 |
| Load `HEAD~2000` (`ls-tree` + `cat-file --batch` + `folder::read`) | 25.40 | 5.66 |

After `git gc`: `.git` drops to 2,549.5 KiB (0 loose objects, 10,788 packed in
a 1,356 KiB packfile).

## 4. Live 128-frame Surge XT audio under commits and `git gc`

One hosted `Surge XT.clap` chain running at 48 kHz / 128 frames (2,666.7 us
period, 2,266.7 us chain deadline). A dedicated audio driver thread pins CPU 2
and runs with real-time priority (`driver_rt=true`, `helper_rt=true`), while
unpinned normal-priority git workers run across all 28 cores writing to ZFS.
Scheduled grid slots are fixed half-open intervals `[t_k, t_k + 2666.7 us)` and
are partitioned disjointly across scheduler skips, busy skips, helper timeouts
and deadline-overrun wakeups.

| Window | Scheduled slots | Executed | Duration (ms) | Late slots | IPC overhead p50 / p99 / max (us) | Wake lateness p99 / max (us) | Signal |
|---|---|---|---|---|---|---|---|
| `before` (idle baseline) | 11,250 | 11,250 | 30,000.0 | 0 (0.000%) | 20.4 / 36.1 / 53.8 | 116.6 / 244.3 | yes |
| `during_5ps` (5 commits/s, 150 landed) | 11,250 | 11,250 | 30,000.0 | 0 (0.000%) | 22.0 / 36.1 / 55.3 | 120.5 / 271.7 | yes |
| `during_gc` (full 2,880-commit `git gc`) | 370 | 370 | 986.7 | 0 (0.000%) | 9.5 / 26.8 / 33.7 | 98.1 / 117.2 | yes |
| `after` (recovery baseline) | 11,250 | 11,250 | 30,000.0 | 0 (0.000%) | 19.8 / 34.6 / 51.8 | 113.4 / 268.2 | yes |
| `commit_overlap` (slots overlapping commits) | 753 | 753 | 1,717.4 exposure | 0 (0.000%) | 21.4 / 35.1 / 43.1 | 112.4 / 229.3 | yes |
| `gc_overlap` (slots overlapping `git gc`) | 371 | 371 | 985.3 exposure | 0 (0.000%) | 9.5 / 26.8 / 33.7 | 98.1 / 117.2 | yes |

An earlier run that overlapped a concurrent 30-second Xvfb + PulseAudio
acceptance run (`10:08:43Z` to `10:09:13Z`) also recorded 0 late slots of
34,132 scheduled slots (0 of 615 commit-overlapping, 0 of 383 GC-overlapping;
peak IPC overhead 364.0 us, peak wakeup lateness 693.3 us).

Scope note: this probe measures a single hosted Surge XT `km-host` IPC loop on
its own RT driver thread rather than a full `Engine` stream with `cpal`
`device_errors`; full-engine meter counters (`blocks`, `late_blocks`,
`device_errors`) will be observed in G1 and G2 once the journal thread runs
inside `kapellmeister`.

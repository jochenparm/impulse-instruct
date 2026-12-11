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
| `none` (`core.fsync=none`) | `small` | 140 | 9.39 | 16.50 | 16.62 |
| `none` | `clip` | 71 | 10.09 | 17.91 | 17.91 |
| `none` | `state` | 22 | 10.18 | 17.13 | 17.13 |
| `none` | `checkpoint` | 7 | 13.16 | 19.23 | 19.23 |
| `none` | **all** | **240** | **9.73** | **17.20** | **19.23** |
| `default` (Git default) | `small` | 140 | 9.44 | 17.11 | 17.20 |
| `default` | `clip` | 71 | 10.65 | 25.59 | 25.59 |
| `default` | `state` | 22 | 10.24 | 16.80 | 16.80 |
| `default` | `checkpoint` | 7 | 14.45 | 20.79 | 20.79 |
| `default` | **all** | **240** | **9.81** | **20.79** | **25.59** |
| `all+batch` (`core.fsync=all`, `batch`) | `small` | 140 | 13.94 | 29.86 | 32.10 |
| `all+batch` | `clip` | 71 | 15.14 | 40.60 | 40.60 |
| `all+batch` | `state` | 22 | 14.03 | 30.36 | 30.36 |
| `all+batch` | `checkpoint` | 7 | 18.15 | 26.19 | 26.19 |
| `all+batch` | **all** | **240** | **14.60** | **31.39** | **40.60** |
| `all+fsync` (`core.fsync=all`, `fsync`) | `small` | 140 | 13.92 | 24.53 | 25.77 |
| `all+fsync` | `clip` | 71 | 16.24 | 41.57 | 41.57 |
| `all+fsync` | `state` | 22 | 14.12 | 22.06 | 22.06 |
| `all+fsync` | `checkpoint` | 7 | 22.94 | 25.68 | 25.68 |
| `all+fsync` | **all** | **240** | **14.75** | **26.42** | **41.57** |

## 2. Two-hour jam growth and commit latency (2,880 commits)

Seeded 4-track project (`Drums`, `Bass`, `Chords`, `Lead`) with three Surge XT
instances and 12 distinct 50,208-byte `.state` blobs, replayed through
`command::apply_tx` and `projects::folder::files` at ~2.5 s simulated spacing:

| Simulated min | Commits | Worktree (KiB) | `.git` bytes (KiB) | Loose objects | Loose `count-objects` size (KiB) | Packed objects | Pack (KiB) |
|---|---|---|---|---|---|---|---|
| 0 | 1 | 154.7 | 38.5 | 25 | 25 | 0 | 0 |
| 30 | 720 | 234.1 | 920.2 | 3,087 | 8,339 | 0 | 0 |
| 60 | 1,440 | 239.6 | 1,643.6 | 5,703 | 27,031 | 0 | 0 |
| 90 | 2,160 | 243.5 | 2,356.1 | 8,250 | 37,318 | 0 | 0 |
| 120 | 2,880 | 247.3 | 3,081.2 | 10,788 | 53,888 | 0 | 0 |

While logical file bytes inside `.git` total 3,081.2 KiB (3.01 MiB) before
GC, loose objects allocate roughly 52.6 MiB (53,888 KiB) on disk on ZFS
mid-session because each small loose file takes a filesystem block; that is
what a user's disk meter sees until `git gc` runs (while stopped) and packs
the 10,788 objects down to 2,550.0 KiB (2.49 MiB).

Full 2,880-commit latency breakdown (default `core.fsync`):

| Kind | Count | p50 (ms) | p99 (ms) | max (ms) |
|---|---|---|---|---|
| `small` | 1,680 | 9.18 | 16.40 | 18.36 |
| `clip` | 841 | 9.90 | 17.02 | 18.40 |
| `state` | 270 | 9.67 | 17.06 | 17.52 |
| `checkpoint` | 89 | 12.57 | 19.51 | 19.51 |
| **all** | **2,880** | **9.52** | **17.05** | **19.51** |

## 3. Garbage collection and project load times

| Operation | Pre-GC (ms) | Post-GC (ms) |
|---|---|---|
| `git gc --quiet` (10,788 loose objects) | 981.7 | - |
| Load working tree (`folder::read` + `check`) | 1.00 | - |
| Load `HEAD` (`ls-tree` + `cat-file --batch` + `folder::read`) | 8.18 | 6.34 |
| Load `HEAD~2000` (`ls-tree` + `cat-file --batch` + `folder::read`) | 37.57 | 6.87 |

After `git gc`: `.git` drops to 2,550.0 KiB (0 loose objects, 10,788 packed in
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
| `before` (idle baseline) | 11,250 | 11,250 | 30,000.0 | 0 (0.000%) | 21.8 / 36.6 / 55.3 | 156.5 / 268.9 | yes |
| `during_5ps` (5 commits/s, 150 landed) | 11,250 | 11,250 | 30,000.0 | 0 (0.000%) | 20.0 / 36.7 / 56.2 | 142.8 / 292.7 | yes |
| `during_gc` (full 2,880-commit `git gc`) | 368 | 368 | 981.3 | 0 (0.000%) | 10.9 / 31.2 / 31.9 | 124.1 / 142.8 | yes |
| `after` (recovery baseline) | 11,251 | 11,251 | 30,002.7 | 0 (0.000%) | 20.7 / 37.4 / 56.0 | 149.3 / 316.8 | yes |
| `commit_overlap` (slots overlapping commits) | 758 | 758 | 1,700.6 exposure | 0 (0.000%) | 22.9 / 36.8 / 41.2 | 143.7 / 292.7 | yes |
| `gc_overlap` (slots overlapping `git gc`) | 369 | 369 | 981.7 exposure | 0 (0.000%) | 11.0 / 31.2 / 31.9 | 124.1 / 142.8 | yes |

An earlier pre-rebase run that overlapped a concurrent 30-second Xvfb +
PulseAudio acceptance run (`10:08:43Z` to `10:09:13Z`) also recorded 0 late
slots of 34,132 scheduled slots (0 of 615 commit-overlapping, 0 of 383
GC-overlapping; peak IPC overhead 364.0 us, peak wakeup lateness 693.3 us).

Scope note: this probe measures a single hosted Surge XT `km-host` IPC loop on
its own RT driver thread rather than a full `Engine` stream with `cpal`
`device_errors`; full-engine meter counters (`blocks`, `late_blocks`,
`device_errors`) will be observed in G1 and G2 once the journal thread runs
inside `kapellmeister`.

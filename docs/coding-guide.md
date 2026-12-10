# Kapellmeister - Coding guide

Read this before writing significant new code or refactoring existing code.

---

## The core rule: pure functions for core logic

Project changes, clock and scheduling math, MIDI processing and DSP math are
**pure functions**: the same inputs always give the same output, with no hidden
state and no side effects.

```rust
// CORRECT - pure, testable, safe to call from any thread
pub fn snap_to_scale(note: u8, root: u8, scale: Scale) -> u8 { ... }
pub fn swung_step_len(step_len: f64, step: usize, swing: f32) -> f64 { ... }
pub fn transpose(clip: Clip, semitones: i8) -> Clip { ... }

// WRONG - mutates in place and hides what changed
pub fn transpose(&mut self, semitones: i8) { ... }
```

A function is pure when it reads only its arguments, returns its result instead
of writing to a field or a channel, and gives the same answer every time.

---

## Changes by value, not mutation

State types derive `Clone`. A change takes ownership of the old value and
returns the new one; the caller replaces its binding. That makes every change
an explicit step, and undo is keeping the old value
([`src/history.rs`](../src/history.rs)).

```rust
let clip = transpose(clip, 12);
let clip = quantize(clip, grid);
```

Keep values cheap to clone: large parts sit behind shared pointers (`Arc`), so
a new version shares everything it did not change.

---

## Snapshots across threads

Never hold a lock across inference, I/O or anything slow. Take a snapshot,
release the lock, work on the snapshot, and take the lock again only to
install the result.

```rust
let snapshot = shared.read().clone();      // lock held for the clone
let next = plan_turn(&snapshot, &reply);   // slow work, no lock
*shared.write() = next;                    // lock held for the store
```

---

## The audio thread: no allocation, no locks, no waiting

The audio callback and everything it calls run against a deadline. Inside
them, never:

- allocate (`Vec::new`, `push` beyond capacity, `clone` of heap data,
  `Box::new`, `String`, `format!`);
- lock (`Mutex`, `RwLock`) or wait on a channel;
- do I/O (`println!`, logging, files, sockets).

Everything the callback needs arrives prepared through lock-free rings
(`rtrb`): compiled plans and snapshots go in, retired ones come back out to be
freed elsewhere. Buffers are sized once, before audio starts.

The engine's callback (`src/engine/mod.rs`) has two deliberate exceptions.
It waits for each plugin chain on a futex, against one deadline per block
(0.85 of the period); a chain that misses it plays silence. And its first
call, once, takes the engine out of a mutex, pins the thread and asks for
real-time priority (`engine::device`).

The same rules hold for the helper's audio thread (`crates/km-host`): the
plugin's `process` gets a block from shared memory and must not block.

---

## Plugins live in helper processes

The app never loads plugin code. Each plugin runs in a `km-host` process,
talks to the app over a control socket, and exchanges audio and events through
shared memory (`crates/km-ipc`). Only `km-host` links CLAP, VST3 or LV2
libraries; CI fails if one appears in the app's dependency tree.

---

## Side effects belong at the edges

A pure core sits inside an effectful shell:

```
main.rs, ui/, api/        ← threads, window, HTTP handlers
llm/backend.rs (post)     ← the only network call to model providers
llm/tts.rs (realtime_speak)

        ↓ pass values in, get values out ↓

music/, sequencer/, midi/smf.rs, history.rs, audio/analysis.rs, audio/limiter.rs
```

Code in the core does no I/O, sends on no channel and spawns no thread. If
another thread must hear about a change, the caller tells it after the pure
function returns.

---

## Every pure function gets a test

Pure functions need no mocks or fixtures:

```rust
#[test]
fn swing_lengthens_on_beats_and_keeps_each_pair() {
    assert_eq!(swung_step_len(100.0, 0, 0.5), 125.0);
    assert_eq!(swung_step_len(100.0, 1, 0.5), 75.0);
}
```

App tests live in `src/tests/`, one file per area, each under 1000 lines;
split before a file gets there and list the new file in `src/tests/mod.rs`.
Engine crates keep unit tests next to the code and process-level tests in
their `tests/` folders.

No test is needed for code that only draws with egui, or for wiring that
needs hardware (audio device, MIDI port, display) to run. Tests that need
real plugins, a display or a billed API call are `#[ignore]`d with a reason.

---

## Abstraction rules

- Don't create a trait for something with one implementation, unless it is
  the seam tests plug into.
- Don't add options or flags for hypothetical requirements.
- Extract a helper when the same shape appears in two places and the
  abstraction is obvious; three similar lines are fine.

---

## Before every commit

- [ ] `cargo fmt --all`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace`
- [ ] New pure functions have tests
- [ ] Nothing on an audio thread allocates, locks or waits
- [ ] No `#[allow(clippy::…)]` added to silence a lint; fix the pattern

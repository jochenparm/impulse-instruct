# Contributing to Kapellmeister

## Workflow

1. Branch from `main`:
   ```bash
   git checkout main && git pull
   git checkout -b your-change
   ```
2. Make the change, with tests for new behaviour.
3. Run what CI runs:
   ```bash
   cargo fmt --all --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   ```
4. Open a pull request against `main` describing the problem, what changes,
   and why. `main` is protected: CI must pass before a change lands.

Commit messages name the area and say what changed, with a short body when
the reason is not obvious:

```
engine: LV2 backend

Hosts LV2 instruments and effects through livi, behind the `lv2` feature…
```

## Rules for code

Read **[docs/coding-guide.md](docs/coding-guide.md)** before writing
significant code. In short:

- Core logic is **pure functions**: same input, same output, no hidden state.
- The **audio thread** never allocates, never locks and never waits on
  anything but its own deadline.
- **Plugins run in helper processes** (`crates/km-host`); the app never links
  a plugin-hosting library, and CI checks that.
- **API keys never enter project state**; look them up through
  `secrets::get` when a call is made.
- **Every cloud call is billed**: count its usage and respect the budget.
- **The HTTP API stays behind `api::guard`.**
- New pure functions get tests in `src/tests/` (or next to the code in the
  engine crates); keep each test file under 1000 lines.
- UI colours are grey (R = G = B) except the Farbige Noten note colours; see
  [docs/ui-design.md](docs/ui-design.md).

## Style briefs (`styles.json`)

Each style is a genre brief for the agents: tempo range, instrumentation,
arrangement and feel, plus optional seed rhythms. Describe the music, not the
settings of a particular synthesizer: the instruments are whatever plugins
the user has.

```bash
cargo test style   # the catalogue parses and resolves
```

## Posting evidence publicly

Run anything you paste into a review or issue comment through
`scripts/scrub` first:

```bash
cargo test 2>&1 | scripts/scrub --trim 40 > public.txt
scripts/scrub --check app.log    # only say whether it would pass
```

It turns home and checkout paths, user, host and device names, addresses,
process numbers and times of day into placeholders. It refuses rather than
leak: if a key or token, a home path or a dollar amount is still there, it
prints nothing and exits with 2. It cannot know everything that identifies
you, so read the result before posting. Never paste keys, spend, or anything
about people. Its tests: `python3 -I scripts/test-scrub.py`.

## Questions or issues

Open an issue with steps to reproduce, or a use case for a feature request.

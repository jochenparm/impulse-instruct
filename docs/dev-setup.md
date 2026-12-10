# Kapellmeister - Developer setup

## Requirements

| | |
|---|---|
| **OS** | Linux (Ubuntu 22.04 or later). Plugin windows need X11 or XWayland. |
| **Rust** | The toolchain pinned in `rust-toolchain.toml` (rustup picks it up). |
| **System packages** | `sudo apt install build-essential pkg-config libasound2-dev libxkbcommon-dev libxcb-xfixes0-dev libxcb-shape0-dev libxcb-xkb-dev libdbus-1-dev liblilv-dev lv2-dev` |
| **Ableton Link** (optional `link` feature) | `cmake` and a C++ compiler |

## Quick start

```bash
git clone <repo> kapellmeister && cd kapellmeister
cp .env.example .env    # optional: API keys for the agents
./start.sh              # build the app and its plugin helper, then launch
```

## Scripts

| Script | What it does |
|---|---|
| `./start.sh` | Release build of `kapellmeister` and `km-host`, then launch (`--dev`: debug build, verbose log) |
| `./scripts/run-tests.sh` | Unit tests (`--coverage`: HTML report, `--watch`: re-run on change) |
| `./scripts/build-all.sh` | Release binaries of the app and the helper into `dist/` |
| `./scripts/bump-version.sh <version>` | Set the version, commit, and tag a release |

## Real-time priority for plugin helpers

Each plugin runs in its own helper process with a real-time audio thread. On a
desktop the priority comes from RTKit, whose defaults (15 processes, 25
threads, 25 requests per 20 s per user) leave room for only about seven
helpers. To raise them:

```bash
sudo mkdir -p /etc/systemd/system/rtkit-daemon.service.d
sudo tee /etc/systemd/system/rtkit-daemon.service.d/kapellmeister.conf >/dev/null <<'EOF'
[Service]
ExecStart=
ExecStart=/usr/libexec/rtkit-daemon --processes-per-user-max=128 --threads-per-user-max=256 --actions-per-burst-max=256
EOF
sudo systemctl daemon-reload && sudo systemctl restart rtkit-daemon
```

The empty `ExecStart=` clears the original command. To undo, remove the file
and run the last line again.

## Layout

The repository is a Cargo workspace.

| Path | What lives there |
|---|---|
| `src/main.rs` | Command line, logging, the HTTP API thread, the window |
| `src/ui/` | The window (`mod.rs`), grayscale theme, widgets, window icon |
| `src/api/` | HTTP API (axum); `guard.rs` decides who may call it |
| `src/llm/` | Cloud model backend and accounting, reply repair, strict tool schemas, style briefs, speech |
| `src/config.rs`, `src/secrets.rs` | `config.json` (providers, models, speech); API keys from the environment or `.env` |
| `src/console.rs` | Logging to stderr and to the console pane |
| `src/history.rs` | Labelled undo and redo over snapshots |
| `src/music/`, `src/sequencer/`, `src/midi/` | Scales and chords; rhythm helpers; Standard MIDI File and MIDI clock helpers |
| `src/audio/` | Audio analysis and the master's safety limiter |
| `src/sync/link.rs` | Ableton Link (optional `link` feature) |
| `crates/km-ipc` | Control socket protocol and the shared-memory hand-over between app and helper; the only engine crate the app links |
| `crates/km-host` | The helper process: hosts one CLAP, VST3 or LV2 plugin (`lv2` feature), its audio thread and its editor window |
| `crates/km-test-plugin` | Tiny CLAP plugins for tests (no real plugin can be installed in CI) |
| `crates/km-probe`, `crates/km-probe-io` | Measurement programs: hand-over cost, real-time grants, faults, editors; MIDI output timing, audio output latency |

CI fails if a plugin-hosting library ever appears in the app's own dependency
tree: plugins run only in helper processes.

## Tests

```bash
cargo test --workspace                 # no network, no audio device, no display
cargo test -p km-host --features lv2   # the LV2 backend's unit tests
```

Tests that need real plugins (Surge XT in `~/.clap`, `~/.vst3`, `~/.lv2`), a
display, or an API key are `#[ignore]`d; calls to model providers are billed.

```bash
cargo test -p km-host --test clap -- --ignored --test-threads=1
cargo test -p km-host --test vst3 -- --ignored --test-threads=1
cargo test -p km-host --features lv2 --test lv2 -- --ignored --test-threads=1
cargo test live_ -- --ignored --nocapture   # billed
```

# Kapellmeister - Developer setup

## Requirements

| | |
|---|---|
| **OS** | Linux (Ubuntu 22.04 or later). Plugin windows need X11 or XWayland. |
| **Rust** | The toolchain pinned in `rust-toolchain.toml` (rustup picks it up). |
| **System packages** | `sudo apt install build-essential clang cmake pkg-config libasound2-dev libxkbcommon-dev libxcb-xfixes0-dev libxcb-shape0-dev libxcb-xkb-dev libdbus-1-dev liblilv-dev lv2-dev` |
| **Audio warping** | Signalsmith Stretch requires a C++14 compiler and libclang for Rust bindings, even when Link is disabled. On Ubuntu the `clang` package pulls in libclang. |
| **Ableton Link** (default `link` feature) | `cmake` and a C++ compiler |

For the X11 performance recorder, install `ffmpeg` and `x11-utils`. Application audio capture also uses `pactl` and `parec` from `pulseaudio-utils` with PulseAudio or PipeWire-Pulse.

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
| `./scripts/run-tests.sh` | Unit tests, coverage (`--coverage`), watch mode (`--watch`) or the local plugin suites (`--plugins`) |
| `./scripts/acceptance.sh` | The acceptance suite on a virtual display: report and screenshots in `target/acceptance/` (`--billed`: the billed scenarios too) |
| `./scripts/build-all.sh` | Release binaries of the app and the helper into `dist/` |
| `./scripts/bump-version.sh <version>` | Set the version, commit, and tag a release |
| `demo/record-demo.sh [OUTPUT.mp4] --seconds N` | Record the running window and its playback stream. Use `--no-audio` for video alone. |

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
| `src/main.rs` | Command line, logging; starts the conductor, the audio engine (or the clock without a device), the plugin supervisor, MIDI output, HTTP API and window |
| `src/model/` | The project: tracks, clips, notes, tempo, locks; what plays |
| `src/command/` | The command set, transactions and their pure `apply`; text for agents (`digest.rs`) |
| `src/conductor.rs` | The thread that owns the session: transactions, bar-line landing, undo, log |
| `src/sequencer/render.rs` | Playback snapshots and the sample-accurate, allocation-free block renderer |
| `src/engine/mod.rs`, `src/engine/routing.rs` | The audio callback renders notes and audio clips, runs plugin chains in routing order and sends the master through the safety limiter. Independent chains in the same layer can run in parallel. |
| `src/engine/mix.rs` | The mix plan: chains, faders, sends, buses, the master and the delay lines that keep every path in time |
| `src/engine/supervisor.rs` | One helper process per plugin, instrument or insert: starts, watches, stops and reloads them; plugin windows, parameters and states |
| `src/engine/registry.rs` | The plugins on this machine: found, scanned by `km-host scan`, cached in `~/.kapellmeister/plugins.json` |
| `src/engine/device.rs` | The output device, its settings (`~/.kapellmeister/settings.json`), the audio thread's core and the cores for parallel chains, kept awake |
| `src/clock.rs` | Renders blocks ahead of real time for the MIDI output when no audio device plays |
| `src/paths.rs` | `~/.kapellmeister/` (or `$KAPELLMEISTER_HOME`) and where the helper binary is |
| `src/ui/` | The window, clip and timeline editors, instrument and mixer panels, MIDI routing, monitor and Devices |
| `src/api/` | HTTP command and project routes, the MCP server, plugin engine and MIDI. `guard.rs` controls access |
| `src/llm/` | Model backends, tool schemas, spending, style briefs and speech |
| `src/config.rs`, `src/secrets.rs` | `config.json` (providers, models, speech); API keys from the environment or `.env` |
| `src/console.rs` | Logging to stderr and to the console pane |
| `src/history.rs` | Labelled undo and redo over snapshots |
| `src/music/`, `src/sequencer/`, `src/midi/` | Scales and chords; rhythm helpers; MIDI output and routes through the ALSA sequencer (`seq.rs`, `io.rs`, `router.rs`, `rules.rs`, `studio.rs`), Standard MIDI File and MIDI clock helpers |
| `src/audio/` | Audio analysis and the master's safety limiter |
| `src/sync/link.rs` | Ableton Link (default `link` feature) |
| `crates/km-ipc` | Control socket protocol and the shared-memory hand-over between app and helper; the only engine crate the app links |
| `crates/km-host` | The helper process: hosts one CLAP, VST3 or LV2 plugin (`lv2` feature), its audio thread and its editor window |
| `crates/km-test-plugin` | The test instrument as CLAP, VST3 and LV2 from one library (no real plugin can be installed in CI); the tests build the VST3 and LV2 bundles around it |
| `crates/km-probe`, `crates/km-probe-io` | Measurement programs: hand-over cost, real-time grants, faults, editors; MIDI output timing, audio output latency |
| `tests/acceptance/` | The acceptance suite: the real app, driven through its window and API, heard through a private sound server |

CI fails if a plugin-hosting library ever appears in the app's own dependency
tree: plugins run only in helper processes.

## Tests

```bash
cargo test --workspace                 # no network, no audio device, no display
cargo test -p km-host --features lv2   # the LV2 backend too
```

`crates/km-host/tests/formats.rs` runs the same tests against the test
instrument in every format the build hosts: descriptor, parameters, a note
on its exact frame, a parameter change at its exact frame, state into a
second helper, and an editor it does not have.

The engine tests run the in-repository test plugin in real helper processes.
`cargo test --workspace` builds the helper first; a plain `cargo test` needs
`cargo build -p km-host` once (outside CI the tests are skipped with a note
without it). With Surge XT installed, one test plays A4 through the engine in
each format the helper was built with and checks pitch and level:

```bash
cargo build -p km-host --features lv2
cargo test surge_xt -- --ignored --nocapture
```

For the local plugin suites, install Surge XT and Surge XT Effects in
`~/.clap`, `~/.vst3` and `~/.lv2`. Install the virtual display packages once
on the machine or container that runs the tests.

```bash
sudo apt install --no-install-recommends xvfb openbox xauth x11-utils libgl1-mesa-dri
```

```bash
./scripts/run-tests.sh --plugins                               # all three plugin formats
./scripts/run-tests.sh --plugins surge_editor_embeds_and_paints # one CLAP editor test
```

Each invocation starts a private 1920×1080 X11 display and waits for Openbox
before opening any editors. Use the same wrapper for development or debugging.
Keep the app and its screenshot or inspection commands in the same invocation
so they share the display.

```bash
./scripts/with-xvfb.sh cargo run -- --no-api --log debug
```

### Acceptance suite

`tests/acceptance` tests the real app the way a user meets it. It starts the
binary cargo just built with `--ui-test` on a virtual display and a private
PulseAudio server, with folders, a port and plugin search paths of its own;
finds controls by stable ID, role or accessible name in `GET /api/ui/tree`; clicks, drags and types through
XTest; and records the output to check pitch and level. Scenario names give
their tier: `ci_` (the test plugin and the stand-in model, also in CI),
`local_` (Surge XT on this machine) and `billed_` (a real model). Install the
packages once:

```bash
sudo apt install --no-install-recommends xvfb openbox xauth x11-utils \
  pulseaudio pulseaudio-utils libasound2-plugins \
  libgl1 libglx-mesa0 libgl1-mesa-dri libegl1 libegl-mesa0 libxkbcommon-x11-0 \
  imagemagick
```

```bash
./scripts/acceptance.sh             # ci_ and local_; --billed adds billed_
./scripts/acceptance.sh --ci-only
```

The launcher runs two scenarios at a time by default, each in a separate process
on its own virtual display. Pass `--jobs 1` for a serial run or `--jobs N` to
set the parallelism. A scenario still running after 240 s is stopped and
reported as timed out. Each run writes `target/acceptance/<UTC stamp>-<unique suffix>/`: `report.md` with a row per
scenario, and a folder per scenario with the app's log and screenshots, and
after a failure the UI tree, the project and the last recording.
`scripts/acceptance.sh` adds a contact sheet of every screenshot when
ImageMagick's `montage` is installed. The suite refuses to run outside
`scripts/with-xvfb.sh`, so its synthetic input never reaches a real desktop.

The `ci_` and `local_` agent scenarios run on a stand-in script
(`--mock-script`) and cost nothing. The `billed_` scenarios (steps 5, 6 and 9)
run the Producer's configured model for every agent, each in its own app with
a spending limit of $0.12, $0.23 and $0.15, $0.50 together; the report's Spend
column shows what each spent. The app finds its key in the environment, or in
the checkout's `.env`, which the suite links into each scenario's working
folder without reading it.

Live model tests require an API key and incur charges. Run them explicitly
with `cargo test live_ -- --ignored --nocapture`.

The MIDI timing test plays notes through the ALSA "Midi Through" port and
checks their spacing; it refuses to run if anything else listens there.

```bash
cargo test midi_loopback -- --ignored --nocapture
```

The routing tests run end to end through the sequencer with test clients of
their own: a route that waits for its ports, a virtual port, ports that go
away, notes played into a track, recording on exact ticks, learning a
controller, and panic.  They take turns, as learning listens to every port.

```bash
cargo test midi_thru -- --ignored
```

### MIDI sync, device profiles and Link

These MIDI checks create ALSA software ports. The Link check starts two peers in a private loopback network. Run it after building the default features so Cargo has the dependencies locally.

```bash
cargo test -p kapellmeister --lib midi_clock_alsa_loop -- --ignored
cargo test -p kapellmeister --lib midi_device_reaches -- --ignored
unshare --user --map-root-user --net sh -ec '
  ip link set lo up
  ip route add 224.0.0.0/4 dev lo
  cargo test --offline -p kapellmeister --lib link_peers_exchange_tempo -- --ignored
'
```

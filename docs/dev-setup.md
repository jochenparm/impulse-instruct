# Impulse Instruct - Developer Setup

Build instructions, architecture notes, HTTP API reference, and contributor setup.

---

## Requirements

| | |
|---|---|
| **API key** | An OpenAI and/or Anthropic platform key in the environment or `.env` (see `.env.example`). Without one the app runs in mock mode. |
| **OS** | Linux (Ubuntu 22.04+); Windows cross-compile via cargo-xwin |
| **Rust** | pinned in `rust-toolchain.toml` (edition 2024) |
| **Network** | Outbound HTTPS/WSS to the model providers. A TLS-intercepting proxy that blocks them leaves you in mock mode or with provider errors. |
| **MP3 export** (optional) | `apt install ffmpeg` |
| **Terminal font** | JetBrains Mono, Fira Code, or any Nerd Font for the graphical banner |

---

## Quick start

```bash
# 1. Clone
git clone <repo> impulse-instruct && cd impulse-instruct

# 2. Add an API key (optional; without one you get mock mode)
cp .env.example .env && $EDITOR .env

# 3. Run
cargo run --release                  # cloud model if a key is set, else mock
cargo run -- --mock                  # canned responses, no API calls
cargo run -- --log debug             # verbose logging
```

---

## Scripts

| Script | What it does |
|--------|-------------|
| `cargo run` | Build and launch (cloud model if a key is set, else mock; HTTP API on 127.0.0.1:8765) |
| `cargo run -- --mock` | Launch with canned responses, no API calls |
| `cargo run -- --no-api` | Launch without the HTTP/MCP API |
| `./start.sh` | Build + launch (release) |
| `./start.sh --dev` | Build + launch (debug + verbose) |
| `./scripts/run-tests.sh --coverage` | Unit tests + HTML coverage report |
| `IMPULSE_LIVE_MODEL=<provider>:<model> cargo test live_ -- --ignored` | Billed live checks against a real model and the speech endpoint (need a key) |
| `./scripts/build-all.sh` | Linux + Windows EXE → `dist/` |

Windows `.bat` equivalents mirror every `.sh` script.

---

## Architecture

```
┌─────────────────────────────────────────────────┐
│  UI Thread (egui)                                │
│  reads/writes AppState via Arc<RwLock<>>         │
│  pushes AudioParams + AudioCommands via rtrb     │
└──────────────┬──────────────────────────────────┘
               │ rtrb ring buffer (lock-free)
               ▼
┌─────────────────────────────────────────────────┐
│  Audio Thread (cpal, real-time)                  │
│  sequencer clock → triggers → DSP → output       │
│  writes MIDI clock bytes to rtrb                 │
└─────────────────────────────────────────────────┘
               │ rtrb ring buffer (u8 bytes)
               ▼
┌─────────────────────────────────────────────────┐
│  MIDI Clock Out Thread (midir)                   │
│  drains rtrb → sends 0xF8/0xFA/0xFC bytes        │
└─────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────┐
│  LLM Thread                                      │
│  lane pipeline: planner + one call per lane      │
│  prompt → HTTPS → JSON params → apply_llm_update()│
│  HttpBackend (OpenAI / Anthropic), or mock turn  │
└─────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────┐
│  MIDI In Thread (midir + ALSA)                   │
│  NoteOn/Off → bass synth trigger + live record   │
│  CC → synth params                               │
└─────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────┐
│  HTTP Thread (tokio, port 8765)                  │
│  REST + MCP endpoints → read/write AppState      │
│  127.0.0.1 unless --api-host; api::guard in front │
└─────────────────────────────────────────────────┘
```

All DSP is pure functions. The audio callback never allocates or locks. See `CLAUDE.md` for the full coding-style guide and invariants.

### Key source files

| Path | Purpose |
|------|---------|
| `src/state/mod.rs` | Single `AppState` struct; all state transitions are pure functions |
| `src/audio/dsp.rs` | All DSP: 303 ladder filter, 808/909 voices, reverb, delay |
| `src/audio/mod.rs` | cpal stream + rtrb ring buffer |
| `src/sequencer/mod.rs` | 16-step clock as a pure function |
| `src/llm/mod.rs` | LLM inference thread; `SamplingParams`; mock mode |
| `src/llm/prompt.rs` | System prompt builder + JSON schema |
| `src/api/mod.rs` | axum HTTP/MCP API |
| `src/ui/mod.rs` | egui app shell |
| `src/ui/panels/` | One file per synth panel |

---

## HTTP / MCP API

The API is on by default and listens on `127.0.0.1:8765`:

```bash
cargo run                          # API on 127.0.0.1:8765
cargo run -- --port 9000           # custom port
cargo run -- --no-api              # disabled
cargo run -- --api-host 0.0.0.0    # reachable from the network; needs IMPULSE_API_TOKEN
```

Every request passes `api::guard`: a non-loopback `Origin` is refused (403), as is a
non-loopback `Host` on a loopback bind, so pages on other origins cannot reach it,
including blind POSTs and the WebSocket. With a non-loopback `--api-host` the server
refuses to start unless `IMPULSE_API_TOKEN` is set, and then requires
`Authorization: Bearer <token>` on every request. curl, scripts and MCP clients on the
same machine need nothing.

### Endpoints

```
GET  /api/state          Full AppState as JSON
GET  /api/schema         JSON Schema for all parameters
POST /api/prompt         { "prompt": "make it acid" }
POST /api/params         { "params": { "tb303": { "cutoff": 0.4 } } }
POST /api/lock           { "paths": ["tb303.cutoff"] }
POST /api/unlock         { "paths": ["tb303.cutoff"] }
POST /api/sequencer/play
POST /api/sequencer/stop
```

### Examples

```bash
curl -X POST http://localhost:8765/api/prompt \
  -H "Content-Type: application/json" \
  -d '{"prompt": "make it acid"}'

curl -X POST http://localhost:8765/api/params \
  -H "Content-Type: application/json" \
  -d '{"params": {"bass": {"cutoff": 0.4, "resonance": 0.8}}}'

curl -X POST http://localhost:8765/api/lock \
  -H "Content-Type: application/json" \
  -d '{"paths": ["bass.cutoff"]}'
```

---

## Parameter reference

The full JSON Schema is available at runtime via `GET /api/schema`.

Key paths (all floats 0–1 unless noted):

| Path | Description |
|------|-------------|
| `bass.cutoff` | Filter cutoff (0=dark, 1=bright) |
| `bass.resonance` | Resonance / squelch |
| `bass.env_mod` | Filter envelope depth |
| `bass.decay` | Filter envelope decay |
| `bass.waveform` | `"Saw"` / `"Square"` / `"Supersaw"` |
| `bass.filter_mode` | `"Lowpass"` / `"Highpass"` / `"Bandpass"` |
| `sequencer.bpm` | Tempo (40–250 BPM) |
| `sequencer.swing` | Shuffle amount |
| `sequencer.root_note` | Key root (0=C … 11=B) |
| `sequencer.scale` | `"Major"` / `"NaturalMinor"` / `"Dorian"` / `"Pentatonic"` / … |
| `fx.reverb_mix` / `reverb_size` | Reverb wet/dry, room size |
| `fx.delay_mix` / `delay_feedback` / `delay_time` | Delay |
| `fx.bitcrush_mix` / `bitcrush_bits` / `bitcrush_rate` | Bitcrush |
| `fx.eq_low_gain` / `eq_mid_gain` / `eq_hi_gain` | 3-band EQ (−1..+1 → ±12 dB) |
| `lfo[0..3].rate` / `.depth` / `.target` / `.waveform` | LFO modulation matrix |

Step arrays accept three formats:
- Index list: `[0, 4, 8, 12]` - active step indices; all others cleared
- Inline: `[1,0,0,0,1,0,0,0,…]` - full 16-value boolean array
- Clear: `[]` - silence all steps

---

## Windows build

```bash
# On Linux host - cross-compile for Windows
sudo apt install clang lld cmake ninja-build
cargo install cargo-xwin
./scripts/build-all.sh
# → dist/impulse-instruct-windows-x86_64.exe
```

**Ubuntu LLVM symlink note:** Ubuntu installs LLVM tools with version suffixes
(`llvm-lib-18`, `llvm-dlltool-18`, etc.) but does not create plain-name aliases.
`cc-rs` (used by the `ring` crate) looks for `llvm-lib` without a suffix and will
fail with `failed to find tool "llvm-lib"`. Create the aliases once:

```bash
sudo ln -sf /usr/bin/llvm-lib-18     /usr/local/bin/llvm-lib
sudo ln -sf /usr/bin/llvm-dlltool-18 /usr/local/bin/llvm-dlltool
sudo ln -sf /usr/bin/llvm-ar-18      /usr/local/bin/llvm-ar
```

`build-all.sh` attempts this automatically and prints the exact commands if it
can't (e.g. no sudo in CI). Adjust the version suffix to match whatever
`ls /usr/bin/llvm-lib-*` returns on your machine.

---

## Models

Providers and models are data in `config.json`; a model id is `<provider>:<model>`.

| Field | Meaning |
|-------|---------|
| `providers[]` | `name`, `kind` (`openai` = chat-completions, `anthropic` = messages), `base_url` (with version prefix), `key_env` (name of the key variable) |
| `models[]` | `id` plus optional `extra`: request fields deep-merged into the body (`null` deletes a key), e.g. reasoning effort |
| `token_budget` | Session token budget for inference and speech; 0 = unlimited |
| `tts_model`, `tts_voices`, `tts_instructions` | Speech model (Realtime API), the voices a TTS module may pick, and how the model should read a line |

The first configured model whose provider key is present is the default. Keys are looked
up through `src/secrets.rs` (environment, then `.env`) at call time and are never stored
in `AppState`. The lane schema is embedded in the prompt; no sampling parameters are sent.

---

## Crate versions (locked)

| Crate | Version | Purpose |
|-------|---------|---------|
| egui / eframe | 0.37 | UI |
| cpal | 0.18 | Audio I/O |
| axum | 0.8 | HTTP API |
| ureq | 3 | HTTPS client (model providers) |
| tungstenite | 0.29 | WebSocket client (Realtime speech) |
| midir | 0.11 | MIDI |
| rtrb | 0.4 | Lock-free audio ring buffer |
| parking_lot | 0.13 | RwLock for AppState |
| crossbeam-channel | latest | Thread communication |

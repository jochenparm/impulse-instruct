# Impulse Instruct - Claude Code Guide

## Build & run

```bash
cargo check                          # fast type-check, no binary
cargo build                          # debug build
cargo run                            # run (cloud model if a key is set, else mock; HTTP API on 127.0.0.1)
cargo run -- --mock                  # canned responses, no API calls
cargo run -- --no-api                # run without HTTP/MCP API
cargo run -- --model openai:gpt-6-luna --log debug
cargo test                           # unit tests (split across src/tests/), no network
IMPULSE_LIVE_MODEL=openai:gpt-6-luna cargo test live_ -- --ignored   # billed live checks, need a key
./start.sh                           # build + launch (release)
./start.sh --dev                     # build + launch (debug + verbose)
./scripts/run-tests.sh --coverage    # HTML coverage report
./scripts/build-all.sh               # Linux + Windows EXE → dist/
./scripts/download-samples.sh <pack> # fetch CC-licensed sample packs (salamander/sso/vsco2/instruments-all + reference-only amen/textures/wavetables/impulses)
```

API keys come from the environment or a `.env` file in the working directory
(`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`; see `.env.example`). This is a cloud-only
fork of Tok/impulse-instruct with no local-model path. It never merges back: do not
push to, or open pull requests against, the original repository. `main` is protected;
changes land through a pull request on this repository.

Windows equivalents (`.bat` files mirror every `.sh` script):
```
start.bat                            # build + launch
scripts\run-tests.bat
scripts\build-all.bat
scripts\download-samples.bat
```

## Architecture - what lives where

| Path | Purpose |
|------|---------|
| `src/state/mod.rs` | Single `AppState` struct. All state transitions are **pure functions** at the bottom of this file. Start here when adding new parameters. |
| `src/audio/dsp.rs` | All DSP synthesis: 303 ladder filter, 808/909 voices, reverb, delay. Pure functions only - **no allocations inside `process_block()`**. |
| `src/audio/mod.rs` | cpal stream + rtrb ring buffer. Audio callback reads from rtrb, never touches `Arc<RwLock<AppState>>`. |
| `src/sequencer/mod.rs` | 16-step clock as a pure function: `advance_clock(ClockState, &SequencerState, block_size, sr) → (ClockState, Vec<TriggerEvent>)` |
| `src/llm/mod.rs` | LLM inference thread: one lane-pipeline turn per request through `HttpBackend`; a canned mock turn when no usable model is configured (`--mock`, missing key). |
| `src/llm/backend.rs` | Cloud backend: OpenAI chat-completions and Anthropic messages wire formats, error taxonomy, session token counter. Everything but `post` is pure. |
| `src/llm/pipeline.rs` | The only inference path: planner + one call per lane (`PipelineBackend` trait is the seam; tests plug in canned replies). |
| `src/llm/lanes.rs`, `lane_composition.rs` | Per-lane prompts and JSON schemas (the schema is embedded in the prompt, not grammar-enforced). |
| `src/llm/schema.rs` | `param_json_schema()` — every LLM-writable parameter, served by `GET /api/schema`. |
| `src/llm/tts.rs` | Cloud speech through the Realtime API (WebSocket); opt-in per TTS module. |
| `src/config.rs` | `config.json`: providers, models (with per-model `extra` request fields), speech model and voices, session token budget. |
| `src/secrets.rs` | API keys and the API token: environment first, then `.env`. Never copied into `AppState`. |
| `src/api/mod.rs` | axum HTTP/MCP API, on by default (`--no-api` disables), bound to 127.0.0.1 unless `--api-host`. |
| `src/api/guard.rs` | Who may call the API: `Origin`/`Host` check always, Bearer token for non-loopback binds. |
| `src/midi/mod.rs` | midir input (CC→param mapping, NoteOn/Off → live record) + MIDI clock output (MidiClockOutput struct). |
| `src/ui/mod.rs` | egui app: 5 panels (Sequencer / 303 / 808 / 909 / FX) + AN1X + Hoover sub-panels. |
| `src/ui/theme.rs` | Grayscale palette - **all UI colors must satisfy R=G=B** (no tint). Huth *Farbige Noten* colors are the only exception (note highlights). See `docs/ui-design.md`. |
| `src/state/rack.rs` | Modular rack: `ModuleKind`, `RackModule`, `Cable`, `FxPlan`, cycle detection. See `docs/rack.md`. |
| `src/state/fx_plan.rs` | `compile_fx_plan()` — Kahn's topo-sort over FX cable graph into `FxPlan`. |
| `src/state/agent_presets.rs` | Agent line-up presets (Solo/Duo/Swarm/Crew/Voices); every preset agent inherits the global model. |
| `src/ui/widgets.rs` | Chrome knob, glass slider, embossed button, step button, LED, XY pad, oscilloscope, ADSR visualizer. |
| `src/ui/panels/` | One file per synth panel (bass, 808, 909, hoover, an1x, fx, sequencer). |
| `src/state/transitions.rs` | Pure state transition functions (all the `toggle_*`, `set_*`, `apply_*`, `bank_*`, `chain_*` fns). |
| `src/tests/mod.rs` | Test submodule index. |
| `src/tests/seq_tests.rs` | Sequencer, euclidean, step array, probability tests. |
| `src/tests/state_tests.rs` | State, expand steps, transition, bank/chain tests. |
| `src/tests/llm_tests.rs` | Prompt, instruction, music theory, DSP tests. |

## Coding style

Read **[docs/coding-guide.md](docs/coding-guide.md)** before writing significant new code
or refactoring. It covers pure functions, state transitions, audio callback invariants,
testing patterns, and the pre-commit checklist with examples.

Quick summary of the key rules:

- Core logic (state transitions, sequencer, DSP math) must be **pure functions** — same
  inputs → same output, no side effects, no hidden state.
- State transitions take ownership and return new state: `fn toggle_x(state: AppState) -> AppState`.
- Lock `Arc<RwLock<AppState>>` only for the duration of a `.clone()`, never across inference or I/O.
- **No allocations inside `process_block()` or the cpal callback.** No `Vec::new()`, no locks.
- Every new pure function gets a test in `src/tests/`.
- **Toolchain alignment**: the Rust version is pinned via `rust-toolchain.toml`
  to keep local pre-commit clippy and CI clippy on the same lint set. CI runs
  `cargo clippy -- -D warnings` against `@stable`; if local were one minor
  behind, new clippy lints would sneak past the pre-commit hook and fail CI
  (e.g. `collapsible_match` landed in 1.95). To bump Rust: edit the channel
  in `rust-toolchain.toml`, run `cargo clippy -- -D warnings` locally until
  clean, then commit. Don't add a `#[allow(clippy::...)]` to silence a CI
  failure — fix the underlying pattern instead.

---

## Key invariants - do not break these

1. **Audio callback is allocation-free.** No `Vec::new()`, no `.clone()`, no locks inside `process_block()` or the cpal callback closure.
2. **AppState is never locked from the audio thread.** Audio reads params via the rtrb `Consumer<AudioCommand>` only.
3. **State transitions are pure functions.** `apply_llm_update`, `toggle_drum_step`, `lock_param` etc. take ownership, return new state. No `&mut AppState` methods.
4. **LLM cannot override locked params.** `AppState.llm.locked_params: HashSet<String>` - checked in `apply_llm_update`. Touching a UI knob adds its dot-path to this set.
5. **API keys never enter `AppState`.** It is served by `GET /api/state` and the websocket and written to session/project files. Look keys up through `secrets::get` at call time.
6. **Every cloud call is billed.** New code that calls a provider must count its tokens through `backend::add_session_tokens` and respect the session budget; the jam loop must never re-fire a cloud model back-to-back.
7. **The HTTP API stays behind `api::guard`.** Don't add routes outside the guarded router, and don't re-open CORS.

## Adding a new synth parameter

1. Add field to the relevant state struct in `src/state/mod.rs`
2. Add it to `AudioParams` snapshot in `src/audio/dsp.rs`
3. Handle it in `AudioParams::from_app_state()`
4. Use it in `DspState::process_block()` or a voice's `process()` method
5. Add to `apply_llm_update()` in `src/state/mod.rs`
6. Add to the JSON schema in `src/llm/schema.rs` (`param_json_schema()`) and to the owning lane's schema in `src/llm/lanes.rs`
7. Add a knob/control in the relevant UI panel in `src/ui/mod.rs`

## Crate versions (locked)

- egui/eframe 0.37 - UI (panels attach to the root `Ui` via `App::ui`; translucent colours go through `theme::rgba_unmultiplied` / `theme::white_alpha`, not `Color32::from_rgba_unmultiplied`, to keep egui 0.28's linear-light alpha)
- cpal 0.18 - audio I/O
- axum 0.8 - HTTP (route params use `/{param}`, not `/:param`)
- ureq 3 - HTTPS client for the model providers (one shared agent, connection reuse)
- tungstenite 0.29 - blocking WebSocket client for Realtime speech
- midir 0.11 - MIDI
- rtrb 0.4 - lock-free audio ring buffer
- parking_lot 0.13 - `RwLock<AppState>` (not reentrant: never call `.read()`/`.write()` while holding a guard on the same thread)

## LLM integration

Agents run on cloud models. A model id is `<provider>:<model>`; providers and offered
models are data in `config.json` (defaults: `anthropic:claude-haiku-5-5`,
`openai:gpt-6-luna`), and the first configured model whose key is present is the default.

- Mock mode: `--mock`, or no usable key — canned JSON from prompt keywords + the instruction set, no network.
- Every turn is the lane pipeline: a heuristic or planner call picks lanes, then one call per lane.
  An agent only runs lanes its control cables reach.
- The lane's JSON Schema is appended to the system prompt; no provider strict mode and no
  sampling parameters are sent. Model-specific request fields live in the model's `extra` in `config.json`.
- Replies go through `split_thinking` → `repair_json` (tolerates code fences and prose) →
  `filter_lane_output` → `apply_llm_update` (respects `locked_params`).
- The settings lane may carry agent actions (`settings`, `save_project`); any lane may carry a
  spoken `mc_line` in MC/DJ mode. `take_lane_meta` lifts both out before the update is applied.
- Spend guards: 4-bar minimum between jam turns, exponential back-off after failed turns,
  session token budget (`token_budget`), no retry for provider errors or billed non-answers.
- LLM outputs JSON only - step arrays use compact formats: index list `[0,4,8,12]` or inline `[1,0,…]` or clear `[]`

## HTTP API (port 8765, loopback only by default)

Requests with a non-loopback `Origin` or `Host` are refused. `--api-host <addr>` binds
another address and then requires `Authorization: Bearer $IMPULSE_API_TOKEN`.

```
GET  /api/state          full AppState as JSON
GET  /api/schema         parameter JSON schema
POST /api/prompt         { "prompt": "make it acid" }           (one_shot default true)
POST /api/prompt         { "prompt": "jam", "one_shot": false }  (self-perpetuates while heat>0)
POST /api/params         { "params": { "tb303": { "cutoff": 0.4 } } }
POST /api/lock           { "paths": ["tb303.cutoff"] }
POST /api/unlock         { "paths": ["tb303.cutoff"] }
POST /api/sequencer/play
POST /api/sequencer/stop
GET  /api/song                                    returns { chain, overrides, enabled, pos, repeat_count }
POST /api/song           { "chain": [0,1,2], "overrides": [{ "style": "jungle", "repeats": 2 }, {}, { "bpm": 140.0 }], "enabled": true }
POST /api/scroll         { "target": "voice" }  (global/voice/fxmod/bass/808/fx/…)
POST /api/scroll         { "target": "bass", "collapse_others": true }  focus mode
POST /api/preset         { "name": "Crew" }     (Solo/Duo/Swarm/Crew/Voices)
POST /api/style          { "id": "drum_and_bass" }  set global style + propagate to agents (id=null clears)
POST /api/randomize                              random style + auto-rack + LLM "generate from scratch"
POST /api/amen           { "path": "samples/amen/foo.wav" }  load a specific amen sample
POST /api/amen           { "random": true }     load a random sample from samples/amen/
POST /api/granular       { "path": "samples/textures/pad.wav" }  load a granular texture
POST /api/granular       { "random": true }     load a random sample from samples/textures/
POST /api/sample         { "path": "samples/instruments/piano_C4.wav" }  load a specific sample-instrument recording
POST /api/sample         { "random": true }     load a random sample from samples/instruments/
POST /api/flip           { "show_back": true }   (true=cables, false=knobs)
POST /api/rack/reset                              strip to sequencer + master + console
POST /api/rack/random    { "seed": 42 }            wipe + drop random voices/FX/LFOs (Eurorack patch generator); seed optional
POST /api/morph          { "prompt": "evolve from cathedral to dystopia", "bars": 8, "calls": 8 }   AI patch morph — schedules N LLM nudges across N bars (calls defaults to bars; capped at 4× bars)
POST /api/midi/granulise { "voice": "bass", "voice_index": 0, "density": 0.7, "repeat_chance": 0.2, "pitch_jitter_st": 5, "seed": 42 }   MIDI granuliser — scatter triggers in the named voice's pattern (density drops, repeat doubles, pitch_jitter_st transposes ±N st)
POST /api/midi/granulise { "in_path": "in.mid", "out_path": "out.mid", "density": 0.7, ... }   File-to-file granulise — read SMF, granulise, write SMF (out_path defaults to in_path = in-place)
POST /api/rack/add       { "kind": "808" }        add module, returns { "id": N }
POST /api/rack/agent     { "persona": "BASS", "scope": ["bass"], "model": "openai:gpt-6-luna", "mode": "mc", "tts": true }   (model optional; must be an offered id, else the agent inherits)
POST /api/rack/cable     { "from": 1, "to": 5, "kind": "audio", "audio_gain": 0.4 }  connect modules (default kind: control; audio_gain 0..1.5, optional)
POST /api/rack/cable_gain{ "from": 1, "to": 5, "gain": 0.8 }  set per-cable audio gain (feedback-edge clamp applies automatically)
POST /api/rack/mod_cable { "from": 7, "to": 1, "slot": 0, "depth": 0.5 }  LFO→Mod-In jack
POST /api/rack/mod_target{ "module": 1, "slot": 0, "targets": ["BassPan", "BassCutoff"] }
POST /api/rack/mod_depth { "module": 1, "slot": 0, "depth": 0.5 }  per-jack depth 0..1
POST /api/rack/remove    { "id": 5 }              remove module + its cables
POST /api/rack/pad       { "id": 5, "expanded": true, "pair": 1 }  XY pad expand + pair
POST /api/midi/export    { "path": "pattern.mid" }  export sequencer as SMF (Type 1)
POST /api/rack/collapse  { "action": "all" }      all/none/global/voice/fxmod
```

## Not yet implemented

- Rack CV cables driving LFO targets (cables are visual; LFO targets set via state field)
- Multiple LLM instances per inference (multi-turn within one cycle)

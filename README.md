# Impulse Instruct

> **Cloud fork.** This is a fork of [Impulse Instruct](https://github.com/Tok/impulse-instruct) by Lukas Steiger (MIT). The original runs its agents on local models; this fork runs them on OpenAI and Anthropic models through your own API key and has no local-model support.

A **smart synthesizer** with a virtual production team living inside it. Multiple language-model agents collaborate — each with its own persona, scope, and model — to write patterns, shape sound, and evolve a track in real time. One agent handles bass, another drums, a third sculpts FX, and a conductor coordinates the session. Or run a single agent that controls everything. You decide the lineup.

<p align="center">
  <img src="assets/header.svg" alt="Impulse Instruct" width="800"/>
</p>

You talk to them the way you'd talk to collaborators in the studio. Say "make it acid" and the bass agent adjusts the ladder filter, env mod, resonance, and note density. Say "dark techno, sparse, 132 BPM" and the agents restructure patterns and tighten FX routing to match. Say "keep the kick but change everything else" and the lock system protects what you've dialled in.

The agents run a continuous jam loop, evolving the sound between prompts at a rate you control with the **HEAT** slider. At low heat they nudge filters and rhythm details. At full heat they rewrite patterns, swap instruments, and restructure the FX chain constantly. Agents take turns in round-robin, each bringing its own creative perspective.

The agents run on cloud models (OpenAI and Anthropic), called directly over HTTPS with **your own API key**; the audio engine runs in a dedicated real-time thread and the two communicate through lock-free ring buffers. No GPU is needed.

> **What leaves your machine, and what it costs.** Every agent turn sends your prompt and a summary of the current patch to the model provider, and every spoken MC line sends its text to OpenAI. Both are billed to your key. A session token budget (`token_budget` in `config.json`) hard-stops spending, and the jam loop is paced so it cannot call back-to-back. Without a key the app runs in mock mode with canned responses and makes no network calls.

---

<p align="center">
  <a href="https://www.youtube.com/@Impulse-Instruct/videos">
    <img src="https://img.shields.io/badge/YouTube-Impulse%20Instruct-red?logo=youtube&logoColor=white&style=for-the-badge" alt="Watch Impulse Instruct on YouTube" />
  </a>
  <br/>
  ▶ <a href="https://www.youtube.com/@Impulse-Instruct/videos">youtube.com/@Impulse-Instruct</a> — demo videos of the agents jamming
</p>

<p align="center">
  <img src="assets/screenshots/v0.7.7-intro-band.png" alt="Multi-agent band — bass / drums / FX specialists jamming together under a conductor, each wired to its own instruments via control cables" width="900"/>
</p>
<p align="center">
  <img src="assets/screenshots/v0.7.7-intro-two-voices.png" alt="Sequencer with two bass voices — 32-step wrap, per-voice step rows, accent / slide intensity, pan offsets for stereo separation" width="900"/>
</p>
<p align="center">
  <img src="assets/screenshots/v0.7.7-intro-cables-flip.png" alt="Back panel — auto-wired audio chain from voices through FX into the master, LFOs + mod destinations, control cables from agents to their scoped modules"  width="900"/>
</p>
<p align="center">
  <img src="assets/screenshots/v0.7.7-intro-live-filter.png" alt="Live performance — manual XY-pad filter sweep over an autonomous band, with the cutoff / resonance locks protecting other parameters" width="900"/>
</p>

---

## v0.7.9 — Pre-release

**This is pre-release software.** It works and makes sound, but expect rough edges. The UI is functional but visually unpolished in places.

- **Not ready for hyped live crowds.** The agents are agentic - they make their own creative decisions. That's delightful in the studio and potentially awkward in front of 300 people.
- **Full heat means full rewrite.** The same prompt at the same heat will produce different results each run. That's the point.
- **The synthesis is more limited than the LLM's vocabulary.** The gap between what agents intend and what the synth engine produces is where most of the roughness lives.
- **Windows build is untested.** The cross-compile produces a binary but it hasn't been run on real hardware. Linux is the only verified platform.

See [Known Limitations](#known-limitations) for specifics.

---

## Download

This fork publishes no binaries. Build it from source: install the Rust toolchain (the version is pinned in `rust-toolchain.toml`) and run `./start.sh` (Windows: `start.bat`), which builds and launches. See [docs/dev-setup.md](docs/dev-setup.md) for system packages.

---

## Getting started

### 1 - Add an API key

Copy `.env.example` to `.env` in the directory you start the app from and fill in what you have. Environment variables of the same name take precedence.

```
OPENAI_API_KEY=sk-...        # agents on OpenAI models, and the MC voice
ANTHROPIC_API_KEY=sk-ant-... # agents on Claude models
```

One key is enough: the first configured model whose key is present becomes the default, and you can switch models in the console dropdown. `.env` is git-ignored. Keys are read when needed and never stored in the app state, session or project files.

### 1b - Optional sample packs (free, from the Internet Archive)

Impulse Instruct doesn't bundle audio samples. The **Amen sampler** benefits from user-dropped content: grab a `.zip` from
[archive.org/details/amen-breaks](https://archive.org/details/amen-breaks) or
[amen-breaks-compilation](https://archive.org/details/amen-breaks-compilation)
and extract `.wav` files into `samples/amen/`. The module's GET button opens the page in your browser.

### 2 - Run

Linux:
```bash
./start.sh
```

Windows: `start.bat`.

The startup wizard shows the active model (or tells you no key was found) and offers agent line-ups. Click a preset or press Enter to start.

---

## Models

Providers and models are data in `config.json`. A model id is `<provider>:<model>`.

| Model id | Notes |
|----------|-------|
| `anthropic:claude-haiku-5-5` | Default Claude model: fastest and cheapest of the three. |
| `anthropic:claude-sonnet-5-5`, `anthropic:claude-opus-5-5` | More capable, slower and more expensive per jam cycle. |
| `openai:gpt-6-luna` | Default OpenAI model: the cost-efficient high-volume tier. |
| `openai:gpt-6.2-astra` | OpenAI flagship. |
| `openai:gpt-realtime-2.1-mini` | Speech (`tts_model`); used only by TTS modules that have a voice selected. |

- **Any other model** of a configured provider works with `--model <provider>:<model>`; add it to `models` to see it in the dropdown.
- **Other providers:** add an entry to `providers` (name, wire format `openai` or `anthropic`, base URL, name of the key variable). Any OpenAI-compatible chat-completions service fits.
- **Per-model request fields** (for example reasoning effort) go in the model's `extra` object and are merged into the request body.
- **Each agent can use a different model**; an agent without its own model inherits the console's.
- **Budget:** `token_budget` (default 2,000,000 tokens per session, 0 = unlimited) covers inference and speech. The console shows tokens used against it.

Agent presets (Solo, Duo, Swarm, Crew, Voices) only differ in how many agents there are and what each may touch.

---
## Features

**Synthesis**
- TB-303-style bass synth - saw/square/supersaw with detuned unison, 4-pole Moog ladder filter (LP/HP/BP), sub-oscillator, FM pair, waveshaper, overdrive, per-step accent and slide
- 808-style drum machine - kick with pitch envelope, snare, two hihats, toms
- 909-style drum machine - kick, snare, two hihats, clap, rim
- AN1X-style virtual analog voice - dual oscillator, hard sync, ring mod, two independent ADSRs, two per-voice LFOs, pitch envelope, free EG (8-step drawable envelope)
- Hoover lead synth - supersaw into aggressive highpass sweep
- Standalone noise voice - white/pink/brown with AR envelope, filter LFO, sample-and-hold modulation
- Granular texture voice - overlapping micro-grains from loaded WAV with density, size, position jitter, pitch scatter
- Amen break sampler voice - loop-playback with pitch control

**Sequencer**
- 1 to 64 steps per pattern (default 32), independently configurable per voice (polyrhythm)
- Per-step velocity, probability, ratchet (1-4x), accent, slide
- Euclidean rhythm generator; swing; time signature selector (4/4, 3/4, 5/4, 6/8, 7/8, ...)
- Pattern bank (8 slots); chain playback (up to 8 patterns in sequence)
- Live record from MIDI keyboard; mute/solo per voice; copy/paste

**FX and modulation**
- Reverb, delay (echo), chorus/ensemble, 4-stage phaser, ring modulator
- Waveshaper (pre-FX tanh saturation), bitcrush (bit depth + rate), 3-band EQ, tape saturation, master drive
- Master compressor/limiter; multiband mode (3-band crossover); sidechain compression (kick ducks bass/pad)
- Tape delay with wow/flutter modulation and feedback saturation; reverb freeze (infinite hold)
- Stereo width control (mid/side decorrelation); cross-modulation (bass-AN1X pitch FM, noise-filter)
- Modular rack: drag-to-patch cable connections between voices and FX modules; animated Bezier cables with signal flow dots
- 4-slot LFO matrix - any waveform, BPM-syncable, wireable to any parameter

**Intelligence - multi-agent production team**
- Multiple LLM agents, each with its own persona, model, scope, heat, and style
- Agents take turns in round-robin; each agent only controls the modules it's wired to via control cables
- Cloud backends: OpenAI chat-completions and Anthropic messages wire formats, providers and models configured in `config.json`
- Startup wizard: click-to-apply agent presets (Solo, Duo, Swarm, Crew, Voices)
- Dynamic spawning: agents can request new agents or dismiss themselves via JSON actions
- Cable-driven scope: control cables from agent to module define what each agent can touch
- Jam mode: continuous autonomous loop, rate and intensity controlled by HEAT slider (0-100%)
- Lock system: touch any knob to claim it; agents will not overwrite user-owned parameters
- Scale and root note in system prompt; bass notes snapped to current scale
- Parameter ramps: agents can set target value + duration for gradual changes over bars
- Auto-highlight: modules flash when an agent modifies them
- 29 genre styles with keywords, BPM ranges, seed patterns, MC lines, and themes
- LISTEN button: captures audio, runs per-band analysis, prepends snapshot to prompt
- Agent memory and style learning across sessions

**TTS / MC mode**
- Cloud speech through OpenAI's Realtime API; opt-in per TTS module (a module is silent until you pick a voice)
- Per-module settings: voice reference, temperature, top-k, pitch snap
- Wired via rack control cables from agents

**I/O and integration**
- MIDI in: NoteOn/Off to bass synth and live record; CC to synth params; Start/Stop transport
- MIDI clock out: 24 PPQN via dedicated thread (alloc-free audio path)
- HTTP/MCP REST API on port 8765, bound to 127.0.0.1 - query state, send prompts, set params, lock/unlock, control transport, rack management. `--api-host <addr>` exposes it and then requires `IMPULSE_API_TOKEN` as a Bearer token
- OSC input: UDP listener, compatible with Max/MSP, TouchOSC, Ableton
- WAV export (32-bit float) and MP3 export (via ffmpeg); stem export per voice
- Project save/load as JSON snapshots; undo/redo (50-deep history)

---

## Talking to the agents

Prompts typed in the LLM console go to the first active agent. Each agent reads the full parameter schema, understands music terminology and genre vocabulary, and writes back structured JSON applied to the synth in real time. In multi-agent setups, each agent only controls the modules it's wired to.

### Agents are collaborators, not knobs

Agents don't execute instructions like a script - they interpret them. "Make it more acidic" at heat 60% will produce a different result every time, informed by the conversation so far, the current state of the synth, and whatever the model considers musically coherent in that context.

**What to expect:**
- High creativity, especially on style and genre prompts
- Occasional wild interpretations of ambiguous requests
- Cumulative drift over long jam sessions as the context fills up
- Agents may change something you didn't ask them to change
- In multi-agent setups, agents evolve their scoped instruments independently

**What not to expect:**
- Exact repeatability - this is a generative system
- Perfect parameter targeting every time
- Reliable MC performance in live settings

To constrain behaviour: drag heat down, lock the parameters you care about, or be more specific in your prompts.

### Heat - the jam intensity dial

The **HEAT** slider in the header controls how aggressively agents mutate the sound on their own.

| Heat | What happens |
|------|-------------|
| **0%** | Parked. Jam loop stops. Only responds to explicit prompts. |
| **~15-25%** | Subtle drift - nudges filters, levels, and rhythm details. Good for long sets. |
| **~30-40%** | Default sweet spot. Slow pattern evolution, filter sweeps, occasional step changes. |
| **~60-75%** | Active rearrangement - new patterns, instrument swaps, FX edits every few bars. |
| **100%** | Full chaos. Rewrites everything constantly. |

### The lock system

Touch any knob or slider and a small **U** indicator appears - that parameter is now **user-owned**. Agents see it as locked and will not overwrite it, even at full heat.

- **dot** - Free - agents can touch this
- **U** - User-owned - yours; agents skip it
- **F** - LLM focus - agents prioritise this parameter

---

## Prompt examples

### Vibe and style

```
make it acid
dark techno, slow and hypnotic
go full jungle - fast breaks, heavy sub
BoC vibes - detuned, warm, melancholic
early 90s rave, hoover lead up front
go minimal - strip everything back
```

### Rhythm and sequencer

```
sparse kick pattern, leave space
four-on-the-floor with an offbeat hihat
euclidean 5/16 on the kick
syncopate the bass, drop the root on beat 1
swing everything harder
```

### Sound design

```
more resonance, less decay on the filter
open up the cutoff slowly
make the bass supersaw with lots of unison
add FM to the bass - subtle, just for texture
```

### FX and routing

```
wire up the reverb on the snare
add a short delay to the hihat - dotted eighth
add tape saturation to the master
add an LFO on the filter cutoff - slow sine, 0.5 depth
```

### Production moves

```
raise the BPM to 140
transpose everything up a fifth
change the scale to Dorian
lock the BPM - don't touch it
slowly sweep the filter open over 4 bars
```

---

## Known Limitations

The LLM understands musical intent well. When a style doesn't land, the cause is usually the synth not being able to fully deliver it, or the system prompt not guiding agents specifically enough.

**What works well:** acid bass. The ladder filter, env mod, resonance, and slide are all solid.

**What doesn't yet:** the hoover lead exists but doesn't sound like a hoover. Some genre textures are partially wired but not finished.

**Claude models are untested against the live service.** The Anthropic adapter is written from the API documentation and covered by unit tests, but it has never made a real call; only the OpenAI path (inference and speech) has. Expect to adjust the per-model `extra` fields in `config.json` on first use.

---

## Test Suites

Unit tests cover the pure core (state transitions, sequencer, DSP math, prompt and schema building, request and reply handling for both providers, the API guard). They need no network and no key:

```bash
cargo test
```

A handful of tests marked `#[ignore]` make real, billed calls and need a key in the environment or `.env`:

```bash
IMPULSE_LIVE_MODEL=openai:gpt-6-luna cargo test live_ -- --ignored --nocapture
```

---

## Farbige Noten - Color Theory

The piano display uses Ch. A. B. Huth's *Farbige Noten* (Hamburg 1888-1889), a 12-color system mapping each chromatic semitone to a hue on the RYB wheel. Full details in [docs/colorful-notes.md](docs/colorful-notes.md).

---

## Tech stack

Written in Rust. Key dependencies:

| Component | Library |
|-----------|---------|
| UI | [egui](https://github.com/emilk/egui) / eframe 0.37 |
| Audio I/O | [cpal](https://github.com/RustAudio/cpal) 0.18 |
| Audio thread - DSP | [rtrb](https://github.com/mgeier/rtrb) lock-free ring buffer |
| LLM inference | OpenAI / Anthropic HTTPS APIs via [ureq](https://github.com/algesten/ureq) 3 |
| Speech | OpenAI Realtime API via [tungstenite](https://github.com/snapview/tungstenite-rs) |
| HTTP/MCP API | [axum](https://github.com/tokio-rs/axum) 0.8 |
| MIDI | [midir](https://github.com/Boddlnagg/midir) 0.11 |

---

## License

MIT - see [LICENSE](LICENSE)

Original project: [Tok/impulse-instruct](https://github.com/Tok/impulse-instruct), (c) Lukas Steiger. Use of the model providers' APIs is subject to their own terms.

---

## Further reading

| | |
|---|---|
| [docs/multi-agent.md](docs/multi-agent.md) | Multi-agent jamming: setup, presets, control cables, round-robin scheduling |
| [docs/dev-setup.md](docs/dev-setup.md) | Build from source, architecture, HTTP API reference, Windows cross-compile |
| [CONTRIBUTING.md](CONTRIBUTING.md) | How to contribute styles, tests, model benchmarks, and voice tuning |
| [docs/colorful-notes.md](docs/colorful-notes.md) | Huth *Farbige Noten* color theory |
| [docs/ui-design.md](docs/ui-design.md) | UI design principles, grayscale palette, widget system |

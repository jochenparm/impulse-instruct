# Kapellmeister

> **Fork.** Kapellmeister grew out of a fork of [Impulse Instruct](https://github.com/Tok/impulse-instruct) by Lukas Steiger (MIT). The original is a synthesizer with language-model agents inside it; this fork runs its agents on OpenAI and Anthropic models through your own API key, and is being rebuilt into a different program. Tag `v0.8.0` is the last version that is a synthesizer.

<p align="center">
  <img src="assets/header.svg" alt="Kapellmeister" width="800"/>
</p>

Kapellmeister is becoming an **AI-first MIDI sequencer and plugin host** for Linux. Your instruments and effects are CLAP, VST3 and LV2 plugins, each running in its own helper process so a crashing plugin cannot take the program down. You write notes in a piano roll or step grid, arrange them in scenes and on a timeline, and mix them through inserts, sends and a master chain. A Producer agent and player agents work on the same project through the same commands you use - every change they make lands on a bar line as one step you can undo, and locks keep your parts out of their reach. External tools reach the same commands over an MCP server and a REST API.

## Status: 0.9.0 - rebuild in progress

The built-in synthesizer, its effects and the old agent pipeline are gone. What is here today:

- **The window**: transport bar, track list, arrangement, mixer and console panes. The panes are still empty and nothing sounds yet.
- **The plugin engine**, as separate crates: the helper process with CLAP, VST3 and LV2 backends (`crates/km-host`), the shared-memory hand-over between app and helpers (`crates/km-ipc`), a test plugin for CI, and measurement programs. See [docs/p0-probe-results.md](docs/p0-probe-results.md) for what they measured.
- **The HTTP API** skeleton behind its access guard.

Next come the project model and the clock, a playing plugin per track, the editors, and then the agents.

## Build and run

Linux only. Install the Rust toolchain (the version is pinned in `rust-toolchain.toml`) and the system packages in [docs/dev-setup.md](docs/dev-setup.md), then:

```bash
./start.sh          # release build of the app and its plugin helper, then launch
./start.sh --dev    # debug build, verbose log
cargo run -- --help
```

## API keys

Copy `.env.example` to `.env` in the directory you start the app from and fill in what you have; environment variables of the same name take precedence. `.env` is git-ignored, and keys are read when needed and never written to project files.

```
OPENAI_API_KEY=sk-...        # agents on OpenAI models, and speech
ANTHROPIC_API_KEY=sk-ant-... # agents on Claude models
```

Providers and models are data in `config.json` (a model id is `<provider>:<model>`); per-model request fields go in the model's `extra` object. Claude models are untested against the live service: the Anthropic adapter is unit-tested but has never made a real call.

## HTTP API

On by default at `http://127.0.0.1:8765` (`--port`, `--no-api`). Requests from a browser page on another origin, or under a foreign `Host` name, are refused. `--api-host <addr>` binds another address and then requires `Authorization: Bearer $KAPELLMEISTER_API_TOKEN`.

```
GET /api/status    name and version
```

## Tests

```bash
cargo test --workspace                       # no network, no audio device, no display
cargo test -p km-host --features lv2         # the LV2 backend too (needs liblilv-dev)
./scripts/run-tests.sh --plugins             # local Surge XT suites, including the editors
```

The plugin suites start their own virtual display. Live model tests require an API key and are billed. [Test setup and focused runs](docs/dev-setup.md#tests)

## Farbige Noten

Note colours follow Ch. A. B. Huth's *Farbige Noten* (Hamburg 1888–1889), which maps each semitone to a hue. See [docs/colorful-notes.md](docs/colorful-notes.md).

## License

MIT - see [LICENSE](LICENSE). Original project: [Tok/impulse-instruct](https://github.com/Tok/impulse-instruct), © Lukas Steiger. Use of the model providers' APIs is subject to their terms.

The optional `link` feature compiles Ableton Link, which is GPL-2.0-or-later: a binary built with it falls under the GPL. The source stays MIT.

## Further reading

| | |
|---|---|
| [docs/dev-setup.md](docs/dev-setup.md) | System packages, building, the layout of the code |
| [docs/coding-guide.md](docs/coding-guide.md) | Pure functions, real-time rules, tests |
| [docs/p0-probe-results.md](docs/p0-probe-results.md) | Measurements of the plugin engine, MIDI and audio paths on Linux |
| [docs/ui-design.md](docs/ui-design.md) | Grayscale palette and widgets |
| [CONTRIBUTING.md](CONTRIBUTING.md) | How to contribute |

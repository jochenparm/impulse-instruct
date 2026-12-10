# Kapellmeister

> **Fork.** Kapellmeister grew out of a fork of [Impulse Instruct](https://github.com/Tok/impulse-instruct) by Lukas Steiger (MIT). The original is a synthesizer with language-model agents inside it; this fork runs its agents on OpenAI and Anthropic models through your own API key, and is being rebuilt into a different program. Tag `v0.8.0` is the last version that is a synthesizer.

<p align="center">
  <img src="assets/header.svg" alt="Kapellmeister" width="800"/>
</p>

Kapellmeister is becoming an **AI-first MIDI sequencer and plugin host** for Linux. Your instruments and effects are CLAP, VST3 and LV2 plugins, each running in its own helper process so a crashing plugin cannot take the program down. You write notes in a piano roll or step grid, arrange them in scenes and on a timeline, and mix them through inserts, sends and a master chain. A Producer agent and player agents work on the same project through the same commands you use - every change they make lands on a bar line as one step you can undo, and locks keep your parts out of their reach. External tools reach the same commands over an MCP server and a REST API.

## Status: 0.9.0 - rebuild in progress

The built-in synthesizer, its effects and the old agent pipeline are gone. What is here today:

- **The project and its command set**: tracks, clips and notes (with probability, ratchets and A:B conditions), tempo, swing and locks. Every change, whoever makes it, is a command in a transaction: applied now or on the next bar line, one undo step each, logged with its author.
- **The clock and MIDI out**: clips loop sample-accurately and each track can send its notes to any ALSA MIDI port, scheduled on the kernel's high-resolution queue.
- **The window** lets you add tracks and clips, draw or move notes on a sixteenth-note grid, and launch a clip from the track list. The mixer has gain, pan, mute and solo for each track.
- **Plugins that play**: each track can have an instrument, a CLAP, VST3 or LV2 plugin running in a helper process of its own. The sound card's callback hands it the track's notes through shared memory, to the sample, and mixes the tracks through a safety limiter. A plugin that crashes or hangs goes silent instead of taking the program down, and a reload brings it back with its last sound. Plugin windows open from the API. [docs/p0-probe-results.md](docs/p0-probe-results.md) has what the hand-over costs.
- **The mixer**: up to seven effects as inserts on each track, each bus and the master, sends after the fader from tracks to buses, and the master's gain. Delay compensation holds every path back to the latest, so tracks, buses and their effects stay in time to the sample. Clips can automate parameters of their track's instrument and inserts, each change on its frame. An insert that crashes drops out of its chain while the rest plays on, and undo brings a removed insert back with its sound.
- **MIDI routing**: routes carry MIDI from one port to another through rules (channel, transpose, key ranges and splits, note maps, velocity curves, conversions to controllers, notes, pitch bend, programs or NRPN), whether or not the song plays. Kapellmeister's own virtual ports let other programs connect, routes follow devices that are unplugged and come back, and `rtpmidid` sessions show as network ports. The studio's routes, in `~/.kapellmeister/studio.json`, outlive projects; each project adds its own.
- **Live MIDI**: a route can end at a track, whose instrument then plays what you play, whether or not the song plays. Arm a track to record and play along: each run of the song becomes a new clip, every note on the tick you heard when you played it, from the kernel's own timestamps. Bind a hardware knob to any plugin parameter by learning: the next controller you move rides it. A monitor shows every message in and out, by port, with an incoming clock's tempo and jitter and the notes left hanging; it captures to a file, and a panic silences everything.
- **The HTTP API** behind its access guard: commands, plugins, the engine and audio devices.
- **The Producer**, an agent you talk to in the side panel. It looks at the project, then changes it with the same commands you use: tracks, instruments, clips, notes, parameters, the mix. Everything one request changes lands together on the next bar line and is one undo step, labelled with what you asked. It cannot touch what you locked, and it can only load plugins that are installed. What you type, and the project's contents, go to the model's provider; each request costs money.
- **Players and the jam**: ask the Producer to hire players, each for one or a few tracks; from then on only that player writes those tracks. Switch JAM on and the band plays in sections: while one plays, the Producer plans the next and the players write their parts for it at the same time, and the switch happens on a bar line, so you never hear a model think. Each section played is added to the timeline. HEAT sets how long sections last and how far each departs from the last; at zero the band holds what plays. A jam costs money for as long as it runs and stops at the session's limit.
- **Ears, a brief and respect for your edits**: an agent can listen to a track, a bus or the whole mix and gets numbers back (level, where the energy sits, stereo, the lowest pitch, the chord, how busy it is), so "the kick has disappeared" is something the Producer can find out and fix. It hears what plays now; what it changes in a turn sounds after that turn. The brief (the field under the Producer's panel) is where the piece's decisions live: genre, references, do and don't. Every agent reads it on every turn, and the Producer adds to it when you decide something. And each turn starts with what you changed since that agent's last one, so nobody puts back the notes you just deleted.
- **It learns your plugins**: a plugin tells a host only names and ranges, and a big synthesizer has hundreds of parameters. The first time a plugin runs here, the Producer's model reads the whole list once (one small billed call per plugin) and writes a profile: the parameters worth reaching for, grouped by role, each with a sentence on what it does. Profiles live in `~/.kapellmeister/profiles/` as files you may edit; a model never writes over one, and a parameter you move by hand that the profile does not mention is added to it. Every agent turn opens with the profiles of the plugins it can shape, and `list_params` finds the rest, for instruments and for effects.
- **A sound library**: ask the Producer to keep a sound and it is saved to `~/.kapellmeister/sounds/` with a name, a role and tags, some of them heard: how low it sits, bright or dark, short or sustained, wide or mono. Agents search the library by words and load a sound onto a track in any project. The presets a plugin exposes to a host are listed there too, the first time the plugin runs. Many synthesizers keep their presets to their own browser: Surge XT, as installed by the plugins-only archive, exposes none. Loading a sound replaces the instrument's current one, and undo brings back the instrument, not necessarily that sound: keep it first if it matters.
- **Styles**: 29 genres, each with its tempo, key, a line-up of tracks and effects, what makes it, and a bar to start from. The Producer reads a style before it builds a rig for one.
- **Hardware profiles from documentation**: `kapellmeister device-profile "Korg Minilogue" midi-chart.txt` has the Producer's model turn a device's MIDI implementation (as text) into named parameters, in `~/.kapellmeister/devices/`. The file is a draft and nothing of it is sent to the device until you have checked it and set `"reviewed": true`.
- **A voice, both ways**: pick a voice under the Producer's panel and the Producer may speak: a short line, made by the speech model and played on a track called Voice, through that track's inserts, fader and sends like any other sound. Hold **Hold to talk** (or F9), say what you want and let go: the clip is transcribed and becomes your prompt. The microphone is open only while you hold. Both are billed and count against the session's limit (a spoken sentence costs about a third of a cent, a transcribed minute about half a cent), and neither happens with `--mock`.

Select a track to choose its instrument, open its native editor or search its parameters by name or group. Drag a knob to hear the change. Releasing it creates one undo step. Ctrl+click a knob to lock it against agent edits. Ctrl+Z undoes and Ctrl+Shift+Z redoes.

Use **Steps** to paint sixteenth notes into the selected clip. In **Scenes & song**, assign one clip per track to a scene and launch the row on the next bar. Empty cells leave their tracks playing. Add scenes to the song chain, set each slot's length in bars, and reorder the slots. **Play song** follows the chain. **Loop** wraps it to the first slot.

In **Automation**, choose an instrument or insert parameter for the selected clip. Click the graph to place or select a point, adjust its tick and value, and choose **Apply point**. Values use the plugin's own units. Each edit is one undo step. Saved lanes remain editable when the plugin is offline.

Open **Mixer routing** to edit the selected track's inserts and sends, add buses or adjust the master chain. Select another track in the track list to route it through the same buses.

Open **MIDI routing** and select **Project routes** or **Studio routes**. Click a source and destination's cell to connect them, then use the route list below the matrix to edit the rules.

Open **MIDI monitor** to filter incoming and outgoing messages, learn a controller, or arm a track for recording.

In **Timeline**, select a clip, set its start and length in ticks, and choose **Place selected clip**. A placement trims or repeats its clip. Click a placement to move, resize or remove it. **Append section** adds a scene on the first free bar. Set a loop with its start and end ticks. Launching a scene takes over its occupied tracks until you choose **Back to timeline** on each one.

In **Timeline**, open **Export audio** to write a stereo master WAV. Choose a tick range or the end of the arrangement, set the sample rate and tail, and select any track or bus stems. **Export WAV** runs in the background and shows the destination when it finishes. Each export gets its own folder under `~/.kapellmeister/exports/`.

Open **MIDI file** in the timeline to import or export a `.mid` file. Import adds editable tracks for the file's MIDI channels. Export writes the linear placements. An untouched file round-trips byte for byte. After edits, unedited notes, controllers, tempo changes, text, SysEx and release velocities retain their file data. When event times cannot share a MIDI time division exactly, export reports the conflict.

## MIDI sync and hardware devices

Open **Devices** for sync, modulation and named hardware parameters. When MIDI clock or Link supplies the tempo, the transport shows that source's audible BPM beside the editable project tempo.

In **Devices**, choose an input to follow MIDI clock or an output to send it. Clock uses 24 pulses per quarter note. Start, stop, continue and song position travel with it. These port selections live in the studio settings. Launch with `--link` to share tempo and bar phase with Ableton Link peers. Selecting a MIDI clock input gives it priority over Link.

The **Modulators** controls assign a periodic shape to a track's MIDI controller, instrument parameter or insert parameter. The period is in song ticks (960 per quarter). Parameter ranges use plugin units.

Put hardware profiles in `~/.kapellmeister/devices/<id>.json`. A profile maps parameter names to CC, NRPN or SysEx, for example:

```json
{"reviewed":false,"device":{"name":"Synth","parameters":{"cutoff":{"min":0,"max":127,"message":{"type":"cc","controller":74}}}}}
```

Choose the profile, output port, MIDI channel and parameter in **Devices**. For SysEx, check the template against the device manual, set `reviewed` to `true` in the file, and reload profiles. The sender reads the current file before every send. Named sends appear in the monitor.

The Producer and players can look up hardware controls by name with `list_device_parameters`. Their `device_param_set` tool uses the output and channel configured on a writable track and sends the named value when the turn takes effect.

## Build and run

Linux only. Install the Rust toolchain (the version is pinned in `rust-toolchain.toml`) and the system packages in [docs/dev-setup.md](docs/dev-setup.md), then:

```bash
./start.sh          # release build of the app and its plugin helper, then launch
./start.sh --dev    # debug build, verbose log
cargo build -p kapellmeister -p km-host && cargo run -- --help
```

The app runs plugins in its helper `km-host`, which it expects beside its own binary (`start.sh` builds both, with LV2 when liblilv is installed). The first start scans `~/.clap`, `~/.vst3`, `~/.lv2`, `/usr/lib` and `/usr/local/lib` (and `CLAP_PATH`, `VST3_PATH`, `LV2_PATH`); later starts scan only what changed. Sound goes to the system's default output at 128 frames per callback. `--audio-device`, `--frames` and `--no-audio` change that, as do `audio_device`, `frames` and `audio_cpu` in `~/.kapellmeister/settings.json`.

## API keys

Copy `.env.example` to `.env` in the directory you start the app from and fill in what you have; environment variables of the same name take precedence. `.env` is git-ignored, and keys are read when needed and never written to project files.

```
OPENAI_API_KEY=sk-...        # agents on OpenAI models, and speech
ANTHROPIC_API_KEY=sk-ant-... # agents on Claude models
```

Providers and models are data in `config.json` (a model id is `<provider>:<model>`); per-model request fields go in the model's `extra` object, and its `price` in dollars per million tokens. `roles` says which model the Producer uses, and `budget_usd` is what one session may spend before cloud calls stop (0 = no limit); the panel shows what has been spent. Without a key, or with `--mock`, a keyword stand-in answers instead of a model and nothing is sent or billed. Claude models are untested against the live service: the Anthropic adapter is unit-tested but has never made a real call.

## HTTP API

On by default at `http://127.0.0.1:8765` (`--port`, `--no-api`). Requests from a browser page on another origin, or under a foreign `Host` name, are refused. `--api-host <addr>` binds another address and then requires `Authorization: Bearer $KAPELLMEISTER_API_TOKEN`.

Connect an MCP client using Streamable HTTP at `http://127.0.0.1:8765/mcp`. Each command is a tool with named arguments. `get_project` reads the arrangement and performance. `get_log` accepts a revision in `since`. Use `apply_transaction` with `label`, `cmds` and optional `at` to group changes in one undo step. Its default is the next bar during playback. A refused operation returns the conductor's reason as a tool error.

```
GET  /api/status            name and version
GET  /api/project           the project and what is playing
POST /api/cmd               one command, or {"label", "at", "cmds": [...]}
POST /api/cmd/{name}        named arguments as JSON, optional ?at=next_bar&label=...
GET  /api/log?since=<rev>   what changed after a revision
POST /api/undo, /api/redo
GET  /api/midi/ports        MIDI ports a track can send to
POST /api/midi/devices/{id}/parameter   {port,name,channel,value}; channels are 0..15
GET  /api/midi/routes       every route: running, off or waiting for a port; the ports
GET  /api/midi/studio       studio settings; PUT with routes or clock updates those fields
GET  /api/midi/monitor?since=0   messages in and out; POST with {"since", "limit", "filter"}
GET  /api/midi/stats        per port: counts, an incoming clock's tempo and jitter, hanging notes
POST /api/midi/capture      {"on": true} starts a capture file, {"on": false} stops it
POST /api/midi/inject       {"to" or "from": endpoint, "messages": [...]}: send, or feed a source's routes
POST /api/midi/panic        end every note; all sound off on every port in use
POST /api/midi/learn        {"track", "target": {"insert", "id"}}: bind the next controller; {} stops
POST /api/midi/import       append a Standard MIDI File from the binary request body
GET  /api/midi/export       download the timeline as audio/midi
GET  /api/plugins           the plugins on this machine, by key
POST /api/plugins/rescan    look for new or changed plugins
GET  /api/engine            the audio device and every plugin: instruments and inserts
POST /api/engine/editor     {"track": 0, "open": true} opens the plugin's window
POST /api/engine/reload     {"track": 0} restarts a crashed instrument
GET  /api/engine/params?track=0   the instrument's parameters
                            (each of these takes {"insert": 5} for an insert)
GET  /api/audio/devices     output devices, for --audio-device
POST /api/bounce            {"to": 15360, "stems": [{"track": 0}, {"bus": 1}]}: bounce in the background
GET  /api/bounce            how far the bounce is; when done, its files
```

A bounce renders the song faster than real time into 32-bit float WAV files in `~/.kapellmeister/exports/<name>-<time>/`: `master.wav` as you hear it, and a stem for each track or bus you name. A stem is what that track or bus adds to the master, before the master's own effects; a track's sends are in the buses' stems. The song plays from its start, without its loop, and ends on `to` (in ticks; the end of the timeline if you leave it out). Nothing starts on or after `to`; the `tail` (2 seconds unless you say otherwise) lets what sounds ring out. `from` starts the files later. Each plugin starts with the sound it has live, and MIDI to hardware synths is not in a bounce.

For example, a bass line on a hardware synth:

```bash
curl -s localhost:8765/api/cmd -H 'Content-Type: application/json' -d '{"cmds": [
  {"cmd": "add_track", "name": "Bass", "role": "bass"},
  {"cmd": "set_midi_out", "track": 0, "port": "MY SYNTH", "channel": 0},
  {"cmd": "add_clip", "track": 0, "bars": 1, "launch": true,
   "notes": [{"start": 0, "len": 480, "pitch": 36}, {"start": 1440, "len": 240, "pitch": 48}]},
  {"cmd": "play"}]}'
```

Or the same with a plugin, then its window:

```bash
curl -s localhost:8765/api/cmd -H 'Content-Type: application/json' -d '{"cmds": [
  {"cmd": "add_track", "name": "Lead"},
  {"cmd": "set_instrument", "track": 0, "plugin": "clap:org.surge-synth-team.surge-xt"},
  {"cmd": "add_clip", "track": 0, "bars": 1, "launch": true,
   "notes": [{"start": 0, "len": 960, "pitch": 69}, {"start": 1920, "len": 960, "pitch": 72}]},
  {"cmd": "play"}]}'
curl -s localhost:8765/api/engine/editor -H 'Content-Type: application/json' -d '{"track": 0, "open": true}'
```

Positions are ticks, 960 to a quarter note.

`set_mix` accepts a track and any of `gain` (0–2, with 1 at unity), `pan` (−1 to 1), `mute` and `solo`. For `set_param`, send the track, its current plugin key, the parameter ID and a value in the plugin's own units. The parameter list for a running instrument gives its IDs, ranges and steps.

## OSC

`--osc` enables UDP on port 57120. Choose a port with `--osc-port <N>`. OSC uses the same bind address as HTTP. Send `/kapellmeister/tempo` with a number, `/kapellmeister/play` or `/kapellmeister/stop` without arguments, or `/kapellmeister/track/<id>/gain`, `pan`, `mute` or `solo` with a value.

`/kapellmeister/cmd/<name>` accepts a JSON string containing the command arguments. A command with one required field can also take a single scalar. Use `/kapellmeister/next_bar/<name>` for a bar-line change. An immediate OSC bundle applies all its commands together. On a non-loopback bind, its first message must be `/kapellmeister/auth` with the API token as a string.

## Record a performance

With Kapellmeister open on X11 or XWayland, run `demo/record-demo.sh performance.mp4 --seconds 30`, then play or edit as usual. The recorder captures the visible part of the window and its own PulseAudio or PipeWire-Pulse playback stream. It writes H.264 video and stereo AAC audio. Keep the window visible during capture.

On a Wayland desktop you can launch the app on XWayland with `env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET ./start.sh`. Use `--audio-source NAME` to record a particular source listed by `pactl list short sources`, or `--no-audio` for video only. The recorder uses FFmpeg, Python 3, `xwininfo`, `xprop` and the PulseAudio client tools.

## Tests

With the app running, `demo/test-api-minimal.sh` reads the project over MCP and checks a refusal. `demo/test-api.sh` also creates and removes a scratch track through REST and MCP. Both accept `--url` for another running instance.

```bash
cargo test --workspace                       # no network, no audio device, no display
cargo test -p km-host --features lv2         # the LV2 backend too (needs liblilv-dev)
./scripts/run-tests.sh --plugins             # local Surge XT suites, including the editors
cargo test --workspace surge_xt -- --ignored # Surge XT plays A4 through the engine
```

The plugin suites start their own virtual display. Live model tests require an API key and are billed. [Test setup and focused runs](docs/dev-setup.md#tests)

## Farbige Noten

Note colours follow Ch. A. B. Huth's *Farbige Noten* (Hamburg 1888–1889), which maps each semitone to a hue. See [docs/colorful-notes.md](docs/colorful-notes.md).

## License

MIT - see [LICENSE](LICENSE). Original project: [Tok/impulse-instruct](https://github.com/Tok/impulse-instruct), © Lukas Steiger. Use of the model providers' APIs is subject to their terms.

The default build includes Ableton Link (GPL-2.0-or-later). Binaries built with Link fall under the GPL. Kapellmeister source is MIT-licensed. To build without Link, run `cargo build -p kapellmeister --no-default-features`.

## Further reading

| | |
|---|---|
| [docs/dev-setup.md](docs/dev-setup.md) | System packages, building, the layout of the code |
| [docs/coding-guide.md](docs/coding-guide.md) | Pure functions, real-time rules, tests |
| [docs/p0-probe-results.md](docs/p0-probe-results.md) | Measurements of the plugin engine, MIDI and audio paths on Linux |
| [docs/ui-design.md](docs/ui-design.md) | Grayscale palette and widgets |
| [CONTRIBUTING.md](CONTRIBUTING.md) | How to contribute |

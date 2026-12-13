# Kapellmeister - Claude Code Guide

## Build & run

```bash
cargo check                          # fast type-check, no binary
cargo build -p kapellmeister -p km-host   # debug build of the app and its plugin helper
cargo run -- --help                  # --no-api, --port, --api-host, --log, --audio-device, --frames, --no-audio, --link, --ui-test
./start.sh                           # release build of app + plugin helper, then launch
./start.sh --dev                     # debug build + verbose log
cargo test --workspace               # unit tests, no network/audio/display (builds km-host first)
cargo test -p km-host --features lv2 # LV2 backend (needs liblilv-dev)
cargo test --workspace surge_xt -- --ignored   # Surge XT plays A4 through the engine
./scripts/run-tests.sh --plugins      # local Surge XT suites on a virtual display
cargo run -- --mock                  # the Producer never calls a provider (a keyword stand-in answers)
cargo run -- --mock-script f.json    # every agent answers from a file, nothing billed (src/llm/mock.rs)
cargo run -- device-profile "Name" chart.txt   # a hardware profile from MIDI documentation (billed, no window)
cargo test live_ -- --ignored        # billed live checks, need a key (one Producer turn: a few cents)
cargo test midi_loopback -- --ignored   # note timing over the ALSA Midi Through port
cargo test midi_thru -- --ignored       # routes, live notes, recording, learn, panic through ALSA
./scripts/run-tests.sh --coverage    # HTML coverage report
./scripts/acceptance.sh [--billed]   # the real app and window on a virtual display; report in target/acceptance/
./scripts/with-xvfb.sh cargo test --test acceptance -- --ignored --test-threads=1 ci_   # the CI tier alone
./scripts/build-all.sh               # release binaries (app + km-host) -> dist/
```

API keys come from the environment or a `.env` file in the working directory
(`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`; see `.env.example`). This repository is
a hard fork of Tok/impulse-instruct, rebuilt as Kapellmeister; it never merges
back: do not push to, or open pull requests against, the original repository.
`main` is protected; changes land through a pull request on this repository.
Linux only.

## Architecture - what lives where

| Path | Purpose |
|------|---------|
| `src/main.rs` | Command line, logging; starts the conductor, the audio engine (or the clock without a device), the plugin supervisor and scan, MIDI output, HTTP API and window. |
| `src/model/mod.rs` | The project: tracks (a drum track may name its pitches: `Track::drums`, `Track::drum_name`), clips, notes (960 ticks per quarter; probability, ratchet, A:B condition), tempo, locks, markers (named points of the timeline), the brief (what was decided; every agent reads it); `Performance` = what plays (not saved, not undone). Shared pointers inside, so snapshots are cheap. |
| `src/model/meter.rs` | **The song's bars**: `MeterChange` (a time signature from a bar, counted from 1; bar 1 has the project's), `Meter` (`bar_of`, `tick_of_bar`, `bar_start`, `next_bar`, `ticks_per_bar`, `signature_at`, `position`). `Project::meter` counts the song's positions (the timeline, the chain, digests, MIDI files, insert and delete time); `SongPlay::bars` (through `View::bars`, `sequencer::song::bars` and `PlaybackSnapshot::bars`) counts song ticks as the clock does: the playing song's bars from where it started, with its meter again on every pass of its loop (worked out when the song is compiled), as they sound at a tick (`View::bars(tick)`: a prepared bar-line change counts once it lands), and the project's time signature outside a song (bar-line landing, the jam, Link's quantum, the plugins' transport, takes). The clip editor and scene captions use the meter at the selected placement or song section. Clips outside a song use the project signature. |
| `src/command/mod.rs` | **The one command set** (`Command`, serde-tagged `"cmd"`), `Transaction { author, label, at, cmds }`, and the pure `apply` / `apply_tx`: all-or-nothing, one revision, locks refuse every author but the user, players write only their own tracks. |
| `src/command/editing.rs` | Everyday clip edits: `duplicate_clip` (beside its source, the next free number in its name), `quantize` (grid, strength, ends), `transpose` (refused whole past 0..=127), `humanize` (seeded, no new dependency), `split_clip` (the rest becomes a new clip beside it; refused for a clip placed on the Timeline); all keep note ids, and a player is offered them for its own clips. |
| `src/command/timeline.rs` | The timeline's commands: `place_clip`, `append_section`, `split_placement` (the second part keeps playing from its `Placement.offset`: ticks of the clip already played, passes counted on, honoured by playback and MIDI export) and `join_placements` (one new clip of the notes as they sounded); `insert_time` and `delete_time` move or cut placements, tempo changes, markers and the loop region after a tick (the Producer for every track, a player only for its own); markers (`add_marker`, `move_marker`, `rename_marker`, `remove_marker`, any author). |
| `src/command/digest.rs` | Text for agents: `describe`, `log_entry`, `digest_since` (what others changed), `summarize` (the project). |
| `src/conductor.rs` | The thread that owns the session: applies transactions (`NextBar` ones just before their bar line; until that line an immediate one lands on the prepared project and is replayed onto the sounding one, both numbered alike first, `number_alike`), branching undo, redo and go-to, plus the revision log; publishes the cursor, selected line, branches and checkpoints in `View`; sends playback snapshots to the clock through rtrb rings. `Handle` is how everyone reaches it. `ClockStatus::anchor()`: where the song is in time, published every block by the clock that runs (`Anchor::tick_at`). `Handle::open` puts another project in place of the session (`View::opened`, `View::epoch`); `submit_in`, `submit_expecting` and `user_edit_in` refuse with `REPLACED` what was prepared for a project that is no longer open. The agents and the window carry the epoch they began in; an HTTP or MCP transaction carries one when its client gives `epoch` (single commands and OSC do not). |
| `src/sequencer/render.rs` | `compile_playback` (off the audio thread) and `render_block`: pure, allocation-free, sample-accurate; splits the block at the bar-line switch and at the song's tempo changes (`Project.tempo_changes`, song positions of the chain or the timeline; `bpm_at`, `SongPlay::place`; an outside clock turns them off); through a ramp (`TempoChange.ramp`, reached on a straight line in ticks from the point before) the song position advances in closed form (`model::tempo`: `Pace`, `seconds_between`, `tick_after`), so nothing drifts; note-offs from a sounding table; clip automation as `Param` events, one per parameter and frame. `RenderState::end_at(tick)` ends the song there (a bounce's end). |
| `src/model/mixer.rs`, `src/command/mixer.rs` | Inserts (at most 7 per strip), buses, pre- and post-fader sends, the master, clip automation (straight lines between points), and their commands. `src/model/automation.rs` defines track lanes. `src/model/writing.rs` overlays a live pass on the source curves until stop or disarm commits it as one edit. `src/engine/automation.rs` aligns the playhead with delayed faders and sends. |
| `src/engine/mod.rs`, `src/engine/routing.rs` | `Engine::process` renders independent strips in each layer of the signal graph, then the master and limiter. `src/model/signal.rs` checks group, send and sidechain dependencies. The mixer aligns post-fader keys at each insert and delays scheduled parameter changes to meet the same audio. Live and offline playback share this path. The callback exchanges snapshots and mix plans through rings without locks, allocation or deallocation. |
| `src/engine/mix.rs` | What the callback mixes: `MixPlan` (tracks, buses, master, latency), a chain's stages, delay lines for compensation (`adopt` keeps them across plans), and `ChainPlan::run` for one block. |
| `src/engine/meter.rs` | Levels and the engine line for the window and the API: the callback writes each strip's peaks after its fader (the master's as heard) into a `Meter` (atomics; a peak falls 20 dB a second, the highest sample is held until reset), and its load (share of the period, averaged over about a second, and its falling peak), late blocks, the limiter's gain, real-time priority and stream errors into `EngineStats`. `Supervisor::levels`/`reset_levels`, `Engine::stats`. |
| `src/engine/listen.rs` | `Supervisor::listen(ListenPoint::{Track, Bus, Master}, seconds)`: the last seconds of a point of the mix, copied off the audio thread from a lock-free ring (atomic samples) the callback writes. The master (as heard) always keeps 10 s; a track or bus (after its fader) from its first listen. |
| `src/engine/pcm.rs` | Sound from outside the plugins (speech) into a track without an instrument: `Supervisor::pcm_input(track)` gives a `PcmInput` whose `push(samples, rate)` resamples mono samples (Catmull-Rom; equal rates pass unchanged, two samples late) into a lock-free 10 s ring. The callback reads it into the track's first insert, or straight to its fader, pan and sends; what is not queued in time is silence. `queued`, `clear`; one input a track; dropping it lets the queue play out, then the strip goes. |
| `src/engine/preview.rs` | What the browser plays: `Previews` (in `EngineApi`) cues a rendered phrase; the engine's `Player` mixes it into the master after its chain and fader and before the limiter, so no strip, bus, stem, bounce or listener on a track or bus has it (the master as heard does). A new phrase replaces the one playing, `stop` ends it; clips come and go boxed through rings. |
| `src/engine/supervisor.rs` | One `km-host` per plugin, keyed by `SlotKey` (a track's instrument or an insert), on its strip's chain (one shared-memory block per strip, a fixed stage per plugin). Sends the engine a new `MixPlan` (`mix_plan` is pure: order, bypass, delay compensation); stops a helper that dies or stays late 500 ms and gives its strip a new chain; keeps plugin states per slot, so reload and undo keep the sound; editors, parameters, states. A project's states: `project_states(rev)` for saving, `states_for(project)` for a copy (a bounce's). Opening a project (`View::opened`) gives a plugin that stays its saved state once the engine is done with what it sent it, starts every other one from its saved state, and leaves nothing of the project before in the plan's delay lines, the listening rings or the meters. `restore_states(epoch, seeds)` (moving through the history) gives each running plugin its state of the step only where it differs, as an open does, and never counts as a change; refused once another project is open. |
| `src/engine/bounce.rs` | Offline bounce: `render(Job)` runs a private conductor, supervisor (`spawn_seeded`: plugins start with the states of the project as it was copied, `Supervisor::states_for`; refused once another project was opened since) and engine with fresh helpers, faster than real time and without a period (`Engine::with_timeout`); the same half second of silence before the song every time (smoothed parameters settle as live), so a bounce of deterministic plugins is bit-identical. The song ends on `to` (`end_at`); the tail only rings out. Master as heard; stems from `Supervisor::stem` rings (each strip's part of the master, delay-compensated, before the master's inserts and gain), cut by `Engine::delays`. `write_wav` (32-bit float stereo), `render_phrase` (one plugin, one phrase, from its default, a state or a preset: `Patch`; a preset loads while the pre-roll runs blocks, as VST3 needs), `Bouncer` (one bounce at a time in the background, for the API and the window). |
| `src/engine/registry.rs` | Plugins on this machine, keyed `<format>:<id>`: found in the usual folders, described by `km-host scan`, cached in `~/.kapellmeister/plugins.json`, blocked when a scan fails until the file changes. `Rescan` (in `EngineApi`): one scan at a time for the window and `POST /api/plugins/rescan`; asking while one runs waits for it. |
| `src/engine/device.rs` | cpal output at the device's rate; `Audio` (in `EngineApi`): what plays, and `switch` to another device while the engine plays (a lock-free `Slot` passes the engine from the old stream's callback to the new one once the new one has called back; anything that fails before leaves the old stream playing; a device without the engine's rate, or another size for a card that cannot be opened twice, is kept in `settings.json` for the next start); `--audio-device`/`--frames`/`--no-audio` and `settings.json`; without either, `default_frames` (pure) gives 256 frames through a sound server's bridge and 128 on a card; stream errors are logged off the audio thread, one line per burst (`Burst`, pure); the core the callback and helpers share. Parallel chains (`--parallel-chains`, `parallel_chains`): `keep_cores_awake` holds `/dev/cpu_dma_latency` at 0 while the app runs, `pick_chain_cores` (pure) the fast cores, the supervisor puts each new strip's helpers on the core fewest strips use (`least_used_core`); refused to one core, with why, in `GET /api/engine` (`audio.chains`). |
| `src/clock.rs` | Without an audio device: renders blocks 20 ms ahead of real time for the MIDI output. |
| `src/paths.rs` | `~/.kapellmeister/` (or `$KAPELLMEISTER_HOME`); the helper binary (`$KM_HOST`, else beside the app). |
| `src/midi/seq.rs`, `src/midi/io.rs` | The MIDI thread and its one ALSA sequencer client. Track notes: queue on the high-resolution timer at 4000 ticks/s, events scheduled at their real time; a note-off follows its note-on's port. Routes: an input port subscribed to the routes' sources, virtual ports, the kernel's announcements of ports coming and going; routed MIDI leaves at once. |
| `src/model/routing.rs`, `src/command/routing.rs` | Routes: `Endpoint` (port by name, or virtual), `Rule { when: Match, then: Vec<Action> }`, `Msg` and its bytes; `AddRoute`/`RemoveRoute`/`SetRoute` (never by agents). |
| `src/midi/rules.rs`, `src/midi/router.rs` | Pure: `process` runs a message through rules (`Held` keeps what each note-on became, so its note-off follows); `Table::compile` resolves routes against the ports there are, `deliver` and `retire` (ends the notes of a route that moved or stopped). |
| `src/midi/monitor.rs` | Taps from the MIDI thread through a ring into a bounded log (`Shared::monitor`); `Filter` is a route's `Match` plus direction and port; pure statistics: counts, `clock_stats` (tempo, jitter), hanging notes; capture as JSON lines. |
| `src/midi/record.rs` | `Take`: notes routed to the armed track, at `Anchor::tick_at` of their kernel timestamp; `finish` makes the clip (from the bar of the first note). The MIDI thread adds it as "Take N" when the song stops; until the conductor has answered for it, `Shared::take_pending` keeps another project from opening, and `projects::Handle` waits up to a second for it to land. |
| `src/midi/clock_sync.rs`, `src/sync/runtime.rs` | MIDI clock and song position, and opt-in Link tempo and bar phase. Both use the conductor's audible block anchor. |
| `src/model/modulation.rs`, `src/midi/modulation.rs` | LFOs, seeded sample and hold, steps and note-triggered ADSR envelopes for plugin parameters and MIDI controllers. |
| `src/midi/device.rs`, `src/ui/devices.rs` | Hardware parameter and program names, port profiles for the MIDI monitor, reviewed SysEx sends and the Devices panel. |
| `src/midi/studio.rs` | The studio's routes in `~/.kapellmeister/studio.json`: they outlive projects and run before the project's. |
| `src/ui/next/` | **The window** (`next::Shell`): Scenes, Timeline, Stage and Studio views, the browser, the detail editors, the band and the ask line, the view, panels and zoom kept in `window.json` in the data folder (`state::WindowState`). |
| `src/ui/projects.rs` | The Project menu: new, open by name, checkpoint, duplicate as, rename, export and import through the desktop's file chooser (rfd); no unsaved mark and nothing to discard, and checkpoint disabled with the reason while the project keeps no history; every operation, edit and queued shortcut bound to the project the window showed. |
| `src/ui/automation.rs` | Target selection and point edits for instrument and insert envelopes in Detail. `src/ui/next/timeline/automation.rs` edits track lanes. `src/ui/next/writing.rs` binds mixer and device gestures to a recording pass. |
| `src/ui/monitor.rs` | Studio MIDI monitor with filters, statistics, capture, panic, record arming and bound controllers. |
| `src/ui/routing.rs` | Studio MIDI routing matrix with project and studio routes, their switches and their rules. |
| `src/ui/next/studio/mixer.rs`, `src/ui/meters.rs` | Studio displays the track, bus and master levels and engine statistics from the same sources as `GET /api/meters`. |
| `src/ui/mixer_routing.rs` | Studio mixer routing for track inserts and sends, buses and the master. Studio and device cards share the sidechain picker in `src/ui/next/sidechain.rs`. An insert parameter previews while the slider moves and commits once on release. |
| `src/ui/probe.rs` | With `--ui-test`: egui's accessibility output (in egui only) read by a plugin's output hook into one `Snapshot` per frame (role, label, value, bounds in points, toggled, disabled; frame number, focus, scale) for `GET /api/ui/tree`. `mark(ui, id_salt, label, rect)` names a painted item; its label is formatted only while the tree is kept. |
| `src/ui/next/kit/`, `src/ui/next/tokens.rs` | Shared controls and the Soft machine palette, spacing and typography. See `docs/ui-design.md`. |
| `src/api/mod.rs`, `src/api/cmd.rs`, `src/api/history.rs`, `src/api/engine.rs` | axum HTTP API (on by default, 127.0.0.1:8765): commands as the API's transactions; the history tree and going to a step or checkpoint (HTTP and MCP; no agent tool moves through history, the Producer only checkpoints); plugins, instruments and audio devices. |
| `src/projects/mod.rs`, `src/projects/lifecycle.rs`, `src/projects/file.rs`, `src/api/projects.rs` | **Projects**: a project is a folder under its name in `~/.kapellmeister/projects/`, always saved: every landed change is written to it in the background (`journal.rs`). `projects::Handle` runs one operation at a time: `start` reopens the project named in `current-project` (else the first folder, else the old `autosave.kmproj` once as "Recovered", else a new "Untitled"); `open(name)`, `new_project`, `checkpoint(name)` (a tag on the commit of the revision it names, once that is on disk; without git the folder is written and the checkpoint refused with `CHECKPOINT_NEEDS_GIT`), `duplicate(name)` (folder and history, then the copy is open), `rename(name)`, `export` and `import` (paths, the window only), `close` (at exit and on SIGINT or SIGTERM: at most 3 s, then exit 130 or 143). `status()`: name, busy, history on or off with its reason, checkpoint names, the last write error; `list()`: folders and unconverted `<name>.kmproj` files, with why one cannot be opened. Such a file is converted when opened by name (first step "Imported from <name>.kmproj"; the file stays); a folder of the same name wins. Every refusal is a readable string; `in_epoch(epoch)` binds a delayed operation to the project it was asked for. `file.rs` (pure): the single-file format 1 for export, import and conversion, read back before written. HTTP, MCP and the Producer by name only. |
| `src/projects/folder.rs` | A project as a folder of diffable text files (pure): `files` and `read`; paths by id (`tracks/<id>/track.json`, `tracks/<id>/clips/<id>.clip`, `states/<slot>.state`), the order of tracks and clips listed in `project.json` and `track.json`, `local/` never committed. `read` holds the result to `command::check`. |
| `src/projects/history.rs`, `src/projects/transaction.rs` | On Open, rebuild the step tree from the active Git commit, leaf refs and checkpoint tags. Open the cursor from the checked project folder. Other snapshots load on the journal worker when selected. A damaged step reports its read error and leaves the cursor in place. Cursor moves preserve the departing leaf, move `main` and its index, and record the selected Redo child in `local/history.json`. The project write set recovers an interrupted move. When a plugin first reports an earlier knob value or sound, the journal stores the difference under a Git ref keyed by the original commit. A cursor-local copy restores it when Git is offline. The parent step and its checkpoint keep their original identities. |
| `src/projects/journal.rs`, `src/projects/git.rs`, `src/projects/recovery.rs` | **The project's history**: one background thread per open project writes every landed change into its folder (`folder.rs`) and commits it with the system git to the folder's own repository (2.36 or newer, else the folder only and history off); never waited on. A named checkpoint tags its commit. `projects::Handle::attach_engine` orders `Supervisor::on_settled` reports with conductor edits and uses `capture_boundary` to collect sounds at checkpoints, project switches and close. A cursor move takes effect in memory immediately. The folder writer has up to 100 ms for a capture stamped with the departing epoch and revision, then uses its last known sounds. Large states (over 1 MiB) are written at these boundaries. Removing or replacing an allocation also records its confirmed sound changes before the model edit. A switch holds the plugin capture through persistence and installation. Numbered project steps are written individually. The low-level writer can fold a backlog of unnumbered events; `git repack` runs only while stopped and idle once 2000 loose objects gathered, and stops for any new event. `close` waits its timeout and a moment more, then leaves a busy journal behind. `git.rs`: every call with `GIT_DIR`/`GIT_WORK_TREE` of the journal's own repository and no other inherited variable, a synthetic identity, no reflog, a timeout (then it is killed and the journal reports itself stalled), input fed from a thread of its own; a repository is the journal's only with `.git/kapellmeister-journal` (written last at init); an unfinished one is set aside into `local/`, a foreign folder or repository is left alone; a failed read at start stalls the journal (files kept) until a retry succeeds; the first commit moves `main` only from a missing branch; recovery waits for a git a killed run left running. `recovery.rs`: the folder's lock, writes through a temporary file, and reading the folder back (`reopen_repo`). |
| `src/api/guard.rs` | Who may call the API: `Origin`/`Host` check always, Bearer token for non-loopback binds. |
| `src/command/catalog.rs`, `src/api/mcp.rs`, `src/osc.rs` | Named command schemas come from `Command`. Streamable HTTP MCP at `/mcp`, named REST routes and OSC submit edits through the conductor. |
| `src/agent/mod.rs` | **The agents**: what the window and the API read of them (`Status`, `Line`, `Activity`), the models per role (`models`, `scripted_models`, `StandIn`), the Producer's `Memory`, and what a landed turn's project tools and sounds wait for (`project_files`, `wait_for_instrument`). Everything in the files below is reached through `agent::`. |
| `src/agent/handle.rs` | `Handle`: how everyone reaches the agents (prompt, ask, cancel, jam, heat, the Producer's voice, what the user said), and the requests it queues for the band leader. |
| `src/agent/leader.rs`, `src/agent/leader/jam_run.rs` | **The band leader**: `spawn` starts its thread. It serves prompts one at a time, starts every turn on a thread of its own, follows another project's opening, has profiles written and presets listed for plugins it does not know yet, and carries out what a landed turn decided (sounds, speech, hardware, project files). `jam_run.rs`: starting and stopping the jam, and carrying out what the schedule says should start now (plan, compose, touch, launch, extend). |
| `src/agent/turns.rs` | **Taking a turn**: `take_turn` runs one turn for the Producer or a player and lands what it staged as one transaction (`submit_expecting`, staged again on the current project if ids moved); `prompt_turn` is a Producer turn for the user. |
| `src/agent/turn.rs`, `src/agent/tools.rs`, `src/agent/tools/`, `src/agent/context.rs` | The bounded turn loop on a private copy of the session. A jam turn also stops `turn::MARGIN` (250 ms) before the bar line it works towards (`Due`: a compose before the switch, a touch before the touch clearance; `jam::Jam::due` follows an extension and is replaced on a launch) and keeps what it staged; a reply that arrives later is not acted on, a reply after the line itself drops the whole turn (`TurnEnd::Missed`), and no round starts with less than `turn::LEAD` (5 s) left. The Producer's tools: the command catalog minus lock/unlock, the read tools (`listen` hears the live project, not the turn's own changes; `list_params` also reads inserts; `find_sounds`, `find_styles`), `save_sound` and `load_sound` (staged as effects, carried out once the turn has landed), `say` while the user has chosen a voice, and the band tools (`hire_player`, `dismiss_player`, `plan_section`); `jam::hire` and `jam::release` hold the hiring and dismissal rules the window's band controls use too. A player's tools: its own clips, notes and sound, and `write_part`; on its copy every other track belongs to someone else. `replay` rewrites a turn's ids for a newer project. `tools/` holds the band, project and sound tools and `replay`. The standing prompts. |
| `src/agent/schedule.rs`, `src/agent/jam.rs` | **The jam**: `schedule` (pure) says who starts what on each bar, `after` what follows from an event: plan, compose, touch, launch, extend, back-off. `jam.rs`: the band (whoever owns tracks), what each kind of turn is told, the section switch. A jam turn is also told what the user changed since that agent's last one (`user_edits`). |
| `src/agent/listen.rs` | **What an agent hears**: `report` (pure) turns the last seconds of a track, a bus or the master (`Supervisor::listen`) into text: peak and average level, four band levels from an averaged spectrum per channel, stereo width and side, the lowest strong pitch, a triad only when one really sounds, onsets per bar. `agent::ears` reaches the engine and waits once for a point that was not kept yet. |
| `src/agent/outside.rs` | **What agents reach outside the project**: `Outside { ears, state, set_state, presets, load_preset, synth, speak, hear, home }`, built on the supervisor (`Outside::new`; `without_provider` for a session that may not call one) or by tests. Every turn takes one. |
| `src/agent/profile.rs` | **What is known about a plugin**: `write_profile` (one model call per 800 parameters, the answer checked against the plugin), `Profiles` (`~/.kapellmeister/profiles/`: `save_new` never writes over a file, `touch` adds a parameter the user moved), `notes` (what a turn's opening says). The band leader asks for a profile the first time a plugin runs without one. |
| `src/agent/sounds.rs` | **The sound library**: `Sounds` (`~/.kapellmeister/sounds/`: `<id>.json` and `<id>.state`, and the presets each plugin exposes in `presets/`), `rows` (search), `keep` and `put` (through the engine, after a turn has landed). A kept sound records its `author`. `keep` tags a sound with `listen::tags` from a phrase played through the saved patch in a helper of its own, or from the track's listening ring when that cannot be rendered. |
| `src/audio/capture.rs` | The microphone for push-to-talk: `start` opens the input, `Capture::level` for a meter, `stop` closes it and returns a mono `Recording` (60 s at most); `wav` (pure) makes the upload. The input callback neither allocates nor locks. |
| `src/agent/voice.rs`, `src/llm/stt.rs` | **Speech both ways**: `voice::synthesize` (the Realtime speech model, billed per token of the response), `voice::player` (a line into a track's `PcmInput`, kept between lines), and the `say` tool's effect; `stt::transcribe` posts a recorded clip to the transcription endpoint (billed per minute), `multipart`, `transcript` and the cost functions are pure. The band leader turns what the user said (`Handle::hear`) into a prompt that ends with `voice::SPOKEN`; its receiver hands the talk attempt the request the clip became (its answer and its own stop, which the ask line follows like a typed one), else why not (the ask line shows that in `ask.error`). |
| `src/agent/device_profile.rs`, `src/midi/device.rs` | Hardware profiles: `write_device_profile` has a model extract named CC, NRPN and SysEx parameters from MIDI documentation (always unreviewed), `from_file` is the `device-profile` command; `DeviceProfile`, `load_profile`, `encode_param` (pure) in `midi/device.rs`. |
| `src/llm/chat.rs` | The tool-calling conversation: `ChatBackend::round`, and the pure request bodies and reply parsing for both wire formats (OpenAI Responses, Anthropic Messages). |
| `src/llm/backend.rs` | The HTTPS backend behind `ChatBackend`: one retry, error taxonomy, what a call cost and the session's spend. Everything but `post` is pure. |
| `src/llm/mock.rs` | A stand-in model: scripted for tests, keyword-driven for `--mock` and for running without a key. `Script` (`--mock-script <file>`, JSON): `producer` and `player`, each a list of replies `{"text", "calls": [[tool, args], ...], "delay_ms"}` the turns of that role take in order (a reply without calls ends its turn; one with `delay_ms` comes that many milliseconds after it is asked for, as a slow model's would, so a running turn can be watched or cancelled; a used-up list ends a turn at once), and `heard`, what each spoken clip that is not silent said. With it the jam may start, a spoken line is a half-second 880 Hz tone (`voice::tone`), a silent clip is refused (`voice::hear_scripted`), no provider is called and profiles are not written. |
| `src/llm/tool_schema.rs` | Strict tool schemas derived from Rust types (schemars) for the Responses API. |
| `src/llm/tts.rs` | Speech through the Realtime API (WebSocket). |
| `src/llm/styles.rs` | The style catalogue from `styles.json`: per genre a tempo, key, line-up of tracks and effects, brief and a starting bar; `Style::sheet` and `StyleCatalog::find` are what the `find_styles` tool answers. |
| `src/config.rs` | `config.json`: providers, models (each with its price and its `extra` request fields), the model per agent role, the session's spending limit in dollars, speech model, voices and what speech and transcription cost. |
| `src/secrets.rs` | API keys and the API token: environment first, then `.env`. |
| `src/console.rs` | Logger: stderr plus the console pane. |
| `src/banner.rs`, `src/log_fmt.rs` | The terminal's startup banner, and colours for log lines on a terminal (plain text elsewhere). |
| `src/history_tree.rs`, `src/history.rs` | HistoryTree keeps the step tree, selected redo child and snapshot retention. The history module supplies the existing labelled step representation. |
| `src/conductor/history.rs` | Project snapshots share plugin sounds by slot. Settled edits and boundary captures move with the conductor’s history cursor. |
| `src/library.rs` | The window's way into the sound library: `sounds` (with when each was kept) and `load` (the sound's plugin afresh on the track as one user step, then its state or preset, all in the project of the epoch the window showed), and `preview` (an audition's phrase through the sound's plugin in a helper of its own, with a `waveform` summary), each run as a `Job` the window polls. |
| `src/music/`, `src/sequencer/`, `src/midi/` | Scales, chords, runs; cycle conditions, probability, Euclidean, swing; SMF and MIDI clock helpers. |
| `src/audio/` | Audio analysis (`analysis`, `spectrum`, `onset`) and the master's safety `limiter`. |
| `crates/km-ipc` | Helper control protocol and shared-memory hand-over; the only engine crate the app links. |
| `crates/km-host` | The plugin helper process: one CLAP, VST3 or LV2 (`lv2` feature) plugin, its audio thread and its X11 editor window. The only crate that links plugin-hosting libraries. |
| `crates/km-test-plugin` | The test instrument (a cosine per note, `gain` and `octave`) as CLAP, VST3 and LV2 from one library; LV2 Turtle in `lv2/`. `crates/km-host/tests/formats.rs` holds every backend to the same tests with it. |
| `crates/km-probe`, `crates/km-probe-io` | Measurement programs; results in `docs/p0-probe-results.md`. |
| `crates/km-probe-journal` | Measures a git-backed journal of the folder layout against a seeded two-hour jam with real plugin states at 128 frames: commit times, repository size, gc, audio deadlines. Results in `docs/journal-probe-results.md`. |
| `src/tests/` | App unit tests, one file per area (each under 1000 lines). |
| `tests/acceptance/` | **The acceptance suite** (all `#[ignore]`, tiers `ci_`, `local_`, `billed_`): `App::start(Opts)` runs the built binary with `--ui-test` on a private PulseAudio server, folders, port and plugin links, and refuses to run without `KM_XVFB=1` (set by `scripts/with-xvfb.sh`); `by_id`, `find`, `near` over the UI tree; `click`, `right_click`, `click_with`, `drag`, `key`, `type_text`, `hold` through XTest, each waiting for the window to draw; `until`, `get`, `post` (status and body); `record_sink`, `start_recording` and `stop_recording` (the output until stopped), `speak` (samples into the microphone, `km_mic`), `spend_line`, `shot`, `stop`, `restart`. `Opts::script` runs the agents on a `--mock-script`; `Opts::model` on a real one, with the checkout's `.env` linked into the working folder. Each launcher run writes `target/acceptance/<UTC stamp>-<unique suffix>/report.md` (with each scenario's spend) and a folder per scenario. |

## Coding style

Read **[docs/coding-guide.md](docs/coding-guide.md)** before writing
significant code. Key rules:

- Core logic is **pure functions**; changes take a value and return a new one.
- Lock shared state only for a `.clone()`, never across inference or I/O.
- **No allocations, locks or waiting on an audio thread** (app callback or helper).
- Every new pure function gets a test.
- **Toolchain alignment**: the Rust version is pinned in `rust-toolchain.toml`
  so local and CI clippy see the same lints. CI runs
  `cargo clippy --workspace --all-targets -- -D warnings`. Don't add
  `#[allow(clippy::...)]` to silence a failure; fix the pattern.
- No em dashes in documentation or user-visible strings (see `docs/ui-design.md`).

## Key invariants - do not break these

1. **Audio threads never allocate, lock or wait.** The engine's callback waits only for its plugin chains, up to the block's deadline.
2. **The app never loads plugin code.** Plugins run in `km-host` processes; CI fails if a hosting crate enters the app's dependency tree.
3. **Core logic is pure.** Side effects stay at the edges (UI, API, network, threads).
   **Every change to the project is a `Command` in a `Transaction` sent to the conductor**;
   nothing else writes the session but opening a project (`conductor::Handle::open`, through
   `projects::Handle`), which puts a whole project held to the commands' rules
   (`command::check`) in its place. A new command is one enum variant; the exhaustive
   matches show every place that must handle it, and it gets an arm in the random-command
   test (`src/tests/project_fuzz_tests.rs`).
4. **API keys never enter shared or saved state.** Look them up through `secrets::get` at call time.
5. **Every cloud call is billed.** Count what it cost (`backend::add_session_cost`) and check `backend::within_budget` before each request.
   **An agent changes the project only through its tools**, which stage commands for one transaction; it never writes the session or talks to the engine directly.
   **A track's owner alone writes its content** (clips, notes, sound, its scene cell); an agent that owns no track (the Producer) may still launch scenes and arrange sections of players' tracks. Locks hold for every agent.
6. **The HTTP API stays behind `api::guard`.** Don't add routes outside the guarded router, and don't open CORS.

## Crate versions (locked)

- egui/eframe 0.37 - UI (panels attach to the root `Ui` via `App::ui`)
- axum 0.8 - HTTP (route params use `/{param}`)
- ureq 3 - HTTPS client for the model providers (one shared agent)
- tungstenite 0.29 - blocking WebSocket client for Realtime speech
- clack-host / clack-extensions 0.2 (CLAP), vst3 0.3 (VST3), livi 0.9 (LV2), x11rb 0.13 - in `km-host` only
- rustix 1, rtrb 0.4 - shared memory, futexes, lock-free rings
- cpal 0.18 - audio output (ALSA); audio_thread_priority 0.38 - real-time priority through RTKit

## HTTP API (port 8765, loopback only by default)

Requests with a non-loopback `Origin` or `Host` are refused. `--api-host <addr>` binds
another address and then requires `Authorization: Bearer $KAPELLMEISTER_API_TOKEN`.

```
GET  /api/status                 name and version
GET  /api/project                project, performance, undo/redo labels
POST /api/cmd                    {"cmd": "add_track", "name": "Bass", "role": "bass"}
POST /api/cmd                    {"label": "...", "at": "next_bar", "epoch": 0, "cmds": [ ... ]}   one transaction
POST /api/cmd/{name}             one command by its name, its fields as the body (?label=..., ?at=next_bar)
GET  /api/log?since=<rev>        log entries after a revision
POST /mcp                        streamable HTTP MCP: every command as a tool, get_project, get_log, apply_transaction, the project tools,
                                 get_history, goto_step, undo and redo
GET  /api/projects               {"current": {"name", "busy", "history_enabled", "history_off_reason", "checkpoints", "error"},
                                 "projects": [{"name", "modified", "error"}]}
POST /api/projects/open          {"name"}; /new {}; /checkpoint {"name"}; /duplicate {"name"} (opens the copy);
                                 /rename {"name"}: 409 with the reason
POST /api/undo, /api/redo       optional epoch. Returns the edit label. Retry with {"move_id": N} to follow the same request.
GET  /api/history               {"epoch", "current", "checkpoints": {name: step}, "steps": [{"id", "parent", "author", "label",
                                 "rev", "on_line", "branches", "last_child", "has_snapshot"}]}: every retained step, root first
GET  /api/history?move_id=N      status and outcome of a pending move (also get_history with move_id)
POST /api/history/goto           {"step": id} or {"checkpoint": "name"}, optional epoch. Returns the current step and label.
                                 Go To, Undo and Redo return 503 with status "pending" and move_id if still running after 60 s.
                                 A successful move can include a warning if a plugin editor failed to restore. The move has applied.
                                 A refusal returns 409 with its reason. Agents cannot move through history.
GET  /api/midi/ports             ALSA sequencer ports a track can send to
GET  /api/midi/routes            every route (studio's and project's): live, off, missing ports; ports
GET  /api/midi/studio            studio routes, clock ports and port profiles; PUT updates the supplied settings
GET  /api/midi/monitor?since=N   records after N; POST {"since", "limit", "filter"} filters
GET  /api/midi/stats             per port and way: counts, clock tempo and jitter, hanging notes
POST /api/midi/capture           {"on": bool}
POST /api/midi/inject            {"to" | "from": endpoint, "messages": [...]}   (MidiRequest::Send / Arrive)
POST /api/midi/panic
POST /api/midi/import            a Standard MIDI File as the body: its tracks become tracks and clips
GET  /api/midi/export            the project as a Standard MIDI File
POST /api/midi/devices/{id}/parameter   {"port", "name", "channel", "value"} sends a profile's named parameter
POST /api/midi/learn             {"track", "target": {"insert", "id"}} binds the next controller; {} stops
GET  /api/plugins                plugins on this machine: key, name, format, instrument
POST /api/plugins/rescan
GET  /api/engine                 audio device (and the cores the chains run on); every plugin: slot, strip, state, late, editor, latency
POST /api/engine/editor          {"track": 0, "open": true}   or {"insert": 5, "open": true}
POST /api/engine/reload          {"track": 0}   restart a crashed plugin with its last state
GET  /api/engine/params?track=0  a plugin's parameters (?insert=5 for an insert)
GET  /api/audio/devices          output devices: id, name
POST /api/audio/device           { "device": id or name or null, "frames": n or null }: switch the output live
POST /api/bounce                 {"name", "from", "to", "tail", "sample_rate", "stems": [{"track"} | {"bus"}]}
                                 202; master.wav and stems into ~/.kapellmeister/exports/<name>-<UTC stamp>/
GET  /api/bounce                 {"state": "idle" | "running" (progress) | "done" (files, seconds, peak) | "failed"}
GET  /api/ui/tree                with --ui-test only (404 without): {"frame", "focused", "pixels_per_point",
                                 "nodes": [{"role", "label", "value", "bounds", "toggled", "disabled"}]}
GET  /api/meters                 {"strips": [{"strip", "level": [l, r], "held": [l, r]}], "engine": {"load", "peak",
                                 "blocks", "late_blocks", "limiter_db", "realtime", "device_errors", "helpers_without_realtime"}}
POST /api/meters/reset           forget the held peaks; answers like GET
```

`POST /api/cmd` answers `{"rev", "created"}`, or 409 with the refusal (an unknown
plugin key included). A transaction with the `epoch` of `GET /api/project` is refused
once another project has been opened.

## Not yet built

- Version 1.0.0 is set only when all of this is built or listed as a known limit, each phase ended with a run of the real binary through its API, the user's acceptance run is done, and every pull request is merged.

# Kapellmeister

<p align="center">
  <img src="assets/header.svg" alt="Kapellmeister" width="800"/>
</p>

Kapellmeister is a Linux MIDI sequencer and plugin host. Write notes in a piano roll or step grid, arrange clips into scenes and songs, and mix CLAP, VST3 and LV2 instruments through inserts, sends and buses. Each plugin runs in a separate helper process. Connect hardware over ALSA MIDI or control the same project from an MCP client, HTTP or OSC.

The Producer and its players can compose alongside you. Give the Producer a musical direction in the ask line at the top of the window, or run with `--mock` to try the workflow locally. An agent's edits land together at a bar line, carry its name and can be undone in one step. Lock a part or parameter to keep it under your control.

Space starts or stops playback outside text fields, Tab switches between Scenes and Timeline, and Ctrl+K focuses the ask line. The Browser opens when you choose a library icon, and the Band shows its players on hover or while a jam is running. Select a track or clip to open Detail. In Scenes or Timeline, Ctrl+Alt+M opens the mixer with track, bus and master strips side by side. Drag the divider to resize either bottom panel. The window remembers its view and panel sizes in `window.json` in the data folder.

Kapellmeister grew out of Lukas Steiger's MIT-licensed Impulse Instruct. The original built-in synthesizer is available at [v0.8.0](https://github.com/jochenparm/impulse-instruct/tree/v0.8.0).

## Projects

Kapellmeister saves each change in the background to a project folder under `~/.kapellmeister/projects/`, alongside the plugins’ sounds. At startup it reopens the last project at the most recent state written to disk.

In the **Project** menu, **New** (Ctrl+N) starts a project and **Open** (Ctrl+O) opens one by name. **Checkpoint** (Ctrl+S) names the current state in the project’s history. **Duplicate as** (Ctrl+Shift+S) opens a copy under a new name with its history. **Rename** changes the current folder’s name. When editing text, use the menu for these commands. **Export** writes a single-file copy anywhere and **Import** opens one from anywhere as a new project, through the desktop's file chooser (on Linux the desktop portal, or Zenity without one).

Original WAV, AIFF and FLAC files live in the project’s `media/` folder. Each file is named by its SHA-256 digest and extension. Git stores the references, so keep the media folder with the project even after removing a clip. Undo can still need that recording. **Duplicate as** copies the folder with its history. **Export** includes each file used by the current revision once. If a referenced file is missing or damaged, export reports the problem and leaves any previous export in place.

If the last project is missing or unreadable, Kapellmeister opens an empty project and shows the reason in the Project menu. If the folder changes outside Kapellmeister while you are editing, further edits stay in memory. Choose **Duplicate as** to keep those edits in a new folder with the project's history, or reopen the original to load its contents. If a plugin cannot supply its current sound during a checkpoint or project change, Kapellmeister keeps its last known sound where available. The Project menu names the affected track instrument or insert.

The history strip groups consecutive edits of the same kind by the same author. Click a group to return to its last step. The **History** button lists individual edits, including initial API setup steps. Undo and Redo move one step at a time.

The history needs git 2.36 or newer on the system. Without it every change is still written, but the project keeps no history and a checkpoint is refused with that reason. Interrupted (Ctrl+C) or asked to end (SIGTERM), the app finishes writing the project for at most three seconds, then ends. Projects that earlier versions saved as single `.kmproj` files are listed by name and become folders when first opened; the file stays as it was. The old autosave opens once as "Recovered" while there is no project folder yet. Which clips are launched is kept with the project.

The Producer can list projects and set a checkpoint, open, start or duplicate one by name too, once its turn is over. Agents, the HTTP API and MCP name projects; only the window takes a path.

## Editing and playback

Drag an instrument or effect from the Browser onto a track header to load it there. To create a track with that device, drop it between columns in **Scenes** or in the empty row below the tracks in **Timeline**. One Undo removes both.

In **Timeline**, double-click the empty row or click its **+** to add an empty track. The switches under a track’s name mute it, solo it, arm recording or lock it against agent edits. In a narrow header, open **…** for the same switches.

Press Ctrl+Alt+B to fold or open the Browser. Use Ctrl+F to search, the play button to preview a sound and a double-click to load it on the selected track. Plugin rows show the tracks and buses using them or the maker if unused. Choose **Keep sound** beside the destination track to save the current instrument patch with a name and tags. If the instrument changes, start a new draft.

In **Scenes** or **Timeline**, select a track to open **Devices** in Detail. Click the track name beside the colour swatch to edit its settings. Click anywhere in the dashed **+** slot to choose a plugin, or drag one there from the library. The chain header shows how many frames of delay the running devices add. In a narrow panel, hover over the device count to see the delay. On a running device, **Presets** lists the sounds the plugin shares with the host. Choosing one changes the sound in place. Undo restores the previous sound. **Open editor** opens the plugin window and **All parameters** lets you search by name or group. Drag a knob to hear the change. Releasing it creates one undo step. Ctrl+click an instrument knob, or right-click it and choose **Lock for agents**. To lock a track or clip in **Scenes**, open the track header’s menu or right-click the clip cell and choose **Lock**. Ctrl+Z undoes and Ctrl+Shift+Z redoes. The transport sets the tempo, the time signature and the swing. At 100 % swing the off-beat sixteenth sits at three quarters of its pair.

Use the power button on a device card to bypass it. Turning off an instrument also pauses its MIDI effects. The plugin and its editor stay loaded, audio effects can ring out, and external MIDI outputs keep playing. The project saves the power setting. Turn the device back on to choose a VST3 preset. For a MIDI effect, its instrument must also be on.

Undo, Redo and Go To keep a native editor open while the same plugin instance occupies its slot. For instruments this includes steps loaded from the project folder. Older folders without installation information may reopen the instrument. Removing or replacing an instance closes its window, even if you reinstall the same plugin. A project switch or app close shuts the editors to capture their sounds. If the operation is abandoned, each editor reopens if its original instance still owns the slot in the same project.

Open **Create** in the menu bar or right-click the background in **Scenes**. Add a MIDI track with **Ctrl+Shift+T**, a return track with **Ctrl+Alt+T** or a scene with **Ctrl+I**. The same menu lets you hire a player and add a scene to the song chain.

Use **+** below the scene names for an empty scene or **+** below a track for a scene with a new clip on that track. Double-click an empty slot in an existing scene or select it and press **Ctrl+Shift+M**. In the view header, **Launch on** chooses between immediate launch and the next bar.

In **Timeline**, double-click a free bar to fill it with a new clip in that bar’s time signature. In either view, the clip opens for editing without starting playback. One Undo removes the clip and any scene created with it.

Press **Ctrl+D** or choose **Duplicate** to copy selected clips without changing the clipboard. In **Scenes**, copies go into the next free rows. In **Timeline**, copies follow the selected span, keeping gaps and playback offsets. An overlap disables Duplicate. One Undo removes the copies.

Select a clip cell in **Scenes** or a placement in **Timeline** to open its **Clip** editor in Detail. Edit the name and drag the bar count beside it to change the loop length. In **Piano roll**, **Pointer** places the cursor with a click, selects notes with a drag and adds a note with a double-click on empty space. Press **B** or use the pen in the header to switch to **Draw**, then click or drag to create notes. In either mode, drag a note to move it or drag its right edge to change its length. **Grid** snaps from quarters down to thirty-seconds, triplets included; **Off** places notes to the tick. The selected note’s inspector sets its length, velocity, probability, ratchet and condition (which pass it plays on out of every so many passes of the clip). Dragging one of these values is one undo step. The **Vel** lane below the notes shows their velocities.

In **Piano roll** or **Steps**, press **Ctrl+A** to select all notes in the clip. **Left** and **Right** move the selection by one grid step. Hold **Shift** to shorten or lengthen each note instead. In **Piano roll**, **Ctrl+1** halves the step and **Ctrl+2** doubles it within the available straight or triplet divisions. **Ctrl+4** switches between the last grid and single ticks. **Steps** always uses sixteenths.

Shift-click to add or remove a note from the selection. Right-click a selected note or use **Edit** to duplicate, quantize, transpose or delete the selection. **Ctrl+D** puts the copies immediately after the selected span and selects them. **Ctrl+U** opens Quantize. Choose the grid and strength, select **Starts** or **Starts and ends**, then press Enter. **Ctrl+↑** and **Ctrl+↓** transpose by a semitone. Add Shift to move by an octave. **Delete** removes the selected notes.

In the same Clip editor, switch to **Steps** to paint sixteenth notes. On a drum track a row shows what its pitch plays, as the track's drum map names it; right-click a row's name to name that pitch, or to give a track without names the General MIDI ones. Agents read the same names. In **Scenes**, assign one clip per track to a scene and use the row’s launch button to start it on the next bar. Empty cells leave their tracks playing. Open **Song chain** to add scenes, set each slot’s length in bars and reorder the slots. **Play song** follows the chain. **Loop** wraps it to the first slot.

Choose **MIDI** beside the piano-roll tools to show two lanes below velocity. Pick a controller, pitch bend, channel aftertouch, key pressure or program changes from either menu. Clips with recorded MIDI events open with their lanes visible. Click to add a point on the grid, drag it to change its time and value, or right-click to remove it. Click a point to enter an exact value. Shift-click a point to switch its outgoing line to a step or back. Program changes always step. Each gesture is one Undo.

Select track headers with **Ctrl** or **Shift** and press **Ctrl+G** to put them in a group. Select tracks at the same level, including other groups, to nest them. The chevron folds the members in Scenes, Timeline and the mixer. A group slot launches its members’ clips in that Scene. The Timeline shows a summary of their placements.

The mixer routes each member through its group’s inserts, sends and fader. Choose a group or **Master** above a track’s fader to move it. Disarm the tracks first. Removing a group keeps its members and removes the group’s devices. **View → Mixer devices** hides or shows the device names.

For clip automation, select **Automation** in the Clip editor, then choose an instrument or insert parameter. Click the graph to place or select a point, adjust its tick and value, and choose **Apply point**. Values use the plugin's own units. Each edit is one undo step. Saved lanes remain editable when the plugin is offline.

Timeline automation follows absolute song ticks through gaps and loops. An enabled lane takes precedence over the same parameter's clip envelope. Disable it or launch a live clip or Scene on that track to hear the clip envelope again. **Back to Timeline** restores the track lanes.

On the **Timeline**, press **A** to show or hide all automation lanes, or use the envelope button on a track header. Choose volume, pan, a send or an instrument or insert parameter. Click the line to add a point, drag to move it, Alt-drag a segment to bend it and right-click a point to remove it. Moving a clip leaves the lane in place.

Choose a mode for each enabled lane, then select **Arm automation** beside the recording buttons and play the Timeline. You can leave every MIDI track disarmed. Use the loop brace and **Punch in** or **Punch out** to limit the part of the song you overwrite.

| Mode | What happens when you move a control |
|---|---|
| Read | The lane plays until you adjust its control by hand. This switches the lane off. Turn it back on in the lane header. |
| Write | Recording starts at playback or punch-in with the control's setting. Each move changes the value held until the next move. |
| Touch | Recording starts when you move the control. Release it to return to the existing line. |
| Latch | Recording starts on the first move and holds the last value after release. |

A dot marks controls with automation. Watch the red line as you move a fader, pan slider, send or device knob. Stop playback or disarm automation to commit the whole pass. One Undo restores the previous lines across all tracks.

To transpose notes or add an arpeggiator, select a track and choose a plugin marked **MIDI** under **Effects** in the Browser. You can also drag it onto the track or its device chain. Each block passes through the MIDI effects, the instrument and then the audio effects. A MIDI effect waits for an instrument on that track. Bypassing or reordering MIDI effects releases held notes.

Open **Studio → Mixer routing** to add up to seven inserts to a track, bus or the master. MIDI and audio effects share the seven slots on a track. Buses and the master take audio effects only. Track sends feed buses after the fader by default. Choose **Pre** on a send to feed it before volume and pan. The mixer compensates for plugin latency across each path. If a single plugin reports more than five seconds of latency, the engine stops that plugin and shows the reported delay. Reduce the plugin’s latency setting before reloading it. Choose **Reload** on a crashed instrument’s card in **Devices** to restore its last sound.

To duck a bass under a kick, put a compressor with an auxiliary input on Bass. In **Devices**, click **Sidechain** and choose Kick. The meter shows the key signal after Kick’s fader. The frame count shows how long the mixer delays that signal to meet the audio entering the effect. Turn the switch off to keep the choice for later, or choose **None** to disconnect it.

Tracks, groups and return buses can supply the key. Sources that would feed the effect back into itself are unavailable. **Studio → Mixer routing** also exposes sidechains on return and master effects. The host uses a mono or stereo auxiliary input on CLAP and VST3 effects and designated sidechain ports on LV2 effects. Mono inputs receive the average of both channels.

The mixer shows stereo peaks after each track and bus fader, and the master after its limiter. Hover over a meter for its current and held peaks in dBFS. Click **Master** at the bottom of the mixer and choose **Reset peaks** to clear the held marks on every strip. Click the load meter to open **Studio → Audio**. The Engine graph shows the last minute of load, its peak, late blocks, limiter gain, real-time priority and stream errors. Clear the graph to count from the current moment. **Studio → Mixer routing** also shows live engine readings. Hover over **Helpers without RT** to see which running plugins lack real-time priority.

Open **Studio → MIDI routing**. Click an empty crossing to connect its source and destination. **All** shows both scopes and creates project routes. Choose **Studio** to create a route that survives project changes. A dot marks a project route, a square marks a studio route and a hollow mark means the route is off. A dashed yellow outline means a port is missing. Click a connection to remove it.

Right-click a connection or choose **Rules** to see its last ten seconds of traffic. Add a rule with **+**. Choose the messages and channels, add key, velocity or controller ranges, then add actions to the right of the arrow. Drag the velocity curve to change its response. Drag a grip to reorder rules. The menu also offers JSON editing. **Apply rules** saves the whole draft together. An edit to a project route takes one Undo step.

In **Studio → MIDI monitor**, the Routing column shows where each input went, what changed and which rule dropped a message. Clock runs and controller sweeps fold together. Capture saves every raw message, even while the display is paused. The sidebar shows clock jitter and notes held for at least a second. Release an input note to stop its routed copies or release just one output note. Panic stops all notes.

### Record MIDI

Arm one or more tracks on the mixer strips or in the Timeline headers. Each armed track plays its instrument while stopped. The chevron beside the two record buttons opens recording settings. In a narrow window the recording buttons sit beside the menus.

- Choose **Free inputs** for keyboards with no enabled route, pick a named MIDI port, or choose **Routed** to record what existing routes send to that track. A missing named port stays silent.
- Choose an input grid to snap new note starts, or **Off** to keep your timing. Notes and MIDI expression share the same starting point.
- Select an empty slot in **Scenes** and press **Shift+F9** or click the dot in a slot. All armed tracks record into that row. For occupied slots, launch the clips first. **Overdub** adds to the playing clips. **Replace** replaces the notes and expression in each clip that receives input.
- On the **Timeline**, click the round dot or press **Shift+F9**. Recording starts at the playhead, or at the edit cursor when stopped. Drag a brace above the ruler and enable **Punch in** to start at its left edge and **Punch out** to end at its right edge. Turn **Loop** off for a single pass or leave it on to hear the last take while recording the next one.
- Click the active record button again to finish and keep playing, or stop playback. Launching another scene ends a Scenes pass. New Scenes clips grow to whole bars. A single clip can span up to 64 bars in 4/4 or its equivalent in other meters. One **Undo** removes the entire recording across all armed tracks.

Arming leaves Undo history alone. Removing a track disarms it. **Studio → MIDI → Record** selects a single track instead. In that mode **Play** starts a new clip and **Stop** finishes it. With mixer arms, **Play** alone only starts playback.

On the **Timeline**, select a clip with takes to see its passes below the track. Drag across a pass to use that range in the clip. The newest pass fills gaps. Every placement of the clip shares those choices. Delete a pass with its trash button, or use **Flatten comp** in the track header to keep just the assembled notes and expression. Each action takes one **Undo**.

Click the headphones to hear one pass through the track's instrument and MIDI output. Click again to return to the mix or to stop if playback was stopped. Bounces and exported stems use the assembled clip. The band's listening pauses during the solo and its processing delay. Once the mix resumes, the band can hear any echo or reverb that is still ringing out.

In the **Mixer**, turn a send knob to feed a return bus. Click **Post** below the knob to switch to **Pre**. Post follows the track’s volume and pan. Pre sends the stereo signal after the inserts, even with the fader down. Both respect mute and solo. Selecting Pre on an unused send connects it at zero volume. The return strip counts its connections and shows how many are Pre. You can also switch a connected send in **Studio → Mixer**.

Under **Studio → Devices → Controller learning**, select the track and plugin parameter, choose **Learn controller**, then turn the hardware knob.

Click the **Metronome** beside the time signature to hear the beat during playback. Hover, hold or right-click it to adjust volume and the first-beat accent. The click goes only to your monitoring output. Recordings, exports, stems and the band's listening stay free of it.

Choose **Count-in** beside the metronome or in its settings in a narrow window. Start recording from a stop to hear one or two bars before recording, even when the playback click is off. You can play along during the count. Recording begins on the next downbeat, and **Stop** cancels the count.

Select a clip in **Scenes** and switch to **Timeline**. Open **Arrange → Placements**, set its start and length in ticks, then choose **Place selected clip**. A placement trims or repeats its clip. Drag a placement to move it or drag its right edge to resize it. To remove it, select it and choose **Arrange → Placements → Remove**. Press **Ctrl+E** to split at the playhead, at a position chosen on the ruler, or at both edges of a time selection. Right-click a placement to split it at the nearest grid line. **Ctrl+J** joins consecutive placements into a new clip and keeps gaps silent. Each edit is one Undo step. **Arrange → Append section** adds a scene on the first free bar. Set a loop under **Arrange → Loop** using its start and end ticks. Launching a scene takes over its occupied tracks until you choose **Back to timeline** on each one.

In **Timeline → Arrange → Tempo changes**, choose a bar and BPM, enable **Ramp from previous tempo** for a gradual change, and choose **Set tempo change**. Click a tempo point on the lane to edit it at its exact tick. Agents and the API use `set_tempo_change` with `"ramp": true` to reach a point on a straight line in ticks from the preceding point, or from the project tempo at the start. Playback, MIDI clock out and a Link session without peers follow the ramp. MIDI export represents it with a tempo step each quarter note. The transport shows the song’s tempo alongside the project tempo while the change applies. Each loop pass starts again at the tempo of its first bar. Clips launched outside a song use the project tempo. An external MIDI clock or Link peers can supply the tempo.

Use **Arrange → Meter changes** to set or remove a time signature from bar 2 onward. The meter lane shows where each signature begins. Bar 1 uses the project signature. Agents and the API use `set_meter_change`. The clip editor counts bars and beats from the selected placement or song section. A clip outside a song uses the project signature. Bar-line edits, jam sections, song slots, Link and plugin transport follow the playing song’s bars. MIDI export includes meter changes, and inserting or deleting time keeps them on their bars.

To write a stereo master WAV, open the **Browser**, select **Files → Project & MIDI → Audio export**, then expand **Export audio**. Choose a tick range or the end of the arrangement, set the sample rate and tail, and select any track or bus stems. **Export WAV** runs in the background and shows the destination when it finishes. Each export gets its own folder under `~/.kapellmeister/exports/`.

In **Browser → Files → Project & MIDI → MIDI files**, enter a `.mid` path and choose **Import** or **Export**. Import adds editable tracks for the file's MIDI channels. Export writes the linear placements. An untouched file round-trips byte for byte. After edits, unedited notes, controllers, tempo changes, text, SysEx and release velocities retain their file data. When event times cannot share a MIDI time division exactly, export reports the conflict.

## Working with the Producer

Press Ctrl+K to focus the ask line, type a request such as “keep the kick and give the bass a different rhythm”, then press Enter. Its changes land together on the next bar line as one undo step carrying its name. For lasting directions such as genre, references or things to avoid, open **Band** and choose **Settings → Edit brief** on the Producer card. Choose **Apply** to save the project brief. Every agent reads it on every turn, and the Producer adds to it when you decide something lasting. Each turn also starts with what you changed since that agent's last one, so nobody puts back notes you just deleted.

Agents can listen to the master, a track or a bus and get numbers back: level, balance across four frequency bands, stereo width, the lowest pitch, the chord and how busy the rhythm is. They hear what is playing now, so the song has to be running, and what an agent changes in a turn is heard on its next one.

Ask the Producer to hire a player for a track or use a named style. From then on only that player writes its tracks' clips, notes and sound, while the Producer still plans, launches scenes and arranges. In **Band**, choose **Hire player** and give it a name, its tracks and, if you like, a sentence on how it plays. **Dismiss** beside a player gives its tracks back. Neither calls a model. Each of the 29 styles describes its tempo, key, track line-up, effects and character. Choose **Start jam** in the Band panel to have the band compose one section while the previous section plays. The switch happens on a bar line, and completed sections land on the timeline. A player stops a quarter of a second before the bar line its part is due for and keeps what it wrote until then. If its model answers only after that line, the whole turn is dropped, so a slow model never changes the next section while it plays. **Heat** controls how long a section lasts and how far the next one changes. At zero, the band holds the current section.

Set `jam_min_section_seconds` in `config.json` to give the band more or less time to compose. The default is 30 seconds. Values below 6 seconds count as 6 so players have time to start a turn. Heat still determines the number of bars, rounded up in groups of four until the section meets that minimum. Shorter sections can increase the number of model calls per minute.

Open **Stage** to follow the current section and see what the band is writing next. As a player works, its card shows the draft notes and a line at the end of the last note. The **Band** panel names the section the draft is for. The part enters the project when the player finishes its turn.

Ask the Producer to keep an instrument sound under a name or find one by description. It renders a short phrase from the saved patch to tag the sound (how low it sits, bright or dark, short or sustained, wide or mono), even with playback stopped. The library stores patches in `~/.kapellmeister/sounds/` and indexes the factory or user presets each plugin exposes to the host. Many synthesizers keep their presets to their own browser and expose few or none. Undo can restore the instrument assignment after a sound change. To preserve its exact patch, ask the Producer to save it, wait for the library confirmation, then request the new sound in a separate turn.

The first time a plugin runs here, the Producer's model reads its whole parameter list once and writes a profile: the parameters worth reaching for, grouped by musical purpose, each with a sentence on what it does. That is billed once per plugin. The profiles are editable files in `~/.kapellmeister/profiles/`. A model never writes over one, and a parameter you move by hand that its profile does not mention is added to it. Agents can also search the full parameter list of an instrument or an insert.

On the Producer card in **Band**, turn on **Speaks its replies** to hear the Producer. Open the card’s **Settings** to choose a voice. Speech is off by default. The Producer then says a short line when it has something to tell you, on a track called **Voice** that it adds to the project. Speech passes through that track's inserts, fader and sends like any other sound. To talk to the Producer, hold the microphone button beside the ask line or hold F9, say what you want and let go. The microphone is open only while you hold, for at most 60 seconds. The clip is transcribed and becomes your request, and with a voice chosen the Producer answers aloud as well.

Cloud requests include your prompt and project context, and a spoken request includes the recording. The top bar shows the session’s spend. Hover over the amount for the budget. The Producer’s settings in the band rail name the model used for the last turn. With the default models, allow a few cents for a Producer turn, about two cents for a two-player jam section and about three cents for a large synthesizer's profile. A spoken sentence costs about a third of a cent and a transcribed minute about half a cent. A jam costs money for as long as it runs. The spending limit stops new billed work. With `--mock` nothing is sent to a provider: a keyword stand-in answers, and the jam, plugin profiles, speech and transcription are off.

## MIDI sync and hardware devices

Open **Studio → Devices** for clock sync and named hardware parameters. When MIDI clock or Link supplies the tempo, the transport shows that source's audible BPM beside the editable project tempo.

Under **MIDI clock**, choose an input in **Follow clock from** or an output in **Send clock to**. Clock uses 24 pulses per quarter note. Kapellmeister also sends Start, Stop, Continue and Song Position Pointer. The rtpmidid v21.11 network path drops Song Position Pointer. These port selections live in the studio settings. Launch with `--link` to share tempo and bar phase with Ableton Link peers. Selecting a MIDI clock input gives it priority over Link.

To modulate a parameter, select a track in **Scenes** or **Timeline**, then right-click an automatable instrument or insert knob in **Devices** and choose **Modulation**. For a controller on the track’s output, choose **Modulate MIDI CC** at the right of the **Devices** header. Set the minimum and maximum in plugin units or controller values (0–127). Times are in song ticks, with 960 ticks per quarter note.

| Shape | What you hear |
| --- | --- |
| Sine, triangle, square, saw | One LFO cycle per period. |
| Random (sample and hold) | A new level each period. The same seed gives the same levels at the same song positions. |
| Step | Each step holds its level for one period. The sequence repeats. A level of 0 selects the minimum and 1 selects the maximum. |
| Note envelope | Each note the track plays restarts the attack. Decay leads to the sustain level. The last note-off releases from the current level to the minimum. Playing live with the transport stopped leaves the destination at that minimum after release. |

The same settings are available to HTTP and MCP clients through `set_modulator`. For example, post the following to `/api/cmd` to alternate between CC 74 values 32 and 96 every eighth note on track 0.

```json
{"cmd":"set_modulator","track":0,"target":{"kind":"cc","controller":74},"modulator":{"shape":"step","period_ticks":480,"steps":[0,1],"min":32,"max":96}}
```

In **Studio → Devices**, choose **+** and enter a device name and the path to its MIDI implementation chart as a text file. **Generate** sends the chart to the Producer model. Each excerpt is billed. The command `kapellmeister device-profile "Korg Minilogue" midi-chart.txt` does the same. You can also write a profile in `~/.kapellmeister/devices/<id>.json` and choose **Reload profiles**.

```json
{"reviewed":false,"device":{"name":"Synth","parameters":{"Cutoff":{"group":"Filter","min":0,"max":127,"message":{"type":"cc","controller":74}}},"programs":{"7":"Warm Pad"}}}
```

Check the draft against the manual. Choose an output and channel to send CC and NRPN changes as you turn the knobs. Click a knob to send its current value. Select a named program to send its zero-based program number. Choose **Monitor port** and **Monitor profile** to see names and values in **Studio → MIDI monitor**. In the example, controller 74 reads as Cutoff and program 7 reads as Warm Pad. The studio remembers monitor assignments across songs.

**Profile reviewed** marks your review of the chart. Each SysEx message has its own **Reviewed** checkbox. Compare the displayed bytes with the manual before enabling a message, then set its value and use its send button. Studio stores these decisions in `<id>.review` beside the profile. They apply only to the exact file you reviewed. For older profiles without a Studio review file, `"reviewed":true` in the profile grants permission for every SysEx message. Once you review a profile in Studio, editing the chart requires fresh approval. The sender checks the file and permissions again before sending.

API clients can assign the example profile with `PUT /api/midi/studio` and `{"profiles":{"Synth:Input":"synth"}}` when the file is named `synth.json`. Use the exact port name from `GET /api/midi/routes`. Supplying `profiles` replaces the assignment map. A decoded monitor row keeps its raw `msg` and includes `"decoded":{"parameter":"Cutoff","value":96}` or `"decoded":{"program":"Warm Pad","value":7}` when the profile matches.

The Producer and players can look up hardware controls by name with `list_device_parameters`. Their `device_param_set` tool uses the output and channel configured on a writable track and sends the named value when the turn takes effect.

To connect two instances over RTP-MIDI, see [Network MIDI on Ubuntu](docs/network-midi.md).

## Audio playback

Open **Browser → Files** to browse WAV, AIFF and FLAC recordings. Click a folder to open it, **Up** to go to its parent, or the current folder name to type another path. The round button previews a file through the master output. Drag a file to the space under the last Timeline track to create an audio track, onto an existing audio lane to place it at the pointed bar, or into an empty audio slot in Scenes. The project keeps its own copy. One Undo removes the entire drop.

Timeline imports play once and Scene imports loop. **Locate** on a missing clip opens the file list to choose a recording. Matching content restores every use of that source. Choosing different content asks before changing just the selected clip. Undo reverses that replacement.

The command `{"cmd":"add_audio_track","name":"Vocals"}` creates an empty audio track. The musician chooses local files in the window. File paths are never sent through editing commands.

With Warp off, audio plays at its recorded pitch and speed even as the beat grid changes. A loop repeats the trimmed range. A one-shot leaves silence after its last frame. Splitting a placement or starting partway through it preserves the playback position.

An import with a clear pulse follows the song tempo automatically. **Warp** in Detail switches this on or off. Check **Original BPM** when the beat sounds too fast or too slow. Type the source tempo or use **½** or **×2** to correct it. Grey ticks mark attacks. Double-click one to pin it, drag the pin to a beat or right-click it to remove it. Adjacent pins stay fixed as you move one.

**Beats** preserves drum attacks. **Tones** suits vocals and bass, and **Texture** uses a longer window for sustained layers. Transpose adjusts semitones and Detune adjusts cents. **Re-pitch** plays like tape, so its pitch follows the tempo and marker spacing. It ignores the tuning controls.

Starting several warped tracks at once can cause clicks with very small audio buffers. For busy sessions, start at 256 frames in Studio and increase the buffer if needed. Very short triggers under 10 ms play as a single tuned grain.

Use `set_audio_warp` to replace the clip’s tempo, tuning and pins together. For example, `{"clip":1,"warp":{"enabled":true,"mode":"beats","bpm":96,"markers":[{"frame":33000,"tick":960}]}}` places source frame 33000 on the second beat. Frames and ticks count from the start of the full file, before trimming or reversing. The two endpoints are implicit. Each pin must advance both positions. Send the same settings with `enabled` set to false to retain them at native speed.

Playback, bounces and stems use the same clip gain, fades, reverse setting and track effects. A bounce at a different sample rate uses the original recording for conversion. A missing recording leaves its clip silent.

Select an audio placement to see its waveform. Drag the round handle for gain, a square for fade length, or a hollow dot to bend a fade. Dashed lines mark repeats. Detail shows both channels of a stereo file. Drag either end of the brace or enter **Start** and **End** in original source frames. **Reverse** changes playback direction and **Loop** repeats the selected range. Other placements of the same clip follow the edit. Undo restores one gesture at a time.

Use `POST /api/cmd/edit_audio_clip` or the `edit_audio_clip` tool to change playback in one undo step. For example, `{"clip":1,"start":48000,"end":96000,"gain":0.5,"fade_in":{"ticks":120,"curve":0}}` plays from 1 s to 2 s in a 48 kHz recording at half gain with a linear fade in. Source frames start at zero and the end frame is excluded. Fades use clip ticks and a curve from −1 to 1. You can also set `fade_out`, `reverse` and `looped`. Omitted fields keep their values.

### Monitor an input

Choose **Create → Audio track**, then **Choose input** on its Timeline header or mixer strip. Find the interface by name, choose the first channel and select **Mono** or **Stereo**. Stereo uses that channel and the next one. The input must support the current project sample rate.

**Auto** opens the input while the track is armed. **In** keeps it open while disarmed. **Off** silences monitoring even when armed. The input meter and measured delay show what reaches the track before its effects. Monitored sound passes through the track's effects, mute, solo, sends and fader. **Disconnect** clears the choice and disarms that track. Input choices last for the current session.

### Record audio

Choose an input and arm the audio track. You can arm MIDI tracks at the same time. Set the metronome and count-in in the transport, then press **Shift+F9** in Scenes or on the Timeline. Start from stopped to hear the count-in. The waveform grows as you play. **Stop** finishes all armed tracks together. One **Undo** removes the whole pass.

- In **Scenes**, start with an empty slot. To record a new clip in a playing audio slot, choose **Replace** in the recording settings. The previous clip remains in the project. **Overdub** adds MIDI only.
- On the **Timeline**, drag a brace and switch on **Punch in** and **Punch out** to record inside it. Leave **Loop** on for separate takes. Select the recorded clip, click the headphones to hear an original take, then drag across its waveform to use that range. Clip gain, fades, reverse and warping apply to the assembled audio. **Flatten comp** keeps the result and removes the take lanes.

Audio comes directly from the selected channels, before the track's effects and fader. **Off** silences monitoring while recording continues. Kapellmeister aligns the input's capture timestamp with the audible playhead, including device and plugin delay. Input quantization applies only to MIDI. The project keeps the recorded audio as stereo 32-bit float WAV files under `media/`.

### Freeze and bounce in place

Open the track menu in Scenes or right-click its name in the mixer. Choose **Freeze track** to play rendered audio while the instrument and effects are unloaded. The snowflake on the track header or mixer strip restores the original clips, devices and sound. While frozen, the track still responds to volume, pan, mute, solo, sends and mix automation. Unfreeze before changing the clips, their Timeline placements or the devices.

**Bounce in place** replaces the material with audio and removes the devices and external MIDI output. It reuses an existing freeze when available. One **Undo** restores the track.

The render captures each launcher clip at the project tempo and prints the Timeline separately, including gaps, offsets and up to two seconds of release. The resulting audio plays at its recorded speed. Unfreeze before changing the tempo if you want to render at the new speed. For a clip shared by several Scenes, use separate copies if the Scenes trigger different sidechain sources. Disarm the track and finish recording or auditioning first. MIDI tracks need an active software instrument.

The Producer and MCP offer `freeze_track`, `unfreeze_track` and `bounce_in_place` with a `track` number. Ask the Producer to freeze or bounce in a separate turn. HTTP and MCP can include the current project `epoch` with a freeze or bounce request.

## Known limits

Kapellmeister is at 0.9. What it does not do:

- It runs on Linux only.
- There is no CV output, MPE or MIDI 2.0.
- An LV2 plugin whose own interface is not an X11 one (Gtk, Qt, external) gets the generic knob panel only.
- Some LV2 plugins, including Surge XT, omit their parameter values. Undo in their native window may lack the first value.
- Network MIDI works through the system service `rtpmidid` only; the app has no RTP-MIDI of its own (see [Network MIDI on Ubuntu](docs/network-midi.md)).
- Tempo changes are one list of song positions for the whole project, not a tempo per song slot, and they rest while MIDI clock or Link peers lead the tempo.
- A crash or forced kill (SIGKILL) can lose the most recent edits still waiting to be written. On Ctrl+C (SIGINT) or SIGTERM, Kapellmeister gives the journal up to three seconds to finish saving before it exits.
- Only one Kapellmeister can start with a given data folder at a time. Close it before starting another instance there.
- Changes to a plugin sound larger than 1 MiB are grouped at the next checkpoint, history move, project switch or close. Removing or replacing that plugin also records its last changed sound so Undo can restore it.
- A change inside a plugin that the plugin does not report to the host is written with the project's next checkpoint, switch to another project or exit, not on its own.
- Plugin chains run on more than one core only with a udev rule that you install once (see Build and run).
- Over network MIDI, `rtpmidid` drops Song Position Pointer.
- Agents remember nothing from one project to the next.
- Projects, sessions and API routes of version 0.8 and earlier are not read.
- Claude (Anthropic) models: their adapter is written from the API documentation and has not been used against the live service.

## Build and run

Linux only. Install the Rust toolchain (the version is pinned in `rust-toolchain.toml`) and the system packages in [docs/dev-setup.md](docs/dev-setup.md), then:

```bash
./start.sh          # release build of the app and its plugin helper, then launch
./start.sh --dev    # debug build, verbose log
cargo build -p kapellmeister -p km-host && cargo run -- --help
```

The app runs plugins in its helper `km-host`, which it expects beside its own binary (`start.sh` builds both, with LV2 when liblilv is installed). The first start scans `~/.clap`, `~/.vst3`, `~/.lv2`, `/usr/lib` and `/usr/local/lib` (and `CLAP_PATH`, `VST3_PATH`, `LV2_PATH`); later starts scan only what changed. Sound goes to the system's default output, at 256 frames per callback through a sound server (ALSA's `pulse` or `pipewire`, or `default` when it goes there) and at 128 when a sound card is opened directly. `--audio-device`, `--frames` and `--no-audio` change that, as do `audio_device`, `frames` and `audio_cpu` in `~/.kapellmeister/settings.json`. `POST /api/audio/device` moves the sound to another output while the app runs and keeps the choice in the settings; a device that cannot play at the rate the plugins run at, or a sound card already open (to play it in another size), is kept for the next start.

In **Studio → Audio**, choose the output, a supported sample rate and the buffer size, then click **Apply settings**. The milliseconds beside the slider represent one buffer. The output and buffer can change during playback. Rate and parallel processing changes take effect at the next start. The settings file keeps the rate in `sample_rate` and the selected processing cores in `chain_cores`. **Auto** uses the device's default rate or all eligible cores. If the device no longer offers the saved rate, the engine uses its default.

The **Plugins** card lists scan folders, counts and blocked files. Click **+** and enter a folder's full path to include additional CLAP, VST3 or LV2 plugins. Click the rescan icon to update the Browser after adding or removing folders. A failed scan stays blocked until the plugin changes.

By default, every plugin chain runs on the audio core, one after another, so a project is limited to what one core computes per block. With `--parallel-chains` (or `"parallel_chains": true` in the settings) the tracks' chains run side by side, then the buses', spread over the machine's fast cores: the first on the audio core if selected, each next on the selected core with the fewest, so strips share cores when there are more of them. Hyperthreads count as cores. That only pays while the cores are kept out of deep sleep, which the app does as long as it runs, at the cost of more power. Where `/dev/cpu_dma_latency` belongs to root alone, the app says so beside the audio load and stays on one core; one root command lets it:

```sh
echo 'KERNEL=="cpu_dma_latency", MODE="0666"' | sudo tee /etc/udev/rules.d/70-kapellmeister.rules >/dev/null && sudo udevadm control --reload && sudo udevadm trigger --name-match=cpu_dma_latency
```

It lets every local user keep the cores awake. `GET /api/engine` shows which cores the chains run on.

## API keys

Copy `.env.example` to `.env` in the directory you start the app from and fill in what you have; environment variables of the same name take precedence. `.env` is git-ignored, and keys are read when needed and never written to project files.

```
OPENAI_API_KEY=sk-...        # agents on OpenAI models, and speech
ANTHROPIC_API_KEY=sk-ant-... # agents on Claude models
```

Choose the Producer and player models in the `roles` section of `config.json`. Each model has a provider, its price per million tokens and optional request fields in `extra`. Speech has its own entries: `tts_model`, `tts_voices` and `tts_price` (dollars per million tokens of a spoken response), and `stt_model` with `stt_price_per_minute` for transcription. As configured, speech and transcription use the OpenAI key. Set `budget_usd` to cap session spending. Zero allows unlimited spending. The top bar displays the running total. Use `--mock` for local composition with the keyword-driven backend.

## HTTP API

On by default at `http://127.0.0.1:8765` (`--port`, `--no-api`). Requests from a browser page on another origin, or under a foreign `Host` name, are refused. `--api-host <addr>` binds another address and then requires `Authorization: Bearer $KAPELLMEISTER_API_TOKEN`.

Connect an MCP client using Streamable HTTP at `http://127.0.0.1:8765/mcp`. Editing tools take named arguments. Arming and recording are musician controls. Neither MCP clients nor band members can arm a track, start or stop a take, or switch projects while a track is armed. During this time, use the window for Undo, Redo and Go To. You can still arm a track through HTTP or OSC with `record`. `get_project` reads the arrangement and performance. `list_projects`, `open_project`, `new_project`, `checkpoint_project`, `duplicate_project` and `rename_project` work by name; a refusal comes back with its reason. `get_log` accepts a revision in `since`. Use `apply_transaction` with `label`, `cmds` and optional `at` to group changes in one undo step; give it the `epoch` from `get_project` to have it refused once another project is open. Its default is the next bar during playback. A refused operation returns the conductor's reason as a tool error.

Use `set_send_tap` with `{"track":0,"bus":2,"tap":"pre"}` to change an existing send. Choose `"post"` for the default. Changing the level with `set_send` preserves this choice.

Use `set_timeline_automation` to replace one lane. For example, `{"track":0,"target":{"kind":"volume"},"points":[{"tick":0,"value":0},{"tick":3840,"value":1}]}` fades in over four quarter notes. The lane holds its first and last values beyond the points. Each point can set `curve` from −1 (slow start) through 0 (straight) to 1 (fast start).

The musician can send `{"cmd":"arm_automation","armed":true,"punch_in":true,"punch_out":true}` to use the Timeline brace. During playback, send `{"cmd":"touch_automation","track":0,"target":{"kind":"volume"},"value":0.8}` to move the fader and omit `value` to release it. Set `armed` to false to finish writing while playback continues. Agents and MCP clients can edit other lanes with `set_timeline_automation`. They cannot record gestures or interrupt a pass. While automation is armed, only the musician can switch projects or move through history.

Volume and `{"kind":"send","bus":2}` use linear levels from 0 to 2. Pan ranges from −1 to 1. For a plugin use `{"kind":"parameter","id":7}` with values in plugin units. Add `"insert":4` inside the target for insert 4. Set `enabled` or `mode` (`read`, `write`, `latch` or `touch`) without points to keep the current line. An empty points array removes it.

Send `{"cmd":"set_sidechain","insert":4,"sidechain":{"source":{"kind":"track","track":2},"enabled":true}}` to route track or group 2 into insert 4. For a return use `{"kind":"bus","bus":3}` as the source. Set `enabled` to false to bypass the key or `sidechain` to null to remove it.

For a musician's MIDI controller, send these commands to `POST /api/cmd/<name>` or over OSC. Recording choices last for the current project session.

| Command | Example arguments | Result |
|---|---|---|
| `arm_track` | `{"track":0,"armed":true}` | Monitor one track without disarming the others. Play alone does not capture these inputs. |
| `set_audio_input` | `{"track":0,"input":{"device":"alsa:pulse","channel":1,"stereo":true,"monitor":"auto"}}` | Set a device ID and channel for an audio track. Monitor modes are `in`, `auto` and `off`. Use `null` for the input to disconnect. |
| `set_record_input` | `{"track":0,"input":{"kind":"port","name":"Keys:Input"}}` | Use a named input. Choose `{"kind":"free"}` for unclaimed inputs or `{"kind":"routed"}` for the track's existing routes. |
| `set_record_settings` | `{"settings":{"grid":240,"replace":false}}` | Snap new notes to sixteenths and overdub a playing clip. Use `null` for the original timing or `true` for replacement. |
| `record_scene` | `{"scene":3}` | Record armed MIDI and audio tracks in scene 3. Use empty or playing cells. A playing audio cell requires replacement. Send `{"scene":null}` to finish without stopping playback. |
| `record_timeline` | `{"start":{"cursor":960,"punch_in":true,"punch_out":true}}` | Record armed MIDI and audio tracks from tick 960 when stopped or from the moving playhead. Both punch switches use the loop range. Send `{"start":null}` to finish and keep playing. |
| `set_loop_enabled` | `{"enabled":false}` | Keep the project’s loop range for a single punch without repeating. Set `enabled` to `true` to loop again. |
| `record_takes` | `{"track":0,"name":"Voice","len":3840,"takes":[{"notes":[{"start":0,"len":480,"pitch":60}],"midi":[]}]}` | Make one clip from passes in recording order. Notes and MIDI ticks are relative to the start of the clip. |
| `audition_take` | `{"clip":1,"take":2}` | Hear just that pass on the live transport. Omit `take` to return to the mix or to stop if playback was stopped. |

On the Timeline, each completed loop becomes a take. Recording before the loop with punch-in off keeps the pickup in a separate clip. Recording splits overlapping placements at the punch edges and leaves their source clips intact. A MIDI track with no input keeps its placements. An armed audio track records silence too.

Stop or launch another scene to finish a pass. One Undo removes the pass across all recorded tracks. Finish recording before moving through history. Studio’s single-track `record` control still records on Play.

The newest take plays wherever no range has been picked. In a clip with takes, `pick_take` with `{"clip":1,"take":2,"from":960,"to":1920}` uses take 2 from tick 960 up to, but excluding, tick 1920. Use the pass numbers in `comp.takes` from `get_project`. Deleting a pass with `delete_take` leaves those numbers intact and fills its ranges from the newest remaining pass. For audio takes, the ranges select original samples using the tempo map at recording time. Before editing notes, expression or length directly, use `flatten_comp` with the clip ID. It keeps what plays and removes the take lanes. Undo restores them.

Use `get_history` to read the tree of edits. Use `undo`, `redo` or `goto_step` to move through it. Supply the project's `epoch` to guard against a project switch.

If a plugin editor fails to restore after a history move, the successful reply includes a `warning` alongside the label. The project has already moved. Repeating Undo or Redo without a move ID would move another step.

History moves wait up to 60 seconds for completion. If a move is still running, the reply includes `"status": "pending"` and a `move_id` (HTTP 503). Read the outcome with `get_history` or `GET /api/history?move_id=N`. To retry Undo or Redo, pass the same `move_id` to the same operation. Even without the ID, the first matching call after a timeout still answers for the outstanding move. Once that call returns a final result, omit the ID to move again.

```
GET  /api/status            name and version
GET  /api/project           the project and what is playing, and its epoch (which opened project it is)
GET  /api/projects          the projects, and the open one: its name, whether it keeps history (and why not), its checkpoints
POST /api/projects/open     {"name": "Song"}
POST /api/projects/new      {}: an empty project under a new name, which the answer gives
POST /api/projects/checkpoint   {"name": "Verse ready"}: names the project as it stands; refused with the reason without history
POST /api/projects/duplicate    {"name": "Song 2"}: a copy with its history, then open
POST /api/projects/rename   {"name": "Song"}
POST /api/tracks/freeze     {"track": 0}
POST /api/cmd/unfreeze_track {"track": 0}
POST /api/tracks/bounce-in-place {"track": 0}
POST /api/cmd               one command, or {"label", "at", "epoch", "cmds": [...]}; with the epoch of GET /api/project it is refused once another project is open
POST /api/cmd/{name}        named arguments as JSON, optional ?at=next_bar&label=...
GET  /api/log?since=<rev>   what changed after a revision
GET  /api/history           the project epoch, current step, checkpoints and history tree
POST /api/history/goto      {"step": 42} or {"checkpoint": "Verse ready"}, optional epoch
POST /api/undo, /api/redo   one edit, optional epoch or move_id for a retry
GET  /api/midi/ports        MIDI ports a track can send to
POST /api/midi/devices/{id}/parameter   {port,name,channel,value}; channels are 0..15
GET  /api/midi/routes       every route: running, off or waiting for a port; the ports
GET  /api/midi/studio       studio settings; PUT with routes, clock or profiles updates those fields
GET  /api/midi/monitor?since=0   messages in and out; POST with {"since", "limit", "filter"}
GET  /api/midi/stats        per port: counts, an incoming clock's tempo and jitter, hanging notes
POST /api/midi/capture      {"on": true} starts a capture file, {"on": false} stops it
POST /api/midi/inject       {"to" or "from": endpoint, "messages": [...]}: send, or feed a source's routes
POST /api/midi/panic        end every note; all sound off on every port in use
POST /api/midi/learn        {"track", "target": {"insert", "id"}}: bind the next controller; {} stops
POST /api/midi/import       append a Standard MIDI File from the binary request body
GET  /api/midi/export       download the timeline as audio/midi
GET  /api/plugins           the plugins on this machine, by key. MIDI effects have midi_effect set to true
POST /api/plugins/rescan    look for new or changed plugins
GET  /api/engine            the audio device and every plugin: instruments and inserts
POST /api/engine/editor     {"track": 0, "open": true} opens the plugin's window
POST /api/engine/reload     {"track": 0} restarts a crashed instrument
GET  /api/engine/params?track=0   the instrument's parameters
                            (each of these takes {"insert": 5} for an insert)
GET  /api/audio/devices     output devices, for --audio-device
POST /api/audio/device      {"device": "alsa:pulse", "frames": 256}: play there now (or from the next start)
POST /api/bounce            {"to": 15360, "stems": [{"track": 0}, {"bus": 1}]}: bounce in the background
GET  /api/bounce            how far the bounce is; when done, its files
GET  /api/meters            every strip's level and the master's, and the engine's load and late blocks
POST /api/meters/reset      forget the held peaks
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

Use `add_midi_effect` with `track` and an installed MIDI effect’s `plugin` key. The optional zero-based `at` is an insert position. Omit it to append to the MIDI effects. Moving an insert keeps it on its side of the instrument. A chain connects the first MIDI input and output of each effect and forwards up to 1,024 events per block. The effect can replace or filter notes, so only its output reaches the next device.

`set_mix` accepts a track and any of `gain` (0–2, with 1 at unity), `pan` (−1 to 1), `mute` and `solo`. For `set_param`, send the track, its current plugin key, the parameter ID and a value in the plugin's own units. The parameter list for a running instrument gives its IDs, ranges and steps.

Use `set_midi_lane` over HTTP or MCP to replace one lane. An empty list clears it. For example, this opens a filter across the first beat of clip 1.

```json
{"cmd":"set_midi_lane","clip":1,"lane":{"kind":"cc","controller":74},"points":[{"tick":0,"value":32,"shape":"linear"},{"tick":960,"value":110}]}
```

Other lane kinds are `pitch_bend` (−8192 to 8191), `channel_pressure`, `poly_pressure` (include `key`) and `program`. Other MIDI values, key numbers and controllers range from 0 to 127. The default shape is `step`. When editing a shortened clip, include its hidden points with `allow_tail: true` to keep them for later.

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

In the terminal log, note colours follow Ch. A. B. Huth's *Farbige Noten* (Hamburg 1888–1889), which maps each semitone to a hue. See [docs/colorful-notes.md](docs/colorful-notes.md).

## License

MIT - see [LICENSE](LICENSE). Original project: [Tok/impulse-instruct](https://github.com/Tok/impulse-instruct), © Lukas Steiger. Use of the model providers' APIs is subject to their terms.

The default build includes Ableton Link (GPL-2.0-or-later). Binaries built with Link fall under the GPL. Kapellmeister source is MIT-licensed. To build without Link, run `cargo build -p kapellmeister --no-default-features`.

The new window bundles DM Sans (© 2014 The DM Sans Project Authors) and DM Mono (© 2020 The DM Mono Project Authors) from Google Fonts under the SIL Open Font License 1.1. [Font sources](https://github.com/google/fonts/tree/d09e8d5f6625799e52fd953a339dac3b3f18683b/ofl) · [DM Sans license](assets/fonts/dmsans/OFL.txt) · [DM Mono license](assets/fonts/dmmono/OFL.txt)

Material Symbols Rounded (© 2026 Google LLC) is distributed under the Apache License 2.0. The `egui_material_icons` integration (© 2022 Lucas Meurer) is MIT-licensed. [Material Symbols license](assets/fonts/material-symbols-rounded/LICENSE-APACHE) · [Integration license](assets/fonts/material-symbols-rounded/LICENSE-MIT-egui_material_icons)

## Further reading

| | |
|---|---|
| [docs/dev-setup.md](docs/dev-setup.md) | System packages, building, the layout of the code |
| [docs/coding-guide.md](docs/coding-guide.md) | Pure functions, real-time rules, tests |
| [docs/p0-probe-results.md](docs/p0-probe-results.md) | Measurements of the plugin engine, MIDI and audio paths on Linux |
| [docs/ui-design.md](docs/ui-design.md) | Soft machine layout, palette and controls |
| [CONTRIBUTING.md](CONTRIBUTING.md) | How to contribute |

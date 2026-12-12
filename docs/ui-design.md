# Soft machine

Kapellmeister’s window uses the approved Soft machine design. Warm charcoal panels sit above a darker ground. Raised controls catch light at their top edge. Input fields, empty clip slots and fader rails are recessed. A track keeps its colour across the window. Violet outlines and countdowns identify work the agents have prepared.

The reference window is 1920 × 1080. All dimensions below are logical points before display scaling. The shared widget kit and view painters take their appearance from [the Rust tokens](../src/ui/next/tokens.rs).

## Layout

| Region | Reference dimensions and behaviour |
| --- | --- |
| Frame | 10 points of outer padding and 10 between panels. Standard spacing increments are 4, 8, 12, 16, 24, 32 and 40. |
| Header | 100 high. The first 58 contain the project, transport, 540-wide ask field and engine readout. The second row contains undo, redo, history and session spending. |
| Browser | Left, initially 260 wide. Search above instruments, effects, sounds, styles, projects and files. A selected sound has a preview and a destination track. |
| Band | Right, initially 340 wide. Show the Producer and players, their live status, the current section, the next section and outstanding parts. |
| Center | The 44-high view bar switches between Scenes, Timeline, Stage and Studio. Put the current view’s actions on the same bar when they fit. |
| Detail | Below the center, initially 280 high. A clip opens its editors. A track opens its instrument, effects and attached modulators. |

Browser, Band and Detail can be resized or folded away. Browser and Band span 144–560 points and Detail spans 100–840, subject to room for the center. Honor saved sizes, last view and zoom in `window.json`. On narrower windows give scrolling to the content and keep the selected controls reachable. Stage uses the full workspace below the header and retains the view switcher.

## Type and controls

Use **DM Sans** for words and **DM Mono** for numbers, including gain, tempo, time, costs and bar counts. Use regular weight for body copy, medium for values, semibold for labels and bold for the large section title. Use rounded Material Symbols through `egui_material_icons` for repeated actions. The fonts and icon licence notices are in the [README](../README.md).

| Role | Points |
| --- | --- |
| Caption and small numeric readout | 12 |
| Body, buttons and normal numeric readout | 14 |
| Heading and large numeric readout | 24 |
| Stage section and Stage clock | 80 and 104 respectively |
| Standard button and browser row | 34 high |
| Common glyph and visual stroke | 18 and 2 |
| Knob and value sweep | 44 diameter, 270° clockwise |
| Switch | 36 × 20 with a 16-point thumb inside a full-size hit area |
| Gain fader, stereo meter and pan | A 24-high cap on a 6-wide rail, held-peak marks on two channels, a 14-point thumb on a 6-high pan rail |

Use 8-, 12- and 20-point corners for small controls, cards and panels. Buttons, switch tracks, dropdowns and segmented selectors have pill ends. A one-point hairline separates adjacent content. Draw the panel shadow 6 points down with an 18-point blur and 32% black. Its top edge catches 4% white. A control shadow sits 2 down with a 4-point blur and 35% black, with a 7% white top edge. Inset wells use a dark upper edge. Give the knob, fader cap and pan thumb a light upper face and dark lower face. A focus outline stays visible against both the idle and selected surface.

## Colour

| Role | sRGB | Use |
| --- | --- | --- |
| Ground | `#161412` | Window ground, deep wells, ink on solid track-colour labels |
| Panel | `#211E1B` | Header, side panels, main view and detail |
| Raised | `#2A2723` | Cards, cells, previews |
| Control | `#35312C` | Button faces and selected segments |
| Text / secondary text | `#F3EEE7` / `#B5AC9F` | Names and values / annotations |
| Line / strong line | `#3A3530` / `#4A443D` | Dividers / field boundaries |
| Agent / agent text | `#AD66EF` / `#D7A8FF` | Agent outlines, activity dots and prepared changes / readable text on dark surfaces |
| Safe / hot / clip | `#7BC77E` / `#E6C15A` / `#E2675A` | Green, yellow and red meter bands, with a separate peak mark |
| Heat | `#F08A4B` | Stage warmth rising from the bottom. At zero heat the stage is neutral. |

Use each track’s stored palette index on its header, channel strip, clips and notes. The reference project assigns Kick to Terracotta, Hats to Ochre, Bass to Petrol, Chords to Jade, Lead to Mist, and Voice to Rosewood. These are example assignments. Renaming a track keeps its colour.

| Index | Track colour | sRGB | Index | Track colour | sRGB |
| --- | --- | --- | --- | --- | --- |
| 0 | Terracotta | `#D9785B` | 6 | Jade | `#48A98C` |
| 1 | Apricot | `#E5A06E` | 7 | Petrol | `#3E9DB4` |
| 2 | Ochre | `#D6B25C` | 8 | Mist | `#8DBBD0` |
| 3 | Olive | `#B3AE55` | 9 | Clay | `#B98A74` |
| 4 | Sage | `#98B27E` | 10 | Rosewood | `#D98C8A` |
| 5 | Moss | `#7DA860` | 11 | Oat | `#CDB89C` |

Keep the reserved agent swatch at a Euclidean distance of at least 0.20 in OKLab from each of the 12 track swatches. Use the same minimum separation for the reference Kick and Lead. Keep text contrast at least 4.5:1 on its surface, including the dark track name on its colour strip.

## Views

**Scenes.** The 164-wide scene column has a launch button, scene name and length. Tracks occupy equal columns with a swatch and name. The 32-high header sits above 56-high clip cells with 4-point gutters. Put the launch-quantization picker, Add Scene and Add Track above the grid. Under each column place the player’s status badge, gain fader, stereo meter, dB value, pan, mute, solo, arm and track name. The master under the scene labels shows gain, the stereo output as heard and limiter reduction.

Distinguish these states with both shape and text. Empty slots are recessed. Stopped clips show their names, play icons and note miniatures. Playing clips add filled play icons, progress bars and current bar counts. Outline queued clips in the track colour and name the landing bar. Locked clips show a lock. Give the playing scene a progress bar and the next scene a dashed outline. An agent preview has a violet outline, activity dot and countdown. A ready part has a check and landing bar. An owed part has a dashed slot naming the player.

**Timeline and clip detail.** Reserve 208 points for track labels. The overview shows the visible range, with sections, bar ruler and tempo changes aligned to the lanes. Clips retain their track colour, name and miniature while they move. Continuous zoom keeps the pointer’s tick anchored. The piano roll, steps and automation share the selected clip. Show selection outlines, the edit grid, velocity or value lane and an inspector for multi-selection. A prepared change carries its author and landing bar. Draw its preview from the conductor’s upcoming project.

In the piano roll, choosing a project key highlights the scale rows and gives root rows the track colour. Fold to scale shows just those pitches. New notes snap to the scale. The chord tool places the selected chord on the drawn root in one undo step.

**Device detail and Studio.** Lay out the selected track’s instrument and insert cards in signal order. Show each parameter’s name and value. The knob arc follows the track colour, a dotted secondary arc shows modulation and an agent ring identifies a prepared change. Studio brings together MIDI monitoring, routing and devices.

**Stage.** Use large current and next section names, a central numeric clock and one card per agent. A card names the part, its status and when it lands. The heat control changes the warmth behind the cards. Keep song position, countdowns and performance figures legible across the room.

## Interaction and motion

Give each actionable control a stable ID and an accessible name, including glyph-only buttons, splitters and painted items. Expose a control’s selected state, value and bounds where relevant. Pair a colour cue with a name, glyph, outline, progress mark or value.

The ask line accepts commands and requests. Ctrl+K focuses it and Shift+Enter asks the Producer. Hold F9 on its own to record speech. Shift+F9 is reserved for Record. Space toggles transport outside text entry. The history strip shows author, change and position in history, including branches. Bar-line changes appear in the window from the conductor’s published state and land once at the indicated bar.

A writing agent’s activity dot eases down to 35% opacity and back over 1.6 seconds. Short UI transitions use 120 ms. Keep dots steady and finish transitions immediately with reduced motion. Musical time, meter readings and countdowns continue to report the live state.

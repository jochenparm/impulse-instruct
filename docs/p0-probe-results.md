# P0 probe results

Machine: Ubuntu 22.04, i7-13850HX (CPUs 0-15 are performance cores),
PipeWire 0.3.48, Wayland + XWayland. Real plugin: Surge XT 1.3.4 in all three
formats. Hand-over numbers use the in-repository test plugin at 48 kHz, with
helpers at real-time priority unless stated. "Overhead" is the time one cycle
takes beyond the plugins' own processing.

## Gate: proposed decisions

| Question | Proposal | Why |
|---|---|---|
| Plugin formats | Host all three: CLAP, VST3 and LV2 (X11 editors) | Surge XT loads, plays, keeps its state and opens its editor in each |
| Buffer size | 128 frames by default (2.7 ms at 48 kHz); 64 and 256 as settings | At 64 frames a 4-plugin chain's worst cycle over 10 minutes took 25.1 % of the period |
| Chain scheduling | Chains run one after another on the audio thread's own core; parallel chains on other cores only when cores are kept awake (opt-in) | Waking a sleeping core costs about 80 µs and up to 1 ms; keeping cores awake needs root and draws more power |
| Audio output | The system's default device by default; the sound card opened exclusively as a setting for live playing | 15-26 ms through the Pulse bridge against 2.7 ms direct, but direct mutes desktop sound |
| MIDI output | The kernel queue on the high-resolution timer at 4000 ticks per second, not our own sender thread | Events at most 210 µs late and within 12 µs of each other, scheduled ahead and independent of our threads |

## 1. Plugins load, play and keep their state

| | CLAP | VST3 | LV2 |
|---|---|---|---|
| Loads as an instrument, lists parameters | yes | yes (2855 parameters) | yes (775 properties) |
| A4 sounds at 440 Hz; note-off ends it | yes | yes | yes |
| State saved in one helper restores in another | yes | yes | yes |
| Effect build passes audio through | yes | yes | yes |

## 2. Plugin windows

Three windows at once for five minutes with audio running, after 20 open and
close rounds. The probe moves one parameter from the host every 10 s and
counts the distinct pictures each window shows.

| | CLAP | VST3 | LV2 |
|---|---|---|---|
| Opened at | 1141×711 | 1141×711 | 1141×711 |
| Distinct pictures per window | 3, 5, 9 | 3, 5, 6 | 3, 4, 6 |
| Late audio cycles | 3 of 162,966 | 0 of 162,843 | 0 of 163,146 |
| Knob drag reported as begin, values, end | manual check | manual check | manual check |

The probe's synthetic mouse drag over a grid of points found no knob in any
format, so the gesture needs a check by hand (an earlier synthetic drag on a
VST3 slider did report begin, ten values, end). Once it clicked a link in Surge's window, which opened
the plugin's manual in a browser; run the editor probe with a stand-in
`xdg-open` first in `PATH`. Surge creates `~/Documents/Surge XT/` on its first
load.

## 3 and 4. Hand-over overhead per cycle (µs)

| Layout | frames | p50 | p99 | p99.9 | max | misses |
|---|---|---|---|---|---|---|
| 1 plugin on the driver's core | 64 | 14 | 36 | 48 | 58 | 0 |
| 4-plugin chain on the driver's core | 64 | 32 | 45 | 50 | 68 | 0 |
| **4-plugin chain on the driver's core, 10 minutes** | 64 | 35 | 68 | 83 | 335 | 0 |
| 1 plugin on another core | 64 | 87 | 144 | 263 | 1007 | 0 |
| 1 plugin on another core | 128 | 93 | 155 | 231 | 353 | 0 |
| 4-plugin chain on another core | 64 | 123 | 169 | 278 | 719 | 0 |
| 16 chains over 7 cores | 64 | 160 | 202 | 303 | 613 | 0 |
| 1 plugin, other core, no real-time priority | 64 | 95 | 141 | 278 | 1136 | 5 |
| 1 plugin, other core, cores kept awake | 64 | 6 | 11 | 18 | 159 | 0 |
| 6 chains, cores kept awake | 64 | 8 | 21 | 204 | 283 | 0 |
| 16 chains over 7 cores, cores kept awake | 64 | 18 | 132 | 222 | 659 | 0 |

The ten-minute run (450,000 cycles) meets the 99.9th-percentile target
(≤ 100 µs at 64 frames) and sits at the worst-case target (≤ 25 % of the
period: 335 µs of 1333 µs). The other runs are 8-10 s each. "Cores kept
awake" holds `/dev/cpu_dma_latency` at 0, which is root-only by default.

The target for 16 parallel chains (≤ 150 µs at p99) is met only with cores
kept awake. On the driver's own core, or with cores kept awake, a hand-over
costs a few microseconds; waking a helper on a sleeping core costs about
80 µs and sometimes up to 1 ms.

## 5. Real-time priority

40 of 40 helpers got real-time priority with the raised RTKit limits (RTKit's
default allows 15 processes per user; the count before the change was not
measured). A helper raises its real-time CPU-time soft limit to RTKit's hard
limit, so one slow block (a synth building its tables) no longer gets it
killed by the kernel.

## 6. Faults

A killed helper is noticed at the next cycle (2.3 ms at 128 frames). A hung
one misses its deadline, is still alive after 500 ms, and is then killed.

## 7. Audio output latency

| Path | frames | output latency |
|---|---|---|
| Default device (Pulse bridge) | 64-1024 | 15-26 ms, callbacks never closer than about 5.3 ms |
| Sound card opened directly | 128 | 2.7 ms |
| Sound card opened directly | 64 | 1.5 ms, with dropouts (no real-time thread) |

The card can only be opened directly while nothing else plays through it.
PipeWire's JACK layer is not in this machine's package sources, so it has no
number.

## 8. MIDI output timing (ALSA sequencer, loopback port)

2000 notes 10 ms apart. Lateness is arrival minus due time; spread is the
deviation of the interval between notes from 10 ms.

| Method | late p50 | late max | spread p99 | spread max |
|---|---|---|---|---|
| Kernel queue, 1000 ticks/s (default) | 957 | 967 | 6 | 10 |
| Kernel queue, 4000 ticks/s | 198 | 210 | 6 | 12 |
| Kernel queue, 6250 ticks/s (kernel maximum) | 14 | 94 | 83 | 87 |
| Sleep, then send directly (normal priority) | 141 | 464 | 161 | 350 |

All values in µs. The queue already runs on the high-resolution timer; its
default 1000 ticks per second is what puts events up to 1 ms late. A queue
releases an event on the first tick at or after its due time, so lateness is
bounded by the tick period plus about 12 µs. At 6250 ticks per second the
10 ms spacing is not a whole number of ticks, hence the larger spread.
Setting a queue's timer and scheduling on it need `alsa-sys` calls the `alsa`
crate does not wrap (`midi-jitter --hrtimer <hz>`).

## 9. Tool schemas

A strict tool schema derived from Rust types was accepted by the OpenAI
Responses API, and a tool call came back and parsed (two small billed calls).

## 10. Ableton Link

The `link` feature builds; CI checks it on every run.

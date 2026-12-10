# P0 probe results (interim)

Machine: Ubuntu 22.04, i7-13850HX (CPUs 0-15 performance cores), PipeWire
0.3.48, Wayland + XWayland. Plugin: Surge XT 1.3.4. Hand-over numbers use
the in-repo test plugin, 48 kHz, helpers with real-time priority unless
stated. Overhead = time of one cycle beyond the plugins' own processing.

## Hand-over overhead per cycle (µs)

| Layout | frames | p50 | p99 | p99.9 | max | misses |
|---|---|---|---|---|---|---|
| 1 plugin on the driver's core | 64 | 14 | 36 | 48 | 58 | 0 |
| 4-plugin chain on the driver's core | 64 | 32 | 45 | 50 | 68 | 0 |
| 1 plugin on another core | 64 | 87 | 144 | 263 | 1007 | 0 |
| 1 plugin on another core | 128 | 93 | 155 | 231 | 353 | 0 |
| 4-plugin chain on another core | 64 | 123 | 169 | 278 | 719 | 0 |
| 16 chains over 7 cores | 64 | 160 | 202 | 303 | 613 | 0 |
| 1 plugin, other core, no real-time priority | 64 | 95 | 141 | 278 | 1136 | 5 |
| 1 plugin, other core, cores kept awake | 64 | 6 | 11 | 18 | 159 | 0 |
| 6 chains, cores kept awake | 64 | 8 | 21 | 204 | 283 | 0 |
| 16 chains over 7 cores, cores kept awake | 64 | 18 | 132 | 222 | 659 | 0 |

Runs are 8-10 s each. "Cores kept awake" holds `/dev/cpu_dma_latency` at 0
(root-only by default). The ten-minute worst-case run is still to be done.

Reading: waking a helper on a sleeping core costs about 80 µs and
sometimes up to 1 ms; on the driver's own core, or with cores kept awake,
it costs a few microseconds.

## Other findings

- Real-time grants: 40 of 40 helpers with the raised RTKit limits (default
  limit: 15 processes per user; "before" was not measured).
- Faults: a killed helper is noticed at the next cycle (2.3 ms at 128
  frames); a hung one misses, is alive after 500 ms, then is killed.
- A plugin block that overran its period killed the helper (RLIMIT_RTTIME
  soft limit, SIGXCPU). Fixed: the soft limit is raised to RTKit's hard one.
- CLAP (Surge XT): load, parameters, A4 at 440 Hz, state across processes,
  editor opens and paints; 7 of 7 real-plugin tests, three runs.
- VST3 (Surge XT): the same; 8 of 8 real-plugin tests; 2855 parameters; a
  synthetic slider drag gave begin, ten values, end.
- CLAP editor, 3 windows, 5 minutes with audio running: all painted and
  repainted, 20 open/close rounds, 3 late cycles of 162,966. The probe's
  own synthetic drag found no knob (needs a manual check).
- LV2: backend in progress.
- MIDI out: the ALSA queue delivers on a 1 ms tick (events up to 1 ms
  late); sleep-then-send was 50-160 µs late at normal priority.
- Audio out: Pulse bridge 15-26 ms; sound card opened directly 2.7 ms at
  128 frames (1.5 ms at 64 with dropouts, no real-time thread).
- Strict tool schema on the OpenAI Responses API: accepted, round trip ok.
- Ableton Link builds locally (CI step added).

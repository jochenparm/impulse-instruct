//! KM Test Sine: a tiny instrument for the plugin-host tests, as CLAP,
//! VST3 and LV2 from one library (no real plugin can be installed in CI).
//!
//! A note is a cosine without an envelope that starts at phase 0 on the
//! exact frame of its note-on, so a test can predict every sample.  Its
//! parameters are `gain` (0..1, default 0.5) and `octave` (-2..2, whole
//! numbers); its state is their values.
//!
//! KM Test Octave has only event ports in all three formats. It transposes
//! each note up twelve semitones, dropping notes outside the MIDI range.
//!
//! As CLAP it has an editor: a window that is a slider for `gain`, in
//! which a drag is one gesture (see `editor.rs`).
//!
//! As CLAP it also holds KM Test Delay, an effect that delays its input by
//! a fixed 100 frames and says so, for the delay compensation tests.
//!
//! The library exports all three entry points.  For VST3 a test puts it in
//! a folder `KM Test Sine.vst3/Contents/x86_64-linux/` as `KM Test Sine.so`;
//! for LV2 it puts it in a folder with the Turtle files from `lv2/`.

mod clap;
mod delay;
mod editor;
mod lv2;
mod octave;
mod synth;
mod vst3;

#![recursion_limit = "1024"]
// ─── lib.rs ───────────────────────────────────────────────────────────────���───
// Library crate root — re-exports all modules so both the main binary and
// auxiliary binaries (model_eval, etc.) can share the same code.

pub mod api;
pub mod audio;
pub mod banner;
pub mod config;
pub mod export;
pub mod llm;
pub mod log_fmt;
pub mod midi;
pub mod music_api;
pub mod osc;
pub mod secrets;
pub mod sequencer;
pub mod state;
pub mod sync;
pub mod sysinfo;
#[cfg(test)]
pub mod tests;
pub mod ui;

//! Kapellmeister: an AI-first MIDI sequencer and plugin host.

pub mod agent;
pub mod api;
pub mod audio;
pub mod banner;
pub mod clock;
pub mod command;
pub mod conductor;
pub mod config;
pub mod console;
pub mod engine;
pub mod history;
pub mod history_tree;
pub mod library;
pub mod llm;
pub mod log_fmt;
pub mod midi;
pub mod model;
pub mod music;
pub mod osc;
pub mod paths;
pub mod projects;
pub mod secrets;
pub mod sequencer;
pub mod sync;
#[cfg(test)]
mod tests;
pub mod ui;

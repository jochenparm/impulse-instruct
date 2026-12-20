//! The acceptance suite: the real `kapellmeister` binary and its real window,
//! driven through synthetic X11 input on a virtual display, heard through a
//! private PulseAudio server.
//!
//! Every scenario is `#[ignore]`d and named for its tier: `ci_` (test plugin,
//! stand-in model), `local_` (real plugins on this machine), `billed_` (a
//! real model). Run them with `scripts/acceptance.sh`, or
//! `./scripts/with-xvfb.sh cargo test --test acceptance -- --ignored --test-threads=1 ci_`.
//! Each run writes `target/acceptance/<UTC stamp>/`: `report.md` and one
//! folder per scenario (the app's log, screenshots, and on failure the UI
//! tree, the recorded sound and the project).

mod app;
mod control;
mod keyboard;
mod producer;
mod report;
mod sound;
mod tree;
mod x11;

mod band;
mod browser;
mod clipboard;
mod clock;
mod context_actions;
mod create_clip;
mod editors;
mod freeze;
mod midi;
mod minimum_rails;
mod next;
mod next_ask;
mod next_devices;
mod next_history;
mod next_top;
mod project_menu;
mod scene_previews;
mod scenes;
mod stage;
mod step00;
mod step01;
mod step01_surge;
mod step02;
mod step04_agent;
mod step05;
mod step06;
mod step08;
mod step08_surge;
mod step09;
mod step12;
mod studio;

mod window;

mod timeline;

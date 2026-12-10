//! `km-host`: the Kapellmeister plugin helper.
//!
//! One process hosts exactly one plugin.  The app starts it as `km-host run`
//! with a control socket as stdin (see `km_ipc::client`); nothing else in
//! Kapellmeister links a plugin-hosting library.

mod audio_thread;
mod backend;
mod clap;
#[cfg(feature = "lv2")]
mod lv2;
mod run;
mod vst3;
mod window;

use std::process::ExitCode;

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("run") => match run::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => {
                eprintln!("km-host: {message}");
                ExitCode::FAILURE
            }
        },
        _ => {
            eprintln!("km-host is started by Kapellmeister; usage: km-host run");
            ExitCode::from(2)
        }
    }
}

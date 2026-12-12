//! `km-host`: the Kapellmeister plugin helper.
//!
//! One process hosts exactly one plugin.  The app starts it as `km-host run`
//! with a control socket as stdin (see `km_ipc::client`); nothing else in
//! Kapellmeister links a plugin-hosting library.

mod audio_thread;
mod backend;
mod clap;
mod clap_presets;
#[cfg(feature = "lv2")]
mod lv2;
mod midi_input;
mod midi_output;
mod run;
mod vst3;
mod window;

use std::path::Path;
use std::process::ExitCode;

use km_ipc::wire::{Format, PluginDesc};

const USAGE: &str = "km-host is started by Kapellmeister; usage: km-host run | \
     km-host scan <clap|vst3|lv2> <path> | km-host formats";

/// The plugin formats this build hosts.
const FORMATS: &[Format] = &[
    Format::Clap,
    Format::Vst3,
    #[cfg(feature = "lv2")]
    Format::Lv2,
];

/// Describe every plugin in one file or bundle.  A plugin that fails to
/// load is left out (and named on stderr); a crash takes only this process.
fn scan(format: &str, path: &Path) -> Result<Vec<PluginDesc>, String> {
    let format: Format = serde_json::from_value(serde_json::Value::String(format.into()))
        .map_err(|_| format!("unknown plugin format {format}"))?;
    let mut found = Vec::new();
    for id in backend::ids(format, path)? {
        match backend::load(format, path, &id) {
            Ok(plugin) => found.push(plugin.desc()),
            Err(e) => eprintln!("km-host: {}: {id}: {e}", path.display()),
        }
    }
    Ok(found)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["run"] => run::run(),
        ["scan", format, path] => scan(format, Path::new(path)).map(|found| {
            println!(
                "{}",
                serde_json::to_string(&found).expect("plugin descriptions serialize")
            );
        }),
        ["formats"] => {
            println!(
                "{}",
                serde_json::to_string(FORMATS).expect("formats serialize")
            );
            Ok(())
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("km-host: {message}");
            ExitCode::FAILURE
        }
    }
}

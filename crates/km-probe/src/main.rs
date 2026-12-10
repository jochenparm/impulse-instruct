//! `km-probe`: measure the plugin engine on this machine.
//!
//! It plays the app's role against real `km-host` helper processes, so the
//! numbers include everything a real session pays for.
//!
//!   km-probe handover <plugin.clap> [--frames 64,128,256] [--seconds 10]
//!                     [--stages 1] [--chains 1] [--no-pin] [--same-core]
//!                     [--keep-awake]
//!   km-probe grants   <plugin.clap> [--max 40]
//!   km-probe faults   <plugin.clap>
//!   km-probe editor   <plugin.clap|.vst3|.lv2> [--seconds 300] [--windows 3]
//!
//! `--helper <path>` overrides the helper binary (default: `km-host` next to
//! this program).  Set `KM_HOST_NO_RT=1` in the environment to see the numbers
//! for helpers that were refused real-time priority.

mod editor;
mod faults;
mod handover;
mod hosted;

use std::path::PathBuf;
use std::process::ExitCode;

/// Command-line options shared by the subcommands.
pub struct Options {
    pub helper: PathBuf,
    pub plugin: PathBuf,
    pub frames: Vec<u32>,
    pub seconds: u32,
    pub stages: usize,
    pub chains: usize,
    pub pin: bool,
    /// Put the first chain on the driver's own core.
    pub same_core: bool,
    /// Hold `/dev/cpu_dma_latency` at 0 so cores do not enter sleep states.
    pub keep_awake: bool,
    pub max: usize,
    pub windows: usize,
}

fn parse(args: &[String]) -> Result<Options, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut o = Options {
        helper: exe.with_file_name("km-host"),
        plugin: PathBuf::new(),
        frames: vec![64, 128, 256],
        seconds: 10,
        stages: 1,
        chains: 1,
        pin: true,
        same_core: false,
        keep_awake: false,
        max: 40,
        windows: 3,
    };
    let mut it = args.iter();
    let number = |v: Option<&String>, flag: &str| -> Result<usize, String> {
        v.and_then(|v| v.parse().ok())
            .ok_or(format!("{flag} needs a number"))
    };
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--helper" => o.helper = it.next().ok_or("--helper needs a path")?.into(),
            "--frames" => {
                let list = it.next().ok_or("--frames needs a list")?;
                o.frames = list
                    .split(',')
                    .map(|f| f.parse().map_err(|_| format!("bad frame count {f}")))
                    .collect::<Result<_, _>>()?;
            }
            "--seconds" => o.seconds = number(it.next(), "--seconds")? as u32,
            "--stages" => o.stages = number(it.next(), "--stages")?,
            "--chains" => o.chains = number(it.next(), "--chains")?,
            "--max" => o.max = number(it.next(), "--max")?,
            "--windows" => o.windows = number(it.next(), "--windows")?,
            "--no-pin" => o.pin = false,
            "--same-core" => o.same_core = true,
            "--keep-awake" => o.keep_awake = true,
            path if !path.starts_with("--") && o.plugin.as_os_str().is_empty() => {
                o.plugin = path.into();
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if o.plugin.as_os_str().is_empty() {
        return Err("which plugin? give the path of a .clap, .vst3 or .lv2 plugin".into());
    }
    if o.stages == 0 || o.stages > km_ipc::shm::MAX_STAGES || o.chains == 0 {
        return Err(format!(
            "stages must be 1..={}, chains at least 1",
            km_ipc::shm::MAX_STAGES
        ));
    }
    Ok(o)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((command, rest)) = args.split_first() else {
        eprintln!("usage: km-probe <handover|grants|faults|editor> <plugin> [options]");
        return ExitCode::from(2);
    };
    let result = parse(rest).and_then(|options| match command.as_str() {
        "handover" => handover::run(&options),
        "grants" => handover::grants(&options),
        "faults" => faults::run(&options),
        "editor" => editor::run(&options),
        other => Err(format!("unknown command {other}")),
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("km-probe: {message}");
            ExitCode::FAILURE
        }
    }
}

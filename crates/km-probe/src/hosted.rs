//! A chain of helper processes, set up the way the app will do it.

use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;
use std::sync::atomic::Ordering;

use km_ipc::client::HelperClient;
use km_ipc::shm::{Chain, TAIL};
use km_ipc::wire::{Format, Reply, Request};

use crate::Options;

pub const SAMPLE_RATE: u32 = 48_000;

/// A plugin's format, from its file extension.
pub fn format_of(path: &Path) -> Result<Format, String> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("clap") => Ok(Format::Clap),
        Some("vst3") => Ok(Format::Vst3),
        Some("lv2") => Ok(Format::Lv2),
        _ => Err(format!(
            "{}: expected a .clap, .vst3 or .lv2 path",
            path.display()
        )),
    }
}

/// One chain and the helpers serving its stages.
pub struct HostedChain {
    pub chain: Chain,
    pub helpers: Vec<HelperClient>,
    /// How many of the helpers' audio threads got real-time priority.
    pub realtime: usize,
    _fd: OwnedFd,
}

impl HostedChain {
    /// Start `stages` helpers, each hosting `options.plugin`, wired in series.
    pub fn start(
        options: &Options,
        stages: usize,
        frames: u32,
        cpu: Option<u16>,
    ) -> Result<HostedChain, String> {
        let (chain, fd) = Chain::create().map_err(|e| e.to_string())?;
        let mut helpers = Vec::new();
        let mut realtime = 0;
        for stage in 0..stages {
            let s = &chain.stages[stage];
            s.io.store((stage % 2) as u32, Ordering::Relaxed);
            let next = if stage + 1 < stages {
                (stage + 1) as u32
            } else {
                TAIL
            };
            s.next.store(next, Ordering::Relaxed);
            let mut helper = HelperClient::spawn(&options.helper)
                .map_err(|e| format!("starting {}: {e}", options.helper.display()))?;
            let load = Request::Load {
                format: format_of(&options.plugin)?,
                path: options.plugin.clone(),
                plugin_id: String::new(),
            };
            helper
                .request(load, &[])
                .map_err(|e| format!("loading the plugin: {e}"))?;
            match helper
                .activate(SAMPLE_RATE, frames, stage as u8, cpu, fd.as_fd())
                .map_err(|e| format!("activating: {e}"))?
            {
                Reply::Activated { realtime: true, .. } => realtime += 1,
                Reply::Activated { .. } => {}
                other => return Err(format!("unexpected reply to activate: {other:?}")),
            }
            helpers.push(helper);
        }
        Ok(HostedChain {
            chain,
            helpers,
            realtime,
            _fd: fd,
        })
    }

    /// Index of the stereo buffer holding the chain's output.
    pub fn output(&self) -> usize {
        self.helpers.len() % 2
    }
}

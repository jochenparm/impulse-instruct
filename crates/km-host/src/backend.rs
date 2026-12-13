//! What the helper needs from a hosted plugin, whatever its format.
//!
//! A plugin has two halves: [`Backend`] lives on the helper's main thread
//! (which is the plugin's main thread), [`Processor`] on its audio thread.

use std::os::fd::RawFd;
use std::path::Path;
use std::time::Duration;

use km_ipc::handover::Block;
use km_ipc::wire::{Format, Notice, ParamInfo, PluginDesc, Preset};

/// Copy a stereo sidechain into a plugin input, folding both sides for mono keys.
pub(crate) fn copy_key(out: &mut [f32], key: [&[f32]; 2], mono: bool, channel: usize) {
    if mono {
        for ((sample, l), r) in out.iter_mut().zip(key[0]).zip(key[1]) {
            *sample = 0.5 * (l + r);
        }
    } else {
        out.copy_from_slice(&key[channel][..out.len()]);
    }
}

/// What a plugin reports when it is activated.
pub struct Activated {
    pub key_channels: u8,
    pub latency: u32,
    pub tail: u32,
}

/// Whether a completed native edit flush has notices to deliver, or lost a gesture.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EditFlush {
    Idle,
    Delivered,
    Incomplete,
}

/// A timer a plugin asked the main loop to run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimerRequest {
    pub id: u32,
    pub period: Duration,
}

/// What a plugin asked of its host since the last turn of the main loop.
/// The backend's plugin callbacks record requests; [`Backend::idle`] moves
/// them here and the main loop acts on them.
#[derive(Default)]
pub struct Host {
    /// To forward to the app.
    pub notices: Vec<Notice>,
    pub add_timers: Vec<TimerRequest>,
    pub remove_timers: Vec<u32>,
    /// File descriptors to watch for readability.
    pub add_fds: Vec<RawFd>,
    pub remove_fds: Vec<RawFd>,
    /// The plugin wants its editor window to have this size.
    pub resize: Option<(u32, u32)>,
    /// The plugin closed its editor itself: drop the window.
    pub close_editor: bool,
}

/// The main-thread half of a hosted plugin.
pub trait Backend {
    fn desc(&self) -> PluginDesc;

    #[cfg(test)]
    fn queue_test_gain(&self, _gain: f32) {
        unreachable!("only the VST3 and LV2 test editors use this callback")
    }

    fn activate(
        &mut self,
        sample_rate: f64,
        max_frames: u32,
    ) -> Result<(Box<dyn Processor>, Activated), String>;

    /// Takes back the processor after the audio thread has stopped using it.
    fn deactivate(&mut self, processor: Box<dyn Processor>);

    fn params(&mut self) -> Vec<ParamInfo>;
    fn state(&mut self) -> Result<Vec<u8>, String>;
    /// Editor writes waiting for a processing block on the current sound.
    fn editor_input_pending(&self) -> bool {
        false
    }

    /// Return any native gestures flushed by the load for delivery before its reply.
    fn set_state(&mut self, state: &[u8]) -> Result<Vec<Notice>, String>;

    /// The presets the plugin exposes: its factory sounds, with ids that
    /// stay the same from run to run.
    fn presets(&mut self) -> Result<Vec<Preset>, String> {
        Ok(Vec::new())
    }

    /// Load a preset from [`presets`](Self::presets): afterwards the plugin
    /// sounds like it, and its state and parameters are the preset's.
    fn load_preset(&mut self, id: &str) -> Result<(), String> {
        Err(format!("the plugin has no preset {id}"))
    }

    /// Embed the plugin's editor into the X11 window `parent` and return the
    /// size the editor wants.
    fn open_editor(&mut self, parent: u32) -> Result<(u32, u32), String>;
    fn close_editor(&mut self);
    /// Finish any pending parameter output from a closed editor before the
    /// helper acknowledges the close or captures its state. Returns whether
    /// the main loop should forward the resulting notices, including any accepted prefix.
    fn finish_editor_edits(&mut self) -> Result<EditFlush, String> {
        Ok(EditFlush::Idle)
    }
    /// A cursor handoff must also drain edits withheld by an open editor's DSP.
    fn flush_editor_edits(&mut self) -> Result<(), String> {
        Ok(())
    }
    /// The user resized the window.
    fn editor_resized(&mut self, width: u32, height: u32);

    /// Called on every turn of the main loop: run callbacks the plugin
    /// requested and hand over what it asked of the host.
    fn idle(&mut self, host: &mut Host);
    /// A timer from [`Host::add_timers`] is due.
    fn timer(&mut self, id: u32);
    /// A descriptor from [`Host::add_fds`] is readable.
    fn fd_ready(&mut self, fd: RawFd);
}

/// The audio-thread half of a hosted plugin.
pub trait Processor: Send {
    /// Render one block: read `block.input` and `block.events`, write
    /// `block.output` and any enabled MIDI output. Return false if the block could not be processed.
    /// Must not block or allocate.
    fn process(&mut self, block: &mut Block<'_>, midi: &mut crate::midi_output::MidiOutput)
    -> bool;

    /// Service out-of-band plugin work even when this stage receives no blocks.
    fn service_control(&mut self) {}

    /// Called once on the audio thread when it stops serving, for formats
    /// whose "stop processing" call belongs to that thread.
    fn stop(&mut self) {}
}

/// The ids of every plugin in the file or bundle at `path`.
pub fn ids(format: Format, path: &Path) -> Result<Vec<String>, String> {
    match format {
        Format::Clap => crate::clap::ids(path),
        Format::Vst3 => crate::vst3::ids(path),
        #[cfg(feature = "lv2")]
        Format::Lv2 => crate::lv2::ids(path),
        #[cfg(not(feature = "lv2"))]
        Format::Lv2 => Err("this build has no LV2 support (cargo feature `lv2`)".into()),
    }
}

/// Load one plugin from `path`.  `plugin_id` picks one of several plugins in
/// the same file; empty means the first.
pub fn load(format: Format, path: &Path, plugin_id: &str) -> Result<Box<dyn Backend>, String> {
    match format {
        Format::Clap => crate::clap::load(path, plugin_id),
        Format::Vst3 => crate::vst3::load(path, plugin_id),
        #[cfg(feature = "lv2")]
        Format::Lv2 => crate::lv2::load(path, plugin_id),
        #[cfg(not(feature = "lv2"))]
        Format::Lv2 => Err("this build has no LV2 support (cargo feature `lv2`)".into()),
    }
}

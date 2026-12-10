//! Kapellmeister plugin IPC.
//!
//! The app never loads plugin code.  Each plugin runs in a helper process
//! (`km-host`) and the two sides meet here:
//!
//! - [`wire`]: the control channel — length-prefixed JSON frames with an
//!   optional binary blob, over a Unix socket.
//! - [`shm`]: the sealed shared-memory block one chain of plugins exchanges
//!   audio and timed events through.
//! - [`handover`]: the futex protocol that runs a chain inside one audio
//!   cycle, so a helper process adds no buffer of latency.
//! - [`client`]: spawning a helper and talking to it (app side).

pub mod client;
pub mod handover;
pub mod shm;
pub mod wire;

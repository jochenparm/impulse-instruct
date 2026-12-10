//! Ableton Link tempo and bar-phase synchronization.

pub mod link;
pub(crate) mod runtime;
pub use link::{LINK_QUANTUM, LinkSync};
pub use runtime::spawn;

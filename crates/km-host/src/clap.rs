//! CLAP hosting.  Not built yet.

use std::path::Path;

use crate::backend::Backend;

pub fn load(path: &Path, plugin_id: &str) -> Result<Box<dyn Backend>, String> {
    let _ = (path, plugin_id);
    Err("CLAP hosting is not built yet".into())
}

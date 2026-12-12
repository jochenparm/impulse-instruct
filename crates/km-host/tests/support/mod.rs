use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The library cargo built for this run: a dev-dependency, so it lies
/// beside the test executable.
pub fn library() -> PathBuf {
    let exe = std::env::current_exe().expect("test executable path");
    let library = exe.with_file_name("libkm_test_plugin.so");
    assert!(library.exists(), "{} is missing", library.display());
    library
}

// Parallel test processes may already have the previous library mapped.
fn install(source: PathBuf, path: PathBuf) {
    let staging = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::copy(source, &staging).unwrap();
    std::fs::rename(staging, path).unwrap();
}

/// Assemble VST3 and LV2 bundles from the library Cargo built for this test.
pub fn bundles() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::current_exe().unwrap().with_extension("bundles");
        let vst3 = dir.join("KM Test Sine.vst3/Contents/x86_64-linux");
        std::fs::create_dir_all(&vst3).unwrap();
        install(library(), vst3.join("KM Test Sine.so"));
        let lv2 = dir.join("km-test-sine.lv2");
        std::fs::create_dir_all(&lv2).unwrap();
        install(library(), lv2.join("libkm_test_plugin.so"));
        let ttl = Path::new(env!("CARGO_MANIFEST_DIR")).join("../km-test-plugin/lv2");
        for file in ["manifest.ttl", "km-test-sine.ttl"] {
            install(ttl.join(file), lv2.join(file));
        }
        dir
    })
}

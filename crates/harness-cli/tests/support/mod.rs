use std::{path::Path, process::Command};

/// Copies `jh` to run it from elsewhere. On Unix another process does it: a file this
/// one has open for writing leaks into children that other tests start meanwhile, and
/// cannot run until they let go of it ("Text file busy").
pub fn install(to: &Path) {
    let jh = env!("CARGO_BIN_EXE_job-harness");
    if cfg!(windows) {
        std::fs::copy(jh, to).unwrap();
    } else {
        assert!(
            Command::new("cp")
                .arg(jh)
                .arg(to)
                .status()
                .unwrap()
                .success()
        );
    }
}

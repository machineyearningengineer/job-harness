use std::process::Command;

/// Names the commit a binary was built from, so a stale `jh serve` can be told apart from
/// its clients: every build of one release shares CARGO_PKG_VERSION. A build without Git
/// (a source tarball) may set JOB_HARNESS_COMMIT, otherwise it says "unknown".
fn main() {
    println!("cargo:rerun-if-env-changed=JOB_HARNESS_COMMIT");
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    for path in ["HEAD", "packed-refs", "refs/heads"] {
        if let Some(path) = git(&["rev-parse", "--git-path", path]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    let commit = std::env::var("JOB_HARNESS_COMMIT")
        .ok()
        .filter(|commit| !commit.is_empty())
        .or_else(|| git(&["rev-parse", "--short=7", "HEAD"]))
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=JOB_HARNESS_COMMIT={commit}");
}

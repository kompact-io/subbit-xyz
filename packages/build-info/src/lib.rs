use std::process::Command;

pub fn git_hash() -> String {
    std::env::var("GIT_HASH")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            Command::new("git")
                .args(["describe", "--always", "--dirty=-dirty"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        })
        .unwrap_or_else(|| "unknown".into())
}

/// `<version> (<git hash>)`, e.g. `0.0.0 (abd5742-dirty)`: what every
/// executable's `--version` and a server's `/health/version` print.
/// Expands in the calling crate, so it needs that crate's `build.rs` to
/// set `GIT_HASH` (from [`git_hash`]).
#[macro_export]
macro_rules! version_line {
    () => {
        concat!(env!("CARGO_PKG_VERSION"), " (", env!("GIT_HASH"), ")")
    };
}

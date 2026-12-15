// SPDX-License-Identifier: AGPL-3.0-or-later

//! Puts the short git commit of the build in `LOCUS_GIT_HASH`, so a crash
//! log (#724) says which build it came from. It never fails the build: when
//! no commit can be found (no git, no checkout, a container without the
//! repository) it is `unknown`.

use std::process::Command;

/// A commit name made of at most 12 hex digits, or nothing: whatever the
/// environment or git says, only that shape reaches the app.
fn clean(text: &str) -> Option<String> {
    let t = text.trim();
    let hex: String = t.chars().take(12).collect();
    (hex.len() >= 7 && hex.chars().all(|c| c.is_ascii_hexdigit())).then(|| hex.to_lowercase())
}

fn main() {
    println!("cargo:rerun-if-env-changed=LOCUS_GIT_HASH");
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    // A moved HEAD or branch tip means a new commit; paths that don't exist
    // are fine.
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    println!("cargo:rerun-if-changed=../../.git/refs/heads");
    let from_git = || {
        let out = Command::new("git")
            .args(["rev-parse", "--short=8", "HEAD"])
            .output()
            .ok()
            .filter(|o| o.status.success())?;
        clean(&String::from_utf8_lossy(&out.stdout))
    };
    let hash = std::env::var("LOCUS_GIT_HASH")
        .ok()
        .and_then(|v| clean(&v))
        .or_else(|| std::env::var("GITHUB_SHA").ok().and_then(|v| clean(&v)))
        .or_else(from_git)
        .map(|h| h.chars().take(8).collect::<String>())
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=LOCUS_GIT_HASH={hash}");
}

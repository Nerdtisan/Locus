// SPDX-License-Identifier: AGPL-3.0-or-later

//! Where the app keeps its data on desktop (#667): the OS's data folder, or
//! one the user names with `--data-dir <path>` or `LOCUS_DATA_DIR`, so a
//! test run never touches the real settings. Settings, layout, recent files
//! and the MCP state (all in `app.ron`), fonts and plugins all follow it.
//! The path is the user's own choice, never taken from a document; when it
//! can't be used Locus says why and doesn't start, rather than falling back
//! to the real folder.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The command-line option.
pub const FLAG: &str = "--data-dir";
/// The environment variable, used when the option isn't given.
pub const ENV: &str = "LOCUS_DATA_DIR";

/// The folder chosen at start, when one was.
static CHOSEN: OnceLock<PathBuf> = OnceLock::new();

/// The folder named on the command line or in the environment, if any. The
/// option wins over the variable; an empty variable counts as unset.
///
/// # Errors
/// `--data-dir` with no path after it.
pub fn requested(
    args: impl IntoIterator<Item = String>,
    env: Option<OsString>,
) -> Result<Option<PathBuf>, String> {
    let mut args = args.into_iter().skip(1);
    while let Some(a) = args.next() {
        if a == FLAG {
            return match args.next().filter(|v| !v.is_empty()) {
                Some(v) => Ok(Some(PathBuf::from(v))),
                None => Err(format!("{FLAG} needs a folder after it.")),
            };
        }
        if let Some(v) = a.strip_prefix(&format!("{FLAG}=")) {
            return if v.is_empty() {
                Err(format!("{FLAG} needs a folder after it."))
            } else {
                Ok(Some(PathBuf::from(v)))
            };
        }
    }
    Ok(env.filter(|v| !v.is_empty()).map(PathBuf::from))
}

/// Make `dir` ready: absolute, created if missing, and writable.
///
/// # Errors
/// A message for the user when it can't be created or written.
pub fn prepare(dir: &Path) -> Result<PathBuf, String> {
    let why = |what: &str, e: &std::io::Error| {
        // Rust's own wording ("entity already exists") means little here.
        let cause = match e.kind() {
            std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::NotADirectory => {
                "a file is in the way".to_owned()
            }
            std::io::ErrorKind::PermissionDenied => "permission denied".to_owned(),
            k => k.to_string(),
        };
        format!(
            "Locus can't use the data folder {} ({what}: {cause}).",
            dir.display()
        )
    };
    let dir = std::path::absolute(dir).map_err(|e| why("not a usable path", &e))?;
    std::fs::create_dir_all(&dir).map_err(|e| why("couldn't create it", &e))?;
    // Writing is what matters, so try it rather than read permissions.
    let probe = dir.join(".locus-write-check");
    std::fs::write(&probe, b"").map_err(|e| why("couldn't write to it", &e))?;
    // A probe that can't be removed is harmless and tells nothing more.
    let _ = std::fs::remove_file(&probe);
    Ok(dir)
}

/// Use `dir` for this run. Called once, before the app starts.
pub fn choose(dir: PathBuf) {
    let _ = CHOSEN.set(dir);
}

/// The folder chosen for this run, if not the default.
#[must_use]
pub fn chosen() -> Option<&'static Path> {
    CHOSEN.get().map(PathBuf::as_path)
}

/// The data folder: the chosen one, else the OS's.
#[must_use]
pub fn dir() -> Option<PathBuf> {
    in_folder(chosen())
}

fn in_folder(chosen: Option<&Path>) -> Option<PathBuf> {
    chosen
        .map(Path::to_path_buf)
        .or_else(|| eframe::storage_dir("locus"))
}

/// eframe's settings file in the chosen folder, or `None` for eframe's own
/// default (the same folder [`dir`] gives).
#[must_use]
pub fn settings_file() -> Option<PathBuf> {
    chosen().map(|d| d.join("app.ron"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn the_option_wins_over_the_variable() {
        let env = Some(OsString::from("/from-env"));
        let got = requested(args(&["locus", "--data-dir", "/from-arg"]), env.clone());
        assert_eq!(got, Ok(Some(PathBuf::from("/from-arg"))));
        let got = requested(args(&["locus", "--data-dir=/eq"]), env.clone());
        assert_eq!(got, Ok(Some(PathBuf::from("/eq"))));
        let got = requested(args(&["locus", "a.locus"]), env);
        assert_eq!(got, Ok(Some(PathBuf::from("/from-env"))));
    }

    #[test]
    fn nothing_asked_is_the_default_and_a_missing_path_is_an_error() {
        assert_eq!(requested(args(&["locus"]), None), Ok(None));
        assert_eq!(requested(args(&["locus"]), Some(OsString::new())), Ok(None));
        assert!(requested(args(&["locus", "--data-dir"]), None).is_err());
        assert!(requested(args(&["locus", "--data-dir="]), None).is_err());
        // argv[0] is the program, never the option.
        assert_eq!(requested(args(&["--data-dir"]), None), Ok(None));
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("locus-data-dir-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn a_missing_folder_is_made_and_everything_lives_in_it() {
        let root = scratch("made");
        let dir = prepare(&root.join("a").join("b")).unwrap();
        assert!(dir.is_dir() && dir.is_absolute());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "no probe left");
        assert_eq!(in_folder(Some(&dir)), Some(dir.clone()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_unusable_folder_says_why_and_never_falls_back() {
        let root = scratch("file");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("not-a-folder");
        std::fs::write(&file, b"x").unwrap();
        let err = prepare(&file.join("sub")).unwrap_err();
        assert!(err.starts_with("Locus can't use the data folder"), "{err}");
        assert!(err.contains("a file is in the way"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }
}

// SPDX-License-Identifier: AGPL-3.0-or-later
//! The window that owns every system file dialog (#813).
//!
//! A picker opened with no owner is its own top-level window: while it is
//! open Locus can still be used behind it, and when it closes Windows gives
//! the foreground to whatever program was last in use (an Explorer window in
//! the NVDA run), so the next Locus window (an error after a bad file) opens
//! behind it. With Locus as the owner the picker stays on top of it, blocks
//! it, and hands the focus back on close.
//!
//! Every `rfd` dialog is made here. A test fails if other code builds one.
//!
//! eframe hands out the root window as an `Arc`; only a `Weak` is kept, so
//! a window held here never outlives the app, and nothing is `unsafe`.
//! rfd copies the raw handle out in `set_parent`, so the dialog needs the
//! window only while it is built, on the UI thread (macOS requires that).

use std::sync::{Arc, Mutex, PoisonError};

type Parent = Box<
    dyn Fn(rfd::FileDialog, rfd::MessageDialog) -> (rfd::FileDialog, rfd::MessageDialog)
        + Send
        + Sync,
>;

static OWNER: Mutex<Option<Parent>> = Mutex::new(None);

thread_local! {
    static OPENED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many system dialogs the UI thread has made. The window each was opened
/// from takes the focus back (`dialog::return_from_system_dialog`, #844).
pub(crate) fn opened() -> u64 {
    OPENED.get()
}

/// Count one more system dialog.
pub(crate) fn count() {
    OPENED.set(OPENED.get() + 1);
}

/// Remember the root window. Call once a frame from the UI thread; it is
/// cheap and only the first call keeps anything.
pub(crate) fn remember(frame: &eframe::Frame) {
    let mut owner = OWNER.lock().unwrap_or_else(PoisonError::into_inner);
    if owner.is_some() {
        return;
    }
    let Some(window) = frame.winit_window() else {
        return;
    };
    let weak = Arc::downgrade(window);
    *owner = Some(Box::new(move |files, message| match weak.upgrade() {
        Some(w) => (files.set_parent(&w), message.set_parent(&w)),
        None => (files, message),
    }));
}

/// A file picker owned by the Locus window.
pub(crate) fn file_dialog() -> rfd::FileDialog {
    count();
    let owner = OWNER.lock().unwrap_or_else(PoisonError::into_inner);
    match owner.as_ref() {
        Some(own) => own(rfd::FileDialog::new(), rfd::MessageDialog::new()).0,
        None => rfd::FileDialog::new(),
    }
}

/// A message box owned by the Locus window.
pub(crate) fn message_dialog() -> rfd::MessageDialog {
    count();
    let owner = OWNER.lock().unwrap_or_else(PoisonError::into_inner);
    match owner.as_ref() {
        Some(own) => own(rfd::FileDialog::new(), rfd::MessageDialog::new()).1,
        None => rfd::MessageDialog::new(),
    }
}

#[cfg(test)]
mod tests {
    /// #813: every dialog is made through this module, so each one has the
    /// window as owner. A new `rfd::FileDialog::new()` elsewhere fails here.
    #[test]
    fn no_code_builds_a_system_dialog_without_the_owner() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut stack = vec![src];
        let mut bad = Vec::new();
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in entries.flatten() {
                let path = e.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                // This module builds them; main.rs says why Locus can't start,
                // before any window exists.
                if !name.ends_with(".rs") || name == "owner.rs" || name == "main.rs" {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                for banned in ["rfd::FileDialog::new(", "rfd::MessageDialog::new("] {
                    if text.contains(banned) {
                        bad.push(format!("{}: {banned}", path.display()));
                    }
                }
            }
        }
        assert!(bad.is_empty(), "use crate::owner instead: {bad:?}");
    }
}

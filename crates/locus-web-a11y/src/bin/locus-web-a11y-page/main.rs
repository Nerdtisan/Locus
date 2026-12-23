// SPDX-License-Identifier: AGPL-3.0-or-later

//! The browser test of the hidden copy (#843), built by trunk onto the web
//! test page and run in headless Chrome. It drives a real `egui::Context` with
//! nothing painted, and reads the page the way a screen reader's click would
//! reach it. It reads the DOM, not the browser's own accessibility tree.
//!
//! On desktop it is an empty program.

#[cfg(target_arch = "wasm32")]
mod page;

fn main() {
    #[cfg(target_arch = "wasm32")]
    page::run();
}

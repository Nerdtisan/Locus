// SPDX-License-Identifier: AGPL-3.0-or-later

//! Helpers for tests that run egui passes by hand.

/// egui 0.37 panics when a pass's output is dropped with texture changes
/// nobody applied (the first pass always has the font atlas). A test has no
/// renderer to give them to, so it clears them.
pub(crate) trait Cleared {
    fn cleared(self) -> Self;
}

impl Cleared for egui::FullOutput {
    fn cleared(mut self) -> Self {
        self.textures_delta.clear();
        self
    }
}

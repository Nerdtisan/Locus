// SPDX-License-Identifier: AGPL-3.0-or-later
//! No-op stand-in for `accesskit_unix` (#642; see README.md). Its whole public
//! API is [`Adapter`]. This one never connects to AT-SPI: it asks for no tree,
//! calls no handler and sends nothing.

use accesskit::{ActionHandler, ActivationHandler, DeactivationHandler, Rect, TreeUpdate};

#[derive(Debug)]
pub struct Adapter(());

impl Adapter {
    pub fn new(
        _activation_handler: impl 'static + ActivationHandler + Send,
        _action_handler: impl 'static + ActionHandler + Send,
        _deactivation_handler: impl 'static + DeactivationHandler + Send,
    ) -> Self {
        Self(())
    }

    pub fn set_root_window_bounds(&mut self, _outer: Rect, _inner: Rect) {}

    pub fn update_if_active(&mut self, _update_factory: impl FnOnce() -> TreeUpdate) {}

    pub fn update_window_focus_state(&mut self, _is_focused: bool) {}
}

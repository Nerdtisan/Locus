// SPDX-License-Identifier: AGPL-3.0-or-later

//! Where the keyboard waits while an export is prepared (#837, #844): on the
//! line that says so, where Enter does nothing. Never on Cancel, or an Enter
//! meant for Export would throw the export away.

use super::background::{Background, PREPARING};
use egui::{Id, Key, Response, Sense, Ui, vec2};

const READY: &str = "Ready to export";

/// The line above the Export window's buttons.
#[derive(Debug, Default)]
pub(super) struct Line {
    /// "Preparing…" was said, so that it is over is said too.
    said: bool,
}

impl Line {
    /// `busy` while the export is prepared or written; `can` once Export can
    /// be pressed. Call just above the footer.
    pub(super) fn show(&mut self, ui: &mut Ui, background: &mut Background, busy: bool, can: bool) {
        let id = Id::unique("locus.export.wait");
        let held = ui.memory(|m| m.has_focus(id));
        // Decided from what is so on this pass, never from which pass it is,
        // so that no timing can leave the keyboard nowhere (#847).
        let acted = crate::dialog::acted_here(ui) == Some(true);
        // Not on the pass of an Enter or Esc: the footer answers those while
        // nothing has the keyboard.
        let take = busy
            && !acted
            && ui.memory(|m| m.focused()).is_none()
            && !ui.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Escape));
        // An Enter pressed before it was ready must not press Export: wait
        // for a frame without one.
        let give = !busy
            && held
            && !acted
            && !ui.input(|i| i.key_down(Key::Enter) || i.key_pressed(Key::Enter));
        let ready = self.said && can;
        let shown = take || held || busy || ready;
        row(ui, id, shown, |ui| {
            let mut text = None;
            if busy {
                text = background.waiting(ui);
                self.said |= text == Some(PREPARING);
                if text.is_none() && (take || held) {
                    // Too soon to say, but the ring needs something in it.
                    ui.weak(PREPARING);
                    text = Some(PREPARING);
                }
            } else if held && !self.said && can {
                // Nothing was said, so this is shown and no more.
                ui.label(READY);
                text = Some(READY);
            } else if ready {
                let label = ui.label(READY);
                // Said without the focus moving (#642).
                crate::theme::say_live(
                    ui.ctx(),
                    label.id,
                    READY.to_owned(),
                    egui::accesskit::Live::Polite,
                );
                text = Some(READY);
            }
            text
        })
        .inspect(|r| {
            if take {
                r.request_focus();
                r.ctx.request_repaint();
            }
        });
        if give {
            crate::dialog::hand_to_footer(ui);
        }
    }
}

/// The same line in the small window of an export asked for without one.
pub(super) fn waiting_line(ui: &mut Ui, background: &mut Background) {
    let id = Id::unique("locus.export.wait-message");
    if let Some(r) = row(ui, id, true, |ui| background.waiting(ui)) {
        crate::dialog::focus_when_opens(ui, &r);
    }
}

/// One row high when `shown`, and then able to hold the keyboard. It takes the
/// same ids whether shown or not, so the buttons below keep theirs, and with
/// them the focus.
fn row(
    ui: &mut Ui,
    id: Id,
    shown: bool,
    add: impl FnOnce(&mut Ui) -> Option<&'static str>,
) -> Option<Response> {
    let height = if shown {
        ui.spacing().interact_size.y
    } else {
        0.0
    };
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), height));
    let text = ui
        .scope_builder(egui::UiBuilder::new().id_salt(id).max_rect(rect), add)
        .inner;
    shown.then(|| {
        let r = ui.interact(rect, id, Sense::focusable_noninteractive());
        if let Some(text) = text {
            // A role, so that a screen reader has something to read where
            // the focus is, and not a button's (#843).
            ui.ctx().accesskit_node_builder(id, |n| {
                n.set_role(egui::accesskit::Role::Note);
                n.set_label(text);
            });
        }
        r
    })
}

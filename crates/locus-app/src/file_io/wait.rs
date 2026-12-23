// SPDX-License-Identifier: AGPL-3.0-or-later

//! Where the keyboard waits while an export is prepared (#837, #844): on the
//! line that says so, where Enter does nothing. Never on Cancel, or an Enter
//! meant for Export would throw the export away.

use super::background::{Background, PREPARING};
use egui::{Event, Id, Key, Response, Sense, Ui, vec2};

const READY: &str = "Ready to export";

/// How far the Export window is from handing the keyboard to its button.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
enum Hand {
    #[default]
    Opening,
    Waiting,
    /// Once per opening: not again after a later "Preparing…".
    Done,
}

/// The line above the Export window's buttons.
#[derive(Debug, Default)]
pub(super) struct Line {
    hand: Hand,
    /// "Preparing…" was said, so that it is over is said too.
    said: bool,
}

impl Line {
    /// `busy` while the export is prepared or written; `can` once Export can
    /// be pressed. Call just above the footer.
    pub(super) fn show(&mut self, ui: &mut Ui, background: &mut Background, busy: bool, can: bool) {
        let id = Id::unique("locus.export.wait");
        let held = ui.memory(|m| m.has_focus(id));
        let mut take = false;
        let mut give = false;
        match self.hand {
            Hand::Opening => {
                take = busy && ui.memory(|m| m.focused()).is_none();
                self.hand = if take { Hand::Waiting } else { Hand::Done };
            }
            Hand::Waiting if ui.input(|i| i.events.iter().any(acted)) => self.hand = Hand::Done,
            // An Enter pressed before it was ready must not press Export: wait
            // for a frame without one.
            Hand::Waiting
                if !busy && !ui.input(|i| i.key_down(Key::Enter) || i.key_pressed(Key::Enter)) =>
            {
                self.hand = Hand::Done;
                give = held;
            }
            Hand::Waiting | Hand::Done => {}
        }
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
            ui.ctx().accesskit_node_builder(id, |n| n.set_label(text));
        }
        r
    })
}

/// The person has done something since the window opened, so the keyboard
/// stays where they have it. Enter does nothing while waiting, and Esc closes.
fn acted(event: &Event) -> bool {
    match event {
        Event::Key {
            key, pressed: true, ..
        } => !matches!(key, Key::Enter | Key::Escape),
        Event::PointerButton { pressed: true, .. }
        | Event::Text(_)
        | Event::Paste(_)
        | Event::Touch { .. }
        | Event::AccessKitActionRequest(_) => true,
        _ => false,
    }
}

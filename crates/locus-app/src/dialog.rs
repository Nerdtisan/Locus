// SPDX-License-Identifier: AGPL-3.0-or-later
//! Dialogs as real OS windows (owner request, M5; design §2.2).
//!
//! The owner wants every window movable outside the app: on the desktop a
//! dialog is an egui immediate viewport, i.e. its own OS window that can go
//! to another monitor. The web has one window, so there (and wherever
//! eframe embeds viewports) it falls back to an in-app [`egui::Window`].
//!
//! **Short messages and questions are the exception** (owner, 2026-12-22):
//! a dialog that is only text and buttons is made with [`Dialog::short`] and
//! is drawn inside Locus, as a modal on every system. eframe gives only the
//! main window an accessibility tree, so a screen reader can't read any
//! secondary window (#642); a message must be heard. Forms keep their own
//! window. See [`Dialog::short`] for what a short dialog does.
//!
//! [`Dialog`] mirrors the `egui::Window` builder calls the app uses, so a
//! call site changes only its constructor.
//!
//! Size (#361): a fixed-size dialog fits its content. A resizable one opens
//! at its default size (a roomy [`RESIZABLE_SIZE`] unless the call site
//! gives one), and on the desktop at the size the user last left it, kept
//! in egui's persisted memory per dialog title. On the web the in-app
//! window keeps its size the same way. Stored sizes are bounded.

use egui::{
    Align, Align2, Context, Event, Id, Key, Layout, Modifiers, Pos2, RichText, Ui, Vec2,
    ViewportBuilder, ViewportCommand, ViewportId, vec2,
};

/// Margin between the content and the OS window edge, in points.
const MARGIN: f32 = 8.0;
/// A fixed-size dialog's starting size; it then fits its content.
const DEFAULT_SIZE: Vec2 = Vec2::new(360.0, 160.0);
/// A resizable dialog's size when the call site gives none: room for a
/// list or a form without the user resizing first (#361).
const RESIZABLE_SIZE: Vec2 = Vec2::new(560.0, 420.0);
const MIN_SIZE: Vec2 = Vec2::new(200.0, 80.0);
/// Largest remembered size (stored data is untrusted).
const MAX_SIZE: Vec2 = Vec2::new(4000.0, 3000.0);

pub struct Dialog<'open> {
    title: String,
    open: Option<&'open mut bool>,
    resizable: bool,
    collapsible: bool,
    anchor: Option<(Align2, Vec2)>,
    default_size: Option<Vec2>,
    min_size: Vec2,
    front: bool,
    short: bool,
    /// Where it opens: see [`Dialog::beside`].
    beside: Option<egui::Rect>,
}

impl<'open> Dialog<'open> {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            open: None,
            resizable: true,
            collapsible: true,
            anchor: None,
            default_size: None,
            min_size: MIN_SIZE,
            front: false,
            short: false,
            beside: None,
        }
    }

    /// A message or question that is only text and buttons, drawn inside
    /// Locus as a modal, on every system (owner, 2026-12-22: screen readers
    /// can't read a second window). Use it for every such dialog, so a new
    /// one is read aloud by default.
    ///
    /// - Really modal: the app behind takes no clicks, shortcuts or key
    ///   presses, and Tab stays inside it. Esc cancels.
    /// - It is a dialog to a screen reader, named by its title.
    /// - The keyboard starts on the safe button (see [`footer`]) and goes
    ///   back to where it was when the dialog closes.
    /// - Put the text in [`body`], which scrolls, so the buttons stay in view.
    /// - It opens over any form window by bringing Locus to the front. When
    ///   Locus isn't the program in use (minimised, or behind another) it
    ///   only flashes the taskbar button: the foreground is never taken from
    ///   the user, which matters for the MCP prompts (SPEC §16.4). The one
    ///   exception is [`Dialog::front`], for what the user just asked for.
    pub fn short(mut self) -> Self {
        self.short = true;
        self.resizable = false;
        self.collapsible = false;
        self
    }

    /// A close button that clears `open`; without it the dialog closes only
    /// through its own buttons.
    pub fn open(mut self, open: &'open mut bool) -> Self {
        self.open = Some(open);
        self
    }

    pub fn resizable(mut self, resizable: bool) -> Self {
        self.resizable = resizable;
        self
    }

    pub fn collapsible(mut self, collapsible: bool) -> Self {
        self.collapsible = collapsible;
        self
    }

    /// Where the in-app window sits. An OS window opens centred on the
    /// main window instead.
    pub fn anchor(mut self, align: Align2, offset: impl Into<Vec2>) -> Self {
        self.anchor = Some((align, offset.into()));
        self
    }

    /// The size with nothing given: roomy if resizable, else small (it
    /// fits its content).
    fn fallback_size(&self) -> Vec2 {
        if self.resizable {
            RESIZABLE_SIZE
        } else {
            DEFAULT_SIZE
        }
    }

    /// The size to open at.
    fn initial_size(&self) -> Vec2 {
        self.default_size.unwrap_or_else(|| self.fallback_size())
    }

    pub fn default_size(mut self, size: impl Into<Vec2>) -> Self {
        self.default_size = Some(size.into());
        self
    }

    /// The smallest it can be made (#559).
    pub fn min_size(mut self, size: impl Into<Vec2>) -> Self {
        self.min_size = size.into().max(MIN_SIZE);
        self
    }

    /// Bring it to the front, when `asked` (#712): pass true on the frame the
    /// user asks for it, whether it opens now or was open behind another
    /// window. Never for a window that opens by itself, which would take the
    /// focus from whatever program the user is in.
    pub fn front(mut self, asked: bool) -> Self {
        self.front = asked;
        self
    }

    /// Open beside `avoid`, in the main window's points, where the main
    /// window has room for it, so that it isn't covered. With no room it
    /// opens where it was last left.
    pub fn beside(mut self, avoid: egui::Rect) -> Self {
        self.beside = Some(avoid);
        self
    }

    /// Draw the dialog. `None` when it is closed or not drawn.
    pub fn show<R>(self, ctx: &Context, add: impl FnOnce(&mut Ui) -> R) -> Option<R> {
        if self.open.as_deref() == Some(&false) {
            return None;
        }
        if self.short {
            self.show_modal(ctx, add)
        } else if ctx.embed_viewports() {
            self.show_in_app(ctx, add)
        } else {
            self.show_os(ctx, add)
        }
    }

    fn show_in_app<R>(self, ctx: &Context, add: impl FnOnce(&mut Ui) -> R) -> Option<R> {
        let size = self.initial_size();
        // A fresh id (#361): windows sized before default sizes existed had
        // their cramped size stored under the bare title, which egui would
        // keep reusing. From here the user's own resize is what is kept.
        let id = Id::unique(("locus-dialog", self.title.as_str()));
        let mut w = egui::Window::new(self.title.as_str())
            .id(id)
            .resizable(self.resizable)
            .collapsible(self.collapsible);
        if let Some((a, o)) = self.anchor {
            w = w.anchor(a, o);
        }
        if self.resizable {
            // egui keeps a resized window's size (persisted with memory).
            w = w.default_size(size).min_size(self.min_size);
        } else {
            // A fixed dialog fits its content's height; its width is set,
            // or its text would wrap into a narrow column.
            w = w.default_width(size.x);
        }
        if let Some(open) = self.open {
            w = w.open(open);
        }
        let fill = self.resizable;
        let new = opening(ctx, ViewportId(id));
        note_moved(ctx, id, new || self.front);
        let shown = w.show(ctx, |ui| {
            crate::theme::esc_shuts_popups(ui.ctx());
            let held = ui.memory(|m| m.focused()).is_some();
            let r = add(ui);
            take_keyboard(ui, held);
            // A resizable window would shrink to short content; fill it, so
            // it opens at its size and then follows the user's (#361).
            if fill {
                ui.allocate_space(ui.available_size());
            }
            r
        });
        if self.front
            && let Some(s) = &shown
        {
            ctx.move_to_top(s.response.layer_id);
        }
        shown.and_then(|r| r.inner)
    }

    fn show_modal<R>(self, ctx: &Context, add: impl FnOnce(&mut Ui) -> R) -> Option<R> {
        let id = Id::unique(("locus-modal", self.title.as_str()));
        let opening = modal_opening(ctx, id);
        if opening {
            modal_opened(ctx, self.front);
        } else if self.front {
            ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Focus);
        }
        // A greyed window took the focus: the message takes it back, with the
        // keyboard on its safe button again (see `block_behind_modal`).
        let refocus = ctx
            .data_mut(|d| d.remove_temp::<bool>(Id::unique(REFOCUS)))
            .unwrap_or(false);
        // Nor may a control behind keep it as the message opens: it would
        // lose it a frame later, after the safe button had been passed by.
        if opening || refocus {
            ctx.memory_mut(|m| {
                if let Some(f) = m.focused() {
                    m.surrender_focus(f);
                }
            });
        }
        // This frame's keys were held back from the app behind; this window
        // reads them, then they are held back again.
        give_keys(ctx);
        note_moved(ctx, id, opening || refocus);
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique(MODAL_OPENING), opening || refocus);
            d.insert_temp(Id::unique(IN_MODAL), true);
            *d.get_temp_mut_or_insert_with(Id::unique(MODALS), || 0u32) += 1;
        });
        let width = MODAL_WIDTH.min((ctx.content_rect().width() - 40.0).max(MIN_SIZE.x));
        let title = self.title;
        let out = egui::Modal::new(id).show(ctx, |ui| {
            ui.set_width(width);
            let node = ui.unique_id();
            ui.ctx().accesskit_node_builder(node, |n| {
                n.set_role(egui::accesskit::Role::Dialog);
                n.set_label(title.as_str());
            });
            ui.label(RichText::new(title.as_str()).strong());
            ui.add_space(2.0);
            crate::theme::esc_shuts_popups(ui.ctx());
            add(ui)
        });
        ctx.data_mut(|d| {
            d.remove_temp::<bool>(Id::unique(MODAL_OPENING));
            d.remove_temp::<bool>(Id::unique(IN_MODAL));
        });
        keep_keys(ctx);
        Some(out.inner)
    }

    fn show_os<R>(self, ctx: &Context, add: impl FnOnce(&mut Ui) -> R) -> Option<R> {
        let id = ViewportId::from_hash_of(("locus-dialog", &self.title));
        // The size the user last left a resizable dialog at (#361).
        let size_key = Id::unique(id).with("size");
        let remembered = if self.resizable {
            ctx.data_mut(|d| d.get_persisted::<Vec2>(size_key))
        } else {
            None
        };
        // Fixed for as long as the window is open: a builder that changes
        // makes egui resize (or move) the window every frame. However it was
        // shut, opening it again works both out afresh (#912).
        let open_key = Id::unique(id).with("open-size");
        let pos_key = Id::unique(id).with("pos");
        let hidden = opening(ctx, id);
        if hidden {
            ctx.data_mut(|d| {
                d.remove::<Pos2>(pos_key);
                d.remove::<Vec2>(open_key);
            });
        }
        let default = self.initial_size();
        let size = ctx.data_mut(|d| {
            *d.get_temp_mut_or_insert_with(open_key, || {
                opening_size(default, remembered).max(self.min_size)
            })
        });
        // Centred on the main window when it opens; remembered so
        // the builder doesn't change (which would move the window) while
        // the main window moves.
        let (main, frame) = ctx.input(|i| (i.viewport().inner_rect, i.viewport().outer_rect));
        // Where it was last left, from the main window's corner.
        let left_key = Id::unique(id).with("left");
        let avoid = self.beside;
        let pos = ctx.data_mut(|d| {
            let left = d.get_persisted::<Vec2>(left_key);
            *d.get_temp_mut_or_insert_with(pos_key, || {
                main.map_or(Pos2::new(200.0, 200.0), |r| {
                    let frame = frame.unwrap_or(r);
                    match avoid {
                        None => opening_place(r, frame, size),
                        Some(avoid) => beside(r, avoid.translate(r.min.to_vec2()), size)
                            .unwrap_or_else(|| reopening_place(r, frame, size, left)),
                    }
                })
            })
        });
        if self.front {
            ask_front(ctx, id);
            expect_window(ctx, id);
        }
        let builder = ViewportBuilder::default()
            .with_visible(!hidden)
            .with_title(self.title.clone())
            .with_position(pos)
            .with_inner_size(size)
            .with_min_inner_size(self.min_size)
            .with_resizable(self.resizable)
            .with_close_button(self.open.is_some())
            .with_minimize_button(false);
        let fit = !self.resizable;
        let remember = self.resizable;
        // Asked for again, it starts over as if it had just opened (#847).
        let afresh = hidden || self.front;
        let mut add = Some(add);
        let (out, closed) = ctx.show_viewport_immediate(id, builder, |ui, _class| {
            note_focus(ui.ctx());
            note_dialog(ui.ctx());
            come_to_front(ui.ctx(), id, hidden);
            // A window that was closed still remembers where its keyboard
            // was, Cancel say: it opens as it did the first time (#847).
            if hidden && let Some(was) = ui.memory(|m| m.focused()) {
                ui.memory_mut(|m| m.surrender_focus(was));
            }
            note_moved(ui.ctx(), Id::unique(id), afresh);
            arrived(ui, id, hidden);
            let inner = egui::CentralPanel::default_margins().show(ui, |ui| {
                block_behind_modal(ui);
                let held = ui.memory(|m| m.focused()).is_some();
                crate::theme::esc_shuts_popups(ui.ctx());
                // In a scope of its own: the panel's rect is never smaller
                // than the window, so only this tells how tall the content
                // is now, and the window can shrink (#898).
                let shown = ui.scope(|ui| add.take().map(|f| f(ui)));
                take_keyboard(ui, held);
                let used = vec2(ui.min_rect().right(), shown.response.rect.bottom());
                (shown.inner, used)
            });
            let (r, used) = inner.inner;
            // A fixed-size dialog fits its content, as an egui::Window would.
            if fit {
                let want = (used + Vec2::splat(MARGIN)).max(MIN_SIZE);
                let have = ui.input(|i| i.viewport().inner_rect.map(|r| r.size()));
                if let Some(have) = have
                    && (have - want).length() > 1.0
                {
                    let id = ui.ctx().viewport_id();
                    ui.ctx()
                        .send_viewport_cmd_to(id, ViewportCommand::InnerSize(want));
                    // Growing near the bottom of the screen moves it up
                    // (#989).
                    let up = ui.input(|i| {
                        let v = i.viewport();
                        let (outer, screen) = (v.outer_rect?, v.monitor_size?);
                        let tall = want.y + outer.height() - have.y;
                        let floor = frame?.min.y;
                        (want.y > have.y)
                            .then(|| moved_up(outer.min.y, tall, screen.y, floor))
                            .flatten()
                            .map(|y| Pos2::new(outer.min.x, y))
                    });
                    if let Some(at) = up {
                        ui.ctx()
                            .send_viewport_cmd_to(id, ViewportCommand::OuterPosition(at));
                    }
                }
            }
            if avoid.is_some()
                && !hidden
                && let Some(frame) = frame
                && let Some(at) = ui.input(|i| i.viewport().outer_rect.map(|r| r.min))
            {
                ui.ctx()
                    .data_mut(|d| d.insert_persisted(left_key, at - frame.min));
            }
            if remember && let Some(now) = ui.input(|i| i.viewport().inner_rect.map(|r| r.size())) {
                ui.ctx().data_mut(|d| d.insert_persisted(size_key, now));
            }
            (r, ui.input(|i| i.viewport().close_requested()))
        });
        if closed && let Some(open) = self.open {
            *open = false;
        }
        out
    }
}

/// Whether the person has moved since the dialog being drawn opened.
const ACTED_NOW: &str = "locus-dialog-acted";

/// Something the person did: the keyboard stays where they have it from then
/// on. Enter and Esc move nothing, and nor does Shift, Ctrl, Alt or AltGr
/// on its own (#854): Windows is sent an Alt press by winit to bring a window
/// forward, which no person made.
fn moved(event: &Event) -> bool {
    match event {
        Event::Key {
            key, pressed: true, ..
        } => !matches!(
            key,
            Key::Enter
                | Key::Escape
                | Key::ShiftLeft
                | Key::ShiftRight
                | Key::ControlLeft
                | Key::ControlRight
                | Key::AltLeft
                | Key::AltRight
        ),
        Event::PointerButton { pressed: true, .. }
        | Event::Text(_)
        | Event::Paste(_)
        | Event::Touch { .. }
        | Event::AccessKitActionRequest(_) => true,
        _ => false,
    }
}

/// Call before drawing a dialog's content, inside its window. `afresh`
/// forgets what the person did before.
fn note_moved(ctx: &Context, dialog: Id, afresh: bool) {
    let key = dialog.with("locus-acted");
    let acted = !afresh
        && (ctx.data_mut(|d| d.get_temp::<bool>(key)) == Some(true)
            || ctx.input(|i| i.events.iter().any(moved)));
    ctx.data_mut(|d| {
        d.insert_temp(key, acted);
        d.insert_temp(Id::unique(ACTED_NOW), acted);
        d.insert_temp(Id::unique(ACTED_KEY), key);
    });
}

/// Which dialog [`ACTED_NOW`] is about.
const ACTED_KEY: &str = "locus-dialog-acted-key";

/// The program has taken the control the person was on: the keyboard is
/// the dialog's to place again (#847).
fn taken_away(ctx: &Context) {
    ctx.data_mut(|d| {
        if let Some(key) = d.get_temp::<Id>(Id::unique(ACTED_KEY)) {
            d.insert_temp(key, false);
        }
    });
    ctx.request_repaint();
}

/// `None` until a dialog has been drawn.
pub(crate) fn acted_here(ui: &Ui) -> Option<bool> {
    ui.data(|d| d.get_temp::<bool>(Id::unique(ACTED_NOW)))
}

/// Gives `r` the keyboard, and asks for a frame to see that it stayed.
fn give(r: &egui::Response) {
    if r.enabled() {
        r.request_focus();
        r.ctx.request_repaint();
    }
}

/// While the person hasn't moved, a dialog in which nothing has the keyboard
/// gives it to its first control (#847): however it was lost, it doesn't
/// stay lost. A dialog with a safe button has put it there already.
/// `held` says something had it before the content was drawn: if it has gone
/// since, what is drawn above it gets the next pass to take it first.
fn take_keyboard(ui: &Ui, held: bool) {
    let ctx = ui.ctx();
    if acted_here(ui) == Some(false)
        && ui.is_visible()
        && !modal_open(ctx)
        && !question_drawn(ctx)
        && !ui.input(|i| i.key_down(Key::Enter))
        && ctx.memory(|m| m.focused()).is_none()
    {
        if held {
            ctx.request_repaint();
            return;
        }
        // Of what was just drawn in it: not a title bar's buttons.
        let (layer, area) = (ui.layer_id(), ui.min_rect());
        let first = ctx.viewport(|v| {
            let mut drawn = v.this_pass.widgets.get_layer(layer);
            drawn
                .find(|w| w.enabled && w.sense.is_focusable() && area.intersects(w.rect))
                .map(|w| w.id)
        });
        let Some(first) = first else {
            return;
        };
        ctx.memory_mut(|m| m.request_focus(first));
        ctx.request_repaint();
    }
}

/// What the user answered in a dialog's footer or with a key (#517).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    Confirm,
    Cancel,
}

/// What confirming does, which decides what Enter does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Confirm {
    /// Enter confirms.
    Primary,
    /// It destroys something: Enter cancels, and it takes a click.
    Destructive,
}

/// Enter or Esc, while no field or button has the keyboard: Enter confirms a
/// [`Confirm::Primary`] action that can run and cancels a destructive one,
/// Esc always cancels. The key is used up.
pub(crate) fn keys(ui: &Ui, kind: Confirm, can: bool) -> Option<Answer> {
    // In a modal the keyboard is on one of its buttons from the start, so
    // Esc can't wait for nothing to be focused. Enter then presses the
    // focused button itself.
    let in_modal = ui.data(|d| d.get_temp::<bool>(Id::unique(IN_MODAL))) == Some(true);
    if in_modal {
        return ui
            .input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
            .then_some(Answer::Cancel);
    }
    if ui.memory(|m| m.focused()).is_some() {
        return None;
    }
    // #857: a number box gives up the keyboard on Enter and leaves the key
    // behind. Whoever held it when this pass began had it for their own.
    let held = crate::theme::held_before_keys(ui.ctx());
    ui.input_mut(|i| {
        if i.consume_key(Modifiers::NONE, Key::Escape) {
            return Some(Answer::Cancel);
        }
        if !i.consume_key(Modifiers::NONE, Key::Enter) || held {
            return None;
        }
        match kind {
            Confirm::Destructive => Some(Answer::Cancel),
            Confirm::Primary => can.then_some(Answer::Confirm),
        }
    })
}

/// For a window with nothing to confirm: true when Esc asks to close it.
pub(crate) fn closes(ui: &Ui) -> bool {
    keys(ui, Confirm::Primary, false) == Some(Answer::Cancel)
}

fn hand_key() -> Id {
    Id::unique("locus.dialog.hand-over")
}

/// The next [`footer`] takes the keyboard to the button the dialog would have
/// opened on: for a window that had to wait before it could say which (#844).
pub(crate) fn hand_to_footer(ui: &Ui) {
    ui.data_mut(|d| d.insert_temp(hand_key(), true));
}

/// A dialog's buttons, at the right: `cancel`, then `confirm`, filled with
/// the accent when it is the safe primary action. `ok` is `Err(why)` while it
/// can't run yet, shown on hover. Reads [`keys`] too.
pub(crate) fn footer(
    ui: &mut Ui,
    confirm: &str,
    cancel: &str,
    kind: Confirm,
    ok: Result<(), &str>,
) -> Option<Answer> {
    footer_beside(ui, "", confirm, cancel, kind, ok)
}

/// [`footer`] with `beside` at the left of the buttons' row (#906). Not for a
/// destructive confirm, whose buttons are pushed across by hand.
pub(crate) fn footer_beside(
    ui: &mut Ui,
    beside: &str,
    confirm: &str,
    cancel: &str,
    kind: Confirm,
    ok: Result<(), &str>,
) -> Option<Answer> {
    let mut answer = keys(ui, kind, ok.is_ok());
    let said = ui.data(|d| d.get_temp::<String>(message_key(ui)));
    let opens = opens_here(ui);
    // In a dialog, on any pass while the person hasn't moved (#847).
    let claims = match acted_here(ui) {
        Some(acted) => !acted && ui.is_visible() && !ui.input(|i| i.key_down(Key::Enter)),
        None => opens,
    };
    // Kept while this is a pass that only measures: a button that isn't
    // shown can't hold the keyboard (#847).
    let handed =
        ui.is_visible() && ui.data_mut(|d| d.remove_temp::<bool>(hand_key())) == Some(true);
    // Asked before the buttons are drawn: a button that has just been
    // disabled loses the keyboard here, and whatever is drawn above gets the
    // next pass to take it first.
    let nobody = ui.memory(|m| m.focused()).is_none();
    ui.separator();
    // One row high, or the right-to-left layout takes the height left. With
    // something beside the buttons, two lines high whatever it says, so a
    // longer message moves no button (#906).
    let lines = if beside.is_empty() {
        0.0
    } else {
        2.0 * ui.text_style_height(&egui::TextStyle::Body)
    };
    let row = vec2(
        ui.available_width(),
        ui.spacing().interact_size.y.max(lines),
    );
    let safe_confirm = kind == Confirm::Primary && ok.is_ok();
    let confirm_button = |ui: &mut Ui, answer: &mut Option<Answer>| {
        let t = crate::theme::tokens(ui);
        let button = match kind {
            Confirm::Primary => {
                egui::Button::new(RichText::new(confirm).color(t.accent_ink)).fill(t.accent)
            }
            Confirm::Destructive => egui::Button::new(confirm),
        };
        let r = ui.add_enabled(ok.is_ok(), button);
        // Disabled with the keyboard on it: that wasn't the person's doing.
        if ok.is_err() && r.lost_focus() {
            taken_away(ui.ctx());
        }
        // A screen reader reads a focused button with its description, so the
        // message is heard with the button the dialog opens on (#642).
        if let Some(said) = &said {
            ui.ctx()
                .accesskit_node_builder(r.id, |n| n.set_description(said.as_str()));
        }
        // The safe button has the keyboard when the dialog opens, unless a
        // field already took it (#642). A destructive confirm is not it.
        if safe_confirm && (handed || claims && nobody) {
            give(&r);
        }
        match ok {
            Ok(()) if r.clicked() => *answer = Some(Answer::Confirm),
            Ok(()) => {}
            Err(why) => {
                r.on_disabled_hover_text(why);
            }
        }
    };
    let cancel_button = |ui: &mut Ui, answer: &mut Option<Answer>| {
        if cancel.is_empty() {
            return;
        }
        let c = ui.button(cancel);
        if !safe_confirm && (handed || claims && nobody) {
            give(&c);
        }
        // It was lost on this pass: look again on the next.
        if claims && c.enabled() && ui.memory(|m| m.focused()).is_none() {
            c.ctx.request_repaint();
        }
        if c.clicked() {
            *answer = Some(Answer::Cancel);
        }
    };
    // Tab goes in the order the buttons are drawn, and from nowhere to the
    // first. Where confirming changes something, that must be Cancel (#854),
    // so those draw left to right, pushed to the right by hand.
    if kind == Confirm::Destructive && !cancel.is_empty() {
        let wide = |ui: &Ui, text: &str| {
            let galley = egui::WidgetText::from(text).into_galley(
                ui,
                Some(egui::TextWrapMode::Extend),
                f32::INFINITY,
                egui::TextStyle::Button,
            );
            galley.size().x + 2.0 * ui.spacing().button_padding.x
        };
        ui.allocate_ui_with_layout(row, Layout::left_to_right(Align::Center), |ui| {
            let gap = ui.spacing().item_spacing.x;
            let used = wide(ui, cancel) + gap + wide(ui, confirm);
            ui.add_space((ui.available_width() - used).max(0.0));
            cancel_button(ui, &mut answer);
            confirm_button(ui, &mut answer);
        });
    } else {
        ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
            confirm_button(ui, &mut answer);
            cancel_button(ui, &mut answer);
            if !beside.is_empty() {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let mut said = egui::text::LayoutJob::single_section(
                        beside.to_owned(),
                        egui::TextFormat::simple(
                            egui::TextStyle::Body.resolve(ui.style()),
                            ui.visuals().text_color(),
                        ),
                    );
                    // Cut off past that, with the whole of it on hover.
                    said.wrap.max_rows = 2;
                    ui.add(egui::Label::new(said).wrap());
                });
            }
        });
    }
    answer
}

/// The frame to give the safe button the keyboard: a modal knows it itself,
/// an OS window is told by its footer's own history.
fn opens_here(ui: &Ui) -> bool {
    ui.data(|d| d.get_temp::<bool>(Id::unique(MODAL_OPENING)))
        .unwrap_or_else(|| opens_now(ui))
}

/// Gives `r` the keyboard on the frame a dialog opens, if nothing has it:
/// for a dialog with buttons of its own, where [`footer`] can't (the
/// Unsaved changes dialog puts it on Cancel).
pub(crate) fn focus_when_opens(ui: &Ui, r: &egui::Response) {
    if opens_here(ui) && ui.memory(|m| m.focused()).is_none() {
        r.request_focus();
    }
}

/// A dialog's text, which scrolls when it is long, so the buttons below
/// stay in view even in a small window (#642). The buttons go outside it.
pub(crate) fn body<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let most = (ui.ctx().content_rect().height() * 0.6).max(80.0);
    egui::ScrollArea::vertical()
        .max_height(most)
        .auto_shrink([false, true])
        .show(ui, |ui| crate::theme::follow_focus_in(ui, add))
        .inner
}

fn message_key(ui: &Ui) -> Id {
    ui.scope_id().with("locus-dialog-message")
}

fn opened_key(ui: &Ui) -> Id {
    ui.scope_id().with("locus-dialog-seen")
}

/// The pass being drawn, as the main window counts them. A window's own
/// count starts again from nothing once it has been closed, so a number kept
/// from the last time it was open can't be compared with it (#847): ask
/// this wherever something is "seen since the last pass".
pub(crate) fn pass_nr(ctx: &Context) -> u64 {
    ctx.cumulative_pass_nr_for(ViewportId::ROOT)
}

/// True on the first frame this dialog's footer is drawn since it last was
/// closed: the frame to give its safe button the keyboard. Keyed by the
/// dialog's own id and the pass counter, so reopening counts as opening.
fn opens_now(ui: &Ui) -> bool {
    // A pass that only measures shows no button to hold the keyboard: the
    // window opens on the first one that does (#847).
    if !ui.is_visible() {
        return false;
    }
    let now = pass_nr(ui.ctx());
    let last = ui.ctx().data_mut(|d| {
        let last = d.get_temp::<u64>(opened_key(ui));
        d.insert_temp(opened_key(ui), now);
        last
    });
    first_pass(last, now)
}

/// A dialog's message: shown as a label, and said at once by a screen
/// reader when the dialog opens (an assertive live region), then again with
/// the focused button's description (#642). Use it for a dialog that only
/// tells the user something; the footer reads it back.
pub(crate) fn message(ui: &mut Ui, text: impl Into<String>) -> egui::Response {
    let text = text.into();
    let r = ui.label(text.as_str());
    crate::theme::say_live(
        ui.ctx(),
        r.id,
        text.clone(),
        egui::accesskit::Live::Assertive,
    );
    ui.data_mut(|d| d.insert_temp(message_key(ui), text));
    r
}

/// The user asked for the OS window `id`: [`come_to_front`] brings it to the
/// front when it is next drawn (#712).
pub(crate) fn ask_front(ctx: &Context, id: ViewportId) {
    ctx.data_mut(|d| {
        d.insert_temp(Id::unique(id).with("front"), true);
        d.insert_temp(Id::unique(ASKED_FRONT), true);
    });
}

/// Call inside the OS window `id`: takes the focus, once, if the user asked
/// for the window. A window can't take it while `hidden` (the frame it
/// opens, see [`opening`]), so then it does on the next frame.
pub(crate) fn come_to_front(ctx: &Context, id: ViewportId, hidden: bool) {
    let key = Id::unique(id).with("front");
    if !hidden && ctx.data_mut(|d| d.remove_temp::<bool>(key)).is_some() {
        ctx.data_mut(|d| d.insert_temp(Id::unique(ASKED_FRONT), true));
        ctx.send_viewport_cmd_to(id, ViewportCommand::Focus);
    }
}

/// A window the person has asked for, which may not have the keyboard yet
/// (#854). Until it does, what is typed still reaches the main window.
#[derive(Clone, Copy)]
struct Coming {
    /// The window, once it has been drawn.
    id: Option<ViewportId>,
    /// When it was asked for.
    since: f64,
    /// The last pass that asked for it or drew it.
    pass: u64,
    /// Esc was pressed, and is owed to it.
    esc: bool,
}

const COMING: &str = "locus-window-coming";

/// How long a window is waited for: if Windows hasn't given it the focus by
/// then it isn't going to, and the keys are the drawing's again.
const COMING_LIMIT: f64 = 2.0;

fn coming(ctx: &Context) -> Option<Coming> {
    ctx.data_mut(|d| d.get_temp(Id::unique(COMING)))
}

fn set_coming(ctx: &Context, to: Option<Coming>) {
    ctx.data_mut(|d| match to {
        Some(c) => {
            d.insert_temp(Id::unique(COMING), c);
        }
        None => d.remove::<Coming>(Id::unique(COMING)),
    });
}

/// Call in the main window on the pass the person asks for a window of its
/// own: the keys are that window's from here (#854). Nothing to do where
/// windows are drawn inside the main one, as on the web.
pub(crate) fn window_coming(ctx: &Context) {
    if ctx.embed_viewports() {
        return;
    }
    let now = Coming {
        id: None,
        since: ctx.input(|i| i.time),
        pass: pass_nr(ctx),
        esc: false,
    };
    set_coming(ctx, Some(now));
    take_keys_for_it(ctx);
}

/// Call first in the main window's frame: while a window asked for doesn't
/// have the keyboard yet, nothing typed reaches the drawing, and Esc is kept
/// for that window (#854). The wait ends when the window has the focus or
/// isn't drawn, after [`COMING_LIMIT`], when a question opens, or when the
/// person clicks in the main window.
pub(crate) fn hold_for_new_window(ctx: &Context) {
    let Some(c) = coming(ctx) else {
        return;
    };
    let clicked = ctx.input(|i| {
        i.events
            .iter()
            .any(|e| matches!(e, Event::PointerButton { pressed: true, .. }))
    });
    let over = ctx.input(|i| i.time) - c.since > COMING_LIMIT
        || pass_nr(ctx) > c.pass.saturating_add(1)
        || modal_open(ctx)
        || clicked;
    if over {
        set_coming(ctx, None);
    } else {
        take_keys_for_it(ctx);
    }
}

fn take_keys_for_it(ctx: &Context) {
    let Some(mut c) = coming(ctx) else {
        return;
    };
    ctx.input_mut(|i| {
        c.esc |= i.events.iter().any(|e| {
            matches!(
                e,
                Event::Key {
                    key: Key::Escape,
                    pressed: true,
                    ..
                }
            )
        });
        i.events.retain(|e| !is_key_event(e));
    });
    set_coming(ctx, Some(c));
}

/// The window `id` has been asked for and is being shown.
fn expect_window(ctx: &Context, id: ViewportId) {
    if coming(ctx).is_none_or(|c| c.id.is_some_and(|i| i != id)) {
        window_coming(ctx);
    }
    if let Some(mut c) = coming(ctx) {
        c.id = Some(id);
        set_coming(ctx, Some(c));
        take_keys_for_it(ctx);
    }
}

/// Call inside the OS window `id`, before its content: ends the wait once it
/// has the focus, and hands it the Esc pressed meanwhile.
fn arrived(ui: &Ui, id: ViewportId, hidden: bool) {
    let ctx = ui.ctx();
    let Some(mut c) = coming(ctx).filter(|c| c.id == Some(id)) else {
        return;
    };
    c.pass = pass_nr(ctx);
    if c.esc && !hidden {
        // As egui does with a real Esc before the window reads it.
        ctx.memory_mut(|m| {
            if let Some(f) = m.focused() {
                m.surrender_focus(f);
            }
        });
        ctx.input_mut(|i| {
            i.events.push(Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            });
        });
        set_coming(ctx, None);
    } else if !c.esc && !hidden && ctx.input(|i| i.focused) {
        set_coming(ctx, None);
    } else {
        ctx.request_repaint();
        set_coming(ctx, Some(c));
    }
}

/// Width of a short dialog, in points.
const MODAL_WIDTH: f32 = 420.0;
const MODAL_OPENING: &str = "locus-modal-opening";
const IN_MODAL: &str = "locus-in-modal";
const MODALS: &str = "locus-modals-drawn";
const WAITING: &str = "locus-question-waiting";
const MODAL_LAST: &str = "locus-modals-last-frame";
const MODAL_KEYS: &str = "locus-modal-held-keys";
const BEFORE: &str = "locus-focus-before-modal";
const APP_WAS_FOCUSED: &str = "locus-app-was-focused";
const REFOCUS: &str = "locus-modal-refocus";

/// True on the first pass a modal is drawn since it last closed.
fn modal_opening(ctx: &Context, id: Id) -> bool {
    let key = id.with("last-pass");
    let now = pass_nr(ctx);
    let last = ctx.data_mut(|d| {
        let last = d.get_temp::<u64>(key);
        d.insert_temp(key, now);
        last
    });
    first_pass(last, now)
}

/// A modal opens: remember what had the keyboard, and make sure the user
/// sees it. `front` is the user's own act (closing Locus from the taskbar
/// while it is minimised): Locus comes up and takes the focus. Otherwise,
/// when the user is in Locus (maybe in a form's window) the main window
/// comes up over it, so the modal isn't hidden behind the form; and when
/// Locus isn't the program in use only its taskbar button flashes.
fn modal_opened(ctx: &Context, front: bool) {
    let before = ctx.memory(|m| m.focused());
    ctx.data_mut(|d| d.insert_temp(Id::unique(BEFORE), before));
    // The window in use: opening this brings the main one over it. A message
    // following another keeps the first one's window.
    let remembered = ctx.data_mut(|d| d.get_temp::<ViewportId>(Id::unique(BACK_TO)).is_some());
    if !modal_open(ctx) && !remembered {
        let in_use = ctx.data_mut(|d| {
            d.get_temp::<ViewportId>(Id::unique(FOCUS))
                .or_else(|| d.get_temp::<ViewportId>(Id::unique(IN_USE)))
        });
        if let Some(id) = in_use {
            ctx.data_mut(|d| d.insert_temp(Id::unique(BACK_TO), id));
        }
    }
    let in_locus = ctx
        .data_mut(|d| d.get_temp::<bool>(Id::unique(APP_WAS_FOCUSED)))
        .unwrap_or(true);
    if front {
        ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Focus);
    } else if in_locus {
        ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Focus);
    } else {
        ctx.send_viewport_cmd_to(
            ViewportId::ROOT,
            ViewportCommand::RequestUserAttention(egui::UserAttentionType::Critical),
        );
    }
}

/// Call first in the content of any other Locus window (a form, a floated
/// pane): while a short dialog is open in the main window, nothing in this
/// window can be pressed or typed into, so nobody can press Export again
/// behind its own error. Closing the window still works.
///
/// When this window *gains* the keyboard focus while the message is open
/// (the user clicked into it), the focus goes straight back to the main
/// window and the message's safe button: otherwise Esc and Enter would go
/// to a window that can't use them, and the message could only be closed
/// with the mouse. Only on the frame the focus arrives, so it doesn't fight
/// a user who is in another program (that window isn't focused then).
pub(crate) fn block_behind_modal(ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    let key = Id::unique(ui.ctx().viewport_id()).with("had-focus");
    let focused = ctx.input(|i| i.focused);
    let had = ctx.data_mut(|d| d.get_temp::<bool>(key)).unwrap_or(false);
    ctx.data_mut(|d| d.insert_temp(key, focused));
    if modal_open(&ctx) || question_drawn(&ctx) {
        if focused && !had {
            ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Focus);
            ctx.data_mut(|d| d.insert_temp(Id::unique(REFOCUS), true));
            ctx.request_repaint_of(ViewportId::ROOT);
        }
        ui.disable();
        keep_keys(&ctx);
    }
}

/// Is a modal dialog open (as of the last frame)? The app behind it takes
/// no shortcuts.
pub(crate) fn modal_open(ctx: &Context) -> bool {
    ctx.data_mut(|d| d.get_temp::<u32>(Id::unique(MODAL_LAST)))
        .unwrap_or(0)
        > 0
}

/// A question has been drawn, or is about to be, on this pass.
fn question_drawn(ctx: &Context) -> bool {
    ctx.data_mut(|d| {
        d.get_temp::<u32>(Id::unique(MODALS)).unwrap_or(0) > 0
            || d.get_temp::<bool>(Id::unique(WAITING)) == Some(true)
    })
}

/// Which window's Inspector box has the keyboard, and what counts as the
/// Inspector around it.
fn box_id(viewport: egui::ViewportId) -> Id {
    Id::unique(("locus-inspector-box", viewport))
}

/// The Inspector on show, and the colour window opened from it.
#[derive(Clone, Copy)]
struct Inspector {
    pane: (egui::LayerId, egui::Rect),
    window: Option<(egui::LayerId, egui::Rect)>,
}

/// A box with the keyboard, and where a press leaves it for egui to deal
/// with: on the Inspector's pane or its colour window.
#[derive(Clone, Copy)]
struct Noted {
    id: Id,
    areas: [egui::Rect; 2],
}

const INSPECTING: &str = "locus-inspecting";
const LEAVING: &str = "locus-leaving-box";
const AREAS: &str = "locus-inspector-areas";
const FLOATING: &str = "locus-inspector-box-floating";

/// What was noted under `id`, which is then forgotten.
fn take<T: Clone + Send + Sync + 'static>(data: &mut egui::util::IdTypeMap, id: Id) -> Option<T> {
    let found = data.get_temp::<T>(id);
    data.remove::<T>(id);
    found
}

/// Call before the Inspector is drawn into `ui`; [`inspected`] after.
pub(crate) fn inspecting(ui: &egui::Ui) {
    let on = Inspector {
        pane: (ui.layer_id(), ui.clip_rect()),
        window: None,
    };
    ui.ctx()
        .data_mut(|d| d.insert_temp(Id::unique(INSPECTING), on));
}

/// Call with a colour window just drawn: the Inspector's, if it is the
/// Inspector that is drawing.
pub(crate) fn note_colour_window(window: &egui::Response) {
    let key = Id::unique(INSPECTING);
    window.ctx.data_mut(|d| {
        if let Some(mut on) = d.get_temp::<Inspector>(key) {
            on.window = Some((window.layer_id, window.rect));
            d.insert_temp(key, on);
        }
    });
}

/// The Inspector is drawn: a box in it that has the keyboard is remembered
/// for the next frame.
pub(crate) fn inspected(ctx: &Context) {
    let Some(on) = ctx.data_mut(|d| take::<Inspector>(d, Id::unique(INSPECTING))) else {
        return;
    };
    let areas = [on.pane.1, on.window.map_or(egui::Rect::NOTHING, |w| w.1)];
    let key = Id::unique((AREAS, ctx.viewport_id()));
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(key, (pass, areas)));
    let Some(id) = ctx.memory(|m| m.focused()) else {
        return;
    };
    let Some(r) = ctx.read_response(id) else {
        return;
    };
    let within = |(layer, rect): (egui::LayerId, egui::Rect)| {
        r.layer_id == layer && rect.intersects(r.interact_rect)
    };
    if within(on.pane) || on.window.is_some_and(within) {
        let noted = Noted { id, areas };
        let key = box_id(ctx.viewport_id());
        ctx.data_mut(|d| d.insert_temp(key, noted));
        if ctx.viewport_id() != egui::ViewportId::ROOT {
            let pass = ctx.cumulative_pass_nr_for(egui::ViewportId::ROOT);
            ctx.data_mut(|d| d.insert_temp(Id::unique(FLOATING), pass));
        }
    }
}

/// Where the primary button goes down in `events`, if outside both `areas`.
fn pressed_away(events: &[egui::Event], areas: [egui::Rect; 2]) -> Option<usize> {
    events.iter().position(|e| {
        matches!(
            e,
            egui::Event::PointerButton {
                button: egui::PointerButton::Primary,
                pressed: true,
                pos,
                ..
            } if !areas.iter().any(|a| a.contains(*pos))
        )
    })
}

/// A typed edit is applied to what it was typed for (#1070), and before
/// whatever is done next. An Inspector box takes its text only while it is
/// drawn, and what a press elsewhere starts (a click, a handle's drag) may
/// read the drawing at once. So such a press is held back a frame
/// ([`LeaveBox`]): the box is left and its value applied, then the press
/// arrives. Call in each window before its panes.
pub(crate) fn leave_inspector_box(ctx: &Context) {
    let key = Id::unique((LEAVING, ctx.viewport_id()));
    let leaving = ctx.data_mut(|d| take::<bool>(d, key)).is_some();
    if leaving {
        ctx.request_repaint();
    }
    let key = box_id(ctx.viewport_id());
    let Some(noted) = ctx.data_mut(|d| take::<Noted>(d, key)) else {
        return;
    };
    if leaving {
        ctx.memory_mut(|m| m.surrender_focus(noted.id));
    }
}

/// Whether this frame brings something done with no box in hand: a key, or a
/// press outside the Inspector. A value still held then (the keyboard is on a
/// square or a button) goes on first (#1070).
pub(crate) fn acts_outside_a_box(ctx: &Context) -> bool {
    if ctx.text_edit_focused() {
        return false;
    }
    let key = Id::unique((AREAS, ctx.viewport_id()));
    // Only where the last pass drew the Inspector: once it is in its own
    // window, its old place is the drawing's or another panel's (#1081).
    let last = ctx.cumulative_pass_nr().checked_sub(1);
    let areas = ctx
        .data(|d| d.get_temp::<(u64, [egui::Rect; 2])>(key))
        .filter(|(pass, _)| Some(*pass) == last)
        .map_or([egui::Rect::NOTHING; 2], |(_, areas)| areas);
    ctx.input(|i| {
        pressed_away(&i.events, areas).is_some()
            || i.events.iter().any(|e| {
                matches!(
                    e,
                    egui::Event::Key { pressed: true, .. }
                        | egui::Event::Cut
                        | egui::Event::Paste(_)
                )
            })
    })
}

/// A box in the Inspector's own window had the keyboard on the main window's
/// last pass.
fn floating_box(ctx: &Context) -> bool {
    let last = ctx
        .cumulative_pass_nr_for(egui::ViewportId::ROOT)
        .checked_sub(1);
    let pass = ctx.data(|d| d.get_temp::<u64>(Id::unique(FLOATING)));
    pass.is_some() && pass == last
}

/// Holds a press that leaves an Inspector box, with what follows it, for the
/// next frame.
#[derive(Default)]
pub(crate) struct LeaveBox {
    held: std::collections::HashMap<egui::ViewportId, Vec<egui::Event>>,
}

impl egui::plugin::Plugin for LeaveBox {
    fn debug_name(&self) -> &'static str {
        "locus-leave-box"
    }

    fn input_hook(&mut self, ctx: &Context, input: &mut egui::RawInput) {
        let viewport = input.viewport_id;
        if let Some(mut held) = self.held.remove(&viewport) {
            held.append(&mut input.events);
            input.events = held;
            return;
        }
        let areas = match ctx.data(|d| d.get_temp::<Noted>(box_id(viewport))) {
            Some(noted) => noted.areas,
            // A box in the Inspector's own window may still have text to
            // read, which it does on this pass (#1081). The press waits one
            // pass, whether or not that window is painted.
            None if viewport == egui::ViewportId::ROOT && floating_box(ctx) => {
                [egui::Rect::NOTHING; 2]
            }
            None => return,
        };
        if let Some(press) = pressed_away(&input.events, areas) {
            self.held.insert(viewport, input.events.split_off(press));
            ctx.data_mut(|d| d.insert_temp(Id::unique((LEAVING, viewport)), true));
        }
    }
}

const HELD: &str = "locus-input-held";

/// While a drawing is being opened nothing takes input (#1041), and nothing
/// is greyed for it: a wait too short for its box would flash the window.
/// So the input is taken away before any window sees it, instead of the
/// windows being disabled.
pub(crate) struct HeldInput;

impl egui::plugin::Plugin for HeldInput {
    fn debug_name(&self) -> &'static str {
        "locus-held-input"
    }

    fn input_hook(&mut self, ctx: &Context, input: &mut egui::RawInput) {
        if input_held(ctx) {
            take_away(&mut input.events);
        }
    }
}

/// Start or stop holding input back, from this pass on.
pub(crate) fn hold_input(ctx: &Context, hold: bool) {
    ctx.data_mut(|d| d.insert_temp(Id::unique(HELD), hold));
    if hold {
        crate::theme::input_dropped(ctx);
        ctx.input_mut(|i| take_away(&mut i.events));
    }
}

fn input_held(ctx: &Context) -> bool {
    ctx.data_mut(|d| d.get_temp::<bool>(Id::unique(HELD))) == Some(true)
}

/// Leaves only what lets go of something: a key or button that went down
/// before must not stay down. A button lets go away from every control, so
/// that it clicks none, and the pointer then leaves, so that none looks
/// hovered. A lifted or cancelled touch goes through the same way, or the
/// finger or pen would stay down.
fn take_away(events: &mut Vec<egui::Event>) {
    events.retain_mut(|e| match e {
        egui::Event::PointerButton {
            pressed: false,
            pos,
            ..
        } => {
            *pos = Pos2::new(-1.0e4, -1.0e4);
            true
        }
        egui::Event::Touch {
            phase: egui::TouchPhase::End | egui::TouchPhase::Cancel,
            pos,
            ..
        } => {
            *pos = Pos2::new(-1.0e4, -1.0e4);
            true
        }
        egui::Event::Key { pressed: false, .. } | egui::Event::WindowFocused(_) => true,
        _ => false,
    });
    events.push(egui::Event::PointerGone);
}

/// Is this the pass a question first appears on? Its input was made before
/// anyone saw the question, so nothing behind it may act on it (#844).
pub(crate) fn question_is_new(ctx: &Context) -> bool {
    !input_held(ctx) && !modal_open(ctx) && question_drawn(ctx)
}

/// Call in the main window once everything that can ask a question from
/// outside it has run, and before anything it would cover is drawn (#844).
///
/// A click or key waiting while Locus was busy arrives on the pass the
/// question first appears, and widgets drawn ahead of the modal would still
/// act on it. On that pass the presses are dropped and the window is
/// disabled; the dock gives each pane a `Ui` of its own, so each asks
/// [`question_is_new`] too. `waiting` is a question this pass draws later.
pub(crate) fn block_a_new_question(ui: &mut Ui, waiting: bool) {
    let ctx = ui.ctx().clone();
    ctx.data_mut(|d| d.insert_temp(Id::unique(WAITING), waiting));
    if !question_is_new(&ctx) {
        return;
    }
    ui.disable();
    crate::theme::input_dropped(&ctx);
    ctx.input_mut(|i| {
        i.events.retain(|e| {
            !is_key_event(e) && !matches!(e, egui::Event::PointerButton { pressed: true, .. })
        });
    });
}

fn is_key_event(e: &egui::Event) -> bool {
    matches!(
        e,
        egui::Event::Key { .. }
            | egui::Event::Text(_)
            | egui::Event::Paste(_)
            | egui::Event::Copy
            | egui::Event::Cut
            | egui::Event::Ime(_)
    )
}

/// Call first in the main window's frame: while a modal is open the keys are
/// held back from everything, to be given to the modal alone ([`give_keys`]).
pub(crate) fn hold_keys(ctx: &Context) {
    if modal_open(ctx) {
        let held = ctx.input_mut(|i| {
            let (keys, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut i.events)
                .into_iter()
                .partition(is_key_event);
            i.events = rest;
            keys
        });
        ctx.data_mut(|d| d.insert_temp(Id::unique(MODAL_KEYS), held));
    }
}

fn give_keys(ctx: &Context) {
    if let Some(held) = ctx.data_mut(|d| d.remove_temp::<Vec<egui::Event>>(Id::unique(MODAL_KEYS)))
    {
        ctx.input_mut(|i| i.events.extend(held));
    }
}

/// What the modal didn't use isn't for the app behind it.
fn keep_keys(ctx: &Context) {
    ctx.input_mut(|i| i.events.retain(|e| !is_key_event(e)));
}

const FOCUS: &str = "locus-window-focused";
#[cfg(not(target_arch = "wasm32"))]
const SYSTEM_DIALOGS: &str = "locus-system-dialogs-seen";
/// The Locus window, other than the main one, that was last in use.
const IN_USE: &str = "locus-window-in-use";
/// The Locus windows drawn on this pass.
const DRAWN: &str = "locus-windows-drawn";
/// The window to bring back when the last question closes (#844).
const BACK_TO: &str = "locus-window-behind-modal";
/// A window asked for the front, or opened, since the last question was up.
const TOOK_FRONT: &str = "locus-window-took-front";
/// Set by [`ask_front`] and [`come_to_front`] on the pass they act.
const ASKED_FRONT: &str = "locus-window-asked-front";
/// The Locus windows drawn on the pass before.
const DRAWN_LAST: &str = "locus-windows-drawn-last";

/// Call inside each OS window that isn't the main one: notes that it has the
/// focus, for [`app_focused`]. Its own input says so on the frame the focus
/// arrives; what the main window knows of it is a frame behind.
pub(crate) fn note_focus(ctx: &Context) {
    let id = ctx.viewport_id();
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<Vec<ViewportId>>(Id::unique(DRAWN))
            .push(id);
    });
    if ctx.input(|i| i.focused) {
        ctx.data_mut(|d| d.insert_temp(Id::unique(FOCUS), id));
    }
    keep_window_focus(ctx, id);
}

/// A question greys every window, and egui takes the keyboard focus from what
/// it greys. Put it back where it was in this window once the question has
/// gone, so the keyboard carries on from there and its ring shows (#847).
fn keep_window_focus(ctx: &Context, window: ViewportId) {
    let key = Id::unique(window).with("locus-window-widget");
    if modal_open(ctx) || question_drawn(ctx) {
        ctx.data_mut(|d| d.insert_temp(key.with("covered"), true));
        return;
    }
    let now = ctx.memory(|m| m.focused());
    if ctx.data_mut(|d| d.remove_temp::<bool>(key.with("covered"))) == Some(true) {
        let was = ctx.data_mut(|d| d.get_temp::<Option<Id>>(key)).flatten();
        if let (None, Some(was)) = (now, was) {
            ctx.memory_mut(|m| m.request_focus(was));
        }
    } else {
        ctx.data_mut(|d| d.insert_temp(key, now));
    }
}

const DIALOGS: &str = "locus-dialog-windows";

/// Call inside each dialog's OS window: counts it for [`return_focus`].
fn note_dialog(ctx: &Context) {
    ctx.data_mut(|d| *d.get_temp_mut_or_insert_with(Id::unique(DIALOGS), || 0u32) += 1);
}

/// Call once a frame from the main window, after every window was shown,
/// with [`app_focused`]'s answer for the frame before: when the last dialog
/// window has just closed while the user was in Locus, the focus goes back
/// to the main window. Windows would otherwise hand it to whatever program
/// was behind, and someone who can't see the screen would lose their place
/// (#642). The widget that had the keyboard keeps it: it is the main
/// window's own state.
pub(crate) fn return_focus(ctx: &Context, was_focused: bool) -> bool {
    ctx.data_mut(|d| d.insert_temp(Id::unique(APP_WAS_FOCUSED), was_focused));
    // A modal that has just closed gives the keyboard back to what had it.
    ctx.data_mut(|d| d.remove::<bool>(Id::unique(WAITING)));
    let modals = ctx
        .data_mut(|d| d.remove_temp::<u32>(Id::unique(MODALS)))
        .unwrap_or(0);
    let before_modals = ctx
        .data_mut(|d| d.get_temp::<u32>(Id::unique(MODAL_LAST)))
        .unwrap_or(0);
    ctx.data_mut(|d| d.insert_temp(Id::unique(MODAL_LAST), modals));
    let drawn = ctx
        .data_mut(|d| d.remove_temp::<Vec<ViewportId>>(Id::unique(DRAWN)))
        .unwrap_or_default();
    bring_back(ctx, modals, before_modals, was_focused, drawn);
    let answered = before_modals > 0 && modals == 0;
    if answered
        && let Some(Some(b)) = ctx.data_mut(|d| d.get_temp::<Option<Id>>(Id::unique(BEFORE)))
    {
        ctx.memory_mut(|m| m.request_focus(b));
    }
    let now = ctx
        .data_mut(|d| d.remove_temp::<u32>(Id::unique(DIALOGS)))
        .unwrap_or(0);
    let last_key = Id::unique(DIALOGS).with("last");
    let last = ctx.data_mut(|d| d.get_temp::<u32>(last_key)).unwrap_or(0);
    ctx.data_mut(|d| d.insert_temp(last_key, now));
    if last > 0 && now == 0 && was_focused {
        ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Focus);
    }
    answered || now < last
}

/// Once a frame, from [`return_focus`]: when the last question has closed,
/// the window it covered comes back (#844).
///
/// It waits one frame, so a message that follows another keeps the window
/// for the end. An answer that opens or raises a window wins, a window that
/// has gone stays gone, and the focus is never taken from another program
/// (§16.4) or from a window the user has since chosen.
fn bring_back(
    ctx: &Context,
    modals: u32,
    before_modals: u32,
    was_focused: bool,
    drawn: Vec<ViewportId>,
) {
    let took_now = ctx.data_mut(|d| {
        let last = d
            .get_temp::<Vec<ViewportId>>(Id::unique(DRAWN_LAST))
            .unwrap_or_default();
        let opened = drawn.iter().any(|id| !last.contains(id));
        d.insert_temp(Id::unique(DRAWN_LAST), drawn.clone());
        d.remove_temp::<bool>(Id::unique(ASKED_FRONT)).is_some() || opened
    });
    // While a question is up only its latest frame counts, the one it is
    // answered on; after it, everything up to the return does.
    let took = ctx.data_mut(|d| {
        let before = modals == 0 && d.get_temp::<bool>(Id::unique(TOOK_FRONT)) == Some(true);
        let took = before || took_now;
        d.insert_temp(Id::unique(TOOK_FRONT), took);
        took
    });
    if modals > 0 {
        return;
    }
    if before_modals > 0 {
        ctx.request_repaint();
        return;
    }
    if let Some(back) = ctx.data_mut(|d| d.remove_temp::<ViewportId>(Id::unique(BACK_TO)))
        && !took
        && was_focused
        && ctx.input(|i| i.focused)
        && drawn.contains(&back)
    {
        ctx.send_viewport_cmd_to(back, ViewportCommand::Focus);
    }
}

/// Does any of Locus's windows have the focus? Call once a frame, from the
/// main window, after every window was shown.
pub(crate) fn app_focused(ctx: &Context) -> bool {
    let other = ctx.data_mut(|d| d.remove_temp::<ViewportId>(Id::unique(FOCUS)));
    let main = ctx.input(|i| i.focused);
    // With the user in another program, what was in use stays as it was.
    ctx.data_mut(|d| match other {
        Some(id) => {
            d.insert_temp(Id::unique(IN_USE), id);
        }
        None if main => d.remove::<ViewportId>(Id::unique(IN_USE)),
        None => {}
    });
    other.is_some() || main
}

/// A system dialog is owned by the main window, so closing it gives the main
/// window the focus, and hides the Locus window it was opened from behind it.
/// Give that window the focus back (#844). Call once a frame, after
/// [`app_focused`], with [`crate::owner::opened`].
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn return_from_system_dialog(ctx: &Context, opened: u64) {
    let seen = ctx.data_mut(|d| {
        let key = Id::unique(SYSTEM_DIALOGS);
        let seen = d.get_temp::<u64>(key);
        d.insert_temp(key, opened);
        seen
    });
    if seen.is_some_and(|s| s != opened)
        && let Some(id) = ctx.data_mut(|d| d.get_temp::<ViewportId>(Id::unique(IN_USE)))
    {
        ctx.send_viewport_cmd_to(id, ViewportCommand::Focus);
    }
}

/// True on the frame an OS-window viewport opens (it wasn't shown on the
/// previous pass). egui-winit creates a new window visible before it knows
/// the monitor's scale, so it would appear at the OS default place and size
/// and jump into place a frame later (#458). Shown hidden on that frame, it
/// appears once, where it belongs. Keyed by the viewport and the parent's
/// pass counter, so a dialog or pane that closes and reopens hides again.
pub(crate) fn opening(ctx: &Context, id: ViewportId) -> bool {
    let key = Id::unique(id).with("locus-last-pass");
    let now = pass_nr(ctx);
    let last = ctx.data_mut(|d| {
        let last = d.get_temp::<u64>(key);
        d.insert_temp(key, now);
        last
    });
    first_pass(last, now)
}

/// Was the viewport absent on the pass before `now`?
fn first_pass(last: Option<u64>, now: u64) -> bool {
    last.is_none_or(|l| l.saturating_add(1) < now)
}

#[cfg(test)]
mod moved_tests {
    use super::*;

    fn press(key: Key) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    /// #854: a modifier on its own isn't the person acting; what moves the
    /// keyboard or types still is.
    #[test]
    fn a_modifier_alone_is_not_the_person_acting() {
        for key in [
            Key::ShiftLeft,
            Key::ShiftRight,
            Key::ControlLeft,
            Key::ControlRight,
            Key::AltLeft,
            Key::AltRight,
        ] {
            assert!(!moved(&press(key)), "{key:?}");
        }
        for key in [Key::Tab, Key::ArrowDown, Key::Space, Key::A] {
            assert!(moved(&press(key)), "{key:?}");
        }
        assert!(moved(&Event::Text("a".to_owned())));
    }
}

/// The size a dialog opens at: the one the user left it at, if usable,
/// else its default. A stored size is bounded (untrusted memory).
fn opening_size(default: Vec2, remembered: Option<Vec2>) -> Vec2 {
    remembered
        .filter(|s| s.x.is_finite() && s.y.is_finite())
        .map_or(default, |s| s.clamp(MIN_SIZE, MAX_SIZE))
}

/// Where a tool window first opens: centred on the main window's `inside`,
/// but never higher or further left than the top left corner of its `frame`,
/// so its title bar can be reached whenever the main window's can (#912). The
/// system doesn't say where a monitor is or what the taskbar covers, so the
/// far edges are not checked.
fn opening_place(inside: egui::Rect, frame: egui::Rect, size: Vec2) -> Pos2 {
    centred(inside, size).max(frame.min)
}

/// The gap left between a window and what it opens beside.
const BESIDE_GAP: f32 = 12.0;

/// A place for a `size` window right or else left of `avoid`, inside the
/// main window's `inside`, level with its top. `None` with no room.
fn beside(inside: egui::Rect, avoid: egui::Rect, size: Vec2) -> Option<Pos2> {
    let right = avoid.max.x + BESIDE_GAP;
    let left = avoid.min.x - BESIDE_GAP - size.x;
    let x = if right >= inside.min.x && right + size.x <= inside.max.x {
        right
    } else if left >= inside.min.x && left + size.x <= inside.max.x {
        left
    } else {
        return None;
    };
    let lowest = (inside.max.y - size.y).max(inside.min.y);
    Some(Pos2::new(x, avoid.min.y.clamp(inside.min.y, lowest)))
}

/// Where it was `left`, from the main window's corner, else as it first
/// opens. Never higher or further left than that corner (#912).
fn reopening_place(inside: egui::Rect, frame: egui::Rect, size: Vec2, left: Option<Vec2>) -> Pos2 {
    // Stored data is untrusted: no further off than a window is large.
    match left.filter(|v| v.x.is_finite() && v.y.is_finite()) {
        Some(v) => frame.min + v.clamp(Vec2::ZERO, MAX_SIZE),
        None => opening_place(inside, frame, size),
    }
}

/// Room left at the foot of a screen for the taskbar, which the system
/// doesn't report.
const TASKBAR: f32 = 48.0;

/// Where the top of a window at `top`, `tall` with its title bar, goes so
/// that its foot stays on a screen `screen` tall (#989). Never higher than
/// `floor`, the main window's own top (#912). `None` leaves it: it fits, or
/// it is on another monitor, of which nothing is known.
fn moved_up(top: f32, tall: f32, screen: f32, floor: f32) -> Option<f32> {
    if !(0.0..screen).contains(&top) {
        return None;
    }
    let y = (screen - TASKBAR - tall).max(floor);
    (y < top).then_some(y)
}

/// The top-left that centres a `size` window on `parent`.
fn centred(parent: egui::Rect, size: Vec2) -> Pos2 {
    parent.center() - size / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;

    /// #1045: a finger or pen lifted while a drawing opens isn't left down,
    /// and nothing else of the touch gets through.
    #[test]
    fn a_touch_that_ends_while_input_is_held_is_let_go() {
        use egui::{Event, TouchPhase};
        let at = Pos2::new(50.0, 50.0);
        let touch = |id, phase| Event::Touch {
            device_id: egui::TouchDeviceId(0),
            id: egui::TouchId(id),
            phase,
            pos: at,
            force: None,
        };
        let mut fingers = crate::touch::Touches::default();
        fingers.frame(&[touch(1, TouchPhase::Start), touch(2, TouchPhase::Start)]);
        for end in [TouchPhase::End, TouchPhase::Cancel] {
            let id = if end == TouchPhase::End { 1 } else { 2 };
            let mut events = vec![
                touch(3, TouchPhase::Start),
                touch(id, TouchPhase::Move),
                touch(id, end),
            ];
            take_away(&mut events);
            assert_eq!(events.len(), 2, "{events:?}");
            assert!(matches!(
                &events[0],
                Event::Touch { phase, pos, .. } if *phase == end && pos.x < 0.0
            ));
            assert_eq!(events[1], Event::PointerGone);
            fingers.frame(&events);
        }
        assert!(!fingers.any());
    }

    #[test]
    fn a_window_opens_beside_what_it_is_about() {
        let inside = egui::Rect::from_min_size(Pos2::new(100.0, 100.0), vec2(1400.0, 900.0));
        let size = vec2(440.0, 560.0);
        let at = |x0: f32, x1: f32, y: f32| {
            let avoid = egui::Rect::from_min_max(Pos2::new(x0, y), Pos2::new(x1, y + 200.0));
            beside(inside, avoid, size)
        };
        assert_eq!(at(300.0, 700.0, 250.0), Some(Pos2::new(712.0, 250.0)));
        assert_eq!(at(900.0, 1400.0, 250.0), Some(Pos2::new(448.0, 250.0)));
        assert_eq!(at(300.0, 1400.0, 250.0), None);
        // Kept inside, top and bottom.
        assert_eq!(at(300.0, 700.0, 20.0).map(|p| p.y), Some(100.0));
        assert_eq!(at(300.0, 700.0, 900.0).map(|p| p.y), Some(440.0));
        let frame = egui::Rect::from_min_size(Pos2::new(92.0, 60.0), vec2(1416.0, 948.0));
        let back = |left| reopening_place(inside, frame, size, left);
        assert_eq!(back(Some(vec2(20.0, 30.0))), Pos2::new(112.0, 90.0));
        assert_eq!(back(Some(vec2(-500.0, -5.0))), frame.min);
        assert_eq!(back(Some(vec2(f32::NAN, 0.0))), back(None));
    }

    /// #458: an OS window is hidden only on the pass it (re)opens.
    #[test]
    fn os_windows_are_hidden_only_on_the_pass_they_open() {
        assert!(first_pass(None, 0), "never shown");
        assert!(!first_pass(Some(4), 5), "shown on the pass before");
        assert!(!first_pass(Some(5), 5), "a second pass in the same frame");
        assert!(first_pass(Some(2), 5), "closed in between: opening again");
    }

    /// #989: a window that grows past the foot of the screen moves up.
    #[test]
    fn a_growing_window_stays_on_the_screen() {
        assert_eq!(moved_up(400.0, 500.0, 1000.0, 20.0), None, "fits");
        assert_eq!(moved_up(500.0, 500.0, 1000.0, 20.0), Some(452.0));
        assert_eq!(moved_up(500.0, 2000.0, 1000.0, 20.0), Some(20.0));
        assert_eq!(
            moved_up(20.0, 2000.0, 1000.0, 20.0),
            None,
            "as high as it goes"
        );
        assert_eq!(
            moved_up(1200.0, 500.0, 1000.0, 20.0),
            None,
            "another monitor"
        );
    }

    #[test]
    fn dialogs_open_centred_on_the_main_window() {
        let main = egui::Rect::from_min_size(Pos2::new(100.0, 50.0), Vec2::new(1000.0, 800.0));
        assert_eq!(
            centred(main, Vec2::new(200.0, 100.0)),
            Pos2::new(500.0, 400.0)
        );
    }

    /// Where the tool window of a main window at `frame` is put, on a screen
    /// of `scale` pixels per point: on opening, then after the main window
    /// has moved away.
    fn placed(frame: egui::Rect, scale: f32) -> [Pos2; 2] {
        let ctx = Context::default();
        ctx.set_embed_viewports(false);
        let put = std::rc::Rc::new(std::cell::Cell::new(None));
        let seen = put.clone();
        Context::set_immediate_viewport_renderer(move |ctx, window| {
            seen.set(window.builder.position);
            // egui insists that the window's content is drawn.
            let id = window.ids.this;
            let mut show = window.viewport_ui_cb;
            let input = egui::RawInput {
                viewport_id: id,
                viewports: std::iter::once((id, egui::ViewportInfo::default())).collect(),
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| show(ui)).cleared();
        });
        [Vec2::ZERO, Vec2::new(300.0, 200.0)].map(|moved| {
            let frame = frame.translate(moved);
            let info = egui::ViewportInfo {
                native_pixels_per_point: Some(scale),
                outer_rect: Some(frame),
                // A title bar and thin borders.
                inner_rect: Some(egui::Rect::from_min_max(
                    frame.min + Vec2::new(8.0, 31.0),
                    frame.max - Vec2::splat(8.0),
                )),
                ..Default::default()
            };
            let input = egui::RawInput {
                viewports: std::iter::once((ViewportId::ROOT, info)).collect(),
                ..Default::default()
            };
            let _ = ctx
                .run_ui(input, |ui| {
                    Dialog::new("Tool")
                        .default_size(Vec2::new(480.0, 600.0))
                        .show(ui.ctx(), |_| {});
                })
                .cleared();
            let Some(at) = put.take() else {
                panic!("no window");
            };
            at
        })
    }

    /// #912: a tool window never opens above or left of the main window's
    /// corner, wherever that is, and then stays where it was put.
    #[test]
    fn a_tool_window_never_opens_above_or_left_of_the_main_window() {
        // Frames on a 1920 by 1080 screen, and on one to its left and above.
        let frames = [
            ("short, at the top", [200.0, 0.0, 1200.0, 260.0]),
            ("short, at the bottom", [200.0, 780.0, 1200.0, 260.0]),
            ("narrow, at the left", [0.0, 200.0, 420.0, 700.0]),
            ("narrow, at the right", [1500.0, 200.0, 420.0, 700.0]),
            ("half the width", [960.0, 0.0, 960.0, 1040.0]),
            (
                "short, on a screen before this one",
                [-1920.0, -1080.0, 900.0, 260.0],
            ),
        ];
        for scale in [1.0, 1.5] {
            for (what, [x, y, w, h]) in frames {
                let frame = egui::Rect::from_min_size(Pos2::new(x, y), Vec2::new(w, h));
                let [at, later] = placed(frame, scale);
                assert!(
                    at.x >= frame.left() && at.y >= frame.top(),
                    "{what} at {scale}: {at:?} in {frame:?}"
                );
                assert_eq!(later, at, "{what} at {scale}");
            }
        }
    }

    /// #912: shut by the title bar's X, by Esc or by a button, it opens
    /// next time where the main window is then, not where it was before.
    #[test]
    fn a_tool_window_reopens_where_the_main_window_is_now() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Way {
            Button,
            Esc,
            TitleBar,
        }
        for way in [Way::Button, Way::Esc, Way::TitleBar] {
            let ctx = Context::default();
            ctx.set_embed_viewports(false);
            let put = std::rc::Rc::new(std::cell::Cell::new(None));
            let now = std::rc::Rc::new(std::cell::Cell::new(None));
            let (seen, doing) = (put.clone(), now.clone());
            Context::set_immediate_viewport_renderer(move |ctx, window| {
                seen.set(window.builder.position);
                let id = window.ids.this;
                let mut show = window.viewport_ui_cb;
                let mut info = egui::ViewportInfo::default();
                let mut events = Vec::new();
                match doing.get() {
                    Some(Way::TitleBar) => info.events.push(egui::ViewportEvent::Close),
                    Some(Way::Esc) => events.push(egui::Event::Key {
                        key: Key::Escape,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: Modifiers::NONE,
                    }),
                    _ => {}
                }
                let input = egui::RawInput {
                    viewport_id: id,
                    viewports: std::iter::once((id, info)).collect(),
                    events,
                    ..Default::default()
                };
                let _ = ctx.run_ui(input, |ui| show(ui)).cleared();
            });
            // A frame of the main window, at `corner`.
            let frame = |open: &mut bool, corner: Pos2| {
                let rect = egui::Rect::from_min_size(corner, Vec2::new(1200.0, 900.0));
                let info = egui::ViewportInfo {
                    outer_rect: Some(rect),
                    inner_rect: Some(rect),
                    ..Default::default()
                };
                let input = egui::RawInput {
                    viewports: std::iter::once((ViewportId::ROOT, info)).collect(),
                    ..Default::default()
                };
                let _ = ctx
                    .run_ui(input, |ui| {
                        let mut shut = false;
                        Dialog::new("Tool")
                            .default_size(Vec2::new(400.0, 300.0))
                            .open(open)
                            .show(ui.ctx(), |ui| {
                                shut = keys(ui, Confirm::Primary, true) == Some(Answer::Cancel)
                                    || now.get() == Some(Way::Button);
                            });
                        if shut {
                            *open = false;
                        }
                    })
                    .cleared();
                put.take()
            };
            let mut open = true;
            let first = frame(&mut open, Pos2::new(600.0, 100.0));
            assert_eq!(first, Some(Pos2::new(1000.0, 400.0)), "{way:?}");
            now.set(Some(way));
            frame(&mut open, Pos2::new(600.0, 100.0));
            now.set(None);
            assert!(!open, "{way:?} shuts it");
            assert_eq!(frame(&mut open, Pos2::new(0.0, 500.0)), None, "{way:?}");
            open = true;
            let again = frame(&mut open, Pos2::new(0.0, 500.0));
            assert_eq!(again, Some(Pos2::new(400.0, 800.0)), "{way:?}");
        }
    }

    /// One that fits inside the main window is still centred on it.
    #[test]
    fn a_tool_window_that_fits_is_centred() {
        let frame = egui::Rect::from_min_size(Pos2::new(-1600.0, 40.0), Vec2::new(1400.0, 900.0));
        let inside = egui::Rect::from_min_max(
            frame.min + Vec2::new(8.0, 31.0),
            frame.max - Vec2::splat(8.0),
        );
        for scale in [1.0, 1.5] {
            assert_eq!(
                placed(frame, scale)[0],
                centred(inside, Vec2::new(480.0, 600.0))
            );
        }
    }

    /// #857: Enter in a number box applies the number and no more; the next
    /// one, with nothing holding the keyboard, confirms.
    #[test]
    fn enter_in_a_number_box_only_applies_it() {
        let ctx = Context::default();
        let mut dpi = 96.0_f64;
        let mut field = None;
        let mut frame = |events: Vec<egui::Event>, focus: Option<Id>| {
            let mut answer = None;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(800.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let _ = ctx
                .run_ui(input, |ui| {
                    Dialog::new("Export").resizable(false).show(ui.ctx(), |ui| {
                        if let Some(id) = focus {
                            ui.memory_mut(|m| m.request_focus(id));
                        }
                        field = Some(ui.add(egui::DragValue::new(&mut dpi)).id);
                        answer = footer(ui, "Export", "Cancel", Confirm::Primary, Ok(()));
                    });
                })
                .cleared();
            (answer, field, dpi)
        };
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let up = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let mut id = None;
        for _ in 0..3 {
            id = frame(Vec::new(), None).1;
        }
        // A click first: until the person has moved, the footer keeps the
        // keyboard on its button (#847).
        let click = |pressed| egui::Event::PointerButton {
            pos: Pos2::new(1.0, 1.0),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(vec![click(true)], None);
        frame(vec![click(false)], None);
        frame(Vec::new(), id);
        frame(Vec::new(), None);
        frame(vec![egui::Event::Text("300".to_owned())], None);
        let (answer, _, value) = frame(vec![key(Key::Enter)], None);
        assert_eq!(answer, None, "Enter in the box exported");
        assert_eq!(value, 300.0, "the number was applied");
        frame(vec![up(Key::Enter)], None);
        let (answer, ..) = frame(vec![key(Key::Enter)], None);
        assert_eq!(answer, Some(Answer::Confirm), "the next Enter exports");
    }

    /// #361: a resizable dialog without a size opens roomy, not 360 × 160;
    /// a given size wins.
    #[test]
    fn resizable_dialogs_open_at_a_usable_size() {
        let d = Dialog::new("Plugin manager").resizable(true);
        assert_eq!(d.initial_size(), RESIZABLE_SIZE);
        let d = Dialog::new("MCP server")
            .resizable(true)
            .default_size([480.0, 520.0]);
        assert_eq!(d.initial_size(), Vec2::new(480.0, 520.0));
        let d = Dialog::new("Error").resizable(false);
        assert_eq!(d.initial_size(), DEFAULT_SIZE);
    }

    /// #361: the user's size wins over the default, bounded.
    #[test]
    fn a_remembered_size_is_kept_and_bounded() {
        let def = Vec2::new(500.0, 400.0);
        assert_eq!(opening_size(def, None), def);
        assert_eq!(
            opening_size(def, Some(Vec2::new(900.0, 700.0))),
            Vec2::new(900.0, 700.0)
        );
        assert_eq!(
            opening_size(def, Some(Vec2::new(1.0, 1e9))),
            Vec2::new(MIN_SIZE.x, MAX_SIZE.y)
        );
        assert_eq!(opening_size(def, Some(Vec2::new(f32::NAN, 10.0))), def);
    }

    /// #361 on the web: an in-app resizable dialog opens at its default
    /// size, not shrunk to its content.
    /// A fixed dialog keeps a readable width.
    #[test]
    #[allow(clippy::expect_used)]
    fn a_fixed_in_app_dialog_is_not_a_narrow_column() {
        let ctx = Context::default();
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                Pos2::ZERO,
                Vec2::new(1600.0, 1000.0),
            )),
            ..Default::default()
        };
        for _ in 0..3 {
            let _ = ctx
                .run_ui(input(), |ui| {
                    Dialog::new("Restored")
                        .resizable(false)
                        .show(ui.ctx(), |ui| {
                            ui.label("Restored your autosaved sketch from this browser.")
                        });
                })
                .cleared();
        }
        let rect = ctx
            .memory(|m| m.area_rect(Id::unique(("locus-dialog", "Restored"))))
            .expect("the window was drawn");
        assert!(rect.width() >= DEFAULT_SIZE.x - 20.0, "{rect:?}");
    }

    #[test]
    #[allow(clippy::expect_used)]
    fn an_in_app_dialog_opens_at_its_default_size() {
        let ctx = Context::default();
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                Pos2::ZERO,
                Vec2::new(1600.0, 1000.0),
            )),
            ..Default::default()
        };
        for _ in 0..3 {
            let _ = ctx
                .run_ui(input(), |ui| {
                    Dialog::new("Plugin manager")
                        .resizable(true)
                        .default_size([680.0, 480.0])
                        .show(ui.ctx(), |ui| ui.label("No plugins installed."));
                })
                .cleared();
        }
        let rect = ctx
            .memory(|m| m.area_rect(Id::unique(("locus-dialog", "Plugin manager"))))
            .expect("the window was drawn");
        assert!(rect.width() >= 660.0, "{rect:?}");
        assert!(rect.height() >= 440.0, "{rect:?}");
    }

    /// Where viewports are embedded (the web, tests) a dialog is an in-app
    /// window: it draws, and a closed one doesn't.
    #[test]
    fn embedded_dialogs_draw_in_app_and_respect_open() {
        let ctx = Context::default();
        assert!(ctx.embed_viewports());
        let mut drawn = false;
        let _ = ctx
            .run_ui(egui::RawInput::default(), |ui| {
                let r = Dialog::new("Test").show(ui.ctx(), |_| {
                    drawn = true;
                    7
                });
                assert_eq!(r, Some(7));
            })
            .cleared();
        assert!(drawn);
        let mut open = false;
        let _ = ctx
            .run_ui(egui::RawInput::default(), |ui| {
                let r = Dialog::new("Closed").open(&mut open).show(ui.ctx(), |_| 1);
                assert_eq!(r, None);
            })
            .cleared();
    }

    /// #517: every window reads Enter and Esc through the shared helpers, so
    /// a new one can't drift. An `egui::Window` is only this module's and a
    /// pane's on the web.
    #[test]
    fn every_window_uses_the_shared_keys() {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        // Spelt in two halves, so this test doesn't find itself.
        let window = concat!("Dialog", "::new(");
        let raw = concat!("egui::Window", "::new(");
        let used = ["footer(", "footer_beside(", "keys(", "closes("];
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        walk(&src, &mut files);
        let (mut bad, mut seen) = (Vec::new(), 0);
        for f in files {
            let name = f.strip_prefix(&src).unwrap_or(&f).display().to_string();
            let name = name.replace('\\', "/");
            if name == "dialog.rs" {
                continue;
            }
            let text = std::fs::read_to_string(&f).unwrap_or_default();
            if name != "app.rs" && text.contains(raw) {
                bad.push(format!("{name}: use dialog::Dialog, not egui::Window"));
            }
            for (i, _) in text.match_indices(window) {
                // The system's file and message boxes aren't ours.
                let before = &text[..i];
                if before.ends_with("File") || before.ends_with("Message") {
                    continue;
                }
                seen += 1;
                // As far as the next function or window.
                let rest = &text[i + window.len()..];
                let end = ["\n    fn ", "\n    pub", "\nfn ", "\npub", window]
                    .iter()
                    .filter_map(|next| rest.find(next))
                    .min()
                    .unwrap_or(rest.len());
                if !used.iter().any(|u| rest[..end].contains(u)) {
                    let line = before.lines().count();
                    bad.push(format!("{name}:{line}: no footer, keys or closes"));
                }
            }
        }
        assert!(seen > 20, "the scan found only {seen} windows");
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// What a screen reader is given by the next frames: the latest version
    /// of every node, and the focused one's id.
    struct Tree {
        nodes: std::collections::HashMap<egui::accesskit::NodeId, egui::accesskit::Node>,
    }

    impl Tree {
        fn find(
            &self,
            role: egui::accesskit::Role,
            label: &str,
        ) -> Option<egui::accesskit::NodeId> {
            self.nodes
                .iter()
                .find(|(_, n)| {
                    n.role() == role
                        && (n.label() == Some(label) || n.value().is_some_and(|v| v == label))
                })
                .map(|(id, _)| *id)
        }

        fn under(&self, top: egui::accesskit::NodeId, id: egui::accesskit::NodeId) -> bool {
            top == id
                || self
                    .nodes
                    .get(&top)
                    .is_some_and(|n| n.children().iter().any(|c| self.under(*c, id)))
        }
    }

    fn screen() -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                Pos2::ZERO,
                Vec2::new(1600.0, 1000.0),
            )),
            ..Default::default()
        }
    }

    fn key(k: Key) -> egui::Event {
        egui::Event::Key {
            key: k,
            physical_key: Some(k),
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    /// #854: a destructive dialog draws Cancel first, so Tab from nowhere
    /// lands on it, and its buttons still end at the right edge.
    #[test]
    fn destructive_buttons_are_in_reading_order_at_the_right() {
        let bounds = |title: &str| {
            let ctx = Context::default();
            let tree = tree_of(&ctx, title, "Sure?", &["Yes, do it", "No"]);
            ["Yes, do it", "No"].map(|label| {
                let id = tree.find(egui::accesskit::Role::Button, label);
                let Some(bounds) = id.and_then(|id| tree.nodes[&id].bounds()) else {
                    panic!("no button {label}");
                };
                bounds
            })
        };
        let [yes, no] = bounds("Delete layer");
        let [primary, _] = bounds("Update layers");
        assert!(no.x1 < yes.x0, "Cancel is on the left: {no:?} {yes:?}");
        assert!((yes.x1 - primary.x1).abs() < 1.0, "{yes:?} {primary:?}");
    }

    /// One frame as the app draws it: keys held back for the app, the
    /// dialog if `open`, then the end-of-frame bookkeeping.
    fn frame(
        ctx: &Context,
        events: Vec<egui::Event>,
        show: impl FnOnce(&Context),
        app_saw_key: &mut bool,
    ) -> egui::FullOutput {
        let mut input = screen();
        input.events = events;
        let mut show = Some(show);
        ctx.run_ui(input, |ui| {
            hold_keys(ui.ctx());
            if let Some(show) = show.take() {
                show(ui.ctx());
            }
            *app_saw_key |= ui.input(|i| i.key_pressed(Key::A) || i.key_pressed(Key::Escape));
            return_focus(ui.ctx(), true);
        })
        .cleared()
    }

    /// The eleven short dialogs: title, text, the buttons in order, and the
    /// button the keyboard must start on (never one that approves).
    const ELEVEN: [(&str, &str, &[&str], &str); 11] = [
        ("Error", "Could not open the file.", &["OK"], "OK"),
        ("Restored", "Restored your sketch.", &["OK"], "OK"),
        (
            "Reference imported",
            "Imported as a locked layer.",
            &["OK"],
            "OK",
        ),
        ("Plugins", "The plugin was installed.", &["OK"], "OK"),
        (
            "Unsaved changes",
            "Save your changes before continuing?",
            &["Save", "Don't save", "Cancel"],
            "Cancel",
        ),
        (
            "Large image",
            "This image is large.",
            &["Import downsampled", "Cancel"],
            "Import downsampled",
        ),
        (
            "Allow the AI client?",
            "Your AI client wants to change the document:",
            &["Allow", "Deny"],
            "Deny",
        ),
        (
            "Turn on the MCP server?",
            "This lets an AI client on this computer read your document.",
            &["Turn on", "Cancel"],
            "Cancel",
        ),
        (
            "Delete layer",
            "Delete \u{201c}Layer 1\u{201d} and its 5 entities?",
            &["Delete", "Cancel"],
            "Cancel",
        ),
        (
            "Lock layer",
            "Locking \u{201c}Layer 1\u{201d} fixes its geometry.",
            &["Lock anyway", "Cancel"],
            "Cancel",
        ),
        (
            "Update layers for the machine?",
            "This machine can't run every layer's operation.",
            &["Update 2 layers", "Keep as they are"],
            "Update 2 layers",
        ),
    ];

    /// What each of the eleven draws: the text in the scrolling body, then a
    /// footer. `Primary` only where confirming is harmless.
    fn draw(ctx: &Context, title: &str, text: &str, buttons: &[&str]) -> Option<Answer> {
        let mut answer = None;
        Dialog::new(title).short().show(ctx, |ui| {
            body(ui, |ui| message(ui, text));
            let kind =
                if buttons.len() == 1 || title == "Large image" || title.starts_with("Update") {
                    Confirm::Primary
                } else {
                    Confirm::Destructive
                };
            if buttons.len() == 3 {
                let cancel = ui.button("Cancel");
                focus_when_opens(ui, &cancel);
                let _ = ui.button("Save");
                let _ = ui.button("Don't save");
                if cancel.clicked() || keys(ui, kind, false).is_some() {
                    answer = Some(Answer::Cancel);
                }
            } else {
                answer = footer(
                    ui,
                    buttons[0],
                    buttons.get(1).copied().unwrap_or(""),
                    kind,
                    Ok(()),
                );
            }
        });
        answer
    }

    fn tree_of(ctx: &Context, title: &str, text: &str, buttons: &[&str]) -> Tree {
        ctx.enable_accesskit();
        let mut nodes = std::collections::HashMap::new();
        let mut saw = false;
        for _ in 0..4 {
            let out = frame(
                ctx,
                Vec::new(),
                |c| {
                    draw(c, title, text, buttons);
                },
                &mut saw,
            );
            if let Some(u) = out.platform_output.accesskit_update {
                for (id, n) in u.nodes {
                    nodes.insert(id, n);
                }
            }
        }
        Tree { nodes }
    }

    /// #642 (owner, 2026-12-22): each of the eleven is a dialog to a screen
    /// reader, named by its title, with its text and its buttons inside.
    #[test]
    #[allow(clippy::expect_used)]
    fn each_short_dialog_is_a_named_dialog_with_its_text_and_buttons() {
        use egui::accesskit::Role;
        for (title, text, buttons, _) in ELEVEN {
            let ctx = Context::default();
            let tree = tree_of(&ctx, title, text, buttons);
            let dialog = tree
                .find(Role::Dialog, title)
                .unwrap_or_else(|| panic!("{title}: no dialog node"));
            let said = tree
                .nodes
                .iter()
                .find(|(_, n)| n.value() == Some(text))
                .map(|(id, _)| *id)
                .unwrap_or_else(|| panic!("{title}: the text isn't in the tree"));
            assert!(tree.under(dialog, said), "{title}: text outside the dialog");
            for b in buttons {
                let id = tree
                    .find(Role::Button, b)
                    .unwrap_or_else(|| panic!("{title}: no {b} button"));
                assert!(tree.under(dialog, id), "{title}: {b} outside the dialog");
            }
        }
    }

    /// The keyboard starts on the safe button, so a key typed for something
    /// else can't approve (SPEC §16.4 for the MCP prompts).
    #[test]
    fn the_keyboard_starts_on_the_safe_button_and_never_on_an_approval() {
        for (title, text, buttons, safe) in ELEVEN {
            let ctx = Context::default();
            ctx.enable_accesskit();
            let mut saw = false;
            let mut nodes = std::collections::HashMap::new();
            let mut focus = None;
            for _ in 0..3 {
                let out = frame(
                    &ctx,
                    Vec::new(),
                    |c| {
                        draw(c, title, text, buttons);
                    },
                    &mut saw,
                );
                if let Some(u) = out.platform_output.accesskit_update {
                    focus = Some(u.focus);
                    nodes.extend(u.nodes);
                }
            }
            let label = focus
                .and_then(|f| nodes.get(&f))
                .and_then(|n| n.label().map(str::to_owned));
            assert_eq!(label.as_deref(), Some(safe), "{title}");
        }
    }

    /// Esc cancels with a button focused, Enter presses the focused (safe)
    /// button, and neither reaches the app behind.
    #[test]
    fn esc_cancels_and_the_app_behind_gets_no_keys() {
        let (title, text, buttons, _) = ELEVEN[6];
        let ctx = Context::default();
        let mut saw = false;
        for _ in 0..3 {
            frame(
                &ctx,
                Vec::new(),
                |c| {
                    draw(c, title, text, buttons);
                },
                &mut saw,
            );
        }
        let mut answer = None;
        frame(
            &ctx,
            vec![key(Key::Escape), key(Key::A)],
            |c| answer = draw(c, title, text, buttons),
            &mut saw,
        );
        assert_eq!(answer, Some(Answer::Cancel));
        assert!(!saw, "the app behind saw a key while the dialog was open");
        // Enter on the focused Deny is a deny, never an allow.
        let ctx = Context::default();
        for _ in 0..3 {
            frame(
                &ctx,
                Vec::new(),
                |c| {
                    draw(c, title, text, buttons);
                },
                &mut saw,
            );
        }
        let mut answer = None;
        frame(
            &ctx,
            vec![key(Key::Enter)],
            |c| answer = draw(c, title, text, buttons),
            &mut saw,
        );
        assert_ne!(answer, Some(Answer::Confirm));
    }

    /// A greyed window (a form, a floated pane) that gets the focus while a
    /// short message is open sends it back to the main window, once, on the
    /// frame it arrives; without a message open it does nothing.
    #[test]
    fn a_greyed_window_that_gets_focus_sends_it_back_once() {
        let (title, text, buttons, _) = ELEVEN[0];
        let ctx = Context::default();
        let mut saw = false;
        let other = ViewportId::from_hash_of("a form");
        let child = |ctx: &Context, focused: bool| -> bool {
            let mut input = screen();
            input.viewport_id = other;
            input.focused = focused;
            input.viewports.entry(other).or_default();
            let out = ctx
                .run_ui(input, |ui| {
                    egui::CentralPanel::default().show(ui, block_behind_modal);
                })
                .cleared();
            out.viewport_output
                .values()
                .any(|v| v.commands.contains(&ViewportCommand::Focus))
        };
        // No message open: nothing is sent.
        assert!(!child(&ctx, true), "no message, no refocus");
        let _ = child(&ctx, false);
        for _ in 0..3 {
            frame(
                &ctx,
                Vec::new(),
                |c| {
                    draw(c, title, text, buttons);
                },
                &mut saw,
            );
        }
        // The focus arrives: sent back once; kept, it isn't sent again.
        assert!(child(&ctx, true), "the focus goes back to the main window");
        assert!(!child(&ctx, true), "only on the frame the focus arrives");
        // The message then puts the keyboard on its safe button again, even
        // if the keyboard had been taken off it.
        ctx.memory_mut(|m| {
            if let Some(f) = m.focused() {
                m.surrender_focus(f);
            }
        });
        ctx.enable_accesskit();
        let mut nodes = std::collections::HashMap::new();
        let mut focus = None;
        for _ in 0..3 {
            let out = frame(
                &ctx,
                Vec::new(),
                |c| {
                    draw(c, title, text, buttons);
                },
                &mut saw,
            );
            if let Some(u) = out.platform_output.accesskit_update {
                focus = Some(u.focus);
                nodes.extend(u.nodes);
            }
        }
        let label = focus
            .and_then(|f| nodes.get(&f))
            .and_then(|n| n.label().map(str::to_owned));
        assert_eq!(label.as_deref(), Some("OK"));
    }

    /// Without a dialog the app gets its keys as before.
    #[test]
    fn keys_reach_the_app_when_no_dialog_is_open() {
        let ctx = Context::default();
        let mut saw = false;
        frame(&ctx, vec![key(Key::A)], |_| {}, &mut saw);
        assert!(saw);
    }

    /// The keyboard goes back to what had it when the dialog closes.
    #[test]
    fn the_keyboard_goes_back_when_the_dialog_closes() {
        let ctx = Context::default();
        let mut saw = false;
        let (title, text, buttons, _) = ELEVEN[0];
        // A field in the app, drawn every frame like the app's own widgets.
        let field = |c: &Context, take: bool| {
            egui::Area::new(Id::unique("behind"))
                .show(c, |ui| {
                    let mut s = String::new();
                    let r = ui.text_edit_singleline(&mut s);
                    if take {
                        r.request_focus();
                    }
                    r.id
                })
                .inner
        };
        let mut id = Id::NULL;
        frame(&ctx, Vec::new(), |c| id = field(c, true), &mut saw);
        frame(&ctx, Vec::new(), |c| _ = field(c, false), &mut saw);
        assert_eq!(ctx.memory(|m| m.focused()), Some(id));
        for _ in 0..3 {
            frame(
                &ctx,
                Vec::new(),
                |c| {
                    field(c, false);
                    draw(c, title, text, buttons);
                },
                &mut saw,
            );
        }
        assert_ne!(
            ctx.memory(|m| m.focused()),
            Some(id),
            "the dialog has the keyboard"
        );
        for _ in 0..3 {
            frame(&ctx, Vec::new(), |c| _ = field(c, false), &mut saw);
        }
        assert_eq!(ctx.memory(|m| m.focused()), Some(id));
    }

    /// Every short message or question is made with `.short()`: the eleven
    /// named here, found by their titles, and none is drawn as a window of
    /// its own again (owner, 2026-12-22).
    #[test]
    fn the_eleven_call_sites_are_short_dialogs() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let sites = [
            ("file_io/mod.rs", "Dialog::new(\"Error\")"),
            ("file_io/mod.rs", "Dialog::new(\"Restored\")"),
            ("file_io/mod.rs", "Dialog::new(\"Reference imported\")"),
            ("file_io/mod.rs", "Dialog::new(\"Unsaved changes\")"),
            ("file_io/mod.rs", "Dialog::new(\"Large image\")"),
            ("plugins.rs", "Dialog::new(\"Plugins\")"),
            ("web_plugins/mod.rs", "Dialog::new(\"Plugins\")"),
            ("mcp.rs", "Dialog::new(\"Allow the AI client?\")"),
            ("mcp.rs", "Dialog::new(\"Turn on the MCP server?\")"),
            ("views/layers.rs", "Dialog::new(title)"),
            (
                "views/machine_profile.rs",
                "Dialog::new(\"Update layers for the machine?\")",
            ),
        ];
        for (file, call) in sites {
            let text = std::fs::read_to_string(src.join(file)).unwrap_or_default();
            let i = text
                .find(call)
                .unwrap_or_else(|| panic!("{file}: {call} not found"));
            let near = &text[i..(i + call.len() + 140).min(text.len())];
            assert!(near.contains(".short()"), "{file}: {call} is not .short()");
        }
    }
}

#[cfg(test)]
mod fits_content {
    use super::*;
    use crate::testutil::Cleared as _;
    use std::cell::Cell;
    use std::rc::Rc;

    /// Does what a window system would with a pass's resize requests.
    fn resize(out: &egui::FullOutput, size: &Cell<Vec2>) {
        for c in out.viewport_output.values().flat_map(|v| &v.commands) {
            if let ViewportCommand::InnerSize(want) = c {
                size.set(*want);
            }
        }
    }

    /// #898: a fixed-size window gets shorter when its content does.
    #[test]
    fn a_window_shrinks_again() {
        let ctx = Context::default();
        ctx.set_embed_viewports(false);
        let size = Rc::new(Cell::new(vec2(360.0, 160.0)));
        let window = Rc::clone(&size);
        Context::set_immediate_viewport_renderer(move |ctx, child| {
            let id = child.ids.this;
            let rect = egui::Rect::from_min_size(Pos2::ZERO, window.get());
            let info = egui::ViewportInfo {
                inner_rect: Some(rect),
                ..Default::default()
            };
            let input = egui::RawInput {
                viewport_id: id,
                viewports: std::iter::once((id, info)).collect(),
                screen_rect: Some(rect),
                ..Default::default()
            };
            let mut show = child.viewport_ui_cb;
            let out = ctx.run_ui(input, |ui| show(ui)).cleared();
            resize(&out, &window);
        });
        let height = |rows: usize| {
            for _ in 0..4 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))),
                    ..Default::default()
                };
                let out = ctx
                    .run_ui(input, |ui| {
                        Dialog::new("Fits").resizable(false).show(ui.ctx(), |ui| {
                            for n in 0..rows {
                                ui.label(format!("Row {n}"));
                            }
                            ui.separator();
                        });
                    })
                    .cleared();
                resize(&out, &size);
            }
            size.get().y
        };
        let few = height(3);
        let many = height(20);
        assert!(many > few + 200.0, "{few} {many}");
        let again = height(3);
        assert!((again - few).abs() <= 1.0, "{few} {many} {again}");
    }
}

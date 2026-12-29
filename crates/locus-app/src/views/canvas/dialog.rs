// SPDX-License-Identifier: AGPL-3.0-or-later
//! The command dialog (M5 design §2, §6.6–6.9; #330): one Fusion-style
//! panel docked to the canvas's top-right corner for every dialog tool —
//! Offset, Move, Rotate, Scale, Pattern, Mirror, Text, Fillet and Chamfer.
//!
//! Every dialog is built from the same parts, matching the approved mockup:
//! a header with the tool's ribbon icon and its name in capitals (plus an
//! optional switch, e.g. Rectangular | Circular), label-column rows,
//! selection boxes ("4 curves ✕") and a footer with the Enter/Esc hint,
//! Cancel and a primary OK. It floats over the canvas, so the pointer over
//! it never reaches the canvas.

use locus_doc::{Document, EntityId, Geom};

use egui::{Align, Align2, Color32, Layout, Rect, RichText, Sense, Stroke, Ui, vec2};

/// The mockup's dialog width (`.dlg{width:268px}`); Text is 320.
pub(crate) const WIDTH: f32 = 268.0;
pub(crate) const WIDE: f32 = 320.0;

/// The accent and the ink drawn on it (`--accent`, `--accent-ink`).
pub(crate) fn accent(ui: &Ui) -> (Color32, Color32) {
    let t = crate::theme::tokens(ui);
    (t.accent, t.accent_ink)
}

/// Where [`command_dialog`] notes that the pointer is over it.
fn over_id() -> egui::Id {
    egui::Id::unique("command-dialog-over")
}

/// Where [`command_dialog`] notes the room it takes.
fn rect_id() -> egui::Id {
    egui::Id::unique("command-dialog-rect")
}

/// The part of the screen the dialog last drawn covers.
pub(crate) fn panel_rect(ctx: &egui::Context) -> Option<Rect> {
    ctx.data(|d| d.get_temp(rect_id()))
}

/// Whether the drawing is where a key press is meant: the pointer is on it,
/// or it has the keyboard, as it does after a handle is dragged, wherever
/// the pointer then rests (#962).
pub(crate) fn at_canvas(canvas: &egui::Response) -> bool {
    canvas.hovered() || canvas.has_focus()
}

/// Does a dialog tool read Enter and Esc this frame? With the pointer or the
/// keyboard on the canvas ([`at_canvas`]), or the pointer on the tool's
/// dialog while no field of it has the keyboard (#517: there they did
/// nothing).
pub(crate) fn takes_keys(ctx: &egui::Context, on_canvas: bool) -> bool {
    on_canvas
        || (ctx.data(|d| d.get_temp::<bool>(over_id())) == Some(true)
            && ctx.memory(|m| m.focused()).is_none())
}

/// The dialog tool's Esc and Enter this frame, consumed. Esc also reaches
/// it wherever the pointer is, while the drawing has the keyboard (#854).
pub(crate) fn esc_enter(ctx: &egui::Context, on_canvas: bool, esc_here: bool) -> (bool, bool) {
    use egui::{Key, Modifiers};
    let both = takes_keys(ctx, on_canvas);
    ctx.input_mut(|i| {
        (
            (both || esc_here) && i.consume_key(Modifiers::NONE, Key::Escape),
            both && i.consume_key(Modifiers::NONE, Key::Enter),
        )
    })
}

/// Where [`field_enter`] notes the field Enter was typed in.
fn entered_id() -> egui::Id {
    egui::Id::unique("command-dialog-enter")
}

/// Call on each of a dialog's value fields: Enter typed in it applies the
/// dialog (#1028), which [`take_enter`] then says. The key is consumed, so
/// nothing else acts on it.
pub(crate) fn field_enter(ui: &Ui, field: &egui::Response) {
    use egui::{Key, Modifiers};
    if field.lost_focus() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
        ui.data_mut(|d| d.insert_temp(entered_id(), field.id));
    }
}

/// The field Enter was typed in since the last call, if any.
pub(crate) fn take_enter(ctx: &egui::Context) -> Option<egui::Id> {
    ctx.data_mut(|d| {
        let field = d.get_temp(entered_id());
        d.remove::<egui::Id>(entered_id());
        field
    })
}

/// After applying: a refused value keeps its field, keys and all, as the
/// other value boxes do.
pub(crate) fn keep_refused(ctx: &egui::Context, field: Option<egui::Id>, applied: bool) {
    if let Some(id) = field.filter(|_| !applied) {
        ctx.memory_mut(|m| m.request_focus(id));
    }
}

/// What a dialog shows in its header.
pub(crate) struct Header<'a> {
    /// The ribbon action whose icon heads the dialog (`views::icons`).
    pub icon: &'static str,
    pub title: &'a str,
    pub width: f32,
}

impl<'a> Header<'a> {
    pub(crate) fn new(icon: &'static str, title: &'a str) -> Self {
        Self {
            icon,
            title,
            width: WIDTH,
        }
    }
    pub(crate) fn wide(mut self) -> Self {
        self.width = WIDE;
        self
    }
}

/// Draw a command dialog: `header`, then `extra` at the header's right end
/// (a mode switch, or nothing), then `add`'s body.
pub(crate) fn command_dialog<R>(
    ui: &Ui,
    rect: Rect,
    header: Header<'_>,
    extra: impl FnOnce(&mut Ui),
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let area = egui::Area::new(egui::Id::unique("command-dialog"))
        .order(egui::Order::Foreground)
        .anchor(
            Align2::RIGHT_TOP,
            rect.right_top().to_vec2() - ui.ctx().content_rect().right_top().to_vec2()
                + vec2(-12.0, 12.0),
        )
        .show(ui.ctx(), |ui| {
            egui::Frame::window(ui.style())
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    // A dialog, not a pane: fixed width, so wide content
                    // (the font list) wraps inside it.
                    ui.set_width(header.width);
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                        let ink = ui.visuals().strong_text_color();
                        crate::views::icons::paint(ui.painter(), r, header.icon, header.title, ink);
                        ui.label(RichText::new(header.title.to_uppercase()).strong());
                        ui.with_layout(Layout::right_to_left(Align::Center), extra);
                    });
                    ui.separator();
                    ui.spacing_mut().item_spacing.y = 4.0;
                    add(ui)
                })
                .inner
        });
    let over = area.response.contains_pointer();
    ui.ctx().data_mut(|d| {
        d.insert_temp(over_id(), over);
        d.insert_temp(rect_id(), area.response.rect);
    });
    area.inner
}

/// One dialog row: the app's form row (#517).
pub(crate) use crate::theme::form_row as row;

/// A selection box (`.selbox`): filled in the accent colour with a ✕ while
/// something is picked, dashed and muted while waiting for a pick. `active`
/// marks the box the next canvas click fills. Returns (box clicked, ✕
/// clicked): clicking the box makes it the one being picked, ✕ clears it.
pub(crate) fn selection(ui: &mut Ui, text: &str, filled: bool, active: bool) -> (bool, bool) {
    let (accent, accent_ink) = accent(ui);
    let font = egui::FontId::proportional(11.5);
    let on = if filled {
        accent_ink
    } else {
        ui.visuals().weak_text_color()
    };
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, on);
    let x_w = if filled { 14.0 } else { 0.0 };
    let size = vec2(galley.size().x + 16.0 + x_w, 22.0);
    let (r, resp) = ui.allocate_exact_size(size, Sense::click());
    let p = ui.painter();
    if filled {
        p.rect_filled(r, 4.0, accent);
    } else {
        p.rect_filled(r, 4.0, ui.visuals().extreme_bg_color);
        let stroke = Stroke::new(1.0, if active { accent } else { on });
        p.extend(egui::Shape::dashed_line(
            &[
                r.left_top(),
                r.right_top(),
                r.right_bottom(),
                r.left_bottom(),
                r.left_top(),
            ],
            stroke,
            3.0,
            2.0,
        ));
    }
    if active && filled {
        p.rect_stroke(
            r.expand(1.5),
            5.0,
            Stroke::new(1.5, accent),
            egui::StrokeKind::Outside,
        );
    }
    p.galley(
        r.left_center() + vec2(8.0, -galley.size().y / 2.0),
        galley,
        on,
    );
    let mut cleared = false;
    if filled {
        let xr = Rect::from_center_size(r.right_center() - vec2(10.0, 0.0), vec2(14.0, 14.0));
        // Painted, not a ✕ glyph: the bundled fonts lack it (tofu box).
        let k = xr.shrink(4.0);
        let x = Stroke::new(1.4, on);
        p.line_segment([k.left_top(), k.right_bottom()], x);
        p.line_segment([k.right_top(), k.left_bottom()], x);
        let hit = resp.clicked()
            && resp
                .interact_pointer_pos()
                .is_some_and(|q| xr.expand(2.0).contains(q));
        cleared = hit;
    }
    let resp = resp.on_hover_text(if filled {
        "Click to pick again; the cross clears"
    } else {
        "Pick on the canvas"
    });
    (resp.clicked() && !cleared, cleared)
}

/// The segmented switch (`.seg`) is the app's shared toggle (#384).
pub(crate) use crate::theme::segmented;

/// The footer (`.df`): "Enter OK · Esc cancel", Cancel, then the primary
/// OK. `ok` is `Err(why)` while OK can't run yet (shown on hover). Returns
/// (OK clicked, Cancel clicked).
pub(crate) fn footer(ui: &mut Ui, ok: Result<(), &str>) -> (bool, bool) {
    ui.separator();
    ui.horizontal(|ui| {
        ui.weak(RichText::new("Enter OK · Esc cancel").size(10.5));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let (accent, ink) = accent(ui);
            let btn = egui::Button::new(RichText::new("OK").color(ink)).fill(accent);
            let r = ui.add_enabled(ok.is_ok(), btn);
            let ok_clicked = match ok {
                Ok(()) => r.clicked(),
                Err(why) => {
                    r.on_disabled_hover_text(why);
                    false
                }
            };
            let cancel = ui.button("Cancel").clicked();
            (ok_clicked, cancel)
        })
        .inner
    })
    .inner
}

/// A footer with a single Close: for dialogs whose changes apply as you go
/// (editing placed text, a picked offset).
pub(crate) fn close_footer(ui: &mut Ui) -> bool {
    ui.separator();
    ui.horizontal(|ui| {
        ui.weak(RichText::new("Esc closes").size(10.5));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.button("Close").clicked()
        })
        .inner
    })
    .inner
}

/// "N curves" / "1 curve": a selection box's text (mockup: "4 curves").
pub(crate) fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// What an Objects box says of the selected `ids` (#874): the curves among
/// them, their points not counted; points alone are called points.
pub(crate) fn objects(doc: &Document, ids: impl IntoIterator<Item = EntityId>) -> String {
    let (mut curves, mut points) = (0, 0);
    for id in ids {
        match doc.entity(id).map(|e| &e.geom) {
            Some(Geom::Point { .. }) => points += 1,
            Some(_) => curves += 1,
            None => {}
        }
    }
    match (curves, points) {
        (0, 0) => "Select geometry".to_owned(),
        (0, n) => count(n, "point", "points"),
        (n, _) => count(n, "curve", "curves"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_read_naturally() {
        assert_eq!(count(1, "curve", "curves"), "1 curve");
        assert_eq!(count(4, "curve", "curves"), "4 curves");
        assert_eq!(count(0, "curve", "curves"), "0 curves");
    }

    /// Every dialog tool's header icon is a drawn ribbon icon, not a
    /// fallback initial (#330).
    #[test]
    fn dialog_icons_are_drawn() {
        for id in DIALOG_ICONS {
            assert!(crate::views::icons::has_icon(id), "{id} has no icon");
        }
    }

    const DIALOG_ICONS: [&str; 12] = [
        "modify.width",
        "modify.offset",
        "modify.move",
        "modify.rotate",
        "modify.scale",
        "sketch.pattern_rect",
        "sketch.pattern_circ",
        "sketch.pattern_path",
        "sketch.mirror",
        "sketch.text",
        "modify.fillet",
        "modify.chamfer",
    ];
}

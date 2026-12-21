// SPDX-License-Identifier: AGPL-3.0-or-later
//! The marking menu (design §4, #290): right-click (or a long press on
//! touch) opens a ring of eight actions around the pointer with a list
//! beneath it. Both come from the action registry (design §7.1).
//!
//! * The ring never changes ([`MARKING_RING`]); actions that can't run are
//!   dimmed, not moved.
//! * **Flick:** press the right button, move toward a slot and release, and
//!   it runs. Quicker than [`RING_AFTER_S`] nothing is drawn; held longer,
//!   the ring shows and stays while the pointer moves, with the slot it
//!   points at highlighted (#754). The list only comes with an open menu.
//! * A plain right-click leaves the menu open until a choice, a press
//!   outside it or Esc.

use crate::actions::{Cx, Item, MARKING_RING, Registry, Style, constraints_for, marking_list};
use keys::{Parts, navigate};

mod keys;
use egui::{Pos2, Vec2};

/// Distance from the centre to each ring button's inner edge, points.
const RING_PT: f32 = 56.0;
/// The same for N and S, which would otherwise reach over the diagonals
/// either side of them (#741): past the diagonals' outer edge, plus a gap.
const POLE_PT: f32 = RING_PT * std::f32::consts::FRAC_1_SQRT_2 + BUTTON.y + 4.4;
/// Releasing at least this far from the centre is a flick.
const FLICK_PT: f32 = 24.0;
/// The ring is drawn once the button has been held this long, s, moved or
/// not (#754). A flick that is over sooner shows nothing.
const RING_AFTER_S: f64 = 0.15;
const BUTTON: Vec2 = Vec2::new(96.0, 26.0);

/// How slot `k`'s button hangs off its anchor: it grows away from the
/// centre, so long labels never cover a neighbour.
fn pivot(k: usize) -> egui::Align2 {
    use egui::Align2 as A;
    [
        A::CENTER_BOTTOM,
        A::LEFT_BOTTOM,
        A::LEFT_CENTER,
        A::LEFT_TOP,
        A::CENTER_TOP,
        A::RIGHT_TOP,
        A::RIGHT_CENTER,
        A::RIGHT_BOTTOM,
    ][k % 8]
}

/// Which ring slot a pointer offset points at: 0 = N, clockwise (screen Y
/// grows downwards).
#[must_use]
pub fn slot(d: Vec2) -> usize {
    let a = d.x.atan2(-d.y).to_degrees().rem_euclid(360.0);
    ((a / 45.0).round() as usize) % 8
}

/// Where slot `k`'s button is centred, relative to the ring's centre.
fn offset(k: usize) -> Vec2 {
    let a = (k as f32 * 45.0).to_radians();
    let r = if k.is_multiple_of(4) {
        POLE_PT
    } else {
        RING_PT
    };
    Vec2::new(a.sin(), -a.cos()) * r
}

/// Where the menu is drawn: at `at`, moved in as a whole so that `bounds`
/// (ring and list, relative to the centre) stays on `canvas` (#741). On a
/// canvas too small for it, each part is clamped by its own area instead.
fn centre(at: Pos2, bounds: egui::Rect, canvas: egui::Rect) -> Pos2 {
    let (lo, hi) = (canvas.min - bounds.min, canvas.max - bounds.max);
    let fit = |v: f32, lo: f32, hi: f32| if lo <= hi { v.clamp(lo, hi) } else { v };
    Pos2::new(fit(at.x, lo.x, hi.x), fit(at.y, lo.y, hi.y))
}

/// What a held pointer aims at: nothing near the press point, else the ring
/// button under it (the ring may have moved in from an edge), else the slot
/// in its direction from the press point.
fn aimed(at: Pos2, pointer: Option<Pos2>, buttons: &[(usize, egui::Rect)]) -> Option<usize> {
    let p = pointer?;
    let moved = p - at;
    (moved.length() >= FLICK_PT).then(|| {
        buttons
            .iter()
            .find(|(_, r)| r.contains(p))
            .map_or_else(|| slot(moved), |(k, _)| *k)
    })
}

/// Draw and run the marking menu, if one is open.
pub fn show(ctx: &egui::Context, reg: &Registry, cx: &mut Cx<'_>) {
    let Some((m, rect)) = cx.state.marking() else {
        return;
    };
    let (pointer, released, now) = ctx.input(|i| {
        (
            i.pointer.latest_pos(),
            i.pointer.button_released(egui::PointerButton::Secondary),
            i.time,
        )
    });
    // The ring's buttons as drawn last frame, for this press only.
    let drawn_id = egui::Id::unique("locus-marking-drawn");
    let buttons = ctx
        .data(|d| d.get_temp::<(f64, Vec<(usize, egui::Rect)>)>(drawn_id))
        .filter(|(since, _)| *since == m.since)
        .map_or_else(Vec::new, |(_, b)| b);
    let mut held = m.held;
    if held && released {
        if let Some(k) = aimed(m.at, pointer, &buttons) {
            cx.state.close_marking();
            if let Some(a) = reg.get(MARKING_RING[k])
                && reg.enabled(a, cx.state).yes()
            {
                reg.run(a, cx);
            }
            return;
        }
        // A plain right-click: the menu stays open.
        cx.state.set_marking_held(false);
        held = false;
    }
    if held {
        ctx.request_repaint();
        if now - m.since < RING_AFTER_S {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                cx.state.close_marking();
            }
            return;
        }
    }
    let aim = if held {
        aimed(m.at, pointer, &buttons)
    } else {
        None
    };
    // Measured as drawn last frame: the labels and the list decide the size.
    let measured = egui::Id::unique("locus-marking-bounds");
    let at = ctx
        .data(|d| d.get_temp::<egui::Rect>(measured))
        .map_or(m.at, |b| centre(m.at, b, rect));
    if held && at.distance(m.at) > 0.5 {
        // Moved in from an edge: show where the flick is measured from.
        let layer = egui::LayerId::new(egui::Order::Foreground, drawn_id);
        let ink = ctx.global_style().visuals.strong_text_color();
        ctx.layer_painter(layer).circle_filled(m.at, 3.5, ink);
    }
    let mut ring: Vec<(usize, egui::Rect)> = Vec::new();
    let mut close = false;
    let mut areas: Vec<egui::Rect> = Vec::new();
    let mut bounds = egui::Rect::NOTHING;
    let mut parts = Parts::default();
    // The ring: one small area per slot, so the canvas stays clickable
    // between the buttons.
    for (k, id) in MARKING_RING.iter().enumerate() {
        let Some(a) = reg.get(id) else { continue };
        let anchor = at + offset(k);
        let r = egui::Area::new(egui::Id::unique(("locus-marking", k)))
            .order(egui::Order::Foreground)
            .pivot(pivot(k))
            .fixed_pos(anchor)
            .constrain_to(rect)
            .show(ctx, |ui| {
                let enabled = reg.enabled(a, cx.state);
                // Labels only: the web build's font has no glyphs for the icons.
                let label = reg.label(a, cx.state).into_owned();
                // One line, at the label's real width. An area offers the
                // width it had last time or the room to the canvas edge, and
                // a label wrapped to fit that is taller than its slot and
                // covers the next button (#754).
                let b = egui::Button::new(label)
                    .wrap_mode(egui::TextWrapMode::Extend)
                    .min_size(BUTTON)
                    .selected(aim == Some(k) && enabled.yes());
                let mut resp = ui.add_enabled(enabled.yes(), b);
                if let crate::actions::Enabled::No(why) = &enabled {
                    resp = resp.on_disabled_hover_text(why.as_ref());
                }
                if enabled.yes() {
                    parts.ring.push(resp.id);
                }
                ring.push((k, resp.rect));
                if resp.clicked() {
                    reg.run(a, cx);
                    close = true;
                }
            });
        let size = r.response.rect.size();
        bounds = bounds.union(pivot(k).anchor_size(offset(k).to_pos2(), size));
        areas.push(r.response.rect);
    }
    ctx.data_mut(|d| d.insert_temp(drawn_id, (m.since, ring)));
    // The list beneath the ring. While the button is held it is laid out
    // unseen, so the ring is already where it will be on release.
    let selected = !cx.state.selection.items.is_empty();
    let list_offset = Vec2::new(0.0, RING_PT + 2.0 * BUTTON.y);
    let list = egui::Area::new(egui::Id::unique("locus-marking-list"))
        .order(egui::Order::Foreground)
        .pivot(egui::Align2::CENTER_TOP)
        .fixed_pos(at + list_offset)
        .constrain_to(rect)
        .interactable(!held)
        .show(ctx, |ui| {
            if held {
                ui.set_invisible();
            }
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                crate::theme::menu_body(ui, (rect.height() - 16.0).max(48.0), |ui| {
                    ui.set_min_width(BUTTON.x);
                    if selected {
                        let fits = constraints_for(reg, cx.state);
                        let any = !fits.is_empty();
                        ui.add_enabled_ui(any, |ui| {
                            let r = crate::theme::menu_button(ui, "Constrain", |ui| {
                                let mut drawn = Vec::new();
                                for a in fits {
                                    let (ran, r) =
                                        crate::actions::show_one(ui, reg, cx, a, Style::Menu);
                                    close |= ran;
                                    drawn.push(r);
                                }
                                parts.sub = enabled_ids(&drawn);
                            })
                            .response
                            .on_disabled_hover_text("No constraint fits the selection");
                            if any {
                                parts.list.push(r.id);
                                parts.constrain = Some(r.id);
                            }
                        });
                    }
                    let items: &[Item] = marking_list(selected);
                    let mut drawn = Vec::new();
                    if crate::actions::show_into(ui, reg, cx, items, Style::Menu, &mut drawn) {
                        close = true;
                    }
                    parts.list.extend(enabled_ids(&drawn));
                });
            });
        });
    areas.push(list.response.rect);
    bounds = bounds.union(
        egui::Align2::CENTER_TOP.anchor_size(list_offset.to_pos2(), list.response.rect.size()),
    );
    if ctx.data(|d| d.get_temp(measured)) != Some(bounds) {
        ctx.data_mut(|d| d.insert_temp(measured, bounds));
        ctx.request_repaint();
    }
    let outside = ctx.input(|i| {
        i.pointer.any_pressed()
            && i.pointer
                .press_origin()
                .is_some_and(|p: Pos2| !areas.iter().any(|a| a.contains(p)))
    }) && !egui::Popup::is_any_open(ctx);
    let dismissed = if m.keys {
        navigate(ctx, &parts, close)
    } else {
        ctx.input(|i| i.key_pressed(egui::Key::Escape))
    };
    if close || (outside && !m.held) || dismissed {
        if m.keys {
            keys::finish(ctx, &parts);
        }
        cx.state.close_marking();
    }
}

fn enabled_ids(drawn: &[egui::Response]) -> Vec<egui::Id> {
    drawn.iter().filter(|r| r.enabled()).map(|r| r.id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::Registry;

    #[test]
    fn directions_map_to_the_eight_slots() {
        let r = 50.0;
        for k in 0..8 {
            assert_eq!(slot(offset(k)), k, "slot {k}");
            // A little either side still picks the same slot.
            let a = (k as f32 * 45.0 + 20.0).to_radians();
            assert_eq!(slot(Vec2::new(a.sin(), -a.cos()) * r), k);
        }
        assert_eq!(slot(Vec2::new(0.0, -r)), 0, "up is N");
        assert_eq!(slot(Vec2::new(r, 0.0)), 2, "right is E");
        assert_eq!(slot(Vec2::new(0.0, r)), 4, "down is S");
        assert_eq!(slot(Vec2::new(-r, -r)), 7, "up-left is NW");
    }

    /// The ring is the design's (§4) and every slot is a registry action.
    #[test]
    fn the_ring_is_the_designs() {
        let reg = Registry::default();
        let labels: Vec<&str> = MARKING_RING
            .iter()
            .map(|id| reg.get(id).map(|a| a.id.as_str()).unwrap_or("missing"))
            .collect();
        assert_eq!(
            labels,
            [
                "edit.repeat",
                "edit.undo",
                "modify.move",
                "modify.offset",
                "edit.delete",
                "modify.construction",
                "modify.trim",
                "constrain.dimension",
            ]
        );
    }
}

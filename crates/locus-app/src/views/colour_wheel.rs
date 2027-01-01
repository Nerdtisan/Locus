// SPDX-License-Identifier: AGPL-3.0-or-later
//! A colour wheel (#1085): hue round it, strength from the centre to the
//! rim, and a point for each colour. It knows nothing of what the colours
//! are for: it says which point was chosen and where it was moved to.
//!
//! Red is at the right and the hue goes round clockwise.

use crate::theme;
use crate::views::canvas::left_held;
use egui::{Color32, Pos2, Stroke, Ui, Vec2, pos2};

/// The wheel's width where there is room, and its least.
const SIZE: f32 = 240.0;
const LEAST: f32 = 120.0;
/// A point's radius, and the chosen one's.
const POINT: f32 = 7.0;
const CHOSEN: f32 = 10.0;
/// How far from a point's middle a press still takes it.
const REACH: f32 = 14.0;
/// Room round the disc for a point on the rim.
const MARGIN: f32 = CHOSEN + 2.0;
/// An arrow's step in degrees and in strength, and with Shift.
const TURN: (f64, f64) = (1.0, 15.0);
const OUT: (f64, f64) = (0.01, 0.1);

/// Hue in degrees, saturation and lightness in `0..=1`.
pub(super) fn to_hsl(rgb: [u8; 3]) -> (f64, f64, f64) {
    let [r, g, b] = rgb.map(|c| f64::from(c) / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let (l, d) = ((max + min) / 2.0, max - min);
    if d == 0.0 {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0, s.min(1.0), l)
}

pub(super) fn from_hsl(h: f64, s: f64, l: f64) -> [u8; 3] {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let h = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u8 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    [r, g, b].map(|v| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8)
}

/// One point: where it sits and what colour it is shown in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Dot {
    pub hue: f64,
    pub strength: f64,
    pub colour: [u8; 3],
}

/// What was done to the wheel in a frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Turned {
    /// The point chosen or moved, by its place in the list given.
    pub point: usize,
    /// Its new hue and strength, if it moved.
    pub to: Option<(f64, f64)>,
}

/// A drag of one point.
#[derive(Debug, Clone, Copy)]
struct Grab {
    point: usize,
    /// From the pointer to the point's middle, so a press doesn't jump it.
    off: Vec2,
    /// Where the pointer was when last read.
    last: Pos2,
}

/// What the wheel keeps between frames. Nothing runs while it isn't drawn.
#[derive(Default)]
pub(super) struct Wheel {
    /// The disc, and its width in pixels: painted once for each size.
    disc: Option<(usize, egui::TextureHandle)>,
    grab: Option<Grab>,
}

impl std::fmt::Debug for Wheel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Wheel").field("grab", &self.grab).finish()
    }
}

fn place(centre: Pos2, radius: f32, hue: f64, strength: f64) -> Pos2 {
    let a = (hue as f32).to_radians();
    let r = radius * strength as f32;
    pos2(centre.x + r * a.cos(), centre.y + r * a.sin())
}

/// The hue and strength under `p`; past the rim stays at the rim. At the
/// very middle there is no direction, so the hue stays as it was.
fn read(centre: Pos2, radius: f32, p: Pos2, was: f64) -> (f64, f64) {
    let v = p - centre;
    let r = v.length();
    let hue = match r < 0.5 {
        true => was,
        false => f64::from(v.y.atan2(v.x).to_degrees()).rem_euclid(360.0),
    };
    (hue, f64::from((r / radius).min(1.0)))
}

/// The disc at middle lightness, its edge smoothed over one pixel.
fn disc_image(side: usize) -> egui::ColorImage {
    let half = side as f64 / 2.0;
    let mut pixels = Vec::with_capacity(side * side);
    for y in 0..side {
        for x in 0..side {
            let (dx, dy) = (x as f64 + 0.5 - half, y as f64 + 0.5 - half);
            let r = dx.hypot(dy);
            let cover = (half - r + 0.5).clamp(0.0, 1.0);
            let [red, green, blue] = if cover > 0.0 {
                from_hsl(dy.atan2(dx).to_degrees(), (r / half).min(1.0), 0.5)
            } else {
                [0; 3]
            };
            let alpha = (cover * 255.0).round() as u8;
            pixels.push(Color32::from_rgba_unmultiplied(red, green, blue, alpha));
        }
    }
    egui::ColorImage::new([side, side], pixels)
}

impl Wheel {
    /// Is a point being dragged?
    #[cfg(test)]
    pub fn dragging(&self) -> bool {
        self.grab.is_some()
    }

    /// Draws the wheel with `dots`, `chosen` of them larger. The response is
    /// for the caller to name.
    pub fn ui(
        &mut self,
        ui: &mut Ui,
        dots: &[Dot],
        chosen: usize,
    ) -> (egui::Response, Option<Turned>) {
        // Smaller in a narrow pane, and in a short one, so that it can be
        // brought into view whole.
        let side = ui
            .available_width()
            .min(ui.clip_rect().height())
            .clamp(LEAST, SIZE);
        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(side), egui::Sense::click_and_drag());
        let (centre, radius) = (rect.center(), side / 2.0 - MARGIN);
        let mut out = self.pointer(ui, &resp, centre, radius, dots, chosen);
        if resp.has_focus() {
            out = out.or_else(|| keys(ui, &resp, dots, chosen));
        }
        if ui.is_rect_visible(rect) {
            self.paint(ui, centre, radius, dots, chosen);
        }
        (resp, out)
    }

    fn pointer(
        &mut self,
        ui: &mut Ui,
        resp: &egui::Response,
        centre: Pos2,
        radius: f32,
        dots: &[Dot],
        chosen: usize,
    ) -> Option<Turned> {
        let mut out = None;
        let (pressed, press, now) = ui.input(|i| {
            (
                i.pointer.button_pressed(egui::PointerButton::Primary),
                i.pointer.press_origin(),
                i.pointer.interact_pos(),
            )
        });
        if pressed
            && ui.is_enabled()
            && resp.contains_pointer()
            && let Some(at) = press.or(now)
        {
            let middle = |d: &Dot| place(centre, radius, d.hue, d.strength);
            // The nearest in reach; where two lie together, the chosen one.
            let near = dots
                .iter()
                .enumerate()
                .map(|(i, d)| (i, middle(d).distance(at)))
                .filter(|(_, gap)| *gap <= REACH)
                .min_by(|a, b| {
                    let first = |i: usize| usize::from(i != chosen);
                    a.1.total_cmp(&b.1).then(first(a.0).cmp(&first(b.0)))
                });
            let grab = match near {
                Some((point, _)) => {
                    out = Some(Turned { point, to: None });
                    Some(Grab {
                        point,
                        off: middle(&dots[point]) - at,
                        last: at,
                    })
                }
                // A press on the disc away from every point takes the
                // chosen one there; the corners round the disc do nothing.
                None if at.distance(centre) <= radius + MARGIN => dots.get(chosen).map(|d| {
                    let to = read(centre, radius, at, d.hue);
                    out = Some(Turned {
                        point: chosen,
                        to: Some(to),
                    });
                    Grab {
                        point: chosen,
                        off: Vec2::ZERO,
                        last: at,
                    }
                }),
                None => None,
            };
            if grab.is_some() {
                resp.request_focus();
            }
            self.grab = grab;
        }
        if let (Some(grab), Some(at)) = (self.grab.as_mut(), now)
            && at != grab.last
        {
            grab.last = at;
            if let Some(d) = dots.get(grab.point) {
                out = Some(Turned {
                    point: grab.point,
                    to: Some(read(centre, radius, at + grab.off, d.hue)),
                });
            }
        }
        // Only the left button's own release ends it (as on the canvas).
        if !left_held(ui) {
            self.grab = None;
        }
        out
    }

    fn paint(&mut self, ui: &Ui, centre: Pos2, radius: f32, dots: &[Dot], chosen: usize) {
        let across = (radius * 2.0 * ui.ctx().pixels_per_point()).round() as usize;
        if self.disc.as_ref().is_none_or(|(side, _)| *side != across) {
            let image = disc_image(across.max(1));
            let texture =
                ui.ctx()
                    .load_texture("locus-colour-wheel", image, egui::TextureOptions::LINEAR);
            self.disc = Some((across, texture));
        }
        let painter = ui.painter();
        let square = egui::Rect::from_center_size(centre, Vec2::splat(radius * 2.0));
        if let Some((_, texture)) = &self.disc {
            let whole = egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            painter.image(texture.id(), square, whole, Color32::WHITE);
        }
        painter.circle_stroke(centre, radius, Stroke::new(1.0, theme::tokens(ui).line));
        // White with a thin dark edge shows on every colour in both themes.
        let dark = Color32::from_black_alpha(170);
        let place = |d: &Dot| place(centre, radius, d.hue, d.strength);
        for d in dots {
            let p = place(d);
            painter.line_segment([centre, p], Stroke::new(3.0, dark));
            painter.line_segment([centre, p], Stroke::new(1.5, Color32::WHITE));
        }
        let point = |d: &Dot, size: f32| {
            let p = place(d);
            let [r, g, b] = d.colour;
            painter.circle_filled(p, size + 1.0, dark);
            painter.circle_filled(p, size, Color32::WHITE);
            painter.circle_filled(p, size - 2.5, dark);
            painter.circle_filled(p, size - 3.0, Color32::from_rgb(r, g, b));
        };
        // The chosen one over the others.
        for (i, d) in dots.iter().enumerate() {
            if i != chosen {
                point(d, POINT);
            }
        }
        if let Some(d) = dots.get(chosen) {
            point(d, CHOSEN);
        }
    }
}

/// Left and right turn the chosen point, up and down change its strength.
/// The arrows are the wheel's while it has the keyboard.
fn keys(ui: &Ui, resp: &egui::Response, dots: &[Dot], chosen: usize) -> Option<Turned> {
    use egui::{Key, Modifiers};
    ui.memory_mut(|m| {
        m.set_focus_lock_filter(
            resp.id,
            egui::EventFilter {
                horizontal_arrows: true,
                vertical_arrows: true,
                ..Default::default()
            },
        );
    });
    let (mut turn, mut out) = (0.0, 0.0);
    ui.input_mut(|i| {
        // Shift first: a plain pattern also takes a shifted press.
        for (with, by) in [(Modifiers::SHIFT, true), (Modifiers::NONE, false)] {
            let (t, o) = match by {
                true => (TURN.1, OUT.1),
                false => (TURN.0, OUT.0),
            };
            let mut count = |key| i.count_and_consume_key(with, key) as f64;
            turn += t * (count(Key::ArrowRight) - count(Key::ArrowLeft));
            out += o * (count(Key::ArrowUp) - count(Key::ArrowDown));
        }
    });
    if turn == 0.0 && out == 0.0 {
        return None;
    }
    let d = dots.get(chosen)?;
    let to = (
        (d.hue + turn).rem_euclid(360.0),
        (d.strength + out).clamp(0.0, 1.0),
    );
    Some(Turned {
        point: chosen,
        to: Some(to),
    })
}

/// The middle of the point for `hue` and `strength` on a wheel drawn in
/// `rect`, for tests to press on.
#[cfg(test)]
pub(super) fn point_in(rect: egui::Rect, hue: f64, strength: f64) -> Pos2 {
    place(rect.center(), rect.width() / 2.0 - MARGIN, hue, strength)
}

/// A place half as far again as the rim, along `hue`.
#[cfg(test)]
pub(super) fn past_rim(rect: egui::Rect, hue: f64) -> Pos2 {
    let rim = point_in(rect, hue, 1.0);
    rim + (rim - rect.center()) * 0.5
}

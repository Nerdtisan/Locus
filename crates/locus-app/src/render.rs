// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canvas drawing with the egui painter (ADR 0001, #66): sketch entities,
//! construction dashes, the fully-constrained colour, constraint glyphs and
//! dimensions.
//!
//! Everything is culled against the visible world rectangle first, and curves
//! are flattened with a screen-space tolerance, so cost follows what is on
//! screen rather than the document size.

use crate::scene::{Annot, DimKind, Handle, Item, Scene, Shape, Symbol};
use crate::settings::Units;
use crate::view::View;
use crate::views::canvas::cover::{Cover, Curve};
use crate::views::canvas::reach::Reach;
use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Shape as EShape, Stroke, Vec2 as EVec2};
use locus_doc::{ConstraintId, Edge};
use locus_geom::{Aabb, Arc, Circle, Cubic, Vec2};
use std::cell::OnceCell;
use std::collections::BTreeSet;

/// A constraint symbol's badge size, its offset from the anchor and the
/// spacing of several symbols on one anchor (screen points; mockup: 16).
/// Samples per pixel the window is drawn with (#617): stroke previews are
/// bare triangles (#600), so without multisampling an edge is jagged and a
/// line under a pixel wide can vanish between pixel centres. Four samples
/// keep any line of a quarter pixel or more, and add no seams between the
/// "covered once" triangles. The web build has no multisampling in eframe
/// 0.35, so it draws as before.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) const MSAA_SAMPLES: u16 = 4;

/// How a GPU decides which pixels a triangle covers (#617): the sample
/// points of each pixel, as offsets from its top-left corner.
#[cfg(test)]
pub(crate) mod coverage {
    use egui::Pos2;

    /// One sample at the pixel centre: no multisampling.
    pub(crate) const CENTRE: &[(f32, f32)] = &[(0.5, 0.5)];

    /// The standard 4x pattern (D3D/Vulkan), in sixteenths from the centre.
    pub(crate) const FOUR: &[(f32, f32)] = &[
        (0.5 - 2.0 / 16.0, 0.5 - 6.0 / 16.0),
        (0.5 + 6.0 / 16.0, 0.5 - 2.0 / 16.0),
        (0.5 - 6.0 / 16.0, 0.5 + 2.0 / 16.0),
        (0.5 + 2.0 / 16.0, 0.5 + 6.0 / 16.0),
    ];

    /// The samples for `n` per pixel.
    pub(crate) fn pattern(n: u16) -> &'static [(f32, f32)] {
        if n >= 4 { FOUR } else { CENTRE }
    }

    fn inside(t: &[Pos2; 3], x: f32, y: f32) -> bool {
        let e = |a: Pos2, b: Pos2| (b.x - a.x) * (y - a.y) - (b.y - a.y) * (x - a.x);
        let s = [e(t[0], t[1]), e(t[1], t[2]), e(t[2], t[0])];
        s.iter().all(|v| *v >= 0.0) || s.iter().all(|v| *v <= 0.0)
    }

    /// Covered fraction of each pixel of a `w` x `h` image, with `samples`.
    pub(crate) fn raster(
        tris: &[[Pos2; 3]],
        w: usize,
        h: usize,
        samples: &[(f32, f32)],
    ) -> Vec<f32> {
        let mut hit = vec![0u32; w * h];
        for t in tris {
            let lo = |f: fn(&Pos2) -> f32| t.iter().map(f).fold(f32::INFINITY, f32::min);
            let hi = |f: fn(&Pos2) -> f32| t.iter().map(f).fold(f32::NEG_INFINITY, f32::max);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let span = |a: f32, b: f32, n: usize| {
                (a.floor().max(0.0) as usize)..((b.ceil().max(0.0) as usize).min(n))
            };
            for j in span(lo(|p| p.y), hi(|p| p.y), h) {
                for i in span(lo(|p| p.x), hi(|p| p.x), w) {
                    #[allow(clippy::cast_precision_loss)]
                    let (x, y) = (i as f32, j as f32);
                    for (k, (dx, dy)) in samples.iter().enumerate() {
                        // Each point once (#600): a sample counts once.
                        if inside(t, x + dx, y + dy) {
                            hit[j * w + i] |= 1 << k;
                        }
                    }
                }
            }
        }
        #[allow(clippy::cast_precision_loss)]
        let n = samples.len() as f32;
        #[allow(clippy::cast_precision_loss)]
        hit.into_iter().map(|b| b.count_ones() as f32 / n).collect()
    }

    /// The true covered fraction, 8 x 8 samples a pixel.
    pub(crate) fn truth(tris: &[[Pos2; 3]], w: usize, h: usize) -> Vec<f32> {
        let mut out = vec![0.0; w * h];
        for a in 0..8u8 {
            let s: Vec<(f32, f32)> = (0..8u8)
                .map(|b| ((f32::from(a) + 0.5) / 8.0, (f32::from(b) + 0.5) / 8.0))
                .collect();
            for (o, v) in out.iter_mut().zip(raster(tris, w, h, &s)) {
                *o += v / 8.0;
            }
        }
        out
    }

    /// Pixels at least `min` covered that the samples miss entirely: a line
    /// lost there.
    pub(crate) fn lost(
        tris: &[[Pos2; 3]],
        w: usize,
        h: usize,
        samples: &[(f32, f32)],
        min: f32,
    ) -> usize {
        let got = raster(tris, w, h, samples);
        truth(tris, w, h)
            .iter()
            .zip(got)
            .filter(|(t, g)| **t >= min && *g == 0.0)
            .count()
    }
}

const GLYPH_SIZE: f32 = 16.0;
const GLYPH_GAP: f32 = 12.0;
const GLYPH_PITCH: f32 = 18.0;

/// Which annotations to draw (Display ▾, M5 design §2.4, #328).
#[derive(Clone, Copy, Debug)]
pub struct Show {
    pub dimensions: bool,
    pub symbols: bool,
}

/// Where the annotations landed this frame (screen points).
#[derive(Debug, Default)]
pub struct AnnotRects {
    pub dims: Vec<(ConstraintId, Rect)>,
    pub glyphs: Vec<(ConstraintId, Symbol, Rect)>,
}

/// Colours for one theme. Fusion convention: under-constrained geometry in
/// blue, fully constrained in the text colour, construction dashed.
///
/// Every colour drawn on the canvas is at least 3.2:1 against `background`
/// (WCAG 1.4.11; 4.7:1 in high contrast), and a test holds them to it
/// (#642). Layer and object colours are the user's own and are not touched.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub background: Color32,
    pub free: Color32,
    pub constrained: Color32,
    pub construction: Color32,
    pub hover: Color32,
    pub selected: Color32,
    pub dim: Color32,
    pub dim_driven: Color32,
    pub glyph_fill: Color32,
    /// Outline of a constraint symbol's badge (#329).
    pub glyph_line: Color32,
    pub glyph_text: Color32,
    /// Constraints and geometry the solver reports as conflicting (#72).
    pub conflict: Color32,
    /// A box drag that selects what it wholly encloses, and one that
    /// selects what it touches.
    pub window: Color32,
    pub crossing: Color32,
    /// The move handle's two axes.
    pub axis_x: Color32,
    pub axis_y: Color32,
}

impl Palette {
    /// The colours of the theme the canvas is drawn in, high contrast
    /// included.
    pub fn themed(ctx: &egui::Context, dark: bool) -> Self {
        Self::with(dark, crate::theme::high_contrast(ctx))
    }

    pub fn with(dark: bool, high: bool) -> Self {
        let rgb = Color32::from_rgb;
        match (dark, high) {
            (true, _) => Self {
                background: if high {
                    Color32::BLACK
                } else {
                    Color32::from_gray(24)
                },
                free: rgb(96, 165, 250),
                constrained: Color32::from_gray(235),
                construction: rgb(200, 120, 230),
                hover: rgb(255, 210, 90),
                selected: rgb(255, 150, 40),
                dim: rgb(120, 200, 140),
                dim_driven: Color32::from_gray(140),
                // The mockup's panel, line and muted ink (M5 design §2, #329).
                glyph_fill: rgb(42, 47, 56),
                glyph_line: if high {
                    rgb(117, 122, 132)
                } else {
                    rgb(102, 108, 118)
                },
                glyph_text: rgb(154, 163, 179),
                conflict: rgb(255, 85, 85),
                window: rgb(70, 140, 240),
                crossing: rgb(70, 190, 110),
                axis_x: rgb(230, 80, 80),
                axis_y: rgb(80, 190, 90),
            },
            (false, false) => Self {
                background: Color32::from_gray(250),
                free: rgb(25, 100, 200),
                constrained: Color32::from_gray(20),
                construction: rgb(150, 60, 190),
                hover: rgb(181, 126, 0),
                selected: rgb(227, 99, 0),
                dim: rgb(20, 130, 60),
                dim_driven: Color32::from_gray(120),
                glyph_fill: rgb(246, 247, 249),
                glyph_line: rgb(134, 138, 144),
                glyph_text: rgb(95, 104, 120),
                conflict: rgb(210, 30, 30),
                window: rgb(68, 137, 235),
                crossing: rgb(57, 155, 90),
                axis_x: rgb(230, 80, 80),
                axis_y: rgb(65, 155, 73),
            },
            (false, true) => Self {
                background: Color32::WHITE,
                free: rgb(25, 100, 200),
                constrained: Color32::BLACK,
                construction: rgb(150, 60, 190),
                hover: rgb(151, 105, 0),
                selected: rgb(188, 82, 0),
                dim: rgb(20, 130, 60),
                dim_driven: Color32::from_gray(114),
                glyph_fill: rgb(246, 247, 249),
                glyph_line: rgb(110, 113, 118),
                glyph_text: rgb(95, 104, 120),
                conflict: rgb(210, 30, 30),
                window: rgb(56, 113, 194),
                crossing: rgb(47, 129, 74),
                axis_x: rgb(197, 68, 68),
                axis_y: rgb(54, 129, 61),
            },
        }
    }
}

/// How an item is emphasised (#67).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Emphasis {
    None,
    #[allow(dead_code)] // set by picking (#67)
    Hover,
    #[allow(dead_code)] // set by selection (#67)
    Selected,
    /// Part of a conflicting or refused constraint set (#72).
    Conflict,
    /// Not drawn (Display ▾ Points off, #328).
    Hidden,
    /// A source a boolean's result replaces (#602): dimmed and dashed.
    Replaced,
    /// An object whose outline is hidden (#698): a faint guide.
    Unstroked,
}

pub struct Frame<'a> {
    pub painter: &'a Painter,
    pub view: &'a View,
    pub rect: Rect,
    pub pal: Palette,
    pub units: Units,
}

/// Whether selected items are few enough for the halo, casing and rings.
fn full_look(emphases: &[Emphasis]) -> bool {
    let picked = emphases.iter().filter(|e| **e == Emphasis::Selected);
    picked.take(FULL_LOOK_MAX + 1).count() <= FULL_LOOK_MAX
}

const STROKE_W: f32 = 1.6;
/// How the three states differ without relying on colour (#642, WCAG
/// 1.4.1): a hovered curve is a little thicker, a selected one is twice as
/// thick as an ordinary one, with a casing in the canvas colour (so it
/// shows over a wide stroke or a fill of a similar colour) and a halo.
pub(crate) const HOVER_W: f32 = STROKE_W + 0.8;
pub(crate) const SELECTED_W: f32 = 3.2;
pub(crate) const CASING_PT: f32 = 1.2;
/// A hovered curve's casing: thinner than a selected one's, and with no
/// halo, so hover stays the weaker of the two (#926).
pub(crate) const HOVER_CASING_PT: f32 = 0.8;
pub(crate) const HALO_PT: f32 = 6.0;
/// Past this many selected items (Select all on a big drawing) the halo,
/// the casing and the rings round points are left out: they are the extra
/// cost of a selection, and in a mass of selected lines they only blur. The
/// thicker line stays, so selected still differs from the rest.
pub(crate) const FULL_LOOK_MAX: usize = 400;

/// One canvas handle (#470, M6 design §12): `HANDLE_PX` across, filled
/// with `fill` and outlined in `outline` (the canvas colour) so it reads
/// over fills and strokes. Anchors are squares, control points circles.
pub fn handle_mark(painter: &Painter, at: Pos2, kind: Handle, fill: Color32, outline: Color32) {
    use crate::theme::{HANDLE_OUTLINE_PX, HANDLE_PX};
    let stroke = Stroke::new(HANDLE_OUTLINE_PX, outline);
    match kind {
        Handle::Anchor => {
            let r = Rect::from_center_size(at, EVec2::splat(HANDLE_PX));
            painter.rect(r, 0.0, fill, stroke, egui::StrokeKind::Outside);
        }
        Handle::Control => {
            painter.circle(at, HANDLE_PX / 2.0, fill, stroke);
        }
    }
}
const DASH: (f32, f32) = (7.0, 4.0);
/// Max distance, in points, between a flattened curve and the true curve.
const FLATNESS_PT: f64 = 0.2;
const MAX_SEGMENTS: usize = 2048;

fn intersects(b: &Aabb, lo: Vec2, hi: Vec2) -> bool {
    b.max.x >= lo.x && b.min.x <= hi.x && b.max.y >= lo.y && b.min.y <= hi.y
}

/// How far outside the canvas geometry is still drawn, in points: enough
/// for stroke joins and dashes, small enough that every coordinate given
/// to the f32 painter stays near the canvas (#333).
const CLIP_PAD_PT: f64 = 64.0;
/// Above this screen radius a circle or arc is sampled only where it can
/// be seen, and a Bézier is split until its pieces are this small.
const HUGE_PT: f64 = 20_000.0;

/// The part of segment `a`–`b` inside the box `lo`–`hi` (Liang–Barsky), in
/// world mm (f64), or `None` when it misses the box.
fn clip(a: Vec2, b: Vec2, lo: Vec2, hi: Vec2) -> Option<(Vec2, Vec2)> {
    let d = b - a;
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (p, q) in [
        (-d.x, a.x - lo.x),
        (d.x, hi.x - a.x),
        (-d.y, a.y - lo.y),
        (d.y, hi.y - a.y),
    ] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                t0 = t0.max(r);
            } else {
                t1 = t1.min(r);
            }
            if t0 > t1 {
                return None;
            }
        }
    }
    Some((a + d * t0, a + d * t1))
}

/// The angle intervals of an arc from `a0` sweeping `sweep` (radians, ≥ 0)
/// that fall inside the window `w0`..`w1` (any turn).
fn arc_window(a0: f64, sweep: f64, w0: f64, w1: f64) -> Vec<(f64, f64)> {
    use std::f64::consts::TAU;
    let shift = ((a0 - w0) / TAU).floor() * TAU;
    let mut out = Vec::new();
    for k in -1..=2 {
        let off = shift + f64::from(k) * TAU;
        let lo = a0.max(w0 + off);
        let hi = (a0 + sweep).min(w1 + off);
        if hi > lo {
            out.push((lo, hi));
        }
    }
    out
}

impl Frame<'_> {
    fn s(&self, p: Vec2) -> Pos2 {
        self.view.to_screen(p, self.rect)
    }

    /// World rectangle currently visible, padded by `pad_pt` points.
    fn visible(&self, pad_pt: f64) -> (Vec2, Vec2) {
        let pad = pad_pt / self.view.pt_per_mm;
        let lo = self.view.to_world(self.rect.left_bottom(), self.rect);
        let hi = self.view.to_world(self.rect.right_top(), self.rect);
        (lo - Vec2::new(pad, pad), hi + Vec2::new(pad, pad))
    }

    fn colour(&self, item: &Item, emphasis: Emphasis) -> Color32 {
        match emphasis {
            Emphasis::Conflict => self.pal.conflict,
            Emphasis::Selected => self.pal.selected,
            Emphasis::Hover => self.pal.hover,
            Emphasis::Hidden => Color32::TRANSPARENT,
            Emphasis::Replaced => self.pal.free.gamma_multiply(0.45),
            Emphasis::Unstroked if item.constrained => self.pal.constrained.gamma_multiply(0.35),
            Emphasis::Unstroked => self.pal.free.gamma_multiply(0.35),
            Emphasis::None if item.construction => self.pal.construction,
            Emphasis::None if item.constrained => self.pal.constrained,
            Emphasis::None => self.pal.free,
        }
    }

    /// Draw the geometry, calling `emphasis` for each visible item. Bézier
    /// handles are left to [`Frame::draw_handles`], so they go on top of
    /// their guide lines. A boolean's result outline is a solid line like
    /// any other curve (#866), so solid is what is cut and dimmed dashes are
    /// what isn't; `hidden_outlines` shows a hidden one faintly (#698).
    pub fn draw_items(
        &self,
        scene: &Scene,
        emphasis: impl Fn(&Item) -> Emphasis,
        hidden_outlines: bool,
        cover: &Cover,
    ) -> usize {
        let (lo, hi) = self.visible(4.0);
        let mut drawn = 0;
        let emphases: Vec<Emphasis> = scene.items.iter().map(emphasis).collect();
        let full_look = full_look(&emphases);
        // Replaced sources first, then the results' outlines over them, then
        // everything else, so a selected source still shows on its outline.
        let order = |replaced: bool| {
            scene
                .items
                .iter()
                .zip(emphases.iter().copied())
                .filter(move |(_, e)| (*e == Emphasis::Replaced) == replaced)
                .map(Some)
        };
        let parts = order(true).chain(std::iter::once(None)).chain(order(false));
        // Pointed-at curves are drawn last, together, on top.
        let mut lit = Vec::new();
        for part in parts {
            let Some((item, e)) = part else {
                self.draw_results(scene, hidden_outlines, cover);
                continue;
            };
            if item.handle.is_some() || !intersects(&item.bbox, lo, hi) {
                continue;
            }
            if e == Emphasis::Hidden {
                continue;
            }
            drawn += 1;
            if e == Emphasis::Hover {
                lit.push((item.shape, item.construction));
                continue;
            }
            let colour = self.colour(item, e);
            let selected = e == Emphasis::Selected;
            let width = match e {
                Emphasis::None | Emphasis::Replaced | Emphasis::Unstroked => STROKE_W,
                Emphasis::Selected => SELECTED_W,
                _ => STROKE_W + 1.2,
            };
            let dashed = item.construction || e == Emphasis::Replaced;
            // Only what shows of a covered line (#875); pointed at or
            // selected, all of it, on top.
            let runs = cover
                .shows(Curve::Item(item.id))
                .filter(|_| matches!(e, Emphasis::None | Emphasis::Replaced));
            let draw = |stroke: Stroke, dashed: bool| match (runs, item.shape) {
                (Some(runs), _) => {
                    for run in runs {
                        self.world_polyline(run, stroke, dashed);
                    }
                }
                (None, Shape::Line(l)) => self.world_polyline(&[l.a, l.b], stroke, dashed),
                (None, Shape::Circle(c)) => self.circle(c, stroke, dashed),
                (None, Shape::Arc(a)) => self.arc(a, stroke, dashed),
                (None, Shape::Cubic(c)) => self.cubic(&c, stroke, dashed),
                (None, Shape::Point(_)) => {}
            };
            if selected && full_look {
                // Under the line: a halo, then a casing in the canvas
                // colour that keeps it apart from a wide stroke or a fill
                // of a similar colour. Both solid, even for construction.
                let c = self.pal.selected;
                let halo = Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 80);
                draw(Stroke::new(width + HALO_PT, halo), false);
                draw(
                    Stroke::new(width + 2.0 * CASING_PT, self.pal.background),
                    false,
                );
            }
            let stroke = Stroke::new(width, colour);
            match item.shape {
                Shape::Point(p) => self.point_mark(item, e, p, full_look),
                _ => draw(stroke, dashed),
            }
            // What a boolean leaves of a source it replaces in part (#866):
            // drawn as any line, over the dimmed whole.
            if e == Emphasis::Replaced
                && let Some(left) = scene.replaced.kept.get(&item.id)
            {
                let stroke = Stroke::new(STROKE_W, self.colour(item, Emphasis::None));
                for (n, s) in left.iter().enumerate() {
                    if let Some(runs) = cover.shows(Curve::Left(item.id, n)) {
                        for run in runs {
                            self.world_polyline(run, stroke, false);
                        }
                        continue;
                    }
                    match Shape::from(*s) {
                        Shape::Line(l) => self.world_polyline(&[l.a, l.b], stroke, false),
                        Shape::Arc(a) => self.arc(a, stroke, false),
                        Shape::Cubic(c) => self.cubic(&c, stroke, false),
                        Shape::Circle(_) | Shape::Point(_) => {}
                    }
                }
            }
        }
        let shapes: Vec<Shape> = lit.iter().map(|&(s, _)| s).collect();
        let of = |n: usize, _: &Item| emphases.get(n).copied().unwrap_or(Emphasis::None);
        self.lit(&lit, || self.marks_near(scene, of, || full_look, &shapes));
        drawn
    }

    /// The marker of point item `item` at `p`.
    fn point_mark(&self, item: &Item, e: Emphasis, p: Vec2, full_look: bool) {
        let colour = self.colour(item, e);
        if item.owned_point && e == Emphasis::None {
            // Endpoints and centres are by far the most numerous items; a
            // square is two triangles, a circle is a fan.
            let r = Rect::from_center_size(self.s(p), EVec2::splat(3.2));
            self.painter.rect_filled(r, 0.0, colour);
            return;
        }
        let ring = e == Emphasis::Selected && full_look;
        let (r, at) = (if ring { 4.4 } else { 3.4 }, self.s(p));
        if ring {
            self.painter
                .circle_filled(at, r + CASING_PT, self.pal.background);
        }
        self.painter.circle_filled(at, r, colour);
    }

    /// Paint again the point markers that the lit curves in `lit` run over,
    /// so that a pointed-at line does not hide its ends (#926). Only points
    /// already shown; Bézier handles are drawn elsewhere. `of` and
    /// `full_look` are asked only about the points the curves reach.
    fn marks_near(
        &self,
        scene: &Scene,
        of: impl Fn(usize, &Item) -> Emphasis,
        full_look: impl Fn() -> bool,
        lit: &[Shape],
    ) {
        // Past the limit there is no casing, and the search would be long.
        if lit.is_empty() || lit.len() > FULL_LOOK_MAX {
            return;
        }
        // Half a cased line and the widest marker.
        let reach = f64::from(HOVER_W / 2.0 + HOVER_CASING_PT + 4.4 + CASING_PT);
        let reach = reach / self.view.pt_per_mm;
        let index = Reach::new(lit, reach, self.visible(4.0));
        for (n, item) in scene.items.iter().enumerate() {
            let Shape::Point(p) = item.shape else {
                continue;
            };
            if item.handle.is_some() || !index.runs_over(p) {
                continue;
            }
            // A pointed-at point is lit itself, on top of these.
            let e = of(n, item);
            if matches!(e, Emphasis::Hidden | Emphasis::Hover) {
                continue;
            }
            let ring = e == Emphasis::Selected && full_look();
            self.point_mark(item, e, p, ring);
        }
    }

    /// [`Self::marks_near`] for an outline lit by [`Self::draw_lit`].
    pub fn draw_marks_over(
        &self,
        scene: &Scene,
        emphasis: impl Fn(&Item) -> Emphasis,
        lit: &[Shape],
    ) {
        // Counted only if a selected point is reached, and then once.
        let few = OnceCell::new();
        let count = || {
            *few.get_or_init(|| {
                let all: Vec<Emphasis> = scene.items.iter().map(&emphasis).collect();
                full_look(&all)
            })
        };
        self.marks_near(scene, |_, item| emphasis(item), count, lit);
    }

    /// Booleans' result outlines (#602), in the colour of the curves they
    /// came from.
    fn draw_results(&self, scene: &Scene, hidden_outlines: bool, cover: &Cover) {
        if scene.results.is_empty() {
            return;
        }
        let constrained: std::collections::HashSet<_> = scene
            .items
            .iter()
            .filter(|i| i.constrained)
            .map(|i| i.id)
            .collect();
        for r in &scene.results {
            if r.style.stroke_off && !hidden_outlines {
                continue;
            }
            let segs = r.paths.iter().enumerate();
            for (curve, seg) in segs.flat_map(|(p, path)| {
                let at = move |(n, s)| (Curve::Result(r.tag, p, n), s);
                path.segs.iter().enumerate().map(at)
            }) {
                let colour = if constrained.contains(&seg.entity) {
                    self.pal.constrained
                } else {
                    self.pal.free
                };
                let fade = if r.style.stroke_off { 0.35 } else { 1.0 };
                let stroke = Stroke::new(STROKE_W, colour.gamma_multiply(fade));
                // Hidden outlines stay visible over a cover (#875).
                if let Some(runs) = cover.shows(curve).filter(|_| !r.style.stroke_off) {
                    for run in runs {
                        self.world_polyline(run, stroke, false);
                    }
                    continue;
                }
                use locus_export::pipeline::Shape as Out;
                match seg.shape {
                    Out::Line(l) => self.world_polyline(&[l.a, l.b], stroke, false),
                    Out::Circle(c) => self.circle(c, stroke, false),
                    Out::Arc(a) => self.arc(a, stroke, false),
                    Out::Cubic(c) => self.cubic(&c, stroke, false),
                }
            }
        }
    }

    /// Filled triangles given in world mm (the stroke preview, #428); those
    /// wholly outside the view are skipped.
    pub fn draw_triangles<'a>(&self, parts: impl Iterator<Item = (&'a [[Vec2; 3]], Color32)>) {
        let (lo, hi) = self.visible(4.0);
        let mut mesh = egui::Mesh::default();
        for (t, colour) in parts.flat_map(|(tris, c)| tris.iter().map(move |t| (t, c))) {
            let all = |f: &dyn Fn(&Vec2) -> bool| t.iter().all(f);
            if all(&|p| p.x < lo.x)
                || all(&|p| p.x > hi.x)
                || all(&|p| p.y < lo.y)
                || all(&|p| p.y > hi.y)
            {
                continue;
            }
            let Ok(i) = u32::try_from(mesh.vertices.len()) else {
                break;
            };
            for p in t {
                mesh.colored_vertex(self.s(*p), colour);
            }
            mesh.add_triangle(i, i + 1, i + 2);
        }
        self.painter.add(mesh);
    }

    /// A polyline given in world mm: each segment is clipped to the padded
    /// view in f64 first, and the visible runs are drawn (#333).
    pub(crate) fn world_polyline(&self, pts: &[Vec2], stroke: Stroke, dashed: bool) {
        let (lo, hi) = self.visible(CLIP_PAD_PT);
        let mut run: Vec<Pos2> = Vec::new();
        let mut last: Option<Vec2> = None;
        for w in pts.windows(2) {
            match clip(w[0], w[1], lo, hi) {
                Some((p, q)) => {
                    if last != Some(p) && run.len() > 1 {
                        self.polyline(std::mem::take(&mut run), stroke, dashed);
                    }
                    if last != Some(p) {
                        run.clear();
                        run.push(self.s(p));
                    }
                    run.push(self.s(q));
                    last = Some(q);
                }
                None => {
                    if run.len() > 1 {
                        self.polyline(std::mem::take(&mut run), stroke, dashed);
                    }
                    run.clear();
                    last = None;
                }
            }
        }
        if run.len() > 1 {
            self.polyline(run, stroke, dashed);
        }
    }

    /// The angle window (radians) of a huge circle of `r` mm about `c` that
    /// can be seen, or `None` when none of it can. Small ones are seen whole.
    fn visible_angles(&self, c: Vec2, r: f64) -> Option<(f64, f64)> {
        use std::f64::consts::PI;
        if r * self.view.pt_per_mm < HUGE_PT {
            return Some((0.0, 2.0 * PI));
        }
        let (lo, hi) = self.visible(CLIP_PAD_PT);
        let half_diag = (hi - lo).length() / 2.0;
        let mid = (lo + hi) * 0.5;
        let d = mid - c;
        let dist = d.length();
        if (dist - r).abs() > half_diag {
            return None;
        }
        let around = d.y.atan2(d.x);
        // Twice the angle the view subtends, so the run reaches past it.
        let h = (2.0 * half_diag / r).min(PI);
        Some((around - h, around + h))
    }

    /// Sample `c + r·(cos, sin)` over `a0`..`a1` finely enough on screen.
    fn arc_points(&self, c: Vec2, r: f64, a0: f64, a1: f64) -> Vec<Vec2> {
        let n = Self::segments(r * self.view.pt_per_mm, a1 - a0);
        (0..=n)
            .map(|i| c + Vec2::from_angle(a0 + (a1 - a0) * i as f64 / n as f64) * r)
            .collect()
    }

    fn polyline(&self, pts: Vec<Pos2>, stroke: Stroke, dashed: bool) {
        if dashed {
            self.painter
                .extend(EShape::dashed_line(&pts, stroke, DASH.0, DASH.1));
        } else {
            self.painter.add(EShape::line(pts, stroke));
        }
    }

    /// Segment count so the chord error stays under [`FLATNESS_PT`].
    fn segments(radius_pt: f64, sweep: f64) -> usize {
        let r = radius_pt.max(FLATNESS_PT * 2.0);
        let step = 2.0 * (1.0 - FLATNESS_PT / r).clamp(-1.0, 1.0).acos();
        ((sweep / step.max(1e-4)).ceil() as usize).clamp(4, MAX_SEGMENTS)
    }

    fn circle(&self, c: Circle, stroke: Stroke, dashed: bool) {
        let r_pt = c.radius * self.view.pt_per_mm;
        if r_pt < 0.5 {
            self.painter
                .circle_filled(self.s(c.center), stroke.width * 0.6, stroke.color);
            return;
        }
        if !dashed && r_pt < 4000.0 {
            self.painter
                .circle_stroke(self.s(c.center), r_pt as f32, stroke);
            return;
        }
        // Huge on screen (#333): only the part that can be seen.
        if let Some((a0, a1)) = self.visible_angles(c.center, c.radius) {
            let pts = self.arc_points(c.center, c.radius, a0, a1);
            self.world_polyline(&pts, stroke, dashed);
        }
    }

    fn arc(&self, a: Arc, stroke: Stroke, dashed: bool) {
        let r_pt = a.radius() * self.view.pt_per_mm;
        let sweep = a.sweep();
        if r_pt < 0.5 || sweep <= 0.0 {
            self.painter
                .circle_filled(self.s(a.start), stroke.width * 0.6, stroke.color);
            return;
        }
        let a0 = a.start_angle();
        let Some((w0, w1)) = self.visible_angles(a.center, a.radius()) else {
            return;
        };
        for (lo, hi) in arc_window(a0, sweep, w0, w1) {
            let pts = self.arc_points(a.center, a.radius(), lo, hi);
            self.world_polyline(&pts, stroke, dashed);
        }
    }

    /// A Bézier as a polyline whose chord error stays under [`FLATNESS_PT`].
    fn cubic(&self, c: &Cubic, stroke: Stroke, dashed: bool) {
        let tol = FLATNESS_PT / self.view.pt_per_mm;
        let (lo, hi) = self.visible(CLIP_PAD_PT);
        let mut pieces = Vec::new();
        self.visible_pieces(*c, lo, hi, 0, &mut pieces);
        for piece in pieces {
            self.world_polyline(&piece.flatten(tol), stroke, dashed);
        }
    }

    /// Split a Bézier that is huge on screen until its pieces are small,
    /// keeping only those near the view (#333): flattening a whole curve
    /// at a nanometre tolerance would take millions of points.
    fn visible_pieces(&self, c: Cubic, lo: Vec2, hi: Vec2, depth: u32, out: &mut Vec<Cubic>) {
        let b = c.bbox();
        if !intersects(&b, lo, hi) {
            return;
        }
        let size_pt = (b.max - b.min).length() * self.view.pt_per_mm;
        if size_pt < HUGE_PT || depth >= 48 {
            out.push(c);
            return;
        }
        let (l, r) = c.split(0.5);
        self.visible_pieces(l, lo, hi, depth + 1, out);
        self.visible_pieces(r, lo, hi, depth + 1, out);
    }

    /// Rubber-band shapes of the active drawing tool (#68).
    pub fn draw_preview(&self, shapes: &[Shape]) {
        let stroke = Stroke::new(STROKE_W, self.pal.hover);
        for &shape in shapes {
            self.shape(shape, stroke, true, 3.4);
        }
    }

    /// Outlines lit as hovered, for what is no single item.
    pub fn draw_lit(&self, shapes: &[Shape]) {
        let pieces: Vec<_> = shapes.iter().map(|&s| (s, false)).collect();
        self.lit(&pieces, || {});
    }

    /// The one look of what is pointed at, each piece a shape and whether it
    /// is dashed: the hover colour over a solid casing in the canvas colour,
    /// so it shows over a fill of the hover colour (#926). Every casing goes
    /// under every line, so that joined pieces have no notches. `over` paints
    /// above the lines and under a lit point.
    fn lit(&self, pieces: &[(Shape, bool)], over: impl FnOnce()) {
        // As for a selection: in a mass of lines the casing only blurs.
        if pieces.len() <= FULL_LOOK_MAX {
            let width = HOVER_W + 2.0 * HOVER_CASING_PT;
            let casing = Stroke::new(width, self.pal.background);
            for &(shape, _) in pieces {
                self.shape(shape, casing, false, 3.4 + HOVER_CASING_PT);
            }
        }
        let stroke = Stroke::new(HOVER_W, self.pal.hover);
        let point = |s: &Shape| matches!(s, Shape::Point(_));
        for &(shape, dashed) in pieces.iter().filter(|(s, _)| !point(s)) {
            self.shape(shape, stroke, dashed, 3.4);
        }
        over();
        for &(shape, dashed) in pieces.iter().filter(|(s, _)| point(s)) {
            self.shape(shape, stroke, dashed, 3.4);
        }
    }

    /// One shape in `stroke`; a point is a dot of radius `dot` in its colour.
    fn shape(&self, shape: Shape, stroke: Stroke, dashed: bool, dot: f32) {
        match shape {
            Shape::Point(p) => {
                self.painter.circle_filled(self.s(p), dot, stroke.color);
            }
            Shape::Line(l) => self.world_polyline(&[l.a, l.b], stroke, dashed),
            Shape::Circle(c) => self.circle(c, stroke, dashed),
            Shape::Arc(a) => self.arc(a, stroke, dashed),
            Shape::Cubic(c) => self.cubic(&c, stroke, dashed),
        }
    }

    /// A small constraint symbol beside the cursor: what inference will add
    /// (#69). Drawn with the CONSTRAIN group's icon, like the canvas glyphs.
    pub fn draw_hint(&self, at: Vec2, symbol: Symbol) {
        let c = self.s(at) + EVec2::new(-14.0, -14.0);
        let r = Rect::from_center_size(c, EVec2::splat(16.0));
        self.painter.rect_filled(r, 3.0, self.pal.glyph_fill);
        self.painter.rect_stroke(
            r,
            3.0,
            Stroke::new(1.0, self.pal.hover),
            egui::StrokeKind::Inside,
        );
        crate::views::icons::paint(
            self.painter,
            r.shrink(2.0),
            symbol.action,
            symbol.name,
            self.pal.glyph_text,
        );
    }

    /// The shown Béziers' anchors (squares) and control points (circles)
    /// at the theme's fixed handle size (#470, M6 design §12), with a ring
    /// in the selection colour on the hovered one.
    pub fn draw_handles(&self, scene: &Scene, emphasis: impl Fn(&Item) -> Emphasis) {
        let pad = f64::from(crate::theme::HANDLE_HIT_PX);
        let (lo, hi) = self.visible(pad);
        for item in &scene.items {
            let (Some(kind), Shape::Point(p)) = (item.handle, item.shape) else {
                continue;
            };
            if !intersects(&item.bbox, lo, hi) {
                continue;
            }
            let e = emphasis(item);
            if e == Emphasis::Hidden {
                continue;
            }
            let at = self.s(p);
            handle_mark(
                self.painter,
                at,
                kind,
                self.colour(item, e),
                self.pal.background,
            );
            if e == Emphasis::Hover {
                let r = crate::theme::HANDLE_PX / 2.0 + 3.0;
                self.painter
                    .circle_stroke(at, r, Stroke::new(1.5, self.pal.selected));
            }
        }
    }

    /// Lines from a selected Bézier's end points to their handles (#160).
    pub fn draw_handle_guides(&self, guides: &[(Vec2, Vec2)]) {
        let stroke = Stroke::new(1.0, self.pal.construction);
        for (a, b) in guides {
            self.world_polyline(&[*a, *b], stroke, false);
        }
    }

    /// Ring marking the existing point a tool will snap to.
    pub fn draw_snap(&self, p: Vec2) {
        self.painter
            .circle_stroke(self.s(p), 7.0, Stroke::new(1.6, self.pal.selected));
    }

    // ── Annotations ──────────────────────────────────────────────────────

    /// Draw constraint symbols and dimensions. Returns where each dimension
    /// label and each symbol landed (screen points) so the canvas can
    /// hit-test them: editing a dimension (#70), naming or deleting a
    /// constraint from its symbol (#329). `hot` is the symbol under the
    /// pointer, drawn highlighted.
    pub fn draw_annotations(
        &self,
        scene: &Scene,
        flagged: &BTreeSet<ConstraintId>,
        hot: Option<ConstraintId>,
        show: Show,
    ) -> AnnotRects {
        let (lo, hi) = self.visible(80.0);
        let mut out = AnnotRects::default();
        for a in &scene.annots {
            match a {
                Annot::Glyph {
                    id,
                    at,
                    slot,
                    symbol,
                } => {
                    if show.symbols && intersects(&Aabb::from_point(*at), lo, hi) {
                        let r =
                            self.glyph(*at, *slot, *symbol, flagged.contains(id), hot == Some(*id));
                        out.glyphs.push((*id, *symbol, r));
                    }
                }
                Annot::Dim {
                    id,
                    kind,
                    value,
                    driven,
                    edge,
                } => {
                    let bad = flagged.contains(id);
                    if !show.dimensions {
                        continue;
                    }
                    if let Some(r) = self.dimension(*kind, *value, *driven, *edge, bad, lo, hi) {
                        out.dims.push((*id, r));
                    }
                }
            }
        }
        out
    }

    fn label(&self, at: Pos2, text: &str, colour: Color32) -> Rect {
        let font = FontId::proportional(12.0);
        let galley = self.painter.layout_no_wrap(text.to_owned(), font, colour);
        let rect = Align2::CENTER_CENTER
            .anchor_size(at, galley.size())
            .expand(2.0);
        self.painter.rect_filled(rect, 3.0, self.pal.background);
        self.painter.galley(rect.shrink(2.0).min, galley, colour);
        rect
    }

    /// One constraint symbol (#329): a 16-point badge in the mockup's panel
    /// colours with the CONSTRAIN group's icon, beside its anchor.
    fn glyph(&self, at: Vec2, slot: u8, symbol: Symbol, bad: bool, hot: bool) -> Rect {
        let ink = if bad {
            self.pal.conflict
        } else if hot {
            self.pal.hover
        } else {
            self.pal.glyph_text
        };
        let line = if bad || hot { ink } else { self.pal.glyph_line };
        let c = self.s(at) + EVec2::new(GLYPH_GAP + f32::from(slot) * GLYPH_PITCH, -GLYPH_GAP);
        let rect = Rect::from_center_size(c, EVec2::splat(GLYPH_SIZE));
        self.painter.rect(
            rect,
            3.0,
            self.pal.glyph_fill,
            Stroke::new(if bad || hot { 1.6 } else { 1.0 }, line),
            egui::StrokeKind::Inside,
        );
        crate::views::icons::paint(
            self.painter,
            rect.shrink(2.0),
            symbol.action,
            symbol.name,
            ink,
        );
        rect
    }

    #[allow(clippy::too_many_arguments)]
    fn dimension(
        &self,
        kind: DimKind,
        value: f64,
        driven: bool,
        edge: Edge,
        bad: bool,
        lo: Vec2,
        hi: Vec2,
    ) -> Option<Rect> {
        let colour = if bad {
            self.pal.conflict
        } else if driven {
            self.pal.dim_driven
        } else {
            self.pal.dim
        };
        let stroke = Stroke::new(1.0, colour);
        let units = self.units;
        let suffix = match edge {
            Edge::Centre => "",
            Edge::Inside => " in",
            Edge::Outside => " out",
        };
        let text = |v: f64| {
            if driven {
                format!("({}){suffix}", units.format_len(v))
            } else {
                format!("{}{suffix}", units.format_len(v))
            }
        };
        const OFF: f32 = 26.0;
        match kind {
            DimKind::Distance { a, b }
            | DimKind::Horizontal { a, b }
            | DimKind::Vertical { a, b } => {
                if !intersects(&Aabb::from_points(a, b), lo, hi) {
                    return None;
                }
                let (sa, sb) = (self.s(a), self.s(b));
                let (qa, qb) = match kind {
                    DimKind::Horizontal { .. } => {
                        let y = sa.y.min(sb.y) - OFF;
                        (Pos2::new(sa.x, y), Pos2::new(sb.x, y))
                    }
                    DimKind::Vertical { .. } => {
                        let x = sa.x.max(sb.x) + OFF;
                        (Pos2::new(x, sa.y), Pos2::new(x, sb.y))
                    }
                    _ => {
                        let d = sb - sa;
                        let n = if d.length() > 0.0 {
                            EVec2::new(d.y, -d.x).normalized() * OFF
                        } else {
                            EVec2::new(0.0, -OFF)
                        };
                        (sa + n, sb + n)
                    }
                };
                self.dimension_line(sa, sb, qa, qb, stroke);
                Some(self.label(qa + (qb - qa) * 0.5, &text(value), colour))
            }
            DimKind::Radius { center, radius } | DimKind::Diameter { center, radius } => {
                if !intersects(
                    &Aabb::from_point(center),
                    lo - Vec2::new(radius, radius),
                    hi + Vec2::new(radius, radius),
                ) {
                    return None;
                }
                let dia = matches!(kind, DimKind::Diameter { .. });
                let c = self.s(center);
                let r = (radius * self.view.pt_per_mm) as f32;
                let dir = EVec2::new(
                    std::f32::consts::FRAC_1_SQRT_2,
                    -std::f32::consts::FRAC_1_SQRT_2,
                );
                let tip = c + dir * r;
                let start = if dia { c - dir * r } else { c };
                self.painter.line_segment([start, tip + dir * 14.0], stroke);
                self.arrow(tip, -dir, colour);
                if dia {
                    self.arrow(start, dir, colour);
                }
                let prefix = if dia { "Ø " } else { "R " };
                Some(self.label(
                    tip + dir * 34.0,
                    &format!("{prefix}{}", text(value)),
                    colour,
                ))
            }
            DimKind::Angle { at } => {
                if !intersects(&Aabb::from_point(at), lo, hi) {
                    return None;
                }
                {
                    let deg = value.to_degrees();
                    let shown = if driven {
                        format!("({deg:.2}°)")
                    } else {
                        format!("{deg:.2}°")
                    };
                    Some(self.label(self.s(at) + EVec2::new(24.0, -18.0), &shown, colour))
                }
            }
        }
    }

    fn dimension_line(&self, pa: Pos2, pb: Pos2, qa: Pos2, qb: Pos2, stroke: Stroke) {
        for (p, q) in [(pa, qa), (pb, qb)] {
            let d = (q - p).normalized();
            let d = if d.is_finite() { d } else { EVec2::ZERO };
            self.painter
                .line_segment([p + d * 3.0, q + d * 4.0], stroke);
        }
        self.painter.line_segment([qa, qb], stroke);
        let along = (qb - qa).normalized();
        if along.is_finite() {
            self.arrow(qa, along, stroke.color);
            self.arrow(qb, -along, stroke.color);
        }
    }

    /// A small filled arrowhead at `tip`, pointing along `dir`'s opposite
    /// (`dir` runs from the tip back along the dimension line).
    fn arrow(&self, tip: Pos2, dir: EVec2, colour: Color32) {
        let n = EVec2::new(-dir.y, dir.x);
        self.painter.add(EShape::convex_polygon(
            vec![tip, tip + dir * 9.0 + n * 3.2, tip + dir * 9.0 - n * 3.2],
            colour,
            Stroke::NONE,
        ));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    #[allow(clippy::expect_used)] // a miss here should fail loudly
    fn clipping_keeps_the_inside_and_drops_the_outside() {
        let (lo, hi) = (Vec2::new(0.0, 0.0), Vec2::new(10.0, 10.0));
        let (a, b) = clip(Vec2::new(-1e12, 5.0), Vec2::new(1e12, 5.0), lo, hi).expect("crosses");
        assert!((a.x - 0.0).abs() < 1e-3 && (b.x - 10.0).abs() < 1e-3 && a.y == 5.0);
        assert!(clip(Vec2::new(-5.0, -5.0), Vec2::new(-1.0, 20.0), lo, hi).is_none());
        let inside = clip(Vec2::new(1.0, 1.0), Vec2::new(2.0, 3.0), lo, hi);
        assert_eq!(inside, Some((Vec2::new(1.0, 1.0), Vec2::new(2.0, 3.0))));
        // An arc's sweep cut to a window, across the ±π seam.
        let w = arc_window(3.0, 1.0, 3.5, 4.5);
        assert_eq!(w.len(), 1);
        assert!((w[0].0 - 3.5).abs() < 1e-12 && (w[0].1 - 4.0).abs() < 1e-12);
        let w = arc_window(-0.5, 1.0, 6.0, 7.0);
        assert!(!w.is_empty(), "the window wraps onto the sweep");
        assert!(arc_window(0.0, 1.0, 2.0, 3.0).is_empty());
    }

    #[test]
    fn flattening_stays_bounded_and_grows_with_radius() {
        let tau = std::f64::consts::TAU;
        let small = Frame::segments(10.0, tau);
        let big = Frame::segments(1000.0, tau);
        assert!(small >= 4 && big > small);
        assert_eq!(Frame::segments(1e9, tau), MAX_SEGMENTS);
        assert!(Frame::segments(0.0, 0.0) >= 4);
    }

    /// #866: a union's outline is painted solid though no curve draws it,
    /// and the sources inside it only dashed; a hidden outline isn't.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_booleans_outline_is_solid_and_its_replaced_sources_are_not() {
        use locus_doc::boolean::BooleanResult;
        use locus_doc::{Boolean, Command, Document, Sketcher};
        let mut s = Sketcher::new(Document::new());
        for (x0, y0, x1, y1) in [(0.0, 0.0, 60.0, 60.0), (30.0, 30.0, 90.0, 90.0)] {
            let at = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
            let ids: Vec<_> = at
                .iter()
                .map(|&(x, y)| {
                    s.apply(&Command::AddEntity {
                        layer: Document::default_layer(),
                        construction: false,
                        style: Default::default(),
                        geom: locus_doc::Geom::Point {
                            pos: Vec2::new(x, y),
                        },
                    })
                    .unwrap()
                    .entities[0]
                })
                .collect();
            for i in 0..4 {
                s.apply(&Command::AddEntity {
                    layer: Document::default_layer(),
                    construction: false,
                    style: Default::default(),
                    geom: locus_doc::Geom::Line {
                        start: ids[i],
                        end: ids[(i + 1) % 4],
                    },
                })
                .unwrap();
            }
        }
        let key = |x: f64, y: f64| {
            s.regions()
                .iter()
                .find(|r| r.contains(Vec2::new(x, y)))
                .unwrap()
                .key
                .clone()
        };
        let boolean = Boolean {
            op: locus_region::BoolOp::Union,
            targets: vec![key(5.0, 5.0), key(45.0, 45.0)],
            tools: vec![key(75.0, 75.0), key(45.0, 45.0)],
            result: Some(BooleanResult {
                style: Default::default(),
                keep_sources: false,
                fill_over: false,
            }),
            follow: None,
            picked: None,
            old_search: false,
        };
        let id = s.apply(&Command::AddBoolean { boolean }).unwrap().booleans[0];
        let pal = Palette::with(true, false);
        // The lengths, in mm, painted solid in the plain colour.
        let solid = |s: &Sketcher| {
            let mut scene = Scene::build(s.document(), &BTreeSet::new(), &BTreeSet::new());
            scene.add_results(s.document(), s.regions(), s.replaced());
            let ctx = egui::Context::default();
            let view = View {
                center: Vec2::new(45.0, 45.0),
                pt_per_mm: 4.0,
            };
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let rect = Rect::from_min_size(Pos2::ZERO, EVec2::splat(600.0));
                let painter = ui
                    .ctx()
                    .layer_painter(egui::LayerId::background())
                    .with_clip_rect(rect);
                let frame = Frame {
                    painter: &painter,
                    view: &view,
                    rect,
                    pal,
                    units: Units::Mm,
                };
                let cover = Cover::default();
                frame.draw_items(
                    &scene,
                    |item| {
                        if scene.replaced.curves.contains(&item.id) {
                            Emphasis::Replaced
                        } else if matches!(item.shape, Shape::Point(_)) {
                            Emphasis::Hidden
                        } else {
                            Emphasis::None
                        }
                    },
                    false,
                    &cover,
                );
            });
            out.textures_delta.clear();
            out.shapes
                .iter()
                .map(|c| match &c.shape {
                    EShape::Path(p)
                        if p.stroke.color == egui::epaint::ColorMode::Solid(pal.free) =>
                    {
                        p.points
                            .windows(2)
                            .map(|w| f64::from(w[0].distance(w[1])) / 4.0)
                            .sum()
                    }
                    EShape::LineSegment { points, stroke } if stroke.color == pal.free => {
                        f64::from(points[0].distance(points[1])) / 4.0
                    }
                    _ => 0.0,
                })
                .sum::<f64>()
        };
        assert!((solid(&s) - 360.0).abs() < 0.1, "{}", solid(&s));
        let mut result = s.document().booleans()[&id].result.clone().unwrap();
        result.style.stroke_off = true;
        s.apply(&Command::SetBooleanResult {
            id,
            result: Some(result),
        })
        .unwrap();
        assert!(solid(&s).abs() < 0.1, "{}", solid(&s));
    }

    /// Draw with a theme's frame and return each stroke as (width, colour),
    /// in the order painted.
    fn strokes(pal: Palette, draw: impl Fn(&Frame<'_>)) -> Vec<(f32, Color32)> {
        let ctx = egui::Context::default();
        let view = View {
            center: Vec2::new(0.0, 0.0),
            pt_per_mm: 4.0,
        };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let rect = Rect::from_min_size(Pos2::ZERO, EVec2::splat(600.0));
            let painter = ui
                .ctx()
                .layer_painter(egui::LayerId::background())
                .with_clip_rect(rect);
            draw(&Frame {
                painter: &painter,
                view: &view,
                rect,
                pal,
                units: Units::Mm,
            });
        });
        out.textures_delta.clear();
        out.shapes
            .iter()
            .filter_map(|c| match &c.shape {
                EShape::Path(p) => match p.stroke.color {
                    egui::epaint::ColorMode::Solid(c) => Some((p.stroke.width, c)),
                    egui::epaint::ColorMode::UV(_) => None,
                },
                EShape::LineSegment { stroke, .. } => Some((stroke.width, stroke.color)),
                _ => None,
            })
            .collect()
    }

    const THEMES: [(bool, bool); 4] = [(true, false), (true, true), (false, false), (false, true)];

    fn line(x0: f64, y0: f64, x1: f64, y1: f64) -> Shape {
        Shape::Line(locus_geom::Line {
            a: Vec2::new(x0, y0),
            b: Vec2::new(x1, y1),
        })
    }

    /// #926: the casing is what sets a hovered line apart from a fill of the
    /// hover colour, so it must stand out from that colour in every theme.
    #[test]
    fn the_hover_colour_stands_out_from_its_casing_in_every_theme() {
        let light = |c: Color32| {
            let lin = |v: u8| {
                let v = f32::from(v) / 255.0;
                if v <= 0.040_45 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
        };
        for (dark, high) in THEMES {
            let pal = Palette::with(dark, high);
            let (a, b) = (light(pal.hover), light(pal.background));
            let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
            assert!(ratio >= 3.0, "dark {dark}, high {high}: {ratio}");
        }
    }

    /// #926: a joined outline has every casing under every line.
    #[test]
    fn a_lit_outline_has_all_its_casings_under_its_lines() {
        let joined = [line(0.0, 0.0, 20.0, 0.0), line(20.0, 0.0, 20.0, 20.0)];
        for (dark, high) in THEMES {
            let pal = Palette::with(dark, high);
            let casing = (HOVER_W + 2.0 * HOVER_CASING_PT, pal.background);
            let lit = (HOVER_W, pal.hover);
            let drawn = strokes(pal, |f| f.draw_lit(&joined));
            assert_eq!(drawn, [casing, casing, lit, lit]);
            assert!(strokes(pal, |f| f.draw_lit(&[])).is_empty());
            // Past the limit, the lines alone.
            let many = vec![joined[0]; FULL_LOOK_MAX + 1];
            let drawn = strokes(pal, |f| f.draw_lit(&many));
            assert_eq!(drawn, vec![lit; FULL_LOOK_MAX + 1]);
        }
    }

    /// #926: a hovered line of the sketch is lit the same way, a dashed one
    /// stays dashed, and nothing is added while nothing is pointed at.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_hovered_item_has_the_casing_and_stays_dashed() {
        use locus_doc::{Command, Document, Geom, Sketcher};
        for construction in [false, true] {
            let mut s = Sketcher::new(Document::new());
            let mut add = |construction: bool, geom: Geom| {
                s.apply(&Command::AddEntity {
                    layer: Document::default_layer(),
                    construction,
                    style: Default::default(),
                    geom,
                })
                .unwrap()
                .entities[0]
            };
            let at = |x: f64| Geom::Point {
                pos: Vec2::new(x, 5.0),
            };
            let (start, end) = (add(false, at(-30.0)), add(false, at(30.0)));
            add(construction, Geom::Line { start, end });
            let scene = Scene::build(s.document(), &BTreeSet::new(), &BTreeSet::new());
            for (dark, high) in THEMES {
                let pal = Palette::with(dark, high);
                let draw = |hovered: bool| {
                    strokes(pal, |f| {
                        f.draw_items(
                            &scene,
                            |item| match item.shape {
                                Shape::Point(_) => Emphasis::Hidden,
                                _ if hovered => Emphasis::Hover,
                                _ => Emphasis::None,
                            },
                            false,
                            &Cover::default(),
                        );
                    })
                };
                let casing = (HOVER_W + 2.0 * HOVER_CASING_PT, pal.background);
                let drawn = draw(true);
                assert_eq!(drawn[0], casing, "dark {dark}, high {high}");
                let lines = &drawn[1..];
                assert!(lines.iter().all(|&l| l == (HOVER_W, pal.hover)));
                assert_eq!(lines.len() > 1, construction, "{}", lines.len());
                assert!(draw(false).iter().all(|&(_, c)| c != pal.background));
            }
        }
    }

    fn line_of(scene: &Scene) -> Shape {
        let shape = |i: &Item| (!matches!(i.shape, Shape::Point(_))).then_some(i.shape);
        scene
            .items
            .iter()
            .find_map(shape)
            .unwrap_or(Shape::Point(Vec2::new(0.0, 0.0)))
    }

    /// What `draw` paints, in order: strokes, squares and dots.
    pub(crate) fn painted(pal: Palette, draw: impl Fn(&Frame<'_>)) -> Vec<(char, Color32)> {
        let ctx = egui::Context::default();
        let view = View {
            center: Vec2::new(0.0, 0.0),
            pt_per_mm: 4.0,
        };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let rect = Rect::from_min_size(Pos2::ZERO, EVec2::splat(600.0));
            let painter = ui
                .ctx()
                .layer_painter(egui::LayerId::background())
                .with_clip_rect(rect);
            draw(&Frame {
                painter: &painter,
                view: &view,
                rect,
                pal,
                units: Units::Mm,
            });
        });
        out.textures_delta.clear();
        out.shapes
            .iter()
            .filter_map(|c| match &c.shape {
                EShape::Path(p) => match p.stroke.color {
                    egui::epaint::ColorMode::Solid(c) => Some(('l', c)),
                    egui::epaint::ColorMode::UV(_) => None,
                },
                EShape::LineSegment { stroke, .. } => Some(('l', stroke.color)),
                EShape::Rect(r) => Some(('s', r.fill)),
                EShape::Circle(c) => Some(('d', c.fill)),
                _ => None,
            })
            .collect()
    }

    /// #926: the markers of a lit line's ends are painted over it, plain or
    /// selected, a pointed-at point over those, and hidden points stay so.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_lit_lines_points_are_painted_over_it() {
        use locus_doc::{Command, Document, Geom, Sketcher};
        let mut s = Sketcher::new(Document::new());
        let mut add = |geom: Geom| {
            s.apply(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                style: Default::default(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let at = |x: f64| Geom::Point {
            pos: Vec2::new(x, 5.0),
        };
        let (start, end) = (add(at(-30.0)), add(at(30.0)));
        add(Geom::Line { start, end });
        let scene = Scene::build(s.document(), &BTreeSet::new(), &BTreeSet::new());
        for (dark, high) in THEMES {
            let pal = Palette::with(dark, high);
            let draw = |of: &dyn Fn(&Item) -> Emphasis| {
                painted(pal, |f| {
                    f.draw_items(&scene, of, false, &Cover::default());
                })
            };
            let curve = |i: &Item| !matches!(i.shape, Shape::Point(_));
            // How many markers are painted after the last lit line.
            let over = |drawn: &[(char, Color32)]| {
                let last = drawn.iter().rposition(|&d| d == ('l', pal.hover)).unwrap();
                drawn[last + 1..].to_vec()
            };
            let plain = draw(&|i| {
                if curve(i) {
                    Emphasis::Hover
                } else {
                    Emphasis::None
                }
            });
            let marks = over(&plain);
            assert_eq!(marks.iter().filter(|m| m.0 == 's').count(), 2, "{plain:?}");
            // A selected end: its ring, then its dot.
            let picked = draw(&|i| match i.id {
                id if id == start => Emphasis::Selected,
                id if id == end => Emphasis::None,
                _ => Emphasis::Hover,
            });
            let marks = over(&picked);
            let ring = marks.iter().position(|&m| m == ('d', pal.background));
            assert_eq!(marks[ring.unwrap() + 1], ('d', pal.selected), "{picked:?}");
            // A pointed-at point stays on top of the plain ones.
            let both = draw(&|i| match i.id {
                id if id == start => Emphasis::None,
                _ => Emphasis::Hover,
            });
            assert_eq!(both.last(), Some(&('d', pal.hover)), "{both:?}");
            // Points that are not shown do not come back.
            let hidden = draw(&|i| {
                if curve(i) {
                    Emphasis::Hover
                } else {
                    Emphasis::Hidden
                }
            });
            assert!(hidden.iter().all(|m| m.0 == 'l'), "{hidden:?}");
            // A lit outline, drawn apart from the items, the same.
            let outline = [line_of(&scene)];
            let drawn = painted(pal, |f| {
                f.draw_lit(&outline);
                f.draw_marks_over(&scene, |_| Emphasis::None, &outline);
            });
            assert_eq!(over(&drawn).len(), 2, "{drawn:?}");
            let away = [line(-30.0, 40.0, 30.0, 40.0)];
            let drawn = painted(pal, |f| {
                f.draw_marks_over(&scene, |_| Emphasis::None, &away)
            });
            assert!(drawn.is_empty(), "{drawn:?}");
            // Nothing lit, nothing painted twice.
            let none = draw(&|_| Emphasis::None);
            assert_eq!(none.iter().filter(|m| m.0 == 's').count(), 2, "{none:?}");
        }
    }
}

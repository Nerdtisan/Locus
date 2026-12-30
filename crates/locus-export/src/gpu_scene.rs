// SPDX-License-Identifier: AGPL-3.0-or-later

//! What the GPU blending renderer draws (#565, ADR 0021), made on the
//! processor and free of any GPU type, so the core stays wasm32-clean and
//! the app's wgpu code only uploads it.
//!
//! It is built from the same [`ExportModel`] the PNG writer and the Raster
//! preview draw, in the same order and with the same grouping, so the two
//! renderers can't disagree about what is drawn, only about how:
//!
//! - **Groups.** Each run of fills of one layer, then each layer's strokes,
//!   is one [`Group`], combined with what is under it in the layer's blend
//!   mode and opacity: as [`crate::png`] does. Neighbouring Normal, opaque
//!   groups are merged, which gives the same picture with fewer passes.
//! - **Shapes by stencil, then cover.** Each [`Shape`] is a triangle fan
//!   per loop (first point to each edge). Drawn into a stencil, the fans
//!   count how often each pixel is wound; a second pass paints the shape's
//!   box where the count passes its [`Rule`]. That fills holes, arcs and
//!   self-crossing loops without a tessellator. Fills are even-odd, as the
//!   PNG writer fills them; strokes are their outlines, filled non-zero.
//! - **Gradients** are evaluated per pixel from the same parameters the
//!   document uses, with the colours along them in a ramp of [`RAMP`]
//!   texels.
//!
//! Coordinates are millimetres from [`Scene::origin`], in `f32`: built once
//! for each state of the document, never for each view.
//!
//! [`blend`] is the GPU's combine formula, the one the shader runs, kept here
//! so a test can hold it to the PNG writer's.

use crate::pipeline::{ExportModel, ExportPath, Painted, outline_curves, path_chain};
use locus_doc::BlendMode;
use locus_doc::gradient::{Frame, Gradient, GradientKind};
use locus_geom::Vec2;

/// Chord tolerance for curves, mm: what the export uses.
pub const SCENE_TOL: f64 = locus_geom::EXPORT_TOL;
/// Texels in a gradient's colour ramp.
pub const RAMP: usize = 256;
/// Most fan vertices in a scene (96 MB as `f32` pairs): past it the scene
/// is cut short and the app draws with the Raster preview instead.
pub const MAX_VERTICES: usize = 12_000_000;

/// Which winding counts as inside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// An odd number of crossings: region fills, so holes stay open.
    EvenOdd,
    /// Any winding but zero: stroke outlines.
    NonZero,
}

/// A gradient fill, as the shader evaluates it.
#[derive(Debug, Clone, PartialEq)]
pub struct GradientPaint {
    /// 0 Linear, 1 Radial, 2 Elliptical, 3 Conic.
    pub kind: u32,
    /// The minor axis of an elliptical gradient, as a share of the major.
    pub ratio: f32,
    /// In the gradient's frame (0..1 across the region's box).
    pub from: [f32; 2],
    pub to: [f32; 2],
    /// Scene point `s` to frame point: `(m[0]·s.x + m[1]·s.y + m[4],
    /// m[2]·s.x + m[3]·s.y + m[5])`.
    pub to_frame: [f32; 6],
    /// The fill's own opacity, applied over the stops' own.
    pub opacity: f32,
    /// The colours along the gradient, straight RGBA, from `t = 0` to
    /// `t = 1` at texel centres `i / (RAMP - 1)`.
    pub ramp: Vec<[u8; 4]>,
}

/// What a shape is painted with.
#[derive(Debug, Clone, PartialEq)]
pub enum Paint {
    /// Straight (not premultiplied) RGBA, 0..1.
    Solid([f32; 4]),
    Gradient(GradientPaint),
}

/// One filled area: stencil fans, the box to cover and its paint.
#[derive(Debug, Clone, PartialEq)]
pub struct Shape {
    pub rule: Rule,
    /// Triangles, three points each: every loop's first point with each of
    /// its edges. Scene coordinates.
    pub fan: Vec<[f32; 2]>,
    /// The fans' bounding box, the area the cover pass paints.
    pub lo: [f32; 2],
    pub hi: [f32; 2],
    pub paint: Paint,
    /// For a stroke, its width in mm: the PNG writer draws a stroke thinner
    /// than a pixel one pixel wide, which a scene for every zoom can't, so
    /// the renderer may want to know.
    pub stroke_width: Option<f32>,
}

/// Shapes drawn together, then combined with what is under them.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub blend: BlendMode,
    pub opacity: f32,
    pub shapes: Vec<Shape>,
}

/// Everything to draw, bottom first.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Scene {
    /// Scene coordinates are millimetres from here.
    pub origin: Vec2,
    pub groups: Vec<Group>,
    /// Fan vertices in all.
    pub vertices: usize,
    /// More than [`MAX_VERTICES`]: part of the drawing is missing.
    pub cut: bool,
}

impl Scene {
    /// Builds the scene of `model`, with its strokes if `strokes` (the
    /// canvas's Stroke width toggle, as the Raster preview takes it).
    #[must_use]
    pub fn build(model: &ExportModel, strokes: bool) -> Self {
        let model = model.dashes_as_paths(true);
        let mut s = Self {
            origin: first_point(&model).unwrap_or(Vec2::ZERO),
            ..Self::default()
        };
        // Band by band (#875): fills, a run of one layer at a time (as the
        // PNG writer groups them), under that band's strokes.
        for band in model.bands() {
            let mut rest = &band.fills[..];
            while let Some(first) = rest.first() {
                let n = rest.iter().take_while(|f| f.layer == first.layer).count();
                let (mine, after) = rest.split_at(n);
                rest = after;
                let layer = model.layers.iter().find(|l| l.id == first.layer);
                let mut shapes = Vec::new();
                for f in mine {
                    let paint = match &f.gradient {
                        Some((g, frame)) => Paint::Gradient(s.gradient(g, frame, f.opacity)),
                        None => Paint::Solid(solid(f.colour, f.opacity)),
                    };
                    if let Some(shape) = s.shape(f.filled_paths(), Rule::EvenOdd, paint, None) {
                        shapes.push(shape);
                    }
                }
                s.push(layer.map(|l| (l.blend, l.opacity)), shapes);
            }
            for layer in band.layers.iter().filter(|_| strokes) {
                let mut shapes = Vec::new();
                // Inside and outside strokes, and shaped ones, are their outline
                // (#428); a centred one is the same outline made here, where the
                // PNG writer strokes it.
                let loops = |path: &ExportPath, p: &crate::pipeline::Paint| {
                    layer
                        .outline(path)
                        .or_else(|| outline_curves(path, p.width, &p.line))
                        .unwrap_or_default()
                };
                for painted in layer.painted() {
                    // Strokes that merge (#619) are one shape: outlines turn one
                    // way and holes the other, so overlaps count as inside once.
                    let (loops, stroke, opacity, width) = match &painted {
                        Painted::One(path, p) => (loops(path, p), p.stroke, p.opacity, p.width),
                        Painted::Merged { opacity, paths } => (
                            paths.iter().flat_map(|(path, p)| loops(path, p)).collect(),
                            paths.first().map_or([0; 3], |(_, p)| p.stroke),
                            *opacity,
                            paths.iter().map(|(_, p)| p.width).fold(f64::MAX, f64::min),
                        ),
                    };
                    #[allow(clippy::cast_possible_truncation)]
                    let width = Some(width as f32);
                    let paint = Paint::Solid(solid(stroke, opacity));
                    if let Some(shape) = s.shape(&loops, Rule::NonZero, paint, width) {
                        shapes.push(shape);
                    }
                }
                s.push(Some((layer.blend, layer.opacity)), shapes);
            }
        }
        s
    }

    /// Adds a group, merged into the one before when both are plain.
    fn push(&mut self, blend: Option<(BlendMode, f64)>, shapes: Vec<Shape>) {
        if shapes.is_empty() {
            return;
        }
        #[allow(clippy::cast_possible_truncation)]
        let (blend, opacity) = blend.map_or((BlendMode::Normal, 1.0), |(b, o)| {
            (b, o.clamp(0.0, 1.0) as f32)
        });
        let plain = |b: BlendMode, o: f32| b.is_normal() && o >= 1.0;
        if let Some(last) = self.groups.last_mut()
            && plain(blend, opacity)
            && plain(last.blend, last.opacity)
        {
            last.shapes.extend(shapes);
            return;
        }
        self.groups.push(Group {
            blend,
            opacity,
            shapes,
        });
    }

    /// The fans of `paths` (closed loops), or `None` if they have no area
    /// or the scene is full.
    fn shape(
        &mut self,
        paths: &[ExportPath],
        rule: Rule,
        paint: Paint,
        stroke_width: Option<f32>,
    ) -> Option<Shape> {
        if self.cut {
            return None;
        }
        let mut fan = Vec::new();
        let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
        let mut pts = Vec::new();
        for p in paths {
            pts.clear();
            for seg in path_chain(p).segs {
                seg.flatten_into(SCENE_TOL, &mut pts);
            }
            if pts.len() < 3 {
                continue;
            }
            let at = |v: Vec2| {
                let d = v - self.origin;
                #[allow(clippy::cast_possible_truncation)]
                let q = [d.x as f32, d.y as f32];
                q
            };
            let first = at(pts[0]);
            for w in pts[1..].windows(2) {
                let (b, c) = (at(w[0]), at(w[1]));
                fan.extend([first, b, c]);
            }
            for v in &pts {
                let q = at(*v);
                lo = [lo[0].min(q[0]), lo[1].min(q[1])];
                hi = [hi[0].max(q[0]), hi[1].max(q[1])];
            }
        }
        if fan.is_empty() || !(lo[0] < hi[0] && lo[1] < hi[1]) {
            return None;
        }
        if self.vertices + fan.len() > MAX_VERTICES {
            self.cut = true;
            return None;
        }
        self.vertices += fan.len();
        Some(Shape {
            rule,
            fan,
            lo,
            hi,
            paint,
            stroke_width,
        })
    }

    fn gradient(&self, g: &Gradient, frame: &Frame, opacity: f64) -> GradientPaint {
        // `Frame::to_frame` for scene points: w = origin + s.
        let det = frame.ax.cross(frame.ay);
        let inv = if det.abs() < 1e-18 { 0.0 } else { 1.0 / det };
        let (m0, m1) = (frame.ay.y * inv, -frame.ay.x * inv);
        let (m2, m3) = (-frame.ax.y * inv, frame.ax.x * inv);
        let off = self.origin - frame.origin;
        let (t0, t1) = (m0 * off.x + m1 * off.y, m2 * off.x + m3 * off.y);
        #[allow(clippy::cast_possible_truncation)]
        let f = |v: f64| v as f32;
        let (kind, ratio) = match g.kind {
            GradientKind::Linear => (0, 1.0),
            GradientKind::Radial => (1, 1.0),
            GradientKind::Elliptical { ratio } => (2, ratio),
            GradientKind::Conic => (3, 1.0),
        };
        #[allow(clippy::cast_precision_loss)]
        let ramp = (0..RAMP)
            .map(|i| {
                let (c, a) = g.colour(i as f64 / (RAMP - 1) as f64);
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let byte = |v: f64| v.round().clamp(0.0, 255.0) as u8;
                [byte(c[0]), byte(c[1]), byte(c[2]), byte(a * 255.0)]
            })
            .collect();
        GradientPaint {
            kind,
            ratio: f(ratio.max(1e-6)),
            from: [f(g.from.x), f(g.from.y)],
            to: [f(g.to.x), f(g.to.y)],
            to_frame: [f(m0), f(m1), f(m2), f(m3), f(t0), f(t1)],
            opacity: f(opacity.clamp(0.0, 1.0)),
            ramp,
        }
    }
}

fn first_point(model: &ExportModel) -> Option<Vec2> {
    let fills = model.fills.iter().flat_map(|f| &f.paths);
    let strokes = model.layers.iter().flat_map(|l| &l.paths);
    fills
        .chain(strokes)
        .find(|p| !p.segs.is_empty())
        .map(ExportPath::start)
}

fn solid(c: [u8; 3], opacity: f64) -> [f32; 4] {
    #[allow(clippy::cast_possible_truncation)]
    let a = opacity.clamp(0.0, 1.0) as f32;
    [
        f32::from(c[0]) / 255.0,
        f32::from(c[1]) / 255.0,
        f32::from(c[2]) / 255.0,
        a,
    ]
}

/// Where a scene point lies along `g`, as the shader works it out
/// (`Gradient::param` on the frame point, in `f32`).
#[must_use]
pub fn gradient_t(g: &GradientPaint, s: [f32; 2]) -> f32 {
    let m = g.to_frame;
    let p = [
        m[0] * s[0] + m[1] * s[1] + m[4],
        m[2] * s[0] + m[3] * s[1] + m[5],
    ];
    let (a, b) = (g.from, g.to);
    let d = [b[0] - a[0], b[1] - a[1]];
    let q = [p[0] - a[0], p[1] - a[1]];
    let len = (d[0] * d[0] + d[1] * d[1]).sqrt();
    match g.kind {
        0 => {
            let l2 = d[0] * d[0] + d[1] * d[1];
            if l2 > 0.0 {
                (q[0] * d[0] + q[1] * d[1]) / l2
            } else {
                0.0
            }
        }
        1 => {
            if len > 0.0 {
                (q[0] * q[0] + q[1] * q[1]).sqrt() / len
            } else {
                0.0
            }
        }
        2 => {
            if len <= 0.0 {
                return 0.0;
            }
            let u = [d[0] / len, d[1] / len];
            let (x, y) = (q[0] * u[0] + q[1] * u[1], q[0] * u[1] - q[1] * u[0]);
            ((x / len).powi(2) + (y / (len * g.ratio)).powi(2)).sqrt()
        }
        _ => {
            let tau = std::f32::consts::TAU;
            let ang = q[1].atan2(q[0]) - d[1].atan2(d[0]);
            ang.rem_euclid(tau) / tau
        }
    }
}

/// The ramp's colour at `t`, as a GPU's linear filter gives it: straight
/// RGBA, 0..1, the fill's opacity applied.
#[must_use]
pub fn gradient_colour(g: &GradientPaint, t: f32) -> [f32; 4] {
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    #[allow(clippy::cast_precision_loss)]
    let x = t * (RAMP - 1) as f32;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let i = (x.floor() as usize).min(RAMP - 2);
    #[allow(clippy::cast_precision_loss)]
    let k = x - i as f32;
    let (a, b) = (g.ramp[i], g.ramp[i + 1]);
    let c = |n: usize| (f32::from(a[n]) * (1.0 - k) + f32::from(b[n]) * k) / 255.0;
    [c(0), c(1), c(2), c(3) * g.opacity]
}

/// Combines source `s` onto backdrop `d` (premultiplied RGBA, 0..1) in
/// `mode`, the source at `opacity`: the W3C compositing formulas, exactly
/// as the GPU's combine pass runs them (in `f32`).
#[must_use]
pub fn blend(d: [f32; 4], s: [f32; 4], mode: BlendMode, opacity: f32) -> [f32; 4] {
    let s = s.map(|v| v * opacity);
    if s[3] <= 0.0 {
        return d;
    }
    let cs = [s[0] / s[3], s[1] / s[3], s[2] / s[3]];
    let cb = if d[3] > 0.0 {
        [d[0] / d[3], d[1] / d[3], d[2] / d[3]]
    } else {
        [0.0; 3]
    };
    let m = mix(cb, cs, mode);
    let out = |k: usize| s[k] * (1.0 - d[3]) + s[3] * d[3] * m[k] + (1.0 - s[3]) * d[k];
    [out(0), out(1), out(2), s[3] + d[3] - s[3] * d[3]]
}

fn mix(b: [f32; 3], s: [f32; 3], mode: BlendMode) -> [f32; 3] {
    use BlendMode as M;
    let each = |f: &dyn Fn(f32, f32) -> f32| [f(b[0], s[0]), f(b[1], s[1]), f(b[2], s[2])];
    match mode {
        M::Normal => s,
        M::Multiply => each(&|b, s| b * s),
        M::Screen => each(&|b, s| b + s - b * s),
        M::Overlay => each(&|b, s| hard(s, b)),
        M::Darken => each(&f32::min),
        M::Lighten => each(&f32::max),
        M::Difference => each(&|b, s| (b - s).abs()),
        M::Exclusion => each(&|b, s| b + s - 2.0 * b * s),
        M::Hue => set_lum(set_sat(s, sat(b)), lum(b)),
        M::Saturation => set_lum(set_sat(b, sat(s)), lum(b)),
        M::Color => set_lum(s, lum(b)),
        M::Luminosity => set_lum(b, lum(s)),
    }
}

fn hard(b: f32, s: f32) -> f32 {
    if s <= 0.5 {
        b * 2.0 * s
    } else {
        let t = 2.0 * s - 1.0;
        b + t - b * t
    }
}

fn lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - lum(c);
    let c = c.map(|v| v + d);
    let l = lum(c);
    let (n, x) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    let c = if n < 0.0 {
        c.map(|v| l + (v - l) * l / (l - n))
    } else {
        c
    };
    if x > 1.0 {
        c.map(|v| l + (v - l) * (1.0 - l) / (x - l))
    } else {
        c
    }
}

fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let (n, x) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    if x <= n {
        return [0.0; 3];
    }
    c.map(|v| (v - n) * s / (x - n))
}

/// Is scene point `p` inside `shape`, as the stencil pass decides it: the
/// winding of its fans at `p`, tested by the shape's rule.
#[must_use]
pub fn covers(shape: &Shape, p: [f32; 2]) -> bool {
    let mut winding = 0_i32;
    for t in shape.fan.as_chunks::<3>().0 {
        let side = |a: [f32; 2], b: [f32; 2]| {
            (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
        };
        let (d0, d1, d2) = (side(t[0], t[1]), side(t[1], t[2]), side(t[2], t[0]));
        if d0 > 0.0 && d1 > 0.0 && d2 > 0.0 {
            winding += 1;
        } else if d0 < 0.0 && d1 < 0.0 && d2 < 0.0 {
            winding -= 1;
        }
    }
    match shape.rule {
        Rule::EvenOdd => winding % 2 != 0,
        Rule::NonZero => winding != 0,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::cast_precision_loss)]
mod tests {
    use super::*;
    use crate::pipeline::{ExportFill, ExportLayer, PathSeg, Shape as Geo};
    use locus_doc::gradient::Stop;
    use locus_doc::{EntityId, LayerId, Operation};
    use locus_geom::{Circle, Line};

    fn line_path(pts: &[(f64, f64)]) -> ExportPath {
        let v: Vec<Vec2> = pts.iter().map(|&(x, y)| Vec2::new(x, y)).collect();
        ExportPath {
            segs: (0..v.len())
                .map(|i| PathSeg {
                    entity: EntityId::new(i as u64 + 1),
                    shape: Geo::Line(Line::new(v[i], v[(i + 1) % v.len()])),
                    reversed: false,
                })
                .collect(),
            closed: true,
            paint: None,
        }
    }

    fn circle_path(x: f64, y: f64, r: f64) -> ExportPath {
        ExportPath {
            segs: vec![PathSeg {
                entity: EntityId::new(99),
                shape: Geo::Circle(Circle {
                    center: Vec2::new(x, y),
                    radius: r,
                }),
                reversed: false,
            }],
            closed: true,
            paint: None,
        }
    }

    fn fill(layer: LayerId, paths: Vec<ExportPath>, colour: [u8; 3]) -> ExportFill {
        ExportFill {
            layer,
            paths,
            colour,
            opacity: 1.0,
            gradient: None,
            halftone: None,
            hatch: Vec::new(),
        }
    }

    fn draw_layer(id: LayerId) -> ExportLayer {
        ExportLayer::new(id, "Layer".into(), [0, 0, 0], Operation::Draw)
    }

    /// A ring (a circle with a hole), a bow tie that crosses itself and a
    /// square with a square hole: what the stencil must get right.
    fn tricky() -> ExportModel {
        let l = LayerId::new(1);
        ExportModel {
            layers: vec![draw_layer(l)],
            fills: vec![
                fill(
                    l,
                    vec![circle_path(10.0, 10.0, 8.0), circle_path(10.0, 10.0, 4.0)],
                    [200, 0, 0],
                ),
                fill(
                    l,
                    vec![line_path(&[
                        (25.0, 2.0),
                        (40.0, 18.0),
                        (40.0, 2.0),
                        (25.0, 18.0),
                    ])],
                    [0, 200, 0],
                ),
                fill(
                    l,
                    vec![
                        line_path(&[(2.0, 25.0), (18.0, 25.0), (18.0, 40.0), (2.0, 40.0)]),
                        line_path(&[(6.0, 30.0), (6.0, 35.0), (12.0, 35.0), (12.0, 30.0)]),
                    ],
                    [0, 0, 200],
                ),
            ],
            ..ExportModel::default()
        }
    }

    /// The fans cover exactly what the PNG writer fills: at every pixel
    /// centre the writer fills solidly or leaves empty (edges aside, where
    /// antialiasing blends), the stencil rule agrees.
    #[test]
    fn the_stencil_covers_what_the_png_writer_fills() {
        let model = tricky();
        let scene = Scene::build(&model, false);
        assert_eq!(scene.groups.len(), 1, "one plain layer is one group");
        let shapes = &scene.groups[0].shapes;
        assert_eq!(shapes.len(), 3);
        let (lo, hi) = (Vec2::new(0.0, 0.0), Vec2::new(45.0, 45.0));
        let n = 450_u32;
        for (i, f) in model.fills.iter().enumerate() {
            let one = ExportModel {
                layers: model.layers.clone(),
                fills: vec![f.clone()],
                ..ExportModel::default()
            };
            let px = crate::png::view(&one, lo, hi, (n, n), false).unwrap();
            let (mut inside, mut checked) = (0, 0);
            for y in 0..n {
                for x in 0..n {
                    let a = px[((y * n + x) * 4 + 3) as usize];
                    if a != 0 && a != 255 {
                        continue;
                    }
                    let w = Vec2::new(
                        lo.x + (f64::from(x) + 0.5) * 0.1,
                        hi.y - (f64::from(y) + 0.5) * 0.1,
                    ) - scene.origin;
                    let got = covers(&shapes[i], [w.x as f32, w.y as f32]);
                    assert_eq!(got, a == 255, "fill {i} at pixel ({x}, {y})");
                    inside += usize::from(got);
                    checked += 1;
                }
            }
            assert!(inside > 1000 && checked > 100_000, "{inside} of {checked}");
        }
    }

    #[test]
    fn holes_stay_open_and_a_bow_tie_fills_both_halves() {
        let scene = Scene::build(&tricky(), false);
        let s = &scene.groups[0].shapes;
        let at = |x: f64, y: f64| {
            let w = Vec2::new(x, y) - scene.origin;
            [w.x as f32, w.y as f32]
        };
        assert!(covers(&s[0], at(16.0, 10.0)) && !covers(&s[0], at(10.0, 10.0)));
        assert!(covers(&s[1], at(28.0, 10.0)) && covers(&s[1], at(37.0, 10.0)));
        assert!(!covers(&s[1], at(32.5, 16.0)));
        assert!(covers(&s[2], at(4.0, 27.0)) && !covers(&s[2], at(9.0, 32.0)));
    }

    #[test]
    fn groups_follow_the_png_writer() {
        let (a, b) = (LayerId::new(1), LayerId::new(2));
        let mut lb = draw_layer(b);
        lb.blend = BlendMode::Multiply;
        lb.opacity = 0.5;
        let sq = |x: f64| line_path(&[(x, 0.0), (x + 5.0, 0.0), (x + 5.0, 5.0), (x, 5.0)]);
        let mut model = ExportModel {
            layers: vec![draw_layer(a), lb],
            fills: vec![
                fill(a, vec![sq(0.0)], [1, 1, 1]),
                fill(a, vec![sq(6.0)], [1, 1, 1]),
                fill(b, vec![sq(12.0)], [2, 2, 2]),
                fill(a, vec![sq(18.0)], [1, 1, 1]),
            ],
            ..ExportModel::default()
        };
        model.layers[0].paths.push(sq(30.0));
        let scene = Scene::build(&model, true);
        let kinds: Vec<(BlendMode, f32, usize)> = scene
            .groups
            .iter()
            .map(|g| (g.blend, g.opacity, g.shapes.len()))
            .collect();
        // a's two fills; b's, multiplied; a's last fill and a's stroke,
        // plain and together.
        assert_eq!(
            kinds,
            [
                (BlendMode::Normal, 1.0, 2),
                (BlendMode::Multiply, 0.5, 1),
                (BlendMode::Normal, 1.0, 2),
            ]
        );
        let stroke = &scene.groups[2].shapes[1];
        assert_eq!(stroke.rule, Rule::NonZero);
        assert!(stroke.stroke_width.is_some());
        // Without strokes there is none.
        let scene = Scene::build(&model, false);
        assert_eq!(scene.groups.last().map(|g| g.shapes.len()), Some(1));
    }

    #[test]
    fn a_stroke_outline_covers_the_line_and_not_beside_it() {
        let l = LayerId::new(1);
        let mut layer = draw_layer(l);
        let mut open = line_path(&[(0.0, 0.0), (20.0, 0.0)]);
        open.closed = false;
        open.segs.truncate(1);
        layer.paths.push(open.clone());
        let width = layer.paint(&open).width;
        let model = ExportModel {
            layers: vec![layer],
            ..ExportModel::default()
        };
        let scene = Scene::build(&model, true);
        let s = &scene.groups[0].shapes[0];
        let at = |x: f64, y: f64| {
            let w = Vec2::new(x, y) - scene.origin;
            [w.x as f32, w.y as f32]
        };
        // Off the centreline: a point on a fan's edge counts for neither side,
        // as no pixel centre lands exactly there.
        assert!(covers(s, at(10.0, 0.05)));
        assert!(!covers(s, at(10.0, width)));
    }

    #[test]
    fn far_from_the_origin_points_stay_precise() {
        let l = LayerId::new(1);
        let far = 9_000.0;
        let model = ExportModel {
            layers: vec![draw_layer(l)],
            fills: vec![fill(
                l,
                vec![line_path(&[
                    (far, far),
                    (far + 0.01, far),
                    (far + 0.01, far + 0.01),
                    (far, far + 0.01),
                ])],
                [0, 0, 0],
            )],
            ..ExportModel::default()
        };
        let s = Scene::build(&model, false);
        let shape = &s.groups[0].shapes[0];
        assert!((shape.hi[0] - shape.lo[0] - 0.01).abs() < 1e-6);
    }

    #[test]
    fn an_empty_model_is_an_empty_scene() {
        let s = Scene::build(&ExportModel::default(), true);
        assert!(s.groups.is_empty() && s.vertices == 0 && !s.cut);
    }

    /// The gradient as the shader works it out matches the document's own
    /// `paint_at`, the PNG writer's, within 1 of 255, for every kind.
    #[test]
    fn gradients_match_the_document() {
        let kinds = [
            GradientKind::Linear,
            GradientKind::Radial,
            GradientKind::Elliptical { ratio: 0.4 },
            GradientKind::Conic,
        ];
        let l = LayerId::new(1);
        let outline = vec![line_path(&[
            (3.0, 4.0),
            (23.0, 4.0),
            (23.0, 14.0),
            (3.0, 14.0),
        ])];
        let mut worst = 0.0_f64;
        for kind in kinds {
            let mut g = Gradient::linear_from([10, 200, 30]);
            g.kind = kind;
            g.from = Vec2::new(0.3, 0.4);
            g.to = Vec2::new(0.8, 0.9);
            g.stops = vec![
                Stop {
                    pos: 0.0,
                    colour: [0, 0, 0],
                    opacity: 1.0,
                },
                Stop {
                    pos: 0.5,
                    colour: [255, 255, 255],
                    opacity: 0.5,
                },
                Stop {
                    pos: 1.0,
                    colour: [0, 64, 255],
                    opacity: 1.0,
                },
            ];
            let pts: Vec<Vec2> = [(3.0, 4.0), (23.0, 4.0), (23.0, 14.0), (3.0, 14.0)]
                .iter()
                .map(|&(x, y)| Vec2::new(x, y))
                .collect();
            let frame = Frame::fit(&pts, 0.3, true).unwrap();
            let mut f = fill(l, outline.clone(), [0, 0, 0]);
            f.opacity = 0.8;
            f.gradient = Some((g.clone(), frame));
            let model = ExportModel {
                layers: vec![draw_layer(l)],
                fills: vec![f],
                ..ExportModel::default()
            };
            let scene = Scene::build(&model, false);
            let Paint::Gradient(gp) = &scene.groups[0].shapes[0].paint else {
                panic!("a gradient");
            };
            for i in 0..2000 {
                let w = Vec2::new(3.0 + (i % 50) as f64 * 0.4, 4.0 + (i / 50) as f64 * 0.25);
                let (want, a) = locus_doc::gradient::paint_at(&g, &frame, 0.8, w);
                let s = w - scene.origin;
                let got = gradient_colour(gp, gradient_t(gp, [s.x as f32, s.y as f32]));
                for k in 0..3 {
                    worst = worst.max((f64::from(got[k]) * 255.0 - want[k]).abs());
                }
                worst = worst.max((f64::from(got[3]) - a).abs() * 255.0);
            }
        }
        assert!(worst <= 1.0, "off by {worst:.2} of 255");
    }

    /// The GPU's combine formula matches the PNG writer's compositing (and
    /// so the Raster preview) within 1 of 255 in all 12 modes, opaque and
    /// see-through, at full and part opacity (ADR 0021).
    #[test]
    fn the_gpu_formula_matches_the_png_writer_in_every_mode() {
        let n = 4096_u32;
        let pixels = |seed: u32, alpha: &dyn Fn(u32) -> u8| {
            let mut p = tiny_skia::Pixmap::new(n, 1).unwrap();
            let mut x = seed;
            for (i, px) in p.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let a = alpha(i as u32);
                for c in &mut px[..3] {
                    x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    *c = u8::try_from(((x >> 24) & 255) * u32::from(a) / 255).unwrap();
                }
                px[3] = a;
            }
            p
        };
        let cases = [
            (pixels(1, &|_| 255), pixels(7, &|_| 255), 1.0),
            (
                pixels(3, &|i| (i % 256) as u8),
                pixels(11, &|i| ((i * 7) % 256) as u8),
                1.0,
            ),
            (
                pixels(5, &|_| 255),
                pixels(13, &|i| ((i * 3) % 256) as u8),
                0.6,
            ),
            (
                pixels(9, &|i| ((i * 5) % 256) as u8),
                pixels(17, &|_| 255),
                0.35,
            ),
        ];
        let mut off = Vec::new();
        for mode in BlendMode::ALL {
            let mut worst = 0.0_f32;
            for (d, s, o) in &cases {
                let mut png = d.clone();
                crate::png::composite(&mut png, s, mode, *o);
                let at = |p: &tiny_skia::Pixmap, i: usize| -> [f32; 4] {
                    let q = &p.data()[i * 4..i * 4 + 4];
                    [0, 1, 2, 3].map(|k| f32::from(q[k]) / 255.0)
                };
                #[allow(clippy::cast_possible_truncation)]
                let o32 = *o as f32;
                for i in 0..n as usize {
                    let gpu = blend(at(d, i), at(s, i), mode, o32);
                    let want = at(&png, i);
                    for k in 0..4 {
                        worst = worst.max((gpu[k] - want[k]).abs() * 255.0);
                    }
                }
            }
            if worst > 1.0 {
                off.push(format!("{}: {worst:.2}", mode.name()));
            }
        }
        assert!(off.is_empty(), "off by more than 1 of 255: {off:?}");
    }

    /// #619: strokes that merge are one shape covering what the PNG writer
    /// paints, the joint included; kept apart, they are two.
    #[test]
    fn merged_strokes_are_one_shape() {
        use locus_doc::{Cap, Command, Document, Editor, Geom, Style};
        let mut ed = Editor::new(Document::new());
        let mut add = |geom, style| {
            ed.apply(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                style,
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let p = [(5.0, 5.0), (30.0, 5.0), (30.0, 35.0)].map(|(x, y)| {
            let pos = Vec2::new(x, y);
            add(Geom::Point { pos }, Style::default())
        });
        // Drawn towards and away from the joint, so they run both ways.
        for (start, end, cap) in [(p[0], p[1], Cap::Round), (p[2], p[1], Cap::Square)] {
            let mut style = Style {
                width: 6.0,
                opacity: 0.4,
                ..Style::default()
            };
            style.line.cap = cap;
            add(Geom::Line { start, end }, style);
        }
        let model = crate::pipeline::collect(ed.document());
        let scene = Scene::build(&model, true);
        assert_eq!(scene.groups.len(), 1);
        let [shape] = scene.groups[0].shapes.as_slice() else {
            panic!("{} shapes", scene.groups[0].shapes.len());
        };
        let (lo, hi, n) = (Vec2::ZERO, Vec2::new(45.0, 45.0), 450_u32);
        let px = crate::png::view(&model, lo, hi, (n, n), true).unwrap();
        let mut inside = 0;
        for (i, p) in px.chunks(4).enumerate() {
            if p[3] != 0 && p[3] != 102 {
                continue;
            }
            let (x, y) = (i as u32 % n, i as u32 / n);
            let at = |v: u32| (f64::from(v) + 0.5) * 0.1;
            let w = Vec2::new(at(x), hi.y - at(y)) - scene.origin;
            let got = covers(shape, [w.x as f32, w.y as f32]);
            assert_eq!(got, p[3] == 102, "pixel ({x}, {y})");
            inside += usize::from(got);
        }
        assert!(inside > 30_000, "{inside}");
        ed.apply(&Command::SetKeepOverlaps { on: true }).unwrap();
        let model = crate::pipeline::collect(ed.document());
        assert_eq!(Scene::build(&model, true).groups[0].shapes.len(), 2);
    }
}

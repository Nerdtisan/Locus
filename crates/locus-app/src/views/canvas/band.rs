// SPDX-License-Identifier: AGPL-3.0-or-later
//! Wide translucent lines (#574): Machine preview's pen and kerf bands and
//! the styled halo, drawn as one even shape. egui's thick polylines overlap
//! themselves at joins, and so do the triangles of `locus_stroke::raw_mesh` at
//! tight inner corners; at 30 % that shows. So the stroke's triangles are cut
//! into pixel rows, and each row's spans are merged before drawing: every
//! point is covered once, whatever the path does.

use egui::{Color32, Mesh, Painter, Pos2, Rect, Shape, Stroke, pos2};
use locus_geom::Vec2;
use locus_stroke::{Chain, Limits, LineStyle, raw_mesh};

/// Screen flatness of a band's outline, points.
const FLAT_PT: f64 = 0.1;

/// Spans of one path closer than this are one, points.
const JOIN_PT: f32 = 0.05;

/// The polyline `pts` without the points a screen can't tell apart (closer
/// than a third of a point); the ends stay.
pub(crate) fn thin(pts: &[Pos2]) -> Vec<Pos2> {
    let mut out: Vec<Pos2> = Vec::with_capacity(pts.len().min(256));
    for (i, p) in pts.iter().enumerate() {
        let far = out.last().is_none_or(|q| q.distance_sq(*p) > 0.1);
        if far {
            out.push(*p);
        } else if i + 1 == pts.len() && out.len() > 1 {
            out.pop();
            out.push(*p);
        }
    }
    out
}

/// What draws the path `pts` with `stroke`. A mark too small for [`thin`] to
/// keep two of its points (a pen's touch, a tiny ring) is a dot as wide as
/// the line: egui draws nothing for a line of one point. Points that aren't
/// numbers draw no dot.
pub(crate) fn path_shape(pts: &[Pos2], stroke: Stroke) -> Option<Shape> {
    let thinned = thin(pts);
    if let [p] = thinned[..] {
        let real = pts.iter().all(|q| q.is_finite());
        return real.then(|| Shape::circle_filled(p, stroke.width / 2.0, stroke.color));
    }
    (!thinned.is_empty()).then(|| Shape::line(thinned, stroke))
}

/// The stroke of `chain`, `width` mm wide with `line`'s cap and join, as
/// triangles good to a fraction of a point at `pt_per_mm`.
pub(crate) fn triangles(
    chain: &Chain,
    width: f64,
    line: &LineStyle,
    pt_per_mm: f64,
) -> Vec<[Vec2; 3]> {
    let style = LineStyle {
        cap: line.cap,
        join: line.join,
        align: line.align,
        ..LineStyle::default()
    };
    let tol = (FLAT_PT / pt_per_mm.max(1e-6)).clamp(1e-4, 10.0);
    let mut out = Vec::new();
    if raw_mesh(chain, width, &style, tol, &Limits::default(), &mut out).is_err() {
        out.clear(); // over the limits (§6.2.1): export reports it
    }
    out
}

/// The merged spans of `tris` on each row `step` high within `clip`: the
/// row's middle, then the spans left to right, never overlapping.
pub(crate) fn rows(tris: &[[Pos2; 3]], clip: Rect, step: f32) -> Vec<(f32, Vec<(f32, f32)>)> {
    let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
    for p in tris.iter().flatten() {
        lo = lo.min(p.y);
        hi = hi.max(p.y);
    }
    let (lo, hi) = (lo.max(clip.top()), hi.min(clip.bottom()));
    // Also false for NaN.
    let ok = lo < hi && step > 0.0 && ((hi - lo) / step) < 100_000.0;
    if !ok {
        return Vec::new();
    }
    let first = (lo / step).floor();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let n = ((hi / step).ceil() - first) as usize;
    #[allow(clippy::cast_precision_loss)]
    let mid = |i: usize| (first + i as f32 + 0.5) * step;
    let mut out: Vec<Vec<(f32, f32)>> = vec![Vec::new(); n];
    for t in tris {
        let (y0, y1) = (
            t[0].y.min(t[1].y).min(t[2].y).max(lo),
            t[0].y.max(t[1].y).max(t[2].y).min(hi),
        );
        if y0.partial_cmp(&y1).is_none_or(core::cmp::Ordering::is_gt)
            || t.iter().all(|p| p.x < clip.left())
            || t.iter().all(|p| p.x > clip.right())
        {
            continue;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let (a, b) = (
            ((y0 / step).floor() - first).max(0.0) as usize,
            (((y1 / step).floor() - first).max(0.0) as usize).min(n - 1),
        );
        for (i, row) in out.iter_mut().enumerate().take(b + 1).skip(a) {
            let y = mid(i);
            let (mut l, mut r) = (f32::INFINITY, f32::NEG_INFINITY);
            for (p, q) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
                // Half-open, so a shared vertex counts once.
                if (p.y <= y) != (q.y <= y) {
                    let x = p.x + (q.x - p.x) * ((y - p.y) / (q.y - p.y));
                    l = l.min(x);
                    r = r.max(x);
                }
            }
            let (l, r) = (l.max(clip.left()), r.min(clip.right()));
            if l < r {
                row.push((l, r));
            }
        }
    }
    out.into_iter()
        .enumerate()
        .filter(|(_, r)| !r.is_empty())
        .map(|(i, mut spans)| {
            spans.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut merged: Vec<(f32, f32)> = Vec::new();
            for (l, r) in spans {
                match merged.last_mut() {
                    Some(m) if l <= m.1 + JOIN_PT => m.1 = m.1.max(r),
                    _ => merged.push((l, r)),
                }
            }
            (mid(i), merged)
        })
        .collect()
}

/// The inside of the loops `under`, along the row at `y`: spans left to
/// right, by the non-zero rule.
fn inside(under: &[Vec<Pos2>], y: f32) -> Vec<(f32, f32)> {
    let mut at: Vec<(f32, i32)> = Vec::new();
    for l in under {
        let Some(mut a) = l.last().copied() else {
            continue;
        };
        for &b in l {
            if (a.y <= y) != (b.y <= y) {
                let x = a.x + (b.x - a.x) * (y - a.y) / (b.y - a.y);
                at.push((x, if b.y > a.y { 1 } else { -1 }));
            }
            a = b;
        }
    }
    at.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out = Vec::new();
    let (mut winding, mut from) = (0, 0.0);
    for (x, turn) in at {
        let was = winding;
        winding += turn;
        if was == 0 {
            from = x;
        } else if winding == 0 {
            out.push((from, x));
        }
    }
    out
}

/// `spans` without `holes`; both left to right.
fn without(spans: &[(f32, f32)], holes: &[(f32, f32)]) -> Vec<(f32, f32)> {
    let mut out = Vec::new();
    for &(mut l, r) in spans {
        for &(a, z) in holes {
            if z <= l || a >= r {
                continue;
            }
            if a > l {
                out.push((l, a));
            }
            l = z;
        }
        if r > l {
            out.push((l, r));
        }
    }
    out
}

/// Draw the stroke of `chain` in `colour`, each point once, and none of it
/// inside `under`. `to` maps world to screen at `pt_per_mm`; `width_pt` is on
/// screen.
pub(crate) fn draw(
    painter: &Painter,
    (chain, line): (&Chain, &LineStyle),
    under: &[super::machine::Outline],
    to: impl Fn(Vec2) -> Pos2,
    pt_per_mm: f64,
    width_pt: f32,
    colour: Color32,
) {
    let clip = painter.clip_rect();
    if !off_screen(chain, &to, width_pt, clip) {
        let tris: Vec<[Pos2; 3]> =
            triangles(chain, f64::from(width_pt) / pt_per_mm, line, pt_per_mm)
                .into_iter()
                .map(|t| t.map(&to))
                .collect();
        let step = 1.0 / painter.pixels_per_point().max(0.5);
        let under: Vec<Vec<Pos2>> = under
            .iter()
            .map(|l| l.iter().map(|&q| to(q)).collect())
            .collect();
        let mut out = Mesh::default();
        for (y, mut spans) in rows(&tris, clip, step) {
            if !under.is_empty() {
                spans = without(&spans, &inside(&under, y));
            }
            for (l, r) in spans {
                out.add_colored_rect(
                    Rect::from_min_max(pos2(l, y - step / 2.0), pos2(r, y + step / 2.0)),
                    colour,
                );
            }
        }
        if !out.is_empty() {
            painter.add(out);
        }
    }
}

/// Is all of the stroke outside `clip`? Miters reach further than half the
/// width, so it keeps a few widths' room.
fn off_screen(chain: &Chain, to: &impl Fn(Vec2) -> Pos2, width_pt: f32, clip: Rect) -> bool {
    let Some(b) = chain
        .segs
        .iter()
        .map(locus_region::Seg::bbox)
        .reduce(locus_geom::Aabb::union)
    else {
        return true;
    };
    !Rect::from_two_pos(to(b.min), to(b.max))
        .expand(width_pt * 4.0)
        .intersects(clip)
}

#[cfg(test)]
mod tests {
    use super::*;
    use locus_region::Seg;

    fn line(pts: &[(f64, f64)], closed: bool) -> Chain {
        let v: Vec<Vec2> = pts.iter().map(|p| Vec2::new(p.0, p.1)).collect();
        let mut segs: Vec<Seg> = v
            .windows(2)
            .map(|w| Seg::Line { a: w[0], b: w[1] })
            .collect();
        if closed && v.len() > 2 {
            segs.push(Seg::Line {
                a: v[v.len() - 1],
                b: v[0],
            });
        }
        Chain { segs, closed }
    }

    /// #877: a band has nothing inside a cover, holes excepted.
    #[test]
    fn a_band_stops_at_the_cover() {
        let square =
            |lo: f32, hi: f32| vec![pos2(lo, lo), pos2(hi, lo), pos2(hi, hi), pos2(lo, hi)];
        let mut hole = square(4.0, 6.0);
        hole.reverse();
        let under = [square(2.0, 8.0), hole];
        assert_eq!(inside(&under, 1.0), []);
        assert_eq!(inside(&under, 3.0), [(2.0, 8.0)]);
        assert_eq!(inside(&under, 5.0), [(2.0, 4.0), (6.0, 8.0)]);
        let band = [(0.0, 10.0), (11.0, 12.0)];
        assert_eq!(
            without(&band, &inside(&under, 5.0)),
            [(0.0, 2.0), (4.0, 6.0), (8.0, 10.0), (11.0, 12.0)]
        );
        assert_eq!(without(&[(3.0, 7.0)], &inside(&under, 3.0)), []);
    }

    fn shapes() -> Vec<(&'static str, Chain)> {
        let arc = Seg::Arc {
            center: Vec2::new(50.0, 50.0),
            radius: 20.0,
            start: 0.3,
            sweep: 4.0,
        };
        vec![
            (
                "arc",
                Chain {
                    segs: vec![arc],
                    closed: false,
                },
            ),
            (
                "tight zigzag",
                line(
                    &[
                        (20.0, 20.0),
                        (70.0, 24.0),
                        (22.0, 28.0),
                        (70.0, 32.0),
                        (24.0, 60.0),
                    ],
                    false,
                ),
            ),
            (
                "loop",
                line(&[(20.0, 20.0), (80.0, 25.0), (60.0, 80.0)], true),
            ),
        ]
    }

    /// The area of the rows.
    fn area(rows: &[(f32, Vec<(f32, f32)>)], step: f32) -> f64 {
        rows.iter()
            .flat_map(|(_, s)| s)
            .map(|(l, r)| f64::from((r - l) * step))
            .sum()
    }

    /// #574: each point is covered once, and together the rows are the
    /// stroke's exact area.
    #[test]
    fn a_band_covers_each_point_once() {
        let clip = Rect::from_min_max(pos2(-500.0, -500.0), pos2(2000.0, 2000.0));
        let style = LineStyle::default();
        for (name, chain) in shapes() {
            for scale in [2.0, 8.0] {
                let tris: Vec<[Pos2; 3]> = triangles(&chain, 8.0, &style, scale)
                    .into_iter()
                    .map(|t| t.map(|p| pos2((p.x * scale) as f32, (p.y * scale) as f32)))
                    .collect();
                let rows = rows(&tris, clip, 0.5);
                for (_, spans) in &rows {
                    for w in spans.windows(2) {
                        assert!(w[0].1 < w[1].0, "{name}: {w:?}");
                    }
                }
                let want: f64 = locus_stroke::expand(&chain, 8.0, &style, &Limits::default())
                    .map(|a| a.loops.iter().map(locus_region::Loop::area).sum())
                    .unwrap_or(0.0)
                    * scale
                    * scale;
                let got = area(&rows, 0.5);
                assert!(
                    want > 0.0 && (got - want).abs() < want * 0.01,
                    "{name} at {scale}: {got} {want}"
                );
            }
        }
    }

    /// Triangles follow the screen's tolerance, not the export's.
    #[test]
    fn a_band_is_as_fine_as_the_screen() {
        let (_, arc) = shapes().remove(0);
        let count = |s| triangles(&arc, 1.0, &LineStyle::default(), s).len();
        assert!(count(1.0) < 200, "{}", count(1.0));
        assert!(count(1.0) < count(100.0));
        let pts: Vec<Pos2> = (0..10_000).map(|i| pos2(i as f32 * 0.01, 0.0)).collect();
        let t = thin(&pts);
        assert!(t.len() < 400 && t.first() == pts.first() && t.last() == pts.last());
        assert_eq!(thin(&pts[..1]).len(), 1);
    }

    #[test]
    fn a_path_too_small_for_a_line_is_a_dot() {
        let stroke = Stroke::new(1.5, Color32::RED);
        let dot = Some(Shape::circle_filled(pos2(3.0, 4.0), 0.75, Color32::RED));
        let touch = [pos2(3.0, 4.0), pos2(3.025, 4.0)];
        assert_eq!(path_shape(&touch, stroke), dot);
        assert_eq!(path_shape(&touch[..1], stroke), dot);
        let path = [
            pos2(0.0, 0.0),
            pos2(0.1, 0.0),
            pos2(5.0, 0.0),
            pos2(5.0, 5.0),
        ];
        assert_eq!(
            path_shape(&path, stroke),
            Some(Shape::line(thin(&path), stroke))
        );
        assert_eq!(path_shape(&[], stroke), None);
        let nan = pos2(f32::NAN, f32::NAN);
        for bad in [[nan, nan], [nan, touch[0]], [touch[0], nan]] {
            assert_eq!(path_shape(&bad, stroke), None, "{bad:?}");
        }
    }

    /// How a frame of single dots compares with one of small rings.
    #[test]
    #[ignore = "timing, run by hand"]
    fn dot_timing() {
        let stroke = Stroke::new(1.25, Color32::RED);
        for (name, radius) in [("dots", 0.1_f32), ("rings", 1.0)] {
            let shapes: Vec<Shape> = (0..50_000_u16)
                .filter_map(|i| {
                    let at = pos2(f32::from(i % 250) * 4.0, f32::from(i / 250) * 4.0);
                    let ring: Vec<Pos2> = (0..=16_u8)
                        .map(|k| {
                            let a = f32::from(k) * core::f32::consts::TAU / 16.0;
                            at + radius * egui::vec2(a.cos(), a.sin())
                        })
                        .collect();
                    path_shape(&ring, stroke)
                })
                .collect();
            let ctx = egui::Context::default();
            let frame = |shapes: Vec<Shape>| {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 1000.0))),
                    ..egui::RawInput::default()
                };
                let out = ctx.run_ui(input, |ui| {
                    ui.painter().extend(shapes.iter().cloned());
                });
                let ppp = out.pixels_per_point;
                let meshes = ctx.tessellate(out.shapes.clone(), ppp);
                let _ = crate::testutil::Cleared::cleared(out);
                meshes.len()
            };
            // The first frame builds the font atlas the dots come from.
            frame(Vec::new());
            let n = shapes.len();
            let t = std::time::Instant::now();
            frame(shapes);
            println!("{n} {name}: {:?}", t.elapsed());
        }
    }

    #[test]
    fn nothing_is_drawn_off_screen_or_for_bad_numbers() {
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(10.0, 10.0));
        let off = [[pos2(20.0, 20.0), pos2(30.0, 20.0), pos2(20.0, 30.0)]];
        assert!(rows(&off, clip, 1.0).is_empty());
        let nan = [[pos2(f32::NAN, f32::NAN), pos2(3.0, 2.0), pos2(2.0, 3.0)]];
        let _ = rows(&nan, clip, 1.0);
        assert!(rows(&[], clip, 1.0).is_empty());
    }
}

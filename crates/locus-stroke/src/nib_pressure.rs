// SPDX-License-Identifier: AGPL-3.0-or-later

//! A calligraphic nib whose size follows a pen's pressure (#688, ADR 0019
//! *Built in #688*): the area swept by the nib `E` as its size k(s) changes
//! along the path.
//!
//! The path is cut into short pieces, each a straight chord with k linear in
//! it. For one piece the swept area is **exactly** the convex hull of the
//! nib at its two ends (C₀ + k₀E and C₁ + k₁E): the copies in between are
//! convex combinations of those two. The sweep is the union of the pieces'
//! hulls. Unlike the envelope C + k·p\*(n) (the spike on
//! `spike/688-envelope`), a hull never folds, however fast the pressure
//! changes or tight the curve, and it needs no cut at the nib's parallel or
//! curvature points. Arcs are chorded finely enough that the chords stay
//! within the tolerance.
//!
//! A hull of two copies of one shape is the two copies' outlines with two
//! common tangents between them. They swap at the two normals where
//! g(θ) = n·d + dk·h(n) changes sign (d the centres' offset, dk the size's
//! change, h the nib's support function); with no sign change one copy
//! holds the other.

use crate::brush::Nib;
use crate::pressure::Pressure;
use crate::vary::{Cleaned, fit, line, lower, sector};
use crate::{Chain, Limits, LineStyle, StrokeError};
use core::f64::consts::{PI, TAU};
use locus_geom::{Aabb, Cubic, Vec2};
use locus_region::{Area, Edge, Loop, Seg, union_all};

/// The smallest size factor: never down to nothing, as Random's.
const MIN_K: f64 = 0.05;
/// Most chords one arc is cut into.
const MAX_ARC_CHORDS: usize = 4096;
/// Samples looking for where the hull swaps from one copy to the other.
const SWAP_SAMPLES: usize = 720;

/// How a stroke's nib size follows its pressure.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Scale<'a> {
    pub amount: f64,
    pub pressure: &'a Pressure,
}

impl Scale<'_> {
    /// The nib's size factor at `t` (0..=1 of the path's length).
    pub fn k(&self, t: f64) -> f64 {
        (1.0 + self.amount * (2.0 * self.pressure.at(t) - 1.0)).max(MIN_K)
    }

    /// The largest factor anywhere: the pressure is linear between points.
    fn max_k(&self) -> f64 {
        self.pressure
            .points
            .iter()
            .map(|p| self.k(p.t))
            .fold(MIN_K, f64::max)
    }
}

/// How a style's nib is drawn.
pub(crate) enum Plan<'a> {
    /// One size all along.
    Fixed(Nib),
    /// Size by pressure along the stroke.
    Varying(Nib, Scale<'a>),
}

/// The nib plan of `style`, `None` when it has no nib. A stroke with no
/// (valid) pressure, or one whose pressure never moves the size, is Fixed,
/// and so draws as it always did.
pub(crate) fn plan(style: &LineStyle) -> Option<Plan<'_>> {
    let nib = style.nib()?;
    let (Some(amount), Some(pressure)) = (
        style.brush.as_ref().and_then(|b| b.pressure_amount()),
        style.pressure.as_ref().filter(|p| p.validate().is_ok()),
    ) else {
        return Some(Plan::Fixed(nib));
    };
    let scale = Scale { amount, pressure };
    let ks: Vec<f64> = pressure.points.iter().map(|p| scale.k(p.t)).collect();
    let (lo, hi) = ks
        .iter()
        .fold((f64::MAX, f64::MIN), |(lo, hi), k| (lo.min(*k), hi.max(*k)));
    if hi - lo < 1e-9 {
        return Some(Plan::Fixed(Nib {
            a: nib.a * lo,
            b: nib.b * lo,
            ..nib
        }));
    }
    Some(Plan::Varying(nib, scale))
}

/// A sample of the path: the nib's centre and size factor.
#[derive(Debug, Clone, Copy)]
struct Stop {
    c: Vec2,
    k: f64,
}

/// The chords of each segment (lines and arcs) of `chain`, each with the
/// stops at its ends.
fn chords(
    chain: &Chain,
    scale: &Scale,
    tol: f64,
    limits: &Limits,
) -> Result<Vec<Vec<Stop>>, StrokeError> {
    let total: f64 = chain.segs.iter().map(Seg::length).sum();
    if !(total.is_finite() && total > 0.0) {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(chain.segs.len());
    let mut s0 = 0.0;
    let mut count = 0usize;
    for seg in &chain.segs {
        let len = seg.length();
        let mut us = vec![0.0, 1.0];
        if len > 0.0 {
            for p in &scale.pressure.points {
                let u = (p.t * total - s0) / len;
                if u > 1e-9 && u < 1.0 - 1e-9 {
                    us.push(u);
                }
            }
        }
        if let Seg::Arc { radius, sweep, .. } = *seg {
            // Chords stay within a quarter of the tolerance of the arc.
            let r = radius.abs().max(1e-9);
            let step = 2.0 * (1.0 - (0.25 * tol / r).min(1.0)).acos();
            let n = ((sweep.abs() / step.max(1e-6)).ceil() as usize).clamp(1, MAX_ARC_CHORDS);
            us.extend((1..n).map(|i| i as f64 / n as f64));
        }
        us.sort_by(f64::total_cmp);
        us.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
        count += us.len();
        if count > limits.pieces {
            return Err(StrokeError::Limit {
                what: "outline pieces",
                count,
            });
        }
        out.push(
            us.iter()
                .map(|&u| Stop {
                    c: seg.at(u),
                    k: scale.k((s0 + u * len) / total),
                })
                .collect(),
        );
        s0 += len;
    }
    Ok(out)
}

/// The normal angle's unit vector.
fn dir(theta: f64) -> Vec2 {
    Vec2::new(theta.cos(), theta.sin())
}

/// The nib's support function: its extent along unit `n`.
fn h(nib: &Nib, n: Vec2) -> f64 {
    n.dot(nib.support_point(n))
}

/// The nib parameter of the point whose normal is at angle `theta`.
fn phi(nib: &Nib, theta: f64) -> f64 {
    let (u, v) = nib.axes();
    let n = dir(theta);
    (nib.b * n.dot(v)).atan2(nib.a * n.dot(u))
}

/// A hull of two copies of the nib.
enum Hull {
    /// One copy holds the other (or they are alike).
    One(Stop),
    /// `hi` is outermost for normals in `[t0, t1]`, `lo` for the rest.
    Two {
        hi: Stop,
        lo: Stop,
        t0: f64,
        t1: f64,
    },
    /// The four corners of a flat nib's hull, CCW.
    Poly(Vec<Vec2>),
    /// Numerical trouble finding the swap: both copies, nothing between.
    Pair(Stop, Stop),
}

fn hull(nib: &Nib, a: Stop, b: Stop) -> Hull {
    if nib.b <= 1e-7 {
        return Hull::Poly(flat_hull(nib, a, b));
    }
    let (d, dk) = (b.c - a.c, b.k - a.k);
    let g = |t: f64| {
        let n = dir(t);
        n.dot(d) + dk * h(nib, n)
    };
    let mut roots = Vec::new();
    let mut prev = g(0.0);
    let mut peak = (prev.abs(), 0.0);
    for i in 1..=SWAP_SAMPLES {
        let t = TAU * i as f64 / SWAP_SAMPLES as f64;
        // The last sample is the first again, so a root at 0 is found.
        let cur = if i == SWAP_SAMPLES { g(0.0) } else { g(t) };
        if cur.abs() > peak.0 {
            peak = (cur.abs(), t);
        }
        // An exact zero counts as positive, so a root on a sample is found.
        if (prev < 0.0) != (cur < 0.0) {
            let (mut lo, mut hi) = (TAU * (i - 1) as f64 / SWAP_SAMPLES as f64, t);
            let up = prev < 0.0;
            for _ in 0..60 {
                let mid = 0.5 * (lo + hi);
                if (g(mid) > 0.0) == up {
                    hi = mid;
                } else {
                    lo = mid;
                }
            }
            roots.push((0.5 * (lo + hi), up));
        }
        prev = cur;
    }
    // The copies are alike: noise would find roots everywhere.
    if peak.0 < 1e-12 {
        return Hull::One(b);
    }
    match roots.as_slice() {
        [] => Hull::One(if g(peak.1) > 0.0 { b } else { a }),
        // `hi` is outermost between the two roots (`up`: b is, after the first).
        [(r0, up0), (r1, _)] => {
            let (hi, lo) = if *up0 { (b, a) } else { (a, b) };
            Hull::Two {
                hi,
                lo,
                t0: *r0,
                t1: *r1,
            }
        }
        _ => Hull::Pair(a, b),
    }
}

/// The convex hull of the flat nib's two ends at both stops, CCW.
fn flat_hull(nib: &Nib, a: Stop, b: Stop) -> Vec<Vec2> {
    let (u, _) = nib.axes();
    let mut pts: Vec<Vec2> = [a, b]
        .iter()
        .flat_map(|s| [s.c + u * (nib.a * s.k), s.c - u * (nib.a * s.k)])
        .collect();
    pts.sort_by(|p, q| p.x.total_cmp(&q.x).then(p.y.total_cmp(&q.y)));
    pts.dedup_by(|p, q| p.distance(*q) < 1e-9);
    if pts.len() < 3 {
        return Vec::new();
    }
    let cross = |o: Vec2, p: Vec2, q: Vec2| (p - o).x * (q - o).y - (p - o).y * (q - o).x;
    let mut hull: Vec<Vec2> = Vec::new();
    for pass in 0..2 {
        let start = hull.len();
        let it: Box<dyn Iterator<Item = &Vec2>> = if pass == 0 {
            Box::new(pts.iter())
        } else {
            Box::new(pts.iter().rev())
        };
        for &p in it {
            while hull.len() >= start + 2
                && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 1e-12
            {
                hull.pop();
            }
            hull.push(p);
        }
        hull.pop();
    }
    if hull.len() < 3 {
        return Vec::new();
    }
    // A sliver is no area (a path along a flat nib's width).
    let area: f64 = (0..hull.len())
        .map(|i| {
            let (p, q) = (hull[i], hull[(i + 1) % hull.len()]);
            p.x * q.y - q.x * p.y
        })
        .sum::<f64>()
        * 0.5;
    if area > 1e-9 { hull } else { Vec::new() }
}

/// The nib scaled at `s`, at parameter `p`.
fn at(nib: &Nib, s: Stop, p: f64) -> Vec2 {
    s.c + nib.point(p) * s.k
}

/// `s`'s outline from parameter `p0` to `p1` (CCW) as edges, within `tol`.
fn arc_edges(
    nib: &Nib,
    s: Stop,
    (p0, p1): (f64, f64),
    tol: f64,
    limits: &Limits,
    cubics: &mut Vec<Cubic>,
    out: &mut Vec<Edge>,
) -> Result<(), StrokeError> {
    if nib.is_round() {
        // The parameter is the angle from the nib's axis; the arc is exact.
        out.push(Edge {
            seg: Seg::Arc {
                center: s.c,
                radius: nib.a * s.k,
                start: p0 + nib.angle,
                sweep: p1 - p0,
            },
            source: 0,
        });
        return Ok(());
    }
    let f = |t: f64| at(nib, s, t);
    let mut cs = Vec::new();
    // Quarter turns at most, as the fixed nib is fitted.
    let n = (((p1 - p0) / (PI * 0.5)).ceil() as usize).max(1);
    for i in 0..n {
        let (a, b) = (
            p0 + (p1 - p0) * i as f64 / n as f64,
            p0 + (p1 - p0) * (i + 1) as f64 / n as f64,
        );
        fit(&f, a, b, tol, limits.pieces, &mut cs)?;
    }
    for c in cs {
        cubics.push(c);
        lower(&c, tol, cubics.len() as u64, out);
    }
    Ok(())
}

/// One hull as a closed CCW loop; `None` when it has no area.
fn loop_of(
    nib: &Nib,
    h: &Hull,
    tol: f64,
    limits: &Limits,
    cubics: &mut Vec<Cubic>,
) -> Result<Vec<Loop>, StrokeError> {
    let mut edges = Vec::new();
    let whole = |s: Stop,
                 edges: &mut Vec<Edge>,
                 cubics: &mut Vec<Cubic>|
     -> Result<Option<Loop>, StrokeError> {
        if nib.is_round() {
            return Ok(sector(s.c, nib.a * s.k, 0.0, TAU));
        }
        arc_edges(nib, s, (0.0, TAU), tol, limits, cubics, edges)?;
        Ok(Some(Loop {
            edges: std::mem::take(edges),
        }))
    };
    match h {
        Hull::One(s) => Ok(whole(*s, &mut edges, cubics)?.into_iter().collect()),
        Hull::Pair(a, b) => {
            let mut out: Vec<Loop> = whole(*a, &mut edges, cubics)?.into_iter().collect();
            out.extend(whole(*b, &mut edges, cubics)?);
            Ok(out)
        }
        Hull::Poly(pts) => {
            let n = pts.len();
            let edges: Vec<Edge> = (0..n)
                .filter_map(|i| line(pts[i], pts[(i + 1) % n]))
                .collect();
            Ok(if edges.len() >= 3 {
                vec![Loop { edges }]
            } else {
                Vec::new()
            })
        }
        Hull::Two { hi, lo, t0, t1 } => {
            let (h0, h1) = param_range(nib, *t0, *t1);
            let (l0, l1) = param_range(nib, *t1, *t0 + TAU);
            arc_edges(nib, *hi, (h0, h1), tol, limits, cubics, &mut edges)?;
            edges.extend(line(at(nib, *hi, h1), at(nib, *lo, l0)));
            arc_edges(nib, *lo, (l0, l1), tol, limits, cubics, &mut edges)?;
            edges.extend(line(at(nib, *lo, l1), at(nib, *hi, h0)));
            Ok(vec![Loop { edges }])
        }
    }
}

/// The nib parameters for normals from `t0` to `t1` (CCW), increasing.
fn param_range(nib: &Nib, t0: f64, t1: f64) -> (f64, f64) {
    let p0 = phi(nib, t0);
    let mut p1 = phi(nib, t1);
    while p1 < p0 {
        p1 += TAU;
    }
    // The same normal can be a whole turn on.
    if t1 - t0 >= TAU - 1e-9 {
        p1 = p0 + TAU;
    }
    (p0, p1)
}

/// The cleaned sweep of `nib` by `scale` along `chain` within `tol`.
pub(crate) fn clean(
    chain: &Chain,
    nib: &Nib,
    scale: &Scale,
    tol: f64,
    limits: &Limits,
) -> Result<Cleaned, StrokeError> {
    let half = tol * 0.5;
    let mut cubics = Vec::new();
    let mut bands: Vec<Area> = Vec::new();
    let mut total = 0usize;
    for stops in chords(chain, scale, tol, limits)? {
        for w in stops.windows(2) {
            let (Some(a), Some(b)) = (w.first(), w.get(1)) else {
                continue;
            };
            for l in loop_of(nib, &hull(nib, *a, *b), half, limits, &mut cubics)? {
                total += l.edges.len();
                if total > limits.pieces {
                    return Err(StrokeError::Limit {
                        what: "outline pieces",
                        count: total,
                    });
                }
                bands.push(Area { loops: vec![l] });
            }
        }
        // A lone point (a segment of no length) still gets its copy.
        if let [only] = stops.as_slice() {
            let h = Hull::One(*only);
            for l in loop_of(nib, &h, half, limits, &mut cubics)? {
                bands.push(Area { loops: vec![l] });
            }
        }
    }
    let mut area = union_all(&bands);
    locus_region::offset::drop_specks(&mut area);
    Ok(Cleaned { area, cubics })
}

/// A hull's boundary as convex CCW polygons within `tol` (for the canvas).
fn polygons(nib: &Nib, h: &Hull, tol: f64) -> Vec<Vec<Vec2>> {
    let r = nib.a.max(1e-9);
    let step = (2.0 * (1.0 - (tol / r).min(1.0)).acos()).max(1e-3);
    let arc = |s: Stop, (p0, p1): (f64, f64), out: &mut Vec<Vec2>| {
        let n = (((p1 - p0) / step).ceil() as usize).clamp(1, 4096);
        out.extend((0..=n).map(|i| at(nib, s, p0 + (p1 - p0) * i as f64 / n as f64)));
    };
    let whole = |s: Stop| {
        let mut out = Vec::new();
        arc(s, (0.0, TAU), &mut out);
        out
    };
    match h {
        Hull::One(s) => vec![whole(*s)],
        Hull::Pair(a, b) => vec![whole(*a), whole(*b)],
        Hull::Poly(p) => vec![p.clone()],
        Hull::Two { hi, lo, t0, t1 } => {
            let mut out = Vec::new();
            arc(*hi, param_range(nib, *t0, *t1), &mut out);
            arc(*lo, param_range(nib, *t1, *t0 + TAU), &mut out);
            vec![out]
        }
    }
}

/// Canvas triangles of the sweep within `tol`, with no boolean.
pub(crate) fn mesh(
    chain: &Chain,
    nib: &Nib,
    scale: &Scale,
    tol: f64,
    limits: &Limits,
    out: &mut Vec<[Vec2; 3]>,
) -> Result<(), StrokeError> {
    let start = out.len();
    for stops in chords(chain, scale, tol, limits)? {
        for w in stops.windows(2) {
            let (Some(a), Some(b)) = (w.first(), w.get(1)) else {
                continue;
            };
            for pts in polygons(nib, &hull(nib, *a, *b), tol) {
                // Convex, so a fan from any one corner covers it.
                if let Some(first) = pts.first() {
                    for q in pts.windows(2).skip(1) {
                        if let [p, r] = q {
                            out.push([*first, *p, *r]);
                        }
                    }
                }
            }
            if out.len() - start > limits.triangles {
                return Err(StrokeError::Limit {
                    what: "canvas triangles",
                    count: out.len() - start,
                });
            }
        }
    }
    Ok(())
}

/// The sweep's bounds: the path's, grown by the largest the nib gets.
pub(crate) fn bounds(chain: &Chain, nib: &Nib, scale: &Scale) -> Option<Aabb> {
    let b = chain.segs.iter().map(Seg::bbox).reduce(Aabb::union)?;
    let k = scale.max_k();
    let big = Nib {
        a: nib.a * k,
        b: nib.b * k,
        ..*nib
    };
    let fit = if big.b <= 1e-7 {
        0.0
    } else {
        locus_geom::EXPORT_TOL
    };
    let r = big.reach() + Vec2::new(fit, fit);
    Some(Aabb::from_points(b.min - r, b.max + r))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // fixtures built in the test
mod tests {
    use super::*;
    use crate::brush::{Brush, BrushKind, BrushUse, Variation};
    use crate::pressure::PressurePoint;
    use crate::{Outline, expand, outline};
    use std::sync::Arc;

    fn v(x: f64, y: f64) -> Vec2 {
        Vec2::new(x, y)
    }

    fn pressure(pts: &[(f64, f64)]) -> Pressure {
        Pressure {
            points: pts.iter().map(|&(t, x)| PressurePoint::new(t, x)).collect(),
        }
    }

    /// A nib of `size` mm that varies by `variation`, with `pressure`.
    fn style(
        size: f64,
        roundness: f64,
        angle: f64,
        variation: Variation,
        pressure: Option<Pressure>,
    ) -> LineStyle {
        let mut u = BrushUse::new(1);
        u.resolved = Some(Arc::new(Brush {
            name: "Nib".to_owned(),
            uid: 0,
            kind: BrushKind::Calligraphic {
                angle,
                roundness,
                size,
                variation,
            },
        }));
        LineStyle {
            brush: Some(u),
            pressure,
            ..LineStyle::default()
        }
    }

    fn poly(pts: &[Vec2], closed: bool) -> Chain {
        let n = pts.len();
        let m = if closed { n } else { n - 1 };
        Chain {
            segs: (0..m)
                .map(|i| Seg::Line {
                    a: pts[i],
                    b: pts[(i + 1) % n],
                })
                .collect(),
            closed,
        }
    }

    fn arc(radius: f64, sweep: f64) -> Chain {
        Chain {
            segs: vec![Seg::Arc {
                center: v(0.0, 0.0),
                radius,
                start: 0.3,
                sweep,
            }],
            closed: false,
        }
    }

    fn chains() -> Vec<(&'static str, Chain)> {
        vec![
            ("line", poly(&[v(0.0, 0.0), v(30.0, 4.0)], false)),
            (
                "zigzag",
                poly(
                    &[v(0.0, 0.0), v(10.0, 8.0), v(14.0, 0.0), v(30.0, 3.0)],
                    false,
                ),
            ),
            (
                "square",
                poly(
                    &[v(0.0, 0.0), v(12.0, 0.0), v(12.0, 12.0), v(0.0, 12.0)],
                    true,
                ),
            ),
            ("arc", arc(8.0, 5.0)),
            ("arc cw", arc(8.0, -5.0)),
            // Tighter than the nib: a hull never folds.
            ("tight", arc(0.8, 4.0)),
        ]
    }

    fn pressures() -> Vec<(&'static str, Pressure)> {
        vec![
            ("ramp", pressure(&[(0.0, 0.0), (1.0, 1.0)])),
            (
                "wave",
                pressure(&[(0.0, 0.5), (0.25, 1.0), (0.5, 0.0), (0.75, 1.0), (1.0, 0.5)]),
            ),
            // Faster than the pen travels.
            (
                "jump",
                pressure(&[(0.0, 0.0), (0.49, 0.0), (0.51, 1.0), (1.0, 1.0)]),
            ),
        ]
    }

    fn polylines(o: &Outline) -> Vec<(Vec2, Vec2)> {
        let mut out = Vec::new();
        for l in &o.loops {
            let mut pts = Vec::new();
            for p in l {
                match p {
                    crate::OutPiece::Seg(s) => {
                        s.flatten_into(0.0005, &mut pts);
                        pts.push(s.end());
                    }
                    crate::OutPiece::Cubic(c) => pts.extend(c.flatten(0.0005)),
                }
            }
            let n = pts.len();
            out.extend((0..n).map(|i| (pts[i], pts[(i + 1) % n])));
        }
        out
    }

    fn inside(edges: &[(Vec2, Vec2)], p: Vec2) -> bool {
        let mut n = 0i32;
        for (a, b) in edges {
            let c = (*b - *a).cross(p - *a);
            if a.y <= p.y && b.y > p.y && c > 0.0 {
                n += 1;
            } else if a.y > p.y && b.y <= p.y && c < 0.0 {
                n -= 1;
            }
        }
        n != 0
    }

    fn in_tri(t: &[Vec2; 3], p: Vec2) -> bool {
        let s = |a: Vec2, b: Vec2| (b - a).cross(p - a);
        let (x, y, z) = (s(t[0], t[1]), s(t[1], t[2]), s(t[2], t[0]));
        (x >= 0.0 && y >= 0.0 && z >= 0.0) || (x <= 0.0 && y <= 0.0 && z <= 0.0)
    }

    /// The outline and the canvas mesh are the true sweep of a nib of
    /// changing size: a grid point some copy of a slightly smaller nib
    /// covers is in both; one no copy of a slightly larger nib covers is in
    /// neither. (The same check as a fixed nib's.)
    #[test]
    fn the_outline_is_the_changing_nibs_sweep() {
        const D: f64 = 0.03;
        let lim = Limits::default();
        for (name, chain) in chains() {
            let total: f64 = chain.segs.iter().map(Seg::length).sum();
            // Dense copies, each with its size factor.
            let mut at = Vec::new();
            let mut s0 = 0.0;
            for seg in &chain.segs {
                let n = (seg.length() / 0.02).ceil().max(2.0) as usize;
                for i in 0..=n {
                    let u = i as f64 / n as f64;
                    at.push((seg.at(u), (s0 + u * seg.length()) / total));
                }
                s0 += seg.length();
            }
            for (pname, pr) in pressures() {
                // Every nib shape for the wave; the others on an oval one.
                let nibs: &[(f64, f64)] = if pname == "wave" {
                    &[(0.3, 0.7), (1.0, 0.4), (0.05, 0.7)]
                } else {
                    &[(0.3, 0.7)]
                };
                for &(roundness, angle) in nibs {
                    let st = style(
                        3.0,
                        roundness,
                        angle,
                        Variation::Pressure { amount: 0.8 },
                        Some(pr.clone()),
                    );
                    let Some(Plan::Varying(nib, scale)) = plan(&st) else {
                        panic!("{pname}: the nib varies");
                    };
                    let o = outline(&chain, 1.0, &st, 0.001, &lim).unwrap();
                    let edges = polylines(&o);
                    let mut tris = Vec::new();
                    crate::mesh(&chain, 1.0, &st, 0.005, &lim, &mut tris).unwrap();
                    let bb = crate::bounds(&chain, 1.0, &st).unwrap();
                    let (u, w) = nib.axes();
                    let covers = |p: Vec2, d: f64| {
                        at.iter().any(|(c, t)| {
                            let k = scale.k(*t);
                            let (a, b) = (nib.a * k + d, nib.b * k + d);
                            let q = p - *c;
                            (q.dot(u) / a).powi(2) + (q.dot(w) / b).powi(2) <= 1.0
                        })
                    };
                    for i in 0..28 {
                        for j in 0..28 {
                            let p = v(
                                bb.min.x + (bb.max.x - bb.min.x) * (f64::from(i) + 0.5) / 28.0,
                                bb.min.y + (bb.max.y - bb.min.y) * (f64::from(j) + 0.5) / 28.0,
                            );
                            let e = inside(&edges, p);
                            let m = tris.iter().any(|t| in_tri(t, p));
                            let ctx = format!("{name} {pname} {roundness} {angle}: {p:?} {e} {m}");
                            if covers(p, -D) {
                                assert!(e && m, "{ctx}");
                            } else if !covers(p, D) {
                                assert!(!e && !m, "{ctx}");
                            }
                        }
                    }
                    // Page bounds never clip the outline (§8, #450).
                    for (a, _) in &edges {
                        assert!(
                            a.x > bb.min.x - 0.002
                                && a.x < bb.max.x + 0.002
                                && a.y > bb.min.y - 0.002
                                && a.y < bb.max.y + 0.002,
                            "{name} {pname}"
                        );
                    }
                }
            }
        }
    }

    /// No pressure on the stroke, or pressure that never moves the size, is
    /// exactly what a Fixed nib draws.
    #[test]
    fn no_pressure_is_the_fixed_result() {
        let lim = Limits::default();
        let by = Variation::Pressure { amount: 0.8 };
        for (name, chain) in chains() {
            let fixed = style(3.0, 0.3, 0.7, Variation::Fixed, None);
            let want = expand(&chain, 1.0, &fixed, &lim).unwrap();
            for (what, st) in [
                ("none", style(3.0, 0.3, 0.7, by, None)),
                (
                    "half",
                    style(3.0, 0.3, 0.7, by, Some(pressure(&[(0.0, 0.5), (1.0, 0.5)]))),
                ),
                (
                    "amount 0",
                    style(
                        3.0,
                        0.3,
                        0.7,
                        Variation::Pressure { amount: 0.0 },
                        Some(pressure(&[(0.0, 0.1), (1.0, 0.9)])),
                    ),
                ),
            ] {
                assert!(matches!(plan(&st), Some(Plan::Fixed(_))), "{name} {what}");
                assert_eq!(
                    expand(&chain, 1.0, &st, &lim).unwrap(),
                    want,
                    "{name} {what}"
                );
            }
        }
        // A Fixed or Random nib ignores stored pressure.
        let ignoring = style(
            3.0,
            0.3,
            0.7,
            Variation::Fixed,
            Some(pressure(&[(0.0, 0.0), (1.0, 1.0)])),
        );
        assert!(matches!(plan(&ignoring), Some(Plan::Fixed(_))));
    }

    /// A round nib on a straight line at known pressures: the width at the
    /// ends is the nib's at that pressure, and the area is the trapezoid
    /// between them and the two end caps.
    #[test]
    fn widths_follow_the_pressure() {
        let lim = Limits::default();
        // Size 2 mm (radius 1), amount 0.5: radius 0.5 at no pressure, 1.5
        // at full.
        let st = style(
            2.0,
            1.0,
            0.0,
            Variation::Pressure { amount: 0.5 },
            Some(pressure(&[(0.0, 0.0), (1.0, 1.0)])),
        );
        let chain = poly(&[v(0.0, 0.0), v(40.0, 0.0)], false);
        let area = expand(&chain, 1.0, &st, &lim).unwrap();
        let pts: Vec<Vec2> = polylines(&crate::outline(&chain, 1.0, &st, 0.001, &lim).unwrap())
            .iter()
            .map(|e| e.0)
            .collect();
        let (lo, hi) = pts
            .iter()
            .fold((v(1e9, 1e9), v(-1e9, -1e9)), |(lo, hi), p| {
                (
                    v(lo.x.min(p.x), lo.y.min(p.y)),
                    v(hi.x.max(p.x), hi.y.max(p.y)),
                )
            });
        assert!(
            (lo.x + 0.5).abs() < 2e-3 && (hi.x - 41.5).abs() < 2e-3,
            "{lo:?} {hi:?}"
        );
        assert!(
            (hi.y - 1.5).abs() < 2e-3 && (lo.y + 1.5).abs() < 2e-3,
            "{lo:?} {hi:?}"
        );
        // The hull of the two end circles: a trapezoid either side of the
        // path between the tangent points, and a cap sector at each end.
        let (r0, r1, l) = (0.5_f64, 1.5_f64, 40.0_f64);
        let a = ((r1 - r0) / l).asin();
        let pi = core::f64::consts::PI;
        let want = (r0 + r1) * l * a.cos()
            + 0.5 * r0 * r0 * (pi - 2.0 * a)
            + 0.5 * r1 * r1 * (pi + 2.0 * a);
        assert!(
            (area.area() - want).abs() < 0.02,
            "{} {}",
            area.area(),
            want
        );
        // No narrower than the nib at full pressure anywhere.
        let thin_end = |x: f64| {
            let edges = polylines(&crate::outline(&chain, 1.0, &st, 0.001, &lim).unwrap());
            inside(&edges, v(x, 0.0))
        };
        assert!(thin_end(-0.4) && !thin_end(-0.6));
        assert!(thin_end(41.4) && !thin_end(41.6));
    }
    /// Timing, not a check (#688, owner b11 "laggy"): the canvas mesh of a long
    /// wavy stroke, plain nib against a pressure nib. Run with
    /// `cargo test --release -p locus-stroke -- --ignored nib_mesh_timing --nocapture`.
    #[test]
    #[ignore = "timing log"]
    fn nib_mesh_timing() {
        use std::time::Instant;
        let lim = crate::Limits::default();
        for n in [250_usize, 1000, 4000] {
            let pts: Vec<Vec2> = (0..n)
                .map(|i| {
                    let t = i as f64 * 0.25;
                    v(t, 12.0 * (t * 0.05).sin())
                })
                .collect();
            let chain = poly(&pts, false);
            let press = pressure(
                &(0..=60)
                    .map(|i| {
                        let t = f64::from(i) / 60.0;
                        (t, 0.5 + 0.45 * (t * 25.0).sin())
                    })
                    .collect::<Vec<_>>(),
            );
            for (label, st) in [
                ("fixed", style(1.0, 0.3, 0.7, Variation::Fixed, None)),
                (
                    "pressure",
                    style(
                        1.0,
                        0.3,
                        0.7,
                        Variation::Pressure { amount: 0.8 },
                        Some(press),
                    ),
                ),
            ] {
                let t0 = Instant::now();
                let mut out = Vec::new();
                let r = crate::mesh(&chain, 1.0, &st, 0.001, &lim, &mut out);
                std::println!(
                    "segs {n} {label}: {:?} ms, {} tris, {:?}",
                    t0.elapsed().as_secs_f64() * 1000.0,
                    out.len(),
                    r.err()
                );
            }
        }
    }
}

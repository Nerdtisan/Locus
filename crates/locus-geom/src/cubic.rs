// SPDX-License-Identifier: AGPL-3.0-or-later

//! Cubic Bézier curves (SPEC §4 Entities, cubic Bézier) and their conversion
//! to polylines and to arcs.
//!
//! Formats with true curves (SVG `C`, PDF `c`) take the control points as they
//! are. Everything else — DXF R12, region detection, overlap/intersection
//! checks — works on lines and arcs, so [`Cubic::to_pieces`] approximates the
//! curve by a chain of G1 *biarcs* within a caller-given tolerance (the export
//! tolerance, [`crate::EXPORT_TOL`], for DXF).

use crate::bbox::Aabb;
use crate::primitives::{Arc, ArcProbe, Line};
use crate::vec2::Vec2;

/// Recursion limit for adaptive subdivision (2^16 pieces at most).
const MAX_DEPTH: u32 = 16;
/// Samples per candidate piece when measuring the approximation error.
const SAMPLES: usize = 24;

/// A cubic Bézier: end points `p0`, `p1` and control points `c0` (next to
/// `p0`) and `c1` (next to `p1`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cubic {
    pub p0: Vec2,
    pub c0: Vec2,
    pub c1: Vec2,
    pub p1: Vec2,
}

/// One piece of an arc approximation. Arcs are counter-clockwise, as
/// everywhere (SPEC §4); a clockwise piece is stored with start and end
/// swapped, so the pieces are *not* oriented along the curve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Piece {
    Line(Line),
    Arc(Arc),
}

impl Cubic {
    #[must_use]
    pub const fn new(p0: Vec2, c0: Vec2, c1: Vec2, p1: Vec2) -> Self {
        Self { p0, c0, c1, p1 }
    }

    /// Point at parameter `t` ∈ [0, 1].
    #[must_use]
    pub fn eval(&self, t: f64) -> Vec2 {
        let u = 1.0 - t;
        self.p0 * (u * u * u)
            + self.c0 * (3.0 * u * u * t)
            + self.c1 * (3.0 * u * t * t)
            + self.p1 * (t * t * t)
    }

    /// First derivative at `t`.
    #[must_use]
    pub fn derivative(&self, t: f64) -> Vec2 {
        let u = 1.0 - t;
        (self.c0 - self.p0) * (3.0 * u * u)
            + (self.c1 - self.c0) * (6.0 * u * t)
            + (self.p1 - self.c1) * (3.0 * t * t)
    }

    /// De Casteljau split at `t`.
    #[must_use]
    pub fn split(&self, t: f64) -> (Cubic, Cubic) {
        let a = self.p0.lerp(self.c0, t);
        let b = self.c0.lerp(self.c1, t);
        let c = self.c1.lerp(self.p1, t);
        let d = a.lerp(b, t);
        let e = b.lerp(c, t);
        let m = d.lerp(e, t);
        (Cubic::new(self.p0, a, d, m), Cubic::new(m, e, c, self.p1))
    }

    /// Unit tangent in the direction of travel at the start, falling back to
    /// the next distinct control point when `c0` sits on `p0`.
    #[must_use]
    pub fn start_tangent(&self) -> Option<Vec2> {
        [self.c0, self.c1, self.p1]
            .into_iter()
            .find_map(|q| (q - self.p0).normalized(1e-12))
    }

    /// Unit tangent in the direction of travel at the end.
    #[must_use]
    pub fn end_tangent(&self) -> Option<Vec2> {
        [self.c1, self.c0, self.p0]
            .into_iter()
            .find_map(|q| (self.p1 - q).normalized(1e-12))
    }

    /// Tight bounding box (curve extrema, not the control polygon).
    #[must_use]
    pub fn bbox(&self) -> Aabb {
        let mut b = Aabb::from_points(self.p0, self.p1);
        for t in self.extrema() {
            b = b.include(self.eval(t));
        }
        b
    }

    /// Parameters in (0, 1) where x' or y' vanishes.
    fn extrema(&self) -> Vec<f64> {
        let mut out = Vec::new();
        for axis in 0..2 {
            let g = |p: Vec2| if axis == 0 { p.x } else { p.y };
            let (a, b, c, d) = (g(self.p0), g(self.c0), g(self.c1), g(self.p1));
            // B'(t)/3 = at² + bt + c with:
            let qa = -a + 3.0 * b - 3.0 * c + d;
            let qb = 2.0 * (a - 2.0 * b + c);
            let qc = b - a;
            if qa.abs() < 1e-14 {
                if qb.abs() > 1e-14 {
                    out.push(-qc / qb);
                }
            } else {
                let disc = qb * qb - 4.0 * qa * qc;
                if disc >= 0.0 {
                    let s = disc.sqrt();
                    out.push((-qb + s) / (2.0 * qa));
                    out.push((-qb - s) / (2.0 * qa));
                }
            }
        }
        out.retain(|t| *t > 0.0 && *t < 1.0);
        out
    }

    /// Arc length, from a fine flattening (error far below the export
    /// tolerance).
    #[must_use]
    pub fn length(&self) -> f64 {
        self.flatten(1e-4)
            .windows(2)
            .map(|w| w[0].distance(w[1]))
            .sum()
    }

    /// Polyline within `tol` (mm) of the curve, including both end points.
    #[must_use]
    pub fn flatten(&self, tol: f64) -> Vec<Vec2> {
        let mut out = vec![self.p0];
        self.flatten_into(tol.max(1e-9), 0, &mut out);
        out
    }

    fn flatten_into(&self, tol: f64, depth: u32, out: &mut Vec<Vec2>) {
        // The curve lies within 3/4 of the control points' distance from the
        // chord, so this bound is safe.
        let chord = Line::new(self.p0, self.p1);
        let dev = chord.distance_to(self.c0).max(chord.distance_to(self.c1));
        if depth >= MAX_DEPTH || 0.75 * dev <= tol {
            out.push(self.p1);
            return;
        }
        let (a, b) = self.split(0.5);
        a.flatten_into(tol, depth + 1, out);
        b.flatten_into(tol, depth + 1, out);
    }

    /// The point on the curve closest to `p` (snapping, #1010): sampled, then
    /// narrowed to the curve itself, so that a snapped end lies on it.
    #[must_use]
    pub fn closest_point(&self, p: Vec2) -> Vec2 {
        const SAMPLES: u32 = 128;
        let off = |t: f64| (self.eval(t) - p).length();
        let at = |i: u32| f64::from(i) / f64::from(SAMPLES);
        let d: Vec<f64> = (0..=SAMPLES).map(|i| off(at(i))).collect();
        let mut best = (f64::INFINITY, 0.0);
        for (i, &here) in (0..=SAMPLES).zip(&d) {
            let k = i as usize;
            // Each dip of the samples holds a nearest point of its own.
            if (k > 0 && d[k - 1] < here) || d.get(k + 1).is_some_and(|&n| n < here) {
                continue;
            }
            let (mut lo, mut hi) = (at(i.saturating_sub(1)), at((i + 1).min(SAMPLES)));
            // The distance falls then rises across the dip: halve on the
            // sign of its slope.
            for _ in 0..50 {
                let t = f64::midpoint(lo, hi);
                if (self.eval(t) - p).dot(self.derivative(t)) > 0.0 {
                    hi = t;
                } else {
                    lo = t;
                }
            }
            for t in [f64::midpoint(lo, hi), at(i)] {
                let dist = off(t);
                if dist < best.0 {
                    best = (dist, t);
                }
            }
        }
        self.eval(best.1)
    }

    /// Distance from `p` to the curve, to within the flattening tolerance
    /// (hit-testing).
    #[must_use]
    pub fn distance_to(&self, p: Vec2) -> f64 {
        polyline_distance(&self.flatten(1e-3), p)
    }

    /// The curve as lines and arcs, every point of the curve within `tol` of
    /// the chain, consecutive pieces sharing their end points exactly (the
    /// first piece starts at `p0`, the last ends at `p1`). Degenerate
    /// (zero-length) curves give no pieces.
    #[must_use]
    pub fn to_pieces(&self, tol: f64) -> Vec<Piece> {
        let mut out = Vec::new();
        // Half the budget: the error is measured at samples, not everywhere.
        self.pieces_into(tol.max(1e-9) * 0.5, 0, &mut out);
        out
    }

    /// [`Cubic::to_pieces`] in travel order with each piece's direction:
    /// `true` marks an arc that runs clockwise along the curve (stored with
    /// its ends swapped, as every arc is CCW). Callers that need the pieces
    /// to join end to end (loops, offsets, plotting order) use this.
    #[must_use]
    pub fn to_pieces_oriented(&self, tol: f64) -> Vec<(Piece, bool)> {
        let mut at = self.p0;
        self.to_pieces(tol)
            .into_iter()
            .map(|p| match p {
                Piece::Line(l) => {
                    at = l.b;
                    (p, false)
                }
                Piece::Arc(a) => {
                    let backwards = a.end.distance(at) < a.start.distance(at);
                    at = if backwards { a.start } else { a.end };
                    (p, backwards)
                }
            })
            .collect()
    }

    fn pieces_into(&self, tol: f64, depth: u32, out: &mut Vec<Piece>) {
        let straight = self.is_straight(tol);
        if straight {
            if self.p0 != self.p1 {
                out.push(Piece::Line(Line::new(self.p0, self.p1)));
            }
            return;
        }
        if let Some(pieces) = self.biarc()
            && self.fits(&pieces, tol)
        {
            out.extend(pieces);
            return;
        }
        if depth >= MAX_DEPTH {
            // Give up on arcs: a chord is the best remaining piece.
            out.push(Piece::Line(Line::new(self.p0, self.p1)));
            return;
        }
        let (a, b) = self.split(0.5);
        a.pieces_into(tol, depth + 1, out);
        b.pieces_into(tol, depth + 1, out);
    }

    /// All control points within `tol` of the chord (so the curve is, too).
    fn is_straight(&self, tol: f64) -> bool {
        if self.p0 == self.p1 {
            return self.c0 == self.p0 && self.c1 == self.p0;
        }
        let chord = Line::new(self.p0, self.p1);
        0.75 * chord.distance_to(self.c0).max(chord.distance_to(self.c1)) <= tol
            && (self.c0 - self.p0).dot(self.p1 - self.p0) >= 0.0
            && (self.p1 - self.c1).dot(self.p1 - self.p0) >= 0.0
    }

    /// The G1 biarc through `p0`/`p1` with the curve's end tangents, joined
    /// where the two arcs' tangent-length parameters are equal (Bolton's
    /// construction). `None` when it degenerates.
    fn biarc(&self) -> Option<[Piece; 2]> {
        let (t0, t1) = (self.start_tangent()?, self.end_tangent()?);
        let v = self.p1 - self.p0;
        let t = t0 + t1;
        let (vt, vv, tt) = (v.dot(t), v.dot(v), t.dot(t));
        let k = 4.0 - tt;
        let d = if k.abs() < 1e-9 {
            // Equal tangents: linear in d.
            if vt.abs() < 1e-12 {
                return None;
            }
            vv / (2.0 * vt)
        } else {
            let disc = vt * vt + k * vv;
            if disc < 0.0 {
                return None;
            }
            (-vt + disc.sqrt()) / k
        };
        if !d.is_finite() || d <= 0.0 {
            return None;
        }
        let a = self.p0 + t0 * d;
        let b = self.p1 - t1 * d;
        let j = a.lerp(b, 0.5);
        let first = arc_with_tangent(self.p0, t0, j)?;
        // Run the second arc backwards from p1 so its tangent is the known one.
        let second = arc_with_tangent(self.p1, -t1, j)?;
        let second = match second {
            Piece::Line(l) => Piece::Line(Line::new(l.b, l.a)),
            arc => arc,
        };
        Some([first, second])
    }

    /// Whether the largest distance from sampled curve points to the
    /// nearest piece, and from the pieces' own points to the curve, is within
    /// `tol`. It stops at the first point that is not, since the answer
    /// cannot change (#818), and each point stops at the first piece or
    /// segment near enough (#991).
    fn fits(&self, pieces: &[Piece], tol: f64) -> bool {
        // Each arc's angles and radius are worked out once, not per sample.
        let probes: Vec<Option<ArcProbe>> = pieces
            .iter()
            .map(|p| match p {
                Piece::Arc(a) => Some(ArcProbe::new(a)),
                Piece::Line(_) => None,
            })
            .collect();
        for i in 0..=SAMPLES {
            let q = self.eval(i as f64 / SAMPLES as f64);
            let near = pieces.iter().zip(&probes).any(|(p, probe)| match probe {
                Some(a) => q.distance(a.closest_point(q)) <= tol,
                None => p.distance_to(q) <= tol,
            });
            if !near {
                return false;
            }
        }
        // The biarc must also not stray: its own ends are checked via the
        // reverse measure on its midpoints.
        let fine = Polyline::new(self.flatten(5e-5));
        let mut hint = 0;
        for p in pieces {
            // An arc's angles are worked out once, not for every sample (the
            // same sums as [`Piece::eval`], so the same points).
            let arc = match p {
                Piece::Arc(a) => Some((a.center, a.start_angle(), a.sweep(), a.radius())),
                Piece::Line(_) => None,
            };
            for k in 1..SAMPLES {
                let t = k as f64 / SAMPLES as f64;
                let s = match (arc, p) {
                    (Some((c, a0, sweep, r)), _) => c + Vec2::from_angle(a0 + sweep * t) * r,
                    (None, p) => p.eval(t),
                };
                if !fine.within(s, tol, &mut hint) {
                    return false;
                }
            }
        }
        true
    }
}

impl Piece {
    fn distance_to(&self, p: Vec2) -> f64 {
        match self {
            Piece::Line(l) => l.distance_to(p),
            Piece::Arc(a) => p.distance(a.closest_point(p)),
        }
    }

    fn eval(&self, t: f64) -> Vec2 {
        match self {
            Piece::Line(l) => l.eval(t),
            Piece::Arc(a) => a.eval(t),
        }
    }

    /// Start and end as stored (CCW for arcs).
    #[must_use]
    pub fn ends(&self) -> (Vec2, Vec2) {
        match self {
            Piece::Line(l) => (l.a, l.b),
            Piece::Arc(a) => (a.start, a.end),
        }
    }
}

/// A polyline with each segment's box kept, so the nearest segment to many
/// points is found without measuring every segment each time (#818). The
/// answer is the one comparing [`polyline_distance`] with the tolerance
/// gives: a segment is passed over only when its box is farther than the
/// tolerance by more than any rounding.
struct Polyline {
    points: Vec<Vec2>,
    /// `(min x, min y, max x, max y)` of segment `i`, from `points[i]` to
    /// `points[i + 1]`.
    boxes: Vec<[f64; 4]>,
    /// The box of each run of [`BLOCK`] segments.
    blocks: Vec<[f64; 4]>,
}

/// Segments to a block in [`Polyline`].
const BLOCK: usize = 8;

/// The box that holds both `a` and `b`.
fn join(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

/// How far `p` is from the box `b` (squared; 0 inside).
fn box_gap_sq(b: &[f64; 4], p: Vec2) -> f64 {
    let dx = (b[0] - p.x).max(p.x - b[2]).max(0.0);
    let dy = (b[1] - p.y).max(p.y - b[3]).max(0.0);
    dx * dx + dy * dy
}

impl Polyline {
    fn new(points: Vec<Vec2>) -> Self {
        let boxes = points
            .windows(2)
            .map(|w| {
                [
                    w[0].x.min(w[1].x),
                    w[0].y.min(w[1].y),
                    w[0].x.max(w[1].x),
                    w[0].y.max(w[1].y),
                ]
            })
            .collect::<Vec<[f64; 4]>>();
        let blocks = boxes
            .chunks(BLOCK)
            .filter_map(|c| c.iter().copied().reduce(join))
            .collect();
        Self {
            points,
            boxes,
            blocks,
        }
    }

    /// Whether some segment is within `tol` of `p`. `hint` is where the
    /// last point's segment was (the next point is usually close by), so it
    /// is tried first. A distance that is not a number counts as near, as it
    /// never exceeded the tolerance.
    fn within(&self, p: Vec2, tol: f64, hint: &mut usize) -> bool {
        let n = self.boxes.len();
        if n == 0 {
            return false;
        }
        let near = |i: usize| {
            let d = Line::new(self.points[i], self.points[i + 1]).distance_to(p);
            d.partial_cmp(&tol) != Some(core::cmp::Ordering::Greater)
        };
        let start = (*hint).min(n - 1);
        if near(start) {
            return true;
        }
        let reach = tol + 1e-9;
        for (k, block) in self.blocks.iter().enumerate() {
            if box_gap_sq(block, p) > reach * reach {
                continue;
            }
            for i in k * BLOCK..((k + 1) * BLOCK).min(n) {
                if i == start || box_gap_sq(&self.boxes[i], p) > reach * reach {
                    continue;
                }
                if near(i) {
                    *hint = i;
                    return true;
                }
            }
        }
        false
    }
}

fn polyline_distance(pl: &[Vec2], p: Vec2) -> f64 {
    pl.windows(2)
        .map(|w| Line::new(w[0], w[1]).distance_to(p))
        .fold(f64::INFINITY, f64::min)
}

/// The circular arc from `p` leaving along unit tangent `t` and ending at `q`,
/// as a CCW [`Arc`] (start/end swapped when the sense is clockwise). A line
/// when `q` is (nearly) straight ahead.
fn arc_with_tangent(p: Vec2, t: Vec2, q: Vec2) -> Option<Piece> {
    let w = q - p;
    let n = t.perp();
    let denom = 2.0 * w.dot(n);
    if denom.abs() < 1e-12 * w.length_sq().max(1e-300) {
        return Some(Piece::Line(Line::new(p, q)));
    }
    let r = w.dot(w) / denom;
    if !r.is_finite() {
        return None;
    }
    let centre = p + n * r;
    // r > 0: centre on the left, the sense is CCW.
    Some(Piece::Arc(if r > 0.0 {
        Arc::new(centre, p, q)
    } else {
        Arc::new(centre, q, p)
    }))
}

/// Cubic Béziers along a circular arc, within `tol` of the true circle
/// (#463: a free X/Y scale turns circles and arcs into curves, and an
/// affine map keeps Béziers exact). The arc runs CCW from `start_angle` by
/// `sweep` radians about `center`. Each piece is the standard
/// tangent-length approximation, whose largest radial error is
/// `r·(4/27)·sin⁶(θ/4)/cos²(θ/4)` for a piece of angle θ; pieces are at
/// most a quarter turn and at most 256 of them.
#[must_use]
pub fn arc_cubics(center: Vec2, radius: f64, start_angle: f64, sweep: f64, tol: f64) -> Vec<Cubic> {
    if !(radius.is_finite() && radius > 0.0 && sweep.is_finite() && sweep > 0.0) {
        return Vec::new();
    }
    let err = |theta: f64| {
        let q = theta / 4.0;
        radius * (4.0 / 27.0) * q.sin().powi(6) / q.cos().powi(2)
    };
    let mut n = (sweep / core::f64::consts::FRAC_PI_2).ceil().max(1.0) as usize;
    while n < 256 && err(sweep / n as f64) > tol {
        n += 1;
    }
    let step = sweep / n as f64;
    let k = 4.0 / 3.0 * (step / 4.0).tan() * radius;
    (0..n)
        .map(|i| {
            let (a0, a1) = (
                start_angle + step * i as f64,
                start_angle + step * (i + 1) as f64,
            );
            let (u0, u1) = (Vec2::from_angle(a0), Vec2::from_angle(a1));
            let (p0, p1) = (center + u0 * radius, center + u1 * radius);
            // Tangents: CCW perpendiculars.
            Cubic::new(p0, p0 + u0.perp() * k, p1 - u1.perp() * k, p1)
        })
        .collect()
}

impl Arc {
    /// [`arc_cubics`] for this arc.
    #[must_use]
    pub fn to_cubics(&self, tol: f64) -> Vec<Cubic> {
        arc_cubics(
            self.center,
            self.radius(),
            self.start_angle(),
            self.sweep(),
            tol,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(x: f64, y: f64) -> Vec2 {
        Vec2::new(x, y)
    }

    /// Curves of the kind a trace makes: short, with ends and handles
    /// scattered over a few millimetres, from a fixed sequence.
    fn trace_like(n: usize) -> Vec<Cubic> {
        let mut x = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as f64 / (1u64 << 53) as f64
        };
        (0..n)
            .map(|_| {
                let (ox, oy) = (next() * 500.0, next() * 500.0);
                let mut q = || v(ox + next() * 14.0 - 7.0, oy + next() * 14.0 - 7.0);
                Cubic::new(q(), q(), q(), q())
            })
            .collect()
    }

    /// The segment search with boxes (#818) accepts what the plain search
    /// accepts, so the arcs a curve is fitted with are unchanged.
    /// A snapped end lies on the curve itself (#1010), not on chords of it.
    #[test]
    fn closest_point_lies_on_the_curve() {
        let v = Vec2::new;
        let c = Cubic::new(v(-50.0, 0.0), v(-20.0, 30.0), v(20.0, -30.0), v(50.0, 0.0));
        for k in 0..50 {
            let on = c.eval(f64::from(k) / 49.0);
            assert!(c.closest_point(on).distance(on) < 1e-9, "{k}");
            let off = on + v(0.3, 0.2);
            let near = c.closest_point(off);
            assert!(near.distance(off) <= on.distance(off) + 1e-9, "{k}");
        }
    }

    #[test]
    fn the_box_search_gives_the_distance_the_plain_one_does() {
        let curves = trace_like(300);
        let mut points = 0;
        for c in &curves {
            let fine = c.flatten(5e-5);
            let poly = Polyline::new(fine.clone());
            let mut hint = 0;
            for k in 0..=60 {
                let t = f64::from(k) / 60.0;
                // On the curve, near it and far from it.
                for off in [0.0, 0.003, 0.4, 25.0] {
                    let q = c.eval(t) + v(off, -off * 0.5);
                    let want = polyline_distance(&fine, q);
                    for tol in [want * 0.999_999, want, want * 1.000_001, 1e-3] {
                        assert_eq!(poly.within(q, tol, &mut hint), want <= tol);
                        points += 1;
                    }
                }
            }
        }
        assert!(points > 10_000);
    }

    /// The whole fit as it was before #991, on the plain measure.
    fn pieces_old(c: &Cubic, tol: f64, depth: u32, out: &mut Vec<Piece>) {
        if c.is_straight(tol) {
            if c.p0 != c.p1 {
                out.push(Piece::Line(Line::new(c.p0, c.p1)));
            }
            return;
        }
        if let Some(pieces) = c.biarc()
            && max_error_old(c, &pieces) <= tol
        {
            out.extend(pieces);
            return;
        }
        if depth >= MAX_DEPTH {
            out.push(Piece::Line(Line::new(c.p0, c.p1)));
            return;
        }
        let (a, b) = c.split(0.5);
        pieces_old(&a, tol, depth + 1, out);
        pieces_old(&b, tol, depth + 1, out);
    }

    /// Ordinary curves and awkward ones: nearly straight, cusps, loops,
    /// very small, very large and with points on top of each other.
    fn awkward() -> Vec<Cubic> {
        let mut out = trace_like(150);
        for (i, c) in trace_like(40).into_iter().enumerate() {
            let o = c.p0;
            let along = c.p1 - c.p0;
            let off = along.perp() * [1e-2, 1e-4, 1e-6, 0.0][i % 4];
            // Nearly straight, and with handles past the ends.
            out.push(Cubic::new(
                o,
                o + along * 0.3 + off,
                o + along * 0.7 - off,
                c.p1,
            ));
            out.push(Cubic::new(
                o,
                o - along * 0.4 + off,
                o + along * 1.4 + off,
                c.p1,
            ));
            // A cusp, and a loop.
            out.push(Cubic::new(o, c.p1 + along.perp(), o + along.perp(), c.p1));
            out.push(Cubic::new(o, c.p1 + along, o - along + off * 50.0, c.p1));
            // Points on top of each other.
            out.push(Cubic::new(o, o, c.c1, c.p1));
            out.push(Cubic::new(o, c.c0, c.p1, c.p1));
            out.push(Cubic::new(o, c.c0, c.c1, o));
            for scale in [1e-4, 1e-2, 40.0] {
                let at = |p: Vec2| o + (p - o) * scale;
                out.push(Cubic::new(o, at(c.c0), at(c.c1), at(c.p1)));
            }
        }
        out
    }

    /// The fit gives the very lines and arcs it gave before it was made
    /// faster (#991), not only the same verdict on each candidate.
    #[test]
    fn whole_fits_are_what_they_were() {
        let mut pieces = 0;
        for c in awkward() {
            for tol in [1e-3, 0.05] {
                let got = c.to_pieces(tol);
                let mut want = Vec::new();
                pieces_old(&c, tol * 0.5, 0, &mut want);
                assert_eq!(format!("{got:?}"), format!("{want:?}"), "{c:?} at {tol}");
                pieces += got.len();
            }
        }
        assert!(pieces > 5_000, "{pieces}");
    }

    /// The arc's angles worked out once (#991) give the point they gave
    /// when worked out for every sample.
    #[test]
    fn a_probed_arc_answers_as_the_arc_does() {
        let mut arcs = 0;
        for c in trace_like(600) {
            for p in c.biarc().into_iter().flatten() {
                let Piece::Arc(a) = p else { continue };
                let probe = ArcProbe::new(&a);
                for k in 0..=12 {
                    let q = c.eval(f64::from(k) / 12.0);
                    for q in [q, a.center, a.start, q * 3.0 - a.center * 2.0] {
                        let (got, want) = (probe.closest_point(q), a.closest_point(q));
                        assert_eq!(got.x.to_bits(), want.x.to_bits());
                        assert_eq!(got.y.to_bits(), want.y.to_bits());
                    }
                }
                arcs += 1;
            }
        }
        assert!(arcs > 500);
    }

    /// The old whole-error measure, kept as the oracle for [`Cubic::fits`].
    fn max_error_old(c: &Cubic, pieces: &[Piece]) -> f64 {
        let mut worst = 0.0f64;
        for i in 0..=SAMPLES {
            let q = c.eval(i as f64 / SAMPLES as f64);
            let d = pieces
                .iter()
                .map(|p| p.distance_to(q))
                .fold(f64::INFINITY, f64::min);
            worst = worst.max(d);
        }
        let fine = c.flatten(5e-5);
        for p in pieces {
            for k in 1..SAMPLES {
                let s = p.eval(k as f64 / SAMPLES as f64);
                worst = worst.max(polyline_distance(&fine, s));
            }
        }
        worst
    }

    /// Stopping at the first point that is off, and the box search, give the
    /// answer the plain measure does, for fits that pass and fits that fail,
    /// and the fitted arcs are what they were.
    #[test]
    fn fits_is_the_old_error_within_the_tolerance() {
        let (mut yes, mut no) = (0, 0);
        for c in trace_like(400)
            .into_iter()
            .chain([s_curve(), loop_free_arch()])
        {
            let Some(pieces) = c.biarc() else { continue };
            let err = max_error_old(&c, &pieces);
            for tol in [
                err * 0.5,
                err * 0.999_999,
                err,
                err * 1.000_001,
                err * 2.0,
                1e-3,
            ] {
                let want = err <= tol;
                assert_eq!(c.fits(&pieces, tol), want, "tol {tol} err {err}");
                if want {
                    yes += 1;
                } else {
                    no += 1;
                }
            }
        }
        assert!(yes > 200 && no > 200, "{yes} fits, {no} misfits");
    }

    /// Times the fit of many trace-like curves.
    #[test]
    #[ignore = "profiling"]
    fn fit_speed() {
        let curves = trace_like(3000);
        let t = std::time::Instant::now();
        let n: usize = curves.iter().map(|c| c.to_pieces(1e-3).len()).sum();
        println!(
            "to_pieces: {:.3} ms each, {:.1} pieces each",
            t.elapsed().as_secs_f64() * 1e3 / curves.len() as f64,
            n as f64 / curves.len() as f64
        );
    }

    fn s_curve() -> Cubic {
        Cubic::new(v(0.0, 0.0), v(30.0, 40.0), v(70.0, -40.0), v(100.0, 0.0))
    }

    fn loop_free_arch() -> Cubic {
        Cubic::new(v(0.0, 0.0), v(0.0, 55.0), v(100.0, 55.0), v(100.0, 0.0))
    }

    #[test]
    fn eval_and_split_agree() {
        let c = s_curve();
        assert_eq!(c.eval(0.0), c.p0);
        assert_eq!(c.eval(1.0), c.p1);
        let (a, b) = c.split(0.3);
        assert!(a.eval(1.0).approx_eq(c.eval(0.3), 1e-12));
        assert!(b.eval(0.0).approx_eq(c.eval(0.3), 1e-12));
        assert!(a.eval(0.5).approx_eq(c.eval(0.15), 1e-12));
        assert!(b.eval(0.5).approx_eq(c.eval(0.65), 1e-12));
    }

    #[test]
    fn bbox_is_tight() {
        let c = loop_free_arch();
        let b = c.bbox();
        // Peak of the arch is 0.75 * 55 = 41.25.
        assert!((b.max.y - 41.25).abs() < 1e-9, "{b:?}");
        assert!((b.min.y - 0.0).abs() < 1e-9);
        assert!((b.max.x - 100.0).abs() < 1e-9);
    }

    #[test]
    fn flatten_stays_within_tolerance() {
        let c = s_curve();
        let pl = c.flatten(0.01);
        assert!(pl.len() > 4);
        for i in 0..=200 {
            let q = c.eval(f64::from(i) / 200.0);
            let d = pl
                .windows(2)
                .map(|w| Line::new(w[0], w[1]).distance_to(q))
                .fold(f64::INFINITY, f64::min);
            assert!(d <= 0.01 + 1e-9, "t={i}: {d}");
        }
    }

    /// Export tolerance (SPEC §8): the arc chain follows the curve to 0.001 mm
    /// both ways, ends match exactly, and the chain is connected.
    fn check_pieces(c: &Cubic, tol: f64) -> usize {
        let pieces = c.to_pieces(tol);
        assert!(!pieces.is_empty());
        for i in 0..=2000 {
            let q = c.eval(f64::from(i) / 2000.0);
            let d = pieces
                .iter()
                .map(|p| p.distance_to(q))
                .fold(f64::INFINITY, f64::min);
            assert!(d <= tol, "curve point t={i}/2000 is {d} from the arcs");
        }
        let fine = c.flatten(1e-5);
        for p in &pieces {
            for k in 0..=50 {
                let s = p.eval(f64::from(k) / 50.0);
                assert!(
                    polyline_distance(&fine, s) <= tol + 1e-5,
                    "arc strays from the curve"
                );
            }
        }
        // Connectivity: every piece end meets another piece end (or p0/p1).
        let mut ends: Vec<Vec2> = vec![c.p0, c.p1];
        for p in &pieces {
            let (a, b) = p.ends();
            ends.extend([a, b]);
        }
        for e in &ends {
            let n = ends.iter().filter(|o| o.distance(*e) < 1e-9).count();
            assert!(n >= 2, "dangling piece end at {e:?}");
        }
        pieces.len()
    }

    #[test]
    fn arcs_follow_curves_within_the_export_tolerance() {
        let tol = crate::EXPORT_TOL;
        for c in [
            s_curve(),
            loop_free_arch(),
            // A tight corner-ish curve with short handles.
            Cubic::new(v(0.0, 0.0), v(5.0, 0.0), v(10.0, 5.0), v(10.0, 10.0)),
            // Handles on the endpoints: a straight line in disguise.
            Cubic::new(v(0.0, 0.0), v(0.0, 0.0), v(10.0, 0.0), v(10.0, 0.0)),
            // Near-circular quarter (the standard 0.5523 handle).
            Cubic::new(v(10.0, 0.0), v(10.0, 5.523), v(5.523, 10.0), v(0.0, 10.0)),
        ] {
            check_pieces(&c, tol);
        }
    }

    #[test]
    fn a_quarter_circle_stays_compact() {
        let k = 0.552_284_749_830_793_4;
        let c = Cubic::new(
            v(10.0, 0.0),
            v(10.0, 10.0 * k),
            v(10.0 * k, 10.0),
            v(0.0, 10.0),
        );
        let n = check_pieces(&c, crate::EXPORT_TOL);
        assert!(n <= 16, "{n} pieces for a quarter circle");
    }

    #[test]
    fn straight_cubic_is_one_line() {
        let c = Cubic::new(v(0.0, 0.0), v(3.0, 0.0), v(7.0, 0.0), v(10.0, 0.0));
        let p = c.to_pieces(1e-3);
        assert_eq!(p.len(), 1);
        assert!(matches!(p[0], Piece::Line(_)));
    }

    #[test]
    fn degenerate_curves_do_not_panic() {
        let z = v(1.0, 1.0);
        assert!(Cubic::new(z, z, z, z).to_pieces(1e-3).is_empty());
        // Cusp / loop: anything finite is fine, but it must terminate.
        let loopy = Cubic::new(v(0.0, 0.0), v(100.0, 100.0), v(-100.0, 100.0), v(0.0, 0.0));
        assert!(!loopy.to_pieces(1e-3).is_empty());
        let nan = Cubic::new(v(f64::NAN, 0.0), z, z, z);
        let _ = nan.to_pieces(1e-3);
    }

    #[test]
    fn tangents_fall_back_past_coincident_handles() {
        let c = Cubic::new(v(0.0, 0.0), v(0.0, 0.0), v(10.0, 10.0), v(20.0, 0.0));
        let t = c.start_tangent().unwrap();
        assert!(t.approx_eq(v(1.0, 1.0).normalized(0.0).unwrap(), 1e-12));
        assert!(c.end_tangent().unwrap().x > 0.0);
    }

    #[test]
    fn oriented_pieces_join_end_to_end() {
        // An S has a clockwise and a counter-clockwise bend.
        let c = Cubic::new(
            Vec2::new(0.0, 0.0),
            Vec2::new(10.0, 10.0),
            Vec2::new(10.0, -10.0),
            Vec2::new(20.0, 0.0),
        );
        let pieces = c.to_pieces_oriented(1e-3);
        assert!(
            pieces.iter().any(|(_, back)| *back),
            "has a clockwise piece"
        );
        let ends = |(p, back): &(Piece, bool)| match (p, back) {
            (Piece::Line(l), _) => (l.a, l.b),
            (Piece::Arc(a), false) => (a.start, a.end),
            (Piece::Arc(a), true) => (a.end, a.start),
        };
        let mut at = c.p0;
        for p in &pieces {
            let (s, e) = ends(p);
            assert!(s.distance(at) < 1e-9, "{s:?} should start at {at:?}");
            at = e;
        }
        assert!(at.distance(c.p1) < 1e-9);
    }

    #[test]
    fn arcs_become_beziers_within_tolerance() {
        let c = Vec2::new(3.0, -2.0);
        for (r, sweep) in [(1.0, 1.0), (50.0, core::f64::consts::TAU), (500.0, 2.0)] {
            let pieces = super::arc_cubics(c, r, 0.3, sweep, crate::EXPORT_TOL);
            assert!(!pieces.is_empty());
            for p in &pieces {
                for k in 0..=16 {
                    let d = p.eval(f64::from(k) / 16.0).distance(c);
                    assert!((d - r).abs() <= crate::EXPORT_TOL, "r {r}: {d}");
                }
            }
            let end = c + Vec2::from_angle(0.3 + sweep) * r;
            assert!(pieces.last().unwrap().p1.distance(end) < 1e-9);
        }
        assert!(super::arc_cubics(c, 0.0, 0.0, 1.0, 1e-3).is_empty());
    }
}

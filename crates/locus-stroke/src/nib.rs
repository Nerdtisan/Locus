// SPDX-License-Identifier: AGPL-3.0-or-later

//! Calligraphic strokes (#430; ADR 0019 spike S2 and *Decisions from S1–S3*,
//! item 5): the area an elliptical nib, held at a fixed angle, sweeps along
//! the path. Its sides are C ± p\*(n), where p\* is the nib point farthest
//! along the path normal n, and a copy of the nib sits at every corner and
//! at both ends.
//!
//! The path is lines and arcs, so every cut is found exactly:
//! * at 90° of turn, so each band is a simple sweep (S1);
//! * where the path runs parallel to the nib: there the support point swings
//!   from one end of the nib to the other, and a flat nib's jumps;
//! * where the nib is as curved as the path (its radius of curvature ρ(n)
//!   equals the arc's radius): the inner side has a cusp there.
//!
//! A line's sides, a flat nib's and a round nib's are exact lines and arcs;
//! the others are fitted with cubics, cleaned and mapped back as
//! [`crate::vary`] does.

use crate::brush::Nib;
use crate::vary::{Cleaned, fit, flatten, line, lower, sector, turn};
use crate::{Chain, Limits, StrokeError};
use core::f64::consts::{FRAC_PI_2, PI, TAU};
use locus_geom::{Aabb, Cubic, Vec2};
use locus_region::{Area, BoolOp, Edge, Loop, Seg, boolean, union_all};

/// Corners turning less than this (radians) are smooth: no nib copy.
const SMOOTH: f64 = 1e-6;
/// A nib thinner than this (mm) is flat; axes this close are a circle.
const FLAT: f64 = 1e-7;

/// A part of one piece whose sides are smooth, with the nib's offset at its
/// middle (which end of a flat nib leads).
#[derive(Debug, Clone, Copy)]
struct Span {
    ta: f64,
    tb: f64,
    mid: Vec2,
}

impl Nib {
    pub(crate) fn is_flat(&self) -> bool {
        self.b <= FLAT
    }

    pub(crate) fn is_round(&self) -> bool {
        (self.a - self.b).abs() <= 1e-12
    }

    /// Half the nib's extent along x and y.
    pub(crate) fn reach(&self) -> Vec2 {
        let (s, c) = self.angle.sin_cos();
        Vec2::new(
            (self.a * c).hypot(self.b * s),
            (self.a * s).hypot(self.b * c),
        )
    }

    /// The spans of `seg` under this nib.
    fn spans(&self, seg: &Seg) -> Vec<Span> {
        let mut cuts = vec![0.0, 1.0];
        if let Seg::Arc {
            radius,
            start,
            sweep,
            ..
        } = *seg
        {
            let quarters = (sweep.abs() / FRAC_PI_2).ceil().clamp(1.0, 8.0);
            for i in 1..quarters as usize {
                cuts.push(i as f64 / quarters);
            }
            if !self.is_round() {
                // Angles of the radius, modulo a half turn.
                let mut at = vec![self.angle + FRAC_PI_2];
                if !self.is_flat() {
                    // ρ(n) = a²b²/h³ = R, with h² = a²cos²φ + b²sin²φ.
                    let (a2, b2) = (self.a * self.a, self.b * self.b);
                    let h = (a2 * b2 / radius).cbrt();
                    let c2 = (h * h - b2) / (a2 - b2);
                    if (0.0..=1.0).contains(&c2) {
                        let phi = c2.sqrt().acos();
                        at.extend([self.angle + phi, self.angle - phi]);
                    }
                }
                for a in at {
                    // The half turns of `a` inside the sweep: at most 2 + 2.
                    let (lo, hi) = (start.min(start + sweep), start.max(start + sweep));
                    let mut k = a + ((lo - a) / PI).ceil() * PI;
                    for _ in 0..4 {
                        if k > hi {
                            break;
                        }
                        cuts.push((k - start) / sweep);
                        k += PI;
                    }
                }
            }
        }
        cuts.retain(|t| (0.0..=1.0).contains(t));
        cuts.sort_by(f64::total_cmp);
        cuts.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
        // The ends themselves, whichever of a pair was kept.
        if let Some(l) = cuts.last_mut() {
            *l = 1.0;
        }
        cuts.windows(2)
            .filter_map(|w| match w {
                [ta, tb] => Some(Span {
                    ta: *ta,
                    tb: *tb,
                    mid: self.support_point(seg.tangent(ta.midpoint(*tb)).perp()),
                }),
                _ => None,
            })
            .collect()
    }

    /// The nib's offset to the left side at `t` of a span.
    fn offset(&self, seg: &Seg, sp: &Span, t: f64) -> Vec2 {
        // A flat nib leads with the same end over the whole span; its
        // support point is ill-defined exactly at the cut.
        if self.is_flat() {
            sp.mid
        } else {
            self.support_point(seg.tangent(t).perp())
        }
    }

    /// A span's side as one exact line or arc, when it is one: `sign` +1 is
    /// the left side. `Some(None)` is a side that shrinks to a point.
    fn exact_side(&self, seg: &Seg, sp: &Span, sign: f64) -> Option<Option<Seg>> {
        let part = seg.sub(sp.ta, sp.tb);
        match part {
            Seg::Line { a, b } => {
                let o = sp.mid * sign;
                Some(Some(Seg::Line { a: a + o, b: b + o }))
            }
            Seg::Arc {
                center,
                radius,
                start,
                sweep,
            } => {
                if self.is_flat() {
                    return Some(Some(Seg::Arc {
                        center: center + sp.mid * sign,
                        radius,
                        start,
                        sweep,
                    }));
                }
                if !self.is_round() {
                    return None;
                }
                // Left of a CCW arc is towards its centre.
                let r = radius - sign * sweep.signum() * self.a;
                if r.abs() < 1e-9 {
                    return Some(None);
                }
                Some(Some(Seg::Arc {
                    center,
                    radius: r.abs(),
                    start: if r < 0.0 { start + PI } else { start },
                    sweep,
                }))
            }
        }
    }

    /// A copy of the nib at `c`, fitted within `tol` (`unit`: the fitted
    /// nib at the origin). A flat nib has no area.
    fn copy_at(&self, c: Vec2, unit: &[Cubic], tol: f64, cubics: &mut Vec<Cubic>) -> Option<Loop> {
        if self.is_flat() {
            return None;
        }
        if self.is_round() {
            return sector(c, self.a, 0.0, TAU);
        }
        let mut edges = Vec::new();
        for q in unit {
            let m = Cubic::new(q.p0 + c, q.c0 + c, q.c1 + c, q.p1 + c);
            cubics.push(m);
            lower(&m, tol, cubics.len() as u64, &mut edges);
        }
        Some(Loop { edges })
    }
}

/// Where the nib is copied: the corners, then the ends of an open chain.
fn stops(chain: &Chain) -> Vec<Vec2> {
    let n = chain.segs.len();
    let count = if chain.closed { n } else { n.saturating_sub(1) };
    let mut out: Vec<Vec2> = (0..count)
        .filter_map(|i| {
            let (a, b) = (chain.segs.get(i)?, chain.segs.get((i + 1) % n)?);
            (turn(a.tangent(1.0), b.tangent(0.0)).abs() > SMOOTH).then(|| a.end())
        })
        .collect();
    if !chain.closed {
        out.extend(chain.segs.first().map(Seg::start));
        out.extend(chain.segs.last().map(Seg::end));
    }
    out
}

/// The cleaned sweep of `nib` along `chain` at tolerance `tol`.
pub(crate) fn clean(
    chain: &Chain,
    nib: &Nib,
    tol: f64,
    limits: &Limits,
) -> Result<Cleaned, StrokeError> {
    let half = tol * 0.5;
    let mut cubics: Vec<Cubic> = Vec::new();
    let mut bands: Vec<Area> = Vec::new();
    let mut total = 0usize;
    let mut bounded = |n: usize| {
        total += n;
        if total > limits.pieces {
            Err(StrokeError::Limit {
                what: "outline pieces",
                count: total,
            })
        } else {
            Ok(())
        }
    };
    for seg in &chain.segs {
        for sp in nib.spans(seg) {
            let at = |t: f64, sign: f64| seg.at(t) + nib.offset(seg, &sp, t) * sign;
            // One side's edges from ta to tb, right then left.
            let mut side = |sign: f64| -> Result<Vec<Edge>, StrokeError> {
                if let Some(exact) = nib.exact_side(seg, &sp, sign) {
                    return Ok(exact
                        .map(|s| Edge { seg: s, source: 0 })
                        .into_iter()
                        .collect());
                }
                let f = |t: f64| at(t, sign);
                let mut cs = Vec::new();
                fit(&f, sp.ta, sp.tb, half, limits.pieces, &mut cs)?;
                // The left side is walked back, so the band runs CCW.
                if sign > 0.0 {
                    cs.reverse();
                    for c in &mut cs {
                        *c = Cubic::new(c.p1, c.c1, c.c0, c.p0);
                    }
                }
                let mut es = Vec::new();
                for c in cs {
                    cubics.push(c);
                    lower(&c, half, cubics.len() as u64, &mut es);
                }
                Ok(es)
            };
            let right = side(-1.0)?;
            let mut left = side(1.0)?;
            if nib.exact_side(seg, &sp, 1.0).is_some() {
                left.reverse();
                for e in &mut left {
                    e.seg = e.seg.reversed();
                }
            }
            let mut edges = right;
            edges.extend(line(at(sp.tb, -1.0), at(sp.tb, 1.0)));
            edges.extend(left);
            edges.extend(line(at(sp.ta, 1.0), at(sp.ta, -1.0)));
            bounded(edges.len())?;
            let band = Area {
                loops: vec![Loop { edges }],
            };
            // Normalised alone (non-zero) before the union (S1).
            bands.push(boolean(&band, &Area::default(), BoolOp::Union));
        }
    }
    let mut unit = Vec::new();
    if !nib.is_flat() && !nib.is_round() {
        let f = |t: f64| nib.point(t * TAU);
        for q in 0..4 {
            let a = f64::from(q) / 4.0;
            fit(&f, a, a + 0.25, half, limits.pieces, &mut unit)?;
        }
    }
    for c in stops(chain) {
        if let Some(l) = nib.copy_at(c, &unit, half, &mut cubics) {
            bounded(l.edges.len())?;
            bands.push(Area { loops: vec![l] });
        }
    }
    let mut area = union_all(&bands);
    locus_region::offset::drop_specks(&mut area);
    Ok(Cleaned { area, cubics })
}

/// Canvas triangles of the sweep within `tol` mm, with no boolean (S3).
pub(crate) fn mesh(
    chain: &Chain,
    nib: &Nib,
    tol: f64,
    limits: &Limits,
    out: &mut Vec<[Vec2; 3]>,
) -> Result<(), StrokeError> {
    let start = out.len();
    let bounded = |out: &Vec<[Vec2; 3]>| {
        let n = out.len() - start;
        if n > limits.triangles {
            Err(StrokeError::Limit {
                what: "canvas triangles",
                count: n,
            })
        } else {
            Ok(())
        }
    };
    for seg in &chain.segs {
        for sp in nib.spans(seg) {
            let at = |t: f64, sign: f64| seg.at(t) + nib.offset(seg, &sp, t) * sign;
            let mut ts = Vec::new();
            for sign in [1.0, -1.0] {
                flatten(&|t| at(t, sign), sp.ta, sp.tb, tol, &mut ts);
            }
            ts.sort_by(f64::total_cmp);
            ts.dedup();
            let (mut l0, mut r0) = (at(sp.ta, 1.0), at(sp.ta, -1.0));
            for t in ts {
                let (l1, r1) = (at(t, 1.0), at(t, -1.0));
                crate::fill::strip((l0, r0), (l1, r1), out);
                (l0, r0) = (l1, r1);
            }
            bounded(out)?;
        }
    }
    if nib.is_flat() {
        return Ok(());
    }
    let step = 2.0 * (1.0 - (tol / nib.a).min(1.0)).acos();
    let n = ((TAU / step.max(1e-6)).ceil() as usize).clamp(8, 4096);
    for c in stops(chain) {
        let mut prev = c + nib.point(0.0);
        for i in 1..=n {
            let q = c + nib.point(TAU * i as f64 / n as f64);
            out.push([c, prev, q]);
            prev = q;
        }
        bounded(out)?;
    }
    Ok(())
}

/// The sweep's bounds: the path's, grown by the nib's reach (exact, because
/// the sweep is the path ⊕ the nib) and by the fit's tolerance.
pub(crate) fn bounds(chain: &Chain, nib: &Nib) -> Option<Aabb> {
    let b = chain.segs.iter().map(Seg::bbox).reduce(Aabb::union)?;
    let fit = if nib.is_flat() || nib.is_round() {
        0.0
    } else {
        locus_geom::EXPORT_TOL
    };
    let r = nib.reach() + Vec2::new(fit, fit);
    Some(Aabb::from_points(b.min - r, b.max + r))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brush::{Brush, BrushKind, BrushUse, Variation};
    use crate::{LineStyle, Outline, expand, outline};
    use locus_geom::Piece;
    use std::sync::Arc;

    fn v(x: f64, y: f64) -> Vec2 {
        Vec2::new(x, y)
    }

    fn style(size: f64, roundness: f64, angle: f64) -> LineStyle {
        let mut u = BrushUse::new(1);
        u.resolved = Some(Arc::new(Brush {
            name: "Nib".to_owned(),
            uid: 0,
            kind: BrushKind::Calligraphic {
                angle,
                roundness,
                size,
                variation: Variation::Fixed,
            },
        }));
        LineStyle {
            brush: Some(u),
            ..LineStyle::default()
        }
    }

    fn chains() -> Vec<(&'static str, Chain)> {
        let cubic = Cubic::new(v(0.0, 0.0), v(20.0, 30.0), v(20.0, -30.0), v(40.0, 0.0));
        let mut s = Vec::new();
        for (p, back) in cubic.to_pieces_oriented(0.001) {
            s.push(match p {
                Piece::Line(l) => Seg::Line { a: l.a, b: l.b },
                Piece::Arc(a) => {
                    let q = Seg::Arc {
                        center: a.center,
                        radius: a.radius(),
                        start: a.start_angle(),
                        sweep: a.sweep(),
                    };
                    if back { q.reversed() } else { q }
                }
            });
        }
        let poly = |pts: &[Vec2], closed: bool| {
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
        };
        let arc = |radius, sweep, closed| Chain {
            segs: vec![Seg::Arc {
                center: v(0.0, 0.0),
                radius,
                start: 0.3,
                sweep,
            }],
            closed,
        };
        vec![
            (
                "s",
                Chain {
                    segs: s,
                    closed: false,
                },
            ),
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
            ("arc", arc(5.0, 5.6, false)),
            ("arc cw", arc(5.0, -5.6, false)),
            ("circle", arc(8.0, TAU, true)),
            // Tighter than the nib: the inner side folds.
            ("tight", arc(0.8, 4.0, false)),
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

    /// The outline and the canvas strip are the nib's true sweep: every
    /// point of a grid that some position of a slightly smaller nib covers
    /// is inside both, and none that no slightly larger nib covers is.
    #[test]
    fn the_outline_is_the_nibs_sweep() {
        const D: f64 = 0.02;
        for (name, chain) in chains() {
            let path: Vec<Vec2> = chain
                .segs
                .iter()
                .flat_map(|s| {
                    let n = (s.length() / 0.005).ceil().max(2.0) as usize;
                    (0..=n).map(move |i| s.at(i as f64 / n as f64))
                })
                .collect();
            for (roundness, angle) in [(0.3, 0.7), (1.0, 0.0), (0.05, 0.7), (0.3, 0.0)] {
                let st = style(3.0, roundness, angle);
                let nib = st.nib().unwrap();
                let lim = Limits::default();
                let o = outline(&chain, 1.0, &st, 0.001, &lim).unwrap();
                let edges = polylines(&o);
                let mut tris = Vec::new();
                crate::mesh(&chain, 1.0, &st, 0.005, &lim, &mut tris).unwrap();
                let bb = crate::bounds(&chain, 1.0, &st).unwrap();
                let (u, w) = nib.axes();
                let covers = |p: Vec2, d: f64| {
                    let (a, b) = (nib.a + d, nib.b + d);
                    b > 0.0
                        && path.iter().any(|c| {
                            let q = p - *c;
                            (q.dot(u) / a).powi(2) + (q.dot(w) / b).powi(2) <= 1.0
                        })
                };
                for i in 0..40 {
                    for j in 0..40 {
                        let p = v(
                            bb.min.x + (bb.max.x - bb.min.x) * (f64::from(i) + 0.5) / 40.0,
                            bb.min.y + (bb.max.y - bb.min.y) * (f64::from(j) + 0.5) / 40.0,
                        );
                        let e = inside(&edges, p);
                        let m = tris.iter().any(|t| in_tri(t, p));
                        if covers(p, -D) {
                            assert!(e && m, "{name} {roundness} {angle}: {p:?} {e} {m}");
                        } else if !covers(p, D) {
                            assert!(!e && !m, "{name} {roundness} {angle}: {p:?} {e} {m}");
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
                        "{name}"
                    );
                }
            }
        }
    }

    /// A flat nib: its area is ∫ 2a·|n·u| ds where the sweep doesn't overlap,
    /// and its sides are translates of the path (exact lines and arcs).
    #[test]
    fn a_flat_nib_sweeps_exact_translates() {
        let st = style(2.0, 0.0, 0.0);
        let lim = Limits::default();
        // Across the nib, along it, and at 45°.
        for (b, want) in [
            (v(0.0, 10.0), 20.0),
            (v(10.0, 0.0), 0.0),
            (v(10.0, 10.0), 20.0),
        ] {
            let c = Chain {
                segs: vec![Seg::Line { a: v(0.0, 0.0), b }],
                closed: false,
            };
            let a = expand(&c, 1.0, &st, &lim).unwrap().area();
            assert!((a - want).abs() < 1e-9, "{b:?}: {a}");
        }
        // A quarter circle of radius 10 from the bottom: ∫|n·u| ds = 10.
        let c = Chain {
            segs: vec![Seg::Arc {
                center: v(0.0, 0.0),
                radius: 10.0,
                start: -FRAC_PI_2,
                sweep: FRAC_PI_2,
            }],
            closed: false,
        };
        let a = expand(&c, 1.0, &st, &lim).unwrap();
        assert!((a.area() - 20.0).abs() < 1e-9, "{}", a.area());
        let arcs = a
            .loops
            .iter()
            .flat_map(|l| &l.edges)
            .filter(|e| matches!(e.seg, Seg::Arc { radius, .. } if (radius - 10.0).abs() < 1e-9))
            .count();
        assert_eq!(arcs, 2, "both sides are the arc itself, moved");
    }

    /// A round nib is the plain round stroke of that width.
    #[test]
    fn a_round_nib_is_the_plain_stroke() {
        let lim = Limits::default();
        for (name, chain) in chains() {
            let nib = expand(&chain, 9.0, &style(1.0, 1.0, 0.4), &lim)
                .unwrap()
                .area();
            let plain = expand(&chain, 1.0, &LineStyle::default(), &lim)
                .unwrap()
                .area();
            assert!((nib - plain).abs() < 1e-3, "{name}: {nib} {plain}");
        }
    }

    /// An oval nib's sides stay few cubics, so the expanded outline is
    /// editable (option (b)).
    #[test]
    fn an_oval_outline_keeps_cubics() {
        let (_, s) = chains().swap_remove(0);
        let o = outline(&s, 1.0, &style(3.0, 0.3, 0.7), 0.01, &Limits::default()).unwrap();
        let cubic = o
            .loops
            .iter()
            .flatten()
            .filter(|p| matches!(p, crate::OutPiece::Cubic(_)))
            .count();
        assert!(cubic > 0 && o.len() < 200, "{cubic} of {}", o.len());
    }

    /// An unresolved brush strokes as a plain line; hostile numbers are
    /// refused, not panicked on.
    #[test]
    fn unresolved_and_bad_brushes_are_safe() {
        let (_, chain) = chains().swap_remove(1);
        let lim = Limits::default();
        let plain = expand(&chain, 1.0, &LineStyle::default(), &lim).unwrap();
        let st = LineStyle {
            brush: Some(BrushUse::new(3)),
            ..LineStyle::default()
        };
        assert_eq!(expand(&chain, 1.0, &st, &lim).unwrap().area(), plain.area());
        for (s, r, a) in [
            (f64::NAN, 0.3, 0.0),
            (1e12, 0.3, 0.0),
            (1.0, 2.0, 0.0),
            (1.0, 0.5, f64::INFINITY),
        ] {
            assert!(expand(&chain, 1.0, &style(s, r, a), &lim).is_err());
        }
    }
}

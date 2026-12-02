// SPDX-License-Identifier: AGPL-3.0-or-later

//! Gradients as variable-density hatch for machines (#436, ADR 0019
//! decision 4): parallel lines across the region, close together where the
//! gradient is dark and far apart where it is light, none where it is white.
//!
//! The lines lie on one grid, `min_spacing` apart from the document origin.
//! Each line has a fixed rank, spread evenly (the van der Corput sequence),
//! and is drawn only where the gradient is dark enough for its rank. So the
//! density follows the colour smoothly, lines stay straight, neighbouring
//! regions line up, and the result is deterministic (SPEC §10).

use locus_doc::gradient::{Frame, Gradient, GradientKind, GradientMachine};
use locus_geom::{EXPORT_TOL, Vec2};
use locus_region::{Area, Loop, Region};

use crate::ops::scan_even_odd;
use crate::pipeline::{ExportPath, Shape};

/// Most line crossings worked out for one region's hatch (untrusted
/// input): each is a short bisection, so this keeps a region to about a
/// second. A two-stop gradient on 1 x 1 m at 0.3 mm needs about 20 000.
pub const MAX_CROSSINGS: usize = 1_000_000;
/// At least this light is white: no lines.
const WHITE: f64 = 0.995;
/// Ranks repeat every 2^`RANK_BITS` lines.
const RANK_BITS: u32 = 10;

/// Why a gradient that asks for hatch has none (#620): too many lines to
/// work out. Never dropped silently; every view says so.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TooDense {
    /// Hatch lines across the region at the gradient's closest spacing.
    pub lines: usize,
    /// The closest spacing, mm, that fits (rounded up to 0.05 mm).
    pub fits: f64,
}

impl std::fmt::Display for TooDense {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "too dense to hatch ({} lines); a closest spacing of {:.2} mm fits",
            self.lines, self.fits
        )
    }
}

/// A gradient region on an Engrave layer (#436): its outline, which the
/// layer's uniform fill leaves out, and the hatch that takes its place.
#[derive(Debug, Clone, PartialEq)]
pub struct GradientArea {
    pub loops: Vec<Loop>,
    pub hatch: Vec<ExportPath>,
}

/// Line `k`'s rank, 0..1.
fn rank(k: i64) -> f64 {
    let n = 1i64 << RANK_BITS;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let i = k.rem_euclid(n) as u32;
    f64::from(i.reverse_bits() >> (32 - RANK_BITS)) / f64::from(1u32 << RANK_BITS)
}

/// The region's outline and holes, as one area (even-odd).
pub(crate) fn area_of(r: &Region) -> Area {
    Area {
        loops: std::iter::once(&r.outer).chain(&r.holes).cloned().collect(),
    }
}

/// How light the gradient's colour at parameter `s` looks on white paper.
fn light_at(g: &Gradient, opacity: f64, s: f64) -> f64 {
    let (c, a) = g.colour(s);
    let a = a * opacity.clamp(0.0, 1.0);
    let on_white = |v: f64| (v / 255.0) * a + (1.0 - a);
    0.2126 * on_white(c[0]) + 0.7152 * on_white(c[1]) + 0.0722 * on_white(c[2])
}

/// The gradient parameters between which the lightness is monotone: the
/// stops, and where it turns between two of them. Colour and opacity are
/// linear between stops, so lightness on white is at most quadratic there.
fn light_turns(g: &Gradient, opacity: f64) -> Vec<f64> {
    let mut out: Vec<f64> = g.stops.iter().map(|s| s.pos).collect();
    for w in g.stops.windows(2) {
        let (a, b) = (w[0].pos, w[1].pos);
        if b - a <= 0.0 {
            continue;
        }
        let at = |k: f64| light_at(g, opacity, a + (b - a) * k);
        let (l0, lh, l1) = (at(0.0), at(0.5), at(1.0));
        let (qa, qb) = (2.0 * l0 - 4.0 * lh + 2.0 * l1, -3.0 * l0 + 4.0 * lh - l1);
        if qa.abs() > 1e-12 {
            let k = -qb / (2.0 * qa);
            if k > 0.0 && k < 1.0 {
                out.push(a + (b - a) * k);
            }
        }
    }
    out.sort_by(f64::total_cmp);
    out.dedup();
    out
}

/// Where along the line from frame point `f0` to `f1` (0..1) the gradient
/// parameter stops being monotone: where a radial one passes nearest its
/// centre, and where a conic one passes its seam or its centre.
fn param_turns(g: &Gradient, f0: Vec2, f1: Vec2) -> Vec<f64> {
    let inside = |t: f64| t.is_finite() && t > 0.0 && t < 1.0;
    match g.kind {
        GradientKind::Linear => Vec::new(),
        GradientKind::Radial | GradientKind::Elliptical { .. } => {
            // The parameter squared is quadratic along the line.
            let q = |t: f64| g.param(f0.lerp(f1, t)).powi(2);
            let (q0, qh, q1) = (q(0.0), q(0.5), q(1.0));
            let (qa, qb) = (2.0 * q0 - 4.0 * qh + 2.0 * q1, -3.0 * q0 + 4.0 * qh - q1);
            let t = -qb / (2.0 * qa);
            if qa > 1e-15 && inside(t) {
                vec![t]
            } else {
                Vec::new()
            }
        }
        GradientKind::Conic => {
            let (d, q0, dq) = (g.to - g.from, f0 - g.from, f1 - f0);
            let seam = -q0.cross(d) / dq.cross(d);
            let centre = -q0.dot(dq) / dq.length_sq();
            [seam, centre].into_iter().filter(|t| inside(*t)).collect()
        }
    }
}

/// The hatch for `g` on `area` (even-odd): nothing when the gradient doesn't
/// ask for one, [`TooDense`] past the limits.
///
/// Each line is split where the lightness along it can only rise or fall
/// (the [`light_turns`] met along it, and its [`param_turns`]); in each
/// piece a line turns on or off at most once, found by bisection to the
/// export tolerance. So the work goes with the lines and stops, not the
/// length (#620: 600 x 600 mm at 0.3 mm was 8 million samples).
///
/// # Errors
/// [`TooDense`] when the region needs more lines or crossings than the
/// limits allow.
pub fn hatch(
    area: Area,
    g: &Gradient,
    frame: &Frame,
    opacity: f64,
) -> Result<Vec<ExportPath>, TooDense> {
    let GradientMachine::Hatch {
        min_spacing,
        max_spacing,
        angle,
    } = g.machine
    else {
        return Ok(Vec::new());
    };
    if g.validate().is_err() {
        return Ok(Vec::new());
    }
    let angle = angle.to_radians();
    let nrm = Vec2::from_angle(angle).perp();
    let turns = light_turns(g, opacity);
    // Each line: its pieces' ends, the turns met, and the cells between.
    let per_line = turns.len() * 3 + 8;
    let too_dense = |lines: f64| {
        #[allow(clippy::cast_precision_loss)]
        let need = (lines * per_line as f64 / MAX_CROSSINGS as f64)
            .max(lines / crate::ops::MAX_HATCH_LINES as f64);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        TooDense {
            lines: lines.min(1e12) as usize,
            fits: (min_spacing * need.max(1.0) / 0.05).ceil() * 0.05,
        }
    };
    let (lo, hi) = area
        .loops
        .iter()
        .flat_map(|l| &l.edges)
        .flat_map(|e| (0..=8).map(move |k| e.seg.at(f64::from(k) / 8.0).dot(nrm)))
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
            (lo.min(v), hi.max(v))
        });
    let across = ((hi - lo) / min_spacing).max(0.0);
    #[allow(clippy::cast_precision_loss)]
    if !across.is_finite() || across > crate::ops::MAX_HATCH_LINES as f64 {
        return Err(too_dense(if across.is_finite() { across } else { 1e12 }));
    }
    let lines = scan_even_odd(area, min_spacing, angle);
    if lines.len() * per_line > MAX_CROSSINGS {
        #[allow(clippy::cast_precision_loss)]
        return Err(too_dense(lines.len() as f64));
    }
    let mut out = Vec::new();
    for p in lines {
        let Some(seg) = p.segs.first() else { continue };
        let Shape::Line(l) = seg.shape else { continue };
        let len = l.a.distance(l.b);
        if len <= EXPORT_TOL {
            continue;
        }
        #[allow(clippy::cast_possible_truncation)]
        let v = rank((l.a.dot(nrm) / min_spacing).round() as i64);
        let (f0, f1) = (frame.to_frame(l.a), frame.to_frame(l.b));
        let s = |t: f64| g.param(f0.lerp(f1, t));
        let on = |t: f64| {
            let light = light_at(g, opacity, s(t));
            light < WHITE && v < min_spacing / (min_spacing + (max_spacing - min_spacing) * light)
        };
        // Where `test` changes between lo and hi: a bracket narrower than
        // the tolerance, its ends on either side.
        let bracket = |mut lo: f64, mut hi: f64, test: &dyn Fn(f64) -> bool| {
            let at_lo = test(lo);
            while (hi - lo) * len > EXPORT_TOL * 0.25 {
                let mid = (lo + hi) / 2.0;
                if test(mid) == at_lo {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            (lo, hi)
        };
        // The pieces where the parameter is monotone, each read just inside
        // its ends, so a conic seam reads the piece's own side.
        let nudge = (EXPORT_TOL * 1e-3) / len;
        let mut ends = param_turns(g, f0, f1);
        ends.extend([0.0, 1.0]);
        ends.sort_by(f64::total_cmp);
        let mut cuts: Vec<(f64, f64)> = ends
            .iter()
            .map(|&t| ((t - nudge).max(0.0), (t + nudge).min(1.0)))
            .collect();
        for w in ends.windows(2) {
            let (ta, tb) = (w[0] + nudge, w[1] - nudge);
            if tb <= ta {
                continue;
            }
            let (sa, sb) = (s(ta), s(tb));
            let (lo, hi) = (sa.min(sb), sa.max(sb));
            for &x in turns.iter().filter(|&&x| x > lo && x < hi) {
                cuts.push(bracket(ta, tb, &|t| s(t) < x));
            }
        }
        cuts.sort_by(|a, b| a.0.total_cmp(&b.0));
        // Between brackets the lightness is monotone (a stop may jump it
        // inside one): on or off at most once.
        let mut runs: Vec<(f64, f64)> = Vec::new();
        let mut push = |t0: f64, t1: f64| match runs.last_mut() {
            Some(r) if (t0 - r.1) * len <= EXPORT_TOL => r.1 = r.1.max(t1),
            _ => runs.push((t0, t1)),
        };
        for w in cuts.windows(2) {
            let (t0, t1) = (w[0].1, w[1].0);
            if t1 <= t0 {
                continue;
            }
            match (on(t0), on(t1)) {
                (true, true) => push(t0, t1),
                (false, false) => {}
                (true, false) => push(t0, bracket(t0, t1, &on).0),
                (false, true) => push(bracket(t0, t1, &on).1, t1),
            }
        }
        // The ends.
        if let Some(r) = runs.first_mut()
            && r.0 * len <= EXPORT_TOL
        {
            r.0 = 0.0;
        }
        if let Some(r) = runs.last_mut()
            && (1.0 - r.1) * len <= EXPORT_TOL
        {
            r.1 = 1.0;
        }
        if seg.reversed {
            runs.reverse();
        }
        for (t0, t1) in runs {
            if (t1 - t0) * len <= EXPORT_TOL {
                continue;
            }
            let mut piece = p.clone();
            piece.segs[0].shape =
                Shape::Line(locus_geom::Line::new(l.a.lerp(l.b, t0), l.a.lerp(l.b, t1)));
            out.push(piece);
        }
    }
    Ok(out)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
mod tests {
    use super::*;
    use locus_doc::gradient::GradientKind;
    use locus_region::{Edge, Seg};

    /// A `w` x `h` mm rectangle at the origin.
    fn rect(w: f64, h: f64) -> Area {
        let p = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)].map(|(x, y)| Vec2::new(x, y));
        let edges = (0..4)
            .map(|k| Edge {
                seg: Seg::Line {
                    a: p[k],
                    b: p[(k + 1) % 4],
                },
                source: 0,
            })
            .collect();
        Area {
            loops: vec![Loop { edges }],
        }
    }

    fn black_to_white(spacing: f64) -> Gradient {
        let mut g = Gradient::linear_from([0, 0, 0]);
        g.machine = GradientMachine::Hatch {
            min_spacing: spacing,
            max_spacing: spacing * 10.0,
            angle: 0.0,
        };
        g
    }

    fn frame(w: f64, h: f64) -> Frame {
        Frame::fit(&[Vec2::ZERO, Vec2::new(w, h)], 0.0, false).unwrap()
    }

    #[test]
    fn the_owners_600_mm_square_has_its_hatch() {
        // #620: 600 x 600 mm at 0.3 mm was over the sample limit and came
        // back empty, so nothing showed and nothing was written.
        for side in [60.0, 400.0, 600.0, 1000.0] {
            let lines = hatch(
                rect(side, side),
                &black_to_white(0.3),
                &frame(side, side),
                1.0,
            )
            .unwrap();
            assert!(lines.len() as f64 > side / 0.3 * 0.5, "{side} mm");
        }
    }

    #[test]
    fn past_the_limit_it_says_so_with_a_spacing_that_fits() {
        let g = black_to_white(0.001);
        let e = hatch(rect(600.0, 600.0), &g, &frame(600.0, 600.0), 1.0).unwrap_err();
        assert!(e.lines > 500_000, "{e:?}");
        let mut fits = g.clone();
        fits.machine = GradientMachine::Hatch {
            min_spacing: e.fits,
            max_spacing: e.fits * 10.0,
            angle: 0.0,
        };
        assert!(hatch(rect(600.0, 600.0), &fits, &frame(600.0, 600.0), 1.0).is_ok());
        assert!(e.to_string().contains("too dense"));
    }

    /// The hatch as it was made before #620: sampled every half spacing,
    /// each change refined by bisection. Total drawn length per line.
    fn dense(area: Area, g: &Gradient, frame: &Frame, opacity: f64) -> Vec<(i64, f64)> {
        let GradientMachine::Hatch {
            min_spacing,
            max_spacing,
            angle,
        } = g.machine
        else {
            return Vec::new();
        };
        let angle = angle.to_radians();
        let nrm = Vec2::from_angle(angle).perp();
        let mut out = Vec::new();
        for p in scan_even_odd(area, min_spacing, angle) {
            let Shape::Line(l) = p.segs[0].shape else {
                continue;
            };
            let k = (l.a.dot(nrm) / min_spacing).round() as i64;
            let v = rank(k);
            let on = |t: f64| {
                let w = l.a.lerp(l.b, t);
                let light = light_at(g, opacity, g.param(frame.to_frame(w)));
                light < WHITE
                    && v < min_spacing / (min_spacing + (max_spacing - min_spacing) * light)
            };
            let len = l.a.distance(l.b);
            let n = (len / (min_spacing / 8.0)).ceil() as usize;
            let mut drawn = 0.0;
            let mut was = on(0.0);
            let mut from = 0.0;
            for i in 1..=n {
                let (t0, t1) = ((i - 1) as f64 / n as f64, i as f64 / n as f64);
                let now = on(t1);
                if now != was {
                    let (mut lo, mut hi) = (t0, t1);
                    while (hi - lo) * len > 1e-6 {
                        let mid = (lo + hi) / 2.0;
                        if on(mid) == was {
                            lo = mid;
                        } else {
                            hi = mid;
                        }
                    }
                    if was {
                        drawn += (lo - from) * len;
                    } else {
                        from = lo;
                    }
                    was = now;
                }
            }
            if was {
                drawn += (1.0 - from) * len;
            }
            out.push((k, drawn));
        }
        out
    }

    #[test]
    fn it_matches_dense_sampling_for_every_kind() {
        let stop = |pos: f64, c: u8, opacity: f64| locus_doc::gradient::Stop {
            pos,
            colour: [c, c / 2, 255 - c],
            opacity,
        };
        let kinds = [
            GradientKind::Linear,
            GradientKind::Radial,
            GradientKind::Elliptical { ratio: 0.4 },
            GradientKind::Conic,
        ];
        for kind in kinds {
            for stops in [
                vec![stop(0.0, 0, 1.0), stop(1.0, 255, 1.0)],
                // Opacity and colour both changing: lightness turns
                // between stops.
                vec![
                    stop(0.1, 20, 0.2),
                    stop(0.4, 240, 1.0),
                    stop(0.4, 0, 1.0),
                    stop(0.9, 200, 0.5),
                ],
            ] {
                let mut g = black_to_white(0.5);
                g.kind = kind;
                g.from = Vec2::new(0.35, 0.45);
                g.to = Vec2::new(0.9, 0.7);
                g.stops = stops;
                g.frame_angle = 0.3;
                g.machine = GradientMachine::Hatch {
                    min_spacing: 0.5,
                    max_spacing: 4.0,
                    angle: 30.0,
                };
                let (w, h) = (60.0, 40.0);
                let f = Frame::fit(&[Vec2::ZERO, Vec2::new(w, h)], 0.3, false).unwrap();
                let got = hatch(rect(w, h), &g, &f, 0.8).unwrap();
                let want = dense(rect(w, h), &g, &f, 0.8);
                let nrm = Vec2::from_angle(30f64.to_radians()).perp();
                for (k, len) in want {
                    let mine: f64 = got
                        .iter()
                        .filter_map(|p| match p.segs[0].shape {
                            Shape::Line(l) => Some(l),
                            _ => None,
                        })
                        .filter(|l| (l.a.dot(nrm) / 0.5).round() as i64 == k)
                        .map(|l| l.a.distance(l.b))
                        .sum();
                    assert!(
                        (mine - len).abs() < 0.02,
                        "{kind:?} {} stops, line {k}: {mine} against {len}; turns {:?}",
                        g.stops.len(),
                        light_turns(&g, 0.8)
                    );
                }
            }
        }
    }
    #[test]
    fn ranks_spread_evenly() {
        // Of the first 16 lines, the share ranked under f is f.
        for f in [0.25, 0.5, 0.75] {
            let n = (0..16).filter(|k| rank(*k) < f).count();
            assert!((n as f64 - 16.0 * f).abs() < 1e-9, "{f}: {n}");
        }
        assert_eq!(rank(0), 0.0, "line 0 is drawn wherever anything is");
        assert_eq!(rank(-1), rank(1023));
    }
}

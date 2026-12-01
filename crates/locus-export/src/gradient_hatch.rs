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

use locus_doc::gradient::{Frame, Gradient, GradientMachine, paint_at};
use locus_geom::{EXPORT_TOL, Vec2};
use locus_region::{Area, Loop, Region};

use crate::ops::scan_even_odd;
use crate::pipeline::{ExportPath, Shape};

/// Most points the gradient is sampled at for one region (untrusted input):
/// past it, no hatch is made.
pub const MAX_SAMPLES: usize = 5_000_000;
/// At least this light is white: no lines.
const WHITE: f64 = 0.995;
/// Ranks repeat every 2^`RANK_BITS` lines.
const RANK_BITS: u32 = 10;

/// A gradient region on an Engrave layer (#436): its outline, which the
/// layer's uniform fill leaves out, and the hatch that takes its place.
#[derive(Debug, Clone, PartialEq)]
pub struct GradientArea {
    pub loops: Vec<Loop>,
    pub hatch: Vec<ExportPath>,
}

/// How light the gradient looks on white paper at `w`: 0 black, 1 white.
fn luminance(g: &Gradient, f: &Frame, opacity: f64, w: Vec2) -> f64 {
    let (c, a) = paint_at(g, f, opacity, w);
    let on_white = |v: f64| (v / 255.0) * a + (1.0 - a);
    0.2126 * on_white(c[0]) + 0.7152 * on_white(c[1]) + 0.0722 * on_white(c[2])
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

/// The hatch for `g` on `area` (even-odd), or nothing when the gradient doesn't ask
/// for one or the hatch is over the limits.
#[must_use]
pub fn hatch(area: Area, g: &Gradient, frame: &Frame, opacity: f64) -> Vec<ExportPath> {
    let GradientMachine::Hatch {
        min_spacing,
        max_spacing,
        angle,
    } = g.machine
    else {
        return Vec::new();
    };
    if g.validate().is_err() {
        return Vec::new();
    }
    let angle = angle.to_radians();
    let nrm = Vec2::from_angle(angle).perp();
    let lines = scan_even_odd(area, min_spacing, angle);
    let step = (min_spacing / 2.0).max(0.05);
    let total: f64 = lines
        .iter()
        .filter_map(|p| p.segs.first())
        .map(|s| s.shape.length() / step + 2.0)
        .sum();
    #[allow(clippy::cast_precision_loss)]
    if total > MAX_SAMPLES as f64 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for p in lines {
        let Some(seg) = p.segs.first() else { continue };
        let Shape::Line(l) = seg.shape else { continue };
        #[allow(clippy::cast_possible_truncation)]
        let v = rank((l.a.dot(nrm) / min_spacing).round() as i64);
        let on = |t: f64| {
            let light = luminance(g, frame, opacity, l.a.lerp(l.b, t));
            light < WHITE && v < min_spacing / (min_spacing + (max_spacing - min_spacing) * light)
        };
        // Where the line turns on or off, to the export tolerance.
        let len = l.a.distance(l.b);
        let edge = |mut lo: f64, mut hi: f64, at_lo: bool| {
            while (hi - lo) * len > EXPORT_TOL {
                let mid = (lo + hi) / 2.0;
                if on(mid) == at_lo {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            (lo + hi) / 2.0
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let n = (len / step).ceil().max(1.0) as usize;
        let mut runs: Vec<(f64, f64)> = Vec::new();
        let mut was = on(0.0);
        let mut from = 0.0;
        for i in 1..=n {
            #[allow(clippy::cast_precision_loss)]
            let (t0, t1) = ((i - 1) as f64 / n as f64, i as f64 / n as f64);
            let now = on(t1);
            if now != was {
                let t = edge(t0, t1, was);
                if was {
                    runs.push((from, t));
                } else {
                    from = t;
                }
                was = now;
            }
        }
        if was {
            runs.push((from, 1.0));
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
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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

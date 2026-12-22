// SPDX-License-Identifier: AGPL-3.0-or-later
//! No line drawn twice (#810, SPEC §8: double cuts).
//!
//! A thin shape can be fitted with lines that go out and straight back, and
//! a loose centreline tolerance can lay two branches on one line. Such a path
//! is made again, each time closer to the pixels, up to [`PIXELS`]; paths
//! without the fault are never touched.
//!
//! Lines are compared as the export check compares them
//! (`locus_export::overlap`): at their size in the drawing, within
//! [`EXPORT_TOL`] (§4). Curves aren't checked there, so not here either.

use crate::{Budget, Seg, TraceError};
use locus_geom::{EXPORT_TOL, Vec2};

/// The last attempt: the pixel outline, or the skeleton's own pixels. No two
/// of their lines lie on each other, unless a pixel is within
/// [`EXPORT_TOL`] in the drawing.
pub(crate) const PIXELS: u32 = 4;

/// A line in the drawing (mm) and the path it belongs to.
struct Laid {
    a: Vec2,
    b: Vec2,
    path: usize,
}

/// Whether two lines share more than a point, as the export check decides it.
fn share(a: &Laid, b: &Laid) -> bool {
    let d = a.b - a.a;
    let len = d.length();
    let Some(u) = d.normalized(EXPORT_TOL) else {
        return false;
    };
    let off = |p: Vec2| (p - a.a).cross(u).abs();
    if off(b.a) > EXPORT_TOL || off(b.b) > EXPORT_TOL {
        return false;
    }
    let (t0, t1) = ((b.a - a.a).dot(u), (b.b - a.a).dot(u));
    t0.max(t1).min(len) - t0.min(t1).max(0.0) > EXPORT_TOL
}

/// The paths that draw a line already drawn, by themselves or by an earlier
/// path, in order. `pixel` is mm per source pixel.
fn offenders(
    paths: &[Vec<Seg>],
    pixel: Vec2,
    budget: &mut Budget,
) -> Result<Vec<usize>, TraceError> {
    let at = |p: Vec2| Vec2::new(p.x * pixel.x, p.y * pixel.y);
    let mut lines: Vec<Laid> = paths
        .iter()
        .enumerate()
        .flat_map(|(path, segs)| {
            segs.iter().filter_map(move |s| match *s {
                Seg::Line(a, b) => Some(Laid {
                    a: at(a),
                    b: at(b),
                    path,
                }),
                Seg::Cubic(..) => None,
            })
        })
        .collect();
    // Sorted by their left ends: only lines whose boxes meet are compared.
    let left = |l: &Laid| l.a.x.min(l.b.x);
    lines.sort_by(|a, b| left(a).total_cmp(&left(b)));
    let mut bad = vec![false; paths.len()];
    for (i, a) in lines.iter().enumerate() {
        let right = a.a.x.max(a.b.x) + EXPORT_TOL;
        let (low, high) = (a.a.y.min(a.b.y), a.a.y.max(a.b.y));
        let mut compared = 1;
        for b in &lines[i + 1..] {
            if left(b) > right {
                break;
            }
            compared += 1;
            if b.a.y.min(b.b.y) <= high + EXPORT_TOL
                && b.a.y.max(b.b.y) >= low - EXPORT_TOL
                && (share(a, b) || share(b, a))
            {
                bad[a.path.max(b.path)] = true;
            }
        }
        budget.spend(compared)?;
    }
    Ok((0..paths.len()).filter(|&i| bad[i]).collect())
}

/// `paths`, with every one that draws a line twice made again by
/// `redo(path, attempt)`, `attempt` in `1..=PIXELS`. Returns them and how
/// many still do after the last attempt; none is dropped.
pub(crate) fn settle(
    mut paths: Vec<Vec<Seg>>,
    pixel: Vec2,
    budget: &mut Budget,
    mut redo: impl FnMut(usize, u32, &mut Budget) -> Result<Vec<Seg>, TraceError>,
) -> Result<(Vec<Vec<Seg>>, usize), TraceError> {
    let mut bad = offenders(&paths, pixel, budget)?;
    for attempt in 1..=PIXELS {
        if bad.is_empty() {
            break;
        }
        for &i in &bad {
            paths[i] = redo(i, attempt, budget)?;
        }
        bad = offenders(&paths, pixel, budget)?;
    }
    Ok((paths, bad.len()))
}

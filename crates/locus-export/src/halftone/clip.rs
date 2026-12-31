// SPDX-License-Identifier: AGPL-3.0-or-later

//! Cutting a clean region by straight lines, in proportion to its edges
//! (#1055). A region's outline already bounds it without overlaps, so a cut
//! needs only the crossings and, along the line, the stretches inside.
//! Anything unclear is `None`, for `boolean` to do.

use locus_geom::Vec2;
use locus_region::{Area, Edge, Loop, Seg};
use std::f64::consts::TAU;

/// Closer to the line than this is on it, mm.
const ON: f64 = 1e-7;

/// Keep what of `area` has `n · p >= c`, for each `(n, c)` in turn. A line
/// that can't be cut along is moved out by `nudge`, up to three times.
pub(super) fn keep(area: &Area, lines: &[(Vec2, f64)], nudge: f64) -> Option<Area> {
    let mut kept: Option<Area> = None;
    for &(n, c) in lines {
        let from = kept.as_ref().unwrap_or(area);
        let next = (0..4).find_map(|k| half(from, n, c - f64::from(k) * nudge))?;
        kept = Some(next);
    }
    kept
}

/// A run of an outline on the kept side, from where it comes in over the line
/// to where it goes out.
struct Chain {
    edges: Vec<Edge>,
    from: Vec2,
    to: Vec2,
}

/// Keep what of `area` has `n · p >= c`; `n` is a unit vector.
fn half(area: &Area, n: Vec2, c: f64) -> Option<Area> {
    let off = |p: Vec2| n.dot(p) - c;
    let mut loops = Vec::new();
    let mut chains: Vec<Chain> = Vec::new();
    // The pieces of one loop, and which side each is on.
    let mut pieces: Vec<(Edge, bool)> = Vec::new();
    for l in &area.loops {
        pieces.clear();
        let mut last = l.edges.last()?.seg.end();
        for e in &l.edges {
            let (a, b) = (e.seg.start(), e.seg.end());
            // Not a closed loop, or a corner on the line.
            let (fa, fb) = (off(a), off(b));
            if !(a.distance(last) < 1e-6 && fa.abs() > ON && fb.abs() > ON) {
                return None;
            }
            last = b;
            split(e, n, c, (fa, fb), &mut pieces)?;
        }
        if pieces.iter().all(|p| p.1) {
            loops.push(l.clone());
            continue;
        }
        let count = pieces.len();
        let starts = |i: usize| pieces[i].1 && !pieces[(i + count - 1) % count].1;
        let Some(first) = (0..count).find(|&i| starts(i)) else {
            continue;
        };
        let mut run: Vec<Edge> = Vec::new();
        for k in 0..=count {
            let (edge, inside) = pieces[(first + k) % count];
            if inside && k < count {
                run.push(edge);
            } else if let (Some(a), Some(b)) = (run.first(), run.last()) {
                let (from, to) = (a.seg.start(), b.seg.end());
                let edges = std::mem::take(&mut run);
                chains.push(Chain { edges, from, to });
            }
        }
    }
    // Along the line with the kept side on the left, the outline goes out,
    // then comes in, in turn.
    let along = Vec2::new(n.y, -n.x);
    let mut met: Vec<(f64, bool, usize)> = chains
        .iter()
        .enumerate()
        .flat_map(|(i, k)| [(along.dot(k.from), true, i), (along.dot(k.to), false, i)])
        .collect();
    met.sort_by(|a, b| a.0.total_cmp(&b.0));
    if met.windows(2).any(|w| w[1].0 - w[0].0 <= ON) {
        return None;
    }
    let mut next = vec![0; chains.len()];
    let (pairs, odd) = met.as_chunks::<2>();
    if !odd.is_empty() {
        return None;
    }
    for pair in pairs {
        match *pair {
            [(_, false, out), (_, true, back)] => next[out] = back,
            _ => return None,
        }
    }
    let mut used = vec![false; chains.len()];
    for start in 0..chains.len() {
        if used[start] {
            continue;
        }
        let mut edges = Vec::new();
        let mut i = start;
        while !used[i] {
            used[i] = true;
            edges.extend_from_slice(&chains[i].edges);
            let (a, b) = (chains[i].to, chains[next[i]].from);
            edges.push(Edge {
                seg: Seg::Line { a, b },
                source: 0,
            });
            i = next[i];
        }
        if i != start {
            return None;
        }
        loops.push(Loop { edges });
    }
    Some(Area { loops })
}

/// `e` cut where it crosses the line, each piece with its side. `ends` is how
/// far off the line its ends are. `None` where it only touches.
fn split(
    e: &Edge,
    n: Vec2,
    c: f64,
    (fa, fb): (f64, f64),
    out: &mut Vec<(Edge, bool)>,
) -> Option<()> {
    let off = |p: Vec2| n.dot(p) - c;
    let source = e.source;
    match e.seg {
        Seg::Line { a, b } => {
            if (fa > 0.0) == (fb > 0.0) {
                out.push((*e, fa > 0.0));
            } else {
                let p = a.lerp(b, fa / (fa - fb));
                let one = Seg::Line { a, b: p };
                let two = Seg::Line { a: p, b };
                out.push((Edge { seg: one, source }, fa > 0.0));
                out.push((Edge { seg: two, source }, fb > 0.0));
            }
        }
        Seg::Arc {
            center,
            radius,
            start,
            sweep,
        } => {
            let middle = off(center);
            if (middle.abs() - radius).abs() <= ON {
                return None;
            }
            let mut at = [1.0; 3];
            let mut found = 0;
            if middle.abs() < radius {
                let (towards, half) = (n.angle(), (-middle / radius).acos());
                for angle in [towards - half, towards + half] {
                    let turned = if sweep >= 0.0 {
                        (angle - start).rem_euclid(TAU)
                    } else {
                        (start - angle).rem_euclid(TAU)
                    };
                    if turned < sweep.abs() {
                        at[found] = turned / sweep.abs();
                        found += 1;
                    }
                }
            }
            if found == 0 {
                if (fa > 0.0) != (fb > 0.0) {
                    return None;
                }
                out.push((*e, fa > 0.0));
                return Some(());
            }
            at[..found].sort_by(f64::total_cmp);
            let mut from = 0.0;
            let mut side = fa > 0.0;
            for &t in &at[..=found] {
                let seg = e.seg.sub(from, t);
                if (off(seg.at(0.5)) > 0.0) != side {
                    return None;
                }
                out.push((Edge { seg, source }, side));
                side = !side;
                from = t;
            }
            if side == (fb > 0.0) {
                return None;
            }
        }
    }
    Some(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::super::tests::{rough, square_at};
    use super::*;
    use locus_region::{BoolOp, boolean};

    /// The lines of a box turned by `turn` about `mid`, and the same box as
    /// an area.
    fn boxed(mid: Vec2, turn: f64, (w, h): (f64, f64)) -> ([(Vec2, f64); 4], Area) {
        let x = Vec2::from_angle(turn);
        let y = x.perp();
        let lines = [
            (x, x.dot(mid) - w),
            (x * -1.0, -(x.dot(mid) + w)),
            (y, y.dot(mid) - h),
            (y * -1.0, -(y.dot(mid) + h)),
        ];
        let corner = |a: f64, b: f64| mid + x * (a * w) + y * (b * h);
        let corners = [
            corner(-1.0, -1.0),
            corner(1.0, -1.0),
            corner(1.0, 1.0),
            corner(-1.0, 1.0),
        ];
        let edges = (0..4)
            .map(|i| Edge {
                seg: Seg::Line {
                    a: corners[i],
                    b: corners[(i + 1) % 4],
                },
                source: 0,
            })
            .collect();
        let area = Area {
            loops: vec![Loop { edges }],
        };
        (lines, area)
    }

    fn circle(c: Vec2, r: f64, sweep: f64) -> Loop {
        let seg = Seg::Arc {
            center: c,
            radius: r,
            start: 0.3,
            sweep,
        };
        Loop {
            edges: vec![Edge { seg, source: 0 }],
        }
    }

    /// The same area, and the same inside and outside at many points, but
    /// for those within `slack` of a line.
    fn same(area: &Area, lines: &[(Vec2, f64)], window: &Area, slack: f64, what: &str) {
        let cut = keep(area, lines, 0.01).unwrap_or_else(|| panic!("unsure: {what}"));
        let whole = boolean(area, window, BoolOp::Intersect);
        let off = (cut.area() - whole.area()).abs();
        assert!(off <= 1e-6 + slack * 2000.0, "{what}: {off}");
        let mut k = 0.0_f64;
        for _ in 0..2000 {
            k += 1.0;
            let p = Vec2::new(
                (k * 0.754_877_666).fract() * 500.0 - 250.0,
                (k * 0.569_840_291).fract() * 500.0 - 250.0,
            );
            if lines
                .iter()
                .any(|(n, c)| (n.dot(p) - c).abs() <= slack + 1e-3)
            {
                continue;
            }
            assert_eq!(cut.contains(p), whole.contains(p), "{what} at {p:?}");
        }
    }

    #[test]
    fn a_clip_is_what_boolean_cuts() {
        for seed in 1..=4_u32 {
            let area = rough(u64::from(seed));
            for k in 0..12_u32 {
                let k = f64::from(k);
                let mid = Vec2::new(17.3 * k - 90.0, 61.0 - 11.7 * k);
                let turn = 0.37 * k + f64::from(seed);
                let (lines, window) = boxed(mid, turn, (15.0 + 9.0 * k, 110.0 - 7.0 * k));
                same(&area, &lines, &window, 0.0, &format!("{seed} {k}"));
            }
        }
    }

    #[test]
    fn a_clip_keeps_arcs() {
        let ring = Area {
            loops: vec![
                circle(Vec2::ZERO, 120.0, TAU),
                circle(Vec2::new(10.0, 5.0), 60.0, -TAU),
            ],
        };
        for k in 0..10_u32 {
            let k = f64::from(k);
            let (lines, window) = boxed(Vec2::new(23.0 * k - 100.0, 13.0), 0.21 * k, (41.0, 77.0));
            same(&ring, &lines, &window, 0.0, &format!("{k}"));
            let cut = keep(&ring, &lines, 0.01).unwrap();
            let arcs = cut.edges().filter(|e| e.seg.is_arc()).count();
            let whole = boolean(&ring, &window, BoolOp::Intersect);
            assert_eq!(arcs > 0, whole.edges().any(|e| e.seg.is_arc()), "{k}");
        }
    }

    #[test]
    fn edges_and_corners_on_a_line_are_cleared_by_a_nudge() {
        // A square with a square hole.
        let mut area = square_at(-100.0, -100.0, 200.0);
        let hole = square_at(-20.0, -20.0, 40.0).loops;
        area.loops.extend(hole.iter().map(Loop::reversed));
        // Along an outer side, along a hole's side, and through corners.
        for (mid, half) in [
            (Vec2::new(-50.0, 0.0), (50.0, 30.0)),
            (Vec2::new(50.0, 0.0), (30.0, 60.0)),
            (Vec2::new(60.0, 60.0), (40.0, 40.0)),
        ] {
            let (lines, window) = boxed(mid, 0.0, half);
            assert!(half_is_unsure(&area, &lines), "{mid:?}");
            same(&area, &lines, &window, 0.03, &format!("{mid:?}"));
        }
        // A round hole that only touches a line.
        let mut area = square_at(-100.0, -100.0, 200.0);
        area.loops.push(circle(Vec2::ZERO, 30.0, -TAU));
        let (lines, window) = boxed(Vec2::new(60.0, 0.0), 0.0, (30.0, 70.0));
        assert!(half_is_unsure(&area, &lines));
        same(&area, &lines, &window, 0.03, "touching");
    }

    /// Does one of the lines need a nudge?
    fn half_is_unsure(area: &Area, lines: &[(Vec2, f64)]) -> bool {
        lines.iter().any(|&(n, c)| half(area, n, c).is_none())
    }
}

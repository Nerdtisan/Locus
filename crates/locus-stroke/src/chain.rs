// SPDX-License-Identifier: AGPL-3.0-or-later

//! Joining curves into the paths a stroke follows (SPEC §4, #428, #579).
//!
//! One rule, used by the canvas, export, Machine preview, Expand, the Width
//! tool and **Whole chain** (ADR 0019, "Built in #579"):
//!
//! * Two curves join where an end of one meets an end of the other, within
//!   [`EXPORT_TOL`], and no third curve ends there.
//! * At a junction (three ends or more) every curve ends, with a cap.
//! * A curve closed on itself is a closed path, and no part of a junction.
//! * A path runs the way its first curve does; a closed one starts there.
//!
//! Which curves join never depends on the order they were drawn in.

use crate::same;
use locus_geom::{EXPORT_TOL, Vec2};
use locus_region::Seg;
use std::collections::HashMap;

/// Pieces joined end to end, in travel order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Chain {
    pub segs: Vec<Seg>,
    pub closed: bool,
}

/// One stroke's path: the curves it runs through, by index, each with
/// whether it is travelled backwards.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Walk {
    pub items: Vec<(usize, bool)>,
    pub closed: bool,
}

impl Walk {
    /// The walk's pieces, `items` being what was walked.
    #[must_use]
    pub fn chain(&self, items: &[Vec<Seg>]) -> Chain {
        let mut segs = Vec::new();
        for &(i, back) in &self.items {
            let Some(item) = items.get(i) else { continue };
            if back {
                segs.extend(item.iter().rev().map(Seg::reversed));
            } else {
                segs.extend_from_slice(item);
            }
        }
        Chain {
            segs,
            closed: self.closed,
        }
    }
}

/// Which point each end sits at: ends within [`EXPORT_TOL`] of each other
/// (directly or through others) share a number. Non-finite ends sit alone.
fn nodes(ends: &[Vec2]) -> Vec<usize> {
    fn root(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    let mut parent: Vec<usize> = (0..ends.len()).collect();
    // A cell of the tolerance, so a neighbour is at most one cell away.
    let cell = |v: f64| (v / EXPORT_TOL).floor() as i64;
    let mut grid: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
    for (i, p) in ends.iter().enumerate() {
        if !p.is_finite() {
            continue;
        }
        let (cx, cy) = (cell(p.x), cell(p.y));
        for dx in -1..=1 {
            for dy in -1..=1 {
                let k = (cx.saturating_add(dx), cy.saturating_add(dy));
                for &j in grid.get(&k).map_or(&[][..], Vec::as_slice) {
                    if ends[j].distance(*p) <= EXPORT_TOL {
                        let (a, b) = (root(&mut parent, i), root(&mut parent, j));
                        parent[a.max(b)] = a.min(b);
                    }
                }
            }
        }
        grid.entry((cx, cy)).or_default().push(i);
    }
    (0..ends.len()).map(|i| root(&mut parent, i)).collect()
}

/// Walks curves into strokes by the rule of this module. `ends` are each
/// curve's ends in its own direction, `None` for a curve closed on itself.
/// Every curve given counts towards a junction; `joins` says whether two
/// that meet alone are one stroke. The output follows the input's order.
#[must_use]
pub fn walk(ends: &[Option<(Vec2, Vec2)>], joins: impl Fn(usize, usize) -> bool) -> Vec<Walk> {
    // Ends are numbered 2i (start) and 2i + 1 (end).
    let points: Vec<Vec2> = ends
        .iter()
        .flat_map(|e| {
            let (a, b) =
                e.unwrap_or((Vec2::new(f64::NAN, f64::NAN), Vec2::new(f64::NAN, f64::NAN)));
            [a, b]
        })
        .collect();
    let node = nodes(&points);
    let mut here: HashMap<usize, Vec<usize>> = HashMap::new();
    for (k, n) in node.iter().enumerate() {
        if ends[k / 2].is_some() {
            here.entry(*n).or_default().push(k);
        }
    }
    // The end another curve joins at end `k`.
    let partner = |k: usize| -> Option<usize> {
        match here.get(&node[k]).map(Vec::as_slice) {
            Some(&[a, b]) => {
                let o = if a == k { b } else { a };
                (o / 2 != k / 2 && joins(k / 2, o / 2)).then_some(o)
            }
            _ => None,
        }
    };
    let mut used = vec![false; ends.len()];
    let mut out = Vec::new();
    for i in 0..ends.len() {
        if used[i] {
            continue;
        }
        used[i] = true;
        if ends[i].is_none() {
            out.push(Walk {
                items: vec![(i, false)],
                closed: true,
            });
            continue;
        }
        // From end `k`, the curves ahead; true when it comes back round.
        let mut grow = |mut k: usize| -> (Vec<(usize, bool)>, bool) {
            let mut v = Vec::new();
            while let Some(o) = partner(k) {
                if used[o / 2] {
                    return (v, true);
                }
                used[o / 2] = true;
                // Entered at its end: travelled backwards.
                v.push((o / 2, o % 2 == 1));
                k = o ^ 1;
            }
            (v, false)
        };
        let (ahead, closed) = grow(2 * i + 1);
        let mut items = if closed {
            Vec::new()
        } else {
            // Walked away from the start, so turned to travel towards it.
            let (mut v, _) = grow(2 * i);
            v.reverse();
            for (_, back) in &mut v {
                *back = !*back;
            }
            v
        };
        items.push((i, false));
        items.extend(ahead);
        out.push(Walk { items, closed });
    }
    out
}

/// The ends of a curve's pieces for [`walk`].
#[must_use]
pub fn ends(segs: &[Seg]) -> Option<(Vec2, Vec2)> {
    let (a, b) = (segs.first()?.start(), segs.last()?.end());
    (!same(a, b)).then_some((a, b))
}

/// Joins `items` (each a curve's pieces in travel order), all of one style,
/// into chains.
#[must_use]
pub fn chains(items: Vec<Vec<Seg>>) -> Vec<Chain> {
    let items: Vec<Vec<Seg>> = items.into_iter().filter(|s| !s.is_empty()).collect();
    let e: Vec<_> = items.iter().map(|s| ends(s)).collect();
    walk(&e, |_, _| true)
        .iter()
        .map(|w| w.chain(&items))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(a: (f64, f64), b: (f64, f64)) -> Vec<Seg> {
        vec![Seg::Line {
            a: Vec2::new(a.0, a.1),
            b: Vec2::new(b.0, b.1),
        }]
    }

    #[test]
    fn a_rectangle_of_four_lines_is_one_closed_chain() {
        let c = chains(vec![
            l((0.0, 0.0), (1.0, 0.0)),
            l((1.0, 1.0), (1.0, 0.0)),
            l((1.0, 1.0), (0.0, 1.0)),
            l((0.0, 0.0), (0.0, 1.0)),
        ]);
        assert_eq!(c.len(), 1);
        assert!(c[0].closed);
        assert_eq!(c[0].segs.len(), 4);
        for w in c[0].segs.windows(2) {
            assert!(same(w[0].end(), w[1].start()));
        }
    }

    #[test]
    fn a_branch_ends_every_chain() {
        // Three lines meeting at the origin: no joins there.
        let c = chains(vec![
            l((0.0, 0.0), (1.0, 0.0)),
            l((0.0, 0.0), (0.0, 1.0)),
            l((0.0, 0.0), (-1.0, 0.0)),
        ]);
        assert_eq!(c.len(), 3);
        assert!(c.iter().all(|c| !c.closed && c.segs.len() == 1));
    }

    #[test]
    fn an_open_polyline_joins_in_order() {
        let c = chains(vec![
            l((1.0, 0.0), (2.0, 0.0)),
            l((0.0, 0.0), (1.0, 0.0)),
            l((2.0, 0.0), (2.0, 1.0)),
        ]);
        assert_eq!(c.len(), 1);
        assert!(!c[0].closed);
        assert_eq!(c[0].segs.len(), 3);
    }

    fn permutations(n: usize) -> Vec<Vec<usize>> {
        if n == 0 {
            return vec![Vec::new()];
        }
        let mut out = Vec::new();
        for p in permutations(n - 1) {
            for at in 0..n {
                let mut q = p.clone();
                q.insert(at, n - 1);
                out.push(q);
            }
        }
        out
    }

    /// The curves each walk runs through, as sorted sets of `p`'s numbers.
    fn sets(items: &[Vec<Seg>], p: &[usize]) -> Vec<Vec<usize>> {
        let e: Vec<_> = p.iter().map(|&i| ends(&items[i])).collect();
        let w = walk(&e, |_, _| true);
        assert!(w.iter().all(|w| !w.closed));
        let mut v: Vec<Vec<usize>> = w
            .iter()
            .map(|w| {
                let mut s: Vec<usize> = w.items.iter().map(|&(i, _)| p[i]).collect();
                s.sort_unstable();
                s
            })
            .collect();
        v.sort();
        v
    }

    /// T, Y and X junctions and a loop with a tail: the same curves join
    /// whatever the drawing order (#579).
    #[test]
    fn junctions_never_depend_on_the_drawing_order() {
        let o = (0.0, 0.0);
        let arc = vec![Seg::Arc {
            center: Vec2::new(2.0, 1.0),
            radius: 1.0,
            start: -core::f64::consts::FRAC_PI_2,
            sweep: core::f64::consts::PI,
        }];
        let t = vec![l((-1.0, 0.0), o), l(o, (1.0, 0.0)), l(o, (0.0, -1.0))];
        let y = vec![
            l(o, (0.0, 1.0)),
            l((0.0, 1.0), (-1.0, 2.0)),
            l((-1.0, 2.0), (-1.0, 3.0)),
            l((0.0, 1.0), (1.0, 2.0)),
            l((1.0, 3.0), (1.0, 2.0)),
        ];
        let x = vec![
            l((-1.0, 0.0), o),
            l(o, (1.0, 0.0)),
            l(o, (0.0, -1.0)),
            l((0.0, 1.0), o),
        ];
        let tail = vec![
            l(o, (2.0, 0.0)),
            arc,
            l((2.0, 2.0), (0.0, 2.0)),
            l((0.0, 2.0), o),
            l(o, (-3.0, 0.0)),
        ];
        for (items, want) in [(t, 3), (y, 3), (x, 4), (tail, 2)] {
            let drawn: Vec<usize> = (0..items.len()).collect();
            let first = sets(&items, &drawn);
            assert_eq!(first.len(), want);
            for p in permutations(items.len()) {
                assert_eq!(sets(&items, &p), first, "{p:?}");
            }
        }
    }

    /// Ends a rounding apart join wherever they sit: the old grid split
    /// them when they fell either side of a cell's edge.
    #[test]
    fn ends_a_rounding_apart_join_anywhere() {
        for k in 0..40 {
            let x = 1.0 + f64::from(k) * 1.25e-4;
            let c = chains(vec![
                l((0.0, 0.0), (x - 4e-13, 0.0)),
                l((x + 4e-13, 0.0), (5.0, 1.0)),
            ]);
            assert_eq!(c.len(), 1, "{x}");
        }
        // Further apart than the tolerance: two strokes.
        let c = chains(vec![l((0.0, 0.0), (1.0, 0.0)), l((1.002, 0.0), (5.0, 1.0))]);
        assert_eq!(c.len(), 2);
    }

    /// A chain runs as its first curve does, wherever in it that curve is.
    #[test]
    fn a_chain_runs_as_its_first_curve() {
        let c = chains(vec![
            l((2.0, 0.0), (1.0, 0.0)),
            l((0.0, 0.0), (1.0, 0.0)),
            l((2.0, 0.0), (3.0, 1.0)),
        ]);
        assert_eq!(c.len(), 1);
        assert!(same(c[0].segs[0].start(), Vec2::new(3.0, 1.0)));
    }

    #[test]
    fn hostile_ends_do_not_panic() {
        let bad = [f64::NAN, f64::INFINITY, 1e300, -1e300, 0.0];
        for a in bad {
            for b in bad {
                let w = walk(
                    &[
                        Some((Vec2::new(a, b), Vec2::new(b, a))),
                        Some((Vec2::new(b, b), Vec2::new(a, a))),
                        None,
                    ],
                    |_, _| true,
                );
                let n: usize = w.iter().map(|w| w.items.len()).sum();
                assert_eq!(n, 3);
            }
        }
    }
}

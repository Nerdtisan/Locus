// SPDX-License-Identifier: AGPL-3.0-or-later

//! Filled polygons as triangles for the canvas (#431): a sweep over the
//! vertices' heights, non-zero winding, no boolean. Where edges cross inside
//! a step the fill is approximate there, as the canvas's other meshes are.

use locus_geom::Vec2;
use std::collections::{BTreeMap, BTreeSet};

/// An edge going up, with its direction in the polygon.
#[derive(Clone, Copy)]
struct Up {
    a: Vec2,
    b: Vec2,
    winding: i32,
}

impl Up {
    fn x(&self, y: f64) -> f64 {
        let t = ((y - self.a.y) / (self.b.y - self.a.y)).clamp(0.0, 1.0);
        self.a.x + (self.b.x - self.a.x) * t
    }
}

/// Triangles covering the closed polygons `polys`, filled non-zero.
pub(crate) fn triangles(polys: &[Vec<Vec2>], out: &mut Vec<[Vec2; 3]>) {
    let mut edges: Vec<Up> = Vec::new();
    for p in polys {
        for (i, a) in p.iter().enumerate() {
            let b = p[(i + 1) % p.len()];
            if !(a.is_finite() && b.is_finite()) || a.y == b.y {
                continue;
            }
            edges.push(if a.y < b.y {
                Up {
                    a: *a,
                    b,
                    winding: 1,
                }
            } else {
                Up {
                    a: b,
                    b: *a,
                    winding: -1,
                }
            });
        }
    }
    edges.sort_by(|p, q| p.a.y.total_cmp(&q.a.y));
    let mut ys: Vec<f64> = edges.iter().flat_map(|e| [e.a.y, e.b.y]).collect();
    ys.sort_by(f64::total_cmp);
    ys.dedup();
    let mut next = 0;
    let mut active: BTreeSet<usize> = BTreeSet::new();
    // Spans open since a height: (left edge, right edge) → from.
    let mut open: BTreeMap<(usize, usize), f64> = BTreeMap::new();
    let quad = |l: usize, r: usize, y0: f64, y1: f64, out: &mut Vec<[Vec2; 3]>| {
        let at = |e: usize, y: f64| Vec2::new(edges[e].x(y), y);
        let (a, b, c, d) = (at(l, y0), at(r, y0), at(r, y1), at(l, y1));
        if a.x != b.x {
            out.push([a, b, c]);
        }
        if c.x != d.x {
            out.push([a, c, d]);
        }
    };
    for w in ys.windows(2) {
        let (y0, y1) = (w[0], w[1]);
        while next < edges.len() && edges[next].a.y <= y0 {
            active.insert(next);
            next += 1;
        }
        active.retain(|e| edges[*e].b.y > y0);
        let mid = y0.midpoint(y1);
        let mut row: Vec<(f64, usize)> = active.iter().map(|e| (edges[*e].x(mid), *e)).collect();
        row.sort_by(|p, q| p.0.total_cmp(&q.0).then(p.1.cmp(&q.1)));
        let mut spans: BTreeSet<(usize, usize)> = BTreeSet::new();
        let (mut wind, mut left) = (0, 0);
        for (_, e) in row {
            let was = wind;
            wind += edges[e].winding;
            if was == 0 && wind != 0 {
                left = e;
            } else if was != 0 && wind == 0 {
                spans.insert((left, e));
            }
        }
        // A span ends where its pair of edges does.
        open.retain(|&(l, r), from| {
            let on = spans.contains(&(l, r));
            if !on {
                quad(l, r, *from, y0, out);
            }
            on
        });
        for s in spans {
            open.entry(s).or_insert(y0);
        }
    }
    if let Some(top) = ys.last() {
        for ((l, r), from) in open {
            quad(l, r, from, *top, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(t: &[[Vec2; 3]]) -> f64 {
        t.iter()
            .map(|t| ((t[1] - t[0]).cross(t[2] - t[0]) / 2.0).abs())
            .sum()
    }

    fn poly(p: &[(f64, f64)]) -> Vec<Vec2> {
        p.iter().map(|&(x, y)| Vec2::new(x, y)).collect()
    }

    #[test]
    fn fills_shapes_and_leaves_holes() {
        let mut out = Vec::new();
        triangles(
            &[poly(&[(0.0, 0.0), (4.0, 0.0), (4.0, 4.0), (0.0, 4.0)])],
            &mut out,
        );
        assert!((area(&out) - 16.0).abs() < 1e-9);
        assert_eq!(out.len(), 2, "merged");
        // A clockwise hole.
        out.clear();
        triangles(
            &[
                poly(&[(0.0, 0.0), (4.0, 0.0), (4.0, 4.0), (0.0, 4.0)]),
                poly(&[(1.0, 1.0), (1.0, 3.0), (3.0, 3.0), (3.0, 1.0)]),
            ],
            &mut out,
        );
        assert!((area(&out) - 12.0).abs() < 1e-9);
        // Not convex.
        out.clear();
        triangles(
            &[poly(&[(0.0, 0.0), (6.0, 1.0), (0.0, 2.0), (3.0, 1.0)])],
            &mut out,
        );
        assert!((area(&out) - 3.0).abs() < 1e-9);
    }

    #[test]
    fn nothing_to_fill_is_nothing() {
        let mut out = Vec::new();
        triangles(
            &[
                Vec::new(),
                poly(&[(0.0, 0.0)]),
                poly(&[(0.0, 0.0), (f64::NAN, 1.0)]),
            ],
            &mut out,
        );
        assert!(out.is_empty());
    }
}

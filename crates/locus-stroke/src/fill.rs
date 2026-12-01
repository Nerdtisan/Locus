// SPDX-License-Identifier: AGPL-3.0-or-later

//! Areas as triangles for the canvas (#431, #600): a sweep over the heights
//! of directed edges, non-zero winding, each point covered once. Between
//! events a span of the area is one trapezoid, so every seam inside the area
//! is horizontal: both sides of a seam have the same height, and a GPU
//! leaves neither a gap nor a double pixel along it.

use locus_geom::Vec2;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Vertices lie on this grid (about 1e-6 mm), so that shared ones are equal.
const GRID: f64 = 1_048_576.0;

/// Closer than this is the same place across a row, mm.
const TIE: f64 = 4.0 / GRID;

/// A gap this narrow is filled, mm: pieces that meet at a bend too slight to
/// be a corner leave one, far under a pixel at any zoom.
const SLIT: f64 = 1e-4;

fn snap(p: Vec2) -> Vec2 {
    // `+ 0.0`: no negative zero, so equal numbers sort as equal.
    let r = |v: f64| (v * GRID).round() / GRID + 0.0;
    Vec2::new(r(p.x), r(p.y))
}

/// An edge going up, with its direction in the area's boundary.
#[derive(Clone, Copy)]
struct Up {
    a: Vec2,
    b: Vec2,
    /// 0 once cancelled by the edge running back along it.
    winding: i32,
}

impl Up {
    fn x(&self, y: f64) -> f64 {
        if y >= self.b.y {
            return self.b.x;
        }
        if y <= self.a.y {
            return self.a.x;
        }
        self.a.x + (self.b.x - self.a.x) * ((y - self.a.y) / (self.b.y - self.a.y))
    }
}

/// Directed edges of closed loops; a horizontal edge needs no entry.
#[derive(Default)]
struct Edges(Vec<Up>);

impl Edges {
    fn push(&mut self, a: Vec2, b: Vec2) {
        if a.y == b.y {
            return;
        }
        let (a, b, winding) = if a.y < b.y { (a, b, 1) } else { (b, a, -1) };
        // Neighbouring triangles share an edge, one way each: neither is on
        // the boundary. Those further back cancel in the sweep.
        let back = self.0.len().saturating_sub(9);
        if let Some(e) = self.0[back..]
            .iter_mut()
            .find(|e| e.winding == -winding && e.a == a && e.b == b)
        {
            e.winding = 0;
        } else {
            self.0.push(Up { a, b, winding });
        }
    }

    fn triangle(&mut self, t: &[Vec2; 3]) {
        if !t.iter().all(|p| p.is_finite()) {
            return;
        }
        let [a, b, c] = t.map(snap);
        let turn = (b - a).cross(c - a);
        let (b, c) = if turn < 0.0 { (c, b) } else { (b, c) };
        if turn != 0.0 {
            self.push(a, b);
            self.push(b, c);
            self.push(c, a);
        }
    }
}

/// Triangles covering the closed polygons `polys`, filled non-zero.
pub(crate) fn triangles(polys: &[Vec<Vec2>], out: &mut Vec<[Vec2; 3]>) {
    let mut edges = Edges::default();
    for p in polys {
        let p: Vec<Vec2> = p
            .iter()
            .filter(|q| q.is_finite())
            .map(|q| snap(*q))
            .collect();
        for (i, a) in p.iter().enumerate() {
            edges.push(*a, p[(i + 1) % p.len()]);
        }
    }
    // Over the bound: no fill, and export reports the stroke.
    if let Some(t) = sweep(edges) {
        out.extend(t);
    }
}

/// Replaces the triangles from `start` on with ones covering the same area,
/// each point once.
pub(crate) fn once(out: &mut Vec<[Vec2; 3]>, start: usize) {
    let mut edges = Edges::default();
    for t in &out[start..] {
        edges.triangle(t);
    }
    // Over the bound the area stays right, if covered more than once.
    if let Some(t) = sweep(edges) {
        out.truncate(start);
        out.extend(t);
    }
}

/// Two neighbouring ribs of a strip as triangles, `l` on one side and `r` on
/// the other. Where the ribs cross (a side runs backwards inside a tight
/// bend), the two lobes; a plain quad's triangles would cover each other and
/// more than the strip.
pub(crate) fn strip((l0, r0): (Vec2, Vec2), (l1, r1): (Vec2, Vec2), out: &mut Vec<[Vec2; 3]>) {
    let turn = |a: Vec2, b: Vec2, c: Vec2| (b - a).cross(c - a);
    let (u, v) = (turn(l0, r0, l1), turn(l0, r0, r1));
    let (s, t) = (turn(l1, r1, l0), turn(l1, r1, r0));
    if u * v < 0.0 && s * t < 0.0 {
        let x = l0 + (r0 - l0) * (s / (s - t));
        out.push([x, r0, r1]);
        out.push([x, l1, l0]);
    } else if v * turn(l0, r1, l1) >= 0.0 {
        out.push([l0, r0, r1]);
        out.push([l0, r1, l1]);
    } else {
        // Not convex: only the other diagonal lies inside.
        out.push([r0, r1, l1]);
        out.push([r0, l1, l0]);
    }
}

/// Where two neighbours of the row cross, in heap order.
#[derive(Clone, Copy)]
struct Cross {
    y: f64,
    left: usize,
    right: usize,
}

impl PartialEq for Cross {
    fn eq(&self, o: &Self) -> bool {
        self.cmp(o).is_eq()
    }
}
impl Eq for Cross {}
impl PartialOrd for Cross {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Cross {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        self.y
            .total_cmp(&o.y)
            .then(self.left.cmp(&o.left))
            .then(self.right.cmp(&o.right))
    }
}

/// The sweep's row: the edges it cuts, left to right.
struct Row {
    edges: Vec<Up>,
    /// Where the row is.
    y: f64,
    active: Vec<usize>,
    /// Per edge: the winding on its right.
    after: Vec<i32>,
    /// Per edge: is the area on its right filled? A gap of rounding alone,
    /// between pieces that share a side, is.
    filled: Vec<bool>,
    /// Per edge that starts a span: the span's right edge and the height it
    /// is open from.
    open: Vec<Option<(usize, f64)>>,
    crossings: BinaryHeap<Reverse<Cross>>,
    out: Vec<[Vec2; 3]>,
    /// Scratch, kept so that an event allocates nothing.
    old: Vec<usize>,
    spans: Vec<(usize, usize)>,
    gone: Vec<usize>,
}

impl Row {
    /// Does `l`, left of `r` now, end up right of it?
    fn swaps(&self, l: usize, r: usize) -> bool {
        let (l, r) = (&self.edges[l], &self.edges[r]);
        let end = l.b.y.min(r.b.y);
        l.x(end) > r.x(end)
    }

    /// Notes where the neighbours at `i` and `i + 1` cross.
    fn note(&mut self, i: usize) {
        let (Some(&left), Some(&right)) = (self.active.get(i), self.active.get(i + 1)) else {
            return;
        };
        if !self.swaps(left, right) {
            return;
        }
        let (l, r) = (&self.edges[left], &self.edges[right]);
        let end = l.b.y.min(r.b.y);
        let (d0, d1) = (r.x(self.y) - l.x(self.y), l.x(end) - r.x(end));
        let y = if d0 > 0.0 {
            (self.y + (end - self.y) * (d0 / (d0 + d1))).clamp(self.y, end)
        } else {
            self.y
        };
        self.crossings.push(Reverse(Cross { y, left, right }));
    }

    /// Where edge `e` is in the row.
    fn find(&self, e: usize) -> Option<usize> {
        let x = self.edges[e].x(self.y);
        let k = self
            .active
            .partition_point(|o| self.edges[*o].x(self.y) < x - TIE);
        // Rows are in order to within rounding.
        let near = self.active[k..].iter().take(16).position(|o| *o == e);
        near.map(|i| i + k)
            .or_else(|| self.active.iter().position(|o| *o == e))
    }

    /// Where an edge that starts at the row goes.
    fn slot(&self, e: usize) -> usize {
        let up = &self.edges[e];
        let mut k = self
            .active
            .partition_point(|o| self.edges[*o].x(self.y) < up.a.x - TIE);
        while let Some(o) = self.active.get(k) {
            let o = &self.edges[*o];
            if o.x(self.y) > up.a.x + TIE {
                break;
            }
            let end = o.b.y.min(up.b.y);
            if o.x(end) > up.x(end) {
                break;
            }
            k += 1;
        }
        k
    }

    /// The winding left of place `i`.
    fn before(&self, i: usize) -> i32 {
        match i.checked_sub(1).and_then(|k| self.active.get(k)) {
            Some(e) => self.after[*e],
            None => 0,
        }
    }

    /// `lo..hi` grown to whole spans, with those that touch them.
    fn whole(&self, mut lo: usize, mut hi: usize) -> (usize, usize) {
        let inside = |i: usize| {
            let Some(l) = i.checked_sub(1).and_then(|k| self.active.get(k)) else {
                return false;
            };
            // Or where a gap may open as a slit.
            let near = |r: &usize| self.edges[*r].x(self.y) - self.edges[*l].x(self.y) <= SLIT;
            self.filled[*l] || self.active.get(i).is_some_and(near)
        };
        while inside(lo) {
            lo -= 1;
        }
        while inside(hi) {
            hi += 1;
        }
        (lo, hi)
    }

    /// Are the neighbours `l` and `r` the same line to within rounding?
    fn touch(&self, l: usize, r: usize) -> bool {
        let (l, r) = (&self.edges[l], &self.edges[r]);
        let end = l.b.y.min(r.b.y);
        r.x(self.y) - l.x(self.y) <= SLIT && r.x(end) - l.x(end) <= SLIT
    }

    fn emit(&mut self, l: usize, r: usize, from: f64) {
        let y = self.y;
        if y <= from {
            return;
        }
        let at = |e: usize, y: f64| Vec2::new(self.edges[e].x(y), y);
        let (a, b, c, d) = (at(l, from), at(r, from), at(r, y), at(l, y));
        // Edges out of order by rounding alone enclose nothing.
        if b.x > a.x {
            self.out.push([a, b, c]);
        }
        if c.x > d.x {
            self.out.push([a, c, d]);
        }
    }

    /// Applies `change` to the places `lo..hi`, outside which the area stays
    /// as it is.
    fn change(&mut self, lo: usize, hi: usize, change: impl FnOnce(&mut Self)) {
        let (lo, hi) = self.whole(lo, hi);
        let (mut old, mut spans) = (
            core::mem::take(&mut self.old),
            core::mem::take(&mut self.spans),
        );
        old.clear();
        spans.clear();
        let here = self.active[lo..hi].iter().copied();
        old.extend(here.filter(|e| self.open[*e].is_some()));
        let n = self.active.len();
        change(self);
        let hi = (hi + self.active.len()).saturating_sub(n);
        let mut wind = self.before(lo);
        let mut left = None;
        for i in lo..hi {
            let e = self.active[i];
            let was = wind;
            wind += self.edges[e].winding;
            self.after[e] = wind;
            self.filled[e] =
                wind != 0 || (was != 0 && i + 1 < hi && self.touch(e, self.active[i + 1]));
            match left {
                None if self.filled[e] => left = Some(e),
                Some(l) if !self.filled[e] => {
                    spans.push((l, e));
                    left = None;
                }
                _ => {}
            }
        }
        for &e in &old {
            // `spans` holds no edge twice, and few of them.
            if let Some((r, from)) = self.open[e]
                && !spans.contains(&(e, r))
            {
                self.open[e] = None;
                self.emit(e, r, from);
            }
        }
        for &(l, r) in &spans {
            if self.open[l].is_none() {
                self.open[l] = Some((r, self.y));
            }
        }
        for i in lo.saturating_sub(1)..hi {
            self.note(i);
        }
        (self.old, self.spans) = (old, spans);
    }

    fn cross(&mut self, c: Cross) {
        self.y = self.y.max(c.y);
        // Still neighbours, and not yet swapped?
        let Some(i) = self.find(c.left) else { return };
        if self.active.get(i + 1) == Some(&c.right) && self.swaps(c.left, c.right) {
            self.change(i, i + 2, |row| row.active.swap(i, i + 1));
        }
    }

    /// The edges that end and start at height `y`.
    fn vertices(&mut self, y: f64, ends: &[usize], starts: core::ops::Range<usize>) {
        self.y = y;
        let (mut lo, mut hi) = (usize::MAX, 0);
        let mut gone = core::mem::take(&mut self.gone);
        gone.clear();
        for e in ends {
            if let Some(i) = self.find(*e) {
                gone.push(i);
                lo = lo.min(i);
                hi = hi.max(i + 1);
            }
        }
        for e in starts.clone() {
            let i = self.slot(e);
            lo = lo.min(i);
            hi = hi.max(i);
        }
        if lo > hi {
            return;
        }
        gone.sort_unstable();
        let keep = self.active.len() - hi;
        self.change(lo, hi, |row| {
            for i in gone.iter().rev() {
                row.active.remove(*i);
            }
            for e in starts {
                // Within the places this change covers.
                let top = row.active.len().saturating_sub(keep).max(lo);
                let i = row.slot(e).clamp(lo, top);
                row.active.insert(i, e);
            }
        });
        self.gone = gone;
    }
}

/// The area the edges wind round, as triangles; `None` when they cross each
/// other too often to be worth it.
fn sweep(edges: Edges) -> Option<Vec<[Vec2; 3]>> {
    let mut edges = edges.0;
    edges.retain(|e| e.winding != 0);
    edges.sort_unstable_by(|p, q| p.a.y.total_cmp(&q.a.y).then(p.a.x.total_cmp(&q.a.x)));
    let n = edges.len();
    let mut ends: Vec<usize> = (0..n).collect();
    ends.sort_by(|p, q| edges[*p].b.y.total_cmp(&edges[*q].b.y));
    let mut row = Row {
        edges,
        y: f64::NEG_INFINITY,
        active: Vec::new(),
        after: vec![0; n],
        filled: vec![false; n],
        open: vec![None; n],
        crossings: BinaryHeap::new(),
        out: Vec::with_capacity(2 * n),
        old: Vec::new(),
        spans: Vec::new(),
        gone: Vec::new(),
    };
    let mut budget = 10_000 + 60 * n;
    let (mut i, mut k) = (0, 0);
    while k < n {
        let end = row.edges[ends[k]].b.y;
        let y = row.edges.get(i).map_or(end, |e| e.a.y.min(end));
        while let Some(Reverse(c)) = row.crossings.peek().copied()
            && c.y <= y
        {
            budget = budget.checked_sub(1)?;
            row.crossings.pop();
            row.cross(c);
        }
        let (i0, k0) = (i, k);
        while row.edges.get(i).is_some_and(|e| e.a.y == y) {
            i += 1;
        }
        while k < n && row.edges[ends[k]].b.y == y {
            k += 1;
        }
        row.vertices(y, &ends[k0..k], i0..i);
    }
    Some(row.out)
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

    fn inside(t: &[Vec2; 3], p: Vec2, by: f64) -> bool {
        let d = [0, 1, 2].map(|k| {
            let e = t[(k + 1) % 3] - t[k];
            e.cross(p - t[k]) / e.length().max(1e-12)
        });
        d.iter().all(|d| *d > by) || d.iter().all(|d| *d < -by)
    }

    use proptest::prelude::*;

    fn point() -> impl Strategy<Value = Vec2> {
        // On a coarse grid edges overlap, touch and meet in one point.
        prop_oneof![
            (0.0..10.0f64, 0.0..10.0f64).prop_map(|(x, y)| Vec2::new(x, y)),
            (0..6i32, 0..6i32).prop_map(|(x, y)| Vec2::new(f64::from(x) * 2.0, f64::from(y) * 2.0)),
        ]
    }

    proptest! {
        /// #600: whatever the triangles do, the result covers what they
        /// cover, each point once.
        #[test]
        fn covers_the_same_once(
            t in proptest::collection::vec((point(), point(), point()), 1..14),
        ) {
            let tris: Vec<[Vec2; 3]> = t.into_iter().map(|(a, b, c)| [a, b, c]).collect();
            let mut out = tris.clone();
            once(&mut out, 0);
            for i in 0..60 {
                for j in 0..60 {
                    let p = Vec2::new(f64::from(i) * 0.173 + 0.0137, f64::from(j) * 0.171 + 0.0093);
                    // Clear of every edge: slits are filled.
                    let near = tris.iter().any(|t| inside(t, p, -2e-4) != inside(t, p, 2e-4));
                    if near {
                        continue;
                    }
                    let was = tris.iter().any(|t| inside(t, p, 0.0));
                    let n = out.iter().filter(|t| inside(t, p, 1e-6)).count();
                    prop_assert!(n <= 1, "{n} times at {p:?}");
                    if n == 0 {
                        let on = out.iter().any(|t| inside(t, p, -2e-5));
                        prop_assert_eq!(was, on && was, "{:?}", p);
                    } else {
                        prop_assert!(was, "extra at {p:?}");
                    }
                }
            }
        }
    }
}

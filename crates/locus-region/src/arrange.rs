// SPDX-License-Identifier: AGPL-3.0-or-later

//! The planar arrangement (ADR 0008): every piece split at every crossing,
//! tangency, T-junction and overlap end, vertices snapped within
//! [`SNAP`], coincident pieces kept once. Region detection traces its faces;
//! booleans classify its edges.

use crate::seg::{Edge, Seg};
use core::f64::consts::{PI, TAU};
use locus_geom::{Aabb, SOLVER_TOL, Vec2};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// A small multiplicative hasher for the arrangement's integer keys (grid
/// cells and vertex pairs). std's SipHash made hashing most of the cost of
/// splitting a 32 000-piece trace (#512). Keys come from geometry, which a
/// crafted file controls, so collisions can only make a hostile file slow,
/// never wrong; the work stays bounded by the entity limits (§6.2.1).
#[derive(Default, Clone, Copy)]
struct Fx(u64);

impl Fx {
    fn add(&mut self, w: u64) {
        self.0 = (self.0.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for Fx {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.add(u64::from(*b));
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.add(n);
    }
    fn write_i64(&mut self, n: i64) {
        self.add(n.cast_unsigned());
    }
    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }
}

type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<Fx>>;

/// Vertex snapping and on-curve tolerance (SPEC §4 solver tolerance): points
/// the solver made coincident are equal only to this.
pub const SNAP: f64 = SOLVER_TOL;

/// Curves farther apart than this cannot affect each other's areas, so
/// they may be searched apart (ADR 0025). Vertices snap within [`SNAP`];
/// the rest is margin.
pub(crate) const REACH: f64 = 32.0 * SNAP;

/// Which entities come within [`REACH`] of each other: a union-find over
/// sources, filled by the arrangement's own sweep.
pub(crate) struct Groups {
    /// Each source once, ascending.
    pub sources: Vec<u64>,
    parent: Vec<usize>,
}

impl Groups {
    pub fn new(input: &[Edge]) -> Self {
        let mut sources: Vec<u64> = input.iter().map(|e| e.source).collect();
        sources.sort_unstable();
        sources.dedup();
        let parent = (0..sources.len()).collect();
        Self { sources, parent }
    }

    fn index(&self, source: u64) -> usize {
        self.sources.binary_search(&source).unwrap_or(0)
    }

    /// The representative of the source at `x`.
    pub fn root(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }

    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.root(a), self.root(b));
        self.parent[a] = b;
    }
}

/// Whether two pieces come within [`REACH`] of each other. The closest
/// points of two lines or arcs that don't cross are an end of one, or lie on
/// the line through a centre.
pub(crate) fn near(a: &Seg, b: &Seg) -> bool {
    let within = |s: &Seg, q: Vec2| s.distance(q) <= REACH;
    if within(a, b.start())
        || within(a, b.end())
        || within(b, a.start())
        || within(b, a.end())
        || !crossings(a, b).is_empty()
    {
        return true;
    }
    match (*a, *b) {
        (Seg::Line { .. }, Seg::Line { .. }) => false,
        (Seg::Line { a: p, b: q }, Seg::Arc { center, .. }) => foot_within(p, q, center, b, a),
        (Seg::Arc { center, .. }, Seg::Line { a: p, b: q }) => foot_within(p, q, center, a, b),
        (
            Seg::Arc {
                center: c0,
                radius: r0,
                ..
            },
            Seg::Arc { center: c1, .. },
        ) => (c1 - c0).normalized(0.0).is_some_and(|u| {
            [c0 + u * r0, c0 - u * r0]
                .iter()
                .any(|&q| within(a, q) && within(b, q))
        }),
    }
}

/// Does `arc` pass within [`REACH`] of `line` (from `p` to `q`) at the point
/// of the line nearest the arc's centre?
fn foot_within(p: Vec2, q: Vec2, center: Vec2, arc: &Seg, line: &Seg) -> bool {
    (q - p).normalized(0.0).is_some_and(|u| {
        let foot = p + u * (center - p).dot(u);
        line.distance(foot) <= REACH && arc.distance(foot) <= REACH
    })
}

/// An edge of the arrangement, from vertex `v0` to `v1`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct GEdge {
    pub edge: Edge,
    pub v0: usize,
    pub v1: usize,
}

#[derive(Debug, Default)]
pub(crate) struct Arrangement {
    pub verts: Vec<Vec2>,
    pub edges: Vec<GEdge>,
}

/// Snapping vertex pool on a uniform grid.
struct Pool {
    pts: Vec<Vec2>,
    grid: FxMap<(i64, i64), Vec<usize>>,
    /// The vertex each is one with ([`Pool::join`]).
    root: Vec<usize>,
}

impl Pool {
    const CELL: f64 = SNAP * 4.0;

    fn key(q: Vec2) -> (i64, i64) {
        // Saturating casts: callers only pass finite, bounded coordinates.
        (
            (q.x / Self::CELL).floor() as i64,
            (q.y / Self::CELL).floor() as i64,
        )
    }

    fn get(&mut self, q: Vec2) -> usize {
        let (kx, ky) = Self::key(q);
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(ids) = self.grid.get(&(kx + dx, ky + dy))
                    && let Some(&i) = ids.iter().find(|&&i| self.pts[i].distance(q) <= SNAP)
                {
                    return self.find(i);
                }
            }
        }
        self.pts.push(q);
        let i = self.pts.len() - 1;
        self.root.push(i);
        self.grid.entry((kx, ky)).or_default().push(i);
        i
    }

    fn find(&self, mut i: usize) -> usize {
        while self.root[i] != i {
            i = self.root[i];
        }
        i
    }

    /// Makes two points one vertex.
    fn join(&mut self, p: Vec2, q: Vec2) {
        let (a, b) = (self.get(p), self.get(q));
        self.root[a.max(b)] = a.min(b);
    }
}

/// The edges long enough to arrange, and the two ends of each one dropped.
/// Pieces up to SNAP long are dropped, but their ends stay one vertex: two
/// of them in a row would otherwise leave a gap of two SNAPs, which opens
/// the loop, and it is lost (#431). A run of them that is longer together is
/// one line.
pub(crate) fn arrangeable(input: &[Edge]) -> (Vec<Edge>, Vec<(Vec2, Vec2)>) {
    let mut out: Vec<Edge> = Vec::with_capacity(input.len());
    let mut dropped = Vec::new();
    let mut run: Option<Edge> = None;
    let ends = |e: &Edge| (e.seg.start(), e.seg.end());
    for e in input.iter().filter(|e| finite(&e.seg)) {
        let short = e.seg.length() <= SNAP;
        // Does it go on from the run?
        let (joined, from) = match &run {
            Some(r) if r.seg.end().distance(e.seg.start()) <= SNAP => (true, r.seg.start()),
            _ => (false, e.seg.start()),
        };
        if !(short && joined) {
            dropped.extend(run.take().as_ref().map(ends));
        }
        if !short {
            out.push(*e);
            continue;
        }
        let line = Edge {
            seg: Seg::Line {
                a: from,
                b: e.seg.end(),
            },
            source: e.source,
        };
        if line.seg.length() > SNAP {
            out.push(line);
            run = None;
        } else {
            run = Some(line);
        }
    }
    dropped.extend(run.as_ref().map(ends));
    (out, dropped)
}

fn line_circle(a: Vec2, b: Vec2, c: Vec2, r: f64) -> Vec<Vec2> {
    let Some(u) = (b - a).normalized(0.0) else {
        return Vec::new();
    };
    let foot = a + u * (c - a).dot(u);
    let h = c.distance(foot);
    if h > r + SNAP {
        Vec::new()
    } else {
        // Two crossings are one only when they coincide (see circle_circle).
        let k2 = (r - h) * (r + h);
        if k2 <= SNAP * SNAP {
            return vec![foot];
        }
        let k = k2.sqrt();
        vec![foot - u * k, foot + u * k]
    }
}

fn circle_circle(c0: Vec2, r0: f64, c1: Vec2, r1: f64) -> Vec<Vec2> {
    // From the smaller circle: a flat arc's centre can be 10^5 mm off, and
    // what is measured from there is out by more than SNAP. Squares are
    // factored for the same reason: their difference loses every digit, and
    // a real crossing is missed (#431).
    let (c0, r0, c1, r1) = if r1 < r0 {
        (c1, r1, c0, r0)
    } else {
        (c0, r0, c1, r1)
    };
    let d = c0.distance(c1);
    if d <= SNAP || d > r0 + r1 + SNAP || d < (r0 - r1).abs() - SNAP {
        return Vec::new();
    }
    let u = (c1 - c0) / d;
    let a = ((d - r1) * (d + r1) + r0 * r0) / (2.0 * d);
    let h2 = (r0 - a) * (r0 + a);
    // Two crossings are one only when they coincide within SNAP. A lens can be
    // shallower than SNAP and still microns long: merging its ends into the
    // middle gives a point that may lie past the end of either piece, and
    // then the crossing is lost and with it a whole loop (#430). The lens's
    // two sides are the same edge to the arrangement, which keeps one.
    if h2 <= SNAP * SNAP {
        return vec![c0 + u * (r0 * a.signum())];
    }
    let h = h2.sqrt();
    let base = c0 + u * a;
    vec![base + u.perp() * h, base - u.perp() * h]
}

/// Points where two pieces cross or touch. Overlaps are found separately,
/// from piece ends lying on the other piece.
#[must_use]
pub fn crossings(s: &Seg, o: &Seg) -> Vec<Vec2> {
    let cands = match (*s, *o) {
        (Seg::Line { a, b }, Seg::Line { a: c, b: d }) => {
            let (r, q) = (b - a, d - c);
            let den = r.cross(q);
            if den.abs() <= 1e-12 * r.length() * q.length() {
                Vec::new()
            } else {
                vec![a + r * ((c - a).cross(q) / den)]
            }
        }
        (Seg::Line { a, b }, Seg::Arc { center, radius, .. })
        | (Seg::Arc { center, radius, .. }, Seg::Line { a, b }) => {
            line_circle(a, b, center, radius)
        }
        (
            Seg::Arc {
                center: c0,
                radius: r0,
                ..
            },
            Seg::Arc {
                center: c1,
                radius: r1,
                ..
            },
        ) => circle_circle(c0, r0, c1, r1),
    };
    cands
        .into_iter()
        .filter(|q| s.distance(*q) <= SNAP && o.distance(*q) <= SNAP)
        .collect()
}

/// Builds the arrangement of `input`. Pieces shorter than [`SNAP`] and
/// non-finite pieces are dropped. When two pieces coincide, the first one
/// (lowest index) is kept with its source.
pub(crate) fn arrange(input: &[Edge]) -> Arrangement {
    arrange_with(input, true)
}

/// [`arrange`]; `quick` turns on the box test of the second pass, which
/// leaves the result as it was (a test holds the two together, #795).
fn arrange_with(input: &[Edge], quick: bool) -> Arrangement {
    let (input, dropped) = arrangeable(input);
    arrange_prepared(&input, &dropped, quick, None)
}

/// The arrangement of what [`arrangeable`] left of some input. With
/// `groups`, also notes which sources come within reach of each other; the
/// arrangement is the same either way.
pub(crate) fn arrange_prepared(
    input: &[Edge],
    dropped: &[(Vec2, Vec2)],
    quick: bool,
    mut groups: Option<&mut Groups>,
) -> Arrangement {
    // Arcs longer than a half turn are halved so no piece wraps on itself.
    let pieces: Vec<Edge> = input
        .iter()
        .flat_map(|e| match e.seg {
            Seg::Arc { sweep, .. } if sweep.abs() > PI => {
                vec![
                    Edge {
                        seg: e.seg.sub(0.0, 0.5),
                        source: e.source,
                    },
                    Edge {
                        seg: e.seg.sub(0.5, 1.0),
                        source: e.source,
                    },
                ]
            }
            _ => vec![*e],
        })
        .collect();
    let bbs: Vec<Aabb> = pieces.iter().map(|e| e.seg.bbox()).collect();
    let mut cuts: Vec<Vec<Vec2>> = vec![Vec::new(); pieces.len()];
    // Sweep over x so only pieces with overlapping boxes are paired. The
    // boxes are laid out in sweep order so the inner loop reads memory in
    // sequence (#512).
    let mut order: Vec<usize> = (0..pieces.len()).collect();
    order.sort_by(|&i, &j| bbs[i].min.x.total_cmp(&bbs[j].min.x));
    let sorted: Vec<Aabb> = order.iter().map(|&i| bbs[i]).collect();
    // Pairs that meet in some way, for the second pass below.
    let mut met: Vec<(usize, usize)> = Vec::new();
    let reach = if groups.is_some() { REACH } else { SNAP };
    let owner: Vec<usize> = groups.as_deref().map_or_else(Vec::new, |g| {
        pieces.iter().map(|e| g.index(e.source)).collect()
    });
    for (oi, &i) in order.iter().enumerate() {
        let bi = sorted[oi];
        for (oj, bj) in sorted.iter().enumerate().skip(oi + 1) {
            if bj.min.x > bi.max.x + reach {
                break;
            }
            if bj.min.y > bi.max.y + reach || bi.min.y > bj.max.y + reach {
                continue;
            }
            let j = order[oj];
            let (si, sj) = (&pieces[i].seg, &pieces[j].seg);
            let before = (cuts[i].len(), cuts[j].len());
            for q in crossings(si, sj) {
                cuts[i].push(q);
                cuts[j].push(q);
            }
            for q in [sj.start(), sj.end()] {
                if si.distance(q) <= SNAP {
                    cuts[i].push(q);
                }
            }
            for q in [si.start(), si.end()] {
                if sj.distance(q) <= SNAP {
                    cuts[j].push(q);
                }
            }
            let cut = before != (cuts[i].len(), cuts[j].len());
            if cut {
                met.push((i, j));
            }
            if let Some(g) = groups.as_deref_mut() {
                let (a, b) = (g.root(owner[i]), g.root(owner[j]));
                if a != b && (cut || near(si, sj)) {
                    g.join(a, b);
                }
            }
        }
    }
    // A piece is also cut where two others cross within SNAP of it: their
    // vertex lies on it. Left whole, it runs along pieces that are cut there
    // without sharing their vertices, coincident edges don't match up, and a
    // loop is lost (#430).
    let found: Vec<usize> = cuts.iter().map(Vec::len).collect();
    // A point farther than SNAP from a piece's box is farther than SNAP from
    // the piece: the distance (arc trigonometry) is asked only of the points
    // near it, and after the cheaper "already there" test (#795: 0.5 s of
    // detect at 18 000 regions).
    let reach = SNAP * 1.5;
    let near = |a: usize, q: Vec2| {
        !quick || {
            let b = &bbs[a];
            q.x >= b.min.x - reach
                && q.x <= b.max.x + reach
                && q.y >= b.min.y - reach
                && q.y <= b.max.y + reach
        }
    };
    for &(i, j) in &met {
        for (a, b) in [(i, j), (j, i)] {
            for k in 0..found[b] {
                let q = cuts[b][k];
                if near(a, q) && !cuts[a].contains(&q) && pieces[a].seg.distance(q) <= SNAP {
                    cuts[a].push(q);
                }
            }
        }
    }
    let mut pool = Pool {
        pts: Vec::new(),
        grid: FxMap::default(),
        root: Vec::new(),
    };
    for &(p, q) in dropped {
        pool.join(p, q);
    }
    let mut edges: Vec<GEdge> = Vec::new();
    let mut by_ends: FxMap<(usize, usize), Vec<usize>> = FxMap::default();
    for (e, cs) in pieces.iter().zip(&cuts) {
        let len = e.seg.length();
        let mut ts: Vec<(f64, usize)> =
            vec![(0.0, pool.get(e.seg.start())), (1.0, pool.get(e.seg.end()))];
        for q in cs {
            let t = e.seg.param_of(*q);
            if t * len > SNAP && (1.0 - t) * len > SNAP {
                ts.push((t, pool.get(*q)));
            }
        }
        ts.sort_by(|a, b| a.0.total_cmp(&b.0));
        ts.dedup_by(|b, a| a.1 == b.1);
        for w in ts.windows(2) {
            let ((t0, v0), (t1, v1)) = (w[0], w[1]);
            let seg = e.seg.sub(t0, t1);
            if v0 == v1 {
                continue;
            }
            let key = (v0.min(v1), v0.max(v1));
            let mid = seg.at(0.5);
            // Coincident whatever they are: a short line and a flat arc between
            // the same vertices enclose less than the vertices were moved by,
            // so nothing can tell their two sides apart (#430).
            let dup = by_ends.get(&key).is_some_and(|ids| {
                ids.iter()
                    .any(|&k| edges[k].edge.seg.at(0.5).distance(mid) <= 10.0 * SNAP)
            });
            if !dup {
                by_ends.entry(key).or_default().push(edges.len());
                edges.push(GEdge {
                    edge: Edge {
                        seg,
                        source: e.source,
                    },
                    v0,
                    v1,
                });
            }
        }
    }
    Arrangement {
        verts: pool.pts,
        edges,
    }
}

fn finite(s: &Seg) -> bool {
    match *s {
        Seg::Line { a, b } => a.is_finite() && b.is_finite(),
        Seg::Arc {
            center,
            radius,
            start,
            sweep,
        } => {
            center.is_finite()
                && radius.is_finite()
                && radius > SNAP
                && start.is_finite()
                && sweep.is_finite()
        }
    }
}

/// Direction leaving the start of `s`, along a short chord so that tangent
/// pieces are told apart by curvature.
pub(crate) fn out_dir(s: &Seg) -> Vec2 {
    let t = (1e-3 / s.length()).min(0.25);
    (s.at(t) - s.start()).normalized(0.0).unwrap_or(Vec2::ZERO)
}

/// Direction arriving at the end of `s` (see [`out_dir`]).
pub(crate) fn in_dir(s: &Seg) -> Vec2 {
    let t = (1e-3 / s.length()).min(0.25);
    (s.end() - s.at(1.0 - t))
        .normalized(0.0)
        .unwrap_or(Vec2::ZERO)
}

/// Joins consecutive edges of a closed loop that lie on one line or one
/// circle (and, when `same_source`, come from the same entity).
/// Centre of the circle through three points; `None` when they are
/// (nearly) collinear.
fn circumcentre(a: Vec2, b: Vec2, c: Vec2) -> Option<Vec2> {
    let (ab, ac) = (b - a, c - a);
    let d = 2.0 * ab.cross(ac);
    if d.abs() <= 1e-12 * ab.length_sq().max(ac.length_sq()) {
        return None;
    }
    let (l1, l2) = (ab.length_sq(), ac.length_sq());
    Some(a + Vec2::new(ac.y * l1 - ab.y * l2, ab.x * l2 - ac.x * l1) * (1.0 / d))
}

pub(crate) fn merge_carriers(mut edges: Vec<Edge>, same_source: bool) -> Vec<Edge> {
    let join = |x: &Edge, y: &Edge| -> Option<Edge> {
        if same_source && x.source != y.source {
            return None;
        }
        let seg = match (x.seg, y.seg) {
            (Seg::Line { a, b }, Seg::Line { b: d, .. }) => {
                let (u, w) = ((b - a).normalized(0.0)?, (d - b).normalized(0.0)?);
                (u.cross(w).abs() < 1e-9 && u.dot(w) > 0.0).then_some(Seg::Line { a, b: d })?
            }
            (
                Seg::Arc {
                    center,
                    radius,
                    sweep,
                    ..
                },
                Seg::Arc {
                    center: c1,
                    radius: r1,
                    sweep: s1,
                    ..
                },
            ) => {
                let same = center.distance(c1) <= 10.0 * SNAP
                    && (radius - r1).abs() <= 10.0 * SNAP
                    && sweep.signum() == s1.signum();
                if !same {
                    return None;
                }
                // The two circles differ by up to 10 × SNAP, so neither one
                // reaches both outer ends. Use the circle through the start,
                // the shared point and the end: the merged arc keeps both
                // ends, so it still meets its neighbours within SNAP (a gap
                // there would open the loop in the next boolean).
                let (p0, pm, p1) = (x.seg.start(), x.seg.end(), y.seg.end());
                let c = circumcentre(p0, pm, p1).unwrap_or(center);
                let r = 0.5 * (c.distance(p0) + c.distance(p1));
                let (a0, a1) = ((p0 - c).angle(), (p1 - c).angle());
                // The sweep that ends exactly at p1: the old total, corrected
                // by the (tiny) angular difference, wrapped to (-π, π].
                let total = sweep + s1;
                let fix = (a1 - a0 - total + PI).rem_euclid(TAU) - PI;
                Seg::Arc {
                    center: c,
                    radius: r,
                    start: a0,
                    sweep: total + fix,
                }
            }
            _ => return None,
        };
        Some(Edge {
            seg,
            source: x.source,
        })
    };
    let mut changed = true;
    while changed && edges.len() > 1 {
        changed = false;
        let n = edges.len();
        for i in 0..n {
            let j = (i + 1) % n;
            if let Some(m) = join(&edges[i], &edges[j]) {
                edges[i] = m;
                edges.remove(j);
                changed = true;
                break;
            }
        }
    }
    edges
}

#[cfg(test)]
mod tangency_tests {
    use super::*;

    /// #795: the box test of the second pass changes nothing: the same
    /// vertices and edges, in the same order, with it and without.
    #[test]
    fn the_box_test_leaves_the_arrangement_as_it_was() {
        let mut input = Vec::new();
        let mut k = 1;
        let mut seed = 7u64;
        let mut rnd = move || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((seed >> 33) as f64) / f64::from(1u32 << 31)
        };
        for _ in 0..120 {
            let (x, y) = (rnd() * 40.0, rnd() * 40.0);
            let seg = if rnd() < 0.5 {
                Seg::Line {
                    a: Vec2::new(x, y),
                    b: Vec2::new(x + rnd() * 12.0 - 6.0, y + rnd() * 12.0 - 6.0),
                }
            } else {
                Seg::Arc {
                    center: Vec2::new(x, y),
                    radius: 1.0 + rnd() * 5.0,
                    start: rnd() * TAU,
                    sweep: (rnd() - 0.5) * 5.0,
                }
            };
            input.push(Edge { seg, source: k });
            k += 1;
        }
        // Pieces that meet by a vertex lying on another (the case of the
        // second pass), and ones that touch within SNAP.
        input.push(Edge {
            seg: Seg::Line {
                a: Vec2::new(0.0, 0.0),
                b: Vec2::new(10.0, 0.0),
            },
            source: k,
        });
        input.push(Edge {
            seg: Seg::Line {
                a: Vec2::new(5.0, SNAP * 0.5),
                b: Vec2::new(5.0, 9.0),
            },
            source: k + 1,
        });
        let (quick, slow) = (arrange_with(&input, true), arrange_with(&input, false));
        assert_eq!(format!("{:?}", quick.verts), format!("{:?}", slow.verts));
        assert_eq!(format!("{:?}", quick.edges), format!("{:?}", slow.edges));
        assert!(quick.edges.len() > 100);
    }

    /// #431: a circle of 0.15 mm crossing an arc flat enough that its centre
    /// is 150 m away: both crossings, on both circles.
    #[test]
    fn a_flat_arc_crosses_a_small_circle() {
        let c1 = Vec2::new(-69_225.523_111_340_78, 134_602.376_910_427_4);
        let r1 = 151_360.891_951_078_2;
        let on = c1 + Vec2::from_angle(-1.095_771) * r1;
        for k in -9..=9 {
            let n = (on - c1) / r1;
            let (c0, r0) = (on + n * (0.015 * f64::from(k)), 0.146_240_399_290_798);
            for v in [circle_circle(c0, r0, c1, r1), circle_circle(c1, r1, c0, r0)] {
                assert_eq!(v.len(), 2, "{k}");
                for q in v {
                    assert!((q.distance(c0) - r0).abs() < 1e-9);
                    assert!((q.distance(c1) - r1).abs() < 1e-9);
                }
            }
        }
    }

    /// #430: a long band side (r 57) leaves a nib's end arc (r 2.4) almost
    /// tangentially. Both orders must find the same two crossings; the first
    /// circle's radius used to decide, and one order found none.
    #[test]
    fn near_tangent_circles_cross_alike_in_either_order() {
        let (c0, r0) = (Vec2::new(0.0, 0.0), 57.0);
        let r1 = 2.36;
        // Internal near-tangency, 10 nm deep.
        let c1 = Vec2::new(r0 - r1 + 1e-5, 0.0);
        let mut a = circle_circle(c0, r0, c1, r1);
        let mut b = circle_circle(c1, r1, c0, r0);
        assert_eq!(a.len(), 2);
        assert_eq!(b.len(), 2);
        for v in [&mut a, &mut b] {
            v.sort_by(|p, q| p.y.total_cmp(&q.y));
        }
        for (p, q) in a.iter().zip(&b) {
            assert!(p.distance(*q) < 1e-6, "{p:?} {q:?}");
            assert!((p.distance(c0) - r0).abs() < 1e-9);
            assert!((p.distance(c1) - r1).abs() < 1e-9);
        }
        assert!(a[0].distance(a[1]) > 0.01, "well apart: {a:?}");
    }
}

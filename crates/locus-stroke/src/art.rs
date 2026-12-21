// SPDX-License-Identifier: AGPL-3.0-or-later

//! Artwork on a path (#431; ADR 0019 decision 3 "Path-mapped art"): a brush's
//! artwork, a snapshot of Locus geometry with +x along the path and +y to
//! its left, bent along a chain.
//!
//! A point (x, y) goes to C(s(x)) + N(s(x))·y·k. Pieces are cut where the
//! path's own pieces meet, so each part is smooth, then kept exact where the
//! image is a line or an arc and fitted with cubics elsewhere.
//!
//! Two rules keep the mapping from turning artwork inside out, so a plain
//! non-zero union cleans it up:
//! * on the inner side of an arc, y stops at the arc's centre;
//! * at a corner, the outer side turns about the corner on an arc, and the
//!   inner side goes through the corner point.

use crate::vary::{Cleaned, Outline, fit, flatten, lower, map_back};
use crate::{Chain, Limits, StrokeError, tube};
use core::f64::consts::{PI, TAU};
use locus_geom::{Aabb, Cubic, Vec2};
use locus_region::{Area, BoolOp, Edge, Loop, Seg, boolean, union_all};
use serde::{Deserialize, Serialize};

/// Most pieces in one artwork (ADR 0019 decision 1).
pub const MAX_ART_PIECES: usize = 2000;
/// Largest artwork coordinate, mm.
pub const MAX_ART_SIZE: f64 = 10_000.0;
/// Shortest artwork along the path, mm.
pub const MIN_ART_LENGTH: f64 = 1e-3;
/// The most of an artwork its protected ends take up.
pub const MAX_PROTECTED: f64 = 0.9;
/// Images closer than this need no connecting piece, mm.
const GAP: f64 = 1e-9;
/// A fitted cubic smaller than this is a point, mm.
const SPECK: f64 = 1e-7;
/// Samples of a curved piece searched for where it crosses a path joint.
const SAMPLES: usize = 48;

/// One piece of artwork.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ArtSeg {
    Line {
        a: Vec2,
        b: Vec2,
    },
    Arc {
        center: Vec2,
        radius: f64,
        start: f64,
        sweep: f64,
    },
    Cubic {
        p0: Vec2,
        c0: Vec2,
        c1: Vec2,
        p1: Vec2,
    },
}

impl ArtSeg {
    #[must_use]
    pub fn at(&self, t: f64) -> Vec2 {
        match *self {
            Self::Line { a, b } => a.lerp(b, t),
            Self::Arc {
                center,
                radius,
                start,
                sweep,
            } => center + Vec2::from_angle(start + sweep * t) * radius,
            Self::Cubic { p0, c0, c1, p1 } => Cubic::new(p0, c0, c1, p1).eval(t),
        }
    }

    #[must_use]
    pub fn reversed(&self) -> Self {
        match *self {
            Self::Line { a, b } => Self::Line { a: b, b: a },
            Self::Arc {
                center,
                radius,
                start,
                sweep,
            } => Self::Arc {
                center,
                radius,
                start: start + sweep,
                sweep: -sweep,
            },
            Self::Cubic { p0, c0, c1, p1 } => Self::Cubic {
                p0: p1,
                c0: c1,
                c1: c0,
                p1: p0,
            },
        }
    }

    /// Scaled by `k`, with x and y negated as asked, then turned by `angle`
    /// and moved by `to`.
    #[must_use]
    pub fn placed(&self, k: f64, flip: (bool, bool), angle: f64, to: Vec2) -> Self {
        let sign = |f: bool| if f { -1.0 } else { 1.0 };
        let (fx, fy) = (sign(flip.0), sign(flip.1));
        let u = Vec2::from_angle(angle);
        let m = |p: Vec2| to + u * (p.x * fx * k) + u.perp() * (p.y * fy * k);
        match *self {
            Self::Line { a, b } => Self::Line { a: m(a), b: m(b) },
            Self::Cubic { p0, c0, c1, p1 } => Self::Cubic {
                p0: m(p0),
                c0: m(c0),
                c1: m(c1),
                p1: m(p1),
            },
            Self::Arc {
                center,
                radius,
                start,
                sweep,
            } => {
                let d = Vec2::from_angle(start);
                let d = u * (d.x * fx) + u.perp() * (d.y * fy);
                Self::Arc {
                    center: m(center),
                    radius: radius * k,
                    start: d.angle(),
                    sweep: sweep * fx * fy,
                }
            }
        }
    }

    fn points(&self) -> Vec<Vec2> {
        match *self {
            Self::Line { a, b } => vec![a, b],
            Self::Cubic { p0, c0, c1, p1 } => vec![p0, c0, c1, p1],
            Self::Arc { center, radius, .. } => {
                let (r, q) = (Vec2::new(radius, radius), Vec2::new(radius, -radius));
                vec![center - r, center + r, center - q, center + q]
            }
        }
    }

    fn is_valid(&self) -> bool {
        let near = |p: Vec2| p.is_finite() && p.x.abs().max(p.y.abs()) <= MAX_ART_SIZE;
        match *self {
            Self::Line { a, b } => near(a) && near(b),
            Self::Cubic { p0, c0, c1, p1 } => [p0, c0, c1, p1].into_iter().all(near),
            Self::Arc {
                center,
                radius,
                start,
                sweep,
            } => {
                near(center)
                    && radius.is_finite()
                    && radius > 0.0
                    && radius <= MAX_ART_SIZE
                    && start.is_finite()
                    && start.abs() <= 1e6
                    && sweep.is_finite()
                    && sweep.abs() <= TAU + 1e-9
            }
        }
    }
}

/// One shape of artwork: filled, or stroked at a width.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtShape {
    /// A filled shape's outline and holes, or one stroked path.
    pub loops: Vec<Vec<ArtSeg>>,
    /// The stroked path is closed (filled shapes always are).
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub closed: bool,
    /// The stroke's width, mm; none for a filled shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    /// Its own colour; none takes the stroke's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour: Option<[u8; 3]>,
}

/// A brush's artwork: `x` runs 0 ..= `length` along the path, `y` to its
/// left, mm.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Artwork {
    pub length: f64,
    pub shapes: Vec<ArtShape>,
}

impl Artwork {
    fn segs(&self) -> impl Iterator<Item = &ArtSeg> {
        self.shapes.iter().flat_map(|s| s.loops.iter().flatten())
    }

    /// Is there nothing in it to draw?
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.segs().next().is_none()
    }

    /// # Errors
    /// [`StrokeError`] for too much artwork or a number out of range.
    pub fn validate(&self) -> Result<(), StrokeError> {
        let bad = |what, value| Err(StrokeError::BadValue { what, value });
        if !(self.length.is_finite() && (MIN_ART_LENGTH..=MAX_ART_SIZE).contains(&self.length)) {
            return bad("artwork length", self.length);
        }
        let n = self.segs().count();
        if n > MAX_ART_PIECES || self.shapes.len() > MAX_ART_PIECES {
            return Err(StrokeError::Limit {
                what: "artwork pieces",
                count: n.max(self.shapes.len()),
            });
        }
        if !self.segs().all(ArtSeg::is_valid) {
            return bad("artwork geometry", f64::NAN);
        }
        for w in self.shapes.iter().filter_map(|s| s.width) {
            if !(w.is_finite() && w > 0.0 && w <= crate::MAX_WIDTH) {
                return bad("artwork stroke width", w);
            }
        }
        Ok(())
    }

    /// How far the artwork reaches from y = 0, strokes included, and from
    /// its middle.
    pub(crate) fn reach(&self) -> (f64, f64) {
        let mid = Vec2::new(self.length * 0.5, 0.0);
        let mut r = (0.0_f64, 0.0_f64);
        for s in &self.shapes {
            let h = s.width.unwrap_or(0.0) * 0.5;
            for p in s.loops.iter().flatten().flat_map(ArtSeg::points) {
                r.0 = r.0.max(p.y.abs() + h);
                r.1 = r.1.max(p.distance(mid) + h);
            }
        }
        r
    }

    /// The artwork's own colours, in order; `None` is the stroke's colour.
    #[must_use]
    pub fn colours(&self) -> Vec<Option<[u8; 3]>> {
        let mut out: Vec<Option<[u8; 3]>> = Vec::new();
        for s in &self.shapes {
            if !out.contains(&s.colour) {
                out.push(s.colour);
            }
        }
        out
    }

    /// Only the shapes of one colour.
    #[must_use]
    pub fn only(&self, colour: Option<[u8; 3]>) -> Self {
        Self {
            length: self.length,
            shapes: self
                .shapes
                .iter()
                .filter(|s| s.colour == colour)
                .cloned()
                .collect(),
        }
    }
}

/// A chain measured for mapping.
#[derive(Debug)]
pub(crate) struct Rail<'a> {
    pub chain: &'a Chain,
    /// Length before each piece, then the whole.
    pub cum: Vec<f64>,
}

impl<'a> Rail<'a> {
    pub fn new(chain: &'a Chain) -> Self {
        let mut cum = vec![0.0];
        let mut acc = 0.0;
        for s in &chain.segs {
            let l = s.length();
            acc += if l.is_finite() { l } else { 0.0 };
            cum.push(acc);
        }
        Self { chain, cum }
    }

    pub fn total(&self) -> f64 {
        self.cum.last().copied().unwrap_or(0.0)
    }

    /// The piece at length `s`.
    fn piece(&self, s: f64) -> usize {
        let n = self.chain.segs.len();
        self.cum
            .partition_point(|c| *c <= s)
            .saturating_sub(1)
            .min(n.saturating_sub(1))
    }

    /// Where `s` is on piece `k`, 0 ..= 1.
    fn param(&self, k: usize, s: f64) -> f64 {
        let (Some(a), Some(b)) = (self.cum.get(k), self.cum.get(k + 1)) else {
            return 0.0;
        };
        if b > a {
            ((s - a) / (b - a)).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// The point and tangent at length `s`.
    pub fn at(&self, s: f64) -> Option<(Vec2, Vec2)> {
        let k = self.piece(s);
        let seg = self.chain.segs.get(k)?;
        let t = self.param(k, s);
        Some((seg.at(t), seg.tangent(t)))
    }
}

/// How artwork lies on a path.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Lie {
    /// Bent along the path from length `s0` to `s1`, `k` times its height,
    /// with the first `start` and last `end` mm of it at that scale too.
    /// Each end may be mitred (#433): at height `y` left of the path it
    /// starts `miter.0 * y` further on and ends `miter.1 * y` earlier.
    Along {
        s0: f64,
        s1: f64,
        k: f64,
        start: f64,
        end: f64,
        flip: (bool, bool),
        miter: (f64, f64),
        /// Lengths of path at each end over which the height grows from
        /// nothing (#625), mm.
        taper: (f64, f64),
        /// Added to every height: to the path's left, mm (#625).
        offset: f64,
    },
    /// Placed whole: its middle at `at`, turned and scaled.
    Rigid {
        at: Vec2,
        angle: f64,
        k: f64,
        flip: (bool, bool),
    },
}

/// One placed copy of an artwork.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Place<'a> {
    pub art: &'a Artwork,
    pub lie: Lie,
    /// How its shapes are coloured (#622).
    pub paint: Paint<'a>,
}

impl<'a> Place<'a> {
    pub fn new(art: &'a Artwork, lie: Lie) -> Self {
        Self {
            art,
            lie,
            paint: Paint::default(),
        }
    }
}

/// How a placed copy's shapes are coloured, and which are painted (#622).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Paint<'a> {
    /// Every shape in the stroke's colour, `None`.
    pub tint: bool,
    /// The copy's own colour for each shape, by index (colour jitter).
    pub colours: Option<&'a [[u8; 3]]>,
    /// Paint only the shapes of this colour.
    pub only: Option<Option<[u8; 3]>>,
}

impl Paint<'_> {
    /// The colour shape `i` of `shape` is painted in.
    pub(crate) fn colour(&self, i: usize, shape: &ArtShape) -> Option<[u8; 3]> {
        match self.colours {
            Some(c) => c.get(i).copied(),
            None if self.tint => None,
            None => shape.colour,
        }
    }
}

/// One shape of a placed artwork.
#[derive(Debug, Clone)]
pub(crate) struct Mapped {
    pub loops: Vec<Vec<Edge>>,
    pub closed: bool,
    pub width: Option<f64>,
    pub colour: Option<[u8; 3]>,
}

/// The knots of x → path length for a [`Lie::Along`].
fn knots(len: f64, s0: f64, s1: f64, k: f64, start: f64, end: f64) -> [(f64, f64); 4] {
    let span = s1 - s0;
    let (mut a, mut b) = (start * k, end * k);
    let (mut xa, mut xb) = (start, end);
    // The ends share at most this much of the artwork: with none left to
    // stretch, its middle would tear.
    let most = len * MAX_PROTECTED;
    if xa + xb > most {
        let f = most / (xa + xb);
        (xa, xb, a, b) = (xa * f, xb * f, a * f, b * f);
    }
    if a + b > span {
        let f = span / (a + b);
        (a, b) = (a * f, b * f);
    }
    [(0.0, s0), (xa, s0 + a), (len - xb, s1 - b), (len, s1)]
}

/// `v` interpolated from the first to the second coordinate of `k`, which
/// rise.
fn lookup(k: &[(f64, f64); 4], v: f64) -> f64 {
    for w in k.windows(2) {
        let (a, b) = (w[0], w[1]);
        if v <= b.0 && b.0 > a.0 {
            return a.1 + (b.1 - a.1) * ((v - a.0) / (b.0 - a.0)).clamp(0.0, 1.0);
        }
    }
    k[3].1
}

/// Collects mapped pieces as lines and arcs, remembering fitted cubics.
pub(crate) struct Pen<'l> {
    pub cubics: Vec<Cubic>,
    tol: f64,
    count: usize,
    limits: &'l Limits,
}

impl<'l> Pen<'l> {
    pub fn new(tol: f64, limits: &'l Limits) -> Self {
        Self {
            cubics: Vec::new(),
            tol,
            count: 0,
            limits,
        }
    }

    fn bounded(&mut self, n: usize) -> Result<(), StrokeError> {
        self.count += n;
        if self.count > self.limits.pieces {
            return Err(StrokeError::Limit {
                what: "outline pieces",
                count: self.count,
            });
        }
        Ok(())
    }

    fn cubic(&mut self, c: Cubic, out: &mut Vec<Edge>) -> Result<(), StrokeError> {
        // Squeezed to a point (an arc's centre): no shape to keep.
        if [c.c0, c.c1, c.p1].iter().all(|p| p.distance(c.p0) <= SPECK) {
            return self.to(c.p1, out);
        }
        self.cubics.push(c);
        let before = out.len();
        lower(&c, self.tol * 0.5, self.cubics.len() as u64, out);
        let n = out.len();
        let mut k = 0;
        out.retain(|e| {
            k += 1;
            k <= before || e.seg.length() > GAP
        });
        self.bounded(n - before)
    }

    fn seg(&mut self, seg: Seg, out: &mut Vec<Edge>) -> Result<(), StrokeError> {
        out.push(Edge { seg, source: 0 });
        self.bounded(1)
    }

    /// A line to `q` from wherever `out` ended.
    fn to(&mut self, q: Vec2, out: &mut Vec<Edge>) -> Result<(), StrokeError> {
        match out.last().map(|e| e.seg.end()) {
            Some(p) if p.distance(q) > GAP => self.seg(Seg::Line { a: p, b: q }, out),
            _ => Ok(()),
        }
    }

    /// The shapes of `place` on `rail`.
    pub fn map(&mut self, rail: &Rail<'_>, place: &Place<'_>) -> Result<Vec<Mapped>, StrokeError> {
        let (k, flip) = match place.lie {
            Lie::Along { k, flip, .. } | Lie::Rigid { k, flip, .. } => (k, flip),
        };
        // A flip turns a loop's direction: walk it the other way.
        let back = flip.0 != flip.1;
        let mut out = Vec::new();
        for (i, shape) in place.art.shapes.iter().enumerate() {
            let colour = place.paint.colour(i, shape);
            if place.paint.only.is_some_and(|o| o != colour) {
                continue;
            }
            let filled = shape.width.is_none();
            let mut loops = Vec::new();
            for l in &shape.loops {
                let segs: Vec<ArtSeg> = if back {
                    l.iter().rev().map(ArtSeg::reversed).collect()
                } else {
                    l.clone()
                };
                let closed = filled || shape.closed;
                let edges = match place.lie {
                    Lie::Rigid { at, angle, .. } => {
                        self.rigid(&segs, place.art.length, at, angle, k, flip, closed)?
                    }
                    Lie::Along { .. } => self.along(rail, &segs, place, closed)?,
                };
                if !edges.is_empty() {
                    loops.push(edges);
                }
            }
            out.push(Mapped {
                loops,
                closed: filled || shape.closed,
                width: shape.width.map(|w| w * k),
                colour,
            });
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn rigid(
        &mut self,
        segs: &[ArtSeg],
        length: f64,
        at: Vec2,
        angle: f64,
        k: f64,
        flip: (bool, bool),
        closed: bool,
    ) -> Result<Vec<Edge>, StrokeError> {
        let mut out = Vec::new();
        let mut first = None;
        // The artwork's middle goes to `at`.
        let mid = if flip.0 { length * 0.5 } else { -length * 0.5 };
        let to = at + Vec2::from_angle(angle) * (mid * k);
        for s in segs {
            let p = s.placed(k, flip, angle, to);
            first.get_or_insert(p.at(0.0));
            self.to(p.at(0.0), &mut out)?;
            match p {
                ArtSeg::Line { a, b } if a.distance(b) > GAP => {
                    self.seg(Seg::Line { a, b }, &mut out)?;
                }
                ArtSeg::Line { .. } => {}
                ArtSeg::Arc {
                    center,
                    radius,
                    start,
                    sweep,
                } if radius * sweep.abs() > GAP => {
                    let a = Seg::Arc {
                        center,
                        radius,
                        start,
                        sweep,
                    };
                    self.seg(a, &mut out)?;
                }
                ArtSeg::Arc { .. } => {}
                ArtSeg::Cubic { p0, c0, c1, p1 } => {
                    self.cubic(Cubic::new(p0, c0, c1, p1), &mut out)?;
                }
            }
        }
        if let Some(f) = first.filter(|_| closed) {
            self.to(f, &mut out)?;
        }
        Ok(out)
    }

    fn along(
        &mut self,
        rail: &Rail<'_>,
        segs: &[ArtSeg],
        place: &Place<'_>,
        closed: bool,
    ) -> Result<Vec<Edge>, StrokeError> {
        let Lie::Along {
            s0,
            s1,
            k,
            start,
            end,
            flip,
            miter,
            taper,
            offset,
        } = place.lie
        else {
            return Ok(Vec::new());
        };
        let len = place.art.length;
        // Flipped artwork keeps its protected ends with it.
        let (start, end) = if flip.0 { (end, start) } else { (start, end) };
        let kn = knots(len, s0, s1, k, start, end);
        // The length along the path and the height of a point.
        let local = |p: Vec2| {
            let x = if flip.0 { len - p.x } else { p.x };
            let y = if flip.1 { -p.y * k } else { p.y * k };
            let s = lookup(&kn, x.clamp(0.0, len));
            let f = (s - s0) / (s1 - s0);
            let grown = |from: f64, over: f64| {
                if over > 0.0 {
                    (from / over).clamp(0.0, 1.0)
                } else {
                    1.0
                }
            };
            let y = y * grown(s - s0, taper.0) * grown(s1 - s, taper.1) + offset;
            (s + y * (miter.0 * (1.0 - f) - miter.1 * f), y)
        };
        let mitred = miter != (0.0, 0.0);
        let tapered = taper != (0.0, 0.0);
        // Where the path's pieces meet.
        let (i0, i1) = (
            rail.cum.partition_point(|c| *c <= s0 + GAP),
            rail.cum.partition_point(|c| *c < s1 - GAP),
        );
        let mut joints: Vec<f64> = rail
            .cum
            .get(i0..i1.max(i0))
            .unwrap_or(&[])
            .iter()
            .copied()
            .chain([kn[1].1, kn[2].1])
            .filter(|s| *s > s0 && *s < s1)
            .collect();
        if mitred {
            joints.extend([s0, s1]);
        }
        if tapered {
            // The height's slope changes where a taper ends.
            joints.extend(
                [s0 + taper.0, s1 - taper.1]
                    .into_iter()
                    .filter(|s| *s > s0 && *s < s1),
            );
        }
        joints.sort_by(f64::total_cmp);
        joints.dedup_by(|a, b| (*a - *b).abs() < 1e-12);

        let mut out: Vec<Edge> = Vec::new();
        // The piece and place the last image was on, and the first.
        let mut last: Option<(usize, Vec2)> = None;
        let mut first: Option<(usize, Vec2)> = None;
        for seg in segs {
            let cuts = cuts(seg, &joints, &local);
            for w in cuts.windows(2) {
                let (ta, tb) = (w[0], w[1]);
                let mid = local(seg.at(ta.midpoint(tb))).0;
                // A mitred end runs on past the path's corner, on its piece.
                let own = s0.midpoint(s1).min(s0 + GAP);
                let p = rail.piece(mid.clamp(own, (s1 - GAP).max(own)));
                let Some(on) = rail.chain.segs.get(p) else {
                    continue;
                };
                // Only a mitre runs past its piece: artwork that folds back
                // over a joint between two samples stops at it.
                let past = (
                    mitred && rail.cum.get(p).is_some_and(|c| *c <= s0 + GAP),
                    mitred && rail.cum.get(p + 1).is_some_and(|c| *c >= s1 - GAP),
                );
                let image = |t: f64| {
                    let (s, y) = local(seg.at(t));
                    on_piece(rail, on, p, s, y, past)
                };
                let (qa, qb) = (local(seg.at(ta)), local(seg.at(tb)));
                first.get_or_insert((p, Vec2::new(qa.0, qa.1)));
                if let Some((from, _)) = last.filter(|(f, _)| *f != p) {
                    self.turn(rail, from, p, qa.1, &mut out)?;
                }
                self.to(image(ta), &mut out)?;
                let level = (qa.1 - qb.1).abs() <= 1e-12;
                let across = (seg.at(ta).x - seg.at(tb).x).abs() <= 1e-12;
                let straight = matches!(seg, ArtSeg::Line { .. })
                    && (!mitred || level || across)
                    && (!tapered || across);
                match straight.then(|| exact(rail, on, p, qa, qb, past)).flatten() {
                    Some(Some(e)) => self.seg(e, &mut out)?,
                    Some(None) => {}
                    None => {
                        let mut cs = Vec::new();
                        fit(&image, ta, tb, self.tol * 0.5, self.limits.pieces, &mut cs)?;
                        for c in cs {
                            self.cubic(c, &mut out)?;
                        }
                    }
                }
                last = Some((p, Vec2::new(qb.0, qb.1)));
            }
        }
        if let (true, Some((fp, fq)), Some((lp, _))) = (closed, first, last) {
            if fp != lp {
                self.turn(rail, lp, fp, fq.y, &mut out)?;
            }
            if let Some(e) = out.first().map(|e| e.seg.start()) {
                self.to(e, &mut out)?;
            }
        }
        Ok(out)
    }

    /// Goes round the corners between pieces `from` and `to` of the path at
    /// height `y`: on an arc outside, through the corner inside.
    fn turn(
        &mut self,
        rail: &Rail<'_>,
        from: usize,
        to: usize,
        y: f64,
        out: &mut Vec<Edge>,
    ) -> Result<(), StrokeError> {
        let up = to > from;
        let (lo, hi) = (from.min(to), from.max(to));
        for n in 0..hi - lo {
            let k = if up { lo + n } else { hi - 1 - n };
            let (Some(a), Some(b)) = (rail.chain.segs.get(k), rail.chain.segs.get(k + 1)) else {
                continue;
            };
            let (ta, tb) = (a.tangent(1.0), b.tangent(0.0));
            let turn = ta.cross(tb).atan2(ta.dot(tb));
            let c = b.start();
            let end = if up { tb } else { ta };
            let q = c + end.perp() * y;
            if turn.abs() > 1e-9 && y * turn < 0.0 && turn.abs() < PI - 1e-9 {
                let begin = if up { ta } else { tb };
                self.to(c + begin.perp() * y, out)?;
                self.seg(
                    Seg::Arc {
                        center: c,
                        radius: y.abs(),
                        start: (begin.perp() * y).angle(),
                        sweep: if up { turn } else { -turn },
                    },
                    out,
                )?;
            } else if turn.abs() > 1e-9 {
                self.to(c, out)?;
                self.to(q, out)?;
            }
        }
        Ok(())
    }
}

/// The image of height `y` at length `s`, which is on piece `p`, or straight
/// on past its start or end where `past` says so (a mitre).
fn on_piece(rail: &Rail<'_>, seg: &Seg, p: usize, s: f64, y: f64, past: (bool, bool)) -> Vec2 {
    let t = rail.param(p, s);
    let (Some(a), Some(b)) = (rail.cum.get(p), rail.cum.get(p + 1)) else {
        return seg.at(t);
    };
    let mut on = s - s.clamp(*a, b.max(*a));
    if (on < 0.0 && !past.0) || (on > 0.0 && !past.1) {
        on = 0.0;
    }
    seg.at(t) + seg.tangent(t) * on + seg.tangent(t).perp() * inner(seg, y)
}

/// `y` stopped at the centre on an arc's inner side.
fn inner(seg: &Seg, y: f64) -> f64 {
    match *seg {
        Seg::Arc { radius, sweep, .. } if sweep > 0.0 => y.min(radius),
        Seg::Arc { radius, .. } => y.max(-radius),
        Seg::Line { .. } => y,
    }
}

/// The exact image of a straight piece of artwork from length and height
/// `qa` to `qb`, when it has one: along a line, or level with an arc.
/// `Some(None)` has no length.
fn exact(
    rail: &Rail<'_>,
    on: &Seg,
    p: usize,
    qa: (f64, f64),
    qb: (f64, f64),
    past: (bool, bool),
) -> Option<Option<Seg>> {
    let image = |q: (f64, f64)| on_piece(rail, on, p, q.0, q.1, past);
    let straight = || {
        let (a, b) = (image(qa), image(qb));
        Some((a.distance(b) > GAP).then_some(Seg::Line { a, b }))
    };
    match *on {
        Seg::Line { .. } => straight(),
        Seg::Arc {
            center,
            radius,
            start,
            sweep,
        } => {
            // Across the path: along the arc's radius.
            if (qa.0 - qb.0).abs() <= 1e-12 {
                return straight();
            }
            if (qa.1 - qb.1).abs() > 1e-12 {
                return None;
            }
            // A mitre leaves the arc where the piece ends.
            let ends = (rail.cum.get(p)?, rail.cum.get(p + 1)?);
            if [qa.0, qb.0]
                .iter()
                .any(|s| *s < ends.0 - GAP || *s > ends.1 + GAP)
            {
                return None;
            }
            let y = inner(on, qa.1);
            let r = if sweep > 0.0 { radius - y } else { radius + y };
            let (ta, tb) = (rail.param(p, qa.0), rail.param(p, qb.0));
            let sw = sweep * (tb - ta);
            Some((r * sw.abs() > GAP).then_some(Seg::Arc {
                center,
                radius: r,
                start: start + sweep * ta,
                sweep: sw,
            }))
        }
    }
}

/// Parameters 0, 1 and where `seg` passes a joint of the path, in order.
fn cuts(seg: &ArtSeg, joints: &[f64], local: &dyn Fn(Vec2) -> (f64, f64)) -> Vec<f64> {
    let x = |t: f64| local(seg.at(t)).0;
    let n = if matches!(seg, ArtSeg::Line { .. }) {
        1
    } else {
        SAMPLES
    };
    let mut out = vec![0.0];
    let mut xa = x(0.0);
    for i in 0..n {
        let (ta, tb) = (i as f64 / n as f64, (i + 1) as f64 / n as f64);
        let xb = x(tb);
        let (lo, hi) = (xa.min(xb), xa.max(xb));
        let (i0, i1) = (
            joints.partition_point(|j| *j <= lo),
            joints.partition_point(|j| *j < hi),
        );
        let mut here: Vec<f64> = joints
            .get(i0..i1.max(i0))
            .unwrap_or(&[])
            .iter()
            .map(|&j| {
                let (mut a, mut b) = (ta, tb);
                for _ in 0..60 {
                    let m = a.midpoint(b);
                    if (x(m) < j) == (xa < xb) {
                        a = m;
                    } else {
                        b = m;
                    }
                }
                a.midpoint(b)
            })
            .collect();
        here.sort_by(f64::total_cmp);
        out.extend(here);
        xa = xb;
    }
    out.push(1.0);
    out.dedup_by(|b, a| *b - *a < 1e-12);
    if let Some(l) = out.last_mut() {
        *l = 1.0;
    }
    if out.len() == 1 {
        out.insert(0, 0.0);
    }
    out
}

/// One painted part of a brushed path.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtPart {
    /// Its own colour; none takes the stroke's.
    pub colour: Option<[u8; 3]>,
    /// A stroked part's width and paths; filled parts have none.
    pub width: Option<f64>,
    pub paths: Vec<Chain>,
    /// What it covers.
    pub area: Area,
}

fn loops_of(m: &Mapped) -> Vec<Loop> {
    match m.width {
        None => m.loops.iter().map(|e| Loop { edges: e.clone() }).collect(),
        Some(w) => chains_of(m)
            .iter()
            .flat_map(|c| tube(c, w * 0.5, crate::Cap::Round, crate::Join::Round))
            .collect(),
    }
}

fn chains_of(m: &Mapped) -> Vec<Chain> {
    m.loops
        .iter()
        .map(|l| Chain {
            segs: l.iter().map(|e| e.seg).collect(),
            closed: m.closed,
        })
        .collect()
}

/// The placed shapes as one cleaned area, with the cubics it came from.
pub(crate) fn clean(
    rail: &Rail<'_>,
    places: &[Place<'_>],
    tol: f64,
    limits: &Limits,
) -> Result<Cleaned, StrokeError> {
    let mut pen = Pen::new(tol, limits);
    let mut areas = Vec::new();
    for p in places {
        for m in pen.map(rail, p)? {
            let a = Area {
                loops: loops_of(&m),
            };
            // Each shape alone first, so one's fold can't undo another.
            areas.push(boolean(&a, &Area::default(), BoolOp::Union));
        }
    }
    let mut area = union_all(&areas);
    locus_region::offset::drop_specks(&mut area);
    Ok(Cleaned {
        area,
        cubics: pen.cubics,
    })
}

/// [`clean`]'s outline with its cubics kept.
pub(crate) fn outline(
    rail: &Rail<'_>,
    places: &[Place<'_>],
    tol: f64,
    limits: &Limits,
) -> Result<Outline, StrokeError> {
    Ok(map_back(&clean(rail, places, tol, limits)?, tol))
}

/// Each shape apart, in paint order.
pub(crate) fn parts(
    rail: &Rail<'_>,
    places: &[Place<'_>],
    tol: f64,
    limits: &Limits,
) -> Result<Vec<ArtPart>, StrokeError> {
    let mut pen = Pen::new(tol, limits);
    let mut out = Vec::new();
    for p in places {
        for m in pen.map(rail, p)? {
            let a = Area {
                loops: loops_of(&m),
            };
            let mut area = boolean(&a, &Area::default(), BoolOp::Union);
            // As in `clean`: nothing thinner than the export tolerance.
            locus_region::offset::drop_specks(&mut area);
            out.push(ArtPart {
                colour: m.colour,
                width: m.width,
                paths: if m.width.is_some() {
                    chains_of(&m)
                } else {
                    Vec::new()
                },
                area,
            });
        }
    }
    Ok(out)
}

/// Canvas triangles of the placed shapes within `tol` mm, with no boolean.
pub(crate) fn mesh(
    rail: &Rail<'_>,
    places: &[Place<'_>],
    tol: f64,
    limits: &Limits,
    out: &mut Vec<[Vec2; 3]>,
) -> Result<(), StrokeError> {
    let start = out.len();
    let mut pen = Pen::new(tol, limits);
    for p in places {
        for m in pen.map(rail, p)? {
            mesh_shape(&m, tol, limits, out)?;
            budget(out.len() - start, limits)?;
        }
    }
    Ok(())
}

/// As [`mesh`], placing and mapping once, each shape's triangles added to
/// the group of its colour in `groups` (#622); a colour not listed goes to
/// the group of `None`, the stroke's colour.
pub(crate) fn mesh_grouped(
    rail: &Rail<'_>,
    places: &[Place<'_>],
    tol: f64,
    limits: &Limits,
    groups: &mut [crate::ColourMesh],
) -> Result<(), StrokeError> {
    let mut pen = Pen::new(tol, limits);
    for p in places {
        for m in pen.map(rail, p)? {
            let colour = m.colour;
            let at = |want: Option<[u8; 3]>| groups.iter().position(|(c, _)| *c == want);
            let Some(i) = at(colour).or_else(|| at(None)) else {
                continue;
            };
            let out = &mut groups[i].1;
            mesh_shape(&m, tol, limits, out)?;
            budget(out.len(), limits)?;
        }
    }
    Ok(())
}

/// No more than the canvas holds.
fn budget(n: usize, limits: &Limits) -> Result<(), StrokeError> {
    if n > limits.triangles {
        return Err(StrokeError::Limit {
            what: "canvas triangles",
            count: n,
        });
    }
    Ok(())
}

/// One mapped shape's triangles.
fn mesh_shape(
    m: &Mapped,
    tol: f64,
    limits: &Limits,
    out: &mut Vec<[Vec2; 3]>,
) -> Result<(), StrokeError> {
    if let Some(w) = m.width {
        for c in chains_of(m) {
            crate::raw_mesh(&c, w, &crate::LineStyle::default(), tol, limits, out)?;
        }
    } else {
        let polys: Vec<Vec<Vec2>> = m
            .loops
            .iter()
            .map(|l| {
                let mut pts = Vec::new();
                for e in l {
                    let f = |t: f64| e.seg.at(t);
                    let mut ts = Vec::new();
                    pts.push(e.seg.start());
                    flatten(&f, 0.0, 1.0, tol, &mut ts);
                    pts.extend(ts.iter().map(|t| f(*t)));
                }
                pts
            })
            .collect();
        crate::fill::triangles(&polys, out);
    }
    Ok(())
}

/// What the placed shapes stay within.
pub(crate) fn bounds(rail: &Rail<'_>, places: &[Place<'_>]) -> Option<Aabb> {
    let path = rail.chain.segs.iter().map(Seg::bbox).reduce(Aabb::union)?;
    let tol = locus_geom::EXPORT_TOL;
    let grown = |b: Aabb, r: f64| {
        let r = Vec2::new(r + tol, r + tol);
        Aabb::from_points(b.min - r, b.max + r)
    };
    places
        .iter()
        .map(|p| {
            let (across, round) = p.art.reach();
            match p.lie {
                // A mitre reaches further out, along the path's direction.
                Lie::Along {
                    k, miter, offset, ..
                } => {
                    let m = miter.0.abs().max(miter.1.abs());
                    grown(path, (across * k + offset.abs()) * m.hypot(1.0))
                }
                Lie::Rigid { at, k, .. } => grown(Aabb::from_points(at, at), round * k),
            }
        })
        .reduce(Aabb::union)
}

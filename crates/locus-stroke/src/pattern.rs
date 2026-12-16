// SPDX-License-Identifier: AGPL-3.0-or-later

//! Pattern brushes (#433, ADR 0019): tiles repeated along a path, with
//! optional tiles at its corners and ends.
//!
//! The path is cut at every corner that has a tile (a turn of more than
//! [`CORNER_TURN`], as dashes are). The tile sits whole on the corner, along
//! the bisector, and takes half its length from the path on either side. At
//! a corner without a tile the side tiles either side are mitred, like a
//! picture frame's, so that they meet along the bisector.

use crate::art::{Artwork, Lie, Place, Rail};
use crate::brush::{BrushKind, BrushUse, PatternFit};
use crate::{CORNER_TURN, Chain, Limits, StrokeError};
use core::f64::consts::PI;
use locus_geom::Vec2;
use locus_region::Seg;

/// The tiles of a pattern brush.
pub(crate) struct Tiles<'a> {
    side: &'a Artwork,
    outer: Option<&'a Artwork>,
    inner: Option<&'a Artwork>,
    start: Option<&'a Artwork>,
    end: Option<&'a Artwork>,
    fit: PatternFit,
    spacing: f64,
    flip: (bool, bool),
    k: f64,
    offset: f64,
    mirror: bool,
}

/// The steepest mitre: a corner that turns by about 143°. Sharper ones
/// would reach too far out.
const MAX_MITER_SLOPE: f64 = 3.0;

/// Where a run of side tiles ends.
#[derive(Clone, Copy)]
struct Cut {
    s: f64,
    /// What a corner or end tile takes from the path on each side.
    take: f64,
    /// Without a tile: the tangent of half the turn.
    miter: f64,
}

impl Cut {
    fn at(s: f64) -> Self {
        Self {
            s,
            take: 0.0,
            miter: 0.0,
        }
    }
}

/// How far the path turns from `a` to `b`.
fn turn(a: &Seg, b: &Seg) -> f64 {
    let (ta, tb) = (a.tangent(1.0), b.tangent(0.0));
    ta.cross(tb).atan2(ta.dot(tb))
}

impl<'a> Tiles<'a> {
    pub fn of(kind: &'a BrushKind, u: &BrushUse) -> Option<Self> {
        let BrushKind::Pattern {
            side,
            outer,
            inner,
            start,
            end,
            fit,
            spacing,
            offset,
            mirror,
            ..
        } = kind
        else {
            return None;
        };
        // Flipped along, the path's end gets the start tile.
        let (start, end) = if u.flip_along {
            (end, start)
        } else {
            (start, end)
        };
        Some(Self {
            side,
            outer: outer.as_ref(),
            inner: inner.as_ref(),
            start: start.as_ref(),
            end: end.as_ref(),
            fit: *fit,
            spacing: spacing * u.scale,
            flip: (u.flip_along, u.flip_across),
            k: u.scale,
            // Not scaled: the distance is what the user typed, at any Size.
            offset: *offset,
            mirror: *mirror,
        })
    }

    /// The tile for a corner that turns by `turn`: the tiles' top (the left
    /// of the path) is outside where the path turns right.
    fn corner(&self, turn: f64) -> Option<&'a Artwork> {
        if (turn < 0.0) != self.flip.1 {
            self.outer
        } else {
            self.inner
        }
    }

    /// A closed `chain` from where its tiles should start: a corner.
    pub fn start_chain(&self, chain: &Chain) -> Option<Chain> {
        let n = chain.segs.len();
        if !chain.closed || n == 0 {
            return None;
        }
        let at = |i: usize| turn(&chain.segs[(i + n - 1) % n], &chain.segs[i]);
        let first = (0..n).find(|i| at(*i).abs() > CORNER_TURN)?;
        let mut segs = chain.segs.clone();
        segs.rotate_left(first);
        Some(Chain { segs, closed: true })
    }

    /// The copies along `rail`, in paint order.
    ///
    /// # Errors
    /// [`StrokeError::Limit`] past `limits.dashes` tiles (§6.2.1).
    pub fn places(&self, rail: &Rail<'_>, limits: &Limits) -> Result<Vec<Place<'a>>, StrokeError> {
        let total = rail.total();
        let segs = &rail.chain.segs;
        let closed = rail.chain.closed;
        let mut out: Vec<Place<'a>> = Vec::new();
        let mut cuts: Vec<Cut> = Vec::new();
        let mut corners: Vec<Place<'a>> = Vec::new();
        for (i, w) in segs.windows(2).enumerate() {
            let t = turn(&w[0], &w[1]);
            if let (true, Some(s)) = (t.abs() > CORNER_TURN, rail.cum.get(i + 1)) {
                cuts.push(self.cut(*s, &w[0], &w[1], t, &mut corners));
            }
        }
        let mut first = Cut::at(0.0);
        let mut last = Cut::at(total);
        // One smooth run round and back: whole tiles only.
        let mut whole = false;
        if let (true, Some(a), Some(b)) = (closed, segs.last(), segs.first()) {
            let t = turn(a, b);
            if t.abs() > CORNER_TURN {
                first = self.cut(0.0, a, b, t, &mut corners);
                last = Cut { s: total, ..first };
            } else {
                whole = cuts.is_empty();
            }
        } else {
            let len = |t: Option<&Artwork>| t.map_or(0.0, |t| t.length * self.k);
            let (a, b) = (len(self.start), len(self.end));
            // Two end tiles on a path too short for both share it.
            let f = if a + b > total { total / (a + b) } else { 1.0 };
            (first.take, last.take) = (a * f, b * f);
            let mut tile = |t: Option<&'a Artwork>, s0: f64, s1: f64| {
                if let Some(art) = t
                    && s1 > s0
                {
                    out.push(self.along(art, s0, s1, (0.0, 0.0), self.flip));
                }
            };
            tile(self.start, 0.0, first.take);
            tile(self.end, total - last.take, total);
        }
        cuts.insert(0, first);
        cuts.push(last);
        for w in cuts.windows(2) {
            let room = limits.dashes.saturating_sub(out.len() + corners.len());
            self.side(&w[0], &w[1], whole, room, &mut out)?;
        }
        if out.len() + corners.len() > limits.dashes {
            return Err(StrokeError::Limit {
                what: "pattern tiles",
                count: out.len() + corners.len(),
            });
        }
        out.extend(corners);
        Ok(out)
    }

    /// The corner at length `s`, with its tile if it has one.
    fn cut(&self, s: f64, a: &Seg, b: &Seg, t: f64, corners: &mut Vec<Place<'a>>) -> Cut {
        match self.corner(t) {
            Some(art) => {
                corners.push(self.at_corner(art, a, b));
                Cut {
                    s,
                    take: art.length * self.k * 0.5,
                    miter: 0.0,
                }
            }
            None => Cut {
                s,
                take: 0.0,
                miter: (t * 0.5).tan().clamp(-MAX_MITER_SLOPE, MAX_MITER_SLOPE),
            },
        }
    }

    fn along(
        &self,
        art: &'a Artwork,
        s0: f64,
        s1: f64,
        miter: (f64, f64),
        flip: (bool, bool),
    ) -> Place<'a> {
        Place::new(
            art,
            Lie::Along {
                s0,
                s1,
                k: self.k,
                start: 0.0,
                end: 0.0,
                flip,
                miter,
                taper: (0.0, 0.0),
                offset: self.offset,
            },
        )
    }

    fn at_corner(&self, art: &'a Artwork, a: &Seg, b: &Seg) -> Place<'a> {
        let t = turn(a, b);
        // A path that turns straight back has no bisector to lie along.
        let half = if t.abs() >= PI - 1e-9 { 0.0 } else { t * 0.5 };
        Place::new(
            art,
            Lie::Rigid {
                // Out along the bisector, to meet the offset sides.
                at: b.start()
                    + Vec2::from_angle(a.tangent(1.0).angle() + half).perp()
                        * (self.offset / half.cos().max(0.25)),
                angle: a.tangent(1.0).angle() + half,
                k: self.k,
                flip: self.flip,
            },
        )
    }

    /// Side tiles from `from` to `to`.
    fn side(
        &self,
        from: &Cut,
        to: &Cut,
        whole: bool,
        room: usize,
        out: &mut Vec<Place<'a>>,
    ) -> Result<(), StrokeError> {
        let (a, b) = (from.s + from.take, to.s - to.take);
        let span = b - a;
        // A corner's or an end's tile may leave nothing.
        if span <= 1e-6 {
            return Ok(());
        }
        let tile = self.side.length * self.k;
        let pitch = tile + self.spacing;
        let count = match self.fit {
            PatternFit::Stretch => (span / pitch).round(),
            PatternFit::Approximate if whole => (span / pitch).round(),
            // Half a gap at either end.
            PatternFit::AddSpace | PatternFit::Approximate => (span / pitch + 1e-9).floor(),
        }
        .max(1.0);
        if count > room as f64 {
            return Err(StrokeError::Limit {
                what: "pattern tiles",
                count: count.min(1e9) as usize,
            });
        }
        let step = span / count;
        let (step, tile, start) = match self.fit {
            // The gaps stretch with the tiles.
            PatternFit::Stretch => (step, step * (tile / pitch), a),
            PatternFit::Approximate if whole => (step, step * (tile / pitch), a),
            PatternFit::AddSpace => (step, tile.min(span), a),
            PatternFit::Approximate if pitch > span => (span, tile.min(span), a),
            PatternFit::Approximate => (pitch, tile, a + (span - pitch * count) * 0.5),
        };
        let gap = (step - tile) * 0.5;
        // Only tiles that reach the corner are mitred, and no tile loses
        // more than most of itself: its ends stay in order at any height.
        let reach = (self.side.reach().0 * self.k + self.offset.abs()).max(1e-9);
        let most = if count > 1.0 { 0.95 } else { 0.475 } * tile / reach;
        let slope = |c: &Cut, at: f64| {
            if (c.s - at).abs() <= 1e-6 {
                c.miter.clamp(-most, most)
            } else {
                0.0
            }
        };
        for i in 0..count as usize {
            let s = start + step * i as f64 + gap;
            let miter = (slope(from, s), slope(to, s + tile));
            let flip = (self.flip.0, self.flip.1 != (self.mirror && i % 2 == 1));
            out.push(self.along(self.side, s, s + tile, miter, flip));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::art::{ArtSeg, ArtShape};
    use crate::brush::ArtColour;

    fn tile(length: f64) -> Artwork {
        Artwork {
            length,
            shapes: vec![ArtShape {
                loops: vec![vec![ArtSeg::Line {
                    a: Vec2::ZERO,
                    b: Vec2::new(length, 0.0),
                }]],
                closed: false,
                width: Some(0.2),
                colour: None,
            }],
        }
    }

    fn kind(fit: PatternFit, spacing: f64, corners: bool, ends: bool) -> BrushKind {
        BrushKind::Pattern {
            mirror: false,
            offset: 0.0,
            side: tile(3.0),
            outer: corners.then(|| tile(2.0)),
            inner: corners.then(|| tile(1.0)),
            start: ends.then(|| tile(4.0)),
            end: ends.then(|| tile(5.0)),
            fit,
            spacing,
            colour: ArtColour::Keep,
        }
    }

    fn path(pts: &[(f64, f64)], closed: bool) -> Chain {
        let n = pts.len();
        Chain {
            segs: (0..if closed { n } else { n - 1 })
                .map(|i| Seg::Line {
                    a: Vec2::new(pts[i].0, pts[i].1),
                    b: Vec2::new(pts[(i + 1) % n].0, pts[(i + 1) % n].1),
                })
                .collect(),
            closed,
        }
    }

    /// (tile length, from, to) of the bent tiles; (length, x, y, degrees) of
    /// the corners.
    type Spans = Vec<(f64, f64, f64)>;
    type Corners = Vec<(f64, f64, f64, f64)>;

    fn run(kind: &BrushKind, u: &BrushUse, chain: &Chain) -> (Spans, Corners) {
        let t = Tiles::of(kind, u).unwrap();
        let turned = t.start_chain(chain).unwrap_or_else(|| chain.clone());
        let rail = Rail::new(&turned);
        let mut r = (Vec::new(), Vec::new());
        for p in t.places(&rail, &Limits::default()).unwrap() {
            match p.lie {
                Lie::Along { s0, s1, .. } => r.0.push((p.art.length, s0, s1)),
                Lie::Rigid { at, angle, .. } => {
                    r.1.push((p.art.length, at.x, at.y, angle.to_degrees()));
                }
            }
        }
        r
    }

    #[test]
    fn the_three_fits_fill_a_span() {
        let c = path(&[(0.0, 0.0), (10.0, 0.0)], false);
        let u = BrushUse::new(0);
        let spans = |f, g| run(&kind(f, g, false, false), &u, &c).0;
        let close = |a: &[(f64, f64, f64)], b: &[(f64, f64)]| {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(x, y)| (x.1 - y.0).abs() < 1e-9 && (x.2 - y.1).abs() < 1e-9)
        };
        let k = 10.0 / 3.0;
        assert!(close(
            &spans(PatternFit::Stretch, 0.0),
            &[(0.0, k), (k, 2.0 * k), (2.0 * k, 10.0)]
        ));
        // 1 mm over, shared as gaps.
        let g = 1.0 / 6.0;
        assert!(close(
            &spans(PatternFit::AddSpace, 0.0),
            &[(g, 3.0 + g), (k + g, k + 3.0 + g), (2.0 * k + g, 10.0 - g)]
        ));
        // Own size, the run centred.
        assert!(close(
            &spans(PatternFit::Approximate, 0.0),
            &[(0.5, 3.5), (3.5, 6.5), (6.5, 9.5)]
        ));
        // Spacing counts: pitch 5, two tiles of 3 in gaps of 2.
        for f in [
            PatternFit::Stretch,
            PatternFit::AddSpace,
            PatternFit::Approximate,
        ] {
            assert!(close(&spans(f, 2.0), &[(1.0, 4.0), (6.0, 9.0)]), "{f:?}");
        }
        // A path shorter than a tile has one, squeezed.
        let short = path(&[(0.0, 0.0), (2.0, 0.0)], false);
        for f in [
            PatternFit::Stretch,
            PatternFit::AddSpace,
            PatternFit::Approximate,
        ] {
            let s = run(&kind(f, 0.0, false, false), &u, &short).0;
            assert!(close(&s, &[(0.0, 2.0)]), "{f:?}");
        }
    }

    #[test]
    fn corners_and_ends_have_their_tiles() {
        // Right at (10, 0)… left at (10, -8).
        let c = path(
            &[(0.0, 0.0), (10.0, 0.0), (10.0, -8.0), (20.0, -8.0)],
            false,
        );
        let k = kind(PatternFit::Stretch, 0.0, true, true);
        let (s, at) = run(&k, &BrushUse::new(0), &c);
        assert_eq!(s[0], (4.0, 0.0, 4.0), "start tile");
        assert_eq!(s[1], (5.0, 23.0, 28.0), "end tile");
        // Outer (2 mm) turning right, inner (1 mm) turning left.
        assert_eq!(at.len(), 2);
        assert_eq!(at[0].0, 2.0);
        assert!((at[0].1 - 10.0).abs() < 1e-9 && (at[0].3 + 45.0).abs() < 1e-9);
        assert_eq!(at[1].0, 1.0);
        assert!((at[1].2 + 8.0).abs() < 1e-9 && (at[1].3 + 45.0).abs() < 1e-9);
        // Between them: 4 to 9, 11 to 17.5, 18.5 to 23.
        let sides: Vec<_> = s[2..].iter().map(|t| (t.1, t.2)).collect();
        assert!((sides[0].0 - 4.0).abs() < 1e-9);
        for x in [9.0, 11.0, 17.5, 18.5, 23.0] {
            let near = |v: f64| (v - x).abs() < 1e-9;
            assert!(sides.iter().any(|t| near(t.0) || near(t.1)), "{x}");
        }
        // Flipped across, the top is on the right: the corners swap.
        let mut u = BrushUse::new(0);
        u.flip_across = true;
        let (_, at) = run(&k, &u, &c);
        assert_eq!((at[0].0, at[1].0), (1.0, 2.0));
        // Flipped along, the end gets the start tile.
        u.flip_along = true;
        let (s, _) = run(&k, &u, &c);
        assert_eq!((s[0].0, s[1].0), (5.0, 4.0));
    }

    /// A closed path starts at a corner, so every side's tiles come out
    /// alike; corners without a tile are mitred.
    #[test]
    fn closed_paths_start_at_a_corner() {
        // The path's own start is halfway along a side.
        let pts = [(4.0, 0.0), (9.0, 0.0), (9.0, 9.0), (0.0, 9.0), (0.0, 0.0)];
        let c = path(&pts, true);
        let u = BrushUse::new(0);
        // Counter-clockwise: all left turns.
        let (s, at) = run(&kind(PatternFit::Stretch, 0.0, true, true), &u, &c);
        assert_eq!(at.len(), 4);
        // 8 mm a side: three tiles each, no end tiles.
        assert_eq!(s.len(), 12);
        assert!(s.iter().all(|t| (t.2 - t.1 - 8.0 / 3.0).abs() < 1e-9));
        let k = kind(PatternFit::Approximate, 0.0, false, false);
        let (s, at) = run(&k, &u, &c);
        assert!(at.is_empty());
        assert_eq!(s.len(), 12);
        let t = Tiles::of(&k, &u).unwrap();
        let turned = t.start_chain(&c).unwrap();
        assert!(turned.segs[0].start().distance(Vec2::new(9.0, 0.0)) < 1e-9);
        let rail = Rail::new(&turned);
        let miters: Vec<(f64, f64)> = t
            .places(&rail, &Limits::default())
            .unwrap()
            .iter()
            .filter_map(|p| match p.lie {
                Lie::Along { miter, .. } => Some(miter),
                Lie::Rigid { .. } => None,
            })
            .collect();
        for m in miters.chunks(3) {
            assert!((m[0].0 - 1.0).abs() < 1e-9 && m[0].1 == 0.0, "{m:?}");
            assert_eq!(m[1], (0.0, 0.0));
            assert!(m[2].0 == 0.0 && (m[2].1 - 1.0).abs() < 1e-9, "{m:?}");
        }
    }

    #[test]
    fn the_count_is_bounded() {
        let c = path(&[(0.0, 0.0), (1e6, 0.0)], false);
        let k = kind(PatternFit::Stretch, 0.0, false, false);
        let t = Tiles::of(&k, &BrushUse::new(0)).unwrap();
        let rail = Rail::new(&c);
        assert!(matches!(
            t.places(&rail, &Limits::default()),
            Err(StrokeError::Limit { .. })
        ));
    }
}

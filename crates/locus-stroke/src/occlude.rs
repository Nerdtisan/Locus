// SPDX-License-Identifier: AGPL-3.0-or-later

//! Translucent artwork brushes (#613, ADR 0019): a brush's shapes are
//! painted in order, so where a later shape covers an earlier one the
//! earlier one is hidden. Drawn opaque that needs nothing; drawn
//! translucent, each shape would show through the ones above it. This cuts
//! every filled shape by the shapes painted after it, once per brush in
//! the artwork's own space, so each copy of the artwork paints every point
//! once. The canvas and every export draw the cut artwork, so what is seen
//! is what is cut or plotted.
//!
//! Limits, as decided for #613: separate copies (scatter copies, pattern
//! tiles) are not cut by each other, and a stroked shape (a pen path) is
//! never cut, though it does cut the filled shapes under it. Past
//! [`crate::MAX_ART_PIECES`] the brush is left as it was, never refused.

use crate::art::{ArtSeg, ArtShape, Artwork};
use crate::brush::{Brush, BrushKind};
use crate::{Cap, Chain, Join, MAX_ART_PIECES, tube};
use locus_geom::{Aabb, Cubic};
use locus_region::{Area, BoolOp, Edge, Loop, Seg, boolean, union_all};

/// How closely a cut follows a curved shape, mm.
const TOL: f64 = 1e-3;

/// `segs` as region edges: lines and arcs as they are, cubics lowered to
/// arcs within [`TOL`], closed with a line back to the start.
fn edges(segs: &[ArtSeg]) -> Vec<Edge> {
    let mut out: Vec<Edge> = Vec::new();
    for s in segs {
        match *s {
            ArtSeg::Line { a, b } => out.push(Edge {
                seg: Seg::Line { a, b },
                source: 0,
            }),
            ArtSeg::Arc {
                center,
                radius,
                start,
                sweep,
            } => out.push(Edge {
                seg: Seg::Arc {
                    center,
                    radius,
                    start,
                    sweep,
                },
                source: 0,
            }),
            ArtSeg::Cubic { p0, c0, c1, p1 } => {
                crate::vary::lower(&Cubic::new(p0, c0, c1, p1), TOL, 0, &mut out);
            }
        }
    }
    out
}

/// What `s` covers: a filled shape's area, or a stroked path's tube.
fn area(s: &ArtShape) -> Area {
    match s.width {
        None => {
            let mut loops: Vec<Loop> = Vec::new();
            for l in &s.loops {
                let mut e = edges(l);
                if let (Some(a), Some(b)) = (e.first(), e.last())
                    && a.seg.start().distance(b.seg.end()) > TOL
                {
                    let (p, q) = (b.seg.end(), a.seg.start());
                    e.push(Edge {
                        seg: Seg::Line { a: p, b: q },
                        source: 0,
                    });
                }
                if !e.is_empty() {
                    loops.push(Loop { edges: e });
                }
            }
            boolean(&Area { loops }, &Area::default(), BoolOp::Union)
        }
        Some(w) => {
            let loops = s
                .loops
                .iter()
                .flat_map(|l| {
                    let c = Chain {
                        segs: edges(l).into_iter().map(|e| e.seg).collect(),
                        closed: s.closed,
                    };
                    tube(&c, w * 0.5, Cap::Round, Join::Round)
                })
                .collect();
            boolean(&Area { loops }, &Area::default(), BoolOp::Union)
        }
    }
}

fn bounds(a: &Area) -> Option<Aabb> {
    a.loops
        .iter()
        .flat_map(|l| &l.edges)
        .map(|e| e.seg.bbox())
        .reduce(Aabb::union)
}

fn art_seg(s: &Seg) -> ArtSeg {
    match *s {
        Seg::Line { a, b } => ArtSeg::Line { a, b },
        Seg::Arc {
            center,
            radius,
            start,
            sweep,
        } => ArtSeg::Arc {
            center,
            radius,
            start,
            sweep,
        },
    }
}

/// `art` with each filled shape cut by the shapes painted after it, or
/// `None` when nothing overlaps or the cut would pass the piece limit
/// (the artwork is then drawn as it is).
#[must_use]
pub fn occluded(art: &Artwork) -> Option<Artwork> {
    let n = art.shapes.len();
    if n < 2 {
        return None;
    }
    let areas: Vec<Area> = art.shapes.iter().map(area).collect();
    let boxes: Vec<Option<Aabb>> = areas.iter().map(bounds).collect();
    let mut shapes = Vec::with_capacity(n);
    let mut changed = false;
    for (i, s) in art.shapes.iter().enumerate() {
        let above: Vec<Area> = (i + 1..n)
            .filter(|&j| match (boxes[i], boxes[j]) {
                (Some(a), Some(b)) => {
                    a.min.x <= b.max.x
                        && b.min.x <= a.max.x
                        && a.min.y <= b.max.y
                        && b.min.y <= a.max.y
                }
                _ => false,
            })
            .map(|j| areas[j].clone())
            .collect();
        if s.width.is_some() || above.is_empty() {
            shapes.push(s.clone());
            continue;
        }
        let cut = boolean(&areas[i], &union_all(&above), BoolOp::Subtract);
        if cut == areas[i] {
            shapes.push(s.clone());
            continue;
        }
        changed = true;
        if cut.loops.is_empty() {
            continue; // hidden altogether
        }
        shapes.push(ArtShape {
            loops: cut
                .loops
                .iter()
                .map(|l| l.edges.iter().map(|e| art_seg(&e.seg)).collect())
                .collect(),
            closed: false,
            width: None,
            colour: s.colour,
        });
    }
    let pieces: usize = shapes
        .iter()
        .map(|s| s.loops.iter().map(Vec::len).sum::<usize>())
        .sum();
    if !changed || pieces > MAX_ART_PIECES {
        return None;
    }
    let out = Artwork {
        length: art.length,
        shapes,
    };
    out.validate().is_ok().then_some(out)
}

impl Brush {
    /// This brush with each artwork [`occluded`], for drawing it
    /// translucent; `None` when nothing changes.
    #[must_use]
    pub fn occluded(&self) -> Option<Brush> {
        let mut b = self.clone();
        let mut any = false;
        let mut cut = |a: &mut Artwork| {
            if let Some(o) = occluded(a) {
                *a = o;
                any = true;
            }
        };
        match &mut b.kind {
            BrushKind::Calligraphic { .. } => return None,
            BrushKind::Art { art, .. } | BrushKind::Scatter { art, .. } => cut(art),
            BrushKind::Pattern {
                side,
                outer,
                inner,
                start,
                end,
                ..
            } => {
                cut(side);
                for a in [outer, inner, start, end].into_iter().flatten() {
                    cut(a);
                }
            }
        }
        (any && b.validate().is_ok()).then_some(b)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // fixtures built in the test
mod tests {
    use super::*;
    use locus_geom::Vec2;

    fn square(x: f64, y: f64, s: f64, colour: [u8; 3]) -> ArtShape {
        let p = |a: f64, b: f64| Vec2::new(x + a, y + b);
        let pts = [p(0.0, 0.0), p(s, 0.0), p(s, s), p(0.0, s)];
        ArtShape {
            loops: vec![
                (0..4)
                    .map(|i| ArtSeg::Line {
                        a: pts[i],
                        b: pts[(i + 1) % 4],
                    })
                    .collect(),
            ],
            closed: false,
            width: None,
            colour: Some(colour),
        }
    }

    fn filled_area(a: &Artwork, i: usize) -> f64 {
        area(&a.shapes[i]).area()
    }

    /// Two overlapping squares: the lower one loses the overlap, the upper
    /// one is untouched, and together they cover the same as before.
    #[test]
    fn the_lower_shape_loses_what_the_upper_covers() {
        let art = Artwork {
            length: 20.0,
            shapes: vec![
                square(0.0, 0.0, 10.0, [255, 0, 0]),
                square(5.0, 5.0, 10.0, [0, 0, 255]),
            ],
        };
        let o = occluded(&art).unwrap();
        assert_eq!(o.shapes.len(), 2);
        assert!((filled_area(&o, 0) - 75.0).abs() < 1e-6);
        assert_eq!(o.shapes[1], art.shapes[1]);
        assert_eq!(o.shapes[0].colour, Some([255, 0, 0]));
        let union = union_all(&[area(&o.shapes[0]), area(&o.shapes[1])]).area();
        assert!((union - 175.0).abs() < 1e-6);
    }

    /// A shape hidden altogether is dropped; apart, nothing changes.
    #[test]
    fn hidden_shapes_go_and_apart_nothing_changes() {
        let hidden = Artwork {
            length: 20.0,
            shapes: vec![
                square(2.0, 2.0, 3.0, [1, 1, 1]),
                square(0.0, 0.0, 10.0, [2, 2, 2]),
            ],
        };
        assert_eq!(occluded(&hidden).unwrap().shapes.len(), 1);
        let apart = Artwork {
            length: 30.0,
            shapes: vec![
                square(0.0, 0.0, 5.0, [1, 1, 1]),
                square(20.0, 0.0, 5.0, [2, 2, 2]),
            ],
        };
        assert_eq!(occluded(&apart), None);
    }

    /// Past the piece limit the artwork is left as it was: no panic, no cut.
    #[test]
    fn past_the_piece_limit_it_fails_soft() {
        // A comb of thin teeth over a bar: cutting the bar makes far more
        // than MAX_ART_PIECES pieces.
        let mut shapes = vec![square(0.0, 0.0, 1000.0, [9, 9, 9])];
        shapes.extend(
            (0..(MAX_ART_PIECES / 4 - 1))
                .map(|i| square(i as f64 * 2.0 - 1.0, 400.0, 1.0, [1, 2, 3])),
        );
        let art = Artwork {
            length: 1000.0,
            shapes,
        };
        assert!(art.validate().is_ok());
        assert_eq!(occluded(&art), None);
    }
}

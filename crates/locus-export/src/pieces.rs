// SPDX-License-Identifier: AGPL-3.0-or-later
//! A model's Béziers as lines and arcs, made once (#837).

use std::collections::BTreeMap;

use locus_geom::{Cubic, EXPORT_TOL, Piece};

use crate::pipeline::Shape;

/// The pieces of each Bézier, within [`EXPORT_TOL`], with the direction of
/// each. The check before export and the bed preview both need them, and
/// they take about a second each on a large trace.
///
/// They are found by the curve's exact control points, so a curve that was
/// moved or changed since is simply not here, and its pieces are made then.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pieces(BTreeMap<[u64; 8], Vec<(Piece, bool)>>);

fn key(c: &Cubic) -> [u64; 8] {
    [c.p0, c.c0, c.c1, c.p1]
        .map(|p| [p.x.to_bits(), p.y.to_bits()])
        .as_flattened()
        .try_into()
        .unwrap_or_default()
}

impl Pieces {
    /// Make and keep the pieces of `c`.
    pub(crate) fn add(&mut self, c: &Cubic) {
        self.0
            .entry(key(c))
            .or_insert_with(|| c.to_pieces_oriented(EXPORT_TOL));
    }

    /// [`Shape::pieces`], with a Bézier's kept ones where there are any.
    pub(crate) fn shapes(&self, shape: &Shape) -> Vec<Shape> {
        match shape {
            Shape::Cubic(c) => self
                .oriented(c)
                .into_iter()
                .map(|(p, _)| match p {
                    Piece::Line(l) => Shape::Line(l),
                    Piece::Arc(a) => Shape::Arc(a),
                })
                .collect(),
            other => vec![*other],
        }
    }

    /// The kept pieces of `c`, or new ones.
    pub(crate) fn oriented(&self, c: &Cubic) -> Vec<(Piece, bool)> {
        self.0
            .get(&key(c))
            .cloned()
            .unwrap_or_else(|| c.to_pieces_oriented(EXPORT_TOL))
    }
}

#[cfg(test)]
mod tests {
    use locus_geom::Vec2;

    use super::*;

    /// #837: kept pieces are exactly what the curve makes, and a curve that
    /// differs in any point is not answered with another's.
    #[test]
    fn kept_pieces_are_the_curves_own() {
        let v = Vec2::new;
        let c = Cubic {
            p0: v(0.0, 0.0),
            c0: v(10.0, 30.0),
            c1: v(30.0, -20.0),
            p1: v(40.0, 0.0),
        };
        let mut pieces = Pieces::default();
        pieces.add(&c);
        assert_eq!(pieces.oriented(&c), c.to_pieces_oriented(EXPORT_TOL));
        assert_eq!(pieces.shapes(&Shape::Cubic(c)), Shape::Cubic(c).pieces());
        for moved in [
            Cubic {
                p0: v(0.0, 1.0),
                ..c
            },
            Cubic {
                c0: v(10.0, 31.0),
                ..c
            },
            Cubic {
                c1: v(30.0, -21.0),
                ..c
            },
            Cubic {
                p1: v(40.0, 1.0),
                ..c
            },
        ] {
            assert_eq!(
                pieces.oriented(&moved),
                moved.to_pieces_oriented(EXPORT_TOL)
            );
        }
    }
}

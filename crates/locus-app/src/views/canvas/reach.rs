// SPDX-License-Identifier: AGPL-3.0-or-later
//! Which points the lit curves run over (#926), asked every frame something is
//! pointed at, so without measuring every point against every curve.

use crate::hit;
use crate::scene::Shape;
use locus_geom::{Aabb, Arc, Line, Vec2};
use std::cell::OnceCell;

/// The flattening `Cubic::distance_to` measures by (mm).
const FLAT: f64 = 1e-3;
/// A part is no bigger than this many reaches, and a cell is as big.
const CELL: f64 = 4.0;
const MAX_DEPTH: u32 = 48;

/// The lit curves cut into small parts, filed by where they are.
pub(crate) struct Reach {
    reach: f64,
    lo: Vec2,
    hi: Vec2,
    cell: f64,
    cols: usize,
    parts: Vec<Part>,
    /// Row by row, the parts that come within reach of each cell.
    cells: Vec<Vec<usize>>,
}

struct Part {
    /// Its bounds grown by the reach: a point outside is not near it.
    near: Aabb,
    shape: Shape,
    /// A cubic's chain, made when a point first falls in `near`.
    flat: OnceCell<Vec<Vec2>>,
}

impl Part {
    /// Does the part pass within `reach` of `p`? Stops at the first piece
    /// of it that does.
    fn within(&self, p: Vec2, reach: f64) -> bool {
        let Shape::Cubic(c) = self.shape else {
            return hit::distance(&self.shape, p) <= reach;
        };
        // The ends are on the chain, and most points reached are at one.
        if p.distance(c.p0) <= reach || p.distance(c.p1) <= reach {
            return true;
        }
        let chain = self.flat.get_or_init(|| c.flatten(FLAT));
        chain.windows(2).any(|w| {
            let (a, b) = (w[0], w[1]);
            a.x.min(b.x) - reach <= p.x
                && a.x.max(b.x) + reach >= p.x
                && a.y.min(b.y) - reach <= p.y
                && a.y.max(b.y) + reach >= p.y
                && Line::new(a, b).distance_to(p) <= reach
        })
    }
}

impl Reach {
    /// For asking about points in `lo..hi`; what is out of reach of that
    /// window is left out.
    pub(crate) fn new(lit: &[Shape], reach: f64, (lo, hi): (Vec2, Vec2)) -> Self {
        let cell = CELL * reach;
        // The window is a screen's worth of reaches, so these stay small.
        let count = |span: f64| (span / cell) as usize + 1;
        let (cols, rows) = (count(hi.x - lo.x), count(hi.y - lo.y));
        let mut out = Self {
            reach,
            lo,
            hi,
            cell,
            cols,
            parts: Vec::new(),
            cells: vec![Vec::new(); cols * rows],
        };
        for &shape in lit {
            out.add(shape, 0);
        }
        out
    }

    /// Does a lit curve pass within reach of `p`?
    pub(crate) fn runs_over(&self, p: Vec2) -> bool {
        let inside = p.x >= self.lo.x && p.x <= self.hi.x && p.y >= self.lo.y && p.y <= self.hi.y;
        if !inside {
            return false;
        }
        let at = self.row(p.y) * self.cols + self.col(p.x);
        self.cells.get(at).is_some_and(|near| {
            near.iter().filter_map(|&k| self.parts.get(k)).any(|part| {
                let b = part.near;
                let boxed = p.x >= b.min.x && p.x <= b.max.x && p.y >= b.min.y && p.y <= b.max.y;
                boxed && part.within(p, self.reach)
            })
        })
    }

    fn col(&self, x: f64) -> usize {
        (((x - self.lo.x) / self.cell).max(0.0) as usize).min(self.cols - 1)
    }

    fn row(&self, y: f64) -> usize {
        let rows = self.cells.len() / self.cols;
        (((y - self.lo.y) / self.cell).max(0.0) as usize).min(rows - 1)
    }

    /// File `shape`, halved until its parts are small, leaving out what is
    /// out of reach of the window.
    fn add(&mut self, shape: Shape, depth: u32) {
        let b = shape.bbox();
        let grow = Vec2::new(self.reach, self.reach);
        let near = Aabb::from_points(b.min - grow, b.max + grow);
        let seen = near.max.x >= self.lo.x
            && near.min.x <= self.hi.x
            && near.max.y >= self.lo.y
            && near.min.y <= self.hi.y;
        if !seen {
            return;
        }
        let size = (b.max.x - b.min.x).max(b.max.y - b.min.y);
        if size > self.cell && depth < MAX_DEPTH {
            for half in halves(shape) {
                self.add(half, depth + 1);
            }
            return;
        }
        let k = self.parts.len();
        self.parts.push(Part {
            near,
            shape,
            flat: OnceCell::new(),
        });
        for row in self.row(near.min.y)..=self.row(near.max.y) {
            for col in self.col(near.min.x)..=self.col(near.max.x) {
                if let Some(cell) = self.cells.get_mut(row * self.cols + col) {
                    cell.push(k);
                }
            }
        }
    }
}

fn halves(shape: Shape) -> [Shape; 2] {
    match shape {
        Shape::Point(_) => [shape, shape],
        Shape::Line(l) => {
            let mid = (l.a + l.b) * 0.5;
            [Line::new(l.a, mid), Line::new(mid, l.b)].map(Shape::Line)
        }
        Shape::Circle(c) => {
            let across = Vec2::new(c.radius, 0.0);
            let (a, b) = (c.center + across, c.center - across);
            [(a, b), (b, a)].map(|(start, end)| {
                Shape::Arc(Arc {
                    center: c.center,
                    start,
                    end,
                })
            })
        }
        Shape::Arc(a) => {
            let mid = a.eval(0.5);
            [(a.start, mid), (mid, a.end)].map(|(start, end)| {
                Shape::Arc(Arc {
                    center: a.center,
                    start,
                    end,
                })
            })
        }
        // Halved as `flatten` halves, so the chains are the whole curve's.
        Shape::Cubic(c) => {
            let (a, b) = c.split(0.5);
            [Shape::Cubic(a), Shape::Cubic(b)]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use locus_geom::{Circle, Cubic};

    /// Numbers in `0..1`, the same on every run.
    struct Rand(u64);

    impl Rand {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }

        fn point(&mut self) -> Vec2 {
            Vec2::new(self.next() * 200.0 - 100.0, self.next() * 200.0 - 100.0)
        }

        fn shape(&mut self) -> Shape {
            let a = self.point();
            let near = |r: &mut Self| a + (r.point() * 0.2);
            match (self.next() * 5.0) as u32 {
                0 => Shape::Line(Line::new(a, self.point())),
                1 => Shape::Circle(Circle {
                    center: a,
                    radius: 0.5 + self.next() * 40.0,
                }),
                2 => {
                    let r = 1.0 + self.next() * 40.0;
                    let at = |t: f64| a + Vec2::new(t.cos(), t.sin()) * r;
                    Shape::Arc(Arc {
                        center: a,
                        start: at(self.next() * 6.0),
                        end: at(self.next() * 6.0),
                    })
                }
                3 => Shape::Cubic(Cubic {
                    p0: a,
                    c0: self.point(),
                    c1: self.point(),
                    p1: self.point(),
                }),
                _ => Shape::Cubic(Cubic {
                    p0: a,
                    c0: near(self),
                    c1: near(self),
                    p1: near(self),
                }),
            }
        }
    }

    /// #926: the same points come out as measuring each against every curve.
    #[test]
    fn it_finds_what_the_plain_search_finds() {
        let mut r = Rand(0x926);
        let mut found = 0;
        for _ in 0..150 {
            let lit: Vec<Shape> = (0..1 + (r.next() * 6.0) as usize)
                .map(|_| r.shape())
                .collect();
            let reach = 0.2 + r.next() * 5.0;
            let (lo, hi) = (r.point(), r.point());
            let lo_hi = (
                Vec2::new(lo.x.min(hi.x), lo.y.min(hi.y)),
                Vec2::new(lo.x.max(hi.x), lo.y.max(hi.y)),
            );
            let index = Reach::new(&lit, reach, lo_hi);
            // Points anywhere, and points close to the curves.
            let mut points: Vec<Vec2> = (0..200).map(|_| r.point()).collect();
            for s in &lit {
                let b = s.bbox();
                for _ in 0..200 {
                    let p = b.min + Vec2::new(r.next() * (b.max.x - b.min.x), 0.0);
                    points.push(Vec2::new(p.x, b.min.y + r.next() * (b.max.y - b.min.y)));
                }
            }
            for p in points {
                let inside =
                    p.x >= lo_hi.0.x && p.x <= lo_hi.1.x && p.y >= lo_hi.0.y && p.y <= lo_hi.1.y;
                let plain = inside && lit.iter().any(|s| hit::distance(s, p) <= reach);
                assert_eq!(index.runs_over(p), plain, "{p:?} {reach} {lit:?}");
                found += usize::from(plain);
            }
        }
        assert!(found > 1000, "{found}");
    }
}

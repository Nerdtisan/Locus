// SPDX-License-Identifier: AGPL-3.0-or-later
//! **Cover layers below** on the canvas (#875), in the order exports paint:
//! a covering layer with a fill starts a new band, and each band's fills and
//! wide strokes go over the band before it. The thin sketch lines are drawn
//! on top of everything, so where an opaque fill of a higher band lies over
//! one, that stretch is left out.

use crate::scene::{Item, Scene, Shape};
use crate::state::AppState;
use locus_doc::{EntityId, LayerId, Operation};
use locus_geom::{Aabb, Vec2};
use locus_region::{Loop, Seg};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Chord sag of the flattened curves and areas, mm.
const SAG: f64 = 0.005;

/// A curve as the sketch draws it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Curve {
    Item(EntityId),
    /// A stretch a boolean leaves of a source it replaces in part (#866).
    Left(EntityId, usize),
    /// A segment of a boolean's result: its ID, path and place in it.
    Result(EntityId, usize, usize),
}

/// What the cover was worked out for.
#[derive(Debug, Clone, PartialEq)]
struct For {
    stamp: u64,
    stale: bool,
    hidden: BTreeSet<LayerId>,
}

/// An opaque filled area, flattened.
struct Area {
    band: usize,
    rings: Vec<Vec<Vec2>>,
    bbox: Aabb,
}

impl Area {
    /// Even-odd, as the fill is painted.
    fn contains(&self, q: Vec2) -> bool {
        let mut inside = false;
        for ring in &self.rings {
            let mut a = ring[ring.len() - 1];
            for &b in ring {
                if (a.y > q.y) != (b.y > q.y) && q.x < a.x + (q.y - a.y) / (b.y - a.y) * (b.x - a.x)
                {
                    inside = !inside;
                }
                a = b;
            }
        }
        inside
    }
}

#[derive(Debug, Default)]
pub(crate) struct Cover {
    of: Option<For>,
    /// Each Draw layer's band, bottom 0; a machine's layers are not here.
    band: BTreeMap<LayerId, usize>,
    /// The highest band, which everything else is drawn in.
    pub(crate) top: usize,
    /// The curves with something over them: what still shows of each.
    clipped: HashMap<Curve, Vec<Vec<Vec2>>>,
}

impl Cover {
    pub(crate) fn band(&self, layer: LayerId) -> usize {
        self.band.get(&layer).copied().unwrap_or(self.top)
    }

    /// What shows of `curve`, when part of it is covered.
    pub(crate) fn shows(&self, curve: Curve) -> Option<&[Vec<Vec2>]> {
        self.clipped.get(&curve).map(Vec::as_slice)
    }
}

/// The parts of the chain `pts` outside every area, `None` if that is all of
/// it.
fn outside(pts: &[Vec2], areas: &[&Area]) -> Option<Vec<Vec<Vec2>>> {
    let bbox = pts
        .iter()
        .map(|p| Aabb::from_points(*p, *p))
        .reduce(Aabb::union)?;
    let near: Vec<&&Area> = areas.iter().filter(|a| touch(&a.bbox, &bbox)).collect();
    if near.is_empty() {
        return None;
    }
    let mut runs: Vec<Vec<Vec2>> = Vec::new();
    let mut open = false;
    let mut hidden = false;
    let mut cuts = Vec::new();
    for w in pts.windows(2) {
        let (p, q) = (w[0], w[1]);
        let d = q - p;
        let seg = Aabb::from_points(
            Vec2::new(p.x.min(q.x), p.y.min(q.y)),
            Vec2::new(p.x.max(q.x), p.y.max(q.y)),
        );
        cuts.clear();
        cuts.extend([0.0, 1.0]);
        for a in near.iter().filter(|a| touch(&a.bbox, &seg)) {
            for ring in &a.rings {
                let mut u = ring[ring.len() - 1];
                for &v in ring {
                    let e = v - u;
                    let den = d.x * e.y - d.y * e.x;
                    if den != 0.0 {
                        let r = u - p;
                        let t = (r.x * e.y - r.y * e.x) / den;
                        let s = (r.x * d.y - r.y * d.x) / den;
                        if t > 0.0 && t < 1.0 && (0.0..=1.0).contains(&s) {
                            cuts.push(t);
                        }
                    }
                    u = v;
                }
            }
        }
        cuts.sort_by(f64::total_cmp);
        for c in cuts.windows(2) {
            if c[1] <= c[0] {
                continue;
            }
            let mid = p + d * ((c[0] + c[1]) / 2.0);
            if near.iter().any(|a| a.contains(mid)) {
                (open, hidden) = (false, true);
                continue;
            }
            match runs.last_mut().filter(|_| open) {
                Some(run) => run.push(p + d * c[1]),
                None => runs.push(vec![p + d * c[0], p + d * c[1]]),
            }
            open = true;
        }
    }
    hidden.then_some(runs)
}

fn touch(a: &Aabb, b: &Aabb) -> bool {
    a.max.x >= b.min.x && a.min.x <= b.max.x && a.max.y >= b.min.y && a.min.y <= b.max.y
}

fn drawn(shape: locus_export::pipeline::Shape) -> Shape {
    use locus_export::pipeline::Shape as Out;
    match shape {
        Out::Line(l) => Shape::Line(l),
        Out::Circle(c) => Shape::Circle(c),
        Out::Arc(a) => Shape::Arc(a),
        Out::Cubic(c) => Shape::Cubic(c),
    }
}

fn flatten(segs: &[Seg]) -> Vec<Vec2> {
    let mut pts = Vec::new();
    for s in segs {
        s.flatten_into(SAG, &mut pts);
    }
    pts.extend(segs.last().map(Seg::end));
    pts
}

/// A box holding `shape`; a cubic lies within its control points'.
fn extent(shape: &Shape) -> Option<Aabb> {
    match shape {
        Shape::Point(_) => None,
        Shape::Line(l) => Some(l.bbox()),
        Shape::Arc(a) => Some(a.bbox()),
        Shape::Circle(c) => Some(c.bbox()),
        Shape::Cubic(c) => [c.p0, c.c0, c.c1, c.p1]
            .map(|p| Aabb::from_points(p, p))
            .into_iter()
            .reduce(Aabb::union),
    }
}

/// `shape` as a chain within [`SAG`] of it. A cubic is flattened as it is:
/// fitting it with arcs first, as strokes are, cost a second on a large
/// traced drawing after every edit (#732).
fn chain(shape: &Shape) -> Vec<Vec2> {
    match shape {
        Shape::Cubic(c) => c.flatten(SAG),
        _ => flatten(&super::strokes::segs(shape)),
    }
}

/// What shows of `shape`, drawn in `band`, when an area above covers part of
/// it. The sketch's thin line is all that is cut, so only an area meeting the
/// shape's own box can matter: nothing else is flattened.
fn clip(shape: &Shape, band: usize, areas: &[Area]) -> Option<Vec<Vec<Vec2>>> {
    let bbox = extent(shape)?;
    let over: Vec<&Area> = areas
        .iter()
        .filter(|a| a.band > band && touch(&a.bbox, &bbox))
        .collect();
    if over.is_empty() {
        return None;
    }
    outside(&chain(shape), &over)
}

/// Every curve the sketch draws, with its layer.
fn curves<'a>(
    doc: &'a locus_doc::Document,
    scene: &'a Scene,
) -> impl Iterator<Item = (Curve, LayerId, Shape)> + 'a {
    let layer = |id| doc.entity(id).map(|e| e.layer);
    let items = scene
        .items
        .iter()
        .filter(|i: &&Item| !matches!(i.shape, Shape::Point(_)) && i.handle.is_none())
        .filter_map(move |i| Some((Curve::Item(i.id), layer(i.id)?, i.shape)));
    let left = scene.replaced.kept.iter().flat_map(move |(id, left)| {
        layer(*id).into_iter().flat_map(move |l| {
            left.iter()
                .enumerate()
                .map(move |(n, s)| (Curve::Left(*id, n), l, Shape::from(*s)))
        })
    });
    let results = scene.results.iter().flat_map(move |r| {
        r.paths.iter().enumerate().flat_map(move |(p, path)| {
            path.segs
                .iter()
                .enumerate()
                .map(move |(n, s)| (Curve::Result(r.tag, p, n), r.layer, drawn(s.shape)))
        })
    });
    items.chain(left).chain(results)
}

impl AppState {
    /// Work out what covers what, when the drawing changes. Nothing to do,
    /// and nothing kept, unless a shown layer covers.
    pub(crate) fn refresh_cover(&mut self, fills: bool) {
        let covering = fills
            && !self.tools.dragging
            && self
                .doc
                .sketcher
                .document()
                .layers()
                .values()
                .any(|l| l.visible && l.covers_below());
        if !covering {
            if self.view.cover.of.is_some() {
                self.view.cover = Cover::default();
            }
            return;
        }
        let of = For {
            stamp: self.doc.scene_stamp,
            stale: self.doc.paint_accepts_stale_regions.get(),
            hidden: self.hidden_fills().into_iter().collect(),
        };
        if self.view.cover.of.as_ref() != Some(&of) {
            self.view.cover = self.cover(of);
        }
    }

    fn cover(&self, of: For) -> Cover {
        let doc = self.doc.sketcher.document();
        let painted: Vec<_> = self
            .shown_regions()
            .filter_map(|(r, loops)| {
                let layer = locus_doc::regions::layer_of(doc, r)?;
                let fill = self.resolved_fill(&r.key)?;
                fill.painted()?;
                (!of.hidden.contains(&layer)).then_some((layer, r, loops))
            })
            .collect();
        let filled: BTreeSet<LayerId> = painted.iter().map(|(layer, ..)| *layer).collect();
        let mut cover = Cover {
            of: Some(of),
            ..Cover::default()
        };
        for id in doc.layer_order() {
            let Some(l) = doc.layer(id) else { continue };
            if !l.visible || l.operation != Operation::Draw {
                continue;
            }
            if l.covers_below() && filled.contains(&id) {
                cover.top += 1;
            }
            cover.band.insert(id, cover.top);
        }
        if cover.top == 0 {
            return cover;
        }
        let areas: Vec<Area> = painted
            .into_iter()
            .filter_map(|(layer, region, loops)| {
                let l = doc.layer(layer)?;
                let band = *cover.band.get(&layer)?;
                if band == 0 || !l.blend.is_normal() || l.opacity < 1.0 || !self.opaque(region) {
                    return None;
                }
                let bbox = loops.iter().filter_map(Loop::bbox).reduce(Aabb::union)?;
                let rings = loops.iter().map(|l| l.flatten(SAG)).filter(|r| r.len() > 2);
                Some(Area {
                    band,
                    rings: rings.collect(),
                    bbox,
                })
            })
            .collect();
        for (curve, layer, shape) in curves(doc, &self.doc.scene) {
            let Some(&band) = cover.band.get(&layer) else {
                continue;
            };
            if let Some(runs) = clip(&shape, band, &areas) {
                cover.clipped.insert(curve, runs);
            }
        }
        cover
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use locus_doc::region_fill::RegionFill;
    use locus_doc::{Command, Geom, LayerProps, OperationKind};
    use locus_geom::{Arc, Circle, Cubic, Line};

    fn square(lo: f64, hi: f64) -> Vec<Vec2> {
        [(lo, lo), (hi, lo), (hi, hi), (lo, hi)]
            .map(|(x, y)| Vec2::new(x, y))
            .to_vec()
    }

    #[test]
    fn a_line_is_cut_where_an_area_lies_over_it() {
        let area = |rings| Area {
            band: 1,
            rings,
            bbox: Aabb::from_points(Vec2::new(0.0, 0.0), Vec2::new(10.0, 10.0)),
        };
        let ring = area(vec![square(0.0, 10.0), square(4.0, 6.0)]);
        let line = [Vec2::new(-5.0, 5.0), Vec2::new(15.0, 5.0)];
        let runs = outside(&line, &[&ring]).unwrap();
        let x: Vec<(f64, f64)> = runs.iter().map(|r| (r[0].x, r[r.len() - 1].x)).collect();
        // Shown before it, in its hole, and after it.
        assert_eq!(x.len(), 3, "{x:?}");
        for ((a, b), (c, d)) in x.into_iter().zip([(-5.0, 0.0), (4.0, 6.0), (10.0, 15.0)]) {
            assert!((a - c).abs() < 1e-9 && (b - d).abs() < 1e-9, "{a} {b}");
        }
        let clear = [Vec2::new(-5.0, 20.0), Vec2::new(15.0, 20.0)];
        assert_eq!(outside(&clear, &[&ring]), None);
        let under = [Vec2::new(1.0, 1.0), Vec2::new(3.0, 1.0)];
        assert_eq!(outside(&under, &[&ring]), Some(Vec::new()));
    }

    /// A 20 mm square on layer 1, and a filled one over its corner on a
    /// second layer that covers. Returns layer 1's line under the fill.
    fn stacked() -> (AppState, EntityId, LayerId) {
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        let top = c
            .doc
            .sketcher
            .apply(&Command::AddLayer {
                name: "Two".to_owned(),
                colour: [0, 0, 0],
                operation: Operation::Draw,
            })
            .unwrap()
            .layers[0];
        let low = square_on(&mut c, locus_doc::Document::default_layer(), 0.0, 20.0);
        square_on(&mut c, top, 10.0, 30.0);
        let regions = locus_doc::regions::regions(c.doc.sketcher.document())
            .into_iter()
            .filter(|r| locus_doc::regions::layer_of(c.doc.sketcher.document(), r) == Some(top))
            .map(|r| r.key)
            .collect();
        c.doc
            .sketcher
            .apply(&Command::SetRegionFill {
                regions,
                fill: Some(RegionFill::colour([0, 255, 255])),
            })
            .unwrap();
        set(&mut c, top, |p| p.cover_below = Some(true));
        // The right-hand side, x = 20.
        (c, low[1], top)
    }

    fn set(c: &mut AppState, id: LayerId, change: impl FnOnce(&mut LayerProps)) {
        let mut props = LayerProps::default();
        change(&mut props);
        c.doc
            .sketcher
            .apply(&Command::SetLayerProps { id, props })
            .unwrap();
    }

    fn square_on(c: &mut AppState, layer: LayerId, lo: f64, hi: f64) -> Vec<EntityId> {
        let mut add = |geom| {
            c.doc
                .sketcher
                .apply(&Command::AddEntity {
                    layer,
                    construction: false,
                    geom,
                    style: Default::default(),
                })
                .unwrap()
                .entities[0]
        };
        let p = [(lo, lo), (hi, lo), (hi, hi), (lo, hi)].map(|(x, y)| {
            add(Geom::Point {
                pos: Vec2::new(x, y),
            })
        });
        (0..4)
            .map(|i| {
                add(Geom::Line {
                    start: p[i],
                    end: p[(i + 1) % 4],
                })
            })
            .collect()
    }

    fn shows(c: &mut AppState, line: EntityId) -> Option<Vec<(f64, f64)>> {
        c.rebuild();
        c.refresh_cover(true);
        let runs = c.view.cover.shows(Curve::Item(line))?;
        Some(runs.iter().map(|r| (r[0].y, r[r.len() - 1].y)).collect())
    }

    #[test]
    fn the_sketch_line_under_a_cover_is_cut() {
        let (mut c, line, top) = stacked();
        assert_eq!(shows(&mut c, line), Some(vec![(0.0, 10.0)]));
        // Show fills off: nothing covers.
        c.refresh_cover(false);
        assert_eq!(c.view.cover.shows(Curve::Item(line)), None);
        assert_eq!(c.view.cover.top, 0);
        assert_eq!(shows(&mut c, line), Some(vec![(0.0, 10.0)]));
        // Hidden, or not ticked: nothing covers.
        set(&mut c, top, |p| p.visible = Some(false));
        assert_eq!(shows(&mut c, line), None);
        set(&mut c, top, |p| p.visible = Some(true));
        set(&mut c, top, |p| p.cover_below = Some(false));
        assert_eq!(shows(&mut c, line), None);
        assert_eq!(c.view.cover.top, 0);
        // Export off is for files only.
        set(&mut c, top, |p| {
            p.cover_below = Some(true);
            p.export_enabled = Some(false);
        });
        assert_eq!(shows(&mut c, line), Some(vec![(0.0, 10.0)]));
    }

    /// #926: a marker is not clipped by a cover, so pointing at a covered
    /// line paints its ends again and brings up no marker that was not there.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn pointing_at_a_covered_line_adds_no_marker() {
        use crate::render::{Emphasis, tests::painted};
        let (mut c, line, _) = stacked();
        c.rebuild();
        c.refresh_cover(true);
        let pal = crate::views::canvas::Palette::with(true, false);
        let marks = |hovered: bool| {
            let drawn = painted(pal, |f| {
                let of = |i: &Item| match hovered && i.id == line {
                    true => Emphasis::Hover,
                    false => Emphasis::None,
                };
                f.draw_items(&c.doc.scene, of, false, &c.view.cover);
            });
            drawn.iter().filter(|m| m.0 == 's').count()
        };
        // Eight corners, and the two ends of the line once more.
        assert_eq!((marks(false), marks(true)), (8, 10));
    }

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
            Vec2::new(self.next() * 40.0, self.next() * 40.0)
        }
    }

    fn round(center: Vec2, radius: f64) -> Vec<Vec2> {
        chain(&Shape::Circle(Circle { center, radius }))
    }

    fn area(band: usize, rings: Vec<Vec<Vec2>>) -> Area {
        let bbox = rings[0]
            .iter()
            .map(|p| Aabb::from_points(*p, *p))
            .reduce(Aabb::union)
            .unwrap();
        Area { band, rings, bbox }
    }

    fn random_area(r: &mut Rand) -> Area {
        let band = 1 + (r.next() * 3.0) as usize;
        let (c, size) = (r.point(), 2.0 + r.next() * 10.0);
        let ring = |half: f64, circle: bool| {
            if circle {
                round(c, half)
            } else {
                let d = Vec2::new(half, half);
                let (lo, hi) = (c - d, c + d);
                vec![lo, Vec2::new(hi.x, lo.y), hi, Vec2::new(lo.x, hi.y)]
            }
        };
        let circle = r.next() < 0.5;
        let mut rings = vec![ring(size, circle)];
        // A hole.
        if r.next() < 0.4 {
            rings.push(ring(size * (0.2 + 0.6 * r.next()), r.next() < 0.5));
        }
        area(band, rings)
    }

    fn cubic(p: [(f64, f64); 4]) -> Shape {
        let [p0, c0, c1, p1] = p.map(|(x, y)| Vec2::new(x, y));
        Shape::Cubic(Cubic { p0, c0, c1, p1 })
    }

    fn random_shape(r: &mut Rand) -> Shape {
        match (r.next() * 5.0) as usize {
            0 => Shape::Line(Line {
                a: r.point(),
                b: r.point(),
            }),
            1 => Shape::Circle(Circle {
                center: r.point(),
                radius: 0.5 + r.next() * 8.0,
            }),
            2 => {
                let (c, rad) = (r.point(), 0.5 + r.next() * 8.0);
                let at = |a: f64| c + Vec2::new(a.cos(), a.sin()) * rad;
                let a = r.next() * core::f64::consts::TAU;
                Shape::Arc(Arc {
                    center: c,
                    start: at(a),
                    end: at(a + 0.1 + r.next() * 6.0),
                })
            }
            // A quarter of an ellipse, as the oval tool's Béziers are.
            3 => {
                let (c, a, b) = (r.point(), 1.0 + r.next() * 10.0, 1.0 + r.next() * 10.0);
                let k = 0.552_284_749_8;
                cubic([
                    (c.x + a, c.y),
                    (c.x + a, c.y + k * b),
                    (c.x + k * a, c.y + b),
                    (c.x, c.y + b),
                ])
            }
            _ => Shape::Cubic(Cubic {
                p0: r.point(),
                c0: r.point(),
                c1: r.point(),
                p1: r.point(),
            }),
        }
    }

    /// The two approximations of the old way (arcs within 0.005 mm, then
    /// chords within 0.005 mm) and this one's.
    const NEAR: f64 = 0.0151;

    fn to_chain(q: Vec2, runs: &[Vec<Vec2>]) -> f64 {
        runs.iter()
            .flat_map(|r| r.windows(2))
            .map(|w| Line { a: w[0], b: w[1] }.distance_to(q))
            .fold(f64::INFINITY, f64::min)
    }

    /// Every point `from` shows is shown by `to`, or lies on a cover's edge,
    /// where the two may differ about a line touching or running along it.
    fn shown_by(from: &[Vec<Vec2>], to: &[Vec<Vec2>], areas: &[Area]) -> Result<(), Vec2> {
        for w in from.iter().flat_map(|r| r.windows(2)) {
            let n = (w[0].distance(w[1]) / 0.05).ceil().max(1.0);
            for i in 0..=n as usize {
                let q = w[0] + (w[1] - w[0]) * (i as f64 / n);
                if to_chain(q, to) <= NEAR {
                    continue;
                }
                let edge = areas
                    .iter()
                    .flat_map(|a| &a.rings)
                    .flat_map(|ring| {
                        (0..ring.len()).map(move |i| (ring[i], ring[(i + 1) % ring.len()]))
                    })
                    .map(|(a, b)| Line { a, b }.distance_to(q))
                    .fold(f64::INFINITY, f64::min);
                if edge > NEAR {
                    return Err(q);
                }
            }
        }
        Ok(())
    }

    /// As it was worked out before #732: every curve through the arcs.
    fn same_as_before(shape: &Shape, band: usize, areas: &[Area], case: &str) -> bool {
        let over: Vec<&Area> = areas.iter().filter(|a| a.band > band).collect();
        let fitted = flatten(&super::super::strokes::segs(shape));
        let was = outside(&fitted, &over);
        let now = clip(shape, band, areas);
        let cut = was.is_some() || now.is_some();
        let was = was.unwrap_or_else(|| vec![fitted]);
        let now = now.unwrap_or_else(|| vec![chain(shape)]);
        for (from, to) in [(&was, &now), (&now, &was)] {
            if let Err(q) = shown_by(from, to, areas) {
                panic!("{case}: {shape:?} differs at {q:?}");
            }
        }
        cut
    }

    #[test]
    fn covered_stretches_are_as_before_on_random_shapes() {
        let mut r = Rand(0x9e37_79b9_7f4a_7c15);
        let mut cut = 0;
        for case in 0..4000 {
            let areas: Vec<Area> = (0..1 + (r.next() * 4.0) as usize)
                .map(|_| random_area(&mut r))
                .collect();
            let shape = random_shape(&mut r);
            let band = (r.next() * 3.0) as usize;
            cut += usize::from(same_as_before(&shape, band, &areas, &case.to_string()));
        }
        assert!(cut > 800, "only {cut} cases covered anything");
    }

    #[test]
    fn covered_stretches_are_as_before_at_the_edges() {
        let square = |lo: f64, hi: f64| {
            vec![
                Vec2::new(lo, lo),
                Vec2::new(hi, lo),
                Vec2::new(hi, hi),
                Vec2::new(lo, hi),
            ]
        };
        let areas = [area(1, vec![square(10.0, 30.0), square(18.0, 22.0)])];
        let line = |a: (f64, f64), b: (f64, f64)| {
            Shape::Line(Line {
                a: Vec2::new(a.0, a.1),
                b: Vec2::new(b.0, b.1),
            })
        };
        let circle = |x: f64, y: f64, radius: f64| {
            Shape::Circle(Circle {
                center: Vec2::new(x, y),
                radius,
            })
        };
        for (name, shape) in [
            ("line along an edge", line((0.0, 10.0), (40.0, 10.0))),
            (
                "cubic along an edge",
                cubic([(0.0, 30.0), (10.0, 30.0), (30.0, 30.0), (40.0, 30.0)]),
            ),
            (
                "cubic touching an edge",
                cubic([
                    (5.0, 2.0),
                    (15.0, 12.666_666_666_666_666),
                    (25.0, 12.666_666_666_666_666),
                    (35.0, 2.0),
                ]),
            ),
            ("circle touching an edge", circle(20.0, 5.0, 5.0)),
            (
                "wholly inside",
                cubic([(11.0, 11.0), (13.0, 16.0), (15.0, 16.0), (17.0, 11.0)]),
            ),
            (
                "wholly outside",
                cubic([(31.0, 0.0), (33.0, 5.0), (37.0, 5.0), (39.0, 0.0)]),
            ),
            ("inside the hole", circle(20.0, 20.0, 1.0)),
            ("across the hole", line((12.0, 20.0), (28.0, 20.0))),
            (
                "box meets the cover, curve does not",
                cubic([(0.0, 31.0), (0.0, 45.0), (35.0, 45.0), (35.0, 31.0)]),
            ),
        ] {
            same_as_before(&shape, 0, &areas, name);
        }
        let hidden = clip(&circle(20.0, 20.0, 5.0), 0, &areas);
        assert_eq!(hidden, Some(Vec::new()));
        assert_eq!(
            clip(&circle(20.0, 20.0, 1.0), 0, &areas),
            None,
            "in the hole"
        );
        assert_eq!(
            clip(&circle(20.0, 20.0, 5.0), 1, &areas),
            None,
            "not above it"
        );
    }

    #[test]
    fn a_curve_is_cut_under_a_joined_shape() {
        let (mut c, _, top) = stacked();
        // A second square over the first of the covering layer, joined to it.
        square_on(&mut c, top, 20.0, 40.0);
        let at = |c: &AppState, x: f64, y: f64| c.region_at(Vec2::new(x, y)).unwrap();
        let boolean = locus_doc::Boolean {
            op: locus_region::BoolOp::Union,
            targets: vec![at(&c, 12.0, 28.0)],
            tools: vec![at(&c, 38.0, 38.0)],
            result: None,
            follow: None,
            picked: None,
            old_search: false,
        };
        c.doc
            .sketcher
            .apply(&Command::AddBoolean { boolean })
            .unwrap();
        let regions: Vec<_> = locus_doc::regions::regions(c.doc.sketcher.document())
            .into_iter()
            .filter(|r| locus_doc::regions::layer_of(c.doc.sketcher.document(), r) == Some(top))
            .map(|r| r.key)
            .collect();
        c.doc
            .sketcher
            .apply(&Command::SetRegionFill {
                regions,
                fill: Some(RegionFill::colour([0, 255, 255])),
            })
            .unwrap();
        let mut point = |x: f64, y: f64| {
            c.doc
                .sketcher
                .apply(&Command::AddEntity {
                    layer: locus_doc::Document::default_layer(),
                    construction: false,
                    geom: Geom::Point {
                        pos: Vec2::new(x, y),
                    },
                    style: Default::default(),
                })
                .unwrap()
                .entities[0]
        };
        let [p0, c0, c1, p1] =
            [(0.0, 25.0), (15.0, 27.0), (30.0, 23.0), (50.0, 25.0)].map(|(x, y)| point(x, y));
        let curve = c
            .doc
            .sketcher
            .apply(&Command::AddEntity {
                layer: locus_doc::Document::default_layer(),
                construction: false,
                geom: Geom::Bezier {
                    start: p0,
                    start_ctrl: c0,
                    end_ctrl: c1,
                    end: p1,
                },
                style: Default::default(),
            })
            .unwrap()
            .entities[0];
        c.rebuild();
        c.refresh_cover(true);
        let runs = c.view.cover.shows(Curve::Item(curve)).unwrap();
        // Shown before the first square and after the second, nowhere between.
        assert_eq!(runs.len(), 2, "{runs:?}");
        assert!((runs[0].last().unwrap().x - 10.0).abs() < NEAR, "{runs:?}");
        assert!((runs[1][0].x - 40.0).abs() < NEAR, "{runs:?}");
    }

    /// Timing, not a check: frames and an export of about 24,000 curves,
    /// with a filled cover over half of them, off and on.
    /// `cargo test --release -p locus-app -- --ignored cover_timing --nocapture`
    #[test]
    #[ignore = "timing log"]
    fn cover_timing() {
        use std::time::Instant;
        let mut svg = String::from(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="800mm" height="750mm" viewBox="0 0 800 750">"#,
        );
        for i in 0..6000 {
            let (x, y) = (i % 80 * 10, i / 80 * 10);
            svg += &format!(
                r#"<path d="M{x} {y}c2 -1 5 1 7 0c1 2 -1 5 0 7c-2 1 -5 -1 -7 0c-1 -2 1 -5 0 -7z" fill="none" stroke="black"/>"#
            );
        }
        svg += "</svg>";
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        let (cmd, _) =
            locus_import::reference_command(c.document(), "t.svg", svg.as_bytes()).unwrap();
        c.apply(&cmd).unwrap();
        let low = *c
            .document()
            .layers()
            .iter()
            .find(|(_, l)| l.operation == Operation::Reference)
            .unwrap()
            .0;
        set(&mut c, low, |p| p.operation = Some(Operation::Draw));
        let top = c
            .doc
            .sketcher
            .apply(&Command::AddLayer {
                name: "Top".to_owned(),
                colour: [0, 0, 0],
                operation: Operation::Draw,
            })
            .unwrap()
            .layers[0];
        let mut add = |geom| {
            c.doc
                .sketcher
                .apply(&Command::AddEntity {
                    layer: top,
                    construction: false,
                    geom,
                    style: Default::default(),
                })
                .unwrap()
                .entities[0]
        };
        let center = add(Geom::Point {
            pos: Vec2::new(200.0, 375.0),
        });
        add(Geom::Circle {
            center,
            radius: 300.0,
        });
        let other = add(Geom::Point {
            pos: Vec2::new(420.0, 375.0),
        });
        add(Geom::Circle {
            center: other,
            radius: 200.0,
        });
        let at = |c: &AppState, x: f64| c.region_at(Vec2::new(x, 375.0)).unwrap();
        c.rebuild();
        let boolean = locus_doc::Boolean {
            op: locus_region::BoolOp::Union,
            targets: vec![at(&c, -50.0)],
            tools: vec![at(&c, 600.0)],
            result: None,
            follow: None,
            picked: None,
            old_search: false,
        };
        c.doc
            .sketcher
            .apply(&Command::AddBoolean { boolean })
            .unwrap();
        let regions = locus_doc::regions::regions(c.doc.sketcher.document())
            .into_iter()
            .filter(|r| locus_doc::regions::layer_of(c.doc.sketcher.document(), r) == Some(top))
            .map(|r| r.key)
            .collect();
        c.doc
            .sketcher
            .apply(&Command::SetRegionFill {
                regions,
                fill: Some(RegionFill::colour([0, 255, 255])),
            })
            .unwrap();
        c.rebuild();
        c.view.display.fills = true;
        let ctx = egui::Context::default();
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 1000.0));
        let settings = crate::settings::Settings::default();
        let mut t = 0.0;
        let mut frame = |c: &mut AppState| {
            t += 0.05;
            let input = egui::RawInput {
                screen_rect: Some(rect),
                time: Some(t),
                ..Default::default()
            };
            let mut status = crate::app::Status::default();
            let mut out = ctx.run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status));
            out.textures_delta.clear();
        };
        for (name, on) in [("off", false), ("on", true), ("off again", false)] {
            set(&mut c, top, |p| p.cover_below = Some(on));
            c.rebuild();
            let first = Instant::now();
            frame(&mut c);
            let first = first.elapsed();
            frame(&mut c);
            let rest = Instant::now();
            for _ in 0..30 {
                frame(&mut c);
            }
            let rest = rest.elapsed() / 30;
            let export = Instant::now();
            let model = locus_export::prepare(c.document(), false).model;
            let prepared = export.elapsed();
            let write = Instant::now();
            let n = locus_export::to_svg_model(&model).len();
            println!(
                "{name}: first frame {first:.1?}, frame {rest:.1?}, prepare {prepared:.1?}, svg {:.1?} ({n} bytes), {} curves cut",
                write.elapsed(),
                c.view.cover.clipped.len(),
            );
            assert_eq!(on, !c.view.cover.clipped.is_empty(), "it covers when on");
        }
    }

    /// A see-through cover paints over, but the line below still shows.
    #[test]
    fn a_see_through_cover_cuts_nothing() {
        let (mut c, line, top) = stacked();
        c.doc
            .sketcher
            .apply(&Command::SetLayerBlend {
                id: top,
                blend: locus_doc::BlendMode::Normal,
                opacity: 0.5,
            })
            .unwrap();
        assert_eq!(shows(&mut c, line), None);
        assert_eq!(c.view.cover.top, 1);
    }

    /// The stroke preview's wide line below is painted before the cover's
    /// fill, and the cover's own after it.
    #[test]
    fn wide_strokes_are_painted_under_the_cover() {
        let (mut c, _, _) = stacked();
        c.rebuild();
        c.view.display.fills = true;
        c.view.stroke_on = true;
        c.view.camera.center = Vec2::new(15.0, 15.0);
        c.view.camera.pt_per_mm = 40.0;
        c.refresh_cover(true);
        let ctx = egui::Context::default();
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(2000.0, 2000.0));
        let input = egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| c.draw_regions(ui.painter(), rect, false));
        out.textures_delta.clear();
        let cyan = egui::Color32::from_rgb(0, 255, 255);
        let is_cyan: Vec<bool> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Mesh(m) => m.vertices.first().map(|v| v.color == cyan),
                _ => None,
            })
            .collect();
        // Layer 1's strokes, then the fill; the cover's strokes come later.
        assert_eq!(is_cyan, [false, true], "{is_cyan:?}");
    }

    /// A machine's line is never cut.
    #[test]
    fn a_cut_line_stays_on_top() {
        let (mut c, line, _) = stacked();
        set(&mut c, locus_doc::Document::default_layer(), |p| {
            p.operation = Some(OperationKind::Cut.default_operation());
        });
        assert_eq!(shows(&mut c, line), None);
    }
}

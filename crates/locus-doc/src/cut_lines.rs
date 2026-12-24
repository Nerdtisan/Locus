// SPDX-License-Identifier: AGPL-3.0-or-later

//! Which stretches of a boolean's source curves are still drawn and cut
//! (SPEC §6.3, #866; owner 2026-12-23). A stretch with a replaced area on
//! either side goes: the result's outline, drawn whole, is what is left of
//! it. One exception, [`kept_for_neighbour`]: a side shared with another
//! shape stays where the outline does not draw it on the curve's own layer.
//!
//! Everything is worked on the edges the regions already have, projected
//! onto the curves they came from, so nothing is searched or fitted again.

use std::collections::{BTreeMap, BTreeSet};

use locus_geom::{Aabb, Arc, Cubic, EXPORT_TOL, Line, Vec2};
use locus_region::{Region, RegionKey, Seg};

use crate::boolean::{Boolean, Picked, PickedArea, result_of};
use crate::document::Document;
use crate::entity::Geom;
use crate::follow::{Follow, Source};
use crate::ids::{EntityId, LayerId};
use crate::region_fill::interior_point;
use crate::shapes::Shapes;

/// How near a line or arc must be to count as lying along another, mm:
/// ten times the snap the arrangement itself works to.
const ALONG: f64 = 10.0 * locus_geom::SOLVER_TOL;

/// A stretch of a source curve, in its own kind of geometry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stretch {
    Line(Line),
    /// Counter-clockwise, as every arc.
    Arc(Arc),
    Cubic(Cubic),
}

impl Stretch {
    pub(crate) fn closest_point(&self, p: Vec2) -> Vec2 {
        match self {
            Stretch::Line(l) => l.closest_point(p),
            Stretch::Arc(a) => a.closest_point(p),
            Stretch::Cubic(c) => c.closest_point(p),
        }
    }
}

/// What a side shared with another shape keeps of its own line (owner
/// 2026-12-23: it takes the joined shape's style, #866): nothing where the result's outline draws it on the curve's
/// own layer (`drawn_here`), else what the outline covers (**Show outline**
/// off, or the result is on another layer).
fn kept_for_neighbour(shared: &Spans, on_outline: &Spans, drawn_here: &Spans, eps: f64) -> Spans {
    shared.and(on_outline, eps).less(drawn_here, eps)
}

/// Whether two boxes come within the export tolerance of each other.
pub(crate) fn touch(a: Aabb, b: Aabb) -> bool {
    a.min.x <= b.max.x + EXPORT_TOL
        && b.min.x <= a.max.x + EXPORT_TOL
        && a.min.y <= b.max.y + EXPORT_TOL
        && b.min.y <= a.max.y + EXPORT_TOL
}

/// Sorted, separate parameter ranges of a curve, within 0 to 1.
#[derive(Debug, Clone, Default, PartialEq)]
struct Spans(Vec<(f64, f64)>);

impl Spans {
    fn full() -> Self {
        Spans(vec![(0.0, 1.0)])
    }

    fn add(&mut self, a: f64, b: f64) {
        if b > a {
            self.0.push((a.max(0.0), b.min(1.0)));
        }
    }

    fn extend(&mut self, other: &Spans) {
        self.0.extend_from_slice(&other.0);
    }

    /// Sorted, with ranges closer than `eps` joined and slivers dropped.
    fn tidy(&self, eps: f64) -> Spans {
        let mut v = self.0.clone();
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut out: Vec<(f64, f64)> = Vec::with_capacity(v.len());
        for (a, b) in v {
            match out.last_mut() {
                Some(l) if a <= l.1 + eps => l.1 = l.1.max(b),
                _ => out.push((a, b)),
            }
        }
        out.retain(|(a, b)| b - a > eps);
        for r in &mut out {
            r.0 = if r.0 <= eps { 0.0 } else { r.0 };
            r.1 = if r.1 >= 1.0 - eps { 1.0 } else { r.1 };
        }
        Spans(out)
    }

    fn not(&self, eps: f64) -> Spans {
        let mut out = Spans::default();
        let mut at = 0.0;
        for (a, b) in self.tidy(eps).0 {
            out.add(at, a);
            at = b;
        }
        out.add(at, 1.0);
        out.tidy(eps)
    }

    fn and(&self, other: &Spans, eps: f64) -> Spans {
        let mut out = Spans::default();
        for &(a, b) in &self.tidy(eps).0 {
            for &(c, d) in &other.tidy(eps).0 {
                out.add(a.max(c), b.min(d));
            }
        }
        out.tidy(eps)
    }

    fn less(&self, other: &Spans, eps: f64) -> Spans {
        self.and(&other.not(eps), eps)
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// A curve as a parameter runs along it.
#[derive(Debug, Clone, Copy)]
enum Carrier {
    Line(Line),
    /// Centre, radius, start angle and counter-clockwise sweep; a circle's
    /// sweep is the full turn, and its parameter wraps.
    Round {
        center: Vec2,
        radius: f64,
        start: f64,
        sweep: f64,
        whole: bool,
    },
    Cubic(Cubic),
}

const TURN: f64 = core::f64::consts::TAU;
/// Samples along a Bézier before the nearest one is refined.
const SAMPLES: usize = 128;

impl Carrier {
    fn of(doc: &Document, id: EntityId) -> Option<Carrier> {
        let c = match doc.entity(id)?.geom {
            Geom::Line { .. } => Carrier::Line(doc.line(id)?),
            Geom::Circle { .. } => {
                let c = doc.circle(id)?;
                Carrier::Round {
                    center: c.center,
                    radius: c.radius,
                    start: 0.0,
                    sweep: TURN,
                    whole: true,
                }
            }
            Geom::Arc { .. } => {
                let a = doc.arc(id)?;
                Carrier::Round {
                    center: a.center,
                    radius: a.radius(),
                    start: a.start_angle(),
                    sweep: a.sweep(),
                    whole: false,
                }
            }
            Geom::Bezier { .. } => Carrier::Cubic(doc.cubic(id)?),
            Geom::Point { .. } | Geom::Text { .. } => return None,
        };
        (c.length() > ALONG).then_some(c)
    }

    fn length(&self) -> f64 {
        match self {
            Carrier::Line(l) => l.length(),
            Carrier::Round { radius, sweep, .. } => radius * sweep,
            Carrier::Cubic(c) => {
                let (mut at, mut sum) = (c.p0, 0.0);
                for i in 1..=16 {
                    let p = c.eval(f64::from(i) / 16.0);
                    sum += at.distance(p);
                    at = p;
                }
                sum
            }
        }
    }

    /// The parameter step that is [`ALONG`] long.
    fn eps(&self) -> f64 {
        let tol = match self {
            Carrier::Cubic(_) => EXPORT_TOL,
            _ => ALONG,
        };
        tol / self.length().max(tol)
    }

    fn bbox(&self) -> Aabb {
        match self {
            Carrier::Line(l) => l.bbox(),
            Carrier::Round { center, radius, .. } => {
                let r = Vec2::new(*radius, *radius);
                Aabb::from_points(*center - r, *center + r)
            }
            Carrier::Cubic(c) => c.bbox(),
        }
    }

    /// The parameter of `p`, if it is on the curve; for a Bézier that
    /// meets itself there, the one nearest `near`.
    fn param(&self, p: Vec2, near: Option<f64>) -> Option<f64> {
        match self {
            Carrier::Line(l) => {
                let d = l.b - l.a;
                let t = (p - l.a).dot(d) / d.dot(d);
                (l.a.lerp(l.b, t).distance(p) <= ALONG).then_some(t)
            }
            Carrier::Round {
                center,
                radius,
                start,
                sweep,
                whole,
            } => {
                if (center.distance(p) - radius).abs() > ALONG {
                    return None;
                }
                let turned = ((p - *center).angle() - start).rem_euclid(TURN);
                // Just before the start is at it, not a turn past.
                let turned = if !whole && turned > 0.5 * (sweep + TURN) {
                    turned - TURN
                } else {
                    turned
                };
                Some(turned / sweep)
            }
            Carrier::Cubic(c) => {
                let off = |t: f64| c.eval(t).distance(p);
                let step = 1.0 / SAMPLES as f64;
                let samples: Vec<f64> = (0..=SAMPLES).map(|i| off(i as f64 * step)).collect();
                let mut best: Option<(f64, f64)> = None;
                for i in 0..=SAMPLES {
                    let low = (i == 0 || samples[i] <= samples[i - 1])
                        && (i == SAMPLES || samples[i] <= samples[i + 1]);
                    if !low {
                        continue;
                    }
                    let at = i as f64 * step;
                    let (mut a, mut b) = ((at - step).max(0.0), (at + step).min(1.0));
                    for _ in 0..50 {
                        let third = (b - a) / 3.0;
                        if off(a + third) < off(b - third) {
                            b -= third;
                        } else {
                            a += third;
                        }
                    }
                    let t = 0.5 * (a + b);
                    let d = off(t);
                    // A region's edge is an arc within the tolerance.
                    if d > 2.0 * EXPORT_TOL {
                        continue;
                    }
                    let score = near.map_or(d, |n| (t - n).abs());
                    if best.is_none_or(|(s, _)| score < s) {
                        best = Some((score, t));
                    }
                }
                best.map(|(_, t)| t)
            }
        }
    }

    /// The part of this curve that `seg` lies along.
    fn spans(&self, seg: &Seg) -> Spans {
        let mut out = Spans::default();
        if !touch(self.bbox(), seg.bbox()) {
            return out;
        }
        if let Carrier::Line(_) = self {
            // Any part of a straight edge along the line, even past its ends.
            let Seg::Line { a, b } = *seg else {
                return out;
            };
            let (Some(s), Some(t)) = (self.param(a, None), self.param(b, None)) else {
                return out;
            };
            out.add(s.min(t), s.max(t));
            return out.tidy(self.eps());
        }
        let Some(mid) = self.param(seg.at(0.5), None) else {
            return out;
        };
        // Quarters, so that a long edge can't be read the wrong way round.
        let mut last = self.param(seg.start(), Some(mid));
        for i in 1..=4 {
            let next = self.param(seg.at(f64::from(i) / 4.0), last.or(Some(mid)));
            if let (Some(a), Some(b)) = (last, next) {
                let (lo, hi) = (a.min(b), a.max(b));
                let wraps = matches!(self, Carrier::Round { whole: true, .. }) && hi - lo > 0.5;
                if wraps {
                    out.add(0.0, lo);
                    out.add(hi, 1.0);
                } else {
                    out.add(lo, hi);
                }
            }
            last = next;
        }
        out.tidy(self.eps())
    }

    /// The part of this curve lying along `spans` of `other`.
    fn shared(&self, other: &Carrier, spans: &Spans) -> Spans {
        match (self, other) {
            (Carrier::Cubic(a), Carrier::Cubic(b)) => {
                let same = |x: Vec2, y: Vec2| x.distance(y) <= ALONG;
                if same(a.p0, b.p0) && same(a.c0, b.c0) && same(a.c1, b.c1) && same(a.p1, b.p1) {
                    spans.clone()
                } else if same(a.p0, b.p1)
                    && same(a.c0, b.c1)
                    && same(a.c1, b.c0)
                    && same(a.p1, b.p0)
                {
                    let mut out = Spans::default();
                    for &(x, y) in &spans.0 {
                        out.add(1.0 - y, 1.0 - x);
                    }
                    out.tidy(self.eps())
                } else {
                    Spans::default()
                }
            }
            (Carrier::Cubic(_), _) | (_, Carrier::Cubic(_)) => Spans::default(),
            _ => {
                let mut out = Spans::default();
                for &(a, b) in &spans.0 {
                    out.extend(&self.spans(&other.seg(a, b)));
                }
                out.tidy(self.eps())
            }
        }
    }

    /// A line or arc stretch as a region edge.
    fn seg(&self, a: f64, b: f64) -> Seg {
        match *self {
            Carrier::Line(l) => Seg::Line {
                a: l.a.lerp(l.b, a),
                b: l.a.lerp(l.b, b),
            },
            Carrier::Round {
                center,
                radius,
                start,
                sweep,
                ..
            } => Seg::Arc {
                center,
                radius,
                start: start + sweep * a,
                sweep: sweep * (b - a),
            },
            Carrier::Cubic(c) => Seg::Line {
                a: c.eval(a),
                b: c.eval(b),
            },
        }
    }

    /// `spans` of this curve as geometry.
    fn stretches(&self, spans: &Spans) -> Vec<Stretch> {
        let mut v = spans.0.clone();
        // A circle's two ranges at the seam are one arc through it.
        let seam = matches!(self, Carrier::Round { whole: true, .. })
            && v.len() > 1
            && v.first().is_some_and(|f| f.0 == 0.0)
            && v.last().is_some_and(|l| l.1 == 1.0);
        if seam {
            let first = v.remove(0);
            if let Some(last) = v.last_mut() {
                last.1 = 1.0 + first.1;
            }
        }
        v.into_iter()
            .map(|(a, b)| match *self {
                Carrier::Line(l) => Stretch::Line(Line::new(l.a.lerp(l.b, a), l.a.lerp(l.b, b))),
                Carrier::Round {
                    center,
                    radius,
                    start,
                    sweep,
                    ..
                } => {
                    let at = |t: f64| center + Vec2::from_angle(start + sweep * t) * radius;
                    Stretch::Arc(Arc {
                        center,
                        start: at(a),
                        end: at(b),
                    })
                }
                Carrier::Cubic(c) => {
                    let upto = c.split(b).0;
                    let part = if a > 0.0 { upto.split(a / b).1 } else { upto };
                    Stretch::Cubic(part)
                }
            })
            .collect()
    }
}

/// What is left of the source curves.
#[derive(Debug, Default)]
pub(crate) struct Cut {
    /// Curves with nothing left.
    pub whole: BTreeSet<EntityId>,
    /// What is left of curves that lose only part.
    pub kept: BTreeMap<EntityId, Vec<Stretch>>,
    /// Sides shared with another shape that the outline draws: they close
    /// that shape for the checks.
    pub sources: BTreeSet<EntityId>,
    pub closing: Vec<(LayerId, Stretch)>,
    /// Curves projected, for the test that nothing else is.
    pub projected: usize,
}

/// What the edges say about one curve.
#[derive(Default)]
struct Sides {
    /// Along a replaced area, by the boolean that replaced it.
    replaced: BTreeMap<u64, Spans>,
    /// Along any other area.
    other: Spans,
    /// On the outer boundary of another area: a shape of its own.
    neighbour: Spans,
}

/// The curves of the shapes `booleans` were made from, which alone may lose
/// anything. A hole in a picked shape is not one of them: it is a shape of
/// its own, which nobody picked.
///
/// A following boolean records its shapes' outlines. Otherwise the curves are
/// those stored at Apply or Edit ([`picks`]): today's area keys name every
/// curve round an area, whoever drew it and whenever. An older file stores
/// none, so every line is cut.
fn own_curves(doc: &Document, booleans: BTreeSet<u64>) -> BTreeSet<u64> {
    let mut out = BTreeSet::new();
    for id in booleans {
        let Some(b) = doc.boolean(crate::BooleanId::new(id)) else {
            continue;
        };
        let mut stored = b.follow.is_none();
        for source in b.follow.iter().flat_map(Follow::sources) {
            match source {
                Source::Shape { outline, .. } => out.extend(outline),
                Source::Region(_) => stored = true,
            }
        }
        if let Some(p) = b.picked.as_ref().filter(|_| stored) {
            out.extend(&p.removes);
        }
    }
    out
}

/// The [`Picked`] to store for `b`, from the drawing as it is now.
///
/// `removes` holds:
///
/// * the outline of a shape one side holds whole,
/// * a curve with the targets alone on one side of it and the tools alone on
///   the other: two areas picked one by one and merged across it, and
/// * where there is such a curve and one side holds no whole shape, the
///   outline of a shape the two sides hold whole between them.
///
/// A curve that only crosses the picked shapes is none of these.
pub(crate) fn picks(doc: &Document, b: &Boolean) -> Picked {
    let sides = [&b.targets, &b.tools];
    let keys = || sides.iter().flat_map(|side| side.iter());
    let named: BTreeSet<u64> = keys()
        .flat_map(|k| &k.bounds)
        .copied()
        .filter(|&c| bbox(doc, EntityId::new(c)).is_some())
        .collect();
    let around = named
        .iter()
        .filter_map(|&c| bbox(doc, EntityId::new(c)))
        .reduce(Aabb::union);
    let Some(around) = around else {
        return Picked::default();
    };
    // Faces inside the box are whole from the curves that reach it. A layer
    // cut by another (#459) needs the whole drawing.
    let near: BTreeSet<u64> = doc
        .entities()
        .iter()
        .filter(|(id, e)| !e.construction && bbox(doc, *id).is_some_and(|b| touch(b, around)))
        .map(|(id, _)| id.get())
        .collect();
    let (regions, curves) = if keys().any(|k| crate::layer_links::tagged_layer(doc, k).is_some()) {
        (
            crate::regions::regions(doc),
            crate::regions::region_curves(doc),
        )
    } else {
        (
            detect_by_layer(doc, &near),
            crate::regions::region_curves_of(doc, &near),
        )
    };
    let shapes = Shapes::find(doc, &regions, curves);
    let outlines: Vec<_> = shapes.outlines().collect();
    // The outlines of the shapes `areas` hold whole.
    let whole = |areas: &BTreeSet<&RegionKey>| {
        outlines
            .iter()
            .filter(|(_, shape)| shape.iter().all(|k| areas.contains(k)))
            .flat_map(|(outline, _)| outline.iter().copied())
            .collect::<Vec<u64>>()
    };
    let held = sides.map(|side| side.iter().collect::<BTreeSet<&RegionKey>>());
    let [targets, tools] = [whole(&held[0]), whole(&held[1])];
    let partial = targets.is_empty() || tools.is_empty();
    let mut removes: BTreeSet<u64> = targets.into_iter().chain(tools).collect();
    // The edges of the areas one side alone holds.
    let alone = |one: usize| {
        regions
            .iter()
            .filter(|r| held[one].contains(&r.key) && !held[1 - one].contains(&r.key))
            .flat_map(|r| std::iter::once(&r.outer).chain(&r.holes))
            .flat_map(|l| &l.edges)
            .map(|e| (e.source, middle(&e.seg)))
            .collect::<Vec<_>>()
    };
    let others = alone(1);
    let across: Vec<u64> = alone(0)
        .into_iter()
        .filter(|(c, p)| {
            others
                .iter()
                .any(|(d, q)| c == d && p.distance(*q) < EXPORT_TOL)
        })
        .map(|(c, _)| c)
        .collect();
    // Areas picked one by one, a shape often split between the two sides:
    // what both together hold whole was used too.
    if partial && !across.is_empty() {
        removes.extend(whole(&held[0].union(&held[1]).copied().collect()));
    }
    removes.extend(across);
    // The same faces, numbered among the curves that bound them alone.
    let smaller = detect_by_layer(doc, &named);
    let again = |keys: &[RegionKey]| {
        keys.iter()
            .filter_map(|k| {
                let i = regions.binary_search_by(|r| r.key.cmp(k)).ok()?;
                same_face(doc, &regions[i], &smaller)
            })
            .collect()
    };
    Picked {
        removes: removes.into_iter().collect(),
        targets: again(&b.targets),
        tools: again(&b.tools),
    }
}

/// What a boolean that followed `f` keeps as its picks once it stops (#870):
/// the faces its shapes' own curves make. A shape drawn across them was never
/// picked, so no pick may name it. `None` when a source is no shape.
pub(crate) fn followed_picks(doc: &Document, f: &Follow) -> Option<[Vec<PickedArea>; 2]> {
    let mut named = BTreeSet::new();
    for s in f.sources() {
        match s {
            Source::Shape { outline, holes } => {
                named.extend(outline.iter().chain(holes.iter().flatten()).copied());
            }
            Source::Region(_) => return None,
        }
    }
    let faces = detect_by_layer(doc, &named);
    let inside = |ids: &[u64], p: Vec2| {
        detect_by_layer(doc, &ids.iter().copied().collect())
            .iter()
            .any(|r| r.outer.winding(p) != 0)
    };
    Some([&f.targets, &f.tools].map(|side| {
        faces
            .iter()
            .filter(|r| {
                interior_point(r).is_some_and(|p| {
                    side.iter().any(|s| match s {
                        Source::Shape { outline, holes } => {
                            inside(outline, p) && !holes.iter().any(|h| inside(h, p))
                        }
                        Source::Region(_) => false,
                    })
                })
            })
            .map(|r| picked_area(doc, r))
            .collect()
    }))
}

/// The face of `others` where `face` is, on its layer.
fn same_face(doc: &Document, face: &Region, others: &[Region]) -> Option<PickedArea> {
    let layer = crate::regions::layer_of(doc, face);
    let p = interior_point(face)?;
    let r = others
        .iter()
        .find(|r| r.contains(p) && crate::regions::layer_of(doc, r) == layer)?;
    Some(picked_area(doc, r))
}

/// Face `r` as a stored pick: its key and which side of each curve it is on.
pub(crate) fn picked_area(doc: &Document, r: &Region) -> PickedArea {
    let edges: Vec<_> = std::iter::once(&r.outer)
        .chain(&r.holes)
        .flat_map(|l| &l.edges)
        .collect();
    let left = r
        .key
        .bounds
        .iter()
        .map(|&c| {
            let carrier = Carrier::of(doc, EntityId::new(c));
            edges
                .iter()
                .find(|e| e.source == c)
                .is_some_and(|e| runs_along(carrier.as_ref(), &e.seg))
        })
        .collect();
    PickedArea {
        key: r.key.clone(),
        left,
    }
}

/// Whether a face's edge `seg` runs the way its curve `carrier` does, so
/// that the face, which is left of the edge, is left of the curve.
fn runs_along(carrier: Option<&Carrier>, seg: &Seg) -> bool {
    let at = |t: f64| {
        carrier
            .and_then(|k| k.param(seg.at(t), None))
            .unwrap_or_default()
    };
    let step = at(0.6) - at(0.4);
    // Across a circle's seam the step reads the long way round.
    (step > 0.0) == (step.abs() < 0.5)
}

/// Which side of each of its curves `r`'s outline lies on: `true` to the
/// left as the curve runs (inside, for a circle). Sorted, without repeats.
pub(crate) fn sides(doc: &Document, r: &Region) -> BTreeSet<(u64, bool)> {
    r.outer
        .edges
        .iter()
        .filter_map(|e| {
            let carrier = Carrier::of(doc, EntityId::new(e.source))?;
            Some((e.source, runs_along(Some(&carrier), &e.seg)))
        })
        .collect()
}

/// Where along curve `id` (`0..=1`) the point `p` of it is.
pub(crate) fn place(doc: &Document, id: u64, p: Vec2) -> Option<f64> {
    Carrier::of(doc, EntityId::new(id))?.param(p, None)
}

/// `areas` after an edit cut curves into `pieces` (old curve, new piece),
/// found again among the curves that bound them now. A face the edit opened
/// keeps its old entry.
pub(crate) fn areas_after(
    before: &Document,
    after: &Document,
    areas: &[PickedArea],
    pieces: &[(u64, u64)],
) -> Vec<PickedArea> {
    let bounds: BTreeSet<u64> = areas.iter().flat_map(|a| a.key.bounds.clone()).collect();
    let mut now = bounds.clone();
    now.extend(
        pieces
            .iter()
            .filter(|(old, _)| bounds.contains(old))
            .map(|&(_, new)| new),
    );
    if now == bounds {
        return areas.to_vec();
    }
    let was = detect_by_layer(before, &bounds);
    let is = detect_by_layer(after, &now);
    areas
        .iter()
        .map(|a| {
            was.binary_search_by(|r| r.key.cmp(&a.key))
                .ok()
                .and_then(|i| {
                    let p = interior_point(&was[i])?;
                    let r = is.iter().find(|r| r.contains(p))?;
                    same_face(after, r, &is)
                })
                .unwrap_or_else(|| a.clone())
        })
        .collect()
}

/// The faces the entities `ids` close, layer by layer, sorted by key.
pub(crate) fn detect_by_layer(doc: &Document, ids: &BTreeSet<u64>) -> Vec<Region> {
    let mut by_layer: BTreeMap<LayerId, Vec<locus_region::Curve>> = BTreeMap::new();
    for c in crate::regions::region_curves_of(doc, ids) {
        if let Some(e) = doc.entity(EntityId::new(c.key)) {
            by_layer.entry(e.layer).or_default().push(c);
        }
    }
    let mut out: Vec<Region> = by_layer
        .values()
        .flat_map(|c| locus_region::detect(c))
        .collect();
    out.sort_by(|a, b| a.key.cmp(&b.key));
    out
}

/// Whether `piece` lies along `old`, a curve's earlier geometry.
pub(crate) fn lies_on(doc: &Document, piece: EntityId, old_doc: &Document, old: EntityId) -> bool {
    let (Some(new), Some(was)) = (Carrier::of(doc, piece), Carrier::of(old_doc, old)) else {
        return false;
    };
    let e = was.eps().max(1e-6);
    let at = |t: f64| match new {
        Carrier::Line(l) => l.a.lerp(l.b, t),
        Carrier::Round {
            center,
            radius,
            start,
            sweep,
            ..
        } => center + Vec2::from_angle(start + sweep * t) * radius,
        Carrier::Cubic(c) => c.eval(t),
    };
    (0..=8).all(|i| {
        was.param(at(f64::from(i) / 8.0), None)
            .is_some_and(|t| t >= -e && t <= 1.0 + e)
    })
}

/// Halfway along an area's edge.
fn middle(seg: &Seg) -> Vec2 {
    match *seg {
        Seg::Line { a, b } => (a + b) * 0.5,
        Seg::Arc {
            center,
            radius,
            start,
            sweep,
        } => center + Vec2::from_angle(start + sweep / 2.0) * radius,
    }
}

/// The box round a curve, `None` for what isn't one.
pub(crate) fn bbox(doc: &Document, id: EntityId) -> Option<Aabb> {
    match doc.entity(id)?.geom {
        Geom::Line { .. } => doc.line(id).map(|l| l.bbox()),
        Geom::Circle { .. } => doc.circle(id).map(|c| c.bbox()),
        Geom::Arc { .. } => doc.arc(id).map(|a| a.bbox()),
        Geom::Bezier { .. } => doc.cubic(id).map(|c| c.bbox()),
        Geom::Point { .. } | Geom::Text { .. } => None,
    }
}

/// The rule, for the areas `replaced` (keyed to the boolean replacing each).
pub(crate) fn cut(doc: &Document, regions: &[Region], replaced: &BTreeMap<RegionKey, u64>) -> Cut {
    let mut out = Cut::default();
    let mut carriers: BTreeMap<u64, Option<Carrier>> = BTreeMap::new();
    let mut sides: BTreeMap<u64, Sides> = BTreeMap::new();
    let source = |r: &Region| replaced.get(&r.key).copied();
    // Only the curves of the replacing booleans' own shapes can lose
    // anything. What is drawn afterwards is drawn and cut in full.
    let own = own_curves(doc, replaced.values().copied().collect());
    out.sources = own.iter().map(|&id| EntityId::new(id)).collect();
    for r in regions {
        if source(r).is_some() {
            for e in std::iter::once(&r.outer)
                .chain(&r.holes)
                .flat_map(|l| &l.edges)
            {
                if own.contains(&e.source) {
                    sides.entry(e.source).or_default();
                }
            }
        }
    }
    for &id in sides.keys() {
        carriers.insert(id, Carrier::of(doc, EntityId::new(id)));
    }
    let mut outlines: Vec<(Seg, Option<LayerId>)> = Vec::new();
    let mut text_outers: BTreeSet<u64> = BTreeSet::new();
    for r in regions {
        if let Some(id) = result_of(doc, &r.key) {
            let res = doc.boolean(id).and_then(|b| b.result.as_ref());
            // The layer the outline is drawn on, `None` when it isn't.
            let layer = res
                .filter(|res| !doc.resolved(res.style.clone()).stroke_off)
                .and_then(|_| crate::regions::layer_of(doc, r));
            for e in std::iter::once(&r.outer)
                .chain(&r.holes)
                .flat_map(|l| &l.edges)
            {
                outlines.push((e.seg, layer));
            }
            continue;
        }
        let by = source(r);
        if by.is_none() {
            text_outers.extend(r.outer.edges.iter().map(|e| e.source));
        }
        for (i, l) in std::iter::once(&r.outer).chain(&r.holes).enumerate() {
            for e in &l.edges {
                let Some(s) = sides.get_mut(&e.source) else {
                    continue;
                };
                let Some(Some(c)) = carriers.get(&e.source) else {
                    continue;
                };
                let spans = c.spans(&e.seg);
                match by {
                    Some(b) => s.replaced.entry(b).or_default().extend(&spans),
                    None => {
                        s.other.extend(&spans);
                        if i == 0 {
                            s.neighbour.extend(&spans);
                        }
                    }
                }
            }
        }
    }

    // What each source curve loses, and what a curve lying along it loses.
    let mut lost: BTreeMap<u64, Spans> = BTreeMap::new();
    // (source curve, whether only another source loses these, stretches).
    let mut along: Vec<(u64, bool, Spans)> = Vec::new();
    for (&id, s) in &sides {
        let eid = EntityId::new(id);
        let Some(Some(c)) = carriers.get(&id) else {
            // A letter can't be cut in pieces: it goes whole, unless it
            // also outlines another area.
            if doc.text(eid).is_some() && !text_outers.contains(&id) {
                out.whole.insert(eid);
            }
            continue;
        };
        out.projected += 1;
        let eps = c.eps();
        let Some(layer) = doc.entity(eid).map(|e| e.layer) else {
            continue;
        };
        let (mut on_outline, mut drawn_here) = (Spans::default(), Spans::default());
        for (seg, at) in &outlines {
            let spans = c.spans(seg);
            on_outline.extend(&spans);
            if *at == Some(layer) {
                drawn_here.extend(&spans);
            }
        }
        let mut all = Spans::default();
        for spans in s.replaced.values() {
            all.extend(spans);
        }
        let shared = s.neighbour.and(&all, eps);
        let here = shared.and(&drawn_here, eps);
        let kept_for_neighbour = kept_for_neighbour(&shared, &on_outline, &drawn_here, eps);
        let gone = all.less(&kept_for_neighbour, eps);
        out.closing.extend(
            c.stretches(&here)
                .into_iter()
                .map(|stretch| (layer, stretch)),
        );
        along.push((id, true, gone.clone()));
        along.push((id, false, gone.and(&drawn_here, eps)));
        // A line lying on one that stays goes too, if that one is shown.
        if doc.entity(eid).is_some_and(|e| !e.style.stroke_off) {
            along.push((id, false, kept_for_neighbour.clone()));
        }
        // A stub bounding no area goes with a curve that keeps nothing.
        if s.other.less(&gone, eps).is_empty() && kept_for_neighbour.is_empty() {
            lost.insert(id, Spans::full());
        } else {
            lost.insert(id, gone);
        }
    }

    // Curves lying along a source (two shapes sharing a side are two lines):
    // another source goes with it; anything else goes only where it would
    // be cut twice.
    let own_has = |e: EntityId| own.contains(&e.get());
    let mut boxes: Option<Aabb> = None;
    for &(id, _, ref spans) in &along {
        if let (false, Some(Some(c))) = (spans.is_empty(), carriers.get(&id)) {
            boxes = Some(boxes.map_or(c.bbox(), |b| b.union(c.bbox())));
        }
    }
    if let Some(around) = boxes {
        for (eid, e) in doc.entities().iter() {
            if e.construction
                || matches!(e.geom, Geom::Point { .. } | Geom::Text { .. })
                || out.whole.contains(&eid)
            {
                continue;
            }
            let near = bbox(doc, eid);
            if !near.is_some_and(|b| touch(b, around)) {
                continue;
            }
            let mut extra = Spans::default();
            let mut mine: Option<Carrier> = None;
            for (of, sources_only, spans) in &along {
                if *of == eid.get() || spans.is_empty() || *sources_only && !own_has(eid) {
                    continue;
                }
                let Some(Some(c)) = carriers.get(of) else {
                    continue;
                };
                if doc.entity(EntityId::new(*of)).map(|o| o.layer) != Some(e.layer)
                    || !near.is_some_and(|b| touch(b, c.bbox()))
                {
                    continue;
                }
                let Some(this) = mine.or_else(|| Carrier::of(doc, eid)) else {
                    break;
                };
                mine = Some(this);
                extra.extend(&this.shared(c, spans));
            }
            let (Some(mine), false) = (mine, extra.is_empty()) else {
                continue;
            };
            out.projected += 1;
            carriers.insert(eid.get(), Some(mine));
            lost.entry(eid.get()).or_default().extend(&extra);
        }
    }

    for (id, gone) in lost {
        let Some(Some(c)) = carriers.get(&id) else {
            continue;
        };
        let eps = c.eps();
        let gone = gone.tidy(eps);
        if gone.is_empty() {
            continue;
        }
        let left = gone.not(eps);
        if left.is_empty() {
            out.whole.insert(EntityId::new(id));
        } else {
            out.kept.insert(EntityId::new(id), c.stretches(&left));
        }
    }
    out
}

// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a joined shape does with closed shapes that weren't picked (#870,
//! SPEC §6.3).
//!
//! The **base** of a boolean is what its picks alone make, whatever else has
//! been drawn. An unpicked shape lying wholly inside the base (touching its
//! outline counts) is a **hole**: cut out of the result's area and drawing its
//! own lines. [`crate::boolean::BooleanResult::fill_over`] only widens what is
//! painted, engraved and knocks out to cover it ([`covering`]), so no line
//! depends on that box. Either way its own fill shows. An unpicked shape that **crosses** the base is covered
//! inside it. Colours belong to pieces ([`crate::pieces`]).

use crate::boolean::{Boolean, result_of};
use crate::document::Document;
use crate::entity::Geom;
use crate::follow::Source;
use crate::ids::{BooleanId, EntityId, LayerId};
use crate::region_fill::{RegionFill, interior_point};
use crate::regions::region_curves_of;
use crate::shapes::{Outline, outlines};
use locus_geom::{Aabb, Vec2};
use locus_region::{
    Area, BoolOp, Curve, Edge, Loop, Region, RegionKey, SNAP, Seg, boolean, crossings, detect,
};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

/// A curve that can bound a region: where it is, roughly, and where it ends.
#[derive(Clone)]
struct Entry {
    id: u64,
    bbox: Aabb,
    ends: Vec<(i64, i64)>,
}

/// A layer's curves, and a digest of them: what the shapes on it depend on.
#[derive(Default)]
struct Layer {
    curves: Vec<Entry>,
    digest: DefaultHasher,
}

/// Each layer's curves, found without building any of them: fitting every
/// Bezier of a traced drawing here would take a second (#811).
fn index(doc: &Document) -> BTreeMap<LayerId, Layer> {
    let mut out: BTreeMap<LayerId, Layer> = BTreeMap::new();
    let node = |p: Vec2| {
        let n = |v: f64| (v / (4.0 * SNAP)).round() as i64;
        (n(p.x), n(p.y))
    };
    for (id, e) in doc.entities().iter() {
        if e.construction || matches!(e.geom, Geom::Point { .. } | Geom::Text { .. }) {
            continue;
        }
        let at: Vec<Vec2> = e
            .geom
            .point_refs()
            .into_iter()
            .filter_map(|p| doc.point_pos(p))
            .collect();
        let (points, ends): (Vec<Vec2>, Vec<Vec2>) = match (&e.geom, at.as_slice()) {
            (Geom::Circle { radius, .. }, [c]) => {
                let r = Vec2::new(*radius, *radius);
                (vec![*c - r, *c + r], Vec::new())
            }
            (Geom::Arc { .. }, [c, a, b]) => {
                let r = Vec2::new(c.distance(*a), c.distance(*a));
                (vec![*c - r, *c + r], vec![*a, *b])
            }
            (_, [a, .., b]) => (at.clone(), vec![*a, *b]),
            _ => continue,
        };
        let Some(bbox) = points
            .iter()
            .map(|&p| Aabb { min: p, max: p })
            .reduce(Aabb::union)
        else {
            continue;
        };
        let layer = out.entry(e.layer).or_default();
        let digest = &mut layer.digest;
        id.get().hash(digest);
        std::mem::discriminant(&e.geom).hash(digest);
        if let Geom::Circle { radius, .. } = e.geom {
            radius.to_bits().hash(digest);
        }
        for p in &at {
            p.x.to_bits().hash(digest);
            p.y.to_bits().hash(digest);
        }
        layer.curves.push(Entry {
            id: id.get(),
            bbox,
            ends: ends.into_iter().map(node).collect(),
        });
    }
    // Whether short ends close shapes there is part of what they are (#1010).
    let open = crate::end_gaps::old_way(doc);
    for (id, layer) in &mut out {
        open.contains(&id.get()).hash(&mut layer.digest);
    }
    out
}

fn holds(a: Aabb, b: Aabb) -> bool {
    a.min.x <= b.min.x + SNAP
        && a.min.y <= b.min.y + SNAP
        && a.max.x + SNAP >= b.max.x
        && a.max.y + SNAP >= b.max.y
}

fn apart(a: Aabb, b: Aabb) -> bool {
    a.min.x > b.max.x + SNAP
        || b.min.x > a.max.x + SNAP
        || a.min.y > b.max.y + SNAP
        || b.min.y > a.max.y + SNAP
}

/// The closed outlines of a layer that could meet `around`: those of the
/// curves there and of everything joined to them or to `picked`. None where
/// only `picked` is there.
fn outlines_near(
    doc: &Document,
    layer: &[Entry],
    around: Aabb,
    picked: &BTreeSet<u64>,
) -> Vec<Outline> {
    let near = |e: &Entry| !picked.contains(&e.id) && !apart(e.bbox, around);
    if !layer.iter().any(near) {
        return Vec::new();
    }
    let mut at: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
    for (i, e) in layer.iter().enumerate() {
        for n in &e.ends {
            at.entry(*n).or_default().push(i);
        }
    }
    let mut taken = vec![false; layer.len()];
    let mut todo: Vec<usize> = (0..layer.len())
        .filter(|&i| near(&layer[i]) || picked.contains(&layer[i].id))
        .collect();
    for &i in &todo {
        taken[i] = true;
    }
    while let Some(i) = todo.pop() {
        for n in &layer[i].ends {
            for &j in &at[n] {
                if !taken[j] {
                    taken[j] = true;
                    todo.push(j);
                }
            }
        }
    }
    let ids = layer
        .iter()
        .zip(taken)
        .filter_map(|(e, t)| t.then_some(e.id))
        .collect();
    let mut curves: BTreeMap<u64, Vec<Curve>> = BTreeMap::new();
    for c in region_curves_of(doc, &ids) {
        curves.entry(c.key).or_default().push(c);
    }
    outlines(doc, &curves)
}

/// One unpicked shape that a boolean's base holds or crosses.
pub(crate) struct Unpicked {
    /// For a crossing shape, the others wholly within it, by index.
    pub(crate) within: Vec<usize>,
    pub(crate) curves: BTreeSet<u64>,
    /// Everything within its outline.
    pub(crate) area: Area,
    /// Wholly inside the base.
    pub(crate) hole: bool,
}

/// What one boolean's base does with the unpicked shapes of its layer.
pub(crate) struct Met {
    pub(crate) layer: LayerId,
    pub(crate) base: Area,
    pub(crate) shapes: Arc<Vec<Unpicked>>,
}

/// The curves `b` was made from; `None` when the file didn't keep them.
fn picked_curves(b: &Boolean) -> Option<BTreeSet<u64>> {
    if let Some(f) = &b.follow {
        return Some(
            f.sources()
                .flat_map(|s| match s {
                    Source::Shape { outline, .. } => outline.clone(),
                    Source::Region(k) => k.bounds.clone(),
                })
                .collect(),
        );
    }
    let p = b.picked.as_ref()?;
    let areas = p.targets.iter().chain(&p.tools);
    Some(
        areas
            .flat_map(|a| a.key.bounds.iter().copied())
            .chain(p.removes.iter().copied())
            .collect(),
    )
}

fn filled_outlines(faces: &[Region]) -> Vec<locus_region::Loop> {
    faces.iter().map(|f| f.outer.clone()).collect()
}

/// What the picks alone make. `found` gives the loops of a source that is
/// named by its key (a letter, another boolean's result).
fn base(
    doc: &Document,
    b: &Boolean,
    found: &impl Fn(&RegionKey) -> Option<Vec<locus_region::Loop>>,
) -> Option<Area> {
    let own = |ids: &BTreeSet<u64>| region_curves_of(doc, ids);
    let (targets, tools) = if let Some(f) = &b.follow {
        let side = |sources: &[Source]| -> Option<Area> {
            let mut area = Area::default();
            for s in sources {
                match s {
                    Source::Region(k) => area.loops.extend(found(k)?),
                    Source::Shape { outline, .. } => {
                        let faces = detect(&own(&outline.iter().copied().collect()));
                        area.loops.extend(filled_outlines(&faces));
                    }
                }
            }
            Some(area)
        };
        (side(&f.targets)?, side(&f.tools)?)
    } else {
        let p = b.picked.as_ref()?;
        // Each pick among the curves of all picks on its layer.
        let mut named: BTreeMap<LayerId, BTreeSet<u64>> = BTreeMap::new();
        for a in p.targets.iter().chain(&p.tools) {
            for &id in &a.key.bounds {
                if let Some(e) = doc.entity(EntityId::new(id)) {
                    named.entry(e.layer).or_default().insert(id);
                }
            }
        }
        let faces: Vec<Region> = named.values().flat_map(|ids| detect(&own(ids))).collect();
        let side = |areas: &[crate::boolean::PickedArea]| -> Option<Area> {
            let mut area = Area::default();
            for a in areas {
                match faces.iter().find(|r| r.key == a.key) {
                    Some(r) => area.loops.extend(r.to_area().loops),
                    None => area.loops.extend(found(&a.key)?),
                }
            }
            Some(area)
        };
        (side(&p.targets)?, side(&p.tools)?)
    };
    Some(boolean(&targets, &tools, b.op))
}

fn bbox(a: &Area) -> Option<Aabb> {
    a.loops
        .iter()
        .filter_map(locus_region::Loop::bbox)
        .reduce(Aabb::union)
}

/// A difference too thin to be anything, around a shape of this size.
fn nothing(a: &Area, around: &Area) -> bool {
    let length: f64 = around.edges().map(|e| e.seg.length()).sum();
    a.area() <= SNAP * length
}

/// Where one area lies against another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lies {
    /// All inside, touching the outline included.
    Within,
    Outside,
    Across,
}

/// Some edges of an area, by left side, so that an edge need only look at
/// those level with it: a traced outline has thousands.
struct Edges<'a> {
    by_left: Vec<(Aabb, &'a locus_region::Seg)>,
    widest: f64,
}

impl<'a> Edges<'a> {
    /// Those of `area` that come near `around`.
    fn of(area: &'a Area, around: Aabb) -> Self {
        let mut by_left: Vec<(Aabb, &locus_region::Seg)> = area
            .edges()
            .map(|e| (e.seg.bbox(), &e.seg))
            .filter(|(x, _)| !apart(*x, around))
            .collect();
        by_left.sort_by(|a, b| a.0.min.x.total_cmp(&b.0.min.x));
        let widest = by_left
            .iter()
            .map(|(x, _)| x.max.x - x.min.x)
            .fold(0.0, f64::max);
        Self { by_left, widest }
    }

    fn near(&self, x: Aabb) -> Vec<&'a locus_region::Seg> {
        let from = self
            .by_left
            .partition_point(|(y, _)| y.min.x < x.min.x - self.widest - SNAP);
        self.by_left[from..]
            .iter()
            .take_while(|(y, _)| y.min.x <= x.max.x + SNAP)
            .filter(|(y, _)| !apart(x, *y))
            .map(|(_, s)| *s)
            .collect()
    }
}

/// Where to test along an edge that `close` edges come near: between each two
/// places where it meets one of them, since it can change sides nowhere else.
fn samples(seg: &locus_region::Seg, close: &[&locus_region::Seg]) -> Vec<f64> {
    let mut stops = vec![0.0, 1.0];
    for s in close {
        // Crossings and touches, then the ends of a stretch run along.
        let ends = [s.at(0.0), s.at(1.0)];
        for p in crossings(seg, s)
            .into_iter()
            .chain(ends.into_iter().filter(|p| seg.distance(*p) <= SNAP))
        {
            stops.push(seg.param_of(p).clamp(0.0, 1.0));
        }
    }
    stops.sort_by(f64::total_cmp);
    std::iter::once(0.0)
        .chain(stops.windows(2).map(|w| f64::midpoint(w[0], w[1])))
        .collect()
}

/// Which sides of `of` the outline `loops` goes: (inside, outside). Running
/// along `of`'s outline is neither. Stops as soon as both are known.
fn walk(loops: &[locus_region::Loop], of: &Area, edges: &Edges) -> (bool, bool) {
    let Some(within) = bbox(of) else {
        return (false, true);
    };
    let (mut inside, mut outside) = (false, false);
    for l in loops {
        // Testing a point costs a pass over `of`. Along a loop that stays
        // clear of its edges the side cannot change, so one test serves.
        let mut known = false;
        for e in &l.edges {
            let x = e.seg.bbox();
            // Clear of all of `of`, so outside it: most of a long outline.
            if apart(x, within) {
                outside = true;
                if inside {
                    return (true, true);
                }
                continue;
            }
            let close = edges.near(x);
            if !close.is_empty() {
                known = false;
            } else if known {
                continue;
            }
            for t in samples(&e.seg, &close) {
                let p = e.seg.at(t);
                if close.iter().any(|s| s.distance(p) <= SNAP) {
                    continue;
                }
                if !apart(within, Aabb { min: p, max: p }) && of.contains(p) {
                    inside = true;
                } else {
                    outside = true;
                }
                if inside && outside {
                    return (true, true);
                }
                if close.is_empty() {
                    known = true;
                    break;
                }
            }
        }
    }
    (inside, outside)
}

/// How `a` lies against `b`. No boolean unless their outlines run along one
/// another throughout: one traced outline can have thousands of edges, and a
/// boolean with it takes a third of a second. Unlike the booleans, it can
/// call an overlap a few millionths of a mm² `Across`.
fn lies(a: &Area, b: &Area) -> Lies {
    let (Some(around), Some(beyond)) = (bbox(a), bbox(b)) else {
        return Lies::Outside;
    };
    let mine = walk(&a.loops, b, &Edges::of(b, around));
    // Whether `b`'s outline goes inside `a`: an `a` with its own outline all
    // on one side can still hold some of `b`'s, a hole or a notch.
    let enters = || walk(&b.loops, a, &Edges::of(a, beyond)).0;
    match mine {
        (true, true) => Lies::Across,
        (true, false) if enters() => Lies::Across,
        (true, false) => Lies::Within,
        (false, true) if enters() => Lies::Across,
        (false, true) => Lies::Outside,
        // All along `b`'s outline.
        (false, false) if nothing(&boolean(a, b, BoolOp::Subtract), a) => Lies::Within,
        (false, false) if nothing(&boolean(a, b, BoolOp::Intersect), a) => Lies::Outside,
        (false, false) => Lies::Across,
    }
}

/// What [`unpicked`] depends on.
fn key(layer: &Layer, picked: &BTreeSet<u64>, base: &Area) -> u64 {
    let mut h = layer.digest.clone();
    picked.hash(&mut h);
    for e in base.edges() {
        for t in [0.0, 0.5] {
            let p = e.seg.at(t);
            p.x.to_bits().hash(&mut h);
            p.y.to_bits().hash(&mut h);
        }
    }
    h.finish()
}

/// One edit asks for the same shapes several times over (the areas, the fills
/// and the lines), and on a traced drawing working them out takes a second:
/// the last few are kept, by [`key`].
fn remembered(key: u64, make: impl FnOnce() -> Vec<Unpicked>) -> Arc<Vec<Unpicked>> {
    thread_local! {
        static KEPT: RefCell<Vec<(u64, Arc<Vec<Unpicked>>)>> = const { RefCell::new(Vec::new()) };
    }
    const MOST: usize = 8;
    if let Some(found) = KEPT.with_borrow(|k| {
        k.iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| Arc::clone(v))
    }) {
        return found;
    }
    let made = Arc::new(make());
    KEPT.with_borrow_mut(|k| {
        if k.len() >= MOST {
            k.remove(0);
        }
        k.push((key, Arc::clone(&made)));
    });
    made
}

/// The closed shapes of `layer` that weren't picked and that `base` holds or
/// crosses.
fn unpicked(
    doc: &Document,
    layer: &[Entry],
    around: Aabb,
    picked: &BTreeSet<u64>,
    base: &Area,
) -> Vec<Unpicked> {
    let all = outlines_near(doc, layer, around, picked);
    // A copy lying exactly on a picked shape is that shape drawn twice,
    // not a shape of its own.
    let picks: Vec<Area> = all
        .iter()
        .filter(|o| o.ids.is_subset(picked))
        .map(|o| Area {
            loops: filled_outlines(&o.faces),
        })
        .collect();
    let copy = |area: &Area| {
        picks.iter().any(|p| {
            (p.area() - area.area()).abs() <= SNAP * area.area().sqrt()
                && nothing(&boolean(area, p, BoolOp::Subtract), area)
        })
    };
    let mut shapes: Vec<Unpicked> = all
        .iter()
        .filter(|o| o.ids.is_disjoint(picked))
        .filter_map(|o| {
            let area = Area {
                loops: filled_outlines(&o.faces),
            };
            if apart(bbox(&area)?, around) || copy(&area) {
                return None;
            }
            let hole = match lies(&area, base) {
                Lies::Within => true,
                Lies::Across => false,
                Lies::Outside => return None,
            };
            Some(Unpicked {
                within: Vec::new(),
                curves: o.ids.clone(),
                area,
                hole,
            })
        })
        .collect();
    let sized: Vec<(Option<Aabb>, f64)> = shapes
        .iter()
        .map(|s| (bbox(&s.area), s.area.area()))
        .collect();
    for n in 0..shapes.len() {
        // A hole's needn't be known: what is within one is a hole too.
        if shapes[n].hole {
            continue;
        }
        let around = sized[n].0;
        shapes[n].within = (0..shapes.len())
            .filter(|&o| {
                o != n
                    && sized[o].0.zip(around).is_some_and(|(b, a)| holds(a, b))
                    && sized[o].1 < sized[n].1
                    && lies(&shapes[o].area, &shapes[n].area) == Lies::Within
            })
            .collect();
    }
    shapes
}

/// For each boolean with a result whose picks are known: its base and the
/// unpicked shapes on its layer that the base holds or crosses.
pub(crate) fn met(
    doc: &Document,
    found: &impl Fn(&RegionKey) -> Option<Vec<locus_region::Loop>>,
) -> BTreeMap<BooleanId, Met> {
    let mut out = BTreeMap::new();
    let mut layers = None;
    for (id, b) in doc.booleans() {
        if b.result.is_none() {
            continue;
        }
        let Some(picked) = picked_curves(b) else {
            continue;
        };
        let Some(layer) = b
            .targets
            .first()
            .and_then(|k| crate::regions::key_layer(doc, k))
        else {
            continue;
        };
        if !doc.layer(layer).is_some_and(|l| l.visible) {
            continue;
        }
        let Some(base) = base(doc, b, found) else {
            continue;
        };
        let Some(around) = bbox(&base) else {
            continue;
        };
        let entries = layers.get_or_insert_with(|| index(doc));
        let Some(entries) = entries.get(&layer) else {
            continue;
        };
        // Its own offsets are no holes of it (#939).
        let own = crate::depends::made_from_shape(doc, *id);
        let digest = if own.is_empty() {
            picked.clone()
        } else {
            picked.union(&own).copied().collect()
        };
        let shapes = remembered(key(entries, &digest, &base), || {
            if own.is_empty() {
                return unpicked(doc, &entries.curves, around, &picked, &base);
            }
            let others: Vec<Entry> = entries
                .curves
                .iter()
                .filter(|e| !own.contains(&e.id))
                .cloned()
                .collect();
            unpicked(doc, &others, around, &picked, &base)
        });
        out.insert(
            *id,
            Met {
                layer,
                base,
                shapes,
            },
        );
    }
    out
}

/// Loops all one way round, so a union or difference takes them together.
fn anticlockwise<'a>(shapes: impl Iterator<Item = &'a Unpicked>) -> Area {
    Area {
        loops: shapes
            .flat_map(|s| &s.area.loops)
            .map(|l| {
                if l.area() >= 0.0 {
                    l.clone()
                } else {
                    l.reversed()
                }
            })
            .collect(),
    }
}

/// `area`, the boolean of the current sources, with the holes cut out.
pub(crate) fn applied(area: Area, met: &Met) -> Area {
    // All the holes at once: one at a time is seconds on a plate with
    // hundreds of them.
    let holes = anticlockwise(cutting(&area, &met.shapes).into_iter());
    if holes.loops.is_empty() {
        return area;
    }
    boolean(&area, &holes, BoolOp::Subtract)
}

/// Whether `l` and `gap` run along one another all the way: every piece of
/// each lies on pieces of the other that are of the same curve.
fn same_outline(l: &Loop, gap: &Area) -> bool {
    fn on(from: &[&Edge], to: &[&Edge]) -> bool {
        let mut by_curve: HashMap<u64, Vec<&Seg>> = HashMap::new();
        for e in to {
            by_curve.entry(e.source).or_default().push(&e.seg);
        }
        from.iter().all(|e| {
            by_curve.get(&e.source).is_some_and(|segs| {
                [0.0, 0.25, 0.5, 0.75, 1.0].iter().all(|&t| {
                    let p = e.seg.at(t);
                    segs.iter().any(|s| s.distance(p) <= SNAP)
                })
            })
        })
    }
    let theirs: Vec<&Edge> = gap.edges().collect();
    let mine: Vec<&Edge> = l.edges.iter().collect();
    on(&mine, &theirs) && on(&theirs, &mine)
}

/// Whether `l` is inside `gap` and nowhere within SNAP of its outline.
fn well_inside(l: &Loop, gap: &Area, around: Aabb) -> bool {
    let edges = Edges::of(gap, around);
    let clear = |a: &Seg, b: &Seg| {
        crossings(a, b).is_empty()
            && [b.start(), b.end()].iter().all(|&p| a.distance(p) > SNAP)
            && [a.start(), a.end()].iter().all(|&p| b.distance(p) > SNAP)
    };
    l.edges
        .iter()
        .all(|e| edges.near(e.seg.bbox()).iter().all(|g| clear(&e.seg, g)))
        && l.edges.first().is_some_and(|e| gap.contains(e.seg.start()))
}

/// The holes there is something to cut away for. Faces drawn round a shape
/// already have it as a gap, so on a traced drawing none of them is, and the
/// boolean took a quarter of a second to say so (#883).
fn cutting<'a>(area: &Area, shapes: &'a [Unpicked]) -> Vec<&'a Unpicked> {
    // Both by the left of their boxes, so each hole looks only near itself.
    let mut gaps: Vec<(Aabb, Area)> = Vec::new();
    let mut islands: Vec<Aabb> = Vec::new();
    for l in &area.loops {
        let Some(around) = l.bbox() else { continue };
        if l.area() > 0.0 {
            islands.push(around);
        } else {
            let gap = Area {
                loops: vec![l.reversed()],
            };
            gaps.push((around, gap));
        }
    }
    gaps.sort_by(|a, b| a.0.min.x.total_cmp(&b.0.min.x));
    islands.sort_by(|a, b| a.min.x.total_cmp(&b.min.x));
    let widest = gaps
        .iter()
        .map(|(b, _)| b.max.x - b.min.x)
        .fold(0.0, f64::max);
    // Nothing of `area` is in `l`: it is a gap's own outline, or well inside
    // one, and no part of the area standing in that gap reaches it.
    let bare = |l: &Loop| {
        let Some(around) = l.bbox() else {
            return false;
        };
        let end = gaps.partition_point(|g| g.0.min.x <= around.min.x + SNAP);
        gaps[..end]
            .iter()
            .rev()
            .take_while(|g| g.0.min.x + widest + SNAP >= around.min.x)
            .any(|(b, gap)| {
                let from = islands.partition_point(|i| i.min.x < b.min.x - SNAP);
                holds(*b, around)
                    && islands[from..]
                        .iter()
                        .take_while(|i| i.min.x <= around.max.x + SNAP)
                        .all(|i| !holds(*b, *i) || apart(*i, around))
                    && (same_outline(l, gap) || well_inside(l, gap, around))
            })
    };
    let empty = |hole: &Area| hole.loops.iter().all(bare);
    shapes
        .iter()
        .filter(|s| s.hole && !empty(&s.area))
        .collect()
}

/// Where a result with **Fill over holes** on is painted, engraved and knocks
/// out: its area with its holes put back, by region index (#870).
#[must_use]
pub fn covering(doc: &Document, regions: &[Region]) -> BTreeMap<usize, Area> {
    let ticked = |id: BooleanId| {
        doc.boolean(id)
            .and_then(|b| b.result.as_ref())
            .is_some_and(|r| r.fill_over)
    };
    let mut out = BTreeMap::new();
    if !doc.booleans().keys().any(|id| ticked(*id)) {
        return out;
    }
    let all = met(doc, &|k| {
        let i = regions.binary_search_by(|r| r.key.cmp(k)).ok()?;
        Some(regions[i].to_area().loops)
    });
    let results: Vec<(usize, BooleanId)> = regions
        .iter()
        .enumerate()
        .filter_map(|(i, r)| Some((i, result_of(doc, &r.key).filter(|id| ticked(*id))?)))
        .collect();
    for &(i, id) in &results {
        let Some(m) = all.get(&id) else {
            continue;
        };
        // A result in several pieces takes the holes within each.
        let alone = results.iter().filter(|(_, o)| *o == id).count() == 1;
        let outer = Area {
            loops: vec![regions[i].outer.clone()],
        };
        let around = regions[i].outer.bbox();
        let holes = anticlockwise(m.shapes.iter().filter(|s| {
            s.hole
                && (alone
                    || around.zip(bbox(&s.area)).is_some_and(|(a, b)| holds(a, b))
                        && lies(&s.area, &outer) != Lies::Outside)
        }));
        if !holes.loops.is_empty() {
            let area = regions[i].to_area();
            out.insert(i, boolean(&area, &holes, BoolOp::Union));
        }
    }
    out
}

/// The booleans whose result has something **Fill over holes** could cover
/// (#1060): a hole as `met` found it ([`Across::drawn`]), with a part that
/// has no fill of its own. A result on a hidden layer can't be told, so it
/// counts. `fills` is in the order of `regions`.
#[must_use]
pub fn fillable(
    doc: &Document,
    regions: &[Region],
    fills: &[Option<RegionFill>],
    met: &[Across],
) -> BTreeSet<BooleanId> {
    let hidden = |b: &Boolean| {
        let layer = b
            .targets
            .first()
            .and_then(|k| crate::regions::key_layer(doc, k));
        layer.is_some_and(|l| !doc.layer(l).is_some_and(|l| l.visible))
    };
    let mut out: BTreeSet<BooleanId> = doc
        .booleans()
        .iter()
        .filter(|(_, b)| b.result.is_some() && hidden(b))
        .map(|(id, _)| *id)
        .collect();
    for m in met.iter().filter(|m| m.drawn) {
        if out.contains(&m.boolean) {
            continue;
        }
        let bare = regions.iter().enumerate().any(|(i, r)| {
            r.outer.bbox().is_some_and(|b| holds(m.bbox, b))
                && fills
                    .get(i)
                    .and_then(Option::as_ref)
                    .and_then(RegionFill::painted)
                    .is_none()
                && result_of(doc, &r.key).is_none()
                && crate::regions::layer_of(doc, r) == Some(m.layer)
                && interior_point(r)
                    .is_some_and(|p| m.area.loops.iter().any(|l| l.winding(p) != 0))
        });
        if bare {
            out.insert(m.boolean);
        }
    }
    out
}

/// What the unpicked shapes mean for the areas of `regions`.
#[derive(Debug, Default)]
pub(crate) struct Shown {
    /// Every face of a hole, and that boolean: the lines around it are cut
    /// as though it were one of the sources.
    pub(crate) holes: BTreeMap<RegionKey, u64>,
    /// The unpicked shapes a result holds or crosses.
    pub(crate) met: Vec<Across>,
}

/// An unpicked shape and the base of the boolean whose result it is under or
/// over: engraving marks the shape only outside it, so nothing twice.
#[derive(Debug, Clone, PartialEq)]
pub struct Across {
    pub boolean: BooleanId,
    pub layer: LayerId,
    pub entities: BTreeSet<EntityId>,
    /// Everything within the shape's outline.
    pub area: Area,
    /// The box round [`Self::area`].
    pub bbox: Aabb,
    pub base: Area,
    /// A hole: it draws its own lines, so nothing else draws along them.
    pub drawn: bool,
    /// The edges of [`Self::area`] by left side, and the widest of them:
    /// every edge of a result asks which run past it, and a traced shape has
    /// thousands.
    by_left: Vec<(Aabb, locus_region::Edge)>,
    widest: f64,
}

impl Across {
    /// Whether the shape still draws its own line at `p`: a curve of its
    /// outline runs there, and nothing has cut that part away or hidden it.
    pub(crate) fn draws(
        &self,
        doc: &Document,
        replaced: &crate::boolean::Replaced,
        p: Vec2,
    ) -> bool {
        let at = Aabb { min: p, max: p };
        if !self.drawn || apart(self.bbox, at) {
            return false;
        }
        let from = self
            .by_left
            .partition_point(|(x, _)| x.min.x < p.x - self.widest - SNAP);
        self.by_left[from..]
            .iter()
            .take_while(|(x, _)| x.min.x <= p.x + SNAP)
            .filter(|(x, _)| !apart(*x, at))
            .any(|(_, edge)| {
                let e = EntityId::new(edge.source);
                edge.seg.distance(p) <= SNAP
                    && !replaced.curves.contains(&e)
                    && replaced.kept.get(&e).is_none_or(|left| {
                        left.iter().any(|s| s.closest_point(p).distance(p) <= SNAP)
                    })
                    && doc.entity(e).is_some_and(|x| !x.style.stroke_off)
            })
    }
}

/// The holes and crossing shapes of the booleans' results, and the faces of
/// the holes.
pub(crate) fn shown(doc: &Document, regions: &[Region]) -> Shown {
    let mut out = Shown::default();
    if doc.booleans().values().all(|b| b.result.is_none()) {
        return out;
    }
    let found = |k: &RegionKey| {
        let i = regions.binary_search_by(|r| r.key.cmp(k)).ok()?;
        Some(regions[i].to_area().loops)
    };
    let all = met(doc, &found);
    if all.values().all(|m| m.shapes.is_empty()) {
        return out;
    }
    let boxes: Vec<Aabb> = all
        .values()
        .flat_map(|m| m.shapes.iter())
        .filter_map(|s| bbox(&s.area))
        .collect();
    let faces: Vec<(usize, LayerId, Vec2)> = regions
        .iter()
        .enumerate()
        .filter(|(_, r)| {
            r.outer
                .bbox()
                .is_some_and(|b| boxes.iter().any(|a| !apart(*a, b)))
        })
        .filter(|(_, r)| result_of(doc, &r.key).is_none() && !crate::text_regions::is_text(doc, r))
        .filter_map(|(i, r)| Some((i, crate::regions::layer_of(doc, r)?, interior_point(r)?)))
        .collect();
    let live: BTreeSet<BooleanId> = regions
        .iter()
        .filter_map(|r| result_of(doc, &r.key))
        .collect();
    for (id, m) in all.iter().filter(|(id, _)| live.contains(id)) {
        let first = out.met.len();
        out.met.extend(m.shapes.iter().map(|s| {
            let mut by_left: Vec<(Aabb, locus_region::Edge)> =
                s.area.edges().map(|e| (e.seg.bbox(), *e)).collect();
            by_left.sort_by(|a, b| a.0.min.x.total_cmp(&b.0.min.x));
            let widest = by_left
                .iter()
                .map(|(x, _)| x.max.x - x.min.x)
                .fold(0.0, f64::max);
            Across {
                by_left,
                widest,
                boolean: *id,
                layer: m.layer,
                entities: s.curves.iter().map(|&c| EntityId::new(c)).collect(),
                area: s.area.clone(),
                bbox: bbox(&s.area).unwrap_or(Aabb {
                    min: Vec2::ZERO,
                    max: Vec2::ZERO,
                }),
                drawn: false,
                base: m.base.clone(),
            }
        }));
        // Faces by where they are, so each shape looks only at its own.
        let mut across: Vec<(usize, LayerId, Vec2)> = faces.clone();
        across.sort_by(|a, b| a.2.x.total_cmp(&b.2.x));
        for (n, s) in m.shapes.iter().enumerate() {
            let inside = |a: &Area, p| a.loops.iter().any(|l| l.winding(p) != 0);
            let around = bbox(&s.area);
            // A crossing shape's own faces are not those of a shape wholly
            // within it.
            let within: Vec<&Unpicked> = s.within.iter().map(|&o| &m.shapes[o]).collect();
            let from = around.map_or(across.len(), |a| {
                across.partition_point(|(_, _, p)| p.x < a.min.x - SNAP)
            });
            let own: Vec<(usize, Vec2)> = across[from..]
                .iter()
                .take_while(|(_, _, p)| around.is_some_and(|a| p.x <= a.max.x + SNAP))
                .filter(|(_, l, p)| {
                    *l == m.layer
                        && around.is_some_and(|a| a.contains(*p, SNAP))
                        && inside(&s.area, *p)
                        && !within.iter().any(|w| inside(&w.area, *p))
                })
                .map(|(i, _, p)| (*i, *p))
                .collect();
            if s.hole {
                out.met[first + n].drawn = true;
                for (i, _) in own {
                    out.holes.insert(regions[i].key.clone(), id.get());
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use locus_geom::{Circle, Line};
    use locus_region::Shape;
    use proptest::prelude::*;

    fn square(x: f64, y: f64, side: f64) -> Area {
        let at = |dx: f64, dy: f64| Vec2::new(x + dx * side, y + dy * side);
        let p = [at(0.0, 0.0), at(1.0, 0.0), at(1.0, 1.0), at(0.0, 1.0)];
        Area {
            loops: vec![locus_region::Loop {
                edges: (0..4)
                    .map(|i| locus_region::Edge {
                        seg: locus_region::Seg::Line {
                            a: p[i],
                            b: p[(i + 1) % 4],
                        },
                        source: 1 + i as u64,
                    })
                    .collect(),
            }],
        }
    }

    fn circle(x: f64, y: f64, r: f64) -> Area {
        let regions = detect(&[Curve {
            key: 9,
            shape: Shape::Circle(Circle {
                center: Vec2::new(x, y),
                radius: r,
            }),
        }]);
        regions[0].to_area()
    }

    fn joined(shapes: &[Area]) -> Area {
        let loops = shapes.iter().flat_map(|a| a.loops.clone()).collect();
        boolean(&Area { loops }, &Area::default(), BoolOp::Union)
    }

    fn less(from: &Area, shape: &Area) -> Area {
        boolean(from, shape, BoolOp::Subtract)
    }

    /// The same loops in the same order, each starting at the same edge, to
    /// within what a second boolean shifts the last digits by.
    fn assert_as_the_boolean(area: &Area, holes: &[Area]) {
        let shapes: Vec<Unpicked> = holes
            .iter()
            .map(|a| Unpicked {
                within: Vec::new(),
                curves: BTreeSet::new(),
                area: a.clone(),
                hole: true,
            })
            .collect();
        let all = anticlockwise(shapes.iter());
        let want = if holes.is_empty() {
            area.clone()
        } else {
            boolean(area, &all, BoolOp::Subtract)
        };
        let met = Met {
            layer: LayerId::new(0),
            base: Area::default(),
            shapes: Arc::new(shapes),
        };
        let got = applied(area.clone(), &met);
        assert_eq!(got.loops.len(), want.loops.len(), "{got:?}\n{want:?}");
        for (g, w) in got.loops.iter().zip(&want.loops) {
            assert_eq!(g.edges.len(), w.edges.len(), "{g:?}\n{w:?}");
            for (a, b) in g.edges.iter().zip(&w.edges) {
                assert_eq!(a.source, b.source, "{g:?}\n{w:?}");
                for t in [0.0, 0.5, 1.0] {
                    assert!(a.seg.at(t).distance(b.seg.at(t)) < 1e-6, "{g:?}\n{w:?}");
                }
            }
        }
    }

    /// #883: holes the faces already have are not cut again, and the result
    /// is what cutting them made.
    #[test]
    fn holes_already_cut_change_nothing() {
        let plate = square(0.0, 0.0, 100.0);
        let hole = square(10.0, 10.0, 20.0);
        let cut = less(&plate, &hole);
        assert!(cutting(&cut, &unpicked_of(&hole)).is_empty());
        assert!(!cutting(&plate, &unpicked_of(&hole)).is_empty());
        let inner = square(15.0, 15.0, 5.0);
        assert!(cutting(&cut, &unpicked_of(&inner)).is_empty());
        for holes in [
            vec![hole.clone()],
            vec![hole.clone(), inner.clone()],
            vec![inner],
            vec![hole.clone(), square(50.0, 50.0, 10.0)],
        ] {
            assert_as_the_boolean(&plate, &holes);
            assert_as_the_boolean(&cut, &holes);
        }
        // Touching the outline, and each other; crossing the outline.
        for holes in [
            vec![square(0.0, 40.0, 10.0)],
            vec![square(40.0, 40.0, 10.0), square(50.0, 40.0, 10.0)],
            vec![square(95.0, 40.0, 10.0)],
        ] {
            assert_as_the_boolean(&plate, &holes);
            let already = holes.iter().fold(plate.clone(), |a, h| less(&a, h));
            assert_as_the_boolean(&already, &holes);
        }
        // Two separate areas, one with a gap of its own, and circles.
        let two = joined(&[cut.clone(), circle(150.0, 50.0, 30.0)]);
        let round = circle(150.0, 50.0, 8.0);
        assert_as_the_boolean(&two, &[hole.clone(), round.clone()]);
        assert_as_the_boolean(&less(&two, &round), &[hole, round]);
    }

    /// A part of the area standing in a gap is cut by a hole that reaches it.
    #[test]
    fn a_hole_over_an_island_is_cut() {
        let frame = less(&square(0.0, 0.0, 100.0), &square(20.0, 20.0, 60.0));
        let area = joined(&[frame, square(40.0, 40.0, 20.0)]);
        let over = square(30.0, 30.0, 40.0);
        assert_eq!(cutting(&area, &unpicked_of(&over)).len(), 1);
        assert_as_the_boolean(&area, &[over]);
        let clear = square(22.0, 22.0, 10.0);
        assert!(cutting(&area, &unpicked_of(&clear)).is_empty());
        assert_as_the_boolean(&area, &[clear]);
    }

    /// Only what is surely covered is left out: a hole a hair past the gap
    /// is still cut.
    #[test]
    fn a_hole_a_hair_off_the_gap_is_cut() {
        let cut = less(&square(0.0, 0.0, 100.0), &square(10.0, 10.0, 20.0));
        let past = square(10.0 - 3.0 * SNAP, 10.0 - 3.0 * SNAP, 20.0 + 6.0 * SNAP);
        assert_eq!(cutting(&cut, &unpicked_of(&past)).len(), 1);
        let shifted = square(10.0 + 3.0 * SNAP, 10.0, 20.0);
        assert_eq!(cutting(&cut, &unpicked_of(&shifted)).len(), 1);
        let within = square(10.0 + 3.0 * SNAP, 10.0 + 3.0 * SNAP, 20.0 - 6.0 * SNAP);
        assert!(cutting(&cut, &unpicked_of(&within)).is_empty());
        for hole in [past, shifted, within] {
            assert_as_the_boolean(&cut, &[hole]);
        }
    }

    /// The hole is the gap's own outline, with part of the area standing in
    /// the gap; and a shape of two faces, one on a gap and one across another
    /// area.
    #[test]
    fn a_hole_that_also_reaches_other_area_is_cut() {
        let frame = less(&square(0.0, 0.0, 100.0), &square(20.0, 20.0, 60.0));
        let area = joined(&[frame, square(40.0, 40.0, 20.0)]);
        let gap = square(20.0, 20.0, 60.0);
        assert_eq!(cutting(&area, &unpicked_of(&gap)).len(), 1);
        assert_as_the_boolean(&area, &[gap]);

        let cut = less(&square(0.0, 0.0, 100.0), &square(10.0, 10.0, 20.0));
        let two = joined(&[cut, square(150.0, 0.0, 50.0)]);
        let mut faces = square(10.0, 10.0, 20.0);
        faces.loops.extend(square(140.0, 10.0, 20.0).loops);
        assert_eq!(cutting(&two, &unpicked_of(&faces)).len(), 1);
        assert_as_the_boolean(&two, &[faces]);
    }

    fn unpicked_of(a: &Area) -> Vec<Unpicked> {
        vec![Unpicked {
            within: Vec::new(),
            curves: BTreeSet::new(),
            area: a.clone(),
            hole: true,
        }]
    }

    proptest! {
        /// Squares on a coarse grid, so they often touch, nest and coincide.
        #[test]
        fn random_holes_match_the_boolean(
            gaps in prop::collection::vec((0..9u32, 0..9u32, 1..4u32), 0..5),
            islands in prop::collection::vec((0..9u32, 0..9u32, 1..3u32), 0..3),
            holes in prop::collection::vec((0..9u32, 0..9u32, 1..4u32), 1..6),
        ) {
            let at = |&(x, y, s): &(u32, u32, u32)| {
                square(f64::from(x) * 10.0, f64::from(y) * 10.0, f64::from(s) * 10.0)
            };
            let mut area = square(0.0, 0.0, 100.0);
            for g in &gaps {
                area = less(&area, &at(g));
            }
            for i in &islands {
                area = joined(&[area, at(i)]);
            }
            let holes: Vec<Area> = holes.iter().map(at).collect();
            assert_as_the_boolean(&area, &holes);
        }
    }

    /// [`lies`] as two booleans tell it: the meaning it must keep.
    fn by_booleans(a: &Area, b: &Area) -> Lies {
        if nothing(&boolean(a, b, BoolOp::Subtract), a) {
            Lies::Within
        } else if nothing(&boolean(a, b, BoolOp::Intersect), a) {
            Lies::Outside
        } else {
            Lies::Across
        }
    }

    /// The faces of shapes on a coarse grid, so that they often touch, share
    /// sides or meet at corners. A shape within another gives a face with a
    /// hole.
    fn face() -> impl Strategy<Value = Area> {
        let at = || (0..9i32, 0..9i32).prop_map(|(x, y)| Vec2::new(f64::from(x), f64::from(y)));
        let shape = prop_oneof![
            (at(), at()).prop_map(|(a, b)| {
                let c = [a, Vec2::new(b.x, a.y), b, Vec2::new(a.x, b.y)];
                sides(&c)
            }),
            (at(), at(), at()).prop_map(|(a, b, c)| sides(&[a, b, c])),
            (at(), 1..5i32).prop_map(|(c, r)| vec![Shape::Circle(Circle {
                center: c,
                radius: f64::from(r),
            })]),
        ];
        (
            prop::collection::vec(shape, 1..3),
            any::<prop::sample::Index>(),
        )
            .prop_filter_map("no face", |(shapes, pick)| {
                let curves: Vec<Curve> = shapes
                    .into_iter()
                    .flatten()
                    .enumerate()
                    .map(|(n, shape)| Curve {
                        key: n as u64,
                        shape,
                    })
                    .collect();
                let faces = detect(&curves);
                (!faces.is_empty()).then(|| {
                    let f = &faces[pick.index(faces.len())];
                    Area {
                        loops: std::iter::once(f.outer.clone())
                            .chain(f.holes.iter().cloned())
                            .collect(),
                    }
                })
            })
    }

    fn sides(corners: &[Vec2]) -> Vec<Shape> {
        (0..corners.len())
            .map(|i| (corners[i], corners[(i + 1) % corners.len()]))
            .filter(|(a, b)| a != b)
            .map(|(a, b)| Shape::Line(Line { a, b }))
            .collect()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]

        #[test]
        fn lies_agrees_with_the_booleans(a in face(), b in face()) {
            // An overlap or an overhang too thin for a boolean to count is
            // the one place the two may differ: a point can still be in it.
            let sliver = |op| {
                let left = boolean(&a, &b, op).area();
                left > 0.0 && nothing(&boolean(&a, &b, op), &a)
            };
            prop_assume!(!sliver(BoolOp::Subtract) && !sliver(BoolOp::Intersect));
            prop_assert_eq!(lies(&a, &b), by_booleans(&a, &b));
        }
    }
}

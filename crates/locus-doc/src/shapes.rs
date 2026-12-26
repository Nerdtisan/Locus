// SPDX-License-Identifier: AGPL-3.0-or-later

//! Whole shapes (SPEC §6.3, #706): what a click means while picking a
//! boolean's sides.
//!
//! Regions are the faces of everything on a layer, so two overlapping
//! rectangles are three of them. A *shape* is what was drawn: a closed
//! outline of curves joined together, whatever else crosses it. It is
//! given as the regions inside it now, so a boolean stores the same keys a
//! pick of single regions would, and nothing is added to the file.

use crate::document::Document;
use crate::entity::Geom;
use crate::ids::{EntityId, LayerId};
use crate::region_fill::interior_point;
use locus_geom::{Aabb, Vec2};
use locus_region::{Curve, Region, RegionKey, SNAP, Seg, detect};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};
use std::sync::Arc;

/// Outlines that share a corner and also cross are told apart one curve at a
/// time; a tangle of more curves than this falls back to its faces.
const MAX_TANGLE: usize = 400;

/// One shape: the regions inside its outline, less those of outlines
/// entirely inside it, which are holes in it.
#[derive(Debug, Clone, PartialEq)]
struct Shape {
    areas: BTreeSet<RegionKey>,
    /// The curves of its outline: how a following boolean names it (#708).
    outline: Vec<u64>,
    /// Its outline's area, mm², holes included.
    size: f64,
}

/// The shapes of a document.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Shapes {
    shapes: Vec<Shape>,
    /// The shapes each region is part of, smallest first.
    of: BTreeMap<RegionKey, Vec<usize>>,
    /// The curves they were found from, by entity, so that naming them for a
    /// following boolean fits no Bézier again (#811).
    curves: Arc<BTreeMap<u64, Vec<Curve>>>,
}

impl Shapes {
    /// Finds the shapes among `regions`, the document's, which were built
    /// from `all` ([`crate::regions::region_curves`]). Letters and booleans'
    /// results are shapes of their own already, so aren't here.
    #[must_use]
    pub fn find(doc: &Document, regions: &[Region], all: impl IntoIterator<Item = Curve>) -> Self {
        let mut on: BTreeMap<LayerId, Vec<&Region>> = BTreeMap::new();
        for r in regions {
            if crate::boolean::result_of(doc, &r.key).is_none()
                && !crate::text_regions::is_text(doc, r)
                && let Some(l) = crate::regions::layer_of(doc, r)
            {
                on.entry(l).or_default().push(r);
            }
        }
        let mut curves: BTreeMap<LayerId, BTreeMap<u64, Vec<Curve>>> = BTreeMap::new();
        for c in all {
            if let Some(e) = doc.entity(EntityId::new(c.key)) {
                let layer = curves.entry(e.layer).or_default();
                layer.entry(c.key).or_default().push(c);
            }
        }
        let mut shapes = Vec::new();
        for (layer, regions) in &on {
            if let Some(curves) = curves.get(layer) {
                let inside = Inside::new(regions);
                shapes.extend(
                    outlines(doc, curves)
                        .iter()
                        .filter_map(|o| inside.shape_of(o)),
                );
            }
        }
        let mut found = Self::new(shapes);
        found.curves = Arc::new(curves.into_values().flatten().collect());
        found
    }

    /// The curves they were found from, by entity.
    pub(crate) fn curves(&self) -> &BTreeMap<u64, Vec<Curve>> {
        &self.curves
    }

    fn new(mut shapes: Vec<Shape>) -> Self {
        shapes.sort_by(|a, b| a.size.total_cmp(&b.size).then(a.areas.cmp(&b.areas)));
        shapes.dedup_by(|a, b| a.areas == b.areas);
        let full = Self::indexed(shapes);
        // An outline entirely inside another is a hole in it.
        let cut = full
            .shapes
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let holes: BTreeSet<usize> = s
                    .areas
                    .iter()
                    .filter_map(|k| full.of.get(k))
                    .flatten()
                    .copied()
                    .filter(|&j| {
                        let h = &full.shapes[j].areas;
                        j != i && h.len() < s.areas.len() && h.is_subset(&s.areas)
                    })
                    .collect();
                let hole = |k: &RegionKey| holes.iter().any(|&j| full.shapes[j].areas.contains(k));
                Shape {
                    outline: s.outline.clone(),
                    areas: s.areas.iter().filter(|k| !hole(k)).cloned().collect(),
                    size: s.size,
                }
            })
            .filter(|s| !s.areas.is_empty())
            .collect();
        Self::indexed(cut)
    }

    /// `shapes`, smallest first, with the lists of which hold each region.
    fn indexed(shapes: Vec<Shape>) -> Self {
        let mut of: BTreeMap<RegionKey, Vec<usize>> = BTreeMap::new();
        for (i, s) in shapes.iter().enumerate() {
            for k in &s.areas {
                of.entry(k.clone()).or_default().push(i);
            }
        }
        Self {
            shapes,
            of,
            curves: Arc::default(),
        }
    }

    /// `areas` as the whole shapes they are made of (#708), or `None` if
    /// they aren't exactly some shapes together. A shape that the others
    /// already cover isn't named.
    pub(crate) fn sources(&self, areas: &BTreeSet<RegionKey>) -> Option<Vec<usize>> {
        let mut inside: Vec<usize> = areas
            .iter()
            .filter_map(|k| self.of.get(k))
            .flatten()
            .copied()
            .collect::<BTreeSet<usize>>()
            .into_iter()
            .filter(|&i| self.shapes[i].areas.is_subset(areas))
            .collect();
        let mut i = 0;
        while let Some(&shape) = inside.get(i) {
            let covered = self.shapes[shape].areas.iter().all(|k| {
                inside
                    .iter()
                    .any(|&o| o != shape && self.shapes[o].areas.contains(k))
            });
            if covered {
                inside.remove(i);
            } else {
                i += 1;
            }
        }
        let covered: BTreeSet<&RegionKey> =
            inside.iter().flat_map(|&i| &self.shapes[i].areas).collect();
        (covered.len() == areas.len()).then_some(inside)
    }

    /// Each shape's outline and the regions in it, smallest first.
    pub(crate) fn outlines(&self) -> impl Iterator<Item = (&[u64], &BTreeSet<RegionKey>)> {
        self.shapes.iter().map(|s| (s.outline.as_slice(), &s.areas))
    }

    fn holding(&self, area: &RegionKey) -> impl Iterator<Item = &BTreeSet<RegionKey>> {
        self.of
            .get(area)
            .into_iter()
            .flatten()
            .map(|&i| &self.shapes[i].areas)
    }

    /// The shape a click in `area` takes: where shapes overlap, one that
    /// isn't `taken` already (picked on the boolean's other side), and of
    /// those the smallest. An area no outline goes round is taken alone.
    #[must_use]
    pub fn pick(&self, area: &RegionKey, taken: &BTreeSet<RegionKey>) -> BTreeSet<RegionKey> {
        self.holding(area)
            .find(|s| !s.is_subset(taken))
            .or_else(|| self.holding(area).next())
            .cloned()
            .unwrap_or_else(|| BTreeSet::from([area.clone()]))
    }

    /// `picked` without `shape`: areas it shares
    /// with another shape picked whole stay.
    #[must_use]
    pub fn unpick(
        &self,
        picked: &BTreeSet<RegionKey>,
        shape: &BTreeSet<RegionKey>,
    ) -> BTreeSet<RegionKey> {
        let kept: BTreeSet<&RegionKey> = shape
            .iter()
            .flat_map(|k| self.holding(k))
            .filter(|s| *s != shape && s.is_subset(picked))
            .flatten()
            .collect();
        picked
            .iter()
            .filter(|k| !shape.contains(*k) || kept.contains(k))
            .cloned()
            .collect()
    }

    /// How many things `areas` are, to say in words: each shape that is all
    /// there is one, and so is each area left over.
    #[must_use]
    pub fn count(&self, areas: &BTreeSet<RegionKey>) -> usize {
        let whole: BTreeSet<usize> = areas
            .iter()
            .filter_map(|k| self.of.get(k))
            .flatten()
            .copied()
            .filter(|&i| self.shapes[i].areas.is_subset(areas))
            .collect();
        let covered = |k: &&RegionKey| {
            self.of
                .get(k)
                .is_some_and(|of| of.iter().any(|i| whole.contains(i)))
        };
        whole.len() + areas.iter().filter(|k| !covered(k)).count()
    }

    /// The shapes `areas` are parts of. An area of one shape only says which
    /// is meant, so those go first: the rest of a rectangle and its overlap
    /// with another are that rectangle, not both.
    #[must_use]
    pub fn grow(&self, areas: &BTreeSet<RegionKey>) -> BTreeSet<RegionKey> {
        let mut out = BTreeSet::new();
        let count = |k: &RegionKey| self.of.get(k).map_or(0, Vec::len);
        let (sure, shared): (Vec<_>, Vec<_>) = areas.iter().partition(|k| count(k) < 2);
        for k in sure.into_iter().chain(shared) {
            if !out.contains(k) {
                out.extend(self.pick(k, &BTreeSet::new()));
            }
        }
        out
    }
}

/// A closed outline, as the faces its curves alone make.
pub(crate) struct Outline {
    pub(crate) ids: BTreeSet<u64>,
    pub(crate) faces: Vec<Region>,
}

impl Outline {
    fn of(ids: BTreeSet<u64>, curves: &BTreeMap<u64, Vec<Curve>>) -> Option<Self> {
        let own: Vec<Curve> = ids
            .iter()
            .filter_map(|id| curves.get(id))
            .flatten()
            .copied()
            .collect();
        let faces = detect(&own);
        (!faces.is_empty()).then_some(Self { ids, faces })
    }

    fn size(&self) -> f64 {
        self.faces.iter().map(|f| f.outer.area()).sum()
    }
}

/// A layer's regions, with what finding those inside an outline needs.
struct Inside<'a> {
    regions: &'a [&'a Region],
    by_bounds: HashMap<&'a [u64], Vec<&'a Region>>,
    probes: Vec<(Option<Aabb>, Option<Vec2>)>,
}

impl<'a> Inside<'a> {
    fn new(regions: &'a [&'a Region]) -> Self {
        let mut by_bounds: HashMap<&[u64], Vec<&Region>> = HashMap::new();
        for r in regions {
            by_bounds.entry(&r.key.bounds).or_default().push(r);
        }
        Self {
            regions,
            by_bounds,
            probes: regions
                .iter()
                .map(|r| (r.outer.bbox(), interior_point(r)))
                .collect(),
        }
    }

    fn shape_of(&self, o: &Outline) -> Option<Shape> {
        let size = o.size();
        // Nothing crosses it, as nearly always: it is one region's outline.
        let ids: Vec<u64> = o.ids.iter().copied().collect();
        let same = |r: &&&Region| (r.outer.area() - size).abs() <= 1e-9 * size;
        if let Some(r) = self
            .by_bounds
            .get(ids.as_slice())
            .and_then(|rs| rs.iter().find(same))
        {
            return Some(Shape {
                areas: BTreeSet::from([r.key.clone()]),
                outline: ids,
                size,
            });
        }
        let bbox = o
            .faces
            .iter()
            .filter_map(|f| f.outer.bbox())
            .reduce(Aabb::union)?;
        let areas: BTreeSet<RegionKey> = self
            .regions
            .iter()
            .zip(&self.probes)
            .filter(|(_, (b, p))| {
                b.is_some_and(|b| {
                    b.min.x >= bbox.min.x - SNAP
                        && b.min.y >= bbox.min.y - SNAP
                        && b.max.x <= bbox.max.x + SNAP
                        && b.max.y <= bbox.max.y + SNAP
                }) && p.is_some_and(|p| o.faces.iter().any(|f| f.contains(p)))
            })
            .map(|(r, _)| r.key.clone())
            .collect();
        (!areas.is_empty()).then_some(Shape {
            areas,
            outline: ids,
            size,
        })
    }
}

/// A curve, or part of one, between two junctions.
struct Link {
    id: u64,
    ends: [usize; 2],
    length: f64,
    /// The closed path it is part of, if its points alone make one.
    path: Option<u64>,
}

/// One entity's outline, piece by piece, and the length up to each.
struct Run {
    id: u64,
    pieces: Vec<(f64, Seg)>,
    length: f64,
    bbox: Aabb,
    /// Its ends; `None` for one closed on itself.
    ends: Option<[usize; 2]>,
    /// Where loose ends rest on it, as lengths along it.
    cuts: Vec<(f64, usize)>,
    path: Option<u64>,
}

impl Run {
    fn new(id: u64, curves: &[Curve], ends: Option<[usize; 2]>, path: Option<u64>) -> Option<Self> {
        let mut length = 0.0;
        let pieces: Vec<(f64, Seg)> = curves
            .iter()
            .map(|c| {
                let seg = seg(&c.shape);
                let from = length;
                length += seg.length();
                (from, seg)
            })
            .collect();
        let bbox = pieces.iter().map(|(_, s)| s.bbox()).reduce(Aabb::union)?;
        Some(Self {
            id,
            pieces,
            length,
            bbox,
            ends,
            cuts: Vec::new(),
            path,
        })
    }

    /// How far along it `p` is, if it is on it.
    fn along(&self, p: Vec2) -> Option<f64> {
        let b = &self.bbox;
        if p.x < b.min.x - SNAP
            || p.y < b.min.y - SNAP
            || p.x > b.max.x + SNAP
            || p.y > b.max.y + SNAP
        {
            return None;
        }
        self.pieces
            .iter()
            .find(|(_, s)| s.distance(p) <= SNAP)
            .map(|(from, s)| from + s.param_of(p).clamp(0.0, 1.0) * s.length())
    }

    /// It as links from junction to junction.
    fn links(mut self, out: &mut Vec<Link>) {
        self.cuts.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut stops = self.cuts;
        match self.ends {
            Some([a, b]) => {
                stops.insert(0, (0.0, a));
                stops.push((self.length, b));
            }
            // Round again to the first.
            None => {
                let first = stops.first().map(|&(at, n)| (at + self.length, n));
                stops.extend(first);
            }
        }
        out.extend(stops.windows(2).map(|w| Link {
            id: self.id,
            ends: [w[0].1, w[1].1],
            length: w[1].0 - w[0].0,
            path: self.path,
        }));
    }
}

fn seg(s: &locus_region::Shape) -> Seg {
    match *s {
        locus_region::Shape::Line(l) => Seg::Line { a: l.a, b: l.b },
        locus_region::Shape::Circle(c) => Seg::Arc {
            center: c.center,
            radius: c.radius,
            start: 0.0,
            sweep: core::f64::consts::TAU,
        },
        locus_region::Shape::Arc(a) => Seg::Arc {
            center: a.center,
            radius: a.radius(),
            start: a.start_angle(),
            sweep: a.sweep(),
        },
    }
}

/// The closed outlines among one layer's `curves`, by entity.
pub(crate) fn outlines(doc: &Document, curves: &BTreeMap<u64, Vec<Curve>>) -> Vec<Outline> {
    let mut nodes = Nodes::default();
    let mut runs: Vec<Run> = Vec::new();
    let paths = closed_paths(doc, curves);
    // The places curves end at, and how many do.
    let mut ending: Vec<(Vec2, usize)> = Vec::new();
    for (&id, own) in curves {
        let entity = EntityId::new(id);
        let Some(ends) = doc
            .entity(entity)
            .and_then(|e| crate::strokes::ends(doc, entity, e))
        else {
            continue;
        };
        let ends = ends.map(|(a, b)| {
            [a, b].map(|p| {
                let n = nodes.at(p);
                if n == ending.len() {
                    ending.push((p, 0));
                }
                ending[n].1 += 1;
                n
            })
        });
        runs.extend(Run::new(id, own, ends, paths.get(&id).copied()));
    }
    // A loose end resting on another curve is joined to it there, as a
    // divider drawn from edge to edge is.
    for (n, (p, count)) in ending.iter().enumerate() {
        if *count == 1 {
            for r in runs
                .iter_mut()
                .filter(|r| !r.ends.is_some_and(|e| e.contains(&n)))
            {
                if let Some(at) = r.along(*p) {
                    r.cuts.push((at, n));
                }
            }
        }
    }
    let mut found: Vec<Outline> = Vec::new();
    let mut links: Vec<Link> = Vec::new();
    for r in runs {
        if r.ends.is_none() && r.cuts.is_empty() {
            found.extend(Outline::of(BTreeSet::from([r.id]), curves));
        } else {
            r.links(&mut links);
        }
    }
    for links in joined(links, nodes.count) {
        outlines_of(&links, curves, &mut found);
    }
    found
}

/// The curves whose own points join them in one closed path, by its lowest
/// ID: what was drawn in one go, wherever its corners happen to lie.
fn closed_paths(doc: &Document, curves: &BTreeMap<u64, Vec<Curve>>) -> HashMap<u64, u64> {
    let ends = |id: u64| match doc.entity(EntityId::new(id))?.geom {
        Geom::Line { start, end }
        | Geom::Arc { start, end, .. }
        | Geom::Bezier { start, end, .. } => Some([start, end]),
        Geom::Circle { .. } | Geom::Point { .. } | Geom::Text { .. } => None,
    };
    let mut at: HashMap<EntityId, Vec<u64>> = HashMap::new();
    for &id in curves.keys() {
        for p in ends(id).into_iter().flatten() {
            at.entry(p).or_default().push(id);
        }
    }
    let mut out = HashMap::new();
    let mut seen: BTreeSet<u64> = BTreeSet::new();
    for &first in curves.keys() {
        if !seen.insert(first) {
            continue;
        }
        let mut path = vec![first];
        let mut closed = true;
        let mut i = 0;
        while let Some(&id) = path.get(i) {
            i += 1;
            for p in ends(id).into_iter().flatten() {
                let here = at.get(&p).map_or(&[][..], Vec::as_slice);
                closed &= here.len() == 2;
                path.extend(here.iter().filter(|c| seen.insert(**c)));
            }
        }
        if closed {
            out.extend(path.into_iter().map(|id| (id, first)));
        }
    }
    out
}

/// The outlines of one connected set of curves without loose ends.
fn outlines_of(links: &[Link], curves: &BTreeMap<u64, Vec<Curve>>, found: &mut Vec<Outline>) {
    let mut at: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, l) in links.iter().enumerate() {
        at.entry(l.ends[0]).or_default().push(i);
        at.entry(l.ends[1]).or_default().push(i);
    }
    let all: BTreeSet<u64> = links.iter().map(|l| l.id).collect();
    let Some(whole) = Outline::of(all, curves) else {
        return;
    };
    // One path round, crossing itself or not (a star).
    if at.values().all(|v| v.len() == 2) {
        found.push(whole);
        return;
    }
    // Closed paths that only touch, each with points of its own, were drawn
    // as separate shapes.
    let mut paths: BTreeMap<u64, BTreeSet<u64>> = BTreeMap::new();
    if links.iter().all(|l| {
        l.path
            .map(|p| paths.entry(p).or_default().insert(l.id))
            .is_some()
    }) {
        found.extend(paths.into_values().filter_map(|p| Outline::of(p, curves)));
        return;
    }
    // Curves meeting at junctions: the cells they make, as a divider splits
    // a rectangle. Euler's formula says how many there are if curves meet
    // only where they are joined.
    if whole.faces.len() + at.len() == links.len() + 1 || links.len() > MAX_TANGLE {
        found.extend(whole.faces.into_iter().map(|f| Outline {
            ids: f.key.bounds.iter().copied().collect(),
            faces: vec![f],
        }));
        return;
    }
    // They cross as well: shapes that share a corner or an edge and overlap.
    // Each curve's shape is the shortest way round through it.
    let ways: BTreeSet<BTreeSet<u64>> = (0..links.len())
        .filter_map(|i| way_round(links, &at, i))
        .collect();
    found.extend(ways.into_iter().filter_map(|w| Outline::of(w, curves)));
}

/// The shortest closed way through `links[via]`.
fn way_round(links: &[Link], at: &HashMap<usize, Vec<usize>>, via: usize) -> Option<BTreeSet<u64>> {
    /// Nearest first out of the heap; ties in a fixed order.
    struct Next(f64, usize);
    impl PartialEq for Next {
        fn eq(&self, o: &Self) -> bool {
            self.cmp(o) == Ordering::Equal
        }
    }
    impl Eq for Next {}
    impl PartialOrd for Next {
        fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
            Some(self.cmp(o))
        }
    }
    impl Ord for Next {
        fn cmp(&self, o: &Self) -> Ordering {
            o.0.total_cmp(&self.0).then(o.1.cmp(&self.1))
        }
    }
    let [start, goal] = links[via].ends;
    let mut best: HashMap<usize, (f64, usize)> = HashMap::from([(start, (0.0, via))]);
    let mut heap = BinaryHeap::from([Next(0.0, start)]);
    while let Some(Next(d, n)) = heap.pop() {
        if n == goal {
            let mut ids = BTreeSet::from([links[via].id]);
            let mut n = goal;
            while n != start {
                let l = &links[best.get(&n)?.1];
                ids.insert(l.id);
                n = if l.ends[0] == n { l.ends[1] } else { l.ends[0] };
            }
            return Some(ids);
        }
        if best.get(&n).is_some_and(|b| b.0 < d) {
            continue;
        }
        for &i in at.get(&n)?.iter().filter(|&&i| i != via) {
            let l = &links[i];
            let to = if l.ends[0] == n { l.ends[1] } else { l.ends[0] };
            let d = d + l.length;
            if best.get(&to).is_none_or(|b| d < b.0) {
                best.insert(to, (d, i));
                heap.push(Next(d, to));
            }
        }
    }
    None
}

/// `links` without the ones that lead nowhere, in connected sets.
fn joined(mut links: Vec<Link>, nodes: usize) -> Vec<Vec<Link>> {
    let mut degree = vec![0_usize; nodes];
    let mut at: Vec<Vec<usize>> = vec![Vec::new(); nodes];
    for (i, l) in links.iter().enumerate() {
        for n in l.ends {
            degree[n] += 1;
            at[n].push(i);
        }
    }
    let mut gone = vec![false; links.len()];
    let mut loose: Vec<usize> = (0..nodes).filter(|&n| degree[n] == 1).collect();
    while let Some(n) = loose.pop() {
        for &i in &at[n] {
            if !std::mem::replace(&mut gone[i], true) {
                for m in links[i].ends {
                    degree[m] -= 1;
                    if degree[m] == 1 {
                        loose.push(m);
                    }
                }
            }
        }
    }
    let mut i = 0;
    links.retain(|_| {
        i += 1;
        !gone[i - 1]
    });
    let mut set: Vec<usize> = (0..nodes).collect();
    fn root(set: &mut [usize], mut n: usize) -> usize {
        while set[n] != n {
            set[n] = set[set[n]];
            n = set[n];
        }
        n
    }
    for l in &links {
        let (a, b) = (root(&mut set, l.ends[0]), root(&mut set, l.ends[1]));
        set[a] = b;
    }
    let mut out: BTreeMap<usize, Vec<Link>> = BTreeMap::new();
    for l in links {
        out.entry(root(&mut set, l.ends[0])).or_default().push(l);
    }
    out.into_values().collect()
}

/// Numbers the places curves end at; ends within [`SNAP`] are one place, as
/// they are to region detection.
#[derive(Default)]
struct Nodes {
    cells: HashMap<(i64, i64), Vec<(Vec2, usize)>>,
    count: usize,
}

impl Nodes {
    fn at(&mut self, p: Vec2) -> usize {
        #[allow(clippy::cast_possible_truncation)] // saturates
        let cell = |v: f64| (v / SNAP).floor() as i64;
        let (x, y) = (cell(p.x), cell(p.y));
        for i in -1..=1 {
            for j in -1..=1 {
                let near = (x.saturating_add(i), y.saturating_add(j));
                let hit = self
                    .cells
                    .get(&near)
                    .and_then(|c| c.iter().find(|(q, _)| q.distance(p) <= SNAP));
                if let Some((_, n)) = hit {
                    return *n;
                }
            }
        }
        let n = self.count;
        self.count += 1;
        self.cells.entry((x, y)).or_default().push((p, n));
        n
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::regions::{region_curves, regions};
    use crate::testutil::{add, line, pt};

    struct Pic {
        doc: Document,
        regions: Vec<Region>,
        shapes: Shapes,
    }

    fn pic(draw: impl FnOnce(&mut Document)) -> Pic {
        let mut doc = Document::new();
        draw(&mut doc);
        let regions = regions(&doc);
        let shapes = Shapes::find(&doc, &regions, region_curves(&doc));
        Pic {
            doc,
            regions,
            shapes,
        }
    }

    impl Pic {
        fn at(&self, x: f64, y: f64) -> RegionKey {
            let q = Vec2::new(x, y);
            self.regions
                .iter()
                .find(|r| r.contains(q))
                .unwrap()
                .key
                .clone()
        }

        fn area(&self, keys: &BTreeSet<RegionKey>) -> f64 {
            self.regions
                .iter()
                .filter(|r| keys.contains(&r.key))
                .map(Region::area)
                .sum()
        }

        /// The area of the shape a click at a point takes.
        fn click(&self, x: f64, y: f64) -> f64 {
            let a = self.area(&self.shapes.pick(&self.at(x, y), &BTreeSet::new()));
            (a * 1e6).round() / 1e6
        }
    }

    fn closed(doc: &mut Document, at: &[(f64, f64)]) -> Vec<EntityId> {
        let p: Vec<_> = at.iter().map(|&(x, y)| pt(doc, x, y)).collect();
        (0..p.len())
            .map(|i| line(doc, p[i], p[(i + 1) % p.len()]))
            .collect()
    }

    fn rect(doc: &mut Document, x: f64, y: f64, w: f64, h: f64) {
        closed(doc, &[(x, y), (x + w, y), (x + w, y + h), (x, y + h)]);
    }

    fn circle(doc: &mut Document, x: f64, y: f64, radius: f64) {
        let center = pt(doc, x, y);
        add(doc, Geom::Circle { center, radius });
    }

    /// The owner's A13 rectangles.
    #[test]
    fn crossing_outlines_are_taken_whole() {
        let p = pic(|d| {
            rect(d, 0.0, 0.0, 40.0, 30.0);
            rect(d, 20.0, 10.0, 40.0, 40.0);
        });
        assert_eq!(p.regions.len(), 3);
        assert_eq!(p.click(5.0, 5.0), 1200.0);
        assert_eq!(p.click(50.0, 40.0), 1600.0);
        // In the overlap: the smaller, or the one not taken yet.
        assert_eq!(p.click(30.0, 20.0), 1200.0);
        let overlap = p.at(30.0, 20.0);
        let first = p.shapes.pick(&p.at(5.0, 5.0), &BTreeSet::new());
        let second = p.shapes.pick(&overlap, &first);
        assert_eq!(p.area(&second), 1600.0);
        // Dropping one keeps what the other shares with it.
        let all: BTreeSet<_> = first.union(&second).cloned().collect();
        assert_eq!(p.shapes.unpick(&all, &first), second);
        assert_eq!(p.shapes.unpick(&first, &first), BTreeSet::new());
        assert_eq!((p.shapes.count(&all), p.shapes.count(&first)), (2, 1));
        assert_eq!(p.shapes.count(&BTreeSet::from([p.at(5.0, 5.0)])), 1);
        // Both taken: the smallest again, so a click still does something.
        let both = first.union(&second).cloned().collect();
        assert_eq!(p.shapes.pick(&overlap, &both), first);
    }

    #[test]
    fn selected_areas_grow_to_their_shapes() {
        let p = pic(|d| {
            rect(d, 0.0, 0.0, 40.0, 30.0);
            rect(d, 20.0, 10.0, 30.0, 25.0);
        });
        let grow = |at: &[(f64, f64)]| {
            let keys = at.iter().map(|&(x, y)| p.at(x, y)).collect();
            p.area(&p.shapes.grow(&keys))
        };
        assert_eq!(grow(&[(5.0, 5.0)]), 1200.0);
        // The overlap alone is the smaller; with the rest of the first
        // rectangle it is the first rectangle, though the second is smaller.
        assert_eq!(grow(&[(30.0, 20.0)]), 750.0);
        assert_eq!(grow(&[(5.0, 5.0), (30.0, 20.0)]), 1200.0);
        assert_eq!(grow(&[(5.0, 5.0), (45.0, 32.0)]), 1200.0 + 750.0 - 400.0);
        assert_eq!(grow(&[]), 0.0);
    }

    #[test]
    fn an_outline_inside_another_is_a_hole_in_it() {
        let p = pic(|d| {
            rect(d, 0.0, 0.0, 40.0, 40.0);
            rect(d, 10.0, 10.0, 20.0, 20.0);
            rect(d, 15.0, 15.0, 5.0, 5.0);
        });
        assert_eq!(p.click(2.0, 2.0), 1200.0);
        assert_eq!(p.click(12.0, 12.0), 375.0);
        assert_eq!(p.click(17.0, 17.0), 25.0);
        // So it is when a third shape crosses them, cutting up both.
        let p = pic(|d| {
            rect(d, 0.0, 0.0, 40.0, 40.0);
            rect(d, 10.0, 10.0, 20.0, 20.0);
            rect(d, 20.0, 20.0, 100.0, 5.0);
        });
        assert_eq!(p.click(2.0, 2.0), 1200.0);
        assert_eq!(p.click(12.0, 12.0), 400.0);
        assert_eq!(p.click(100.0, 22.0), 500.0);
    }

    #[test]
    fn shapes_side_by_side_and_divided_ones() {
        // Each with its own line on the edge they share.
        let p = pic(|d| {
            rect(d, 0.0, 0.0, 10.0, 10.0);
            rect(d, 10.0, 0.0, 20.0, 10.0);
        });
        assert_eq!((p.click(5.0, 5.0), p.click(15.0, 5.0)), (100.0, 200.0));
        // A divider joined at both ends, from corner to corner.
        let p = pic(|d| {
            let p: Vec<_> = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)]
                .iter()
                .map(|&(x, y)| pt(d, x, y))
                .collect();
            for (a, b) in [(0, 1), (1, 2), (2, 3), (3, 0), (0, 2)] {
                line(d, p[a], p[b]);
            }
        });
        assert_eq!((p.click(8.0, 2.0), p.click(2.0, 8.0)), (50.0, 50.0));
    }

    #[test]
    fn a_line_across_a_shape_is_ignored() {
        let across = |from: f64, to: f64| {
            pic(|d| {
                rect(d, 0.0, 0.0, 10.0, 10.0);
                let (a, b) = (pt(d, from, 4.0), pt(d, to, 4.0));
                line(d, a, b);
            })
        };
        let p = across(-5.0, 15.0);
        assert_eq!(p.regions.len(), 2);
        assert_eq!((p.click(5.0, 2.0), p.click(5.0, 8.0)), (100.0, 100.0));
        // Drawn from edge to edge it is joined to both, and divides it.
        let p = across(0.0, 10.0);
        assert_eq!((p.click(5.0, 2.0), p.click(5.0, 8.0)), (40.0, 60.0));
        // Joined at one edge only, it doesn't.
        let p = across(0.0, 15.0);
        assert_eq!((p.click(5.0, 2.0), p.click(5.0, 8.0)), (100.0, 100.0));
        // A chord divides a circle, and another shape may cross both halves.
        let p = pic(|d| {
            circle(d, 0.0, 0.0, 10.0);
            let (a, b) = (pt(d, -10.0, 0.0), pt(d, 10.0, 0.0));
            line(d, a, b);
            rect(d, -2.0, -2.0, 4.0, 30.0);
        });
        let half = core::f64::consts::PI * 50.0;
        assert!((p.click(-5.0, 2.0) - half).abs() < 1e-5);
        assert!((p.click(-5.0, -2.0) - half).abs() < 1e-5);
        assert_eq!(p.click(0.0, 20.0), 120.0);
    }

    #[test]
    fn a_path_that_crosses_itself_is_one_shape() {
        let p = pic(|d| {
            let star: Vec<_> = (0..5)
                .map(|i| {
                    let a = f64::from(i) * 0.8 * core::f64::consts::TAU / 2.0;
                    (10.0 * a.sin(), 10.0 * a.cos())
                })
                .collect();
            closed(d, &star);
        });
        assert_eq!(p.regions.len(), 6, "five points and the middle");
        let all: f64 = p.regions.iter().map(Region::area).sum();
        assert!((p.click(0.0, 0.0) - all).abs() < 1e-5);
        assert!((p.click(0.0, 8.0) - all).abs() < 1e-5);
    }

    /// Snapped to the same corner, or standing on the same edge, they are
    /// joined end to end and still two shapes.
    #[test]
    fn overlapping_shapes_that_share_a_corner_or_an_edge() {
        let p = pic(|d| {
            rect(d, 0.0, 0.0, 40.0, 30.0);
            rect(d, 0.0, 0.0, 20.0, 50.0);
        });
        assert_eq!(p.click(30.0, 10.0), 1200.0);
        assert_eq!(p.click(10.0, 40.0), 1000.0);
        assert_eq!(p.click(10.0, 10.0), 1000.0);
        // The same corner point, not only the same place.
        let p = pic(|d| {
            let o = pt(d, 0.0, 0.0);
            for (w, h) in [(40.0, 30.0), (20.0, 50.0)] {
                let q = [o, pt(d, w, 0.0), pt(d, w, h), pt(d, 0.0, h)];
                for i in 0..4 {
                    line(d, q[i], q[(i + 1) % 4]);
                }
            }
        });
        assert_eq!(p.click(30.0, 10.0), 1200.0);
        assert_eq!(p.click(10.0, 40.0), 1000.0);
        // Corner to opposite corner of the overlap: both corners shared.
        let p = pic(|d| {
            closed(d, &[(0.0, 0.0), (40.0, 0.0), (40.0, 30.0), (0.0, 30.0)]);
            closed(d, &[(0.0, 0.0), (50.0, -10.0), (40.0, 30.0), (10.0, 25.0)]);
        });
        assert_eq!(p.click(1.0, 29.0), 1200.0);
        assert_eq!(p.click(45.0, -5.0), 1300.0);
    }

    /// Circles, and an area only crossing lines make.
    #[test]
    fn circles_and_areas_without_an_outline() {
        let p = pic(|d| {
            circle(d, 0.0, 0.0, 10.0);
            circle(d, 12.0, 0.0, 10.0);
        });
        let one = core::f64::consts::PI * 100.0;
        assert!((p.click(-5.0, 0.0) - one).abs() < 1e-5);
        assert!((p.click(6.0, 0.0) - one).abs() < 1e-5);
        let p = pic(|d| {
            for i in 0..3 {
                let v = f64::from(i) * 10.0;
                for (a, b) in [((v, -5.0), (v, 25.0)), ((-5.0, v), (25.0, v))] {
                    let (a, b) = (pt(d, a.0, a.1), pt(d, b.0, b.1));
                    line(d, a, b);
                }
            }
        });
        assert_eq!(p.regions.len(), 4);
        assert_eq!(p.click(5.0, 5.0), 100.0);
        assert!(p.doc.entities().iter().count() > 0);
    }

    /// How long finding shapes takes on big drawings: once per change.
    #[test]
    #[ignore = "a timing"]
    fn big_drawings() {
        type Draw = fn(&mut Document);
        // A trace's size (#512): 12 500 entities, closed chains of curves.
        let trace: Draw = |d| {
            for i in 0..60 {
                let (cx, cy) = (f64::from(i % 10) * 60.0, f64::from(i / 10) * 60.0);
                let p: Vec<_> = (0..52)
                    .map(|k| {
                        let a = f64::from(k) * core::f64::consts::TAU / 52.0;
                        let r = 22.0 + 4.0 * (a * 7.0).sin();
                        pt(d, cx + r * a.cos(), cy + r * a.sin())
                    })
                    .collect();
                for k in 0..52 {
                    let (start, end) = (p[k], p[(k + 1) % 52]);
                    let (a, b) = (d.point_pos(start).unwrap(), d.point_pos(end).unwrap());
                    let start_ctrl = pt(d, a.x + (b.x - a.x) * 0.3, a.y + (b.y - a.y) * 0.4);
                    let end_ctrl = pt(d, a.x + (b.x - a.x) * 0.7, a.y + (b.y - a.y) * 0.6);
                    add(
                        d,
                        Geom::Bezier {
                            start,
                            start_ctrl,
                            end_ctrl,
                            end,
                        },
                    );
                }
            }
        };
        let overlapping: Draw = |d| {
            for i in 0..500 {
                let (x, y) = (f64::from(i % 25) * 15.0, f64::from(i / 25) * 15.0);
                rect(d, x, y, 20.0, 20.0);
            }
        };
        let loose: Draw = |d| {
            for i in 0..3000 {
                let y = f64::from(i) * 0.1;
                let (a, b) = (pt(d, 0.0, y), pt(d, 300.0, y));
                line(d, a, b);
            }
        };
        let rings: Draw = |d| {
            for i in 0..200 {
                circle(d, 0.0, 0.0, f64::from(i + 1));
            }
        };
        for (name, draw) in [
            ("trace", trace),
            ("500 overlapping rectangles", overlapping),
            ("3000 loose lines", loose),
            ("200 rings", rings),
        ] {
            let mut doc = Document::new();
            draw(&mut doc);
            let t = std::time::Instant::now();
            let regions = regions(&doc);
            let detect = t.elapsed();
            // Béziers' arcs are kept from building the regions.
            let curves = region_curves(&doc);
            let t = std::time::Instant::now();
            let shapes = Shapes::find(&doc, &regions, curves);
            let find = t.elapsed();
            let t = std::time::Instant::now();
            for r in &regions {
                std::hint::black_box(shapes.pick(&r.key, &BTreeSet::new()));
            }
            println!(
                "{name}: {} entities, {} regions in {detect:.1?}; {} shapes in {find:.1?}; all picks {:.1?}",
                doc.entities().iter().count(),
                regions.len(),
                shapes.shapes.len(),
                t.elapsed()
            );
        }
    }
}

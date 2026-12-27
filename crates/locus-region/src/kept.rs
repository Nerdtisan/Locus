// SPDX-License-Identifier: AGPL-3.0-or-later

//! Areas kept between edits and searched again only around one
//! ([ADR 0025](../../docs/adr/0025-incremental-region-search.md), §6.3,
//! #811).
//!
//! The curves fall into groups that cannot affect each other
//! ([`REACH`]). An edit searches the groups it reaches with the same
//! arrangement, pruning and face tracing as [`detect`](crate::detect), and
//! keeps the areas of the rest. The result must equal `detect`'s: the same
//! areas, holes, keys and order. Both ways rest on the curves of one source
//! being together and the sources in ascending order.

use crate::arrange::{Groups, REACH, SNAP, arrange_prepared, arrangeable, merge_carriers, near};
use crate::region::{
    Curve, MIN_AREA, Region, RegionKey, Shape, assign_indices, components, faces, half_edge, prune,
};
use crate::seg::{Edge, Loop, Seg};
use locus_geom::{Aabb, Vec2};
use std::collections::{HashMap, HashSet};

/// What is kept of a kept area besides the area itself.
#[derive(Debug, Clone)]
struct Face {
    group: u32,
    /// Its connected component: a component's own outline is not its hole.
    comp: u64,
    area: f64,
    bbox: Option<Aabb>,
    /// The outline as traced, where joining its arcs changed it: `detect`
    /// hosts holes by the traced one, and a joined circle's ends need not
    /// meet to the last bit, which a ray level with them can tell.
    traced: Option<Box<Loop>>,
    /// The [`Outline`]s that are its holes, in the order of its holes.
    holes: Vec<u32>,
}

/// The outside of a connected component: a hole of the smallest area of
/// another component around it, if any.
#[derive(Debug, Clone)]
struct Outline {
    group: u32,
    comp: u64,
    /// Where `detect` would trace it: its first source, then the order of
    /// tracing.
    order: (u64, u32),
    probe: Vec2,
    /// The outline while no area hosts it; a hosted one is in its host.
    unhosted: Option<Loop>,
}

/// The groups of one search and what is needed to search again around an
/// edit. It goes with the areas it was returned with.
#[derive(Debug, Clone, Default)]
pub struct Kept {
    /// The group of every source that has a piece, ascending by source.
    sources: Vec<(u64, u32)>,
    boxes: HashMap<u32, Aabb>,
    /// In the order of the areas.
    faces: Vec<Face>,
    outlines: Vec<Option<Outline>>,
    free: Vec<u32>,
    /// Some curve has a piece up to [`SNAP`] long, which `arrangeable` joins
    /// by input order: the pass then runs on every curve.
    short: bool,
    next_group: u32,
    next_comp: u64,
    next_rank: u32,
}

/// What a search of some of the curves found.
struct Found {
    areas: Vec<(Region, Face)>,
    outlines: Vec<u32>,
}

fn short(c: &Curve) -> bool {
    // Its ends first: nearly every curve is settled by that alone, without
    // an arc's angles.
    let apart = match c.shape {
        Shape::Line(l) => l.a.distance(l.b) > SNAP,
        Shape::Arc(a) => a.start.distance(a.end) > SNAP,
        Shape::Circle(_) => false,
    };
    !apart && c.to_edge().is_some_and(|e| e.seg.length() <= SNAP)
}

/// A box that holds `c`, without working out an arc's angles.
fn rough_box(c: &Curve) -> Aabb {
    let (lo, hi) = match c.shape {
        Shape::Line(l) => (l.a, l.b),
        Shape::Arc(a) => {
            let r = Vec2::new(a.radius(), a.radius());
            (a.center - r, a.center + r)
        }
        Shape::Circle(q) => {
            let r = Vec2::new(q.radius, q.radius);
            (q.center - r, q.center + r)
        }
    };
    Aabb {
        min: Vec2::new(lo.x.min(hi.x), lo.y.min(hi.y)),
        max: Vec2::new(lo.x.max(hi.x), lo.y.max(hi.y)),
    }
}

fn grow(a: Aabb, b: Aabb) -> Aabb {
    Aabb {
        min: Vec2::new(a.min.x.min(b.min.x), a.min.y.min(b.min.y)),
        max: Vec2::new(a.max.x.max(b.max.x), a.max.y.max(b.max.y)),
    }
}

fn apart(a: &Aabb, b: &Aabb) -> bool {
    a.min.x > b.max.x + REACH
        || b.min.x > a.max.x + REACH
        || a.min.y > b.max.y + REACH
        || b.min.y > a.max.y + REACH
}

/// A quick no for [`near`]: does `s` come anywhere near the box `b`? A long
/// line's own box covers much that the line is far from.
fn passes(s: &Seg, b: &Aabb) -> bool {
    let centre = (b.min + b.max) * 0.5;
    s.distance(centre) <= centre.distance(b.max) + REACH
}

fn holds(b: &Aabb, q: Vec2) -> bool {
    b.min.x <= q.x && q.x <= b.max.x && b.min.y <= q.y && q.y <= b.max.y
}

/// New pieces by the left of their boxes, to find those near a box without
/// trying them all.
struct Newcomers {
    pieces: Vec<(Aabb, Edge)>,
    widest: f64,
}

impl Newcomers {
    fn new(edges: &[Edge]) -> Self {
        let mut pieces: Vec<(Aabb, Edge)> = edges.iter().map(|e| (e.seg.bbox(), *e)).collect();
        pieces.sort_by(|a, b| a.0.min.x.total_cmp(&b.0.min.x));
        let widest = pieces
            .iter()
            .map(|(b, _)| b.max.x - b.min.x)
            .fold(0.0, f64::max);
        Self { pieces, widest }
    }

    /// Does `test` hold of any piece whose box is within reach of `b`?
    fn any_near(&self, b: &Aabb, mut test: impl FnMut(&Edge) -> bool) -> bool {
        let from = b.min.x - REACH - self.widest;
        let start = self.pieces.partition_point(|(p, _)| p.min.x < from);
        self.pieces[start..]
            .iter()
            .take_while(|(p, _)| p.min.x <= b.max.x + REACH)
            .any(|(p, e)| !apart(p, b) && test(e))
    }
}

impl Kept {
    /// Every area of `curves`, as [`detect`](crate::detect) finds them, and
    /// what is needed to search again around an edit.
    #[must_use]
    pub fn search(curves: &[Curve]) -> (Vec<Region>, Self) {
        let mut kept = Self {
            short: curves.iter().any(short),
            ..Self::default()
        };
        let edges: Vec<Edge> = curves.iter().filter_map(|c| c.to_edge()).collect();
        let (edges, dropped) = arrangeable(&edges);
        let found = kept.find(&edges, &dropped);
        let regions = kept.settle(Vec::new(), Vec::new(), found, &HashMap::new());
        (regions, kept)
    }

    /// The areas of `now`, given `regions` of `was` from the search that
    /// made this: the groups that lost or changed a curve, and those new
    /// curves come within reach of, are searched again. `None` when the edit
    /// has to be searched in full ([`Self::search`]): more than half the
    /// curves would be searched, or short pieces are at the edit.
    #[must_use]
    pub fn update(
        mut self,
        was: &[Curve],
        regions: Vec<Region>,
        now: &[Curve],
    ) -> Option<(Vec<Region>, Self)> {
        let Changed { old, new: added } = changed(was, now);
        if added.is_empty() && old.is_empty() {
            return Some((regions, self));
        }
        if added.len() * 2 > now.len() {
            return None;
        }
        // A short piece at or beside the edit joins its neighbours
        // differently than before, or did.
        let beside_short = |all: &[Curve], at: &[usize]| {
            at.iter().any(|&i| {
                all[i.saturating_sub(1)..(i + 2).min(all.len())]
                    .iter()
                    .any(short)
            })
        };
        if beside_short(now, &added) || beside_short(was, &old) {
            return None;
        }
        let new: Vec<Edge> = added.iter().filter_map(|&i| now[i].to_edge()).collect();
        let mut touched = self.touched(was, &Newcomers::new(&new));
        touched.extend(old.iter().filter_map(|&i| self.group_of(was[i].key)));

        let mut wanted: HashSet<u64> = added.iter().map(|&i| now[i].key).collect();
        wanted.extend(
            self.sources
                .iter()
                .filter(|(_, g)| touched.contains(g))
                .map(|(s, _)| *s),
        );
        let work: Vec<&Curve> = now.iter().filter(|c| wanted.contains(&c.key)).collect();
        if work.len() * 2 > now.len() {
            return None;
        }
        let (edges, dropped) = if self.short {
            // As `detect` does it: a run of short pieces is joined the same
            // when every short curve comes with the ones beside it.
            let beside: Vec<Edge> = (0..now.len())
                .filter(|&i| {
                    wanted.contains(&now[i].key)
                        || now[i.saturating_sub(1)..(i + 2).min(now.len())]
                            .iter()
                            .any(short)
                })
                .filter_map(|i| now[i].to_edge())
                .collect();
            let (mut edges, dropped) = arrangeable(&beside);
            edges.retain(|e| wanted.contains(&e.source));
            (edges, dropped)
        } else {
            let some: Vec<Edge> = work.iter().filter_map(|c| c.to_edge()).collect();
            arrangeable(&some)
        };

        // The touched groups' areas and outlines go. An untouched outline
        // that was a hole of one is looking for a host again.
        let mut homeless = HashMap::new();
        let mut kept_regions = Vec::with_capacity(regions.len());
        let mut kept_faces = Vec::with_capacity(regions.len());
        for (mut region, mut face) in regions.into_iter().zip(std::mem::take(&mut self.faces)) {
            let holes = std::mem::take(&mut region.holes);
            if touched.contains(&face.group) {
                for (id, hole) in face.holes.iter().zip(holes) {
                    if let Some(o) = self.outlines[*id as usize].as_mut()
                        && !touched.contains(&o.group)
                    {
                        o.unhosted = Some(hole);
                        homeless.insert(*id, face.area);
                    }
                }
                continue;
            }
            let outlines = &self.outlines;
            let (ids, holes): (Vec<u32>, Vec<Loop>) = std::mem::take(&mut face.holes)
                .into_iter()
                .zip(holes)
                .filter(|(id, _)| {
                    outlines[*id as usize]
                        .as_ref()
                        .is_some_and(|o| !touched.contains(&o.group))
                })
                .unzip();
            face.holes = ids;
            region.holes = holes;
            kept_regions.push(region);
            kept_faces.push(face);
        }
        for (i, slot) in self.outlines.iter_mut().enumerate() {
            if slot.as_ref().is_some_and(|o| touched.contains(&o.group)) {
                *slot = None;
                self.free.push(u32::try_from(i).ok()?);
            }
        }
        self.sources.retain(|(_, g)| !touched.contains(g));
        self.boxes.retain(|g, _| !touched.contains(g));

        let found = self.find(&edges, &dropped);
        let regions = self.settle(kept_regions, kept_faces, found, &homeless);
        Some((regions, self))
    }

    /// The groups any of `new` comes within reach of.
    fn touched(&self, was: &[Curve], new: &Newcomers) -> HashSet<u32> {
        let close: HashSet<u32> = self
            .boxes
            .iter()
            .filter(|(_, b)| new.any_near(b, |_| true))
            .map(|(g, _)| *g)
            .collect();
        let mut touched = HashSet::new();
        if close.is_empty() {
            return touched;
        }
        for c in was {
            let Some(group) = self.group_of(c.key) else {
                continue;
            };
            if !close.contains(&group) || touched.contains(&group) {
                continue;
            }
            let b = rough_box(c);
            if new.any_near(&b, |e| passes(&e.seg, &b))
                && let Some(old) = c.to_edge()
                && new.any_near(&old.seg.bbox(), |e| near(&e.seg, &old.seg))
            {
                touched.insert(group);
            }
        }
        touched
    }

    fn group_of(&self, source: u64) -> Option<u32> {
        let i = self
            .sources
            .binary_search_by_key(&source, |(s, _)| *s)
            .ok()?;
        Some(self.sources[i].1)
    }

    /// Searches `edges` alone: their groups, areas and outlines, each
    /// outline still without a host.
    fn find(&mut self, edges: &[Edge], dropped: &[(Vec2, Vec2)]) -> Found {
        let mut groups = Groups::new(edges);
        let mut arr = arrange_prepared(edges, dropped, true, Some(&mut groups));
        prune(&mut arr);
        let comp = components(&arr);
        let cycles = faces(&arr);

        let mut ids: HashMap<usize, u32> = HashMap::new();
        let mut of_source = Vec::with_capacity(groups.sources.len());
        for i in 0..groups.sources.len() {
            let root = groups.root(i);
            let next = &mut self.next_group;
            let id = *ids.entry(root).or_insert_with(|| {
                *next += 1;
                *next
            });
            of_source.push((groups.sources[i], id));
        }
        for e in edges {
            if let Ok(i) = groups.sources.binary_search(&e.source) {
                let b = e.seg.bbox();
                self.boxes
                    .entry(of_source[i].1)
                    .and_modify(|a| *a = grow(*a, b))
                    .or_insert(b);
            }
        }
        let group_of = |source: u64| {
            groups
                .sources
                .binary_search(&source)
                .map_or(0, |i| of_source[i].1)
        };

        let base = self.next_comp;
        self.next_comp += arr.verts.len() as u64;
        let mut areas = Vec::new();
        let mut outlines = Vec::new();
        for c in cycles {
            let lp = Loop {
                edges: c.iter().map(|&h| half_edge(&arr, h)).collect(),
            };
            let area = lp.area();
            let cid = base + comp[arr.edges[c[0] / 2].v0] as u64;
            let source = lp.edges[0].source;
            if area > MIN_AREA {
                let bbox = lp.bbox();
                let outer = Loop {
                    edges: merge_carriers(lp.edges.clone(), true),
                };
                let arcs = lp.edges.iter().any(|e| e.seg.is_arc());
                let traced = (arcs && outer != lp).then(|| Box::new(lp));
                let mut bounds: Vec<u64> = outer.edges.iter().map(|e| e.source).collect();
                bounds.sort_unstable();
                bounds.dedup();
                areas.push((
                    Region {
                        key: RegionKey { bounds, index: 0 },
                        outer,
                        holes: Vec::new(),
                    },
                    Face {
                        group: group_of(source),
                        comp: cid,
                        area,
                        bbox,
                        traced,
                        holes: Vec::new(),
                    },
                ));
            } else if area < -MIN_AREA {
                self.next_rank += 1;
                let outline = Outline {
                    group: group_of(source),
                    comp: cid,
                    order: (source, self.next_rank),
                    probe: lp.edges[0].seg.start(),
                    unhosted: Some(Loop {
                        edges: merge_carriers(lp.edges, true),
                    }),
                };
                let id = if let Some(id) = self.free.pop() {
                    self.outlines[id as usize] = Some(outline);
                    id
                } else {
                    self.outlines.push(Some(outline));
                    u32::try_from(self.outlines.len() - 1).unwrap_or(u32::MAX)
                };
                outlines.push(id);
            }
        }
        self.sources.extend(of_source);
        self.sources.sort_unstable();
        Found { areas, outlines }
    }

    /// Puts the kept areas (sorted by key) and what was found together:
    /// hosts for the outlines that need one, indices and order.
    fn settle(
        &mut self,
        mut regions: Vec<Region>,
        mut faces: Vec<Face>,
        found: Found,
        homeless: &HashMap<u32, f64>,
    ) -> Vec<Region> {
        let kept = regions.len();
        let (mut new, mut new_faces): (Vec<Region>, Vec<Face>) = found.areas.into_iter().unzip();
        // Every area with the same outline sources is in one group, so the
        // kept ones keep their indices.
        assign_indices(&mut new);

        // What was just found, or lost its host, looks among all areas. A
        // kept outline that has one, or has none, can only move to a new
        // area: the kept areas are as they were.
        let seeking: HashSet<u32> = found
            .outlines
            .into_iter()
            .chain(homeless.keys().copied())
            .collect();
        let taken: Vec<(Aabb, usize)> = new_faces
            .iter()
            .enumerate()
            .filter_map(|(i, f)| Some((f.bbox?, kept + i)))
            .collect();
        regions.append(&mut new);
        faces.append(&mut new_faces);

        // The smallest of `among` around the outline, if smaller than `than`.
        let host = |regions: &[Region],
                    faces: &[Face],
                    o: &Outline,
                    among: &mut dyn Iterator<Item = usize>,
                    than: f64| {
            among
                .filter(|&i| {
                    let f = &faces[i];
                    f.comp != o.comp
                        && f.area < than
                        && f.bbox.is_some_and(|b| holds(&b, o.probe))
                        && f.traced
                            .as_deref()
                            .unwrap_or(&regions[i].outer)
                            .winding(o.probe)
                            != 0
                })
                .min_by(|&i, &j| faces[i].area.total_cmp(&faces[j].area))
        };

        let mut gained: HashMap<usize, Vec<u32>> = HashMap::new();
        for &id in &seeking {
            let Some(o) = self.outlines[id as usize].as_ref() else {
                continue;
            };
            // One that lost its host is inside no kept area smaller than
            // it was, so a new area no larger than it settles it.
            let near = homeless.get(&id).and_then(|&had| {
                let among = &mut taken.iter().filter(|(b, _)| holds(b, o.probe)).map(|t| t.1);
                host(&regions, &faces, o, among, f64::INFINITY).filter(|&i| faces[i].area <= had)
            });
            let found =
                near.or_else(|| host(&regions, &faces, o, &mut (0..regions.len()), f64::INFINITY));
            if let Some(i) = found {
                gained.entry(i).or_default().push(id);
            }
        }

        if kept > 0 && !taken.is_empty() {
            let mut hosted: HashMap<u32, usize> = HashMap::new();
            for (i, face) in faces[..kept].iter().enumerate() {
                hosted.extend(face.holes.iter().map(|&id| (id, i)));
            }
            let mut moving: HashMap<usize, Vec<u32>> = HashMap::new();
            for (i, slot) in self.outlines.iter().enumerate() {
                let (Some(o), Ok(id)) = (slot, u32::try_from(i)) else {
                    continue;
                };
                if seeking.contains(&id) {
                    continue;
                }
                let than = hosted.get(&id).map_or(f64::INFINITY, |&i| faces[i].area);
                let among = &mut taken.iter().filter(|(b, _)| holds(b, o.probe)).map(|t| t.1);
                if let Some(to) = host(&regions, &faces, o, among, than) {
                    if let Some(&from) = hosted.get(&id) {
                        moving.entry(from).or_default().push(id);
                    }
                    gained.entry(to).or_default().push(id);
                }
            }
            // Those that had a host leave it.
            for (from, ids) in moving {
                let had = std::mem::take(&mut faces[from].holes);
                for (id, hole) in had
                    .into_iter()
                    .zip(std::mem::take(&mut regions[from].holes))
                {
                    if ids.contains(&id) {
                        if let Some(o) = self.outlines[id as usize].as_mut() {
                            o.unhosted = Some(hole);
                        }
                    } else {
                        faces[from].holes.push(id);
                        regions[from].holes.push(hole);
                    }
                }
            }
        }
        for (i, ids) in gained {
            let had = std::mem::take(&mut faces[i].holes);
            let mut holes: Vec<(u32, Loop)> = had
                .into_iter()
                .zip(std::mem::take(&mut regions[i].holes))
                .collect();
            for id in ids {
                if let Some(o) = self.outlines[id as usize].as_mut()
                    && let Some(l) = o.unhosted.take()
                {
                    holes.push((id, l));
                }
            }
            let outlines = &self.outlines;
            holes.sort_by_key(|(id, _)| outlines[*id as usize].as_ref().map(|o| o.order));
            (faces[i].holes, regions[i].holes) = holes.into_iter().unzip();
        }

        // Kept areas are in key order already; only the new ones are sorted.
        let mut order: Vec<usize> = (0..regions.len()).collect();
        order[kept..].sort_by(|&a, &b| regions[a].key.cmp(&regions[b].key));
        order.sort_by(|&a, &b| regions[a].key.cmp(&regions[b].key));
        let mut taken: Vec<Option<(Region, Face)>> =
            regions.into_iter().zip(faces).map(Some).collect();
        let (regions, faces) = order.into_iter().filter_map(|i| taken[i].take()).unzip();
        self.faces = faces;
        regions
    }
}

/// The curves of the sources whose curves differ: where they are in the old
/// list and in the new one.
struct Changed {
    old: Vec<usize>,
    new: Vec<usize>,
}

/// Both lists have the curves of one source together, sources ascending.
fn changed(was: &[Curve], now: &[Curve]) -> Changed {
    let mut out = Changed {
        old: Vec::new(),
        new: Vec::new(),
    };
    let (mut a, mut b) = (0, 0);
    while a < was.len() || b < now.len() {
        let next = [was.get(a), now.get(b)];
        let Some(key) = next.into_iter().flatten().map(|c| c.key).min() else {
            break;
        };
        let of_key = |all: &[Curve]| all.iter().take_while(|c| c.key == key).count();
        let (a_end, b_end) = (a + of_key(&was[a..]), b + of_key(&now[b..]));
        if was[a..a_end] != now[b..b_end] {
            out.old.extend(a..a_end);
            out.new.extend(b..b_end);
        }
        (a, b) = (a_end, b_end);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect;
    use locus_geom::{Arc, Circle, Line};
    use proptest::prelude::*;

    fn line(key: u64, a: (f64, f64), b: (f64, f64)) -> Curve {
        Curve {
            key,
            shape: Shape::Line(Line::new(Vec2::new(a.0, a.1), Vec2::new(b.0, b.1))),
        }
    }

    fn circle(key: u64, x: f64, y: f64, r: f64) -> Curve {
        Curve {
            key,
            shape: Shape::Circle(Circle::new(Vec2::new(x, y), r)),
        }
    }

    fn rect(key: u64, x: f64, y: f64, w: f64, h: f64) -> Vec<Curve> {
        let p = [(x, y), (x + w, y), (x + w, y + h), (x, y + h)];
        (0..4)
            .map(|i| line(key + i as u64, p[i], p[(i + 1) % 4]))
            .collect()
    }

    type State = (Vec<Curve>, Vec<Region>, Kept);

    /// Makes the curves `now`, searching around the difference, and holds the
    /// result to a full search. Returns whether it did search only around.
    fn to(state: &mut State, mut now: Vec<Curve>) -> bool {
        let (was, regions, kept) = std::mem::take(state);
        now.sort_by_key(|c| c.key);
        let around = kept.update(&was, regions, &now);
        let did = around.is_some();
        let (regions, kept) = around.unwrap_or_else(|| Kept::search(&now));
        assert_eq!(regions, detect(&now), "{was:?} -> {now:?}");
        *state = (now, regions, kept);
        did
    }

    fn add(state: &mut State, more: &[Curve]) -> bool {
        let mut now = state.0.clone();
        now.extend_from_slice(more);
        to(state, now)
    }

    fn remove(state: &mut State, keys: &[u64]) -> bool {
        let mut now = state.0.clone();
        now.retain(|c| !keys.contains(&c.key));
        to(state, now)
    }

    /// Puts `with` in place of the curves of their sources.
    fn change(state: &mut State, with: &[Curve]) -> bool {
        let mut now = state.0.clone();
        now.retain(|c| with.iter().all(|w| w.key != c.key));
        now.extend_from_slice(with);
        to(state, now)
    }

    fn start(curves: Vec<Curve>) -> (Vec<Curve>, Vec<Region>, Kept) {
        let (regions, kept) = Kept::search(&curves);
        assert_eq!(regions, detect(&curves));
        (curves, regions, kept)
    }

    /// A row of squares, far enough apart to be groups of their own.
    fn squares() -> Vec<Curve> {
        (0..12u32)
            .flat_map(|i| rect(u64::from(i) * 10, f64::from(i) * 20.0, 0.0, 10.0, 10.0))
            .collect()
    }

    #[test]
    fn holes_are_gained_and_areas_joined_and_split() {
        let mut s = start(squares());
        // A square inside one: a hole.
        assert!(add(&mut s, &rect(500, 2.0, 2.0, 4.0, 4.0)));
        // A line across two groups joins them.
        assert!(add(&mut s, &[line(600, (5.0, -5.0), (45.0, 15.0))]));
        // A circle across a side and the hole.
        assert!(add(&mut s, &[circle(700, 2.0, 5.0, 3.0)]));
        // And again on what was joined.
        assert!(add(&mut s, &[line(800, (-5.0, 5.0), (55.0, 5.0))]));
    }

    #[test]
    fn shapes_around_and_across_everything() {
        let mut s = start(squares());
        // Around: every top-level outline becomes a hole of it.
        assert!(add(&mut s, &rect(500, -20.0, -20.0, 300.0, 60.0)));
        // A smaller one between it and two squares takes those from it.
        assert!(add(&mut s, &rect(600, -5.0, -5.0, 40.0, 20.0)));
        // Across all of it.
        add(&mut s, &[line(700, (-30.0, 5.0), (300.0, 5.0))]);
    }

    #[test]
    fn equal_bounds_keep_their_order_and_coincident_edges_their_source() {
        let mut s = start(squares());
        // A circle cut in two by a line: two areas with the same bounds.
        let cut = [
            circle(500, 300.0, 0.0, 5.0),
            line(501, (290.0, 0.0), (310.0, 0.0)),
        ];
        assert!(add(&mut s, &cut));
        // Concentric halves and rings share a centroid.
        assert!(add(
            &mut s,
            &[circle(600, 300.0, 40.0, 5.0), circle(601, 300.0, 40.0, 2.0)]
        ));
        // A side drawn again, by an entity before and one after it.
        assert!(add(&mut s, &[line(15, (20.0, 0.0), (30.0, 0.0))]));
        assert!(add(&mut s, &[line(600_000, (40.0, 0.0), (50.0, 0.0))]));
    }

    #[test]
    fn a_hole_level_with_where_a_joined_circle_closes() {
        // The square's top is level with the ends of the small circle's
        // joined outline, on one edit and on the next.
        let mut s = start(squares());
        let circles = [
            circle(500, 2.000_002, 111.0, 4.0),
            circle(501, 2.0, 109.0, 2.0),
        ];
        assert!(add(&mut s, &rect(400, 1.0, 108.0, 1.0, 1.0)));
        assert!(add(&mut s, &circles));
        assert!(add(&mut s, &rect(600, 2.5, 109.0, 0.5, 0.5)));
    }

    #[test]
    fn an_entity_between_the_others_takes_its_place_in_the_order() {
        let mut s = start(squares());
        assert!(add(&mut s, &rect(55, 102.0, 2.0, 3.0, 3.0)));
        assert!(add(&mut s, &rect(15, 22.0, 2.0, 3.0, 3.0)));
        assert!(add(&mut s, &[line(5, (25.0, -5.0), (105.0, 15.0))]));
    }

    #[test]
    fn short_pieces_far_from_the_edit_do_not_stop_it_and_near_it_do() {
        let mut curves = squares();
        // Two pieces too short to arrange, in a gap of the first square.
        curves.push(line(2000, (400.0, 0.0), (400.000_000_6, 0.0)));
        curves.push(line(2001, (400.000_000_6, 0.0), (400.000_001_4, 0.0)));
        curves.extend(rect(2010, 410.0, 0.0, 5.0, 5.0));
        let mut s = start(curves);
        assert!(add(&mut s, &rect(3000, 2.0, 2.0, 4.0, 4.0)));
        // Beside them in source order: searched in full, and still right.
        assert!(!add(
            &mut s,
            &[line(2002, (400.000_001_4, 0.0), (405.0, 0.0))]
        ));
    }

    #[test]
    fn removals_lose_holes_and_split_areas() {
        let mut s = start(squares());
        assert!(add(&mut s, &rect(500, 2.0, 2.0, 4.0, 4.0)));
        assert!(add(&mut s, &[line(600, (5.0, -5.0), (45.0, 15.0))]));
        // The joining line goes: two groups again.
        assert!(remove(&mut s, &[600]));
        // The hole goes, then a side of the square around where it was.
        assert!(remove(&mut s, &[500, 501, 502, 503]));
        assert!(remove(&mut s, &[1]));
    }

    #[test]
    fn a_shape_around_others_moves_and_goes() {
        let mut s = start(squares());
        assert!(add(&mut s, &rect(500, -5.0, -5.0, 40.0, 20.0)));
        // Moved onto two other squares: the first two lose their host.
        assert!(change(&mut s, &rect(500, 95.0, -5.0, 40.0, 20.0)));
        // Reshaped to cross a square.
        assert!(change(&mut s, &rect(500, 95.0, -5.0, 30.0, 20.0)));
        assert!(remove(&mut s, &[500, 501, 502, 503]));
    }

    #[test]
    fn a_curve_of_several_changes_or_loses_one() {
        let mut s = start(squares());
        let mut fewer = s.0.clone();
        // Two curves of one source, as a Bezier's arcs are.
        assert!(add(
            &mut s,
            &[
                line(500, (300.0, 0.0), (310.0, 0.0)),
                line(500, (310.0, 0.0), (300.0, 9.0)),
                line(501, (300.0, 9.0), (300.0, 0.0)),
            ]
        ));
        fewer.clone_from(&s.0);
        fewer.remove(fewer.len() - 2);
        assert!(to(&mut s, fewer));
    }

    #[test]
    fn short_pieces_removed_near_an_edit_are_searched_in_full() {
        let mut curves = squares();
        curves.push(line(2000, (400.0, 0.0), (400.000_000_6, 0.0)));
        curves.push(line(2001, (400.000_000_6, 0.0), (400.000_001_4, 0.0)));
        curves.extend(rect(2010, 410.0, 0.0, 5.0, 5.0));
        let mut s = start(curves);
        assert!(!remove(&mut s, &[2001]));
    }

    /// Curves on a small grid, so that they cross, touch, lie on each other
    /// and nest, some nudged by about the snapping distance.
    fn shape() -> impl Strategy<Value = Vec<Shape>> {
        let at = || {
            (0..16i32, 0..16i32, 0..6u8).prop_map(|(x, y, n)| {
                let nudge = [0.0, 0.0, 0.0, 4e-7, 2e-6, 4e-5][usize::from(n)];
                Vec2::new(f64::from(x) + nudge, f64::from(y))
            })
        };
        prop_oneof![
            (at(), at()).prop_map(|(a, b)| vec![Shape::Line(Line::new(a, b))]),
            (at(), 1..5u8).prop_map(|(c, r)| vec![Shape::Circle(Circle::new(c, f64::from(r)))]),
            (at(), 1..5u8, 0..8u8, 1..8u8).prop_map(|(c, r, from, turn)| {
                let at = |k: u8| {
                    let a = f64::from(k) * core::f64::consts::FRAC_PI_4;
                    c + Vec2::new(a.cos(), a.sin()) * f64::from(r)
                };
                vec![Shape::Arc(Arc {
                    center: c,
                    start: at(from),
                    end: at((from + turn) % 8),
                })]
            }),
            (at(), 1..6u8, 1..6u8).prop_map(|(p, w, h)| {
                let (w, h) = (Vec2::new(f64::from(w), 0.0), Vec2::new(0.0, f64::from(h)));
                let q = [p, p + w, p + w + h, p + h];
                (0..4)
                    .map(|i| Shape::Line(Line::new(q[i], q[(i + 1) % 4])))
                    .collect()
            }),
            // Pieces around the length that is too short to arrange.
            (at(), 0..3u8).prop_map(|(a, n)| {
                let len = [6e-7, 1.2e-6, 3e-6][usize::from(n)];
                vec![Shape::Line(Line::new(a, a + Vec2::new(len, 0.0)))]
            }),
        ]
    }

    /// Where on the sheet a shape goes: far apart, so that there are many
    /// groups, or a few of them in the same place.
    fn placed() -> impl Strategy<Value = (Vec<Shape>, u8, u32)> {
        (shape(), 0..9u8, any::<u32>())
    }

    fn curves(shapes: Vec<(Vec<Shape>, u8, u32)>, first: &mut u64) -> Vec<Curve> {
        let mut out = Vec::new();
        for (shape, cell, order) in shapes {
            let off = Vec2::new(f64::from(cell % 3), f64::from(cell / 3)) * 40.0;
            for s in shape {
                *first += 1;
                // Keys land anywhere among the earlier ones, and stay unique.
                let key = (u64::from(order) << 20) | *first;
                let shape = match s {
                    Shape::Line(l) => Shape::Line(Line::new(l.a + off, l.b + off)),
                    Shape::Circle(c) => Shape::Circle(Circle::new(c.center + off, c.radius)),
                    Shape::Arc(a) => Shape::Arc(Arc {
                        center: a.center + off,
                        start: a.start + off,
                        end: a.end + off,
                    }),
                };
                out.push(Curve { key, shape });
            }
        }
        out.sort_by_key(|c| c.key);
        out
    }

    #[derive(Debug, Clone)]
    enum Step {
        Add(Vec<(Vec<Shape>, u8, u32)>),
        Remove(u16, u8),
        Move(u16, u8, i8, i8),
        Replace(u16, (Vec<Shape>, u8, u32)),
        Undo(u8),
    }

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            3 => prop::collection::vec(placed(), 1..3).prop_map(Step::Add),
            2 => (any::<u16>(), 1..5u8).prop_map(|(i, n)| Step::Remove(i, n)),
            // By whole squares of the grid, and to other cells of the sheet.
            3 => (any::<u16>(), 1..5u8, -3..4i8, -3..4i8)
                .prop_map(|(i, n, x, y)| Step::Move(i, n, x, y)),
            1 => (any::<u16>(), 1..3u8, -40..41i8)
                .prop_map(|(i, n, x)| Step::Move(i, n, x, 0)),
            2 => (any::<u16>(), placed()).prop_map(|(i, p)| Step::Replace(i, p)),
            2 => (1..4u8).prop_map(Step::Undo),
        ]
    }

    fn moved(shape: Shape, by: Vec2) -> Shape {
        match shape {
            Shape::Line(l) => Shape::Line(Line::new(l.a + by, l.b + by)),
            Shape::Circle(c) => Shape::Circle(Circle::new(c.center + by, c.radius)),
            Shape::Arc(a) => Shape::Arc(Arc {
                center: a.center + by,
                start: a.start + by,
                end: a.end + by,
            }),
        }
    }

    proptest! {
        /// Edit after edit (curves added, removed, moved and replaced, and
        /// taken back), the areas are those of a full search.
        #[test]
        fn edits_match_a_full_search(
            first in prop::collection::vec(placed(), 0..30),
            steps in prop::collection::vec(step(), 1..8),
        ) {
            let mut n = 0;
            let mut s = start(curves(first, &mut n));
            let mut undo = vec![s.0.clone()];
            for step in steps {
                let mut now = s.0.clone();
                let pick = |i: u16| usize::from(i) % now.len().max(1);
                match step {
                    Step::Add(more) => now.extend(curves(more, &mut n)),
                    Step::Remove(i, many) => {
                        let from = pick(i).min(now.len());
                        now.drain(from..(from + usize::from(many)).min(now.len()));
                    }
                    Step::Move(i, many, x, y) => {
                        let from = pick(i).min(now.len());
                        let to = (from + usize::from(many)).min(now.len());
                        let by = Vec2::new(f64::from(x), f64::from(y));
                        for c in &mut now[from..to] {
                            c.shape = moved(c.shape, by);
                        }
                    }
                    Step::Replace(i, with) => {
                        if let Some(key) = now.get(pick(i)).map(|c| c.key) {
                            // Its old curves go, the new ones take its key.
                            now.retain(|c| c.key != key);
                            now.extend(
                                curves(vec![with], &mut n)
                                    .into_iter()
                                    .map(|c| Curve { key, ..c }),
                            );
                        }
                    }
                    Step::Undo(back) => {
                        let at = undo.len().saturating_sub(usize::from(back) + 1);
                        now.clone_from(&undo[at]);
                    }
                }
                to(&mut s, now);
                undo.push(s.0.clone());
            }
        }
    }
}

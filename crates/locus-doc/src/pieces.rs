// SPDX-License-Identifier: AGPL-3.0-or-later

//! The **pieces** of a layer where a joined shape hides lines (#870, SPEC
//! §6.3). A piece is what visible lines close off: faces that only hidden
//! lines part are one piece, with one colour.

use crate::boolean::{Replaced, result_of};
use crate::cut_lines::Stretch;
use crate::document::Document;
use crate::entity::Geom;
use crate::ids::{BooleanId, EntityId, LayerId};
use crate::region_fill::interior_point;
use crate::regions::region_curves_of;
use locus_geom::{Aabb, Line, Vec2};
use locus_region::{Area, BoolOp, Loop, Region, RegionKey, Seg, Shape};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// How near a point must be to a line to lie on it. Coarser than [`locus_region::SNAP`]:
/// what is left of a Bézier is cut where its arcs only come close.
const ON: f64 = 1e-4;

/// One piece.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Piece {
    /// Its faces, hidden lines apart.
    pub faces: Vec<RegionKey>,
    /// Those bounded by a line that isn't a source of the joined shape: a
    /// colour chosen for the piece is kept on these, so it is never mixed up
    /// with a fill the join hid.
    pub marked: Vec<RegionKey>,
    /// The joined shape's own body: its colour is the result's, and a click
    /// takes the result.
    pub body: bool,
    /// It lies in a result, or in a hole of one. Elsewhere faces are as they
    /// always are: a source cut away stays hidden.
    pub under: bool,
    /// The result whose body it is, or is a part of where lines split it.
    pub part_of: Option<BooleanId>,
    /// Its faces as one area, where it is coloured as one and has more than
    /// one: it is painted so, and a gradient runs across the whole.
    pub shape: Option<Region>,
}

impl Piece {
    /// Whether it is coloured and clicked as one, apart from the result.
    #[must_use]
    pub fn own(&self) -> bool {
        self.under && !self.body && !self.marked.is_empty()
    }
}

/// The pieces of the layers with a joined shape.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pieces {
    pub list: Vec<Piece>,
    of: BTreeMap<RegionKey, usize>,
}

impl Pieces {
    /// The piece `face` is part of.
    #[must_use]
    pub fn of(&self, face: &RegionKey) -> Option<&Piece> {
        self.of.get(face).map(|&i| &self.list[i])
    }

    /// What is painted for `regions[i]`, and what knockouts leave of it:
    /// itself, or, for the first face of a piece, the whole piece. `None`
    /// for the piece's other faces.
    #[must_use]
    pub fn painted<'a>(
        &'a self,
        regions: &'a [Region],
        i: usize,
        knocked: &[Option<Area>],
    ) -> Option<(&'a Region, Option<Area>)> {
        let r = &regions[i];
        let left = |i: usize| knocked.get(i).and_then(Option::as_ref);
        let whole = self.of(&r.key).and_then(|p| Some((p, p.shape.as_ref()?)));
        let Some((piece, shape)) = whole else {
            return Some((r, left(i).cloned()));
        };
        if piece.faces.first() != Some(&r.key) {
            return None;
        }
        let faces: Vec<usize> = piece
            .faces
            .iter()
            .filter_map(|k| regions.binary_search_by(|o| o.key.cmp(k)).ok())
            .collect();
        let cut = faces.iter().any(|&i| left(i).is_some()).then(|| {
            let loops = faces.iter().flat_map(|&i| match left(i) {
                Some(a) => a.loops.clone(),
                None => loops_of(&regions[i]),
            });
            union(loops.collect())
        });
        Some((shape, cut))
    }
}

fn loops_of(r: &Region) -> Vec<Loop> {
    std::iter::once(&r.outer).chain(&r.holes).cloned().collect()
}

fn union(loops: Vec<Loop>) -> Area {
    locus_region::boolean(&Area { loops }, &Area::default(), BoolOp::Union)
}

/// `faces`, which share their edges, as one region.
fn merged(faces: &[&Region]) -> Option<Region> {
    let mut loops = union(faces.iter().flat_map(|r| loops_of(r)).collect()).loops;
    let size = |l: &Loop| l.area().abs();
    let outer = (0..loops.len()).max_by(|&a, &b| size(&loops[a]).total_cmp(&size(&loops[b])))?;
    Some(Region {
        key: faces.first()?.key.clone(),
        outer: loops.remove(outer),
        holes: loops,
    })
}

/// Boxes in a grid of cells, to find those near a point or another box. A
/// few large ones are kept apart, or they would fill cell after cell.
struct Grid<T> {
    items: Vec<(Aabb, T)>,
    large: Vec<usize>,
    cells: HashMap<(i64, i64), Vec<usize>>,
    cell: f64,
}

impl<T> Grid<T> {
    fn new(items: Vec<(Aabb, T)>) -> Self {
        let size = |x: &Aabb| (x.max.x - x.min.x).max(x.max.y - x.min.y);
        let mut sizes: Vec<f64> = items.iter().map(|(x, _)| size(x)).collect();
        sizes.sort_by(f64::total_cmp);
        let cell = (2.0 * sizes.get(sizes.len() * 9 / 10).copied().unwrap_or(0.0)).max(1.0);
        let mut grid = Self {
            large: Vec::new(),
            cells: HashMap::new(),
            cell,
            items,
        };
        for (i, (x, _)) in grid.items.iter().enumerate() {
            if size(x) > 2.0 * grid.cell {
                grid.large.push(i);
                continue;
            }
            let (from, to) = span(*x, grid.cell);
            for cx in from.0..=to.0 {
                for cy in from.1..=to.1 {
                    grid.cells.entry((cx, cy)).or_default().push(i);
                }
            }
        }
        grid
    }

    fn items(&self) -> impl Iterator<Item = &T> {
        self.items.iter().map(|(_, t)| t)
    }

    /// Those whose boxes reach `x`; one may come up more than once.
    fn near(&self, x: Aabb) -> Box<dyn Iterator<Item = &T> + '_> {
        let (from, to) = span(x, self.cell);
        let many = (to.0 - from.0 + 1).saturating_mul(to.1 - from.1 + 1);
        let found: Box<dyn Iterator<Item = usize> + '_> = if usize::try_from(many)
            .is_ok_and(|n| n <= self.items.len())
        {
            let cells = (from.0..=to.0).flat_map(move |cx| (from.1..=to.1).map(move |cy| (cx, cy)));
            let small = cells.filter_map(|c| self.cells.get(&c)).flatten();
            Box::new(small.chain(&self.large).copied())
        } else {
            Box::new(0..self.items.len())
        };
        Box::new(found.filter_map(move |i| {
            let (y, t) = &self.items[i];
            overlap(*y, x).then_some(t)
        }))
    }
}

/// The first and last cell `x` reaches.
#[allow(clippy::cast_possible_truncation)]
fn span(x: Aabb, cell: f64) -> ((i64, i64), (i64, i64)) {
    let at = |v: f64| (v / cell).floor() as i64;
    (
        (at(x.min.x - ON), at(x.min.y - ON)),
        (at(x.max.x + ON), at(x.max.y + ON)),
    )
}

fn overlap(a: Aabb, b: Aabb) -> bool {
    a.min.x <= b.max.x + ON
        && b.min.x <= a.max.x + ON
        && a.min.y <= b.max.y + ON
        && b.min.y <= a.max.y + ON
}

fn loop_box(l: &Loop) -> Option<Aabb> {
    l.edges.iter().map(|e| e.seg.bbox()).reduce(Aabb::union)
}

fn dot(p: Vec2) -> Aabb {
    Aabb { min: p, max: p }
}

/// A line that is drawn: a curve, or part of a result's outline.
enum Drawn {
    Curve(EntityId, Shape),
    Outline(Seg),
}

impl Drawn {
    fn bbox(&self) -> Aabb {
        match self {
            Drawn::Outline(s) => s.bbox(),
            Drawn::Curve(_, Shape::Line(l)) => dot(l.a).union(dot(l.b)),
            Drawn::Curve(_, Shape::Circle(c)) => {
                let r = Vec2::new(c.radius, c.radius);
                dot(c.center - r).union(dot(c.center + r))
            }
            Drawn::Curve(_, Shape::Arc(a)) => {
                let d = a.center.distance(a.start);
                let r = Vec2::new(d, d);
                dot(a.center - r).union(dot(a.center + r))
            }
        }
    }

    /// Whether it is drawn at `p`.
    fn at(&self, replaced: &Replaced, p: Vec2) -> bool {
        match self {
            Drawn::Outline(s) => s.distance(p) <= ON,
            Drawn::Curve(id, shape) => {
                let d = match shape {
                    Shape::Line(l) => l.closest_point(p).distance(p),
                    Shape::Circle(c) => (c.center.distance(p) - c.radius).abs(),
                    Shape::Arc(a) => a.closest_point(p).distance(p),
                };
                d <= ON
                    && replaced.kept.get(id).is_none_or(|left| {
                        left.iter().any(|s| s.closest_point(p).distance(p) <= ON)
                    })
            }
        }
    }
}

fn edges(r: &Region) -> impl Iterator<Item = &Seg> {
    std::iter::once(&r.outer)
        .chain(&r.holes)
        .flat_map(|l| l.edges.iter().map(|e| &e.seg))
}

fn root(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// The pieces of every layer where `replaced` hides a line.
pub(crate) fn of(doc: &Document, regions: &[Region], replaced: &Replaced) -> Pieces {
    let mut out = Pieces::default();
    let layers: BTreeSet<LayerId> = replaced
        .sources
        .iter()
        .filter_map(|id| doc.entity(*id).map(|e| e.layer))
        .collect();
    for layer in layers {
        on_layer(doc, regions, replaced, layer, &mut out);
    }
    out
}

fn on_layer(
    doc: &Document,
    regions: &[Region],
    replaced: &Replaced,
    layer: LayerId,
    out: &mut Pieces,
) {
    let mine = |r: &&Region| crate::regions::layer_of(doc, r) == Some(layer);
    let results: Vec<(BooleanId, &Region)> = regions
        .iter()
        .filter(mine)
        .filter_map(|r| Some((result_of(doc, &r.key)?, r)))
        .collect();
    let holes = replaced.met.iter().filter(|m| m.drawn);
    let reach: Vec<Aabb> = results
        .iter()
        .filter_map(|(_, r)| loop_box(&r.outer))
        .chain(holes.flat_map(|m| m.area.loops.iter().filter_map(loop_box)))
        .collect();
    let faces: Vec<&Region> = regions
        .iter()
        .filter(|r| loop_box(&r.outer).is_some_and(|x| reach.iter().any(|y| overlap(x, *y))))
        .filter(mine)
        .filter(|r| result_of(doc, &r.key).is_none() && !crate::text_regions::is_text(doc, r))
        .collect();
    // Only an edge of a line the join hides, in all or part, can part two
    // faces without being seen.
    let hidden: Vec<(usize, Seg)> = faces
        .iter()
        .enumerate()
        .flat_map(|(i, r)| {
            let loops = std::iter::once(&r.outer).chain(&r.holes);
            loops
                .flat_map(|l| &l.edges)
                .filter(|e| replaced.curves.contains(&EntityId::new(e.source)))
                .map(move |e| (i, e.seg))
        })
        .collect();
    if hidden.is_empty() {
        return classify(
            doc,
            replaced,
            &faces,
            &results,
            (0..faces.len()).collect(),
            out,
        );
    }
    // Only what reaches a hidden edge can part faces there or draw over it.
    let by_hidden = Grid::new(hidden.iter().map(|(_, s)| (s.bbox(), ())).collect());
    let close = |x: Aabb| by_hidden.near(x).next().is_some();
    let ids: BTreeSet<u64> = doc
        .entities()
        .iter()
        .filter(|(id, e)| {
            e.layer == layer
                && !e.construction
                && !matches!(e.geom, Geom::Point { .. } | Geom::Text { .. })
                && !replaced.curves.contains(id)
                && match e.geom {
                    // Read off its ends: there may be a great many lines.
                    Geom::Line { start, end } => doc
                        .point_pos(start)
                        .zip(doc.point_pos(end))
                        .map(|(a, b)| Shape::Line(Line { a, b })),
                    Geom::Circle { .. } => doc.circle(*id).map(Shape::Circle),
                    Geom::Arc { .. } => doc.arc(*id).map(Shape::Arc),
                    _ => None,
                }
                .is_none_or(|s| close(Drawn::Curve(*id, s).bbox()))
        })
        .map(|(id, _)| id.get())
        .collect();
    let drawn: Vec<Drawn> = region_curves_of(doc, &ids)
        .into_iter()
        .map(|c| Drawn::Curve(EntityId::new(c.key), c.shape))
        .chain(
            results
                .iter()
                .flat_map(|(_, r)| edges(r))
                .map(|s| Drawn::Outline(*s)),
        )
        .collect();
    let drawn = Grid::new(
        drawn
            .into_iter()
            .map(|d| (d.bbox(), d))
            .filter(|(x, _)| close(*x))
            .collect(),
    );
    let lines = Grid::new(
        faces
            .iter()
            .enumerate()
            .flat_map(|(i, r)| edges(r).map(move |s| (s.bbox(), (i, *s))))
            .filter(|(x, _)| close(*x))
            .collect(),
    );
    // Where an edge can change from drawn to hidden, or pass to another
    // neighbour: the ends of everything.
    let ends = |s: &Seg| [s.at(0.0), s.at(1.0)];
    let mut stops: Vec<Vec2> = lines.items().flat_map(|(_, s)| ends(s)).collect();
    stops.extend(drawn.items().flat_map(|d| match d {
        Drawn::Outline(s) => ends(s).to_vec(),
        Drawn::Curve(id, shape) => {
            let mut at: Vec<Vec2> = match shape {
                Shape::Line(l) => vec![l.a, l.b],
                Shape::Arc(a) => vec![a.start, a.end],
                Shape::Circle(_) => Vec::new(),
            };
            for s in replaced.kept.get(id).into_iter().flatten() {
                at.extend(match s {
                    Stretch::Line(l) => [l.a, l.b],
                    Stretch::Arc(a) => [a.start, a.end],
                    Stretch::Cubic(c) => [c.p0, c.p1],
                });
            }
            at
        }
    }));
    let stops = Grid::new(
        stops
            .into_iter()
            .map(|c| (dot(c), c))
            .filter(|(x, _)| close(*x))
            .collect(),
    );

    let mut parent: Vec<usize> = (0..faces.len()).collect();
    for &(i, seg) in &hidden {
        let mut at: Vec<f64> = stops
            .near(seg.bbox())
            .filter(|&&c| seg.distance(c) <= ON)
            .map(|&c| seg.param_of(c).clamp(0.0, 1.0))
            .chain([0.0, 1.0])
            .collect();
        at.sort_by(f64::total_cmp);
        for w in at.windows(2) {
            let p = seg.at(f64::midpoint(w[0], w[1]));
            if seg.at(w[0]).distance(p) <= ON || drawn.near(dot(p)).any(|d| d.at(replaced, p)) {
                continue;
            }
            for &(j, ref other) in lines.near(dot(p)) {
                if j != i && other.distance(p) <= ON {
                    let (a, b) = (root(&mut parent, i), root(&mut parent, j));
                    parent[a.max(b)] = a.min(b);
                }
            }
        }
    }

    let roots = (0..faces.len()).map(|i| root(&mut parent, i)).collect();
    classify(doc, replaced, &faces, &results, roots, out);
}

/// The pieces the faces fall into, `roots[i]` naming that of `faces[i]`, and
/// what each is to the joined shapes.
fn classify(
    doc: &Document,
    replaced: &Replaced,
    faces: &[&Region],
    results: &[(BooleanId, &Region)],
    roots: Vec<usize>,
    out: &mut Pieces,
) {
    let mut grouped: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, root) in roots.into_iter().enumerate() {
        grouped.entry(root).or_default().push(i);
    }
    let shapes = Grid::new(
        replaced
            .met
            .iter()
            .flat_map(|m| {
                let loops = m.area.loops.iter();
                loops.filter_map(move |l| Some((loop_box(l)?, (m.boolean, m.drawn, l))))
            })
            .collect(),
    );
    // Only a result that replaces its sources has a body. Its holes are found
    // by where they are: there may be as many as there are shapes.
    let results: Vec<(&(BooleanId, &Region), Grid<&Loop>)> = results
        .iter()
        .filter(|(id, _)| {
            let result = doc.boolean(*id).and_then(|b| b.result.as_ref());
            result.is_some_and(|x| !x.keep_sources)
        })
        .map(|r| {
            let holes = r.1.holes.iter();
            (
                r,
                Grid::new(holes.filter_map(|h| Some((loop_box(h)?, h))).collect()),
            )
        })
        .collect();
    let first_of_layer = out.list.len();
    // Each result's plain pieces: in it, and in no shape that wasn't picked.
    let mut plain: HashMap<&RegionKey, Vec<(usize, BooleanId)>> = HashMap::new();
    for group in grouped.into_values() {
        let first = faces[group[0]];
        let at = interior_point(first);
        let under = at.and_then(|p| {
            results.iter().find(|(r, holes)| {
                r.1.outer.winding(p) != 0 && holes.near(dot(p)).all(|h| h.winding(p) == 0)
            })
        });
        let under = under.map(|(r, _)| r);
        let marked: Vec<RegionKey> = group
            .iter()
            .map(|&i| faces[i])
            .filter(|r| {
                r.key
                    .bounds
                    .iter()
                    .any(|&b| !replaced.sources.contains(&EntityId::new(b)))
            })
            .map(|r| r.key.clone())
            .collect();
        let n = out.list.len();
        if let (Some((id, r)), Some(p)) = (under, at) {
            let in_shape = shapes
                .near(dot(p))
                .any(|&(b, _, l)| b == *id && l.winding(p) != 0);
            if !in_shape {
                plain.entry(&r.key).or_default().push((n, *id));
            }
        }
        for &i in &group {
            out.of.insert(faces[i].key.clone(), n);
        }
        let in_hole = at.is_some_and(|p| {
            shapes
                .near(dot(p))
                .any(|&(_, hole, l)| hole && l.winding(p) != 0)
        });
        out.list.push(Piece {
            faces: group.iter().map(|&i| faces[i].key.clone()).collect(),
            marked,
            body: false,
            under: under.is_some() || in_hole,
            part_of: None,
            shape: None,
        });
    }
    // One plain piece is the body; lines that split it make pieces of their
    // own.
    for parts in plain.into_values() {
        for &(n, id) in &parts {
            out.list[n].part_of = Some(id);
        }
        if let [(n, _)] = parts[..] {
            out.list[n].body = true;
        }
    }
    for piece in &mut out.list[first_of_layer..] {
        if piece.faces.len() > 1 && piece.own() {
            let own: Vec<&Region> = piece
                .faces
                .iter()
                .filter_map(|k| faces.binary_search_by(|r| r.key.cmp(k)).ok())
                .map(|i| faces[i])
                .collect();
            piece.shape = merged(&own);
        }
    }
}

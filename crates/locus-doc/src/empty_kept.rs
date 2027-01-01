// SPDX-License-Identifier: AGPL-3.0-or-later

//! What was seen empty stays empty (#1050, SPEC §4). A filled region that is
//! split passes its fill to every piece inside its outline
//! ([`crate::region_fill::resolve`]), and that outline has no holes. So the
//! edit that makes such a piece where nothing was painted stores an ordinary
//! "no fill" for it, in its own undo step. Nothing runs when a file is opened.
//!
//! A brush stroke mustn't wait for this (#795), so it starts from what the
//! edit changed: only the fills about that are looked at, only the curves
//! about those are searched, and nothing is when the changed curves bound
//! no area and touch nothing. An area as it was may reach well past the
//! fill that now covers it, so the drawing as it was is searched wider
//! ([`spanning`]), and only once there is a piece to judge. The tests
//! compare this with looking at every fill.

use std::collections::{BTreeMap, BTreeSet};

use locus_geom::{Aabb, Vec2};
use locus_region::{Curve, Region, RegionKey, Shape};

use crate::boolean::result_of;
use crate::command::Patch;
use crate::document::Document;
use crate::entity::Geom;
use crate::region_fill::{RegionFill, inner_points, resolve, resolve_without};
use crate::regions::{
    RegionCache, layer_of, rebuild, region_curves_of, region_curves_with, regions_among,
    regions_with,
};
use crate::{EntityId, LayerId};

/// Curves this near a filled outline may cross it, in mm.
const NEAR: f64 = 0.1;

/// A filled region on the current geometry, built from its own curves.
struct Filled {
    key: RegionKey,
    outline: Region,
    layer: Option<LayerId>,
    around: Aabb,
}

/// The pieces that must be given "no fill" after the applied patches `step`.
/// The patches are taken back and put on again; `doc` is left as it was.
pub(crate) fn kept_empty(
    doc: &mut Document,
    step: &[Patch],
    cache: &mut RegionCache,
) -> Vec<(RegionKey, RegionFill)> {
    #[cfg(test)]
    let whole = tests::WHOLE
        .get()
        .then(|| crate::file::save(doc).unwrap_or_default());
    let out = judge(doc, step, cache);
    #[cfg(test)]
    if let Some(whole) = whole {
        assert_eq!(crate::file::save(doc).unwrap_or_default(), whole);
    }
    out
}

fn judge(
    doc: &mut Document,
    step: &[Patch],
    cache: &mut RegionCache,
) -> Vec<(RegionKey, RegionFill)> {
    let shapes = step.iter().any(|p| {
        matches!(
            p,
            Patch::Entity { .. } | Patch::Layer { .. } | Patch::LayersInteract { .. }
        )
    });
    if !shapes || !doc.region_fills.values().any(|f| f.painted().is_some()) {
        return Vec::new();
    }
    let Some(candidates) = reached(doc, step) else {
        return Vec::new();
    };
    let filled: Vec<Filled> = candidates
        .iter()
        .filter_map(|k| {
            let outline = rebuild(doc, k)?;
            Some(Filled {
                key: k.clone(),
                layer: layer_of(doc, &outline),
                around: outline.outer.bbox()?,
                outline,
            })
        })
        .collect();
    if filled.is_empty() {
        return Vec::new();
    }
    let now = region_curves_with(doc, cache);
    // A region is split only by a path from one side of its outline to
    // another, so by nothing while no other curve comes near the outline.
    let filled: Vec<Filled> = filled
        .into_iter()
        .filter(|f| {
            let edges: Vec<Aabb> = f.outline.outer.edges.iter().map(|e| e.seg.bbox()).collect();
            now.iter().any(|c| {
                let b = bbox(c);
                !f.key.bounds.contains(&c.key)
                    && near(b, f.around)
                    && edges.iter().any(|e| near(b, *e))
            })
        })
        .collect();
    if filled.is_empty() {
        return Vec::new();
    }
    let about = |doc: &Document, curves: &[Curve]| -> Vec<(Curve, Option<LayerId>)> {
        curves
            .iter()
            .filter(|c| {
                let b = bbox(c);
                filled.iter().any(|f| near(b, f.around))
            })
            .map(|c| {
                let layer = doc.entity(EntityId::new(c.key)).map(|e| e.layer);
                (*c, layer)
            })
            .collect()
    };
    let close = about(doc, &now);

    // The drawing as it was: taken back, read and put on again.
    for p in step.iter().rev() {
        p.set(doc, false);
    }
    let was = region_curves_with(doc, cache);
    let close_was = about(doc, &was);
    for p in step {
        p.set(doc, true);
    }
    let layers = step
        .iter()
        .any(|p| matches!(p, Patch::Layer { .. } | Patch::LayersInteract { .. }));
    if !layers && close_was == close {
        return Vec::new();
    }

    let around: Vec<Aabb> = filled.iter().map(|f| f.around).collect();
    let after = regions_among(doc, close.into_iter().map(|c| c.0).collect());
    // No pieces or colours are read here: among only these curves another
    // area can go by a fill's key, and take its colour.
    if split_fills(&after, &filled).is_empty() {
        return Vec::new();
    }
    // A key numbers the areas with the same sides among the curves looked
    // at, so the drawing as it is must be searched as widely as the drawing
    // as it was, or one area goes by two keys (#1071).
    let after = regions_among(doc, spanning(now, &around));
    let pieces = painted_pieces(doc, &after, &filled, &candidates);
    if pieces.is_empty() {
        return Vec::new();
    }

    // What was where each piece is.
    for p in step.iter().rev() {
        p.set(doc, false);
    }
    #[cfg(test)]
    tests::WIDER.set(tests::WIDER.get() + 1);
    let before = regions_among(doc, spanning(was, &around));
    let painted = painting(doc, &before, &candidates);
    // Read now: the edit may delete the curves that say a layer.
    let layers: Vec<_> = before.iter().map(|r| layer_of(doc, r)).collect();
    // A joined shape paints over its sources, which have no colour of their
    // own: what it showed was not empty. Its area is no curve's, so only the
    // whole drawing says where it was.
    let results = painted_results(doc, cache);
    for p in step {
        p.set(doc, true);
    }
    let had: BTreeSet<&RegionKey> = before.iter().map(|r| &r.key).collect();
    pieces
        .into_iter()
        .filter(|(r, layer, points)| {
            // Every side of it was empty.
            !had.contains(&r.key)
                && points.iter().all(|&p| {
                    before
                        .iter()
                        .zip(&painted)
                        .zip(&layers)
                        .find(|((b, _), l)| *l == layer && b.contains(p))
                        .is_some_and(|((_, f), _)| f.as_ref().is_none_or(|f| f.painted().is_none()))
                        && !results.iter().any(|(r, l)| l == layer && r.contains(p))
                })
        })
        .map(|(r, _, _)| (r.key.clone(), RegionFill::unfilled()))
        .collect()
}

/// Where joined shapes show a colour, each with its layer. Empty, and
/// nothing searched, while no joined shape has one.
fn painted_results(doc: &Document, cache: &mut RegionCache) -> Vec<(Region, Option<LayerId>)> {
    let painted: BTreeSet<&RegionKey> = doc
        .region_fills
        .iter()
        .filter(|(k, f)| result_of(doc, k).is_some() && f.painted().is_some())
        .map(|(k, _)| k)
        .collect();
    if painted.is_empty() {
        return Vec::new();
    }
    regions_with(doc, cache)
        .into_iter()
        .filter(|r| painted.contains(&r.key))
        .map(|r| {
            let layer = layer_of(doc, &r);
            (r, layer)
        })
        .collect()
}

/// The fills whose area `after` no longer has.
fn split_fills<'a>(after: &[Region], filled: &'a [Filled]) -> Vec<&'a Filled> {
    // A key numbers the areas with the same sides among the curves searched,
    // so another of them may go by a split fill's key (#1071): the area must
    // also still be where the fill was. A wrong "split" only costs the wider
    // look.
    let live: BTreeMap<&RegionKey, Option<Aabb>> =
        after.iter().map(|r| (&r.key, r.outer.bbox())).collect();
    filled
        .iter()
        .filter(|f| {
            !live.get(&f.key).copied().flatten().is_some_and(|b| {
                (b.min - f.around.min).length() <= NEAR && (b.max - f.around.max).length() <= NEAR
            })
        })
        .collect()
}

/// The painted pieces of the fills that no longer have an area of their own
/// among `after`, each with points inside it.
fn painted_pieces<'a>(
    doc: &Document,
    after: &'a [Region],
    filled: &[Filled],
    candidates: &BTreeSet<RegionKey>,
) -> Vec<(&'a Region, Option<LayerId>, Vec<Vec2>)> {
    let split = split_fills(after, filled);
    if split.is_empty() {
        return Vec::new();
    }
    let fills = painting(doc, after, candidates);
    after
        .iter()
        .zip(&fills)
        .filter(|(r, fill)| {
            fill.as_ref().is_some_and(|f| f.painted().is_some())
                && !doc.region_fills.contains_key(&r.key)
        })
        .filter_map(|(r, _)| {
            let layer = layer_of(doc, r);
            // One point would not do: a hole broken open makes one piece of
            // the hole and what was round it.
            let points = inner_points(r);
            let inside = !points.is_empty()
                && points.iter().all(|&p| {
                    split
                        .iter()
                        .any(|f| f.layer == layer && f.outline.contains(p))
                });
            inside.then_some((r, layer, points))
        })
        .collect()
}

/// The curves that can bound an area holding a point of one of `boxes`.
/// Curves that meet, however far they go, count together: together they
/// span every area they close, though none of them need come near the box
/// that is inside it (#1071).
fn spanning(curves: Vec<Curve>, boxes: &[Aabb]) -> Vec<Curve> {
    fn root(of: &mut [usize], mut i: usize) -> usize {
        while of[i] != i {
            of[i] = of[of[i]];
            i = of[i];
        }
        i
    }
    let places: Vec<Aabb> = curves.iter().map(bbox).collect();
    let mut order: Vec<usize> = (0..curves.len()).collect();
    order.sort_by(|&a, &b| places[a].min.x.total_cmp(&places[b].min.x));
    let mut of: Vec<usize> = (0..curves.len()).collect();
    // Swept from the left: only the boxes still open can meet the next.
    let mut open: Vec<usize> = Vec::new();
    for i in order {
        open.retain(|&j| places[j].max.x + NEAR >= places[i].min.x);
        for &j in &open {
            if near(places[i], places[j]) {
                let (a, b) = (root(&mut of, i), root(&mut of, j));
                of[a] = b;
            }
        }
        open.push(i);
    }
    let mut span = places.clone();
    for (i, place) in places.iter().enumerate() {
        let r = root(&mut of, i);
        span[r] = span[r].union(*place);
    }
    curves
        .into_iter()
        .enumerate()
        .filter(|(i, _)| {
            let r = root(&mut of, *i);
            boxes.iter().any(|&b| near(span[r], b))
        })
        .map(|(_, c)| c)
        .collect()
}

/// Each region's fill as [`resolve`] has it, building no filled region but
/// `candidates`: the others are nowhere near what is judged.
fn painting(
    doc: &Document,
    regions: &[Region],
    candidates: &BTreeSet<RegionKey>,
) -> Vec<Option<RegionFill>> {
    #[cfg(test)]
    if tests::BROAD.get() {
        return resolve(doc, regions);
    }
    if doc.booleans().values().any(|b| b.result.is_some()) {
        return resolve(doc, regions);
    }
    resolve_without(doc, regions, &|k| !candidates.contains(k))
}

/// The painted fills `step` can have split further: those about what it
/// changed, as it was or as it is. `None` when it can't have made a face
/// anywhere.
fn reached(doc: &mut Document, step: &[Patch]) -> Option<BTreeSet<RegionKey>> {
    #[cfg(test)]
    if tests::BROAD.get() {
        return Some(painted_fills(doc).into_iter().collect());
    }
    let ids: BTreeSet<EntityId> = step
        .iter()
        .filter_map(|p| match p {
            Patch::Entity { id, .. } => Some(*id),
            _ => None,
        })
        .collect();
    // A layer or its links have no place: every fill on the layers
    // concerned counts.
    let layers: BTreeSet<LayerId> = step
        .iter()
        .filter_map(|p| match p {
            Patch::Layer { id, .. } => Some(*id),
            _ => None,
        })
        .collect();
    let all = step
        .iter()
        .any(|p| matches!(p, Patch::LayersInteract { .. }));
    let mut changed: Vec<Aabb> = Vec::new();
    let mut quiet = layers.is_empty() && !all;
    // Asked before any fill is looked at: most edits end here.
    as_is_and_was(doc, step, |doc| {
        // The changed entities and the curves on changed points.
        let moved: BTreeSet<u64> = doc
            .entities()
            .iter()
            .filter(|(id, e)| ids.contains(id) || points(&e.geom).any(|p| ids.contains(&p)))
            .map(|(id, _)| id.get())
            .collect();
        let boxes: Vec<Aabb> = moved
            .iter()
            .filter_map(|id| place(doc, EntityId::new(*id)))
            .collect();
        // Nothing to see: the changed curves bound no area by themselves
        // and come near no other.
        quiet = quiet
            && !doc.entities().iter().any(|(id, e)| {
                !moved.contains(&id.get())
                    && !e.construction
                    && place(doc, id).is_some_and(|b| boxes.iter().any(|c| near(b, *c)))
            })
            && locus_region::detect(&region_curves_of(doc, &moved)).is_empty();
        changed.extend(boxes);
    });
    if quiet {
        return None;
    }
    let painted = painted_fills(doc);
    let mut about: BTreeMap<&RegionKey, Option<Aabb>> = painted.iter().map(|k| (k, None)).collect();
    let mut concerned: BTreeSet<&RegionKey> = BTreeSet::new();
    as_is_and_was(doc, step, |doc| {
        for (k, around) in &mut about {
            for id in &k.bounds {
                if let Some(b) = place(doc, EntityId::new(*id)) {
                    *around = Some(around.map_or(b, |a| a.union(b)));
                }
            }
            if let Some(layer) = crate::regions::key_layer(doc, k)
                && (layers.contains(&layer)
                    || doc.cutters(layer).iter().any(|c| layers.contains(c)))
            {
                concerned.insert(*k);
            }
        }
    });
    let out: BTreeSet<RegionKey> = about
        .into_iter()
        .filter(|(k, around)| {
            all || concerned.contains(k)
                || around.is_none_or(|a| changed.iter().any(|c| near(a, *c)))
        })
        .map(|(k, _)| k.clone())
        .collect();
    (!out.is_empty()).then_some(out)
}

/// The painted fills that an edit of the geometry could split.
fn painted_fills(doc: &Document) -> Vec<RegionKey> {
    doc.region_fills
        .iter()
        .filter(|(k, f)| {
            // A joined shape's and a letter's fills are not split this way.
            f.painted().is_some()
                && crate::boolean::result_of(doc, k).is_none()
                && !matches!(k.bounds[..], [id] if doc.text(EntityId::new(id)).is_some())
        })
        .map(|(k, _)| k.clone())
        .collect()
}

/// Looks at the drawing as it is, then as it was before `step`, and leaves
/// it as it is.
fn as_is_and_was(doc: &mut Document, step: &[Patch], mut look: impl FnMut(&Document)) {
    look(doc);
    for p in step.iter().rev() {
        p.set(doc, false);
    }
    look(doc);
    for p in step {
        p.set(doc, true);
    }
}

/// The points a curve is built on.
fn points(geom: &Geom) -> impl Iterator<Item = EntityId> {
    let p = match *geom {
        Geom::Point { .. } | Geom::Text { .. } => [None; 4],
        Geom::Line { start, end } => [Some(start), Some(end), None, None],
        Geom::Circle { center, .. } => [Some(center), None, None, None],
        Geom::Arc { center, start, end } => [Some(center), Some(start), Some(end), None],
        Geom::Bezier {
            start,
            start_ctrl,
            end_ctrl,
            end,
        } => [Some(start), Some(start_ctrl), Some(end_ctrl), Some(end)],
    };
    p.into_iter().flatten()
}

/// A box holding the curve `id`, if it is one.
fn place(doc: &Document, id: EntityId) -> Option<Aabb> {
    let e = doc.entity(id)?;
    let at = |p: EntityId| doc.point_pos(p);
    match e.geom {
        Geom::Point { .. } | Geom::Text { .. } => None,
        Geom::Circle { .. } => doc.circle(id).map(|c| c.bbox()),
        // The whole circle of an arc: more than enough.
        Geom::Arc { center, start, .. } => {
            let (c, s) = (at(center)?, at(start)?);
            let r = (s - c).length();
            let d = locus_geom::Vec2::new(r, r);
            Some(Aabb::from_points(c - d, c + d))
        }
        // A line's ends; a Bézier lies within its four points.
        _ => {
            let mut ps = points(&e.geom).filter_map(at);
            let first = Aabb::from_point(ps.next()?);
            Some(ps.fold(first, Aabb::include))
        }
    }
}

fn bbox(c: &Curve) -> Aabb {
    match c.shape {
        Shape::Line(l) => l.bbox(),
        Shape::Circle(c) => c.bbox(),
        Shape::Arc(a) => a.bbox(),
    }
}

fn near(a: Aabb, b: Aabb) -> bool {
    a.min.x <= b.max.x + NEAR
        && b.min.x <= a.max.x + NEAR
        && a.min.y <= b.max.y + NEAR
        && b.min.y <= a.max.y + NEAR
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::cell::{Cell, RefCell};

    use locus_geom::Vec2;
    use proptest::prelude::*;
    use proptest::test_runner::TestRunner;

    use crate::command::{Command, LayerProps};
    use crate::layer_links::RegionLinks;
    use crate::region_fill::RegionFill;
    use crate::{Document, EntityId, Geom, LayerId, Operation, Sketcher};

    thread_local! {
        /// Look at every painted fill and search whatever the edit changed.
        pub(super) static BROAD: Cell<bool> = const { Cell::new(false) };
        /// Check that the search leaves the file it would save as it was.
        pub(super) static WHOLE: Cell<bool> = const { Cell::new(false) };
        /// How often the drawing as it was has been searched wider.
        pub(super) static WIDER: Cell<usize> = const { Cell::new(0) };
    }

    /// What the random edits do, and each must be seen to happen.
    const KINDS: [&str; 16] = [
        "line",
        "circle",
        "open triangle",
        "drag",
        "delete",
        "fill",
        "undo",
        "joined triangle",
        "shared corner drag",
        "arc",
        "bezier",
        "other layer",
        "move to layer",
        "layer change",
        "link on",
        "link off",
    ];

    /// One random edit: what to do and where.
    #[derive(Debug, Clone, Copy)]
    struct Edit {
        kind: usize,
        a: (i8, i8),
        b: (i8, i8),
        which: u8,
    }

    fn edit() -> impl Strategy<Value = Edit> {
        let at = || (-2i8..22, -2i8..17);
        (0..KINDS.len(), at(), at(), any::<u8>()).prop_map(|(kind, a, b, which)| Edit {
            kind,
            a,
            b,
            which,
        })
    }

    /// A step of 2 mm, so that curves often meet.
    fn at((x, y): (i8, i8)) -> Vec2 {
        Vec2::new(f64::from(x) * 2.0, f64::from(y) * 2.0)
    }

    fn add_on(s: &mut Sketcher, layer: LayerId, geom: Geom) -> Option<EntityId> {
        s.apply(&Command::AddEntity {
            layer,
            construction: false,
            style: Default::default(),
            geom,
        })
        .ok()
        .map(|a| a.entities[0])
    }

    fn point(s: &mut Sketcher, layer: LayerId, pos: Vec2) -> Option<EntityId> {
        add_on(s, layer, Geom::Point { pos })
    }

    fn line(s: &mut Sketcher, layer: LayerId, a: Vec2, b: Vec2) -> bool {
        if a == b {
            return false;
        }
        let (Some(start), Some(end)) = (point(s, layer, a), point(s, layer, b)) else {
            return false;
        };
        add_on(s, layer, Geom::Line { start, end }).is_some()
    }

    fn circle(s: &mut Sketcher, layer: LayerId, at: Vec2, radius: f64) -> bool {
        point(s, layer, at)
            .and_then(|center| add_on(s, layer, Geom::Circle { center, radius }))
            .is_some()
    }

    /// Lines through `corners` that share their points.
    fn joined(s: &mut Sketcher, layer: LayerId, corners: &[Vec2]) -> bool {
        let p: Vec<EntityId> = corners.iter().filter_map(|&c| point(s, layer, c)).collect();
        p.len() == corners.len()
            && (0..p.len()).all(|i| {
                let (start, end) = (p[i], p[(i + 1) % p.len()]);
                add_on(s, layer, Geom::Line { start, end }).is_some()
            })
    }

    /// A quarter circle about `at`, from the right round to the top.
    fn arc(s: &mut Sketcher, layer: LayerId, at: Vec2, radius: f64) -> bool {
        let (Some(center), Some(start), Some(end)) = (
            point(s, layer, at),
            point(s, layer, at + Vec2::new(radius, 0.0)),
            point(s, layer, at + Vec2::new(0.0, radius)),
        ) else {
            return false;
        };
        add_on(s, layer, Geom::Arc { center, start, end }).is_some()
    }

    fn bezier(s: &mut Sketcher, layer: LayerId, a: Vec2, b: Vec2) -> bool {
        if a == b {
            return false;
        }
        let out = Vec2::new(0.0, 8.0);
        let p: Vec<EntityId> = [a, a + out, b + out, b]
            .into_iter()
            .filter_map(|c| point(s, layer, c))
            .collect();
        let [start, start_ctrl, end_ctrl, end] = p[..] else {
            return false;
        };
        let geom = Geom::Bezier {
            start,
            start_ctrl,
            end_ctrl,
            end,
        };
        add_on(s, layer, geom).is_some()
    }

    /// Fills the area at `p`, if there is one.
    fn fill(s: &mut Sketcher, p: Vec2) -> bool {
        let Some(key) = s
            .regions()
            .iter()
            .find(|r| r.contains(p))
            .map(|r| r.key.clone())
        else {
            return false;
        };
        s.apply(&Command::SetRegionFill {
            regions: vec![key],
            fill: Some(RegionFill::colour([200, 0, 0])),
        })
        .is_ok()
    }

    fn corners(x: f64, y: f64, w: f64, h: f64) -> [Vec2; 4] {
        [(x, y), (x + w, y), (x + w, y + h), (x, y + h)].map(|(x, y)| Vec2::new(x, y))
    }

    /// A filled plate with two holes and two small filled squares beside it,
    /// one of them joined corner to corner, and a filled square on a second
    /// layer.
    fn start() -> Sketcher {
        let mut s = Sketcher::new(Document::new());
        let first = Document::default_layer();
        let second = s
            .apply(&Command::AddLayer {
                name: "Second".to_owned(),
                colour: [0, 0, 200],
                operation: Operation::Score,
            })
            .unwrap()
            .layers[0];
        let plate = corners(0.0, 0.0, 40.0, 30.0);
        for i in 0..4 {
            line(&mut s, first, plate[i], plate[(i + 1) % 4]);
        }
        circle(&mut s, first, Vec2::new(12.0, 14.0), 6.0);
        circle(&mut s, first, Vec2::new(28.0, 14.0), 4.0);
        let square = corners(50.0, 0.0, 6.0, 6.0);
        for i in 0..4 {
            line(&mut s, first, square[i], square[(i + 1) % 4]);
        }
        joined(&mut s, first, &corners(50.0, 12.0, 6.0, 6.0));
        joined(&mut s, second, &corners(4.0, 34.0, 20.0, 12.0));
        for p in [(2.0, 2.0), (53.0, 3.0), (53.0, 15.0), (6.0, 36.0)] {
            assert!(fill(&mut s, Vec2::new(p.0, p.1)));
        }
        s
    }

    /// Does the edit; which of [`KINDS`] happened, if any did.
    fn run(s: &mut Sketcher, e: Edit) -> Option<usize> {
        let (mut curves, mut points) = (Vec::new(), Vec::new());
        let mut uses = std::collections::BTreeMap::<EntityId, usize>::new();
        for (id, x) in s.document().entities().iter() {
            if matches!(x.geom, Geom::Point { .. }) {
                points.push(id);
            } else {
                curves.push(id);
                for p in super::points(&x.geom) {
                    *uses.entry(p).or_default() += 1;
                }
            }
        }
        let shared: Vec<EntityId> = uses
            .iter()
            .filter(|(_, n)| **n > 1)
            .map(|(id, _)| *id)
            .collect();
        let layers = s.document().layer_order();
        let first = Document::default_layer();
        // An undo may have taken the second layer back.
        let other = layers
            .iter()
            .copied()
            .find(|l| *l != first)
            .unwrap_or(first);
        let layer = layers[usize::from(e.which) % layers.len()];
        let pick = |v: &[EntityId]| v.get(usize::from(e.which) % v.len().max(1)).copied();
        let radius = 1.0 + f64::from(e.which % 8);
        let (a, b) = (at(e.a), at(e.b));
        let corner = Vec2::new(a.x, b.y);
        let drag = |s: &mut Sketcher, p: Option<EntityId>| {
            p.is_some_and(|p| {
                if s.begin_drag(p).is_err() {
                    return false;
                }
                let moved = s.drag_to(a).is_ok();
                s.end_drag().is_ok() && moved
            })
        };
        let done = match e.kind {
            0 => line(s, first, a, b),
            1 => circle(s, first, a, radius),
            2 => {
                let l = line(s, first, a, b);
                let m = line(s, first, b, corner);
                let n = line(s, first, corner, a);
                l && m && n
            }
            3 => drag(s, pick(&points)),
            4 => pick(&curves).is_some_and(|id| s.apply(&Command::DeleteEntity { id }).is_ok()),
            5 => fill(s, a),
            6 => s.undo().is_ok(),
            7 => a.x != b.x && a.y != b.y && joined(s, layer, &[a, b, corner]),
            8 => drag(s, pick(&shared)),
            9 => arc(s, layer, a, radius),
            10 => bezier(s, layer, a, b),
            11 => line(s, other, a, b),
            12 => pick(&curves).is_some_and(|id| {
                let to = if s.document().entity(id).map(|x| x.layer) == Some(first) {
                    other
                } else {
                    first
                };
                s.apply(&Command::MoveToLayer {
                    entities: vec![id],
                    layer: to,
                })
                .is_ok()
            }),
            13 => {
                let visible = s.document().layers().get(&layer).map(|l| !l.visible);
                s.apply(&Command::SetLayerProps {
                    id: layer,
                    props: LayerProps {
                        visible,
                        ..LayerProps::default()
                    },
                })
                .is_ok()
            }
            14 | 15 => {
                let cut_by = if e.kind == 14 {
                    layers.iter().copied().filter(|l| *l != layer).collect()
                } else {
                    Vec::new()
                };
                s.apply(&Command::SetLayerRegions {
                    id: layer,
                    links: RegionLinks {
                        cut_by,
                        knockout_by: Vec::new(),
                    },
                })
                .is_ok()
            }
            _ => false,
        };
        done.then_some(e.kind)
    }

    fn saved(s: &Sketcher) -> String {
        crate::file::save(s.document()).unwrap()
    }

    /// The stored fill of the area bounded by the curves `bounds`.
    fn stored<'a>(s: &'a Sketcher, bounds: &[u64]) -> Option<&'a RegionFill> {
        let mut fills = s.document().region_fills.iter();
        fills.find(|(k, _)| k.bounds == bounds).map(|(_, f)| f)
    }

    /// #1071, as the random test found it: a corner dragged over an empty
    /// triangle, one side of which is outside the dragged square's box.
    #[test]
    fn a_drag_over_a_triangle_reaching_outside_keeps_their_overlap_empty() {
        let edit = |kind, a, b, which| Edit { kind, a, b, which };
        let mut s = start();
        WHOLE.set(true);
        WIDER.set(0);
        for e in [
            edit(3, (1, 0), (0, 0), 26),
            edit(8, (13, 0), (0, 0), 8),
            edit(7, (13, 0), (0, 4), 61),
            edit(8, (0, 0), (0, 0), 125),
        ] {
            run(&mut s, e);
        }
        assert!(WIDER.get() > 0);
        WHOLE.set(false);
        assert_eq!(stored(&s, &[43, 46, 50, 51]), Some(&RegionFill::unfilled()));
    }

    /// #1071 with nothing else filled: the side that closes the empty area
    /// is nowhere near the filled square.
    #[test]
    fn an_empty_area_closed_away_from_the_fill_stays_empty() {
        let mut s = Sketcher::new(Document::new());
        let layer = Document::default_layer();
        let triangle = [(26.0, 0.0), (0.0, 8.0), (26.0, 8.0)].map(|(x, y)| Vec2::new(x, y));
        assert!(joined(&mut s, layer, &triangle));
        assert!(joined(&mut s, layer, &corners(4.0, 34.0, 20.0, 12.0)));
        assert!(fill(&mut s, Vec2::new(14.0, 40.0)));
        let from = Vec2::new(4.0, 34.0);
        let corner = s
            .document()
            .entities()
            .iter()
            .map(|(id, _)| id)
            .find(|&id| s.document().point_pos(id) == Some(from))
            .unwrap();
        WHOLE.set(true);
        WIDER.set(0);
        s.begin_drag(corner).unwrap();
        s.drag_to(Vec2::ZERO).unwrap();
        s.end_drag().unwrap();
        assert!(WIDER.get() > 0);
        WHOLE.set(false);
        let overlap = Vec2::new(3.0, 7.5);
        let key = s
            .regions()
            .iter()
            .find(|r| r.contains(overlap))
            .map(|r| r.key.clone())
            .unwrap();
        assert_eq!(
            s.document().region_fills.get(&key),
            Some(&RegionFill::unfilled())
        );
    }

    /// #1071, as the random test found it: the pieces of an area must go by
    /// the same keys before and after.
    #[test]
    fn an_area_goes_by_one_key_before_and_after() {
        let edit = |kind, a, b, which| Edit { kind, a, b, which };
        let (mut narrow, mut broad) = (start(), start());
        for e in [
            edit(9, (4, 0), (0, 0), 0),
            edit(10, (16, 9), (0, 4), 187),
            edit(0, (-1, 6), (-1, 0), 0),
            edit(8, (-1, 4), (0, 0), 208),
            edit(0, (0, 0), (0, 1), 0),
            edit(10, (11, 1), (0, 4), 19),
            edit(14, (0, 0), (0, 0), 84),
            edit(3, (0, 5), (0, 0), 9),
            edit(12, (0, 0), (0, 0), 172),
        ] {
            run(&mut narrow, e);
            BROAD.set(true);
            run(&mut broad, e);
            BROAD.set(false);
            assert_eq!(saved(&narrow), saved(&broad), "after {e:?}");
        }
    }

    /// #1071: an area on the far side of a diameter has the same sides, and
    /// takes the filled half's key where only the curves near the fill are
    /// looked at.
    #[test]
    fn a_split_fill_is_not_taken_for_its_other_half() {
        let mut s = Sketcher::new(Document::new());
        let layer = Document::default_layer();
        assert!(circle(&mut s, layer, Vec2::ZERO, 50.0));
        assert!(line(
            &mut s,
            layer,
            Vec2::new(-60.0, 0.0),
            Vec2::new(60.0, 0.0)
        ));
        // The other half is split first, so the filled one is the only area
        // with these sides.
        assert!(line(
            &mut s,
            layer,
            Vec2::new(-60.0, 25.0),
            Vec2::new(60.0, 25.0)
        ));
        assert!(circle(&mut s, layer, Vec2::new(0.0, -25.0), 5.0));
        assert!(fill(&mut s, Vec2::new(30.0, -10.0)));
        assert!(line(
            &mut s,
            layer,
            Vec2::new(-60.0, -25.0),
            Vec2::new(60.0, -25.0)
        ));
        let regions = s.regions();
        for p in [Vec2::new(0.0, -22.0), Vec2::new(0.0, -28.0)] {
            let r = regions.iter().find(|r| r.contains(p)).unwrap();
            assert_eq!(
                s.document().region_fills.get(&r.key),
                Some(&RegionFill::unfilled()),
                "({}, {})",
                p.x,
                p.y
            );
        }
    }

    /// Starting from what an edit changed finds what looking at every fill
    /// does.
    #[test]
    fn the_narrow_search_answers_as_the_broad_one() {
        let seen = RefCell::new([0_usize; KINDS.len()]);
        let edits = proptest::collection::vec(edit(), 1..14);
        TestRunner::new(ProptestConfig::with_cases(96))
            .run(&edits, |edits| {
                let (mut narrow, mut broad) = (start(), start());
                for e in edits {
                    let done = run(&mut narrow, e);
                    BROAD.set(true);
                    run(&mut broad, e);
                    BROAD.set(false);
                    if let Some(k) = done {
                        seen.borrow_mut()[k] += 1;
                    }
                    prop_assert_eq!(saved(&narrow), saved(&broad), "after {:?}", e);
                }
                Ok(())
            })
            .unwrap();
        for (kind, n) in KINDS.iter().zip(seen.into_inner()) {
            assert!(n > 0, "no {kind} happened");
        }
    }
}

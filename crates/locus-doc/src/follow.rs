// SPDX-License-Identifier: AGPL-3.0-or-later

//! Booleans that follow their shapes (SPEC §6.3, #708, format v48).
//!
//! A region key names the curves round one face, so the overlap of two
//! shapes stops existing when they are pulled apart. A boolean with a
//! [`Follow`] also stores the outlines that were picked, and after every
//! edit its `targets` and `tools` are worked out again from them, in the
//! edit's undo step. Everything that reads a boolean keeps reading those
//! keys.

use crate::boolean::{Boolean, MAX_SOURCES, result_of};
use crate::document::Document;
use crate::ids::{BooleanId, EntityId, LayerId};
use crate::region_fill::interior_point;
use crate::shapes::Shapes;
use locus_region::{Area, BoolOp, Curve, Region, RegionKey, boolean, detect};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Upper bound on the curve IDs one [`Follow`] names, against hostile files.
const MAX_CURVES: usize = 200_000;

/// What a following boolean was made from, side by side with its keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Follow {
    pub targets: Vec<Source>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<Source>,
}

/// One thing picked for a following boolean.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Source {
    /// A closed outline, by the IDs of its curves, and the outlines that
    /// were holes in it when it was picked.
    Shape {
        outline: Vec<u64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        holes: Vec<Vec<u64>>,
    },
    /// A letter or another boolean's result: its key holds as it is.
    Region(RegionKey),
}

impl Follow {
    pub(crate) fn sources(&self) -> impl Iterator<Item = &Source> {
        self.targets.iter().chain(&self.tools)
    }

    /// Whether the size is within bounds, for commands and loading.
    pub(crate) fn within_bounds(&self) -> bool {
        let curves: usize = self
            .sources()
            .map(|s| match s {
                Source::Shape { outline, holes } => {
                    outline.len() + holes.iter().map(Vec::len).sum::<usize>()
                }
                Source::Region(k) => k.bounds.len(),
            })
            .sum();
        self.targets.len() + self.tools.len() <= MAX_SOURCES && curves <= MAX_CURVES
    }

    /// The same with its sides exchanged, for Swap.
    #[must_use]
    pub fn swapped(&self) -> Self {
        Self {
            targets: self.tools.clone(),
            tools: self.targets.clone(),
        }
    }
}

/// Why a boolean can't be set to follow its shapes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Unfollowable {
    #[error("Made from single areas, so there is no shape to follow.")]
    SingleAreas,
    #[error("Some of what it was made from no longer exists: pick it again with Edit.")]
    Missing,
}

/// The [`Follow`] that means what `b`'s keys mean now: each side as whole
/// shapes, plus any letters and booleans' results.
///
/// # Errors
/// [`Unfollowable`] when a side isn't exactly that.
pub fn of(
    doc: &Document,
    regions: &[Region],
    shapes: &Shapes,
    b: &Boolean,
) -> Result<Follow, Unfollowable> {
    // What this boolean's own offsets drew is no part of what it follows
    // (#939).
    let own = doc
        .booleans()
        .iter()
        .find(|(_, x)| x.targets == b.targets && x.tools == b.tools)
        .map(|(id, _)| crate::depends::made_from_shape(doc, *id))
        .unwrap_or_default();
    let side = |keys: &[RegionKey]| -> Result<Vec<Source>, Unfollowable> {
        let mut out = Vec::new();
        let mut areas = BTreeSet::new();
        for k in keys {
            let Ok(i) = regions.binary_search_by(|r| r.key.cmp(k)) else {
                return Err(Unfollowable::Missing);
            };
            if result_of(doc, k).is_some() || crate::text_regions::is_text(doc, &regions[i]) {
                out.push(Source::Region(k.clone()));
            } else {
                areas.insert(k.clone());
            }
        }
        let picked = shapes.sources(&areas).ok_or(Unfollowable::SingleAreas)?;
        let namer = Namer::new(doc, regions, shapes, &own);
        out.extend(
            picked
                .into_iter()
                .filter(|&i| !namer.made(i))
                .map(|i| namer.name(i)),
        );
        Ok(out)
    };
    Ok(Follow {
        targets: side(&b.targets)?,
        tools: side(&b.tools)?,
    })
}

/// Names shapes as a following boolean stores them.
struct Namer<'a> {
    doc: &'a Document,
    regions: &'a [Region],
    outlines: Vec<(&'a [u64], &'a BTreeSet<RegionKey>)>,
    curves: &'a BTreeMap<u64, Vec<Curve>>,
    /// Curves the boolean being named drew itself (#939).
    own: &'a BTreeSet<u64>,
}

impl<'a> Namer<'a> {
    fn new(
        doc: &'a Document,
        regions: &'a [Region],
        shapes: &'a Shapes,
        own: &'a BTreeSet<u64>,
    ) -> Self {
        let outlines: Vec<_> = shapes.outlines().collect();
        Self {
            doc,
            regions,
            outlines,
            curves: shapes.curves(),
            own,
        }
    }

    /// Whether shape `i` is drawn by the boolean's own offsets.
    fn made(&self, i: usize) -> bool {
        !self.own.is_empty() && self.outlines[i].0.iter().all(|c| self.own.contains(c))
    }

    fn layer(&self, i: usize) -> Option<LayerId> {
        let id = *self.outlines[i].0.first()?;
        Some(self.doc.entity(EntityId::new(id))?.layer)
    }

    /// Shape `i`: its outline, and as its holes the outermost shapes that
    /// lie inside that outline without being part of it.
    fn name(&self, i: usize) -> Source {
        let (outline, areas) = self.outlines[i];
        let outer = faces(self.curves, outline).unwrap_or_default();
        let inside: Vec<usize> = (0..self.outlines.len())
            .filter(|&j| {
                let (_, other) = self.outlines[j];
                j != i
                    && !self.made(j)
                    && self.layer(j) == self.layer(i)
                    && other.is_disjoint(areas)
                    && other.iter().all(|k| {
                        self.regions
                            .binary_search_by(|r| r.key.cmp(k))
                            .ok()
                            .and_then(|n| interior_point(&self.regions[n]))
                            .is_some_and(|p| outer.iter().any(|f| f.contains(p)))
                    })
            })
            .collect();
        let found: Vec<Vec<Region>> = inside
            .iter()
            .map(|&j| faces(self.curves, self.outlines[j].0).unwrap_or_default())
            .collect();
        let outermost = |n: usize| {
            let size = |f: &[Region]| f.iter().map(|f| f.outer.area()).sum::<f64>();
            let Some(p) = found[n].first().and_then(interior_point) else {
                return false;
            };
            !found.iter().enumerate().any(|(m, o)| {
                m != n && size(o) > size(&found[n]) && o.iter().any(|f| f.contains(p))
            })
        };
        Source::Shape {
            outline: outline.to_vec(),
            holes: (0..inside.len())
                .filter(|&n| outermost(n))
                .map(|n| self.outlines[inside[n]].0.to_vec())
                .collect(),
        }
    }
}

/// The faces the curves `ids` close on their own, or `None` unless every one
/// of them is there and takes part.
fn faces(curves: &BTreeMap<u64, Vec<Curve>>, ids: &[u64]) -> Option<Vec<Region>> {
    let mut own: Vec<Curve> = Vec::new();
    for id in ids {
        own.extend(curves.get(id)?);
    }
    let faces = detect(&own);
    let used: BTreeSet<u64> = faces
        .iter()
        .flat_map(|f| f.key.bounds.iter().copied())
        .collect();
    (!faces.is_empty() && ids.iter().all(|id| used.contains(id))).then_some(faces)
}

fn by_entity(doc: &Document, wanted: &BTreeSet<u64>) -> BTreeMap<u64, Vec<Curve>> {
    #[cfg(test)]
    if !wanted.is_empty() {
        counts::BUILDS.with(|n| n.set(n.get() + 1));
    }
    let mut out: BTreeMap<u64, Vec<Curve>> = BTreeMap::new();
    for c in crate::regions::region_curves_of(doc, wanted) {
        out.entry(c.key).or_default().push(c);
    }
    out
}

/// How often this thread built followed curves and places, for the tests
/// that pin both to once per refresh.
#[cfg(test)]
pub(crate) mod counts {
    use std::cell::Cell;
    thread_local! {
        pub(crate) static BUILDS: Cell<usize> = const { Cell::new(0) };
        pub(crate) static PLACES: Cell<usize> = const { Cell::new(0) };
    }
}

/// Every outline the document's booleans follow, and those outlines' curves.
///
/// Building the curves means flattening their Béziers, which on a trace is
/// most of the cost of following, so one refresh builds them once and hands
/// them to everything that asks.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Outlines {
    lists: BTreeSet<Vec<u64>>,
    curves: BTreeMap<u64, Vec<Curve>>,
}

impl Outlines {
    pub(crate) fn of(doc: &Document) -> Self {
        let mut lists = BTreeSet::new();
        for s in doc
            .booleans()
            .values()
            .filter_map(|b| b.follow.as_ref())
            .flat_map(Follow::sources)
        {
            if let Source::Shape { outline, holes } = s {
                lists.insert(outline.clone());
                lists.extend(holes.iter().cloned());
            }
        }
        let curves = by_entity(doc, &lists.iter().flatten().copied().collect());
        Self { lists, curves }
    }
}

fn outline_ids(f: &Follow) -> impl Iterator<Item = u64> + '_ {
    f.sources().flat_map(|s| match s {
        Source::Shape { outline, holes } => outline
            .iter()
            .chain(holes.iter().flatten())
            .copied()
            .collect(),
        Source::Region(_) => Vec::new(),
    })
}

/// Whether one of the outlines `b` follows is gone or no longer closed. Such
/// a boolean has no result until it is closed again.
#[must_use]
pub(crate) fn lost(outlines: &Outlines, b: &Boolean) -> bool {
    let Some(f) = &b.follow else {
        return false;
    };
    f.sources().any(|s| match s {
        Source::Shape { outline, .. } => faces(&outlines.curves, outline).is_none(),
        Source::Region(_) => false,
    })
}

/// `f` without the shapes made of nothing `picked` was: drawn since, their
/// faces are among the sources only for lying inside one, and following them
/// would take their lines out of the cut (#870). A side left with none keeps
/// what it had.
pub(crate) fn without_later(f: &mut Follow, picked: &crate::boolean::Picked) {
    let own: BTreeSet<u64> = picked
        .targets
        .iter()
        .chain(&picked.tools)
        .flat_map(|a| a.key.bounds.iter().copied())
        .chain(picked.removes.iter().copied())
        .collect();
    if own.is_empty() {
        return;
    }
    for side in [&mut f.targets, &mut f.tools] {
        let kept: Vec<Source> = side
            .iter()
            .filter(|s| match s {
                Source::Shape { outline, .. } => outline.iter().any(|c| own.contains(c)),
                Source::Region(_) => true,
            })
            .cloned()
            .collect();
        if !kept.is_empty() {
            *side = kept;
        }
    }
}

/// The area inside `faces`, holes of the faces included.
fn area_of(faces: &[Region]) -> Area {
    Area {
        loops: faces.iter().map(|f| f.outer.clone()).collect(),
    }
}

/// Where each followed outline is, kept from one edit to the next so an
/// outline that the edit replaced can be found again.
pub(crate) type Places = BTreeMap<Vec<u64>, Area>;

/// The places of every outline the document's booleans follow now.
pub(crate) fn places(outlines: &Outlines) -> Places {
    #[cfg(test)]
    counts::PLACES.with(|n| n.set(n.get() + 1));
    outlines
        .lists
        .iter()
        .filter_map(|ids| Some((ids.clone(), area_of(&faces(&outlines.curves, ids)?))))
        .collect()
}

/// The outlines that now stand where `old` was: shapes on its layer, each
/// more than half inside it and together covering more than half of it (the
/// rule of #645). Empty when nothing does.
fn replacements(
    shapes: &Shapes,
    doc: &Document,
    regions: &[Region],
    old: &Area,
    of: &[u64],
    own: &BTreeSet<u64>,
) -> Vec<Source> {
    let layer_of =
        |ids: &[u64]| -> Option<LayerId> { Some(doc.entity(EntityId::new(*ids.first()?))?.layer) };
    let was = old
        .loops
        .iter()
        .flat_map(|l| &l.edges)
        .find_map(|e| layer_of(&[e.source]));
    let namer = Namer::new(doc, regions, shapes, own);
    let mut covered = 0.0;
    let mut out = Vec::new();
    for i in 0..namer.outlines.len() {
        let outline = namer.outlines[i].0;
        if namer.made(i) {
            continue;
        }
        if was.is_some() && layer_of(outline) != was {
            continue;
        }
        // While some of the old outline is still drawn, what stands in its
        // place shares a curve with it: a shape that merely lay inside is
        // not adopted, and so is not left out of the cut (#866).
        let shares = outline.iter().any(|c| of.contains(c));
        let gone = of.iter().all(|c| doc.entity(EntityId::new(*c)).is_none());
        if !shares && !gone {
            continue;
        }
        let Some(f) = faces(namer.curves, outline) else {
            continue;
        };
        let new = area_of(&f);
        let inside = boolean(&new, old, BoolOp::Intersect).area();
        if inside > 0.5 * new.area() {
            covered += inside;
            out.push(namer.name(i));
        }
    }
    if covered > 0.5 * old.area() {
        out
    } else {
        Vec::new()
    }
}

/// Following booleans as they should be after an edit: outlines the edit
/// replaced moved to what stands in their place, and `targets` and `tools`
/// worked out from the outlines. Only booleans that change are returned.
///
/// `regions` are the document's regions now, `outlines` its followed outlines
/// now and `was` the outlines' places before the edit.
pub(crate) fn update(
    doc: &Document,
    regions: &[Region],
    outlines: &Outlines,
    was: &Places,
) -> Vec<(BooleanId, Boolean)> {
    let following: Vec<(BooleanId, &Boolean, &Follow)> = doc
        .booleans()
        .iter()
        .filter_map(|(id, b)| Some((*id, b, b.follow.as_ref()?)))
        .collect();
    if following.is_empty() {
        return Vec::new();
    }
    let curves = &outlines.curves;
    let mut shapes: Option<Shapes> = None;
    let mut find = |old: &Area, of: &[u64], own: &BTreeSet<u64>| {
        let shapes = shapes
            .get_or_insert_with(|| Shapes::find(doc, regions, crate::regions::region_curves(doc)));
        replacements(shapes, doc, regions, old, of, own)
    };
    let inside: Vec<(&Region, Option<LayerId>, locus_geom::Vec2)> = regions
        .iter()
        .filter(|r| result_of(doc, &r.key).is_none() && !crate::text_regions::is_text(doc, r))
        .filter_map(|r| Some((r, crate::regions::layer_of(doc, r), interior_point(r)?)))
        .collect();
    let mut out = Vec::new();
    for (id, b, f) in following {
        let own = crate::depends::made_from_shape(doc, id);
        let mut moved = |side: &[Source]| -> Vec<Source> {
            let mut to: Vec<Source> = Vec::new();
            for s in side {
                let found = match s {
                    Source::Shape { outline, .. } if faces(curves, outline).is_none() => was
                        .get(outline)
                        .map(|old| find(old, outline, &own))
                        .unwrap_or_default(),
                    Source::Shape { outline, holes } => {
                        let holes: Vec<Vec<u64>> = holes
                            .iter()
                            .flat_map(|h| {
                                if faces(curves, h).is_some() {
                                    return vec![h.clone()];
                                }
                                let new =
                                    was.get(h).map(|old| find(old, h, &own)).unwrap_or_default();
                                if new.is_empty() {
                                    // Kept: closing it again brings the hole back.
                                    return vec![h.clone()];
                                }
                                new.into_iter()
                                    .filter_map(|s| match s {
                                        Source::Shape { outline, .. } => Some(outline),
                                        Source::Region(_) => None,
                                    })
                                    .collect()
                            })
                            .collect();
                        vec![Source::Shape {
                            outline: outline.clone(),
                            holes,
                        }]
                    }
                    Source::Region(_) => Vec::new(),
                };
                if found.is_empty() {
                    to.push(s.clone());
                } else {
                    to.extend(found);
                }
            }
            to.dedup();
            to
        };
        let follow = Follow {
            targets: moved(&f.targets),
            tools: moved(&f.tools),
        };
        // Only an outline that was just replaced isn't built already.
        let built;
        let curves = if outline_ids(&follow).all(|id| curves.contains_key(&id)) {
            curves
        } else {
            built = by_entity(doc, &outline_ids(&follow).collect());
            &built
        };
        let keys = |side: &[Source], stored: &[RegionKey]| -> Vec<RegionKey> {
            let mut keys = BTreeSet::new();
            for s in side {
                match s {
                    Source::Region(k) => {
                        keys.insert(k.clone());
                    }
                    Source::Shape { outline, holes } => {
                        let Some(outer) = faces(curves, outline) else {
                            // Lost: the keys stay, for when it is back.
                            return stored.to_vec();
                        };
                        let holes: Vec<Region> = holes
                            .iter()
                            .filter_map(|h| faces(curves, h))
                            .flatten()
                            .collect();
                        let layer = outline
                            .first()
                            .and_then(|c| doc.entity(EntityId::new(*c)))
                            .map(|e| e.layer);
                        keys.extend(
                            inside
                                .iter()
                                .filter(|(_, l, p)| {
                                    *l == layer
                                        && outer.iter().any(|f| f.contains(*p))
                                        && !holes.iter().any(|h| h.contains(*p))
                                })
                                .map(|(r, _, _)| r.key.clone()),
                        );
                    }
                }
            }
            if keys.is_empty() {
                stored.to_vec()
            } else {
                keys.into_iter().collect()
            }
        };
        let mut targets = keys(&follow.targets, &b.targets);
        // The result is on its first target's layer: that stays first.
        if let Some(i) = b
            .targets
            .first()
            .and_then(|k| targets.iter().position(|t| t == k))
        {
            targets[..=i].rotate_right(1);
        }
        let tools = keys(&follow.tools, &b.tools);
        let same = |a: &[RegionKey], b: &[RegionKey]| {
            a.len() == b.len() && a.iter().collect::<BTreeSet<_>>() == b.iter().collect()
        };
        if follow == *f && same(&targets, &b.targets) && same(&tools, &b.tools) {
            continue;
        }
        out.push((
            id,
            Boolean {
                targets,
                tools,
                follow: Some(follow),
                picked: None,
                ..b.clone()
            },
        ));
    }
    out
}

/// Naming the shapes of a boolean fits no Bézier (#811).
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod naming_tests {
    use super::*;
    use crate::boolean::Boolean;
    use crate::command::Command;
    use crate::entity::Geom;
    use crate::regions::fits;
    use crate::solve::Sketcher;
    use locus_geom::Vec2;

    fn add(sk: &mut Sketcher, geom: Geom) -> EntityId {
        sk.apply(&Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            geom,
            style: Default::default(),
        })
        .unwrap()
        .entities[0]
    }

    /// A square `size` wide at `(x, y)` with a Bézier for its top: its
    /// curves' ids.
    fn square(sk: &mut Sketcher, (x, y): (f64, f64), size: f64) -> Vec<u64> {
        let point = |sk: &mut Sketcher, x: f64, y: f64| {
            add(
                sk,
                Geom::Point {
                    pos: Vec2::new(x, y),
                },
            )
        };
        let p = [(x, y), (x + size, y), (x + size, y + size), (x, y + size)]
            .map(|(x, y)| point(sk, x, y));
        (0..4)
            .map(|i| {
                let (start, end) = (p[i], p[(i + 1) % 4]);
                let geom = if i == 2 {
                    let up = y + size * 1.3;
                    Geom::Bezier {
                        start,
                        start_ctrl: point(sk, x + size * 0.7, up),
                        end_ctrl: point(sk, x + size * 0.3, up),
                        end,
                    }
                } else {
                    Geom::Line { start, end }
                };
                add(sk, geom).get()
            })
            .collect()
    }

    #[test]
    fn a_boolean_is_named_from_the_curves_already_built() {
        let mut sk = Sketcher::new(Document::new());
        let outer = square(&mut sk, (0.0, 0.0), 20.0);
        let hole = square(&mut sk, (5.0, 5.0), 4.0);
        let other = square(&mut sk, (40.0, 0.0), 10.0);
        let at = |sk: &Sketcher, x: f64, y: f64| {
            let p = Vec2::new(x, y);
            let r = sk.regions().iter().find(|r| r.contains(p)).unwrap();
            r.key.clone()
        };
        let b = Boolean {
            op: locus_region::BoolOp::Union,
            targets: vec![at(&sk, 1.0, 1.0)],
            tools: vec![at(&sk, 45.0, 5.0)],
            result: None,
            follow: None,
            picked: None,
            old_search: false,
        };
        let shapes = sk.shapes();
        // What it names from is what it would have built.
        let all = [&outer, &hole, &other].into_iter().flatten().copied();
        assert_eq!(*shapes.curves(), by_entity(sk.document(), &all.collect()));
        fits::COUNT.with(|n| n.set(0));
        let named = of(sk.document(), sk.regions(), &shapes, &b).unwrap();
        assert_eq!(fits::COUNT.with(std::cell::Cell::get), 0);
        let shape = |outline: &[u64], holes: &[&[u64]]| Source::Shape {
            outline: outline.to_vec(),
            holes: holes.iter().map(|h| h.to_vec()).collect(),
        };
        assert_eq!(named.targets, [shape(&outer, &[&hole])]);
        assert_eq!(named.tools, [shape(&other, &[])]);
    }
}

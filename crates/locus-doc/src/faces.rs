// SPDX-License-Identifier: AGPL-3.0-or-later

//! Keeping a region key on its own face (#868, SPEC §6.3). Faces bounded by
//! the same curves differ only by an index given by position
//! ([`locus_region::RegionKey`]), so moving, turning or mirroring them can
//! swap the numbers while every stored key stays live: a fill jumps, or a
//! boolean cuts the other piece. After an edit, each stored key of such a
//! face is found again:
//!
//! 1. Where the edit moved, turned, scaled or mirrored the curves as a
//!    whole, a point of the old face is taken through the same transform.
//!    A stretch in one direction only is left to 2.
//! 2. Otherwise by which side of each curve the face lies on, and among
//!    faces with the same sides by their order along a shared curve.
//!
//! Where a face appeared or went and more than one could be meant, a fill
//! takes the nearest and a boolean source is marked broken ([`BROKEN`]): a
//! wrong guess there would cut the wrong piece.

use std::collections::{BTreeMap, BTreeSet};

use locus_geom::{Aabb, EXPORT_TOL, Vec2};
use locus_region::{BoolOp, Region, RegionKey, boolean};

use crate::boolean::{Boolean, Picked, PickedArea, result_of};
use crate::cut_lines::{bbox, detect_by_layer, picked_area, place, sides, touch};
use crate::document::Document;
use crate::entity::Geom;
use crate::follow::{Follow, Source};
use crate::ids::{BooleanId, EntityId};
use crate::region_fill::{RegionFill, interior_point};

/// The index of a source key that no face can have: the boolean reads as
/// broken until it is edited, and undo restores the key as it was.
pub(crate) const BROKEN: u32 = u32::MAX;

/// The curves an edit changed: those in `edited`, and those drawn through a
/// point in it.
pub(crate) fn changed_curves(doc: &Document, edited: &BTreeSet<EntityId>) -> BTreeSet<u64> {
    doc.entities()
        .iter()
        .filter(|(id, e)| {
            edited.contains(id) || e.geom.point_refs().iter().any(|p| edited.contains(p))
        })
        .map(|(id, _)| id.get())
        .collect()
}

/// Where a face of an edited drawing went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Went {
    To(RegionKey),
    /// More than one face could be it: the nearest, for a fill.
    Unsure(RegionKey),
}

/// The drawing and its faces at one end of an edit.
pub(crate) struct Side<'a> {
    pub doc: &'a Document,
    pub faces: &'a [Region],
}

/// Where each face named by `keys` is after the edit. Only keys that share
/// their curves with another face, before or after, can be renumbered; a
/// key is left out when it stays or nothing can be told.
pub(crate) fn follow(
    was: &Side<'_>,
    now: &Side<'_>,
    keys: &BTreeSet<RegionKey>,
) -> BTreeMap<RegionKey, Went> {
    let mut groups: BTreeMap<&[u64], (Vec<&Region>, Vec<&Region>)> = keys
        .iter()
        .map(|k| (k.bounds.as_slice(), Default::default()))
        .collect();
    for r in was.faces {
        if let Some(g) = groups.get_mut(r.key.bounds.as_slice()) {
            g.0.push(r);
        }
    }
    for r in now.faces {
        if let Some(g) = groups.get_mut(r.key.bounds.as_slice()) {
            g.1.push(r);
        }
    }
    let mut out = BTreeMap::new();
    for k in keys {
        let Some((old, new)) = groups.get(k.bounds.as_slice()) else {
            continue;
        };
        if new.is_empty() || (old.len() < 2 && new.len() < 2) {
            continue;
        }
        let Some(face) = old.iter().find(|r| r.key == *k) else {
            continue;
        };
        // The curves the group is drawn with: a result's key names its
        // boolean, its edges the curves.
        let curves: BTreeSet<u64> = old
            .iter()
            .chain(new)
            .flat_map(|r| &r.outer.edges)
            .map(|e| e.source)
            .collect();
        let went = moved(was.doc, now.doc, &curves, face, new)
            .or_else(|| by_sides(was, now, face, old, new));
        if let Some(went) = went
            && went != Went::To(k.clone())
        {
            out.insert(k.clone(), went);
        }
    }
    out
}

/// The face of `new` holding `face`'s point taken through the transform that
/// carried every curve of the group, if there is one.
fn moved(
    was: &Document,
    now: &Document,
    curves: &BTreeSet<u64>,
    face: &Region,
    new: &[&Region],
) -> Option<Went> {
    let mut pairs: Vec<(Vec2, Vec2)> = Vec::new();
    let mut radii: Vec<(f64, f64)> = Vec::new();
    for &c in curves {
        let id = EntityId::new(c);
        let (a, b) = (was.entity(id)?, now.entity(id)?);
        let (from, to) = (a.geom.point_refs(), b.geom.point_refs());
        if from.len() != to.len() {
            return None;
        }
        for (p, q) in from.into_iter().zip(to) {
            pairs.push((was.point_pos(p)?, now.point_pos(q)?));
        }
        if let (Geom::Circle { radius: r, .. }, Geom::Circle { radius: s, .. }) = (&a.geom, &b.geom)
        {
            radii.push((*r, *s));
        }
    }
    let p = interior_point(face)?;
    let mut fits = [false, true]
        .into_iter()
        .filter_map(|mirrored| fit(&pairs, mirrored).filter(|t| t.carries(&pairs, &radii)));
    // Points on one line can't tell a half turn from a mirror: whatever
    // else the edit moved may. If nothing does, orientation is kept.
    let mut t = fits.next()?;
    if let Some(other) = fits.next() {
        let all = moved_points(was, now);
        if !t.carries(&all, &[]) && other.carries(&all, &[]) {
            t = other;
        }
    }
    let q = t.apply(p);
    new.iter()
        .find(|r| r.contains(q))
        .map(|r| Went::To(r.key.clone()))
}

/// Where each point an edit moved was and is.
fn moved_points(was: &Document, now: &Document) -> Vec<(Vec2, Vec2)> {
    now.entities()
        .iter()
        .filter_map(|(id, _)| Some((was.point_pos(id)?, now.point_pos(id)?)))
        .filter(|(p, q)| p.distance(*q) > EXPORT_TOL)
        .collect()
}

/// A similarity, mirrored or not.
struct Transform {
    /// Columns of the linear part, and the offset.
    x: Vec2,
    y: Vec2,
    t: Vec2,
}

impl Transform {
    fn apply(&self, p: Vec2) -> Vec2 {
        self.x * p.x + self.y * p.y + self.t
    }

    /// Whether every point and radius lands where it is now.
    fn carries(&self, pairs: &[(Vec2, Vec2)], radii: &[(f64, f64)]) -> bool {
        let scale = (self.x.x * self.y.y - self.x.y * self.y.x).abs().sqrt();
        pairs
            .iter()
            .all(|&(p, q)| self.apply(p).distance(q) < EXPORT_TOL)
            && radii
                .iter()
                .all(|&(r, s)| (r * scale - s).abs() < EXPORT_TOL)
    }
}

/// The least-squares similarity taking each first point to its second,
/// mirrored first if asked.
fn fit(pairs: &[(Vec2, Vec2)], mirrored: bool) -> Option<Transform> {
    let n = pairs.len() as f64;
    if pairs.is_empty() {
        return None;
    }
    let sum = pairs
        .iter()
        .fold((Vec2::ZERO, Vec2::ZERO), |(a, b), &(p, q)| (a + p, b + q));
    let (mp, mq) = (sum.0 * (1.0 / n), sum.1 * (1.0 / n));
    let (mut dot, mut cross, mut size) = (0.0, 0.0, 0.0);
    for &(p, q) in pairs {
        let (mut a, b) = (p - mp, q - mq);
        if mirrored {
            a.y = -a.y;
        }
        dot += a.x * b.x + a.y * b.y;
        cross += a.x * b.y - a.y * b.x;
        size += a.x * a.x + a.y * a.y;
    }
    // Every point in one place: only a move.
    let (c, s) = if size > 0.0 {
        (dot / size, cross / size)
    } else {
        (1.0, 0.0)
    };
    let x = Vec2::new(c, s);
    let y = if mirrored {
        Vec2::new(s, -c)
    } else {
        Vec2::new(-s, c)
    };
    Some(Transform {
        x,
        y,
        t: mq - (x * mp.x + y * mp.y),
    })
}

/// The face of `new` with `face`'s sides.
fn by_sides(
    was: &Side<'_>,
    now: &Side<'_>,
    face: &Region,
    old: &[&Region],
    new: &[&Region],
) -> Option<Went> {
    let want = sides(was.doc, face);
    let shared = want.iter().map(|(c, _)| *c).min_by_key(|&c| {
        // A line or Bézier orders faces along itself; a circle has no
        // start that turning keeps.
        let round = matches!(
            was.doc.entity(EntityId::new(c)).map(|e| &e.geom),
            Some(Geom::Circle { .. })
        );
        (round, c)
    })?;
    let at = |doc: &Document, r: &Region| {
        r.outer
            .edges
            .iter()
            .filter(|e| e.source == shared)
            .filter_map(|e| place(doc, shared, e.seg.at(0.5)))
            .fold(f64::INFINITY, f64::min)
    };
    let alike = |side: &Side<'_>, faces: &[&Region]| -> Vec<(f64, RegionKey)> {
        let mut out: Vec<(f64, RegionKey)> = faces
            .iter()
            .filter(|r| sides(side.doc, r) == want)
            .map(|r| (at(side.doc, r), r.key.clone()))
            .collect();
        out.sort_by(|a, b| a.0.total_cmp(&b.0));
        out
    };
    let (before, after) = (alike(was, old), alike(now, new));
    match after.as_slice() {
        [] => None,
        [(_, only)] => Some(Went::To(only.clone())),
        _ => {
            let rank = before.iter().position(|(_, k)| *k == face.key)?;
            if before.len() == after.len() {
                return after.get(rank).map(|(_, k)| Went::To(k.clone()));
            }
            let here = at(was.doc, face);
            after
                .iter()
                .min_by(|a, b| (a.0 - here).abs().total_cmp(&(b.0 - here).abs()))
                .map(|(_, k)| Went::Unsure(k.clone()))
        }
    }
}

/// What keeping the faces after an edit changes: fills, to be written in
/// order (`None` clears), and booleans.
#[derive(Debug, Default)]
pub(crate) struct Carried {
    pub fills: Vec<(RegionKey, Option<RegionFill>)>,
    pub booleans: Vec<(BooleanId, Boolean)>,
}

/// Every key a boolean stores as a source.
fn source_keys(b: &Boolean) -> impl Iterator<Item = &RegionKey> {
    let followed = b.follow.iter().flat_map(Follow::sources);
    b.targets
        .iter()
        .chain(&b.tools)
        .chain(followed.filter_map(|s| match s {
            Source::Region(k) => Some(k),
            Source::Shape { .. } => None,
        }))
}

/// The fills, boolean sources and stored picks to move after an edit that
/// changed `curves`. `before` and `now` are the drawing's faces either side
/// of it; `old` makes the drawing as it was, and only runs when a face
/// shares its curves with another.
pub(crate) fn carry(
    doc: &Document,
    old: impl FnOnce() -> Document,
    before: &[Region],
    now: &[Region],
    curves: &BTreeSet<u64>,
) -> Carried {
    let touched = |k: &RegionKey| {
        // A result's pieces move with whatever its boolean is made of.
        result_of(doc, k).is_some() || k.bounds.iter().any(|b| curves.contains(b))
    };
    let mut keys: BTreeSet<RegionKey> = doc
        .region_fills()
        .keys()
        .chain(doc.booleans().values().flat_map(source_keys))
        .filter(|k| touched(k))
        .cloned()
        .collect();
    let count =
        |faces: &[Region], k: &RegionKey| faces.iter().filter(|r| r.key.bounds == k.bounds).count();
    keys.retain(|k| {
        let (a, b) = (count(before, k), count(now, k));
        // A result that gained or lost a piece is `carry_results`'s (#602).
        (a > 1 || b > 1) && (result_of(doc, k).is_none() || a == b)
    });
    let picked: Vec<(BooleanId, &Boolean, BTreeSet<u64>)> = doc
        .booleans()
        .iter()
        .filter_map(|(id, b)| {
            let named = named(b.picked.as_ref()?);
            named
                .iter()
                .any(|c| curves.contains(c))
                .then_some((*id, b, named))
        })
        .collect();
    let mut out = Carried::default();
    if keys.is_empty() && picked.is_empty() {
        return out;
    }
    let old = old();
    let went = follow(
        &Side {
            doc: &old,
            faces: before,
        },
        &Side { doc, faces: now },
        &keys,
    );

    let moving: Vec<(&RegionKey, &RegionKey, RegionFill)> = went
        .iter()
        .filter_map(|(from, to)| {
            let (Went::To(to) | Went::Unsure(to)) = to;
            Some((from, to, doc.region_fills().get(from)?.clone()))
        })
        .collect();
    // All lifted first, so two faces can change places.
    out.fills
        .extend(moving.iter().map(|(from, ..)| ((*from).clone(), None)));
    out.fills.extend(
        moving
            .iter()
            .map(|(_, to, fill)| ((*to).clone(), Some(fill.clone()))),
    );

    let source = |k: &RegionKey| match went.get(k) {
        Some(Went::To(to)) => to.clone(),
        Some(Went::Unsure(_)) => RegionKey {
            bounds: k.bounds.clone(),
            index: BROKEN,
        },
        None => k.clone(),
    };
    let mut areas: BTreeMap<BooleanId, Picked> = picked
        .into_iter()
        .filter_map(|(id, b, named)| {
            Some((id, picks_after(&old, doc, b.picked.as_ref()?, &named)?))
        })
        .collect();
    for (id, b) in doc.booleans() {
        let mut next = b.clone();
        for k in next.targets.iter_mut().chain(&mut next.tools) {
            *k = source(k);
        }
        if let Some(f) = &mut next.follow {
            for s in f.targets.iter_mut().chain(&mut f.tools) {
                if let Source::Region(k) = s {
                    *k = source(k);
                }
            }
        }
        if let Some(p) = areas.remove(id) {
            next.picked = Some(p);
        }
        if next != *b {
            out.booleans.push((*id, next));
        }
    }
    out
}

/// The curves the picked areas are faces of.
fn named(p: &Picked) -> BTreeSet<u64> {
    p.targets
        .iter()
        .chain(&p.tools)
        .flat_map(|a| a.key.bounds.iter().copied())
        .collect()
}

/// The stored picks, each still on its own face; `None` when none moves.
fn picks_after(
    old: &Document,
    doc: &Document,
    p: &Picked,
    named: &BTreeSet<u64>,
) -> Option<Picked> {
    let was = detect_by_layer(old, named);
    let is = detect_by_layer(doc, named);
    let keys: BTreeSet<RegionKey> = p
        .targets
        .iter()
        .chain(&p.tools)
        .map(|a| a.key.clone())
        .collect();
    let went = follow(
        &Side {
            doc: old,
            faces: &was,
        },
        &Side { doc, faces: &is },
        &keys,
    );
    let area = |a: &PickedArea| match went.get(&a.key) {
        Some(Went::To(to)) => vec![
            is.iter()
                .find(|r| r.key == *to)
                .map_or_else(|| a.clone(), |r| picked_area(doc, r)),
        ],
        Some(Went::Unsure(_)) => vec![PickedArea {
            key: RegionKey {
                bounds: a.key.bounds.clone(),
                index: BROKEN,
            },
            left: a.left.clone(),
        }],
        // Mirrored in place: the number stays, the sides may not.
        None => match is.iter().find(|r| r.key == a.key) {
            Some(r) => vec![picked_area(doc, r)],
            None => standing_in(doc, &was, &is, a),
        },
    };
    let side = |areas: &[PickedArea]| {
        let mut out: Vec<PickedArea> = Vec::new();
        for n in areas.iter().flat_map(area) {
            if !out.iter().any(|o| o.key == n.key) {
                out.push(n);
            }
        }
        out
    };
    let next = Picked {
        removes: p.removes.clone(),
        targets: side(&p.targets),
        tools: side(&p.tools),
    };
    (next != *p).then_some(next)
}

/// The picks in place of one whose curves no longer bound a face: two sides
/// dragged to run together take one another's part in a face (#870). Every
/// face now more than half inside the old one, or the old pick when none is.
fn standing_in(doc: &Document, was: &[Region], is: &[Region], a: &PickedArea) -> Vec<PickedArea> {
    let Some(old) = was.iter().find(|r| r.key == a.key) else {
        return vec![a.clone()];
    };
    let layer = crate::regions::layer_of(doc, old);
    let old = old.to_area();
    let found: Vec<PickedArea> = is
        .iter()
        .filter(|r| {
            crate::regions::layer_of(doc, r) == layer
                && boolean(&r.to_area(), &old, BoolOp::Intersect).area() > 0.5 * r.area().abs()
        })
        .map(|r| picked_area(doc, r))
        .collect();
    if found.is_empty() {
        vec![a.clone()]
    } else {
        found
    }
}

/// The sources of booleans that don't follow their shapes, found again from
/// the stored picks (#868): every face inside a picked area, whatever has
/// been drawn across it since, but for shapes drawn wholly inside it, which
/// stay holes. A boolean whose picked areas are not all there is left to
/// [`crate::boolean::carry`].
pub(crate) fn from_picks(
    doc: &Document,
    now: &[Region],
    curves: &BTreeSet<u64>,
) -> Vec<(BooleanId, Boolean)> {
    let mut out = Vec::new();
    for (id, b) in doc.booleans() {
        let Some(p) = b.picked.as_ref().filter(|_| b.follow.is_none()) else {
            continue;
        };
        let named = named(p);
        let tagged = b
            .targets
            .iter()
            .chain(&b.tools)
            .any(|k| crate::layer_links::tagged_layer(doc, k).is_some());
        if named.is_empty() || p.targets.is_empty() || tagged {
            continue;
        }
        let faces = detect_by_layer(doc, &named);
        let picked = |side: &[PickedArea]| -> Option<Vec<&Region>> {
            side.iter()
                .map(|a| faces.iter().find(|r| r.key == a.key))
                .collect()
        };
        let (Some(targets), Some(tools)) = (picked(&p.targets), picked(&p.tools)) else {
            continue;
        };
        let around = targets
            .iter()
            .chain(&tools)
            .filter_map(|r| r.outer.bbox())
            .reduce(Aabb::union);
        let Some(around) = around else {
            continue;
        };
        let lost = b.targets.iter().chain(&b.tools).any(|k| {
            result_of(doc, k).is_none() && now.binary_search_by(|r| r.key.cmp(k)).is_err()
        });
        let near = || {
            curves
                .iter()
                .filter_map(|&c| bbox(doc, EntityId::new(c)))
                .any(|b| touch(b, around))
        };
        if !lost && !near() {
            continue;
        }
        let inside = |side: &[&Region], was: &[RegionKey]| -> Vec<RegionKey> {
            // Results used as sources are named by their boolean, not by
            // where they are.
            let mut keys: BTreeSet<RegionKey> = was
                .iter()
                .filter(|k| result_of(doc, k).is_some())
                .cloned()
                .collect();
            let layers: Vec<_> = side
                .iter()
                .map(|r| crate::regions::layer_of(doc, r))
                .collect();
            let found: Vec<(&Region, Vec2)> = now
                .iter()
                .filter(|r| {
                    result_of(doc, &r.key).is_none() && !crate::text_regions::is_text(doc, r)
                })
                .filter_map(|r| Some((r, interior_point(r)?)))
                .filter(|(r, q)| {
                    let layer = crate::regions::layer_of(doc, r);
                    side.iter()
                        .zip(&layers)
                        .any(|(f, l)| *l == layer && f.contains(*q))
                })
                .collect();
            // A shape drawn inside stays a hole; the boolean's own offset
            // is not one (#939).
            let own = crate::depends::made_from_shape(doc, *id);
            let islands: Vec<_> = found
                .iter()
                .flat_map(|(r, _)| &r.holes)
                .filter(|h| !h.edges.iter().all(|e| own.contains(&e.source)))
                .collect();
            keys.extend(
                found
                    .iter()
                    .filter(|(_, q)| islands.iter().all(|h| h.winding(*q) == 0))
                    .map(|(r, _)| r.key.clone()),
            );
            keys.into_iter().collect()
        };
        let next = Boolean {
            targets: inside(&targets, &b.targets),
            tools: inside(&tools, &b.tools),
            ..b.clone()
        };
        let emptied = next.targets.is_empty() || (next.tools.is_empty() && !b.tools.is_empty());
        if !emptied && next != *b {
            out.push((*id, next));
        }
    }
    out
}

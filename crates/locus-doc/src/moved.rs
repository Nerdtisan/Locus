// SPDX-License-Identifier: AGPL-3.0-or-later

//! A shape keeps its colours when an edit moves it (#886, #870, SPEC §6.3).
//! Which lines cross it may change, so its faces are matched by where they
//! are **in the shape's own frame**, not by the curves in their keys.

use crate::boolean::Replaced;
use crate::command::Editor;
use crate::document::Document;
use crate::entity::Geom;
use crate::ids::{EntityId, LayerId};
use crate::region_fill::{RegionFill, interior_point, resolve_with};
use crate::regions::{layer_of, region_curves_of};
use locus_geom::Vec2;
use locus_region::{Region, RegionKey};
use std::collections::{BTreeMap, BTreeSet};

/// Points a side of the grid each new face is compared on.
const SAMPLES: u32 = 12;

/// A connected set of curves, one of which the edit moved.
struct Moved {
    curves: BTreeSet<u64>,
    layer: LayerId,
}

fn drawn(doc: &Document, id: u64) -> Option<&crate::Entity> {
    doc.entity(EntityId::new(id))
        .filter(|e| !e.construction && !matches!(e.geom, Geom::Point { .. } | Geom::Text { .. }))
}

/// The shapes among `changed` curves: each with every curve joined to it by
/// shared points.
fn shapes(doc: &Document, changed: &BTreeSet<u64>) -> Vec<Moved> {
    // A sorted list of (point, curve): much cheaper to make than a map.
    let mut at: Vec<(EntityId, u64)> = Vec::new();
    for (id, e) in doc.entities().iter() {
        if drawn(doc, id.get()).is_some() {
            at.extend(e.geom.point_refs().into_iter().map(|p| (p, id.get())));
        }
    }
    at.sort_unstable();
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for &start in changed {
        let Some(first) = drawn(doc, start) else {
            continue;
        };
        if !seen.insert(start) {
            continue;
        }
        let mut curves = BTreeSet::from([start]);
        let mut next = vec![start];
        while let Some(id) = next.pop() {
            let Some(e) = drawn(doc, id) else { continue };
            for p in e.geom.point_refs() {
                let from = at.partition_point(|a| a.0 < p);
                for &(_, other) in at[from..].iter().take_while(|a| a.0 == p) {
                    if drawn(doc, other).is_some_and(|o| o.layer == first.layer)
                        && seen.insert(other)
                    {
                        curves.insert(other);
                        next.push(other);
                    }
                }
            }
        }
        out.push(Moved {
            curves,
            layer: first.layer,
        });
    }
    out
}

/// The areas `curves` close off by themselves.
fn outline(doc: &Document, curves: &BTreeSet<u64>) -> Vec<Region> {
    locus_region::detect(&region_curves_of(doc, curves))
}

fn holds(shape: &[Region], p: Vec2) -> bool {
    shape.iter().any(|r| r.contains(p))
}

/// Whether `face` is inside `shape`; most are nowhere near it, which their
/// boxes say at once.
fn within(face: &Region, shape: &[Region]) -> bool {
    let Some(b) = face.outer.bbox() else {
        return false;
    };
    shape.iter().filter_map(|r| r.outer.bbox()).any(|s| {
        b.min.x <= s.max.x && s.min.x <= b.max.x && b.min.y <= s.max.y && s.min.y <= b.max.y
    }) && interior_point(face).is_some_and(|p| holds(shape, p))
}

/// The points that place a shape: its curves' own, and two on each circle's
/// rim so that a change of size is seen.
fn marks(doc: &Document, curves: &BTreeSet<u64>) -> Vec<Vec2> {
    let mut out = Vec::new();
    for &id in curves {
        let Some(e) = drawn(doc, id) else { continue };
        out.extend(e.geom.point_refs().iter().filter_map(|p| doc.point_pos(*p)));
        if let Geom::Circle { center, radius } = e.geom
            && let Some(c) = doc.point_pos(center)
        {
            out.push(c + Vec2::new(radius, 0.0));
            out.push(c + Vec2::new(0.0, radius));
        }
    }
    out
}

/// The way back from where a shape is to where it was:
/// `was = a * (now, or its mirror image) + b`, as complex numbers.
struct Back {
    a: Vec2,
    b: Vec2,
    mirror: bool,
}

fn times(a: Vec2, z: Vec2) -> Vec2 {
    Vec2::new(a.x * z.x - a.y * z.y, a.x * z.y + a.y * z.x)
}

impl Back {
    fn at(&self, p: Vec2) -> Vec2 {
        let z = if self.mirror { Vec2::new(p.x, -p.y) } else { p };
        times(self.a, z) + self.b
    }

    /// The best turn, size, shift and mirroring that takes `now` onto `was`,
    /// where one fits closely.
    #[allow(clippy::cast_precision_loss)]
    fn similar(now: &[Vec2], was: &[Vec2]) -> Option<Back> {
        if now.len() != was.len() || now.is_empty() {
            return None;
        }
        let n = now.len() as f64;
        let mean = |v: &[Vec2]| v.iter().fold(Vec2::ZERO, |s, &p| s + p) * (1.0 / n);
        let to = mean(was);
        let mut best: Option<(f64, Back)> = None;
        for mirror in [false, true] {
            let turned: Vec<Vec2> = now
                .iter()
                .map(|&p| if mirror { Vec2::new(p.x, -p.y) } else { p })
                .collect();
            let from = mean(&turned);
            let (mut top, mut under) = (Vec2::ZERO, 0.0);
            for (&p, &q) in turned.iter().zip(was) {
                let (z, w) = (p - from, q - to);
                top += times(Vec2::new(z.x, -z.y), w);
                under += z.length_sq();
            }
            let a = if under > 0.0 {
                top * (1.0 / under)
            } else {
                Vec2::new(1.0, 0.0)
            };
            let back = Back {
                a,
                b: to - times(a, from),
                mirror,
            };
            let off: f64 = now
                .iter()
                .zip(was)
                .map(|(&p, &q)| back.at(p).distance(q))
                .fold(0.0, f64::max);
            if best.as_ref().is_none_or(|(o, _)| off < *o - 1e-9) {
                best = Some((off, back));
            }
        }
        let size = was.iter().map(|&q| q.distance(to)).fold(0.0, f64::max);
        best.filter(|(off, _)| *off <= 1e-3 * size.max(1.0))
            .map(|(_, b)| b)
    }
}

/// The curves the faces in `shape` are cut from, face by face.
fn crossed<'a>(
    doc: &Document,
    faces: &'a [Region],
    shape: &[Region],
    layer: LayerId,
) -> Vec<&'a [u64]> {
    let mut out: Vec<&[u64]> = faces
        .iter()
        .filter(|r| within(r, shape))
        .filter(|r| crate::boolean::result_of(doc, &r.key).is_none())
        .filter(|r| layer_of(doc, r) == Some(layer))
        .map(|r| r.key.bounds.as_slice())
        .collect();
    out.sort_unstable();
    out
}

/// What a moved shape showed before the edit.
struct Was<'a> {
    marks: Vec<Vec2>,
    outline: Vec<Region>,
    crossed: Vec<&'a [u64]>,
    /// Its faces then, each with the colour it was given.
    votes: Vec<(&'a Region, Option<RegionFill>)>,
}

/// Read `shape` in `old`, the drawing as it was.
fn was<'a>(
    old: &Document,
    shape: &Moved,
    before: &'a [Region],
    shown: &[Option<RegionFill>],
) -> Was<'a> {
    let outline = outline(old, &shape.curves);
    // What the shape showed, face by face: only colours it was given,
    // not those of a shape it lies over.
    let given = |f: &RegionFill| {
        old.region_fills().iter().any(|(k, v)| {
            v == f
                && crate::boolean::result_of(old, k).is_none()
                && k.bounds.iter().any(|b| shape.curves.contains(b))
        })
    };
    let votes = before
        .iter()
        .enumerate()
        .filter(|(_, r)| within(r, &outline))
        .filter(|(_, r)| {
            crate::boolean::result_of(old, &r.key).is_none()
                && !crate::text_regions::is_text(old, r)
                && layer_of(old, r) == Some(shape.layer)
        })
        .map(|(i, r)| (r, shown.get(i).cloned().flatten().filter(given)))
        .collect();
    Was {
        marks: marks(old, &shape.curves),
        crossed: crossed(old, before, &outline, shape.layer),
        outline,
        votes,
    }
}

/// The fills to write after an edit that changed `changed` curves, so that
/// each shape it moved, and left crossed by other lines, keeps its colours.
/// A shape reshaped, or crossed as before, is left to the other carrying. `before` and `now` are the drawing's
/// regions either side of it; the drawing as it was is read from `editor`.
pub(crate) fn carry(
    editor: &mut Editor,
    (before, was_replaced): (&[Region], &Replaced),
    (now, replaced): (&[Region], &Replaced),
    changed: &BTreeSet<u64>,
) -> Vec<(RegionKey, Option<RegionFill>)> {
    let mut out = BTreeMap::new();
    let doc = editor.document();
    if doc.region_fills().is_empty() {
        return Vec::new();
    }
    // Only a shape given a colour has one to keep. Looked for first: the
    // drawing as it was costs more to make than a plain edit does.
    if changed.iter().all(|&c| drawn(doc, c).is_none()) {
        return Vec::new();
    }
    let mut moved = shapes(doc, changed);
    moved.retain(|shape| {
        doc.region_fills().keys().any(|k| {
            crate::boolean::result_of(doc, k).is_none()
                && k.bounds.iter().any(|b| shape.curves.contains(b))
        })
    });
    if moved.is_empty() {
        return Vec::new();
    }
    // A joined shape's own sources have no colours of their own.
    let hidden = &was_replaced.sources;
    moved.retain(|shape| {
        !shape
            .curves
            .iter()
            .all(|&c| hidden.contains(&EntityId::new(c)))
    });
    if moved.is_empty() {
        return Vec::new();
    }
    let olds: Vec<Was> = editor.read_before_step(|old| {
        let shown = resolve_with(old, before, was_replaced);
        moved
            .iter()
            .map(|shape| was(old, shape, before, &shown))
            .collect()
    });
    let doc = editor.document();
    let is_face = |d: &Document, r: &Region| {
        crate::boolean::result_of(d, &r.key).is_none() && !crate::text_regions::is_text(d, r)
    };
    let pieces = &replaced.pieces;
    for (shape, was) in moved.iter().zip(&olds) {
        let is = outline(doc, &shape.curves);
        let Some(back) = Back::similar(&marks(doc, &shape.curves), &was.marks) else {
            continue;
        };
        let votes = &was.votes;
        if was.outline.is_empty()
            || is.is_empty()
            || was.crossed == crossed(doc, now, &is, shape.layer)
            || votes.iter().all(|(_, f)| f.is_none())
        {
            continue;
        }
        let one = votes.first().map(|v| v.1.clone()).unwrap_or_default();
        let one = votes.iter().all(|v| v.1 == one).then_some(one).flatten();

        // The shape's new faces, a piece at a time.
        let mut done: BTreeSet<&RegionKey> = BTreeSet::new();
        for r in now {
            if !within(r, &is)
                || !is_face(doc, r)
                || layer_of(doc, r) != Some(shape.layer)
                || done.contains(&r.key)
            {
                continue;
            }
            let piece = pieces.of(&r.key).filter(|p| p.own());
            let faces: Vec<&Region> = match piece {
                Some(p) => p
                    .faces
                    .iter()
                    .filter_map(|k| now.binary_search_by(|r| r.key.cmp(k)).ok())
                    .map(|i| &now[i])
                    .collect(),
                None => vec![r],
            };
            done.extend(faces.iter().map(|f| &f.key));
            let fill = match &one {
                Some(f) => Some(f.clone()),
                None => most(&faces, &back, votes),
            };
            let keys: Vec<&RegionKey> = match piece {
                Some(p) => p.marked.iter().collect(),
                None => vec![&r.key],
            };
            for k in keys {
                out.insert(k.clone(), fill.clone());
            }
        }
        // Keys of the shape's faces that are gone would otherwise pass other
        // colours to whatever is cut from the same curves later. Those of
        // its one colour stay, for when it is back as it was.
        for (k, f) in doc.region_fills() {
            if one.as_ref() != Some(f)
                && crate::boolean::result_of(doc, k).is_none()
                && k.bounds.iter().any(|b| shape.curves.contains(b))
                && now.binary_search_by(|r| r.key.cmp(k)).is_err()
            {
                out.entry(k.clone()).or_insert(None);
            }
        }
    }
    out.into_iter()
        .filter(|(k, f)| doc.region_fills().get(k) != f.as_ref())
        .collect()
}

/// The colour of the old face the piece `faces` overlaps most.
fn most(
    faces: &[&Region],
    back: &Back,
    votes: &[(&Region, Option<RegionFill>)],
) -> Option<RegionFill> {
    let mut tally = vec![0_u32; votes.len()];
    let mut count = |p: Vec2| {
        let was = back.at(p);
        if let Some(i) = votes.iter().position(|(r, _)| r.contains(was)) {
            tally[i] += 1;
        }
    };
    for f in faces {
        let Some(b) = f.outer.bbox() else { continue };
        for x in 0..SAMPLES {
            for y in 0..SAMPLES {
                let share = |i: u32| (f64::from(i) + 0.5) / f64::from(SAMPLES);
                let p = Vec2::new(
                    b.min.x + (b.max.x - b.min.x) * share(x),
                    b.min.y + (b.max.y - b.min.y) * share(y),
                );
                if f.contains(p) {
                    count(p);
                }
            }
        }
        if let Some(p) = interior_point(f) {
            count(p);
        }
    }
    // Faces of one colour count together.
    let weight = |fill: &Option<RegionFill>| -> u32 {
        votes
            .iter()
            .zip(&tally)
            .filter(|((_, f), _)| f == fill)
            .map(|(_, n)| n)
            .sum()
    };
    votes
        .iter()
        .max_by_key(|(_, f)| weight(f))
        .and_then(|(_, f)| f.clone())
}

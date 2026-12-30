// SPDX-License-Identifier: AGPL-3.0-or-later

//! Fills belong to regions (SPEC §4, §6.3, #451): each closed region (a face
//! from `locus-region`, keyed by its [`RegionKey`]) has its own fill colour
//! and opacity. Strokes always draw above every fill, so a fill can never
//! hide a line. Objects have no fill of their own any more.
//!
//! Files before v19 kept the fill on objects. [`migrate_object_fills`] moves
//! each object fill onto the regions it bounded, giving each region the
//! colour the canvas showed it in (#338).

use crate::document::Document;
use crate::error::DocError;
use crate::ids::EntityId;
use crate::recipe::RecipeKind;
use crate::style::Fill;
use locus_region::RegionKey;
use serde::{Deserialize, Serialize};

/// Most regions one [`Command::SetRegionFill`](crate::Command::SetRegionFill)
/// or one file may fill, and most curves a region key may name.
pub const MAX_REGION_FILLS: usize = 100_000;

/// A region's fill: a colour (or none, remembering the colour last used, as
/// object fills did, #388) and its opacity, `0..=1`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegionFill {
    pub fill: Fill,
    pub opacity: f64,
    /// A gradient instead of the solid colour (#436, format v27). `fill`
    /// stays the solid colour, used when the gradient is turned off, the
    /// same "remember the last choice" as #388. Omitted while `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gradient: Option<Box<crate::gradient::Gradient>>,
    /// Dots instead of the solid colour (#1043, format v60), painted in
    /// `fill`. Never beside a gradient. Omitted while `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub halftone: Option<Box<crate::halftone::Halftone>>,
}

impl RegionFill {
    /// A stored "no fill", which hides one that would be passed on.
    pub(crate) fn unfilled() -> Self {
        Self {
            fill: Fill::None,
            opacity: 1.0,
            gradient: None,
            halftone: None,
        }
    }

    /// A solid, opaque fill.
    #[must_use]
    pub const fn colour(c: [u8; 3]) -> Self {
        Self {
            fill: Fill::Colour(c),
            opacity: 1.0,
            gradient: None,
            halftone: None,
        }
    }

    /// Turn the frame of a **Rotate with shape** gradient or halftone by
    /// `turn(frame_angle, frame_flip)`. Whether there was one.
    pub(crate) fn turn_with_shape(&mut self, turn: impl Fn(&mut f64, &mut bool)) -> bool {
        if let Some(g) = self.gradient.as_deref_mut().filter(|g| g.rotate_with_shape) {
            turn(&mut g.frame_angle, &mut g.frame_flip);
            true
        } else if let Some(h) = self.halftone.as_deref_mut().filter(|h| h.rotate_with_shape) {
            turn(&mut h.frame_angle, &mut h.frame_flip);
            true
        } else {
            false
        }
    }

    /// The colour painted, if any.
    #[must_use]
    pub fn painted(&self) -> Option<[u8; 3]> {
        self.fill.painted()
    }

    /// # Errors
    /// [`DocError::BadValue`] for an opacity outside `0..=1`.
    pub fn validate(&self) -> Result<(), DocError> {
        if !(self.opacity.is_finite() && (0.0..=1.0).contains(&self.opacity)) {
            return Err(DocError::BadValue {
                what: "fill opacity",
                value: self.opacity,
            });
        }
        if let Some(g) = &self.gradient {
            g.validate()?;
        }
        if let Some(h) = &self.halftone {
            if self.gradient.is_some() {
                return Err(DocError::Invalid(
                    "a fill is a gradient or a halftone, not both".to_owned(),
                ));
            }
            h.validate()?;
        }
        Ok(())
    }
}

/// A region key must name at least one curve, and not absurdly many
/// (untrusted files and commands).
pub(crate) fn check_key(k: &RegionKey) -> Result<(), DocError> {
    if k.bounds.is_empty() || k.bounds.len() > MAX_REGION_FILLS {
        return Err(DocError::Invalid("bad region key".to_owned()));
    }
    Ok(())
}

/// A point strictly inside `r` (not on a curve, not in a hole): a little
/// inside the middle of one of its outer edges.
#[must_use]
pub fn interior_point(r: &locus_region::Region) -> Option<locus_geom::Vec2> {
    inside_edges(r).next()
}

/// [`interior_point`] by each outer edge of `r` that has one.
pub(crate) fn inner_points(r: &locus_region::Region) -> Vec<locus_geom::Vec2> {
    inside_edges(r).collect()
}

fn inside_edges(r: &locus_region::Region) -> impl Iterator<Item = locus_geom::Vec2> + '_ {
    let size = r
        .outer
        .bbox()
        .map_or(1.0, |b| (b.max.x - b.min.x).max(b.max.y - b.min.y));
    r.outer.edges.iter().filter_map(move |e| {
        let m = e.seg.at(0.5);
        // The outer loop runs counter-clockwise: the inside is on the left.
        let n = e.seg.tangent(0.5).perp();
        [1e-4, 1e-3, 1e-2]
            .into_iter()
            .map(|k| m + n * (size * k))
            .find(|&p| r.contains(p))
    })
}

/// The fills whose region can never come back (#592): one of the curves in
/// its key is gone for good. Ids are never reused, so nothing else can match
/// the key either. A pattern's suppressed or inactive copies come back under
/// their own ids, so those stay.
pub(crate) fn orphans(doc: &Document) -> Vec<RegionKey> {
    // A boolean's result regions (#602) are keyed by the boolean.
    let here = |b: u64| {
        doc.entity(EntityId::new(b)).is_some()
            || doc.layer(crate::LayerId::new(b)).is_some()
            || doc.boolean(crate::BooleanId::new(b)).is_some()
    };
    let gone: Vec<&RegionKey> = doc
        .region_fills
        .keys()
        .filter(|k| !k.bounds.iter().all(|b| here(*b)))
        .collect();
    if gone.is_empty() {
        return Vec::new();
    }
    let pooled: std::collections::BTreeSet<u64> = doc
        .recipes()
        .values()
        .flat_map(|r| r.pool.iter().flatten())
        .map(|id| id.get())
        .collect();
    gone.into_iter()
        .filter(|k| !k.bounds.iter().all(|b| here(*b) || pooled.contains(b)))
        .cloned()
        .collect()
}

/// Fills to move after an edit changed curves they are keyed by (#515):
/// an offset, pattern or mirror that regenerates gives its region new
/// bounding curves, so its stored key stops matching and, unlike a split
/// (#457, see [`resolve`]), can't be rebuilt from its own curves either.
/// Each such fill moves to the region now at the same place: the innermost
/// region on its layer holding a point inside the region as it was in
/// `before`, unless that region has a stored fill already.
///
/// `changed` are the entities the edit touched; only fills keyed by one of
/// them are looked at, so most edits never build regions here.
pub(crate) fn carry(
    doc: &Document,
    before: &Document,
    changed: &std::collections::BTreeSet<EntityId>,
) -> Vec<(RegionKey, RegionKey)> {
    let touched: Vec<&RegionKey> = doc
        .region_fills
        .keys()
        .filter(|k| {
            k.bounds
                .iter()
                .any(|b| changed.contains(&EntityId::new(*b)))
        })
        .collect();
    if touched.is_empty() {
        return Vec::new();
    }
    let now = crate::regions::regions(doc);
    let live: std::collections::BTreeSet<&RegionKey> = now.iter().map(|r| &r.key).collect();
    let mut taken: std::collections::BTreeSet<RegionKey> =
        doc.region_fills.keys().cloned().collect();
    let mut out = Vec::new();
    for k in touched {
        // Still a region, or still rebuildable from its own curves (a split,
        // whose pieces all keep the fill): nothing to move.
        if live.contains(k) || crate::regions::rebuild(doc, k).is_some() {
            continue;
        }
        // A letter's fill stays with its letter (#538,
        // `text_regions::carry`), even one its path has no room for now.
        if matches!(k.bounds[..], [id] if before.text(EntityId::new(id)).is_some()) {
            continue;
        }
        let Some(old) = crate::regions::rebuild(before, k) else {
            continue;
        };
        let (Some(p), layer) = (interior_point(&old), crate::regions::layer_of(before, &old))
        else {
            continue;
        };
        let target = now
            .iter()
            .filter(|r| crate::regions::layer_of(doc, r) == layer && r.contains(p))
            .min_by(|a, b| a.area().abs().total_cmp(&b.area().abs()));
        if let Some(t) = target
            // A "no fill" is not taken into an area a split fill would
            // paint: what stays empty there is judged by what was (#1050).
            // Carried on, a deleted hole's would blank the ring round it.
            && (doc.region_fills.get(k).is_some_and(|f| f.painted().is_some())
                || !in_split_fill(doc, &live, p))
            && taken.insert(t.key.clone())
        {
            out.push((k.clone(), t.key.clone()));
        }
    }
    out
}

/// Is `p` inside a painted region that the curves no longer make whole?
fn in_split_fill(
    doc: &Document,
    live: &std::collections::BTreeSet<&RegionKey>,
    p: locus_geom::Vec2,
) -> bool {
    doc.region_fills
        .iter()
        .filter(|(k, f)| !live.contains(k) && f.painted().is_some())
        .any(|(k, _)| crate::regions::rebuild(doc, k).is_some_and(|r| r.contains(p)))
}

/// Fills of boolean results whose pieces an edit changed (#602). A result's
/// pieces are keyed `[boolean id]` and numbered by position
/// ([`crate::boolean::result_regions`]), so when an edit adds or removes a
/// piece (a text turned to Cut out leaves the counter inside an "e" as a
/// piece of its own) the numbers shift and the stored fills land on the
/// wrong pieces. Each piece now takes the fill of the piece it lies in
/// before the edit, or failing that the nearest one; pieces that were
/// filled and no longer are lose it. Only results whose piece count
/// changed are looked at: a same-count edit keeps the numbering.
///
/// `before` and `now` are the document's regions before and after the
/// edit. Returns each key whose stored fill must change, with its new fill.
pub(crate) fn carry_results(
    doc: &Document,
    before: &[locus_region::Region],
    now: &[locus_region::Region],
) -> Vec<(RegionKey, Option<RegionFill>)> {
    use locus_region::Region;
    let mut out = Vec::new();
    for (id, b) in doc.booleans() {
        if b.result.is_none() {
            continue;
        }
        let of = |rs: &'_ [Region]| -> Vec<Region> {
            rs.iter()
                .filter(|r| r.key.bounds == [id.get()])
                .cloned()
                .collect()
        };
        let (was, is) = (of(before), of(now));
        // A result that is gone for now keeps its fills for when it is back
        // (an Intersect whose shapes are pulled apart, #708).
        if was.is_empty()
            || is.is_empty()
            || was.len() == is.len()
            || !was.iter().any(|r| doc.region_fills.contains_key(&r.key))
        {
            continue;
        }
        let centre = |r: &Region| {
            r.outer
                .bbox()
                .map(|b| (b.min + b.max) * 0.5)
                .unwrap_or_default()
        };
        let mut want: std::collections::BTreeMap<RegionKey, Option<RegionFill>> =
            was.iter().map(|r| (r.key.clone(), None)).collect();
        for r in &is {
            let inside = interior_point(r).and_then(|p| {
                was.iter()
                    .filter(|w| w.contains(p))
                    .min_by(|a, b| a.area().abs().total_cmp(&b.area().abs()))
            });
            let home = inside.or_else(|| {
                let c = centre(r);
                was.iter()
                    .min_by(|a, b| c.distance(centre(a)).total_cmp(&c.distance(centre(b))))
            });
            let fill = home.and_then(|w| doc.region_fills.get(&w.key).cloned());
            want.insert(r.key.clone(), fill);
        }
        for (k, f) in want {
            if doc.region_fills.get(&k) != f.as_ref() {
                out.push((k, f));
            }
        }
    }
    out
}

/// A filled region that an edit split: its shape now, its layer, its fill
/// and its area.
type Split = (
    locus_region::Region,
    Option<crate::LayerId>,
    RegionFill,
    f64,
);

/// Each region's fill (#457): the one resolver the canvas, the Inspector
/// and export all use, so they can't disagree. A region takes
/// - the fill stored under its own key, if any (a stored "no fill" counts:
///   it hides an inherited fill), else
/// - the fill of a filled region that an edit on the same layer split: the
///   stored key no longer matches any region, so that region is rebuilt
///   from its own curves on the current geometry, and every piece inside it
///   keeps its fill. The innermost such region wins. Else
/// - the fill of the source's region, when it is a copy made by a pattern
///   or mirror, or bounded by an offset, that includes region fills (#536,
///   #563).
///
/// One entry per region, in the order of `regions`.
#[must_use]
pub fn resolve(doc: &Document, regions: &[locus_region::Region]) -> Vec<Option<RegionFill>> {
    let replaced = std::cell::OnceCell::new();
    resolve_from(doc, regions, || {
        replaced.get_or_init(|| crate::boolean::replaced(doc, regions))
    })
}

/// [`resolve`] with [`crate::boolean::replaced`] of the same document and
/// regions already worked out.
#[must_use]
pub fn resolve_with(
    doc: &Document,
    regions: &[locus_region::Region],
    replaced: &crate::boolean::Replaced,
) -> Vec<Option<RegionFill>> {
    resolve_from(doc, regions, || replaced)
}

fn resolve_from<'a>(
    doc: &Document,
    regions: &[locus_region::Region],
    replaced: impl FnOnce() -> &'a crate::boolean::Replaced,
) -> Vec<Option<RegionFill>> {
    // Pieces only matter to fills of faces, not to a joined shape's own.
    let faces = doc
        .region_fills
        .keys()
        .any(|k| crate::boolean::result_of(doc, k).is_none());
    if !faces || doc.booleans().values().all(|b| b.result.is_none()) {
        return resolve_stored(doc, regions);
    }
    let replaced = replaced();
    let mut fills = resolve_stored(doc, regions);
    // A fill the join hid stays hidden: it isn't passed on to a piece.
    let hidden = |k: &RegionKey| {
        k.bounds
            .iter()
            .all(|&b| replaced.sources.contains(&crate::EntityId::new(b)))
    };
    let passed = resolve_without(doc, regions, &hidden);
    let at = |k: &RegionKey| regions.binary_search_by(|r| r.key.cmp(k)).ok();
    for piece in replaced.pieces.list.iter().filter(|p| p.own()) {
        // One colour a piece: one chosen for it, else one it came to by an
        // edit.
        let colour = piece
            .marked
            .iter()
            .find_map(|k| doc.region_fills.get(k).cloned())
            .or_else(|| {
                piece
                    .marked
                    .iter()
                    .filter_map(at)
                    .find_map(|i| passed[i].clone())
            });
        for i in piece.faces.iter().filter_map(at) {
            fills[i].clone_from(&colour);
        }
    }
    fills
}

/// [`resolve`] without what a joined shape changes.
pub(crate) fn resolve_stored(
    doc: &Document,
    regions: &[locus_region::Region],
) -> Vec<Option<RegionFill>> {
    resolve_without(doc, regions, &|_| false)
}

/// [`resolve_stored`], passing nothing on from a split region that `skip`
/// names.
pub(crate) fn resolve_without(
    doc: &Document,
    regions: &[locus_region::Region],
    skip: &dyn Fn(&RegionKey) -> bool,
) -> Vec<Option<RegionFill>> {
    if doc.region_fills.is_empty() {
        return vec![None; regions.len()];
    }
    let live: std::collections::BTreeSet<&RegionKey> = regions.iter().map(|r| &r.key).collect();
    // Filled regions that were split: their shape now, their layer, fill.
    let split: Vec<Split> = doc
        .region_fills
        .iter()
        .filter(|(k, f)| !live.contains(k) && !skip(k) && f.painted().is_some())
        .filter_map(|(k, f)| {
            let r = crate::regions::rebuild(doc, k)?;
            let layer = crate::regions::layer_of(doc, &r);
            let area = r.area().abs();
            Some((r, layer, f.clone(), area))
        })
        .collect();
    let copies = Copies::new(doc, regions);
    regions
        .iter()
        .enumerate()
        .map(|(i, _)| resolve_one(doc, regions, &split, copies.as_ref(), i, 0))
        .collect()
}

/// Patterns of patterns: how many steps from a copy to its source are
/// followed (each goes to an older recipe, so this only bounds the work).
const MAX_COPY_DEPTH: usize = 8;

fn resolve_one(
    doc: &Document,
    regions: &[locus_region::Region],
    split: &[Split],
    copies: Option<&Copies>,
    i: usize,
    depth: usize,
) -> Option<RegionFill> {
    let r = regions.get(i)?;
    if let Some(f) = doc.region_fills.get(&r.key) {
        return Some(f.clone());
    }
    if split.is_empty() && copies.is_none() {
        return None;
    }
    let p = interior_point(r)?;
    if !split.is_empty() {
        let layer = crate::regions::layer_of(doc, r);
        let found = split
            .iter()
            .filter(|(old, l, ..)| *l == layer && old.contains(p))
            .min_by(|a, b| a.3.total_cmp(&b.3));
        if let Some((_, _, f, _)) = found {
            return Some(f.clone());
        }
    }
    let copies = copies.filter(|_| depth < MAX_COPY_DEPTH)?;
    if let Some(from) = copies.offsets.get(&i).filter(|j| **j != i)
        && let Some(f) = resolve_one(doc, regions, split, Some(copies), *from, depth + 1)
    {
        return Some(f);
    }
    // Each copy whose curves bound this region: the source's region at the
    // same place in the source.
    let mut seen: Vec<(usize, usize)> = Vec::new();
    for b in &r.key.bounds {
        let Some(&at) = copies.owner.get(b) else {
            continue;
        };
        if seen.contains(&at) {
            continue;
        }
        seen.push(at);
        let pattern = &copies.patterns[at.0];
        let Some(xf) = pattern.slots.get(at.1) else {
            continue;
        };
        let home = xf.undo(p);
        let found = pattern
            .regions
            .iter()
            .filter(|(j, _)| *j != i && regions[*j].contains(home))
            .min_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((j, _)) = found
            && let Some(mut f) = resolve_one(doc, regions, split, Some(copies), *j, depth + 1)
        {
            // A gradient that turns with its shape turns with the copy.
            f.turn_with_shape(|angle, flip| xf.turn(angle, flip));
            return Some(f);
        }
    }
    None
}

/// The recipes that include region fills (#536, #563).
struct Copies {
    patterns: Vec<CopyFills>,
    /// Which pattern and copy made each curve.
    owner: std::collections::HashMap<u64, (usize, usize)>,
    /// Offsets: the region each bounds, and the one its source bounds.
    offsets: std::collections::HashMap<usize, usize>,
}

struct CopyFills {
    slots: Vec<crate::recipe::Xf>,
    /// The regions the source's curves bound, and their areas.
    regions: Vec<(usize, f64)>,
}

impl Copies {
    fn new(doc: &Document, regions: &[locus_region::Region]) -> Option<Self> {
        let mut out = Self {
            patterns: Vec::new(),
            owner: std::collections::HashMap::new(),
            offsets: std::collections::HashMap::new(),
        };
        for r in doc.recipes().values() {
            if !r.include_fill || r.feature_suppressed {
                continue;
            }
            let slots = match r.kind {
                RecipeKind::Mirror { .. } => {
                    crate::recipe::transform(doc, &r.kind, 0).map(|x| vec![x])
                }
                RecipeKind::Offset { .. } => {
                    out.offsets.extend(offset_regions(doc, r, regions));
                    continue;
                }
                _ if r.kind.is_pattern() => crate::recipe::slots(doc, &r.kind, &r.sources),
                _ => continue,
            };
            let Ok(slots) = slots else {
                continue;
            };
            let sources = crate::recipe::copied(doc, &r.kind, &r.sources);
            let of_source: Vec<(usize, f64)> = regions
                .iter()
                .enumerate()
                .filter(|(_, g)| {
                    let mut b = g.key.bounds.iter();
                    b.any(|b| sources.contains(&EntityId::new(*b)))
                })
                .map(|(i, g)| (i, g.area().abs()))
                .collect();
            if of_source.is_empty() {
                continue;
            }
            let n = out.patterns.len();
            for k in (0..r.pool.len()).filter(|k| r.is_live(*k)) {
                for id in &r.pool[k] {
                    out.owner.insert(id.get(), (n, k));
                }
            }
            out.patterns.push(CopyFills {
                slots,
                regions: of_source,
            });
        }
        (!out.patterns.is_empty() || !out.offsets.is_empty()).then_some(out)
    }
}

/// The region offset `r`'s curves bound, and the one its source's bound, for
/// a closed chain of curves: an outward offset's is the band round the
/// source (its hole is the source), an inward one's the area inside.
fn offset_regions(
    doc: &Document,
    r: &crate::recipe::Recipe,
    regions: &[locus_region::Region],
) -> Vec<(usize, usize)> {
    let curve = |id: &EntityId| {
        doc.entity(*id)
            .is_some_and(|e| !matches!(e.geom, crate::entity::Geom::Point { .. }))
    };
    let set = |ids: Vec<EntityId>| -> std::collections::BTreeSet<u64> {
        ids.into_iter().map(|e| e.get()).collect()
    };
    let made = set(r.instances().filter(curve).collect());
    let source = set(r.sources.iter().copied().filter(curve).collect());
    let bounded = |by: &std::collections::BTreeSet<u64>| -> Vec<usize> {
        regions
            .iter()
            .enumerate()
            .filter(|(_, g)| g.key.bounds.iter().all(|b| by.contains(b)))
            .map(|(i, _)| i)
            .collect()
    };
    // A source that bounds several regions (a text's letters) has no one
    // fill to give.
    // A joined shape's offset takes the fill of the shape itself (#939).
    let from = match r.kind {
        RecipeKind::Offset { of: Some(of), .. } => regions
            .iter()
            .enumerate()
            .filter(|(_, g)| crate::boolean::result_of(doc, &g.key) == Some(of))
            .map(|(i, _)| i)
            .collect(),
        _ => bounded(&source),
    };
    let [from] = from[..] else {
        return Vec::new();
    };
    bounded(&made).into_iter().map(|i| (i, from)).collect()
}

/// The fills that regions bounded by `r`'s copies take from its source
/// (#536), to store when the copies become ordinary geometry.
pub(crate) fn taken_by_copies(
    doc: &Document,
    r: &crate::recipe::Recipe,
) -> Vec<(RegionKey, RegionFill)> {
    if !r.include_fill || doc.region_fills.is_empty() {
        return Vec::new();
    }
    let made: std::collections::BTreeSet<u64> = r.instances().map(|e| e.get()).collect();
    let regions = crate::regions::regions(doc);
    let fills = resolve(doc, &regions);
    regions
        .into_iter()
        .zip(fills)
        .filter(|(g, _)| g.key.bounds.iter().any(|b| made.contains(b)))
        .filter(|(g, _)| !doc.region_fills.contains_key(&g.key))
        .filter_map(|(g, f)| Some((g.key, f?)))
        .collect()
}

/// Format v20 and before built regions across layers, so a stored key could
/// name a face cut by another layer's shape (#457). Each such key (for
/// fills and boolean recipes) moves to the per-layer region holding the
/// same place: a point inside the old face, on the layer of its outline.
/// Keys that already match, or whose region is gone, stay as they are.
pub(crate) fn migrate_region_keys(doc: &mut Document) {
    let old = crate::regions::regions_across_layers(doc);
    let new = crate::regions::regions(doc);
    let rekey = |k: &RegionKey| -> RegionKey {
        if new.binary_search_by(|r| r.key.cmp(k)).is_ok() {
            return k.clone();
        }
        let Some(face) = old.iter().find(|r| r.key == *k) else {
            return k.clone();
        };
        let (Some(p), layer) = (interior_point(face), crate::regions::layer_of(doc, face)) else {
            return k.clone();
        };
        new.iter()
            .filter(|r| crate::regions::layer_of(doc, r) == layer && r.contains(p))
            .min_by(|a, b| a.area().abs().total_cmp(&b.area().abs()))
            .map_or_else(|| k.clone(), |r| r.key.clone())
    };
    let mut fills = std::collections::BTreeMap::new();
    for (k, f) in &doc.region_fills {
        fills.entry(rekey(k)).or_insert(f.clone());
    }
    let booleans: Vec<_> = doc
        .booleans
        .iter()
        .map(|(id, b)| {
            let mut b = b.clone();
            b.targets = b.targets.iter().map(&rekey).collect();
            b.tools = b.tools.iter().map(&rekey).collect();
            (*id, b)
        })
        .collect();
    doc.region_fills = fills;
    doc.booleans = booleans.into_iter().collect();
}

/// Move every object fill (format v18 and before) onto the regions it
/// bounded, then clear the object fills. A region gets the fill of the first
/// filled curve on its outer boundary, at that object's opacity: exactly
/// what the canvas showed since #338, so holes stay open and an inner shape
/// keeps its own fill.
pub(crate) fn migrate_object_fills(doc: &mut Document) {
    let mut fills = std::collections::BTreeMap::new();
    for r in crate::regions::regions(doc) {
        let fill = r.outer.edges.iter().find_map(|e| {
            let s = doc.entity(EntityId::new(e.source))?.style.clone();
            s.fill.painted().map(|c| RegionFill {
                fill: Fill::Colour(c),
                opacity: s.opacity.clamp(0.0, 1.0),
                gradient: None,
                halftone: None,
            })
        });
        if let Some(f) = fill {
            fills.insert(r.key, f);
        }
    }
    let ids: Vec<EntityId> = doc
        .entities
        .iter()
        .filter(|(_, e)| e.style.fill != Fill::None)
        .map(|(id, _)| id)
        .collect();
    for id in ids {
        if let Some(e) = doc.entities.get_mut(id) {
            e.style.fill = Fill::None;
        }
    }
    doc.region_fills = fills;
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod pattern_tests {
    use super::*;
    use crate::command::Command;
    use crate::gradient::Gradient;
    use crate::recipe::{Axis, LinearDir, RecipeKind};
    use crate::solve::Sketcher;
    use crate::testutil::{line, pt};
    use crate::{RecipeId, Style, StylePatch};

    const RED: [u8; 3] = [200, 0, 0];

    /// A 4 × 2 rectangle at (10, 0), and a point at the origin.
    fn rect() -> (Sketcher, Vec<EntityId>, EntityId) {
        let mut d = Document::new();
        let o = pt(&mut d, 0.0, 0.0);
        let p = [
            pt(&mut d, 10.0, 0.0),
            pt(&mut d, 14.0, 0.0),
            pt(&mut d, 14.0, 2.0),
            pt(&mut d, 10.0, 2.0),
        ];
        let l = (0..4).map(|i| line(&mut d, p[i], p[(i + 1) % 4])).collect();
        (Sketcher::new(d), l, o)
    }

    fn linear(count: &str, spacing: &str) -> RecipeKind {
        RecipeKind::Linear {
            dir1: LinearDir {
                axis: Axis::Y,
                count: count.to_owned(),
                spacing: spacing.to_owned(),
                symmetric: false,
            },
            dir2: None,
        }
    }

    fn circular(centre: EntityId) -> RecipeKind {
        RecipeKind::Circular {
            centre,
            count: "4".to_owned(),
            angle: "360".to_owned(),
            symmetric: false,
            rotate: true,
        }
    }

    fn add(sk: &mut Sketcher, kind: RecipeKind, sources: &[EntityId]) -> RecipeId {
        sk.apply(&Command::AddRecipe {
            kind,
            sources: sources.to_vec(),
        })
        .unwrap()
        .recipes[0]
    }

    fn include(sk: &mut Sketcher, id: RecipeId, fill: bool, style: bool) {
        sk.apply(&Command::SetRecipeInclude { id, fill, style })
            .unwrap();
    }

    fn fill_source(sk: &mut Sketcher, l: &[EntityId], fill: Option<RegionFill>) {
        let key = RegionKey {
            bounds: l.iter().map(|e| e.get()).collect(),
            index: 0,
        };
        assert!(sk.regions().iter().any(|r| r.key == key));
        sk.apply(&Command::SetRegionFill {
            regions: vec![key],
            fill,
        })
        .unwrap();
    }

    fn painted(sk: &Sketcher) -> Vec<[u8; 3]> {
        let f = sk.region_fills().iter().flatten();
        f.filter_map(RegionFill::painted).collect()
    }

    /// #536: copies take the source's fill while Include region fill is on,
    /// follow a later change and a new count, and a copy's own fill wins.
    #[test]
    fn copies_follow_the_sources_fill() {
        let (mut sk, l, o) = rect();
        for kind in [linear("4", "5"), circular(o)] {
            let id = add(&mut sk, kind.clone(), &l);
            fill_source(&mut sk, &l, Some(RegionFill::colour(RED)));
            assert_eq!(sk.regions().len(), 4);
            assert_eq!(painted(&sk), [RED], "off: the source only");
            include(&mut sk, id, true, true);
            assert_eq!(painted(&sk), [RED; 4]);
            assert_eq!(sk.document().region_fills().len(), 1, "nothing stored");
            let mut half = RegionFill::colour([0, 0, 9]);
            half.opacity = 0.5;
            fill_source(&mut sk, &l, Some(half));
            assert_eq!(painted(&sk), [[0, 0, 9]; 4], "follows");
            assert!(
                sk.region_fills()
                    .iter()
                    .flatten()
                    .all(|f| (f.opacity - 0.5).abs() < 1e-12)
            );
            // Saved and loaded, it is the same.
            let text = crate::file::save(sk.document()).unwrap();
            let back = Sketcher::new(crate::file::load(&text).unwrap());
            assert_eq!(painted(&back), [[0, 0, 9]; 4]);
            // A copy's own fill (or no fill) wins; removing it follows again.
            let copy = sk
                .regions()
                .iter()
                .map(|r| r.key.clone())
                .find(|k| k.bounds != l.iter().map(|e| e.get()).collect::<Vec<_>>())
                .unwrap();
            let set = |sk: &mut Sketcher, fill| {
                sk.apply(&Command::SetRegionFill {
                    regions: vec![copy.clone()],
                    fill,
                })
                .unwrap();
            };
            set(
                &mut sk,
                Some(RegionFill {
                    fill: Fill::None,
                    opacity: 1.0,
                    gradient: None,
                    halftone: None,
                }),
            );
            assert_eq!(painted(&sk).len(), 3);
            set(&mut sk, None);
            assert_eq!(painted(&sk).len(), 4);
            include(&mut sk, id, false, true);
            assert_eq!(painted(&sk).len(), 1);
            sk.undo().unwrap();
            assert_eq!(painted(&sk).len(), 4, "one undo step");
            if matches!(kind, RecipeKind::Linear { .. }) {
                sk.apply(&Command::EditRecipe {
                    id,
                    kind: linear("7", "5"),
                })
                .unwrap();
                assert_eq!(painted(&sk).len(), 7, "new copies too");
            }
            sk.apply(&Command::RemoveRecipe { id }).unwrap();
            assert_eq!(painted(&sk).len(), 1);
        }
    }

    /// A Rotate with shape gradient turns with circular copies; a
    /// page-aligned one doesn't.
    #[test]
    fn gradients_turn_with_circular_copies() {
        for turn in [true, false] {
            let (mut sk, l, o) = rect();
            let id = add(&mut sk, circular(o), &l);
            include(&mut sk, id, true, true);
            let mut g = Gradient::linear_from(RED);
            g.rotate_with_shape = turn;
            let mut f = RegionFill::colour(RED);
            f.gradient = Some(Box::new(g));
            fill_source(&mut sk, &l, Some(f));
            let mut angles: Vec<i64> = sk
                .region_fills()
                .iter()
                .flatten()
                .map(|f| {
                    f.gradient
                        .as_ref()
                        .unwrap()
                        .frame_angle
                        .to_degrees()
                        .round() as i64
                })
                .map(|a| a.rem_euclid(360))
                .collect();
            angles.sort_unstable();
            let want = if turn { [0, 90, 180, 270] } else { [0; 4] };
            assert_eq!(angles, want);
        }
    }

    /// Copies that overlap (so their regions are bounded by curves of both)
    /// still take the fill inside each copy, and nothing outside.
    #[test]
    fn overlapping_copies_take_the_fill_inside_each() {
        let (mut sk, l, _) = rect();
        fill_source(&mut sk, &l, Some(RegionFill::colour(RED)));
        let id = add(&mut sk, linear("3", "1.5"), &l);
        include(&mut sk, id, true, true);
        // Three 4 × 2 rectangles 1.5 apart: 4 × 5 of filled area in all.
        let area: f64 = sk
            .regions()
            .iter()
            .zip(sk.region_fills())
            .filter(|(_, f)| f.as_ref().is_some_and(|f| f.painted().is_some()))
            .map(|(r, _)| r.area().abs())
            .sum();
        assert!((area - 20.0).abs() < 1e-6, "{area}");
    }

    /// Exploding keeps the fills the copies showed, as their own.
    #[test]
    fn exploding_keeps_the_fills() {
        let (mut sk, l, _) = rect();
        let id = add(&mut sk, linear("3", "5"), &l);
        include(&mut sk, id, true, true);
        fill_source(&mut sk, &l, Some(RegionFill::colour(RED)));
        sk.apply(&Command::ExplodeRecipe { id }).unwrap();
        assert_eq!(painted(&sk), [RED; 3]);
        fill_source(&mut sk, &l, None);
        assert_eq!(painted(&sk), [RED; 2], "their own now");
    }

    /// A pattern of a pattern's copies: the fill comes from the first source.
    #[test]
    fn patterns_of_patterns_follow() {
        let (mut sk, l, _) = rect();
        let a = add(&mut sk, linear("2", "5"), &l);
        include(&mut sk, a, true, true);
        fill_source(&mut sk, &l, Some(RegionFill::colour(RED)));
        let copies: Vec<EntityId> = sk
            .document()
            .recipe(a)
            .unwrap()
            .instances()
            .filter(|e| sk.document().line(*e).is_some())
            .collect();
        let b = add(&mut sk, linear("2", "40"), &copies);
        include(&mut sk, b, true, true);
        assert_eq!(painted(&sk), [RED; 3]);
    }

    /// #536: Include style on follows the source (as patterns always did);
    /// off gives copies the default style, and new ones too.
    #[test]
    fn copies_follow_the_sources_style_or_not() {
        let (mut sk, l, _) = rect();
        let wide = |sk: &mut Sketcher, w: f64| {
            sk.apply(&Command::SetStyle {
                entities: l.clone(),
                patch: StylePatch {
                    width: Some(w),
                    ..StylePatch::default()
                },
            })
            .unwrap();
        };
        wide(&mut sk, 2.0);
        let id = add(&mut sk, linear("3", "5"), &l);
        let widths = |sk: &Sketcher| -> Vec<f64> {
            let d = sk.document();
            let mut w: Vec<f64> = d
                .recipe(id)
                .unwrap()
                .instances()
                .filter(|e| d.line(*e).is_some())
                .map(|e| d.entity(e).unwrap().style.width)
                .collect();
            w.dedup();
            w
        };
        assert_eq!(widths(&sk), [2.0]);
        wide(&mut sk, 3.0);
        assert_eq!(widths(&sk), [3.0], "follows");
        include(&mut sk, id, false, false);
        let plain = Style::default().width;
        assert_eq!(widths(&sk), [plain]);
        wide(&mut sk, 4.0);
        assert_eq!(widths(&sk), [plain], "no longer follows");
        sk.apply(&Command::EditRecipe {
            id,
            kind: linear("5", "5"),
        })
        .unwrap();
        assert_eq!(widths(&sk), [plain], "new copies too");
        include(&mut sk, id, false, true);
        assert_eq!(widths(&sk), [4.0], "takes the source's again");
        sk.undo().unwrap();
        assert_eq!(widths(&sk), [plain], "one undo step");
    }

    fn mirror(sk: &mut Sketcher) -> RecipeKind {
        let mut add = |geom| {
            sk.apply(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: true,
                geom,
                style: Default::default(),
            })
            .unwrap()
            .entities[0]
        };
        let mut at = |x, y| {
            add(crate::entity::Geom::Point {
                pos: locus_geom::Vec2::new(x, y),
            })
        };
        let (start, end) = (at(0.0, -30.0), at(0.0, 30.0));
        let axis = add(crate::entity::Geom::Line { start, end });
        RecipeKind::Mirror { axis }
    }

    fn offset(distance: f64) -> RecipeKind {
        RecipeKind::Offset {
            distance,
            sharp: true,
            expr: None,
            of: None,
        }
    }

    /// #563: a mirror's copy takes the fill and follows it; a Rotate with
    /// shape gradient flips with it, and paints mirrored colours.
    #[test]
    fn mirrors_include_the_fill() {
        for follow in [true, false] {
            let (mut sk, l, _) = rect();
            let kind = mirror(&mut sk);
            let id = add(&mut sk, kind, &l);
            let mut g = Gradient::linear_from(RED);
            g.rotate_with_shape = follow;
            g.to = locus_geom::Vec2::new(0.7, 0.9);
            let mut f = RegionFill::colour(RED);
            f.gradient = Some(Box::new(g));
            fill_source(&mut sk, &l, Some(f));
            assert_eq!(painted(&sk).len(), 1, "off: the source only");
            include(&mut sk, id, true, true);
            assert_eq!(painted(&sk).len(), 2);
            let colour = |x: f64, y: f64| {
                let p = locus_geom::Vec2::new(x, y);
                let i = sk.regions().iter().position(|r| r.contains(p)).unwrap();
                let g = sk.region_fills()[i].clone().unwrap().gradient.unwrap();
                let fr = crate::gradient::region_frame(&sk.regions()[i], &g).unwrap();
                crate::gradient::paint_at(&g, &fr, 1.0, p).0
            };
            let same = [(11.0, 0.3), (13.5, 1.7), (12.0, 1.0)]
                .iter()
                .all(|(x, y)| {
                    let (a, b) = (colour(*x, *y), colour(-x, *y));
                    (0..3).all(|i| (a[i] - b[i]).abs() < 1e-6)
                });
            assert_eq!(same, follow, "mirrored only when it follows the shape");
        }
    }

    /// #563: an outward offset's band and an inward one's inside take the
    /// source's fill; its own fill wins, also when the distance changes.
    #[test]
    fn offsets_include_the_fill() {
        for d in [1.0, -0.5] {
            let (mut sk, l, _) = rect();
            let id = add(&mut sk, offset(d), &l);
            fill_source(&mut sk, &l, Some(RegionFill::colour(RED)));
            assert_eq!(painted(&sk), [RED]);
            include(&mut sk, id, true, false);
            assert_eq!(painted(&sk), [RED; 2], "{d}");
            sk.apply(&Command::EditRecipe {
                id,
                kind: offset(d * 1.5),
            })
            .unwrap();
            assert_eq!(painted(&sk), [RED; 2]);
            // Its own fill, kept as the distance changes (#515).
            let own = sk
                .regions()
                .iter()
                .map(|r| r.key.clone())
                .find(|k| k.bounds != l.iter().map(|e| e.get()).collect::<Vec<_>>())
                .unwrap();
            sk.apply(&Command::SetRegionFill {
                regions: vec![own],
                fill: Some(RegionFill::colour([0, 0, 9])),
            })
            .unwrap();
            sk.apply(&Command::EditRecipe {
                id,
                kind: offset(d),
            })
            .unwrap();
            let mut p = painted(&sk);
            p.sort_unstable();
            assert_eq!(p, [[0, 0, 9], RED]);
            include(&mut sk, id, false, false);
            assert_eq!(painted(&sk).len(), 2, "its own stays");
        }
    }

    /// #563: styles on a mirror and an offset. An offset from an older file
    /// keeps going its own way until the option is set.
    #[test]
    fn mirrors_and_offsets_include_the_style() {
        let wide = |sk: &mut Sketcher, l: &[EntityId], w: f64| {
            sk.apply(&Command::SetStyle {
                entities: l.to_vec(),
                patch: StylePatch {
                    width: Some(w),
                    ..StylePatch::default()
                },
            })
            .unwrap();
        };
        let widths = |sk: &Sketcher, id: RecipeId| -> Vec<f64> {
            let d = sk.document();
            let mut w: Vec<f64> = d
                .recipe(id)
                .unwrap()
                .instances()
                .filter(|e| d.line(*e).is_some() || d.arc(*e).is_some())
                .map(|e| d.entity(e).unwrap().style.width)
                .collect();
            w.dedup();
            w
        };
        let plain = Style::default().width;
        for mirrored in [true, false] {
            let (mut sk, l, _) = rect();
            wide(&mut sk, &l, 2.0);
            let kind = if mirrored {
                mirror(&mut sk)
            } else {
                offset(1.0)
            };
            let id = add(&mut sk, kind, &l);
            assert_eq!(widths(&sk, id), [2.0]);
            wide(&mut sk, &l, 3.0);
            let was = if mirrored { 3.0 } else { 2.0 };
            assert_eq!(widths(&sk, id), [was], "as before #563");
            include(&mut sk, id, true, mirrored);
            assert_eq!(widths(&sk, id), [was], "the fill alone changes no style");
            if !mirrored {
                include(&mut sk, id, false, true);
                assert_eq!(widths(&sk, id), [3.0], "takes it");
            }
            wide(&mut sk, &l, 4.0);
            assert_eq!(widths(&sk, id), [4.0], "follows");
            include(&mut sk, id, false, false);
            assert_eq!(widths(&sk, id), [plain]);
            wide(&mut sk, &l, 5.0);
            assert_eq!(widths(&sk, id), [plain]);
            let text = crate::file::save(sk.document()).unwrap();
            let mut back = Sketcher::new(crate::file::load(&text).unwrap());
            if mirrored {
                for suppressed in [true, false] {
                    back.apply(&Command::SetRecipeSuppressed { id, suppressed })
                        .unwrap();
                }
            } else {
                // Rounder corners make new curves.
                back.apply(&Command::EditRecipe {
                    id,
                    kind: RecipeKind::Offset {
                        distance: 1.0,
                        sharp: false,
                        expr: None,
                        of: None,
                    },
                })
                .unwrap();
            }
            assert_eq!(widths(&back, id), [plain], "new ones too");
            sk.undo().unwrap();
            sk.undo().unwrap();
            assert_eq!(widths(&sk, id), [4.0], "one undo step");
        }
    }

    #[test]
    fn exploding_a_mirror_keeps_its_fill() {
        let (mut sk, l, _) = rect();
        let kind = mirror(&mut sk);
        let id = add(&mut sk, kind, &l);
        include(&mut sk, id, true, true);
        fill_source(&mut sk, &l, Some(RegionFill::colour(RED)));
        sk.apply(&Command::ExplodeRecipe { id }).unwrap();
        assert_eq!(painted(&sk), [RED; 2]);
    }
}

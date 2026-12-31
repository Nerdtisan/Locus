// SPDX-License-Identifier: AGPL-3.0-or-later

//! Lowering the document to region detection (SPEC §6.3, #121). Regions are
//! derived data: never stored, recomputed after each solve.
//!
//! Regions are **per layer** (#457): each layer's faces come from that
//! layer's curves alone, because layers are separate machine operations. A
//! shape on another layer never splits, fills or hides a region; overlaps
//! within one layer still make separate regions (#451). Region keys name
//! entities, which belong to one layer, so keys never collide.

use crate::document::Document;
use crate::entity::Geom;
use locus_geom::{Arc, Cubic, EXPORT_TOL, Line, Piece, SOLVER_TOL, Vec2};
use locus_region::{Curve, Kept, Region, Shape};

/// What a [`crate::Sketcher`] keeps between edits so regions are rebuilt
/// only where something changed:
/// - each Bézier's arc chain, by entity, with the curve it was fitted to
///   (#505): fitting arcs within `EXPORT_TOL` was the costly part. A curve
///   that has only moved since is given the same arcs, moved (#991);
/// - each layer's regions with the curves they came from (#512): a layer
///   whose curves are unchanged (a restyle, an edit on another layer)
///   keeps its regions without running detection.
#[derive(Debug, Default, Clone)]
pub struct RegionCache {
    /// Leave short ends open, as files before v58 were saved (#1010).
    unjoined: bool,
    beziers: std::collections::HashMap<u64, (Cubic, Vec<Shape>)>,
    /// The chains of the Béziers dropped by the last step that dropped any,
    /// so that undoing it fits nothing again (#991). Never more than that
    /// one step's.
    gone: std::collections::HashMap<u64, (Cubic, Vec<Shape>)>,
    /// The Béziers last given as moved chains, which a fresh analysis
    /// matches within rounding and not to the bit.
    shifted: std::collections::HashSet<u64>,
    layers: std::collections::HashMap<crate::LayerId, (Vec<Curve>, Vec<Region>)>,
    texts: crate::text_regions::TextCache,
    /// Layers cut by others (#459): the curves together, the layer's own,
    /// and the pieces.
    cut: std::collections::HashMap<crate::LayerId, CutLayer>,
    /// What a layer's regions need to be searched again only around an
    /// edit (#811, ADR 0025).
    kept: std::collections::HashMap<crate::LayerId, Kept>,
    /// Keep that, and search so. Off, every changed layer is searched in
    /// full by `detect`: exports and everything else that asks
    /// [`regions`] afresh.
    keep: bool,
    /// Layers to search in full next time, after they were found wrong.
    distrusted: std::collections::HashSet<crate::LayerId>,
    /// What the picks of each joined shape make, from the last search, for
    /// the same refresh to take (#883).
    pub(crate) unions: std::collections::BTreeMap<crate::BooleanId, locus_region::Area>,
    /// How often kept regions differed from a full search.
    pub(crate) mismatches: u64,
    /// The layers searched for regions so far, for tests.
    #[cfg(test)]
    pub(crate) searched: Vec<crate::LayerId>,
    /// How many of those were searched only around an edit.
    #[cfg(test)]
    pub(crate) added: u64,
}

impl RegionCache {
    /// For a search that joins no short ends.
    pub(crate) fn unjoined() -> Self {
        Self {
            unjoined: true,
            ..Self::default()
        }
    }

    /// Runs `f` with these arc chains to hand, so that what it asks for is
    /// not fitted again (#883).
    pub(crate) fn lending<T>(&mut self, f: impl FnOnce() -> T) -> T {
        let before = LENT.replace(Some(std::mem::take(&mut self.beziers)));
        let out = f();
        self.beziers = LENT.replace(before).unwrap_or_default();
        out
    }

    /// A cache for a search that joins short ends, with these Béziers' arcs.
    pub(crate) fn arcs_only(&self) -> Self {
        Self {
            beziers: self.beziers.clone(),
            ..Self::default()
        }
    }
}

/// The curves of a cut layer and its cutters together, the layer's own, and
/// the pieces. Both lists matter: moving a curve from the layer to a cutter
/// leaves them together as they were.
type CutLayer = (Vec<Curve>, Vec<Curve>, Vec<Region>);

/// Debug builds compare layers of up to this many curves with a full search.
const CHECKED_IN_DEBUG: usize = 20_000;

impl RegionCache {
    /// A cache that is used edit after edit, and so keeps what it needs to
    /// search only around one.
    pub(crate) fn keeping() -> Self {
        Self {
            keep: true,
            ..Self::default()
        }
    }

    /// The regions of `layer`'s `curves`, searched only around what was
    /// changed since `old` when that is enough (#811).
    fn search(
        &mut self,
        layer: crate::LayerId,
        old: Option<(Vec<Curve>, Vec<Region>)>,
        curves: &[Curve],
    ) -> Vec<Region> {
        let kept = self.kept.remove(&layer);
        if !self.keep || self.distrusted.remove(&layer) {
            return locus_region::detect(curves);
        }
        let around = match (kept, old) {
            (Some(k), Some((was, rs))) => k.update(&was, rs, curves),
            _ => None,
        };
        #[cfg(test)]
        {
            self.added += u64::from(around.is_some());
        }
        let (regions, kept) = around.unwrap_or_else(|| Kept::search(curves));
        // Debug builds hold every search to the full one, up to a size that
        // stays quick there. A difference is counted, never a panic, and the
        // full search is used (ADR 0025).
        if cfg!(debug_assertions) && curves.len() <= CHECKED_IN_DEBUG {
            let full = locus_region::detect(curves);
            if full != regions {
                self.mismatches += 1;
                return full;
            }
        }
        self.kept.insert(layer, kept);
        regions
    }

    /// `full` is a full search of the document the kept regions are of, and
    /// `ours` what was kept. Where they differ, count it and search the
    /// layers concerned in full next time. True when they differ.
    pub(crate) fn check(&mut self, doc: &Document, ours: &[Region], full: &[Region]) -> bool {
        if ours == full || (!self.shifted.is_empty() && same_within_rounding(ours, full)) {
            return false;
        }
        self.mismatches += 1;
        // Moved chains are fitted afresh, in case one of them is why.
        for key in std::mem::take(&mut self.shifted) {
            self.beziers.remove(&key);
        }
        let by_key = |rs: &'_ [Region]| {
            rs.iter()
                .map(|r| (r.key.clone(), r.clone()))
                .collect::<std::collections::HashMap<_, _>>()
        };
        let (a, b) = (by_key(ours), by_key(full));
        let mut wrong: std::collections::HashSet<crate::LayerId> = ours
            .iter()
            .filter(|r| b.get(&r.key) != Some(*r))
            .chain(full.iter().filter(|r| a.get(&r.key) != Some(*r)))
            .filter_map(|r| layer_of(doc, r))
            .collect();
        // The same regions in another order, or ones no layer is known
        // for: distrust them all.
        if wrong.is_empty() {
            wrong.extend(self.layers.keys().copied());
        }
        for layer in wrong {
            self.kept.remove(&layer);
            self.layers.remove(&layer);
            self.cut.remove(&layer);
            self.distrusted.insert(layer);
        }
        true
    }

    /// Whether a layer waits to be searched in full again.
    pub(crate) fn distrusts_any(&self) -> bool {
        !self.distrusted.is_empty()
    }

    /// The curves the regions were last built from, so nothing need fit a
    /// Bézier's arcs again.
    pub(crate) fn curves(&self) -> impl Iterator<Item = Curve> + '_ {
        self.layers.values().flat_map(|(c, _)| c.iter().copied())
    }
}

/// The curves regions are built from: lines, circles, arcs and Béziers (as arcs) that are not
/// construction geometry and sit on a visible layer (hiding a layer hides
/// its regions too).
#[must_use]
pub fn region_curves(doc: &Document) -> Vec<Curve> {
    region_curves_with(doc, &mut RegionCache::default())
}

/// [`region_curves`], reusing (and refreshing) `cache` for Béziers.
pub fn region_curves_with(doc: &Document, cache: &mut RegionCache) -> Vec<Curve> {
    let mut known = Vec::new();
    let mut out = curves_where(doc, cache, &mut known, true, |_| true);
    if !cache.unjoined {
        crate::end_gaps::close(doc, &mut out, &known, true);
    }
    out
}

/// The [`region_curves`] of the entities `ids` alone.
pub(crate) fn region_curves_of(
    doc: &Document,
    ids: &std::collections::BTreeSet<u64>,
) -> Vec<Curve> {
    let mut out = curves_as_drawn(doc, ids);
    crate::end_gaps::close(doc, &mut out, &[], true);
    out
}

/// Béziers' arc chains by entity, each with the curve it was fitted to.
type Fits = std::collections::HashMap<u64, (Cubic, Vec<Shape>)>;

thread_local! {
    /// The arc chains of the search in hand, for what asks for some curves'
    /// shapes while it works (#883).
    static LENT: std::cell::RefCell<Option<Fits>> = const { std::cell::RefCell::new(None) };
}

/// The chain `fits` has for curve `c` of entity `key`, as the area search
/// gives it: its own, or one moved with it (#991).
fn lent(key: u64, c: &Cubic) -> Option<Vec<Shape>> {
    LENT.with_borrow(|fits| {
        let (fit, shapes) = fits.as_ref()?.get(&key)?;
        if fit == c {
            return Some(shapes.clone());
        }
        translation(fit, c)?;
        let by = c.p0 - fit.p0;
        Some(shapes.iter().map(|&s| shifted(s, fit, c, by)).collect())
    })
}

/// [`region_curves_of`] without the pieces that join ends to Béziers (#1010):
/// only what is drawn.
pub(crate) fn curves_as_drawn(doc: &Document, ids: &std::collections::BTreeSet<u64>) -> Vec<Curve> {
    if ids.is_empty() {
        return Vec::new();
    }
    let want = |id| ids.contains(&id);
    curves_where(
        doc,
        &mut RegionCache::default(),
        &mut Vec::new(),
        true,
        want,
    )
}

/// [`region_curves_of`] hidden layers included: for what is said about a
/// drawing, never for what is drawn or exported (#1063).
pub(crate) fn curves_hidden_too(
    doc: &Document,
    ids: &std::collections::BTreeSet<u64>,
) -> Vec<Curve> {
    let want = |id| ids.contains(&id);
    let cache = &mut RegionCache::default();
    let mut out = curves_where(doc, cache, &mut Vec::new(), false, want);
    crate::end_gaps::close(doc, &mut out, &[], true);
    out
}

fn curves_where(
    doc: &Document,
    cache: &mut RegionCache,
    known: &mut Vec<crate::end_gaps::Known>,
    shown_only: bool,
    want: impl Fn(u64) -> bool,
) -> Vec<Curve> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (id, e) in doc.entities().iter() {
        if !want(id.get())
            || e.construction
            || (shown_only && !doc.layer(e.layer).is_some_and(|l| l.visible))
        {
            continue;
        }
        let key = id.get();
        let shapes: Vec<Shape> = match e.geom {
            // Text outlines aren't curves here: they export as paths (SPEC
            // §9), and letters' regions are made apart (#538).
            Geom::Point { .. } | Geom::Text { .. } => Vec::new(),
            Geom::Line { .. } => doc.line(id).map(Shape::Line).into_iter().collect(),
            Geom::Circle { .. } => doc.circle(id).map(Shape::Circle).into_iter().collect(),
            Geom::Arc { .. } => doc.arc(id).map(Shape::Arc).into_iter().collect(),
            // Region detection is exact for lines and arcs only (ADR 0008),
            // so a Bézier enters as its arc chain within the export
            // tolerance; every piece carries the Bézier's key.
            Geom::Bezier { .. } => {
                let Some(c) = doc.cubic(id) else {
                    continue;
                };
                seen.insert(key);
                known.push(crate::end_gaps::Known {
                    key,
                    layer: e.layer.get(),
                    curve: c,
                });
                if let Some(chain) = cache.gone.remove(&key) {
                    cache.beziers.entry(key).or_insert(chain);
                }
                if let Some(shapes) = lent(key, &c) {
                    out.extend(shapes.into_iter().map(|shape| Curve { key, shape }));
                    continue;
                }
                match cache.beziers.get(&key) {
                    // A Bézier that has not changed: its arc chain is copied
                    // straight into the result, with no list made of it first.
                    Some((fit, shapes)) if *fit == c => {
                        cache.shifted.remove(&key);
                        out.extend(shapes.iter().map(|&shape| Curve { key, shape }));
                        continue;
                    }
                    // One that has only moved takes its chain with it. The
                    // shift is always from the fit, so it cannot drift.
                    Some((fit, shapes)) if translation(fit, &c).is_some() => {
                        let by = c.p0 - fit.p0;
                        cache.shifted.insert(key);
                        out.extend(shapes.iter().map(|&shape| Curve {
                            key,
                            shape: shifted(shape, fit, &c, by),
                        }));
                        continue;
                    }
                    _ => {
                        cache.shifted.remove(&key);
                        #[cfg(test)]
                        fits::COUNT.with(|n| n.set(n.get() + 1));
                        let shapes: Vec<Shape> = c
                            .to_pieces(EXPORT_TOL)
                            .into_iter()
                            .map(|p| match p {
                                Piece::Line(l) => Shape::Line(l),
                                Piece::Arc(a) => Shape::Arc(a),
                            })
                            .collect();
                        cache.beziers.insert(key, (c, shapes.clone()));
                        shapes
                    }
                }
            }
        };
        out.extend(shapes.into_iter().map(|shape| Curve { key, shape }));
    }
    // Set aside Béziers that are gone, hidden or construction now.
    let gone: std::collections::HashMap<_, _> =
        cache.beziers.extract_if(|k, _| !seen.contains(k)).collect();
    if !gone.is_empty() {
        cache.shifted.retain(|k| seen.contains(k));
        cache.gone = gone;
    }
    out
}

/// How far `to` is from `from`, when it is that curve moved and nothing else.
fn translation(from: &Cubic, to: &Cubic) -> Option<Vec2> {
    let by = to.p0 - from.p0;
    [(from.c0, to.c0), (from.c1, to.c1), (from.p1, to.p1)]
        .into_iter()
        .all(|(a, b)| (b - a - by).length() <= SOLVER_TOL)
        .then_some(by)
}

/// A piece of `from`'s chain moved with the curve to `to`. The chain's two
/// ends land exactly on the curve's, where lines may join it.
fn shifted(shape: Shape, from: &Cubic, to: &Cubic, by: Vec2) -> Shape {
    let at = |p: Vec2| {
        if p == from.p0 {
            to.p0
        } else if p == from.p1 {
            to.p1
        } else {
            p + by
        }
    };
    match shape {
        Shape::Line(l) => Shape::Line(Line::new(at(l.a), at(l.b))),
        Shape::Arc(a) => Shape::Arc(Arc::new(a.center + by, at(a.start), at(a.end))),
        // A chain has no circles.
        circle @ Shape::Circle(_) => circle,
    }
}

/// The same regions in the same order, with areas equal but for rounding.
fn same_within_rounding(a: &[Region], b: &[Region]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            a.key == b.key
                && a.holes.len() == b.holes.len()
                && (a.area() - b.area()).abs() <= SOLVER_TOL * (1.0 + a.area().abs())
        })
}

/// How many Béziers this thread has turned into arc chains, for the tests
/// that pin what gets fitted.
#[cfg(test)]
pub(crate) mod fits {
    thread_local! {
        pub(crate) static COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// Layers searched for regions, by any cache.
        pub(crate) static SEARCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
}

/// Every closed region of the document, layer by layer, and the letters of
/// texts that make regions (#538), sorted by key.
#[must_use]
pub fn regions(doc: &Document) -> Vec<Region> {
    regions_with(doc, &mut RegionCache::default())
}

/// [`regions`], reusing `cache`: Béziers' arc chains (#505) and the regions
/// of layers whose curves are unchanged (#512).
pub fn regions_with(doc: &Document, cache: &mut RegionCache) -> Vec<Region> {
    regions_following(doc, &crate::follow::Outlines::of(doc), cache)
}

/// [`regions_with`] for a caller that has the followed outlines built already.
pub(crate) fn regions_following(
    doc: &Document,
    outlines: &crate::follow::Outlines,
    cache: &mut RegionCache,
) -> Vec<Region> {
    let mut by_layer: std::collections::BTreeMap<crate::LayerId, Vec<Curve>> =
        std::collections::BTreeMap::new();
    for c in region_curves_with(doc, cache) {
        if let Some(e) = doc.entity(crate::EntityId::new(c.key)) {
            by_layer.entry(e.layer).or_default().push(c);
        }
    }
    let mut layers = std::collections::HashMap::with_capacity(by_layer.len());
    let mut out: Vec<Region> = Vec::new();
    for (layer, curves) in by_layer {
        let rs = match cache.layers.remove(&layer) {
            Some((was, rs)) if was == curves => rs,
            old => {
                #[cfg(test)]
                cache.searched.push(layer);
                #[cfg(test)]
                fits::SEARCHES.with(|n| n.set(n.get() + 1));
                cache.search(layer, old, &curves)
            }
        };
        layers.insert(layer, (curves, rs));
    }
    let mut cut = std::collections::HashMap::new();
    for (layer, (own, rs)) in &layers {
        // Layers whose curves cut this one's (#459). Hidden layers don't:
        // hiding a layer hides its regions too.
        let mut curves = own.clone();
        let n = curves.len();
        for other in doc.cutters(*layer) {
            curves.extend(layers.get(&other).into_iter().flat_map(|(c, _)| c.clone()));
        }
        if curves.len() == n {
            out.extend(rs.iter().cloned());
            continue;
        }
        curves.sort_by_key(|c| c.key);
        crate::end_gaps::close(doc, &mut curves, &[], false);
        let pieces = match cache.cut.remove(layer) {
            Some((was, was_own, p)) if was == curves && was_own == *own => p,
            _ => cut_pieces(doc, *layer, &curves, rs),
        };
        out.extend(pieces.iter().cloned());
        cut.insert(*layer, (curves, own.clone(), pieces));
    }
    cache.cut = cut;
    cache.kept.retain(|l, _| layers.contains_key(l));
    // Layers with no curves now are forgotten.
    cache.layers = layers;
    crate::text_regions::add(doc, &mut cache.texts, &mut out);
    out.sort_by(|a, b| a.key.cmp(&b.key));
    // Booleans' results are regions too (#602), so fills, export and every
    // other reader of regions see them without asking.
    cache.unions = cache.lending(|| crate::boolean::add_results(doc, outlines, &mut out));
    out
}

/// The regions of `curves` alone, divided between layers as
/// [`regions`] divides them: faces only, no letters and no booleans. For a
/// look at part of a drawing (#1050).
pub(crate) fn regions_among(doc: &Document, curves: Vec<Curve>) -> Vec<Region> {
    let mut layers: std::collections::BTreeMap<crate::LayerId, Vec<Curve>> =
        std::collections::BTreeMap::new();
    for c in curves {
        if let Some(e) = doc.entity(crate::EntityId::new(c.key)) {
            layers.entry(e.layer).or_default().push(c);
        }
    }
    let mut out = Vec::new();
    for (layer, own) in &layers {
        let rs = locus_region::detect(own);
        let mut curves = own.clone();
        for other in doc.cutters(*layer) {
            curves.extend(layers.get(&other).into_iter().flatten().cloned());
        }
        if curves.len() == own.len() {
            out.extend(rs);
            continue;
        }
        curves.sort_by_key(|c| c.key);
        crate::end_gaps::close(doc, &mut curves, &[], false);
        out.extend(cut_pieces(doc, *layer, &curves, &rs));
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
    out
}

/// `layer`'s regions `own`, divided by every curve in `curves` (its own and
/// its cutters'): the faces that lie inside its own regions.
fn cut_pieces(
    doc: &Document,
    layer: crate::LayerId,
    curves: &[Curve],
    own: &[Region],
) -> Vec<Region> {
    locus_region::detect(curves)
        .into_iter()
        .filter(|r| {
            crate::region_fill::interior_point(r).is_some_and(|p| own.iter().any(|o| o.contains(p)))
        })
        .map(|r| Region {
            key: crate::layer_links::tag(doc, r.key, layer),
            ..r
        })
        .collect()
}

/// The regions as they were built before #457: every layer's curves
/// together. Only the v21 migration uses it, to find what an older key
/// meant.
pub(crate) fn regions_across_layers(doc: &Document) -> Vec<Region> {
    locus_region::detect(&region_curves(doc))
}

/// The layer a region belongs to: a boolean's result's is its first
/// target's (#602); else the one its key names (a piece cut by another
/// layer, #459), else that of its outline's curves.
#[must_use]
pub fn layer_of(doc: &Document, r: &Region) -> Option<crate::LayerId> {
    if crate::boolean::result_of(doc, &r.key).is_some() {
        return key_layer(doc, &r.key);
    }
    if let Some(l) = crate::layer_links::tagged_layer(doc, &r.key) {
        return Some(l);
    }
    let e = r.outer.edges.first()?;
    doc.entity(crate::EntityId::new(e.source)).map(|e| e.layer)
}

/// The layer of the region `key` names, from the key alone: a result's is
/// its boolean's first target's (#602), followed through chains of results.
#[must_use]
pub fn key_layer(doc: &Document, key: &locus_region::RegionKey) -> Option<crate::LayerId> {
    let mut key = key;
    // Each step goes to another boolean; cycles are refused, this only
    // bounds the work on a hostile document.
    for _ in 0..=doc.booleans().len() {
        let Some(b) = crate::boolean::result_of(doc, key).and_then(|id| doc.boolean(id)) else {
            if let Some(l) = crate::layer_links::tagged_layer(doc, key) {
                return Some(l);
            }
            return key
                .bounds
                .iter()
                .find_map(|b| doc.entity(crate::EntityId::new(*b)))
                .map(|e| e.layer);
        };
        key = b.targets.first()?;
    }
    None
}

/// The order fills are painted in: by layer, bottom first, and within a
/// layer the faces that show over a joined shape (#870) after it, and
/// letters (#538) over the shapes' regions, which they may lie on.
#[must_use]
pub fn paint_order(doc: &Document, regions: &[Region]) -> Vec<usize> {
    let replaced = if doc.booleans().values().any(|b| b.result.is_some()) {
        crate::boolean::replaced(doc, regions)
    } else {
        crate::boolean::Replaced::default()
    };
    paint_order_with(doc, regions, &replaced)
}

/// [`paint_order`] with [`crate::boolean::replaced`] of the same document and
/// regions already worked out.
#[must_use]
pub fn paint_order_with(
    doc: &Document,
    regions: &[Region],
    replaced: &crate::boolean::Replaced,
) -> Vec<usize> {
    let shown: std::collections::BTreeSet<&locus_region::RegionKey> = replaced
        .pieces
        .list
        .iter()
        .filter(|p| p.own())
        .flat_map(|p| &p.faces)
        .collect();
    let rank: std::collections::HashMap<crate::LayerId, usize> = doc
        .layer_order()
        .into_iter()
        .enumerate()
        .map(|(i, l)| (l, i))
        .collect();
    let mut order: Vec<usize> = (0..regions.len()).collect();
    order.sort_by_key(|i| {
        let r = &regions[*i];
        (
            layer_of(doc, r).and_then(|l| rank.get(&l).copied()),
            crate::text_regions::is_text(doc, r),
            shown.contains(&r.key),
        )
    });
    order
}

/// The region `key` on the current geometry, built from its own curves
/// alone: what a filled region looks like now, even after other curves on
/// its layer split it (#457).
pub(crate) fn rebuild(doc: &Document, key: &locus_region::RegionKey) -> Option<Region> {
    if let [id] = key.bounds[..]
        && doc.text(crate::EntityId::new(id)).is_some()
    {
        let of_text = crate::text_regions::of(doc, crate::EntityId::new(id));
        return of_text.into_iter().find(|r| r.key == *key);
    }
    let ids: std::collections::BTreeSet<u64> = key.bounds.iter().copied().collect();
    // Only the key's curves are built: every stored fill whose region was
    // split comes here on every edit, and fitting each Bézier of a traced
    // drawing to find a few of them took a second (#811).
    rebuild_from(doc, key, region_curves_of(doc, &ids))
}

/// [`rebuild`]'s face of `curves`, the curves `key` names.
fn rebuild_from(
    doc: &Document,
    key: &locus_region::RegionKey,
    curves: Vec<Curve>,
) -> Option<Region> {
    if curves.is_empty() {
        return None;
    }
    let tag = crate::layer_links::tagged_layer(doc, key);
    // A piece of a layer that isn't cut any more is gone (#459).
    if let Some(l) = tag
        && !curves.iter().all(|c| {
            doc.entity(crate::EntityId::new(c.key))
                .is_some_and(|e| e.layer == l || doc.cutters(l).contains(&e.layer))
        })
    {
        return None;
    }
    locus_region::detect(&curves)
        .into_iter()
        .map(|r| match tag {
            Some(l) => Region {
                key: crate::layer_links::tag(doc, r.key, l),
                ..r
            },
            None => r,
        })
        .find(|r| r.key == *key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{line, pt};

    fn rect(doc: &mut Document) -> Vec<crate::EntityId> {
        let p = [
            pt(doc, 0.0, 0.0),
            pt(doc, 4.0, 0.0),
            pt(doc, 4.0, 2.0),
            pt(doc, 0.0, 2.0),
        ];
        (0..4).map(|i| line(doc, p[i], p[(i + 1) % 4])).collect()
    }

    #[test]
    fn closed_geometry_makes_a_region_keyed_by_its_entities() {
        let mut doc = Document::new();
        let ls = rect(&mut doc);
        let rs = regions(&doc);
        assert_eq!(rs.len(), 1);
        assert_eq!(
            rs[0].key.bounds,
            ls.iter().map(|l| l.get()).collect::<Vec<_>>()
        );
        assert!((rs[0].area() - 8.0).abs() < 1e-9);
    }

    #[test]
    fn construction_and_hidden_geometry_make_no_regions() {
        let mut doc = Document::new();
        let ls = rect(&mut doc);
        if let Some(e) = doc.entities.get_mut(ls[0]) {
            e.construction = true;
        }
        assert!(regions(&doc).is_empty());
        if let Some(e) = doc.entities.get_mut(ls[0]) {
            e.construction = false;
        }
        if let Some(l) = doc.layers.get_mut(&Document::default_layer()) {
            l.visible = false;
        }
        assert!(regions(&doc).is_empty());
    }

    /// A Bézier arch closed by a line is a region whose area matches the
    /// analytic value (3300 mm²) to within the arc approximation.
    #[test]
    fn a_bezier_and_a_line_enclose_a_region() {
        use crate::testutil::{add, pt};
        let mut doc = Document::new();
        let p = [
            pt(&mut doc, 0.0, 0.0),
            pt(&mut doc, 0.0, 55.0),
            pt(&mut doc, 100.0, 55.0),
            pt(&mut doc, 100.0, 0.0),
        ];
        let bez = add(
            &mut doc,
            Geom::Bezier {
                start: p[0],
                start_ctrl: p[1],
                end_ctrl: p[2],
                end: p[3],
            },
        );
        let base = line(&mut doc, p[3], p[0]);
        let rs = regions(&doc);
        assert_eq!(rs.len(), 1);
        assert!((rs[0].area() - 3300.0).abs() < 0.5, "{}", rs[0].area());
        assert_eq!(rs[0].key.bounds, vec![bez.get(), base.get()]);
    }

    /// The Bézier cache a `Sketcher` keeps (#505) gives the same regions as
    /// building afresh, after an edit moves a control point and after the
    /// Bézier is deleted, and forgets curves that are gone.
    #[test]
    fn cached_bezier_pieces_follow_edits() {
        use crate::testutil::{add, pt};
        use crate::{Command, Editor};
        let mut doc = Document::new();
        let p = [
            pt(&mut doc, 0.0, 0.0),
            pt(&mut doc, 0.0, 55.0),
            pt(&mut doc, 100.0, 55.0),
            pt(&mut doc, 100.0, 0.0),
        ];
        let bez = add(
            &mut doc,
            Geom::Bezier {
                start: p[0],
                start_ctrl: p[1],
                end_ctrl: p[2],
                end: p[3],
            },
        );
        line(&mut doc, p[3], p[0]);
        let mut cache = RegionCache::default();
        assert_eq!(regions_with(&doc, &mut cache), regions(&doc));
        assert_eq!(cache.beziers.len(), 1);
        let mut ed = Editor::new(doc);
        ed.apply(&Command::ModifyEntity {
            id: p[1],
            geom: Geom::Point {
                pos: locus_geom::Vec2::new(0.0, 90.0),
            },
        })
        .unwrap();
        let moved = regions_with(ed.document(), &mut cache);
        assert_eq!(moved, regions(ed.document()));
        assert!(moved[0].area() > 3300.0 + 100.0, "{}", moved[0].area());
        ed.apply(&Command::DeleteEntity { id: bez }).unwrap();
        assert!(regions_with(ed.document(), &mut cache).is_empty());
        assert!(cache.beziers.is_empty());
        // The layer keeps its line, so it stays cached, with no regions.
        assert!(cache.layers.values().all(|(_, rs)| rs.is_empty()));
    }

    /// The per-layer cache (#512): a style change leaves the layer's
    /// curves as they were, so its regions are reused, and equal a fresh
    /// build; moving a corner rebuilds them.
    #[test]
    fn unchanged_layers_keep_their_regions() {
        use crate::{Command, Editor};
        let mut doc = Document::new();
        let lines = rect(&mut doc);
        let mut cache = RegionCache::default();
        let first = regions_with(&doc, &mut cache);
        let mut ed = Editor::new(doc);
        ed.apply(&Command::SetStyle {
            entities: vec![lines[0]],
            patch: crate::style::StylePatch {
                width: Some(0.7),
                ..Default::default()
            },
        })
        .unwrap();
        let (was, _) = cache.layers.values().next().cloned().unwrap();
        assert_eq!(regions_with(ed.document(), &mut cache), first);
        assert_eq!(cache.layers.values().next().unwrap().0, was);
        let corner = match ed.document().entity(lines[0]).unwrap().geom {
            Geom::Line { start, .. } => start,
            _ => unreachable!(),
        };
        ed.apply(&Command::ModifyEntity {
            id: corner,
            geom: Geom::Point {
                pos: locus_geom::Vec2::new(-1.0, -1.0),
            },
        })
        .unwrap();
        let moved = regions_with(ed.document(), &mut cache);
        assert_eq!(moved, regions(ed.document()));
        assert_ne!(moved, first);
    }
}

/// Moved and restored curves keep their fitted arcs (#991).
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod moved_chain_tests {
    use super::*;
    use crate::testutil::{add, line, pt};
    use crate::{Command, Editor, EntityId};

    /// Three arches, each closed by its own line, and one long line that
    /// cuts across wherever they are moved to. Returns each arch and its
    /// points.
    fn arches() -> (Editor, Vec<(EntityId, [EntityId; 4])>) {
        let mut doc = Document::new();
        let mut all = Vec::new();
        for i in 0..3 {
            let x = f64::from(i) * 40.0;
            let p = [
                pt(&mut doc, x, 0.0),
                pt(&mut doc, x + 3.0, 25.0),
                pt(&mut doc, x + 27.0, 31.0),
                pt(&mut doc, x + 30.0, 0.0),
            ];
            let arch = add(
                &mut doc,
                Geom::Bezier {
                    start: p[0],
                    start_ctrl: p[1],
                    end_ctrl: p[2],
                    end: p[3],
                },
            );
            line(&mut doc, p[3], p[0]);
            all.push((arch, p));
        }
        let a = pt(&mut doc, -30.0, 9.0);
        let b = pt(&mut doc, 150.0, 13.0);
        line(&mut doc, a, b);
        (Editor::new(doc), all)
    }

    /// A move, as one step per point.
    fn move_by(ed: &mut Editor, points: &[EntityId; 4], by: Vec2) {
        for &id in points {
            let Some(Geom::Point { pos }) = ed.document().entity(id).map(|e| e.geom.clone()) else {
                unreachable!()
            };
            ed.apply(&Command::ModifyEntity {
                id,
                geom: Geom::Point { pos: pos + by },
            })
            .unwrap();
        }
    }

    fn fitted() -> usize {
        fits::COUNT.with(std::cell::Cell::get)
    }

    /// Random moves, undos and redos: the kept cache fits nothing again and
    /// finds what a fresh analysis finds, and the export's check agrees.
    #[test]
    fn moved_curves_give_the_regions_a_fresh_analysis_does() {
        let (mut ed, arches) = arches();
        let mut cache = RegionCache::default();
        let first = regions_with(ed.document(), &mut cache);
        assert!(first.len() > 3, "the long line cuts the arches");
        let mut x = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as f64 / (1u64 << 53) as f64
        };
        let (mut moves, mut done, mut undone) = (0, 0, 0);
        for _ in 0..120 {
            match (next() * 6.0) as u32 {
                0 if done > 0 => {
                    for _ in 0..4 {
                        ed.undo().unwrap();
                    }
                    (done, undone) = (done - 1, undone + 1);
                }
                1 if undone > 0 => {
                    for _ in 0..4 {
                        ed.redo().unwrap();
                    }
                    (done, undone) = (done + 1, undone - 1);
                }
                _ => {
                    let i = ((next() * 3.0) as usize).min(2);
                    move_by(
                        &mut ed,
                        &arches[i].1,
                        Vec2::new(next() * 6.0 - 3.0, next() * 6.0 - 3.0),
                    );
                    (moves, done, undone) = (moves + 1, done + 1, 0);
                }
            }
            let before = fitted();
            let got = regions_with(ed.document(), &mut cache);
            assert_eq!(fitted(), before, "a move fits nothing");
            let want = regions(ed.document());
            assert!(same_within_rounding(&got, &want), "{got:?} {want:?}");
            assert!(!cache.check(ed.document(), &got, &want));
        }
        assert!(moves > 40);
        assert_eq!(cache.mismatches, 0);
    }

    /// Moved there and back many times, a curve has the very arcs it was
    /// first fitted with.
    #[test]
    fn repeated_moves_do_not_drift() {
        let (mut ed, arches) = arches();
        let mut cache = RegionCache::default();
        regions_with(ed.document(), &mut cache);
        let first = cache.curves().count();
        let was = regions(ed.document());
        for _ in 0..200 {
            move_by(&mut ed, &arches[0].1, Vec2::new(0.1, 0.7));
            regions_with(ed.document(), &mut cache);
        }
        for _ in 0..800 {
            ed.undo().unwrap();
            regions_with(ed.document(), &mut cache);
        }
        assert_eq!(regions_with(ed.document(), &mut cache), was);
        assert_eq!(cache.curves().count(), first);
    }

    /// Undoing a deletion fits nothing again, and only the last step that
    /// dropped curves is kept.
    #[test]
    fn a_deleted_curve_comes_back_without_being_fitted() {
        let (mut ed, arches) = arches();
        let mut cache = RegionCache::default();
        let first = regions_with(ed.document(), &mut cache);
        for (i, arch) in arches.iter().enumerate().take(2) {
            ed.apply(&Command::DeleteEntity { id: arch.0 }).unwrap();
            regions_with(ed.document(), &mut cache);
            assert_eq!(cache.gone.len(), 1, "after deletion {i}");
        }
        let before = fitted();
        ed.undo().unwrap();
        regions_with(ed.document(), &mut cache);
        assert_eq!(fitted(), before);
        ed.undo().unwrap();
        // The older one was let go.
        assert_eq!(regions_with(ed.document(), &mut cache), first);
        assert_eq!(fitted(), before + 1);
    }
}

/// [`rebuild`] builds the curves its key names and no others (#811).
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod rebuild_tests {
    use super::*;
    use crate::command::Command;
    use crate::entity::Geom;
    use crate::operation::Operation;
    use crate::solve::Sketcher;
    use crate::{EntityId, LayerId, RegionLinks};
    use locus_geom::Vec2;
    use locus_region::RegionKey;

    const L1: LayerId = Document::default_layer();

    fn add(sk: &mut Sketcher, layer: LayerId, geom: Geom) -> EntityId {
        sk.apply(&Command::AddEntity {
            layer,
            construction: false,
            geom,
            style: Default::default(),
        })
        .unwrap()
        .entities[0]
    }

    fn point(sk: &mut Sketcher, layer: LayerId, x: f64, y: f64) -> EntityId {
        add(
            sk,
            layer,
            Geom::Point {
                pos: Vec2::new(x, y),
            },
        )
    }

    fn line(sk: &mut Sketcher, layer: LayerId, a: (f64, f64), b: (f64, f64)) {
        let start = point(sk, layer, a.0, a.1);
        let end = point(sk, layer, b.0, b.1);
        add(sk, layer, Geom::Line { start, end });
    }

    /// A square `size` wide at `(x, y)`; `curved` makes its top a Bézier.
    fn square(sk: &mut Sketcher, layer: LayerId, (x, y): (f64, f64), size: f64, curved: bool) {
        let p = [(x, y), (x + size, y), (x + size, y + size), (x, y + size)]
            .map(|(x, y)| point(sk, layer, x, y));
        for i in 0..4 {
            let (start, end) = (p[i], p[(i + 1) % 4]);
            let geom = if curved && i == 2 {
                let up = y + size * 1.3;
                Geom::Bezier {
                    start,
                    start_ctrl: point(sk, layer, x + size * 0.7, up),
                    end_ctrl: point(sk, layer, x + size * 0.3, up),
                    end,
                }
            } else {
                Geom::Line { start, end }
            };
            add(sk, layer, geom);
        }
    }

    fn keys(sk: &Sketcher) -> Vec<RegionKey> {
        sk.regions().iter().map(|r| r.key.clone()).collect()
    }

    /// The face as it was found before #811: from every curve of the
    /// drawing, the key's kept.
    fn from_the_whole_drawing(doc: &Document, key: &RegionKey) -> Option<Region> {
        let mut curves = region_curves(doc);
        curves.retain(|c| key.bounds.contains(&c.key));
        rebuild_from(doc, key, curves)
    }

    /// Every key gives the face it gave before; the number of them that are
    /// no longer regions, but are still found.
    fn same_as_before(sk: &Sketcher, keys_to_try: &[RegionKey]) -> usize {
        let doc = sk.document();
        let live = keys(sk);
        keys_to_try
            .iter()
            .filter(|k| {
                let now = rebuild(doc, k);
                let was = from_the_whole_drawing(doc, k);
                assert_eq!(format!("{now:?}"), format!("{was:?}"), "{k:?}");
                now.is_some() && !live.contains(k)
            })
            .count()
    }

    #[test]
    fn a_split_region_is_rebuilt_as_before() {
        let mut sk = Sketcher::new(Document::new());
        square(&mut sk, L1, (0.0, 0.0), 10.0, true);
        square(&mut sk, L1, (30.0, 0.0), 10.0, true);
        let before = keys(&sk);
        line(&mut sk, L1, (-2.0, 5.0), (12.0, 5.0));
        assert_eq!(same_as_before(&sk, &before), 1);
        same_as_before(&sk, &keys(&sk));
    }

    #[test]
    fn a_holed_region_is_rebuilt_as_before() {
        let mut sk = Sketcher::new(Document::new());
        square(&mut sk, L1, (0.0, 0.0), 20.0, true);
        square(&mut sk, L1, (5.0, 5.0), 4.0, true);
        square(&mut sk, L1, (40.0, 0.0), 10.0, true);
        let before = keys(&sk);
        assert!(sk.regions().iter().any(|r| !r.holes.is_empty()));
        line(&mut sk, L1, (-2.0, 15.0), (22.0, 15.0));
        assert_eq!(same_as_before(&sk, &before), 1);
        same_as_before(&sk, &keys(&sk));
    }

    #[test]
    fn a_cut_layers_piece_is_rebuilt_as_before() {
        let mut sk = Sketcher::new(Document::new());
        let two = sk
            .apply(&Command::AddLayer {
                name: "Two".to_owned(),
                colour: [0, 0, 0],
                operation: Operation::Draw,
            })
            .unwrap()
            .layers[0];
        square(&mut sk, L1, (0.0, 0.0), 10.0, true);
        square(&mut sk, two, (5.0, 5.0), 10.0, false);
        sk.apply(&Command::SetLayerRegions {
            id: L1,
            links: RegionLinks {
                cut_by: vec![two],
                knockout_by: Vec::new(),
            },
        })
        .unwrap();
        let pieces = keys(&sk);
        line(&mut sk, L1, (-2.0, 2.0), (12.0, 2.0));
        assert!(same_as_before(&sk, &pieces) >= 1);
        same_as_before(&sk, &keys(&sk));
    }

    #[test]
    fn only_the_keys_curves_are_fitted() {
        let mut sk = Sketcher::new(Document::new());
        square(&mut sk, L1, (0.0, 0.0), 10.0, false);
        square(&mut sk, L1, (30.0, 0.0), 10.0, true);
        for x in [60.0, 90.0, 120.0] {
            square(&mut sk, L1, (x, 0.0), 10.0, true);
        }
        let all = keys(&sk);
        let doc = sk.document();
        let fitted = |key: &RegionKey| {
            fits::COUNT.with(|n| n.set(0));
            assert!(rebuild(doc, key).is_some());
            fits::COUNT.with(std::cell::Cell::get)
        };
        let mut counts: Vec<usize> = all.iter().map(fitted).collect();
        counts.sort_unstable();
        // The square of lines fits nothing; each curved one its own top.
        assert_eq!(counts, [0, 1, 1, 1, 1]);
    }
}

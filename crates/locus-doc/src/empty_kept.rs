// SPDX-License-Identifier: AGPL-3.0-or-later

//! What was seen empty stays empty (#1050, SPEC §4). A filled region that is
//! split passes its fill to every piece inside its outline
//! ([`crate::region_fill::resolve`]), and that outline has no holes. So the
//! edit that makes such a piece where nothing was painted stores an ordinary
//! "no fill" for it, in its own undo step. Nothing runs when a file is opened.
//!
//! Only the curves about the split fills are searched, never the whole
//! drawing, so that a brush stroke doesn't wait for its regions (#795).

use std::collections::BTreeSet;

use locus_geom::Aabb;
use locus_region::{Curve, Region, RegionKey, Shape};

use crate::command::Patch;
use crate::document::Document;
use crate::region_fill::{RegionFill, inner_points, resolve};
use crate::regions::{RegionCache, layer_of, rebuild, region_curves_with, regions_among};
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
pub(crate) fn kept_empty(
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
    let filled: Vec<Filled> = doc
        .region_fills
        .iter()
        .filter(|(k, f)| {
            // A joined shape's and a letter's fills are not split this way.
            f.painted().is_some()
                && crate::boolean::result_of(doc, k).is_none()
                && !matches!(k.bounds[..], [id] if doc.text(EntityId::new(id)).is_some())
        })
        .filter_map(|(k, _)| {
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
    let about = |doc: &Document, curves: Vec<Curve>| -> Vec<(Curve, Option<LayerId>)> {
        curves
            .into_iter()
            .filter(|c| {
                let b = bbox(c);
                filled.iter().any(|f| near(b, f.around))
            })
            .map(|c| {
                let layer = doc.entity(EntityId::new(c.key)).map(|e| e.layer);
                (c, layer)
            })
            .collect()
    };
    let now = about(doc, now);

    // The drawing as it was: taken back, read and put on again.
    for p in step.iter().rev() {
        p.set(doc, false);
    }
    let was = region_curves_with(doc, cache);
    let was = about(doc, was);
    let layers = step
        .iter()
        .any(|p| matches!(p, Patch::Layer { .. } | Patch::LayersInteract { .. }));
    let before = (layers || was != now).then(|| {
        let regions = regions_among(doc, was.into_iter().map(|c| c.0).collect());
        let fills = resolve(doc, &regions);
        // Read now: the edit may delete the curves that say a layer.
        let layers: Vec<_> = regions.iter().map(|r| layer_of(doc, r)).collect();
        (regions, fills, layers)
    });
    for p in step {
        p.set(doc, true);
    }
    let Some((before, painted, layers)) = before else {
        return Vec::new();
    };

    let after = regions_among(doc, now.into_iter().map(|c| c.0).collect());
    let live: BTreeSet<&RegionKey> = after.iter().map(|r| &r.key).collect();
    let split: Vec<&Filled> = filled.iter().filter(|f| !live.contains(&f.key)).collect();
    if split.is_empty() {
        return Vec::new();
    }
    let had: BTreeSet<&RegionKey> = before.iter().map(|r| &r.key).collect();
    let fills = resolve(doc, &after);
    after
        .iter()
        .zip(&fills)
        .filter(|(r, fill)| {
            fill.as_ref().is_some_and(|f| f.painted().is_some())
                && !had.contains(&r.key)
                && !doc.region_fills.contains_key(&r.key)
        })
        .filter(|(r, _)| {
            let layer = layer_of(doc, r);
            // Every side of it was empty. One point would not do: a hole
            // broken open makes one piece of the hole and what was round it.
            let points = inner_points(r);
            !points.is_empty()
                && points.iter().all(|&p| {
                    split
                        .iter()
                        .any(|f| f.layer == layer && f.outline.contains(p))
                        && before
                            .iter()
                            .zip(&painted)
                            .zip(&layers)
                            .find(|((b, _), l)| **l == layer && b.contains(p))
                            .is_some_and(|((_, f), _)| {
                                f.as_ref().is_none_or(|f| f.painted().is_none())
                            })
                })
        })
        .map(|(r, _)| (r.key.clone(), RegionFill::unfilled()))
        .collect()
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

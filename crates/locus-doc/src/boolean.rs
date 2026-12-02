// SPDX-License-Identifier: AGPL-3.0-or-later

//! Non-destructive boolean recipes (SPEC §6.3, #123): an operation over
//! source regions, referenced by their [`RegionKey`]s (entity IDs), stored in
//! the document and recomputed after each solve with the exact ADR 0008
//! engine. The result is derived data, never stored.
//!
//! A recipe with a [`BooleanResult`] (#602, format v43) makes its result a
//! real shape: one region per outer loop, keyed `bounds: [boolean id]`, with
//! its own fill and outline style, and its sources stop being painted or
//! exported ([`replaced`]). Without one (every file before v43) the result
//! is only an overlay and the sources export as they are.

use crate::document::Document;
use crate::error::DocError;
use crate::ids::{BooleanId, EntityId};
use crate::style::Style;
use locus_region::{Area, BoolOp, Loop, Region, RegionKey, boolean};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

/// Upper bound on the source regions of one recipe, against hostile files.
pub const MAX_SOURCES: usize = 10_000;

/// `union(targets) op union(tools)`. A union may leave `tools` empty.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Boolean {
    pub op: BoolOp,
    pub targets: Vec<RegionKey>,
    #[serde(default)]
    pub tools: Vec<RegionKey>,
    /// The result as a real shape (#602). `None` keeps the pre-v43 meaning:
    /// an overlay only, the sources painted and exported as they are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<BooleanResult>,
}

/// How a boolean's result is drawn and exported (#602). Its fill is an
/// ordinary region fill under the result's region keys.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BooleanResult {
    /// The result's outline: stroke, width, pen, line style. Never a fill.
    pub style: Style,
    /// Leave the sources painted and exported too (off by default).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_sources: bool,
}

impl BooleanResult {
    /// # Errors
    /// [`DocError::BadValue`] / [`DocError::Invalid`] for a bad style or a
    /// brush that doesn't exist.
    pub fn validate(&self, doc: &Document) -> Result<(), DocError> {
        self.style.validate()?;
        doc.check_brush_ref(&self.style)
    }
}

/// Why a recipe has no result right now. The recipe itself is kept, so the
/// result comes back if an edit (or undo) restores the sources.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BooleanError {
    #[error("{} source region(s) no longer exist", .0.len())]
    MissingRegions(Vec<RegionKey>),
}

impl Boolean {
    /// Structural checks, for commands and file loading.
    ///
    /// # Errors
    /// [`DocError::Invalid`] for no targets, a subtract or intersect without
    /// tools, or too many sources.
    pub fn validate(&self) -> Result<(), DocError> {
        if self.targets.is_empty() {
            return Err(DocError::Invalid(
                "a boolean needs at least one target region".to_owned(),
            ));
        }
        if self.op != BoolOp::Union && self.tools.is_empty() {
            return Err(DocError::Invalid(
                "subtract and intersect need at least one tool region".to_owned(),
            ));
        }
        if self.targets.len() + self.tools.len() > MAX_SOURCES {
            return Err(DocError::Invalid(format!(
                "a boolean may use at most {MAX_SOURCES} regions"
            )));
        }
        Ok(())
    }

    /// The result over the current regions (sorted by key, as
    /// [`locus_region::detect`] returns them).
    ///
    /// # Errors
    /// [`BooleanError::MissingRegions`] when a source region is gone.
    pub fn evaluate(&self, regions: &[Region], cut: &[Option<Area>]) -> Result<Area, BooleanError> {
        self.evaluate_by(|k| {
            let i = regions.binary_search_by(|r| r.key.cmp(k)).ok()?;
            // Less the letters cut out of it (#564).
            Some(match cut.get(i) {
                Some(Some(a)) => a.loops.clone(),
                _ => regions[i].to_area().loops,
            })
        })
    }

    /// [`Self::evaluate`], finding each source's loops with `find`.
    fn evaluate_by(
        &self,
        mut find: impl FnMut(&RegionKey) -> Option<Vec<Loop>>,
    ) -> Result<Area, BooleanError> {
        let mut missing = Vec::new();
        let mut gather = |keys: &[RegionKey]| {
            let mut area = Area::default();
            for k in keys {
                match find(k) {
                    Some(loops) => area.loops.extend(loops),
                    None => missing.push(k.clone()),
                }
            }
            area
        };
        // Faces of one sketch never overlap, so each side is simply the set
        // of its faces' loops (shared edges cancel in the engine). A face in
        // both sides is fine: the non-zero rule counts it once per side.
        let (a, b) = (gather(&self.targets), gather(&self.tools));
        if !missing.is_empty() {
            missing.sort();
            missing.dedup();
            return Err(BooleanError::MissingRegions(missing));
        }
        Ok(boolean(&a, &b, self.op))
    }
}

/// The boolean whose result region `key` is (#602), if it is one: result
/// keys name the boolean alone. Booleans and entities share one ID counter,
/// so a curve's key never matches.
#[must_use]
pub fn result_of(doc: &Document, key: &RegionKey) -> Option<BooleanId> {
    match key.bounds[..] {
        [id] => Some(BooleanId::new(id)).filter(|b| doc.boolean(*b).is_some()),
        _ => None,
    }
}

/// The booleans whose result regions `b` takes as sources.
fn uses<'a>(doc: &'a Document, b: &'a Boolean) -> impl Iterator<Item = BooleanId> + 'a {
    b.targets
        .iter()
        .chain(&b.tools)
        .filter_map(move |k| result_of(doc, k))
}

/// Refuses recipe `b` as boolean `id` (to be added or changed) when it would
/// use its own result, directly or through other booleans (#602).
///
/// # Errors
/// [`DocError::Invalid`].
pub(crate) fn check_chain(doc: &Document, id: BooleanId, b: &Boolean) -> Result<(), DocError> {
    let mut stack: Vec<BooleanId> = b
        .targets
        .iter()
        .chain(&b.tools)
        .filter_map(|k| match k.bounds[..] {
            [x] if x == id.get() => Some(id),
            _ => result_of(doc, k),
        })
        .collect();
    let mut seen = BTreeSet::new();
    while let Some(next) = stack.pop() {
        if next == id {
            return Err(DocError::Invalid(
                "a boolean can't use its own result, directly or through another boolean"
                    .to_owned(),
            ));
        }
        if seen.insert(next)
            && let Some(nb) = doc.boolean(next)
        {
            stack.extend(uses(doc, nb));
        }
    }
    Ok(())
}

/// Whole-document check for loading: no boolean uses its own result, and
/// every result's style is valid.
///
/// # Errors
/// [`DocError::Invalid`] or [`DocError::BadValue`].
pub(crate) fn check_all(doc: &Document) -> Result<(), DocError> {
    for (id, b) in doc.booleans() {
        check_chain(doc, *id, b)?;
        if let Some(r) = &b.result {
            r.validate(doc)?;
        }
    }
    Ok(())
}

/// Adds the results of booleans that have one (#602) to `regions` (sorted by
/// key, and kept so). A boolean that uses another's result is evaluated
/// after it; one whose sources are missing, or whose result has no area,
/// adds nothing.
pub(crate) fn add_results(doc: &Document, regions: &mut Vec<Region>) {
    let mut pending: BTreeMap<BooleanId, &Boolean> = doc
        .booleans()
        .iter()
        .filter(|(_, b)| b.result.is_some())
        .map(|(id, b)| (*id, b))
        .collect();
    if pending.is_empty() {
        return;
    }
    // Letters cut out of the sources (#564), as `Sketcher` evaluates them.
    let cut = crate::text_regions::cut_out(doc, regions);
    let base = regions.len();
    let mut added: Vec<Region> = Vec::new();
    loop {
        let ready: Vec<BooleanId> = pending
            .iter()
            .filter(|(_, b)| uses(doc, b).all(|u| !pending.contains_key(&u)))
            .map(|(id, _)| *id)
            .collect();
        if ready.is_empty() {
            // Done, or a cycle (refused by commands and loading anyway).
            break;
        }
        for id in ready {
            let Some(b) = pending.remove(&id) else {
                continue;
            };
            let found = b.evaluate_by(|k| {
                if let Ok(i) = regions.binary_search_by(|r| r.key.cmp(k)) {
                    return Some(match cut.get(i) {
                        Some(Some(a)) => a.loops.clone(),
                        _ => regions[i].to_area().loops,
                    });
                }
                added
                    .iter()
                    .find(|r| r.key == *k)
                    .map(|r| r.to_area().loops)
            });
            if let Ok(area) = found {
                added.extend(result_regions(id, &area));
            }
        }
    }
    debug_assert_eq!(regions.len(), base);
    regions.extend(added);
    regions.sort_by(|a, b| a.key.cmp(&b.key));
}

/// `area` as boolean `id`'s result regions: one per outer loop, with the
/// holes whose nearest enclosing outer loop it is, keyed
/// `bounds: [id], index: n`, numbered left to right then bottom to top.
#[must_use]
pub fn result_regions(id: BooleanId, area: &Area) -> Vec<Region> {
    let (outers, holes): (Vec<&Loop>, Vec<&Loop>) = area.loops.iter().partition(|l| l.area() > 0.0);
    let mut regions: Vec<Region> = outers
        .into_iter()
        .map(|o| Region {
            key: RegionKey {
                bounds: vec![id.get()],
                index: 0,
            },
            outer: o.clone(),
            holes: Vec::new(),
        })
        .collect();
    for h in holes {
        let Some(p) = h.edges.first().map(|e| e.seg.at(0.5)) else {
            continue;
        };
        let home = regions
            .iter_mut()
            .filter(|r| r.outer.winding(p) != 0)
            .min_by(|a, b| a.outer.area().total_cmp(&b.outer.area()));
        if let Some(r) = home {
            r.holes.push(h.clone());
        }
    }
    let centre = |r: &Region| {
        r.outer.bbox().map_or((0.0, 0.0), |b| {
            ((b.min.x + b.max.x) * 0.5, (b.min.y + b.max.y) * 0.5)
        })
    };
    regions.sort_by(|a, b| {
        let (ca, cb) = (centre(a), centre(b));
        ca.0.total_cmp(&cb.0).then(ca.1.total_cmp(&cb.1))
    });
    for (n, r) in regions.iter_mut().enumerate() {
        r.key.index = u32::try_from(n).unwrap_or(u32::MAX);
    }
    regions
}

/// What booleans with a result replace (#602): what the canvas, every
/// exporter, the checks and Machine preview leave out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Replaced {
    /// Source regions: not painted, hatched or engraved.
    pub regions: BTreeSet<RegionKey>,
    /// Source curves: not stroked or cut. A curve that also bounds a region
    /// that isn't replaced is drawn whole (owner, 2026-12-02).
    pub curves: BTreeSet<EntityId>,
}

impl Replaced {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.regions.is_empty() && self.curves.is_empty()
    }
}

/// The [`Replaced`] set over `regions` (the document's, with results, as
/// [`crate::regions::regions`] returns them). A boolean replaces its sources
/// only while its result exists there: if a source is missing or the result
/// has no area, nothing is replaced, so a failed boolean never drops
/// geometry from a cut.
#[must_use]
pub fn replaced(doc: &Document, regions: &[Region]) -> Replaced {
    let mut out = Replaced::default();
    let live: BTreeSet<BooleanId> = regions
        .iter()
        .filter_map(|r| result_of(doc, &r.key))
        .collect();
    for (id, b) in doc.booleans() {
        if b.result.as_ref().is_none_or(|r| r.keep_sources) || !live.contains(id) {
            continue;
        }
        out.regions
            .extend(b.targets.iter().chain(&b.tools).cloned());
    }
    if out.regions.is_empty() {
        return out;
    }
    // A curve is replaced when every region it bounds is. Result regions
    // keep their sources' curves as edge sources but aren't drawn by them.
    let mut keep: BTreeSet<u64> = BTreeSet::new();
    let mut hidden: BTreeSet<u64> = BTreeSet::new();
    for r in regions.iter().filter(|r| result_of(doc, &r.key).is_none()) {
        let set = if out.regions.contains(&r.key) {
            &mut hidden
        } else {
            &mut keep
        };
        for e in std::iter::once(&r.outer)
            .chain(&r.holes)
            .flat_map(|l| &l.edges)
        {
            set.insert(e.source);
        }
    }
    out.curves = hidden
        .difference(&keep)
        .map(|id| EntityId::new(*id))
        .filter(|id| doc.entity(*id).is_some())
        .collect();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use locus_geom::{Circle, Line, Vec2};
    use locus_region::{Curve, Shape, detect};

    fn sketch(cx: f64) -> Vec<Region> {
        let v = Vec2::new;
        let p = [v(0.0, 0.0), v(4.0, 0.0), v(4.0, 4.0), v(0.0, 4.0)];
        let mut cs: Vec<Curve> = (0..4)
            .map(|i| Curve {
                key: i as u64 + 1,
                shape: Shape::Line(Line::new(p[i], p[(i + 1) % 4])),
            })
            .collect();
        cs.push(Curve {
            key: 9,
            shape: Shape::Circle(Circle::new(v(cx, 4.0), 2.0)),
        });
        detect(&cs)
    }

    #[test]
    fn union_of_all_faces_is_the_combined_outline() {
        let rs = sketch(4.0);
        let all: Vec<RegionKey> = rs.iter().map(|r| r.key.clone()).collect();
        let b = Boolean {
            op: BoolOp::Union,
            targets: all,
            tools: vec![],
            result: None,
        };
        b.validate().unwrap();
        let out = b.evaluate(&rs, &[]).unwrap();
        assert_eq!(out.loops.len(), 1);
        assert!((out.area() - (16.0 + 3.0 * core::f64::consts::PI)).abs() < 1e-9);
        assert_eq!(out.edges().filter(|e| e.seg.is_arc()).count(), 1);
    }

    #[test]
    fn missing_sources_are_reported_not_panicked() {
        let rs = sketch(4.0);
        let gone = RegionKey {
            bounds: vec![77],
            index: 0,
        };
        let b = Boolean {
            op: BoolOp::Subtract,
            targets: vec![rs[0].key.clone()],
            tools: vec![gone.clone()],
            result: None,
        };
        assert_eq!(
            b.evaluate(&rs, &[]),
            Err(BooleanError::MissingRegions(vec![gone]))
        );
    }

    #[test]
    fn validation() {
        let k = RegionKey {
            bounds: vec![1],
            index: 0,
        };
        let b = |op, targets: Vec<RegionKey>, tools| Boolean {
            op,
            targets,
            tools,
            result: None,
        };
        assert!(b(BoolOp::Union, vec![], vec![]).validate().is_err());
        assert!(
            b(BoolOp::Subtract, vec![k.clone()], vec![])
                .validate()
                .is_err()
        );
        assert!(b(BoolOp::Union, vec![k], vec![]).validate().is_ok());
    }
}

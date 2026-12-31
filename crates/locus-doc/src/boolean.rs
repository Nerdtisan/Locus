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

pub use crate::cut_lines::Stretch;
use crate::document::Document;
use crate::error::DocError;
use crate::ids::{BooleanId, EntityId};
use crate::style::Style;
use locus_geom::{EXPORT_TOL, Vec2};
use locus_region::{Area, BoolOp, Loop, Region, RegionKey, SNAP, boolean};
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
    /// The shapes it follows (#708), from which `targets` and `tools` are
    /// kept up to date. `None` (every file before v48) is a boolean of the
    /// areas it was made from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow: Option<crate::follow::Follow>,
    /// What was picked, as it stood at Apply or Edit (#866, v54). The
    /// command layer writes it: a caller's value is ignored. `None` (every
    /// file before v54) removes no source line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picked: Option<Picked>,
    /// Saved before ends short of a Bézier closed areas, and it would come
    /// out differently if they did (#1010, v58): its layer, and those that
    /// work with it, leave such ends open until it is picked again or goes.
    /// Only loading an older file sets it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub old_search: bool,
}

/// The picks of a boolean, kept so that later drawing can't change what they
/// mean (#866).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Picked {
    /// The curves that may lose stretches: the outlines of shapes a side held
    /// whole, and curves between two areas picked one by one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removes: Vec<u64>,
    /// The picked areas as faces of the arrangement of only the curves that
    /// bounded them, so they can be found again whatever is drawn later
    /// (#868).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<PickedArea>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<PickedArea>,
}

/// One picked face among the curves that bounded the picks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PickedArea {
    pub key: RegionKey,
    /// For each of `key.bounds`, whether the face lies left of the curve as
    /// it runs (inside, for a circle). Moving, turning or scaling the drawing
    /// keeps this, where `key.index` can change between faces of the same
    /// curves (#868).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<bool>,
}

impl Picked {
    /// Whether the size is within bounds, for loading.
    fn within_bounds(&self) -> bool {
        const MAX_CURVES: usize = 200_000;
        let areas = || self.targets.iter().chain(&self.tools);
        self.removes.len() <= MAX_CURVES
            && self.targets.len() + self.tools.len() <= MAX_SOURCES
            && areas()
                .map(|a| a.key.bounds.len().max(a.left.len()))
                .sum::<usize>()
                <= MAX_CURVES
    }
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
    /// **Fill over holes** (#870, v55): the result runs across closed shapes
    /// inside it that were not picked. Off, they are left out of it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fill_over: bool,
}

/// **Fill over holes** as a new joined shape starts (#870, owner's decision).
pub const FILL_OVER: bool = false;

/// Files before v55 (#870): a following boolean covered what was drawn inside
/// it, so it loads ticked. Not one with a hole picked with a shape, which was
/// empty: one box can't keep both, and it loads unticked like any other.
pub(crate) fn migrate_fill_over(doc: &mut Document) {
    for b in doc.booleans.values_mut() {
        let covered = b.follow.as_ref().is_some_and(|f| {
            f.sources().all(
                |s| !matches!(s, crate::follow::Source::Shape { holes, .. } if !holes.is_empty()),
            )
        });
        if covered && let Some(r) = &mut b.result {
            r.fill_over = true;
        }
    }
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

/// Why a subtract takes no area away (#706, #1054).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Idle {
    /// Some of what is cut away lies outside what is kept.
    Apart,
    /// All of it lies in holes of what is kept.
    InHoles,
}

/// Why a recipe has no result right now. The recipe itself is kept, so the
/// result comes back if an edit (or undo) restores the sources.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BooleanError {
    #[error("{} source region(s) no longer exist", .0.len())]
    MissingRegions(Vec<RegionKey>),
    #[error("A shape this boolean follows is gone or no longer closed")]
    ShapeLost,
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
        if self.targets.len() + self.tools.len() > MAX_SOURCES
            || self.follow.as_ref().is_some_and(|f| !f.within_bounds())
        {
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

    /// How many things each side was picked as, targets then tools (#1063):
    /// what a later line divides, or a shape drawn inside, changes neither.
    /// `None` where the file doesn't store the picks.
    #[must_use]
    pub fn picked_count(&self, doc: &Document) -> Option<(usize, usize)> {
        if let Some(f) = &self.follow {
            return Some((f.targets.len(), f.tools.len()));
        }
        let p = self.picked.as_ref().filter(|p| !p.targets.is_empty())?;
        // The shapes among the picked curves alone, so nothing drawn since
        // is counted.
        let mut on: BTreeMap<crate::LayerId, BTreeSet<u64>> = BTreeMap::new();
        for &id in p.targets.iter().chain(&p.tools).flat_map(|a| &a.key.bounds) {
            if let Some(e) = doc.entity(EntityId::new(id)) {
                on.entry(e.layer).or_default().insert(id);
            }
        }
        let (mut faces, mut curves) = (Vec::new(), Vec::new());
        for ids in on.values() {
            let own = crate::regions::curves_hidden_too(doc, ids);
            faces.extend(locus_region::detect(&own));
            curves.extend(own);
        }
        faces.sort_by(|a, b| a.key.cmp(&b.key));
        let shapes = crate::shapes::Shapes::find(doc, &faces, curves);
        let count = |side: &[PickedArea]| {
            shapes.count(&side.iter().map(|a| a.key.clone()).collect())
        };
        Some((count(&p.targets), count(&p.tools)))
    }

    /// Whether it can't be worked out only because a layer it was made from
    /// is hidden: every curve of it is still there (#1063).
    #[must_use]
    pub fn waits_for_a_layer(&self, doc: &Document) -> bool {
        let mut todo = self.source_curves();
        let mut seen = BTreeSet::new();
        let mut hidden = false;
        while let Some(id) = todo.pop() {
            // A source that is another boolean's result: its own sources.
            if let Some(b) = doc.boolean(BooleanId::new(id)) {
                if seen.insert(id) {
                    todo.extend(b.source_curves());
                }
                continue;
            }
            let Some(e) = doc.entity(EntityId::new(id)).filter(|e| !e.construction) else {
                return false;
            };
            hidden |= !doc.layer(e.layer).is_some_and(|l| l.visible);
        }
        hidden
    }

    /// The ids its sources are named by: curves, texts and booleans.
    fn source_curves(&self) -> Vec<u64> {
        use crate::follow::Source;
        match &self.follow {
            Some(f) => f
                .sources()
                .flat_map(|s| match s {
                    Source::Shape { outline, .. } => outline.clone(),
                    Source::Region(k) => k.bounds.clone(),
                })
                .collect(),
            None => self
                .targets
                .iter()
                .chain(&self.tools)
                .flat_map(|k| k.bounds.iter().copied())
                .collect(),
        }
    }

    /// Why this is a subtract that takes nothing away (#706), if it is one:
    /// something is left, as big as what it keeps.
    #[must_use]
    pub fn cuts_nothing(&self, regions: &[Region], cut: &[Option<Area>]) -> Option<Idle> {
        let tools: BTreeSet<&RegionKey> = self.tools.iter().collect();
        // A region on both sides is cut away: no need to work it out.
        if self.op != BoolOp::Subtract || self.targets.iter().any(|k| tools.contains(k)) {
            return None;
        }
        let result = self.evaluate(regions, cut).ok()?;
        let side = |keys: &[RegionKey]| {
            let union = Self {
                op: BoolOp::Union,
                targets: keys.to_vec(),
                tools: Vec::new(),
                result: None,
                follow: None,
                picked: None,
                old_search: false,
            };
            union.evaluate(regions, cut).ok()
        };
        // Thinner than points can be told apart, all the way round.
        let sliver = |a: &Area| locus_region::SNAP * a.edges().map(|e| e.seg.length()).sum::<f64>();
        let kept = side(&self.targets)?;
        if result.is_empty() || kept.area() - result.area() > sliver(&kept) {
            return None;
        }
        // Inside the kept outline, holes filled in, yet taking no area: in
        // its holes. By where it lies, whatever the keys say (#1054).
        let outline = Area {
            loops: kept
                .loops
                .iter()
                .filter(|l| l.area() > 0.0)
                .cloned()
                .collect(),
        };
        let cut_away = side(&self.tools)?;
        let outside = boolean(&cut_away, &outline, BoolOp::Subtract).area();
        Some(if outside <= sliver(&cut_away) {
            Idle::InHoles
        } else {
            Idle::Apart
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
        if b.follow.as_ref().is_some_and(|f| !f.within_bounds()) {
            return Err(DocError::Invalid(
                "a boolean follows too many shapes".to_owned(),
            ));
        }
        if b.picked.as_ref().is_some_and(|p| !p.within_bounds()) {
            return Err(DocError::Invalid(
                "a boolean's picks name too many curves".to_owned(),
            ));
        }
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
pub(crate) fn add_results(
    doc: &Document,
    outlines: &crate::follow::Outlines,
    regions: &mut Vec<Region>,
) -> BTreeMap<BooleanId, Area> {
    // What the picks of each make, before its holes are cut, for a caller
    // that wants that too (#883). Not for one made from another's result:
    // letters may cut that differently once the results are regions.
    let mut unions = BTreeMap::new();
    let mut pending: BTreeMap<BooleanId, &Boolean> = doc
        .booleans()
        .iter()
        .filter(|(_, b)| b.result.is_some())
        .map(|(id, b)| (*id, b))
        .collect();
    if pending.is_empty() {
        return unions;
    }
    // Letters cut out of the sources (#564), as `Sketcher` evaluates them.
    let cut = crate::text_regions::cut_out(doc, regions);
    let base = regions.len();
    // Unpicked shapes inside the picks (#870).
    let met = crate::holes::met(doc, &|k| {
        let i = regions.binary_search_by(|r| r.key.cmp(k)).ok()?;
        Some(regions[i].to_area().loops)
    });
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
            if crate::follow::lost(outlines, b) {
                continue;
            }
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
            if let Ok(mut area) = found {
                if uses(doc, b).next().is_none() {
                    unions.insert(id, area.clone());
                }
                if let Some(m) = met.get(&id) {
                    area = crate::holes::applied(area, m);
                }
                added.extend(result_regions(id, &area));
            }
        }
    }
    debug_assert_eq!(regions.len(), base);
    regions.extend(added);
    regions.sort_by(|a, b| a.key.cmp(&b.key));
    unions
}

/// The booleans with a result that have none now, as
/// [`crate::regions::regions`] sees them (#868): a source is gone, or a
/// followed outline no longer closes.
#[must_use]
pub fn broken(doc: &Document, regions: &[Region]) -> Vec<BooleanId> {
    let outlines = crate::follow::Outlines::of(doc);
    doc.booleans()
        .iter()
        .filter(|(_, b)| {
            b.result.is_some()
                && (crate::follow::lost(&outlines, b) || b.evaluate(regions, &[]).is_err())
        })
        .map(|(id, _)| *id)
        .collect()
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
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Replaced {
    /// Source regions: not painted, hatched or engraved.
    pub regions: BTreeSet<RegionKey>,
    /// Curves not stroked or cut at all.
    pub curves: BTreeSet<EntityId>,
    /// Curves stroked and cut only along these stretches (#866).
    pub kept: BTreeMap<EntityId, Vec<Stretch>>,
    /// Sides shared with another shape that the result's outline draws, so
    /// the checks don't call that shape open.
    pub closing: Vec<(crate::LayerId, Stretch)>,
    /// The curves of the replacing booleans' own shapes: only these lose
    /// anything.
    pub sources: BTreeSet<EntityId>,
    /// How many curves were projected to work this out.
    pub projected: usize,
    /// The unpicked shapes a result holds or crosses (#870).
    pub met: Vec<crate::holes::Across>,
    /// What visible lines close off where lines are hidden (#870).
    pub pieces: crate::pieces::Pieces,
    /// Where each result's drawn shapes turn, by x: found once, as a traced
    /// drawing has thousands and every loop of a result asks.
    corners: std::sync::OnceLock<BTreeMap<BooleanId, Vec<Vec2>>>,
}

impl Replaced {
    /// Whether `seg`, part of boolean `id`'s outline, runs along a shape
    /// that wasn't picked and is still drawn whole (#870), so the result
    /// doesn't draw it a second time.
    #[must_use]
    pub fn along_unpicked(&self, doc: &Document, id: BooleanId, seg: &locus_region::Seg) -> bool {
        let at = [0.25, 0.5, 0.75].map(|t| seg.at(t));
        self.met
            .iter()
            .filter(|m| m.boolean == id)
            .any(|m| at.iter().all(|&p| m.draws(doc, self, p)))
    }

    /// Whether `e` is a line of a shape that draws itself on result `id`. An
    /// outline edge can take such a line's name and run on past it, so only
    /// where it lies says which part that shape draws.
    #[must_use]
    pub fn is_unpicked_line(&self, id: BooleanId, e: EntityId) -> bool {
        self.met
            .iter()
            .any(|m| m.boolean == id && m.drawn && m.entities.contains(&e))
    }

    /// `l`, its edges cut where a shape that draws itself turns off them: one
    /// edge can run on past such a shape's side, and only the part along it
    /// is that shape's to draw ([`Self::along_unpicked`]).
    #[must_use]
    pub fn split_at_unpicked(&self, id: BooleanId, l: &locus_region::Loop) -> locus_region::Loop {
        let all = self.corners.get_or_init(|| {
            let mut all: BTreeMap<BooleanId, Vec<Vec2>> = BTreeMap::new();
            for m in self.met.iter().filter(|m| m.drawn) {
                all.entry(m.boolean).or_default().extend(
                    m.area
                        .loops
                        .iter()
                        .flat_map(|l| l.edges.iter().map(|e| e.seg.at(0.0))),
                );
            }
            for corners in all.values_mut() {
                corners.sort_by(|a, b| a.x.total_cmp(&b.x));
            }
            all
        });
        let corners = all.get(&id).map_or(&[][..], Vec::as_slice);
        let mut edges = Vec::with_capacity(l.edges.len());
        for e in &l.edges {
            let near = e.seg.bbox();
            let from = corners.partition_point(|c| c.x < near.min.x - EXPORT_TOL);
            let mut at: Vec<f64> = corners[from..]
                .iter()
                .take_while(|c| c.x <= near.max.x + EXPORT_TOL)
                .filter(|&&c| {
                    e.seg.distance(c) <= EXPORT_TOL
                        && c.distance(e.seg.at(0.0)) > EXPORT_TOL
                        && c.distance(e.seg.at(1.0)) > EXPORT_TOL
                })
                .map(|&c| e.seg.param_of(c))
                .collect();
            at.sort_by(f64::total_cmp);
            at.dedup_by(|a, b| e.seg.at(*a).distance(e.seg.at(*b)) <= EXPORT_TOL);
            let mut from = 0.0;
            for to in at.into_iter().chain([1.0]) {
                edges.push(locus_region::Edge {
                    seg: e.seg.sub(from, to),
                    source: e.source,
                });
                from = to;
            }
        }
        locus_region::Loop { edges }
    }

    /// Whether region `key` is out of the pointer's reach: a joined shape
    /// stands in its place (#1054).
    #[must_use]
    pub fn hides(&self, key: &RegionKey) -> bool {
        self.regions.contains(key)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.regions.is_empty() && self.curves.is_empty() && self.kept.is_empty()
    }
}

/// The [`Replaced`] set over `regions` (the document's, with results, as
/// [`crate::regions::regions`] returns them). A boolean replaces its sources
/// only while its result exists there: if a source is missing or the result
/// has no area, nothing is replaced, so a failed boolean never drops
/// geometry from a cut. Which stretches of the curves go: SPEC §6.3.
#[must_use]
pub fn replaced(doc: &Document, regions: &[Region]) -> Replaced {
    replaced_where(doc, regions, |_| true)
}

/// [`replaced`] as if only boolean `id` had its result on.
#[must_use]
pub fn replaced_by(doc: &Document, regions: &[Region], id: BooleanId) -> Replaced {
    replaced_where(doc, regions, |b| b == id)
}

fn replaced_where(
    doc: &Document,
    regions: &[Region],
    want: impl Fn(BooleanId) -> bool,
) -> Replaced {
    let live: BTreeSet<BooleanId> = regions
        .iter()
        .filter_map(|r| result_of(doc, &r.key))
        .collect();
    let mut sources: BTreeMap<RegionKey, u64> = BTreeMap::new();
    for (id, b) in doc.booleans() {
        if b.result.as_ref().is_none_or(|r| r.keep_sources) || !live.contains(id) || !want(*id) {
            continue;
        }
        for k in b.targets.iter().chain(&b.tools) {
            sources.entry(k.clone()).or_insert(id.get());
        }
    }
    // Shapes that weren't picked stay themselves (#870).
    let shown = crate::holes::shown(doc, regions);
    let replaces = |id: &u64| {
        let id = BooleanId::new(*id);
        let result = doc.boolean(id).and_then(|b| b.result.as_ref());
        want(id) && result.is_some_and(|r| !r.keep_sources)
    };
    // The lines are cut as though every source and hole were covered, so no
    // fill changes what is cut; a hole that stays itself then keeps all of
    // its own.
    let mut cutting = sources.clone();
    for (k, id) in &shown.holes {
        if replaces(id) {
            cutting.entry(k.clone()).or_insert(*id);
        }
    }
    sources.retain(|k, _| !shown.holes.contains_key(k));
    if cutting.is_empty() {
        return Replaced {
            met: shown.met,
            ..Replaced::default()
        };
    }
    let cut = crate::cut_lines::cut(doc, regions, &cutting);
    let mut replaced = Replaced {
        corners: Default::default(),
        regions: sources.into_keys().collect(),
        curves: cut.whole,
        kept: cut.kept,
        closing: cut.closing,
        sources: cut.sources,
        projected: cut.projected,
        met: shown.met,
        pieces: Default::default(),
    };
    for e in replaced
        .met
        .iter()
        .filter(|m| m.drawn)
        .flat_map(|m| &m.entities)
    {
        replaced.curves.remove(e);
        replaced.kept.remove(e);
        replaced.sources.remove(e);
    }
    // A click and a colour go by piece: the body's faces give way to the
    // result, and every other piece's stay their own.
    let pieces = crate::pieces::of(doc, regions, &replaced);
    for p in &pieces.list {
        for k in &p.faces {
            if p.body {
                replaced.regions.insert(k.clone());
            } else if p.own() {
                replaced.regions.remove(k);
            }
        }
    }
    replaced.pieces = pieces;
    replaced
}

/// An area's edges by the left of their boxes, to ask many faces whether
/// they lie in it.
struct Outline<'a> {
    area: &'a Area,
    edges: Vec<locus_geom::Aabb>,
    widest: f64,
}

/// A face smaller than this is left to the boolean, which may drop it.
const SLIVER: f64 = 1e-3;

impl<'a> Outline<'a> {
    fn of(area: &'a Area) -> Self {
        let mut edges: Vec<_> = area.edges().map(|e| e.seg.bbox()).collect();
        edges.sort_by(|a, b| a.min.x.total_cmp(&b.min.x));
        let widest = edges.iter().map(|b| b.max.x - b.min.x).fold(0.0, f64::max);
        Self {
            area,
            edges,
            widest,
        }
    }

    /// Whether more than half of `r` lies in the area. A face whose box no
    /// edge comes near is all in or all out, and needs no boolean: on a
    /// traced drawing that is nearly every face, at half a second (#883).
    fn holds_most(&self, r: &Region) -> bool {
        let size = r.area().abs();
        if size > SLIVER
            && let Some(around) = r.outer.bbox()
            && !self.reaches(around)
            && let Some(e) = r.outer.edges.first()
        {
            return self.area.contains(e.seg.start());
        }
        boolean(&r.to_area(), self.area, BoolOp::Intersect).area() > 0.5 * size
    }

    /// Whether an edge's box comes within SNAP of `x`.
    fn reaches(&self, x: locus_geom::Aabb) -> bool {
        let from = self
            .edges
            .partition_point(|y| y.min.x < x.min.x - self.widest - SNAP);
        self.edges[from..]
            .iter()
            .take_while(|y| y.min.x <= x.max.x + SNAP)
            .any(|y| {
                y.max.x >= x.min.x - SNAP && y.min.y <= x.max.y + SNAP && y.max.y >= x.min.y - SNAP
            })
    }
}

/// Booleans whose sources an edit lost (#645), each with its sources moved
/// to where they are now. A source is keyed by the curves that bound it, so
/// an edit that moves a curve (a drag, a Bézier handle) or adds one across
/// it can split the face or change the curves bounding it, and the key
/// stops matching. Like fills (#515), each such source moves to the regions
/// now in its place: every region on its layer more than half of which lies
/// in the face as it was. A region that is mostly elsewhere (the bigger
/// half's face after the line between two halves goes, a shape moved away)
/// is not the source, so a source with nothing in its place stays, and so
/// does its warning.
///
/// `now` are the document's regions; `was` gives a lost source's faces as
/// they were and their layer, or `None` when that isn't known.
pub(crate) fn carry(
    doc: &Document,
    now: &[Region],
    was: impl Fn(&RegionKey) -> Option<(Vec<Region>, Option<crate::LayerId>)>,
) -> Vec<(BooleanId, Boolean)> {
    let lost: BTreeSet<&RegionKey> = doc
        .booleans
        .values()
        // A following boolean finds its sources from its shapes (#708).
        .filter(|b| b.follow.is_none())
        .flat_map(|b| b.targets.iter().chain(&b.tools))
        .filter(|k| result_of(doc, k).is_none())
        .filter(|k| now.binary_search_by(|r| r.key.cmp(k)).is_err())
        // Broken on purpose (#868): no face is it.
        .filter(|k| k.index != crate::faces::BROKEN)
        .collect();
    if lost.is_empty() {
        return Vec::new();
    }
    // Regions a source can move to: ordinary faces, not results (a source
    // inside its own result would make a cycle) nor letters (#538).
    let open: Vec<(&Region, Option<crate::LayerId>)> = now
        .iter()
        .filter(|r| result_of(doc, &r.key).is_none() && !crate::text_regions::is_text(doc, r))
        .map(|r| (r, crate::regions::layer_of(doc, r)))
        .collect();
    let mut moved: BTreeMap<&RegionKey, Vec<RegionKey>> = BTreeMap::new();
    for k in lost {
        let Some((old, layer)) = was(k) else {
            continue;
        };
        let old_area = Area {
            loops: old.iter().flat_map(|r| r.to_area().loops).collect(),
        };
        let Some(old_box) = old_area
            .loops
            .iter()
            .filter_map(Loop::bbox)
            .reduce(locus_geom::Aabb::union)
        else {
            continue;
        };
        let near = |b: locus_geom::Aabb| {
            b.min.x <= old_box.max.x
                && old_box.min.x <= b.max.x
                && b.min.y <= old_box.max.y
                && old_box.min.y <= b.max.y
        };
        let outline = Outline::of(&old_area);
        let to: Vec<RegionKey> = open
            .iter()
            .filter(|(r, l)| {
                *l == layer && r.outer.bbox().is_some_and(near) && outline.holds_most(r)
            })
            .map(|(r, _)| r.key.clone())
            .collect();
        if !to.is_empty() {
            moved.insert(k, to);
        }
    }
    if moved.is_empty() {
        return Vec::new();
    }
    // A face made of nothing a boolean was picked from is a shape drawn
    // since, not where its source went (#870). A side left with nothing
    // stays as it was.
    let remap =
        |keys: &[RegionKey], own: &BTreeSet<u64>, offsets: &BTreeSet<u64>| -> Vec<RegionKey> {
            let mut out: Vec<RegionKey> = Vec::new();
            for k in keys {
                for n in moved.get(k).map_or_else(|| vec![k.clone()], Clone::clone) {
                    // A piece that only the boolean's own offset bounds is part
                    // of it all the same (#939).
                    let foreign = n != *k
                        && !own.is_empty()
                        && !n.bounds.iter().any(|c| own.contains(c))
                        && !n.bounds.iter().all(|c| offsets.contains(c));
                    if !foreign && !out.contains(&n) {
                        out.push(n);
                    }
                }
            }
            if out.is_empty() { keys.to_vec() } else { out }
        };
    doc.booleans
        .iter()
        .filter(|(_, b)| b.follow.is_none())
        .filter_map(|(id, b)| {
            let own: BTreeSet<u64> = b.picked.as_ref().map_or_else(BTreeSet::new, |p| {
                p.targets
                    .iter()
                    .chain(&p.tools)
                    .flat_map(|a| a.key.bounds.iter().copied())
                    .chain(p.removes.iter().copied())
                    .collect()
            });
            let offsets = crate::depends::made_from_shape(doc, *id);
            let targets = remap(&b.targets, &own, &offsets);
            let tools = remap(&b.tools, &own, &offsets);
            (targets != b.targets || tools != b.tools).then(|| {
                (
                    *id,
                    Boolean {
                        targets,
                        tools,
                        ..b.clone()
                    },
                )
            })
        })
        .collect()
}

/// Lost sources found again in a file (#645): an older build saved them
/// after an edit changed their curves. Without the document as it was, a
/// source's face is rebuilt from its own curves on the current geometry,
/// which finds one that its own curves now cross; a source whose curves no
/// longer close anything stays lost.
///
/// Where nothing needed repair, the area search this made is handed back,
/// for the sketcher that opens the document to start from (#1041): on a big
/// drawing the search is most of the time it takes to open.
pub(crate) fn repair_sources(doc: &mut Document) -> Option<crate::regions::RegionCache> {
    if doc.booleans.is_empty() {
        return None;
    }
    let mut search = crate::regions::RegionCache::keeping();
    let now = crate::regions::regions_with(doc, &mut search);
    let moves = carry(doc, &now, |k| own_faces(doc, k));
    let repaired = !moves.is_empty();
    for (id, b) in moves {
        doc.booleans.insert(id, b);
    }
    (!repaired).then_some(search)
}

/// The faces the curves of `key` close on their own, on the current
/// geometry, and their layer: what a source looked like before other curves
/// of its own crossed it. `None` when one of its curves is gone or bounds
/// none of those faces, or it is a piece of a cut layer (#459), whose face
/// depends on the other layer.
fn own_faces(doc: &Document, key: &RegionKey) -> Option<(Vec<Region>, Option<crate::LayerId>)> {
    if crate::layer_links::tagged_layer(doc, key).is_some()
        || !key
            .bounds
            .iter()
            .all(|b| doc.entity(EntityId::new(*b)).is_some())
    {
        return None;
    }
    let curves: Vec<locus_region::Curve> = crate::regions::region_curves(doc)
        .into_iter()
        .filter(|c| key.bounds.contains(&c.key))
        .collect();
    let faces = locus_region::detect(&curves);
    // The source used every one of its curves: faces that leave some out
    // (a circle that moved away closes one on its own) aren't it.
    let used: BTreeSet<u64> = faces
        .iter()
        .flat_map(|f| f.key.bounds.iter().copied())
        .collect();
    if !key.bounds.iter().all(|b| used.contains(b)) {
        return None;
    }
    let layer = crate::regions::layer_of(doc, faces.first()?);
    Some((faces, layer))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x: f64, y: f64, side: f64) -> Area {
        let at = |dx: f64, dy: f64| Vec2::new(x + dx * side, y + dy * side);
        let p = [at(0.0, 0.0), at(1.0, 0.0), at(1.0, 1.0), at(0.0, 1.0)];
        Area {
            loops: vec![Loop {
                edges: (0..4)
                    .map(|i| locus_region::Edge {
                        seg: locus_region::Seg::Line {
                            a: p[i],
                            b: p[(i + 1) % 4],
                        },
                        source: 1 + i as u64,
                    })
                    .collect(),
            }],
        }
    }

    proptest::proptest! {
        /// #883: the faces told without a boolean are told as it would.
        #[test]
        fn holding_most_of_a_face_agrees_with_the_boolean(
            gap in (0..8u32, 0..8u32, 1..4u32),
            faces in proptest::collection::vec((0..12u32, 0..12u32, 1..5u32), 1..8),
        ) {
            let at = |(x, y, s): (u32, u32, u32)| {
                square(f64::from(x) * 5.0, f64::from(y) * 5.0, f64::from(s) * 5.0)
            };
            let area = boolean(&square(10.0, 10.0, 40.0), &at(gap), BoolOp::Subtract);
            let outline = Outline::of(&area);
            for f in faces {
                let face = at(f);
                let r = Region {
                    key: RegionKey { bounds: vec![1], index: 0 },
                    outer: face.loops[0].clone(),
                    holes: Vec::new(),
                };
                let inside = boolean(&face, &area, BoolOp::Intersect).area();
                proptest::prop_assert_eq!(outline.holds_most(&r), inside > 0.5 * r.area(), "{:?}", f);
            }
        }
    }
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
            follow: None,
            picked: None,
            old_search: false,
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
            follow: None,
            picked: None,
            old_search: false,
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
            follow: None,
            picked: None,
            old_search: false,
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

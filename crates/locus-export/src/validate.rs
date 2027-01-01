// SPDX-License-Identifier: AGPL-3.0-or-later

//! Export validation with a structured report (SPEC §8 Validation, #126).
//!
//! Pure function of the [`ExportModel`]; the document is never touched (§11).
//! Each issue carries the entity IDs a UI should highlight.

use crate::overlap::{Overlap, overlap};
use crate::pieces::Pieces;
use crate::pipeline::{ExportLayer, ExportModel, PathSeg, Reach, Shape};
use crate::profile::Bed;
use locus_doc::{EngraveMode, EntityId, LayerId, Operation, OperationKind};
use locus_geom::{Aabb, EXPORT_TOL, Vec2};
use std::collections::BTreeSet;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Blocks export until fixed or overridden.
    Error,
    Warning,
    /// Worth knowing, nothing wrong: shown, never counted as a problem.
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueKind {
    /// A path on a Cut layer does not close.
    OpenPath,
    SelfIntersection,
    /// Two segments cover the same curve: the machine would cut it twice.
    DuplicateSegment,
    /// Zero-length segment; dropped from the export.
    Degenerate,
    /// Geometry reaches past the selected profile's machine bed (SPEC §8, #237).
    OutsideBed,
    /// A wide stroke's plotter fill has too many lines: plotted as its
    /// outline only (#578).
    PlotFill,
    /// A gradient asks for hatch but is too dense to make (#620): written
    /// without its lines.
    GradientHatch,
    /// A halftone whose dots can't be made: too many, or no room (#1043).
    HalftoneDots,
    /// What became of halftones cut out as holes (#1043): a warning for very
    /// many holes, or for dots left out.
    HalftoneHoles,
    /// What became of halftones a pen draws or an engraver marks (#1043).
    HalftoneMarks,
    /// Objects whose outline is hidden (#698): their fill goes out, their
    /// outline isn't drawn, cut or scored.
    HiddenStroke,
    /// An Intersect has no area because its shapes don't overlap (#708):
    /// the shapes go out as they are.
    EmptyIntersect,
    /// A joined shape from a file that stored no picks (#866): every one of
    /// its original lines goes out as well as its outline.
    OldBoolean,
    /// A joined shape has no result (#868): it is not in the file, and its
    /// original shapes are.
    BrokenBoolean,
    /// A layer covers the layers below (#875): the picture only, so their
    /// lines are still in the drawing.
    CoveredLines,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Issue {
    pub severity: Severity,
    pub kind: IssueKind,
    pub layer: LayerId,
    /// Entities to highlight.
    pub entities: Vec<EntityId>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Counts {
    pub errors: usize,
    pub warnings: usize,
    /// [`Severity::Info`] notes.
    pub notes: usize,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Report {
    pub issues: Vec<Issue>,
}

impl Report {
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.issues.iter().any(|i| i.severity == Severity::Error)
    }

    #[must_use]
    pub fn counts(&self) -> Counts {
        let count = |s: Severity| self.issues.iter().filter(|i| i.severity == s).count();
        Counts {
            errors: count(Severity::Error),
            warnings: count(Severity::Warning),
            notes: count(Severity::Info),
        }
    }

    pub fn of_kind(&self, kind: IssueKind) -> impl Iterator<Item = &Issue> {
        self.issues.iter().filter(move |i| i.kind == kind)
    }
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sev = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "note",
        };
        write!(f, "{sev}: {}", self.message)?;
        if !self.entities.is_empty() {
            let ids: Vec<String> = self.entities.iter().map(ToString::to_string).collect();
            write!(f, " [entities {}]", ids.join(", "))?;
        }
        Ok(())
    }
}

/// Run every check. Issues are ordered by layer, then check, then entity.
#[must_use]
pub fn validate(model: &ExportModel) -> Report {
    validate_for(model, None)
}

/// [`validate`] plus the bed check when the profile has a bed (SPEC §8: a
/// warning, never blocking).
#[must_use]
pub fn validate_for(model: &ExportModel, bed: Option<&Bed>) -> Report {
    validate_counted(model, bed, crate::covered::covered_lines(model))
}

/// [`validate_for`] when the caller has already counted the covered lines.
pub(crate) fn validate_counted(model: &ExportModel, bed: Option<&Bed>, covered: usize) -> Report {
    let mut issues = Vec::new();
    for layer in &model.layers {
        degenerate(layer, &mut issues);
        hidden_strokes(layer, &mut issues);
        for b in &layer.broken_booleans {
            let name = match b.op {
                locus_region::BoolOp::Union => "Union",
                locus_region::BoolOp::Subtract => "Subtract",
                locus_region::BoolOp::Intersect => "Intersect",
            };
            let cut = if b.keep_sources {
                "its result will not be cut, only its original shapes as drawn"
            } else {
                "its original shapes will be cut whole instead"
            };
            issues.push(Issue {
                severity: Severity::Warning,
                kind: IssueKind::BrokenBoolean,
                layer: layer.id,
                entities: b.entities.clone(),
                message: format!(
                    "layer \"{}\": the {name} is broken, so {cut}; Undo the change that broke it, or delete it and join the shapes again",
                    layer.name
                ),
            });
        }
        for entities in &layer.old_booleans {
            issues.push(Issue {
                severity: Severity::Warning,
                kind: IssueKind::OldBoolean,
                layer: layer.id,
                entities: entities.clone(),
                message: format!(
                    "layer \"{}\": this joined shape was made in an older version, so its original lines will be cut too; Edit it and press Apply to fix that",
                    layer.name
                ),
            });
        }
        for entities in &layer.empty_intersects {
            issues.push(Issue {
                severity: Severity::Warning,
                kind: IssueKind::EmptyIntersect,
                layer: layer.id,
                entities: entities.clone(),
                message: format!(
                    "layer \"{}\": an Intersect is empty because its shapes don't overlap; they will be exported as they are",
                    layer.name
                ),
            });
        }
        open_paths(layer, &mut issues);
        duplicates(layer, &mut issues);
        self_intersections(layer, &model.pieces, &mut issues);
        if let Some(bed) = bed {
            outside_bed(layer, bed, &mut issues);
        }
    }
    covered_note(model, covered, &mut issues);
    Report { issues }
}

/// One note when solid fills hide lines below them (#875): they are still
/// written unless left out (#877), which the same test counts.
pub(crate) fn covered_note(model: &ExportModel, n: usize, out: &mut Vec<Issue>) {
    let bands = model.bands();
    let fill = bands.iter().skip(1).find_map(|b| b.fills.first());
    if let (1.., Some(fill)) = (n, fill) {
        out.push(Issue {
            severity: Severity::Info,
            kind: IssueKind::CoveredLines,
            layer: fill.layer,
            entities: Vec::new(),
            message: format!(
                "{n} covered {} will still be drawn",
                if n == 1 { "line" } else { "lines" }
            ),
        });
    }
}

/// Segments whose bounding box leaves the bed by more than [`EXPORT_TOL`];
/// touching the edge is inside. One warning per layer naming every entity.
fn outside_bed(layer: &ExportLayer, bed: &Bed, out: &mut Vec<Issue>) {
    let r = bed.rect();
    let mut entities = Vec::new();
    for seg in flat(layer) {
        let b = seg.shape.bbox();
        let outside = b.min.x < r.min.x - EXPORT_TOL
            || b.min.y < r.min.y - EXPORT_TOL
            || b.max.x > r.max.x + EXPORT_TOL
            || b.max.y > r.max.y + EXPORT_TOL;
        if outside && !entities.contains(&seg.entity) {
            entities.push(seg.entity);
        }
    }
    // Inside the bed, but its stroke reaches past the edge (#450): the
    // page grows to show it rather than clip it, and the user is told.
    // Only a Draw layer's pen has a real width; a machine layer's hairline
    // is a file convention, so a cut touching the edge stays inside.
    let mut strokes = Vec::new();
    let paths: &[crate::pipeline::ExportPath] = if layer.uses_object_style() {
        &layer.paths
    } else {
        &[]
    };
    for p in paths {
        let half = layer.paint(p).width.max(0.0) / 2.0;
        for seg in &p.segs {
            let b = seg.shape.bbox();
            let past = b.min.x - half < r.min.x - EXPORT_TOL
                || b.min.y - half < r.min.y - EXPORT_TOL
                || b.max.x + half > r.max.x + EXPORT_TOL
                || b.max.y + half > r.max.y + EXPORT_TOL;
            if past && !entities.contains(&seg.entity) && !strokes.contains(&seg.entity) {
                strokes.push(seg.entity);
            }
        }
    }
    let n = |v: &[EntityId]| {
        format!(
            "{} entit{}",
            v.len(),
            if v.len() == 1 { "y" } else { "ies" }
        )
    };
    if !entities.is_empty() {
        out.push(Issue {
            severity: Severity::Warning,
            kind: IssueKind::OutsideBed,
            layer: layer.id,
            message: format!(
                "layer \"{}\": {} outside the {} × {} mm machine bed",
                layer.name,
                n(&entities),
                // Rounded: an inch bed is 304.8 mm, not 304.79999999999995.
                crate::svg::num(bed.width_mm),
                crate::svg::num(bed.height_mm)
            ),
            entities,
        });
    }
    if !strokes.is_empty() {
        out.push(Issue {
            severity: Severity::Warning,
            kind: IssueKind::OutsideBed,
            layer: layer.id,
            message: format!(
                "layer \"{}\": the stroke of {} reaches past the edge of the {} × {} mm machine bed; move the job in or use a thinner line",
                layer.name,
                n(&strokes),
                // Rounded: an inch bed is 304.8 mm, not 304.79999999999995.
                crate::svg::num(bed.width_mm),
                crate::svg::num(bed.height_mm)
            ),
            entities: strokes,
        });
    }
}

/// One note per layer naming every object whose outline is hidden (#698).
fn hidden_strokes(layer: &ExportLayer, out: &mut Vec<Issue>) {
    let what = if layer.uses_object_style() {
        "drawn"
    } else {
        "cut or marked"
    };
    let inside = matches!(layer.operation, Operation::Engrave(p) if p.mode != EngraveMode::Line);
    for lost in [true, false] {
        let entities: Vec<EntityId> = layer
            .unstroked
            .iter()
            .filter(|u| (u.reach == Reach::Nothing) == lost)
            .flat_map(|u| u.entities.iter().copied())
            .collect();
        let n = entities.len();
        if n == 0 {
            continue;
        }
        let (s, it) = if n == 1 { ("", "it") } else { ("s", "them") };
        let hidden = format!(
            "layer \"{}\": {n} object{s} with the outline hidden",
            layer.name
        );
        out.push(Issue {
            severity: if lost {
                Severity::Warning
            } else {
                Severity::Info
            },
            kind: IssueKind::HiddenStroke,
            layer: layer.id,
            entities,
            message: if lost {
                format!(
                    "{hidden}, and nothing of {it} is {what}: turn on Show outline to include {it}"
                )
            } else if inside {
                format!("{hidden}: the inside will still be engraved, the outline isn't marked")
            } else {
                format!("{hidden}: the rest of the shape goes out, the outline isn't {what}")
            },
        });
    }
}

fn degenerate(layer: &ExportLayer, out: &mut Vec<Issue>) {
    for &e in &layer.degenerate {
        out.push(Issue {
            severity: Severity::Warning,
            kind: IssueKind::Degenerate,
            layer: layer.id,
            entities: vec![e],
            message: format!(
                "layer \"{}\": zero-length segment (removed from the export)",
                layer.name
            ),
        });
    }
}

/// `stretches` grouped into runs that meet end to end.
fn joined(stretches: &[Shape]) -> Vec<Vec<Shape>> {
    let meets = |a: &Shape, b: &Shape| {
        let (Some(a), Some(b)) = (a.ends(), b.ends()) else {
            return false;
        };
        [a.0, a.1]
            .iter()
            .any(|p| p.distance(b.0) <= EXPORT_TOL || p.distance(b.1) <= EXPORT_TOL)
    };
    let mut groups: Vec<Vec<Shape>> = Vec::new();
    for s in stretches {
        let (with, apart): (Vec<_>, Vec<_>) = groups
            .into_iter()
            .partition(|g| g.iter().any(|o| meets(s, o)));
        groups = apart;
        let mut group: Vec<Shape> = with.into_iter().flatten().collect();
        group.push(*s);
        groups.push(group);
    }
    groups
}

/// Whether both ends of `p` lie on one run of sides that a boolean's outline
/// draws (#866): the outline closes it, as it did when the side was its own.
fn closed_by(p: &crate::pipeline::ExportPath, sides: &[Vec<Shape>]) -> bool {
    let (Some(a), Some(b)) = (p.segs.first(), p.segs.last()) else {
        return false;
    };
    let (a, b) = (a.start(), b.end());
    let on = |s: &Shape, q: Vec2| match s {
        Shape::Line(l) => l.distance_to(q) <= EXPORT_TOL,
        Shape::Arc(x) => x.closest_point(q).distance(q) <= EXPORT_TOL,
        Shape::Circle(c) => c.closest_point(q).distance(q) <= EXPORT_TOL,
        Shape::Cubic(c) => c.distance_to(q) <= EXPORT_TOL,
    };
    sides
        .iter()
        .any(|g| g.iter().any(|s| on(s, a)) && g.iter().any(|s| on(s, b)))
}

fn open_paths(layer: &ExportLayer, out: &mut Vec<Issue>) {
    if layer.operation.kind() != OperationKind::Cut {
        return;
    }
    let sides = joined(&layer.closing);
    for p in layer
        .paths
        .iter()
        .filter(|p| !p.closed && !closed_by(p, &sides))
    {
        out.push(Issue {
            severity: Severity::Error,
            kind: IssueKind::OpenPath,
            layer: layer.id,
            entities: p.entities(),
            message: format!(
                "layer \"{}\": open path on a Cut layer ({} segment(s))",
                layer.name,
                p.segs.len()
            ),
        });
    }
}

fn flat(layer: &ExportLayer) -> Vec<&PathSeg> {
    layer.paths.iter().flat_map(|p| &p.segs).collect()
}

/// How far apart two segments' boxes can be and still overlap, for the
/// duplicate check (#837): two lines on one line, or two arcs on one circle,
/// are within [`EXPORT_TOL`] of each other all along, and an arc's box is
/// worked out from its ends and the axes it crosses. Four times that is far
/// more than the check can need; more only costs a few more pairs.
const DUPLICATE_MARGIN: f64 = 4.0 * EXPORT_TOL;

/// Most candidate pairs kept at once; past it every pair is looked at, as
/// it was before the sweep (#837).
const MAX_CANDIDATE_PAIRS: usize = 8_000_000;

/// Calls `f(i, j)` with `i < j` in ascending (i, j) order for every pair of
/// `boxes` that [`apart`] doesn't rule out, and possibly for more. Boxes
/// sorted by their left edge are swept, so a pair far apart in x is never
/// looked at; a box that isn't a proper finite one is paired with all.
fn for_each_near_pair(boxes: &[Aabb], margin: f64, mut f: impl FnMut(usize, usize)) {
    let n = boxes.len();
    let proper = |b: &Aabb| {
        [b.min.x, b.min.y, b.max.x, b.max.y]
            .iter()
            .all(|v| v.is_finite())
            && b.min.x <= b.max.x
            && b.min.y <= b.max.y
    };
    let (mut fine, wild): (Vec<usize>, Vec<usize>) = (0..n).partition(|i| proper(&boxes[*i]));
    fine.sort_by(|a, b| boxes[*a].min.x.total_cmp(&boxes[*b].min.x).then(a.cmp(b)));
    let mut pairs: Vec<(u32, u32)> = Vec::new();
    let push = |a: usize, b: usize| (a.min(b) as u32, a.max(b) as u32);
    for (k, &a) in fine.iter().enumerate() {
        for &b in &fine[k + 1..] {
            if boxes[a].max.x + margin < boxes[b].min.x {
                break;
            }
            if !apart(&boxes[a], &boxes[b], margin) {
                pairs.push(push(a, b));
                if pairs.len() > MAX_CANDIDATE_PAIRS {
                    for i in 0..n {
                        for j in i + 1..n {
                            f(i, j);
                        }
                    }
                    return;
                }
            }
        }
    }
    for &w in &wild {
        for o in (0..n).filter(|o| *o != w && !(wild.contains(o) && *o < w)) {
            pairs.push(push(w, o));
        }
    }
    pairs.sort_unstable();
    for (i, j) in pairs {
        f(i as usize, j as usize);
    }
}

/// Whether two boxes are further apart than `margin` in x or y.
fn apart(a: &Aabb, b: &Aabb, margin: f64) -> bool {
    a.max.x + margin < b.min.x
        || b.max.x + margin < a.min.x
        || a.max.y + margin < b.min.y
        || b.max.y + margin < a.min.y
}

fn duplicates(layer: &ExportLayer, out: &mut Vec<Issue>) {
    let segs = flat(layer);
    let boxes: Vec<Aabb> = segs.iter().map(|s| s.shape.bbox()).collect();
    for_each_near_pair(&boxes, DUPLICATE_MARGIN, |i, j| {
        let (a, b) = (segs[i], segs[j]);
        if overlap(&a.shape, &b.shape) != Overlap::None {
            out.push(Issue {
                severity: Severity::Error,
                kind: IssueKind::DuplicateSegment,
                layer: layer.id,
                entities: vec![a.entity, b.entity],
                message: format!(
                    "layer \"{}\": duplicate or overlapping segments (double cut)",
                    layer.name
                ),
            });
        }
    });
}

/// The places where a layer's lines cross, and what is in them (#900).
#[derive(Default)]
struct Crossings {
    /// Each place once, by its cell on an `EXPORT_TOL` grid.
    places: BTreeSet<(i64, i64)>,
    entities: BTreeSet<EntityId>,
}

impl Crossings {
    fn add(&mut self, pair: [EntityId; 2], at: impl Iterator<Item = Vec2>) {
        for p in at {
            self.entities.extend(pair);
            // Three lines through one point, or two arc pieces of a Bézier
            // meeting on a line, are one place.
            let cell = |v: f64| (v / EXPORT_TOL).round() as i64;
            let (x, y) = (cell(p.x), cell(p.y));
            let near = (-1..=1).any(|dx| {
                (-1..=1).any(|dy| {
                    let at = (x.saturating_add(dx), y.saturating_add(dy));
                    self.places.contains(&at)
                })
            });
            if !near {
                self.places.insert((x, y));
            }
        }
    }

    /// One warning for the layer (SPEC §8).
    fn report(self, layer: &ExportLayer, out: &mut Vec<Issue>) {
        let n = self.places.len();
        if n > 0 {
            let s = if n == 1 { "" } else { "s" };
            out.push(Issue {
                severity: Severity::Warning,
                kind: IssueKind::SelfIntersection,
                layer: layer.id,
                entities: self.entities.into_iter().collect(),
                message: format!(
                    "layer \"{}\": segments intersect ({n} crossing{s})",
                    layer.name
                ),
            });
        }
    }
}

fn self_intersections(layer: &ExportLayer, made: &Pieces, out: &mut Vec<Issue>) {
    // Crossing lines do harm only where they are cut or scored (#900).
    if !matches!(
        layer.operation.kind(),
        OperationKind::Cut | OperationKind::DragKnife | OperationKind::Score
    ) {
        return;
    }
    // A gradient's hatch lines (#436) are the fill's texture, not the user's
    // paths: they run edge to edge and end on the outline, so every one
    // "crosses" it. Only the user's own paths can cross themselves (#777).
    let segs: Vec<&PathSeg> = layer
        .paths
        .iter()
        .filter(|p| !p.paint.as_ref().is_some_and(|q| q.hatch))
        .flat_map(|p| &p.segs)
        .collect();
    let boxes: Vec<_> = segs.iter().map(|s| s.shape.bbox()).collect();
    let touches_end = |s: &PathSeg, p: Vec2| {
        s.shape
            .ends()
            .is_some_and(|(a, b)| a.distance(p) <= EXPORT_TOL || b.distance(p) <= EXPORT_TOL)
    };
    // A Bézier is compared through its arc pieces, which take a while to
    // make: once each, not once per pair it is in (#837).
    let pieces: Vec<Option<Vec<Shape>>> = segs
        .iter()
        .map(|s| matches!(s.shape, Shape::Cubic(_)).then(|| made.shapes(&s.shape)))
        .collect();
    let points = |i: usize, j: usize| -> Vec<Vec2> {
        if pieces[i].is_none() && pieces[j].is_none() {
            return segs[i].shape.intersections(&segs[j].shape);
        }
        let one = |k: usize| pieces[k].clone().unwrap_or_else(|| vec![segs[k].shape]);
        let (pa, pb) = (one(i), one(j));
        pa.iter()
            .flat_map(|x| pb.iter().flat_map(move |y| x.intersections(y)))
            .collect()
    };
    let mut found = Crossings::default();
    for_each_near_pair(&boxes, EXPORT_TOL, |i, j| {
        let (a, b) = (segs[i], segs[j]);
        if apart(&boxes[i], &boxes[j], EXPORT_TOL) || overlap(&a.shape, &b.shape) != Overlap::None {
            return;
        }
        // Meeting at a shared endpoint is a join, not a crossing.
        let at = points(i, j)
            .into_iter()
            .filter(|&p| !(touches_end(a, p) && touches_end(b, p)));
        found.add([a.entity, b.entity], at);
    });
    found.report(layer, out);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::testutil::*;

    fn model(op: OperationKind, segs: Vec<PathSeg>) -> ExportModel {
        ExportModel {
            layers: vec![layer(op, segs)],
            ..Default::default()
        }
    }

    fn bed(origin: crate::profile::Origin) -> Bed {
        Bed {
            width_mm: 100.0,
            height_mm: 50.0,
            origin,
        }
    }

    fn bed_issues(segs: Vec<PathSeg>, b: &Bed) -> Vec<Issue> {
        validate_for(&model(OperationKind::Cut, segs), Some(b)).issues
    }

    /// Inside, exactly on the edge, and outside the bed (SPEC §8, #237).
    #[test]
    fn bed_check_inside_on_and_outside() {
        use crate::profile::Origin;
        let b = bed(Origin::BottomLeft);
        assert!(bed_issues(rect(1, 10.0, 10.0, 20.0, 20.0), &b).is_empty());
        // On the edge (and within tolerance of it) is inside.
        assert!(bed_issues(rect(1, 0.0, 0.0, 100.0, 50.0), &b).is_empty());
        assert!(bed_issues(rect(1, 0.0, 0.0, 100.0 + EXPORT_TOL / 2.0, 50.0), &b).is_empty());
        // Past it: one warning, naming exactly the offending entities.
        let issues = bed_issues(rect(1, 90.0, 10.0, 110.0, 20.0), &b);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].kind, IssueKind::OutsideBed);
        assert_eq!(issues[0].severity, Severity::Warning);
        assert!(
            !validate_for(
                &model(OperationKind::Cut, rect(1, 90.0, 10.0, 110.0, 20.0)),
                Some(&b)
            )
            .has_errors()
        );
        let ids: Vec<u64> = issues[0].entities.iter().map(|e| e.get()).collect();
        assert!(
            ids.contains(&2),
            "the right-hand side crosses the edge: {ids:?}"
        );
        assert!(
            !ids.contains(&4),
            "the left-hand side stays inside: {ids:?}"
        );
        // No bed, no check.
        assert!(
            validate(&model(OperationKind::Cut, rect(1, 90.0, 10.0, 110.0, 20.0)))
                .issues
                .is_empty()
        );
    }

    /// The bed is the same rectangle whichever corner is the machine origin.
    #[test]
    fn bed_check_ignores_the_origin_corner() {
        use crate::profile::Origin;
        let part = rect(1, 10.0, 10.0, 30.0, 20.0);
        for o in Origin::ALL {
            assert!(bed_issues(part.clone(), &bed(o)).is_empty(), "{o:?}");
        }
        // Below the origin is off the bed for every corner.
        let below = rect(1, 10.0, -20.0, 30.0, -10.0);
        for o in Origin::ALL {
            assert_eq!(bed_issues(below.clone(), &bed(o)).len(), 1, "{o:?}");
        }
    }

    #[test]
    fn closed_rectangle_is_clean() {
        let r = validate(&model(OperationKind::Cut, rect(1, 0.0, 0.0, 10.0, 10.0)));
        assert!(r.issues.is_empty(), "{:?}", r.issues);
    }

    #[test]
    fn open_path_is_an_error_on_cut_only() {
        let mut segs = rect(1, 0.0, 0.0, 10.0, 10.0);
        segs.pop();
        let r = validate(&model(OperationKind::Cut, segs.clone()));
        let issue = r.of_kind(IssueKind::OpenPath).next().unwrap();
        assert_eq!(issue.severity, Severity::Error);
        assert_eq!(issue.entities.len(), 3);
        assert!(r.has_errors());
        // An open path is normal for a Draw layer.
        assert!(
            validate(&model(OperationKind::Draw, segs))
                .issues
                .is_empty()
        );
    }

    #[test]
    fn duplicate_and_collinear_overlap_are_errors() {
        let mut segs = rect(1, 0.0, 0.0, 10.0, 10.0);
        segs.push(seg(9, (0.0, 0.0), (5.0, 0.0))); // lies on edge 1
        let r = validate(&model(OperationKind::Cut, segs));
        let d: Vec<_> = r.of_kind(IssueKind::DuplicateSegment).collect();
        assert_eq!(d.len(), 1);
        assert!(d[0].entities.contains(&EntityId::new(9)));
        assert!(d[0].entities.contains(&EntityId::new(1)));
        assert_eq!(d[0].severity, Severity::Error);
    }

    fn crossings(r: &Report) -> Vec<&Issue> {
        r.of_kind(IssueKind::SelfIntersection).collect()
    }

    /// An X of two lines: one crossing.
    fn cross() -> Vec<PathSeg> {
        vec![
            seg(1, (0.0, 0.0), (10.0, 10.0)),
            seg(2, (0.0, 10.0), (10.0, 0.0)),
        ]
    }

    /// #900: only a layer that cuts or scores is told of crossings.
    #[test]
    fn only_cutting_and_scoring_layers_warn_of_crossings() {
        use OperationKind as Op;
        for (op, warns) in [
            (Op::Cut, true),
            (Op::DragKnife, true),
            (Op::Score, true),
            (Op::Draw, false),
            (Op::Engrave, false),
            (Op::Reference, false),
        ] {
            let r = validate(&model(op, cross()));
            assert_eq!(crossings(&r).len(), usize::from(warns), "{op:?}");
        }
    }

    /// #900: the same crossing on a Cut and a Draw layer is told once, for
    /// the Cut layer.
    #[test]
    fn the_same_crossing_is_told_for_the_cut_layer_only() {
        let mut m = model(OperationKind::Draw, cross());
        let mut cut = layer(OperationKind::Cut, cross());
        cut.id = LayerId::new(2);
        cut.name = "cuts".into();
        m.layers.push(cut);
        let r = validate(&m);
        let x = crossings(&r);
        assert_eq!(x.len(), 1);
        assert_eq!(x[0].layer, LayerId::new(2));
        assert_eq!(
            x[0].message,
            "layer \"cuts\": segments intersect (1 crossing)"
        );
    }

    /// #900: one warning for the layer, counting the places that cross, and
    /// naming each object in them once.
    #[test]
    fn one_warning_for_a_layer_counts_its_crossings() {
        // Three lines through (5, 5), and one more crossing all three.
        let mut segs = cross();
        segs.push(seg(3, (0.0, 5.0), (10.0, 5.0)));
        segs.push(seg(4, (8.0, -1.0), (8.0, 11.0)));
        let r = validate(&model(OperationKind::Cut, segs));
        let x = crossings(&r);
        assert_eq!(x.len(), 1);
        assert_eq!(
            x[0].message,
            "layer \"L\": segments intersect (4 crossings)"
        );
        assert_eq!(x[0].entities, [1, 2, 3, 4].map(EntityId::new));
    }

    #[test]
    fn crossing_is_a_warning_but_a_shared_corner_is_not() {
        // Bow-tie: two crossing diagonals closed by two edges.
        let segs = vec![
            seg(1, (0.0, 0.0), (10.0, 10.0)),
            seg(2, (10.0, 10.0), (10.0, 0.0)),
            seg(3, (10.0, 0.0), (0.0, 10.0)),
            seg(4, (0.0, 10.0), (0.0, 0.0)),
        ];
        let r = validate(&model(OperationKind::Cut, segs));
        let x: Vec<_> = r.of_kind(IssueKind::SelfIntersection).collect();
        assert_eq!(x.len(), 1);
        assert_eq!(x[0].severity, Severity::Warning);
        assert!(!r.has_errors());
    }

    /// #777: the hatch lines of a gradient end on the outline and cross the
    /// box's sides, and are not a crossing of the user's paths; a real
    /// bow-tie still is.
    #[test]
    fn hatch_lines_do_not_cross_but_a_users_bow_tie_still_does() {
        use crate::pipeline::{ExportPath, Paint};
        let hatch_line = |id, a, b| ExportPath {
            segs: vec![seg(id, a, b)],
            closed: false,
            paint: Some(Paint {
                stroke: [0, 0, 0],
                width: 0.1,
                opacity: 1.0,
                pen: None,
                line: locus_stroke::LineStyle::default(),
                hatch: true,
            }),
        };
        // A box, with three hatch lines through it (and past its sides).
        let mut m = model(OperationKind::Cut, rect(1, 0.0, 0.0, 10.0, 10.0));
        m.layers[0].paths.extend([
            hatch_line(10, (-1.0, 2.0), (11.0, 2.0)),
            hatch_line(11, (-1.0, 5.0), (11.0, 5.0)),
            hatch_line(12, (5.0, -1.0), (5.0, 11.0)),
        ]);
        let r = validate(&m);
        assert_eq!(r.of_kind(IssueKind::SelfIntersection).count(), 0);
        // The same layer with a bow-tie of the user's own still warns, and
        // only for the bow-tie.
        m.layers[0].paths.extend(crate::pipeline::chain(vec![
            seg(20, (20.0, 0.0), (30.0, 10.0)),
            seg(21, (30.0, 10.0), (30.0, 0.0)),
            seg(22, (30.0, 0.0), (20.0, 10.0)),
            seg(23, (20.0, 10.0), (20.0, 0.0)),
        ]));
        let r = validate(&m);
        let x: Vec<_> = r.of_kind(IssueKind::SelfIntersection).collect();
        assert_eq!(x.len(), 1);
        assert!(x[0].entities.contains(&EntityId::new(20)));
    }

    #[test]
    fn degenerate_is_reported() {
        let mut m = model(OperationKind::Cut, rect(1, 0.0, 0.0, 10.0, 10.0));
        m.layers[0].degenerate.push(EntityId::new(42));
        let r = validate(&m);
        let d = r.of_kind(IssueKind::Degenerate).next().unwrap();
        assert_eq!(d.entities, vec![EntityId::new(42)]);
    }

    /// The checks as they were before the sweep (#837): every pair.
    fn duplicates_all_pairs(layer: &ExportLayer, out: &mut Vec<Issue>) {
        let segs = flat(layer);
        for (i, a) in segs.iter().enumerate() {
            for b in &segs[i + 1..] {
                if overlap(&a.shape, &b.shape) != Overlap::None {
                    out.push(Issue {
                        severity: Severity::Error,
                        kind: IssueKind::DuplicateSegment,
                        layer: layer.id,
                        entities: vec![a.entity, b.entity],
                        message: "dup".to_owned(),
                    });
                }
            }
        }
    }

    fn self_intersections_all_pairs(layer: &ExportLayer, out: &mut Vec<Issue>) {
        let segs: Vec<&PathSeg> = layer
            .paths
            .iter()
            .filter(|p| !p.paint.as_ref().is_some_and(|q| q.hatch))
            .flat_map(|p| &p.segs)
            .collect();
        let boxes: Vec<_> = segs.iter().map(|s| s.shape.bbox()).collect();
        let touches_end = |s: &PathSeg, p: Vec2| {
            s.shape
                .ends()
                .is_some_and(|(a, b)| a.distance(p) <= EXPORT_TOL || b.distance(p) <= EXPORT_TOL)
        };
        let mut found = Crossings::default();
        for i in 0..segs.len() {
            for j in i + 1..segs.len() {
                let (a, b) = (segs[i], segs[j]);
                let (ba, bb) = (boxes[i], boxes[j]);
                if ba.max.x + EXPORT_TOL < bb.min.x
                    || bb.max.x + EXPORT_TOL < ba.min.x
                    || ba.max.y + EXPORT_TOL < bb.min.y
                    || bb.max.y + EXPORT_TOL < ba.min.y
                    || overlap(&a.shape, &b.shape) != Overlap::None
                {
                    continue;
                }
                let at = a
                    .shape
                    .intersections(&b.shape)
                    .into_iter()
                    .filter(|&p| !(touches_end(a, p) && touches_end(b, p)));
                found.add([a.entity, b.entity], at);
            }
        }
        found.report(layer, out);
    }

    /// A small deterministic generator, so a failing model can be rerun.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 11) as f64) / ((1u64 << 53) as f64)
        }
        fn pick(&mut self, n: usize) -> usize {
            ((self.next() * n as f64) as usize).min(n - 1)
        }
    }

    /// Random pieces of every kind, many on the same lines and circles and
    /// within and just outside the tolerance of each other, some not finite.
    fn random_layer(r: &mut Lcg, n: usize) -> ExportLayer {
        use locus_geom::{Arc, Circle, Cubic, Line};
        let tol = EXPORT_TOL;
        let grid = |r: &mut Lcg| f64::from(r.pick(6) as u32) * 10.0;
        let jitter = |r: &mut Lcg| match r.pick(5) {
            0 => 0.0,
            1 => tol * 0.9,
            2 => tol * 1.1,
            3 => -tol * 0.99,
            _ => tol * 3.0,
        };
        let mut segs = Vec::new();
        for id in 0..n {
            let (x, y) = (grid(r), grid(r));
            let shape = match r.pick(7) {
                0 | 1 => Shape::Line(Line::new(
                    Vec2::new(x + jitter(r), y + jitter(r)),
                    Vec2::new(grid(r) + jitter(r), y + jitter(r)),
                )),
                2 => Shape::Line(Line::new(
                    Vec2::new(x, y),
                    Vec2::new(x + 20.0 * r.next(), y + 20.0 * r.next()),
                )),
                3 => {
                    let c = Vec2::new(x + jitter(r), y + jitter(r));
                    let rad = 5.0 + 5.0 * f64::from(r.pick(2) as u32) + jitter(r);
                    Shape::Circle(Circle {
                        center: c,
                        radius: rad,
                    })
                }
                4 => {
                    let c = Vec2::new(x + jitter(r), y + jitter(r));
                    let rad = 5.0 + 5.0 * f64::from(r.pick(2) as u32);
                    let a0 = r.next() * std::f64::consts::TAU;
                    let a1 = a0 + 0.3 + r.next() * 5.0;
                    Shape::Arc(Arc {
                        center: c,
                        start: c + Vec2::from_angle(a0) * (rad + jitter(r)),
                        end: c + Vec2::from_angle(a1) * (rad + jitter(r)),
                    })
                }
                5 => Shape::Cubic(Cubic {
                    p0: Vec2::new(x, y),
                    c0: Vec2::new(x + 7.0, y + 9.0 * r.next()),
                    c1: Vec2::new(x + 12.0, y - 9.0 * r.next()),
                    p1: Vec2::new(x + 20.0, y + 3.0),
                }),
                _ => match r.pick(4) {
                    0 => Shape::Line(Line::new(Vec2::new(f64::NAN, y), Vec2::new(x, y))),
                    1 => Shape::Line(Line::new(Vec2::new(x, y), Vec2::new(f64::INFINITY, y))),
                    2 => Shape::Line(Line::new(Vec2::new(x, y), Vec2::new(x, y))),
                    _ => Shape::Line(Line::new(Vec2::new(x, y), Vec2::new(x, y + 20.0))),
                },
            };
            segs.push(PathSeg {
                entity: EntityId::new(id as u64 + 1),
                shape,
                reversed: false,
            });
        }
        layer(OperationKind::Cut, segs)
    }

    /// #837: the sweep finds the same issues in the same order as every
    /// pair did, on random models and a few edge ones.
    #[test]
    fn the_sweep_finds_what_every_pair_found() {
        let mut found = 0;
        for seed in 0..300u64 {
            let mut r = Lcg(seed + 1);
            let n = 2 + r.pick(60);
            let l = random_layer(&mut r, n);
            let (mut new, mut old) = (Vec::new(), Vec::new());
            duplicates(&l, &mut new);
            self_intersections(&l, &Pieces::default(), &mut new);
            duplicates_all_pairs(&l, &mut old);
            self_intersections_all_pairs(&l, &mut old);
            let key = |v: &[Issue]| -> Vec<(IssueKind, Vec<EntityId>)> {
                v.iter().map(|i| (i.kind, i.entities.clone())).collect()
            };
            assert_eq!(key(&new), key(&old), "seed {seed}");
            found += new.len();
        }
        assert!(
            found > 500,
            "the models must have issues to compare: {found}"
        );
    }

    /// Pairs just inside and just outside the tolerance, zero-width and
    /// zero-height boxes, and a box that isn't a number.
    #[test]
    fn the_sweep_keeps_pairs_at_the_edge_of_the_tolerance() {
        let t = EXPORT_TOL;
        let mut cases: Vec<Vec<PathSeg>> = Vec::new();
        for gap in [0.0, t * 0.5, t * 0.99, t, t * 1.01, t * 2.0, t * 5.0] {
            cases.push(vec![
                seg(1, (0.0, 0.0), (10.0, 0.0)),
                seg(2, (5.0, gap), (15.0, gap)),
            ]);
            cases.push(vec![
                seg(1, (0.0, 0.0), (0.0, 10.0)),
                seg(2, (gap, 5.0), (gap, 15.0)),
            ]);
            cases.push(vec![
                seg(1, (0.0, 0.0), (10.0, 0.0)),
                seg(2, (10.0 + gap, 0.0), (20.0, 0.0)),
            ]);
            cases.push(vec![
                seg(1, (0.0, 0.0), (10.0, 10.0)),
                seg(2, (5.0 + gap, 5.0), (15.0, 15.0)),
            ]);
        }
        cases.push(vec![
            seg(1, (0.0, 0.0), (0.0, 0.0)),
            seg(2, (0.0, 0.0), (10.0, 0.0)),
        ]);
        cases.push(vec![
            seg(1, (f64::NAN, 0.0), (10.0, 0.0)),
            seg(2, (0.0, 0.0), (10.0, 0.0)),
            seg(3, (f64::INFINITY, 0.0), (f64::NEG_INFINITY, 0.0)),
        ]);
        for (k, segs) in cases.into_iter().enumerate() {
            let l = layer(OperationKind::Cut, segs);
            let (mut new, mut old) = (Vec::new(), Vec::new());
            duplicates(&l, &mut new);
            self_intersections(&l, &Pieces::default(), &mut new);
            duplicates_all_pairs(&l, &mut old);
            self_intersections_all_pairs(&l, &mut old);
            let key = |v: &[Issue]| -> Vec<(IssueKind, Vec<EntityId>)> {
                v.iter().map(|i| (i.kind, i.entities.clone())).collect()
            };
            assert_eq!(key(&new), key(&old), "case {k}");
        }
    }

    /// #837, the worst case for the sweep: thousands of long parallel lines
    /// whose boxes all overlap in x, so nothing is skipped by x. It must not
    /// be slower than every pair was (measured with `--nocapture`).
    #[test]
    fn the_worst_case_for_the_sweep_is_not_slower() {
        let segs: Vec<PathSeg> = (0..4000u64)
            .map(|i| seg(i + 1, (0.0, i as f64 * 0.5), (1000.0, i as f64 * 0.5 + 0.2)))
            .collect();
        let l = layer(OperationKind::Cut, segs);
        let time = |f: &dyn Fn(&ExportLayer, &mut Vec<Issue>)| {
            let mut out = Vec::new();
            let t = std::time::Instant::now();
            f(&l, &mut out);
            (t.elapsed().as_secs_f64() * 1e3, out.len())
        };
        let (new_d, n1) = time(&duplicates);
        let (old_d, o1) = time(&duplicates_all_pairs);
        let (new_s, n2) = time(&|l, out| self_intersections(l, &Pieces::default(), out));
        let (old_s, o2) = time(&self_intersections_all_pairs);
        println!(
            "#837 worst case: duplicates new {new_d:.0} ms, old {old_d:.0} ms; self-intersections new {new_s:.0} ms, old {old_s:.0} ms"
        );
        assert_eq!((n1, n2), (o1, o2));
        assert!(new_d <= old_d * 1.5 + 50.0 && new_s <= old_s * 1.5 + 50.0);
    }
}

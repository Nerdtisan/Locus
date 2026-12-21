// SPDX-License-Identifier: AGPL-3.0-or-later

//! Export validation with a structured report (SPEC §8 Validation, #126).
//!
//! Pure function of the [`ExportModel`]; the document is never touched (§11).
//! Each issue carries the entity IDs a UI should highlight.

use crate::overlap::{Overlap, overlap};
use crate::pipeline::{ExportLayer, ExportModel, PathSeg, Reach};
use crate::profile::Bed;
use locus_doc::{EngraveMode, EntityId, LayerId, Operation, OperationKind};
use locus_geom::{EXPORT_TOL, Vec2};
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
    /// Objects whose outline is hidden (#698): their fill goes out, their
    /// outline isn't drawn, cut or scored.
    HiddenStroke,
    /// An Intersect has no area because its shapes don't overlap (#708):
    /// the shapes go out as they are.
    EmptyIntersect,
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
    let mut issues = Vec::new();
    for layer in &model.layers {
        degenerate(layer, &mut issues);
        hidden_strokes(layer, &mut issues);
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
        self_intersections(layer, &mut issues);
        if let Some(bed) = bed {
            outside_bed(layer, bed, &mut issues);
        }
    }
    Report { issues }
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

fn open_paths(layer: &ExportLayer, out: &mut Vec<Issue>) {
    if layer.operation.kind() != OperationKind::Cut {
        return;
    }
    for p in layer.paths.iter().filter(|p| !p.closed) {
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

fn duplicates(layer: &ExportLayer, out: &mut Vec<Issue>) {
    let segs = flat(layer);
    for (i, a) in segs.iter().enumerate() {
        for b in &segs[i + 1..] {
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
        }
    }
}

fn self_intersections(layer: &ExportLayer, out: &mut Vec<Issue>) {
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
            // Meeting at a shared endpoint is a join, not a crossing.
            let crossing = a
                .shape
                .intersections(&b.shape)
                .into_iter()
                .any(|p| !(touches_end(a, p) && touches_end(b, p)));
            if crossing {
                out.push(Issue {
                    severity: Severity::Warning,
                    kind: IssueKind::SelfIntersection,
                    layer: layer.id,
                    entities: vec![a.entity, b.entity],
                    message: format!("layer \"{}\": segments intersect", layer.name),
                });
            }
        }
    }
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
}

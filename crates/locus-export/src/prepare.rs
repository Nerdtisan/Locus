// SPDX-License-Identifier: AGPL-3.0-or-later

//! The shared "always through validation" front door for every exporter
//! (SPEC §8 pipeline, #128): collect → optional auto-fix → operation
//! transforms (kerf, blade offset, hatch) → validate → order.
//!
//! The app's pre-export panel and `locus-cli` both call this, so they cannot
//! disagree about what is wrong or what a fix does. The document is read only.

use crate::covered::{LeaveOut, Rule, work_out};
use crate::fix::{Fix, autofix};
use crate::ops::apply_operations;
use crate::order::order;
use crate::pipeline::{ExportLayer, ExportModel, ExportPath, GradientsAs, Reach};
use crate::profile::{MachineKind, MachineProfile};
use crate::validate::{Issue, IssueKind, Report, Severity, covered_note, validate_counted};
use locus_doc::{Document, LayerId};
use locus_geom::Aabb;
use locus_region::Area;
use std::collections::{BTreeMap, BTreeSet};

/// Result of preparing a document for export.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    /// Geometry ready for any writer (ordered; auto-fixed if requested).
    pub model: ExportModel,
    /// Fixes applied to `model` (empty unless `auto_fix`).
    pub fixes: Vec<Fix>,
    /// Validation of `model` as returned: after the fixes when `auto_fix`.
    pub report: Report,
    /// Gradients with no hatch settings, left as gradients when the file
    /// asks for hatch lines (#649); 0 otherwise.
    pub unhatched: usize,
    /// Gradient fills in the document, before any became lines: SVG, PDF
    /// and PNG ask "Gradients as" when there are any (#649).
    pub gradients: usize,
    /// Draw lines with a part that a fill above hides (#877), whether it was
    /// left out or not: the choice is offered when there are any.
    pub covered: usize,
    /// With the lines of a picture left out (SVG, PDF, PNG with no machine),
    /// how many lines still have a hidden end or edge in the file (#877).
    pub left_under: usize,
    /// Where lines were trimmed at the edge: each layer's cover, for Machine
    /// preview's width bands, which stop there too.
    pub under: BTreeMap<LayerId, std::sync::Arc<Area>>,
    /// The regions this export searched the whole drawing for, when it
    /// needed any. A caller that keeps regions between edits compares them
    /// with these (#811).
    pub searched: Option<std::sync::Arc<Vec<locus_region::Region>>>,
}

impl Prepared {
    /// Blocking errors remain: exporters must refuse unless the user overrides.
    #[must_use]
    pub fn blocked(&self) -> bool {
        self.report.has_errors()
    }
}

/// The one rule for whether validation errors stop an export (SPEC §8, #809):
/// they do, unless the user (the app's tickbox) or the caller (`--force`,
/// MCP's `force`) chose to export anyway. `errors` is the built-in report's
/// or a validator plugin's. A file that can't be written at all is not a
/// validation error and still fails in its exporter.
#[must_use]
pub fn stops_export(errors: bool, override_errors: bool) -> bool {
    errors && !override_errors
}

/// Collect, optionally fix, validate and order the document's export geometry.
#[must_use]
pub fn prepare(doc: &Document, auto_fix: bool) -> Prepared {
    prepare_for(doc, auto_fix, None)
}

/// [`prepare`] for a machine profile (SPEC §7): its colour mapping is applied
/// to the layers before validation and ordering.
#[must_use]
pub fn prepare_for(doc: &Document, auto_fix: bool, profile: Option<&MachineProfile>) -> Prepared {
    prepare_with(doc, auto_fix, profile, GradientsAs::Gradient)
}

/// [`prepare_for`] with the file's "Gradients as" choice (#649), which SVG,
/// PDF and PNG take: the other formats pass [`GradientsAs::Gradient`].
#[must_use]
pub fn prepare_with(
    doc: &Document,
    auto_fix: bool,
    profile: Option<&MachineProfile>,
    gradients: GradientsAs,
) -> Prepared {
    prepare_export(doc, auto_fix, profile, gradients, false)
}

/// [`prepare_with`] with the other choice a file takes: **Leave out covered
/// lines** (#877), which trims the parts of Draw lines that fills above them
/// hide ([`crate::covered`]). A caller whose file a machine draws with no
/// profile (DXF, the preview) passes [`LeaveOut::AtTheEdge`].
#[must_use]
pub fn prepare_export(
    doc: &Document,
    auto_fix: bool,
    profile: Option<&MachineProfile>,
    gradients: GradientsAs,
    leave_out: impl Into<LeaveOut>,
) -> Prepared {
    let machine = profile.filter(|p| p.is_machine());
    let leave_out = match leave_out.into() {
        LeaveOut::Hidden | LeaveOut::HiddenInPixels if machine.is_some() => LeaveOut::AtTheEdge,
        other => other,
    };
    let rule = Rule::Machine {
        outlines: machine.is_some_and(|p| p.keeps_fills() && p.machine != MachineKind::Plotter),
    };
    let (mut model, searched) = crate::pipeline::collect_searched(doc);
    if let Some(p) = profile {
        p.apply(&mut model);
    }
    // A pen plotter draws lines, not fills: a hatched gradient is its lines
    // (#436, ADR 0019 decision 4). So is one set to lines in every format
    // (#599).
    let plotter = profile.is_some_and(|p| p.machine == MachineKind::Plotter);
    // A pen plotter draws the dots (#1043). Any other file that keeps a Draw
    // layer's colours keeps its halftones too (#1078).
    if plotter {
        model.pen_halftones();
    }
    if plotter || profile.is_some_and(|p| !p.keeps_fills()) {
        model.drop_halftones();
    }
    let gradient_fills = model.fills.iter().filter(|f| f.gradient.is_some()).count();
    let unhatched = model.hatch_fills_as(plotter, gradients);
    // Nor has it opacity: its strokes stay apart, in the order that travels
    // least (#619).
    if plotter {
        for l in &mut model.layers {
            l.merged.clear();
        }
    }
    // Nor does a lines-only format take a plain fill: of a hidden outline
    // with nothing else, nothing goes out (#698).
    if plotter || profile.is_some_and(|p| !p.keeps_fills()) {
        for u in model.layers.iter_mut().flat_map(|l| &mut l.unstroked) {
            if u.reach == Reach::Fill {
                u.reach = Reach::Nothing;
            }
        }
    }
    let fixes = if auto_fix {
        autofix(&mut model)
    } else {
        Vec::new()
    };
    // Styled machine layers cut the stroke outline (#428), before kerf and
    // hatch, so those apply to what is cut.
    crate::pipeline::apply_stroke_styles(&mut model);
    // SPEC §8: operation transforms before validation, so what is checked
    // is what will be cut.
    apply_operations(&mut model);
    // Halftone dots as a pen or an engraver marks them (#1043).
    crate::marks::mark_dots(&mut model, profile.and_then(MachineProfile::plot_pen));
    // The job placed on the bed (SPEC §7, #443), before the bed check.
    if let Some((offset, bed)) = placement(doc, profile) {
        model.translate(offset);
        model.frame = Some(bed.rect());
    }
    // Once for the check and the bed preview, after everything that moves
    // or reshapes a curve.
    model.make_pieces();
    // Validate before ordering: the order stage only permutes and re-starts paths.
    let hidden = work_out(&model, rule);
    let mut covered = hidden.count();
    let mut report = validate_counted(&model, profile.and_then(|p| p.bed.as_ref()), covered);
    // Never silent (#620): a gradient too dense to hatch says so.
    for (layer, entities, e) in &model.too_dense {
        report.issues.push(Issue {
            severity: Severity::Warning,
            kind: IssueKind::GradientHatch,
            layer: *layer,
            entities: entities.clone(),
            message: format!("gradient hatch left out: {e}"),
        });
    }
    for (layer, entities, e) in &model.too_many_dots {
        report.issues.push(Issue {
            severity: Severity::Warning,
            kind: IssueKind::HalftoneDots,
            layer: *layer,
            entities: entities.clone(),
            message: format!("halftone left out: {e}"),
        });
    }
    // A picture is trimmed after the checks, which are about the drawing's
    // own paths (#877). A machine's file is never one a plotter fills here.
    let mut left_under = 0;
    if matches!(leave_out, LeaveOut::Hidden | LeaveOut::HiddenInPixels) {
        let square = leave_out == LeaveOut::Hidden;
        let picture = work_out(&model, Rule::Picture { square });
        left_under = hidden.left_by(&picture);
        picture.apply(&mut model);
    }
    // A pen plotter draws wide strokes as outline and hatch (#578). After
    // the checks, which are about the drawing's own paths.
    if let Some(pen) = profile.and_then(MachineProfile::plot_pen) {
        for (layer, entity) in crate::plot::plot_strokes(&mut model, pen) {
            report.issues.push(Issue {
                severity: Severity::Warning,
                kind: IssueKind::PlotFill,
                layer,
                entities: vec![entity],
                message: "too many lines to fill a wide stroke: plotted as its outline only; \
                          use a wider pen in the machine profile, or a thinner stroke"
                    .to_owned(),
            });
        }
    }
    // What a machine draws is trimmed as it is written: after a wide stroke
    // has become outline and hatch, so neither reaches inside (#877).
    let drawn = if profile.and_then(MachineProfile::plot_pen).is_some() {
        let drawn = work_out(&model, rule);
        let all = hidden.count_with(&model, &drawn);
        if all != covered {
            covered = all;
            report.issues.retain(|i| i.kind != IssueKind::CoveredLines);
            covered_note(&model, covered, &mut report.issues);
        }
        drawn
    } else {
        hidden
    };
    let mut under = BTreeMap::new();
    if leave_out == LeaveOut::AtTheEdge {
        under = drawn.apply(&mut model);
    }
    if leave_out != LeaveOut::Nothing {
        report.issues.retain(|i| i.kind != IssueKind::CoveredLines);
    }
    hole_issues(&model, &mut report.issues);
    dot_issues(&model, &mut report.issues);
    order(&mut model);
    model.place_holes();
    Prepared {
        model,
        fixes,
        report,
        unhatched,
        gradients: gradient_fills,
        covered,
        left_under,
        under,
        searched: searched.map(std::sync::Arc::new),
    }
}

/// Above this many holes in one file, the export warns (#1043). It never
/// blocks.
pub const MANY_HOLES: usize = 1000;

/// The layer's other lines that cross a hole (#1043): an open line, a
/// letter or another shape's line that ends inside a halftone. Holes aren't
/// compared with each other, which can't cross.
fn crossed_holes(l: &ExportLayer) -> Option<Issue> {
    let mut holes: Vec<(Aabb, &ExportPath)> = l
        .holes
        .iter()
        .flatten()
        .filter_map(|h| Some((h.bbox()?, h)))
        .collect();
    holes.sort_by(|a, b| a.0.min.x.total_cmp(&b.0.min.x));
    let widest = holes
        .iter()
        .map(|(b, _)| b.max.x - b.min.x)
        .fold(0.0, f64::max);
    let mut crossed = BTreeSet::new();
    let mut entities = Vec::new();
    for seg in l.paths.iter().flat_map(|p| &p.segs) {
        for piece in seg.shape.pieces() {
            let at = piece.bbox();
            let from = holes.partition_point(|(b, _)| b.min.x < at.min.x - widest);
            for (i, (b, hole)) in holes.iter().enumerate().skip(from) {
                if b.min.x > at.max.x {
                    break;
                }
                let apart = b.max.x < at.min.x || b.min.y > at.max.y || b.max.y < at.min.y;
                if !apart
                    && hole
                        .segs
                        .iter()
                        .any(|s| !s.shape.intersections(&piece).is_empty())
                {
                    crossed.insert(i);
                    entities.push(seg.entity);
                }
            }
        }
    }
    entities.sort_unstable();
    entities.dedup();
    let n = crossed.len();
    let s = if n == 1 { "" } else { "s" };
    (n > 0).then(|| Issue {
        severity: Severity::Warning,
        kind: IssueKind::SelfIntersection,
        layer: l.id,
        entities,
        message: format!("lines cross {n} halftone hole{s} or slot{s}"),
    })
}

/// What the holes of halftones come to, and which dots are missing from them,
/// by layer (#1043). Called while the holes are still apart from the paths.
fn hole_issues(model: &ExportModel, issues: &mut Vec<Issue>) {
    let all: usize = model
        .layers
        .iter()
        .filter(|l| !l.hole_notes.is_empty())
        .flat_map(|l| &l.holes)
        .map(Vec::len)
        .sum();
    for l in &model.layers {
        if l.hole_notes.is_empty() {
            continue;
        }
        if let Some(issue) = crossed_holes(l) {
            issues.push(issue);
        }
        let kind = |slots: bool, holes: bool| match (slots, holes) {
            (true, false) => "slots",
            (true, true) => "holes and slots",
            _ => "holes",
        };
        let what = kind(
            l.hole_notes.iter().any(|n| n.slots),
            l.hole_notes.iter().any(|n| !n.slots),
        );
        let mut say = |severity, message| {
            issues.push(Issue {
                severity,
                kind: IssueKind::HalftoneHoles,
                layer: l.id,
                entities: l
                    .hole_notes
                    .iter()
                    .flat_map(|n| n.entities.iter().copied())
                    .collect(),
                message,
            });
        };
        let count: usize = l.holes.iter().map(Vec::len).sum();
        if all > MANY_HOLES && count > 0 {
            let length: f64 = l
                .holes
                .iter()
                .flatten()
                .flat_map(|p| &p.segs)
                .map(|s| s.shape.length())
                .sum();
            say(
                Severity::Warning,
                format!(
                    "{} halftone {what}, {:.1} m of cutting",
                    count,
                    length / 1000.0
                ),
            );
        }
        for (slots, one) in [(false, "dot"), (true, "slot")] {
            let small: usize = l
                .hole_notes
                .iter()
                .filter(|n| n.slots == slots)
                .map(|n| n.small)
                .sum();
            if small > 0 {
                let s = if small == 1 { "" } else { "s" };
                say(
                    Severity::Warning,
                    format!("{small} halftone {one}{s} left out: too small to cut"),
                );
            }
        }
        // By design, so only said: what the file differs from the screen by.
        let edge: usize = l.hole_notes.iter().map(|n| n.edge).sum();
        if edge > 0 {
            say(
                Severity::Info,
                format!(
                    "{edge} halftone dot{} left out to keep a solid edge",
                    if edge == 1 { "" } else { "s" }
                ),
            );
        }
        let smaller: usize = l.hole_notes.iter().map(|n| n.smaller).sum();
        if smaller > 0 {
            let notes = l.hole_notes.iter().filter(|n| n.smaller > 0);
            let why = crate::halftone::to_keep(notes.map(|n| n.keep));
            say(
                Severity::Info,
                format!(
                    "{smaller} halftone {} cut smaller than shown, {why}",
                    if smaller == 1 {
                        // "holes" or "slots"; of both, either.
                        what.split(' ').next().unwrap_or(what).trim_end_matches('s')
                    } else {
                        what
                    }
                ),
            );
        }
    }
}

/// What the file does with the dots of halftones it draws or engraves
/// (#1043), by layer.
fn dot_issues(model: &ExportModel, issues: &mut Vec<Issue>) {
    for l in &model.layers {
        if l.dot_notes.is_empty() {
            continue;
        }
        let mut say = |severity, message| {
            issues.push(Issue {
                severity,
                kind: IssueKind::HalftoneMarks,
                layer: l.id,
                entities: l
                    .dot_notes
                    .iter()
                    .flat_map(|n| n.entities.iter().copied())
                    .collect(),
                message,
            });
        };
        let kind = match (
            l.dot_notes.iter().any(|n| n.lines),
            l.dot_notes.iter().any(|n| !n.lines),
        ) {
            (true, false) => "lines",
            (true, true) => "dots and lines",
            _ => "dots",
        };
        // "3 halftone lines"; of both kinds, one of either is a dot.
        let dots = |n: usize| match (n, kind) {
            (1, "lines") => "line",
            (1, _) => "dot",
            _ => kind,
        };
        if l.dot_notes.iter().any(|n| !n.pen) {
            say(
                Severity::Info,
                format!("halftone: only the {kind} are engraved"),
            );
        }
        let touched: usize = l.dot_notes.iter().map(|n| n.touched).sum();
        if touched > 0 {
            say(
                Severity::Info,
                format!(
                    "{touched} halftone {} no wider than the pen: drawn one pen wide, wider than \
                     shown",
                    dots(touched)
                ),
            );
        }
        let single: usize = l.dot_notes.iter().map(|n| n.single).sum();
        if single > 0 {
            say(
                Severity::Info,
                format!("{single} halftone {} engraved as one line", dots(single)),
            );
        }
        if l.dot_notes.iter().any(|n| n.over && n.pen) {
            say(Severity::Warning, crate::marks::over_words(true, kind));
        }
        if l.dot_notes.iter().any(|n| n.over && !n.pen) {
            say(Severity::Warning, crate::marks::over_words(false, kind));
        }
    }
}

/// The job's placement, when it applies: the document has one and the
/// profile has a bed (SPEC §7, #443). Export then moves the design by the
/// offset and writes the whole bed as the page, so the job lands where it
/// was placed.
#[must_use]
pub fn placement(
    doc: &Document,
    profile: Option<&MachineProfile>,
) -> Option<(locus_geom::Vec2, crate::profile::Bed)> {
    Some((doc.placement()?, profile?.bed?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #811: an export that needs regions searches the whole drawing itself
    /// and hands them on, whatever a caller has kept; one that needs none
    /// doesn't search.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn an_export_searches_the_whole_drawing_for_its_regions() {
        use locus_doc::region_fill::RegionFill;
        use locus_doc::{Command, Editor, Fill, Geom};
        use locus_geom::Vec2;
        let mut ed = Editor::new(Document::new());
        let l = Document::default_layer();
        let add = |ed: &mut Editor, geom| {
            ed.apply(&Command::AddEntity {
                layer: l,
                construction: false,
                style: Default::default(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let center = add(
            &mut ed,
            Geom::Point {
                pos: Vec2::new(0.0, 0.0),
            },
        );
        add(
            &mut ed,
            Geom::Circle {
                center,
                radius: 10.0,
            },
        );
        assert!(prepare(ed.document(), false).searched.is_none());
        let regions = locus_doc::regions::regions(ed.document());
        ed.apply(&Command::SetRegionFill {
            regions: vec![regions[0].key.clone()],
            fill: Some(RegionFill {
                fill: Fill::Colour([1, 2, 3]),
                opacity: 1.0,
                gradient: None,
                halftone: None,
            }),
        })
        .unwrap();
        let prepared = prepare(ed.document(), false);
        assert_eq!(prepared.searched.as_deref(), Some(&regions));
    }

    /// #809: errors stop an export only while nobody chose to ignore them.
    #[test]
    fn errors_stop_an_export_unless_overridden() {
        assert!(stops_export(true, false));
        assert!(!stops_export(true, true));
        assert!(!stops_export(false, false));
        assert!(!stops_export(false, true));
    }

    /// #443: a placed job is moved onto the bed, the page is the bed, and
    /// the bed check sees the moved geometry; unplaced, nothing changes.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_placed_job_lands_on_the_bed() {
        use locus_doc::{Command, Editor, Geom};
        use locus_geom::Vec2;
        let mut ed = Editor::new(Document::new());
        let l = Document::default_layer();
        let c = ed
            .apply(&Command::AddEntity {
                layer: l,
                construction: false,
                style: Default::default(),
                geom: Geom::Point {
                    pos: Vec2::new(0.0, 0.0),
                },
            })
            .unwrap()
            .entities[0];
        ed.apply(&Command::AddEntity {
            layer: l,
            construction: false,
            style: Default::default(),
            geom: Geom::Circle {
                center: c,
                radius: 10.0,
            },
        })
        .unwrap();
        let lb = crate::profile::find("lightburn", &[]).unwrap();
        // Unplaced: the design's own bounds, centred on the sketch origin.
        let free = prepare_for(ed.document(), false, Some(&lb));
        let b = free.model.bounds().unwrap();
        assert!((b.min.x + 10.0).abs() < 1e-9);
        assert!(free.report.issues.iter().any(|i| i.message.contains("bed")));
        // Placed 50 mm in: inside the bed, which is now the page.
        ed.apply(&Command::SetPlacement {
            offset: Some(Vec2::new(50.0, 60.0)),
        })
        .unwrap();
        let placed = prepare_for(ed.document(), false, Some(&lb));
        assert_eq!(placed.model.bounds(), Some(lb.bed.unwrap().rect()));
        let shapes: Vec<_> = placed.model.layers[0].paths[0].segs.clone();
        assert!(matches!(
            shapes[0].shape,
            crate::pipeline::Shape::Circle(c) if (c.center - Vec2::new(50.0, 60.0)).length() < 1e-9
        ));
        assert!(
            !placed
                .report
                .issues
                .iter()
                .any(|i| i.message.contains("bed"))
        );
        // Without a bed the placement has nothing to place on.
        assert!(
            placement(
                ed.document(),
                crate::profile::find("generic-svg", &[]).as_ref()
            )
            .is_none()
        );
        let svg = String::from_utf8(crate::to_svg_model(&placed.model)).unwrap();
        assert!(svg.contains("width=\"400mm\" height=\"400mm\""), "{svg}");
    }

    #[test]
    fn empty_document_prepares_cleanly() {
        let p = prepare(&Document::new(), true);
        assert!(!p.blocked());
        assert!(p.fixes.is_empty());
        assert!(p.model.is_empty());
    }

    /// #578: a plotter profile draws a wide stroke as outline and hatch in
    /// the model every writer and the preview start from; the pen is the
    /// profile's, or a new object's width; other machines are untouched.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn plotters_fill_wide_strokes() {
        use locus_doc::{Command, Editor, Geom, Style};
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let mut add = |geom, style| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style,
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let mut pt = |x| {
            let pos = locus_geom::Vec2::new(x, 50.0);
            add(Geom::Point { pos }, Style::default())
        };
        let (start, end) = (pt(50.0), pt(80.0));
        let wide = Style {
            width: 3.0,
            ..Style::default()
        };
        add(Geom::Line { start, end }, wide);
        let doc = ed.document();
        let plotter = crate::profile::find("hpgl", &[]).unwrap();
        assert_eq!(plotter.plot_pen(), Some(locus_doc::DEFAULT_WIDTH));
        let p = prepare_for(doc, false, Some(&plotter));
        assert!(p.report.issues.is_empty(), "{:?}", p.report.issues);
        let paths = &p.model.layers[0].paths;
        assert!(paths.len() > 10);
        // The preview's split and every writer's keep these paths.
        assert_eq!(&p.model.as_written(Some(&plotter)).layers[0].paths, paths);
        assert_eq!(&p.model.dashes_as_paths(true).layers[0].paths, paths);
        let svg = String::from_utf8(crate::to_svg_model(&p.model)).unwrap();
        assert!(svg.contains("stroke-width=\"0.4\"") && !svg.contains("stroke-width=\"3\""));
        // The profile's own pen is used, and a pen as wide draws one line.
        let mut thick = plotter.clone();
        thick.defaults.pen_width_mm = Some(1.0);
        let q = prepare_for(doc, false, Some(&thick));
        assert!(q.model.layers[0].paths.len() < paths.len());
        thick.defaults.pen_width_mm = Some(3.0);
        let q = prepare_for(doc, false, Some(&thick));
        assert_eq!(q.model.layers[0].paths.len(), 1);
        for other in [None, crate::profile::find("cricut", &[])] {
            let q = prepare_for(doc, false, other.as_ref());
            assert_eq!(q.model.layers[0].paths.len(), 1);
        }
    }

    /// #636: ordering reverses a plain line to save travel, but a line whose
    /// stroke depends on its direction (here dashes) keeps it, so the file
    /// draws what the canvas shows.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_styled_path_keeps_its_direction() {
        use locus_doc::{Command, Editor, Geom, Style};
        use locus_geom::Vec2;
        for dashed in [false, true] {
            let mut ed = Editor::new(Document::new());
            let l = Document::default_layer();
            let pt = |ed: &mut Editor, x: f64| {
                ed.apply(&Command::AddEntity {
                    layer: l,
                    construction: false,
                    style: Style::default(),
                    geom: Geom::Point {
                        pos: Vec2::new(x, 0.0),
                    },
                })
                .unwrap()
                .entities[0]
            };
            // It ends nearer the pen's start (the origin) than it starts.
            let (a, b) = (pt(&mut ed, -10.0), pt(&mut ed, 1.0));
            let mut style = Style::default();
            if dashed {
                style.line.dash =
                    Some(locus_stroke::Dash::new(&[1.0, 0.5], 0.0, Default::default()).unwrap());
            }
            ed.apply(&Command::AddEntity {
                layer: l,
                construction: false,
                style,
                geom: Geom::Line { start: a, end: b },
            })
            .unwrap();
            let m = prepare_for(ed.document(), false, None).model;
            let start = m.layers[0].paths[0].start();
            let want = if dashed { -10.0 } else { 1.0 };
            assert!((start.x - want).abs() < 1e-9, "dashed {dashed}: {start:?}");
        }
    }

    /// A halftone disc of radius 10 on the default layer, set to `op`.
    #[allow(clippy::unwrap_used)]
    fn halftone_disc(op: locus_doc::Operation) -> Document {
        use locus_doc::halftone::{Halftone, Tone};
        use locus_doc::region_fill::RegionFill;
        use locus_doc::{Command, Editor, Geom, LayerProps};
        use locus_geom::Vec2;
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let add = |ed: &mut Editor, geom| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let center = add(&mut ed, Geom::Point { pos: Vec2::ZERO });
        add(
            &mut ed,
            Geom::Circle {
                center,
                radius: 10.0,
            },
        );
        let regions = locus_doc::regions::regions(ed.document())
            .iter()
            .map(|r| r.key.clone())
            .collect();
        ed.apply(&Command::SetRegionFill {
            regions,
            fill: Some(RegionFill {
                halftone: Some(Box::new(Halftone {
                    tone: Tone::Even,
                    angle: 0.0,
                    spacing: 2.0,
                    smallest: 0.0,
                    largest: 1.6,
                    ..Halftone::default()
                })),
                ..RegionFill::colour([0, 0, 0])
            }),
        })
        .unwrap();
        ed.apply(&Command::SetLayerProps {
            id: layer,
            props: LayerProps {
                operation: Some(op),
                ..Default::default()
            },
        })
        .unwrap();
        ed.document().clone()
    }

    /// What the dots of `model` are reported as, under a budget of `lines`.
    fn marked_within(mut model: ExportModel, pen: Option<f64>, lines: usize) -> Vec<Issue> {
        let left = crate::marks::DotBudget {
            pen: lines,
            engrave: lines,
        };
        crate::marks::mark_dots_within(&mut model, pen, left);
        let mut issues = Vec::new();
        dot_issues(&model, &mut issues);
        issues
    }

    /// #1043: over the engraver's limit the dots are left out, and said so.
    #[test]
    fn an_engraved_halftone_over_the_limit_is_warned_of() {
        let doc = halftone_disc(locus_doc::Operation::Engrave(Default::default()));
        let (model, _) = crate::pipeline::collect_searched(&doc);
        let issues = marked_within(model, None, 3);
        assert!(
            issues
                .iter()
                .any(|i| i.message == crate::marks::over_words(false, "dots")),
            "{issues:?}"
        );
    }

    /// #1043: outlines alone take no fill lines, a cut dot's included.
    #[test]
    fn a_pen_drawing_outlines_only_is_never_over_the_limit() {
        let doc = halftone_disc(locus_doc::Operation::Draw);
        let (mut model, _) = crate::pipeline::collect_searched(&doc);
        for l in &mut model.layers {
            l.plot_fill = locus_doc::PlotFill::Outline;
        }
        model.pen_halftones();
        assert!(model.layers.iter().any(|l| !l.dot_fills.is_empty()));
        let issues = marked_within(model, Some(0.4), 0);
        assert!(
            !issues.iter().any(|i| i.message.contains("too many")),
            "{issues:?}"
        );
    }
}

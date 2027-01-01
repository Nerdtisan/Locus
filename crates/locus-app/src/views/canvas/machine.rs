// SPDX-License-Identifier: AGPL-3.0-or-later
//! Machine preview (#176, #423, SPEC §7, §8): every layer's machine result,
//! drawn over the sketch from the same `prepare_for` call the exporters use
//! with the document's machine profile, so what is shown is what will be
//! cut: kerf-compensated Cut paths with their kerf band (#224), blade-offset
//! Drag-knife paths, Engrave hatch, Score hairlines and Draw strokes at each
//! object's pen width, each tinted by its operation (#420). When the preview
//! adds nothing to the sketch, its legend says why.
//!
//! #423: the preview used to draw only layers whose output differs from the
//! sketch (a compensated Cut, a Drag knife with an offset, Engrave), from a
//! model prepared without the profile. A new document has one Draw layer and
//! Cut's default kerf is 0, so turning it on changed nothing and said nothing.

use crate::state::AppState;
use egui::{Painter, Pos2, Rect, Stroke};
use locus_doc::StrokeStyles;
use locus_doc::{Compensation, Document, LayerId, LineStyle, Operation, OperationKind};
use locus_export::{ExportModel, LeaveOut, MachineProfile, Prepared};
use locus_geom::{Aabb, EXPORT_TOL, Vec2};
use locus_region::{Area, Loop, Seg};
use locus_stroke::Chain;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// Said over the old paths and in the Machine preview pane (#932).
pub(crate) const UPDATING: &str = "Updating Machine preview…";

/// One polyline to draw: its operation, its true width and whether it is a
/// hatch line (drawn thinner).
#[derive(Debug, Clone)]
pub(crate) struct MachinePath {
    pub points: Vec<Vec2>,
    pub kind: OperationKind,
    pub hatch: bool,
    /// The width the machine makes, mm, drawn as a band of that true width:
    /// the kerf on a Cut layer (#224), the pen on a Draw layer; 0 for a
    /// hairline.
    pub band: f64,
    /// For an engrave fill line or ring (#455): its row (hatch lines on the
    /// global grid, rings counted inward) and the spacing, so the preview
    /// can thin out rows too close to see apart.
    pub row: Option<(u64, f64)>,
    /// Follows its object's styled strokes on a Styled layer, not the
    /// centreline: drawn with a halo (owner decision 2026-11-25).
    pub styled: bool,
    /// The cap and join the band is drawn with.
    pub line: LineStyle,
    /// The outlines of the covering shapes near the band, mm: no band is
    /// drawn inside them.
    pub under: Vec<Outline>,
    /// The path as the band follows it.
    pub chain: Chain,
}

impl MachinePath {
    /// Is this row drawn at `pt_per_mm`? Rows closer than 4 points are
    /// thinned to every k-th, so the spacing reads at any zoom (#455).
    pub(crate) fn shown_at(&self, pt_per_mm: f64) -> bool {
        let Some((row, spacing)) = self.row else {
            return true;
        };
        let gap = spacing * pt_per_mm;
        if !(gap.is_finite() && gap > 0.0) {
            return true;
        }
        let k = (4.0 / gap).ceil().max(1.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let k = k as u64;
        row % k == 0
    }
}

/// The polyline along `chain`, in travel order.
fn points_of(chain: &Chain) -> Vec<Vec2> {
    let mut out = Vec::new();
    for s in &chain.segs {
        s.flatten_into(EXPORT_TOL, &mut out);
    }
    out.extend(chain.segs.last().map(locus_region::Seg::end));
    out
}

/// The preview polylines of a prepared model: every exported layer.
pub(crate) fn paths(model: &ExportModel) -> Vec<MachinePath> {
    paths_under(model, &BTreeMap::new())
}

/// [`paths`] where lines were trimmed at a cover's edge: their width bands
/// stop there too (#877).
fn paths_under(model: &ExportModel, under: &BTreeMap<LayerId, Arc<Area>>) -> Vec<MachinePath> {
    let mut covers = Covers::new(under);
    let mut out = Vec::new();
    for layer in &model.layers {
        let kind = layer.operation.kind();
        if kind == OperationKind::Reference {
            continue;
        }
        let mut ring = 0u64;
        for p in &layer.paths {
            // In travel order: a Bézier's clockwise arcs drawn backwards made
            // the line double back on itself (#574).
            let chain = model.chain(p);
            let points = points_of(&chain);
            if points.len() < 2 {
                continue;
            }
            // Caps and joins: the object's on a Draw layer, round elsewhere.
            let line = match &layer.operation {
                Operation::Draw => layer.paint(p).line,
                _ => LineStyle::default(),
            };
            let band = match &layer.operation {
                Operation::Cut(c) => c.kerf_width,
                // A width profile's or a brush's true shape is the Stroke width view's
                // strip under the path, not a band of one width (#526).
                Operation::Draw => {
                    let paint = layer.paint(p);
                    if paint.line.shaped() {
                        0.0
                    } else {
                        paint.width
                    }
                }
                _ => 0.0,
            };
            // The engrave fill (#455): hatch lines, or the rings of an
            // offset fill (whose outlines are all rings).
            let fill = match &layer.operation {
                Operation::Engrave(e) => !p.closed || e.mode == locus_doc::EngraveMode::OffsetFill,
                _ => false,
            };
            let row = match &layer.operation {
                Operation::Engrave(e) if fill && e.hatch_spacing > 0.0 => {
                    if p.closed {
                        ring += 1;
                        Some((ring, e.hatch_spacing))
                    } else {
                        // Hatch rows sit on a global grid: the distance from
                        // the origin across the line, in spacings.
                        let (a, b) = (points[0], points[points.len() - 1]);
                        let n = (b - a).normalized(0.0).map(Vec2::perp);
                        n.map(|n| {
                            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                            let r = (a.dot(n) / e.hatch_spacing).round().abs() as u64;
                            (r, e.hatch_spacing)
                        })
                    }
                }
                _ => None,
            };
            // A gradient's hatch on a Draw layer: a pen line per hatch line,
            // drawn fine like an engrave fill.
            let hatched =
                layer.operation == Operation::Draw && p.paint.as_ref().is_some_and(|q| q.hatch);
            let styled = layer.stroke_styles == StrokeStyles::Styled
                && p.segs.first().is_some_and(|s| {
                    layer
                        .styles
                        .get(&s.entity)
                        .is_some_and(|st| st.line.machine_styled())
                });
            out.push(MachinePath {
                points,
                kind,
                hatch: fill || hatched,
                band,
                row,
                styled,
                line,
                under: covers.over(layer.id, &chain, band),
                chain,
            });
        }
        // An engrave fill's outline, which Fill mode doesn't mark: drawn
        // faint like the fill and never thinned, so the area always shows
        // (#531).
        for p in &layer.edges {
            let chain = model.chain(p);
            let points = points_of(&chain);
            if points.len() >= 2 {
                out.push(MachinePath {
                    points,
                    kind,
                    hatch: true,
                    band: 0.0,
                    row: None,
                    styled: false,
                    line: LineStyle::default(),
                    under: Vec::new(),
                    chain,
                });
            }
        }
    }
    grid_rows(&mut out);
    out
}

/// Rows for a gradient's hatch lines (#620), so the preview thins them like
/// an engrave fill: closer than a few points they merged into a solid band
/// of the operation's colour that hid the gradient. The lines sit on a grid
/// of the hatch's closest spacing, read here from the lines themselves: the
/// smallest gap between parallel ones.
fn grid_rows(paths: &mut [MachinePath]) {
    let lines = |p: &MachinePath| p.hatch && p.row.is_none() && p.points.len() == 2;
    // Parallel lines, by direction to a tenth of a degree.
    let mut sets: std::collections::BTreeMap<i64, Vec<(usize, f64)>> = Default::default();
    for (i, p) in paths.iter().enumerate().filter(|(_, p)| lines(p)) {
        let (a, b) = (p.points[0], p.points[1]);
        let Some(d) = (b - a).normalized(0.0) else {
            continue;
        };
        let deg = d.y.atan2(d.x).to_degrees().rem_euclid(180.0);
        #[allow(clippy::cast_possible_truncation)]
        let key = (deg * 10.0).round() as i64 % 1800;
        let n = Vec2::from_angle(deg.to_radians()).perp();
        sets.entry(key).or_default().push((i, a.dot(n)));
    }
    for set in sets.values() {
        let mut at: Vec<f64> = set.iter().map(|(_, d)| *d).collect();
        at.sort_by(f64::total_cmp);
        let gap = at
            .windows(2)
            .map(|w| w[1] - w[0])
            .filter(|g| *g > EXPORT_TOL)
            .fold(f64::INFINITY, f64::min);
        if !gap.is_finite() {
            continue;
        }
        for (i, d) in set {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let row = (d / gap).round().abs() as u64;
            paths[*i].row = Some((row, gap));
        }
    }
}

/// What the preview draws: the exported model, without hidden layers (#503).
/// A hidden layer is still exported (export follows the layer's Export
/// switch, not its eye), so [`layer_notes`] says so instead of drawing it.
#[cfg(test)]
pub(crate) fn preview_model(doc: &Document, profile: Option<&MachineProfile>) -> ExportModel {
    as_previewed(
        doc,
        &locus_export::prepare_for(doc, false, profile).model,
        profile,
    )
}

/// The preview as it is drawn: everything that takes time about it is done in
/// [`preview_of`], so that it can be made off the UI thread (#877).
#[derive(Debug, Clone, Default)]
pub(crate) struct Preview {
    paths: Arc<Vec<MachinePath>>,
    /// The legend's lines.
    notes: Vec<String>,
    /// The job's place on the bed (#443).
    offset: Vec2,
    /// Draw lines with a part a fill above hides, left out or not (#958).
    covered: usize,
    /// The file has fills that this picture, of lines only, doesn't show
    /// (#1078).
    fills_unseen: bool,
}

/// Said under a bed picture whose file has fills it doesn't show (#1078).
pub(crate) const FILLS_UNSEEN: &str =
    "Colours and halftones are in the file; this picture shows lines only.";

/// Does a file for `profile`'s machine have fills the bed picture leaves out?
/// A pen plotter's dots are lines, and drawn; a format of lines only has no
/// fills. A fill left out for its layer or its dots' limit doesn't count.
pub(crate) fn fills_unseen(profile: Option<&MachineProfile>, model: &ExportModel) -> bool {
    profile.is_some_and(|p| {
        p.is_machine()
            && p.machine != locus_export::profile::MachineKind::Plotter
            && p.keeps_fills()
    }) && model.fills.iter().any(|f| !f.filled_paths().is_empty())
}

/// The tick box of the Export window and the Machine preview pane (#877,
/// #958): one setting.
pub(crate) const LEAVE_OUT: &str = "Leave out covered lines";

/// What that box does, said when it is hovered in either place.
pub(crate) const LEAVE_OUT_TIP: &str = "Trim the parts of Draw lines that filled shapes on layers \
                                 above hide. In DXF, plotter files and exports for a \
                                 machine, lines stop at the shape's edge. In SVG and PDF \
                                 with no machine the picture stays the same: a line stops \
                                 at the edge, or runs a little way under the shape where \
                                 that is needed. PNG keeps a line wherever part of its \
                                 width shows. Your drawing is not changed. Cut, Score and \
                                 Engrave lines are always written in full.";

/// The preview of `prepared`, which was made from `doc` and `profile` with no
/// auto-fixes and gradients as gradients.
pub(crate) fn preview_of(
    doc: &Document,
    prepared: &Prepared,
    profile: Option<&MachineProfile>,
) -> Preview {
    let model = as_previewed(doc, &prepared.model, profile);
    let mut said = notes(profile, &model);
    said.extend(layer_notes(doc, profile));
    said.extend(empty_layer_notes(doc, &model));
    said.extend(too_dense_notes(doc, &model));
    Preview {
        paths: Arc::new(paths_under(&model, &prepared.under)),
        notes: said,
        offset: locus_export::prepare::placement(doc, profile).map_or(Vec2::ZERO, |(o, _)| o),
        covered: prepared.covered,
        fills_unseen: fills_unseen(profile, &prepared.model),
    }
}

/// One loop of a cover, flattened: its points, the last joined to the first.
pub(crate) type Outline = Arc<Vec<Vec2>>;

/// Each layer's cover, flattened as it is needed, its loops kept from left to
/// right so that a path asks only those near it.
struct Covers<'a> {
    under: &'a BTreeMap<LayerId, Arc<Area>>,
    /// By cover: the layers under one band share it.
    made: HashMap<*const Area, Vec<(Aabb, Outline)>>,
}

impl<'a> Covers<'a> {
    fn new(under: &'a BTreeMap<LayerId, Arc<Area>>) -> Self {
        Covers {
            under,
            made: HashMap::new(),
        }
    }

    /// The loops over `layer` that a band `width` mm wide along `chain` can
    /// meet.
    fn over(&mut self, layer: LayerId, chain: &Chain, width: f64) -> Vec<Outline> {
        let Some(area) = self.under.get(&layer).filter(|_| width > 0.0) else {
            return Vec::new();
        };
        let Some(near) = chain.segs.iter().map(Seg::bbox).reduce(Aabb::union) else {
            return Vec::new();
        };
        let loops = self.made.entry(Arc::as_ptr(area)).or_insert_with(|| {
            let mut loops: Vec<(Aabb, Outline)> = area
                .loops
                .iter()
                .filter_map(|l| Some((l.bbox()?, Arc::new(flatten(l)))))
                .collect();
            loops.sort_by(|a, b| a.0.min.x.total_cmp(&b.0.min.x));
            loops
        });
        // A mitre or a square cap reaches further than half the width.
        let grow = width * 4.0;
        let end = loops.partition_point(|l| l.0.min.x <= near.max.x + grow);
        loops[..end]
            .iter()
            .filter(|(b, _)| {
                b.max.x >= near.min.x - grow
                    && b.max.y >= near.min.y - grow
                    && b.min.y <= near.max.y + grow
            })
            .map(|l| l.1.clone())
            .collect()
    }
}

/// A loop as points, its arcs within a few microns.
fn flatten(l: &Loop) -> Vec<Vec2> {
    const TOL: f64 = 0.003;
    let mut out = Vec::new();
    for e in &l.edges {
        let n = match e.seg {
            Seg::Line { .. } => 1,
            Seg::Arc { radius, sweep, .. } => {
                let step = 2.0 * (1.0 - TOL / radius.max(TOL)).acos();
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let n = (sweep.abs() / step.max(1e-3)).ceil() as usize;
                n.max(1)
            }
        };
        #[allow(clippy::cast_precision_loss)]
        out.extend((0..n).map(|i| e.seg.at(i as f64 / n as f64)));
    }
    out
}

/// A prepared export as the preview draws it.
fn as_previewed(
    doc: &Document,
    prepared: &ExportModel,
    profile: Option<&MachineProfile>,
) -> ExportModel {
    // As the profile's format writes it (#572): dashes, extra strokes and,
    // for DXF and HPGL, gradients' hatch.
    let mut model = prepared.as_written(profile);
    let shown = |id: locus_doc::LayerId| doc.layer(id).is_some_and(|l| l.visible);
    model.layers.retain(|l| shown(l.id));
    model.fills.retain(|f| shown(f.layer));
    model
}

/// Does `layer` hold an object whose line style a Centreline machine layer
/// ignores (caps, joins, dashes, extra strokes, #502)?
fn has_line_styles(doc: &Document, layer: locus_doc::LayerId) -> bool {
    doc.entities()
        .iter()
        .any(|(_, e)| e.layer == layer && !e.construction && e.style.line.machine_styled())
}

/// Does this operation leave gradients' hatch out (ADR 0019 decision 4)?
pub(crate) fn hatch_ignored(op: &Operation) -> bool {
    matches!(
        op,
        Operation::Cut(_) | Operation::Score | Operation::DragKnife(_)
    )
}

/// Does a filled region on `layer` ask for hatch that `of` (its Always) is
/// true for?
fn has_hatch(doc: &Document, layer: locus_doc::LayerId, of: impl Fn(bool) -> bool) -> bool {
    doc.region_fills().iter().any(|(k, f)| {
        f.gradient.as_ref().is_some_and(|g| {
            of(g.hatch_always)
                && matches!(
                    g.machine,
                    locus_doc::gradient::GradientMachine::Hatch { .. }
                )
        }) && k
            .bounds
            .iter()
            .filter_map(|b| doc.entity(locus_doc::EntityId::new(*b)))
            .any(|e| e.layer == layer)
    })
}

/// Per-layer notes the export model can't give (#502, #503): hidden layers
/// that still export, and machine layers on Centreline that ignore their
/// objects' line styles.
pub(crate) fn layer_notes(doc: &Document, profile: Option<&MachineProfile>) -> Vec<String> {
    let mut layers: Vec<_> = doc.layers().iter().collect();
    layers.sort_by_key(|(id, l)| (l.export_order, id.get()));
    let mut out = Vec::new();
    for (id, l) in layers {
        let exported = l.export_enabled && l.operation.is_exportable();
        if !l.visible && exported {
            out.push(format!(
                "{}: hidden, so not shown here, but still exported. Turn its Export off to leave it out.",
                l.name
            ));
        }
        if l.visible && exported && hatch_ignored(&l.operation) && has_hatch(doc, *id, |_| true) {
            out.push(format!(
                "{}: a {} layer, so its gradients' hatch is ignored. Make it Engrave or Draw to mark it.",
                l.name,
                l.operation.kind().name()
            ));
        }
        // A hatch the format keeps as a gradient (#599).
        let kept =
            |always| !crate::views::gradient_ui::hatch_written(&l.operation, always, profile);
        if l.visible && exported && l.operation == Operation::Draw && has_hatch(doc, *id, kept) {
            out.push(format!(
                "{} Choose Lines: Always in its Fill to draw them.",
                crate::views::gradient_ui::hatch_kept(&l.name, profile)
            ));
        }
        if l.visible
            && is_machine(&l.operation)
            && l.stroke_styles == StrokeStyles::Centreline
            && has_line_styles(doc, *id)
        {
            out.push(format!(
                "{}: cuts centrelines, so its objects' dashes and extra strokes are ignored. Switch it to Styled to cut them.",
                l.name
            ));
        }
    }
    out
}

/// A shown, exported layer that gives the preview nothing says why (#530),
/// so an empty preview never looks like a fault.
pub(crate) fn empty_layer_notes(doc: &Document, model: &ExportModel) -> Vec<String> {
    let mut layers: Vec<_> = doc.layers().iter().collect();
    layers.sort_by_key(|(id, l)| (l.export_order, id.get()));
    layers
        .into_iter()
        .filter(|(_, l)| l.visible && l.export_enabled && l.operation.is_exportable())
        .filter(|(id, _)| {
            !model
                .layers
                .iter()
                .any(|m| m.id == **id && (!m.paths.is_empty() || !m.edges.is_empty()))
                // A hidden outline's fill still shows (#698).
                && !model.fills.iter().any(|f| f.layer == **id)
        })
        .map(|(_, l)| format!("{}: nothing to show: it has no curves to export.", l.name))
        .collect()
}

/// Gradients too dense to hatch say so (#620): the preview has none of
/// their lines, and the export report names them too.
pub(crate) fn too_dense_notes(doc: &Document, model: &ExportModel) -> Vec<String> {
    model
        .too_dense
        .iter()
        .map(|(layer, _, e)| {
            let name = doc.layer(*layer).map_or("A layer", |l| l.name.as_str());
            format!(
                "{name}: a gradient is too dense to hatch ({} lines), so it has no lines. Set its Dark spacing to {:.2} mm or more.",
                e.lines, e.fits
            )
        })
        .collect()
}

fn is_machine(op: &Operation) -> bool {
    matches!(
        op,
        Operation::Cut(_) | Operation::Score | Operation::Engrave(_) | Operation::DragKnife(_)
    )
}

/// Why the preview may look like the sketch, for the legend (#423).
pub(crate) fn notes(profile: Option<&MachineProfile>, model: &ExportModel) -> Vec<String> {
    let mut out = Vec::new();
    if profile.is_none() {
        out.push(
            "No machine profile set: choose one next to the document name for its bed and hairlines."
                .to_owned(),
        );
    }
    if model.is_empty() {
        out.push("Nothing to show: no exported layer has geometry.".to_owned());
        return out;
    }
    let mut draw = false;
    for layer in model.layers.iter().filter(|l| !l.paths.is_empty()) {
        match &layer.operation {
            Operation::Cut(c) if c.compensation == Compensation::None || c.kerf_width <= 0.0 => {
                out.push(format!(
                    "{}: no kerf compensation, so the cut follows the sketch.",
                    layer.name
                ));
            }
            Operation::DragKnife(k) if k.blade_offset <= 0.0 => out.push(format!(
                "{}: blade offset 0, so the knife follows the sketch.",
                layer.name
            )),
            Operation::Draw => draw = true,
            Operation::Engrave(e) => {
                let what = match e.mode {
                    locus_doc::EngraveMode::Line => "the outline only, no fill".to_owned(),
                    locus_doc::EngraveMode::OffsetFill => format!(
                        "rings {} mm apart, drawn faint",
                        crate::views::machine_profile::trim_mm(e.hatch_spacing)
                    ),
                    m => format!(
                        "{}hatch lines {} mm apart, drawn faint",
                        if m.line() { "the outline and " } else { "" },
                        crate::views::machine_profile::trim_mm(e.hatch_spacing)
                    ),
                };
                out.push(format!(
                    "{}: Engrave {} ({}): {what}, so each region's own fill still shows. Overlaps: {}.",
                    layer.name,
                    e.mode.name(),
                    if e.mode.line() { "edge traced" } else { "no edge" },
                    e.overlap.name().to_lowercase(),
                ));
            }
            _ => {}
        }
    }
    if let Some(pen) = profile.and_then(MachineProfile::plot_pen)
        && draw
    {
        out.push(format!(
            "Pen {} mm ({}): wider strokes are drawn as each Draw layer's Filled strokes setting says.",
            crate::views::machine_profile::trim_mm(pen),
            if profile.is_some_and(|p| p.defaults.pen_width_mm.is_some()) {
                "this profile's pen width"
            } else {
                "this profile sets no pen width; set one under Manage profiles"
            }
        ));
    } else if draw {
        out.push(
            "Draw layers have no machine compensation: shown at each object's pen width."
                .to_owned(),
        );
    }
    if paths(model).iter().any(|p| p.styled) {
        out.push(
            "Paths with a soft halo follow their objects' line styles (dashes perforate, extra strokes cut in parallel); the rest follow the centreline."
                .to_owned(),
        );
    }
    out
}

impl AppState {
    /// Show the machine preview (View menu).
    pub fn machine_preview(&self) -> bool {
        self.view.machine_on
    }

    /// **Leave out covered lines** (#877), for this session's exports and
    /// for what Machine preview shows. The preview is only marked out of
    /// date and keeps what it has: the new paths are made off the UI thread
    /// ([`Self::show_machine`]), since a large trace takes seconds.
    pub(crate) fn set_leave_out_covered(&mut self, on: bool) {
        self.view.leave_out_covered = on;
        self.view.machine_stale = self.view.machine_on;
    }

    pub fn set_machine_preview(&mut self, on: bool) {
        self.view.machine_on = on;
        self.refresh_machine();
    }

    /// Keep the preview's profile in step with the document and settings.
    /// The canvas calls this every frame; it recomputes only on a change.
    pub(crate) fn sync_machine_profile(&mut self, settings: &crate::settings::Settings) {
        let p = crate::views::machine_profile::current(self.document(), settings);
        if p != self.view.machine_profile {
            self.view.machine_profile = p;
            self.refresh_machine();
        }
    }

    /// The drawing or a choice the preview depends on has changed. In the
    /// app the old paths stay, marked out of date, until the export worker
    /// has made the new ones (#932): preparing a large trace takes seconds.
    pub(crate) fn refresh_machine(&mut self) {
        if !self.view.machine_on {
            self.clear_machine();
        } else if self.view.preview_on_worker {
            self.view.machine_stale = true;
        } else {
            let doc = self.doc.sketcher.document();
            let profile = self.view.machine_profile.as_ref();
            let gradients = locus_export::GradientsAs::Gradient;
            let leave_out = self.view.leave_out_covered;
            // Machine preview always stops at the covering shape's edge.
            let leave_out = if leave_out {
                LeaveOut::AtTheEdge
            } else {
                LeaveOut::Nothing
            };
            let made = locus_export::prepare_export(doc, false, profile, gradients, leave_out);
            let preview = preview_of(doc, &made, profile);
            self.show_machine(&preview);
        }
    }

    /// Nothing to preview: turned off, or another document.
    pub(crate) fn clear_machine(&mut self) {
        self.view.machine_stale = false;
        self.view.machine_updating = false;
        self.view.machine_says = false;
        self.view.machine = Arc::default();
        self.view.machine_notes = Vec::new();
        self.view.machine_offset = Vec2::ZERO;
        self.view.machine_covered = 0;
        self.view.machine_fills_unseen = false;
    }

    /// Show `preview`, made from the drawing, the preview's profile and the
    /// choices as they are now.
    pub(crate) fn show_machine(&mut self, preview: &Preview) {
        self.view.machine_stale = false;
        self.view.machine_updating = false;
        self.view.machine_says = false;
        if self.view.machine_on {
            self.view.machine = preview.paths.clone();
            self.view.machine_notes.clone_from(&preview.notes);
            self.view.machine_offset = preview.offset;
            self.view.machine_covered = preview.covered;
            self.view.machine_fills_unseen = preview.fills_unseen;
        }
    }

    /// Tell a screen reader, once, that the preview is being worked out
    /// (#642). From the canvas, which is always there: the pane can be
    /// closed, and shows nothing without a bed. The node stays while the
    /// message does, so it is said again only for the next update.
    pub(crate) fn announce_machine(&self, ui: &egui::Ui) {
        if !self.view.machine_on || !self.view.machine_says {
            return;
        }
        let id = ui.unique_id().with("machine preview updating");
        ui.ctx()
            .accesskit_node_builder(id, |n| n.set_role(egui::accesskit::Role::Label));
        crate::theme::say_live(
            ui.ctx(),
            id,
            UPDATING.to_owned(),
            egui::accesskit::Live::Polite,
        );
    }

    pub(crate) fn draw_machine(&self, painter: &Painter, rect: Rect, dark: bool) {
        if !self.view.machine_on || self.tools.dragging {
            return;
        }
        if self.view.machine_says {
            painter.text(
                rect.left_top() + egui::vec2(8.0, 8.0),
                egui::Align2::LEFT_TOP,
                UPDATING,
                egui::FontId::proportional(13.0),
                painter.ctx().global_style().visuals.strong_text_color(),
            );
        }
        let pt_per_mm = self.view.camera.pt_per_mm;
        // The paths are placed on the bed (#443); the canvas is the sketch.
        let back = self.view.machine_offset;
        for p in self.view.machine.iter().filter(|p| p.shown_at(pt_per_mm)) {
            let mut colour = crate::views::op_chip::colour(p.kind, dark);
            // Out of date: faded, so it can't be taken for the result.
            if self.view.machine_updating {
                colour = colour.gamma_multiply(0.35);
            }
            let pts: Vec<Pos2> = p
                .points
                .iter()
                .map(|q| self.view.camera.to_screen(*q - back, rect))
                .collect();
            let to = |q: Vec2| self.view.camera.to_screen(q - back, rect);
            if let Some(band) = band_px(p, pt_per_mm, self.view.stroke_on) {
                let c = colour.gamma_multiply(0.3);
                super::band::draw(
                    painter,
                    (&p.chain, &p.line),
                    &p.under,
                    to,
                    pt_per_mm,
                    band,
                    c,
                );
            }
            // The engrave fill is faint, so its spacing reads and the
            // region's own fill shows through (#455).
            let (w, c) = if p.hatch {
                (0.75, colour.gamma_multiply(0.45))
            } else {
                (1.75, colour)
            };
            if p.styled {
                // The halo marks a path that follows its object's styled
                // strokes (owner decision 2026-11-25).
                let (line, c) = (LineStyle::default(), colour.gamma_multiply(0.25));
                super::band::draw(painter, (&p.chain, &line), &[], to, pt_per_mm, w + 5.0, c);
            }
            if let Some(shape) = super::band::path_shape(&pts, Stroke::new(w, c)) {
                painter.add(shape);
            }
        }
    }
}

/// The width band drawn under a preview path, in points, or `None`: the true
/// width the machine makes, shown only while **Stroke width** is on (#511),
/// like every other width on the canvas. A kerf is a fraction of a pixel at
/// normal zoom, so it gets at least 6 px to stay visible next to the sketch
/// line (#224); a pen is drawn at its width.
pub(crate) fn band_px(p: &MachinePath, pt_per_mm: f64, stroke_on: bool) -> Option<f32> {
    if !stroke_on || p.band <= 0.0 {
        return None;
    }
    let min = if p.kind == OperationKind::Cut {
        6.0
    } else {
        1.0
    };
    #[allow(clippy::cast_possible_truncation)]
    Some((p.band * pt_per_mm).max(min) as f32)
}

/// One legend line: the operation, then the layer it belongs to.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LegendRow {
    pub kind: OperationKind,
    pub layer: String,
    /// Not exported (Reference, or export turned off): drawn dim.
    pub idle: bool,
    /// Hidden with its eye: not drawn in the preview (#503).
    pub hidden: bool,
    /// The layer, for the row's Stroke styles switch.
    pub id: locus_doc::LayerId,
    /// Machine layers: Centreline or Styled (#502); `None` elsewhere.
    pub stroke_styles: Option<StrokeStyles>,
    /// Draw layers: how a plotter draws wide strokes (#578).
    pub plot_fill: Option<locus_doc::PlotFill>,
}

/// The legend's rows: every layer in export order with its operation (#420),
/// shown in the Machine preview pane (#443).
pub(crate) fn legend(doc: &Document) -> Vec<LegendRow> {
    let mut layers: Vec<_> = doc.layers().iter().collect();
    layers.sort_by_key(|(id, l)| (l.export_order, id.get()));
    layers
        .into_iter()
        .map(|(id, l)| {
            let kind = l.operation.kind();
            LegendRow {
                kind,
                layer: l.name.clone(),
                idle: kind == OperationKind::Reference || !l.export_enabled,
                hidden: !l.visible,
                id: *id,
                stroke_styles: is_machine(&l.operation).then_some(l.stroke_styles),
                plot_fill: (kind == OperationKind::Draw).then_some(l.plot_fill),
            }
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use locus_doc::{Command, CutParams, Document, Editor, Geom, LayerProps};

    /// A 20 mm line, 3 mm wide, on `layer`.
    fn wide_line(ed: &mut Editor, layer: locus_doc::LayerId, style: locus_doc::Style) {
        let mut pt = |x: f64| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom: Geom::Point {
                    pos: Vec2::new(x, 0.0),
                },
            })
            .unwrap()
            .entities[0]
        };
        let (a, b) = (pt(0.0), pt(20.0));
        ed.apply(&Command::AddEntity {
            layer,
            construction: false,
            style,
            geom: Geom::Line { start: a, end: b },
        })
        .unwrap();
    }

    /// A mark too small to see apart still shows on the canvas too.
    #[test]
    fn a_mark_smaller_than_a_point_shows_on_the_canvas() {
        use crate::testutil::Cleared as _;
        let ring = (0..=16)
            .map(|k| {
                let a = f64::from(k) * core::f64::consts::TAU / 16.0;
                Vec2::new(a.cos(), a.sin()) * 0.15
            })
            .collect();
        let marks = [vec![Vec2::ZERO, Vec2::new(0.025, 0.0)], ring]
            .into_iter()
            .map(|points| MachinePath {
                points,
                kind: OperationKind::Draw,
                hatch: false,
                band: 0.0,
                row: None,
                styled: false,
                line: LineStyle::default(),
                under: Vec::new(),
                chain: Chain::default(),
            })
            .collect();
        let mut c = AppState::default();
        c.view.machine_on = true;
        c.view.camera.pt_per_mm = 1.0;
        c.view.machine = Arc::new(marks);
        let out = egui::Context::default()
            .run_ui(egui::RawInput::default(), |ui| {
                let rect = ui.max_rect();
                c.draw_machine(ui.painter(), rect, false);
            })
            .cleared();
        let colour = crate::views::op_chip::colour(OperationKind::Draw, false);
        let dots = out
            .shapes
            .iter()
            .filter(|s| {
                matches!(&s.shape, egui::Shape::Circle(d) if d.fill == colour && d.radius > 0.0)
            })
            .count();
        assert_eq!(dots, 2);
    }

    /// #503: a hidden layer is not drawn in the preview, with or without a
    /// profile, and the notes say it still exports.
    #[test]
    fn a_hidden_layer_is_not_previewed_but_says_it_exports() {
        let mut ed = Editor::new(Document::new());
        let l = Document::default_layer();
        wide_line(&mut ed, l, locus_doc::Style::default());
        ed.apply(&Command::SetLayerProps {
            id: l,
            props: LayerProps {
                visible: Some(false),
                ..LayerProps::default()
            },
        })
        .unwrap();
        let lb = locus_export::profile::find("lightburn", &[]).unwrap();
        for profile in [None, Some(&lb)] {
            assert!(paths(&preview_model(ed.document(), profile)).is_empty());
        }
        let n = layer_notes(ed.document(), None);
        assert!(
            n.iter()
                .any(|s| s.contains("hidden") && s.contains("still exported")),
            "{n:?}"
        );
        assert!(legend(ed.document())[0].hidden);
    }

    /// #502: a Centreline machine layer with styled objects says it ignores
    /// them; the legend row carries the switch.
    #[test]
    fn a_centreline_layer_says_it_ignores_line_styles() {
        let mut ed = Editor::new(Document::new());
        let cut = ed
            .apply(&Command::AddLayer {
                name: "Cut".to_owned(),
                colour: [255, 0, 0],
                operation: Operation::Cut(CutParams::default()),
            })
            .unwrap()
            .layers[0];
        let mut st = locus_doc::Style {
            width: 3.0,
            ..locus_doc::Style::default()
        };
        st.line.dash = locus_doc::Dash::new(&[8.0, 3.0], 0.0, locus_doc::DashAlign::Exact).ok();
        wide_line(&mut ed, cut, st);
        let n = layer_notes(ed.document(), None);
        assert!(
            n.iter().any(|s| s.contains("Cut: cuts centrelines")),
            "{n:?}"
        );
        let row = legend(ed.document())
            .into_iter()
            .find(|r| r.layer == "Cut")
            .unwrap();
        assert_eq!(row.stroke_styles, Some(StrokeStyles::Centreline));
        // Switched to Styled: no note, and the preview perforates.
        ed.apply(&Command::SetLayerProps {
            id: cut,
            props: LayerProps {
                stroke_styles: Some(StrokeStyles::Styled),
                ..LayerProps::default()
            },
        })
        .unwrap();
        assert!(
            !layer_notes(ed.document(), None)
                .iter()
                .any(|s| s.contains("centrelines"))
        );
        let lb = locus_export::profile::find("lightburn", &[]).unwrap();
        let cuts = paths(&preview_model(ed.document(), Some(&lb)));
        assert!(cuts.len() > 1, "dashes cut separately: {}", cuts.len());
    }

    /// #504: after Expand to geometry the preview shows the expanded
    /// outline: on a Draw layer, and on a Cut layer under both Stroke styles.
    #[test]
    fn the_preview_shows_an_expanded_stroke() {
        for (op, styles) in [
            (Operation::Draw, StrokeStyles::Centreline),
            (
                Operation::Cut(CutParams::default()),
                StrokeStyles::Centreline,
            ),
            (Operation::Cut(CutParams::default()), StrokeStyles::Styled),
        ] {
            let mut ed = Editor::new(Document::new());
            let layer = Document::default_layer();
            ed.apply(&Command::SetLayerProps {
                id: layer,
                props: LayerProps {
                    operation: Some(op),
                    stroke_styles: Some(styles),
                    ..LayerProps::default()
                },
            })
            .unwrap();
            let st = locus_doc::Style {
                width: 3.0,
                ..locus_doc::Style::default()
            };
            wide_line(&mut ed, layer, st);
            let mut app = crate::state::AppState::default();
            app.load(ed.into_document());
            app.set_machine_preview(true);
            let line = app
                .document()
                .entities()
                .iter()
                .find(|(_, e)| matches!(e.geom, Geom::Line { .. }))
                .map(|(i, _)| i)
                .unwrap();
            app.select_entities(&[line]);
            app.expand_selection(locus_doc::expand::DEFAULT_EXPAND_TOL, false);
            assert!(app.document().entity(line).is_none(), "{op:?}: expanded");
            // The outline: a 20 × 3 stadium (round caps), 23 mm long, its
            // arcs flattened for drawing.
            let pts: Vec<Vec2> = app
                .view
                .machine
                .iter()
                .flat_map(|p| p.points.clone())
                .collect();
            assert!(!pts.is_empty(), "{op:?} {styles:?}: nothing previewed");
            let (lo, hi) = pts
                .iter()
                .fold((f64::MAX, f64::MIN), |(l, h), p| (l.min(p.x), h.max(p.x)));
            assert!(
                (lo + 1.5).abs() < 0.01 && (hi - 21.5).abs() < 0.01,
                "{op:?} {styles:?}: {lo}..{hi}"
            );
        }
    }

    /// Owner decision 2026-11-25: on a Styled layer a widened plain line
    /// cuts once on its centreline; a dashed one perforates and is marked.
    #[test]
    fn styled_layers_follow_line_styles_not_width() {
        let mut ed = Editor::new(Document::new());
        let cut = ed
            .apply(&Command::AddLayer {
                name: "Cut".to_owned(),
                colour: [255, 0, 0],
                operation: Operation::Cut(CutParams::default()),
            })
            .unwrap()
            .layers[0];
        ed.apply(&Command::SetLayerProps {
            id: cut,
            props: LayerProps {
                stroke_styles: Some(StrokeStyles::Styled),
                ..LayerProps::default()
            },
        })
        .unwrap();
        let wide = locus_doc::Style {
            width: 5.0,
            ..locus_doc::Style::default()
        };
        wide_line(&mut ed, cut, wide.clone());
        let lb = locus_export::profile::find("lightburn", &[]).unwrap();
        let ps = paths(&preview_model(ed.document(), Some(&lb)));
        assert_eq!(ps.len(), 1, "one centreline cut");
        assert!(!ps[0].styled);
        let mut dashed = wide;
        dashed.line.dash = locus_doc::Dash::new(&[4.0, 2.0], 0.0, locus_doc::DashAlign::Exact).ok();
        let mut ed2 = Editor::new(ed.document().clone());
        let line = ed2
            .document()
            .entities()
            .iter()
            .find(|(_, e)| matches!(e.geom, Geom::Line { .. }))
            .map(|(i, _)| i)
            .unwrap();
        ed2.apply(&Command::SetStyle {
            entities: vec![line],
            patch: locus_doc::StylePatch::all(dashed),
        })
        .unwrap();
        let model = preview_model(ed2.document(), Some(&lb));
        let ps = paths(&model);
        assert!(
            ps.len() > 1 && ps.iter().all(|p| p.styled),
            "perforated and marked"
        );
        assert!(notes(Some(&lb), &model).iter().any(|n| n.contains("halo")));
    }

    /// #511: with Stroke width off the preview draws no width bands, only
    /// the machine paths; with it on, the pen and kerf widths show.
    #[test]
    fn width_bands_follow_the_stroke_width_toggle() {
        let mut ed = Editor::new(Document::new());
        let l = Document::default_layer();
        wide_line(
            &mut ed,
            l,
            locus_doc::Style {
                width: 3.0,
                ..locus_doc::Style::default()
            },
        );
        let ps = paths(&preview_model(ed.document(), None));
        assert_eq!(ps.len(), 1);
        assert!(band_px(&ps[0], 4.0, false).is_none(), "toggle off: no band");
        assert_eq!(
            band_px(&ps[0], 4.0, true),
            Some(12.0),
            "toggle on: 3 mm at 4 pt/mm"
        );
    }

    /// #420: the legend lists every layer's operation in export order and
    /// dims the ones that are not exported.
    #[test]
    fn legend_names_each_layers_operation() {
        let mut ed = Editor::new(Document::new());
        ed.apply(&Command::AddLayer {
            name: "Trace".to_owned(),
            colour: [0; 3],
            operation: Operation::Reference,
        })
        .unwrap();
        let rows = legend(ed.document());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, OperationKind::Draw);
        assert!(!rows[0].idle);
        assert_eq!(rows[1].layer, "Trace");
        assert!(rows[1].idle);
    }

    /// #423: a new document (one Draw layer, no profile) shows its strokes
    /// at their pen width and says why nothing is compensated.
    #[test]
    fn a_new_document_shows_its_draw_strokes_and_says_why() {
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
        let model = locus_export::prepare(ed.document(), false).model;
        let ps = paths(&model);
        assert_eq!(ps.len(), 1, "the Draw layer is shown, not skipped");
        assert_eq!(ps[0].kind, OperationKind::Draw);
        let pen = locus_doc::Style::default().width;
        assert!((ps[0].band - pen).abs() < 1e-12, "drawn at the pen width");
        let n = notes(None, &model);
        assert!(n.iter().any(|s| s.contains("No machine profile")), "{n:?}");
        assert!(n.iter().any(|s| s.contains("Draw layers")), "{n:?}");
        // With a profile, no profile note.
        let lb = locus_export::profile::find("lightburn", &[]).unwrap();
        assert!(
            !notes(Some(&lb), &model)
                .iter()
                .any(|s| s.contains("No machine profile"))
        );
        // An empty document says there is nothing to show.
        let empty = locus_export::prepare(&Document::new(), false).model;
        assert!(paths(&empty).is_empty());
        assert!(
            notes(Some(&lb), &empty)
                .iter()
                .any(|s| s.contains("Nothing to show"))
        );
    }

    /// #423: drag-knife and engrave layers show their machine paths: the
    /// blade-offset path and the hatch lines, tinted by operation.
    #[test]
    fn knife_and_engrave_show_their_machine_paths() {
        let square = |ed: &mut Editor, l: locus_doc::LayerId, x0: f64| {
            let pts: Vec<_> = [(0.0, 0.0), (20.0, 0.0), (20.0, 20.0), (0.0, 20.0)]
                .iter()
                .map(|(x, y)| {
                    ed.apply(&Command::AddEntity {
                        layer: l,
                        construction: false,
                        style: Default::default(),
                        geom: Geom::Point {
                            pos: Vec2::new(x0 + x, *y),
                        },
                    })
                    .unwrap()
                    .entities[0]
                })
                .collect();
            for i in 0..4 {
                ed.apply(&Command::AddEntity {
                    layer: l,
                    construction: false,
                    style: Default::default(),
                    geom: Geom::Line {
                        start: pts[i],
                        end: pts[(i + 1) % 4],
                    },
                })
                .unwrap();
            }
        };
        let mut ed = Editor::new(Document::new());
        let knife = Document::default_layer();
        ed.apply(&Command::SetLayerProps {
            id: knife,
            props: LayerProps {
                operation: Some(OperationKind::DragKnife.default_operation()),
                ..LayerProps::default()
            },
        })
        .unwrap();
        square(&mut ed, knife, 0.0);
        let engrave = ed
            .apply(&Command::AddLayer {
                name: "Fill".to_owned(),
                colour: [0; 3],
                // Line + Fill: the outline is kept too.
                operation: locus_doc::Operation::Engrave(locus_doc::EngraveParams {
                    mode: locus_doc::EngraveMode::LineFill,
                    ..Default::default()
                }),
            })
            .unwrap()
            .layers[0];
        square(&mut ed, engrave, 50.0);
        let model = locus_export::prepare(ed.document(), false).model;
        let ps = paths(&model);
        let k: Vec<_> = ps
            .iter()
            .filter(|p| p.kind == OperationKind::DragKnife)
            .collect();
        assert!(!k.is_empty());
        // Swivel arcs at the corners add points beyond the square's four.
        assert!(k.iter().map(|p| p.points.len()).sum::<usize>() > 5);
        let hatch = ps
            .iter()
            .filter(|p| p.kind == OperationKind::Engrave && p.hatch)
            .count();
        assert!(hatch > 3, "hatch lines: {hatch}");
        assert!(
            ps.iter()
                .any(|p| p.kind == OperationKind::Engrave && !p.hatch),
            "outline kept"
        );
    }

    /// #455: the preview marks the engrave fill (hatch lines, or offset
    /// rings) so it can be drawn faint, keeps the outline only where the
    /// mode traces it, and the legend says what the faint lines are.
    /// #455: hatch rows closer than 4 points are thinned to every k-th on
    /// screen, so the spacing reads; zoomed in, every row shows.
    #[test]
    fn dense_hatch_rows_are_thinned_on_screen() {
        let row = |r: u64| MachinePath {
            points: vec![Vec2::ZERO, Vec2::new(1.0, 0.0)],
            kind: OperationKind::Engrave,
            hatch: true,
            band: 0.0,
            row: Some((r, 0.1)),
            styled: Default::default(),
            line: LineStyle::default(),
            under: Vec::new(),
            chain: Chain::default(),
        };
        // 0.1 mm at 10 pt/mm is 1 pt apart: every 4th row.
        let shown: Vec<u64> = (0..12).filter(|r| row(*r).shown_at(10.0)).collect();
        assert_eq!(shown, vec![0, 4, 8]);
        // At 50 pt/mm, 5 pt apart: all of them.
        assert!((0..12).all(|r| row(r).shown_at(50.0)));
    }

    #[test]
    fn engrave_fill_is_marked_and_explained_per_mode() {
        use locus_doc::{EngraveMode, EngraveParams};
        let doc = |mode: EngraveMode| {
            let mut ed = Editor::new(Document::new());
            let l = Document::default_layer();
            ed.apply(&Command::SetLayerProps {
                id: l,
                props: LayerProps {
                    operation: Some(Operation::Engrave(EngraveParams {
                        hatch_spacing: 1.0,
                        mode,
                        ..EngraveParams::default()
                    })),
                    ..LayerProps::default()
                },
            })
            .unwrap();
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
                    radius: 5.0,
                },
            })
            .unwrap();
            ed.into_document()
        };
        for (mode, outline, fill) in [
            (EngraveMode::Fill, false, true),
            (EngraveMode::Line, true, false),
            (EngraveMode::LineFill, true, true),
            (EngraveMode::OffsetFill, false, true),
        ] {
            let d = doc(mode);
            let model = locus_export::prepare(&d, false).model;
            let ps = paths(&model);
            assert_eq!(ps.iter().any(|p| !p.hatch), outline, "{mode:?} outline");
            assert_eq!(ps.iter().any(|p| p.hatch), fill, "{mode:?} fill");
            let n = notes(None, &model);
            assert!(
                n.iter()
                    .any(|s| s.contains(mode.name()) && s.contains("still shows")),
                "{mode:?}: {n:?}"
            );
        }
    }

    /// #531: an Engrave layer in Fill mode marks no outline, and its hatch
    /// rows thin out when zoomed out, so a small or narrow fill drew
    /// nothing. Its outline now shows, faint and never thinned, in every
    /// mode that fills.
    #[test]
    fn an_engrave_fill_always_shows_where_it_is() {
        use locus_doc::{EngraveMode, EngraveParams};
        // A hidden outline's inside shows the same way (#698).
        for (mode, stroke_off) in [
            (EngraveMode::Fill, false),
            (EngraveMode::LineFill, false),
            (EngraveMode::OffsetFill, false),
            (EngraveMode::Fill, true),
            (EngraveMode::LineFill, true),
            (EngraveMode::OffsetFill, true),
        ] {
            let mut ed = Editor::new(Document::new());
            let l = Document::default_layer();
            ed.apply(&Command::SetLayerProps {
                id: l,
                props: LayerProps {
                    operation: Some(Operation::Engrave(EngraveParams {
                        hatch_spacing: 1.0,
                        mode,
                        ..EngraveParams::default()
                    })),
                    ..LayerProps::default()
                },
            })
            .unwrap();
            // A circle whose hatch rows (95 … 105) all thin out at a far zoom.
            let c = ed
                .apply(&Command::AddEntity {
                    layer: l,
                    construction: false,
                    style: Default::default(),
                    geom: Geom::Point {
                        pos: Vec2::new(0.0, 100.0),
                    },
                })
                .unwrap()
                .entities[0];
            ed.apply(&Command::AddEntity {
                layer: l,
                construction: false,
                style: locus_doc::Style {
                    stroke_off,
                    ..Default::default()
                },
                geom: Geom::Circle {
                    center: c,
                    radius: 5.0,
                },
            })
            .unwrap();
            let ps = paths(&locus_export::prepare(ed.document(), false).model);
            let far = 0.05;
            assert!(
                ps.iter().any(|p| p.shown_at(far)),
                "{mode:?}: something shows when zoomed out"
            );
            assert!(
                ps.iter().any(|p| p.hatch && p.row.is_some()),
                "{mode:?}: the fill"
            );
        }
    }

    /// #530: a Draw layer is previewed, plain and styled objects alike,
    /// with or without a profile with a bed; an empty one says why.
    #[test]
    fn a_draw_layer_shows_plain_and_styled_objects() {
        let mut ed = Editor::new(Document::new());
        let l = Document::default_layer();
        let pt = |ed: &mut Editor, x: f64, y: f64| {
            ed.apply(&Command::AddEntity {
                layer: l,
                construction: false,
                style: Default::default(),
                geom: Geom::Point {
                    pos: Vec2::new(x, y),
                },
            })
            .unwrap()
            .entities[0]
        };
        let (a, b) = (pt(&mut ed, 0.0, 0.0), pt(&mut ed, 40.0, 0.0));
        let (c, d) = (pt(&mut ed, 0.0, 20.0), pt(&mut ed, 40.0, 20.0));
        let mut dashed = locus_doc::Style::default();
        dashed.line.dash = Some(
            locus_stroke::Dash::new(&[3.0, 2.0], 0.0, locus_stroke::DashAlign::Exact).unwrap(),
        );
        for (s, e, style) in [(a, b, locus_doc::Style::default()), (c, d, dashed)] {
            ed.apply(&Command::AddEntity {
                layer: l,
                construction: false,
                style,
                geom: Geom::Line { start: s, end: e },
            })
            .unwrap();
        }
        let bed = locus_export::profile::presets()
            .into_iter()
            .find(|p| p.bed.is_some());
        for profile in [None, bed] {
            let model = preview_model(ed.document(), profile.as_ref());
            let ps = paths(&model);
            assert!(
                ps.iter().filter(|p| p.kind == OperationKind::Draw).count() >= 2,
                "both objects are drawn: {}",
                ps.len()
            );
            assert!(empty_layer_notes(ed.document(), &model).is_empty());
        }
        // An empty Draw layer says why instead of looking broken.
        let empty = Document::new();
        let model = preview_model(&empty, None);
        let n = empty_layer_notes(&empty, &model);
        assert_eq!(n.len(), 1, "{n:?}");
        assert!(n[0].contains("nothing to show"));
    }

    #[test]
    fn preview_comes_from_the_compensated_model() {
        let mut ed = Editor::new(Document::new());
        let l = Document::default_layer();
        ed.apply(&Command::SetLayerProps {
            id: l,
            props: LayerProps {
                operation: Some(Operation::Cut(CutParams {
                    kerf_width: 1.0,
                    compensation: Compensation::Outside,
                    passes: 1,
                })),
                ..LayerProps::default()
            },
        })
        .unwrap();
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
        let model = locus_export::prepare(ed.document(), false).model;
        let ps = paths(&model);
        assert_eq!(ps.len(), 1);
        // The kerf-grown circle (r 10.5), not the sketch's.
        assert!(
            ps[0]
                .points
                .iter()
                .all(|p| (p.length() - 10.5).abs() < 1e-9)
        );
        assert!((ps[0].band - 1.0).abs() < 1e-12, "the kerf band");
        assert_eq!(ps[0].kind, OperationKind::Cut);
    }

    /// #224: the preview is drawn from the very model the exporters write, so
    /// with a 0.2 mm kerf the outer contour sits 0.1 mm outside the sketch
    /// and a hole 0.1 mm inside its edge, and the SVG carries the same path.
    #[test]
    fn kerf_preview_matches_the_exported_geometry() {
        let mut ed = Editor::new(Document::new());
        let l = Document::default_layer();
        ed.apply(&Command::SetLayerProps {
            id: l,
            props: LayerProps {
                operation: Some(Operation::Cut(CutParams {
                    kerf_width: 0.2,
                    compensation: Compensation::Outside,
                    passes: 1,
                })),
                ..LayerProps::default()
            },
        })
        .unwrap();
        let point = |ed: &mut Editor, x: f64, y: f64| {
            ed.apply(&Command::AddEntity {
                layer: l,
                construction: false,
                style: Default::default(),
                geom: Geom::Point {
                    pos: Vec2::new(x, y),
                },
            })
            .unwrap()
            .entities[0]
        };
        let corners =
            [(0.0, 0.0), (40.0, 0.0), (40.0, 30.0), (0.0, 30.0)].map(|(x, y)| point(&mut ed, x, y));
        for i in 0..4 {
            ed.apply(&Command::AddEntity {
                layer: l,
                construction: false,
                style: Default::default(),
                geom: Geom::Line {
                    start: corners[i],
                    end: corners[(i + 1) % 4],
                },
            })
            .unwrap();
        }
        let centre = point(&mut ed, 20.0, 15.0);
        ed.apply(&Command::AddEntity {
            layer: l,
            construction: false,
            style: Default::default(),
            geom: Geom::Circle {
                center: centre,
                radius: 5.0,
            },
        })
        .unwrap();
        let model = locus_export::prepare(ed.document(), false).model;
        let ps = paths(&model);
        assert_eq!(ps.len(), 2, "outline and hole");
        assert!(ps.iter().all(|p| (p.band - 0.2).abs() < 1e-12));
        let all: Vec<Vec2> = ps.iter().flat_map(|p| p.points.iter().copied()).collect();
        let (lo, hi) = all
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| {
                (lo.min(p.x), hi.max(p.x))
            });
        assert!(
            (lo + 0.1).abs() < 1e-9 && (hi - 40.1).abs() < 1e-9,
            "{lo} {hi}"
        );
        let hole: Vec<&Vec2> = all
            .iter()
            .filter(|p| p.distance(Vec2::new(20.0, 15.0)) < 6.0)
            .collect();
        assert!(!hole.is_empty());
        assert!(
            hole.iter()
                .all(|p| (p.distance(Vec2::new(20.0, 15.0)) - 4.9).abs() < 1e-9)
        );
        // Same model, same numbers in the exported file: the SVG is shifted
        // to the origin, so its width is the preview's 40.2 mm span plus the
        // 0.1 mm hairline (half each side, #450), and the hole keeps its
        // 4.9 mm radius about the shifted centre.
        let svg = String::from_utf8(locus_export::to_svg_model(&model)).unwrap();
        assert!(((hi - lo) - 40.2).abs() < 1e-9);
        assert!(svg.contains("width=\"40.3mm\""), "{svg}");
        assert!(svg.contains("cx=\"20.15\" cy=\"15.15\" r=\"4.9\""), "{svg}");
    }

    /// A 60 × 40 mm rectangle whose region has a hatched gradient.
    fn hatched(op: Operation) -> Document {
        use locus_doc::gradient::{Gradient, GradientMachine};
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let mut add = |geom: Geom| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let p: Vec<_> = [(0.0, 0.0), (60.0, 0.0), (60.0, 40.0), (0.0, 40.0)]
            .map(|(x, y)| {
                add(Geom::Point {
                    pos: Vec2::new(x, y),
                })
            })
            .to_vec();
        for i in 0..4 {
            add(Geom::Line {
                start: p[i],
                end: p[(i + 1) % 4],
            });
        }
        let mut g = Gradient::linear_from([0, 0, 0]);
        g.machine = GradientMachine::Hatch {
            min_spacing: 0.5,
            max_spacing: 2.0,
            angle: 45.0,
        };
        let key = locus_doc::regions::regions(ed.document())[0].key.clone();
        ed.apply(&Command::SetRegionFill {
            regions: vec![key],
            fill: Some(locus_doc::region_fill::RegionFill {
                gradient: Some(Box::new(g)),
                ..locus_doc::region_fill::RegionFill::colour([0, 0, 0])
            }),
        })
        .unwrap();
        ed.apply(&Command::SetLayerProps {
            id: layer,
            props: LayerProps {
                operation: Some(op),
                ..LayerProps::default()
            },
        })
        .unwrap();
        ed.into_document()
    }

    /// #620: a gradient's hatch lines are thinned like an engrave fill when
    /// they're closer than a few points; drawn all, they merged into a solid
    /// band of the operation's colour that hid the gradient.
    #[test]
    fn dense_gradient_hatch_thins_out() {
        let mut p = locus_export::profile::find("lightburn", &[]).unwrap();
        p.format = "dxf".to_owned();
        let model = preview_model(&hatched(Operation::Draw), Some(&p));
        let ps: Vec<_> = paths(&model).into_iter().filter(|p| p.hatch).collect();
        assert!(ps.len() > 20, "{}", ps.len());
        let gap = ps[0].row.map(|(_, g)| g).unwrap();
        assert!((gap - 0.5).abs() < 1e-6, "the closest spacing, {gap}");
        let shown = |pt_per_mm: f64| ps.iter().filter(|p| p.shown_at(pt_per_mm)).count();
        // 0.5 mm is 20 points: every line; 1 point: about one in four.
        assert_eq!(shown(40.0), ps.len());
        assert!(shown(2.0) * 3 < ps.len(), "{} of {}", shown(2.0), ps.len());
    }

    /// #572: the preview draws what the profile's format writes: hatch with
    /// a plotter, DXF or HPGL profile and on Engrave layers; not for SVG,
    /// no profile, or a Cut layer, which says so.
    #[test]
    fn hatch_shows_where_it_is_written() {
        let profile = |id: &str, format: &str| {
            let mut p = locus_export::profile::find(id, &[]).unwrap();
            p.format = format.to_owned();
            Some(p)
        };
        let cases = [
            (None, false),
            (profile("generic-svg", "svg"), false),
            (profile("lightburn", "dxf"), true),
            (profile("cricut", "svg"), false),
            (profile("hpgl", "hpgl"), true),
            (profile("hpgl", "svg"), true), // a plotter, whatever it writes
        ];
        for (p, lines) in &cases {
            let d = hatched(Operation::Draw);
            let model = preview_model(&d, p.as_ref());
            let got = paths(&model);
            assert_eq!(got.len() > 10, *lines, "{p:?}");
            assert_eq!(got.iter().any(|m| m.hatch), *lines, "{p:?}");
            // #599: the legend says when it draws none.
            let says = layer_notes(&d, p.as_ref());
            assert_eq!(
                says.iter().any(|s| s.contains("stays a gradient")),
                !lines,
                "{says:?}"
            );
            // Always: lines whatever the profile, and nothing to explain.
            let mut ed = Editor::new(d.clone());
            let (key, mut fill) = d
                .region_fills()
                .first_key_value()
                .map(|(k, f)| (k.clone(), f.clone()))
                .unwrap();
            fill.gradient.as_mut().unwrap().hatch_always = true;
            ed.apply(&Command::SetRegionFill {
                regions: vec![key],
                fill: Some(fill),
            })
            .unwrap();
            let always = ed.into_document();
            assert!(paths(&preview_model(&always, p.as_ref())).len() > 10);
            assert!(layer_notes(&always, p.as_ref()).is_empty());
            if p.as_ref().is_some_and(|p| !p.keeps_fills()) {
                // Exactly the geometry the writer is given.
                let made = locus_export::prepare_for(&d, false, p.as_ref()).model;
                assert_eq!(model.layers, made.dashes_as_paths(false).layers);
            }
            let engrave = locus_doc::OperationKind::Engrave.default_operation();
            let e = hatched(engrave);
            assert!(paths(&preview_model(&e, p.as_ref())).len() > 10);
            assert!(layer_notes(&e, p.as_ref()).is_empty());
            let cut = hatched(Operation::Cut(CutParams::default()));
            assert_eq!(paths(&preview_model(&cut, p.as_ref())).len(), 1);
            let n = layer_notes(&cut, p.as_ref());
            assert!(n.iter().any(|s| s.contains("hatch is ignored")), "{n:?}");
        }
    }

    /// Figures for #1043, not a check: the preview of about 10,000 holes.
    /// `cargo test --release -p locus-app -- --ignored --nocapture ten_thousand_holes`.
    #[test]
    #[ignore = "a measurement"]
    fn time_the_preview_of_ten_thousand_holes() {
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let mut add = |geom: Geom| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let center = add(Geom::Point { pos: Vec2::ZERO });
        add(Geom::Circle {
            center,
            radius: 113.0,
        });
        let regions = locus_doc::regions::regions(ed.document())
            .iter()
            .map(|r| r.key.clone())
            .collect();
        ed.apply(&Command::SetRegionFill {
            regions,
            fill: Some(locus_doc::region_fill::RegionFill {
                halftone: Some(Box::new(locus_doc::halftone::Halftone {
                    tone: locus_doc::halftone::Tone::Even,
                    angle: 0.0,
                    largest: 1.0,
                    cut_holes: true,
                    ..Default::default()
                })),
                ..locus_doc::region_fill::RegionFill::colour([0, 0, 0])
            }),
        })
        .unwrap();
        ed.apply(&Command::SetLayerProps {
            id: layer,
            props: locus_doc::LayerProps {
                operation: Some(locus_doc::OperationKind::Cut.default_operation()),
                ..Default::default()
            },
        })
        .unwrap();
        let doc = ed.into_document();
        let t = std::time::Instant::now();
        let prepared = locus_export::prepare_for(&doc, false, None);
        println!("prepare: {:?}", t.elapsed());
        let t = std::time::Instant::now();
        let preview = preview_of(&doc, &prepared, None);
        println!("preview: {:?}, {} paths", t.elapsed(), preview.paths.len());
    }

    /// #574: the preview follows a Bézier without doubling back, whichever
    /// way it turns (the owner's S-shaped one).
    #[test]
    fn a_bezier_is_followed_in_travel_order() {
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let mut add = |geom: Geom| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: locus_doc::Style {
                    width: 14.3,
                    ..locus_doc::Style::default()
                },
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let p = [
            (-80.0, -10.0),
            (-15.16, 72.7),
            (87.22, -84.89),
            (170.0, 20.0),
        ]
        .map(|(x, y)| {
            add(Geom::Point {
                pos: Vec2::new(x, y),
            })
        });
        add(Geom::Bezier {
            start: p[0],
            start_ctrl: p[1],
            end_ctrl: p[2],
            end: p[3],
        });
        let got = paths(&preview_model(ed.document(), None));
        assert_eq!(got.len(), 1);
        let pts = &got[0].points;
        let length: f64 = pts.windows(2).map(|w| w[0].distance(w[1])).sum();
        let chain: f64 = got[0]
            .chain
            .segs
            .iter()
            .map(locus_region::Seg::length)
            .sum();
        assert!((length - chain).abs() < 0.01, "{length} {chain}");
        for w in pts.windows(3) {
            assert!((w[1] - w[0]).dot(w[2] - w[1]) >= 0.0, "doubles back: {w:?}");
        }
        assert!(got[0].band > 14.0);
    }
}

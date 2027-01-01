// SPDX-License-Identifier: AGPL-3.0-or-later
//! App state (#294, design §7.3): the one mutable state every view and
//! action works on. It owns the document behind the command API, the view,
//! the selection and the active tool's state, and holds no egui widgets.
//!
//! Views and actions read it and change the document only through
//! [`AppState::apply`] / [`AppState::apply_reporting`], which run a
//! `locus_doc::Command` through the `Sketcher` (SPEC §11).

use crate::constrain::{self, Kind};
use crate::demo;
use crate::modify_tool::{Modify, TransformMode};
use crate::scene::Scene;
use crate::settings::Units;
use crate::tool::{ConstrainTool, Flow, ModifyTool, ToolCx, ToolEvent, ToolKind};
use crate::tools::Tool;
use crate::views::text_ui::FontCatalog;
use locus_doc::{Command, ConstraintId, DocError, Document, EntityId, Geom, Sketcher};
use locus_geom::{Aabb, Vec2};
use std::collections::BTreeSet;

mod doc;
mod selection;
mod tools;
mod view;
pub(crate) use view::Marking;

pub use doc::{DocState, Refusal};
pub use selection::SelectionState;
pub use tools::{DimEdit, DimTarget, ToolState};
pub use view::ViewState;

/// Pick radius in screen points (converted to mm by the zoom).
pub(crate) const HIT_TOL_PT: f64 = 6.0;

/// Everything the editor knows (design §7.3), split by concern so views
/// and tools borrow only what they need.
/// Most Béziers whose handles show at once (#512).
pub(crate) const MAX_HANDLE_BEZIERS: usize = 200;

pub struct AppState {
    /// The document behind the command API, its scene and solve report.
    pub(crate) doc: DocState,
    /// Zoom and pan, the canvas rectangle, preview toggles, touch input.
    pub(crate) view: ViewState,
    /// Selected and hovered entities and regions; never in the document.
    pub(crate) selection: SelectionState,
    /// The active drawing or modify tool and its in-progress input.
    pub(crate) tools: ToolState,
}

/// Said when an export finds kept regions that its own search does not
/// (#811, ADR 0025).
const REGIONS_CORRECTED: &str =
    "Some closed areas were out of date and have been corrected. Check your fills.";

impl Default for AppState {
    /// On the demo sketch: the fixture tests draw and constrain against.
    /// The app itself opens on [`AppState::untitled`].
    fn default() -> Self {
        let mut st = Self {
            doc: DocState::default(),
            view: ViewState::default(),
            selection: SelectionState::default(),
            tools: ToolState::default(),
        };
        st.load(demo::sketch());
        st
    }
}

impl AppState {
    /// Pick tolerances at the current zoom and input (#470): Bézier handles
    /// are grabbed within half the theme's handle target, or the touch
    /// tolerance when that is larger.
    pub(crate) fn pick_tol(&self) -> crate::hit::Tol {
        let per_mm = self.view.camera.pt_per_mm;
        crate::hit::Tol {
            curve: self.view.tol_pt / per_mm,
            handle: f64::from(crate::theme::HANDLE_HIT_PX / 2.0).max(self.view.tol_pt) / per_mm,
        }
    }

    /// A new, empty untitled document, centred on the origin: how the app
    /// opens, ready to draw (#383, #366), as File ▸ New leaves it.
    pub fn untitled() -> Self {
        let mut st = Self::default();
        st.load(Document::new());
        st.centre_on_origin();
        st
    }

    /// What was picked in the drawing being replaced (#1022): its ids and
    /// places mean something else, or nothing, in the next one.
    fn forget_picked(&mut self) {
        self.view.browser_layer = None;
        self.view.point_walk.clear();
        self.tools.transform.reset();
        self.tools.mirror.axis = None;
        self.tools.calibrate.begin(None);
        self.tools.path_text.text = None;
        self.tools.path_text.hover.clear();
        self.tools.path_pattern.curves.clear();
        self.tools.path_pattern.hover.clear();
        self.tools.corner_pick = None;
        self.tools.corner_edit = None;
        self.tools.corner_edit_pending = None;
        self.tools.corner_drag = None;
        self.close_text_dialog();
        self.tools.text_edit = None;
    }

    /// Replace the document (new / sample). Clears the undo history.
    pub fn load(&mut self, doc: Document) {
        self.load_sketcher(Sketcher::new(doc), None);
    }

    /// [`Self::load`] with the sketcher and first scene a worker has made
    /// (#1041).
    pub(crate) fn load_made(&mut self, sketcher: Sketcher, scene: Scene) {
        self.load_sketcher(sketcher, Some(scene));
    }

    fn load_sketcher(&mut self, sketcher: Sketcher, scene: Option<Scene>) {
        // Whatever was being placed goes with the drawing it was in.
        self.tools.placing = None;
        // Held edits were made on the drawing that is going (#1070).
        self.tools.held = Default::default();
        self.doc.sketcher = sketcher;
        self.doc
            .sketcher
            .set_plugin_runner(self.doc.plugin_runner.clone());
        self.doc.generation += 1;
        self.forget_picked();
        // Brush ids are per document (§4, §10): a brush from the last document
        // never carries over, and never picks up an unrelated brush that has
        // the same id in this one (#678).
        self.doc.current_style.line.brush = None;
        self.selection.regions = crate::views::canvas::RegionUi::default();
        self.doc.active_layer = self.active_layer();
        self.tools.dragging = false;
        self.selection.items.clear();
        self.tools.host.tool_mut().reset();
        self.tools.typed.clear();
        self.doc.notice = None;
        self.tools.dim_edit = None;
        self.doc.refusal = None;
        // The last document's lines are never shown over this one (#932),
        // and its curves' arcs aren't held on to (#732).
        self.clear_machine();
        self.doc.stroke_mesh.get_mut().forget_fits();
        match scene {
            // Built with no handles, as nothing is selected yet.
            Some(scene) => {
                self.selection.handles.clear();
                self.drop_old_history();
                self.doc.scene_stamp += 1;
                self.doc.scene = scene;
                self.doc.regions_followup = false;
                self.settle_scene(false);
            }
            None => self.rebuild(),
        }
        // Re-fit, keeping whether it centres the origin (#366): the start-up
        // document (or a restored autosave) does; callers that open a file
        // ask for a content fit.
        let origin = self.view.fit_origin;
        self.request_fit();
        self.view.fit_origin = origin;
    }

    /// The drawing tool in use (Select while a modify tool is active).
    pub fn tool(&self) -> Tool {
        self.tools.host.draw_kind()
    }

    pub fn set_tool(&mut self, tool: Tool) {
        self.accept_place();
        self.tools.trace.stop_dropping();
        let layer = self.active_layer();
        self.view.woken_arc = None;
        self.tools.host.set_draw(tool, layer);
        self.tools.typed.clear();
        self.tools.corner_pick = None;
        self.tools.corner_edit = None;
        self.tools.corner_edit_pending = None;
        self.tools.corner_drag = None;
        self.tools.offset_draft = None;
        self.tools.offset_edit = None;
        self.tools.pattern_flag = None;
        self.tools.width.reset();
        self.doc.notice = None;
    }

    /// CREATE ▸ Circumscribed / Inscribed Polygon (#389): the centre
    /// polygon tool, with its kind set; the side count carries over.
    pub fn set_polygon_tool(&mut self, circumscribed: bool) {
        self.tools.host.set_polygon_kind(circumscribed);
        self.set_tool(Tool::Polygon);
    }

    /// The active modify tool (SPEC §6.2), if any.
    pub fn modify(&self) -> Option<Modify> {
        self.tools.host.modify()
    }

    pub fn set_modify(&mut self, m: Modify) {
        // Switching between Move, Rotate and Scale keeps the values and the
        // pivot, as the dialog's mode switch does (design §6.7).
        self.tools.trace.stop_dropping();
        let was_transform = matches!(self.modify(), Some(Modify::Transform(_)));
        // The Width tool edits the selected stroke, so it needs one first
        // (#426, design §4); the tool you were in stays when it can't start.
        let width = if m == Modify::Width {
            match self.width_build() {
                Ok(t) => Some(t),
                Err(why) => {
                    self.doc.notice = Some(why);
                    return;
                }
            }
        } else {
            None
        };
        self.set_tool(Tool::Select);
        // Move/rotate/scale and patterns work on the selection; the others
        // pick curves.
        match m {
            Modify::Transform(_) => {
                if !was_transform {
                    self.tools.transform.reset();
                }
            }
            Modify::Pattern(_) => self.tools.pattern.begin(),
            Modify::PatternOnPath => {
                let selected = self.selection.items.iter().next().is_some();
                self.tools.path_pattern.begin(selected);
            }
            Modify::TextOnPath => {
                // A text already selected is the one to bind.
                let doc = self.doc.sketcher.document();
                let text = self
                    .selection
                    .items
                    .iter()
                    .find(|id| doc.text(*id).is_some());
                self.tools.path_text.begin(text);
            }
            Modify::Calibrate => {
                // On the reference picked in the Browser, if it is one.
                let doc = self.doc.sketcher.document();
                let layer = self.view.browser_layer.filter(|l| {
                    doc.layer(*l)
                        .is_some_and(|l| matches!(l.operation, locus_doc::Operation::Reference))
                });
                self.tools.calibrate.begin(layer);
                self.selection.items.clear();
            }
            // The selection is what it edits; keep it.
            Modify::Width => self.tools.width.set_target(width),
            Modify::Mirror => {
                // Selection first, then the line (design §6.9).
                self.tools.mirror.picking =
                    !self.selection.items.is_empty() || self.tools.mirror.axis.is_none();
            }
            Modify::Fillet | Modify::Chamfer => {
                // A selected fillet or chamfer is resized (#445); the dialog
                // takes its sizes on the next frame, which knows the units.
                let doc = self.doc.sketcher.document();
                let fit: Vec<EntityId> = self
                    .selection
                    .items
                    .iter()
                    .filter(|id| m.resizes(doc, *id))
                    .collect();
                self.tools.corner_edit_pending = match fit.as_slice() {
                    [one] => Some(*one),
                    _ => None,
                };
                if self.tools.corner_edit_pending.is_none() {
                    self.selection.items.clear();
                }
            }
            _ => self.selection.items.clear(),
        }
        self.tools.host.set(Box::new(ModifyTool::new(m)));
    }

    /// Hand an event to the active tool and carry out what it asks
    /// (design §7.2): notices, selection, and a commit as one command
    /// (SPEC §11). `hover` is the curve under the pointer.
    pub(crate) fn tool_event(
        &mut self,
        ev: ToolEvent,
        hover: Option<EntityId>,
        units: Units,
    ) -> Flow {
        // The Style eyedropper takes the next click, whatever the tool
        // (design §6.2); Esc puts it away.
        if self.tools.eyedropper {
            match ev {
                ToolEvent::Click(_) => {
                    if let Some(id) = hover {
                        self.eyedrop(id);
                    }
                    return Flow::Continue;
                }
                ToolEvent::Esc => {
                    self.tools.eyedropper = false;
                    return Flow::Continue;
                }
                _ => {}
            }
        }
        let text = if self.tool() == Tool::Text && matches!(ev, ToolEvent::Click(_)) {
            match self.tools.text_settings.to_data(&self.tools.fonts.library) {
                Ok(t) => Some(t),
                Err(e) => {
                    self.doc.notice = Some(e.to_string());
                    None
                }
            }
        } else {
            None
        };
        let layer = self.active_layer();
        let selection = self.selected();
        let mut cx = ToolCx {
            doc: self.doc.sketcher.document(),
            scene: &self.doc.scene,
            tol: self.view.tol_pt / self.view.camera.pt_per_mm,
            units,
            layer,
            style: self.drawing_style(),
            construction: self.doc.construction_linetype,
            selection,
            hover,
            text,
            notice: None,
            select: None,
            offset: None,
            corner_pick: None,
            corner_edit: None,
        };
        let flow = self.tools.host.tool_mut().event(ev, &mut cx);
        let (notice, select, offset) = (cx.notice, cx.select, cx.offset);
        let corner_edit = cx.corner_edit;
        if let Some(pair) = cx.corner_pick {
            self.tools.corner_pick = Some(pair);
            self.tools.corner_edit = None;
            self.tools.corner_focus = true;
        }
        if let Some(n) = notice {
            self.doc.notice = n;
        }
        if let Some(ids) = select {
            self.selection.items.set_all(ids);
        }
        if let Some((id, at)) = offset {
            self.offset_click(id, at, units);
        }
        if let Some(id) = corner_edit {
            self.corner_edit_begin(id, units);
        }
        match flow {
            Flow::Commit => self.commit_tool(),
            Flow::Done if !matches!(self.tools.host.kind(), ToolKind::Constrain(_)) => {
                self.set_tool(Tool::Select);
            }
            _ => {}
        }
        flow
    }

    /// Run the active tool's command. Drawing tools report a failure in the
    /// status bar; the rest also highlight a refusal (#72).
    fn commit_tool(&mut self) {
        let Some(cmd) = self.tools.host.tool_mut().commit() else {
            return;
        };
        let ok = match self.tools.host.kind() {
            ToolKind::Draw(_) => match self.apply(&cmd) {
                Ok(()) => {
                    self.doc.notice = None;
                    true
                }
                Err(e) => {
                    self.doc.notice = Some(e.to_string());
                    false
                }
            },
            _ => self.apply_reporting(&cmd),
        };
        let placed_text = self.tool() == Tool::Text;
        let after = self.tools.host.tool_mut().committed(ok);
        if let Some(id) = after.select {
            self.selection.items.set_all([id]);
            if placed_text {
                // Placed: open it for typing straight away (design §6.5).
                self.set_tool(Tool::Select);
                self.open_text_dialog(id, true);
            }
        }
        if self.doc.notice.is_none() {
            self.doc.notice = after.notice;
        }
        if ok && self.modify().is_some() {
            self.selection.hover = None;
        }
    }

    /// True when the selection has something to move, rotate or scale.
    pub fn can_transform(&self) -> bool {
        !self.selection.items.is_empty() || self.reference_target().is_some()
    }

    /// The reference the Move / Rotate / Scale tools act on (#463, ADR 0019
    /// decision 9): a Reference layer picked in the Browser or by clicking
    /// its image, or a selection made only of one reference's geometry.
    /// The tools then move the whole reference with one
    /// `TransformReference`, since its locked layer refuses edits by hand.
    pub(crate) fn reference_target(&self) -> Option<locus_doc::LayerId> {
        let doc = self.doc.sketcher.document();
        let is_ref = |l: locus_doc::LayerId| {
            doc.layer(l)
                .is_some_and(|l| matches!(l.operation, locus_doc::Operation::Reference))
        };
        if self.selection.items.is_empty() {
            return self.view.browser_layer.filter(|l| is_ref(*l));
        }
        let mut layers = self
            .selection
            .items
            .iter()
            .map(|id| doc.entity(id).map(|e| e.layer));
        let first = layers.next()??;
        (is_ref(first) && layers.all(|l| l == Some(first))).then_some(first)
    }

    /// The centre of the selection's bounding box: where the manipulator
    /// sits and, unless a pivot was placed, what Rotate and Scale turn
    /// about (design §6.7).
    pub fn selection_center(&self) -> Option<Vec2> {
        if let Some(layer) = self.reference_target() {
            return locus_doc::reference::centre(self.doc.sketcher.document(), layer);
        }
        self.doc
            .scene
            .items
            .iter()
            .filter(|i| self.selection.items.contains(i.id))
            .map(|i| i.bbox)
            .reduce(Aabb::union)
            .map(|b| b.min.lerp(b.max, 0.5))
    }

    /// What Rotate and Scale do to the patterns in the selection (#558):
    /// the user's pick, else the whole pattern when any of its copies is
    /// selected and each shape when only its source is. `None` without one.
    pub(crate) fn pattern_mode(&self) -> Option<locus_doc::transform::PatternMode> {
        use locus_doc::transform::PatternMode;
        let sel: Vec<EntityId> = self.selection.items.iter().collect();
        let (by_copy, by_source) =
            locus_doc::transform::patterns_in(self.doc.sketcher.document(), &sel);
        if by_copy.is_empty() && by_source.is_empty() {
            return None;
        }
        Some(
            self.tools
                .transform
                .pattern
                .unwrap_or(if by_copy.is_empty() {
                    PatternMode::Each
                } else {
                    PatternMode::Whole
                }),
        )
    }

    /// Where a transform turns or scales about when no pivot was placed: the
    /// selection's centre, or the centre of the circular pattern that is
    /// turned as a whole (its copies' box isn't centred on it).
    pub(crate) fn transform_center(&self, mode: TransformMode) -> Option<Vec2> {
        use locus_doc::transform::PatternMode;
        let doc = self.doc.sketcher.document();
        if mode != TransformMode::Move && self.pattern_mode() == Some(PatternMode::Whole) {
            let sel: Vec<EntityId> = self.selection.items.iter().collect();
            let (by_copy, by_source) = locus_doc::transform::patterns_in(doc, &sel);
            let mut all = by_copy.into_iter().chain(by_source);
            if let (Some(rid), None) = (all.next(), all.next())
                && let Some(locus_doc::RecipeKind::Circular { centre, .. }) =
                    doc.recipe(rid).map(|r| &r.kind)
            {
                return doc.point_pos(*centre);
            }
        }
        self.selection_center()
    }

    /// Move, rotate or scale the selection by the tool's values, as one undo
    /// step (SPEC §6.2, §11). Constraints the transform itself breaks
    /// (a rotated rectangle's horizontals) go in the same step and are named
    /// in the status bar; when constraints forbid it, they are named and
    /// highlighted instead. Returns whether it was applied.
    pub fn apply_transform(&mut self, mode: TransformMode, units: Units) -> bool {
        if let Some(layer) = self.reference_target() {
            // A reference moves as a whole, never copied (#463).
            let center = self.selection_center().unwrap_or(Vec2::ZERO);
            let transform = self.tools.transform.transform(mode, center);
            return self.apply_reporting(&Command::TransformReference { layer, transform });
        }
        let sel: Vec<EntityId> = self.selection.items.iter().collect();
        let center = self.transform_center(mode).unwrap_or(Vec2::ZERO);
        let t = self.tools.transform.transform(mode, center);
        let patterns = self.pattern_mode().unwrap_or_default();
        let copy = self.tools.transform.copy;
        self.apply_plan(&sel, t, copy, patterns, mode.label(), units)
    }

    /// Transform `sel` by `t`, reporting what it removed or what holds it
    /// ([`Self::apply_transform`], and dragging a selection, #591).
    pub(crate) fn apply_plan(
        &mut self,
        sel: &[EntityId],
        t: locus_doc::transform::Transform,
        copy: bool,
        patterns: locus_doc::transform::PatternMode,
        label: &str,
        units: Units,
    ) -> bool {
        let doc = self.doc.sketcher.document();
        match locus_doc::transform::transform_patterns(doc, sel, t, copy, patterns) {
            Ok(plan) => {
                let names: Vec<String> = plan
                    .dropped
                    .iter()
                    .filter_map(|c| doc.constraint(*c))
                    .map(|c| constrain::describe(doc, c, units))
                    .collect();
                let ok = self.apply_reporting(&plan.command);
                if ok && !names.is_empty() {
                    let s = if names.len() == 1 { "" } else { "s" };
                    self.doc.notice = Some(format!(
                        "{}: removed {} constraint{s} that no longer hold: {}",
                        label,
                        names.len(),
                        names.join("; ")
                    ));
                }
                ok
            }
            Err(locus_doc::modify::ModifyError::Blocked(cs)) => {
                let n = cs.len();
                let names: Vec<String> = cs
                    .iter()
                    .filter_map(|c| doc.constraint(*c))
                    .map(|c| constrain::describe(doc, c, units))
                    .collect();
                self.doc.notice = Some(if names.is_empty() {
                    "Constraints hold the selection in place".to_owned()
                } else {
                    format!("Held in place by: {}", names.join("; "))
                });
                self.doc.refusal = Some(Refusal {
                    constraints: cs,
                    entities: sel.to_vec(),
                    without: None,
                    redundant: false,
                    as_driven: None,
                    message: Some(if n == 1 {
                        "The highlighted constraint holds the selection, so it was not moved."
                            .to_owned()
                    } else {
                        format!(
                            "The {n} highlighted constraints hold the selection, so it was not \
                             moved."
                        )
                    }),
                });
                false
            }
            // Not a constraint: say what it is (#537).
            Err(locus_doc::modify::ModifyError::Refused(why)) => {
                self.doc.notice = Some(why.clone());
                self.doc.refusal = Some(Refusal {
                    constraints: Vec::new(),
                    entities: sel.to_vec(),
                    without: None,
                    redundant: false,
                    as_driven: None,
                    message: Some(why),
                });
                false
            }
            Err(e) => {
                self.doc.notice = Some(e.to_string());
                false
            }
        }
    }

    /// Say `text` in the status bar as the news of something just done: a
    /// repeat of the same words still counts as said again (#642).
    pub fn say(&mut self, text: String) {
        self.doc.notice = Some(text);
        self.doc.said = self.doc.said.wrapping_add(1);
    }

    /// [`Self::hint`] in full, for the hover text and a screen reader.
    pub fn full_hint(&self) -> String {
        self.brief().map_or_else(|| self.hint(), |b| b.full.clone())
    }

    /// [`Self::hint`] for a status bar `width` wide: a long layer name is
    /// shortened, so that what follows it still shows (#889). `measure`
    /// gives a text's width.
    pub fn fitted_hint(&self, width: f32, measure: impl Fn(&str) -> f32) -> String {
        let hint = self.hint();
        let Some(b) = self.brief() else {
            // #891: too long for a half-width window; the hover text and a
            // screen reader still get the whole of it.
            if hint == crate::tools::Tool::Select.prompt(0) && measure(&hint) > width {
                return "Click to select, drag to move or for a box".to_owned();
            }
            return hint;
        };
        let Some(name) = b.name.as_deref().filter(|_| measure(&b.lead) > width) else {
            return hint;
        };
        let after = b.shown.strip_prefix(b.lead.as_str()).unwrap_or_default();
        let at = format!("out: {name} is ");
        let letters: Vec<char> = name.chars().collect();
        // The longest start of the name that leaves room.
        let (mut fits, mut over) = (0, letters.len());
        let lead = |n: usize| {
            let start: String = letters[..n].iter().collect();
            b.lead
                .replacen(&at, &format!("out: {}… is ", start.trim_end()), 1)
        };
        while over - fits > 1 {
            let mid = fits.midpoint(over);
            if measure(&lead(mid)) > width {
                over = mid;
            } else {
                fits = mid;
            }
        }
        format!("{}{after}", lead(fits))
    }

    /// What to tell the user: the last problem, else the tool's next step.
    pub fn hint(&self) -> String {
        match &self.doc.notice {
            Some(n) => n.clone(),
            None => self
                .corner_hint()
                .or_else(|| self.group_hint())
                .unwrap_or_else(|| self.tools.host.tool().prompt().into_owned()),
        }
    }

    /// What a drag does over a selection of several entities (#591).
    fn group_hint(&self) -> Option<String> {
        if self.tool() != crate::tools::Tool::Select || self.modify().is_some() {
            return None;
        }
        let hover = self.selection.hover;
        let on = hover.is_some() && self.group_at(hover, Vec2::ZERO).is_some();
        on.then(|| "Drag to move the whole selection; Alt + drag pulls just this part".to_owned())
    }

    /// Fillet / Chamfer status-bar hints for resizing (#445): what a click
    /// on the fillet or chamfer under the pointer does, and how to resize
    /// the one picked.
    fn corner_hint(&self) -> Option<String> {
        let m = self.modify().filter(|m| m.takes_two())?;
        let what = m.label().to_lowercase();
        if self.tools.corner_edit.is_some() {
            let size = if m == Modify::Fillet {
                "radius"
            } else {
                "distance"
            };
            return Some(format!(
                "Resizing the {what}: drag the handle or type the {size}; Enter applies, Esc cancels"
            ));
        }
        if self.tools.corner_pick.is_some() || self.tools.host.tool().busy() {
            return None;
        }
        let doc = self.doc.sketcher.document();
        self.selection
            .hover
            .filter(|id| m.resizes(doc, *id))
            .map(|_| format!("Click to resize this {what}"))
    }

    /// DOF and solve status for the status bar — the solver's own report
    /// (#72, SPEC §5 Solver UX).
    pub fn solve_summary(&self) -> String {
        let st = self.doc.sketcher.state();
        match st.status {
            locus_doc::Status::FullyConstrained => "Fully constrained".to_owned(),
            locus_doc::Status::UnderConstrained => format!("Under-constrained · DOF {}", st.dof),
            _ => format!(
                "Over-constrained · {} conflicting, {} redundant",
                st.conflicts.len(),
                st.redundant.len()
            ),
        }
    }

    /// Constraints and entities to draw in the conflict colour: the solver's
    /// conflicting and redundant sets, plus whatever a refused constraint
    /// clashed with.
    pub(crate) fn flagged(&self) -> (BTreeSet<ConstraintId>, BTreeSet<EntityId>) {
        let st = self.doc.sketcher.state();
        let mut cs = BTreeSet::new();
        let mut es = BTreeSet::new();
        for g in st.conflicts.iter().chain(&st.redundant) {
            cs.extend(g.constraints.iter().copied());
            es.extend(g.entities.iter().copied());
        }
        if let Some(r) = &self.doc.refusal {
            cs.extend(r.constraints.iter().copied());
            es.extend(r.entities.iter().copied());
        }
        (cs, es)
    }

    pub(crate) fn selected(&self) -> Vec<EntityId> {
        self.selection.items.iter().collect()
    }

    /// Does the current selection support this constraint (#70)?
    pub fn can_constrain(&self, kind: Kind) -> bool {
        constrain::plan(kind, self.doc.sketcher.document(), &self.selected()).is_ok()
    }

    /// Apply a geometric constraint to the selection (#70). A refusal (wrong
    /// selection, or the solver's conflict pre-check) is explained in the
    /// status bar.
    pub fn constrain(&mut self, kind: Kind) {
        // A constraint is a tool whose needs the selection meets, so it
        // commits as soon as it is picked; the active tool stays (design §3).
        let prev = self.tools.host.swap(Box::new(ConstrainTool::new(kind)));
        self.tool_event(ToolEvent::Activate, None, Units::Mm);
        self.tools.host.swap(prev);
    }

    pub fn can_dimension(&self) -> bool {
        constrain::infer_dimension(self.doc.sketcher.document(), &self.selected()).is_ok()
    }

    /// The dimension tool: infer the dimension from the selection and open
    /// the inline value editor (#70).
    pub fn start_dimension(&mut self, units: Units) {
        match constrain::infer_dimension(self.doc.sketcher.document(), &self.selected()) {
            Ok((spec, value)) => {
                self.tools.dim_edit = Some(DimEdit {
                    target: DimTarget::New(spec),
                    what: spec.label(),
                    angle: spec.is_angle(),
                    text: format_value(value, spec.is_angle(), units),
                    at: constrain::dim_anchor(self.doc.sketcher.document(), spec),
                    fresh: true,
                });
                self.doc.notice = None;
            }
            Err(why) => self.doc.notice = Some(why),
        }
    }

    /// Double-click on a dimension: edit its value in place.
    pub(crate) fn edit_existing_dimension(&mut self, id: ConstraintId, units: Units) {
        let doc = self.doc.sketcher.document();
        let Some(c) = doc.constraint(id) else {
            return;
        };
        let Some(dim) = c.dimension() else {
            return;
        };
        if dim.driven {
            self.doc.notice = Some("A driven dimension is measured; it can't be edited".to_owned());
            return;
        }
        let angle = matches!(c, locus_doc::Constraint::Angle { .. });
        let at = c
            .references()
            .first()
            .and_then(|&r| match doc.entity(r)?.geom {
                Geom::Point { pos } => Some(pos),
                Geom::Line { .. } => doc.line(r).map(|l| l.eval(0.5)),
                Geom::Circle { .. } => doc.circle(r).map(|c| c.center),
                Geom::Arc { .. } => doc.arc(r).map(|a| a.center),
                Geom::Bezier { .. } => doc.cubic(r).map(|c| c.eval(0.5)),
                Geom::Text { anchor, .. } => doc.point_pos(anchor),
            })
            .unwrap_or(Vec2::ZERO);
        self.tools.dim_edit = Some(DimEdit {
            target: DimTarget::Existing(id),
            what: c.name(),
            angle,
            text: doc.dimension_expr(id).map_or_else(
                || format_value(dim.value, angle, units),
                |s| to_display(s, units),
            ),
            at,
            fresh: true,
        });
    }

    /// Run a command; on failure, explain in the status bar. A constraint the
    /// solver's pre-check refuses is kept as a [`Refusal`]: the conflicting
    /// set is highlighted and a dimension can be added as driven (#72).
    pub(crate) fn apply_reporting(&mut self, cmd: &Command) -> bool {
        self.accept_place();
        // A covering layer leaving Draw says what became of the option (#875).
        let covered = match cmd {
            Command::SetLayerProps { id, props } if props.operation.is_some() => self
                .doc
                .sketcher
                .document()
                .layer(*id)
                .filter(|l| l.covers_below())
                .map(|_| *id),
            _ => None,
        };
        match self.apply(cmd) {
            Ok(()) => {
                let now = |id| self.doc.sketcher.document().layer(id);
                self.doc.notice = covered
                    .and_then(now)
                    .filter(|l| !l.covers_below())
                    .map(|l| {
                        format!(
                            "\"{}\" no longer covers the layers below: only a Draw layer can. The tick comes back if you make it a Draw layer again",
                            l.name
                        )
                    });
                self.doc.refusal = None;
                true
            }
            Err(e) => {
                self.doc.notice = Some(e.to_string());
                self.doc.refusal = match &e {
                    DocError::Conflict {
                        constraints,
                        entities,
                    }
                    | DocError::Redundant {
                        constraints,
                        entities,
                    } => Some(Refusal {
                        constraints: constraints.clone(),
                        entities: entities.clone(),
                        redundant: matches!(e, DocError::Redundant { .. }),
                        as_driven: match cmd {
                            Command::AddConstraint { constraint } => {
                                constrain::as_driven(constraint)
                                    .map(|constraint| Command::AddConstraint { constraint })
                            }
                            _ => None,
                        },
                        message: None,
                        without: None,
                    }),
                    _ => None,
                };
                false
            }
        }
    }

    /// Enter in the inline editor: a plain number (in the display units), or
    /// an expression over the document's parameters (in millimetres, angles
    /// in degrees). Returns whether it was applied; on failure the editor
    /// stays open with the reason shown.
    pub(crate) fn commit_dimension(&mut self, edit: &DimEdit, units: Units) -> bool {
        if let DimTarget::Pattern(rid) = edit.target {
            return match self.pattern_command(rid, &edit.text, units) {
                Ok(cmd) => self.apply_reporting(&cmd),
                Err(why) => {
                    self.doc.notice = Some(why);
                    false
                }
            };
        }
        if let DimTarget::Offset(rid) = edit.target {
            let mm =
                parse_number(&edit.text).map(|v| if units == Units::Inch { v * 25.4 } else { v });
            return match self.offset_command(rid, mm, &to_stored(&edit.text, units)) {
                Some(cmd) => self.apply_reporting(&cmd),
                None => false,
            };
        }
        if let Some(v) = parse_number(&edit.text) {
            let value = if edit.angle {
                v.to_radians()
            } else if units == Units::Inch {
                v * 25.4
            } else {
                v
            };
            let cmd = match edit.target {
                DimTarget::New(spec) => Command::AddConstraint {
                    constraint: spec.constraint(value, false),
                },
                DimTarget::Existing(id) => Command::SetDimension { id, value },
                DimTarget::Offset(_) | DimTarget::Pattern(_) => return false,
            };
            return self.apply_reporting(&cmd);
        }
        let expr = if edit.angle {
            edit.text.trim().to_owned()
        } else {
            to_stored(&edit.text, units)
        };
        let cmd = match edit.target {
            DimTarget::New(spec) => Command::AddDimensionExpr {
                constraint: spec.constraint(1.0, false),
                expr,
            },
            DimTarget::Existing(id) => Command::SetDimensionExpr {
                id,
                expr: Some(expr),
            },
            DimTarget::Offset(_) | DimTarget::Pattern(_) => return false,
        };
        self.apply_reporting(&cmd)
    }

    /// Whether the canvas lets a plain-key shortcut through: not while a
    /// value is typed or the dimension editor is open (#68, #70). A focused
    /// text field is checked by the registry's dispatch.
    pub fn accepts_keys(&self) -> bool {
        self.tools.dim_edit.is_none() && self.tools.typed.is_empty()
    }

    /// True while a drawing tool has clicks pending.
    pub fn is_drawing(&self) -> bool {
        matches!(self.tools.host.kind(), ToolKind::Draw(_)) && self.tools.host.tool().busy()
    }

    /// Whether the pointer was over the canvas last frame: plain-letter
    /// shortcuts only act there.
    pub fn pointer_over(&self) -> bool {
        self.view.pointer_over
    }

    /// Delete the selection with its dependents as one undo step (#223,
    /// SPEC §11). Run by the `edit.delete` action, whose key waits while a
    /// typed value or a text field has the keyboard.
    /// Normal/Construction on the selection (design §6.10, #289), as one
    /// command: if every selected entity is construction they all become
    /// normal, otherwise they all become construction. Recipe outputs
    /// (offset, pattern and mirror copies) are included and keep the flag
    /// when their recipe regenerates (#421); copies of a selected source
    /// follow it. `None` when nothing is selected.
    pub(crate) fn construction_toggle(&self) -> Option<Command> {
        let ids = self.construction_flags();
        if ids.is_empty() {
            return None;
        }
        let construction = !ids.iter().all(|(_, c)| *c);
        Some(Command::SetConstruction {
            entities: ids.into_iter().map(|(id, _)| id).collect(),
            construction,
        })
    }

    /// Each selected entity and its construction flag: what the X toggle
    /// acts on, recipe outputs included (#421).
    fn construction_flags(&self) -> Vec<(EntityId, bool)> {
        let doc = self.doc.sketcher.document();
        self.selection
            .items
            .iter()
            .filter_map(|id| doc.entity(id).map(|e| (id, e.construction)))
            .collect()
    }

    /// The Inspector's Construction box for the selection (#471): `(ticked,
    /// mixed)` from the same entities the toggle changes, so the box always
    /// shows what a click will flip. `None` with nothing to toggle.
    pub(crate) fn construction_state(&self) -> Option<(bool, bool)> {
        let flags = self.construction_flags();
        if flags.is_empty() {
            return None;
        }
        let all = flags.iter().all(|(_, c)| *c);
        let any = flags.iter().any(|(_, c)| *c);
        Some((all, any && !all))
    }

    /// Delete the selection, with what is built on it, as one undo step
    /// (#223). Offsets and patterns go with what they are built on (#365);
    /// when that removes recipes the user didn't pick, they are asked first
    /// (`confirm_delete`).
    pub fn delete_selection(&mut self) {
        let ids: Vec<EntityId> = self.selection.items.iter().collect();
        let Some(plan) = locus_doc::delete::delete_plan(self.doc.sketcher.document(), &ids) else {
            return;
        };
        if plan.dependent_recipes.is_empty() {
            self.run_delete(&plan.command);
        } else {
            self.tools.pending_delete = Some((plan.command, plan.dependent_recipes.len()));
        }
    }

    /// The user's answer to a pending delete.
    pub(crate) fn confirm_delete(&mut self, yes: bool) {
        if let Some((cmd, _)) = self.tools.pending_delete.take()
            && yes
        {
            self.run_delete(&cmd);
        }
    }

    fn run_delete(&mut self, cmd: &Command) {
        if self.apply_reporting(cmd) {
            self.selection.items.clear();
        }
    }

    /// The document as it stands (read-only; changes go through commands).
    pub fn document(&self) -> &Document {
        self.doc.sketcher.document()
    }

    /// Run a command and refresh the derived scene.
    #[allow(dead_code)] // first caller: the sketch tools (#68)
    pub fn apply(&mut self, cmd: &Command) -> Result<(), DocError> {
        self.accept_place();
        self.doc.sketcher.apply(cmd)?;
        self.rebuild();
        Ok(())
    }

    /// [`Self::apply`] for an import (#838). The view stops following the
    /// content, so that an image already on show stays where the user sees
    /// it; one that isn't all on show is brought into view by the next frame.
    pub fn apply_placed(&mut self, cmd: &Command) -> Result<(), DocError> {
        self.accept_place();
        self.apply(cmd)?;
        self.view.auto_fit = false;
        if let Command::Compound { commands, .. } = cmd {
            self.view.reveal = commands.iter().find_map(|c| match c {
                Command::AddImage { image, .. } => Some(image.bounds()),
                _ => None,
            });
        }
        Ok(())
    }

    /// [`Self::apply`] for a painted stroke: the regions are worked out a
    /// moment later, when the pointer rests ([`Self::drive_regions`]), not in
    /// the frame the stroke is let go in (#795). The document and undo step
    /// are the same.
    pub fn apply_stroke(&mut self, cmd: &Command) -> Result<(), DocError> {
        self.accept_place();
        self.doc.sketcher.apply_deferred(cmd)?;
        self.doc.defer_since = None;
        self.rebuild();
        Ok(())
    }

    /// Undo the last step (SPEC §11); returns its label.
    pub fn undo(&mut self) -> Option<String> {
        // While a drawing is being placed, Undo takes it back (#942).
        if self.tools.placing.is_some() {
            let label = self.doc.sketcher.editor().undo_label()?.to_owned();
            self.cancel_place();
            self.set_tool(Tool::Select);
            let left = self.doc.sketcher.editor().undo_len();
            self.say_history(history_said("Undid", &label, left, "undo"));
            return Some(label);
        }
        // An edit still held is the last one made: it is what is undone.
        self.flush_held_edits();
        // A half-drawn shape may refer to what was just undone.
        self.tools.host.tool_mut().reset();
        let Ok(label) = self.doc.sketcher.undo() else {
            self.say_history("Nothing to undo".to_owned());
            return None;
        };
        self.rebuild();
        let left = self.doc.sketcher.editor().undo_len();
        self.say_history(history_said("Undid", &label, left, "undo"));
        Some(label)
    }

    pub fn redo(&mut self) -> Option<String> {
        self.accept_place();
        self.flush_held_edits();
        self.tools.host.tool_mut().reset();
        let Ok(label) = self.doc.sketcher.redo() else {
            self.say_history("Nothing to redo".to_owned());
            return None;
        };
        self.rebuild();
        let left = self.doc.sketcher.editor().redo_len();
        self.say_history(history_said("Redid", &label, left, "redo"));
        Some(label)
    }

    /// Jump to step `step` of the history (#446): one batch, one re-solve.
    pub fn history_go(&mut self, step: usize) {
        self.accept_place();
        let at = self.doc.sketcher.editor().undo_len();
        self.flush_held_edits();
        // A held edit ends the redo list: a later step is no longer there.
        if step > at && self.doc.sketcher.editor().undo_len() != at {
            self.say_history("Nothing to redo".to_owned());
            return;
        }
        self.tools.host.tool_mut().reset();
        match self.doc.sketcher.go_to(step) {
            Ok(0) => {}
            Ok(_) => self.rebuild(),
            Err(e) => self.doc.notice = Some(e.to_string()),
        }
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.doc.sketcher.editor().undo_label()
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.doc.sketcher.editor().redo_label()
    }

    /// The Béziers whose handles should show for the current selection:
    /// none once more than [`MAX_HANDLE_BEZIERS`] qualify, as when a whole
    /// trace is selected, where thousands of handles can't be used and cost
    /// a frame each (#512).
    pub(crate) fn wanted_handles(&self) -> BTreeSet<EntityId> {
        let doc = self.doc.sketcher.document();
        let set: BTreeSet<EntityId> = doc
            .entities()
            .iter()
            .filter(|(id, e)| {
                matches!(e.geom, Geom::Bezier { .. })
                    && (self.selection.items.contains(*id)
                        || e.geom
                            .point_refs()
                            .iter()
                            .any(|p| self.selection.items.contains(*p)))
            })
            .map(|(id, _)| id)
            .collect();
        if set.len() > MAX_HANDLE_BEZIERS {
            BTreeSet::new()
        } else {
            set
        }
    }

    /// [`Self::say`] an undo or redo message, which [`Self::rebuild`] drops
    /// once something else has changed (#790).
    fn say_history(&mut self, text: String) {
        let editor = self.doc.sketcher.editor();
        self.doc.history_said = Some((text.clone(), editor.undo_len(), editor.redo_len()));
        self.say(text);
    }

    fn drop_old_history(&mut self) {
        let Some((text, undo, redo)) = &self.doc.history_said else {
            return;
        };
        let editor = self.doc.sketcher.editor();
        if (editor.undo_len(), editor.redo_len()) != (*undo, *redo) {
            if self.doc.notice.as_ref() == Some(text) {
                self.doc.notice = None;
            }
            self.doc.history_said = None;
        }
    }

    /// Shows the handles the selection asks for, where they aren't already.
    /// Only control points come and go (#1041), so the scene keeps its
    /// stamp and nothing made from its curves is made again: building it
    /// all again was a pause after every box round a few curves.
    pub(crate) fn show_wanted_handles(&mut self) {
        let wanted = self.wanted_handles();
        if wanted == self.selection.handles {
            return;
        }
        self.selection.handles = wanted;
        let went = self.doc.scene.show_handles(
            self.doc.sketcher.document(),
            self.view.display.construction,
            &self.doc.sketcher.state().fully_constrained,
            &self.selection.handles,
        );
        self.doc.stroke_mesh.get_mut().moved_items(&went);
        // As after a rebuild, only what is shown stays selected: nothing may
        // move or delete a control point that has gone.
        let shown: std::collections::HashSet<EntityId> =
            self.doc.scene.items.iter().map(|i| i.id).collect();
        self.selection.items.retain(|id| shown.contains(&id));
        self.selection.hover = None;
        // The handles count in the size it says (#642).
        self.view.summary.1 = None;
    }

    pub(crate) fn rebuild(&mut self) {
        self.drop_old_history();
        self.doc.scene_stamp += 1;
        // Regions a stroke left to be worked out wait (#795); the rest of
        // this follows when they are ([`Self::finish_regions`]).
        let waiting = self.doc.sketcher.regions_pending();
        self.doc.regions_followup = waiting;
        self.doc.scene = built_scene(
            &self.doc.sketcher,
            &self.selection.handles,
            self.view.display.construction,
        );
        self.settle_scene(waiting);
    }

    /// What follows a new scene.
    fn settle_scene(&mut self, waiting: bool) {
        let scene = &self.doc.scene;
        self.selection
            .items
            .retain(|id| scene.items.iter().any(|i| i.id == id));
        self.selection.hover = None;
        if !waiting {
            self.retain_regions();
        }
        self.refresh_machine();
    }

    /// [`Self::rebuild`] after a drag frame: only what `moved` is remade,
    /// where the scene can tell what that is (#732). The release still
    /// rebuilds everything.
    pub(crate) fn rebuild_moved(&mut self, moved: &[EntityId]) {
        let patched = (!self.doc.sketcher.regions_pending())
            .then(|| {
                self.doc.scene.patch(
                    self.doc.sketcher.document(),
                    self.view.display.construction,
                    moved,
                    self.doc.sketcher.regions(),
                )
            })
            .flatten();
        let Some(patched) = patched else {
            self.rebuild();
            return;
        };
        let was = self.doc.scene_stamp;
        self.doc.scene_stamp += 1;
        // The stroke bands too, where they can tell (else the next frame
        // makes them all again).
        self.doc.stroke_mesh.get_mut().patch(
            was,
            self.doc.scene_stamp,
            self.doc.sketcher.document(),
            &self.doc.scene,
            &patched,
        );
        self.selection.hover = None;
        self.retain_regions();
        self.refresh_machine();
    }

    /// What [`Self::rebuild`] left for the regions, once they are worked out
    /// (by the pause, or by anything that needed them first), and the pause
    /// itself: called every frame with the clock and the pointer (#795).
    /// Regions are never worked out while the pointer is down or has just
    /// moved, so a run of strokes pays once, after the last.
    pub(crate) fn drive_regions(&mut self, ctx: &egui::Context) {
        const PAUSE_S: f64 = 0.25;
        let (now, down, moved) = ctx.input(|i| {
            (
                i.time,
                i.pointer.any_down(),
                i.pointer.is_moving()
                    || i.pointer.delta() != egui::Vec2::ZERO
                    || i.pointer.any_released(),
            )
        });
        if self.doc.sketcher.regions_pending() {
            let since = self.doc.defer_since.get_or_insert(now);
            if down || moved {
                *since = now;
            }
            let left = PAUSE_S - (now - *since);
            if down || left > 0.0 {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(if down {
                    PAUSE_S
                } else {
                    left
                }));
            } else {
                self.doc.sketcher.settle_regions();
            }
        }
        if self.doc.regions_followup && !self.doc.sketcher.regions_pending() {
            self.finish_regions();
        }
        self.mind_region_mismatches();
    }

    /// An export makes its own full search: hold the kept regions to it
    /// (#811). True when they differ; the next frame puts them right.
    pub(crate) fn check_regions(&self, full: &[locus_region::Region]) -> bool {
        self.doc.sketcher.check_regions(full)
    }

    /// Report kept regions found different from a full search, and search
    /// again where an export found them so (ADR 0025).
    fn mind_region_mismatches(&mut self) {
        let count = self.doc.sketcher.region_mismatches();
        if self.doc.sketcher.heal_regions() {
            self.rebuild();
        }
        if count > self.doc.mismatches_told {
            // Counts only: nothing of the drawing is logged.
            tracing::error!(count, "kept regions differed from a full search");
            self.doc.mismatches_told = count;
            self.doc.correction_untold = true;
            self.say(REGIONS_CORRECTED.to_owned());
        }
    }

    /// Say that a save or an export finished. A correction made since the
    /// last such news is said again after it, so that this doesn't replace
    /// it before it is read.
    pub(crate) fn say_finished(&mut self, news: String) {
        if std::mem::take(&mut self.doc.correction_untold) {
            self.say(format!("{news}. {REGIONS_CORRECTED}"));
        } else {
            self.say(news);
        }
    }

    /// [`Self::say_finished`] for an export that left colour out (#889): a
    /// short line to see, the whole of it to hover over and to hear.
    pub(crate) fn say_left_out(&mut self, news: &str, left: crate::file_io::LeftOut) {
        // "Exported SVG: the browser is…" is too long to go before the rest.
        let head = news.split(':').next().unwrap_or(news);
        let lead = format!("{head}. {}", left.short);
        let mut shown = lead.clone();
        let mut full = format!("{news}. {}", left.full);
        if std::mem::take(&mut self.doc.correction_untold) {
            shown = format!("{shown} {REGIONS_CORRECTED}");
            full = format!("{full} {REGIONS_CORRECTED}");
        }
        self.say(shown.clone());
        self.doc.brief = Some(doc::Brief {
            shown,
            lead,
            name: left.name,
            full,
        });
    }

    /// The long form of the notice on show, if it has one.
    fn brief(&self) -> Option<&doc::Brief> {
        self.doc
            .brief
            .as_ref()
            .filter(|b| self.doc.notice.as_deref() == Some(b.shown.as_str()))
    }

    /// The rest of a rebuild that waited for the regions.
    fn finish_regions(&mut self) {
        self.doc.regions_followup = false;
        self.doc.defer_since = None;
        self.doc.scene_stamp += 1;
        self.doc.scene.add_results(
            self.doc.sketcher.document(),
            self.doc.sketcher.regions(),
            self.doc.sketcher.replaced(),
        );
        self.retain_regions();
    }

    /// World bounds of what is on show; `None` while nothing is.
    fn shown_bounds(&self) -> Option<Aabb> {
        let doc = self.doc.sketcher.document();
        // Pictures count, as far as they are on show (#988).
        let pictures = doc
            .images()
            .iter()
            .filter(|(l, _)| doc.layer(**l).is_some_and(|l| l.visible))
            .map(|(_, i)| i.bounds());
        self.doc
            .scene
            .bounds
            .into_iter()
            .chain(pictures)
            .reduce(Aabb::union)
    }

    /// World bounds of the content; a sheet-sized default while empty.
    pub(crate) fn bounds(&self) -> (Vec2, Vec2) {
        let (lo, hi) = self
            .shown_bounds()
            .map_or((Vec2::new(0.0, 0.0), Vec2::new(300.0, 200.0)), |b| {
                (b.min, b.max)
            });
        // Room for dimension lines and glyphs, which sit outside the geometry.
        let pad = (hi - lo) * 0.08;
        (lo - pad, hi + pad)
    }

    pub fn request_fit(&mut self) {
        self.view.reveal = None;
        self.view.auto_fit = true;
        self.view.fit_origin = false;
        self.view.fit_size = egui::Vec2::ZERO;
    }

    /// Centre the view on the origin (0, 0) at the next frame, zoomed so
    /// the content shows round it (#366): at start and for a new document.
    pub fn centre_on_origin(&mut self) {
        self.request_fit();
        self.view.fit_origin = true;
    }

    /// The box the next auto-fit shows: the content, or (centring on the
    /// origin) the content mirrored round (0, 0) so the origin is mid-view.
    /// With nothing on show there is no content to fit, so the stand-in
    /// sheet goes round the origin too (#1067).
    pub(crate) fn fit_box(&self) -> (Vec2, Vec2) {
        let (lo, hi) = self.bounds();
        if !self.view.fit_origin && self.shown_bounds().is_some() {
            return (lo, hi);
        }
        let m = Vec2::new(lo.x.abs().max(hi.x.abs()), lo.y.abs().max(hi.y.abs()));
        (Vec2::new(-m.x, -m.y), m)
    }

    /// Zoom by `factor` about the canvas centre (navigation bar, Ctrl+= /
    /// Ctrl+-; M5 design §2.4).
    pub fn zoom_by(&mut self, factor: f64) {
        let rect = self.view.rect;
        if !rect.is_positive() {
            return;
        }
        self.view.camera.zoom_about(rect.center(), factor, rect);
        self.view.auto_fit = false;
    }

    /// Fit the view to the selection (Zoom to selection, design §2.4).
    /// Returns false, with a notice, when nothing is selected.
    pub fn zoom_to_selection(&mut self) -> bool {
        let bbox = self
            .doc
            .scene
            .items
            .iter()
            .filter(|i| self.selection.items.contains(i.id))
            .map(|i| i.bbox)
            .reduce(Aabb::union);
        let (Some(b), true) = (bbox, self.view.rect.is_positive()) else {
            self.doc.notice = Some("Select something to zoom to".to_owned());
            return false;
        };
        // A little room around it, and never a zero-size box (one point).
        let pad = Vec2::new(1.0, 1.0) + (b.max - b.min) * 0.1;
        self.view
            .camera
            .fit(b.min - pad, b.max + pad, self.view.rect);
        self.view.auto_fit = false;
        true
    }

    /// Select chain (#220): add the chain of every selected curve.
    pub fn select_chains(&mut self) {
        let chains: Vec<EntityId> = self
            .selection
            .items
            .iter()
            .flat_map(|c| self.chain_of(c))
            .collect();
        self.selection.items.set_all(
            self.selection
                .items
                .iter()
                .chain(chains)
                .collect::<Vec<_>>(),
        );
    }

    /// Whether `id` is on a locked layer.
    pub(crate) fn is_locked(&self, id: EntityId) -> bool {
        let doc = self.doc.sketcher.document();
        doc.entity(id)
            .and_then(|e| doc.layer(e.layer))
            .is_some_and(|l| l.locked)
    }

    /// The chain `start` belongs to, without what is on a locked layer unless
    /// `start` is: pointing at a locked curve asks for it (§4, #950).
    pub(crate) fn chain_of(&self, start: EntityId) -> Vec<EntityId> {
        let locked = self.is_locked(start);
        crate::chain::chain(self.doc.sketcher.document(), start)
            .into_iter()
            .filter(|id| locked || !self.is_locked(*id))
            .collect()
    }

    /// Select all: everything shown that can be changed (§4, #950).
    pub fn select_all(&mut self) {
        self.selection.items.set_all(
            self.doc
                .scene
                .items
                .iter()
                .filter(|i| !i.locked && i.centre_of.is_none())
                .map(|i| i.id),
        );
    }

    /// Select the next (or previous) object in drawing order, wrapping
    /// round; with nothing selected, the first (or last). With several
    /// selected it goes on from the last (or first) of them (#642: `]` and
    /// `[` on the canvas, the keyboard's way to pick an object).
    pub fn select_step(&mut self, forward: bool) {
        let items = self.doc.scene.items.iter();
        let ids: Vec<EntityId> = items
            .filter(|i| i.centre_of.is_none())
            .map(|i| i.id)
            .collect();
        if ids.is_empty() {
            return;
        }
        let at: Vec<usize> = ids
            .iter()
            .enumerate()
            .filter(|(_, id)| self.selection.items.contains(**id))
            .map(|(n, _)| n)
            .collect();
        let n = ids.len();
        let next = match (at.first(), at.last(), forward) {
            (_, Some(&last), true) => (last + 1) % n,
            (Some(&first), _, false) => (first + n - 1) % n,
            (_, _, true) => 0,
            (_, _, false) => n - 1,
        };
        self.selection.items.set_all([ids[next]]);
    }

    /// Select the next (or previous) point of the selected object, wrapping
    /// round, and say which: "Point 3 of 8: x, y mm" (#642: Ctrl+] and
    /// Ctrl+[). Started from one or more objects it walks all their points;
    /// started from a point it goes on through the same list.
    pub fn select_point_step(&mut self, forward: bool, units: Units) {
        let doc = self.doc.sketcher.document();
        let sel: Vec<EntityId> = self.selection.items.iter().collect();
        let current = match sel[..] {
            [one] if self.view.point_walk.contains(&one) => Some(one),
            _ => None,
        };
        if current.is_none() {
            let mut points: Vec<EntityId> = Vec::new();
            for id in &sel {
                for p in doc
                    .entity(*id)
                    .map(|e| e.geom.point_refs())
                    .unwrap_or_default()
                {
                    if !points.contains(&p) {
                        points.push(p);
                    }
                }
            }
            if points.is_empty() {
                self.doc.notice = Some("Select an object to walk through its points".to_owned());
                return;
            }
            self.view.point_walk = points;
        }
        let walk = &self.view.point_walk;
        let n = walk.len();
        let at = current.and_then(|c| walk.iter().position(|p| *p == c));
        let next = match (at, forward) {
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
            (None, true) => 0,
            (None, false) => n - 1,
        };
        let id = walk[next];
        let Some(pos) = doc.point_pos(id) else {
            return;
        };
        self.doc.notice = Some(format!(
            "Point {} of {n}: {}, {}",
            next + 1,
            units.format_len(pos.x),
            units.format_len(pos.y)
        ));
        self.selection.items.set_all([id]);
    }

    /// SELECT ▸ Select layer (#386): everything drawn on the active layer.
    pub fn select_layer(&mut self) {
        let layer = self.active_layer();
        let doc = self.doc.sketcher.document();
        let on: Vec<EntityId> = self
            .doc
            .scene
            .items
            .iter()
            .filter(|i| i.centre_of.is_none())
            .map(|i| i.id)
            .filter(|id| doc.entities().get(*id).is_some_and(|e| e.layer == layer))
            .collect();
        self.selection.items.set_all(on);
    }

    /// SELECT ▸ Select all regions (#817): every area a click can pick, and
    /// nothing else (paths and points are let go). Those under a boolean's
    /// result are skipped, as a click skips them, and so are locked layers'.
    /// With `layer`, only the active layer's. Returns how many.
    pub fn select_regions(&mut self, layer: bool) -> usize {
        let active = self.active_layer();
        let doc = self.doc.sketcher.document();
        let replaced = &self.doc.scene.replaced.regions;
        let picked: BTreeSet<locus_region::RegionKey> = self
            .regions()
            .iter()
            .filter(|r| !replaced.contains(&r.key))
            .filter(|r| {
                let on = locus_doc::regions::layer_of(doc, r);
                on.is_some_and(|l| !doc.layer(l).is_some_and(|l| l.locked))
                    && (!layer || on == Some(active))
            })
            .map(|r| self.piece_key(&r.key))
            .collect();
        let n = picked.len();
        self.selection.items.clear();
        self.selection.regions.selected = picked;
        n
    }

    /// The recipes (pattern, mirror, offset, plugin object) that made the
    /// selected geometry, each once (MODIFY ▸ Explode recipe, #386).
    pub fn selected_recipes(&self) -> Vec<locus_doc::RecipeId> {
        let doc = self.doc.sketcher.document();
        let mut out: Vec<locus_doc::RecipeId> = self
            .selection
            .items
            .iter()
            .filter_map(|id| doc.driven_by(id))
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Explode every recipe that made the selection into ordinary geometry,
    /// as one undo step (SPEC §11).
    pub fn explode_selected_recipes(&mut self) {
        let ids = self.selected_recipes();
        if ids.is_empty() {
            self.doc.notice =
                Some("Select geometry a pattern, mirror, offset or plugin made".to_owned());
            return;
        }
        let cmd = Command::Compound {
            label: "Explode".to_owned(),
            commands: ids
                .into_iter()
                .map(|id| Command::ExplodeRecipe { id })
                .collect(),
        };
        self.apply_reporting(&cmd);
    }

    /// Expand to geometry (#428): the selected curves' strokes become the
    /// plain curves of their outlines, as one `ExpandStyle` step. `tol` is
    /// the Expand tolerance setting (owner default 0.01 mm).
    pub fn expand_selection(&mut self, tol: f64, centrelines: bool) {
        let ids = self.expand_targets();
        if ids.is_empty() {
            self.doc.notice = Some("Select styled curves to expand".to_owned());
            return;
        }
        use locus_doc::expand::{DEFAULT_EXPAND_TOL, MAX_EXPAND_TOL, MIN_EXPAND_TOL};
        // A stored setting is untrusted: out of range means the default.
        let tol = if (MIN_EXPAND_TOL..=MAX_EXPAND_TOL).contains(&tol) {
            tol
        } else {
            DEFAULT_EXPAND_TOL
        };
        self.apply_reporting(&Command::ExpandStyle {
            entities: ids,
            tol,
            mode: if centrelines {
                locus_doc::expand::ExpandMode::Centrelines
            } else {
                locus_doc::expand::ExpandMode::Outline
            },
        });
    }

    /// Select exactly these entities (the pre-export panel's highlight, #128).
    pub fn select_entities(&mut self, ids: &[locus_doc::EntityId]) {
        let present: Vec<_> = ids
            .iter()
            .copied()
            .filter(|id| {
                let items = &self.doc.scene.items;
                items.iter().any(|i| i.id == *id && i.centre_of.is_none())
            })
            .collect();
        self.selection.items.set_all(present);
    }

    pub fn clear_selection(&mut self) {
        self.selection.items.clear();
        self.selection.regions.selected.clear();
        self.selection.regions.focus = None;
    }

    pub fn summary(&self) -> String {
        let n = self.doc.sketcher.document().entities().len();
        format!(
            "{n} entities · {} drawn · {} selected",
            self.view.drawn,
            self.selection.items.len()
        )
    }

    /// Swap in the app's real font catalog (system fonts, browser picker).
    pub fn install_fonts(&mut self, ctx: &egui::Context) {
        self.tools.fonts = FontCatalog::new(ctx);
    }

    /// The open marking menu, and the canvas it stays inside.
    pub fn marking(&self) -> Option<(crate::state::Marking, egui::Rect)> {
        self.view.marking.map(|m| (m, self.view.rect))
    }

    /// Open the marking menu from the keyboard (#722): at the pointer when it
    /// is over the canvas, else on the selection, else in the middle of the
    /// canvas. Unlike a right-click, it never changes the selection.
    pub fn open_marking_by_keys(&mut self, pointer: Option<egui::Pos2>, now: f64) {
        let rect = self.view.rect;
        if !rect.is_positive() {
            return;
        }
        let selected = self
            .doc
            .scene
            .items
            .iter()
            .filter(|i| self.selection.items.contains(i.id))
            .map(|i| i.bbox)
            .reduce(Aabb::union)
            .map(|b| self.view.camera.to_screen((b.min + b.max) * 0.5, rect))
            .filter(|p| rect.contains(*p));
        let at = pointer
            .filter(|p| self.view.pointer_over && rect.contains(*p))
            .or(selected)
            .unwrap_or_else(|| rect.center());
        self.view.marking = Some(crate::state::Marking {
            at,
            held: false,
            since: now,
            keys: true,
        });
    }

    pub fn set_marking_held(&mut self, held: bool) {
        if let Some(m) = &mut self.view.marking {
            m.held = held;
        }
    }

    pub fn close_marking(&mut self) {
        self.view.marking = None;
    }

    /// Start dragging what was grabbed (#71). A point moves itself; a line
    /// moves by its end nearer the cursor; a circle or arc by its centre.
    pub(crate) fn begin_drag(&mut self, grabbed: EntityId, at: Vec2) -> bool {
        // Text on a path slides along it instead (#392).
        if self.begin_slide(grabbed, at) {
            self.doc.notice = None;
            return true;
        }
        let doc = self.doc.sketcher.document();
        let near = |a: EntityId, b: EntityId| {
            let d = |p: EntityId| doc.point_pos(p).map_or(f64::MAX, |q| q.distance(at));
            if d(a) <= d(b) { a } else { b }
        };
        // Text moves as a whole: its direction point rides along with the
        // anchor (#411). Dragged by the anchor alone, the solver left the
        // direction point where it was, so the baseline turned round once
        // the anchor passed it and the text showed upside down.
        let followers: Vec<EntityId> = match doc.entity(grabbed).map(|e| &e.geom) {
            Some(Geom::Text { dir, .. }) => vec![*dir],
            _ => Vec::new(),
        };
        let point = match doc.entity(grabbed).map(|e| &e.geom) {
            Some(Geom::Point { .. }) => grabbed,
            Some(Geom::Line { start, end }) => near(*start, *end),
            Some(Geom::Circle { center, .. } | Geom::Arc { center, .. }) => *center,
            // A Bézier moves by its end nearer the cursor, like a line.
            Some(Geom::Bezier { start, end, .. }) => near(*start, *end),
            // Text is dragged by its anchor.
            Some(Geom::Text { anchor, .. }) => *anchor,
            None => return false,
        };
        match self.doc.sketcher.begin_drag_with(point, &followers) {
            Ok(()) => {
                // Text (dragged with followers) moves freely; a point snaps
                // and joins like a drawing tool's click (#647).
                self.tools.drag_snap = followers.is_empty().then(|| tools::DragSnap {
                    point,
                    skip: self.drag_skip(point),
                    pick: None,
                });
                self.tools.dragging = true;
                self.doc.notice = None;
                true
            }
            Err(e) => {
                self.doc.notice = Some(e.to_string());
                false
            }
        }
    }

    /// Alt held as a drag starts on a joint (#646): give the grabbed curve
    /// its own end point there, so the drag takes that end away and leaves
    /// the other curves on the joint. A tangency held at the joint goes too
    /// (it needs the shared point). One undo step, "Detach end"; the drag
    /// that follows is its own. Returns the new point, or `None` when the end
    /// nearest `at` isn't shared (an ordinary drag then).
    pub(crate) fn detach_end(&mut self, grabbed: EntityId, at: Vec2) -> Option<EntityId> {
        let doc = self.doc.sketcher.document();
        let ends = |g: &Geom| match *g {
            Geom::Line { start, end } | Geom::Arc { start, end, .. } => Some((start, end)),
            Geom::Bezier { start, end, .. } => Some((start, end)),
            _ => None,
        };
        let users = |p: EntityId| -> Vec<EntityId> {
            doc.entities()
                .iter()
                .filter(|(_, e)| ends(&e.geom).is_some_and(|(a, b)| a == p || b == p))
                .map(|(id, _)| id)
                .collect()
        };
        let (curve, joint) = match &doc.entity(grabbed)?.geom {
            // On a joint, the curve nearest the press is the one that leaves.
            Geom::Point { .. } => {
                let curve = self
                    .doc
                    .scene
                    .items
                    .iter()
                    .filter(|i| i.ends.is_some_and(|(a, b)| a == grabbed || b == grabbed))
                    .min_by(|a, b| {
                        crate::hit::distance(&a.shape, at)
                            .total_cmp(&crate::hit::distance(&b.shape, at))
                    })?
                    .id;
                (curve, grabbed)
            }
            g => {
                let (a, b) = ends(g)?;
                let d = |p| doc.point_pos(p).map_or(f64::MAX, |q: Vec2| q.distance(at));
                (grabbed, if d(a) <= d(b) { a } else { b })
            }
        };
        let others: Vec<EntityId> = users(joint).into_iter().filter(|u| *u != curve).collect();
        if others.is_empty() {
            return None;
        }
        let point = doc.entity(joint)?;
        let new = EntityId::new(doc.next_id());
        let swap = |p: EntityId| if p == joint { new } else { p };
        let geom = match doc.entity(curve)?.geom {
            Geom::Line { start, end } => Geom::Line {
                start: swap(start),
                end: swap(end),
            },
            Geom::Arc { center, start, end } => Geom::Arc {
                center,
                start: swap(start),
                end: swap(end),
            },
            Geom::Bezier {
                start,
                start_ctrl,
                end_ctrl,
                end,
            } => Geom::Bezier {
                start: swap(start),
                start_ctrl,
                end_ctrl,
                end: swap(end),
            },
            _ => return None,
        };
        let mut commands = vec![
            Command::AddEntity {
                layer: point.layer,
                construction: point.construction,
                geom: point.geom.clone(),
                style: point.style.clone(),
            },
            Command::ModifyEntity { id: curve, geom },
        ];
        commands.extend(
            doc.constraints()
                .iter()
                .filter(|(_, c)| match c {
                    locus_doc::Constraint::Tangent { a, b } => {
                        (*a == curve && others.contains(b)) || (*b == curve && others.contains(a))
                    }
                    _ => false,
                })
                .map(|(id, _)| Command::RemoveConstraint { id: *id }),
        );
        let cmd = Command::Compound {
            label: "Detach end".to_owned(),
            commands,
        };
        match self.apply(&cmd) {
            Ok(()) => Some(new),
            Err(e) => {
                self.doc.notice = Some(e.to_string());
                None
            }
        }
    }

    /// What a drag of `point` may not snap onto (#647): the point, the
    /// points held coincident with it, every entity built on those points
    /// (with that entity's own points), and whatever a constraint ties to
    /// them. All of it moves with the drag, so snapping onto it would join
    /// the point to itself or collapse its own curve.
    fn drag_skip(&self, point: EntityId) -> BTreeSet<EntityId> {
        let doc = self.doc.sketcher.document();
        let mut group = BTreeSet::from([point]);
        for c in doc.constraints().values() {
            if let locus_doc::Constraint::Coincident { a, b } = c {
                if *a == point {
                    group.insert(*b);
                } else if *b == point {
                    group.insert(*a);
                }
            }
        }
        let mut skip = group.clone();
        for (id, e) in doc.entities().iter() {
            let refs = e.geom.point_refs();
            if refs.iter().any(|r| group.contains(r)) {
                skip.insert(id);
                skip.extend(refs);
            }
        }
        for c in doc.constraints().values() {
            let refs = c.references();
            if refs.iter().any(|r| group.contains(r)) {
                skip.extend(refs);
            }
        }
        skip
    }

    /// Where a point drag goes for the pointer at `world` (#647): snapped as
    /// a drawing tool's click is (points, then curves, then the grid, by the
    /// View snap options), or `world` itself when `snap` is off (Alt held)
    /// or nothing is being snapped. Remembers the snap for release.
    pub(crate) fn drag_snap(&mut self, world: Vec2, snap: bool) -> Vec2 {
        let opts = self.snap_options(true);
        let Some(ds) = self.tools.drag_snap.as_mut() else {
            return world;
        };
        if !snap {
            ds.pick = None;
            return world;
        }
        let pick = crate::infer::infer_drag(&self.doc.scene.items, &ds.skip, opts, world);
        ds.pick = Some(pick);
        pick.pos
    }

    /// Release a drag (#647): with `join`, the dragged point is held on
    /// what it snapped to (coincident, on a curve, a midpoint), in the same
    /// undo step as the drag. Without a snap target it ends as before.
    ///
    /// # Errors
    /// Ending the drag failed, or the join was refused (the drag is kept).
    pub(crate) fn finish_drag(&mut self, join: bool) -> Result<(), DocError> {
        let snap = self.tools.drag_snap.take();
        // What can't take the join just gets the drop (#939, #1000).
        let joins = snap
            .filter(|_| join)
            .and_then(|s| s.pick.map(|p| self.unjoined(p).joins(s.point)))
            .unwrap_or_default();
        let replaced = holds_the_joins_say(self.doc.sketcher.document(), &joins);
        let result = if joins.is_empty() {
            self.doc.sketcher.end_drag()
        } else {
            let cmd = Command::Compound {
                label: "Join".to_owned(),
                commands: replaced
                    .into_iter()
                    .map(|id| Command::RemoveConstraint { id })
                    .chain(
                        joins
                            .into_iter()
                            .map(|constraint| Command::AddConstraint { constraint }),
                    )
                    .collect(),
            };
            self.doc.sketcher.end_drag_and_apply(&cmd)
        };
        self.rebuild();
        result
    }
}

/// The point-on-curve constraints `joins` make redundant: a point joined to
/// an end of the curve it is held on is on it already, and keeping both
/// turns the curve red.
fn holds_the_joins_say(
    doc: &Document,
    joins: &[locus_doc::Constraint],
) -> Vec<locus_doc::ConstraintId> {
    use locus_doc::Constraint;
    let is_end = |curve, q| {
        matches!(
            doc.entity(curve).map(|e| &e.geom),
            Some(Geom::Line { start, end } | Geom::Arc { start, end, .. })
                if q == *start || q == *end
        )
    };
    doc.constraints()
        .iter()
        .filter(|(_, held)| {
            let Constraint::PointOnCurve { point, curve } = **held else {
                return false;
            };
            joins.iter().any(|join| {
                matches!(*join, Constraint::Coincident { a, b }
                    if (a == point && is_end(curve, b)) || (b == point && is_end(curve, a)))
            })
        })
        .map(|(id, _)| *id)
        .collect()
}

/// The number shown in the dimension editor: mm or inches, degrees for angles.
pub(crate) fn format_value(value: f64, angle: bool, units: Units) -> String {
    let v = if angle {
        value.to_degrees()
    } else if units == Units::Inch {
        value / 25.4
    } else {
        value
    };
    let s = format!("{v:.4}");
    // Trim trailing zeros: "20.0000" → "20".
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.to_owned()
}

/// Inch-mode entry of a length expression (SPEC §5): bare numbers follow the
/// display unit like plain numbers do, so `1/2 + 0.125` typed in inches is
/// stored as `(1/2 + 0.125) * in`. An expression that names parameters or a
/// unit is already unambiguous (parameters are in millimetres) and is kept
/// as typed.
pub(crate) fn to_stored(text: &str, units: Units) -> String {
    let t = text.trim();
    if units != Units::Inch {
        return t.to_owned();
    }
    match locus_doc::expr::parse(t) {
        Ok(e) if e.references().is_empty() => format!("({t}) * in"),
        _ => t.to_owned(),
    }
}

/// The inverse of [`to_stored`], for showing a stored expression back.
pub(crate) fn to_display(stored: &str, units: Units) -> String {
    if units == Units::Inch
        && let Some(inner) = stored
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix(") * in"))
        && locus_doc::expr::parse(inner).is_ok_and(|e| e.references().is_empty())
    {
        return inner.to_owned();
    }
    stored.to_owned()
}

/// A plain decimal, optionally followed by a unit suffix the box shows.
pub(crate) fn parse_number(text: &str) -> Option<f64> {
    let t = text
        .trim()
        .trim_end_matches(|c: char| c.is_alphabetic() || c == '°' || c == '"');
    t.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// What the status bar (a polite live region) says after an undo or redo:
/// the step and how many are left, so repeated steps read differently and
/// the user knows where they are in the history (#642).
fn history_said(did: &str, label: &str, left: usize, what: &str) -> String {
    match left {
        0 => format!("{did} {label}. Nothing more to {what}"),
        1 => format!("{did} {label}. 1 more to {what}"),
        n => format!("{did} {label}. {n} more to {what}"),
    }
}

/// The scene of `sketcher`'s drawing, with the handles of the Béziers in
/// `handles`. The joined shapes' outlines are left out while their regions
/// are still to be worked out (#795).
pub(crate) fn built_scene(
    sketcher: &Sketcher,
    handles: &BTreeSet<EntityId>,
    construction: bool,
) -> Scene {
    let mut scene = Scene::build_showing(
        sketcher.document(),
        &sketcher.state().fully_constrained,
        handles,
        construction,
    );
    if !sketcher.regions_pending() {
        scene.add_results(sketcher.document(), sketcher.regions(), sketcher.replaced());
    }
    scene
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constrain::DimSpec;
    use crate::settings::Settings;
    use crate::testutil::Cleared as _;
    use crate::views::layers::LayersView;
    use crate::views::parameters::ParametersView;
    use crate::views::properties::describe;
    use crate::views::recipes::RecipesView;
    use locus_doc::RecipeKind;

    /// #811: kept regions that an export's own search does not agree with
    /// are put right, and the user is told, also after "Exported".
    #[test]
    fn a_region_mismatch_is_corrected_and_said() {
        let mut c = AppState::default();
        let ctx = egui::Context::default();
        let frame = |c: &mut AppState| {
            let _ = ctx
                .run_ui(egui::RawInput::default(), |ui| c.drive_regions(ui.ctx()))
                .cleared();
        };
        let layer = c.active_layer();
        let add = |c: &mut AppState, geom| {
            c.apply_reporting(&locus_doc::Command::AddEntity {
                layer,
                construction: false,
                geom,
                style: Default::default(),
            });
            c.document().entities().iter().map(|(id, _)| id).max()
        };
        let pos = Vec2::new(500.0, 500.0);
        let center = add(&mut c, locus_doc::Geom::Point { pos });
        if let Some(center) = center {
            add(
                &mut c,
                locus_doc::Geom::Circle {
                    center,
                    radius: 10.0,
                },
            );
        }
        let mut full = locus_doc::regions::regions(c.document());
        assert!(!c.check_regions(&full));
        frame(&mut c);
        assert_ne!(c.hint(), REGIONS_CORRECTED);

        // Forced: the export's search has one area fewer than what is kept.
        assert!(full.pop().is_some());
        assert!(c.check_regions(&full));
        frame(&mut c);
        assert_eq!(c.hint(), REGIONS_CORRECTED);
        assert_eq!(
            c.doc.sketcher.regions(),
            locus_doc::regions::regions(c.document())
        );
        c.say_finished("Exported SVG".to_owned());
        assert_eq!(c.hint(), format!("Exported SVG. {REGIONS_CORRECTED}"));
        // With colour left out (#889), that comes first; both are in full
        // behind it.
        c.doc.correction_untold = true;
        let left = crate::file_io::LeftOut {
            short: "Colour left out: A is Cut, not Draw.".to_owned(),
            name: Some("A".to_owned()),
            full: "In full.".to_owned(),
        };
        c.say_left_out("Exported SVG: downloading", left);
        assert_eq!(
            c.hint(),
            format!("Exported SVG. Colour left out: A is Cut, not Draw. {REGIONS_CORRECTED}")
        );
        assert_eq!(
            c.full_hint(),
            format!("Exported SVG: downloading. In full. {REGIONS_CORRECTED}")
        );
        c.say("Something else".to_owned());
        assert_eq!(c.full_hint(), "Something else");
        // Once: the next news stands alone.
        c.say_finished("Saved".to_owned());
        assert_eq!(c.hint(), "Saved");
    }

    /// SELECT ▸ Select layer (#386) selects what is on the active layer
    /// and nothing else.
    #[test]
    fn select_layer_selects_the_active_layers_geometry() {
        let mut c = AppState::default();
        let layer = c.active_layer();
        c.select_layer();
        let doc = c.document();
        let picked = c.selected();
        assert!(!picked.is_empty());
        assert!(
            picked
                .iter()
                .all(|id| doc.entities().get(*id).is_some_and(|e| e.layer == layer))
        );
    }

    /// MODIFY ▸ Explode recipe (#386): a pattern copy's recipe is exploded
    /// as one undo step, and without a recipe's geometry selected it says
    /// what it needs.
    #[test]
    fn explode_recipe_explodes_the_selections_recipe() {
        let mut c = AppState::default();
        c.explode_selected_recipes();
        assert!(
            c.doc
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("pattern"))
        );
        let doc = c.document();
        let Some(line) = doc
            .entities()
            .iter()
            .find(|(_, e)| matches!(e.geom, Geom::Line { .. }))
            .map(|(id, _)| id)
        else {
            panic!("the demo has a line");
        };
        let add = Command::AddRecipe {
            sources: vec![line],
            kind: RecipeKind::Linear {
                dir1: locus_doc::LinearDir {
                    axis: locus_doc::Axis::X,
                    count: "2".to_owned(),
                    spacing: "10".to_owned(),
                    symmetric: false,
                },
                dir2: None,
            },
        };
        assert!(c.apply(&add).is_ok());
        let Some((rid, copy)) = c
            .document()
            .recipes()
            .iter()
            .find_map(|(rid, r)| r.instances().next().map(|e| (*rid, e)))
        else {
            panic!("the pattern made a copy");
        };
        c.selection.items.set_all([copy]);
        assert_eq!(c.selected_recipes(), [rid]);
        c.explode_selected_recipes();
        assert!(c.document().recipe(rid).is_none());
        assert!(c.document().entities().get(copy).is_some());
        assert_eq!(c.undo_label(), Some("Explode"));
    }

    /// #383: the app opens on a new, empty untitled document, centred on
    /// the origin and with nothing to undo, so it isn't "unsaved" either
    /// (File ▸ New's baseline is an empty document).
    #[test]
    fn the_app_opens_on_an_empty_document_centred_on_the_origin() {
        let st = AppState::untitled();
        assert_eq!(st.document(), &Document::new());
        assert!(st.document().entities().is_empty());
        assert!(st.view.auto_fit && st.view.fit_origin);
        let (lo, hi) = st.fit_box();
        assert_eq!(lo + hi, Vec2::ZERO, "the origin is mid-view");
        assert!(st.undo_label().is_none());
    }

    /// A drawing with a line on the first layer from (100, 50) to
    /// (140, 70), and, if asked, a second layer with one far off.
    #[allow(clippy::unwrap_used)]
    fn lines(second: bool) -> (Document, Vec<locus_doc::LayerId>) {
        let mut ed = locus_doc::Editor::new(Document::new());
        let mut layers = vec![Document::default_layer()];
        if second {
            let add = Command::AddLayer {
                name: "more".to_owned(),
                colour: [0, 0, 0],
                operation: locus_doc::OperationKind::Draw.default_operation(),
            };
            layers.push(ed.apply(&add).unwrap().layers[0]);
        }
        for (i, layer) in layers.iter().enumerate() {
            let far = 1000.0 * i as f64;
            let mut add = |geom| {
                let add = Command::AddEntity {
                    layer: *layer,
                    construction: false,
                    style: Default::default(),
                    geom,
                };
                ed.apply(&add).unwrap().entities[0]
            };
            let start = add(Geom::Point {
                pos: Vec2::new(100.0 + far, 50.0),
            });
            let end = add(Geom::Point {
                pos: Vec2::new(140.0 + far, 70.0),
            });
            add(Geom::Line { start, end });
        }
        (ed.into_document(), layers)
    }

    fn hide(c: &mut AppState, layer: locus_doc::LayerId) {
        assert!(c.apply_reporting(&Command::SetLayerProps {
            id: layer,
            props: locus_doc::LayerProps {
                visible: Some(false),
                ..Default::default()
            },
        }));
    }

    /// The middle of the box the next fit shows.
    fn fit_middle(c: &AppState) -> Vec2 {
        let (lo, hi) = c.fit_box();
        (lo + hi) * 0.5
    }

    /// #1067: opened with its only layer hidden, a drawing shows the origin
    /// mid-view, as a new one does.
    #[test]
    fn a_drawing_opened_with_its_only_layer_hidden_centres_the_origin() {
        let (doc, layers) = lines(false);
        let mut made = AppState::default();
        made.load(doc);
        hide(&mut made, layers[0]);
        let mut c = AppState::default();
        c.load(made.document().clone());
        // As opening a file does.
        c.request_fit();
        assert_eq!(fit_middle(&c), Vec2::ZERO);
        assert_eq!(c.fit_box(), AppState::untitled().fit_box());
    }

    /// #1067
    #[test]
    fn zoom_to_fit_on_an_empty_drawing_centres_the_origin() {
        let mut c = AppState::default();
        c.load(Document::new());
        c.request_fit();
        assert_eq!(fit_middle(&c), Vec2::ZERO);
    }

    /// #1067
    #[test]
    fn zoom_to_fit_with_every_layer_hidden_centres_the_origin() {
        let (doc, layers) = lines(true);
        let mut c = AppState::default();
        c.load(doc);
        for layer in layers {
            hide(&mut c, layer);
        }
        c.request_fit();
        assert_eq!(fit_middle(&c), Vec2::ZERO);
    }

    /// #1067: what is shown is still what is fitted.
    #[test]
    fn a_shown_layer_beside_a_hidden_one_is_what_is_fitted() {
        let (doc, layers) = lines(true);
        let mut c = AppState::default();
        c.load(doc);
        hide(&mut c, layers[1]);
        c.request_fit();
        assert!(fit_middle(&c).distance(Vec2::new(120.0, 60.0)) < 1e-9);
    }

    /// #1067: a picture on a shown layer is something to fit.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_picture_alone_on_show_is_what_is_fitted() {
        let (doc, layers) = lines(false);
        let mut c = AppState::default();
        c.load(doc);
        hide(&mut c, layers[0]);
        assert!(c.apply_reporting(&Command::AddLayer {
            name: "picture".to_owned(),
            colour: [0, 0, 0],
            operation: locus_doc::Operation::Reference,
        }));
        let layer = *c.document().layers().keys().last().unwrap();
        let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
        data.resize(100, 0);
        let image = locus_doc::RefImage {
            format: locus_doc::image::ImageFormat::Png,
            width_px: 4,
            height_px: 2,
            data: data.into(),
            placement: locus_doc::ImagePlacement {
                origin: Vec2::new(400.0, 300.0),
                mm_per_px: 10.0,
                opacity: 1.0,
                rotation: 0.0,
                mm_per_px_y: None,
            },
            svg: None,
        };
        let shown = image.bounds();
        assert!(c.apply_reporting(&Command::AddImage {
            layer,
            image: Box::new(image),
        }));
        c.request_fit();
        assert!(fit_middle(&c).distance((shown.min + shown.max) * 0.5) < 1e-9);
    }

    #[test]
    fn describe_reports_a_line_and_a_circle() {
        let doc = demo::sketch();
        let line = doc
            .entities()
            .iter()
            .find(|(_, e)| matches!(e.geom, Geom::Line { .. }))
            .map(|(id, _)| id);
        let rows = line
            .map(|id| describe(&doc, id, Units::Mm))
            .unwrap_or_default();
        assert!(rows.iter().any(|(k, _)| k == "Length"));
        let circle = doc
            .entities()
            .iter()
            .find(|(_, e)| matches!(e.geom, Geom::Circle { .. }))
            .map(|(id, _)| id);
        let rows = circle
            .map(|id| describe(&doc, id, Units::Mm))
            .unwrap_or_default();
        assert!(
            rows.iter()
                .any(|(k, v)| k == "Diameter" && v == "40.000 mm")
        );
    }

    /// Run the Layers panel headlessly for a few frames.
    fn frames(c: &mut AppState, lv: &mut LayersView, n: usize) {
        let ctx = egui::Context::default();
        let settings = Settings::default();
        for _ in 0..n {
            let _ = ctx
                .run_ui(egui::RawInput::default(), |ui| {
                    lv.ui(ui, c, &settings);
                })
                .cleared();
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn pattern_label_edit_sets_count_and_spacing_with_units() {
        let mut c = AppState::default();
        c.apply_reporting(&Command::AddEntity {
            layer: c.active_layer(),
            construction: false,
            style: Default::default(),
            geom: Geom::Point { pos: Vec2::ZERO },
        });
        let p = c
            .document()
            .entities()
            .iter()
            .map(|(i, _)| i)
            .last()
            .unwrap();
        c.apply_reporting(&Command::AddRecipe {
            kind: RecipeKind::Linear {
                dir1: locus_doc::LinearDir {
                    axis: locus_doc::Axis::X,
                    count: "3".to_owned(),
                    spacing: "10".to_owned(),
                    symmetric: false,
                },
                dir2: None,
            },
            sources: vec![p],
        });
        let rid = *c.document().recipes().keys().next().unwrap();
        c.edit_pattern(rid, Units::Mm);
        assert_eq!(c.tools.dim_edit.as_ref().unwrap().text, "3, 10");
        let edit = |text: &str| DimEdit {
            target: DimTarget::Pattern(rid),
            what: "count, spacing",
            angle: false,
            text: text.to_owned(),
            at: Vec2::ZERO,
            fresh: false,
        };
        assert!(c.commit_dimension(&edit("5, 20"), Units::Mm));
        assert_eq!(c.document().recipe(rid).unwrap().active, 4);
        // Inch mode: the spacing is inches, like a plain number.
        assert!(c.commit_dimension(&edit("2, 1"), Units::Inch));
        let far = c
            .document()
            .recipe(rid)
            .unwrap()
            .instances()
            .map(|e| c.document().point_pos(e).unwrap().x)
            .fold(0.0_f64, f64::max);
        assert!((far - 25.4).abs() < 1e-9);
        c.edit_pattern(rid, Units::Inch);
        assert_eq!(c.tools.dim_edit.as_ref().unwrap().text, "2, 1");
        // A malformed entry is refused with a reason.
        assert!(!c.commit_dimension(&edit("7"), Units::Mm));
        assert!(c.doc.notice.is_some());
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn patterns_panel_creates_edits_and_suppresses() {
        let mut c = AppState::default();
        let ctx = egui::Context::default();
        let mut view = RecipesView::default();
        let mut frame = |c: &mut AppState| {
            let _ = ctx
                .run_ui(egui::RawInput::default(), |ui| view.ui(ui, c, Units::Mm))
                .cleared();
        };
        frame(&mut c);
        c.apply_reporting(&Command::AddEntity {
            layer: c.active_layer(),
            construction: false,
            style: Default::default(),
            geom: Geom::Point {
                pos: Vec2::new(1.0, 1.0),
            },
        });
        let p = c
            .document()
            .entities()
            .iter()
            .map(|(i, _)| i)
            .last()
            .unwrap();
        let kind = RecipeKind::Linear {
            dir1: locus_doc::LinearDir {
                axis: locus_doc::Axis::X,
                count: "4".to_owned(),
                spacing: "5".to_owned(),
                symmetric: false,
            },
            dir2: None,
        };
        assert!(c.apply_reporting(&Command::AddRecipe {
            kind,
            sources: vec![p]
        }));
        frame(&mut c);
        let rid = *c.document().recipes().keys().next().unwrap();
        assert_eq!(c.document().recipe(rid).unwrap().active, 3);
        assert!(c.apply_reporting(&Command::SetInstanceSuppressed {
            id: rid,
            index: 0,
            suppressed: true
        }));
        frame(&mut c);
        assert_eq!(c.document().recipe(rid).unwrap().instances().count(), 2);
    }

    #[test]
    fn expressions_follow_the_display_unit_like_plain_numbers() {
        // Bare numbers are inches in inch mode, stored unambiguously.
        assert_eq!(to_stored("1/2 + 0.125", Units::Inch), "(1/2 + 0.125) * in");
        assert_eq!(to_stored("1/2 + 0.125", Units::Mm), "1/2 + 0.125");
        // Parameters (mm) and explicit units are kept as typed.
        assert_eq!(to_stored("w * 2", Units::Inch), "w * 2");
        assert_eq!(to_stored("0.5 * in", Units::Inch), "0.5 * in");
        // Showing it back strips the wrapper again.
        assert_eq!(to_display("(1/2 + 0.125) * in", Units::Inch), "1/2 + 0.125");
        assert_eq!(to_display("(1/2) * in", Units::Mm), "(1/2) * in");
        assert_eq!(to_display("(w) * in", Units::Inch), "(w) * in");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn inch_mode_expression_entry_gives_the_same_length_as_a_plain_number() {
        let mut c = AppState::default();
        c.apply_reporting(&Command::AddEntity {
            layer: c.active_layer(),
            construction: false,
            style: Default::default(),
            geom: Geom::Point { pos: Vec2::ZERO },
        });
        let p = c
            .document()
            .entities()
            .iter()
            .map(|(i, _)| i)
            .last()
            .unwrap();
        c.apply_reporting(&Command::AddEntity {
            layer: c.active_layer(),
            construction: false,
            style: Default::default(),
            geom: Geom::Circle {
                center: p,
                radius: 1.0,
            },
        });
        let circle = c
            .document()
            .entities()
            .iter()
            .map(|(i, _)| i)
            .last()
            .unwrap();
        c.apply_reporting(&Command::AddConstraint {
            constraint: locus_doc::Constraint::Diameter {
                curve: circle,
                dim: locus_doc::Dimension::driving(2.0),
            },
        });
        let cid = *c.document().constraints().keys().next_back().unwrap();
        let edit = |text: &str| DimEdit {
            target: DimTarget::Existing(cid),
            what: "diameter",
            angle: false,
            text: text.to_owned(),
            at: Vec2::ZERO,
            fresh: false,
        };
        let value = |c: &AppState| {
            c.document()
                .constraint(cid)
                .unwrap()
                .dimension()
                .unwrap()
                .value
        };
        assert!(c.commit_dimension(&edit("0.5"), Units::Inch));
        assert!((value(&c) - 12.7).abs() < 1e-9, "plain number: inches");
        assert!(c.commit_dimension(&edit("1/4 + 1/4"), Units::Inch));
        assert!((value(&c) - 12.7).abs() < 1e-9, "expression: same inches");
        assert_eq!(c.document().dimension_expr(cid), Some("(1/4 + 1/4) * in"));
        // Switching the display unit later does not move the geometry.
        assert!(c.commit_dimension(&edit("12.7"), Units::Mm));
        assert!((value(&c) - 12.7).abs() < 1e-9);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn parameters_panel_renders_and_expressions_drive_dimensions() {
        let mut c = AppState::default();
        let ctx = egui::Context::default();
        let mut view = ParametersView::default();
        let mut frame = |c: &mut AppState| {
            let _ = ctx
                .run_ui(egui::RawInput::default(), |ui| view.ui(ui, c))
                .cleared();
        };
        frame(&mut c);
        assert!(c.apply_reporting(&Command::SetParameter {
            name: "material".to_owned(),
            expr: "3".to_owned(),
        }));
        frame(&mut c);
        // A circle with a diameter dimension typed as an expression.
        let centre = Command::AddEntity {
            layer: c.active_layer(),
            construction: false,
            style: Default::default(),
            geom: Geom::Point { pos: Vec2::ZERO },
        };
        c.apply_reporting(&centre);
        let p = *c
            .document()
            .entities()
            .iter()
            .map(|(i, _)| i)
            .collect::<Vec<_>>()
            .last()
            .unwrap();
        c.apply_reporting(&Command::AddEntity {
            layer: c.active_layer(),
            construction: false,
            style: Default::default(),
            geom: Geom::Circle {
                center: p,
                radius: 1.0,
            },
        });
        let circle = c
            .document()
            .entities()
            .iter()
            .map(|(i, _)| i)
            .last()
            .unwrap();
        let edit = |text: &str, id| DimEdit {
            target: DimTarget::Existing(id),
            what: "diameter",
            angle: false,
            text: text.to_owned(),
            at: Vec2::ZERO,
            fresh: false,
        };
        let cid = {
            c.apply_reporting(&Command::AddConstraint {
                constraint: locus_doc::Constraint::Diameter {
                    curve: circle,
                    dim: locus_doc::Dimension::driving(2.0),
                },
            });
            *c.document().constraints().keys().next_back().unwrap()
        };
        assert!(c.commit_dimension(&edit("material * 2 + 0.2", cid), Units::Mm));
        let v = c
            .document()
            .constraint(cid)
            .unwrap()
            .dimension()
            .unwrap()
            .value;
        assert!((v - 6.2).abs() < 1e-6);
        // A bad expression is refused and reported, and changes nothing.
        assert!(!c.commit_dimension(&edit("nope * 2", cid), Units::Mm));
        assert!(c.doc.notice.is_some());
        // The parameter drives it.
        assert!(c.apply_reporting(&Command::SetParameter {
            name: "material".to_owned(),
            expr: "6".to_owned(),
        }));
        let v = c
            .document()
            .constraint(cid)
            .unwrap()
            .dimension()
            .unwrap()
            .value;
        assert!((v - 12.2).abs() < 1e-6);
    }

    /// #292: confirming the delete dialog removes a layer that holds a
    /// pattern (it used to be refused with `RecipeInUse`).
    #[test]
    #[allow(clippy::unwrap_used)]
    fn confirming_the_delete_dialog_removes_a_layer_with_a_pattern() {
        let mut c = AppState::default();
        let mut lv = LayersView::default();
        c.apply_reporting(&Command::AddLayer {
            name: "Pattern".to_owned(),
            colour: [1, 2, 3],
            operation: locus_doc::OperationKind::Draw.default_operation(),
        });
        let l2 = *c.document().layers().keys().next_back().unwrap();
        c.apply_reporting(&Command::AddEntity {
            layer: l2,
            construction: false,
            style: Default::default(),
            geom: Geom::Point {
                pos: Vec2::new(1.0, 1.0),
            },
        });
        let src = c
            .document()
            .entities()
            .iter()
            .map(|(i, _)| i)
            .last()
            .unwrap();
        assert!(c.apply_reporting(&Command::AddRecipe {
            kind: locus_doc::RecipeKind::Linear {
                dir1: locus_doc::LinearDir {
                    axis: locus_doc::Axis::X,
                    count: "3".to_owned(),
                    spacing: "10".to_owned(),
                    symmetric: false,
                },
                dir2: None,
            },
            sources: vec![src],
        }));
        let plan = c.document().layer_deletion(l2).unwrap();
        lv.dialog_for_test(l2, plan);
        lv.confirm_delete_for_test(&mut c);
        assert!(c.document().layer(l2).is_none());
        assert!(!lv.has_dialog_for_test(), "dialog closes on success");
        assert_eq!(c.undo().as_deref(), Some("Delete layer"));
        assert!(c.document().layer(l2).is_some());
    }

    /// #292: a refusal stays in the dialog with its reason instead of the
    /// dialog closing as if the layer had been deleted.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_refused_layer_delete_keeps_the_dialog_and_shows_why() {
        let mut c = AppState::default();
        let mut lv = LayersView::default();
        c.apply_reporting(&Command::AddLayer {
            name: "Locked".to_owned(),
            colour: [1, 2, 3],
            operation: locus_doc::OperationKind::Draw.default_operation(),
        });
        let l2 = *c.document().layers().keys().next_back().unwrap();
        c.apply_reporting(&Command::SetLayerLocked {
            id: l2,
            locked: true,
        });
        let plan = c.document().layer_deletion(l2).unwrap();
        lv.dialog_for_test(l2, plan);
        lv.confirm_delete_for_test(&mut c);
        assert!(c.document().layer(l2).is_some());
        let why = lv.dialog_error_for_test().unwrap();
        assert!(why.to_lowercase().contains("lock"), "{why}");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn layers_panel_renders_and_every_layer_action_is_one_undo_step() {
        let mut c = AppState::default();
        let mut lv = LayersView::default();
        frames(&mut c, &mut lv, 2);
        let l1 = c.active_layer();
        let cmd = Command::AddLayer {
            name: "Cut 2".to_owned(),
            colour: [1, 2, 3],
            operation: locus_doc::OperationKind::Draw.default_operation(),
        };
        c.apply_reporting(&cmd);
        let l2 = *c.document().layers().keys().next_back().unwrap();
        lv.expanded_for_test(l2);
        frames(&mut c, &mut lv, 2);
        // Lock → delete dialog paths run without panicking.
        c.apply_reporting(&Command::SetLayerLocked {
            id: l1,
            locked: true,
        });
        assert!(c.document().layer(l1).unwrap().locked);
        assert_eq!(c.undo().as_deref(), Some("Lock layer"));
        let plan = c.document().layer_deletion(l2).unwrap();
        lv.dialog_for_test(l2, plan);
        frames(&mut c, &mut lv, 2);
        c.apply_reporting(&Command::DeleteLayer { id: l2 });
        frames(&mut c, &mut lv, 1);
        assert!(c.document().layer(l2).is_none());
        // The active layer survives its own deletion by falling back.
        c.doc.active_layer = l2;
        assert_eq!(c.active_layer(), l1);
    }

    /// Runs one frame of the registry's key dispatch with `key` pressed and
    /// the pointer over the canvas.
    fn press(c: &mut AppState, key: egui::Key) {
        press_with(c, key, egui::Modifiers::NONE);
    }

    fn press_with(c: &mut AppState, key: egui::Key, modifiers: egui::Modifiers) {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            events: vec![
                egui::Event::ModifiersChanged(modifiers),
                egui::Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed: true,
                    repeat: false,
                    modifiers,
                },
            ],
            ..Default::default()
        };
        let reg = crate::actions::Registry::default();
        let mut settings = Settings::default();
        let _ = ctx
            .run_ui(input, |ui| {
                let mut cx = crate::actions::Cx {
                    state: c,
                    settings: &mut settings,
                    plugins: None,
                };
                reg.dispatch_keys(ui.ctx(), &mut cx, true);
            })
            .cleared();
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn delete_and_backspace_delete_the_selection_as_one_undo_step() {
        for key in [egui::Key::Delete, egui::Key::Backspace] {
            let mut c = AppState::default();
            let layer = c.active_layer();
            let add = |c: &mut AppState, geom| {
                c.apply_reporting(&Command::AddEntity {
                    layer,
                    construction: false,
                    style: Default::default(),
                    geom,
                });
                c.document()
                    .entities()
                    .iter()
                    .map(|(i, _)| i)
                    .last()
                    .unwrap()
            };
            let a = add(&mut c, Geom::Point { pos: Vec2::ZERO });
            let b = add(
                &mut c,
                Geom::Point {
                    pos: Vec2::new(5.0, 0.0),
                },
            );
            let l = add(&mut c, Geom::Line { start: a, end: b });
            c.apply_reporting(&Command::AddConstraint {
                constraint: locus_doc::Constraint::Horizontal { line: l },
            });
            let before = c.document().clone();
            c.selection.items.set_all([l]);
            press(&mut c, key);
            assert!(c.document().entity(l).is_none(), "{key:?}");
            assert_eq!(
                c.document().constraints().len(),
                before.constraints().len() - 1
            );
            assert!(c.selection.items.is_empty());
            assert_eq!(c.undo().as_deref(), Some("Delete"));
            assert_eq!(c.document().entities(), before.entities());
            assert_eq!(c.document().constraints(), before.constraints());
        }
    }

    /// X toggles Normal/Construction on the selection as one undo step
    /// (design §6.10, #289): a mixed selection becomes all construction, then
    /// all normal. Construction keeps its constraints and is not exported.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn x_toggles_construction_on_the_selection_as_one_step() {
        let mut c = AppState::default();
        let layer = c.active_layer();
        let add = |c: &mut AppState, geom| {
            c.apply_reporting(&Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom,
            });
            c.document()
                .entities()
                .iter()
                .map(|(i, _)| i)
                .last()
                .unwrap()
        };
        let line = |c: &mut AppState, y: f64| {
            let a = add(
                c,
                Geom::Point {
                    pos: Vec2::new(500.0, y),
                },
            );
            let b = add(
                c,
                Geom::Point {
                    pos: Vec2::new(510.0, y),
                },
            );
            add(c, Geom::Line { start: a, end: b })
        };
        let (l1, l2) = (line(&mut c, 500.0), line(&mut c, 520.0));
        c.apply_reporting(&Command::ToggleConstruction { id: l2 });
        let cons = |c: &AppState, id| c.document().entity(id).unwrap().construction;
        c.selection.items.set_all([l1, l2]);
        press(&mut c, egui::Key::X);
        assert!(cons(&c, l1) && cons(&c, l2), "mixed → all construction");
        assert_eq!(c.undo_label(), Some("Make construction"));
        // Constraints still work on construction geometry (SPEC §4).
        assert!(c.apply_reporting(&Command::AddConstraint {
            constraint: locus_doc::Constraint::Horizontal { line: l1 },
        }));
        // …and it is never exported.
        let exported: Vec<EntityId> = locus_export::collect(c.document())
            .layers
            .iter()
            .flat_map(|l| l.paths.iter().flat_map(|p| p.entities()))
            .collect();
        assert!(!exported.contains(&l1) && !exported.contains(&l2));
        c.undo();
        press(&mut c, egui::Key::X);
        assert!(
            !cons(&c, l1) && !cons(&c, l2),
            "all construction → all normal"
        );
        c.undo();
        assert!(cons(&c, l1) && cons(&c, l2), "one undo per toggle");
        c.selection.items.clear();
        assert!(c.construction_toggle().is_none());
    }

    /// Regression (#421): X on an offset's curves makes them construction
    /// (it did nothing: recipe outputs were left out), as one undo step, and
    /// they stay construction when the offset's distance changes.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn x_makes_offset_curves_construction() {
        use locus_doc::recipe::RecipeKind;
        let mut c = AppState::default();
        let layer = c.active_layer();
        let add = |c: &mut AppState, geom| {
            c.apply_reporting(&Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom,
            });
            c.document()
                .entities()
                .iter()
                .map(|(i, _)| i)
                .last()
                .unwrap()
        };
        let a = add(
            &mut c,
            Geom::Point {
                pos: Vec2::new(600.0, 0.0),
            },
        );
        let b = add(
            &mut c,
            Geom::Point {
                pos: Vec2::new(640.0, 0.0),
            },
        );
        let line = add(&mut c, Geom::Line { start: a, end: b });
        let kind = |d| RecipeKind::Offset {
            distance: d,
            sharp: true,
            expr: None,
            of: None,
        };
        assert!(c.apply_reporting(&Command::AddRecipe {
            kind: kind(2.0),
            sources: vec![line],
        }));
        let doc = c.document();
        let (rid, r) = doc.recipes().iter().next().unwrap();
        let rid = *rid;
        let out: Vec<EntityId> = r.instances().filter(|e| doc.line(*e).is_some()).collect();
        assert_eq!(out.len(), 1);
        c.selection.items.set_all(out.clone());
        // #471: the Inspector box shows the offset curve's own flag (it
        // read nothing, as recipe outputs were left out, and so stayed
        // ticked).
        assert_eq!(c.construction_state(), Some((false, false)), "unticked");
        press(&mut c, egui::Key::X);
        let cons = |c: &AppState| c.document().entity(out[0]).unwrap().construction;
        assert!(cons(&c), "the offset curve is construction");
        assert_eq!(c.construction_state(), Some((true, false)), "ticked");
        // A mixed selection: the construction offset curve and its normal
        // source line.
        c.selection.items.set_all(vec![out[0], line]);
        assert_eq!(c.construction_state(), Some((false, true)), "mixed");
        c.selection.items.set_all(out.clone());
        press(&mut c, egui::Key::X);
        assert_eq!(
            c.construction_state(),
            Some((false, false)),
            "unticked again"
        );
        c.undo();
        assert_eq!(c.undo_label(), Some("Make construction"));
        assert!(c.apply_reporting(&Command::EditRecipe {
            id: rid,
            kind: kind(5.0),
        }));
        assert!(cons(&c), "kept when the offset regenerates");
        c.undo();
        c.undo();
        assert!(!cons(&c), "one undo step");
    }

    /// The Linetype switch makes drawing tools create construction (#289).
    #[test]
    #[allow(clippy::unwrap_used)]
    fn the_construction_linetype_draws_construction() {
        use crate::tool::ToolEvent;
        use crate::tools::Pick;
        let mut c = AppState::default();
        c.doc.construction_linetype = true;
        c.set_tool(Tool::Line);
        for x in [0.0, 40.0] {
            c.tool_event(
                ToolEvent::Click(Pick::free(Vec2::new(x, 300.0))),
                None,
                Units::Mm,
            );
        }
        let last = c
            .document()
            .entities()
            .iter()
            .filter(|(_, e)| matches!(e.geom, Geom::Line { .. }))
            .last()
            .map(|(_, e)| e.construction);
        assert_eq!(last, Some(true));
    }

    /// Select chain (#220) grows the selection to whole chains; points
    /// alone add nothing.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn select_chain_grows_the_selection_to_whole_chains() {
        let mut c = AppState::default();
        let layer = c.active_layer();
        let add = |c: &mut AppState, geom| {
            c.apply_reporting(&Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom,
            });
            c.document()
                .entities()
                .iter()
                .map(|(i, _)| i)
                .last()
                .unwrap()
        };
        let p: Vec<EntityId> = [(500.0, 500.0), (510.0, 500.0), (520.0, 510.0)]
            .iter()
            .map(|&(x, y)| {
                add(
                    &mut c,
                    Geom::Point {
                        pos: Vec2::new(x, y),
                    },
                )
            })
            .collect();
        let l1 = add(
            &mut c,
            Geom::Line {
                start: p[0],
                end: p[1],
            },
        );
        let l2 = add(
            &mut c,
            Geom::Line {
                start: p[1],
                end: p[2],
            },
        );
        c.selection.items.set_all([l1]);
        c.select_chains();
        assert!(c.selection.items.contains(l2));
        c.selection.items.set_all([p[0]]);
        c.select_chains();
        assert_eq!(c.selection.items.len(), 1);
    }

    /// Shift+B picks the Paint brush (#434); B alone stays the Brushes
    /// pane's key and never picks it.
    #[test]
    fn shift_b_picks_the_paint_brush() {
        let mut c = AppState::default();
        press(&mut c, egui::Key::B);
        assert_eq!(c.tool(), Tool::Select);
        press_with(&mut c, egui::Key::B, egui::Modifiers::SHIFT);
        assert_eq!(c.tool(), Tool::Paint);
    }

    /// The design's shortcut map (§5): tool letters pick tools; constraints
    /// have no letters, so H no longer adds Horizontal (owner decision).
    #[test]
    fn letters_pick_tools_and_constraints_have_none() {
        let mut c = AppState::default();
        press(&mut c, egui::Key::L);
        assert_eq!(c.tool(), Tool::Line);
        press(&mut c, egui::Key::R);
        assert_eq!(c.tool(), Tool::RectCorner);
        press(&mut c, egui::Key::T);
        assert_eq!(c.modify(), Some(Modify::Trim));
        // B (old rectangle key) is unbound now.
        press(&mut c, egui::Key::B);
        assert_eq!(c.modify(), Some(Modify::Trim));
        c.set_tool(Tool::Select);
        let line = c
            .document()
            .entities()
            .iter()
            .find(|(_, e)| matches!(e.geom, Geom::Line { .. }) && e.construction)
            .map(|(id, _)| id);
        c.selection.items.set_all(line);
        let before = c.document().constraints().len();
        for k in [egui::Key::H, egui::Key::V, egui::Key::K, egui::Key::F] {
            press(&mut c, k);
        }
        assert_eq!(c.document().constraints().len(), before);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn delete_does_nothing_while_a_value_is_being_typed() {
        let mut c = AppState::default();
        c.apply_reporting(&Command::AddEntity {
            layer: c.active_layer(),
            construction: false,
            style: Default::default(),
            geom: Geom::Point { pos: Vec2::ZERO },
        });
        let p = c
            .document()
            .entities()
            .iter()
            .map(|(i, _)| i)
            .last()
            .unwrap();
        c.selection.items.set_all([p]);
        c.tools.typed = "12".to_owned();
        press(&mut c, egui::Key::Backspace);
        press(&mut c, egui::Key::Delete);
        assert!(c.document().entity(p).is_some());
    }

    /// #642: undo and redo say what they did and how many steps are left,
    /// so a screen reader hears each one even when the step repeats.
    #[test]
    fn undo_and_redo_are_said_in_the_status_bar() {
        let mut c = AppState::default();
        let add = |x: f64| Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style: Default::default(),
            geom: Geom::Point {
                pos: Vec2::new(x, 0.0),
            },
        };
        assert!(c.undo().is_none());
        assert_eq!(c.hint(), "Nothing to undo");
        assert!(c.redo().is_none());
        assert_eq!(c.hint(), "Nothing to redo");
        for x in [1.0, 2.0, 3.0] {
            assert!(c.apply(&add(x)).is_ok());
        }
        let mut said = Vec::new();
        for _ in 0..3 {
            c.undo();
            said.push(c.hint());
        }
        assert_eq!(
            said,
            [
                "Undid Add point. 2 more to undo",
                "Undid Add point. 1 more to undo",
                "Undid Add point. Nothing more to undo",
            ]
        );
        c.redo();
        assert_eq!(c.hint(), "Redid Add point. 2 more to redo");
    }

    #[test]
    fn undo_restores_the_document_exactly_and_redo_reapplies() {
        let mut c = AppState::default();
        let before = c.doc.sketcher.document().clone();
        let cmd = Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style: Default::default(),
            geom: Geom::Point {
                pos: Vec2::new(1.0, 2.0),
            },
        };
        assert!(c.apply(&cmd).is_ok());
        let after = c.doc.sketcher.document().clone();
        assert_ne!(after, before);
        assert_eq!(c.undo_label(), Some("Add point"));
        assert_eq!(c.undo().as_deref(), Some("Add point"));
        // IDs are never reused, so only the contents are compared.
        let same = |a: &Document, b: &Document| {
            a.entities() == b.entities() && a.constraints() == b.constraints()
        };
        assert!(same(c.doc.sketcher.document(), &before));
        assert_eq!(c.redo_label(), Some("Add point"));
        c.redo();
        assert!(same(c.doc.sketcher.document(), &after));
        assert_eq!(c.doc.scene.items.len(), after.entities().len());
    }

    #[test]
    fn dimension_text_round_trips_in_each_unit() {
        assert_eq!(format_value(20.0, false, Units::Mm), "20");
        assert_eq!(format_value(25.4, false, Units::Inch), "1");
        assert_eq!(
            format_value(std::f64::consts::FRAC_PI_2, true, Units::Mm),
            "90"
        );
        assert_eq!(parse_number(" 12.5 "), Some(12.5));
        assert_eq!(parse_number("90°"), Some(90.0));
        assert_eq!(parse_number("3 mm"), Some(3.0));
        assert_eq!(parse_number("abc"), None);
        assert_eq!(parse_number("NaN"), None);
    }

    #[test]
    fn constraining_through_the_canvas_is_one_undo_step_and_refusals_explain() {
        let mut c = AppState::default();
        // Nothing selected: refused with what is needed.
        c.constrain(Kind::Parallel);
        assert!(
            c.doc
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("two lines"))
        );
        let lines: Vec<_> = c
            .doc
            .sketcher
            .document()
            .entities()
            .iter()
            .filter(|(_, e)| matches!(e.geom, Geom::Line { .. }) && !e.construction)
            .map(|(id, _)| id)
            .collect();
        c.selection.items.set_all([lines[0]]);
        assert!(c.can_dimension());
        let before = c.doc.sketcher.document().constraints().len();
        // The demo's frame is fully constrained, so this is already implied.
        c.selection.items.set_all([lines[1], lines[3]]);
        c.constrain(Kind::Equal);
        assert!(
            c.doc
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("implied"))
        );
        assert_eq!(c.doc.sketcher.document().constraints().len(), before);
        // The loose point can be fixed: one undo step.
        let free = c
            .doc
            .scene
            .items
            .iter()
            .find(|i| matches!(i.shape, crate::scene::Shape::Point(_)) && !i.owned_point)
            .map(|i| i.id);
        c.selection.items.set_all(free);
        c.constrain(Kind::Fix);
        assert_eq!(c.doc.sketcher.document().constraints().len(), before + 1);
        assert_eq!(c.undo_label(), Some("Add fix constraint"));
        c.undo();
        assert_eq!(c.doc.sketcher.document().constraints().len(), before);
    }

    /// Regression (#411): dragging text moved only its anchor, so the
    /// direction point stayed behind and the baseline turned round once the
    /// anchor passed it: the text showed upside down and back to front. Now
    /// the text translates; dragged far into every quadrant (past its own
    /// direction point too), it keeps its baseline direction and length.
    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)] // test fixtures
    fn dragging_text_only_translates_it() {
        use locus_text::{Align, BundledFont, BundledProvider, FontRef};
        let place = || {
            let mut c = AppState::default();
            c.load(locus_doc::Document::new());
            let text = locus_doc::TextData::new(
                "testing text",
                FontRef::bundled(BundledFont::HersheySans),
                5.0,
                Align::Left,
                1.0,
                &BundledProvider,
            )
            .unwrap();
            // As the Text tool places it: anchor, direction point, a
            // construction baseline held horizontal, then the text.
            let layer = c.active_layer();
            let point = |c: &mut AppState, x: f64| {
                let id = EntityId::new(c.doc.sketcher.document().next_id());
                assert!(c.apply_reporting(&Command::AddEntity {
                    layer,
                    construction: false,
                    geom: Geom::Point {
                        pos: Vec2::new(x, 10.0),
                    },
                    style: Default::default(),
                }));
                id
            };
            let (a, d) = (point(&mut c, 10.0), point(&mut c, 25.0));
            let base = EntityId::new(c.doc.sketcher.document().next_id());
            assert!(c.apply_reporting(&Command::AddEntity {
                layer,
                construction: true,
                geom: Geom::Line { start: a, end: d },
                style: Default::default(),
            }));
            assert!(c.apply_reporting(&Command::AddConstraint {
                constraint: locus_doc::Constraint::Horizontal { line: base },
            }));
            assert!(c.apply_reporting(&Command::AddEntity {
                layer,
                construction: false,
                geom: Geom::Text {
                    anchor: a,
                    dir: d,
                    text: Box::new(text),
                },
                style: Default::default(),
            }));
            let doc = c.doc.sketcher.document();
            let (id, anchor, dir) = doc
                .entities()
                .iter()
                .find_map(|(id, e)| match e.geom {
                    Geom::Text { anchor, dir, .. } => Some((id, anchor, dir)),
                    _ => None,
                })
                .expect("placed text");
            (c, id, anchor, dir)
        };
        for target in [
            Vec2::new(120.0, 80.0),
            Vec2::new(-150.0, 60.0),
            Vec2::new(-90.0, -110.0),
            Vec2::new(200.0, -70.0),
        ] {
            let (mut c, id, anchor, dir) = place();
            let pos = |c: &AppState, p| c.doc.sketcher.document().point_pos(p).unwrap();
            let offset = pos(&c, dir) - pos(&c, anchor);
            assert!(offset.x > 0.0, "the baseline runs left to right");
            let from = pos(&c, anchor);
            assert!(c.begin_drag(id, from));
            for k in 1..=20 {
                let t = f64::from(k) / 20.0;
                assert!(c.doc.sketcher.drag_to(from + (target - from) * t).is_ok());
            }
            assert!(c.doc.sketcher.end_drag().is_ok());
            c.tools.dragging = false;
            let now = pos(&c, dir) - pos(&c, anchor);
            assert!(
                (now - offset).length() < 1e-6,
                "to {target:?}: baseline {now:?}, was {offset:?}"
            );
            assert!((pos(&c, anchor) - target).length() < 1e-6, "it got there");
            assert_eq!(c.undo_label(), Some("Drag"));
        }
    }

    #[test]
    fn grabbing_a_line_drags_its_nearer_end_and_undo_restores_the_geometry() {
        let mut c = AppState::default();
        let line = c
            .doc
            .sketcher
            .document()
            .entities()
            .iter()
            .find(|(_, e)| matches!(e.geom, Geom::Line { .. }) && e.construction)
            .map(|(id, _)| id)
            .unwrap_or(EntityId::new(0));
        let before = c.doc.sketcher.document().entities().clone();
        // The construction diagonal runs (20, 20) → (220, 140): grab near its end.
        assert!(c.begin_drag(line, Vec2::new(215.0, 138.0)));
        assert!(c.tools.dragging);
        let moved = c.doc.sketcher.drag_to(Vec2::new(200.0, 100.0));
        assert!(moved.is_ok());
        assert!(c.doc.sketcher.end_drag().is_ok());
        c.tools.dragging = false;
        c.rebuild();
        assert_ne!(c.doc.sketcher.document().entities(), &before);
        assert_eq!(c.undo_label(), Some("Drag"));
        c.undo();
        assert_eq!(c.doc.sketcher.document().entities(), &before);
    }

    #[test]
    fn a_refused_dimension_is_highlighted_and_can_be_added_as_driven() {
        let mut c = AppState::default();
        let circle = c
            .doc
            .sketcher
            .document()
            .entities()
            .iter()
            .find(|(_, e)| matches!(e.geom, Geom::Circle { .. }))
            .map(|(id, _)| id)
            .unwrap_or(EntityId::new(0));
        let before = c.doc.sketcher.document().constraints().len();
        // The demo's hole already has a diameter dimension.
        let spec = DimSpec::Diameter(circle);
        c.apply_reporting(&Command::AddConstraint {
            constraint: spec.constraint(30.0, false),
        });
        assert_eq!(c.doc.sketcher.document().constraints().len(), before);
        let Some(r) = c.doc.refusal.clone() else {
            panic!("the conflicting dimension should have been refused");
        };
        assert!(!r.constraints.is_empty() && r.as_driven.is_some());
        let (cs, es) = c.flagged();
        assert!(r.constraints.iter().all(|id| cs.contains(id)));
        assert!(r.entities.iter().all(|id| es.contains(id)));
        // Accept the offer: it lands as a driven dimension showing the
        // measured value, and the sketch is untouched.
        let cmd = r.as_driven.clone().unwrap_or(Command::Compound {
            label: String::new(),
            commands: Vec::new(),
        });
        c.apply_reporting(&cmd);
        assert!(c.doc.refusal.is_none());
        assert_eq!(c.doc.sketcher.document().constraints().len(), before + 1);
        let driven = c
            .doc
            .sketcher
            .document()
            .constraints()
            .values()
            .filter_map(|k| k.dimension())
            .filter(|d| d.driven)
            .collect::<Vec<_>>();
        assert_eq!(driven.len(), 1);
        assert!((driven[0].value - 40.0).abs() < 1e-6, "measured, not 30");
    }

    #[test]
    fn status_text_follows_the_solver_report() {
        let c = AppState::default();
        let st = c.doc.sketcher.state();
        assert_eq!(
            c.solve_summary(),
            format!("Under-constrained · DOF {}", st.dof)
        );
    }

    /// The tool host (design §7.2): a drawing tool commits one command per
    /// segment, and Esc cancels the step, then a
    /// second Esc returns to Select.
    #[test]
    fn the_tool_host_draws_a_line_and_esc_steps_back_to_select() {
        use crate::tool::{Flow, ToolEvent};
        use crate::tools::Pick;
        let mut c = AppState::default();
        let n = c.document().entities().len();
        c.set_tool(Tool::Line);
        let click = |c: &mut AppState, x: f64| {
            c.tool_event(
                ToolEvent::Click(Pick::free(Vec2::new(x, 300.0))),
                None,
                Units::Mm,
            )
        };
        assert_eq!(click(&mut c, 0.0), Flow::Continue);
        assert!(c.is_drawing());
        assert_eq!(click(&mut c, 40.0), Flow::Commit);
        assert!(c.document().entities().len() > n);
        assert!(c.undo_label().is_some());
        assert_eq!(c.tool_event(ToolEvent::Esc, None, Units::Mm), Flow::Cancel);
        assert_eq!(c.tool(), Tool::Line);
        assert_eq!(c.tool_event(ToolEvent::Esc, None, Units::Mm), Flow::Done);
        assert_eq!(c.tool(), Tool::Select);
    }

    /// Modify tools go through the same host; Esc leaves them for Select
    /// with the selection cleared, as before (SPEC §6.2).
    #[test]
    fn a_modify_tool_is_left_with_esc_and_keeps_polygon_options() {
        use crate::tool::ToolEvent;
        let mut c = AppState::default();
        c.set_tool(Tool::Polygon);
        c.tools.host.tool_mut().set_polygon_options(7, true);
        c.set_modify(Modify::Fillet);
        assert_eq!(c.modify(), Some(Modify::Fillet));
        assert_eq!(c.tool(), Tool::Select);
        c.select_all();
        c.tool_event(ToolEvent::Esc, None, Units::Mm);
        assert_eq!(c.modify(), None);
        assert!(c.selection.items.is_empty());
        c.set_tool(Tool::Polygon);
        assert_eq!(c.tools.host.tool().polygon(), Some((7, true)));
    }

    #[test]
    fn selection_does_not_touch_the_document() {
        let mut c = AppState::default();
        let before = c.doc.sketcher.document().clone();
        c.select_all();
        assert!(c.selection.items.len() > 1);
        c.clear_selection();
        assert_eq!(c.doc.sketcher.document(), &before);
    }

    /// #642 slice 4: a Bézier's control points are points like any other, so
    /// Ctrl+] / Ctrl+[ reach them and the Inspector's X / Y (the same move)
    /// place them by typing, as dragging their handles does.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_beziers_control_points_are_walked_and_can_be_placed() {
        use crate::tools::Pick;
        let mut c = AppState::default();
        c.load(Document::new());
        c.set_tool(Tool::Bezier);
        c.tool_event(ToolEvent::Click(Pick::free(Vec2::ZERO)), None, Units::Mm);
        c.tool_event(
            ToolEvent::Drag {
                from: Pick::free(Vec2::new(20.0, 0.0)),
                to: Vec2::new(25.0, 3.0),
            },
            None,
            Units::Mm,
        );
        c.set_tool(Tool::Select);
        let curve = c
            .document()
            .entities()
            .iter()
            .find_map(|(id, e)| matches!(e.geom, Geom::Bezier { .. }).then_some(id))
            .unwrap();
        let Some(Geom::Bezier { start_ctrl, .. }) =
            c.document().entity(curve).map(|e| e.geom.clone())
        else {
            panic!("no curve");
        };
        c.selection.items.set_all([curve]);
        let mut seen = Vec::new();
        for _ in 0..4 {
            c.select_point_step(true, Units::Mm);
            seen.extend(c.selection.items.iter());
        }
        assert_eq!(seen.len(), 4, "four points: {seen:?}");
        assert!(seen.contains(&start_ctrl), "a control point is among them");
        let at = c.document().point_pos(start_ctrl).unwrap();
        assert!(c.move_entities(&[start_ctrl], Vec2::new(1.0, 2.0), Units::Mm));
        let to = c.document().point_pos(start_ctrl).unwrap();
        assert!((to.x - at.x - 1.0).abs() < 1e-6 && (to.y - at.y - 2.0).abs() < 1e-6);
    }

    /// #646: Alt-dragging a joint detaches the grabbed curve's end; a plain
    /// drag keeps every curve on it. One undo step brings the joint back.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn alt_drag_on_a_joint_detaches_the_nearest_curve() {
        use crate::tools::Pick;
        let mut c = AppState::default();
        c.load(Document::new());
        c.set_tool(Tool::Bezier);
        // Two pen curves meeting at (20, 0), the second pulled smooth so a
        // tangency holds the joint.
        c.tool_event(ToolEvent::Click(Pick::free(Vec2::ZERO)), None, Units::Mm);
        c.tool_event(
            ToolEvent::Drag {
                from: Pick::free(Vec2::new(20.0, 0.0)),
                to: Vec2::new(25.0, 3.0),
            },
            None,
            Units::Mm,
        );
        c.tool_event(
            ToolEvent::Click(Pick::free(Vec2::new(40.0, 10.0))),
            None,
            Units::Mm,
        );
        c.set_tool(Tool::Select);
        let beziers = |c: &AppState| -> Vec<(EntityId, EntityId, EntityId)> {
            c.document()
                .entities()
                .iter()
                .filter_map(|(id, e)| match e.geom {
                    Geom::Bezier { start, end, .. } => Some((id, start, end)),
                    _ => None,
                })
                .collect()
        };
        let curves = beziers(&c);
        assert_eq!(curves.len(), 2);
        let joint = curves[0].2;
        assert_eq!(curves[1].1, joint);
        assert_eq!(c.document().constraints().len(), 1, "the smooth joint");
        let before = c.document().clone();
        // An end that isn't shared: no detach.
        assert_eq!(c.detach_end(curves[0].0, Vec2::new(1.0, 0.0)), None);
        // Grabbed on the joint, nearer the second curve: it leaves.
        let new = c.detach_end(joint, Vec2::new(22.0, 1.0)).unwrap();
        let after = beziers(&c);
        assert_eq!((after[0].2, after[1].1), (joint, new));
        assert_eq!(c.document().point_pos(new), c.document().point_pos(joint));
        assert!(c.document().constraints().is_empty(), "tangency dropped");
        assert_eq!(c.undo_label(), Some("Detach end"));
        // Dragging the new end leaves the first curve where it was.
        assert!(c.begin_drag(new, Vec2::new(20.0, 0.0)));
        c.doc.sketcher.drag_to(Vec2::new(20.0, 8.0)).unwrap();
        c.doc.sketcher.end_drag().unwrap();
        c.rebuild();
        let p = |id| c.document().point_pos(id).unwrap();
        assert!(p(joint).distance(Vec2::new(20.0, 0.0)) < 1e-6);
        assert!(p(new).distance(Vec2::new(20.0, 8.0)) < 1e-6);
        c.undo();
        c.undo();
        // Ids are never reused, so only next_id stays moved on.
        assert_eq!(c.document().entities(), before.entities());
        assert_eq!(c.document().constraints(), before.constraints());
    }

    /// Builds a line through the command API (#647 tests).
    #[allow(clippy::unwrap_used)]
    fn test_line(c: &mut AppState, a: Vec2, b: Vec2) -> (EntityId, EntityId, EntityId) {
        let layer = c.active_layer();
        let add = |c: &mut AppState, geom| {
            c.apply_reporting(&Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom,
            });
            c.document()
                .entities()
                .iter()
                .map(|(i, _)| i)
                .last()
                .unwrap()
        };
        let p = add(c, Geom::Point { pos: a });
        let q = add(c, Geom::Point { pos: b });
        (add(c, Geom::Line { start: p, end: q }), p, q)
    }

    /// A point held on a line or arc, dropped on that curve's own end, is
    /// joined there and no longer held besides: both at once
    /// were redundant and turned the curve red.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_drop_on_the_curve_a_point_is_held_on_replaces_the_hold() {
        use locus_doc::Constraint;
        let v = Vec2::new;
        // (curve, where the point starts, where it is dropped, drag the end)
        for (name, arc, start, drop, end_to_point) in [
            ("line end", false, v(10.0, 0.0), v(40.0, 0.0), false),
            (
                "line end onto the point",
                false,
                v(30.0, 0.0),
                v(40.0, 0.0),
                true,
            ),
            ("arc end", true, v(0.0, 40.0), v(40.0, 0.0), false),
        ] {
            let mut c = AppState::default();
            c.load(Document::new());
            c.view.display.snap_grid = false;
            let point = |c: &mut AppState, pos| {
                let id = EntityId::new(c.document().next_id());
                assert!(c.apply_reporting(&Command::AddEntity {
                    layer: c.active_layer(),
                    construction: false,
                    style: Default::default(),
                    geom: Geom::Point { pos },
                }));
                id
            };
            let (curve, end) = if arc {
                let [o, a, b] =
                    [v(0.0, 0.0), v(40.0, 0.0), v(-40.0, 0.0)].map(|p| point(&mut c, p));
                let id = EntityId::new(c.document().next_id());
                assert!(c.apply_reporting(&Command::AddEntity {
                    layer: c.active_layer(),
                    construction: false,
                    style: Default::default(),
                    geom: Geom::Arc {
                        center: o,
                        start: a,
                        end: b,
                    },
                }));
                // Fixed, so the held point slides and the arc stays put.
                for point in [o, a] {
                    assert!(c.apply_reporting(&Command::AddConstraint {
                        constraint: Constraint::Fix { point },
                    }));
                }
                (id, a)
            } else {
                let (l, _, q) = test_line(&mut c, v(0.0, 0.0), v(40.0, 0.0));
                (l, q)
            };
            let held = point(&mut c, start);
            assert!(c.apply_reporting(&Command::AddConstraint {
                constraint: Constraint::PointOnCurve { point: held, curve },
            }));
            let kinds = |c: &AppState| {
                let mut k: Vec<_> = c
                    .document()
                    .constraints()
                    .values()
                    .map(|k| k.name())
                    .collect();
                k.sort_unstable();
                k
            };
            let before = kinds(&c);
            if end_to_point {
                snapped_drag(&mut c, end, v(40.0, 0.0), start);
            } else {
                snapped_drag(&mut c, held, start, drop);
            }
            let after = kinds(&c);
            assert!(!after.contains(&"point-on-curve"), "{name}: {after:?}");
            assert!(after.contains(&"coincident"), "{name}: {after:?}");
            assert_eq!(c.doc.sketcher.state().redundant.len(), 0, "{name}");
            assert!(c.undo().is_some(), "{name}");
            assert_eq!(kinds(&c), before, "{name}: one step");
        }
    }

    /// One drag of `point` from `from` to `to`, as the canvas does it
    /// (#647): snapped each frame, joined on release.
    #[allow(clippy::unwrap_used)]
    fn snapped_drag(c: &mut AppState, point: EntityId, from: Vec2, to: Vec2) {
        assert!(c.begin_drag(point, from));
        for i in 1..=4 {
            let w = from + (to - from) * (f64::from(i) / 4.0);
            let at = c.drag_snap(w, true);
            c.doc.sketcher.drag_to(at).unwrap();
            c.rebuild();
        }
        c.finish_drag(true).unwrap();
    }

    /// A circle dropped on an offset (its own, here) takes no constraint to
    /// it: nothing generated can be constrained, so there's nothing to report.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_drop_on_an_offset_joins_nothing() {
        let mut c = AppState::default();
        c.load(Document::new());
        c.view.display.snap_grid = false;
        let at = Vec2::new(10.0, 10.0);
        let add = |c: &mut AppState, geom| {
            let id = EntityId::new(c.document().next_id());
            assert!(c.apply_reporting(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                geom,
                style: Default::default(),
            }));
            id
        };
        let p = add(&mut c, Geom::Point { pos: at });
        let id = add(
            &mut c,
            Geom::Circle {
                center: p,
                radius: 20.0,
            },
        );
        let offset = Command::AddRecipe {
            kind: locus_doc::RecipeKind::Offset {
                distance: 5.0,
                sharp: true,
                expr: None,
                of: None,
            },
            sources: vec![id],
        };
        assert!(c.apply_reporting(&offset), "{:?}", c.doc.notice);
        // Onto the offset's curve, and onto its centre point.
        for to in [at + Vec2::new(25.0, 0.0), at] {
            assert!(c.begin_drag(p, at));
            c.doc.sketcher.drag_to(to).unwrap();
            c.rebuild();
            let snapped = c.drag_snap(to, true);
            c.doc.sketcher.drag_to(snapped).unwrap();
            let pick = c.tools.drag_snap.as_ref().and_then(|d| d.pick).unwrap();
            // It did snap onto the offset, so there was a join to leave out.
            let refused = c.document().constraint_free_instances();
            let target = pick.point.or(pick.on_curve);
            assert!(target.is_some_and(|t| refused.contains(&t)), "{pick:?}");
            c.finish_drag(true).unwrap();
            assert!(c.document().constraints().is_empty(), "to {to:?}");
            c.undo();
        }
    }

    /// #993: every drawing tool clicked on an offset (an end, its line, a
    /// midpoint) draws, tied to nothing generated, in one undo step.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn drawing_onto_an_offset_takes_the_position_only() {
        let drawing = Tool::DRAWING.into_iter().filter(|t| *t != Tool::Measure);
        let mut checked = 0;
        for tool in drawing {
            // A tangent arc starts only from an end.
            let targets: &[f64] = if tool == Tool::ArcTangent {
                &[0.0]
            } else {
                &[0.0, 0.25, 0.5]
            };
            for &along in targets {
                let mut c = AppState::default();
                c.load(Document::new());
                c.view.display.snap_grid = false;
                let (l, _, _) = test_line(&mut c, Vec2::ZERO, Vec2::new(60.0, 0.0));
                assert!(c.apply_reporting(&Command::AddRecipe {
                    kind: locus_doc::RecipeKind::Offset {
                        distance: 10.0,
                        sharp: true,
                        expr: None,
                        of: None,
                    },
                    sources: vec![l],
                }));
                let made = c.document().constraint_free_instances();
                let (a, b) = made
                    .iter()
                    .find_map(|i| match c.document().entity(*i)?.geom {
                        Geom::Line { start, end } => Some((start, end)),
                        _ => None,
                    })
                    .unwrap();
                let pos = |p| c.document().point_pos(p).unwrap();
                let at = pos(a).lerp(pos(b), along);
                let before = c.document().clone();
                c.set_tool(tool);
                c.tools.text_settings.content = "A".to_owned();
                c.doc.notice = None;
                let clicks = [
                    at,
                    at + Vec2::new(17.0, 41.0),
                    at + Vec2::new(-23.0, 67.0),
                    at + Vec2::new(31.0, 89.0),
                ];
                for click in clicks {
                    let pick = c.designate(click, true);
                    c.tool_event(ToolEvent::Click(pick), None, Units::Mm);
                    if c.document().entities().len() > before.entities().len() {
                        break;
                    }
                }
                let what = format!("{tool:?} at {along}: {:?}", c.doc.notice);
                assert!(
                    c.document().entities().len() > before.entities().len(),
                    "{what}"
                );
                assert!(c.doc.notice.is_none(), "{what}");
                let tied = c.document().entities().iter().any(|(i, e)| {
                    !made.contains(&i) && e.geom.point_refs().iter().any(|p| made.contains(p))
                }) || c
                    .document()
                    .constraints()
                    .values()
                    .any(|k| k.references().iter().any(|e| made.contains(e)));
                assert!(!tied, "{what}");
                c.undo();
                assert_eq!(c.document().entities(), before.entities(), "{what}");
                checked += 1;
            }
        }
        assert!(checked > 60, "{checked}");
    }

    /// #1000: every drawing tool clicked onto a line, circle, arc, Bézier or
    /// a crossing, with each of its clicks: it draws, asks for nothing the
    /// document refuses, and undoes in one step.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn drawing_onto_any_curve_is_never_refused() {
        let v = Vec2::new;
        let drawing = Tool::DRAWING.into_iter().filter(|t| *t != Tool::Measure);
        let spread = [
            v(17.0, 141.0),
            v(-83.0, 167.0),
            v(31.0, 189.0),
            v(97.0, 133.0),
        ];
        // Where to click: on each curve alone, and where the line or the
        // circle crosses the Bézier.
        let targets = [
            ("line", v(-30.0, 0.0)),
            ("circle", v(-10.0, -100.0)),
            ("arc", v(130.0, 30.0)),
            ("Bezier", v(33.4375, 24.6875)),
            ("line x Bezier", v(5.5538, 0.0)),
        ];
        let mut checked = 0;
        for tool in drawing {
            for (name, at) in targets {
                for k in 0..spread.len() {
                    let mut c = curves_to_draw_on();
                    let before = c.document().clone();
                    c.set_tool(tool);
                    c.tools.text_settings.content = "A".to_owned();
                    c.doc.notice = None;
                    let mut clicks = spread;
                    clicks[k] = at;
                    // A tangent arc starts from an end.
                    if tool == Tool::ArcTangent {
                        if k == 0 {
                            continue;
                        }
                        clicks[0] = v(60.0, 0.0);
                    }
                    let mut used = 0;
                    for click in clicks {
                        let pick = c.designate(click, true);
                        c.tool_event(ToolEvent::Click(pick), None, Units::Mm);
                        used += 1;
                        if c.document().entities().len() > before.entities().len() {
                            break;
                        }
                    }
                    let what = format!("{tool:?} click {k} on {name}: {:?}", c.doc.notice);
                    // Some placings give the tool itself nothing to make (an
                    // ovoid wider than long): the same without any snapping
                    // says the same, and only that may be said.
                    if c.doc.notice.is_some() {
                        let said = c.doc.notice.clone();
                        let mut free = curves_to_draw_on();
                        free.set_tool(tool);
                        free.tools.text_settings.content = "A".to_owned();
                        for click in &clicks[..used] {
                            let pick = crate::tools::Pick::free(*click);
                            free.tool_event(ToolEvent::Click(pick), None, Units::Mm);
                        }
                        assert!(
                            tool != Tool::ArcTangent && said == free.doc.notice,
                            "{what}"
                        );
                        continue;
                    }
                    if used <= k {
                        continue;
                    }
                    assert!(
                        c.document().entities().len() > before.entities().len(),
                        "{what}"
                    );
                    c.undo();
                    assert_eq!(c.document().entities(), before.entities(), "{what}");
                    checked += 1;
                }
            }
        }
        assert!(checked > 200, "{checked}");
    }

    /// #1000: where a Bézier crosses a line, the point is still tied to the
    /// line; a drop on a Bézier lands there with nothing said.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_bezier_takes_no_join_and_says_nothing() {
        let v = Vec2::new;
        let mut c = curves_to_draw_on();
        let count = |c: &AppState| c.document().constraints().len();
        let before = count(&c);
        c.set_tool(Tool::Point);
        let pick = c.designate(v(5.5538, 0.3), true);
        assert!(
            pick.on_curve.is_some() && pick.on_curve2.is_none(),
            "{pick:?}"
        );
        c.tool_event(ToolEvent::Click(pick), None, Units::Mm);
        assert_eq!((count(&c), &c.doc.notice), (before + 1, &None));
        let at = v(-60.0, 60.0);
        let point = EntityId::new(c.document().next_id());
        assert!(c.apply_reporting(&Command::AddEntity {
            layer: c.active_layer(),
            construction: false,
            style: Default::default(),
            geom: Geom::Point { pos: at },
        }));
        c.rebuild();
        c.set_tool(Tool::Select);
        let onto = v(33.4375, 24.6875);
        snapped_drag(&mut c, point, at, onto);
        assert_eq!((count(&c), &c.doc.notice), (before + 1, &None));
        let landed = c.document().point_pos(point).unwrap();
        assert!(landed.distance(onto) < 0.1, "{landed:?}");
    }

    /// A line, a circle, an arc and a Bézier that crosses the line at the
    /// origin's right, each clear of the others otherwise.
    #[allow(clippy::unwrap_used)]
    fn curves_to_draw_on() -> AppState {
        let v = Vec2::new;
        let mut c = AppState::default();
        c.load(Document::new());
        c.view.display.snap_grid = false;
        test_line(&mut c, v(-60.0, 0.0), v(60.0, 0.0));
        let add = |c: &mut AppState, geom| {
            let id = EntityId::new(c.document().next_id());
            assert!(c.apply_reporting(&Command::AddEntity {
                layer: c.active_layer(),
                construction: false,
                style: Default::default(),
                geom,
            }));
            id
        };
        let point = |c: &mut AppState, pos| add(c, Geom::Point { pos });
        let center = point(&mut c, v(-10.0, -130.0));
        add(
            &mut c,
            Geom::Circle {
                center,
                radius: 30.0,
            },
        );
        let center = point(&mut c, v(100.0, 30.0));
        let start = point(&mut c, v(130.0, 30.0));
        let end = point(&mut c, v(70.0, 30.0));
        add(&mut c, Geom::Arc { center, start, end });
        let start = point(&mut c, v(-20.0, -40.0));
        let start_ctrl = point(&mut c, v(0.0, 0.0));
        let end_ctrl = point(&mut c, v(20.0, 20.0));
        let end = point(&mut c, v(60.0, 40.0));
        add(
            &mut c,
            Geom::Bezier {
                start,
                start_ctrl,
                end_ctrl,
                end,
            },
        );
        c.rebuild();
        c
    }

    /// #647: an end point dragged onto a line snaps onto it and, on release,
    /// stays on it (point-on-curve) in the same undo step as the drag, so it
    /// follows the line when the line moves.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn dragged_end_snaps_onto_a_line_and_stays_on_it() {
        let mut c = AppState::default();
        c.load(Document::new());
        c.view.display.snap_grid = false;
        let (l1, p1, q1) = test_line(&mut c, Vec2::ZERO, Vec2::new(40.0, 0.0));
        let (_, p2, _) = test_line(&mut c, Vec2::new(10.0, 10.0), Vec2::new(20.0, 30.0));
        let steps = c.doc.sketcher.editor().history().steps.len();
        snapped_drag(&mut c, p2, Vec2::new(10.0, 10.0), Vec2::new(15.0, 0.3));
        let pos = |c: &AppState, id| c.document().point_pos(id).unwrap();
        assert!(
            pos(&c, p2).distance(Vec2::new(15.0, 0.0)) < 1e-6,
            "{:?}",
            pos(&c, p2)
        );
        let on = locus_doc::Constraint::PointOnCurve {
            point: p2,
            curve: l1,
        };
        assert!(c.document().constraints().iter().any(|(_, k)| *k == on));
        assert_eq!(
            c.doc.sketcher.editor().history().steps.len(),
            steps + 1,
            "one undo step"
        );
        // The line moves: the joined end goes with it.
        snapped_drag(&mut c, q1, Vec2::new(40.0, 0.0), Vec2::new(40.0, 20.0));
        // (The solver may move the line's other end a little too.)
        let (a, b, p) = (pos(&c, p1), pos(&c, q1), pos(&c, p2));
        let cross = (b - a).x * (p - a).y - (b - a).y * (p - a).x;
        assert!(cross.abs() / b.length() < 1e-6, "on the moved line: {p:?}");
        // One undo puts the end back where it was, unjoined.
        c.undo();
        c.undo();
        assert!(pos(&c, p2).distance(Vec2::new(10.0, 10.0)) < 1e-6);
        assert!(c.document().constraints().is_empty());
    }

    /// #859: every drawing tool lines up on a line's extension, with the
    /// guide, and none designates the line. Snap to grid on, as by default.
    #[test]
    fn no_tool_ties_to_an_extension() {
        use crate::tools::Tool;
        let mut c = AppState::default();
        c.load(Document::new());
        assert!(c.view.display.snap_grid, "the default");
        test_line(&mut c, Vec2::new(10.0, 10.0), Vec2::new(20.0, 10.0));
        let at = Vec2::new(60.0, 10.2);
        let tools = [
            Tool::Point,
            Tool::Line,
            Tool::Circle,
            Tool::ArcThreePoint,
            Tool::ArcCentre,
            Tool::RectCorner,
            Tool::RectCentre,
            Tool::RectThree,
            Tool::Circle2,
            Tool::Circle3,
            Tool::Polygon,
            Tool::PolygonEdge,
            Tool::Star,
            Tool::Ellipse,
            Tool::EllipseEnds,
            Tool::Ovoid,
            Tool::OvoidEnds,
            Tool::Slot,
            Tool::Bezier,
            Tool::Text,
            Tool::Measure,
        ];
        for tool in tools {
            c.set_tool(tool);
            let pick = c.designate(at, true);
            assert!(pick.guide.is_some(), "{tool:?}");
            assert!(pick.pos.distance(Vec2::new(60.0, 10.0)) < 1e-9, "{tool:?}");
            assert_eq!((pick.on_curve, pick.point), (None, None), "{tool:?}");
        }
        // These don't snap onto curves on their first click.
        for tool in [Tool::ArcTangent, Tool::EllipseBox, Tool::OvoidBox] {
            c.set_tool(tool);
            assert_eq!(c.designate(at, true).on_curve, None, "{tool:?}");
        }
    }

    /// #1009: a drawing tool or a point drag looks past a Bézier's control
    /// handle to what is behind it; Measure still reads it.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_control_handle_is_no_snap_point() {
        use crate::scene::Handle;
        use crate::tools::Tool;
        let mut c = AppState::default();
        c.load(Document::new());
        c.view.display.snap_grid = false;
        let v = Vec2::new;
        let point = |c: &mut AppState, pos| {
            let id = EntityId::new(c.document().next_id());
            assert!(c.apply_reporting(&Command::AddEntity {
                layer: c.active_layer(),
                construction: false,
                style: Default::default(),
                geom: Geom::Point { pos },
            }));
            id
        };
        let p =
            [v(-40.0, 0.0), v(0.0, 50.0), v(40.0, 60.0), v(80.0, 0.0)].map(|at| point(&mut c, at));
        let curve = EntityId::new(c.document().next_id());
        assert!(c.apply_reporting(&Command::AddEntity {
            layer: c.active_layer(),
            construction: false,
            style: Default::default(),
            geom: Geom::Bezier {
                start: p[0],
                start_ctrl: p[1],
                end_ctrl: p[2],
                end: p[3],
            },
        }));
        // A line under the first handle, its ends and middle far from it.
        let (line, ..) = test_line(&mut c, v(-70.0, 50.0), v(20.0, 50.0));
        let loose = point(&mut c, v(-60.0, -40.0));
        c.selection.handles = [curve].into();
        c.rebuild();
        let handle = c.doc.scene.items.iter().find(|i| i.id == p[1]).unwrap();
        assert_eq!(handle.handle, Some(Handle::Control), "handles show");

        let at = v(0.2, 50.1);
        for tool in Tool::DRAWING {
            c.set_tool(tool);
            c.selection.handles = [curve].into();
            c.rebuild();
            let pick = c.designate(at, true);
            if tool == Tool::Measure {
                assert_eq!(pick.point, Some(p[1]), "Measure reads it");
            } else {
                assert_eq!(pick.point, None, "{tool:?}");
                let curves = !matches!(tool, Tool::ArcTangent | Tool::EllipseBox | Tool::OvoidBox);
                assert_eq!(pick.on_curve == Some(line), curves, "{tool:?}");
            }
        }
        // A curve's own end still snaps.
        c.set_tool(Tool::Line);
        c.selection.handles = [curve].into();
        c.rebuild();
        assert_eq!(c.designate(v(80.1, 0.1), true).point, Some(p[3]));

        c.set_tool(Tool::Select);
        c.selection.handles = [curve].into();
        c.rebuild();
        snapped_drag(&mut c, loose, v(-60.0, -40.0), at);
        let joined_to_handle = c
            .document()
            .constraints()
            .values()
            .any(|k| format!("{k:?}").contains(&format!("{:?}", p[1])));
        assert!(!joined_to_handle, "the drag joined the handle");
        assert!(c.document().entity(loose).is_some(), "not merged into it");
    }

    /// Regression (#859): a rectangle drawn and dragged beside a fan of short
    /// slanted lines, its corners on their extensions, ties nothing to them
    /// and leaves their layer's curves exactly as they were, so its regions
    /// aren't searched again.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_shape_beside_short_lines_leaves_them_alone() {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::Tool;
        let mut c = AppState::default();
        c.load(Document::new());
        assert!(c.view.display.snap_grid, "the default");
        let home = c.active_layer();
        c.apply_reporting(&Command::AddLayer {
            name: "Fan".into(),
            colour: [1, 2, 3],
            operation: locus_doc::OperationKind::Draw.default_operation(),
        });
        let fan = *c.document().layers().keys().next_back().unwrap();
        c.doc.active_layer = fan;
        // Short lines along rays from the origin, at 10 to 70 degrees.
        let ray = |deg: f64, r: f64| Vec2::new(1.0, 0.0).rotated(deg.to_radians()) * r;
        let mut fan_ids = Vec::new();
        for deg in [10.0, 25.0, 40.0, 55.0, 70.0] {
            let (l, p, q) = test_line(&mut c, ray(deg, 20.0), ray(deg, 26.0));
            fan_ids.extend([l, p, q]);
        }
        c.doc.active_layer = home;
        let fan_curves = |c: &AppState| {
            locus_doc::regions::region_curves(c.document())
                .into_iter()
                .filter(|k| fan_ids.iter().any(|id| id.get() == k.key))
                .map(|k| (k.key, k.shape))
                .collect::<Vec<_>>()
        };
        let before = fan_curves(&c);
        assert_eq!(before.len(), 5);

        c.set_tool(Tool::RectCorner);
        for at in [ray(25.0, 120.0), ray(55.0, 180.0)] {
            let pick = c.designate(at, true);
            assert!(pick.guide.is_some(), "on an extension at {at:?}");
            c.tool_event(ToolEvent::Click(pick), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        let constraints = c.document().constraints().len();
        assert!(constraints > 0, "the rectangle was drawn");

        let corner = c
            .document()
            .entities()
            .iter()
            .filter(|(id, e)| !fan_ids.contains(id) && matches!(e.geom, Geom::Point { .. }))
            .map(|(id, _)| id)
            .next()
            .unwrap();
        for to in [ray(40.0, 100.0), ray(70.0, 150.0), ray(10.0, 130.0)] {
            let from = c.document().point_pos(corner).unwrap();
            assert!(c.drag_snap(to, true).distance(to) < 1.0, "lines up");
            snapped_drag(&mut c, corner, from, to);
        }
        assert_eq!(c.document().constraints().len(), constraints, "no joins");
        assert!(
            c.document()
                .constraints()
                .iter()
                .all(|(_, k)| k.references().iter().all(|r| !fan_ids.contains(r)))
        );
        assert_eq!(fan_curves(&c), before, "the fan did not move");
    }

    /// #647 with #859 and Snap to grid on: letting go still joins to a
    /// point, to a curve and to a midpoint.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn release_still_joins_with_snap_to_grid_on() {
        use locus_doc::Constraint;
        let mut c = AppState::default();
        c.load(Document::new());
        assert!(c.view.display.snap_grid, "the default");
        let (line, _, end) = test_line(&mut c, Vec2::ZERO, Vec2::new(100.0, 0.0));
        let (_, p, _) = test_line(&mut c, Vec2::new(10.0, 40.0), Vec2::new(20.0, 60.0));
        let has = |c: &AppState, want: Constraint| {
            c.document().constraints().iter().any(|(_, k)| *k == want)
        };
        let drag = |c: &mut AppState, to: Vec2| {
            let from = c.document().point_pos(p).unwrap();
            snapped_drag(c, p, from, to);
        };
        drag(&mut c, Vec2::new(23.0, 0.3));
        assert!(has(
            &c,
            Constraint::PointOnCurve {
                point: p,
                curve: line
            }
        ));
        c.undo();
        drag(&mut c, Vec2::new(50.3, 0.3));
        assert!(has(&c, Constraint::Midpoint { point: p, line }));
        c.undo();
        drag(&mut c, Vec2::new(99.8, 0.2));
        assert!(
            has(&c, Constraint::Coincident { a: p, b: end })
                || has(&c, Constraint::Coincident { a: end, b: p })
        );
    }

    /// #647: with Snap to curves off the end lands where it was let go,
    /// unjoined; onto a point it joins with a coincident.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn dragged_end_joins_points_and_obeys_snap_to_curves() {
        let mut c = AppState::default();
        c.load(Document::new());
        c.view.display.snap_grid = false;
        c.view.display.snap_curves = false;
        let (_, _, q1) = test_line(&mut c, Vec2::ZERO, Vec2::new(40.0, 0.0));
        let (_, p2, _) = test_line(&mut c, Vec2::new(10.0, 10.0), Vec2::new(20.0, 30.0));
        let pos = |c: &AppState, id| c.document().point_pos(id).unwrap();
        snapped_drag(&mut c, p2, Vec2::new(10.0, 10.0), Vec2::new(15.0, 0.3));
        assert!(pos(&c, p2).distance(Vec2::new(15.0, 0.3)) < 1e-6);
        assert!(c.document().constraints().is_empty(), "no join");
        // Points still snap: onto the first line's end.
        snapped_drag(&mut c, p2, Vec2::new(15.0, 0.3), Vec2::new(39.8, 0.2));
        assert!(pos(&c, p2).distance(Vec2::new(40.0, 0.0)) < 1e-6);
        let joined = locus_doc::Constraint::Coincident { a: p2, b: q1 };
        let swapped = locus_doc::Constraint::Coincident { a: q1, b: p2 };
        assert!(
            c.document()
                .constraints()
                .iter()
                .any(|(_, k)| *k == joined || *k == swapped)
        );
    }

    /// #1022: a new drawing starts with nothing of the old one picked: no
    /// layer in the Browser, no placed pivot, no tool's picks.
    #[test]
    fn a_replaced_drawing_keeps_nothing_picked_in_the_old_one() {
        let mut c = AppState::default();
        let old = EntityId::new(7);
        let layer = locus_doc::Document::default_layer();
        let at = locus_geom::Vec2::new(3.0, 4.0);
        c.view.browser_layer = Some(layer);
        c.view.point_walk = vec![old];
        c.tools.transform.pivot = Some(at);
        c.tools.transform.dx = 5.0;
        c.tools.mirror.axis = Some(old);
        c.tools.calibrate.layer = Some(layer);
        c.tools.calibrate.a = Some(at);
        c.tools.calibrate.b = Some(at);
        c.tools.path_text.text = Some(old);
        c.tools.path_pattern.curves = vec![old];
        c.tools.corner_pick = Some((old, old));
        c.tools.corner_edit = Some(old);
        c.tools.text_dialog = Some(old);
        c.load(Document::new());
        assert_eq!(c.view.browser_layer, None, "layer");
        assert!(c.view.point_walk.is_empty(), "walk");
        assert_eq!(c.tools.transform.pivot, None, "pivot");
        assert_eq!(c.tools.transform.dx, 0.0, "move");
        assert_eq!(c.tools.mirror.axis, None, "mirror");
        assert_eq!(c.tools.calibrate.layer, None, "calibrate layer");
        assert_eq!(
            c.tools.calibrate.a.or(c.tools.calibrate.b),
            None,
            "calibrate"
        );
        assert_eq!(c.tools.path_text.text, None, "text on path");
        assert!(c.tools.path_pattern.curves.is_empty(), "path pattern");
        assert_eq!(c.tools.corner_pick, None, "corner pick");
        assert_eq!(c.tools.corner_edit, None, "corner edit");
        assert_eq!(c.tools.text_dialog, None, "text dialog");
    }

    #[test]
    fn undo_keeps_the_picked_layer() {
        let mut c = AppState::default();
        c.load(Document::new());
        let layer = locus_doc::Document::default_layer();
        c.apply_reporting(&Command::AddEntity {
            layer,
            construction: false,
            style: Default::default(),
            geom: locus_doc::Geom::Point {
                pos: locus_geom::Vec2::ZERO,
            },
        });
        c.view.browser_layer = Some(layer);
        c.undo();
        assert_eq!(c.view.browser_layer, Some(layer));
    }
}

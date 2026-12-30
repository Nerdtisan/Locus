// SPDX-License-Identifier: AGPL-3.0-or-later

//! The document and the constraint solver together (SPEC §3, §5, §10, §11;
//! ADR 0007; #105).
//!
//! `locus-solver` knows nothing about documents. This module lowers a
//! [`Document`] into a [`locus_solver::Sketch`] (keys are the document's own
//! IDs), runs the solver, and maps the results back. [`Sketcher`] is the
//! front end every client uses: an [`Editor`] plus one cached solver.
//!
//! - Every command is applied and solved as **one** undo step: the solver's
//!   moves are recorded with the command, so undo restores the geometry
//!   exactly (§11).
//! - A driving constraint that would conflict with, or be implied by, the
//!   existing ones is refused before anything changes, naming the
//!   constraints involved (§5 Solver UX).
//! - A command the solver can't satisfy is rolled back. Driven (reference)
//!   dimensions get their measured values written back.

use crate::boolean::BooleanError;
use crate::command::{Applied, Command, Editor, Solution, SolvePhase};
use crate::constraint::{Constraint, G1Other, g1_joint};
use crate::document::Document;
use crate::entity::{EntityKind, Geom};
use crate::error::DocError;
use crate::ids::BooleanId;
use crate::ids::{ConstraintId, EntityId, LayerId, MAX_ID};
use locus_geom::Vec2;
use locus_solver::{self as ls, Check, Solver as _};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

pub use locus_solver::Status;

/// Constraints that depend on each other, in document terms.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConstraintGroup {
    pub constraints: Vec<ConstraintId>,
    /// The points and curves those constraints touch.
    pub entities: Vec<EntityId>,
}

/// The effect locking a layer would have on constraints from other layers
/// (SPEC §4 rule 3). Structured so a UI can warn and list them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LockReport {
    /// Constraints that could no longer hold together once the layer is
    /// fixed. [`Sketcher::apply`] refuses the lock while any exist
    /// ([`DocError::Conflict`]).
    pub conflicts: Vec<ConstraintGroup>,
    /// Constraints the locked geometry makes redundant (over-constrained but
    /// consistent). The lock is allowed; the user is warned.
    pub redundant: Vec<ConstraintGroup>,
}

/// The sketch's solve status after the last change (§5 Solver UX).
#[derive(Debug, Clone, PartialEq)]
pub struct SolveState {
    /// Whether every driving constraint is satisfied.
    pub converged: bool,
    /// Remaining degrees of freedom of the whole sketch.
    pub dof: usize,
    pub status: Status,
    /// Points and curves that can no longer move (drawn in the
    /// fully-constrained colour).
    pub fully_constrained: BTreeSet<EntityId>,
    pub redundant: Vec<ConstraintGroup>,
    pub conflicts: Vec<ConstraintGroup>,
}

impl SolveState {
    fn unknown() -> Self {
        Self {
            converged: false,
            dof: 0,
            status: Status::UnderConstrained,
            fully_constrained: BTreeSet::new(),
            redundant: Vec::new(),
            conflicts: Vec::new(),
        }
    }
}

/// What one drag frame achieved (#71).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DragFrame {
    /// The dragged point reached the cursor. False when the constraints stop
    /// it (a fully constrained point doesn't move, §5): it then sits as near
    /// as they allow.
    pub at_target: bool,
    /// Every driving constraint held. When false the frame was **not**
    /// applied and the geometry is as it was after the last good frame.
    pub converged: bool,
    /// The points that moved and circles whose radius changed this frame,
    /// for a display that only remakes what did (#732).
    pub moved: Vec<EntityId>,
}

/// A drag in progress: the cached solver input stays warm between frames, and
/// the state at the start is kept for undo and cancel.
#[derive(Debug)]
struct Drag {
    low: Lowered,
    point: ls::PointId,
    start: Solution,
}

/// An [`Editor`] that keeps the sketch solved. The way clients change a
/// document once solving matters.
#[derive(Debug)]
pub struct Sketcher {
    editor: Editor,
    // One solver per document: it caches factorisations between solves.
    solver: ls::LmSolver,
    state: SolveState,
    drag: Option<Drag>,
    /// The regions and what hangs on them (§6.3, #121), worked out with the
    /// solve state, or left empty by [`Self::apply_deferred`] until
    /// something asks, when the default readers work them out then (#795).
    derived: std::sync::OnceLock<Derived>,
    /// What [`Self::derived`] was before a deferred edit: a picture that
    /// is nearly right, for painting only ([`Self::regions_maybe_stale`]).
    old: Option<Derived>,
    /// How many times the regions were worked out: a test of what is
    /// deferred counts it ([`Self::region_detections`]).
    detections: std::sync::atomic::AtomicU64,
    /// Where the outlines that booleans follow are (#708).
    places: crate::follow::Places,
    /// The followed outlines as of the last refresh.
    outlines: crate::follow::Outlines,
    /// Region work kept between refreshes: Béziers' arcs (#505) and
    /// unchanged layers' regions (#512).
    pieces: std::sync::Mutex<crate::regions::RegionCache>,
}

/// The regions of a document and what is worked out from them.
#[derive(Debug, Default)]
pub struct Derived {
    pub(crate) regions: Vec<locus_region::Region>,
    /// Each region's fill, by [`crate::region_fill::resolve`] (#457).
    pub(crate) fills: Vec<Option<crate::region_fill::RegionFill>>,
    /// What knockouts leave of each filled region (#459).
    pub(crate) knocked: Vec<Option<locus_region::Area>>,
    /// What cut-out letters leave of each region (#564).
    pub(crate) cut: Vec<Option<locus_region::Area>>,
    /// [`crate::regions::paint_order`] of the regions.
    pub(crate) order: Vec<usize>,
    pub(crate) results: BTreeMap<BooleanId, Result<locus_region::Area, BooleanError>>,
    /// [`crate::boolean::replaced`] of these regions: thrown away with them,
    /// so it can't outlive the drawing it was made from.
    pub(crate) replaced: std::sync::Arc<crate::boolean::Replaced>,
}

impl Derived {
    /// The regions.
    #[must_use]
    pub fn regions(&self) -> &[locus_region::Region] {
        self.regions.as_slice()
    }

    /// Each region's fill, in the order of [`Self::regions`].
    #[must_use]
    pub fn region_fills(&self) -> &[Option<crate::region_fill::RegionFill>] {
        self.fills.as_slice()
    }

    /// The order to paint the regions in.
    #[must_use]
    pub fn paint_order(&self) -> &[usize] {
        &self.order
    }

    /// What is left to paint of each region after knockouts.
    #[must_use]
    pub fn knocked_out(&self) -> &[Option<locus_region::Area>] {
        self.knocked.as_slice()
    }

    /// Every boolean recipe's result.
    #[must_use]
    pub fn boolean_results(
        &self,
    ) -> &BTreeMap<BooleanId, Result<locus_region::Area, BooleanError>> {
        &self.results
    }
}

/// The offsets of joined shapes (#939), in timeline order.
fn joined_offsets(doc: &Document) -> impl Iterator<Item = (crate::ids::RecipeId, BooleanId)> + '_ {
    doc.recipe_order()
        .into_iter()
        .filter_map(|id| match doc.recipe(id)?.kind {
            crate::recipe::RecipeKind::Offset { of, .. } => Some((id, of?)),
            _ => None,
        })
}

impl Sketcher {
    /// Wrap a document and solve it once. The result is written back without
    /// an undo step. If it can't be solved (e.g. a file that was saved
    /// over-constrained), the stored positions are kept and [`Self::state`]
    /// says so (§10: files degrade gracefully).
    #[must_use]
    pub fn new(doc: Document) -> Self {
        let mut s = Self::solved(doc);
        s.refresh();
        s
    }

    /// [`Self::new`] for a drawing just read, starting from the area search
    /// reading it made (#1041). A layer whose curves solving has changed is
    /// searched again, as any changed layer is.
    #[must_use]
    pub fn open(loaded: crate::file::Loaded) -> Self {
        let mut s = Self::solved(loaded.document);
        let handed = loaded.search.is_some();
        if let Some(search) = loaded.search {
            *s.pieces
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = search;
        }
        s.refresh();
        // Debug builds hold what was handed on to a fresh search (ADR 0025).
        if cfg!(debug_assertions) && handed && s.editor.document().entities().len() <= 40_000 {
            s.check_regions(&crate::regions::regions(s.editor.document()));
        }
        s
    }

    /// [`Self::new`] for a scratch copy that is only asked where things end
    /// up (planning a move, #818): solved, with the solve state, but the
    /// regions are left until something asks for them. Detecting them first
    /// cost seconds on a traced drawing (a cold arc cache and a full
    /// detection) and nothing read them.
    #[must_use]
    pub(crate) fn planning(doc: Document) -> Self {
        let mut s = Self::solved(doc);
        s.refresh_state();
        s
    }

    fn solved(doc: Document) -> Self {
        let mut s = Self {
            editor: Editor::new(doc),
            solver: ls::LmSolver::new(),
            state: SolveState::unknown(),
            drag: None,
            derived: std::sync::OnceLock::new(),
            old: None,
            detections: std::sync::atomic::AtomicU64::new(0),
            places: crate::follow::Places::new(),
            outlines: crate::follow::Outlines::default(),
            pieces: std::sync::Mutex::new(crate::regions::RegionCache::keeping()),
        };
        if let Ok(sol) = solve(&mut s.solver, s.editor.document()) {
            // Can only fail on a solver bug (non-finite output); the stored
            // positions are then kept, which is the safe fallback.
            let _ = s.editor.apply_solution_unrecorded(&sol);
        }
        if let Ok(Some(sol)) = solve_late(&mut s.solver, s.editor.document()) {
            let _ = s.editor.apply_solution_unrecorded(&sol);
        }
        s
    }

    #[must_use]
    pub fn document(&self) -> &Document {
        self.editor.document()
    }

    /// [`Editor::revision`].
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.editor.revision()
    }

    /// The editor, for history queries (undo/redo labels).
    #[must_use]
    pub fn editor(&self) -> &Editor {
        &self.editor
    }

    #[must_use]
    pub fn into_document(self) -> Document {
        self.editor.into_document()
    }

    #[must_use]
    pub fn state(&self) -> &SolveState {
        &self.state
    }

    /// Apply a command and re-solve, as one undo step.
    ///
    /// # Errors
    /// [`DocError::Conflict`] / [`DocError::Redundant`] when a driving
    /// constraint can't be added (or a dimension made driving);
    /// [`DocError::Unsolvable`] when the solver can't satisfy the result;
    /// otherwise whatever validation rejected. In every case the document and
    /// the history are unchanged.
    pub fn apply(&mut self, cmd: &Command) -> Result<Applied, DocError> {
        let out = self.apply_unrefreshed(cmd)?;
        self.refresh_carrying();
        Ok(out)
    }

    /// [`Self::apply`] without bringing what is derived up to date, which
    /// the caller must do with [`Self::refresh_carrying`].
    fn apply_unrefreshed(&mut self, cmd: &Command) -> Result<Applied, DocError> {
        self.not_dragging()?;
        // Regions a deferred edit left are worked out before this one
        // changes the document under them (#795).
        self.settle_regions();
        let cmd = &*self.fill_whole_shapes(cmd);
        self.precheck(cmd)?;
        // A sketch that is already unsolvable (e.g. loaded that way) must
        // still accept edits, or the user could never repair it: keep stored
        // positions instead of refusing.
        let strict = self.state.converged;
        // The command may search for regions: lend it the ones held, and
        // take them back however it ends (#865).
        let held = self
            .pieces
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.editor.lend_regions(held);
        let solver = &mut self.solver;
        let out = self.editor.apply_solved(cmd, |doc, phase| {
            let r = match phase {
                SolvePhase::Main => solve(solver, doc).map(Some),
                SolvePhase::Late => solve_late(solver, doc),
            };
            match r {
                Ok(sol) => Ok(sol),
                Err(e) if strict => Err(e),
                Err(_) => Ok(None),
            }
        });
        let held = self
            .pieces
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.editor.lend_regions(held);
        out
    }

    /// `cmd` with each region fill in it given to the whole of the piece
    /// ([`crate::pieces`], #870).
    fn fill_whole_shapes<'a>(&self, cmd: &'a Command) -> Cow<'a, Command> {
        let doc = self.editor.document();
        if !fills_regions(cmd) || doc.booleans().values().all(|b| b.result.is_none()) {
            return Cow::Borrowed(cmd);
        }
        Cow::Owned(widened(doc, &self.replaced().pieces, cmd))
    }

    /// Set (or clear) what re-runs modifier plugins when their sources
    /// change (SPEC §15.2, #184).
    pub fn set_plugin_runner(
        &mut self,
        runner: Option<std::sync::Arc<dyn crate::generated::PluginRunner>>,
    ) {
        self.editor.set_plugin_runner(runner);
    }

    /// Undo the last step. Positions come back exactly from the history, so
    /// no solve is needed.
    ///
    /// # Errors
    /// [`DocError::NothingToDo`] when there is nothing to undo.
    pub fn undo(&mut self) -> Result<String, DocError> {
        self.not_dragging()?;
        let label = self.editor.undo()?;
        self.refresh();
        Ok(label)
    }

    /// [`Editor::take_back`], re-solved.
    ///
    /// # Errors
    /// [`DocError::NothingToDo`] when there is nothing to undo; refused
    /// mid-drag.
    pub fn take_back(&mut self) -> Result<(), DocError> {
        self.not_dragging()?;
        self.editor.take_back()?;
        self.refresh();
        Ok(())
    }

    /// Redo the last undone step.
    ///
    /// # Errors
    /// [`DocError::NothingToDo`] when there is nothing to redo.
    pub fn redo(&mut self) -> Result<String, DocError> {
        self.not_dragging()?;
        let label = self.editor.redo()?;
        self.refresh();
        Ok(label)
    }

    /// Jump to step `step` of the history (#446): every undo or redo in
    /// between as one batch, then one refresh. Returns the steps moved.
    ///
    /// # Errors
    /// [`DocError::NothingToDo`] past the newest step; refused mid-drag.
    pub fn go_to(&mut self, step: usize) -> Result<usize, DocError> {
        self.not_dragging()?;
        let moved = self.editor.go_to(step)?;
        if moved > 0 {
            self.refresh();
        }
        Ok(moved)
    }

    /// Applies a command without solving or recording a solve: for scratch
    /// copies that only probe constraints ([`Self::precheck`]).
    pub(crate) fn apply_unsolved(&mut self, cmd: &Command) -> Result<Applied, DocError> {
        self.editor.apply(cmd)
    }

    fn not_dragging(&self) -> Result<(), DocError> {
        if self.drag.is_some() {
            Err(DocError::Invalid("a drag is in progress".to_owned()))
        } else {
            Ok(())
        }
    }

    // ── Dragging (§3, §5, #71) ───────────────────────────────────────────

    /// Whether a drag is in progress.
    #[must_use]
    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Start dragging a point. Frames ([`Self::drag_to`]) move the geometry
    /// without recording history; [`Self::end_drag`] records the whole drag
    /// as one undo step and [`Self::cancel_drag`] puts everything back.
    /// While dragging, [`Self::apply`], [`Self::undo`] and [`Self::redo`]
    /// are refused, and [`Self::state`] describes the sketch as it was
    /// before the drag.
    ///
    /// # Errors
    /// [`DocError::UnknownEntity`] / [`DocError::WrongKind`] when `point`
    /// isn't a point; [`DocError::Invalid`] when a drag is already running.
    pub fn begin_drag(&mut self, point: EntityId) -> Result<(), DocError> {
        self.not_dragging()?;
        self.settle_regions();
        let doc = self.editor.document();
        doc.check_not_driven(point)?;
        match doc.entity(point).map(|e| e.geom.kind()) {
            None => return Err(DocError::UnknownEntity(point)),
            Some(EntityKind::Point) => {}
            Some(found) => {
                return Err(DocError::WrongKind {
                    what: "drag",
                    entity: point,
                    expected: "point",
                    found,
                });
            }
        }
        let low = lower(doc)?;
        let pid = low.point(point)?;
        self.drag = Some(Drag {
            start: Solution::capture(doc),
            low,
            point: pid,
        });
        Ok(())
    }

    /// Start dragging `point` with `followers` carried rigidly along (#411):
    /// for the drag only, each follower keeps its offset from `point`
    /// (signed horizontal and vertical distances in the solver's copy of
    /// the sketch; the document is untouched). Text is dragged this way by
    /// its anchor with its direction point, so it translates and never turns
    /// round. A follower held elsewhere by constraints holds the drag too.
    ///
    /// # Errors
    /// As [`Self::begin_drag`], and [`DocError::UnknownEntity`] for a
    /// follower that isn't a point.
    pub fn begin_drag_with(
        &mut self,
        point: EntityId,
        followers: &[EntityId],
    ) -> Result<(), DocError> {
        // Check the followers first, so a bad one leaves no drag running.
        {
            let doc = self.editor.document();
            for f in followers {
                if doc.point_pos(*f).is_none() {
                    return Err(DocError::UnknownEntity(*f));
                }
            }
        }
        self.begin_drag(point)?;
        let Some(drag) = self.drag.as_mut() else {
            return Ok(());
        };
        let lead = drag.point;
        let at = |pid: ls::PointId, sk: &ls::Sketch| sk.points[pid.0 as usize].at;
        for f in followers {
            let fid = drag.low.point(*f)?;
            if fid == lead {
                continue;
            }
            let d = at(fid, &drag.low.sketch) - at(lead, &drag.low.sketch);
            drag.low
                .sketch
                .constrain(ls::ConstraintKind::HorizontalDistance {
                    p: lead,
                    q: fid,
                    d: d.x,
                });
            drag.low
                .sketch
                .constrain(ls::ConstraintKind::VerticalDistance {
                    p: lead,
                    q: fid,
                    d: d.y,
                });
        }
        Ok(())
    }

    /// One drag frame: pull the point towards `to`, re-solving from the
    /// previous frame with everything else kept as still as the constraints
    /// allow (§3). Nothing is recorded.
    ///
    /// # Errors
    /// [`DocError::Invalid`] when no drag is running or `to` isn't finite.
    pub fn drag_to(&mut self, to: Vec2) -> Result<DragFrame, DocError> {
        let Some(drag) = self.drag.as_mut() else {
            return Err(DocError::Invalid("no drag in progress".to_owned()));
        };
        let report = self
            .solver
            .drag(&mut drag.low.sketch, drag.point, to)
            .map_err(solver_err)?;
        let frame = DragFrame {
            at_target: report.at_target,
            converged: report.converged,
            moved: Vec::new(),
        };
        if !report.converged {
            return Ok(frame);
        }
        let sol = Solution {
            points: drag
                .low
                .points
                .iter()
                .zip(&drag.low.sketch.points)
                .map(|(id, p)| (*id, p.at))
                .collect(),
            radii: radii(&drag.low),
            driven: edge_driven(self.editor.document(), &report.driven),
        };
        let moved = self.editor.apply_solution_unrecorded(&sol)?;
        Ok(DragFrame { moved, ..frame })
    }

    /// Finish the drag: everything it changed becomes **one** undo step, so
    /// undo restores the pre-drag geometry exactly. Does nothing if the
    /// geometry didn't move.
    ///
    /// # Errors
    /// [`DocError::Invalid`] when no drag is running.
    pub fn end_drag(&mut self) -> Result<(), DocError> {
        self.record_drag()?;
        self.refresh_carrying();
        Ok(())
    }

    /// The history half of [`Self::end_drag`]; what is derived is left as it
    /// was before the drag.
    fn record_drag(&mut self) -> Result<(), DocError> {
        let drag = self
            .drag
            .take()
            .ok_or_else(|| DocError::Invalid("no drag in progress".to_owned()))?;
        self.editor.commit_from("Drag", &drag.start)?;
        // Offsets follow the dragged geometry in the same undo step (#164),
        // then constraints onto pattern instances are solved (ADR 0015).
        self.editor.regenerate_into_last()?;
        let solver = &mut self.solver;
        self.editor.late_into_last(|doc| solve_late(solver, doc))?;
        self.editor.keep_empty_in_last();
        Ok(())
    }

    /// Finish the drag and apply `join` (the constraints that hold the
    /// dragged point where it was let go, #647), together as **one** undo
    /// step labelled as the drag. If `join` is refused, the drag stays
    /// recorded on its own and the error is returned.
    ///
    /// # Errors
    /// As [`Self::end_drag`], or whatever validation rejected `join`.
    pub fn end_drag_and_apply(&mut self, join: &Command) -> Result<(), DocError> {
        let before = self.editor.undo_depth();
        self.record_drag()?;
        let dragged = self.editor.undo_depth() > before;
        // What is derived is brought up to date once, for the drag and the
        // join together: each pass searches for regions, twice where a
        // joined shape has an offset (#939). Fills and sources are carried
        // over the one step they become.
        let joined = self.apply_unrefreshed(join);
        if joined.is_ok() && dragged {
            self.editor.merge_last_two();
        }
        self.refresh_carrying();
        joined.map(|_| ())
    }

    /// Abandon the drag (Esc): the geometry goes back to the start, exactly.
    pub fn cancel_drag(&mut self) {
        if let Some(drag) = self.drag.take() {
            // Restoring values that were valid a moment ago can't fail; if it
            // somehow did, the next solve re-derives the geometry anyway.
            let _ = self.editor.apply_solution_unrecorded(&drag.start);
        }
    }

    /// What locking `layer` would do to the constraints that reach into it
    /// (SPEC §4 rule 3): its geometry becomes fixed, so a constraint on
    /// geometry that stays free may stop holding (`conflicts`) or stop
    /// restricting anything (`redundant`). Only constraints touching at
    /// least one entity on a layer that stays unlocked are listed, and only
    /// groups the lock itself causes. Nothing is changed.
    ///
    /// # Errors
    /// [`DocError::UnknownLayer`], or a solver-input error.
    pub fn check_lock(&mut self, layer: LayerId) -> Result<LockReport, DocError> {
        let doc = self.editor.document();
        if doc.layer(layer).is_none() {
            return Err(DocError::UnknownLayer(layer));
        }
        let low = lower_locking(doc, Some(layer))?;
        let a = self.solver.analyse(&low.sketch).map_err(solver_err)?;
        let stays_free = |id: &ConstraintId| {
            doc.constraint(*id).is_some_and(|c| {
                c.references().iter().any(|e| {
                    doc.entity(*e).is_some_and(|e| {
                        e.layer != layer && !doc.layer(e.layer).is_some_and(|l| l.locked)
                    })
                })
            })
        };
        let groups = |sets: &[ls::ConstraintSet]| -> Vec<ConstraintGroup> {
            sets.iter()
                .filter(|s| has_lock(s))
                .map(|s| ConstraintGroup {
                    constraints: s
                        .constraints
                        .iter()
                        .filter_map(|k| doc_constraint(*k))
                        .filter(|id| stays_free(id))
                        .collect(),
                    entities: entities(s),
                })
                .filter(|g| !g.constraints.is_empty())
                .collect()
        };
        Ok(LockReport {
            conflicts: groups(&a.conflicts),
            redundant: groups(&a.redundant),
        })
    }

    /// Refuse a driving constraint that can't add a real restriction, before
    /// anything changes. Only single commands are pre-checked; a compound is
    /// guarded by the solve that follows it.
    pub(crate) fn precheck(&mut self, cmd: &Command) -> Result<(), DocError> {
        // A dimension entered as an expression is checked as the plain
        // dimension it will become.
        if let Command::AddDimensionExpr { constraint, expr } = cmd {
            let doc = self.editor.document();
            let v = crate::expr::evaluate(expr, doc.parameters())?;
            let mut c = constraint.clone();
            let value = crate::params::dimension_value(&c, v);
            if let Some(d) = c.dimension_mut() {
                d.value = value;
                d.driven = false;
            }
            return self.precheck(&Command::AddConstraint { constraint: c });
        }
        if let Command::SetLayerLocked { id, locked: true } = cmd {
            let report = self.check_lock(*id)?;
            if report.conflicts.is_empty() {
                return Ok(());
            }
            let mut constraints = Vec::new();
            let mut entities = Vec::new();
            for g in &report.conflicts {
                constraints.extend(&g.constraints);
                entities.extend(&g.entities);
            }
            constraints.sort_unstable();
            constraints.dedup();
            entities.sort_unstable();
            entities.dedup();
            return Err(DocError::Conflict {
                constraints,
                entities,
            });
        }
        let doc = self.editor.document();
        let check = match cmd {
            Command::AddConstraint { constraint } => {
                if constraint.dimension().is_some_and(|d| d.driven) {
                    return Ok(());
                }
                constraint.validate(doc)?;
                // Constraints onto pattern instances are checked by the
                // second solve phase, not here (ADR 0015).
                let inst = doc.pattern_instances();
                if constraint.references().iter().any(|e| inst.contains(e)) {
                    return Ok(());
                }
                let low = lower(doc)?;
                let kind = low.constraint_kind(doc, constraint)?;
                // `next_id` is not yet allocated, so it can't clash with a key.
                let probe = ls::Constraint {
                    key: ls::Key(doc.next_id()),
                    kind,
                    driven: false,
                };
                self.solver
                    .check_add(&low.sketch, probe)
                    .map_err(solver_err)?
            }
            Command::SetDriven { id, driven: false } => {
                let c = doc
                    .constraint(*id)
                    .ok_or(DocError::UnknownConstraint(*id))?;
                if !c.dimension().is_some_and(|d| d.driven) {
                    return Ok(());
                }
                let inst = doc.pattern_instances();
                if c.references().iter().any(|e| inst.contains(e)) {
                    return Ok(());
                }
                let low = lower(doc)?;
                let idx = low
                    .constraints
                    .iter()
                    .position(|c| c == id)
                    .ok_or(DocError::UnknownConstraint(*id))?;
                let sid = ls::ConstraintId(u32::try_from(idx).map_err(|_| too_big())?);
                self.solver
                    .check_driving(&low.sketch, sid)
                    .map_err(solver_err)?
            }
            _ => return Ok(()),
        };
        match check {
            Check::Ok => Ok(()),
            Check::Conflict(set) => Err(DocError::Conflict {
                constraints: existing(&set),
                entities: entities(&set),
            }),
            Check::Redundant(set) => Err(DocError::Redundant {
                constraints: existing(&set),
                entities: entities(&set),
            }),
        }
    }

    /// [`Self::refresh`] after an edit, then find boolean sources the edit
    /// lost (#645): the regions before it are the ones this held, so a
    /// source that was a region then and isn't now moves to the regions in
    /// its place, in the edit's undo step.
    fn refresh_carrying(&mut self) {
        // What was before the edit (nothing, if it was never worked out:
        // an edit settles first, so only a deferred one leaves none).
        let (before, was_replaced) = self
            .derived
            .take()
            .map(|d| (d.regions, d.replaced))
            .unwrap_or_default();
        let places = self.places.clone();
        self.refresh();
        // The offset of a joined shape is made from the regions, so it is
        // written after they are found, and then what its new curves cross
        // is found again (#939). Each round settles at least one level of
        // offsets of shapes made from offsets, and one more lets a shape
        // that moved onto its old offset find itself again.
        let joined = joined_offsets(self.editor.document()).count();
        let mut curves = self.carry_sources(&before, &places, 0);
        for _ in 0..joined.saturating_mul(2) {
            let mark = self.editor.step_mark();
            if !self.follow_joined() {
                break;
            }
            // Fills and sources are already where the edit left them, so this
            // round carries them across the offset's new curves alone: taken
            // from before the edit again, a pair of faces would swap back.
            let carried = self.derived.take().map(|d| d.regions).unwrap_or_default();
            let places = self.places.clone();
            self.refresh_shapes();
            curves.extend(self.carry_sources(&carried, &places, mark));
        }
        self.keep_shape_colours((&before, &was_replaced), &curves);
    }

    /// Writes each offset of a joined shape from the shape as it is now,
    /// into the edit's undo step. True when a curve changed.
    fn follow_joined(&mut self) -> bool {
        let doc = self.editor.document();
        if joined_offsets(doc).next().is_none() {
            return false;
        }
        let d = self.fresh();
        let shapes = joined_offsets(self.editor.document())
            .map(|(rid, of)| {
                let doc = self.editor.document();
                let shape = match d.results.get(&of) {
                    Some(Ok(area)) => {
                        let layer = d
                            .regions
                            .iter()
                            .find(|r| crate::boolean::result_of(doc, &r.key) == Some(of))
                            .map_or_else(Document::default_layer, |r| {
                                crate::regions::layer_of(doc, r)
                                    .unwrap_or_else(Document::default_layer)
                            });
                        Ok((area.clone(), layer))
                    }
                    Some(Err(e)) => Err(e.to_string()),
                    None => Err("the joined shape is gone".to_owned()),
                };
                (rid, shape)
            })
            .collect();
        self.editor.joined_into_last(shapes)
    }

    /// Fills and boolean sources moved to where the step left them since
    /// `mark`, when the faces were `before`. Returns the curves changed.
    fn carry_sources(
        &mut self,
        before: &[locus_region::Region],
        places: &crate::follow::Places,
        mark: usize,
    ) -> std::collections::BTreeSet<u64> {
        let edited = self.editor.step_entities_since(mark);
        let curves = crate::faces::changed_curves(self.editor.document(), &edited);
        // Faces that share their curves keep their fills and sources when
        // their numbers change (#868).
        if !curves.is_empty() {
            let kept = crate::faces::carry(
                self.editor.document(),
                || self.editor.before_since(mark),
                before,
                self.fresh().regions(),
                &curves,
            );
            if !kept.fills.is_empty() || !kept.booleans.is_empty() {
                self.editor.fills_into_last(kept.fills);
                self.editor.carry_into_last(kept.booleans);
                self.refresh_shapes();
            }
        }
        if self.editor.document().booleans().is_empty() {
            return curves;
        }
        let doc = self.editor.document();
        let mut moves = crate::boolean::carry(doc, self.fresh().regions(), |k| {
            let r = before.get(before.binary_search_by(|r| r.key.cmp(k)).ok()?)?;
            Some((vec![r.clone()], crate::regions::layer_of(doc, r)))
        });
        moves.extend(crate::follow::update(
            doc,
            self.fresh().regions(),
            &self.outlines,
            places,
        ));
        let mut moved = !moves.is_empty();
        if moved {
            self.editor.carry_into_last(moves);
        }
        // Sources picked, not followed, come from the picks, whatever has
        // been drawn since (#868). The faces don't depend on which of them
        // are sources, so the two moves share one search (#883).
        if !curves.is_empty() {
            let moves =
                crate::faces::from_picks(self.editor.document(), self.fresh().regions(), &curves);
            if !moves.is_empty() {
                self.editor.carry_into_last(moves);
                moved = true;
            }
        }
        if moved {
            self.refresh_shapes();
        }
        // With the sources found, the results' pieces are final: their
        // fills follow them (#602).
        let fills = crate::region_fill::carry_results(
            self.editor.document(),
            before,
            self.fresh().regions(),
        );
        if !fills.is_empty() {
            self.editor.fills_into_last(fills);
            self.refresh_shapes();
        }
        curves
    }

    /// Moved shapes keep their colours, whichever lines cross them now
    /// (#886, [`crate::moved`]).
    fn keep_shape_colours(
        &mut self,
        before: (&[locus_region::Region], &crate::boolean::Replaced),
        curves: &std::collections::BTreeSet<u64>,
    ) {
        if curves.is_empty() || self.editor.document().region_fills().is_empty() {
            return;
        }
        // Held aside while the drawing is stepped back and forth to be read.
        self.fresh();
        let Some(now) = self.derived.take() else {
            return;
        };
        let kept = crate::moved::carry(
            &mut self.editor,
            before,
            (&now.regions, &now.replaced),
            curves,
        );
        let _ = self.derived.set(now);
        if !kept.is_empty() {
            self.editor.fills_into_last(kept);
            self.refresh_fills();
        }
    }

    /// [`Self::refresh`] after only fills changed: the lines, the regions and
    /// what booleans replace of them are as they were.
    fn refresh_fills(&mut self) {
        let Some(mut d) = self.derived.take() else {
            self.refresh();
            return;
        };
        let doc = self.editor.document();
        d.fills = crate::region_fill::resolve_with(doc, &d.regions, &d.replaced);
        d.knocked = crate::layer_links::knocked_out(doc, &d.regions, &d.fills, &d.cut);
        let _ = self.derived.set(d);
    }

    /// Solve state and followed outlines: what every edit brings up to date.
    fn refresh_state(&mut self) {
        self.state = analyse(&mut self.solver, self.editor.document());
        self.refresh_outlines();
    }

    fn refresh_outlines(&mut self) {
        let doc = self.editor.document();
        let outlines = crate::follow::Outlines::of(doc);
        if outlines != self.outlines {
            self.places = crate::follow::places(&outlines);
            self.outlines = outlines;
        }
    }

    fn refresh(&mut self) {
        self.refresh_state();
        self.refresh_derived();
    }

    /// [`Self::refresh`] after a change the solver can't see: to booleans'
    /// sources, to fills, or to offsets' curves, which stay out of it.
    /// Analysing a big drawing again takes as long as finding its regions.
    fn refresh_shapes(&mut self) {
        self.refresh_outlines();
        self.refresh_derived();
    }

    fn refresh_derived(&mut self) {
        self.old = None;
        self.derived = std::sync::OnceLock::new();
        let d = self.compute();
        let _ = self.derived.set(d);
    }

    /// Work out the regions and what hangs on them from the document as it
    /// is now.
    fn compute(&self) -> Derived {
        self.detections
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let doc = self.editor.document();
        let mut pieces = self
            .pieces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let regions = crate::regions::regions_following(doc, &self.outlines, &mut pieces);
        let unions = std::mem::take(&mut pieces.unions);
        // What follows asks for the shapes of many of the same curves.
        pieces.lending(|| self.derive(regions, unions))
    }

    /// Everything that hangs on `regions`.
    fn derive(
        &self,
        regions: Vec<locus_region::Region>,
        mut unions: BTreeMap<crate::BooleanId, locus_region::Area>,
    ) -> Derived {
        let doc = self.editor.document();
        let replaced = std::sync::Arc::new(replaced_of(doc, &regions));
        let fills = crate::region_fill::resolve_with(doc, &regions, &replaced);
        let cut = crate::text_regions::cut_out(doc, &regions);
        let knocked = crate::layer_links::knocked_out(doc, &regions, &fills, &cut);
        let order = crate::regions::paint_order_with(doc, &regions, &replaced);
        let results = doc
            .booleans()
            .iter()
            .map(|(id, b)| {
                let result = if crate::follow::lost(&self.outlines, b) {
                    Err(BooleanError::ShapeLost)
                } else {
                    unions
                        .remove(id)
                        .map_or_else(|| b.evaluate(&regions, &cut), Ok)
                };
                (*id, result)
            })
            .collect();
        Derived {
            replaced,
            regions,
            fills,
            knocked,
            cut,
            order,
            results,
        }
    }

    /// The regions as they are now, worked out first if an edit was applied
    /// with [`Self::apply_deferred`] and nothing has asked since. Every
    /// reader but painting takes this one: one nobody thought of is slow,
    /// never wrong (#795).
    fn fresh(&self) -> &Derived {
        self.derived.get_or_init(|| self.compute())
    }

    /// How many times the regions have been worked out since this was
    /// made, for tests of what waits (#795).
    #[must_use]
    pub fn region_detections(&self) -> u64 {
        self.detections.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Are the regions waiting to be worked out ([`Self::apply_deferred`])?
    #[must_use]
    pub fn regions_pending(&self) -> bool {
        self.derived.get().is_none()
    }

    /// Work the regions out now, if they are waiting.
    pub fn settle_regions(&self) {
        let _ = self.fresh();
    }

    /// The regions as last worked out, **possibly before the latest edits**:
    /// for painting only, where a picture a stroke off is better than a
    /// pause (#795). Nothing that decides, exports or saves may use this.
    #[must_use]
    pub fn regions_maybe_stale(&self) -> &Derived {
        self.derived
            .get()
            .or(self.old.as_ref())
            .unwrap_or_else(|| self.fresh())
    }

    /// Compare the kept regions with `full`, a full search of this document
    /// as it is ([`crate::regions::regions`]): what an export makes for
    /// itself. A difference is counted ([`Self::region_mismatches`]) and the
    /// layers concerned are searched in full at [`Self::heal_regions`].
    /// Nothing is compared while the regions wait to be worked out.
    pub fn check_regions(&self, full: &[locus_region::Region]) -> bool {
        let Some(d) = self.derived.get() else {
            return false;
        };
        self.pieces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .check(self.editor.document(), &d.regions, full)
    }

    /// Work the regions out again if [`Self::check_regions`] found some
    /// wrong. True when it did.
    pub fn heal_regions(&mut self) -> bool {
        let wrong = self
            .pieces
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .distrusts_any();
        if wrong && self.drag.is_none() {
            self.refresh();
            return true;
        }
        false
    }

    /// How many searches only went round an addition, for tests.
    #[cfg(test)]
    pub(crate) fn added_searches(&self) -> u64 {
        self.pieces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .added
    }

    /// How often the kept regions have differed from a full search: always
    /// 0 unless there is a defect (ADR 0025).
    #[must_use]
    pub fn region_mismatches(&self) -> u64 {
        self.pieces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mismatches
    }

    /// Apply `cmd` like [`Self::apply`], but leave the regions to be worked
    /// out later when `cmd` only adds strokes and there are no boolean
    /// recipes (which carry regions across edits): the solve and the
    /// undo step are the same, so the document comes out byte for byte as
    /// with [`Self::apply`] (#795). Several in a row stack up.
    ///
    /// # Errors
    /// As [`Self::apply`].
    pub fn apply_deferred(&mut self, cmd: &Command) -> Result<Applied, DocError> {
        if !adds_strokes_only(cmd) || !self.document().booleans().is_empty() {
            return self.apply(cmd);
        }
        self.not_dragging()?;
        self.precheck(cmd)?;
        let strict = self.state.converged;
        // Lent the Béziers already fitted, as `apply` does.
        let held = self
            .pieces
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.editor.lend_regions(held);
        let solver = &mut self.solver;
        let out = self.editor.apply_solved(cmd, |doc, phase| {
            let r = match phase {
                SolvePhase::Main => solve(solver, doc).map(Some),
                SolvePhase::Late => solve_late(solver, doc),
            };
            match r {
                Ok(sol) => Ok(sol),
                Err(e) if strict => Err(e),
                Err(_) => Ok(None),
            }
        });
        let held = self
            .pieces
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.editor.lend_regions(held);
        let out = out?;
        self.refresh_state();
        if let Some(d) = self.derived.take() {
            self.old = Some(d);
        }
        Ok(out)
    }

    /// Every boolean recipe's result (§6.3), as of the last solve: the exact
    /// area, or why there is none (a source region is gone).
    #[must_use]
    pub fn boolean_results(
        &self,
    ) -> &BTreeMap<BooleanId, Result<locus_region::Area, BooleanError>> {
        &self.fresh().results
    }

    /// The sketch's closed regions (§6.3), as of the last solve. Not updated
    /// during a drag: they catch up when it ends.
    #[must_use]
    pub fn regions(&self) -> &[locus_region::Region] {
        &self.fresh().regions
    }

    /// What the booleans' results replace of the sketch as it is
    /// ([`crate::boolean::replaced`]), worked out with the regions. During a
    /// drag the regions wait but the lines move, so it is worked out afresh.
    #[must_use]
    pub fn replaced(&self) -> std::sync::Arc<crate::boolean::Replaced> {
        let d = self.fresh();
        if self.drag.is_some() {
            return std::sync::Arc::new(replaced_of(self.document(), &d.regions));
        }
        d.replaced.clone()
    }

    /// The whole shapes the regions are parts of (#706), worked out now.
    #[must_use]
    pub fn shapes(&self) -> crate::shapes::Shapes {
        {
            // Worked out first: it takes the same lock.
            let regions = &self.fresh().regions;
            let pieces = self
                .pieces
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            crate::shapes::Shapes::find(self.document(), regions, pieces.curves())
        }
    }

    /// What cut-out letters leave of each region's area (#564), by region;
    /// `None` where they take nothing.
    #[must_use]
    pub fn cut_out(&self) -> &[Option<locus_region::Area>] {
        &self.fresh().cut
    }

    /// The order to paint the regions in
    /// ([`crate::regions::paint_order`]), worked out with them.
    #[must_use]
    pub fn paint_order(&self) -> &[usize] {
        &self.fresh().order
    }

    /// What is left to paint of each region after knockouts (#459), by
    /// region; `None` where nothing is taken away.
    #[must_use]
    pub fn knocked_out(&self) -> &[Option<locus_region::Area>] {
        &self.fresh().knocked
    }

    /// Each region's fill, in the order of [`Self::regions`] (#457).
    #[must_use]
    pub fn region_fills(&self) -> &[Option<crate::region_fill::RegionFill>] {
        &self.fresh().fills
    }
}

fn replaced_of(
    doc: &crate::Document,
    regions: &[locus_region::Region],
) -> crate::boolean::Replaced {
    if doc.booleans().values().any(|b| b.result.is_some()) {
        crate::boolean::replaced(doc, regions)
    } else {
        crate::boolean::Replaced::default()
    }
}

fn fills_regions(cmd: &Command) -> bool {
    match cmd {
        Command::SetRegionFill { .. } => true,
        Command::Compound { commands, .. } => commands.iter().any(fills_regions),
        _ => false,
    }
}

/// `keys`, each face of a piece that isn't a joined shape's body given as
/// the faces that keep the piece's colour.
fn whole_pieces(
    doc: &crate::Document,
    pieces: &crate::pieces::Pieces,
    keys: &[locus_region::RegionKey],
) -> Vec<locus_region::RegionKey> {
    if keys
        .iter()
        .all(|k| crate::boolean::result_of(doc, k).is_some())
    {
        return keys.to_vec();
    }
    let mut out = Vec::new();
    for k in keys {
        match pieces.of(k).filter(|p| p.own()) {
            Some(p) => out.extend(p.marked.iter().cloned()),
            None => out.push(k.clone()),
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    out.retain(|k| seen.insert(k.clone()));
    out
}

fn widened(doc: &crate::Document, pieces: &crate::pieces::Pieces, cmd: &Command) -> Command {
    match cmd {
        Command::SetRegionFill {
            regions: keys,
            fill,
        } => Command::SetRegionFill {
            regions: whole_pieces(doc, pieces, keys),
            fill: fill.clone(),
        },
        Command::Compound { label, commands } => Command::Compound {
            label: label.clone(),
            commands: commands.iter().map(|c| widened(doc, pieces, c)).collect(),
        },
        other => other.clone(),
    }
}

/// Does `cmd` only add strokes (points and curves), so the regions before
/// it are nearly the regions after it (#795)? Moves, deletes, edits and
/// anything else are not: old shading there would be plainly wrong.
fn adds_strokes_only(cmd: &Command) -> bool {
    match cmd {
        Command::AddEntity { .. } => true,
        Command::Compound { commands, .. } => {
            !commands.is_empty() && commands.iter().all(adds_strokes_only)
        }
        _ => false,
    }
}

/// A document lowered into solver input, with the maps back to document IDs.
#[derive(Debug)]
struct Lowered {
    sketch: ls::Sketch,
    point_index: BTreeMap<EntityId, ls::PointId>,
    curve_index: BTreeMap<EntityId, ls::CurveId>,
    points: Vec<EntityId>,
    curves: Vec<EntityId>,
    constraints: Vec<ConstraintId>,
}

fn key(raw: u64) -> ls::Key {
    ls::Key(raw)
}

fn too_big() -> DocError {
    DocError::Solver("sketch too large for the solver's index type".to_owned())
}

fn solver_err(e: ls::SketchError) -> DocError {
    DocError::Solver(e.to_string())
}

fn lower(doc: &Document) -> Result<Lowered, DocError> {
    lower_locking(doc, None)
}

/// The second phase's sketch (ADR 0015): pattern instances included and held
/// fixed with their sources, constraints that touch them solved.
fn lower_late(doc: &Document) -> Result<Lowered, DocError> {
    lower_inner(doc, None, true)
}

/// Keys at or above this belong to the lock constraints [`lower_locking`]
/// adds (document IDs stay below `MAX_ID`, ADR-0003); they never reach a
/// caller as a [`ConstraintId`].
const LOCK_KEY_BASE: u64 = MAX_ID;

/// The document constraint a solver key stands for; `None` for a lock
/// constraint.
fn doc_constraint(k: ls::Key) -> Option<ConstraintId> {
    (k.0 < LOCK_KEY_BASE).then(|| ConstraintId::new(k.0))
}

fn has_lock(set: &ls::ConstraintSet) -> bool {
    set.constraints.iter().any(|k| doc_constraint(*k).is_none())
}

/// [`lower`], additionally treating `also_locked` as locked (the pre-lock
/// check, SPEC §4 rule 3).
fn lower_locking(doc: &Document, also_locked: Option<LayerId>) -> Result<Lowered, DocError> {
    lower_inner(doc, also_locked, false)
}

fn lower_inner(
    doc: &Document,
    also_locked: Option<LayerId>,
    late: bool,
) -> Result<Lowered, DocError> {
    let mut low = Lowered {
        sketch: ls::Sketch::default(),
        point_index: BTreeMap::new(),
        curve_index: BTreeMap::new(),
        points: Vec::new(),
        curves: Vec::new(),
        constraints: Vec::new(),
    };
    // Offset instances are written after the solve, not solved (#164). In
    // the second phase pattern instances join the sketch, held fixed.
    let (unsolved, pins, touches_pattern) = if late {
        (
            doc.constraint_free_instances(),
            doc.late_pins(),
            BTreeSet::new(),
        )
    } else {
        (
            doc.unsolved_instances(),
            BTreeSet::new(),
            doc.pattern_instances(),
        )
    };
    // Points first: curves refer to them by index.
    for (id, e) in doc.entities().iter() {
        if unsolved.contains(&id) {
            continue;
        }
        if let Geom::Point { pos } = e.geom {
            let pid = ls::PointId(u32::try_from(low.points.len()).map_err(|_| too_big())?);
            low.sketch.points.push(ls::Point {
                key: key(id.get()),
                at: pos,
            });
            low.point_index.insert(id, pid);
            low.points.push(id);
        }
    }
    for (id, e) in doc.entities().iter() {
        if unsolved.contains(&id) {
            continue;
        }
        let kind = match &e.geom {
            // A Bézier's points are ordinary solver points; its only
            // constraints (G1 tangency) lower to point constraints below.
            Geom::Point { .. } | Geom::Bezier { .. } | Geom::Text { .. } => continue,
            Geom::Line { start, end } => ls::CurveKind::Line {
                a: low.point(*start)?,
                b: low.point(*end)?,
            },
            Geom::Circle { center, radius } => ls::CurveKind::Circle {
                centre: low.point(*center)?,
                r: *radius,
            },
            Geom::Arc { center, start, end } => ls::CurveKind::Arc {
                centre: low.point(*center)?,
                a: low.point(*start)?,
                b: low.point(*end)?,
            },
        };
        let cid = ls::CurveId(u32::try_from(low.curves.len()).map_err(|_| too_big())?);
        low.sketch.curves.push(ls::Curve {
            key: key(id.get()),
            kind,
        });
        low.curve_index.insert(id, cid);
        low.curves.push(id);
    }
    for (id, c) in doc.constraints() {
        // Constraints onto pattern instances wait for the second phase.
        if c.references().iter().any(|e| touches_pattern.contains(e)) {
            continue;
        }
        let kind = low.constraint_kind(doc, c)?;
        low.sketch.constraints.push(ls::Constraint {
            key: key(id.get()),
            kind,
            driven: c.dimension().is_some_and(|d| d.driven),
        });
        low.constraints.push(*id);
    }
    // SPEC §4 rule 3: geometry on a locked layer is fixed. These constraints
    // are appended last, so document-constraint indices are unchanged.
    let mut pinned = BTreeSet::new();
    for (id, e) in doc.entities().iter() {
        if unsolved.contains(&id) {
            continue;
        }
        let locked = also_locked == Some(e.layer)
            || doc.layer(e.layer).is_some_and(|l| l.locked)
            || pins.contains(&id);
        if !locked {
            continue;
        }
        pinned.extend(e.geom.point_refs());
        match e.geom {
            Geom::Point { .. } => {
                pinned.insert(id);
            }
            Geom::Circle { radius, .. } => {
                let c = low.curve(id)?;
                low.sketch.constraints.push(ls::Constraint {
                    key: key(LOCK_KEY_BASE + id.get()),
                    kind: ls::ConstraintKind::Radius { c, r: radius },
                    driven: false,
                });
            }
            Geom::Line { .. } | Geom::Arc { .. } | Geom::Bezier { .. } | Geom::Text { .. } => {}
        }
    }
    for id in pinned {
        let p = low.point(id)?;
        let at = doc.point_pos(id).ok_or(DocError::UnknownEntity(id))?;
        low.sketch.constraints.push(ls::Constraint {
            key: key(LOCK_KEY_BASE + id.get()),
            kind: ls::ConstraintKind::Fix { p, at },
            driven: false,
        });
    }
    Ok(low)
}

impl Lowered {
    fn point(&self, id: EntityId) -> Result<ls::PointId, DocError> {
        self.point_index
            .get(&id)
            .copied()
            .ok_or(DocError::UnknownEntity(id))
    }

    fn curve(&self, id: EntityId) -> Result<ls::CurveId, DocError> {
        self.curve_index
            .get(&id)
            .copied()
            .ok_or(DocError::UnknownEntity(id))
    }

    /// The solver's explicit constraint for a document constraint. The
    /// document's generic `Equal` and `Distance` dispatch on entity kinds.
    fn constraint_kind(
        &self,
        doc: &Document,
        c: &Constraint,
    ) -> Result<ls::ConstraintKind, DocError> {
        use ls::ConstraintKind as K;
        let kind_of = |id: EntityId| {
            doc.entity(id)
                .map(|e| e.geom.kind())
                .ok_or(DocError::UnknownEntity(id))
        };
        // The centreline value: the dimension plus its stroke-edge offset.
        let centre = doc.edge_offset(c);
        let value = |c: &Constraint| c.dimension().map_or(0.0, |d| d.value + centre);
        if let Some(d) = c.dimension()
            && !d.driven
            && centre != 0.0
        {
            let v = d.value + centre;
            let bad = match c {
                Constraint::Distance { .. } => v < 0.0,
                _ => v <= 0.0,
            };
            if bad {
                return Err(DocError::Invalid(format!(
                    "a {} dimension of {} mm needs a negative centreline value; \
                     adjust the dimension or the layer's pen width / kerf",
                    d.edge.name(),
                    d.value
                )));
            }
        }
        Ok(match c {
            Constraint::Coincident { a, b } => K::Coincident(self.point(*a)?, self.point(*b)?),
            Constraint::PointOnCurve { point, curve } => {
                K::PointOnCurve(self.point(*point)?, self.curve(*curve)?)
            }
            Constraint::Horizontal { line } => K::Horizontal(self.curve(*line)?),
            Constraint::Vertical { line } => K::Vertical(self.curve(*line)?),
            Constraint::Parallel { a, b } => K::Parallel(self.curve(*a)?, self.curve(*b)?),
            Constraint::Perpendicular { a, b } => {
                K::Perpendicular(self.curve(*a)?, self.curve(*b)?)
            }
            Constraint::Tangent { a, b }
                if kind_of(*a)? == EntityKind::Bezier || kind_of(*b)? == EntityKind::Bezier =>
            {
                // G1 at the shared end: the Bézier's handle leaves along the
                // other curve's tangent (SPEC §4).
                let g = g1_joint(doc, *a, *b).ok_or_else(|| {
                    DocError::Invalid("tangent Bézier shares no end point".to_owned())
                })?;
                let (h, j) = (self.point(g.handle)?, self.point(g.joint)?);
                match g.other {
                    G1Other::LineFar(o) | G1Other::Handle(o) => K::Aligned {
                        a: h,
                        p: j,
                        b: self.point(o)?,
                    },
                    G1Other::ArcCentre(c) => K::RightAngle {
                        a: h,
                        p: j,
                        b: self.point(c)?,
                    },
                }
            }
            Constraint::Tangent { a, b } => K::Tangent(self.curve(*a)?, self.curve(*b)?),
            Constraint::Collinear { a, b } => K::Collinear(self.curve(*a)?, self.curve(*b)?),
            Constraint::Concentric { a, b } => K::Concentric(self.curve(*a)?, self.curve(*b)?),
            Constraint::Equal { a, b } => {
                if kind_of(*a)? == EntityKind::Line {
                    K::EqualLength(self.curve(*a)?, self.curve(*b)?)
                } else {
                    K::EqualRadius(self.curve(*a)?, self.curve(*b)?)
                }
            }
            Constraint::Symmetric { a, b, axis } => K::Symmetric {
                p: self.point(*a)?,
                q: self.point(*b)?,
                about: self.curve(*axis)?,
            },
            Constraint::Midpoint { point, line } => K::Midpoint {
                p: self.point(*point)?,
                line: self.curve(*line)?,
            },
            // Document Fix means "stay where it is now".
            Constraint::ScaledOffset {
                point,
                from,
                a,
                b,
                factor,
            } => K::ScaledOffset {
                p: self.point(*point)?,
                from: self.point(*from)?,
                a: self.point(*a)?,
                b: self.point(*b)?,
                factor: *factor,
            },
            Constraint::Fix { point } => K::Fix {
                p: self.point(*point)?,
                at: doc
                    .point_pos(*point)
                    .ok_or(DocError::UnknownEntity(*point))?,
            },
            Constraint::Distance { a, b, .. } => {
                let d = value(c);
                match (kind_of(*a)?, kind_of(*b)?) {
                    (EntityKind::Point, EntityKind::Point) => K::Distance {
                        p: self.point(*a)?,
                        q: self.point(*b)?,
                        d,
                    },
                    (EntityKind::Point, _) => K::PointLineDistance {
                        p: self.point(*a)?,
                        line: self.curve(*b)?,
                        d,
                    },
                    (_, EntityKind::Point) => K::PointLineDistance {
                        p: self.point(*b)?,
                        line: self.curve(*a)?,
                        d,
                    },
                    _ => K::LineLineDistance {
                        l: self.curve(*a)?,
                        m: self.curve(*b)?,
                        d,
                    },
                }
            }
            Constraint::HorizontalDistance { a, b, .. } => K::HorizontalDistance {
                p: self.point(*a)?,
                q: self.point(*b)?,
                d: value(c),
            },
            Constraint::VerticalDistance { a, b, .. } => K::VerticalDistance {
                p: self.point(*a)?,
                q: self.point(*b)?,
                d: value(c),
            },
            Constraint::Angle { a, b, .. } => K::Angle {
                l: self.curve(*a)?,
                m: self.curve(*b)?,
                rad: value(c),
            },
            Constraint::Radius { curve, .. } => K::Radius {
                c: self.curve(*curve)?,
                r: value(c),
            },
            Constraint::Diameter { curve, .. } => K::Diameter {
                c: self.curve(*curve)?,
                d: value(c),
            },
        })
    }
}

/// Measured values of driven dimensions, from the solver's centreline
/// measurement to the dimension's own edge (SPEC §5, ADR 0014).
fn edge_driven(doc: &Document, driven: &[(ls::Key, f64)]) -> Vec<(ConstraintId, f64)> {
    driven
        .iter()
        .map(|(k, v)| {
            let id = ConstraintId::new(k.0);
            let off = doc.constraint(id).map_or(0.0, |c| doc.edge_offset(c));
            (id, v - off)
        })
        .collect()
}

/// Circle radii from the solver's sketch.
fn radii(low: &Lowered) -> Vec<(EntityId, f64)> {
    low.curves
        .iter()
        .zip(&low.sketch.curves)
        .filter_map(|(id, c)| match c.kind {
            ls::CurveKind::Circle { r, .. } => Some((*id, r)),
            _ => None,
        })
        .collect()
}

/// Solve the document and return the result in document terms.
fn solve(solver: &mut ls::LmSolver, doc: &Document) -> Result<Solution, DocError> {
    solve_lowered(solver, doc, lower(doc)?)
}

/// The second phase (ADR 0015): `None` when no constraint touches a pattern
/// instance, otherwise the solution with the pattern, its sources and
/// everything it reads held fixed, so only other geometry moves.
fn solve_late(solver: &mut ls::LmSolver, doc: &Document) -> Result<Option<Solution>, DocError> {
    if doc.late_constraints().is_empty() {
        return Ok(None);
    }
    match solve_lowered(solver, doc, lower_late(doc)?) {
        Err(DocError::Unsolvable { unsatisfied }) => Err(held_pattern(doc, unsatisfied)),
        other => other.map(Some),
    }
}

/// Name the pattern instances and their sources behind an unsatisfiable
/// second phase (ADR 0015); a plain [`DocError::Unsolvable`] when none of the
/// unsatisfied constraints touches an instance.
fn held_pattern(doc: &Document, unsatisfied: Vec<ConstraintId>) -> DocError {
    let inst = doc.pattern_instances();
    let mut instances = BTreeSet::new();
    let mut sources = BTreeSet::new();
    for c in unsatisfied.iter().filter_map(|id| doc.constraint(*id)) {
        for e in c.references().into_iter().filter(|e| inst.contains(e)) {
            instances.insert(e);
            if let Some(r) = doc.driven_by(e).and_then(|rid| doc.recipe(rid)) {
                sources.extend(r.sources.iter().copied());
            }
        }
    }
    if instances.is_empty() {
        return DocError::Unsolvable { unsatisfied };
    }
    DocError::PatternHeld {
        constraints: unsatisfied,
        instances: instances.into_iter().collect(),
        sources: sources.into_iter().collect(),
    }
}

fn solve_lowered(
    solver: &mut ls::LmSolver,
    doc: &Document,
    mut low: Lowered,
) -> Result<Solution, DocError> {
    let report = solver.solve(&mut low.sketch).map_err(solver_err)?;
    if !report.converged {
        return Err(DocError::Unsolvable {
            unsatisfied: report
                .unsatisfied
                .iter()
                .filter_map(|k| doc_constraint(*k))
                .collect(),
        });
    }
    let points = low
        .points
        .iter()
        .zip(&low.sketch.points)
        .map(|(id, p)| (*id, p.at))
        .collect();
    let radii = radii(&low);
    let driven = edge_driven(doc, &report.driven);
    Ok(Solution {
        points,
        radii,
        driven,
    })
}

fn analyse(solver: &mut ls::LmSolver, doc: &Document) -> SolveState {
    let Ok(low) = lower(doc) else {
        return SolveState::unknown();
    };
    let Ok(a) = solver.analyse(&low.sketch) else {
        return SolveState::unknown();
    };
    let fully_constrained = low
        .points
        .iter()
        .zip(&a.points)
        .chain(low.curves.iter().zip(&a.curves))
        .filter(|(_, f)| f.is_fixed())
        .map(|(id, _)| *id)
        .collect();
    let group = |s: &ls::ConstraintSet| ConstraintGroup {
        constraints: s
            .constraints
            .iter()
            .filter_map(|k| doc_constraint(*k))
            .collect(),
        entities: entities(s),
    };
    let redundant: Vec<ConstraintGroup> = a
        .redundant
        .iter()
        .filter(|s| !has_lock(s))
        .map(group)
        .filter(|g| !recipe_owned(doc, g))
        .collect();
    let conflicts: Vec<ConstraintGroup> = a
        .conflicts
        .iter()
        .map(group)
        .filter(|g| !g.constraints.is_empty())
        .collect();
    // With only those redundancies dropped, the sketch isn't over-constrained.
    let status = match a.status {
        Status::OverConstrained if redundant.is_empty() && conflicts.is_empty() => {
            if a.dof == 0 {
                Status::FullyConstrained
            } else {
                Status::UnderConstrained
            }
        }
        s => s,
    };
    SolveState {
        converged: a.converged,
        dof: a.dof,
        status,
        fully_constrained,
        redundant,
        conflicts,
    }
}

/// A redundancy made only of constraints a recipe owns, which it generated
/// consistent by construction (#215). A mirrored arc is the case: a
/// Symmetric constraint on each of its three points says again what the
/// copy's own arc rule (its end on its circle) already says. A group with
/// any constraint of the user's still shows.
fn recipe_owned(doc: &Document, g: &ConstraintGroup) -> bool {
    !g.constraints.is_empty()
        && g.constraints
            .iter()
            .all(|c| doc.constraint_owner(*c).is_some())
}

/// The existing constraints of a pre-check set (the probe itself excluded).
fn existing(set: &ls::ConstraintSet) -> Vec<ConstraintId> {
    set.constraints
        .iter()
        .filter(|k| **k != set.constraint)
        .filter_map(|k| doc_constraint(*k))
        .collect()
}

fn entities(set: &ls::ConstraintSet) -> Vec<EntityId> {
    set.points
        .iter()
        .chain(&set.curves)
        .map(|k| EntityId::new(k.0))
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod profile_505 {
    use super::*;
    use std::time::Instant;

    #[test]
    #[ignore = "profiling; needs LOCUS_PROFILE_FILE"]
    fn solve_pieces() {
        let Some(p) = std::env::var_os("LOCUS_PROFILE_FILE") else {
            return;
        };
        let doc = crate::file::load(&std::fs::read_to_string(p).unwrap()).unwrap();
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
        let mut s = ls::LmSolver::new();
        let t = Instant::now();
        let low = lower(&doc).unwrap();
        println!("lower: {:.1} ms", ms(t));
        let t = Instant::now();
        let _ = solve_lowered(&mut s, &doc, low);
        println!("solve: {:.1} ms", ms(t));
        let t = Instant::now();
        let _ = analyse(&mut s, &doc);
        println!("analyse: {:.1} ms", ms(t));
        let t = Instant::now();
        let curves = crate::regions::region_curves(&doc);
        println!("region_curves: {:.1} ms, {} curves", ms(t), curves.len());
        let t = Instant::now();
        let rs = locus_region::detect(&curves);
        println!("detect (all layers): {:.1} ms, {} regions", ms(t), rs.len());
        let t = Instant::now();
        let rs = crate::regions::regions(&doc);
        println!("regions: {:.1} ms, {} regions", ms(t), rs.len());
        let t = Instant::now();
        let shapes = crate::shapes::Shapes::find(&doc, &rs, curves);
        println!("whole shapes (#706): {:.1} ms", ms(t));
        let t = Instant::now();
        for r in &rs {
            std::hint::black_box(shapes.pick(&r.key, &std::collections::BTreeSet::new()));
        }
        let each = ms(t) / rs.len().max(1) as f64;
        println!("picking one: {each:.5} ms");
        let mut ed = crate::Editor::new(doc.clone());
        let t = Instant::now();
        let sol = solve(&mut s, &doc).unwrap();
        let _ = ed.apply_solution_unrecorded(&sol);
        println!("solve + apply_solution: {:.1} ms", ms(t));
    }
}

/// Moving a shape leaves other layers exactly as they are (#848).
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod untouched_848 {
    use super::*;
    use crate::{Geom, Style};

    fn add(s: &mut Sketcher, layer: LayerId, geom: Geom) -> EntityId {
        s.apply(&Command::AddEntity {
            layer,
            construction: false,
            style: Style::default(),
            geom,
        })
        .unwrap()
        .entities[0]
    }

    fn point(s: &mut Sketcher, layer: LayerId, x: f64, y: f64) -> EntityId {
        let pos = Vec2::new(x, y);
        add(s, layer, Geom::Point { pos })
    }

    fn line(s: &mut Sketcher, layer: LayerId, start: EntityId, end: EntityId) -> EntityId {
        add(s, layer, Geom::Line { start, end })
    }

    fn hold(s: &mut Sketcher, constraint: Constraint) {
        s.apply(&Command::AddConstraint { constraint }).unwrap();
    }

    struct Scene {
        s: Sketcher,
        /// The corners of the rectangle that gets moved.
        moved: [EntityId; 4],
        /// Every point of the other layer.
        others: Vec<EntityId>,
        other_layer: LayerId,
    }

    /// A rectangle, and on another layer slanted triangles with a point held
    /// on one side: satisfied, but only to rounding.
    fn scene() -> Scene {
        let mut s = Sketcher::new(Document::new());
        let a = Document::default_layer();
        let b = s
            .apply(&Command::AddLayer {
                name: "Other".to_owned(),
                colour: [0, 0, 0],
                operation: crate::Operation::Score,
            })
            .unwrap()
            .layers[0];
        let moved = [(0.0, 0.0), (40.0, 0.0), (40.0, 30.0), (0.0, 30.0)]
            .map(|(x, y)| point(&mut s, a, x, y));
        for i in 0..4 {
            let l = line(&mut s, a, moved[i], moved[(i + 1) % 4]);
            hold(
                &mut s,
                if i % 2 == 0 {
                    Constraint::Horizontal { line: l }
                } else {
                    Constraint::Vertical { line: l }
                },
            );
        }
        let mut others = Vec::new();
        for i in 0..12 {
            let x = 100.0 + 37.1 * f64::from(i);
            let p =
                [(x, 3.3), (x + 29.7, 11.9), (x + 7.1, 23.7)].map(|(x, y)| point(&mut s, b, x, y));
            let side = line(&mut s, b, p[0], p[1]);
            line(&mut s, b, p[1], p[2]);
            line(&mut s, b, p[2], p[0]);
            let on = point(&mut s, b, x + 11.3, 7.0);
            hold(
                &mut s,
                Constraint::PointOnCurve {
                    point: on,
                    curve: side,
                },
            );
            others.extend(p);
            others.push(on);
        }
        Scene {
            s,
            moved,
            others,
            other_layer: b,
        }
    }

    fn bits(s: &Sketcher, points: &[EntityId]) -> Vec<(u64, u64)> {
        points
            .iter()
            .map(|p| {
                let at = s.document().point_pos(*p).unwrap();
                (at.x.to_bits(), at.y.to_bits())
            })
            .collect()
    }

    fn move_by(s: &mut Sketcher, points: &[EntityId], by: Vec2) {
        let commands = points
            .iter()
            .map(|id| Command::ModifyEntity {
                id: *id,
                geom: Geom::Point {
                    pos: s.document().point_pos(*id).unwrap() + by,
                },
            })
            .collect();
        s.apply(&Command::Compound {
            label: "Move".to_owned(),
            commands,
        })
        .unwrap();
    }

    /// Searches of `layer` since this was last asked.
    fn searches(s: &mut Sketcher, layer: LayerId) -> usize {
        let _ = s.regions();
        let cache = s.pieces.get_mut().unwrap();
        let n = cache.searched.iter().filter(|l| **l == layer).count();
        cache.searched.clear();
        n
    }

    #[test]
    fn a_move_leaves_the_other_layer_exactly_as_it_was_and_unsearched() {
        let mut c = scene();
        let was = bits(&c.s, &c.others);
        let start = bits(&c.s, &c.moved);
        assert!(searches(&mut c.s, c.other_layer) > 0);
        // Two corners only, so the solver has the rectangle to put right: a
        // whole rectangle translated breaks nothing and runs no solve.
        move_by(&mut c.s, &c.moved[..2], Vec2::new(3.0, 2.0));
        assert_eq!(bits(&c.s, &c.others), was);
        assert_eq!(searches(&mut c.s, c.other_layer), 0);
        let after = bits(&c.s, &c.moved);
        assert_ne!(after, start);
        c.s.undo().unwrap();
        assert_eq!(bits(&c.s, &c.moved), start);
        assert_eq!(bits(&c.s, &c.others), was);
        c.s.redo().unwrap();
        assert_eq!(bits(&c.s, &c.moved), after);
        assert_eq!(bits(&c.s, &c.others), was);
        assert_eq!(searches(&mut c.s, c.other_layer), 0);
    }

    #[test]
    fn a_live_drag_and_many_small_moves_leave_the_other_layer_alone() {
        let mut c = scene();
        let was = bits(&c.s, &c.others);
        let _ = searches(&mut c.s, c.other_layer);
        c.s.begin_drag(c.moved[2]).unwrap();
        for i in 1..30 {
            let at = Vec2::new(40.0 + f64::from(i) * 0.7, 30.0 + f64::from(i) * 0.3);
            assert!(c.s.drag_to(at).unwrap().converged);
            assert_eq!(bits(&c.s, &c.others), was);
        }
        c.s.end_drag().unwrap();
        for _ in 0..100 {
            move_by(&mut c.s, &c.moved, Vec2::new(0.1, -0.07));
        }
        assert_eq!(bits(&c.s, &c.others), was);
        assert_eq!(searches(&mut c.s, c.other_layer), 0);
        c.s.undo().unwrap();
        assert_eq!(bits(&c.s, &c.others), was);
    }

    #[test]
    fn a_constraint_across_layers_still_solves() {
        let mut c = scene();
        hold(
            &mut c.s,
            Constraint::Coincident {
                a: c.moved[1],
                b: c.others[0],
            },
        );
        move_by(&mut c.s, &c.moved, Vec2::new(5.0, 4.0));
        let at = |id| c.s.document().point_pos(id).unwrap();
        assert!((at(c.moved[1]) - at(c.others[0])).length() < 1e-9);
        assert!(c.s.state().converged);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod following_708 {
    use super::*;
    use crate::boolean::{Boolean, BooleanResult};
    use crate::follow::counts::{BUILDS, PLACES};
    use crate::{Geom, Style};

    fn add(s: &mut Sketcher, geom: Geom) -> EntityId {
        s.apply(&Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style: Style::default(),
            geom,
        })
        .unwrap()
        .entities[0]
    }

    /// A rectangle at `(x, y)`: its first corner and its area's shape.
    fn rect(s: &mut Sketcher, x: f64, y: f64) -> EntityId {
        let p = [(x, y), (x + 40.0, y), (x + 40.0, y + 30.0), (x, y + 30.0)].map(|(x, y)| {
            add(
                s,
                Geom::Point {
                    pos: Vec2::new(x, y),
                },
            )
        });
        for i in 0..4 {
            add(
                s,
                Geom::Line {
                    start: p[i],
                    end: p[(i + 1) % 4],
                },
            );
        }
        p[0]
    }

    fn shape_at(s: &Sketcher, x: f64, y: f64) -> Vec<locus_region::RegionKey> {
        let at = Vec2::new(x, y);
        let r = s
            .regions()
            .iter()
            .find(|r| r.contains(at) && crate::boolean::result_of(s.document(), &r.key).is_none())
            .unwrap();
        s.shapes()
            .grow(&std::collections::BTreeSet::from([r.key.clone()]))
            .into_iter()
            .collect()
    }

    fn nudge(s: &mut Sketcher, point: EntityId) -> (usize, usize) {
        BUILDS.set(0);
        PLACES.set(0);
        let pos = s.document().point_pos(point).unwrap() - Vec2::new(0.5, 0.5);
        s.apply(&Command::ModifyEntity {
            id: point,
            geom: Geom::Point { pos },
        })
        .unwrap();
        (BUILDS.get(), PLACES.get())
    }

    /// A sketcher made to plan a move (#818) solves and says where it
    /// stands, but works no regions out until asked, and then gets the ones
    /// a full one has.
    #[test]
    fn a_planning_sketcher_waits_with_its_regions() {
        let mut s = Sketcher::new(Document::new());
        rect(&mut s, 0.0, 0.0);
        rect(&mut s, 20.0, 10.0);
        let doc = s.document().clone();
        let full = Sketcher::new(doc.clone());
        let plan = Sketcher::planning(doc);
        assert_eq!(full.region_detections(), 1);
        assert_eq!(plan.region_detections(), 0);
        assert!(plan.regions_pending());
        assert_eq!(plan.state(), full.state());
        assert_eq!(plan.document(), full.document());
        assert_eq!(plan.regions(), full.regions());
        assert_eq!(plan.region_detections(), 1);
    }

    /// #865: turning Follow shapes on, in the command that makes a union,
    /// searches no layer for regions again, and follows what a full search
    /// would.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn following_reuses_the_regions_already_searched() {
        let mut s = Sketcher::new(Document::new());
        rect(&mut s, 0.0, 0.0);
        rect(&mut s, 20.0, 10.0);
        let boolean = Boolean {
            op: locus_region::BoolOp::Union,
            targets: shape_at(&s, 5.0, 5.0),
            tools: shape_at(&s, 55.0, 35.0),
            result: Some(BooleanResult {
                style: Style::default(),
                keep_sources: false,
                fill_over: false,
            }),
            follow: None,
            picked: None,
            old_search: false,
        };
        let id = BooleanId::new(s.document().next_id());
        let cmd = Command::Compound {
            label: "Add union".to_owned(),
            commands: vec![
                Command::AddBoolean { boolean },
                Command::SetBooleanFollow { id, on: true },
            ],
        };
        // A plain editor holds no regions: the from-scratch answer.
        let mut scratch = crate::Editor::new(s.document().clone());
        scratch.apply(&cmd).unwrap();
        crate::regions::fits::SEARCHES.set(0);
        s.apply(&cmd).unwrap();
        assert_eq!(crate::regions::fits::SEARCHES.get(), 0);
        assert!(s.document().boolean(id).unwrap().follow.is_some());
        assert_eq!(s.document(), scratch.document());
        assert_eq!(s.regions(), crate::regions::regions(s.document()));
    }

    /// Following must not rebuild the outlines' curves once per boolean or
    /// per question asked: on a trace that doubled the time of every edit.
    #[test]
    fn followed_curves_are_built_once_per_refresh() {
        let mut s = Sketcher::new(Document::new());
        let mut followed = None;
        for i in 0..3 {
            let y = f64::from(i) * 200.0;
            let corner = rect(&mut s, 0.0, y);
            followed.get_or_insert(corner);
            rect(&mut s, 20.0, y + 10.0);
            let (a, b) = (shape_at(&s, 5.0, y + 5.0), shape_at(&s, 55.0, y + 35.0));
            let id = s
                .apply(&Command::AddBoolean {
                    boolean: Boolean {
                        op: locus_region::BoolOp::Union,
                        targets: a,
                        tools: b,
                        result: Some(BooleanResult {
                            style: Style::default(),
                            keep_sources: false,
                            fill_over: false,
                        }),
                        follow: None,
                        picked: None,
                        old_search: false,
                    },
                })
                .unwrap()
                .booleans[0];
            s.apply(&Command::SetBooleanFollow { id, on: true })
                .unwrap();
        }
        let apart = rect(&mut s, 1000.0, 1000.0);
        assert_eq!(
            nudge(&mut s, followed.unwrap()),
            (1, 1),
            "a followed shape moved: one build, its places worked out once"
        );
        assert_eq!(
            nudge(&mut s, apart),
            (1, 0),
            "nothing followed changed: the places are kept"
        );
    }
}

#[cfg(test)]
mod one_union_883 {
    use super::*;
    use crate::boolean::{Boolean, BooleanResult};
    use crate::{Geom, Style};

    fn circle(s: &mut Sketcher, x: f64, r: f64) {
        let mut add = |geom| {
            s.apply(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                style: Style::default(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let center = add(Geom::Point {
            pos: Vec2::new(x, 0.0),
        });
        add(Geom::Circle { center, radius: r });
    }

    fn union(s: &mut Sketcher, targets: Vec<locus_region::RegionKey>) {
        s.apply(&Command::AddBoolean {
            boolean: Boolean {
                op: locus_region::BoolOp::Union,
                targets,
                tools: Vec::new(),
                result: Some(BooleanResult {
                    style: Style::default(),
                    keep_sources: false,
                    fill_over: false,
                }),
                follow: None,
                picked: None,
                old_search: false,
            },
        })
        .unwrap();
    }

    fn keys(s: &Sketcher) -> Vec<locus_region::RegionKey> {
        s.regions().iter().map(|r| r.key.clone()).collect()
    }

    /// The union handed on from the area search is the one the result list
    /// would have made, with holes and with a result made from a result.
    #[test]
    fn the_results_are_what_working_each_out_gives() {
        let mut s = Sketcher::new(Document::new());
        circle(&mut s, 0.0, 10.0);
        circle(&mut s, 12.0, 10.0);
        let first = keys(&s);
        union(&mut s, first);
        circle(&mut s, 40.0, 5.0);
        // The first result, and the circle apart from it.
        let both: Vec<_> = keys(&s)
            .into_iter()
            .filter(|k| k.bounds.len() == 1 && k.index == 0)
            .collect();
        union(&mut s, both);
        circle(&mut s, -2.0, 2.0);

        let cut = crate::text_regions::cut_out(s.document(), s.regions());
        assert_eq!(s.document().booleans().len(), 2);
        for (id, b) in s.document().booleans() {
            let worked = b.evaluate(s.regions(), &cut);
            assert!(worked.is_ok(), "{id:?}: {worked:?}");
            assert_eq!(s.fresh().results[id], worked, "{id:?}");
        }
    }
}

#[cfg(test)]
mod joined_drop_939 {
    use super::*;
    use crate::boolean::{Boolean, BooleanResult};
    use crate::{Geom, Style};

    fn add(s: &mut Sketcher, geom: Geom) -> EntityId {
        s.apply(&Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style: Style::default(),
            geom,
        })
        .unwrap()
        .entities[0]
    }

    fn point(s: &mut Sketcher, x: f64, y: f64) -> EntityId {
        add(
            s,
            Geom::Point {
                pos: Vec2::new(x, y),
            },
        )
    }

    /// Two filled circles joined and offset, the right one's centre being
    /// dragged, with a point to drop it on: (sketcher, centre, target).
    fn dragging() -> (Sketcher, EntityId, EntityId) {
        let mut s = Sketcher::new(Document::new());
        let centres = [0.0, 12.0].map(|x| {
            let center = point(&mut s, x, 0.0);
            add(
                &mut s,
                Geom::Circle {
                    center,
                    radius: 10.0,
                },
            );
            center
        });
        let target = point(&mut s, 15.0, 4.0);
        let keys: Vec<_> = s.regions().iter().map(|r| r.key.clone()).collect();
        s.apply(&Command::SetRegionFill {
            regions: keys.clone(),
            fill: Some(crate::region_fill::RegionFill::colour([200, 0, 0])),
        })
        .unwrap();
        let of = s
            .apply(&Command::AddBoolean {
                boolean: Boolean {
                    op: locus_region::BoolOp::Union,
                    targets: keys,
                    tools: Vec::new(),
                    result: Some(BooleanResult {
                        style: Style::default(),
                        keep_sources: false,
                        fill_over: false,
                    }),
                    follow: None,
                    picked: None,
                    old_search: false,
                },
            })
            .unwrap()
            .booleans[0];
        s.apply(&Command::AddRecipe {
            kind: crate::recipe::RecipeKind::Offset {
                distance: 1.0,
                sharp: true,
                expr: None,
                of: Some(of),
            },
            sources: Vec::new(),
        })
        .unwrap();
        s.begin_drag(centres[1]).unwrap();
        s.drag_to(Vec2::new(14.0, 3.0)).unwrap();
        (s, centres[1], target)
    }

    fn join(a: EntityId, b: EntityId) -> Command {
        Command::AddConstraint {
            constraint: crate::Constraint::Coincident { a, b },
        }
    }

    /// The same things with the same ids, each point in the same place, and
    /// the same areas with the same fills. The solver's last digits differ
    /// with how often it has run.
    fn assert_same(a: &Sketcher, b: &Sketcher) {
        let (x, y) = (a.document(), b.document());
        assert!(
            x.entities()
                .iter()
                .map(|e| e.0)
                .eq(y.entities().iter().map(|e| e.0))
        );
        for (id, _) in x.entities().iter() {
            if let (Some(p), Some(q)) = (x.point_pos(id), y.point_pos(id)) {
                assert!(p.distance(q) < 1e-9, "{id:?}: {p:?} {q:?}");
            }
        }
        assert_eq!(x.region_fills(), y.region_fills());
        assert_eq!(x.booleans(), y.booleans());
        assert_eq!(x.constraints(), y.constraints());
        let keys = |s: &Sketcher| {
            s.regions()
                .iter()
                .map(|r| r.key.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(keys(a), keys(b));
    }

    /// #939: letting go onto a snap searched the drawing four times, twice
    /// for the drag and twice again for the join.
    #[test]
    fn a_drop_that_joins_searches_twice() {
        let (mut s, centre, target) = dragging();
        let start = s.document().clone();
        crate::regions::fits::SEARCHES.set(0);
        s.end_drag_and_apply(&join(centre, target)).unwrap();
        assert_eq!(crate::regions::fits::SEARCHES.get(), 2);

        // The same drawing as dragging and then joining.
        let (mut apart, ..) = dragging();
        apart.end_drag().unwrap();
        apart.apply(&join(centre, target)).unwrap();
        assert_same(&s, &apart);
        assert_eq!(s.state(), apart.state());

        // One undo step.
        s.undo().unwrap();
        apart.undo().unwrap();
        apart.undo().unwrap();
        assert_same(&s, &apart);
        assert_ne!(s.document(), &start);
    }

    #[test]
    fn a_refused_join_keeps_the_drag_with_its_offset() {
        let (mut s, centre, _) = dragging();
        assert!(
            s.end_drag_and_apply(&join(centre, EntityId::new(u64::MAX)))
                .is_err()
        );
        let (mut apart, ..) = dragging();
        apart.end_drag().unwrap();
        assert_eq!(s.document(), apart.document());
        assert_eq!(s.regions(), apart.regions());
        assert_eq!(s.state(), apart.state());
    }

    fn colour(s: &Sketcher, at: Vec2) -> Option<crate::style::Fill> {
        let region = s.regions().iter().find(|r| r.to_area().contains(at))?;
        s.document().region_fills().get(&region.key).map(|f| f.fill)
    }

    /// A filled square with a line across it from `bottom` to `top`, the top
    /// end being dragged to `to`, and a point to drop it on.
    fn crossing(
        top: Vec2,
        to: Vec2,
        drop: Vec2,
        fills: &[(Vec2, [u8; 3])],
    ) -> (Sketcher, EntityId, EntityId) {
        let mut s = Sketcher::new(Document::new());
        let corners =
            [(0.0, 0.0), (20.0, 0.0), (20.0, 20.0), (0.0, 20.0)].map(|(x, y)| point(&mut s, x, y));
        for k in 0..4 {
            add(
                &mut s,
                Geom::Line {
                    start: corners[k],
                    end: corners[(k + 1) % 4],
                },
            );
        }
        let start = point(&mut s, 8.0, -5.0);
        let end = point(&mut s, top.x, top.y);
        add(&mut s, Geom::Line { start, end });
        let target = point(&mut s, drop.x, drop.y);
        for (at, rgb) in fills {
            let key = s
                .regions()
                .iter()
                .find(|r| r.to_area().contains(*at))
                .unwrap()
                .key
                .clone();
            s.apply(&Command::SetRegionFill {
                regions: vec![key],
                fill: Some(crate::region_fill::RegionFill::colour(*rgb)),
            })
            .unwrap();
        }
        s.begin_drag(end).unwrap();
        s.drag_to(to).unwrap();
        (s, end, target)
    }

    fn filled(rgb: [u8; 3]) -> Option<crate::style::Fill> {
        Some(crate::region_fill::RegionFill::colour(rgb).fill)
    }

    const RED: [u8; 3] = [200, 0, 0];
    const BLUE: [u8; 3] = [0, 0, 200];
    const LEFT: Vec2 = Vec2::new(3.0, 15.0);
    const RIGHT: Vec2 = Vec2::new(17.0, 15.0);

    /// A drag that merges two areas, put right by the join it ends in: one
    /// step, with each area keeping its own fill, as dragging and then
    /// joining does.
    #[test]
    fn a_merge_the_join_undoes_keeps_both_fills() {
        let make = || {
            crossing(
                Vec2::new(8.0, 25.0),
                Vec2::new(8.0, 10.0),
                Vec2::new(8.0, 40.0),
                &[(LEFT, RED), (RIGHT, BLUE)],
            )
        };
        let (mut s, end, target) = make();
        s.end_drag_and_apply(&join(end, target)).unwrap();
        assert_eq!(colour(&s, LEFT), filled(RED));
        assert_eq!(colour(&s, RIGHT), filled(BLUE));
        s.undo().unwrap();
        assert_eq!(colour(&s, LEFT), filled(RED));
        assert_eq!(colour(&s, RIGHT), filled(BLUE));

        let (mut apart, end, target) = make();
        apart.end_drag().unwrap();
        // Merged, neither colour shows; the join brings both back.
        assert_eq!(colour(&apart, LEFT), None);
        apart.apply(&join(end, target)).unwrap();
        s.redo().unwrap();
        assert_same(&s, &apart);
    }

    /// A drag that splits an area, put right by the join: the area ends as it
    /// began, the same as dragging and then joining.
    #[test]
    fn a_split_the_join_undoes_keeps_the_fill() {
        let make = || {
            crossing(
                Vec2::new(8.0, -2.0),
                Vec2::new(8.0, 25.0),
                Vec2::new(9.0, -2.0),
                &[(LEFT, RED)],
            )
        };
        let (mut s, end, target) = make();
        s.end_drag_and_apply(&join(end, target)).unwrap();
        assert_eq!(colour(&s, LEFT), filled(RED));
        assert_eq!(colour(&s, RIGHT), filled(RED));
        let (mut apart, end, target) = make();
        apart.end_drag().unwrap();
        apart.apply(&join(end, target)).unwrap();
        assert_same(&s, &apart);
    }
}

#[cfg(test)]
mod kept_fits_883 {
    use super::*;
    use crate::boolean::{Boolean, BooleanResult};
    use crate::{Geom, Style};

    fn add(s: &mut Sketcher, geom: Geom) -> EntityId {
        s.apply(&Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style: Style::default(),
            geom,
        })
        .unwrap()
        .entities[0]
    }

    fn point(s: &mut Sketcher, x: f64, y: f64) -> EntityId {
        add(
            s,
            Geom::Point {
                pos: Vec2::new(x, y),
            },
        )
    }

    /// A closed ring of four Beziers, and the control point of one of them.
    fn ring(s: &mut Sketcher, x: f64, r: f64) -> EntityId {
        let k = r * 0.55;
        let ends = [(r, 0.0), (0.0, r), (-r, 0.0), (0.0, -r)].map(|(a, b)| point(s, x + a, b));
        let controls = [
            [(r, k), (k, r)],
            [(-k, r), (-r, k)],
            [(-r, -k), (-k, -r)],
            [(k, -r), (r, -k)],
        ]
        .map(|pair| pair.map(|(a, b)| point(s, x + a, b)));
        for i in 0..4 {
            add(
                s,
                Geom::Bezier {
                    start: ends[i],
                    start_ctrl: controls[i][0],
                    end_ctrl: controls[i][1],
                    end: ends[(i + 1) % 4],
                },
            );
        }
        controls[0][0]
    }

    /// A joined shape round two circles, with rings inside it as holes.
    fn drawing() -> (Sketcher, EntityId) {
        let mut s = Sketcher::new(Document::new());
        for x in [0.0, 60.0] {
            let center = point(&mut s, x, 0.0);
            add(
                &mut s,
                Geom::Circle {
                    center,
                    radius: 40.0,
                },
            );
        }
        let keys: Vec<_> = s.regions().iter().map(|r| r.key.clone()).collect();
        s.apply(&Command::AddBoolean {
            boolean: Boolean {
                op: locus_region::BoolOp::Union,
                targets: keys,
                tools: Vec::new(),
                result: Some(BooleanResult {
                    style: Style::default(),
                    keep_sources: false,
                    fill_over: false,
                }),
                follow: None,
                picked: None,
                old_search: false,
            },
        })
        .unwrap();
        let control = ring(&mut s, 0.0, 8.0);
        ring(&mut s, -20.0, 5.0);
        ring(&mut s, 60.0, 8.0);
        (s, control)
    }

    /// Moving one control point fits the one curve it bends, and what is
    /// drawn is what fitting everything afresh gives.
    #[test]
    fn a_small_move_fits_only_the_curve_it_bends() {
        let (mut s, control) = drawing();
        let at = s.document().point_pos(control).unwrap() + Vec2::new(0.1, 0.1);
        crate::regions::fits::COUNT.set(0);
        s.apply(&Command::ModifyEntity {
            id: control,
            geom: Geom::Point { pos: at },
        })
        .unwrap();
        // Debug builds also search afresh, to hold the kept regions to it.
        let checked = crate::regions::fits::COUNT.get();
        assert_eq!(checked, 1, "fitted");
        let fresh = crate::boolean::replaced(s.document(), s.regions());
        assert_eq!(*s.replaced(), fresh);
    }
}

#[cfg(test)]
mod one_search_883 {
    use super::*;
    use crate::boolean::{Boolean, BooleanResult};
    use crate::{Geom, Style};

    fn circle(s: &mut Sketcher, x: f64, r: f64) {
        let mut add = |geom| {
            s.apply(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                style: Style::default(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let center = add(Geom::Point {
            pos: Vec2::new(x, 0.0),
        });
        add(Geom::Circle { center, radius: r });
    }

    /// A shape drawn over a joined shape's outline changes its source's face, and the
    /// two ways sources follow are both taken: one search after them, not one
    /// after each.
    #[test]
    fn moving_the_sources_searches_once() {
        let mut s = Sketcher::new(Document::new());
        circle(&mut s, 0.0, 10.0);
        circle(&mut s, 12.0, 10.0);
        let keys: Vec<_> = s.regions().iter().map(|r| r.key.clone()).collect();
        s.apply(&Command::AddBoolean {
            boolean: Boolean {
                op: locus_region::BoolOp::Union,
                targets: keys,
                tools: Vec::new(),
                result: Some(BooleanResult {
                    style: Style::default(),
                    keep_sources: false,
                    fill_over: false,
                }),
                follow: None,
                picked: None,
                old_search: false,
            },
        })
        .unwrap();
        let center = s
            .apply(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                style: Style::default(),
                geom: Geom::Point {
                    pos: Vec2::new(-10.0, 0.0),
                },
            })
            .unwrap()
            .entities[0];
        let was = s.document().booleans().clone();
        let before = s.detections.load(std::sync::atomic::Ordering::Relaxed);
        s.apply(&Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style: Style::default(),
            geom: Geom::Circle {
                center,
                radius: 2.0,
            },
        })
        .unwrap();
        let searches = s.detections.load(std::sync::atomic::Ordering::Relaxed) - before;
        assert_ne!(s.document().booleans(), &was, "the sources moved");
        assert_eq!(searches, 2);
        let (_, b) = s.document().booleans().iter().next().unwrap();
        assert!(b.evaluate(s.regions(), &[]).is_ok());
        s.undo().unwrap();
        assert_eq!(s.document().booleans(), &was);
    }
}

#[cfg(test)]
mod one_search_1041 {
    use super::*;
    use crate::boolean::{Boolean, BooleanResult};
    use crate::{Geom, Style};

    fn joined() -> Document {
        let mut s = Sketcher::new(Document::new());
        for x in [0.0, 12.0] {
            let mut add = |geom| {
                s.apply(&Command::AddEntity {
                    layer: Document::default_layer(),
                    construction: false,
                    style: Style::default(),
                    geom,
                })
                .unwrap()
                .entities[0]
            };
            let center = add(Geom::Point {
                pos: Vec2::new(x, 0.0),
            });
            add(Geom::Circle {
                center,
                radius: 10.0,
            });
        }
        let targets: Vec<_> = s.regions().iter().map(|r| r.key.clone()).collect();
        s.apply(&Command::AddBoolean {
            boolean: Boolean {
                op: locus_region::BoolOp::Union,
                targets,
                tools: Vec::new(),
                result: Some(BooleanResult {
                    style: Style::default(),
                    keep_sources: false,
                    fill_over: false,
                }),
                follow: None,
                picked: None,
                old_search: false,
            },
        })
        .unwrap();
        s.into_document()
    }

    /// Opening searches a drawing once: the search made while reading it is
    /// the sketcher's, and gives what a sketcher made afresh gives.
    #[test]
    fn opening_takes_the_search_reading_made() {
        let text = crate::file::save(&joined()).unwrap();
        let (loaded, _) = crate::file::load_to_open(&text, &|_| true).unwrap();
        let before = loaded.search.as_ref().unwrap().searched.len();
        assert!(before > 0);
        let opened = Sketcher::open(loaded);
        assert_eq!(opened.pieces.lock().unwrap().searched.len(), before);
        let fresh = Sketcher::new(crate::file::load(&text).unwrap());
        assert_eq!(opened.regions(), fresh.regions());
        assert_eq!(opened.document(), fresh.document());
        assert_eq!(opened.replaced(), fresh.replaced());
        assert_eq!(opened.region_mismatches(), 0);
    }

    /// A file from before v55 is changed after it is searched (#870), so
    /// the search isn't handed on.
    #[test]
    fn an_old_drawing_is_searched_again() {
        let text = include_str!("../tests/fixtures/v54/plate.locus");
        assert!(text.contains("format_version: 54"));
        let (loaded, _) = crate::file::load_to_open(text, &|_| true).unwrap();
        assert!(!loaded.document.booleans.is_empty());
        assert!(loaded.search.is_none());
    }

    /// A source the file had lost is repaired on reading, and then the
    /// sketcher searches for itself.
    #[test]
    fn a_repaired_drawing_is_searched_again() {
        let mut doc = joined();
        assert!(crate::boolean::repair_sources(&mut doc).is_some());
        let (&id, b) = doc.booleans.iter().next().unwrap();
        let mut lost = b.clone();
        lost.targets[0].index = 7;
        doc.booleans.insert(id, lost.clone());
        let search = crate::boolean::repair_sources(&mut doc);
        assert_ne!(doc.booleans[&id], lost, "repaired");
        assert!(search.is_none());
    }
}

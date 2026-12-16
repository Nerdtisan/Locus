// SPDX-License-Identifier: AGPL-3.0-or-later
//! Rectangular and Circular Pattern tools (#221, design §6.8, SPEC
//! §6.2.1, ADR 0011).
//!
//! One dialog with two tabs works on the selection, which can be made
//! before or while the tool is active. Everything can also be set on the
//! canvas, with a live preview of the copies:
//! - an arrowhead on each direction drags its spacing;
//! - a count handle one spacing beyond the last copy drags the count, and
//!   − / + beside the arrow step it (#337);
//! - for a circular pattern, a knob at the end of the arc drags the total
//!   angle, snapping to 360° near a full turn; a handle on the second copy
//!   drags the count, with − / + to step it.
//!
//! Clicking a handle focuses its value in the dialog (#337, design §6.8).
//!
//! The dialog and the handles are one set of values. Enter or OK adds the
//! recipe as one command (§11), and its count, spacing and angle stay
//! editable as labels on the canvas.

use crate::hit;
use crate::modify_tool::Modify;
use crate::render::Frame;
use crate::scene::Shape;
use crate::settings::Units;
use crate::state::{AppState, format_value, parse_number, to_stored};
use crate::theme::DragStep;
use egui::{Align2, FontId, PointerButton, Pos2, Rect, Stroke, Vec2 as EVec2};
use locus_doc::{Axis, Command, Document, Editor, EntityId, Geom, LinearDir, RecipeKind};
use locus_geom::Vec2;

const GRAB_PT: f32 = 11.0;
/// The − / + buttons: their size and their distance from the handle.
const BUTTON_PT: f32 = 9.0;
const BUTTON_OFF_PT: f32 = 22.0;

/// What the next click on the canvas picks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatternPick {
    /// Objects: clicks and boxes select, as in Select.
    Objects,
    /// The circular pattern's centre point.
    Centre,
    /// A line for direction 1 or 2.
    Direction(u8),
}

/// A canvas handle: dragged, or the value a click on it focuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drag {
    /// Direction 1 or 2's spacing (its arrow).
    Spacing(u8),
    /// Direction 1 or 2's count (the ring beyond the last copy).
    Count(u8),
    /// The circular pattern's total angle (the knob at the arc's end).
    Angle,
    /// The circular pattern's count (the ring on the second copy).
    CircCount,
}

/// The pattern being set up (persists between uses, like tool options).
#[derive(Clone, Debug)]
pub struct PatternDraft {
    pub axis1: Axis,
    pub count1: String,
    pub spacing1: String,
    /// Direction 1 goes both ways from the source (#371).
    pub symmetric: bool,
    /// Direction 2 goes both ways too (#371).
    pub symmetric2: bool,
    pub second: bool,
    pub axis2: Axis,
    pub count2: String,
    pub spacing2: String,
    pub centre: Option<EntityId>,
    pub c_count: String,
    pub c_angle: String,
    pub rotate: bool,
    /// Circular: the copies run both ways from the source (#588).
    pub c_symmetric: bool,
    /// What the copies take from their source (#536).
    pub include_fill: bool,
    pub include_style: bool,
    /// Circular: a centre click away from any point lands on the nearest
    /// grid point, where a point is added for it (#368).
    pub centre_on_grid: bool,
    pub pick: PatternPick,
    drag: Option<Drag>,
    /// A handle was clicked: the dialog focuses its field (#337).
    pub focus: Option<Drag>,
    /// The preview for a key (the scene and the command's debug text), or
    /// why the pattern would be refused (#588).
    preview: Option<(String, Result<Vec<Shape>, String>)>,
}

impl Default for PatternDraft {
    fn default() -> Self {
        Self {
            axis1: Axis::X,
            count1: "3".to_owned(),
            spacing1: "20".to_owned(),
            symmetric: false,
            symmetric2: false,
            second: false,
            axis2: Axis::Y,
            count2: "2".to_owned(),
            spacing2: "20".to_owned(),
            centre: None,
            c_count: "6".to_owned(),
            c_angle: "360".to_owned(),
            rotate: true,
            c_symmetric: false,
            include_fill: true,
            include_style: true,
            centre_on_grid: false,
            pick: PatternPick::Objects,
            drag: None,
            focus: None,
            preview: None,
        }
    }
}

impl PatternDraft {
    /// The recipe kind, with spacings stored in mm (`to_stored`).
    pub fn kind(&self, circular: bool, units: Units) -> Option<RecipeKind> {
        let dir = |axis: &Axis, count: &str, spacing: &str, symmetric: bool| LinearDir {
            axis: axis.clone(),
            count: count.trim().to_owned(),
            spacing: to_stored(spacing, units),
            symmetric,
        };
        if circular {
            Some(RecipeKind::Circular {
                centre: self.centre?,
                count: self.c_count.trim().to_owned(),
                angle: self.c_angle.trim().to_owned(),
                symmetric: self.c_symmetric,
                rotate: self.rotate,
            })
        } else {
            Some(RecipeKind::Linear {
                dir1: dir(&self.axis1, &self.count1, &self.spacing1, self.symmetric),
                dir2: self
                    .second
                    .then(|| dir(&self.axis2, &self.count2, &self.spacing2, self.symmetric2)),
            })
        }
    }

    /// A fresh run of the tool (#382): the values persist, like tool
    /// options, but a half-finished pick, drag or focus never does. A
    /// direction-line pick left on would keep the canvas in pick mode, so
    /// no handle could be dragged in any later pattern.
    pub fn begin(&mut self) {
        self.pick = PatternPick::Objects;
        self.drag = None;
        self.focus = None;
    }

    /// The direction-`n` line button (#382): starts picking a line, and a
    /// second press stops, as Fusion's selection buttons do.
    pub fn toggle_line_pick(&mut self, n: u8) {
        self.pick = if self.pick == PatternPick::Direction(n) {
            PatternPick::Objects
        } else {
            PatternPick::Direction(n)
        };
    }

    /// Esc: leave a centre or line pick. `false` when nothing was being
    /// picked, so Esc closes the tool instead.
    pub fn cancel_pick(&mut self) -> bool {
        let picking = self.pick != PatternPick::Objects;
        self.pick = PatternPick::Objects;
        picking
    }

    fn count_mut(&mut self, which: u8) -> &mut String {
        match which {
            1 => &mut self.count1,
            2 => &mut self.count2,
            _ => &mut self.c_count,
        }
    }
}

/// `spacing` made to point the chosen way along a picked line (#410):
/// negative towards the line's start. Expressions get a leading minus.
fn signed_spacing(spacing: &str, towards_start: bool) -> String {
    let t = spacing.trim();
    let (negative, bare) = match t.strip_prefix('-') {
        Some(rest) => (true, rest.trim()),
        None => (false, t),
    };
    if negative == towards_start {
        return t.to_owned();
    }
    let simple = bare.chars().all(|c| c.is_ascii_digit() || c == '.');
    match (towards_start, simple) {
        (true, true) => format!("-{bare}"),
        (true, false) => format!("-({bare})"),
        (false, _) => bare.to_owned(),
    }
}

/// Most copies a handle drag sets in one direction (SPEC §6.2.1 caps a
/// whole pattern at `MAX_INSTANCES`; the recipe refuses more).
const MAX_COUNT: usize = 1000;

/// The angle between circular copies: a full turn shares it among all `n`,
/// a partial sweep among the `n - 1` gaps (as `locus_doc` lays them out).
fn circ_step(sweep: f64, n: i64) -> f64 {
    let full = sweep.abs() >= std::f64::consts::TAU - 1e-9;
    if full || n < 2 {
        sweep / n.max(1) as f64
    } else {
        sweep / (n - 1) as f64
    }
}

/// `text` as a whole number, if it is one.
fn int(text: &str) -> Option<i64> {
    text.trim().parse::<i64>().ok()
}

/// Step a count field by `by`, keeping it at least 2 (a pattern of one is
/// no pattern). An expression count is replaced by its evaluated value.
fn step_count(text: &mut String, by: i64, doc: &Document) {
    let now = int(text).or_else(|| {
        locus_doc::expr::evaluate(text, doc.parameters())
            .ok()
            .map(|v| v.round() as i64)
    });
    if let Some(n) = now {
        *text = (n + by).max(2).to_string();
    }
}

/// The copies a recipe would make, from a scratch copy of the document;
/// nothing when it would be refused.
pub(crate) fn recipe_preview(doc: &Document, cmd: &Command) -> Vec<Shape> {
    try_recipe_preview(doc, cmd).unwrap_or_default()
}

/// [`recipe_preview`], or why the document refuses the recipe (#588).
pub(super) fn try_recipe_preview(doc: &Document, cmd: &Command) -> Result<Vec<Shape>, String> {
    let first_new = doc.next_id();
    let mut ed = Editor::new(doc.clone());
    ed.apply(cmd).map_err(|e| e.to_string())?;
    let after = ed.document();
    // Patterned points have no outline of their own: dots (#588).
    let points = match cmd {
        Command::AddRecipe { sources, .. } => sources.as_slice(),
        Command::Compound { commands, .. } => match commands.first() {
            Some(Command::AddRecipe { sources, .. }) => sources.as_slice(),
            _ => &[],
        },
        _ => &[],
    }
    .iter()
    .all(|id| {
        doc.entity(*id)
            .is_some_and(|e| matches!(e.geom, Geom::Point { .. }))
    });
    Ok(after
        .entities()
        .iter()
        .filter(|(id, _)| id.get() >= first_new)
        .flat_map(|(id, e)| match e.geom {
            Geom::Line { .. } => after.line(id).map(Shape::Line).into_iter().collect(),
            Geom::Arc { .. } => after.arc(id).map(Shape::Arc).into_iter().collect(),
            Geom::Circle { .. } => after.circle(id).map(Shape::Circle).into_iter().collect(),
            Geom::Bezier { .. } => after.cubic(id).map(Shape::Cubic).into_iter().collect(),
            // Copies of a text preview as their outline (#364).
            Geom::Text { .. } => after
                .text_geometry(id)
                .map(|g| crate::scene::text_shapes(&g))
                .unwrap_or_default(),
            Geom::Point { pos } if points => vec![Shape::Point(pos)],
            _ => Vec::new(),
        })
        .collect())
}

/// Where the handles are, in world mm.
#[derive(Clone, Copy, Debug)]
struct Handles {
    /// The selection's centre: where direction arrows start.
    start: Vec2,
    /// Each direction's unit vector, spacing and count (direction 2 only
    /// when used).
    dirs: [Option<(Vec2, f64, i64)>; 2],
    /// Circular: centre, radius to the selection, start angle, total sweep
    /// (radians) and count.
    arc: Option<(Vec2, f64, f64, f64, i64)>,
    /// Circular and symmetric: how far the sweep starts before the source,
    /// radians (#588).
    back: f64,
}

/// How many of `n` symmetric copies come before the source, as `locus_doc`
/// lays them out.
fn before(n: i64) -> i64 {
    (n - 1).max(0) / 2
}

impl AppState {
    /// The pattern tool active: false for rectangular, true for circular.
    pub(crate) fn pattern_kind(&self) -> Option<bool> {
        match self.modify() {
            Some(Modify::Pattern(c)) => Some(c),
            _ => None,
        }
    }

    fn new_pattern_command(&self, circular: bool, units: Units) -> Result<Command, String> {
        let sources: Vec<EntityId> = self.selection.items.iter().collect();
        if sources.is_empty() {
            return Err("Select the objects to pattern".to_owned());
        }
        let kind = self
            .tools
            .pattern
            .kind(circular, units)
            .ok_or_else(|| "Pick the centre point".to_owned())?;
        let d = &self.tools.pattern;
        let (fill, style) = (d.include_fill, d.include_style);
        let add = Command::AddRecipe { kind, sources };
        Ok(crate::views::recipes::with_include(
            self.doc.sketcher.document(),
            add,
            fill,
            style,
            true,
        ))
    }

    fn pattern_handles(&self, circular: bool, units: Units) -> Option<Handles> {
        let doc = self.doc.sketcher.document();
        let start = self.selection_center()?;
        let d = &self.tools.pattern;
        let num = |t: &str| {
            parse_number(t)
                .map(|v| if units == Units::Inch { v * 25.4 } else { v })
                .or_else(|| locus_doc::expr::evaluate(t, doc.parameters()).ok())
        };
        let count = |t: &str| {
            locus_doc::expr::evaluate(t, doc.parameters())
                .ok()
                .map(|v| v.round() as i64)
        };
        let axis = |a: &Axis| match a {
            Axis::X => Some(Vec2::new(1.0, 0.0)),
            Axis::Y => Some(Vec2::new(0.0, 1.0)),
            Axis::Line(id) => doc
                .line(*id)
                .and_then(|l| (l.b - l.a).normalized(f64::EPSILON)),
        };
        if circular {
            let c = doc.point_pos(d.centre?)?;
            let r = start.distance(c);
            let a0 = (start - c).y.atan2((start - c).x);
            // Degrees, whatever the length unit.
            let sweep = parse_number(&d.c_angle)
                .or_else(|| locus_doc::expr::evaluate(&d.c_angle, doc.parameters()).ok())?
                .to_radians();
            let n = count(&d.c_count)?;
            let full = sweep.abs() >= std::f64::consts::TAU - 1e-9;
            let back = if d.c_symmetric && !full {
                circ_step(sweep, n) * before(n) as f64
            } else {
                0.0
            };
            return Some(Handles {
                start,
                dirs: [None, None],
                arc: Some((c, r, a0, sweep, n)),
                back,
            });
        }
        let one = |a: &Axis, s: &str, n: &str| Some((axis(a)?, num(s)?, count(n)?));
        Some(Handles {
            start,
            dirs: [
                one(&d.axis1, &d.spacing1, &d.count1),
                d.second
                    .then(|| one(&d.axis2, &d.spacing2, &d.count2))
                    .flatten(),
            ],
            arc: None,
            back: 0.0,
        })
    }

    /// The count handles (#337), in screen points: one spacing beyond
    /// each direction's last copy, and on a circular pattern's second copy.
    fn count_spots(&self, h: &Handles, rect: Rect) -> Vec<(Drag, Pos2)> {
        let cam = &self.view.camera;
        let s = |p: Vec2| cam.to_screen(p, rect);
        let mut out = Vec::new();
        for (i, d) in h.dirs.iter().enumerate() {
            if let Some((v, spacing, n)) = *d {
                let at = h.start + v * spacing * n.max(1) as f64;
                out.push((Drag::Count(i as u8 + 1), s(at)));
            }
        }
        if let Some((c, r, a0, sweep, n)) = h.arc {
            let a = a0 + circ_step(sweep, n);
            out.push((Drag::CircCount, s(c + Vec2::new(a.cos(), a.sin()) * r)));
        }
        out
    }

    /// The handle under screen point `p`: a drag target or a count ring.
    fn pattern_handle_at(&self, h: &Handles, rect: Rect, p: Pos2) -> Option<Drag> {
        self.pattern_spots(h, rect)
            .into_iter()
            .find_map(|(d, _, tip, ..)| d.filter(|_| tip.distance(p) <= GRAB_PT))
            .or_else(|| {
                self.count_spots(h, rect)
                    .into_iter()
                    .find(|(_, at)| at.distance(p) <= GRAB_PT)
                    .map(|(d, _)| d)
            })
    }

    /// Screen spots of the handles: (what, tip, minus, plus).
    fn pattern_spots(&self, h: &Handles, rect: Rect) -> Vec<(Option<Drag>, u8, Pos2, Pos2, Pos2)> {
        let cam = &self.view.camera;
        let s = |p: Vec2| cam.to_screen(p, rect);
        let mut out = Vec::new();
        for (i, d) in h.dirs.iter().enumerate() {
            let Some((v, spacing, n)) = *d else {
                continue;
            };
            let reach = spacing * (n.max(2) - 1) as f64;
            let tip = s(h.start + v * reach);
            let dir = (s(h.start + v) - s(h.start)).normalized();
            let side = EVec2::new(-dir.y, dir.x) * BUTTON_OFF_PT;
            let w = i as u8 + 1;
            out.push((
                Some(Drag::Spacing(w)),
                w,
                tip,
                tip + side - dir * 12.0,
                tip + side + dir * 12.0,
            ));
        }
        if let Some((c, r, a0, sweep, _)) = h.arc {
            let last = a0 - h.back + sweep;
            let end = c + Vec2::new(last.cos(), last.sin()) * r;
            let tip = s(end);
            let out_dir = (tip - s(c)).normalized();
            let a = tip + out_dir * BUTTON_OFF_PT;
            let side = EVec2::new(-out_dir.y, out_dir.x) * 12.0;
            out.push((Some(Drag::Angle), 0, tip, a - side, a + side));
        }
        out
    }

    /// Pointer input while a pattern tool is active.
    pub(crate) fn pattern_input(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        rect: Rect,
        units: Units,
        circular: bool,
    ) {
        use egui::{Key, Modifiers};
        // Esc leaves a pick wherever the pointer is, unless a field is
        // being typed in (#382): the pick mode must never be a trap.
        let typing = ui.ctx().memory(|m| m.focused().is_some());
        if self.tools.pattern.pick != PatternPick::Objects
            && !typing
            && ui
                .ctx()
                .input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        {
            self.tools.pattern.cancel_pick();
            return;
        }
        if super::dialog::takes_keys(ui.ctx(), resp.hovered()) {
            let (esc, enter) = ui.ctx().input_mut(|i| {
                (
                    i.consume_key(Modifiers::NONE, Key::Escape),
                    i.consume_key(Modifiers::NONE, Key::Enter),
                )
            });
            if esc {
                if !self.tools.pattern.cancel_pick() {
                    self.set_tool(crate::tools::Tool::Select);
                }
                return;
            }
            if enter {
                self.pattern_ok(circular, units);
                return;
            }
        }
        let tol = self.view.tol_pt / self.view.camera.pt_per_mm;
        let world = |p: Pos2| self.view.camera.to_world(p, rect);
        // Picking a centre point or a direction line.
        match self.tools.pattern.pick {
            PatternPick::Objects => {}
            pick => {
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
                }
                // For the grid-centre ring (#368).
                self.tools.cursor = resp.hover_pos().map(|p| crate::tools::Pick::free(world(p)));
                if resp.clicked_by(PointerButton::Primary)
                    && let Some(p) = resp.interact_pointer_pos()
                {
                    let w = world(p);
                    let items = &self.doc.scene.items;
                    match pick {
                        PatternPick::Centre => {
                            if let Some((id, _)) = hit::pick_point(items, w, tol) {
                                self.tools.pattern.centre = Some(id);
                                self.tools.pattern.pick = PatternPick::Objects;
                            } else if self.tools.pattern.centre_on_grid {
                                self.centre_on_grid_point(w);
                            } else {
                                self.doc.notice = Some(
                                    "Click a point for the centre, or tick Snap centre to grid"
                                        .to_owned(),
                                );
                            }
                        }
                        PatternPick::Direction(n) => {
                            let line = hit::pick_curve(items, w, tol)
                                .filter(|id| self.doc.sketcher.document().line(*id).is_some());
                            if let Some(id) = line {
                                // The copies run towards the end nearer the
                                // click (#410): the line's own direction, or
                                // against it as a negative spacing.
                                let towards_start = self
                                    .doc
                                    .sketcher
                                    .document()
                                    .line(id)
                                    .is_some_and(|l| w.distance(l.a) < w.distance(l.b));
                                let d = &mut self.tools.pattern;
                                let spacing = if n == 1 {
                                    d.axis1 = Axis::Line(id);
                                    &mut d.spacing1
                                } else {
                                    d.axis2 = Axis::Line(id);
                                    &mut d.spacing2
                                };
                                *spacing = signed_spacing(spacing, towards_start);
                                self.tools.pattern.pick = PatternPick::Objects;
                            } else {
                                self.doc.notice = Some("Click a line for the direction".to_owned());
                            }
                        }
                        PatternPick::Objects => {}
                    }
                }
                return;
            }
        }
        let Some(h) = self.pattern_handles(circular, units) else {
            self.pick_and_select(ui, resp, rect, units, false);
            return;
        };
        let spots = self.pattern_spots(&h, rect);
        let press = super::press_pos(ui, resp);
        let near = |a: Pos2, b: Pos2, r: f32| a.distance(b) <= r;
        let under_press = press.and_then(|o| self.pattern_handle_at(&h, rect, o));
        if resp.drag_started_by(PointerButton::Primary)
            && let Some(d) = under_press
        {
            self.tools.pattern.drag = Some(d);
        }
        if let Some(drag) = self.tools.pattern.drag {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            if let Some(p) = resp.interact_pointer_pos() {
                let w = world(p);
                let coarse = ui.input(|i| i.modifiers.shift);
                self.pattern_drag(drag, &h, w, coarse, units);
            }
            if !resp.dragged_by(PointerButton::Primary) {
                self.tools.pattern.drag = None;
            }
            return;
        }
        let on_button = press.and_then(|o| {
            spots.iter().find_map(|(_, which, _, minus, plus)| {
                if near(o, *minus, BUTTON_PT + 2.0) {
                    Some((*which, -1))
                } else if near(o, *plus, BUTTON_PT + 2.0) {
                    Some((*which, 1))
                } else {
                    None
                }
            })
        });
        let on_handle = under_press.is_some();
        if let Some(hp) = resp.hover_pos()
            && (self.pattern_handle_at(&h, rect, hp).is_some()
                || spots
                    .iter()
                    .any(|s| near(hp, s.3, BUTTON_PT + 2.0) || near(hp, s.4, BUTTON_PT + 2.0)))
        {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        // A click on a handle focuses its value in the dialog (#337).
        if resp.clicked_by(PointerButton::Primary)
            && let Some(d) = under_press
        {
            self.tools.pattern.focus = Some(d);
            return;
        }
        if resp.clicked_by(PointerButton::Primary)
            && let Some((which, by)) = on_button
        {
            let doc = self.doc.sketcher.document().clone();
            step_count(self.tools.pattern.count_mut(which), by, &doc);
            return;
        }
        if on_button.is_none() && !on_handle {
            self.pick_and_select(ui, resp, rect, units, false);
        }
    }

    /// The grid point nearest `w`, at the grid step the user sees (#368).
    pub(crate) fn grid_point(&self, w: Vec2) -> Vec2 {
        let step = crate::grid::minor_step(self.view.camera.pt_per_mm).0;
        Vec2::new((w.x / step).round() * step, (w.y / step).round() * step)
    }

    /// Make the grid point nearest `w` the circular pattern's centre: an
    /// existing point there, or a new point added for it (one undo step).
    pub(crate) fn centre_on_grid_point(&mut self, w: Vec2) {
        let g = self.grid_point(w);
        let doc = self.doc.sketcher.document();
        let existing = doc
            .entities()
            .iter()
            .find(|(id, e)| {
                matches!(e.geom, Geom::Point { .. })
                    && doc.point_pos(*id).is_some_and(|p| p.distance(g) < 1e-9)
            })
            .map(|(id, _)| id);
        let id = match existing {
            Some(id) => Some(id),
            None => {
                let id = EntityId::new(doc.next_id());
                let added = self.apply_reporting(&Command::AddEntity {
                    layer: self.active_layer(),
                    construction: false,
                    geom: Geom::Point { pos: g },
                    style: Default::default(),
                });
                added.then_some(id)
            }
        };
        if let Some(id) = id {
            self.tools.pattern.centre = Some(id);
            self.tools.pattern.pick = PatternPick::Objects;
        }
    }

    /// Drag a handle to `w`: spacing along its direction (0.1 mm, 1 mm with
    /// Shift), or the circular sweep (1°, 15° with Shift; 360° near a full
    /// turn).
    fn pattern_drag(&mut self, drag: Drag, h: &Handles, w: Vec2, coarse: bool, units: Units) {
        let d = &mut self.tools.pattern;
        match drag {
            Drag::Spacing(which) => {
                let Some((v, _, n)) = h.dirs[usize::from(which) - 1] else {
                    return;
                };
                let step = if coarse { 1.0 } else { 0.1 };
                let along = (w - h.start).dot(v) / (n.max(2) - 1) as f64;
                let mm = (along / step).round() * step;
                if mm != 0.0 {
                    let text = format_value(mm, false, units);
                    if which == 1 {
                        d.spacing1 = text;
                    } else {
                        d.spacing2 = text;
                    }
                }
            }
            Drag::Count(which) => {
                let Some((v, spacing, _)) = h.dirs[usize::from(which) - 1] else {
                    return;
                };
                if spacing.abs() < f64::EPSILON {
                    return;
                }
                // The ring sits at index `count`: where it lands is the count.
                let along = (w - h.start).dot(v) / spacing;
                let n = along.round().clamp(1.0, MAX_COUNT as f64) as i64;
                *d.count_mut(which) = n.to_string();
            }
            Drag::CircCount => {
                let Some((c, _, a0, sweep, _)) = h.arc else {
                    return;
                };
                let full = sweep.abs() >= std::f64::consts::TAU - 1e-9;
                let a = (w - c).y.atan2((w - c).x);
                // The angle from the first copy to the ring, the same way
                // round as the sweep.
                let mut step = (a - a0).rem_euclid(std::f64::consts::TAU);
                if sweep < 0.0 {
                    step -= std::f64::consts::TAU;
                }
                if step.abs() < 1e-3 {
                    return;
                }
                let gaps = (sweep / step).round().max(1.0);
                let n = if full { gaps } else { gaps + 1.0 };
                let n = n.clamp(2.0, MAX_COUNT as f64) as i64;
                d.c_count = n.to_string();
            }
            Drag::Angle => {
                let Some((c, _, a0, _, n)) = h.arc else {
                    return;
                };
                let a = (w - c).y.atan2((w - c).x);
                let mut deg = (a - a0).to_degrees().rem_euclid(360.0);
                // The knob is at the last copy; symmetric, only part of the
                // sweep lies that way.
                let after = n - 1 - before(n);
                if d.c_symmetric && after > 0 {
                    deg = (deg * (n - 1) as f64 / after as f64).min(360.0);
                }
                let step = if coarse { 15.0 } else { 1.0 };
                deg = (deg / step).round() * step;
                if deg < 5.0 || deg > 355.0 {
                    deg = 360.0;
                }
                d.c_angle = format!("{deg}");
            }
        }
    }

    /// Enter / OK: add the pattern as one undo step, then back to Select.
    pub(crate) fn pattern_ok(&mut self, circular: bool, units: Units) -> bool {
        let cmd = match self.new_pattern_command(circular, units) {
            Ok(c) => c,
            Err(why) => {
                self.doc.notice = Some(why);
                return false;
            }
        };
        if self.apply_reporting(&cmd) {
            self.selection.items.clear();
            self.tools.pattern.preview = None;
            self.set_tool(crate::tools::Tool::Select);
            true
        } else {
            false
        }
    }

    /// Recompute the preview when the values or the selection changed.
    pub(crate) fn refresh_pattern_preview(&mut self, circular: bool, units: Units) {
        let Ok(cmd) = self.new_pattern_command(circular, units) else {
            self.tools.pattern.preview = None;
            return;
        };
        // The sketch can change under the tool (undo): then it is stale.
        let key = format!("{} {cmd:?}", self.doc.scene_stamp);
        if self
            .tools
            .pattern
            .preview
            .as_ref()
            .is_some_and(|(k, _)| *k == key)
        {
            return;
        }
        let shapes = try_recipe_preview(self.doc.sketcher.document(), &cmd);
        self.tools.pattern.preview = Some((key, shapes));
    }

    /// The preview, the handles and their read-outs.
    pub(crate) fn draw_pattern_draft(&self, frame: &Frame<'_>, circular: bool) {
        if let Some((_, Ok(shapes))) = &self.tools.pattern.preview {
            frame.draw_preview(shapes);
        }
        // Where a centre click would land on the grid (#368).
        if circular
            && self.tools.pattern.pick == PatternPick::Centre
            && self.tools.pattern.centre_on_grid
            && let Some(c) = self.tools.cursor
        {
            frame.draw_snap(self.grid_point(c.pos));
        }
        let Some(h) = self.pattern_handles(circular, frame.units) else {
            return;
        };
        let p = frame.painter;
        let c = frame.pal.selected;
        let s = |w: Vec2| frame.view.to_screen(w, frame.rect);
        let font = FontId::monospace(13.0);
        for (i, d) in h.dirs.iter().enumerate() {
            let Some((v, spacing, n)) = *d else {
                continue;
            };
            let base = s(h.start);
            let tip = s(h.start + v * spacing * (n.max(2) - 1) as f64);
            let dir = (tip - base).normalized();
            p.line_segment([base, tip], Stroke::new(2.0, c));
            let side = EVec2::new(-dir.y, dir.x) * 6.0;
            p.add(egui::Shape::convex_polygon(
                vec![tip + dir * 12.0, tip + side, tip - side],
                c,
                Stroke::NONE,
            ));
            // Above the arrow: the count ring sits ahead of it and the
            // − / + buttons below.
            p.text(
                tip - EVec2::new(-dir.y, dir.x) * 14.0,
                Align2::CENTER_BOTTOM,
                format!("{n} × {}", frame.units.format_len(spacing)),
                font.clone(),
                frame.pal.hover,
            );
            let _ = i;
        }
        if let Some((cc, r, a0, sweep, n)) = h.arc {
            let steps = 64;
            let pts: Vec<Pos2> = (0..=steps)
                .map(|k| {
                    let a = a0 - h.back + sweep * f64::from(k) / f64::from(steps);
                    s(cc + Vec2::new(a.cos(), a.sin()) * r)
                })
                .collect();
            p.add(egui::Shape::line(pts, Stroke::new(1.5, c)));
            p.circle_filled(s(cc), 3.0, c);
            let last = a0 - h.back + sweep;
            let end = s(cc + Vec2::new(last.cos(), last.sin()) * r);
            p.circle_filled(end, 7.0, c);
            p.text(
                end + EVec2::new(10.0, -14.0),
                Align2::LEFT_BOTTOM,
                format!("{n} × {:.1}°", sweep.to_degrees()),
                font,
                frame.pal.hover,
            );
        }
        // The count rings (#337), filled while dragged.
        for (d, at) in self.count_spots(&h, frame.rect) {
            let live = self.tools.pattern.drag == Some(d);
            p.circle_filled(at, 6.0, frame.pal.background);
            p.circle_stroke(at, 6.0, Stroke::new(1.8, c));
            if live {
                p.circle_filled(at, 3.5, c);
            }
        }
        // − / + beside each handle.
        for (_, _, _, minus, plus) in self.pattern_spots(&h, frame.rect) {
            for (at, label) in [(minus, "−"), (plus, "+")] {
                let r = Rect::from_center_size(at, EVec2::splat(BUTTON_PT * 2.0));
                p.rect_filled(r, 3.0, frame.pal.background);
                p.rect_stroke(r, 3.0, Stroke::new(1.2, c), egui::StrokeKind::Inside);
                p.text(
                    at,
                    Align2::CENTER_CENTER,
                    label,
                    FontId::proportional(14.0),
                    c,
                );
            }
        }
    }

    /// The Pattern command dialog: Rectangular | Circular, the objects, the
    /// fields, OK and Cancel.
    pub(crate) fn pattern_dialog(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        circular: bool,
        units: Units,
    ) {
        let selected = self.selection.items.iter().count();
        // A pattern the document refuses says why and can't be added (#588).
        let refused = match &self.tools.pattern.preview {
            Some((_, Err(why))) => Some(why.clone()),
            _ => None,
        };
        let error = self.new_pattern_command(circular, units).err().or(refused);
        // The selection may be points only: they aren't curves.
        let doc = self.doc.sketcher.document();
        let points = selected > 0
            && self.selection.items.iter().all(|id| {
                doc.entity(id)
                    .is_some_and(|e| matches!(e.geom, Geom::Point { .. }))
            });
        let (mut ok, mut cancel, mut switch) = (false, false, None);
        let unit = units.label();
        let mut clear = false;
        let icon = if circular {
            "sketch.pattern_circ"
        } else {
            "sketch.pattern_rect"
        };
        let header = super::dialog::Header::new(icon, "Pattern");
        super::dialog::command_dialog(
            ui,
            rect,
            header,
            |ui| {
                // Right-to-left: the last option is drawn first.
                switch = super::dialog::segmented(
                    ui,
                    circular,
                    &[(true, "Circular"), (false, "Rectangular")],
                );
            },
            |ui| {
                use super::dialog::{row, segmented, selection};
                let d = &mut self.tools.pattern;
                row(ui, "Objects", |ui| {
                    let text = if selected == 0 {
                        "Select geometry".to_owned()
                    } else if points {
                        super::dialog::count(selected, "point", "points")
                    } else {
                        super::dialog::count(selected, "curve", "curves")
                    };
                    let objects = d.pick == PatternPick::Objects;
                    let (pick, x) = selection(ui, &text, selected > 0, objects && selected == 0);
                    if pick {
                        d.pick = PatternPick::Objects;
                    }
                    clear = x;
                });
                let focus = d.focus.take();
                let field = |ui: &mut egui::Ui, text: &mut String, w: f32, me: Drag| {
                    let r = ui
                        .add(egui::TextEdit::singleline(text).desired_width(w))
                        .on_hover_text("A number, or an expression over parameters");
                    if focus == Some(me) {
                        r.request_focus();
                    }
                    // Drag the number, or click to type (#588).
                    let step = match me {
                        Drag::Count(_) | Drag::CircCount => DragStep::count(2.0),
                        Drag::Angle => DragStep::degrees(),
                        Drag::Spacing(_) => DragStep::length(units, -1e6),
                    };
                    crate::theme::drag_text(ui, &r, text, step);
                    r
                };
                if circular {
                    row(ui, "Centre", |ui| {
                        let picking = d.pick == PatternPick::Centre;
                        let (text, filled) = match d.centre {
                            Some(_) => ("1 point", true),
                            None => ("Pick a point", false),
                        };
                        let (pick, x) = selection(ui, text, filled, picking);
                        if pick {
                            d.pick = if picking {
                                PatternPick::Objects
                            } else {
                                PatternPick::Centre
                            };
                        }
                        if x {
                            d.centre = None;
                            d.pick = PatternPick::Centre;
                        }
                    });
                    row(ui, "", |ui| {
                        crate::theme::checkbox(ui, &mut d.centre_on_grid, "Snap centre to grid")
                            .on_hover_text(
                                "A centre click away from any point lands on the nearest grid point",
                            )
                    });
                    row(ui, "Quantity", |ui| {
                        field(ui, &mut d.c_count, 56.0, Drag::CircCount)
                    });
                    row(ui, "Total angle", |ui| {
                        field(ui, &mut d.c_angle, 72.0, Drag::Angle);
                        ui.weak("°");
                    });
                    row(ui, "Symmetric", |ui| {
                        let opts = [(false, "One way"), (true, "Both ways")];
                        if let Some(v) = segmented(ui, d.c_symmetric, &opts) {
                            d.c_symmetric = v;
                        }
                    });
                    row(ui, "", |ui| {
                        crate::theme::checkbox(ui, &mut d.rotate, "Rotate instances")
                    });
                } else {
                    // Each direction: X, Y or a picked line (#371: Y alone
                    // is one click, not a cycle).
                    for n in [1u8, 2] {
                        let label = if n == 1 { "Direction 1" } else { "Direction 2" };
                        let picking = d.pick == PatternPick::Direction(n);
                        let (pick, x) = row(ui, label, |ui| {
                            if n == 2 {
                                crate::theme::checkbox(ui, &mut d.second, "")
                                    .on_hover_text("Pattern in a second direction too");
                            }
                            let on = n == 1 || d.second;
                            let axis = if n == 1 { &mut d.axis1 } else { &mut d.axis2 };
                            let now = match axis {
                                Axis::X => 0u8,
                                Axis::Y => 1,
                                Axis::Line(_) => 2,
                            };
                            ui.add_enabled_ui(on, |ui| {
                                // X / Y, or a selection box for a line, as
                                // Fusion's Direction field (#382). The box
                                // toggles picking; Esc or a pick ends it.
                                match segmented(ui, now, &[(0, "X"), (1, "Y")]) {
                                    Some(0) => *axis = Axis::X,
                                    Some(_) => *axis = Axis::Y,
                                    None => {}
                                }
                                ui.add_space(6.0);
                                let text = if now == 2 { "1 line" } else { "Pick line" };
                                let (pick, x) = selection(ui, text, now == 2, picking);
                                if x {
                                    *axis = if n == 1 { Axis::X } else { Axis::Y };
                                }
                                (pick, x)
                            })
                            .inner
                        });
                        if x && picking {
                            d.pick = PatternPick::Objects;
                        } else if pick {
                            d.toggle_line_pick(n);
                        }
                    }
                    row(ui, "Quantity", |ui| {
                        field(ui, &mut d.count1, 56.0, Drag::Count(1));
                        ui.add_enabled_ui(d.second, |ui| {
                            field(ui, &mut d.count2, 56.0, Drag::Count(2))
                        });
                    });
                    row(ui, "Distance", |ui| {
                        field(ui, &mut d.spacing1, 64.0, Drag::Spacing(1));
                        ui.add_enabled_ui(d.second, |ui| {
                            field(ui, &mut d.spacing2, 64.0, Drag::Spacing(2))
                        });
                        ui.weak(unit);
                    });
                    // Symmetric each way, per direction or both (#371).
                    row(ui, "Symmetric", |ui| {
                        if d.second {
                            let now = (d.symmetric, d.symmetric2);
                            let opts = [
                                ((false, false), "None"),
                                ((true, false), "Dir 1"),
                                ((false, true), "Dir 2"),
                                ((true, true), "Both"),
                            ];
                            if let Some((a, b)) = segmented(ui, now, &opts) {
                                d.symmetric = a;
                                d.symmetric2 = b;
                            }
                        } else if let Some(v) =
                            segmented(ui, d.symmetric, &[(false, "One way"), (true, "Both ways")])
                        {
                            d.symmetric = v;
                        }
                    });
                }
                // What the copies take from their source (#536).
                row(ui, "Include", |ui| {
                    crate::views::recipes::include_boxes(
                        ui,
                        &mut d.include_fill,
                        &mut d.include_style,
                    );
                });
                match d.pick {
                    PatternPick::Centre => {
                        ui.weak("Click a point on the canvas");
                    }
                    PatternPick::Direction(_) => {
                        ui.weak("Direction: click a line on the canvas (Esc to stop)");
                    }
                    PatternPick::Objects => {}
                }
                ui.weak("Drag a field or the handles, or type a number or expression (pitch/2).");
                if let Some(why) = &error {
                    ui.colored_label(ui.visuals().error_fg_color, why);
                }
                (ok, cancel) = super::dialog::footer(ui, error.as_deref().map_or(Ok(()), Err));
            },
        );
        if clear {
            self.clear_selection();
        }
        if let Some(c) = switch {
            self.set_modify(Modify::Pattern(c));
        } else if ok {
            self.pattern_ok(circular, units);
        } else if cancel {
            self.set_tool(crate::tools::Tool::Select);
        }
    }
}

/// The selection's bounding box, for tests.
#[cfg(test)]
fn bbox_of(shapes: &[Shape]) -> Option<locus_geom::Aabb> {
    shapes
        .iter()
        .map(Shape::bbox)
        .reduce(locus_geom::Aabb::union)
}

#[cfg(test)]
#[allow(clippy::expect_used)] // a missing fixture should fail loudly
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;
    use crate::tool::ToolEvent;
    use crate::tools::{Pick, Tool};

    /// A blank editor with a 20 × 10 rectangle, all of it selected, and the
    /// pattern tool `circular` active.
    fn ready(circular: bool) -> AppState {
        let mut c = AppState::default();
        c.load(Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::ZERO, Vec2::new(20.0, 10.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        let lines: Vec<EntityId> = {
            let doc = c.doc.sketcher.document();
            doc.entities()
                .iter()
                .filter(|(id, _)| doc.line(*id).is_some())
                .map(|(id, _)| id)
                .collect()
        };
        c.selection.items.set_all(lines);
        c.set_modify(Modify::Pattern(circular));
        assert_eq!(c.selection.items.iter().count(), 4, "the selection is kept");
        c
    }

    #[test]
    fn a_rectangular_pattern_previews_then_commits_one_step() {
        let mut c = ready(false);
        c.tools.pattern.count1 = "3".to_owned();
        c.tools.pattern.spacing1 = "30".to_owned();
        c.refresh_pattern_preview(false, Units::Mm);
        let shapes = &c
            .tools
            .pattern
            .preview
            .as_ref()
            .expect("a preview")
            .1
            .as_ref()
            .expect("shapes");
        assert_eq!(shapes.len(), 8, "two copies of four lines");
        let b = bbox_of(shapes).expect("shapes");
        assert!((b.max.x - 80.0).abs() < 1e-6, "{b:?}");
        assert!(
            c.doc.sketcher.document().recipes().is_empty(),
            "nothing yet"
        );
        assert!(c.pattern_ok(false, Units::Mm));
        assert_eq!(c.undo_label(), Some("Add linear pattern"));
        assert_eq!(c.tool(), Tool::Select);
    }

    /// Regression (#221): a profile and its offset, selected together,
    /// pattern as one step (the offset's curves were refused as "driven").
    #[test]
    fn a_profile_with_its_offset_patterns() {
        let mut c = ready(false);
        let lines: Vec<EntityId> = c.selection.items.iter().collect();
        assert!(c.apply_reporting(&Command::AddRecipe {
            kind: RecipeKind::Offset {
                distance: 2.0,
                sharp: true,
                expr: None,
            },
            sources: lines,
        }));
        let all: Vec<EntityId> = {
            let doc = c.doc.sketcher.document();
            doc.entities()
                .iter()
                .filter(|(id, _)| doc.line(*id).is_some())
                .map(|(id, _)| id)
                .collect()
        };
        assert_eq!(all.len(), 8, "the rectangle and its offset");
        c.selection.items.set_all(all);
        c.tools.pattern.count1 = "2".to_owned();
        c.tools.pattern.spacing1 = "40".to_owned();
        assert!(c.pattern_ok(false, Units::Mm), "{:?}", c.doc.notice);
        let doc = c.doc.sketcher.document();
        let pattern = doc
            .recipes()
            .values()
            .find(|r| r.kind.is_pattern())
            .expect("the pattern");
        let copied_lines = pattern
            .instances()
            .filter(|e| doc.line(*e).is_some())
            .count();
        assert_eq!(copied_lines, 8, "the copy has the profile and its offset");
    }

    /// Regression (#382): pressing the direction Line button left the tool
    /// in pick mode for good: it outlived the tool, so in every later
    /// pattern the canvas only waited for a line and no handle moved. Now a
    /// new run starts clean, a second press or Esc (pointer anywhere) stops
    /// picking, and the handles drag again, in real egui frames.
    #[test]
    fn a_direction_line_pick_never_traps_the_tool() {
        use egui::{Event, Key, PointerButton as B, RawInput, pos2, vec2};
        let mut c = ready(false);
        c.tools.pattern.toggle_line_pick(1);
        assert_eq!(c.tools.pattern.pick, PatternPick::Direction(1));
        c.tools.pattern.toggle_line_pick(1);
        assert_eq!(c.tools.pattern.pick, PatternPick::Objects, "pressed again");
        // Pick mode on, then the tool closes without a pick.
        c.tools.pattern.toggle_line_pick(1);
        c.set_tool(Tool::Select);
        c.set_modify(Modify::Pattern(false));
        assert_eq!(c.tools.pattern.pick, PatternPick::Objects, "a new run");

        let ctx = egui::Context::default();
        let settings = crate::settings::Settings::default();
        let mut t = 0.0;
        let mut frame = |c: &mut AppState, events: Vec<Event>| {
            let input = RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    pos2(0.0, 0.0),
                    vec2(800.0, 600.0),
                )),
                time: Some(t),
                events,
                ..RawInput::default()
            };
            t += 0.03;
            let mut status = crate::app::Status::default();
            let _ = ctx
                .run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
                .cleared();
        };
        let key = |key| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        // Esc stops picking even with the pointer off the canvas.
        c.tools.pattern.toggle_line_pick(2);
        frame(&mut c, Vec::new());
        frame(&mut c, vec![Event::PointerGone, key(Key::Escape)]);
        assert_eq!(c.tools.pattern.pick, PatternPick::Objects, "Esc");
        assert_eq!(c.modify(), Some(Modify::Pattern(false)), "still patterning");

        // And the spacing arrow drags.
        c.tools.pattern.count1 = "3".to_owned();
        c.tools.pattern.spacing1 = "30".to_owned();
        // The copies on screen, to the right of the dialog.
        c.view.camera.center = Vec2::new(20.0, 5.0);
        c.view.camera.pt_per_mm = 4.0;
        frame(&mut c, Vec::new());
        frame(&mut c, Vec::new());
        let h = c.pattern_handles(false, Units::Mm).expect("handles");
        let tip = c
            .pattern_spots(&h, c.view.rect)
            .iter()
            .find(|s| s.0 == Some(Drag::Spacing(1)))
            .map(|s| s.2)
            .expect("the spacing arrow");
        let to = tip + vec2(40.0, 0.0);
        let btn = |pos, pressed| Event::PointerButton {
            pos,
            button: B::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut c, vec![Event::PointerMoved(tip)]);
        frame(&mut c, vec![btn(tip, true)]);
        for i in 1..=8 {
            let f = i as f32 / 8.0;
            frame(&mut c, vec![Event::PointerMoved(tip + (to - tip) * f)]);
        }
        frame(&mut c, vec![btn(to, false)]);
        let spacing = parse_number(&c.tools.pattern.spacing1).expect("a number");
        assert!(spacing > 30.5, "the arrow dragged: {spacing}");
    }

    /// Regression (#410): a direction picked from a line made no copies.
    /// Both directions along sloped lines, one of them a line of the
    /// selected shape itself (as in the owner's screenshot), and symmetric:
    /// the preview and the pattern put the copies along the lines.
    #[test]
    fn picked_line_directions_make_copies_along_them() {
        let mut c = ready(false);
        let selected: Vec<EntityId> = c.selection.items.iter().collect();
        // A 3-4-5 sloped line, outside the selection.
        c.set_tool(Tool::Line);
        for p in [Vec2::new(0.0, 40.0), Vec2::new(30.0, 80.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        let sloped = {
            let doc = c.doc.sketcher.document();
            doc.entities()
                .iter()
                .filter(|(id, _)| doc.line(*id).is_some())
                .map(|(id, _)| id)
                .last()
                .expect("the sloped line")
        };
        c.selection.items.set_all(selected.clone());
        c.set_modify(Modify::Pattern(false));
        // The rectangle's bottom edge, (0,0)→(20,0) or reversed.
        let bottom = *selected
            .iter()
            .find(|id| {
                let l = c.doc.sketcher.document().line(**id).expect("a line");
                l.a.y.abs() < 1e-9 && l.b.y.abs() < 1e-9
            })
            .expect("the bottom edge");
        let d = &mut c.tools.pattern;
        d.axis1 = Axis::Line(sloped);
        d.count1 = "3".to_owned();
        d.spacing1 = "10".to_owned();
        d.second = true;
        d.axis2 = Axis::Line(bottom);
        d.count2 = "2".to_owned();
        d.spacing2 = "50".to_owned();
        c.refresh_pattern_preview(false, Units::Mm);
        let shapes = &c
            .tools
            .pattern
            .preview
            .as_ref()
            .expect("a preview")
            .1
            .as_ref()
            .expect("shapes");
        assert_eq!(shapes.len(), 4 * (3 * 2 - 1), "every copy previews");
        assert!(c.pattern_ok(false, Units::Mm), "{:?}", c.doc.notice);
        let doc = c.doc.sketcher.document();
        let pts: Vec<Vec2> = doc
            .recipes()
            .values()
            .find(|r| r.kind.is_pattern())
            .expect("the pattern")
            .instances()
            .filter_map(|id| doc.point_pos(id))
            .collect();
        let bdir = {
            let l = doc.line(bottom).expect("bottom");
            (l.b - l.a) * (1.0 / l.length())
        };
        // The source corner (0,0) copied 2 × 10 mm along (0.6, 0.8), and
        // 50 mm along the bottom edge.
        for want in [
            Vec2::new(12.0, 16.0),
            bdir * 50.0,
            Vec2::new(12.0, 16.0) + bdir * 50.0,
        ] {
            assert!(
                pts.iter().any(|p| (*p - want).length() < 1e-6),
                "a copy of the corner at {want:?}: {pts:?}"
            );
        }
        // Symmetric runs both ways along the line.
        c.undo();
        c.set_modify(Modify::Pattern(false));
        c.selection.items.set_all(selected);
        let d = &mut c.tools.pattern;
        d.second = false;
        d.symmetric = true;
        c.refresh_pattern_preview(false, Units::Mm);
        let shapes = &c
            .tools
            .pattern
            .preview
            .as_ref()
            .expect("a preview")
            .1
            .as_ref()
            .expect("shapes");
        // A count of 3, symmetric: one copy each way.
        assert_eq!(shapes.len(), 4 * 2, "one copy each way");
        assert!(c.pattern_ok(false, Units::Mm), "{:?}", c.doc.notice);
        let doc = c.doc.sketcher.document();
        let pts: Vec<Vec2> = doc
            .recipes()
            .values()
            .find(|r| r.kind.is_pattern())
            .expect("the pattern")
            .instances()
            .filter_map(|id| doc.point_pos(id))
            .collect();
        for want in [Vec2::new(6.0, 8.0), Vec2::new(-6.0, -8.0)] {
            assert!(
                pts.iter().any(|p| (*p - want).length() < 1e-6),
                "a copy of the corner at {want:?}: {pts:?}"
            );
        }
    }

    #[test]
    fn picking_near_a_lines_start_runs_the_copies_back() {
        assert_eq!(signed_spacing("20", true), "-20");
        assert_eq!(signed_spacing("-20", true), "-20");
        assert_eq!(signed_spacing("-20", false), "20");
        assert_eq!(signed_spacing("pitch/2", true), "-(pitch/2)");
        assert_eq!(signed_spacing("20", false), "20");
    }

    #[test]
    fn handles_drag_the_spacing_and_step_the_count() {
        let mut c = ready(false);
        c.tools.pattern.count1 = "3".to_owned();
        c.tools.pattern.spacing1 = "30".to_owned();
        let h = c.pattern_handles(false, Units::Mm).expect("handles");
        // The selection's centre is (10, 5); dragging the arrowhead to x = 60
        // over two gaps makes the spacing 25.
        c.pattern_drag(Drag::Spacing(1), &h, Vec2::new(60.0, 9.0), false, Units::Mm);
        assert_eq!(parse_number(&c.tools.pattern.spacing1), Some(25.0));
        let doc = c.doc.sketcher.document().clone();
        step_count(&mut c.tools.pattern.count1, 1, &doc);
        assert_eq!(c.tools.pattern.count1, "4");
        step_count(&mut c.tools.pattern.count1, -5, &doc);
        assert_eq!(c.tools.pattern.count1, "2", "never below two");
    }

    #[test]
    fn a_circular_pattern_needs_a_centre_and_its_knob_snaps_to_a_full_turn() {
        let mut c = ready(true);
        assert!(!c.pattern_ok(true, Units::Mm), "no centre yet");
        assert!(
            c.doc
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("centre"))
        );
        let centre = c
            .apply_reporting(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                geom: Geom::Point {
                    pos: Vec2::new(10.0, -40.0),
                },
                style: Default::default(),
            })
            .then(|| {
                c.doc
                    .sketcher
                    .document()
                    .entities()
                    .iter()
                    .last()
                    .map(|(id, _)| id)
            })
            .flatten()
            .expect("a centre point");
        c.tools.pattern.centre = Some(centre);
        c.tools.pattern.c_angle = "90".to_owned();
        let h = c.pattern_handles(true, Units::Mm).expect("handles");
        // The selection centre is straight above the centre (start angle
        // 90°); a pointer just short of a full turn snaps to 360°.
        c.pattern_drag(Drag::Angle, &h, Vec2::new(9.9, 10.0), false, Units::Mm);
        assert_eq!(c.tools.pattern.c_angle, "360");
        c.pattern_drag(Drag::Angle, &h, Vec2::new(-40.0, -40.0), false, Units::Mm);
        assert_eq!(c.tools.pattern.c_angle, "90");
        assert!(c.pattern_ok(true, Units::Mm));
        assert_eq!(c.doc.sketcher.document().recipes().len(), 1);
    }

    /// #337: the count rings drag the count (linear: where the ring lands
    /// along the direction; circular: the angle to the second copy), and
    /// each handle is found under the pointer for click-to-focus.
    #[test]
    fn count_handles_drag_the_count_and_are_found_under_the_pointer() {
        let mut c = ready(false);
        c.view.rect = Rect::from_min_size(Pos2::ZERO, EVec2::new(800.0, 600.0));
        c.tools.pattern.count1 = "3".to_owned();
        c.tools.pattern.spacing1 = "30".to_owned();
        let h = c.pattern_handles(false, Units::Mm).expect("handles");
        // Start (10, 5); the ring sits at index 3 (x = 100). Dragged to
        // x = 160 it lands on index 5.
        c.pattern_drag(Drag::Count(1), &h, Vec2::new(160.0, 7.0), false, Units::Mm);
        assert_eq!(c.tools.pattern.count1, "5");
        let h = c.pattern_handles(false, Units::Mm).expect("handles");
        let rect = c.view.rect;
        for (d, at) in c.count_spots(&h, rect) {
            assert_eq!(c.pattern_handle_at(&h, rect, at), Some(d));
        }
        let (tip_drag, tip) = c
            .pattern_spots(&h, rect)
            .into_iter()
            .find_map(|(d, _, tip, ..)| d.map(|d| (d, tip)))
            .expect("an arrow");
        assert_eq!(c.pattern_handle_at(&h, rect, tip), Some(tip_drag));

        // Circular: centre straight below the selection centre.
        let mut c = ready(true);
        let centre = c
            .apply_reporting(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                geom: Geom::Point {
                    pos: Vec2::new(10.0, -40.0),
                },
                style: Default::default(),
            })
            .then(|| {
                c.doc
                    .sketcher
                    .document()
                    .entities()
                    .iter()
                    .last()
                    .map(|(id, _)| id)
            })
            .flatten()
            .expect("a centre point");
        c.tools.pattern.centre = Some(centre);
        c.tools.pattern.c_angle = "360".to_owned();
        c.tools.pattern.c_count = "6".to_owned();
        let h = c.pattern_handles(true, Units::Mm).expect("handles");
        // A quarter turn from the first copy: four copies round a full turn.
        c.pattern_drag(
            Drag::CircCount,
            &h,
            Vec2::new(-35.0, -40.0),
            false,
            Units::Mm,
        );
        assert_eq!(c.tools.pattern.c_count, "4");
        // A partial sweep of 90° with copies 30° apart: four copies.
        c.tools.pattern.c_angle = "90".to_owned();
        let h = c.pattern_handles(true, Units::Mm).expect("handles");
        let a = 120f64.to_radians();
        let w = Vec2::new(10.0, -40.0) + Vec2::new(a.cos(), a.sin()) * 45.0;
        c.pattern_drag(Drag::CircCount, &h, w, false, Units::Mm);
        assert_eq!(c.tools.pattern.c_count, "4");
        assert!((circ_step(90f64.to_radians(), 4).to_degrees() - 30.0).abs() < 1e-9);
    }

    /// #364: placed text patterns, rectangular and circular: the preview
    /// shows the copies' outlines and OK adds the recipe.
    #[test]
    fn text_patterns_preview_and_commit() {
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        for circular in [false, true] {
            let mut c = AppState::default();
            c.load(Document::new());
            c.set_tool(Tool::Text);
            c.tools.text_settings.content = "Hi".to_owned();
            c.tool_event(ToolEvent::Click(Pick::free(Vec2::ZERO)), None, Units::Mm);
            c.close_text_dialog();
            let doc = c.doc.sketcher.document();
            let t = doc
                .entities()
                .iter()
                .find(|(_, e)| matches!(e.geom, Geom::Text { .. }))
                .map(|(id, _)| id)
                .expect("a text");
            if circular {
                let centre = c
                    .apply_reporting(&Command::AddEntity {
                        layer: Document::default_layer(),
                        construction: false,
                        geom: Geom::Point {
                            pos: Vec2::new(0.0, -40.0),
                        },
                        style: Default::default(),
                    })
                    .then(|| {
                        c.doc
                            .sketcher
                            .document()
                            .entities()
                            .iter()
                            .last()
                            .map(|(id, _)| id)
                    })
                    .flatten()
                    .expect("a centre");
                c.tools.pattern.centre = Some(centre);
            }
            c.set_modify(Modify::Pattern(circular));
            c.selection.items.set_all([t]);
            c.refresh_pattern_preview(circular, Units::Mm);
            let preview = c
                .tools
                .pattern
                .preview
                .as_ref()
                .map_or(0, |(_, s)| s.as_ref().map_or(0, Vec::len));
            assert!(preview > 0, "circular {circular}: a preview of the copies");
            assert!(
                c.pattern_ok(circular, Units::Mm),
                "circular {circular}: committed"
            );
            assert_eq!(c.doc.sketcher.document().recipes().len(), 1);
        }
    }

    /// #368: with Snap centre to grid, a centre click away from any point
    /// adds a point on the nearest grid point and makes it the centre.
    #[test]
    fn the_centre_snaps_to_a_grid_point() {
        let mut c = ready(true);
        c.view.camera.pt_per_mm = 2.0; // minor grid 10 mm
        c.tools.pattern.centre_on_grid = true;
        c.centre_on_grid_point(Vec2::new(23.0, -38.0));
        let id = c.tools.pattern.centre.expect("a centre");
        assert_eq!(
            c.doc.sketcher.document().point_pos(id),
            Some(Vec2::new(20.0, -40.0))
        );
        // Again at the same grid point: the same point, nothing added.
        let n = c.doc.sketcher.document().entities().len();
        c.centre_on_grid_point(Vec2::new(18.0, -41.0));
        assert_eq!(c.tools.pattern.centre, Some(id));
        assert_eq!(c.doc.sketcher.document().entities().len(), n);
        assert!(c.pattern_ok(true, Units::Mm));
    }

    /// #371: symmetry is chosen per direction (or both), and Y alone is a
    /// direction of its own; the recipe gets exactly that.
    #[test]
    fn symmetry_per_direction_and_y_alone() {
        let mut d = PatternDraft {
            axis1: Axis::Y,
            ..PatternDraft::default()
        };
        let one = d.kind(false, Units::Mm).expect("a kind");
        assert!(matches!(
            one,
            RecipeKind::Linear {
                dir1: LinearDir { axis: Axis::Y, .. },
                dir2: None
            }
        ));
        d.second = true;
        d.axis2 = Axis::X;
        d.symmetric = false;
        d.symmetric2 = true;
        let RecipeKind::Linear {
            dir1,
            dir2: Some(dir2),
        } = d.kind(false, Units::Mm).expect("a kind")
        else {
            panic!("two directions");
        };
        assert!(!dir1.symmetric && dir2.symmetric);
        d.symmetric = true;
        let RecipeKind::Linear {
            dir1,
            dir2: Some(dir2),
        } = d.kind(false, Units::Mm).expect("a kind")
        else {
            panic!("two directions");
        };
        assert!(dir1.symmetric && dir2.symmetric);
    }

    /// Regression (#472): a pattern of a mirrored shape showed no preview
    /// (the scratch apply was refused) and made nothing. Linear along a
    /// picked line with a negative distance, and circular: the preview
    /// shows every copy and OK makes them.
    #[test]
    fn a_mirrored_shape_previews_and_patterns() {
        for circular in [false, true] {
            let mut c = ready(circular);
            let rect: Vec<EntityId> = c.selection.items.iter().collect();
            c.set_tool(Tool::Line);
            for p in [Vec2::new(30.0, -10.0), Vec2::new(30.0, 40.0)] {
                c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
            }
            c.set_tool(Tool::Select);
            let axis = {
                let doc = c.doc.sketcher.document();
                doc.entities()
                    .iter()
                    .filter(|(id, _)| doc.line(*id).is_some())
                    .map(|(id, _)| id)
                    .last()
                    .expect("the mirror line")
            };
            assert!(c.apply_reporting(&Command::AddRecipe {
                kind: RecipeKind::Mirror { axis },
                sources: rect,
            }));
            let mirrored: Vec<EntityId> = {
                let doc = c.doc.sketcher.document();
                let m = doc.recipes().values().next().expect("the mirror");
                m.instances().filter(|e| doc.line(*e).is_some()).collect()
            };
            assert_eq!(mirrored.len(), 4);
            let centre = circular.then(|| {
                assert!(c.apply_reporting(&Command::AddEntity {
                    layer: Document::default_layer(),
                    construction: false,
                    geom: Geom::Point {
                        pos: Vec2::new(0.0, -40.0),
                    },
                    style: Default::default(),
                }));
                let doc = c.doc.sketcher.document();
                doc.entities()
                    .iter()
                    .last()
                    .map(|(id, _)| id)
                    .expect("a centre")
            });
            c.selection.items.set_all(mirrored);
            c.set_modify(Modify::Pattern(circular));
            let d = &mut c.tools.pattern;
            d.centre = centre;
            d.axis1 = Axis::Line(axis);
            d.count1 = "5".to_owned();
            d.spacing1 = "-30".to_owned();
            c.refresh_pattern_preview(circular, Units::Mm);
            let shapes = &c
                .tools
                .pattern
                .preview
                .as_ref()
                .expect("a preview")
                .1
                .as_ref()
                .expect("shapes");
            assert!(!shapes.is_empty(), "circular {circular}");
            assert_eq!(shapes.len() % 4, 0, "whole copies: {}", shapes.len());
            let previewed = shapes.len();
            assert!(c.pattern_ok(circular, Units::Mm), "{:?}", c.doc.notice);
            let doc = c.doc.sketcher.document();
            let made = doc
                .recipes()
                .values()
                .find(|r| r.kind.is_pattern())
                .expect("the pattern")
                .instances()
                .filter(|e| doc.line(*e).is_some())
                .count();
            assert_eq!(made, previewed, "circular {circular}");
            if !circular {
                assert_eq!(made, 4 * 4, "four copies of four lines");
            }
        }
    }

    /// #588: a circular pattern previews every copy of construction and
    /// normal curves and of points, one way and both ways, in any length
    /// unit, and says why when it would be refused.
    #[test]
    fn a_circular_pattern_previews_or_says_why() {
        let mut c = AppState::default();
        c.load(Document::new());
        let mut add = |construction, geom| {
            let before = c.document().next_id();
            assert!(c.apply_reporting(&Command::AddEntity {
                layer: Document::default_layer(),
                construction,
                geom,
                style: Default::default(),
            }));
            EntityId::new(before)
        };
        let mut pt = |x, y| {
            add(
                false,
                Geom::Point {
                    pos: Vec2::new(x, y),
                },
            )
        };
        let (centre, a, b, mid) = (pt(0.0, 0.0), pt(30.0, 0.0), pt(40.0, 0.0), pt(50.0, 0.0));
        let line = Geom::Line { start: a, end: b };
        let circle = Geom::Circle {
            center: mid,
            radius: 5.0,
        };
        let sources = [
            add(false, line.clone()),
            add(true, line),
            add(false, circle.clone()),
            add(true, circle),
            a, // a point alone
        ];
        c.set_modify(Modify::Pattern(true));
        for src in sources {
            c.select_entities(&[src]);
            for (on, angles) in [(false, 0.0..=79.5), (true, -32.0..=48.0)] {
                for units in [Units::Mm, Units::Inch] {
                    let d = &mut c.tools.pattern;
                    d.centre = Some(centre);
                    d.c_count = "6".to_owned();
                    d.c_angle = "79".to_owned();
                    d.c_symmetric = on;
                    c.refresh_pattern_preview(true, units);
                    let shapes = c.tools.pattern.preview.clone().expect("a preview").1;
                    let shapes = shapes.expect("not refused");
                    assert_eq!(shapes.len(), 5, "{src:?}");
                    for s in &shapes {
                        let p = match s {
                            Shape::Point(p) => *p,
                            Shape::Line(l) => l.a,
                            Shape::Circle(k) => k.center,
                            _ => Vec2::ZERO,
                        };
                        let deg = p.y.atan2(p.x).to_degrees();
                        assert!(angles.contains(&deg) && deg.abs() > 1.0, "{deg}");
                    }
                    // The knob is at the last copy.
                    let h = c.pattern_handles(true, units).expect("handles");
                    let (_, _, a0, sweep, _) = h.arc.expect("an arc");
                    let last = (a0 - h.back + sweep).to_degrees();
                    assert!((last - if on { 47.4 } else { 79.0 }).abs() < 1e-6);
                }
            }
            // Refused: nothing to draw, and the reason.
            c.tools.pattern.c_angle = "0".to_owned();
            c.refresh_pattern_preview(true, Units::Mm);
            let why = c.tools.pattern.preview.clone().expect("a preview").1;
            assert!(why.is_err_and(|e| e.contains("non-zero angle")));
        }
        // It commits as it previews.
        c.tools.pattern.c_angle = "79".to_owned();
        assert!(c.pattern_ok(true, Units::Mm));
        let made = c.document().recipes().values().next().cloned();
        let both = |k: &RecipeKind| {
            matches!(
                k,
                RecipeKind::Circular {
                    symmetric: true,
                    ..
                }
            )
        };
        assert!(made.is_some_and(|r| both(&r.kind)));
    }
}

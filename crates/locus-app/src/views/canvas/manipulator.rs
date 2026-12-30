// SPDX-License-Identifier: AGPL-3.0-or-later
//! Move/Copy, Rotate and Sketch Scale on the canvas (#219, design §6.7).
//!
//! Each tool works on the selection. Before anything is selected the canvas
//! selects as usual, and once something is selected a manipulator sits on it:
//! - Move has X and Y arrows and a free-drag centre.
//! - Rotate has a ring with a knob and a pivot square.
//! - Scale has a corner handle and a base-point square.
//!
//! Dragging a grip, typing on the canvas or editing the command dialog
//! changes the same values (two views of one value), and a ghost of the
//! result follows. Enter or OK applies the change as one command (SPEC §11).
//! Esc resets the values, and a second Esc returns to Select.

use super::dialog;
use crate::hit;
use crate::modify_tool::{Grip, Modify, TransformMode};
use crate::render::Frame;
use crate::scene::Shape;
use crate::settings::Units;
use crate::state::AppState;
use crate::tools::Tool;
use egui::{Align2, Color32, FontId, PointerButton, Pos2, Rect, Stroke, Vec2 as EVec2};
use locus_doc::EntityId;
use locus_doc::transform::PatternMode;
use locus_doc::transform::Transform;
use locus_geom::{Arc, Circle, Cubic, Line, Vec2};
use std::collections::HashMap;

/// Arrow length, ring radius and handle sizes, in screen points.
pub(super) const ARROW_PT: f32 = 70.0;
const RING_PT: f32 = 60.0;
const KNOB_PT: f32 = 7.0;
const SQUARE_PT: f32 = 7.0;
const GRAB_PT: f32 = 7.0;

/// The shape `t` makes of `s`. Rotations and positive scales keep arcs
/// counter-clockwise (SPEC §4).
pub(crate) fn moved_shape(s: &Shape, t: &Transform) -> Shape {
    let p = |v: Vec2| t.point(v);
    match *s {
        Shape::Point(v) => Shape::Point(p(v)),
        Shape::Line(l) => Shape::Line(Line::new(p(l.a), p(l.b))),
        Shape::Circle(c) => Shape::Circle(Circle {
            center: p(c.center),
            radius: t.length(c.radius),
        }),
        Shape::Arc(a) => Shape::Arc(Arc {
            center: p(a.center),
            start: p(a.start),
            end: p(a.end),
        }),
        Shape::Cubic(c) => Shape::Cubic(Cubic {
            p0: p(c.p0),
            c0: p(c.c0),
            c1: p(c.c1),
            p1: p(c.p1),
        }),
    }
}

/// `t` about another centre.
fn about(t: &Transform, c: Vec2) -> Transform {
    match *t {
        Transform::Rotate { angle, .. } => Transform::Rotate { center: c, angle },
        Transform::Scale { factor, .. } => Transform::Scale { center: c, factor },
        t => t,
    }
}

/// [`moved_shape`], except that a free X/Y scale (#463) turns circles and
/// arcs into Béziers, as the command does.
pub(crate) fn moved_shapes(s: &Shape, t: &Transform) -> Vec<Shape> {
    let curves = match (*s, t) {
        (Shape::Circle(c), Transform::Stretch { .. }) => Some(locus_geom::arc_cubics(
            c.center,
            c.radius,
            0.0,
            std::f64::consts::TAU,
            locus_geom::EXPORT_TOL,
        )),
        (Shape::Arc(a), Transform::Stretch { .. }) => Some(a.to_cubics(locus_geom::EXPORT_TOL)),
        _ => None,
    };
    match curves {
        Some(cs) => cs
            .into_iter()
            .map(|c| moved_shape(&Shape::Cubic(c), t))
            .collect(),
        None => vec![moved_shape(s, t)],
    }
}

/// Where the manipulator's parts are on screen.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Gizmo {
    pub mode: TransformMode,
    /// The centre square: the moved centre in Move, the pivot otherwise.
    pub origin: Pos2,
    pub angle_deg: f64,
    pub factor: f64,
}

impl Gizmo {
    fn knob(&self) -> Pos2 {
        let a = self.angle_deg.to_radians() as f32;
        self.origin + EVec2::new(a.cos(), -a.sin()) * RING_PT
    }

    /// The scale handle runs out along the diagonal with the factor,
    /// clamped so it stays on screen and grabbable.
    fn corner(&self) -> Pos2 {
        let f = self.factor.clamp(0.25, 3.0) as f32;
        self.origin + EVec2::new(1.0, -1.0).normalized() * RING_PT * f
    }

    /// The grip under the screen point `p`, if any.
    pub fn grip_at(&self, p: Pos2) -> Option<Grip> {
        let near_square = (p.x - self.origin.x).abs() <= SQUARE_PT + 2.0
            && (p.y - self.origin.y).abs() <= SQUARE_PT + 2.0;
        match self.mode {
            TransformMode::Move => {
                if near_square {
                    return Some(Grip::MoveFree);
                }
                let along = |dir: EVec2| {
                    let d = p - self.origin;
                    let t = d.dot(dir);
                    (0.0..=ARROW_PT + 6.0).contains(&t) && (d - dir * t).length() <= GRAB_PT
                };
                if along(EVec2::X) {
                    Some(Grip::MoveX)
                } else if along(-EVec2::Y) {
                    Some(Grip::MoveY)
                } else {
                    None
                }
            }
            TransformMode::Rotate => {
                if p.distance(self.knob()) <= KNOB_PT + 3.0 {
                    Some(Grip::Ring)
                } else if near_square {
                    Some(Grip::Pivot)
                } else if (p.distance(self.origin) - RING_PT).abs() <= GRAB_PT {
                    Some(Grip::Ring)
                } else {
                    None
                }
            }
            TransformMode::Scale => {
                if p.distance(self.corner()) <= KNOB_PT + 3.0 {
                    Some(Grip::Factor)
                } else if near_square {
                    Some(Grip::Pivot)
                } else {
                    None
                }
            }
        }
    }

    fn draw(&self, painter: &egui::Painter, hot: Option<Grip>, colors: [Color32; 3]) {
        let [xc, yc, accent] = colors;
        let width = |g: Grip| if hot == Some(g) { 3.0 } else { 2.0 };
        let o = self.origin;
        let square = Rect::from_center_size(o, EVec2::splat(SQUARE_PT * 2.0));
        let sq_grip = match self.mode {
            TransformMode::Move => Grip::MoveFree,
            _ => Grip::Pivot,
        };
        match self.mode {
            TransformMode::Move => {
                for (dir, c, g) in [(EVec2::X, xc, Grip::MoveX), (-EVec2::Y, yc, Grip::MoveY)] {
                    let tip = o + dir * ARROW_PT;
                    painter.line_segment([o + dir * SQUARE_PT, tip], Stroke::new(width(g), c));
                    let side = EVec2::new(-dir.y, dir.x) * 6.0;
                    painter.add(egui::Shape::convex_polygon(
                        vec![tip + dir * 12.0, tip + side, tip - side],
                        c,
                        Stroke::NONE,
                    ));
                }
            }
            TransformMode::Rotate => {
                painter.circle_stroke(o, RING_PT, Stroke::new(width(Grip::Ring), accent));
                painter.line_segment([o, self.knob()], Stroke::new(1.0, accent));
                painter.circle_filled(self.knob(), KNOB_PT, accent);
            }
            TransformMode::Scale => {
                let c = self.corner();
                painter.line_segment([o, c], Stroke::new(width(Grip::Factor), accent));
                let r = Rect::from_center_size(c, EVec2::splat(KNOB_PT * 2.0));
                painter.rect_filled(r, 2.0, accent);
            }
        }
        painter.rect_stroke(
            square,
            2.0,
            Stroke::new(width(sq_grip), accent),
            egui::StrokeKind::Middle,
        );
    }
}

impl AppState {
    /// The transform tool's mode, while one is active.
    pub(crate) fn transform_mode(&self) -> Option<TransformMode> {
        match self.modify() {
            Some(Modify::Transform(m)) => Some(m),
            _ => None,
        }
    }

    /// The centre of the pattern shape (the source's or one copy's) each
    /// selected curve belongs to (#558): what Each shape turns it about.
    fn shape_centres(&self) -> HashMap<EntityId, Vec2> {
        let doc = self.doc.sketcher.document();
        let sel: Vec<EntityId> = self.selection.items.iter().collect();
        let (by_copy, by_source) = locus_doc::transform::patterns_in(doc, &sel);
        // Which shape each entity belongs to.
        let mut shape: HashMap<EntityId, usize> = HashMap::new();
        let mut n = 0;
        for rid in by_copy.into_iter().chain(by_source) {
            let Some(r) = doc.recipe(rid) else { continue };
            for set in std::iter::once(&r.sources).chain(&r.pool) {
                for id in set {
                    shape.entry(*id).or_insert(n);
                }
                n += 1;
            }
        }
        let mut boxes: HashMap<usize, locus_geom::Aabb> = HashMap::new();
        for i in &self.doc.scene.items {
            if matches!(i.shape, Shape::Point(_)) {
                continue;
            }
            if let Some(k) = shape.get(&i.id) {
                boxes
                    .entry(*k)
                    .and_modify(|b| *b = b.union(i.bbox))
                    .or_insert(i.bbox);
            }
        }
        shape
            .into_iter()
            .filter_map(|(id, k)| boxes.get(&k).map(|b| (id, b.min.lerp(b.max, 0.5))))
            .collect()
    }

    /// The manipulator for `mode` on the current selection, if there is one.
    pub(crate) fn gizmo(&self, mode: TransformMode, rect: Rect) -> Option<Gizmo> {
        let center = self.transform_center(mode)?;
        let t = &self.tools.transform;
        let at = match mode {
            TransformMode::Move => center + Vec2::new(t.dx, t.dy),
            _ => t.pivot.unwrap_or(center),
        };
        Some(Gizmo {
            mode,
            origin: self.view.camera.to_screen(at, rect),
            angle_deg: t.angle_deg,
            factor: t.factor,
        })
    }

    /// Pointer and keys while Move, Rotate or Scale is active.
    pub(crate) fn transform_input(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        rect: Rect,
        units: Units,
        mode: TransformMode,
    ) {
        use egui::{Key, Modifiers};
        let over = super::dialog::at_canvas(resp);
        let selected = self.can_transform();
        // A free scale goes along a reference image's own edges (#463).
        let doc = self.doc.sketcher.document();
        self.tools.transform.axes = self
            .reference_target()
            .and_then(|l| doc.image(l))
            .map_or(0.0, |img| img.placement.rotation);
        // Keys first, consumed, so Select's own Esc / Enter don't see them.
        let both = super::dialog::takes_keys(ui.ctx(), over)
            || !self.tools.typed.is_empty()
            || self.tools.transform.grip.is_some();
        if both || (self.view.esc_here && ui.input(|i| i.key_pressed(Key::Escape))) {
            let (esc, enter, text, back) = ui.ctx().input_mut(|i| {
                let text: String = i
                    .events
                    .iter()
                    .filter_map(|e| match e {
                        egui::Event::Text(t) => Some(t.clone()),
                        _ => None,
                    })
                    .collect();
                (
                    i.consume_key(Modifiers::NONE, Key::Escape),
                    i.consume_key(Modifiers::NONE, Key::Enter),
                    text,
                    i.key_pressed(Key::Backspace),
                )
            });
            if selected {
                for c in text.chars() {
                    let first = self.tools.typed.is_empty();
                    if c.is_ascii_digit() || c == '.' || (c == '-' && first) {
                        self.tools.typed.push(c);
                    }
                }
            }
            if back {
                self.tools.typed.pop();
            }
            if esc {
                self.transform_esc();
                return;
            }
            if enter {
                self.transform_enter(mode, units);
                return;
            }
        }
        let Some(gizmo) = self.gizmo(mode, rect).filter(|_| selected) else {
            // Nothing selected yet: select as usual, without dragging geometry.
            self.pick_and_select(ui, resp, rect, units, false);
            return;
        };
        let center = self.transform_center(mode).unwrap_or(Vec2::ZERO);
        let world = |p: Pos2| self.view.camera.to_world(p, rect);
        if self.tools.transform.grip.is_none()
            && self.view.rubber.is_none()
            && resp.drag_started_by(PointerButton::Primary)
            && let Some(o) = super::press_pos(ui, resp)
        {
            let tol = self.pick_tol();
            let grip = gizmo.grip_at(o).or_else(|| {
                // In Move, dragging the selection itself moves it freely.
                let on = hit::pick(&self.doc.scene.items, world(o), tol);
                (mode == TransformMode::Move
                    && on.is_some_and(|id| self.selection.items.contains(id)))
                .then_some(Grip::MoveFree)
            });
            if let Some(g) = grip {
                let values = self.tools.transform.values();
                self.tools.transform.grip = Some((g, world(o), values));
                self.tools.typed.clear();
            }
        }
        if let Some((grip, _, _)) = self.tools.transform.grip {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            if let Some(p) = super::drag_pos(ui) {
                let mut to = world(p);
                if grip == Grip::Pivot {
                    // The pivot snaps to points (#69), so it can sit on a corner.
                    to = self.designate(to, false).pos;
                }
                let (coarse, alt) = ui.input(|i| (i.modifiers.shift, i.modifiers.alt));
                // Alt: free X/Y, for a reference only (#463).
                let free = alt && self.reference_target().is_some();
                self.tools.transform.drag_with(to, center, coarse, free);
            }
            if !super::left_held(ui) {
                self.tools.transform.grip = None;
            }
            return;
        }
        let hot = resp.hover_pos().and_then(|p| gizmo.grip_at(p));
        if hot.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
        // A click on a grip is not a selection click.
        let on_grip = super::press_pos(ui, resp)
            .and_then(|o| gizmo.grip_at(o))
            .is_some();
        if !on_grip || self.view.rubber.is_some() {
            // Clicking or boxing away from an inserted drawing keeps it
            // where it is (#942).
            if self.tools.placing.is_some()
                && (resp.clicked() || resp.drag_started_by(PointerButton::Primary))
            {
                let at = super::press_pos(ui, resp).map(world);
                let tol = self.pick_tol();
                let on = at.and_then(|w| hit::pick(&self.doc.scene.items, w, tol));
                let layer = self.tools.placing.as_ref().and_then(|p| p.layer);
                let doc = self.doc.sketcher.document();
                let own = |id| {
                    self.selection.items.contains(id)
                        || layer.is_some_and(|l| doc.entity(id).is_some_and(|e| e.layer == l))
                };
                let on_picture = layer
                    .and_then(|l| doc.image(l))
                    .is_some_and(|i| at.is_some_and(|w| i.bounds().contains(w, 0.0)));
                if on_picture || on.is_some_and(own) {
                    return;
                }
                self.set_tool(Tool::Select);
            }
            self.pick_and_select(ui, resp, rect, units, false);
        }
    }

    /// Esc: drop a grip drag, else reset the values, else back to Select
    /// with the selection kept.
    fn transform_esc(&mut self) {
        let mode = self.transform_mode();
        let t = &mut self.tools.transform;
        if let Some((_, _, v)) = t.grip.take() {
            (t.dx, t.dy, t.angle_deg, t.factor, t.factor_y, t.pivot) =
                (v.dx, v.dy, v.angle_deg, v.factor, v.factor_y, v.pivot);
        } else if !self.tools.typed.is_empty() {
            self.tools.typed.clear();
        } else if self.tools.placing.is_some() {
            self.cancel_place();
            self.set_tool(Tool::Select);
        } else if mode.is_some_and(|m| !t.is_identity(m)) || t.pivot.is_some() {
            t.reset();
        } else {
            self.set_tool(Tool::Select);
        }
        self.doc.notice = None;
    }

    /// Enter: take a typed value, then apply.
    pub(crate) fn transform_enter(&mut self, mode: TransformMode, units: Units) {
        let typed = std::mem::take(&mut self.tools.typed);
        if !typed.is_empty() {
            match typed.parse::<f64>() {
                Ok(v) => {
                    let v = match (mode, units) {
                        (TransformMode::Move, Units::Inch) => v * 25.4,
                        _ => v,
                    };
                    self.tools.transform.set_typed(mode, v);
                }
                Err(_) => {
                    self.doc.notice = Some(format!("\"{typed}\" is not a number"));
                    return;
                }
            }
        }
        self.transform_ok(mode, units);
    }

    /// OK / Enter: apply as one undo step, then back to Select with the
    /// result still selected (Fusion closes the dialog on OK).
    pub(crate) fn transform_ok(&mut self, mode: TransformMode, units: Units) {
        // Placing an inserted drawing: OK keeps it, moved or not (#942).
        if self.tools.placing.is_some() {
            self.set_tool(Tool::Select);
            return;
        }
        if !self.can_transform() {
            self.doc.notice = Some("Select geometry first".to_owned());
            return;
        }
        if self.tools.transform.is_identity(mode) {
            self.doc.notice = Some(match mode {
                TransformMode::Move => "Drag an arrow or type a distance first".to_owned(),
                TransformMode::Rotate => "Drag the ring's knob or type an angle first".to_owned(),
                TransformMode::Scale => "Drag the corner handle or type a factor first".to_owned(),
            });
            return;
        }
        if self.apply_transform(mode, units) {
            let notice = self.doc.notice.take();
            self.tools.transform.reset();
            self.set_tool(Tool::Select);
            self.doc.notice = notice;
        }
    }

    /// The ghost of the result, the manipulator and its read-out.
    pub(crate) fn draw_manipulator(&self, frame: &Frame<'_>, mode: TransformMode) {
        let Some(g) = self.gizmo(mode, frame.rect) else {
            return;
        };
        let center = self.transform_center(mode).unwrap_or(Vec2::ZERO);
        let t = &self.tools.transform;
        if !t.is_identity(mode) {
            let xf = t.transform(mode, center);
            let doc = self.doc.sketcher.document();
            // A reference moves whole (#463): all its curves and its image.
            let reference = self.reference_target();
            // Each shape of a pattern turns about its own centre (#558).
            let each = if mode != TransformMode::Move
                && !t.copy
                && self.pattern_mode() == Some(PatternMode::Each)
            {
                self.shape_centres()
            } else {
                HashMap::new()
            };
            // A very large import being placed shows only its box (#954).
            let boxed = self.placing_box();
            let mut ghost: Vec<Shape> = self
                .doc
                .scene
                .items
                .iter()
                .filter(|_| boxed.is_none())
                .filter(|i| match reference {
                    Some(l) => doc.entity(i.id).is_some_and(|e| e.layer == l),
                    None => self.selection.items.contains(i.id),
                })
                .filter(|i| !matches!(i.shape, Shape::Point(_)))
                .flat_map(|i| {
                    let own = each.get(&i.id).map(|c| about(&xf, *c));
                    moved_shapes(&i.shape, &own.unwrap_or(xf))
                })
                .collect();
            if let Some(img) = reference.and_then(|l| doc.image(l)) {
                let c = img.corners().map(|p| xf.point(p));
                ghost.extend((0..4).map(|k| Shape::Line(Line::new(c[k], c[(k + 1) % 4]))));
            }
            if let Some(b) = boxed {
                let c = [
                    b.min,
                    Vec2::new(b.max.x, b.min.y),
                    b.max,
                    Vec2::new(b.min.x, b.max.y),
                ]
                .map(|p| xf.point(p));
                ghost.extend((0..4).map(|k| Shape::Line(Line::new(c[k], c[(k + 1) % 4]))));
            }
            frame.draw_preview(&ghost);
        }
        let hot = t.grip.map(|(g, _, _)| g);
        let colors = [frame.pal.axis_x, frame.pal.axis_y, frame.pal.selected];
        g.draw(frame.painter, hot, colors);
        let units = frame.units;
        let label = if self.tools.typed.is_empty() {
            match mode {
                TransformMode::Move => format!(
                    "dx {}  dy {}",
                    units.format_len(t.dx),
                    units.format_len(t.dy)
                ),
                TransformMode::Rotate => format!("{:.1}°", t.angle_deg),
                TransformMode::Scale => format!("×{:.3}", t.factor),
            }
        } else {
            let what = match mode {
                TransformMode::Move if t.along_y => "dy",
                TransformMode::Move => "dx",
                TransformMode::Rotate => "Angle",
                TransformMode::Scale => "Factor",
            };
            format!("{what} {}|", self.tools.typed)
        };
        frame.painter.text(
            g.origin + EVec2::new(SQUARE_PT + 6.0, SQUARE_PT + 6.0),
            Align2::LEFT_TOP,
            label,
            FontId::monospace(13.0),
            frame.pal.hover,
        );
    }

    /// The command dialog (design §2, §6.7): the mode switch, the fields,
    /// Copy, OK and Cancel. The fields and the manipulator are one value.
    pub(crate) fn transform_dialog(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        mode: TransformMode,
        units: Units,
    ) {
        let mut next = None;
        let mut ok = false;
        let mut cancel = false;
        let selected = self.selection.items.iter().count();
        // A picked reference is placed as a whole (#463).
        let reference = self.reference_target();
        let pattern = (mode != TransformMode::Move && reference.is_none())
            .then(|| self.pattern_mode())
            .flatten();
        let has_target = selected > 0 || reference.is_some();
        let placing = self.tools.placing.is_some() && mode == TransformMode::Move;
        let mut original = false;
        let at_original = self.placed_at_original();
        let mut clear = false;
        let icon = match mode {
            TransformMode::Move => "modify.move",
            TransformMode::Rotate => "modify.rotate",
            TransformMode::Scale => "modify.scale",
        };
        let header = dialog::Header::new(icon, mode.label());
        dialog::command_dialog(
            ui,
            rect,
            header,
            |_| {},
            |ui| {
                // Three tools, one dialog: switching keeps the selection (§6.7).
                next = dialog::segmented(
                    ui,
                    mode,
                    &[
                        (TransformMode::Move, "Move (M)"),
                        (TransformMode::Rotate, "Rotate"),
                        (TransformMode::Scale, "Scale"),
                    ],
                );
                dialog::row(ui, "Objects", |ui| {
                    let text = if reference.is_some() {
                        "Reference".to_owned()
                    } else {
                        let doc = self.doc.sketcher.document();
                        dialog::objects(doc, self.selection.items.iter())
                    };
                    clear = dialog::selection(ui, &text, has_target, !has_target).1;
                });
                let t = &mut self.tools.transform;
                let (scale, suffix) = match units {
                    Units::Mm => (1.0, " mm"),
                    Units::Inch => (25.4, " in"),
                };
                match mode {
                    TransformMode::Move => {
                        for (name, v) in [("X distance", &mut t.dx), ("Y distance", &mut t.dy)] {
                            dialog::row(ui, name, |ui| {
                                let mut shown = *v / scale;
                                let r = ui.add(
                                    egui::DragValue::new(&mut shown)
                                        .speed(0.1)
                                        .max_decimals(4)
                                        .suffix(suffix),
                                );
                                dialog::field_enter(ui, &r);
                                if r.changed() {
                                    *v = shown * scale;
                                }
                            });
                        }
                    }
                    TransformMode::Rotate | TransformMode::Scale => {
                        let pivot = if mode == TransformMode::Rotate {
                            "Pivot"
                        } else {
                            "Base point"
                        };
                        // A pattern as a whole, or each of its shapes (#558).
                        if let Some(now) = pattern
                            && let Some(pick) = dialog::row(ui, "Pattern", |ui| {
                                dialog::segmented(
                                    ui,
                                    now,
                                    &[
                                        (PatternMode::Whole, "Whole pattern"),
                                        (PatternMode::Each, "Each shape"),
                                    ],
                                )
                            })
                        {
                            t.pattern = Some(pick);
                        }
                        let each = pattern == Some(PatternMode::Each) && !t.copy;
                        dialog::row(ui, pivot, |ui| {
                            let text = match t.pivot {
                                _ if each => "Each shape's centre".to_owned(),
                                None => "Selection centre".to_owned(),
                                Some(p) => {
                                    format!("{}, {}", units.format_len(p.x), units.format_len(p.y))
                                }
                            };
                            // ✕ goes back to the selection centre.
                            if dialog::selection(ui, &text, true, false).1 {
                                t.pivot = None;
                            }
                        });
                        if mode == TransformMode::Rotate {
                            dialog::row(ui, "Angle", |ui| {
                                let r = ui.add(
                                    egui::DragValue::new(&mut t.angle_deg)
                                        .speed(1.0)
                                        .max_decimals(3)
                                        .suffix("°"),
                                );
                                dialog::field_enter(ui, &r);
                            });
                        } else if reference.is_some() {
                            // References scale uniformly or freely (#463).
                            dialog::row(ui, "", |ui| {
                                crate::theme::checkbox(ui, &mut t.uniform, "Uniform").on_hover_text(
                                    "Off: X and Y scale separately (or Alt+drag the handle)",
                                )
                            });
                            let factor = |ui: &mut egui::Ui, v: &mut f64| {
                                let r = ui.add(
                                    egui::DragValue::new(v)
                                        .range(0.001..=1000.0)
                                        .speed(0.01)
                                        .max_decimals(4),
                                );
                                dialog::field_enter(ui, &r);
                                r.changed()
                            };
                            if t.uniform {
                                if dialog::row(ui, "Scale factor", |ui| factor(ui, &mut t.factor)) {
                                    t.factor_y = t.factor;
                                }
                            } else {
                                dialog::row(ui, "X factor", |ui| factor(ui, &mut t.factor));
                                dialog::row(ui, "Y factor", |ui| factor(ui, &mut t.factor_y));
                                ui.weak("Free scale goes along the reference's own edges and turns circles and arcs into curves.");
                            }
                        } else {
                            dialog::row(ui, "Scale factor", |ui| {
                                let r = ui.add(
                                    egui::DragValue::new(&mut t.factor)
                                        .range(0.001..=1000.0)
                                        .speed(0.01)
                                        .max_decimals(4),
                                );
                                dialog::field_enter(ui, &r);
                            });
                        }
                    }
                }
                if placing {
                    dialog::row(ui, "", |ui| {
                        original = ui
                            .add_enabled(!at_original, egui::Button::new("Original position"))
                            .on_hover_text("Put it at its own coordinates")
                            .clicked();
                    });
                    ui.weak("OK, Enter or clicking away places it. Esc or Cancel removes it.");
                } else if reference.is_none() {
                    dialog::row(ui, "", |ui| {
                        crate::theme::checkbox(ui, &mut t.copy, "Create copy")
                    });
                }
                (ok, cancel) = dialog::footer(
                    ui,
                    if has_target {
                        Ok(())
                    } else {
                        Err("Select geometry first")
                    },
                );
            },
        );
        self.frame_import(ui.ctx(), dialog::panel_rect(ui.ctx()));
        if original {
            self.place_at_original(dialog::panel_rect(ui.ctx()));
        }
        if clear {
            self.accept_place();
            self.clear_selection();
        }
        let field = dialog::take_enter(ui.ctx());
        if let Some(m) = next {
            self.set_modify(Modify::Transform(m));
        } else if ok || (field.is_some() && has_target) {
            self.transform_ok(mode, units);
            let applied = self.modify() != Some(Modify::Transform(mode));
            dialog::keep_refused(ui.ctx(), field, applied);
        } else if cancel {
            self.cancel_place();
            self.tools.transform.reset();
            self.set_tool(Tool::Select);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;
    use crate::tool::ToolEvent;
    use crate::tools::Pick;
    use locus_doc::{Command, Document, Geom};

    /// #492: Place ▸ Move on a reference picked in the Browser (nothing
    /// selected on the canvas): the command dialog names the reference in
    /// Objects and enables OK, and a typed distance applies one
    /// TransformReference that undo reverts. Rotate and Scale likewise.
    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn a_picked_reference_fills_objects_and_typed_values_apply() {
        use egui::accesskit::Role;
        let mut img = image::RgbaImage::new(20, 10);
        for p in img.pixels_mut() {
            *p = image::Rgba([90, 90, 90, 255]);
        }
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let mut c = AppState::default();
        c.load(Document::new());
        let (cmd, _) = locus_import::reference_command_at(
            c.document(),
            "photo.png",
            png.get_ref(),
            Vec2::ZERO,
        )
        .unwrap();
        c.apply(&cmd).unwrap();
        let layer = *c.document().images().keys().next().unwrap();
        let start = c.document().image(layer).unwrap().clone();
        for mode in [
            TransformMode::Move,
            TransformMode::Rotate,
            TransformMode::Scale,
        ] {
            // As the Inspector's Place buttons do.
            c.clear_selection();
            c.set_modify(Modify::Transform(mode));
            c.view.browser_layer = Some(layer);
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let settings = crate::settings::Settings::default();
            let frame = |c: &mut AppState| {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 700.0))),
                    ..Default::default()
                };
                let mut status = crate::app::Status::default();
                ctx.run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
                    .cleared()
            };
            let _ = frame(&mut c);
            let out = frame(&mut c);
            let tree = out
                .platform_output
                .accesskit_update
                .expect("accesskit tree");
            // Objects reads "Reference" when this is the tools' target (the
            // text is painted, so AccessKit can't see it).
            assert_eq!(c.reference_target(), Some(layer), "{mode:?}");
            assert!(c.can_transform());
            let ok = tree
                .nodes
                .iter()
                .find(|(_, n)| n.role() == Role::Button && n.label().is_some_and(|l| l == "OK"))
                .map(|(_, n)| n.is_disabled());
            assert_eq!(ok, Some(false), "{mode:?}: OK is enabled");
            // A typed value, then Enter.
            c.tools.typed = match mode {
                TransformMode::Move => "5".to_owned(),
                TransformMode::Rotate => "90".to_owned(),
                TransformMode::Scale => "2".to_owned(),
            };
            c.transform_enter(mode, Units::Mm);
            let now = c.document().image(layer).unwrap().clone();
            match mode {
                TransformMode::Move => {
                    assert!(now.centre().distance(start.centre() + Vec2::new(5.0, 0.0)) < 1e-9);
                }
                TransformMode::Rotate => {
                    assert!((now.placement.rotation - std::f64::consts::FRAC_PI_2).abs() < 1e-9);
                    assert!(now.centre().distance(start.centre()) < 1e-9);
                }
                TransformMode::Scale => {
                    assert!((now.size_mm().x - 2.0 * start.size_mm().x).abs() < 1e-9);
                    assert!(
                        now.centre().distance(start.centre()) < 1e-9,
                        "about its centre"
                    );
                }
            }
            assert!(c.undo_label().is_some_and(|l| l.ends_with("reference")));
            c.undo();
            assert_eq!(
                c.document().image(layer),
                Some(&start),
                "{mode:?}: undo restores"
            );
        }
    }

    /// A blank editor with one rectangle drawn by the Rectangle tool, all of
    /// it selected.
    fn rectangle() -> AppState {
        let mut c = AppState::default();
        c.load(Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::ZERO, Vec2::new(20.0, 10.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        let lines: Vec<_> = c
            .doc
            .sketcher
            .document()
            .entities()
            .iter()
            .filter(|(_, e)| matches!(e.geom, Geom::Line { .. }))
            .map(|(id, _)| id)
            .collect();
        assert_eq!(lines.len(), 4);
        c.selection.items.set_all(lines);
        c
    }

    fn bottom_angle(c: &AppState) -> f64 {
        let doc = c.doc.sketcher.document();
        let (lo, hi) = doc
            .entities()
            .iter()
            .filter_map(|(id, _)| doc.line(id))
            .map(|l| (l.a, l.b))
            .min_by(|a, b| (a.0.y + a.1.y).total_cmp(&(b.0.y + b.1.y)))
            .unwrap_or((Vec2::ZERO, Vec2::ZERO));
        let d = hi - lo;
        // Modulo a quarter turn: the lowest edge may be a side once rotated.
        d.y.atan2(d.x).to_degrees().rem_euclid(90.0)
    }

    /// Regression (#219): the owner couldn't rotate anything. A rectangle's
    /// own horizontal and vertical constraints refused every rotation.
    #[test]
    fn the_rotate_tool_rotates_a_drawn_rectangle_in_one_undo_step() {
        let mut c = rectangle();
        let before = c.doc.sketcher.document().constraints().len();
        assert!(before > 0, "the rectangle tool constrains its sides");
        c.set_modify(Modify::Transform(TransformMode::Rotate));
        assert!(c.can_transform(), "the selection is kept");
        c.tools.transform.angle_deg = 30.0;
        c.transform_ok(TransformMode::Rotate, Units::Mm);
        assert!(
            (bottom_angle(&c) - 30.0).abs() < 1e-6,
            "{}",
            bottom_angle(&c)
        );
        assert!(
            c.doc
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("removed")),
            "the dropped constraints are named: {:?}",
            c.doc.notice
        );
        assert_eq!(c.tool(), Tool::Select);
        c.undo();
        assert!(bottom_angle(&c).abs() < 1e-9);
        assert_eq!(c.doc.sketcher.document().constraints().len(), before);
    }

    #[test]
    fn move_and_scale_tools_apply_typed_values_and_copy() {
        let mut c = rectangle();
        c.set_modify(Modify::Transform(TransformMode::Move));
        c.tools.typed = "5".to_owned();
        c.transform_enter(TransformMode::Move, Units::Mm);
        let xs: Vec<f64> = c
            .doc
            .sketcher
            .document()
            .entities()
            .iter()
            .filter_map(|(_, e)| match e.geom {
                Geom::Point { pos } => Some(pos.x),
                _ => None,
            })
            .collect();
        assert!(xs.iter().all(|x| *x >= 5.0 - 1e-9), "{xs:?}");
        // Scale ×2 as a copy keeps the original.
        let n = c.doc.sketcher.document().entities().len();
        c.set_modify(Modify::Transform(TransformMode::Scale));
        c.tools.transform.factor = 2.0;
        c.tools.transform.copy = true;
        c.transform_ok(TransformMode::Scale, Units::Mm);
        assert_eq!(c.doc.sketcher.document().entities().len(), n * 2);
        // Nothing to apply is refused with a hint, not an empty undo step.
        let mut c = rectangle();
        c.set_modify(Modify::Transform(TransformMode::Rotate));
        let undo = c.undo_label().map(str::to_owned);
        c.transform_ok(TransformMode::Rotate, Units::Mm);
        assert_eq!(c.undo_label().map(str::to_owned), undo);
        assert!(c.doc.notice.is_some());
    }

    fn gizmo(mode: TransformMode) -> Gizmo {
        Gizmo {
            mode,
            origin: Pos2::new(100.0, 100.0),
            angle_deg: 0.0,
            factor: 1.0,
        }
    }

    #[test]
    fn grips_are_where_they_are_drawn() {
        let m = gizmo(TransformMode::Move);
        assert_eq!(m.grip_at(Pos2::new(100.0, 100.0)), Some(Grip::MoveFree));
        assert_eq!(m.grip_at(Pos2::new(150.0, 102.0)), Some(Grip::MoveX));
        // Screen y grows down, so the Y arrow points up.
        assert_eq!(m.grip_at(Pos2::new(101.0, 50.0)), Some(Grip::MoveY));
        assert_eq!(m.grip_at(Pos2::new(50.0, 50.0)), None);
        let r = gizmo(TransformMode::Rotate);
        assert_eq!(r.grip_at(Pos2::new(160.0, 100.0)), Some(Grip::Ring));
        assert_eq!(r.grip_at(Pos2::new(100.0, 40.0)), Some(Grip::Ring));
        assert_eq!(r.grip_at(Pos2::new(100.0, 100.0)), Some(Grip::Pivot));
        let s = gizmo(TransformMode::Scale);
        let c = s.corner();
        assert_eq!(s.grip_at(c), Some(Grip::Factor));
        assert_eq!(s.grip_at(Pos2::new(100.0, 100.0)), Some(Grip::Pivot));
    }

    #[test]
    fn the_ghost_is_the_transformed_shape() {
        let l = Shape::Line(Line::new(Vec2::new(1.0, 0.0), Vec2::new(2.0, 0.0)));
        let t = Transform::Rotate {
            center: Vec2::ZERO,
            angle: core::f64::consts::FRAC_PI_2,
        };
        let Shape::Line(m) = moved_shape(&l, &t) else {
            panic!("a line stays a line");
        };
        assert!(m.a.approx_eq(Vec2::new(0.0, 1.0), 1e-12));
        let c = Shape::Circle(Circle {
            center: Vec2::new(1.0, 1.0),
            radius: 2.0,
        });
        let s = Transform::Scale {
            center: Vec2::ZERO,
            factor: 3.0,
        };
        let Shape::Circle(m) = moved_shape(&c, &s) else {
            panic!("a circle stays a circle");
        };
        assert!(m.center.approx_eq(Vec2::new(3.0, 3.0), 1e-12) && (m.radius - 6.0).abs() < 1e-12);
    }

    /// #558: the toggle's defaults, and a typed and a dragged angle on a
    /// linear pattern, each one undo step that shifts nothing sideways.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn rotating_a_pattern_offers_whole_or_each() {
        use locus_doc::{Axis, Command, LinearDir, RecipeKind};
        let mut c = AppState::default();
        c.load(Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::ZERO, Vec2::new(8.0, 4.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        let lines = |c: &AppState| -> Vec<EntityId> {
            let d = c.document();
            d.entities()
                .iter()
                .filter(|(i, e)| d.line(*i).is_some() && !e.construction)
                .map(|(i, _)| i)
                .collect()
        };
        let source = lines(&c);
        assert!(c.apply_reporting(&Command::AddRecipe {
            kind: RecipeKind::Linear {
                dir1: LinearDir {
                    axis: Axis::X,
                    count: "4".to_owned(),
                    spacing: "12".to_owned(),
                    symmetric: false,
                },
                dir2: None,
            },
            sources: source.clone(),
        }));
        assert_eq!(c.pattern_mode(), None, "nothing selected");
        c.selection.items.set_all(source.iter().copied());
        assert_eq!(c.pattern_mode(), Some(PatternMode::Each), "the source only");
        c.selection.items.set_all(lines(&c));
        assert_eq!(c.pattern_mode(), Some(PatternMode::Whole));
        let middle = |c: &AppState| {
            let d = c.document();
            let ls = lines(c);
            ls.iter().fold(Vec2::ZERO, |a, i| {
                let l = d.line(*i).unwrap();
                a + l.a.lerp(l.b, 0.5)
            }) * (1.0 / ls.len() as f64)
        };
        let before = middle(&c);
        for mode in [PatternMode::Whole, PatternMode::Each] {
            c.selection.items.set_all(lines(&c));
            c.set_modify(Modify::Transform(TransformMode::Rotate));
            c.tools.transform.pattern = Some(mode);
            // Typed, then as a drag on the ring sets it.
            for deg in [25.0, 40.5] {
                c.selection.items.set_all(lines(&c));
                c.tools.transform.angle_deg = deg;
                assert!(
                    c.apply_transform(TransformMode::Rotate, Units::Mm),
                    "{:?}",
                    c.doc.notice
                );
                assert!(
                    middle(&c).distance(before) < 1e-3,
                    "{mode:?} {deg}: not sideways"
                );
                c.undo();
                assert!(middle(&c).distance(before) < 1e-9);
            }
        }
    }

    /// One frame of the canvas with these events.
    fn frame(c: &mut AppState, ctx: &egui::Context, events: Vec<egui::Event>) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, EVec2::new(1600.0, 1000.0))),
            events,
            ..egui::RawInput::default()
        };
        let settings = crate::settings::Settings::default();
        let mut status = crate::views::canvas::Status::default();
        let _ = ctx
            .run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
            .cleared();
    }

    fn press_enter(c: &mut AppState, ctx: &egui::Context) {
        press(c, ctx, egui::Key::Enter);
    }

    fn press(c: &mut AppState, ctx: &egui::Context, key: egui::Key) {
        for pressed in [true, false] {
            let key = egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            frame(c, ctx, vec![key]);
        }
    }

    /// A 20 × 10 rectangle with its four lines selected.
    fn selected_rectangle() -> (AppState, egui::Context) {
        let ctx = egui::Context::default();
        let mut c = AppState::default();
        frame(&mut c, &ctx, Vec::new());
        c.load(Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::ZERO, Vec2::new(20.0, 10.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        let lines: Vec<_> = c
            .document()
            .entities()
            .iter()
            .filter(|(_, e)| matches!(e.geom, Geom::Line { .. }))
            .map(|(id, _)| id)
            .collect();
        c.selection.items.set_all(lines);
        frame(&mut c, &ctx, Vec::new());
        (c, ctx)
    }

    fn points(c: &AppState) -> Vec<Vec2> {
        let entities = c.document().entities().iter();
        entities
            .filter_map(|(_, e)| match e.geom {
                Geom::Point { pos } => Some(pos),
                _ => None,
            })
            .collect()
    }

    /// #962: dragging a handle gives the drawing the keyboard, and Enter
    /// then applies the move, turn or scale as one undo step.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn enter_applies_after_dragging_a_handle() {
        let modes = [
            TransformMode::Move,
            TransformMode::Rotate,
            TransformMode::Scale,
        ];
        // With the pointer left where the drag ended, and gone from the
        // drawing, which still has the keyboard.
        for (mode, away) in modes.into_iter().flat_map(|m| [(m, false), (m, true)]) {
            let (mut c, ctx) = selected_rectangle();
            // Free of the rectangle's constraints, so that it can turn.
            let held: Vec<_> = c.document().constraints().keys().copied().collect();
            for id in held {
                c.apply_reporting(&Command::RemoveConstraint { id });
            }
            frame(&mut c, &ctx, Vec::new());
            let before = points(&c);
            c.set_modify(Modify::Transform(mode));
            frame(&mut c, &ctx, Vec::new());
            let g = c.gizmo(mode, c.view.rect).unwrap();
            let (from, to) = match mode {
                TransformMode::Move => (g.origin, g.origin + EVec2::new(60.0, 40.0)),
                TransformMode::Rotate => (g.knob(), g.origin + EVec2::new(0.0, -RING_PT)),
                TransformMode::Scale => (g.corner(), g.corner() + EVec2::new(30.0, -30.0)),
            };
            let button = |pos, pressed| egui::Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(&mut c, &ctx, vec![egui::Event::PointerMoved(from)]);
            frame(&mut c, &ctx, vec![button(from, true)]);
            frame(&mut c, &ctx, vec![egui::Event::PointerMoved(to)]);
            frame(&mut c, &ctx, vec![button(to, false)]);
            frame(&mut c, &ctx, Vec::new());
            assert!(!c.tools.transform.is_identity(mode), "{mode:?}: dragged");
            assert_eq!(points(&c), before, "{mode:?}: not applied yet");

            if away {
                frame(&mut c, &ctx, vec![egui::Event::PointerGone]);
            }
            press_enter(&mut c, &ctx);
            assert_eq!(c.modify(), None, "{mode:?} {away}: the tool closed");
            assert_ne!(points(&c), before, "{mode:?}: applied");
            c.undo();
            assert_eq!(points(&c), before, "{mode:?}: one step");
        }
    }

    /// #962: with a tool open, Enter is the tool's: it never turns into
    /// Move. With none open it still opens Move (#642).
    #[test]
    fn enter_opens_move_only_when_no_tool_is_open() {
        let move_tool = Modify::Transform(TransformMode::Move);
        for m in Modify::ALL.into_iter().filter(|m| *m != move_tool) {
            let (mut c, ctx) = selected_rectangle();
            c.set_modify(m);
            if c.modify() != Some(m) {
                continue;
            }
            c.view.focus_canvas = true;
            frame(&mut c, &ctx, Vec::new());
            press_enter(&mut c, &ctx);
            assert_ne!(c.modify(), Some(move_tool), "{m:?}");
        }
        let (mut c, ctx) = selected_rectangle();
        c.view.focus_canvas = true;
        frame(&mut c, &ctx, Vec::new());
        press_enter(&mut c, &ctx);
        assert_eq!(c.modify(), Some(move_tool));
    }

    /// #962: a boolean waiting for Enter gets it, with lines selected too
    /// and the drawing holding the keyboard.
    #[test]
    fn enter_applies_a_boolean_with_lines_selected() {
        let (mut c, ctx) = selected_rectangle();
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::new(10.0, 5.0), Vec2::new(30.0, 15.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        frame(&mut c, &ctx, Vec::new());
        let area = |c: &AppState, x, y| c.region_at(Vec2::new(x, y));
        let keys = [area(&c, 2.0, 2.0), area(&c, 28.0, 13.0)];
        c.selection
            .regions
            .selected
            .extend(keys.into_iter().flatten().take(1));
        c.start_combine(locus_region::BoolOp::Subtract);
        let other = area(&c, 28.0, 13.0);
        c.combine_click(other);
        assert!(c.selection.regions.combine.is_some());
        assert!(!c.selection.items.is_empty());

        c.view.focus_canvas = true;
        let over = egui::Event::PointerMoved(c.view.rect.center());
        frame(&mut c, &ctx, vec![over]);
        press_enter(&mut c, &ctx);
        assert_eq!(c.modify(), None);
        assert_eq!(c.document().booleans().len(), 1);
    }

    /// #962: the Offset panel reads Enter by another path; it gets it too,
    /// with lines selected and the pointer gone from the drawing.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn enter_applies_an_offset_with_the_pointer_away() {
        let (mut c, ctx) = selected_rectangle();
        c.set_modify(Modify::Offset);
        let bottom = c
            .document()
            .entities()
            .iter()
            .find(|(id, _)| c.document().line(*id).is_some_and(|l| l.a.y == l.b.y))
            .map(|(id, _)| id)
            .unwrap();
        let at = Pick::free(Vec2::new(10.0, 0.0));
        c.tool_event(ToolEvent::Click(at), Some(bottom), Units::Mm);
        c.tools.corner.text.offset = "2".to_owned();
        assert!(c.tools.offset_draft.is_some());
        let before = points(&c).len();

        c.view.focus_canvas = true;
        frame(&mut c, &ctx, vec![egui::Event::PointerGone]);
        press_enter(&mut c, &ctx);
        assert!(points(&c).len() > before, "{:?}", c.doc.notice);
    }

    /// #962: with the drawing holding the keyboard, Esc cancels just the
    /// move, turn or scale; the selection stays, also when a second Esc
    /// closes the tool.
    #[test]
    fn esc_cancels_the_move_and_keeps_the_selection() {
        for mode in [
            TransformMode::Move,
            TransformMode::Rotate,
            TransformMode::Scale,
        ] {
            let (mut c, ctx) = selected_rectangle();
            let before = points(&c);
            c.set_modify(Modify::Transform(mode));
            c.tools.transform.set_typed(mode, 3.0);
            c.view.focus_canvas = true;
            frame(&mut c, &ctx, Vec::new());

            press(&mut c, &ctx, egui::Key::Escape);
            assert!(c.tools.transform.is_identity(mode), "{mode:?}");
            assert_eq!(c.modify(), Some(Modify::Transform(mode)), "{mode:?}");
            assert_eq!(c.selection.items.iter().count(), 4, "{mode:?}");

            press(&mut c, &ctx, egui::Key::Escape);
            assert_eq!(c.modify(), None, "{mode:?}");
            assert_eq!(c.selection.items.iter().count(), 4, "{mode:?}");
            assert_eq!(points(&c), before, "{mode:?}");
        }
    }
}

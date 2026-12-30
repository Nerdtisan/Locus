// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Offset tool, Fusion style (#218, design §6.6, SPEC §6.2, ADR 0010,
//! 0011).
//!
//! Clicking a curve picks its connected chain (Chain is ticked by default).
//! The distance can then be set two ways, which are one value:
//! - drag the arrow on the canvas. Dragging across the curve switches
//!   sides.
//! - type a number or an expression in the dialog, whose field takes focus.
//!
//! A live preview shows the result, and ⇅ or Flip reverses the side.
//! Enter or OK adds the offset recipe as one command (§11). Its distance
//! stays an editable label on the canvas. Clicking an existing offset picks
//! it for editing instead.
//!
//! Clicking a visible part of a joined shape's outline takes the whole
//! shape (#939); a line the joined shape hides is not picked.

use super::corner_dialog::field;
use crate::modify_tool::Modify;
use crate::render::Frame;
use crate::scene::Shape;
use crate::settings::Units;
use crate::state::AppState;
use crate::theme::LengthField as _;
use egui::{Align2, FontId, PointerButton, Pos2, Rect, Stroke, Vec2 as EVec2};
use locus_doc::recipe::RecipeKind;
use locus_doc::{BooleanId, Command, Document, EntityId, RecipeId};
use locus_geom::{Arc, Circle, Line, Vec2};

/// The arrow head's length on the offset curve, and the handle's grab
/// radius (screen points).
pub(super) const HEAD_PT: f32 = 22.0;
pub(super) const GRAB_PT: f32 = 12.0;
/// The ⇅ flip control sits this far behind the arrow's base.
const FLIP_PT: f32 = 22.0;

/// An offset being set up: picked, not yet committed.
#[derive(Clone, Debug)]
pub struct OffsetDraft {
    /// The curve that was clicked.
    pub pick: EntityId,
    /// The curves offset: the chain through `pick`, or `pick` alone. None
    /// for a joined shape.
    pub sources: Vec<EntityId>,
    /// The joined shape offset (#939), instead of curves.
    pub of: Option<BooleanId>,
    /// The point on the picked curve nearest the click: the arrow's base.
    pub base: Vec2,
    /// Unit direction a positive distance goes at `base`.
    pub plus: Vec2,
    /// The arrow is being dragged.
    pub dragging: bool,
    /// The dialog's field should take focus (just picked).
    pub focus: bool,
    /// The preview for `key`: (distance, sharp, sources).
    preview: Option<((u64, bool, usize), Vec<Shape>)>,
}

/// The point of `s` nearest `p`.
pub(super) fn closest(s: &Shape, p: Vec2) -> Vec2 {
    match s {
        Shape::Point(q) => *q,
        Shape::Line(l) => l.closest_point(p),
        Shape::Circle(c) => c.closest_point(p),
        Shape::Arc(a) => a.closest_point(p),
        Shape::Cubic(c) => c.closest_point(p),
    }
}

/// The curves an offset recipe over `sources` would make, from a scratch
/// copy of the document (nothing is committed).
pub(super) fn offset_shapes(
    doc: &Document,
    sources: &[EntityId],
    distance: f64,
    sharp: bool,
) -> Vec<Shape> {
    let cmd = Command::AddRecipe {
        kind: RecipeKind::Offset {
            distance,
            sharp,
            expr: None,
            of: None,
        },
        sources: sources.to_vec(),
    };
    super::pattern_tool::recipe_preview(doc, &cmd)
}

/// A segment of an area's outline, as the canvas draws it.
fn seg_shape(seg: &locus_region::Seg) -> Shape {
    match *seg {
        locus_region::Seg::Line { a, b } => Shape::Line(Line { a, b }),
        locus_region::Seg::Arc {
            center,
            radius,
            sweep,
            ..
        } if sweep.abs() >= std::f64::consts::TAU - 1e-9 => {
            Shape::Circle(Circle { center, radius })
        }
        locus_region::Seg::Arc { center, sweep, .. } => {
            // Arcs run counter-clockwise (SPEC §4).
            let (start, end) = if sweep > 0.0 {
                (seg.start(), seg.end())
            } else {
                (seg.end(), seg.start())
            };
            Shape::Arc(Arc { center, start, end })
        }
    }
}

/// A segment of a joined shape's drawn outline, as the canvas draws it.
fn drawn_shape(shape: &locus_export::pipeline::Shape) -> Shape {
    use locus_export::pipeline::Shape as Out;
    match *shape {
        Out::Line(l) => Shape::Line(l),
        Out::Arc(a) => Shape::Arc(a),
        Out::Circle(c) => Shape::Circle(c),
        Out::Cubic(c) => Shape::Cubic(c),
    }
}

/// The point of `shapes` nearest `p`, and the shape it is on.
fn nearest_of(shapes: impl Iterator<Item = Shape>, p: Vec2) -> Option<(Shape, Vec2)> {
    shapes
        .map(|s| (s, closest(&s, p)))
        .min_by(|a, b| a.1.distance(p).total_cmp(&b.1.distance(p)))
}

/// How small a trial distance finds which way an offset of `picked` goes.
fn probe(picked: &Shape) -> f64 {
    (picked.bbox().max - picked.bbox().min).length().max(1.0) * 0.01
}

/// Which way the offset `shapes`, made a small way out, lies from `base`.
fn towards(shapes: &[Shape], base: Vec2) -> Vec2 {
    nearest_of(shapes.iter().copied(), base)
        .map(|(_, q)| q - base)
        .filter(|d| d.length() > f64::EPSILON)
        .map_or(Vec2::new(0.0, 1.0), |d| d / d.length())
}

/// Where the arrow handle sits (world mm): on the offset result, at the
/// point nearest where `base` moves by `distance` along `plus` (#336,
/// design §6.6). Every shape Offset supports (lines, arcs, circles,
/// rectangles, polygons, slots, Béziers, open and closed chains) has a
/// result, so the handle is always on the curve it moves. Before the
/// preview exists, or at zero distance, it is that moved point.
pub(super) fn handle_point(
    base: Vec2,
    plus: Vec2,
    distance: f64,
    preview: Option<&[Shape]>,
) -> Vec2 {
    let target = base + plus * distance;
    if distance == 0.0 {
        return base;
    }
    preview
        .into_iter()
        .flatten()
        .map(|s| closest(s, target))
        .min_by(|a, b| a.distance(target).total_cmp(&b.distance(target)))
        .unwrap_or(target)
}

/// The offset arrow (#336): a thin leader from `base` (on the source) to
/// the handle `tip` (on the result), a filled arrow standing on the result
/// and the distance read-out beyond it. Returns the screen direction the
/// arrow points.
pub(super) fn draw_offset_arrow(
    frame: &Frame<'_>,
    base_w: Vec2,
    plus_w: Vec2,
    distance: f64,
    base: Pos2,
    tip: Pos2,
    dragging: bool,
) -> EVec2 {
    let c = frame.pal.selected;
    let p = frame.painter;
    // The direction a growing distance moves the handle.
    let ahead = frame.view.to_screen(base_w + plus_w, frame.rect) - base;
    let plus = if ahead.length() > 0.0 {
        ahead.normalized()
    } else {
        EVec2::Y
    };
    let dir = if distance < 0.0 { -plus } else { plus };
    p.line_segment([base, tip], Stroke::new(1.0, c));
    p.circle_filled(base, 2.5, c);
    let w = if dragging { 3.0 } else { 2.0 };
    let head_tip = tip + dir * HEAD_PT;
    p.line_segment([tip, head_tip - dir * 8.0], Stroke::new(w, c));
    let side = EVec2::new(-dir.y, dir.x) * 6.0;
    p.add(egui::Shape::convex_polygon(
        vec![
            head_tip,
            head_tip - dir * 10.0 + side,
            head_tip - dir * 10.0 - side,
        ],
        c,
        Stroke::NONE,
    ));
    crate::render::handle_mark(
        p,
        tip,
        crate::scene::Handle::Control,
        c,
        frame.pal.background,
    );
    if dragging {
        p.circle_stroke(
            tip,
            crate::theme::HANDLE_PX / 2.0 + 3.0,
            Stroke::new(1.5, c),
        );
    }
    p.circle_stroke(tip, GRAB_PT - 2.0, Stroke::new(1.0, c.gamma_multiply(0.5)));
    // The read-out beyond the tip, on the side the arrow points to.
    let anchor = if dir.x < -0.3 {
        Align2::RIGHT_CENTER
    } else {
        Align2::LEFT_CENTER
    };
    p.text(
        head_tip + dir * 8.0,
        anchor,
        format!("offset {}", frame.units.format_len(distance)),
        FontId::monospace(13.0),
        frame.pal.hover,
    );
    dir
}

/// What the Offset tool's click would pick.
enum Target {
    /// A joined shape, its piece of outline and the point on it.
    Joined(BooleanId, Shape, Vec2),
    /// An existing offset.
    Offset(RecipeId),
    /// Nothing: a joined shape hides the line there.
    Hidden,
    /// The curve itself, with its chain.
    Curve,
}

impl AppState {
    /// The curves an offset would make, of `of` or else of `sources`.
    pub(super) fn shapes_offset(
        &self,
        of: Option<BooleanId>,
        sources: &[EntityId],
        distance: f64,
        sharp: bool,
    ) -> Vec<Shape> {
        let Some(of) = of else {
            return offset_shapes(self.doc.sketcher.document(), sources, distance, sharp);
        };
        // From the shape's result as it is: a scratch copy of the drawing
        // would have to find every area again.
        let Some(Ok(area)) = self.doc.sketcher.boolean_results().get(&of) else {
            return Vec::new();
        };
        let join = if sharp {
            locus_region::Join::Miter {
                limit: locus_doc::offset::MITER_LIMIT,
            }
        } else {
            locus_region::Join::Round
        };
        locus_region::offset(area, distance, join)
            .loops
            .iter()
            .flat_map(|l| &l.edges)
            .map(|e| seg_shape(&e.seg))
            .collect()
    }

    /// Which way a positive distance goes at `base`, on `picked`.
    pub(super) fn plus_at(
        &self,
        of: Option<BooleanId>,
        sources: &[EntityId],
        base: Vec2,
        picked: &Shape,
    ) -> Vec2 {
        towards(&self.shapes_offset(of, sources, probe(picked), true), base)
    }

    /// The segments of joined shape `of`'s outline as drawn.
    pub(super) fn joined_outline(&self, of: BooleanId) -> impl Iterator<Item = Shape> + '_ {
        self.doc
            .scene
            .results
            .iter()
            .filter(move |r| r.tag.get() == of.get())
            .flat_map(|r| &r.paths)
            .flat_map(|p| &p.segs)
            .map(|s| drawn_shape(&s.shape))
    }

    /// The joined shape whose drawn outline is under `at`: it, the piece of
    /// outline and the point on it.
    fn joined_at(&self, at: Vec2) -> Option<(BooleanId, Shape, Vec2)> {
        let tol = self.view.tol_pt / self.view.camera.pt_per_mm;
        let booleans = self.doc.sketcher.document().booleans();
        booleans
            .keys()
            .filter(|b| {
                self.doc
                    .scene
                    .results
                    .iter()
                    .any(|r| r.tag.get() == b.get() && !r.style.stroke_off)
            })
            .filter_map(|&b| {
                let (shape, base) = nearest_of(self.joined_outline(b), at)?;
                Some((b, shape, base))
            })
            .filter(|(_, _, base)| base.distance(at) <= tol)
            .min_by(|a, b| a.2.distance(at).total_cmp(&b.2.distance(at)))
    }

    /// Is curve `id` not drawn at `at`, because a joined shape hides it?
    fn hidden_by_a_join(&self, id: EntityId, at: Vec2) -> bool {
        let replaced = &self.doc.scene.replaced;
        if replaced.curves.contains(&id) {
            return true;
        }
        let tol = self.view.tol_pt / self.view.camera.pt_per_mm;
        replaced.kept.get(&id).is_some_and(|left| {
            !left
                .iter()
                .any(|s| closest(&Shape::from(*s), at).distance(at) <= tol)
        })
    }

    /// What a click with the Offset tool on curve `id` at `at` picks: the
    /// hover lights the same (#994).
    fn offset_target(&self, id: EntityId, at: Vec2) -> Target {
        let doc = self.doc.sketcher.document();
        // A joined shape's outline wins over a source line along it, though
        // not over an offset of that same shape.
        let joined = self.joined_at(at).filter(|(of, ..)| {
            !doc.driven_by(id).is_some_and(|r| {
                matches!(
                    doc.recipe(r).map(|r| &r.kind),
                    Some(RecipeKind::Offset { of: Some(b), .. }) if b == of
                )
            })
        });
        if let Some((of, shape, base)) = joined {
            return Target::Joined(of, shape, base);
        }
        if let Some(rid) = doc.driven_by(id)
            && matches!(
                doc.recipe(rid).map(|r| &r.kind),
                Some(RecipeKind::Offset { .. })
            )
        {
            return Target::Offset(rid);
        }
        if self.hidden_by_a_join(id, at) {
            return Target::Hidden;
        }
        Target::Curve
    }

    /// The hovered curve as the Offset tool shows it: whether it is lit
    /// itself, and what is lit in its place, the whole of a joined shape or
    /// of an offset, as a click picks all of it (#994).
    pub(super) fn offset_hover(&self) -> (Option<EntityId>, Vec<Shape>) {
        let hover = self.selection.hover;
        let as_is = (hover, Vec::new());
        if self.modify() != Some(Modify::Offset) {
            return as_is;
        }
        let Some((id, at)) = hover.zip(self.tools.offset_at) else {
            return as_is;
        };
        match self.offset_target(id, at) {
            Target::Joined(of, ..) => (None, self.joined_outline(of).collect()),
            Target::Hidden => (None, Vec::new()),
            Target::Offset(rid) => (None, self.offset_outline(rid)),
            Target::Curve => as_is,
        }
    }

    /// Every curve of offset `rid` as drawn.
    fn offset_outline(&self, rid: RecipeId) -> Vec<Shape> {
        let doc = self.doc.sketcher.document();
        self.doc
            .scene
            .items
            .iter()
            .filter(|i| doc.driven_by(i.id) == Some(rid) && !matches!(i.shape, Shape::Point(_)))
            .map(|i| i.shape)
            .collect()
    }

    /// A click with the Offset tool on curve `id` at `at`: pick an existing
    /// offset, or start a draft on the curve's chain.
    pub(crate) fn offset_click(&mut self, id: EntityId, at: Vec2, units: Units) {
        match self.offset_target(id, at) {
            Target::Joined(of, shape, base) => {
                self.start_offset(id, Vec::new(), Some(of), base, &shape);
                return;
            }
            Target::Offset(rid) => {
                self.tools.offset_draft = None;
                self.tools.offset_pick = Some(rid);
                self.edit_offset(rid, units);
                return;
            }
            Target::Hidden => {
                self.doc.notice = Some("That line is hidden by the joined shape".to_owned());
                return;
            }
            Target::Curve => {}
        }
        let sources = self.offset_sources(id);
        if sources.is_empty() {
            self.doc.notice = Some("That curve can't be offset".to_owned());
            return;
        }
        // The piece of the picked entity nearest the click: a text is many
        // outline pieces with one id (#347), so its handle sits by the click.
        let pieces = self.doc.scene.items.iter().filter(|i| i.id == id);
        let Some((shape, base)) = nearest_of(pieces.map(|i| i.shape), at) else {
            return;
        };
        self.start_offset(id, sources, None, base, &shape);
    }

    /// Start a draft on `sources`, or on the joined shape `of`, its arrow at
    /// `base` on `shape`.
    fn start_offset(
        &mut self,
        id: EntityId,
        sources: Vec<EntityId>,
        of: Option<BooleanId>,
        base: Vec2,
        shape: &Shape,
    ) {
        let plus = self.plus_at(of, &sources, base, shape);
        self.selection.items.set_all(sources.iter().copied());
        self.tools.offset_pick = None;
        self.tools.offset_draft = Some(OffsetDraft {
            pick: id,
            sources,
            of,
            base,
            plus,
            dragging: false,
            focus: true,
            preview: None,
        });
        self.doc.notice = None;
    }

    /// The chain through `id`, or `id` alone with Chain unticked.
    fn offset_sources(&self, id: EntityId) -> Vec<EntityId> {
        let doc = self.doc.sketcher.document();
        let chain = locus_doc::offset::chain_through(doc, id);
        if self.tools.corner.offset_chain || chain.is_empty() {
            chain
        } else {
            vec![id]
        }
    }

    /// The draft's distance (mm) and expression, from the dialog's field.
    pub(crate) fn offset_value(&self, units: Units) -> Result<(f64, Option<String>), String> {
        let (d, expr) = field(
            &self.tools.corner.text.offset,
            false,
            units,
            self.doc.sketcher.document(),
        )?;
        if d == 0.0 || !d.is_finite() {
            return Err("The distance can't be zero".to_owned());
        }
        Ok((d, expr))
    }

    /// Set the distance from the arrow or Flip, as a plain number.
    fn set_offset_distance(&mut self, mm: f64, units: Units) {
        self.tools.corner.text.offset = crate::state::format_value(mm, false, units);
    }

    /// Enter / OK: add the offset as one undo step and pick it, so its
    /// distance can be edited at once. The tool stays for the next one.
    pub(crate) fn offset_ok(&mut self, units: Units) -> bool {
        let Some(draft) = self.tools.offset_draft.clone() else {
            return false;
        };
        let (distance, expr) = match self.offset_value(units) {
            Ok(v) => v,
            Err(why) => {
                self.doc.notice = Some(why);
                return false;
            }
        };
        let add = Command::AddRecipe {
            kind: RecipeKind::Offset {
                distance,
                sharp: self.tools.corner.sharp,
                expr,
                of: draft.of,
            },
            sources: draft.sources,
        };
        let c = &self.tools.corner;
        let cmd = crate::views::recipes::with_include(
            self.doc.sketcher.document(),
            add,
            c.offset_fill,
            c.offset_style,
            false,
        );
        let ok = self.apply_reporting(&cmd);
        if ok {
            // The new offset's arrow stays where the draft's was (#444).
            self.tools.offset_anchor = Some(draft.base);
            self.tools.offset_draft = None;
            self.selection.items.clear();
            self.tools.offset_pick = self
                .doc
                .sketcher
                .document()
                .recipes()
                .keys()
                .last()
                .copied();
        }
        ok
    }

    /// Esc: drop the draft (or the picked offset). Returns whether there was
    /// one, so a second Esc leaves the tool.
    pub(crate) fn offset_esc(&mut self) -> bool {
        let had =
            self.tools.offset_draft.take().is_some() || self.tools.offset_pick.take().is_some();
        if had {
            self.selection.items.clear();
            self.doc.notice = None;
        }
        had
    }

    /// Flip the side without changing the size (⇅, design §6.6).
    pub(crate) fn offset_flip(&mut self, units: Units) {
        let text = self.tools.corner.text.offset.trim().to_owned();
        if let Some(v) = crate::state::parse_number(&text) {
            let mm = if units == Units::Inch { v * 25.4 } else { v };
            self.set_offset_distance(-mm, units);
        } else if let Some(inner) = text.strip_prefix("-(").and_then(|t| t.strip_suffix(')')) {
            self.tools.corner.text.offset = inner.to_owned();
        } else {
            self.tools.corner.text.offset = format!("-({text})");
        }
    }

    /// Screen positions of the arrow's base (on the source), its handle
    /// (on the offset result, #336) and the ⇅ control.
    fn offset_arrow(&self, d: &OffsetDraft, distance: f64, rect: Rect) -> (Pos2, Pos2, Pos2) {
        let cam = &self.view.camera;
        let base = cam.to_screen(d.base, rect);
        let preview = d.preview.as_ref().map(|(_, s)| s.as_slice());
        let tip = cam.to_screen(handle_point(d.base, d.plus, distance, preview), rect);
        let ahead = cam.to_screen(d.base + d.plus, rect) - base;
        let dir = if ahead.length() > 0.0 {
            ahead.normalized()
        } else {
            EVec2::Y
        };
        let sign = if distance < 0.0 { -1.0 } else { 1.0 };
        let flip = base - dir * FLIP_PT * sign;
        (base, tip, flip)
    }

    /// Pointer input while Offset is active: drag the arrow, click ⇅, or
    /// pick a curve. Returns true when the pointer was used here.
    pub(crate) fn offset_pointer(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        rect: Rect,
        units: Units,
    ) -> bool {
        let Some(d) = self.tools.offset_draft.clone() else {
            return false;
        };
        let distance = self.offset_value(units).map_or(0.0, |v| v.0);
        let (_, tip, flip) = self.offset_arrow(&d, distance, rect);
        let press = super::press_pos(ui, resp);
        if self.view.rubber.is_none()
            && resp.drag_started_by(PointerButton::Primary)
            && press.is_some_and(|p| p.distance(tip) <= GRAB_PT)
            && let Some(draft) = self.tools.offset_draft.as_mut()
        {
            draft.dragging = true;
        }
        if d.dragging || self.tools.offset_draft.as_ref().is_some_and(|x| x.dragging) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            if let Some(p) = super::drag_pos(ui) {
                let w = self.view.camera.to_world(p, rect);
                let step = if ui.input(|i| i.modifiers.shift) {
                    1.0
                } else {
                    0.1
                };
                let mm = ((w - d.base).dot(d.plus) / step).round() * step;
                if mm != 0.0 {
                    self.set_offset_distance(mm, units);
                }
            }
            if !super::left_held(ui)
                && let Some(draft) = self.tools.offset_draft.as_mut()
            {
                draft.dragging = false;
            }
            return true;
        }
        if let Some(h) = resp.hover_pos()
            && (h.distance(tip) <= GRAB_PT || h.distance(flip) <= GRAB_PT)
        {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked_by(PointerButton::Primary)
            && press.is_some_and(|p| p.distance(flip) <= GRAB_PT)
        {
            self.offset_flip(units);
            return true;
        }
        // A click on the handle focuses the distance (design §6.6); it
        // isn't a new pick.
        let on_handle = press.is_some_and(|p| p.distance(tip) <= GRAB_PT)
            && resp.clicked_by(PointerButton::Primary);
        if on_handle && let Some(draft) = self.tools.offset_draft.as_mut() {
            draft.focus = true;
        }
        on_handle
    }

    /// Recompute the preview when the distance, corners or chain changed:
    /// it comes from a scratch copy of the document, so not every frame.
    pub(crate) fn refresh_offset_preview(&mut self, units: Units) {
        let Some(d) = self.tools.offset_draft.as_ref() else {
            return;
        };
        let Ok((mm, _)) = self.offset_value(units) else {
            if let Some(draft) = self.tools.offset_draft.as_mut() {
                draft.preview = None;
            }
            return;
        };
        let key = (mm.to_bits(), self.tools.corner.sharp, d.sources.len());
        if d.preview.as_ref().is_some_and(|(k, _)| *k == key) {
            return;
        }
        let shapes = self.shapes_offset(d.of, &d.sources, mm, self.tools.corner.sharp);
        if let Some(draft) = self.tools.offset_draft.as_mut() {
            draft.preview = Some((key, shapes));
        }
    }

    /// The preview, the arrow, ⇅ and the heads-up distance.
    pub(crate) fn draw_offset_draft(&self, frame: &Frame<'_>) {
        let units = frame.units;
        let Some(d) = self.tools.offset_draft.as_ref() else {
            return;
        };
        let distance = self.offset_value(units).map_or(0.0, |v| v.0);
        if let Some((_, shapes)) = d.preview.as_ref() {
            frame.draw_preview(shapes);
        }
        let (base, tip, flip) = self.offset_arrow(d, distance, frame.rect);
        let c = frame.pal.selected;
        let p = frame.painter;
        let dir = draw_offset_arrow(frame, d.base, d.plus, distance, base, tip, d.dragging);
        // ⇅ drawn as two opposed arrowheads along the arrow's axis (the
        // default fonts have no such glyph).
        p.circle_stroke(flip, 9.0, Stroke::new(1.5, c));
        let half = EVec2::new(-dir.y, dir.x) * 2.5;
        for s in [1.0, -1.0] {
            let tip2 = flip + dir * 6.0 * s;
            p.add(egui::Shape::convex_polygon(
                vec![
                    tip2,
                    flip + dir * 1.5 * s + half,
                    flip + dir * 1.5 * s - half,
                ],
                c,
                Stroke::NONE,
            ));
        }
    }

    /// The Offset command dialog: the draft's fields, or the picked offset's.
    pub(crate) fn offset_dialog(&mut self, ui: &egui::Ui, rect: Rect, units: Units) {
        let draft = self
            .tools
            .offset_draft
            .as_ref()
            .map(|d| (d.sources.len(), d.focus, d.pick, d.of.is_some()));
        if let Some(d) = self.tools.offset_draft.as_mut() {
            d.focus = false;
        }
        let picked = self.offset_selected();
        let error = draft.and_then(|_| self.offset_value(units).err());
        let (mut ok, mut cancel, mut flip, mut rechain) = (false, false, false, false);
        let mut cancel_pick = false;
        let mut explode = None;
        let mut remove = None;
        let mut edited = None;
        let unit = units.label();
        // While its arrow is dragged, the field shows the dragged distance
        // (#444).
        let params = picked
            .and_then(|rid| self.offset_params(rid))
            .map(|(d, sharp)| {
                (
                    self.tools
                        .offset_edit
                        .as_ref()
                        .filter(|e| Some(e.rid) == picked)
                        .map_or(d, |e| e.distance),
                    sharp,
                )
            });
        let header = super::dialog::Header::new("modify.offset", "Offset");
        super::dialog::command_dialog(
            ui,
            rect,
            header,
            |_| {},
            |ui| {
                use super::dialog::{row, segmented, selection};
                let c = &mut self.tools.corner;
                match draft {
                    Some((n, focus, _, joined)) => {
                        row(ui, "Curves", |ui| {
                            let is_text = self
                                .tools
                                .offset_draft
                                .as_ref()
                                .and_then(|d| d.sources.first())
                                .and_then(|id| self.doc.sketcher.document().text(*id))
                                .is_some();
                            let text = if joined {
                                "1 joined shape".to_owned()
                            } else if is_text {
                                "1 text".to_owned()
                            } else {
                                super::dialog::count(n, "curve", "curves")
                            };
                            cancel_pick = selection(ui, &text, true, false).1;
                        });
                        row(ui, "", |ui| {
                            let mut whole = true;
                            let on = if joined {
                                &mut whole
                            } else {
                                &mut c.offset_chain
                            };
                            ui.add_enabled_ui(!joined, |ui| {
                                rechain = crate::theme::checkbox(ui, on, "Chain selection")
                                    .on_hover_text(
                                        "Offset every curve joined end to end with the picked one",
                                    )
                                    .on_disabled_hover_text(
                                        "A joined shape's whole outline is always taken",
                                    )
                                    .changed();
                            });
                        });
                        row(ui, "Include", |ui| {
                            crate::views::recipes::include_boxes(
                                ui,
                                &mut c.offset_fill,
                                &mut c.offset_style,
                            );
                        });
                        row(ui, "Distance", |ui| {
                            let out = egui::TextEdit::singleline(&mut c.text.offset)
                                .desired_width(110.0)
                                .show(ui);
                            let r = out.response.response.clone();
                            if focus {
                                super::corner_dialog::focus_all(ui, &r, out.state, &c.text.offset);
                            }
                            let step = crate::theme::DragStep::length(units, -1e6);
                            crate::theme::drag_text(ui, &r, &mut c.text.offset, step);
                            super::dialog::field_enter(ui, &r);
                            r.on_hover_text("A number, or an expression over parameters; + grows a closed chain or goes left");
                            ui.weak(unit);
                        });
                        row(ui, "Direction", |ui| {
                            flip = ui
                                .button("Flip")
                                .on_hover_text("Offset to the other side, keeping the distance")
                                .clicked();
                        });
                        row(ui, "Corners", |ui| {
                            if let Some(v) =
                                segmented(ui, c.sharp, &[(false, "Round"), (true, "Sharp")])
                            {
                                c.sharp = v;
                            }
                        });
                        ui.weak(
                            "The offset stays live: it follows the source until you explode it.",
                        );
                        if let Some(why) = &error {
                            ui.colored_label(ui.visuals().error_fg_color, why);
                        }
                        let (o, x) =
                            super::dialog::footer(ui, error.as_deref().map_or(Ok(()), Err));
                        ok |= o;
                        cancel = x;
                    }
                    None => match (picked, params) {
                        (Some(rid), Some((mut d, mut sharp))) => {
                            row(ui, "Offset", |ui| {
                                selection(ui, "1 offset", true, false);
                            });
                            let mut changed = false;
                            row(ui, "Distance", |ui| {
                                // One undo step, when a drag is let go (#588).
                                let units = crate::theme::units(ui);
                                let (r, e) = crate::theme::number(ui, "offset", d, true, |f| {
                                    f.speed(0.1).max_decimals(3).length(units)
                                });
                                r.on_hover_text("Drag or click to type, or double-click the label on the canvas for an expression");
                                if let Some(crate::theme::Edit::Done(v)) = e
                                    && v != d
                                {
                                    d = v;
                                    changed = true;
                                }
                            });
                            row(ui, "Direction", |ui| {
                                if ui
                                    .button("Flip")
                                    .on_hover_text("Offset to the other side, keeping the distance")
                                    .clicked()
                                {
                                    d = -d;
                                    changed = true;
                                }
                            });
                            row(ui, "Corners", |ui| {
                                if let Some(v) =
                                    segmented(ui, sharp, &[(false, "Round"), (true, "Sharp")])
                                {
                                    sharp = v;
                                    changed = true;
                                }
                            });
                            if changed && d != 0.0 {
                                edited = Some((rid, d, sharp));
                            }
                            row(ui, "", |ui| {
                                if ui
                                    .button("Explode")
                                    .on_hover_text("Turn the offset into ordinary geometry")
                                    .clicked()
                                {
                                    explode = Some(rid);
                                }
                                if ui.button("Remove").clicked() {
                                    remove = Some(rid);
                                }
                            });
                            cancel = super::dialog::close_footer(ui);
                        }
                        _ => {
                            row(ui, "Curves", |ui| {
                                selection(ui, "Click a curve or an offset", false, true);
                            });
                            cancel = super::dialog::footer(ui, Err("Pick a curve first")).1;
                        }
                    },
                }
            },
        );
        if cancel_pick {
            self.offset_esc();
        }
        if let Some((rid, d, sharp)) = edited {
            self.set_offset_params(rid, d, sharp);
        }
        if let Some(rid) = explode {
            self.finish_offset(rid, true);
        }
        if let Some(rid) = remove {
            self.finish_offset(rid, false);
        }
        if rechain && let Some((_, _, pick, _)) = draft {
            let sources = self.offset_sources(pick);
            self.selection.items.set_all(sources.iter().copied());
            if let Some(d) = self.tools.offset_draft.as_mut() {
                d.sources = sources;
                d.preview = None;
            }
        }
        if flip {
            self.offset_flip(units);
        }
        let field = super::dialog::take_enter(ui.ctx());
        if ok || field.is_some() {
            let applied = self.offset_ok(units);
            super::dialog::keep_refused(ui.ctx(), field, applied);
        } else if cancel && !self.offset_esc() {
            self.set_tool(crate::tools::Tool::Select);
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)] // a missing fixture should fail loudly
mod tests {
    use super::*;
    use crate::modify_tool::Modify;
    use crate::testutil::Cleared as _;
    use crate::tool::ToolEvent;
    use crate::tools::{Pick, Tool};

    /// A blank editor with a 20 × 10 rectangle and the Offset tool picking
    /// its bottom edge at (10, 0).
    fn drafted() -> (AppState, EntityId) {
        let mut c = AppState::default();
        c.load(Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::ZERO, Vec2::new(20.0, 10.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_modify(Modify::Offset);
        let doc = c.doc.sketcher.document();
        let bottom = doc
            .entities()
            .iter()
            .find(|(id, _)| {
                doc.line(*id)
                    .is_some_and(|l| l.a.y.abs() < 1e-9 && l.b.y.abs() < 1e-9)
            })
            .map(|(id, _)| id)
            .expect("the bottom edge");
        let at = Vec2::new(10.0, 0.0);
        c.tool_event(ToolEvent::Click(Pick::free(at)), Some(bottom), Units::Mm);
        (c, bottom)
    }

    fn recipes(c: &AppState) -> usize {
        c.doc.sketcher.document().recipes().len()
    }

    /// Owner hand-check (#218): a closed profile takes one pick, one value
    /// and Enter.
    #[test]
    fn one_pick_one_value_enter() {
        let (mut c, _) = drafted();
        let d = c
            .tools
            .offset_draft
            .clone()
            .expect("a draft, nothing committed yet");
        assert_eq!(recipes(&c), 0);
        assert_eq!(d.sources.len(), 4, "the whole chain");
        // + grows a closed chain, so it points down (outside) at the bottom.
        assert!(d.plus.y < -0.99, "{:?}", d.plus);
        c.tools.corner.text.offset = "3".to_owned();
        assert!(c.offset_ok(Units::Mm));
        assert_eq!(recipes(&c), 1);
        assert_eq!(c.undo_label(), Some("Add offset"));
        assert!(c.offset_selected().is_some(), "picked for editing");
        assert!(c.tools.offset_draft.is_none());
        assert_eq!(c.modify(), Some(Modify::Offset), "ready for the next one");
    }

    #[test]
    fn flip_reverses_the_side_and_keeps_the_size() {
        let (mut c, _) = drafted();
        c.tools.corner.text.offset = "2.5".to_owned();
        c.offset_flip(Units::Mm);
        assert_eq!(c.offset_value(Units::Mm).ok().map(|v| v.0), Some(-2.5));
        c.offset_flip(Units::Mm);
        assert_eq!(c.offset_value(Units::Mm).ok().map(|v| v.0), Some(2.5));
        // An expression flips by wrapping it.
        assert!(c.apply_reporting(&Command::SetParameter {
            name: "kerf".to_owned(),
            expr: "0.2".to_owned(),
        }));
        c.tools.corner.text.offset = "kerf".to_owned();
        c.offset_flip(Units::Mm);
        assert_eq!(c.tools.corner.text.offset, "-(kerf)");
        let (v, e) = c.offset_value(Units::Mm).expect("evaluates");
        assert!((v + 0.2).abs() < 1e-12 && e.as_deref() == Some("-(kerf)"));
        c.offset_flip(Units::Mm);
        assert_eq!(c.tools.corner.text.offset, "kerf");
        // An expression distance is kept on the recipe.
        assert!(c.offset_ok(Units::Mm));
        let doc = c.doc.sketcher.document();
        assert!(doc.recipes().values().any(|r| matches!(
            &r.kind,
            RecipeKind::Offset { expr: Some(e), .. } if e == "kerf"
        )));
    }

    #[test]
    fn the_preview_matches_the_commit_and_esc_cancels() {
        let (c, _) = drafted();
        let d = c.tools.offset_draft.clone().expect("draft");
        let shapes = offset_shapes(c.doc.sketcher.document(), &d.sources, 2.0, true);
        assert_eq!(
            shapes.len(),
            4,
            "a sharp offset of a rectangle is four lines"
        );
        let (mut c, bottom) = drafted();
        // Chain unticked: only the picked edge.
        c.tools.corner.offset_chain = false;
        assert_eq!(c.offset_sources(bottom), vec![bottom]);
        assert!(c.offset_esc());
        assert!(!c.offset_esc());
        assert_eq!(recipes(&c), 0);
        // Zero is refused with a reason.
        let (mut c, _) = drafted();
        c.tools.corner.text.offset = "0".to_owned();
        assert!(!c.offset_ok(Units::Mm));
        assert!(c.doc.notice.is_some());
    }

    /// Draw `tool` with `clicks` on a blank document, then Esc.
    fn shape(tool: Tool, clicks: &[(f64, f64)]) -> AppState {
        let mut c = AppState::default();
        c.load(Document::new());
        c.set_tool(tool);
        for &(x, y) in clicks {
            c.tool_event(
                ToolEvent::Click(Pick::free(Vec2::new(x, y))),
                None,
                Units::Mm,
            );
        }
        c.tool_event(ToolEvent::Esc, None, Units::Mm);
        c
    }

    /// #336: for every kind of shape Offset takes, the arrow handle sits on
    /// the offset result, the distance away from where the curve was
    /// picked, and dragging it there gives back that distance.
    #[test]
    fn the_handle_sits_on_the_offset_of_every_shape() {
        let cases: Vec<(&str, AppState)> = vec![
            ("line", shape(Tool::Line, &[(0.0, 0.0), (30.0, 0.0)])),
            (
                "open chain",
                shape(Tool::Line, &[(0.0, 0.0), (30.0, 0.0), (30.0, 20.0)]),
            ),
            ("circle", shape(Tool::Circle, &[(0.0, 0.0), (10.0, 0.0)])),
            (
                "arc",
                shape(
                    Tool::ArcThreePoint,
                    &[(-10.0, 0.0), (10.0, 0.0), (0.0, 10.0)],
                ),
            ),
            (
                "rectangle",
                shape(Tool::RectCorner, &[(0.0, 0.0), (30.0, 20.0)]),
            ),
            ("polygon", shape(Tool::Polygon, &[(0.0, 0.0), (15.0, 0.0)])),
            (
                "slot",
                shape(Tool::Slot, &[(0.0, 0.0), (30.0, 0.0), (30.0, 5.0)]),
            ),
            (
                "bezier",
                shape(Tool::Bezier, &[(0.0, 0.0), (20.0, 10.0), (40.0, 0.0)]),
            ),
        ];
        for (name, mut c) in cases {
            let doc = c.doc.sketcher.document();
            let curve = c
                .doc
                .scene
                .items
                .iter()
                .find(|i| !i.construction && !matches!(i.shape, Shape::Point(_)))
                .map(|i| (i.id, i.shape))
                .unwrap_or_else(|| panic!("{name}: something drawn"));
            assert!(doc.entity(curve.0).is_some());
            let kind_ok = match name {
                "circle" => matches!(curve.1, Shape::Circle(_)),
                "arc" => matches!(curve.1, Shape::Arc(_)),
                "bezier" => matches!(curve.1, Shape::Cubic(_)),
                "slot" => matches!(curve.1, Shape::Line(_) | Shape::Arc(_)),
                _ => matches!(curve.1, Shape::Line(_)),
            };
            assert!(kind_ok, "{name}: drew {:?}", curve.1);
            // Pick it at a point on the curve.
            let at = closest(&curve.1, Vec2::new(7.0, 3.0));
            c.set_modify(Modify::Offset);
            c.tool_event(ToolEvent::Click(Pick::free(at)), Some(curve.0), Units::Mm);
            let d = c
                .tools
                .offset_draft
                .clone()
                .unwrap_or_else(|| panic!("{name}: a draft"));
            c.tools.corner.text.offset = "2".to_owned();
            c.refresh_offset_preview(Units::Mm);
            let d2 = c.tools.offset_draft.clone().expect("draft");
            let shapes = d2
                .preview
                .as_ref()
                .map(|(_, s)| s.clone())
                .unwrap_or_default();
            assert!(!shapes.is_empty(), "{name}: a preview");
            let h = handle_point(d.base, d.plus, 2.0, Some(&shapes));
            let on = shapes
                .iter()
                .map(|s| closest(s, h).distance(h))
                .fold(f64::INFINITY, f64::min);
            assert!(on < 1e-6, "{name}: the handle is on the offset ({on})");
            let gap = h.distance(d.base);
            assert!(
                (gap - 2.0).abs() < 0.05,
                "{name}: the handle is the distance away ({gap})"
            );
            // Dragging along the arrow measures the same distance.
            let measured = (h - d.base).dot(d.plus);
            assert!((measured - 2.0).abs() < 0.05, "{name}: {measured}");
        }
        // Text (#347): picked by a glyph's outline, the handle is on the
        // offset of the outline.
        let mut c = AppState::default();
        c.load(Document::new());
        c.set_tool(Tool::Text);
        c.tools.text_settings.content = "O".to_owned();
        c.tool_event(ToolEvent::Click(Pick::free(Vec2::ZERO)), None, Units::Mm);
        c.close_text_dialog();
        let (text, piece) = c
            .doc
            .scene
            .items
            .iter()
            .find(|i| {
                matches!(
                    c.doc.sketcher.document().entity(i.id).map(|e| &e.geom),
                    Some(locus_doc::Geom::Text { .. })
                )
            })
            .map(|i| (i.id, i.shape))
            .expect("a placed text");
        let at = closest(&piece, Vec2::new(0.0, 0.0));
        c.set_modify(Modify::Offset);
        c.tool_event(ToolEvent::Click(Pick::free(at)), Some(text), Units::Mm);
        let d = c.tools.offset_draft.clone().expect("text: a draft");
        assert_eq!(d.sources, vec![text]);
        c.tools.corner.text.offset = "1".to_owned();
        c.refresh_offset_preview(Units::Mm);
        let shapes = c
            .tools
            .offset_draft
            .as_ref()
            .and_then(|d| d.preview.as_ref().map(|(_, s)| s.clone()))
            .unwrap_or_default();
        assert!(!shapes.is_empty(), "text: a preview");
        let h = handle_point(d.base, d.plus, 1.0, Some(&shapes));
        let gap = h.distance(d.base);
        assert!(
            (gap - 1.0).abs() < 0.1,
            "text: the handle is 1 mm out ({gap})"
        );
        assert!(c.offset_ok(Units::Mm), "text: committed");
        // No preview yet, or zero: the moved point, or the base.
        let b = Vec2::new(1.0, 1.0);
        let up = Vec2::new(0.0, 1.0);
        assert_eq!(handle_point(b, up, 3.0, None), Vec2::new(1.0, 4.0));
        assert_eq!(handle_point(b, up, 0.0, None), b);
    }

    fn union_of(targets: Vec<locus_region::RegionKey>, keep_sources: bool) -> locus_doc::Boolean {
        locus_doc::Boolean {
            op: locus_region::BoolOp::Union,
            targets,
            tools: Vec::new(),
            result: Some(locus_doc::boolean::BooleanResult {
                style: Default::default(),
                keep_sources,
                fill_over: false,
            }),
            follow: None,
            picked: None,
            old_search: false,
        }
    }

    /// Two 40 × 30 rectangles that overlap, joined, with the Offset tool on
    /// (#939).
    fn joined(keep_sources: bool) -> (AppState, BooleanId) {
        let mut c = AppState::default();
        c.load(Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [(0.0, 0.0), (40.0, 30.0), (20.0, 10.0), (60.0, 50.0)] {
            let click = ToolEvent::Click(Pick::free(Vec2::new(p.0, p.1)));
            c.tool_event(click, None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        let targets = c
            .doc
            .sketcher
            .regions()
            .iter()
            .map(|r| r.key.clone())
            .collect();
        assert!(c.apply_reporting(&Command::AddBoolean {
            boolean: union_of(targets, keep_sources),
        }));
        let of = *c
            .doc
            .sketcher
            .document()
            .booleans()
            .keys()
            .next()
            .expect("a union");
        c.set_modify(Modify::Offset);
        (c, of)
    }

    /// Click the Offset tool at `at`, on the curve the canvas would hit.
    fn click(c: &mut AppState, at: Vec2) {
        let tol = c.view.tol_pt / c.view.camera.pt_per_mm;
        let id = crate::hit::pick_curve(&c.doc.scene.items, at, tol).expect("a curve");
        c.tool_event(ToolEvent::Click(Pick::free(at)), Some(id), Units::Mm);
    }

    fn extent(shapes: &[Shape]) -> [f64; 4] {
        let b = shapes
            .iter()
            .map(Shape::bbox)
            .reduce(locus_geom::Aabb::union)
            .expect("shapes");
        [b.min.x, b.min.y, b.max.x, b.max.y].map(|v| (v * 1e3).round() / 1e3)
    }

    /// #939: a click on a visible part of a joined shape's outline takes the
    /// whole shape, kept source lines along it or not; its preview is what
    /// is committed, and it can be edited by its arrow and its dialog.
    #[test]
    fn a_click_on_a_joined_outline_takes_the_whole_shape() {
        for keep in [false, true] {
            let (mut c, of) = joined(keep);
            click(&mut c, Vec2::new(10.0, 0.0));
            let d = c.tools.offset_draft.clone().expect("a draft");
            assert_eq!((d.of, d.sources.len()), (Some(of), 0), "keep {keep}");
            assert!(d.plus.y < -0.99, "out of the shape: {:?}", d.plus);
            c.tools.corner.text.offset = "2".to_owned();
            c.refresh_offset_preview(Units::Mm);
            let preview = c
                .tools
                .offset_draft
                .as_ref()
                .and_then(|d| d.preview.clone());
            let preview = preview.expect("a preview").1;
            assert_eq!(extent(&preview), [-2.0, -2.0, 62.0, 52.0]);
            assert!(c.offset_ok(Units::Mm));
            let rid = c.offset_selected().expect("picked for editing");
            let out = |c: &AppState| {
                let doc = c.doc.sketcher.document();
                let shapes: Vec<Shape> = c
                    .doc
                    .scene
                    .items
                    .iter()
                    .filter(|i| doc.driven_by(i.id) == Some(rid))
                    .filter(|i| !matches!(i.shape, Shape::Point(_)))
                    .map(|i| i.shape)
                    .collect();
                extent(&shapes)
            };
            assert_eq!(out(&c), [-2.0, -2.0, 62.0, 52.0]);
            c.set_offset_params(rid, 3.0, true);
            assert_eq!(out(&c), [-3.0, -3.0, 63.0, 53.0], "{:?}", c.doc.notice);
            c.tools.offset_anchor = Some(Vec2::new(10.0, -3.0));
            assert!(c.offset_edit_begin(rid));
            c.offset_edit_drag_to(Vec2::new(10.0, -5.0), false);
            assert!(c.offset_edit_release());
            assert_eq!(out(&c), [-5.0, -5.0, 65.0, 55.0]);
            let cmd = c.offset_command(rid, Some(1.0), "").expect("a command");
            assert!(c.apply_reporting(&cmd));
            assert_eq!(out(&c), [-1.0, -1.0, 61.0, 51.0]);
        }
    }

    /// #939: a line the joined shape hides is not picked.
    #[test]
    fn a_hidden_line_is_not_picked() {
        let (mut c, _) = joined(false);
        // The first rectangle's right side, inside the second.
        click(&mut c, Vec2::new(40.0, 20.0));
        assert!(c.tools.offset_draft.is_none());
        assert_eq!(
            c.doc.notice.as_deref(),
            Some("That line is hidden by the joined shape")
        );
        // Kept, it is drawn, so it is offset as any line.
        let (mut c, _) = joined(true);
        click(&mut c, Vec2::new(40.0, 20.0));
        let d = c.tools.offset_draft.clone().expect("a draft");
        assert_eq!((d.of, d.sources.len()), (None, 4));
    }

    /// Two circles of radius 120, their centres at `a` and `b`.
    fn two_circles(a: Vec2, b: Vec2) -> AppState {
        let mut c = AppState::default();
        c.load(Document::new());
        for at in [a, b] {
            c.set_tool(Tool::Circle);
            for p in [at, at + Vec2::new(120.0, 0.0)] {
                c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
            }
            c.tool_event(ToolEvent::Esc, None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        c
    }

    fn centres(c: &AppState) -> Vec<(EntityId, Vec2)> {
        c.doc
            .sketcher
            .document()
            .entities()
            .iter()
            .filter_map(|(_, e)| match e.geom {
                locus_doc::Geom::Circle { center, .. } => Some(center),
                _ => None,
            })
            .filter_map(|p| Some((p, c.doc.sketcher.document().point_pos(p)?)))
            .collect()
    }

    /// #939: an offset has its own points over its source's centres, a last
    /// digit off them. The pointer takes the source's, which can be dragged.
    #[test]
    fn a_source_centre_is_dragged_from_under_an_offset() {
        let spots = [
            (-120.0, -20.0),
            (-97.3, -11.7),
            (-100.0, -10.0),
            (13.1, 7.9),
            (-41.7, 33.3),
        ];
        for (x, y) in spots {
            for joined_shape in [false, true] {
                let a = Vec2::new(x, y);
                for gap in [190.0, 230.0, 240.0, 190.7] {
                    let mut c = two_circles(a, a + Vec2::new(gap, 0.0));
                    let sources = centres(&c);
                    let targets = c
                        .doc
                        .sketcher
                        .regions()
                        .iter()
                        .map(|r| r.key.clone())
                        .collect();
                    if joined_shape {
                        assert!(c.apply_reporting(&Command::AddBoolean {
                            boolean: union_of(targets, false),
                        }));
                    }
                    c.set_modify(Modify::Offset);
                    c.tools.corner.text.offset = "5".to_owned();
                    c.tools.corner.sharp = true;
                    click(&mut c, a - Vec2::new(120.0, 0.0));
                    assert!(c.offset_ok(Units::Mm), "{:?}", c.doc.notice);
                    c.set_tool(Tool::Select);
                    // Over the point and a little off it, as a press lands.
                    let off = [
                        (0.0, 0.0),
                        (0.7, 0.3),
                        (-0.4, 0.9),
                        (-0.8, -0.6),
                        (0.3, -1.1),
                    ];
                    let reach = c.pick_tol().curve / 2.0;
                    let presses = sources.iter().flat_map(|&(p, at)| {
                        off.map(|(dx, dy)| (p, at + Vec2::new(dx, dy) * reach))
                    });
                    for (point, at) in presses {
                        let hit = crate::hit::pick(&c.doc.scene.items, at, c.pick_tol());
                        assert_eq!(hit, Some(point), "{joined_shape} at {at:?}");
                        let snapped =
                            crate::hit::pick_point(&c.doc.scene.items, at, c.pick_tol().curve);
                        assert_eq!(
                            snapped.map(|s| s.0),
                            Some(point),
                            "{joined_shape} at {at:?}"
                        );
                    }
                }
            }
        }
    }

    /// #994: the hover lights what a click would pick: the joined shape
    /// over its outline, nothing over a hidden line, a plain curve itself.
    #[test]
    fn the_hover_lights_what_a_click_picks() {
        let a = Vec2::new(-90.0, 0.0);
        let mut c = two_circles(a, a + Vec2::new(167.0, 0.0));
        c.set_modify(Modify::Offset);
        let tol = c.view.tol_pt / c.view.camera.pt_per_mm;
        let hover = |c: &mut AppState, at: Vec2| {
            c.selection.hover = crate::hit::pick_curve(&c.doc.scene.items, at, tol);
            c.tools.offset_at = Some(at);
            assert!(c.selection.hover.is_some(), "{at:?}");
            c.offset_hover()
        };
        let outer = a - Vec2::new(120.0, 0.0);
        let inner = a + Vec2::new(120.0, 0.0);
        let (lit, shape) = hover(&mut c, outer);
        assert!(lit.is_some() && shape.is_empty(), "no joined shape yet");
        let targets = c
            .doc
            .sketcher
            .regions()
            .iter()
            .map(|r| r.key.clone())
            .collect();
        assert!(c.apply_reporting(&Command::AddBoolean {
            boolean: union_of(targets, false),
        }));
        c.set_modify(Modify::Offset);
        let (lit, shape) = hover(&mut c, outer);
        assert!(lit.is_none() && !shape.is_empty(), "the joined shape");
        let (lit, shape) = hover(&mut c, inner);
        assert!(lit.is_none() && shape.is_empty(), "a hidden line");
    }

    /// #994: over an offset the whole of it lights, not the curve under
    /// the pointer, as a click picks the offset.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn the_hover_lights_the_whole_offset() {
        let a = Vec2::new(-90.0, 0.0);
        let mut c = two_circles(a, a + Vec2::new(167.0, 0.0));
        let targets = c
            .doc
            .sketcher
            .regions()
            .iter()
            .map(|r| r.key.clone())
            .collect();
        assert!(c.apply_reporting(&Command::AddBoolean {
            boolean: union_of(targets, false),
        }));
        c.set_modify(Modify::Offset);
        // Offset the joined shape, then hover one of the offset's curves.
        let tol = c.view.tol_pt / c.view.camera.pt_per_mm;
        let outer = a - Vec2::new(120.0, 0.0);
        let id = crate::hit::pick_curve(&c.doc.scene.items, outer, tol).unwrap();
        c.offset_click(id, outer, Units::Mm);
        c.tools.corner.text.offset = "10".to_owned();
        assert!(c.offset_ok(Units::Mm), "{:?}", c.doc.notice);
        let out = outer - Vec2::new(10.0, 0.0);
        c.selection.hover = crate::hit::pick_curve(&c.doc.scene.items, out, tol);
        c.tools.offset_at = Some(out);
        let doc = c.document();
        let rid = doc.driven_by(c.selection.hover.unwrap()).unwrap();
        let pieces = doc.recipe(rid).unwrap().instances().count();
        let (lit, shape) = c.offset_hover();
        assert!(
            lit.is_none() && shape.len() >= 2,
            "{} of {pieces}",
            shape.len()
        );
        assert_eq!(shape, c.offset_outline(rid));
    }

    /// #336: pressing the handle on the offset curve and dragging it, in
    /// real egui frames through the canvas, sets the distance live; a
    /// click on it keeps the draft and focuses the value.
    #[test]
    fn dragging_the_handle_on_the_curve_sets_the_distance() {
        use egui::{Event, PointerButton as B, RawInput, pos2, vec2};
        let (mut c, _) = drafted();
        c.tools.corner.text.offset = "2".to_owned();
        let ctx = egui::Context::default();
        let settings = crate::settings::Settings {
            display: crate::settings::Display {
                snap_grid: false,
                ..Default::default()
            },
            ..Default::default()
        };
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
        frame(&mut c, Vec::new());
        frame(&mut c, Vec::new());
        let d = c.tools.offset_draft.clone().expect("draft");
        let (_, tip, _) = c.offset_arrow(&d, 2.0, c.view.rect);
        // The handle is on the offset: 2 mm below the bottom edge.
        let w = c.view.camera.to_world(tip, c.view.rect);
        assert!((w.y + 2.0).abs() < 0.05, "{w:?}");
        let btn = |pos, pressed| Event::PointerButton {
            pos,
            button: B::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        // Drag it 5 mm further out (down).
        let to = c.view.camera.to_screen(Vec2::new(w.x, -7.0), c.view.rect);
        frame(&mut c, vec![Event::PointerMoved(tip)]);
        frame(&mut c, vec![btn(tip, true)]);
        for i in 1..=8 {
            let f = i as f32 / 8.0;
            frame(&mut c, vec![Event::PointerMoved(tip + (to - tip) * f)]);
        }
        frame(&mut c, vec![btn(to, false)]);
        frame(&mut c, Vec::new());
        let v = c.offset_value(Units::Mm).expect("a value").0;
        assert!((v - 7.0).abs() < 0.11, "dragged to {v}");
        assert!(c.tools.offset_draft.is_some(), "still a draft");
    }

    /// #365: Delete on an offset removes it at once; Delete on its source
    /// asks first, then removes both in one undo step.
    #[test]
    fn deleting_an_offset_or_its_source() {
        let (mut c, bottom) = drafted();
        c.tools.corner.text.offset = "3".to_owned();
        assert!(c.offset_ok(Units::Mm));
        let rid = c.offset_selected().expect("the offset");
        let out = c
            .doc
            .sketcher
            .document()
            .recipe(rid)
            .and_then(|r| r.instances().next())
            .expect("an output");
        c.selection.items.set_all([out]);
        c.delete_selection();
        assert!(
            c.tools.pending_delete.is_none(),
            "no question for the offset itself"
        );
        assert_eq!(recipes(&c), 0);
        assert!(c.doc.sketcher.document().entity(bottom).is_some());
        // Again, deleting the source this time.
        let (mut c, bottom) = drafted();
        c.tools.corner.text.offset = "3".to_owned();
        assert!(c.offset_ok(Units::Mm));
        c.selection.items.set_all([bottom]);
        c.delete_selection();
        assert_eq!(c.tools.pending_delete.as_ref().map(|p| p.1), Some(1));
        assert_eq!(recipes(&c), 1, "nothing yet");
        c.confirm_delete(false);
        assert_eq!(recipes(&c), 1, "cancelled");
        c.selection.items.set_all([bottom]);
        c.delete_selection();
        c.confirm_delete(true);
        assert_eq!(recipes(&c), 0);
        assert!(c.doc.sketcher.document().entity(bottom).is_none());
        c.undo();
        assert_eq!(recipes(&c), 1, "one undo step");
    }

    /// #369: a Bézier's offset adds no visible points: its biarc joints and
    /// centres are marked derived (not drawn), the source's points aren't.
    #[test]
    fn a_bezier_offset_shows_no_extra_points() {
        let mut c = AppState::default();
        c.load(Document::new());
        let pt = |c: &mut AppState, x: f64, y: f64| {
            let doc = c.doc.sketcher.document();
            let id = EntityId::new(doc.next_id());
            assert!(c.apply_reporting(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                geom: locus_doc::Geom::Point {
                    pos: Vec2::new(x, y)
                },
                style: Default::default(),
            }));
            id
        };
        let p = [
            pt(&mut c, 0.0, 0.0),
            pt(&mut c, 10.0, 40.0),
            pt(&mut c, 30.0, -40.0),
            pt(&mut c, 40.0, 0.0),
        ];
        assert!(c.apply_reporting(&Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            geom: locus_doc::Geom::Bezier {
                start: p[0],
                start_ctrl: p[1],
                end_ctrl: p[2],
                end: p[3],
            },
            style: Default::default(),
        }));
        let visible = |c: &AppState| {
            c.doc
                .scene
                .items
                .iter()
                .filter(|i| matches!(i.shape, Shape::Point(_)) && !i.derived_point)
                .count()
        };
        let before = visible(&c);
        let curve = c
            .doc
            .scene
            .items
            .iter()
            .find(|i| matches!(i.shape, Shape::Cubic(_)))
            .map(|i| (i.id, i.shape))
            .expect("a Bézier");
        c.set_modify(Modify::Offset);
        let at = closest(&curve.1, Vec2::new(20.0, 5.0));
        c.tool_event(ToolEvent::Click(Pick::free(at)), Some(curve.0), Units::Mm);
        c.tools.corner.text.offset = "2".to_owned();
        assert!(c.offset_ok(Units::Mm));
        let points = c
            .doc
            .scene
            .items
            .iter()
            .filter(|i| matches!(i.shape, Shape::Point(_)))
            .count();
        assert!(points > before + 4, "the offset has many points ({points})");
        assert_eq!(visible(&c), before, "none of them is drawn");
    }
}

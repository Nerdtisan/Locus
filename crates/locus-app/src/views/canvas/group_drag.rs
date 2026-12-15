// SPDX-License-Identifier: AGPL-3.0-or-later
//! Dragging a whole selection in Select (#591): a press on any part of a
//! selection of several entities, or inside a selected region, moves all of
//! it, keeping its shape, as one Move (the Move tool's own plan: patterns,
//! text and constraints behave the same). With Alt, or on anything else, a
//! drag pulls the one edge or point as before (#71).

use super::moved_shape;
use crate::render::Frame;
use crate::scene::Shape;
use crate::settings::Units;
use crate::state::AppState;
use egui::{Align2, FontId, PointerButton, Pos2, Rect};
use locus_doc::transform::{Transform, transform};
use locus_doc::{Command, Constraint, ConstraintId, Document, Editor, EntityId, Geom};
use locus_geom::Vec2;

/// How far the pointer travels before a press is a drag, points: a click on
/// a selected shape must not move it.
const MIN_PT: f64 = 3.0;

/// A whole-selection drag in progress. UI only, never in the document.
#[derive(Clone, Debug)]
pub(crate) struct GroupDrag {
    ids: Vec<EntityId>,
    from: Vec2,
    delta: Vec2,
    /// Past [`MIN_PT`]: it moves.
    moving: bool,
}

/// A move that constraints refused, to do without them (#591).
#[derive(Clone, Debug)]
pub struct MoveWithout {
    ids: Vec<EntityId>,
    delta: Vec2,
    /// What has to go: as few as free it.
    remove: Vec<ConstraintId>,
    /// Those, named.
    pub(crate) names: String,
}

/// The constraints of `doc` less `gone`, or `None` if they can't go.
fn freed(doc: &Document, gone: &[ConstraintId]) -> Option<Document> {
    let mut ed = Editor::new(doc.clone());
    let commands = gone
        .iter()
        .map(|id| Command::RemoveConstraint { id: *id })
        .collect();
    ed.apply(&Command::Compound {
        label: "free".to_owned(),
        commands,
    })
    .ok()?;
    Some(ed.into_document())
}

/// Most constraints tried one by one for the fewest to remove.
const MAX_TRIED: usize = 16;

/// The fewest of `held` (so far as trying each once finds) whose removal
/// lets `ids` move; `None` when even all of them don't. Fixes go first, so
/// the sketch keeps how its parts relate.
fn fewest(
    doc: &Document,
    ids: &[EntityId],
    delta: Vec2,
    held: &[ConstraintId],
) -> Option<Vec<ConstraintId>> {
    let moves = |gone: &[ConstraintId]| {
        freed(doc, gone).is_some_and(|d| transform(&d, ids, Transform::Move(delta), false).is_ok())
    };
    let mut gone = held.to_vec();
    if !moves(&gone) {
        return None;
    }
    if gone.len() > MAX_TRIED {
        return Some(gone);
    }
    let is_fix = |id: &ConstraintId| matches!(doc.constraint(*id), Some(Constraint::Fix { .. }));
    let mut order = held.to_vec();
    order.sort_by_key(is_fix);
    for id in order {
        let fewer: Vec<_> = gone.iter().copied().filter(|g| *g != id).collect();
        if !fewer.is_empty() && moves(&fewer) {
            gone = fewer;
        }
    }
    Some(gone)
}

impl AppState {
    /// The entities a press at `w` on `hit` drags together, if any.
    pub(crate) fn group_at(&self, hit: Option<EntityId>, w: Vec2) -> Option<Vec<EntityId>> {
        let doc = self.doc.sketcher.document();
        let Some(hit) = hit else {
            // Inside a selected region: the shapes that bound the selected
            // regions.
            let key = self.region_at(w)?;
            let selected = &self.selection.regions.selected;
            if !selected.contains(&key) || self.selection.regions.combine.is_some() {
                return None;
            }
            let mut ids: Vec<EntityId> = selected
                .iter()
                .flat_map(|k| &k.bounds)
                .map(|b| EntityId::new(*b))
                .filter(|id| doc.entity(*id).is_some())
                .chain(self.selection.items.iter())
                .collect();
            ids.sort_unstable();
            ids.dedup();
            return (!ids.is_empty()).then_some(ids);
        };
        let items = &self.selection.items;
        if items.len() < 2 {
            return None;
        }
        // A selected curve's own ends and centre are part of it. A Bézier's
        // control points aren't: their handles pull the curve.
        let part = |id: EntityId| match doc.entity(id).map(|e| &e.geom) {
            Some(Geom::Line { start, end } | Geom::Bezier { start, end, .. }) => {
                hit == *start || hit == *end
            }
            Some(Geom::Arc { start, end, center }) => [*start, *end, *center].contains(&hit),
            Some(Geom::Circle { center, .. }) => hit == *center,
            Some(Geom::Text { anchor, .. }) => hit == *anchor,
            _ => false,
        };
        (items.contains(hit) || items.iter().any(part)).then(|| items.iter().collect())
    }

    pub(crate) fn begin_group_drag(&mut self, ids: Vec<EntityId>, from: Vec2) {
        self.doc.notice = None;
        self.doc.refusal = None;
        self.tools.group = Some(GroupDrag {
            ids,
            from,
            delta: Vec2::ZERO,
            moving: false,
        });
    }

    /// One frame of it. Returns `true` while it goes on and when it moved;
    /// `false` when the press turned out to be a click.
    pub(crate) fn group_frame(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        rect: Rect,
        units: Units,
    ) -> bool {
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.tools.group = None;
            return true;
        }
        let pt_per_mm = self.view.camera.pt_per_mm;
        let to = resp
            .interact_pointer_pos()
            .map(|p| self.view.camera.to_world(p, rect));
        let coarse = ui.input(|i| i.modifiers.shift);
        if let (Some(g), Some(to)) = (self.tools.group.as_mut(), to) {
            let d = to - g.from;
            g.moving |= d.length() * pt_per_mm >= MIN_PT;
            // As the Move tool's drag: 0.1 mm, or whole ones with Shift.
            let step = if coarse { 1.0 } else { 0.1 };
            let mm = |x: f64| (x / step).round() * step;
            g.delta = Vec2::new(mm(d.x), mm(d.y));
            if g.moving {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            }
        }
        if resp.dragged_by(PointerButton::Primary) && !resp.drag_stopped_by(PointerButton::Primary)
        {
            return true;
        }
        let Some(g) = self.tools.group.take() else {
            return false;
        };
        if g.moving && g.delta != Vec2::ZERO {
            self.move_entities(&g.ids, g.delta, units);
        }
        g.moving
    }

    /// Move `ids` by `delta` as the Move tool does, one undo step; refused,
    /// the constraints that hold them are named, with an offer to remove
    /// them. Nothing changes shape either way.
    pub(crate) fn move_entities(&mut self, ids: &[EntityId], delta: Vec2, units: Units) -> bool {
        let t = Transform::Move(delta);
        let ok = self.apply_plan(ids, t, false, Default::default(), "Move", units);
        if ok {
            return true;
        }
        let Some(held) = self.doc.refusal.as_ref().map(|r| r.constraints.clone()) else {
            return false;
        };
        let doc = self.doc.sketcher.document();
        // Sliding a shape along keeps every relation between its own parts
        // except a fix, so those don't hold it.
        let own = locus_doc::recipe::closure(doc, ids);
        let held: Vec<ConstraintId> = held
            .into_iter()
            .filter(|id| {
                doc.constraint(*id).is_some_and(|c| {
                    matches!(c, Constraint::Fix { .. })
                        || c.references().iter().any(|e| !own.contains(e))
                })
            })
            .collect();
        if held.is_empty() {
            return false;
        }
        let name = |ids: &[ConstraintId]| {
            ids.iter()
                .filter_map(|c| doc.constraint(*c))
                .map(|c| crate::constrain::describe(doc, c, units))
                .collect::<Vec<_>>()
                .join("; ")
        };
        let without = fewest(doc, ids, delta, &held).map(|remove| MoveWithout {
            ids: ids.to_vec(),
            delta,
            names: name(&remove),
            remove,
        });
        self.doc.notice = Some(format!("Held in place by: {}", name(&held)));
        if let Some(r) = &mut self.doc.refusal {
            r.message = Some(format!(
                "The selection was not moved. Held in place by: {}",
                name(&held)
            ));
            r.constraints = held;
            r.without = without;
        }
        false
    }

    /// The refusal's offer: remove what holds it and move, as one step.
    pub(crate) fn move_without(&mut self, m: &MoveWithout) -> bool {
        let plan = freed(self.doc.sketcher.document(), &m.remove)
            .map(|d| transform(&d, &m.ids, Transform::Move(m.delta), false));
        match plan {
            Some(Ok(plan)) => {
                let mut commands: Vec<Command> = m
                    .remove
                    .iter()
                    .map(|id| Command::RemoveConstraint { id: *id })
                    .collect();
                commands.push(plan.command);
                self.apply_reporting(&Command::Compound {
                    label: "Move".to_owned(),
                    commands,
                })
            }
            // The sketch changed since it was offered.
            Some(Err(e)) => {
                self.doc.notice = Some(e.to_string());
                false
            }
            None => false,
        }
    }

    /// The moved shapes as a ghost, and how far.
    pub(crate) fn draw_group_drag(&self, frame: &Frame<'_>) {
        let Some(g) = self.tools.group.as_ref().filter(|g| g.moving) else {
            return;
        };
        let t = Transform::Move(g.delta);
        let mut at: Option<Pos2> = None;
        let ids: std::collections::HashSet<EntityId> = g.ids.iter().copied().collect();
        let ghost: Vec<Shape> = self
            .doc
            .scene
            .items
            .iter()
            .filter(|i| ids.contains(&i.id) && !matches!(i.shape, Shape::Point(_)))
            .map(|i| {
                let p = frame.view.to_screen(i.bbox.max + g.delta, frame.rect);
                at = Some(at.map_or(p, |q| Pos2::new(q.x.max(p.x), q.y.min(p.y))));
                moved_shape(&i.shape, &t)
            })
            .collect();
        frame.draw_preview(&ghost);
        if let Some(at) = at {
            frame.painter.text(
                at + egui::vec2(6.0, -6.0),
                Align2::LEFT_BOTTOM,
                format!(
                    "dx {}  dy {}",
                    frame.units.format_len(g.delta.x),
                    frame.units.format_len(g.delta.y)
                ),
                FontId::monospace(13.0),
                frame.pal.hover,
            );
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;
    use crate::tool::ToolEvent;
    use crate::tools::{Pick, Tool};

    /// Real canvas frames.
    struct Bench {
        ctx: egui::Context,
        t: f64,
    }

    impl Bench {
        fn frame(&mut self, c: &mut AppState, alt: bool, events: Vec<egui::Event>) {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0))),
                time: Some(self.t),
                // Modifiers arrive as an event since egui 0.36.
                events: std::iter::once(egui::Event::ModifiersChanged(egui::Modifiers {
                    alt,
                    ..egui::Modifiers::NONE
                }))
                .chain(events)
                .collect(),
                ..egui::RawInput::default()
            };
            self.t += 0.05;
            let settings = crate::settings::Settings::default();
            let mut status = crate::app::Status::default();
            let _ = self
                .ctx
                .run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
                .cleared();
        }

        /// Press at `a`, drag to `b` (world), release.
        fn drag(&mut self, c: &mut AppState, alt: bool, a: Vec2, b: Vec2) {
            let s = |c: &AppState, w| c.view.camera.to_screen(w, c.view.rect);
            let modifiers = egui::Modifiers {
                alt,
                ..egui::Modifiers::NONE
            };
            let button = |pos, pressed| egui::Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers,
            };
            let (p, q) = (s(c, a), s(c, b));
            self.frame(c, alt, vec![egui::Event::PointerMoved(p)]);
            self.frame(c, alt, vec![button(p, true)]);
            for k in 1..=10 {
                let at = p + (q - p) * (k as f32 / 10.0);
                self.frame(c, alt, vec![egui::Event::PointerMoved(at)]);
            }
            self.frame(c, alt, vec![button(q, false)]);
            self.frame(c, alt, vec![]);
        }
    }

    /// A 40 × 20 mm rectangle (its curves selected) with its low corner at
    /// the origin, and canvas frames to drag it in.
    fn bench() -> (AppState, Bench) {
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::ZERO, Vec2::new(40.0, 20.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        let ids = lines(&c);
        assert_eq!(ids.len(), 4);
        c.select_entities(&ids);
        c.view.auto_fit = false;
        c.view.camera.center = Vec2::new(20.0, 10.0);
        c.view.camera.pt_per_mm = 5.0;
        let mut b = Bench {
            ctx: egui::Context::default(),
            t: 0.0,
        };
        b.frame(&mut c, false, vec![]);
        b.frame(&mut c, false, vec![]);
        c.view.camera.center = Vec2::new(20.0, 10.0);
        c.view.camera.pt_per_mm = 5.0;
        (c, b)
    }

    fn lines(c: &AppState) -> Vec<EntityId> {
        c.document()
            .entities()
            .iter()
            .filter(|(_, e)| matches!(e.geom, Geom::Line { .. }) && !e.construction)
            .map(|(id, _)| id)
            .collect()
    }

    /// The selected lines' box.
    fn bounds(c: &AppState, ids: &[EntityId]) -> (Vec2, Vec2) {
        let b = ids
            .iter()
            .filter_map(|id| c.document().line(*id))
            .map(|l| locus_geom::Aabb::from_points(l.a, l.b))
            .reduce(locus_geom::Aabb::union)
            .unwrap();
        (b.min, b.max)
    }

    fn near(a: Vec2, x: f64, y: f64) -> bool {
        a.distance(Vec2::new(x, y)) < 0.25
    }

    /// #591: dragging an edge or a corner of a selected rectangle moves all
    /// of it, one undo step, still selected.
    #[test]
    fn a_selected_shape_moves_whole() {
        for press in [Vec2::new(20.0, 0.0), Vec2::new(40.0, 20.0)] {
            let (mut c, mut b) = bench();
            let ids = lines(&c);
            b.drag(&mut c, false, press, press + Vec2::new(12.0, 8.0));
            let (lo, hi) = bounds(&c, &ids);
            assert!(near(lo, 12.0, 8.0) && near(hi, 52.0, 28.0), "{lo:?} {hi:?}");
            assert!((hi - lo).distance(Vec2::new(40.0, 20.0)) < 1e-6);
            assert_eq!(c.selection.items.iter().count(), 4, "still selected");
            assert_eq!(c.undo().as_deref(), Some("Move"));
            assert!(near(bounds(&c, &ids).0, 0.0, 0.0), "one step");
        }
    }

    /// One edge on its own, with Alt, or selected alone, drags as before.
    #[test]
    fn one_edge_still_drags_alone() {
        for alone in [false, true] {
            let (mut c, mut b) = bench();
            let ids = lines(&c);
            let press = Vec2::new(39.0, 20.0);
            if alone {
                c.clear_selection();
            }
            b.drag(&mut c, !alone, press, press + Vec2::new(12.0, 8.0));
            let (lo, hi) = bounds(&c, &ids);
            assert!((hi - lo).distance(Vec2::new(40.0, 20.0)) > 5.0, "reshaped");
            assert_eq!(c.undo_label(), Some("Drag"));
            assert_eq!(c.selection.items.iter().count(), 1);
        }
    }

    /// A click on a selected shape doesn't move it, and Esc drops the drag.
    #[test]
    fn a_click_moves_nothing() {
        let (mut c, mut b) = bench();
        let before = c.undo_label().map(str::to_owned);
        b.drag(&mut c, false, Vec2::new(20.0, 0.0), Vec2::new(20.2, 0.0));
        assert!(c.tools.group.is_none());
        assert_eq!(c.undo_label().map(str::to_owned), before);
        assert_eq!(c.selection.items.iter().count(), 1, "picked");
    }

    /// Dragging inside a selected region moves its shape.
    #[test]
    fn a_selected_region_moves_its_shape() {
        let (mut c, mut b) = bench();
        let ids = lines(&c);
        c.clear_selection();
        let key = c.regions()[0].key.clone();
        let inside = Vec2::new(20.0, 10.0);
        // Not selected yet: a box selection, as before.
        assert!(c.group_at(None, inside).is_none());
        c.selection.regions.selected.insert(key.clone());
        b.drag(&mut c, false, inside, inside + Vec2::new(-10.0, 5.0));
        let (lo, hi) = bounds(&c, &ids);
        assert!(
            near(lo, -10.0, 5.0) && near(hi, 30.0, 25.0),
            "{lo:?} {hi:?}"
        );
        assert!(c.selection.regions.selected.contains(&key));
    }

    /// Held by a fixed point: nothing changes, the constraints are named,
    /// and the offer removes them and moves in one step.
    #[test]
    fn a_held_shape_says_why_and_offers_to_free_it() {
        let (mut c, mut b) = bench();
        let ids = lines(&c);
        let Some(Geom::Line { start, .. }) = c.document().entity(ids[0]).map(|e| e.geom.clone())
        else {
            panic!("a line");
        };
        assert!(c.apply_reporting(&Command::AddConstraint {
            constraint: locus_doc::Constraint::Fix { point: start },
        }));
        let was = bounds(&c, &ids);
        let press = Vec2::new(20.0, 0.0);
        b.drag(&mut c, false, press, press + Vec2::new(12.0, 8.0));
        assert_eq!(bounds(&c, &ids), was, "unchanged");
        assert_eq!(c.selection.items.iter().count(), 4);
        let r = c.doc.refusal.clone().unwrap();
        assert!(!r.constraints.is_empty());
        assert!(c.doc.notice.clone().unwrap().contains("Held in place by"));
        let m = r.without.unwrap();
        assert!(c.move_without(&m));
        assert!(near(bounds(&c, &ids).0, 12.0, 8.0));
        c.undo();
        assert_eq!(bounds(&c, &ids), was);
        assert!(
            c.document()
                .constraints()
                .values()
                .any(|k| matches!(k, locus_doc::Constraint::Fix { .. })),
            "one step brings the constraint back"
        );
    }

    /// The owner's case: a rectangle centred on a fixed point. The fix and
    /// the midpoint hold it, not its own horizontals and verticals; only the
    /// fix has to go, and the rectangle stays centred.
    #[test]
    fn a_centre_rectangle_names_what_holds_it() {
        let (mut c, _) = bench();
        let ids = lines(&c);
        let layer = locus_doc::Document::default_layer();
        let mut add = |construction, geom| {
            let id = EntityId::new(c.document().next_id());
            assert!(c.apply_reporting(&Command::AddEntity {
                layer,
                construction,
                geom,
                style: Default::default(),
            }));
            id
        };
        let centre = add(
            false,
            Geom::Point {
                pos: Vec2::new(20.0, 10.0),
            },
        );
        let corner = |c: &AppState, x: f64, y: f64| {
            c.document()
                .entities()
                .iter()
                .find(|(_, e)| {
                    matches!(e.geom, Geom::Point { pos } if pos.distance(Vec2::new(x, y)) < 1e-6)
                })
                .map(|(id, _)| id)
                .unwrap()
        };
        let (start, end) = (corner(&c, 0.0, 0.0), corner(&c, 40.0, 20.0));
        let diagonal = EntityId::new(c.document().next_id());
        assert!(c.apply_reporting(&Command::AddEntity {
            layer,
            construction: true,
            geom: Geom::Line { start, end },
            style: Default::default(),
        }));
        for constraint in [
            Constraint::Midpoint {
                point: centre,
                line: diagonal,
            },
            Constraint::Fix { point: centre },
        ] {
            assert!(c.apply_reporting(&Command::AddConstraint { constraint }));
        }
        let was = bounds(&c, &ids);
        assert!(!c.move_entities(&ids, Vec2::new(5.0, 3.0), Units::Mm));
        assert_eq!(bounds(&c, &ids), was);
        let r = c.doc.refusal.clone().unwrap();
        assert_eq!(r.constraints.len(), 2, "{:?}", c.doc.notice);
        let m = r.without.unwrap();
        assert!(
            m.remove.len() == 1 && m.names.starts_with("fix"),
            "{}",
            m.names
        );
        assert!(c.move_without(&m));
        assert!(near(bounds(&c, &ids).0, 5.0, 3.0) && near(bounds(&c, &ids).1, 45.0, 23.0));
        assert!(near(c.document().point_pos(centre).unwrap(), 25.0, 13.0));
    }

    /// Patterns, dimensions and several shapes go the Move tool's way.
    #[test]
    fn patterns_and_dimensions_move_as_with_the_move_tool() {
        let (mut c, _) = bench();
        let ids = lines(&c);
        let dir = |axis| locus_doc::LinearDir {
            axis,
            count: "3".to_owned(),
            spacing: "60".to_owned(),
            symmetric: false,
        };
        assert!(c.apply_reporting(&Command::AddRecipe {
            kind: locus_doc::RecipeKind::Linear {
                dir1: dir(locus_doc::Axis::X),
                dir2: None,
            },
            sources: ids.clone(),
        }));
        let copies: Vec<EntityId> = lines(&c).into_iter().filter(|i| !ids.contains(i)).collect();
        for sel in [ids.clone(), copies.clone()] {
            c.select_entities(&sel);
            let was = (bounds(&c, &ids), bounds(&c, &copies));
            assert!(c.move_entities(&sel, Vec2::new(5.0, 5.0), Units::Mm));
            let now = (bounds(&c, &ids), bounds(&c, &copies));
            let d = Vec2::new(5.0, 5.0);
            assert!((now.0.0 - was.0.0).distance(d) < 1e-6);
            assert!((now.1.1 - was.1.1).distance(d) < 1e-6);
            assert_eq!(c.undo().as_deref(), Some("Move"));
        }
    }
}

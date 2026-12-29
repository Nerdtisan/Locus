// SPDX-License-Identifier: AGPL-3.0-or-later
//! Lone arc centres (#1023): an arc's centre that nothing else uses is shown,
//! and can be clicked or snapped to, only while it is wanted. An imported
//! drawing has one for every arc, most of them far off it.

use crate::hit;
use crate::scene::Shape;
use crate::state::AppState;
use crate::tools::Tool;
use locus_doc::EntityId;
use locus_geom::{SOLVER_TOL, Vec2};

/// Above this many selected arcs their centres stay out of the way: a whole
/// drawing selected would bring every one back.
pub(crate) const SELECTED_ARCS_SHOWN: usize = 10;

impl AppState {
    /// Say which lone centres are live, with the pointer at `pointer` on the
    /// drawing: those of the arc pointed at, of a few selected arcs, and, for
    /// a tool that takes points, of the arc last pointed at.
    pub(crate) fn wake_centres(&mut self, pointer: Option<Vec2>) {
        if !self.doc.scene.lone_centres {
            return;
        }
        let takes_points = self.tool() != Tool::Select
            || self.modify().is_some()
            || self.tools.drag_snap.is_some();
        let tol = self.pick_tol().curve;
        let items = &self.doc.scene.items;
        let pointed = pointer.and_then(|p| hit::pick_curve(items, p, tol));
        let mut live: Vec<EntityId> = pointed.into_iter().collect();
        if !takes_points {
            self.view.woken_arc = None;
        } else if let Some(id) = pointed
            && items
                .iter()
                .any(|i| i.id == id && matches!(i.shape, Shape::Arc(_) | Shape::Circle(_)))
        {
            // Lines crossed on the way to the centre leave it awake.
            self.view.woken_arc = Some(id);
        }
        live.extend(self.view.woken_arc);
        let selected: Vec<EntityId> = items
            .iter()
            .filter(|i| matches!(i.shape, Shape::Arc(_)) && self.selection.items.contains(i.id))
            .map(|i| i.id)
            .take(SELECTED_ARCS_SHOWN + 1)
            .collect();
        if selected.len() <= SELECTED_ARCS_SHOWN {
            live.extend(selected);
        }
        let selection = &self.selection.items;
        // An offset's own centre is never drawn: the centre it was made over,
        // in the same spot, wakes with it and is the one to hold to.
        let mut made_over = Vec::new();
        for item in &mut self.doc.scene.items {
            let Some(arc) = item.centre_of else {
                continue;
            };
            // A centre under the pointer stays while it is pointed at.
            let under = !item.asleep
                && matches!((item.shape, pointer), (Shape::Point(c), Some(p)) if c.distance(p) <= tol);
            item.asleep = !(under || selection.contains(item.id) || live.contains(&arc));
            if let Shape::Point(c) = item.shape
                && item.derived_point
                && !item.asleep
            {
                made_over.push(c);
            }
        }
        if made_over.is_empty() {
            return;
        }
        for item in &mut self.doc.scene.items {
            if item.centre_of.is_some()
                && let Shape::Point(c) = item.shape
                && made_over.iter().any(|o| o.distance(c) <= SOLVER_TOL)
            {
                item.asleep = false;
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::hit::{BoxMode, box_select};
    use crate::modify_tool::TransformMode;
    use crate::settings::Units;
    use crate::testutil::Cleared as _;
    use locus_doc::constraint::{Constraint, Dimension};
    use locus_doc::{Axis, Command, Document, Geom, LinearDir, RecipeKind};
    use locus_geom::Aabb;

    fn v(x: f64, y: f64) -> Vec2 {
        Vec2::new(x, y)
    }

    fn add(c: &mut AppState, geom: Geom) -> EntityId {
        let layer = Document::default_layer();
        let cmd = Command::AddEntity {
            layer,
            construction: false,
            geom,
            style: Default::default(),
        };
        c.doc.sketcher.apply(&cmd).unwrap().entities[0]
    }

    fn point(c: &mut AppState, x: f64, y: f64) -> EntityId {
        add(c, Geom::Point { pos: v(x, y) })
    }

    /// A quarter arc of radius 100 about `(x, 0)`: the arc and its centre.
    fn arc(c: &mut AppState, x: f64) -> (EntityId, EntityId) {
        let center = point(c, x, 0.0);
        let start = point(c, x + 100.0, 0.0);
        let end = point(c, x, 100.0);
        (add(c, Geom::Arc { center, start, end }), center)
    }

    fn drawing() -> AppState {
        let mut c = AppState::default();
        c.load(Document::new());
        c.view.camera.pt_per_mm = 4.0;
        c
    }

    fn live(c: &AppState, id: EntityId) -> bool {
        let item = c.doc.scene.items.iter().find(|i| i.id == id).unwrap();
        !item.asleep
    }

    /// A point on the arc about `(x, 0)`.
    fn on_arc(x: f64) -> Vec2 {
        let at = 100.0 * std::f64::consts::FRAC_1_SQRT_2;
        v(x + at, at)
    }

    #[test]
    fn a_lone_centre_shows_only_while_its_arc_or_it_is_wanted() {
        let mut c = drawing();
        let (a, centre) = arc(&mut c, 0.0);
        c.rebuild();
        c.wake_centres(None);
        assert!(!live(&c, centre));
        // Not drawn, not picked, not snapped to, not selected in bulk.
        let tol = c.pick_tol();
        assert_eq!(hit::pick(&c.doc.scene.items, v(0.0, 0.0), tol), None);
        assert_eq!(hit::pick_point(&c.doc.scene.items, v(0.0, 0.0), 1.0), None);
        let all = Aabb::from_points(v(-500.0, -500.0), v(500.0, 500.0));
        for mode in [BoxMode::Window, BoxMode::Crossing] {
            assert!(!box_select(&c.doc.scene.items, all, mode).contains(&centre));
        }
        c.select_all();
        assert!(!c.selection.items.contains(centre));
        // Its few selected arcs keep it, so it can be reached.
        c.wake_centres(None);
        assert!(live(&c, centre));
        c.clear_selection();
        c.wake_centres(Some(on_arc(0.0)));
        assert!(live(&c, centre));
        c.wake_centres(Some(v(300.0, 300.0)));
        assert!(!live(&c, centre));
        c.selection.items.set_all([a]);
        c.wake_centres(Some(v(0.0, 0.0)));
        assert_eq!(
            hit::pick(&c.doc.scene.items, v(0.0, 0.0), c.pick_tol()),
            Some(centre)
        );
    }

    #[test]
    fn many_selected_arcs_keep_their_centres_away() {
        let mut c = drawing();
        let arcs: Vec<_> = (0..=SELECTED_ARCS_SHOWN)
            .map(|n| arc(&mut c, 200.0 * n as f64))
            .collect();
        c.rebuild();
        c.selection.items.set_all(arcs.iter().skip(1).map(|a| a.0));
        c.wake_centres(None);
        assert!(arcs.iter().skip(1).all(|a| live(&c, a.1)));
        c.selection.items.set_all(arcs.iter().map(|a| a.0));
        c.wake_centres(None);
        assert!(arcs.iter().all(|a| !live(&c, a.1)));
        // The one pointed at still shows.
        c.wake_centres(Some(on_arc(0.0)));
        assert!(live(&c, arcs[0].1) && !live(&c, arcs[1].1));
    }

    #[test]
    fn a_used_centre_and_a_circles_always_show() {
        let mut c = drawing();
        let (a, dimensioned) = arc(&mut c, 0.0);
        let (_, shared) = arc(&mut c, 300.0);
        let other = point(&mut c, 300.0, -50.0);
        add(
            &mut c,
            Geom::Line {
                start: shared,
                end: other,
            },
        );
        let round = point(&mut c, 600.0, 0.0);
        add(
            &mut c,
            Geom::Circle {
                center: round,
                radius: 10.0,
            },
        );
        let origin = point(&mut c, 0.0, -50.0);
        c.doc
            .sketcher
            .apply(&Command::AddConstraint {
                constraint: Constraint::Distance {
                    a: dimensioned,
                    b: origin,
                    dim: Dimension::driving(50.0),
                },
            })
            .unwrap();
        c.rebuild();
        c.wake_centres(None);
        for p in [dimensioned, shared, round] {
            assert!(live(&c, p), "{p:?} {a:?}");
        }
    }

    #[test]
    fn the_extent_goes_by_the_lines() {
        let mut c = drawing();
        // Nearly straight: its centre is far below.
        let center = point(&mut c, 0.0, -1000.0);
        let r = 1000.0_f64.hypot(10.0);
        let start = point(&mut c, 10.0, 0.0);
        let end = point(&mut c, -10.0, 0.0);
        add(&mut c, Geom::Arc { center, start, end });
        c.rebuild();
        let b = c.doc.scene.bounds.unwrap();
        assert!(b.min.y > -0.1 && b.max.y < r - 999.9, "{b:?}");
    }

    /// What a screen reader is told of the drawing's size goes by the lines.
    #[test]
    fn far_centres_are_not_in_the_drawing_summary() {
        let mut c = drawing();
        let center = point(&mut c, 0.0, -1000.0);
        let start = point(&mut c, 10.0, 0.0);
        let end = point(&mut c, -10.0, 0.0);
        add(&mut c, Geom::Arc { center, start, end });
        c.rebuild();
        let said = crate::views::objects::drawing_summary(&c, Units::Mm);
        assert!(said.contains("20.000 mm by 0.050 mm"), "{said}");
    }

    /// The way to a centre crosses other lines: the arc stays the one pointed
    /// at until another arc or circle is, or the tool ends.
    #[test]
    fn a_tool_keeps_the_centre_of_the_last_arc_pointed_at() {
        let mut c = drawing();
        let (_, centre) = arc(&mut c, 0.0);
        let (p, q) = (point(&mut c, 30.0, 0.0), point(&mut c, 30.0, 60.0));
        add(&mut c, Geom::Line { start: p, end: q });
        c.rebuild();
        c.set_tool(Tool::Line);
        for at in [on_arc(0.0), v(30.0, 30.0), v(5.0, 2.0), v(0.0, 0.0)] {
            c.wake_centres(Some(at));
            assert!(live(&c, centre), "{at:?}");
        }
        let got = hit::pick_point(&c.doc.scene.items, v(0.1, 0.1), 1.0);
        assert_eq!(got.map(|g| g.0), Some(centre));
        c.set_tool(Tool::Select);
        c.wake_centres(Some(v(30.0, 30.0)));
        assert!(!live(&c, centre));
        // Another circle takes over.
        let round = point(&mut c, 600.0, 0.0);
        add(
            &mut c,
            Geom::Circle {
                center: round,
                radius: 10.0,
            },
        );
        c.rebuild();
        c.set_tool(Tool::Line);
        c.wake_centres(Some(on_arc(0.0)));
        c.wake_centres(Some(v(610.0, 0.0)));
        c.wake_centres(Some(v(300.0, 300.0)));
        assert!(!live(&c, centre));
    }

    #[test]
    fn moving_and_deleting_selected_arcs_take_their_centres() {
        let mut c = drawing();
        arc(&mut c, 0.0);
        arc(&mut c, 300.0);
        c.rebuild();
        let at = |c: &AppState| -> Vec<Option<Vec2>> {
            let doc = c.doc.sketcher.document();
            doc.entities()
                .iter()
                .map(|(id, _)| doc.point_pos(id))
                .collect()
        };
        let before = at(&c);
        c.select_all();
        c.tools.transform.dx = 10.0;
        c.tools.transform.dy = 20.0;
        assert!(c.apply_transform(TransformMode::Move, Units::Mm));
        for (was, now) in before.iter().zip(at(&c)) {
            assert_eq!(was.map(|p| p + v(10.0, 20.0)), now);
        }
        let moved = c.doc.sketcher.document().clone();
        c.undo();
        assert_eq!(at(&c), before);
        assert_ne!(moved.entities(), c.doc.sketcher.document().entities());
        // A copy gets centres of its own.
        c.select_all();
        let had = c.doc.sketcher.document().entities().len();
        c.tools.transform.copy = true;
        assert!(c.apply_transform(TransformMode::Move, Units::Mm));
        assert_eq!(c.doc.sketcher.document().entities().len(), 2 * had);
        c.undo();
        c.select_all();
        c.delete_selection();
        assert_eq!(c.doc.sketcher.document().entities().len(), 0);
    }

    /// An offset's and a pattern's arcs work like any other: point at the arc,
    /// then go to its centre, and a drawing tool snaps there.
    #[test]
    fn offset_and_pattern_arcs_give_their_centres() {
        let mut c = drawing();
        let (source, centre) = arc(&mut c, 0.0);
        let mut recipe = |kind| {
            let cmd = Command::AddRecipe {
                kind,
                sources: vec![source],
            };
            c.doc.sketcher.apply(&cmd).unwrap();
        };
        recipe(RecipeKind::Offset {
            distance: 20.0,
            sharp: false,
            expr: None,
            of: None,
        });
        recipe(RecipeKind::Linear {
            dir1: LinearDir {
                axis: Axis::X,
                count: "2".to_owned(),
                spacing: "600".to_owned(),
                symmetric: false,
            },
            dir2: None,
        });
        c.rebuild();
        c.set_tool(Tool::Line);
        let arcs: Vec<_> = c
            .doc
            .scene
            .items
            .iter()
            .filter_map(|i| match i.shape {
                Shape::Arc(a) if i.id != source => Some((a.center, a.eval(0.5))),
                _ => None,
            })
            .collect();
        assert_eq!(arcs.len(), 2);
        for (at, on) in arcs {
            c.view.woken_arc = None;
            c.wake_centres(Some(on));
            c.wake_centres(Some(at));
            let got = hit::pick_point(&c.doc.scene.items, at, 1.0);
            let got = got.map(|g| g.0).unwrap();
            let item = c.doc.scene.items.iter().find(|i| i.id == got).unwrap();
            // A point the tool can hold to, drawn as any other.
            assert!(!item.derived_point, "{at:?}");
            if at == Vec2::ZERO {
                assert_eq!(got, centre);
            }
        }
    }

    /// Centre constraints from Select: click the arc, Shift-click its centre.
    #[test]
    fn a_selected_arcs_centre_can_be_added_to_the_selection() {
        let ctx = egui::Context::default();
        let mut c = drawing();
        let (a, centre) = arc(&mut c, 0.0);
        c.rebuild();
        c.view.auto_fit = false;
        c.view.camera.center = v(40.0, 40.0);
        let click = |c: &mut AppState, at: Vec2, modifiers: egui::Modifiers| {
            let settings = crate::settings::Settings::default();
            let mut status = crate::app::Status::default();
            let mut frame = |c: &mut AppState, events| {
                let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 900.0));
                let input = egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..egui::RawInput::default()
                };
                let _ = ctx
                    .run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
                    .cleared();
            };
            frame(c, vec![egui::Event::ModifiersChanged(modifiers)]);
            let pos = c.view.camera.to_screen(at, c.view.rect);
            frame(c, vec![egui::Event::PointerMoved(pos)]);
            frame(c, Vec::new());
            for pressed in [true, false] {
                let button = egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers,
                };
                frame(c, vec![button]);
            }
        };
        click(&mut c, on_arc(0.0), egui::Modifiers::NONE);
        assert!(c.selection.items.contains(a));
        click(&mut c, v(0.0, 0.0), egui::Modifiers::SHIFT);
        assert!(c.selection.items.contains(a) && c.selection.items.contains(centre));
    }
}

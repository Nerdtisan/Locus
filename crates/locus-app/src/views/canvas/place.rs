// SPDX-License-Identifier: AGPL-3.0-or-later

//! Placing an inserted drawing (#942): it lands in the middle of the view,
//! selected, with Move open, and the view stays where it is.
//!
//! The drawing is in the document from the start, so it is seen as it will
//! be. Until it is accepted, the step is taken back and made again when it
//! moves, so the insert and its placement are one undo step whose command
//! carries the offset (§11).

use crate::modify_tool::{Modify, TransformMode};
use crate::state::AppState;
use locus_doc::{Applied, Command, DocError, RefImage};
use locus_geom::{Aabb, Vec2};

/// The room left around what a zoom brings into view.
const MARGIN: f64 = 1.1;

/// An inserted drawing that hasn't been accepted yet.
pub(crate) struct Placing {
    text: String,
    /// The offset it went in with.
    offset: Vec2,
    /// The undo depth with it in: at any other, something else has happened
    /// and the step is left alone.
    depth: usize,
}

impl AppState {
    /// Insert the drawing in `text` and start placing it.
    pub(crate) fn begin_place(&mut self, text: String) -> Result<Applied, DocError> {
        self.accept_place();
        let insert = |offset| Command::InsertDrawing {
            text: text.clone(),
            offset,
        };
        // Once at its own coordinates, to measure it.
        let mut applied = self.doc.sketcher.apply(&insert(Vec2::ZERO))?;
        self.rebuild();
        self.view.auto_fit = false;
        let rect = self.view.rect;
        let mut offset = Vec2::ZERO;
        if rect.width() > 10.0
            && let Some(b) = self.came_bounds(&applied)
        {
            let centre = self.view.camera.to_world(rect.center(), rect);
            let by = centre - (b.min + b.max) * 0.5;
            // Whole millimetres keep its coordinates tidy.
            let by = Vec2::new(by.x.round(), by.y.round());
            if by != Vec2::ZERO {
                self.doc.sketcher.take_back()?;
                match self.doc.sketcher.apply(&insert(by)) {
                    Ok(a) => (applied, offset) = (a, by),
                    // Too far out to be moved there: left where it was.
                    Err(_) => applied = self.doc.sketcher.apply(&insert(Vec2::ZERO))?,
                }
                self.rebuild();
            }
        }
        if let Some(b) = self.came_bounds(&applied) {
            self.zoom_to_hold(b);
        }
        let doc = self.doc.sketcher.document();
        let open: Vec<_> = applied
            .entities
            .iter()
            .copied()
            .filter(|id| {
                doc.entity(*id)
                    .and_then(|e| doc.layer(e.layer))
                    .is_some_and(|l| l.visible && !l.locked)
            })
            .collect();
        self.clear_selection();
        self.select_entities(&open);
        // With nothing that can be picked up, it is simply in.
        if !open.is_empty() {
            self.set_modify(Modify::Transform(TransformMode::Move));
            self.tools.transform.reset();
            self.view.focus_canvas = true;
            self.tools.placing = Some(Placing {
                text,
                offset,
                depth: self.doc.sketcher.editor().undo_len(),
            });
        }
        Ok(applied)
    }

    /// Keep the inserted drawing where the Move handles have it: OK, Enter,
    /// clicking away, another tool, or anything else that changes the
    /// drawing.
    pub(crate) fn accept_place(&mut self) {
        let Some(p) = self.tools.placing.take() else {
            return;
        };
        let t = &self.tools.transform;
        let by = Vec2::new(t.dx, t.dy);
        if by != Vec2::ZERO {
            self.place_at(&p, p.offset + by);
        }
        self.tools.transform.reset();
    }

    /// Take the whole insert back: Esc, Cancel or Undo.
    pub(crate) fn cancel_place(&mut self) {
        let Some(p) = self.tools.placing.take() else {
            return;
        };
        self.tools.transform.reset();
        if self.doc.sketcher.editor().undo_len() == p.depth && self.doc.sketcher.take_back().is_ok()
        {
            self.clear_selection();
            self.rebuild();
        }
    }

    /// The Move panel's "Original position": its own coordinates, for two
    /// halves of one job, with what was in view still in view.
    pub(crate) fn place_at_original(&mut self) {
        let Some(mut p) = self.tools.placing.take() else {
            return;
        };
        self.tools.transform.reset();
        if let Some(applied) = self.place_at(&p, Vec2::ZERO) {
            p.offset = Vec2::ZERO;
            p.depth = self.doc.sketcher.editor().undo_len();
            if let Some(b) = self.came_bounds(&applied) {
                self.zoom_to_hold(b);
            }
        }
        self.tools.placing = Some(p);
    }

    /// Make the insert again at `offset`, with the same IDs.
    fn place_at(&mut self, p: &Placing, offset: Vec2) -> Option<Applied> {
        if self.doc.sketcher.editor().undo_len() != p.depth {
            return None;
        }
        self.doc.sketcher.take_back().ok()?;
        let insert = |offset| Command::InsertDrawing {
            text: p.text.clone(),
            offset,
        };
        let applied = match self.doc.sketcher.apply(&insert(offset)) {
            Ok(a) => Some(a),
            Err(e) => {
                let back = self.doc.sketcher.apply(&insert(p.offset));
                self.doc.notice = Some(back.err().unwrap_or(e).to_string());
                None
            }
        };
        self.rebuild();
        applied
    }

    /// The box round what came in and can be seen.
    fn came_bounds(&self, applied: &Applied) -> Option<Aabb> {
        let doc = self.doc.sketcher.document();
        let came: std::collections::HashSet<_> = applied.entities.iter().copied().collect();
        let pictures = applied
            .layers
            .iter()
            .filter(|id| doc.layer(**id).is_some_and(|l| l.visible))
            .filter_map(|id| doc.images().get(id))
            .map(RefImage::bounds);
        self.doc
            .scene
            .items
            .iter()
            .filter(|i| came.contains(&i.id))
            .map(|i| i.bbox)
            .chain(pictures)
            .reduce(Aabb::union)
    }

    /// Zoom out about the middle of the view just enough to show all of
    /// `b`; never in, and never a pan.
    fn zoom_to_hold(&mut self, b: Aabb) {
        let rect = self.view.rect;
        if rect.width() <= 10.0 {
            return;
        }
        let c = self.view.camera.to_world(rect.center(), rect);
        let half_w = f64::from(rect.width()) * 0.5 / self.view.camera.pt_per_mm;
        let half_h = f64::from(rect.height()) * 0.5 / self.view.camera.pt_per_mm;
        let need_x = (b.min.x - c.x).abs().max((b.max.x - c.x).abs());
        let need_y = (b.min.y - c.y).abs().max((b.max.y - c.y).abs());
        if need_x <= half_w && need_y <= half_h {
            return;
        }
        let factor = (half_w / (need_x * MARGIN)).min(half_h / (need_y * MARGIN));
        self.view.camera.zoom_about(rect.center(), factor, rect);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::settings::Units;
    use crate::testutil::Cleared as _;
    use crate::tool::ToolEvent;
    use crate::tools::{Pick, Tool};
    use locus_doc::{Constraint, Document, Geom};

    fn frame(c: &mut AppState, ctx: &egui::Context, events: Vec<egui::Event>) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1600.0, 1000.0),
            )),
            events,
            ..egui::RawInput::default()
        };
        let settings = crate::settings::Settings::default();
        let mut status = crate::app::Status::default();
        let _ = ctx
            .run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
            .cleared();
    }

    fn press(c: &mut AppState, ctx: &egui::Context, key: egui::Key) {
        for pressed in [true, false] {
            let e = egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            frame(c, ctx, vec![e]);
        }
    }

    /// A drawing with one rectangle, `at` to `at + size`.
    fn rectangle(at: Vec2, size: Vec2) -> AppState {
        let mut c = AppState::default();
        c.load(Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [at, at + size] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        c
    }

    fn text_of(c: &AppState) -> String {
        locus_doc::file::save(c.document()).unwrap()
    }

    /// What a drawing holds. An ordinary Undo leaves the ID counter on.
    fn held(d: &Document) -> (String, usize, usize) {
        let entities: Vec<_> = d.entities().iter().collect();
        (
            format!("{entities:?}"),
            d.constraints().len(),
            d.layers().len(),
        )
    }

    /// A drawing with a small rectangle, the view looking at it.
    fn open() -> (AppState, egui::Context) {
        let ctx = egui::Context::default();
        let mut c = AppState::default();
        frame(&mut c, &ctx, Vec::new());
        let drawn = rectangle(Vec2::ZERO, Vec2::new(20.0, 10.0));
        c.load(drawn.document().clone());
        c.view.auto_fit = false;
        c.view.camera.center = Vec2::new(10.0, 5.0);
        c.view.camera.pt_per_mm = 4.0;
        frame(&mut c, &ctx, Vec::new());
        (c, ctx)
    }

    /// The middle of the selected lines.
    fn middle(c: &AppState) -> Vec2 {
        let b = c
            .doc
            .scene
            .items
            .iter()
            .filter(|i| c.selection.items.contains(i.id))
            .map(|i| i.bbox)
            .reduce(Aabb::union)
            .unwrap();
        (b.min + b.max) * 0.5
    }

    fn view_middle(c: &AppState) -> Vec2 {
        c.view.camera.to_world(c.view.rect.center(), c.view.rect)
    }

    fn placing_tool(c: &AppState) -> bool {
        c.tools.placing.is_some() && c.modify() == Some(Modify::Transform(TransformMode::Move))
    }

    /// #942: far from where it was drawn, it lands in the middle of the
    /// view, selected, with Move open, and the view doesn't move. Enter
    /// after moving it keeps it there, and one Undo takes all of it back.
    #[test]
    fn lands_in_the_middle_and_is_one_step_with_its_move() {
        let other = rectangle(Vec2::new(600.0, 300.0), Vec2::new(20.0, 10.0));
        let (mut c, ctx) = open();
        let (before, view) = (c.document().clone(), c.view.camera);
        c.begin_place(text_of(&other)).unwrap();
        frame(&mut c, &ctx, Vec::new());
        assert!(placing_tool(&c));
        assert!(c.view.camera == view, "the view doesn't move");
        assert!(middle(&c).distance(view_middle(&c)) < 1.0);

        c.tools.transform.dx = 30.0;
        press(&mut c, &ctx, egui::Key::Enter);
        assert!(c.tools.placing.is_none());
        assert_eq!(c.modify(), None);
        assert!(middle(&c).distance(view_middle(&c) + Vec2::new(30.0, 0.0)) < 1.0);
        c.undo();
        assert_eq!(held(c.document()), held(&before));
    }

    /// #942: Esc, Cancel and Undo take the whole insert back, leaving the
    /// drawing exactly as it was, with nothing to redo.
    #[test]
    fn esc_and_undo_leave_the_drawing_as_it_was() {
        let other = rectangle(Vec2::ZERO, Vec2::new(20.0, 10.0));
        for undo in [false, true] {
            let (mut c, ctx) = open();
            let before = c.document().clone();
            c.begin_place(text_of(&other)).unwrap();
            frame(&mut c, &ctx, Vec::new());
            c.tools.transform.dx = 30.0;
            if undo {
                c.undo();
            } else {
                press(&mut c, &ctx, egui::Key::Escape);
            }
            assert_eq!(*c.document(), before, "{undo}");
            assert_eq!(c.doc.sketcher.editor().redo_len(), 0, "{undo}");
            assert!(c.tools.placing.is_none());
            assert_eq!(c.modify(), None, "{undo}");
        }
    }

    /// #942: picking another tool, or anything that changes the drawing,
    /// keeps it where it is.
    #[test]
    fn another_tool_or_another_change_keeps_it() {
        let other = rectangle(Vec2::ZERO, Vec2::new(20.0, 10.0));
        for change in [false, true] {
            let (mut c, ctx) = open();
            c.begin_place(text_of(&other)).unwrap();
            frame(&mut c, &ctx, Vec::new());
            let ids: Vec<_> = c.selection.items.iter().collect();
            let at = middle(&c) + Vec2::new(30.0, 0.0);
            c.tools.transform.dx = 30.0;
            if change {
                c.apply_reporting(&Command::SetKeepOverlaps { on: true });
            } else {
                c.set_tool(Tool::Line);
            }
            assert!(c.tools.placing.is_none());
            // The same IDs as while it was being placed.
            c.selection.items.set_all(ids);
            assert!(middle(&c).distance(at) < 1.0, "{change}");
        }
    }

    /// #942: a click on empty canvas keeps it and drops the selection.
    #[test]
    fn a_click_away_keeps_it() {
        let other = rectangle(Vec2::ZERO, Vec2::new(20.0, 10.0));
        let (mut c, ctx) = open();
        c.begin_place(text_of(&other)).unwrap();
        frame(&mut c, &ctx, Vec::new());
        let count = c.document().entities().len();
        let at = c.view.rect.left_bottom() + egui::vec2(40.0, -40.0);
        frame(&mut c, &ctx, vec![egui::Event::PointerMoved(at)]);
        for pressed in [true, false] {
            let e = egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(&mut c, &ctx, vec![e]);
        }
        assert!(c.tools.placing.is_none());
        assert_eq!(c.modify(), None);
        assert_eq!(c.document().entities().len(), count);
    }

    /// #942: one bigger than the view zooms out about the middle, just
    /// enough, and never pans.
    #[test]
    fn a_big_one_zooms_out_about_the_middle() {
        let big = rectangle(Vec2::ZERO, Vec2::new(900.0, 200.0));
        let (mut c, ctx) = open();
        let (centre, zoom) = (view_middle(&c), c.view.camera.pt_per_mm);
        c.begin_place(text_of(&big)).unwrap();
        frame(&mut c, &ctx, Vec::new());
        assert!(c.view.camera.pt_per_mm < zoom);
        assert!(view_middle(&c).distance(centre) < 1e-6);
        let width = f64::from(c.view.rect.width()) / c.view.camera.pt_per_mm;
        assert!(width > 900.0 && width < 1100.0, "{width}");
    }

    /// #942: "Original position" puts it at its own coordinates, and zooms
    /// out to show it along with what was in view. It is still being
    /// placed. A drawing with a pinned point moves like any other.
    #[test]
    fn original_position_shows_both_and_a_pinned_drawing_can_be_placed() {
        let mut other = rectangle(Vec2::new(600.0, 300.0), Vec2::new(20.0, 10.0));
        let point = other
            .document()
            .entities()
            .iter()
            .find(|(_, e)| matches!(e.geom, Geom::Point { .. }))
            .map(|(id, _)| id)
            .unwrap();
        other.apply_reporting(&Command::AddConstraint {
            constraint: Constraint::Fix { point },
        });
        let (mut c, ctx) = open();
        let before = c.document().clone();
        let was = c.view.camera.to_world(c.view.rect.left_top(), c.view.rect);
        c.begin_place(text_of(&other)).unwrap();
        frame(&mut c, &ctx, Vec::new());
        assert!(middle(&c).distance(view_middle(&c)) < 1.0);

        c.place_at_original();
        frame(&mut c, &ctx, Vec::new());
        assert!(placing_tool(&c));
        assert!(middle(&c).distance(Vec2::new(610.0, 305.0)) < 1e-6);
        let rect = c.view.rect;
        for p in [was, Vec2::new(620.0, 310.0)] {
            assert!(rect.contains(c.view.camera.to_screen(p, rect)), "{p:?}");
        }
        press(&mut c, &ctx, egui::Key::Enter);
        c.undo();
        assert_eq!(held(c.document()), held(&before));
    }

    /// #942: a drawing with nothing in it yet takes one in the middle of
    /// the view too.
    #[test]
    fn an_empty_drawing_takes_it_in_the_middle() {
        let other = rectangle(Vec2::new(600.0, 300.0), Vec2::new(20.0, 10.0));
        let (mut c, ctx) = open();
        c.load(Document::new());
        c.view.auto_fit = false;
        c.view.camera.center = Vec2::new(-50.0, 80.0);
        frame(&mut c, &ctx, Vec::new());
        c.begin_place(text_of(&other)).unwrap();
        assert!(middle(&c).distance(view_middle(&c)) < 1.0);
    }
}

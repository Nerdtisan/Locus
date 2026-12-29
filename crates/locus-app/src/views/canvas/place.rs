// SPDX-License-Identifier: AGPL-3.0-or-later

//! Placing an inserted drawing (#942), or an imported SVG or DXF file
//! (#954): it lands in the middle of the view, with Move open, and the view
//! stays where it is. Into an empty drawing it is centred on 0,0 instead,
//! and the view is fitted to it (#1004). A drawing lands selected; an import is a locked
//! reference layer, which Move takes whole (#463).
//!
//! The drawing is in the document from the start, so it is seen as it will
//! be. Until it is accepted, the step is taken back and made again when it
//! moves, so the insert and its placement are one undo step whose command
//! carries the offset (§11).
//!
//! It never arrives looking as if nothing happened: a copy that would lie on
//! shapes like its own is stepped aside, and nothing is shown behind the
//! Move panel.

use super::manipulator::ARROW_PT;
use crate::grid;
use crate::modify_tool::{Modify, TransformMode};
use crate::state::AppState;
use egui::{Rect, pos2};
use locus_doc::reference::{ImportShape, import_shapes_command};
use locus_doc::{Applied, Command, DocError, Document, LayerId, RefImage};
use locus_geom::tolerance::EXPORT_TOL;
use locus_geom::{Aabb, Vec2};
use std::collections::HashSet;
use std::mem::{Discriminant, discriminant};

/// The room left around what a zoom brings into view.
const MARGIN: f64 = 1.1;

/// How far right and down, on screen, a copy that would lie on its twin is
/// put; within half of it, it counts as lying there.
const STEP_PT: f64 = 24.0;

/// Room kept round the drawings when "Original position" frames them: clear
/// of the Move arrows above and to the right, and of the view bar below.
const PAD_PT: f32 = 24.0;
const ARROWS_PAD_PT: f32 = ARROW_PT + 16.0;
const BAR_PAD_PT: f32 = 48.0;

/// Between the Move panel and what is framed beside it.
const PANEL_GAP_PT: f32 = 8.0;

/// The offset that puts the middle of `b` exactly on 0,0 (#1004). Not
/// rounded, unlike a move to the middle of the view.
fn to_origin(b: Aabb) -> Vec2 {
    -((b.min + b.max) * 0.5)
}

/// What a shape or picture covers, and what kind it is.
type Footprint = (Option<Discriminant<crate::scene::Shape>>, Aabb);

/// Above this many imported shapes, only a box shows where Move will put
/// them, and no copy is looked for: drawing them all each frame is too slow.
pub(crate) const PREVIEW_LIMIT: usize = 10_000;

/// What is being placed, kept to make its insert again somewhere else.
enum Source {
    Drawing(String),
    /// An SVG or DXF file's shapes, for their own locked Reference layer.
    Reference {
        name: String,
        shapes: Vec<ImportShape>,
    },
    /// An image's import, centred on 0,0 as the importer made it (#984).
    Picture(Box<Command>),
}

impl Source {
    /// The command that puts it `offset` from its own coordinates, for `doc`
    /// as it is without it.
    fn command(&self, doc: &Document, offset: Vec2) -> Result<Command, DocError> {
        match self {
            Source::Drawing(text) => Ok(Command::InsertDrawing {
                text: text.clone(),
                offset,
            }),
            Source::Reference { name, shapes } => {
                let moved: Vec<_> = shapes.iter().map(|s| s.moved(offset)).collect();
                import_shapes_command(doc, name, &moved)
            }
            Source::Picture(cmd) => {
                let mut cmd = Command::clone(cmd);
                if let Command::Compound { commands, .. } = &mut cmd {
                    for c in commands {
                        if let Command::AddImage { image, .. } = c {
                            image.placement.origin += offset;
                        }
                    }
                }
                Ok(cmd)
            }
        }
    }
}

/// An inserted drawing or import that hasn't been accepted yet.
pub(crate) struct Placing {
    source: Source,
    /// An import's reference layer.
    pub(crate) layer: Option<LayerId>,
    /// For one too large to preview: its box at its own coordinates.
    large: Option<Aabb>,
    /// The offset it went in with.
    offset: Vec2,
    /// The undo depth with it in: at any other, something else has happened
    /// and the step is left alone.
    depth: usize,
    /// Dialog frames still to draw before the view is framed beside the Move
    /// panel, whose room is not known until it has been drawn; 0 for none.
    unframed: u8,
    /// What to frame then, and whether to zoom in to it too.
    frame: Option<(Aabb, bool)>,
}

impl AppState {
    /// Insert the drawing in `text` and start placing it.
    pub(crate) fn begin_place(&mut self, text: String) -> Result<Applied, DocError> {
        self.accept_place();
        let empty = self.is_empty_drawing();
        let source = Source::Drawing(text);
        // Once at its own coordinates, to measure it.
        let mut applied = self.apply_source(&source, Vec2::ZERO)?;
        self.rebuild();
        self.view.auto_fit = false;
        let mut offset = Vec2::ZERO;
        if let Some(b) = self.came_bounds(&applied) {
            let by = if empty {
                Some(to_origin(b))
            } else {
                self.to_view_middle(b)
                    .map(|by| self.stepped_aside(&applied, Vec2::ZERO, by))
            };
            if let Some(by) = by {
                self.move_in(&source, &mut applied, &mut offset, by)?;
            }
        }
        if let Some(b) = self.came_bounds(&applied) {
            if empty {
                self.fit_clear_of(b, None);
            } else {
                self.zoom_to_hold(b);
            }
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
            self.open_move(source, offset, None, None);
            if empty {
                self.frame_when_drawn(self.doc.scene.bounds.map(|b| (b, true)));
            }
        }
        Ok(applied)
    }

    /// Put an SVG or DXF file's `shapes` on their own locked Reference layer
    /// called `name`, and start placing it (#954). An empty drawing has
    /// nothing to place it against: the middle of the shapes goes on 0,0
    /// (#1004) and the view is fitted to it, clear of the Move panel.
    pub(crate) fn begin_place_reference(
        &mut self,
        name: String,
        shapes: Vec<ImportShape>,
    ) -> Result<(), DocError> {
        self.accept_place();
        let empty = self.is_empty_drawing();
        let layer = LayerId::new(self.doc.sketcher.document().next_id());
        let count = shapes.len();
        let bounds = shapes
            .iter()
            .filter_map(ImportShape::bbox)
            .reduce(Aabb::union);
        let source = Source::Reference { name, shapes };
        self.view.auto_fit = false;
        let large = bounds.filter(|_| count > PREVIEW_LIMIT);
        // Where it goes is known from the shapes, so it goes in once: adding
        // thousands of curves takes seconds.
        let mut offset = bounds
            .and_then(|b| {
                if empty {
                    Some(to_origin(b))
                } else {
                    self.to_view_middle(b)
                }
            })
            .unwrap_or(Vec2::ZERO);
        let mut applied = match self.apply_source(&source, offset) {
            Ok(a) => a,
            // Too far out to be moved there: left where it was.
            Err(_) if offset != Vec2::ZERO => {
                offset = Vec2::ZERO;
                self.apply_source(&source, offset)?
            }
            Err(e) => return Err(e),
        };
        self.rebuild();
        if !empty && large.is_none() {
            let by = self.stepped_aside(&applied, offset, offset);
            self.move_in(&source, &mut applied, &mut offset, by)?;
        }
        if let Some(b) = self.came_bounds(&applied) {
            if empty {
                self.fit_clear_of(b, None);
            } else {
                self.zoom_to_hold(b);
            }
        }
        self.clear_selection();
        self.view.browser_layer = Some(layer);
        self.open_move(source, offset, Some(layer), large);
        if empty {
            self.frame_when_drawn(self.doc.scene.bounds.map(|b| (b, true)));
        }
        if large.is_some() {
            self.say(format!(
                "{count} shapes are too many to preview: a box shows where they will go."
            ));
        }
        Ok(())
    }

    /// Put a picture in, as the importer's `cmd` has it, and start placing
    /// it (#984). It stays centred on 0,0, and is brought into view beside
    /// the panel; an empty drawing is fitted to it.
    pub(crate) fn begin_place_picture(&mut self, cmd: Command) -> Result<(), DocError> {
        self.accept_place();
        let empty = self.is_empty_drawing();
        let layer = LayerId::new(self.doc.sketcher.document().next_id());
        let source = Source::Picture(Box::new(cmd));
        self.view.auto_fit = false;
        let applied = self.apply_source(&source, Vec2::ZERO)?;
        self.rebuild();
        let came = self.came_bounds(&applied);
        self.clear_selection();
        self.view.browser_layer = Some(layer);
        self.open_move(source, Vec2::ZERO, Some(layer), None);
        // On screen at once, then clear of the panel once that is drawn.
        self.view.reveal = came;
        self.frame_when_drawn(came.map(|b| (b, empty)));
        Ok(())
    }

    fn is_empty_drawing(&self) -> bool {
        let doc = self.doc.sketcher.document();
        doc.entities().iter().next().is_none() && doc.images().is_empty()
    }

    /// The first drawing of a panel only measures it: frame on the second.
    fn frame_when_drawn(&mut self, frame: Option<(Aabb, bool)>) {
        if let Some(p) = &mut self.tools.placing {
            (p.unframed, p.frame) = (2, frame);
        }
    }

    fn apply_source(&mut self, source: &Source, offset: Vec2) -> Result<Applied, DocError> {
        let cmd = source.command(self.doc.sketcher.document(), offset)?;
        self.doc.sketcher.apply(&cmd)
    }

    /// Make the insert, now at `offset`, again at `by`. Too far out to be
    /// moved there, it stays where it was.
    fn move_in(
        &mut self,
        source: &Source,
        applied: &mut Applied,
        offset: &mut Vec2,
        by: Vec2,
    ) -> Result<(), DocError> {
        if by == *offset {
            return Ok(());
        }
        self.doc.sketcher.take_back()?;
        match self.apply_source(source, by) {
            Ok(a) => (*applied, *offset) = (a, by),
            Err(_) => *applied = self.apply_source(source, *offset)?,
        }
        self.rebuild();
        Ok(())
    }

    /// The offset that puts `b` in the middle of the view, in whole
    /// millimetres so that coordinates stay tidy.
    fn to_view_middle(&self, b: Aabb) -> Option<Vec2> {
        let rect = self.view.rect;
        (rect.width() > 10.0).then(|| {
            let centre = self.view.camera.to_world(rect.center(), rect);
            let by = centre - (b.min + b.max) * 0.5;
            Vec2::new(by.x.round(), by.y.round())
        })
    }

    fn open_move(
        &mut self,
        source: Source,
        offset: Vec2,
        layer: Option<LayerId>,
        large: Option<Aabb>,
    ) {
        self.set_modify(Modify::Transform(TransformMode::Move));
        self.tools.transform.reset();
        self.view.focus_canvas = true;
        // With the hand button on, Enter and Esc would not do what the
        // panel says (#1006).
        self.view.pan_mode = false;
        self.tools.placing = Some(Placing {
            source,
            offset,
            layer,
            large,
            depth: self.doc.sketcher.editor().undo_len(),
            unframed: 0,
            frame: None,
        });
    }

    /// Whether what is being placed is already at its own coordinates.
    pub(crate) fn placed_at_original(&self) -> bool {
        let t = &self.tools.transform;
        let by = Vec2::new(t.dx, t.dy);
        self.tools
            .placing
            .as_ref()
            .is_some_and(|p| p.offset + by == Vec2::ZERO)
    }

    /// Call each time the Move dialog has been drawn: frames the view beside
    /// it, once, for a picture or anything inserted into an empty drawing.
    pub(crate) fn frame_import(&mut self, ctx: &egui::Context, panel: Option<Rect>) {
        let Some(p) = &mut self.tools.placing else {
            return;
        };
        if p.unframed == 0 {
            return;
        }
        p.unframed -= 1;
        ctx.request_repaint();
        if p.unframed == 0
            && let Some((b, fit)) = p.frame
        {
            if fit {
                self.fit_clear_of(b, panel);
            } else if !self.on_show(b, panel) {
                self.frame_clear_of(b, panel);
            }
        }
    }

    /// Whether all of `b` is on the canvas and none of it under the panel.
    fn on_show(&self, b: Aabb, panel: Option<Rect>) -> bool {
        let rect = self.view.rect;
        let now = Rect::from_two_pos(
            self.view.camera.to_screen(b.min, rect),
            self.view.camera.to_screen(b.max, rect),
        );
        rect.contains_rect(now) && panel.is_none_or(|p| !p.intersects(now))
    }

    /// The box to show, moved as the drawing would be, when what is being
    /// placed is too large to preview.
    pub(crate) fn placing_box(&self) -> Option<Aabb> {
        let p = self.tools.placing.as_ref()?;
        let b = p.large?;
        Some(Aabb::from_points(b.min + p.offset, b.max + p.offset))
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
            if p.layer.is_some() {
                self.view.browser_layer = None;
            }
            self.clear_selection();
            self.rebuild();
        }
    }

    /// The Move panel's "Original position": its own coordinates, for two
    /// halves of one job, with the whole drawing in view beside the panel
    /// (`panel`, on screen). Exactly on top of what is there is where it
    /// was asked to go, and the status line says so.
    pub(crate) fn place_at_original(&mut self, panel: Option<Rect>) {
        let Some(mut p) = self.tools.placing.take() else {
            return;
        };
        self.tools.transform.reset();
        if let Some(applied) = self.place_at(&p, Vec2::ZERO) {
            p.offset = Vec2::ZERO;
            p.depth = self.doc.sketcher.editor().undo_len();
            if p.large.is_none() && self.lies_on_twins(&applied, Vec2::ZERO) {
                self.doc.notice =
                    Some("At its original position, exactly on top of what was there.".to_owned());
            }
            if let Some(came) = self.came_bounds(&applied) {
                let all = self.doc.scene.bounds.map_or(came, |b| b.union(came));
                self.frame_clear_of(all, panel);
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
        let applied = match self.apply_source(&p.source, offset) {
            Ok(a) => Some(a),
            Err(e) => {
                let back = self.apply_source(&p.source, p.offset);
                self.doc.notice = Some(back.err().unwrap_or(e).to_string());
                None
            }
        };
        self.rebuild();
        applied
    }

    /// The shapes and pictures that came in with `applied`, and those that
    /// were already there.
    fn footprints(&self, applied: &Applied) -> (Vec<Footprint>, Vec<Footprint>) {
        let doc = self.doc.sketcher.document();
        let entities: HashSet<_> = applied.entities.iter().copied().collect();
        let layers: HashSet<_> = applied.layers.iter().copied().collect();
        let (mut came, mut there) = (Vec::new(), Vec::new());
        for i in &self.doc.scene.items {
            let list = if entities.contains(&i.id) {
                &mut came
            } else {
                &mut there
            };
            list.push((Some(discriminant(&i.shape)), i.bbox));
        }
        for (id, image) in doc.images() {
            if doc.layer(*id).is_some_and(|l| l.visible) {
                let list = if layers.contains(id) {
                    &mut came
                } else {
                    &mut there
                };
                list.push((None, image.bounds()));
            }
        }
        (came, there)
    }

    /// Whether everything that came in, moved `by`, lies on a shape of the
    /// same kind and size that was already there: it would look as if
    /// nothing had arrived.
    fn lies_on_twins(&self, applied: &Applied, by: Vec2) -> bool {
        let near = STEP_PT * 0.5 / self.view.camera.pt_per_mm;
        let (came, there) = self.footprints(applied);
        !came.is_empty()
            && came.iter().all(|(kind, b)| {
                let (size, centre) = (b.max - b.min, (b.min + b.max) * 0.5 + by);
                there.iter().any(|(k, t)| {
                    k == kind
                        && (t.max - t.min).distance(size) <= EXPORT_TOL
                        && ((t.min + t.max) * 0.5).distance(centre) <= near
                })
            })
    }

    /// `by`, stepped right and down until what came in, now `at`, can be seen
    /// apart from its twins; in grid steps while snapping to the grid.
    fn stepped_aside(&self, applied: &Applied, at: Vec2, mut by: Vec2) -> Vec2 {
        let k = self.view.camera.pt_per_mm;
        let mut step = STEP_PT / k;
        if self.view.display.snap_grid {
            let grid = grid::minor_step(k).0;
            step = (step / grid).round().max(1.0) * grid;
        }
        // Bounded: a stack this deep is left where it is.
        for _ in 0..100 {
            if !self.lies_on_twins(applied, by - at) {
                break;
            }
            by += Vec2::new(step, -step);
        }
        by
    }

    /// Show all of `b` in the part of the canvas the panel leaves free:
    /// left of it or below it, whichever shows it larger. Zooms out and
    /// pans as needed, never in, and not at all if it is already there.
    fn frame_clear_of(&mut self, b: Aabb, panel: Option<Rect>) {
        self.frame_beside(b, panel, false);
    }

    /// As [`Self::frame_clear_of`], but fitted: zoomed in too.
    fn fit_clear_of(&mut self, b: Aabb, panel: Option<Rect>) {
        self.frame_beside(b, panel, true);
    }

    fn frame_beside(&mut self, b: Aabb, panel: Option<Rect>, fit: bool) {
        let rect = self.view.rect;
        if rect.width() <= 10.0 {
            return;
        }
        let mut free = vec![rect];
        if let Some(p) = panel.filter(|p| p.intersects(rect)) {
            let left = pos2(p.left() - PANEL_GAP_PT, rect.bottom());
            let below = pos2(rect.left(), p.bottom() + PANEL_GAP_PT);
            free = vec![
                Rect::from_min_max(rect.min, left),
                Rect::from_min_max(below, rect.max),
            ];
        }
        // A pad pair never takes more than three quarters of a side.
        let inset = |lo: f32, hi: f32, a: f32, z: f32| {
            let scale = ((hi - lo).max(0.0) * 0.75 / (a + z)).min(1.0);
            (lo + a * scale, hi - z * scale)
        };
        let size = b.max - b.min;
        let shown = |r: &Rect| {
            let (x0, x1) = inset(r.left(), r.right(), PAD_PT, ARROWS_PAD_PT);
            let (y0, y1) = inset(r.top(), r.bottom(), ARROWS_PAD_PT, BAR_PAD_PT);
            Rect::from_min_max(pos2(x0, y0), pos2(x1.max(x0), y1.max(y0)))
        };
        let zoom_for =
            |r: Rect| (f64::from(r.width()) / size.x).min(f64::from(r.height()) / size.y);
        let now = Rect::from_two_pos(
            self.view.camera.to_screen(b.min, rect),
            self.view.camera.to_screen(b.max, rect),
        );
        if !fit && free.iter().any(|r| shown(r).contains_rect(now)) {
            return;
        }
        let Some(room) = free
            .iter()
            .map(&shown)
            .max_by(|a, b| zoom_for(*a).total_cmp(&zoom_for(*b)))
        else {
            return;
        };
        let (lo, hi) = crate::view::View::zoom_limits(rect);
        let most = if fit {
            f64::INFINITY
        } else {
            self.view.camera.pt_per_mm
        };
        let k = zoom_for(room).min(most).clamp(lo, hi);
        let off = room.center() - rect.center();
        self.view.camera.pt_per_mm = k;
        self.view.camera.center =
            (b.min + b.max) * 0.5 - Vec2::new(f64::from(off.x) / k, -f64::from(off.y) / k);
    }

    /// The box round what came in and can be seen, without lone arc centres
    /// (#1023).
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
            .filter(|i| came.contains(&i.id) && i.centre_of.is_none())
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

    const SCREEN: egui::Vec2 = egui::vec2(1600.0, 1000.0);

    fn frame(c: &mut AppState, ctx: &egui::Context, events: Vec<egui::Event>) {
        frame_on(c, ctx, SCREEN, events);
    }

    fn frame_on(c: &mut AppState, ctx: &egui::Context, size: egui::Vec2, events: Vec<egui::Event>) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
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
        let other = rectangle(Vec2::new(600.0, 300.0), Vec2::new(22.0, 12.0));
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

    /// #968: looking around isn't clicking away. Middle and right drags,
    /// the wheel, the Pan tool, Space + drag and the zoom commands leave it
    /// being placed, with the panel's distances as they were.
    #[test]
    fn panning_and_zooming_leave_it_being_placed() {
        use egui::PointerButton::{Middle, Primary, Secondary};
        let other = rectangle(Vec2::ZERO, Vec2::new(8.0, 8.0));
        let (mut c, ctx) = open();
        c.begin_place(text_of(&other)).unwrap();
        frame(&mut c, &ctx, Vec::new());
        (c.tools.transform.dx, c.tools.transform.dy) = (3.0, -2.0);
        let at = c.view.rect.left_bottom() + egui::vec2(40.0, -200.0);
        let button = |c: &mut AppState, pos, button, pressed| {
            let e = egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(c, &ctx, vec![e]);
        };
        let drag = |c: &mut AppState, which| {
            let to = at + egui::vec2(60.0, -30.0);
            frame(c, &ctx, vec![egui::Event::PointerMoved(at)]);
            button(c, at, which, true);
            frame(c, &ctx, vec![egui::Event::PointerMoved(to)]);
            frame(c, &ctx, vec![egui::Event::PointerMoved(to)]);
            button(c, to, which, false);
            c.view.marking = None;
            frame(c, &ctx, Vec::new());
        };
        let still = |c: &AppState, what: &str| {
            assert!(placing_tool(c), "{what}");
            let t = &c.tools.transform;
            assert_eq!((t.dx, t.dy), (3.0, -2.0), "{what}");
        };

        let centre = c.view.camera.center;
        drag(&mut c, Middle);
        still(&c, "middle drag");
        assert!(c.view.camera.center != centre, "it panned");
        drag(&mut c, Secondary);
        still(&c, "right drag");
        frame(&mut c, &ctx, vec![egui::Event::PointerMoved(at)]);
        button(&mut c, at, Secondary, true);
        button(&mut c, at, Secondary, false);
        c.view.marking = None;
        frame(&mut c, &ctx, Vec::new());
        still(&c, "right click");

        let zoom = c.view.camera.pt_per_mm;
        let wheel = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, 1.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
            source: egui::MouseWheelSource::Wheel,
        };
        frame(&mut c, &ctx, vec![wheel]);
        for _ in 0..10 {
            frame(&mut c, &ctx, Vec::new());
        }
        assert!(c.view.camera.pt_per_mm != zoom, "it zoomed");
        still(&c, "wheel");

        let registry = crate::actions::Registry::default();
        let mut settings = crate::settings::Settings::default();
        for id in ["view.zoom_in", "view.zoom_out", "view.pan"] {
            let mut cx = crate::actions::Cx {
                state: &mut c,
                settings: &mut settings,
                plugins: None,
            };
            registry.run(registry.get(id).unwrap(), &mut cx);
            frame(&mut c, &ctx, Vec::new());
            still(&c, id);
        }
        assert!(c.view.pan_mode);
        drag(&mut c, Primary);
        still(&c, "Pan tool");
        c.view.pan_mode = false;
        press_and_hold(&mut c, &ctx, egui::Key::Space, true);
        drag(&mut c, Primary);
        press_and_hold(&mut c, &ctx, egui::Key::Space, false);
        still(&c, "Space drag");
    }

    fn press_and_hold(c: &mut AppState, ctx: &egui::Context, key: egui::Key, pressed: bool) {
        let e = egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        frame(c, ctx, vec![e]);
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

    /// #942: "Original position" puts it at its own coordinates, still
    /// being placed. A drawing with a pinned point moves like any other.
    #[test]
    fn original_position_goes_to_its_own_coordinates_even_pinned() {
        let mut other = rectangle(Vec2::new(600.0, 300.0), Vec2::new(22.0, 12.0));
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
        c.begin_place(text_of(&other)).unwrap();
        frame(&mut c, &ctx, Vec::new());
        assert!(middle(&c).distance(view_middle(&c)) < 1.0);

        c.place_at_original(super::super::dialog::panel_rect(&ctx));
        frame(&mut c, &ctx, Vec::new());
        assert!(placing_tool(&c));
        assert!(middle(&c).distance(Vec2::new(611.0, 306.0)) < 1e-6);
        press(&mut c, &ctx, egui::Key::Enter);
        c.undo();
        assert_eq!(held(c.document()), held(&before));
    }

    /// #942: after "Original position" both drawings, and the Move arrows,
    /// are on the canvas and clear of the Move panel, wherever it came
    /// from and on a small canvas too.
    #[test]
    fn original_position_shows_both_clear_of_the_panel() {
        let small = egui::vec2(640.0, 460.0);
        for (at, screen) in [
            (Vec2::new(600.0, 300.0), SCREEN),
            (Vec2::new(-600.0, -300.0), SCREEN),
            (Vec2::new(60_000.0, 40_000.0), SCREEN),
            (Vec2::new(30.0, 8.0), SCREEN),
            (Vec2::new(600.0, 300.0), small),
            (Vec2::new(-600.0, -300.0), small),
        ] {
            let other = rectangle(at, Vec2::new(22.0, 12.0));
            let (mut c, ctx) = open();
            frame_on(&mut c, &ctx, screen, Vec::new());
            c.begin_place(text_of(&other)).unwrap();
            for _ in 0..2 {
                frame_on(&mut c, &ctx, screen, Vec::new());
            }
            c.place_at_original(super::super::dialog::panel_rect(&ctx));
            frame_on(&mut c, &ctx, screen, Vec::new());
            let panel = super::super::dialog::panel_rect(&ctx).unwrap();
            let (rect, camera) = (c.view.rect, c.view.camera);
            let clear = |r: egui::Rect| rect.contains_rect(r) && !panel.intersects(r);
            for i in &c.doc.scene.items {
                let r = egui::Rect::from_two_pos(
                    camera.to_screen(i.bbox.min, rect),
                    camera.to_screen(i.bbox.max, rect),
                );
                assert!(clear(r), "{at:?} {screen:?} {r:?} {panel:?}");
            }
            let from = camera.to_screen(middle(&c), rect);
            for tip in [egui::vec2(ARROW_PT, 0.0), egui::vec2(0.0, -ARROW_PT)] {
                let r = egui::Rect::from_two_pos(from, from + tip);
                assert!(clear(r), "arrow {at:?} {screen:?} {r:?} {panel:?}");
            }
        }
    }

    /// How far apart on screen, right and down, two world points are.
    fn apart(c: &AppState, from: Vec2, to: Vec2) -> (f64, f64) {
        let k = c.view.camera.pt_per_mm;
        ((to.x - from.x) * k, (from.y - to.y) * k)
    }

    /// #942: a copy that would lie on what is there steps right and down,
    /// again for each further copy, as one undo step with Move at 0, 0.
    #[test]
    fn a_copy_on_top_steps_aside_each_time() {
        let same = rectangle(Vec2::ZERO, Vec2::new(20.0, 10.0));
        for snap in [true, false] {
            let (mut c, ctx) = open();
            c.view.display.snap_grid = snap;
            let before = c.document().clone();
            let mut last = view_middle(&c);
            for n in 0..3 {
                c.begin_place(text_of(&same)).unwrap();
                frame(&mut c, &ctx, Vec::new());
                assert_eq!((c.tools.transform.dx, c.tools.transform.dy), (0.0, 0.0));
                let (right, down) = apart(&c, last, middle(&c));
                assert!((12.0..=60.0).contains(&right), "{snap} {n} {right}");
                assert!((right - down).abs() < 1e-6, "{snap} {n} {down}");
                last = middle(&c);
                c.accept_place();
            }
            for _ in 0..3 {
                c.undo();
            }
            assert_eq!(held(c.document()), held(&before), "{snap}");
        }
    }

    /// #942: a drawing that only shares the spot stays in the middle.
    #[test]
    fn a_different_drawing_on_the_same_spot_stays_in_the_middle() {
        let other = rectangle(Vec2::ZERO, Vec2::new(22.0, 10.0));
        let (mut c, _) = open();
        c.begin_place(text_of(&other)).unwrap();
        assert!(middle(&c).distance(view_middle(&c)) < 1.0);
    }

    /// #942: "Original position" goes exactly on top when that is its own
    /// place, and says so.
    #[test]
    fn original_position_may_lie_on_top_and_says_so() {
        let same = rectangle(Vec2::ZERO, Vec2::new(20.0, 10.0));
        let (mut c, ctx) = open();
        c.begin_place(text_of(&same)).unwrap();
        frame(&mut c, &ctx, Vec::new());
        c.place_at_original(super::super::dialog::panel_rect(&ctx));
        assert!(middle(&c).distance(Vec2::new(10.0, 5.0)) < 1e-6);
        let said = c.doc.notice.clone().unwrap_or_default();
        assert!(said.contains("exactly on top"), "{said}");
    }

    /// A drawing with nothing in it, the view moved well away from 0,0.
    fn empty_off_centre(screen: egui::Vec2) -> (AppState, egui::Context) {
        let (mut c, ctx) = open();
        c.load(Document::new());
        c.view.auto_fit = false;
        c.view.camera.center = Vec2::new(-500.0, 800.0);
        frame_on(&mut c, &ctx, screen, Vec::new());
        (c, ctx)
    }

    /// All of `b` is on the canvas, clear of the Move panel, and not small.
    fn framed(c: &AppState, ctx: &egui::Context, b: Aabb) {
        let panel = super::super::dialog::panel_rect(ctx).unwrap();
        let seen = Rect::from_two_pos(
            c.view.camera.to_screen(b.min, c.view.rect),
            c.view.camera.to_screen(b.max, c.view.rect),
        );
        assert!(c.view.rect.contains_rect(seen), "{seen:?}");
        assert!(!panel.intersects(seen), "{seen:?} {panel:?}");
        assert!(seen.width() > 100.0, "fitted, not left small: {seen:?}");
    }

    /// #1004: into an empty drawing a Locus drawing lands with its middle on
    /// 0,0, wherever the view was; "Original position" has its own
    /// coordinates.
    #[test]
    fn a_drawing_into_an_empty_drawing_centres_on_0_0() {
        let at = Vec2::new(600.3, 300.7);
        let other = rectangle(at, Vec2::new(20.0, 10.0));
        for screen in [SCREEN, egui::vec2(640.0, 460.0)] {
            let (mut c, ctx) = empty_off_centre(screen);
            c.begin_place(text_of(&other)).unwrap();
            for _ in 0..3 {
                frame_on(&mut c, &ctx, screen, Vec::new());
            }
            assert!(placing_tool(&c) && !c.placed_at_original());
            assert!(middle(&c).distance(Vec2::ZERO) < 1e-9, "{:?}", middle(&c));
            let half = Vec2::new(10.0, 5.0);
            framed(&c, &ctx, Aabb::from_points(-half, half));
            c.place_at_original(super::super::dialog::panel_rect(&ctx));
            frame_on(&mut c, &ctx, screen, Vec::new());
            assert!(c.placed_at_original());
            assert!(middle(&c).distance(at + half) < 1e-9);
            let panel = super::super::dialog::panel_rect(&ctx).unwrap();
            for p in [at, at + half * 2.0] {
                let p = c.view.camera.to_screen(p, c.view.rect);
                assert!(c.view.rect.contains(p) && !panel.contains(p), "{p:?}");
            }
        }
    }

    /// #1004: the same for an SVG or DXF file, by the middle of its shapes.
    #[test]
    fn an_import_into_an_empty_drawing_centres_on_0_0() {
        let size = Vec2::new(24.0, 14.0);
        for (at, name) in [
            (Vec2::new(600.3, 300.7), "t.svg"),
            (Vec2::new(-40.0, -7.0), "t.dxf"),
        ] {
            for screen in [SCREEN, egui::vec2(640.0, 460.0)] {
                let (mut c, ctx) = empty_off_centre(screen);
                c.begin_place_reference(name.into(), box_shapes(at))
                    .unwrap();
                for _ in 0..3 {
                    frame_on(&mut c, &ctx, screen, Vec::new());
                }
                assert!(placing_tool(&c) && !c.placed_at_original());
                let b = reference_box(&c);
                assert!(centre_of(b).distance(Vec2::ZERO) < 1e-9, "{b:?}");
                framed(&c, &ctx, b);
                c.place_at_original(super::super::dialog::panel_rect(&ctx));
                assert!(c.placed_at_original());
                assert!(reference_box(&c).min.distance(at) < 1e-9);
                assert!(reference_box(&c).max.distance(at + size) < 1e-9);
            }
        }
    }

    /// Already centred on 0,0, "Original position" has nothing to do.
    #[test]
    fn an_import_centred_on_0_0_is_at_its_original_position() {
        let (mut c, ctx) = empty_off_centre(SCREEN);
        c.begin_place_reference("t.svg".into(), box_shapes(Vec2::new(-12.0, -7.0)))
            .unwrap();
        frame(&mut c, &ctx, Vec::new());
        assert!(c.placed_at_original());
    }

    /// #1004: a picture is centred on 0,0 there too (#838).
    #[test]
    fn a_picture_into_an_empty_drawing_centres_on_0_0() {
        let (mut c, ctx) = empty_off_centre(SCREEN);
        let cmd = picture(&c, false);
        c.begin_place_picture(cmd).unwrap();
        frame(&mut c, &ctx, Vec::new());
        assert!(picture_middle(&c).distance(Vec2::ZERO) < 1e-9);
    }

    type Insert = fn(&mut AppState);

    /// Each way of inserting something, into a drawing that has a rectangle.
    fn inserts() -> [(&'static str, Insert); 3] {
        [
            ("drawing", |c| {
                let other = rectangle(Vec2::new(600.0, 300.0), Vec2::new(22.0, 12.0));
                c.begin_place(text_of(&other)).unwrap();
            }),
            ("reference", |c| {
                c.begin_place_reference("t.svg".into(), box_shapes(Vec2::ZERO))
                    .unwrap();
            }),
            ("picture", |c| {
                let cmd = picture(c, false);
                c.begin_place_picture(cmd).unwrap();
            }),
        ]
    }

    /// #1006: starting to place turns the hand button off, so that Enter
    /// keeps it and one Esc removes it, as the panel says.
    #[test]
    fn placing_turns_the_hand_button_off() {
        for (what, insert) in inserts() {
            for key in [egui::Key::Enter, egui::Key::Escape] {
                let (mut c, ctx) = open();
                let before = held(c.document());
                c.view.pan_mode = true;
                insert(&mut c);
                frame(&mut c, &ctx, Vec::new());
                assert!(!c.view.pan_mode, "{what}");
                press(&mut c, &ctx, key);
                assert!(c.tools.placing.is_none(), "{what} {key:?}");
                assert_eq!(c.modify(), None, "{what} {key:?}");
                let gone = held(c.document()) == before;
                assert_eq!(gone, key == egui::Key::Escape, "{what} {key:?}");
            }
        }
    }

    /// #1006: turned on again to look around, it leaves Enter to the panel;
    /// Esc turns it off first, and only then removes.
    #[test]
    fn enter_reaches_move_with_the_hand_button_on() {
        for (what, insert) in inserts() {
            let (mut c, ctx) = open();
            let before = held(c.document());
            insert(&mut c);
            frame(&mut c, &ctx, Vec::new());
            c.view.pan_mode = true;
            let middle = c.view.rect.center();
            frame(&mut c, &ctx, vec![egui::Event::PointerMoved(middle)]);
            // A drag only moves the view.
            let view = c.view.camera.center;
            let button = |pos, pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let to = middle + egui::vec2(60.0, 40.0);
            for e in [
                button(middle, true),
                egui::Event::PointerMoved(to),
                button(to, false),
            ] {
                frame(&mut c, &ctx, vec![e]);
            }
            assert!(c.view.camera.center != view, "{what}");
            assert_eq!((c.tools.transform.dx, c.tools.transform.dy), (0.0, 0.0));
            press(&mut c, &ctx, egui::Key::Enter);
            assert!(c.tools.placing.is_none(), "{what}");
            assert!(held(c.document()) != before, "{what}");

            let (mut c, ctx) = open();
            insert(&mut c);
            frame(&mut c, &ctx, Vec::new());
            c.view.pan_mode = true;
            let middle = c.view.rect.center();
            frame(&mut c, &ctx, vec![egui::Event::PointerMoved(middle)]);
            press(&mut c, &ctx, egui::Key::Escape);
            assert!(!c.view.pan_mode && placing_tool(&c), "{what}");
            press(&mut c, &ctx, egui::Key::Escape);
            assert!(c.tools.placing.is_none(), "{what}");
            assert_eq!(held(c.document()), before, "{what}");
        }
    }

    /// #1006: the same for another panel that waits for Enter.
    #[test]
    fn enter_reaches_pattern_with_the_hand_button_on() {
        let (mut c, ctx) = open();
        let ids: Vec<_> = c.document().entities().iter().map(|(id, _)| id).collect();
        c.select_entities(&ids);
        c.set_modify(Modify::Pattern(false));
        frame(&mut c, &ctx, Vec::new());
        c.view.pan_mode = true;
        let middle = c.view.rect.center();
        frame(&mut c, &ctx, vec![egui::Event::PointerMoved(middle)]);
        press(&mut c, &ctx, egui::Key::Enter);
        assert_eq!(c.document().recipes().len(), 1, "{:?}", c.doc.notice);
    }

    /// A 24 by 14 mm box, not the size of the one already drawn, `at` its corner.
    fn box_shapes(at: Vec2) -> Vec<ImportShape> {
        let p =
            [(0.0, 0.0), (24.0, 0.0), (24.0, 14.0), (0.0, 14.0)].map(|(x, y)| at + Vec2::new(x, y));
        (0..4)
            .map(|k| ImportShape::Line {
                a: p[k],
                b: p[(k + 1) % 4],
            })
            .collect()
    }

    /// The box round the shapes of the reference being placed or last placed.
    fn reference_box(c: &AppState) -> Aabb {
        let doc = c.document();
        let layer = *doc.layers().keys().next_back().unwrap();
        c.doc
            .scene
            .items
            .iter()
            .filter(|i| doc.entity(i.id).is_some_and(|e| e.layer == layer))
            .map(|i| i.bbox)
            .reduce(Aabb::union)
            .unwrap()
    }

    fn centre_of(b: Aabb) -> Vec2 {
        (b.min + b.max) * 0.5
    }

    /// #954: an import lands in the middle of the view with Move on it, the
    /// view stays, and moving it and Enter are one step with the import.
    #[test]
    fn an_import_lands_in_the_middle_and_moves_whole() {
        let (mut c, ctx) = open();
        let (before, view) = (c.document().clone(), c.view.camera);
        c.begin_place_reference("t.svg".into(), box_shapes(Vec2::new(600.0, 300.0)))
            .unwrap();
        frame(&mut c, &ctx, Vec::new());
        assert!(placing_tool(&c));
        assert!(c.reference_target().is_some(), "Move takes it whole");
        assert!(c.view.camera == view, "the view doesn't move");
        assert!(centre_of(reference_box(&c)).distance(view_middle(&c)) < 1.0);

        c.tools.transform.dx = 30.0;
        press(&mut c, &ctx, egui::Key::Enter);
        assert!(c.tools.placing.is_none());
        let want = view_middle(&c) + Vec2::new(30.0, 0.0);
        assert!(centre_of(reference_box(&c)).distance(want) < 1.0);
        c.undo();
        assert_eq!(held(c.document()), held(&before));
    }

    /// #954: Esc and Undo take the whole import back.
    #[test]
    fn esc_and_undo_remove_an_import() {
        for undo in [false, true] {
            let (mut c, ctx) = open();
            let before = c.document().clone();
            c.begin_place_reference("t.dxf".into(), box_shapes(Vec2::ZERO))
                .unwrap();
            frame(&mut c, &ctx, Vec::new());
            if undo {
                c.undo();
            } else {
                press(&mut c, &ctx, egui::Key::Escape);
            }
            assert!(c.tools.placing.is_none());
            assert_eq!(c.reference_target(), None);
            assert_eq!(held(c.document()), held(&before));
        }
    }

    /// #954: Original position puts it at the file's coordinates.
    #[test]
    fn an_import_goes_to_its_original_position() {
        let (mut c, ctx) = open();
        let at = Vec2::new(600.0, 300.0);
        c.begin_place_reference("t.svg".into(), box_shapes(at))
            .unwrap();
        frame(&mut c, &ctx, Vec::new());
        c.place_at_original(None);
        assert!(placing_tool(&c));
        assert!(reference_box(&c).min.distance(at) < 1e-9);
        press(&mut c, &ctx, egui::Key::Enter);
        assert!(reference_box(&c).min.distance(at) < 1e-9);
    }

    fn picture(c: &AppState, svg: bool) -> Command {
        let bytes = if svg {
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="30mm" height="20mm"><rect width="30mm" height="20mm"/></svg>"#
                .to_vec()
        } else {
            let mut out = std::io::Cursor::new(Vec::new());
            image::RgbaImage::new(96, 48)
                .write_to(&mut out, image::ImageFormat::Png)
                .unwrap();
            out.into_inner()
        };
        let name = if svg { "p.svg" } else { "p.png" };
        locus_import::picture_command_at(c.doc.sketcher.document(), name, &bytes, Vec2::ZERO)
            .unwrap()
            .0
    }

    fn picture_middle(c: &AppState) -> Vec2 {
        let b = c
            .doc
            .sketcher
            .document()
            .images()
            .values()
            .next()
            .unwrap()
            .bounds();
        (b.min + b.max) * 0.5
    }

    /// #984: a picture goes in centred on 0,0 with Move open, and is one
    /// undo step however the placing ends.
    #[test]
    fn a_picture_goes_in_with_move_open() {
        for (empty, svg) in [(true, false), (true, true), (false, false), (false, true)] {
            let (mut c, ctx) = open();
            if empty {
                c.load(Document::new());
                frame(&mut c, &ctx, Vec::new());
            }
            let cmd = picture(&c, svg);
            c.begin_place_picture(cmd).unwrap();
            for _ in 0..3 {
                frame(&mut c, &ctx, Vec::new());
            }
            assert!(placing_tool(&c), "{empty} {svg}");
            assert!(picture_middle(&c).length() < 1e-9);
            let shown = c
                .doc
                .sketcher
                .document()
                .images()
                .values()
                .next()
                .unwrap()
                .bounds();
            for corner in [shown.min, shown.max] {
                assert!(
                    c.view
                        .rect
                        .contains(c.view.camera.to_screen(corner, c.view.rect))
                );
            }
            // Moved and kept: one step takes the whole insert back.
            c.tools.transform.dx = 7.0;
            c.accept_place();
            c.rebuild();
            assert!((picture_middle(&c) - Vec2::new(7.0, 0.0)).length() < 1e-9);
            c.undo().unwrap();
            assert!(
                c.doc.sketcher.document().images().is_empty(),
                "{empty} {svg}"
            );
            // Undo and Esc while placing remove it.
            let cmd = picture(&c, svg);
            c.begin_place_picture(cmd).unwrap();
            c.cancel_place();
            assert!(c.doc.sketcher.document().images().is_empty());
        }
    }

    /// #984: Auto trace or Calibrate straight away keeps the picture.
    #[test]
    fn a_tool_started_on_a_new_picture_keeps_it() {
        for calibrate in [false, true] {
            let (mut c, ctx) = open();
            let cmd = picture(&c, false);
            c.begin_place_picture(cmd).unwrap();
            frame(&mut c, &ctx, Vec::new());
            if calibrate {
                c.set_modify(crate::modify_tool::Modify::Calibrate);
            } else {
                c.open_trace(None);
            }
            assert!(c.tools.placing.is_none(), "{calibrate}");
            assert!(!placing_tool(&c));
            assert_eq!(c.doc.sketcher.document().images().len(), 1);
        }
    }

    /// #988: Fit counts the pictures on show.
    #[test]
    fn fit_holds_pictures_that_are_on_show() {
        let (mut c, _ctx) = open();
        c.load(Document::new());
        let cmd = picture(&c, false);
        c.apply(&cmd).unwrap();
        let layer = *c.doc.sketcher.document().images().keys().next().unwrap();
        let of = |c: &AppState| c.doc.sketcher.document().images()[&layer].bounds();
        let holds = |c: &AppState, b: Aabb| {
            let (lo, hi) = c.bounds();
            lo.x <= b.min.x && lo.y <= b.min.y && hi.x >= b.max.x && hi.y >= b.max.y
        };
        // Alone: the picture, not the empty drawing's box.
        let (lo, hi) = c.bounds();
        assert!(holds(&c, of(&c)) && (hi.x - lo.x) < 40.0, "{lo:?} {hi:?}");
        // Turned, beside a shape.
        let mut placement = c.doc.sketcher.document().images()[&layer].placement;
        placement.rotation = 1.0;
        c.apply(&Command::SetImagePlacement { layer, placement })
            .unwrap();
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::new(100.0, 100.0), Vec2::new(120.0, 110.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        assert!(holds(&c, of(&c)) && holds(&c, c.doc.scene.bounds.unwrap()));
        c.apply(&Command::SetLayerProps {
            id: layer,
            props: locus_doc::command::LayerProps {
                visible: Some(false),
                ..Default::default()
            },
        })
        .unwrap();
        assert!(!holds(&c, of(&c)));
    }

    /// An undo or redo message goes with the next change.
    #[test]
    fn a_new_change_clears_the_undo_message() {
        let (mut c, _ctx) = open();
        c.load(Document::new());
        let cmd = picture(&c, false);
        c.apply_placed(&cmd).unwrap();
        c.undo().unwrap();
        assert!(
            c.doc
                .notice
                .as_deref()
                .is_some_and(|n| n.starts_with("Undid"))
        );
        let cmd = picture(&c, false);
        c.apply_placed(&cmd).unwrap();
        assert_eq!(c.doc.notice, None);
    }

    /// Esc takes an import into an empty drawing back out.
    #[test]
    fn esc_removes_an_import_into_an_empty_drawing() {
        let (mut c, ctx) = open();
        c.load(Document::new());
        frame(&mut c, &ctx, Vec::new());
        let before = held(c.doc.sketcher.document());
        c.begin_place_reference("t.svg".into(), box_shapes(Vec2::new(60.0, 30.0)))
            .unwrap();
        frame(&mut c, &ctx, Vec::new());
        press(&mut c, &ctx, egui::Key::Escape);
        assert!(!placing_tool(&c));
        assert_eq!(held(c.doc.sketcher.document()), before);
    }

    /// #954: a second copy of the same file doesn't lie on the first.
    #[test]
    fn a_copy_of_an_import_is_stepped_aside() {
        let (mut c, ctx) = open();
        c.begin_place_reference("t.svg".into(), box_shapes(Vec2::ZERO))
            .unwrap();
        frame(&mut c, &ctx, Vec::new());
        press(&mut c, &ctx, egui::Key::Enter);
        let first = reference_box(&c);
        c.begin_place_reference("t.svg".into(), box_shapes(Vec2::ZERO))
            .unwrap();
        frame(&mut c, &ctx, Vec::new());
        assert!(reference_box(&c).min.distance(first.min) > 1.0);
    }

    /// #1004: above the preview limit, into an empty drawing, the shapes go
    /// to 0,0 too, and the box with them.
    #[test]
    fn a_very_large_import_into_an_empty_drawing_centres_on_0_0() {
        let (mut c, ctx) = empty_off_centre(SCREEN);
        let shapes: Vec<_> = (0..=PREVIEW_LIMIT)
            .map(|i| {
                let a = Vec2::new(900.0 + (i % 100) as f64, 700.0 + (i / 100) as f64 * 2.0);
                ImportShape::Line {
                    a,
                    b: a + Vec2::new(0.5, 0.5),
                }
            })
            .collect();
        c.begin_place_reference("t.dxf".into(), shapes).unwrap();
        frame(&mut c, &ctx, Vec::new());
        assert!(centre_of(reference_box(&c)).distance(Vec2::ZERO) < 1e-9);
        assert!(c.placing_box().unwrap().min.distance(reference_box(&c).min) < 1e-6);
        c.place_at_original(super::super::dialog::panel_rect(&ctx));
        assert!(reference_box(&c).min.distance(Vec2::new(900.0, 700.0)) < 1e-9);
    }

    /// #954: above the limit a box stands for the shapes, and it says so.
    #[test]
    fn a_very_large_import_shows_a_box() {
        let (mut c, ctx) = open();
        let shapes: Vec<_> = (0..=PREVIEW_LIMIT)
            .map(|i| {
                let a = Vec2::new((i % 100) as f64, (i / 100) as f64 * 2.0);
                ImportShape::Line {
                    a,
                    b: a + Vec2::new(0.5, 0.5),
                }
            })
            .collect();
        c.begin_place_reference("t.dxf".into(), shapes).unwrap();
        frame(&mut c, &ctx, Vec::new());
        assert!(placing_tool(&c));
        let boxed = c.placing_box().unwrap();
        assert!(boxed.min.distance(reference_box(&c).min) < 1e-6);
        assert!(boxed.max.distance(reference_box(&c).max) < 1e-6);
        assert!(
            c.doc
                .notice
                .as_deref()
                .unwrap()
                .contains("too many to preview")
        );
        c.tools.transform.dx = 30.0;
        press(&mut c, &ctx, egui::Key::Enter);
        assert!((reference_box(&c).min.x - (boxed.min.x + 30.0)).abs() < 1e-6);
    }

    /// Twelve nearly straight arcs side by side, their centres far below.
    fn shallow() -> Vec<ImportShape> {
        (0..12)
            .map(|n| {
                let x = f64::from(n) * 25.0;
                ImportShape::Arc {
                    center: Vec2::new(x, -2000.0),
                    start: Vec2::new(x + 10.0, 0.0),
                    end: Vec2::new(x - 10.0, 0.0),
                }
            })
            .collect()
    }

    /// No lone centre is drawn or selected, and the fit goes by the arcs.
    fn assert_no_centres(c: &mut AppState, say: &str) {
        c.wake_centres(None);
        let centres: Vec<_> = c
            .doc
            .scene
            .items
            .iter()
            .filter(|i| i.centre_of.is_some())
            .collect();
        assert_eq!(centres.len(), 12, "{say}");
        assert!(centres.iter().all(|i| i.asleep), "{say}");
        assert!(
            centres.iter().all(|i| !c.selection.items.contains(i.id)),
            "{say}"
        );
        let (lo, hi) = c.bounds();
        assert!(
            hi.y - lo.y < 100.0 && hi.x - lo.x < 500.0,
            "{say}: {lo:?} {hi:?}"
        );
    }

    /// #1023: right after Insert, with Move open, and with everything
    /// selected, both ways a drawing comes in.
    #[test]
    fn an_insert_shows_no_centres_and_fits_by_its_arcs() {
        let (mut reference, ctx) = open();
        reference.load(Document::new());
        reference
            .begin_place_reference("made-up.svg".to_owned(), shallow())
            .unwrap();
        frame(&mut reference, &ctx, Vec::new());
        assert!(placing_tool(&reference));
        assert_no_centres(&mut reference, "svg");
        reference.accept_place();
        reference.select_all();
        assert_no_centres(&mut reference, "svg, all");

        let mut other = AppState::default();
        other.load(Document::new());
        other
            .begin_place_reference("made-up.svg".to_owned(), shallow())
            .unwrap();
        let mut arcs = AppState::default();
        arcs.load(Document::new());
        for s in shallow() {
            let ImportShape::Arc { center, start, end } = s else {
                continue;
            };
            let mut point = |pos| {
                let cmd = add_on_first_layer(locus_doc::Geom::Point { pos });
                arcs.doc.sketcher.apply(&cmd).unwrap().entities[0]
            };
            let (center, start, end) = (point(center), point(start), point(end));
            let cmd = add_on_first_layer(locus_doc::Geom::Arc { center, start, end });
            arcs.doc.sketcher.apply(&cmd).unwrap();
        }
        let (mut c, ctx) = open();
        c.load(Document::new());
        c.begin_place(text_of(&arcs)).unwrap();
        frame(&mut c, &ctx, Vec::new());
        assert!(placing_tool(&c));
        assert_no_centres(&mut c, "drawing");
        c.accept_place();
        c.select_all();
        assert_no_centres(&mut c, "drawing, all");
    }

    /// Flat arcs in two rows, 100 mm apart, each with its centre 2 m away.
    fn far_centred() -> Vec<(Vec2, Vec2, Vec2)> {
        (0..12)
            .map(|n| {
                let at = Vec2::new(
                    500.0 + f64::from(n % 6) * 40.0,
                    300.0 + f64::from(n / 6) * 100.0,
                );
                let (s, e) = (at + Vec2::new(10.0, 0.0), at - Vec2::new(10.0, 0.0));
                (at - Vec2::new(0.0, 2000.0), s, e)
            })
            .collect()
    }

    /// [`far_centred`] as a file of `kind`, through the importer.
    fn far_file(kind: &str) -> locus_import::VectorImport {
        let text = if kind == "svg" {
            let paths: String = far_centred()
                .iter()
                .map(|(c, s, e)| {
                    // SVG's y runs down.
                    let r = c.distance(*s);
                    let (x0, y0, x1, y1) = (s.x, 500.0 - s.y, e.x, 500.0 - e.y);
                    format!("<path d=\"M {x0} {y0} A {r} {r} 0 0 0 {x1} {y1}\"/>")
                })
                .collect();
            format!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1000mm\" height=\"500mm\" \
                 viewBox=\"0 0 1000 500\">{paths}</svg>"
            )
        } else {
            let arcs: String = far_centred()
                .iter()
                .map(|(c, s, e)| {
                    let deg = |p: &Vec2| (p.y - c.y).atan2(p.x - c.x).to_degrees();
                    let (r, a, b) = (c.distance(*s), deg(s), deg(e));
                    format!(
                        "0\nARC\n10\n{}\n20\n{}\n40\n{r}\n50\n{a}\n51\n{b}\n",
                        c.x, c.y
                    )
                })
                .collect();
            format!("0\nSECTION\n2\nENTITIES\n{arcs}0\nENDSEC\n0\nEOF\n")
        };
        let v = locus_import::read_vector(&format!("made-up.{kind}"), text.as_bytes()).unwrap();
        assert_eq!(v.shapes.len(), 12, "{kind}");
        v
    }

    /// A Locus drawing of [`far_centred`], on a layer that can be picked from
    /// or, as an imported one saved, on a locked reference layer.
    fn far_drawing(reference: bool) -> String {
        let mut c = AppState::default();
        c.load(Document::new());
        if reference {
            let v = far_file("svg");
            c.begin_place_reference(v.name, v.shapes).unwrap();
            c.accept_place();
        } else {
            for (center, start, end) in far_centred() {
                let mut point = |pos| {
                    let cmd = add_on_first_layer(locus_doc::Geom::Point { pos });
                    c.doc.sketcher.apply(&cmd).unwrap().entities[0]
                };
                let (center, start, end) = (point(center), point(start), point(end));
                let cmd = add_on_first_layer(locus_doc::Geom::Arc { center, start, end });
                c.doc.sketcher.apply(&cmd).unwrap();
            }
        }
        text_of(&c)
    }

    /// The box round the arcs in the scene: the lines, without their centres.
    fn arcs_box(c: &AppState) -> Aabb {
        c.doc
            .scene
            .items
            .iter()
            .filter(|i| matches!(i.shape, crate::scene::Shape::Arc { .. }))
            .map(|i| i.bbox)
            .reduce(Aabb::union)
            .unwrap()
    }

    /// #1023: into an empty drawing the middle of the lines goes on 0,0 and
    /// the view is fitted to them, however far off their centres are.
    #[test]
    fn far_centres_dont_move_or_shrink_an_insert_into_an_empty_drawing() {
        for reference in [false, true] {
            let text = far_drawing(reference);
            let (mut c, ctx) = open();
            c.load(Document::new());
            frame(&mut c, &ctx, Vec::new());
            c.begin_place(text).unwrap();
            for _ in 0..3 {
                frame(&mut c, &ctx, Vec::new());
            }
            let b = arcs_box(&c);
            let middle = (b.min + b.max) * 0.5;
            assert!(middle.distance(Vec2::ZERO) < 1.0, "{reference}: {middle:?}");
            let wide = (b.max.x - b.min.x) * c.view.camera.pt_per_mm;
            assert!(
                wide > f64::from(c.view.rect.width()) * 0.4,
                "{reference}: {wide}"
            );
            let off = view_middle(&c).distance(Vec2::ZERO);
            assert!(off < b.max.x - b.min.x, "{reference}: {off}");
        }
    }

    /// #1023: into a drawing with something in it, the middle of the lines
    /// goes to the middle of the view, which stays as it was.
    #[test]
    fn far_centres_dont_move_an_insert_or_the_view_beside_other_shapes() {
        for from in ["drawing", "reference drawing", "svg", "dxf"] {
            let (mut c, ctx) = open();
            let view = c.view.camera;
            match from {
                "svg" | "dxf" => {
                    let v = far_file(from);
                    c.begin_place_reference(v.name, v.shapes).unwrap();
                }
                _ => {
                    c.begin_place(far_drawing(from != "drawing")).unwrap();
                }
            }
            frame(&mut c, &ctx, Vec::new());
            let b = arcs_box(&c);
            let middle = (b.min + b.max) * 0.5;
            assert!(c.view.camera == view, "{from}: {}", c.view.camera.pt_per_mm);
            assert!(middle.distance(view_middle(&c)) < 1.0, "{from}: {middle:?}");
            // The Move arrows go on the drawing. (A Locus drawing's locked
            // layer comes in with nothing to move.)
            if from == "reference drawing" {
                continue;
            }
            let arrows = c.selection_center().unwrap();
            assert!(arrows.distance(middle) < 1.0, "{from}: {arrows:?}");
        }
    }

    fn add_on_first_layer(geom: locus_doc::Geom) -> Command {
        Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            geom,
            style: Default::default(),
        }
    }

    /// #1023: point at an arc, go to its centre across another line, and a
    /// line starts there.
    #[test]
    fn a_line_starts_at_the_centre_of_the_arc_pointed_at() {
        use locus_doc::Geom;
        let (mut c, ctx) = open();
        c.load(Document::new());
        let mut add = |geom| {
            let cmd = add_on_first_layer(geom);
            c.doc.sketcher.apply(&cmd).unwrap().entities[0]
        };
        let mut point = |x, y| {
            add(Geom::Point {
                pos: Vec2::new(x, y),
            })
        };
        let (center, start, end) = (point(0.0, 0.0), point(50.0, 0.0), point(0.0, 50.0));
        let (p, q) = (point(20.0, -10.0), point(20.0, 30.0));
        add(Geom::Arc { center, start, end });
        add(Geom::Line { start: p, end: q });
        c.rebuild();
        c.view.auto_fit = false;
        c.view.camera.center = Vec2::new(20.0, 20.0);
        c.view.camera.pt_per_mm = 4.0;
        c.set_tool(crate::tools::Tool::Line);
        frame(&mut c, &ctx, Vec::new());
        let to = |c: &mut AppState, ctx: &egui::Context, x: f64, y: f64| {
            let at = c.view.camera.to_screen(Vec2::new(x, y), c.view.rect);
            frame(c, ctx, vec![egui::Event::PointerMoved(at)]);
            frame(c, ctx, Vec::new());
            at
        };
        let click = |c: &mut AppState, ctx: &egui::Context, x: f64, y: f64| {
            let pos = to(c, ctx, x, y);
            for pressed in [true, false] {
                let button = egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                frame(c, ctx, vec![button]);
            }
        };
        let arc = 50.0 * std::f64::consts::FRAC_1_SQRT_2;
        to(&mut c, &ctx, arc, arc);
        to(&mut c, &ctx, 20.0, 10.0);
        click(&mut c, &ctx, 0.0, 0.0);
        click(&mut c, &ctx, -30.0, -5.0);
        let doc = c.document();
        let started = doc
            .entities()
            .iter()
            .any(|(_, e)| matches!(e.geom, Geom::Line { start, .. } if start == center));
        assert!(started);
    }

    /// One curve whose first handle reaches far to the left of it (#1026):
    /// its ends and handles.
    fn far_handled() -> [Vec2; 4] {
        let v = |x, y| Vec2::new(x, y);
        [
            v(100.0, 0.0),
            v(-200.0, 0.0),
            v(100.0, 60.0),
            v(100.0, 60.0),
        ]
    }

    /// [`far_handled`] drawn on a layer that can be picked from.
    fn handled_drawing() -> AppState {
        let mut c = AppState::default();
        c.load(Document::new());
        let [a, c1, c2, b] = far_handled().map(|pos| {
            let cmd = add_on_first_layer(locus_doc::Geom::Point { pos });
            c.doc.sketcher.apply(&cmd).unwrap().entities[0]
        });
        let cmd = add_on_first_layer(locus_doc::Geom::Bezier {
            start: a,
            start_ctrl: c1,
            end_ctrl: c2,
            end: b,
        });
        c.doc.sketcher.apply(&cmd).unwrap();
        c.rebuild();
        c
    }

    /// The box round the curves in the scene, without any points.
    fn curves_box(c: &AppState) -> Aabb {
        c.doc
            .scene
            .items
            .iter()
            .filter(|i| !matches!(i.shape, crate::scene::Shape::Point(_)))
            .map(|i| i.bbox)
            .reduce(Aabb::union)
            .unwrap()
    }

    /// #1026: the arrows go in the middle of the curves, where the insert put
    /// them, however far out their handles reach.
    #[test]
    fn handles_dont_move_the_arrows_off_an_insert() {
        let [a, c1, c2, b] = far_handled();
        // SVG's y runs down.
        let svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1000mm\" height=\"500mm\" \
             viewBox=\"0 0 1000 500\"><path d=\"M {} {} C {} {} {} {} {} {}\"/></svg>",
            a.x,
            500.0 - a.y,
            c1.x,
            500.0 - c1.y,
            c2.x,
            500.0 - c2.y,
            b.x,
            500.0 - b.y
        );
        for from in ["drawing", "svg", "svg beside", "drawing beside"] {
            let (mut c, ctx) = open();
            if !from.ends_with("beside") {
                c.load(Document::new());
            }
            frame(&mut c, &ctx, Vec::new());
            let before = c.doc.sketcher.document().entities().len();
            if from.starts_with("svg") {
                let v = locus_import::read_vector("made-up.svg", svg.as_bytes()).unwrap();
                c.begin_place_reference(v.name, v.shapes).unwrap();
            } else {
                c.begin_place(text_of(&handled_drawing())).unwrap();
            }
            for _ in 0..3 {
                frame(&mut c, &ctx, Vec::new());
            }
            let came: Vec<_> = c
                .doc
                .scene
                .items
                .iter()
                .filter(|i| matches!(i.shape, crate::scene::Shape::Cubic(_)))
                .collect();
            assert!(!came.is_empty() && c.doc.sketcher.document().entities().len() > before);
            let bbox = came.last().unwrap().bbox;
            let middle = (bbox.min + bbox.max) * 0.5;
            let arrows = c.selection_center().unwrap();
            assert!(
                arrows.distance(middle) < 1e-6,
                "{from}: {arrows:?} {middle:?}"
            );
            if !from.ends_with("beside") {
                assert!(middle.distance(Vec2::ZERO) < 1e-6, "{from}: {middle:?}");
            }
        }
    }

    /// #1026: an ordinary selection is unchanged: the curve's own box.
    #[test]
    fn select_all_is_in_the_middle_of_a_curve_not_its_handles() {
        let mut c = handled_drawing();
        c.select_all();
        let b = curves_box(&c);
        let at = c.selection_center().unwrap();
        assert!(at.distance((b.min + b.max) * 0.5) < 1e-6, "{at:?}");
    }
}

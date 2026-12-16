// SPDX-License-Identifier: AGPL-3.0-or-later

//! A brush's Size (#625): how wide it draws across the path, in mm, whatever
//! kind of brush it is. It is the use's `scale` over the brush's natural
//! size, so nothing new is stored. The Inspector's Size box and the handle
//! on the canvas both edit it.

use egui::{Color32, Pos2, Rect, Stroke, Vec2 as ScreenVec};
use locus_doc::{BrushId, Command, EntityId, StylePatch};
use locus_stroke::{BrushUse, Chain, MAX_BRUSH_SCALE, MIN_BRUSH_SCALE, PathMap};

use super::strokes::segs;
use crate::render::Frame;
use crate::state::AppState;
use crate::tools::Tool;

/// Past this many selected curves the Size box gives way to Scale, so a huge
/// selection isn't walked path by path on every frame.
const MAX_IDS: usize = 256;
/// The handle stands at least this far off the path, points, so a thin brush
/// still has one to grab.
const MIN_OFF_PT: f32 = 34.0;
const GRAB_PT: f32 = 10.0;

/// What Size edits: the curves of the selected stroke or strokes, the brush
/// use they share and the brush's size at a scale of 1.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SizeTarget {
    /// Every curve of the strokes, so a path stays one stroke. Empty: the
    /// current style.
    pub(crate) ids: Vec<EntityId>,
    pub(crate) brush: BrushUse,
    pub(crate) natural: f64,
    /// The path, when the selection is one stroke: where the handle sits.
    path: Option<Chain>,
}

impl SizeTarget {
    pub(crate) fn size(&self) -> f64 {
        self.natural * self.brush.scale
    }

    pub(crate) fn range(&self) -> core::ops::RangeInclusive<f64> {
        self.natural * MIN_BRUSH_SCALE..=self.natural * MAX_BRUSH_SCALE
    }

    /// The brush use that draws `mm` wide, as nearly as a scale may.
    pub(crate) fn at(&self, mm: f64) -> BrushUse {
        BrushUse {
            scale: (mm / self.natural).clamp(MIN_BRUSH_SCALE, MAX_BRUSH_SCALE),
            ..self.brush.clone()
        }
    }
}

/// The size handle being dragged.
pub(crate) struct SizeDrag {
    target: SizeTarget,
    /// The size now, mm.
    now: f64,
    /// How far along the handle's direction the press was, points.
    grabbed: f32,
}

/// Where the handle is on screen.
struct Handle {
    /// The path's middle.
    base: Pos2,
    /// Unit direction off the path, screen.
    dir: ScreenVec,
    /// Points per mm.
    zoom: f32,
    knob: Pos2,
}

impl AppState {
    /// What Size edits for the current selection; `None` when nothing
    /// selected is brushed, the curves don't share one brush use, or they
    /// would need different scales for one size (proportional artwork on
    /// paths of different lengths).
    pub(crate) fn brush_size_target(&self) -> Option<SizeTarget> {
        let doc = self.document();
        let selected = crate::views::style::styled(doc, &self.selected());
        if selected.is_empty() {
            if !self.selection.items.is_empty() {
                return None;
            }
            let brush = self.drawing_style().line.brush?;
            let kind = &doc.brush(BrushId::new(brush.brush))?.kind;
            return Some(SizeTarget {
                ids: Vec::new(),
                natural: kind.natural_size(None)?,
                brush,
                path: None,
            });
        }
        self.size_target_of(&selected)
    }

    fn size_target_of(&self, selected: &[EntityId]) -> Option<SizeTarget> {
        let doc = self.document();
        if selected.len() > MAX_IDS {
            return None;
        }
        let use_of = |id: EntityId| doc.entity(id)?.style.line.brush.clone();
        let brush = use_of(*selected.first()?)?;
        if !selected
            .iter()
            .all(|id| use_of(*id).as_ref() == Some(&brush))
        {
            return None;
        }
        // As this line draws it: its own settings can change the size.
        let mut kind = doc.brush(BrushId::new(brush.brush))?.kind.clone();
        if let Some(t) = &brush.tweaks {
            t.apply(&mut kind);
        }
        let mut ids: Vec<EntityId> = Vec::new();
        let mut paths: Vec<Chain> = Vec::new();
        for id in selected {
            if ids.contains(id) {
                continue;
            }
            let Some(stroke) = doc.stroke_of(*id) else {
                ids.push(*id);
                continue;
            };
            let mut chain = Chain {
                segs: Vec::new(),
                closed: stroke.closed,
            };
            for (curve, back) in stroke.curves {
                let items = &self.doc.scene.items;
                for s in items
                    .iter()
                    .filter(|i| i.id == curve && !i.text)
                    .map(|i| segs(&i.shape))
                {
                    if back {
                        chain
                            .segs
                            .extend(s.iter().rev().map(locus_region::Seg::reversed));
                    } else {
                        chain.segs.extend(s);
                    }
                }
                if use_of(curve).as_ref() == Some(&brush) && !ids.contains(&curve) {
                    ids.push(curve);
                }
            }
            if !ids.contains(id) {
                ids.push(*id);
            }
            if !chain.segs.is_empty() {
                paths.push(chain);
            }
        }
        let natural = match kind.natural_size(None) {
            Some(n) => n,
            None => {
                let mut all = paths
                    .iter()
                    .map(|c| kind.natural_size(Some(PathMap::new(c).length())));
                let first = all.next()??;
                if !all.all(|n| n.is_some_and(|n| (n - first).abs() <= first * 1e-6)) {
                    return None;
                }
                first
            }
        };
        let path = if paths.len() == 1 { paths.pop() } else { None };
        Some(SizeTarget {
            ids,
            brush,
            natural,
            path,
        })
    }

    /// Draw `target`'s curves `mm` wide, as one undo step.
    pub(crate) fn set_brush_size(&mut self, target: &SizeTarget, mm: f64) {
        let next = target.at(mm);
        if next == target.brush {
            return;
        }
        if target.ids.is_empty() {
            self.doc.current_style.line.brush = Some(next);
            return;
        }
        self.apply_reporting(&Command::SetStyle {
            entities: target.ids.clone(),
            patch: StylePatch {
                brush: Some(Some(next)),
                ..StylePatch::default()
            },
        });
    }

    /// Draw every line with brush `id` `mm` wide, whatever scale each had,
    /// as one undo step.
    pub(crate) fn set_brush_size_for_all(&mut self, id: BrushId, mm: f64) {
        let mut done: Vec<EntityId> = Vec::new();
        let mut commands = Vec::new();
        for user in self.document().brush_users(id) {
            if done.contains(&user) {
                continue;
            }
            let Some(target) = self.size_target_of(&[user]) else {
                continue;
            };
            done.extend(target.ids.iter().copied());
            let next = target.at(mm);
            if next != target.brush {
                commands.push(Command::SetStyle {
                    entities: target.ids,
                    patch: StylePatch {
                        brush: Some(Some(next)),
                        ..StylePatch::default()
                    },
                });
            }
        }
        if !commands.is_empty() {
            self.apply_reporting(&Command::Compound {
                label: "Brush size".to_owned(),
                commands,
            });
        }
    }

    fn size_handle(&self, target: &SizeTarget, size: f64, rect: Rect) -> Option<Handle> {
        let (p, t) = PathMap::new(target.path.as_ref()?).at(0.5)?;
        let cam = &self.view.camera;
        let base = cam.to_screen(p, rect);
        // To the right of travel: constraint symbols sit on the other side.
        let off = cam.to_screen(p - t.perp(), rect) - base;
        let zoom = off.length();
        if !(zoom.is_finite() && zoom > 0.0) {
            return None;
        }
        let dir = off / zoom;
        #[allow(clippy::cast_possible_truncation)]
        let out = (size as f32 * 0.5 * zoom).max(MIN_OFF_PT);
        Some(Handle {
            base,
            dir,
            zoom,
            knob: base + dir * out,
        })
    }

    /// The size handle's share of the Select tool's pointer. `true` while it
    /// has the pointer.
    pub(crate) fn brush_size_pointer(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        rect: Rect,
    ) -> bool {
        if self.tools.size_drag.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                self.tools.size_drag = None;
                return true;
            }
            if let Some(p) = ui.input(|i| i.pointer.latest_pos()) {
                self.brush_size_drag_to(p, rect);
            }
            if !ui.input(|i| i.pointer.primary_down())
                && let Some(d) = self.tools.size_drag.take()
            {
                self.set_brush_size(&d.target, d.now);
            }
            return true;
        }
        let Some(target) = self.brush_size_target() else {
            return false;
        };
        let Some(h) = self.size_handle(&target, target.size(), rect) else {
            return false;
        };
        // Taken on the press, before Select starts a drag of its own.
        if resp.hovered()
            && ui.input(|i| i.pointer.primary_pressed())
            && let Some(press) = ui.input(|i| i.pointer.press_origin())
            && h.knob.distance(press) <= GRAB_PT
        {
            self.brush_size_begin(target, press, rect);
            return true;
        }
        if resp
            .hover_pos()
            .is_some_and(|p| h.knob.distance(p) <= GRAB_PT)
        {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
        false
    }

    fn brush_size_begin(&mut self, target: SizeTarget, press: Pos2, rect: Rect) {
        let Some(h) = self.size_handle(&target, target.size(), rect) else {
            return;
        };
        self.tools.size_drag = Some(SizeDrag {
            now: target.size(),
            grabbed: (press - h.base).dot(h.dir),
            target,
        });
    }

    /// The size follows the pointer from where it was grabbed: a press that
    /// doesn't move changes nothing, however far out the handle stands.
    fn brush_size_drag_to(&mut self, p: Pos2, rect: Rect) {
        let Some(d) = &self.tools.size_drag else {
            return;
        };
        let start = d.target.size();
        let Some(h) = self.size_handle(&d.target, start, rect) else {
            return;
        };
        let moved = f64::from((p - h.base).dot(h.dir) - d.grabbed) / f64::from(h.zoom);
        let r = d.target.range();
        let now = (start + 2.0 * moved).clamp(*r.start(), *r.end());
        if let Some(d) = self.tools.size_drag.as_mut() {
            d.now = now;
        }
    }

    pub(crate) fn draw_brush_size_handle(&self, frame: &Frame<'_>) {
        if self.tool() != Tool::Select || self.modify().is_some() {
            return;
        }
        let (target, size, dragging) = match &self.tools.size_drag {
            Some(d) => (d.target.clone(), d.now, true),
            None => match self.brush_size_target() {
                Some(t) => {
                    let s = t.size();
                    (t, s, false)
                }
                None => return,
            },
        };
        let Some(h) = self.size_handle(&target, size, frame.rect) else {
            return;
        };
        let p = frame.painter;
        let line = |pts: [Pos2; 2]| {
            p.line_segment(pts, Stroke::new(3.0, Color32::from_black_alpha(120)));
            p.line_segment(pts, Stroke::new(1.25, Color32::WHITE));
        };
        line([h.base, h.knob]);
        p.circle(
            h.knob,
            6.0,
            frame.pal.selected,
            Stroke::new(1.5, Color32::WHITE),
        );
        p.circle_stroke(
            h.knob,
            7.25,
            Stroke::new(1.0, Color32::from_black_alpha(160)),
        );
        if !dragging {
            return;
        }
        // How wide it will be, along the whole path, and the number.
        let Some(path) = &target.path else { return };
        let map = PathMap::new(path);
        const STEPS: u32 = 96;
        for side in [-0.5, 0.5] {
            let pts: Vec<Pos2> = (0..=STEPS)
                .filter_map(|i| map.at(f64::from(i) / f64::from(STEPS)))
                .map(|(q, t)| {
                    frame
                        .view
                        .to_screen(q + t.perp() * (side * size), frame.rect)
                })
                .collect();
            p.extend(egui::Shape::dashed_line(
                &pts,
                Stroke::new(1.0, frame.pal.selected),
                6.0,
                4.0,
            ));
        }
        let text = match frame.units {
            crate::settings::Units::Mm => format!("Size {size:.1} mm"),
            crate::settings::Units::Inch => format!("Size {:.3} in", size / 25.4),
        };
        let galley = p.layout_no_wrap(text, egui::FontId::proportional(12.0), Color32::WHITE);
        let at = h.knob + ScreenVec::new(14.0, 10.0);
        let back = Rect::from_min_size(at, galley.size()).expand(4.0);
        p.rect_filled(back, 4.0, Color32::from_black_alpha(190));
        p.galley(at, galley, Color32::WHITE);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use locus_geom::Vec2;
    use locus_stroke::{ArtColour, ArtFit, ArtSeg, ArtShape, Artwork, Brush, BrushKind, Variation};

    fn rect() -> Rect {
        Rect::from_min_size(Pos2::ZERO, ScreenVec::new(800.0, 600.0))
    }

    fn nib() -> BrushKind {
        BrushKind::Calligraphic {
            angle: 0.0,
            roundness: 0.2,
            size: 3.0,
            variation: Variation::Fixed,
        }
    }

    fn art(fit: ArtFit) -> BrushKind {
        BrushKind::Art {
            taper: Default::default(),
            art: Artwork {
                length: 10.0,
                shapes: vec![ArtShape {
                    loops: vec![vec![ArtSeg::Line {
                        a: Vec2::new(0.0, -1.0),
                        b: Vec2::new(10.0, 1.0),
                    }]],
                    closed: false,
                    width: None,
                    colour: None,
                }],
            },
            fit,
            start_len: 0.0,
            end_len: 0.0,
            colour: ArtColour::Keep,
        }
    }

    /// Lines of these lengths, apart from each other, all drawn with a brush
    /// of `kind` and all selected.
    fn brushed(kind: BrushKind, lengths: &[f64]) -> (AppState, Vec<EntityId>) {
        let mut c = AppState::default();
        c.view.rect = rect();
        let mut ids = Vec::new();
        for (i, len) in lengths.iter().enumerate() {
            let y = 40.0 * f64::from(u32::try_from(i).unwrap());
            let layer = c.active_layer();
            let add = |c: &mut AppState, geom: locus_doc::Geom| {
                assert!(c.apply_reporting(&Command::AddEntity {
                    layer,
                    construction: false,
                    geom,
                    style: locus_doc::Style::default(),
                }));
                let doc = c.document();
                doc.entities().iter().map(|(id, _)| id).max().unwrap()
            };
            let pos = |x: f64| locus_doc::Geom::Point {
                pos: Vec2::new(x, y),
            };
            let (start, end) = (add(&mut c, pos(0.0)), add(&mut c, pos(*len)));
            let line = add(&mut c, locus_doc::Geom::Line { start, end });
            ids.push(line);
        }
        c.set_tool(Tool::Select);
        c.apply_reporting(&Command::AddBrush {
            brush: Brush {
                name: "Test".to_owned(),
                uid: 4242,
                kind,
            },
            apply: Vec::new(),
        });
        let brush = c
            .document()
            .brushes()
            .keys()
            .map(|id| id.get())
            .max()
            .unwrap();
        assert!(c.apply_reporting(&Command::SetStyle {
            entities: ids.clone(),
            patch: StylePatch {
                brush: Some(Some(BrushUse::new(brush))),
                ..StylePatch::default()
            },
        }));
        c.selection.items.set_all(ids.clone());
        (c, ids)
    }

    fn scale(c: &AppState, id: EntityId) -> f64 {
        let e = c.document().entity(id).unwrap();
        e.style.line.brush.as_ref().unwrap().scale
    }

    #[test]
    fn a_nib_is_sized_in_millimetres_in_one_undo_step() {
        let (mut c, ids) = brushed(nib(), &[100.0]);
        let t = c.brush_size_target().unwrap();
        assert!((t.size() - 3.0).abs() < 1e-9);
        c.set_brush_size(&t, 6.0);
        assert!((scale(&c, ids[0]) - 2.0).abs() < 1e-9);
        c.undo();
        assert!((scale(&c, ids[0]) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn several_lines_with_one_brush_are_sized_together() {
        let (mut c, ids) = brushed(art(ArtFit::Stretch), &[100.0, 60.0]);
        let t = c.brush_size_target().unwrap();
        assert!((t.size() - 2.0).abs() < 1e-9);
        c.set_brush_size(&t, 5.0);
        for id in ids {
            assert!((scale(&c, id) - 2.5).abs() < 1e-9);
        }
    }

    #[test]
    fn proportional_artwork_is_measured_on_its_path() {
        let (mut c, ids) = brushed(art(ArtFit::Proportional), &[100.0]);
        let t = c.brush_size_target().unwrap();
        assert!((t.size() - 20.0).abs() < 1e-6);
        c.set_brush_size(&t, 10.0);
        assert!((scale(&c, ids[0]) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn proportional_artwork_on_different_lengths_has_no_one_size() {
        let (c, _) = brushed(art(ArtFit::Proportional), &[100.0, 60.0]);
        assert!(c.brush_size_target().is_none());
    }

    #[test]
    fn a_line_without_a_brush_has_no_size() {
        let (mut c, ids) = brushed(nib(), &[100.0]);
        assert!(c.apply_reporting(&Command::SetStyle {
            entities: ids,
            patch: StylePatch {
                brush: Some(None),
                ..StylePatch::default()
            },
        }));
        assert!(c.brush_size_target().is_none());
    }

    #[test]
    fn with_nothing_selected_size_sets_the_current_style() {
        let (mut c, ids) = brushed(nib(), &[100.0]);
        c.selection.items.set_all([]);
        let brush = c
            .document()
            .entity(ids[0])
            .unwrap()
            .style
            .line
            .brush
            .clone();
        c.doc.current_style.line.brush = brush;
        let t = c.brush_size_target().unwrap();
        c.set_brush_size(&t, 1.5);
        let now = c.doc.current_style.line.brush.as_ref().unwrap().scale;
        assert!((now - 0.5).abs() < 1e-9);
        assert!((scale(&c, ids[0]) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn a_size_out_of_range_stops_at_the_limit() {
        let (mut c, ids) = brushed(nib(), &[100.0]);
        let t = c.brush_size_target().unwrap();
        c.set_brush_size(&t, 1e9);
        assert!((scale(&c, ids[0]) - MAX_BRUSH_SCALE).abs() < 1e-9);
    }

    #[test]
    fn dragging_the_handle_out_widens_the_brush() {
        let (mut c, ids) = brushed(nib(), &[100.0]);
        let t = c.brush_size_target().unwrap();
        let h = c.size_handle(&t, t.size(), rect()).unwrap();
        c.brush_size_begin(t, h.knob, rect());
        c.brush_size_drag_to(h.knob, rect());
        let still = c.tools.size_drag.as_ref().unwrap().now;
        assert!((still - 3.0).abs() < 1e-6, "a press alone changes nothing");
        c.brush_size_drag_to(h.knob + h.dir * (2.0 * h.zoom), rect());
        let d = c.tools.size_drag.take().unwrap();
        assert!((d.now - 7.0).abs() < 1e-3);
        assert!(
            (scale(&c, ids[0]) - 1.0).abs() < 1e-9,
            "nothing until release"
        );
        c.set_brush_size(&d.target, d.now);
        assert!((scale(&c, ids[0]) - 7.0 / 3.0).abs() < 1e-3);
    }

    /// Esc while the handle is held drops the drag: the size stays, nothing
    /// is recorded, and the rest of the press does nothing else.
    #[test]
    fn esc_cancels_a_handle_drag() {
        use crate::testutil::Cleared as _;
        let (mut c, ids) = brushed(nib(), &[100.0]);
        c.view.auto_fit = false;
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let mut frame = |c: &mut AppState, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(rect()),
                time: Some(t),
                events,
                ..egui::RawInput::default()
            };
            t += 0.05;
            let settings = crate::settings::Settings::default();
            let mut status = crate::app::Status::default();
            let _ = ctx
                .run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
                .cleared();
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut c, vec![]);
        frame(&mut c, vec![]);
        c.view.camera.center = Vec2::new(50.0, 0.0);
        c.view.camera.pt_per_mm = 4.0;
        frame(&mut c, vec![]);
        let steps = c.doc.sketcher.document().clone();
        let label = c.undo_label().map(str::to_owned);
        let target = c.brush_size_target().unwrap();
        let h = c.size_handle(&target, target.size(), c.view.rect).unwrap();
        let at = |k: f32| h.knob + h.dir * k;
        frame(&mut c, vec![egui::Event::PointerMoved(at(0.0))]);
        frame(&mut c, vec![button(at(0.0), true)]);
        frame(&mut c, vec![egui::Event::PointerMoved(at(40.0))]);
        frame(&mut c, vec![egui::Event::PointerMoved(at(80.0))]);
        assert!(c.tools.size_drag.as_ref().is_some_and(|d| d.now > 10.0));
        frame(
            &mut c,
            vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(c.tools.size_drag.is_none(), "cancelled");
        frame(&mut c, vec![egui::Event::PointerMoved(at(120.0))]);
        frame(&mut c, vec![egui::Event::PointerMoved(at(160.0))]);
        frame(&mut c, vec![button(at(160.0), false)]);
        frame(&mut c, vec![]);
        assert!((scale(&c, ids[0]) - 1.0).abs() < 1e-12, "Size is back");
        assert_eq!(c.undo_label().map(str::to_owned), label, "no undo step");
        assert!(c.doc.sketcher.document() == &steps, "nothing changed");
        assert_eq!(c.selected(), ids, "still selected");
    }
}

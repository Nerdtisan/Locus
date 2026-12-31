// SPDX-License-Identifier: AGPL-3.0-or-later
//! Gradient handles on the canvas (#436, M6 design §6): with one filled
//! region selected, its gradient's ends (start and end of a linear one,
//! centre and radius of a round one), the minor axis of an ellipse, and its
//! stops can be dragged. A drag previews live and is one `SetRegionFill`
//! (one undo step) on release; Esc cancels.
//!
//! Double-click the line to add a stop; drag a stop well away from it to
//! remove it. Shift keeps the end at 15° steps. Colours are edited in the
//! Inspector.

use egui::{Color32, Pos2, Rect, Stroke};
use locus_doc::Command;
use locus_doc::gradient::{Frame as GFrame, Gradient, GradientKind};
use locus_doc::halftone::{Halftone, Tone};
use locus_geom::Vec2;
use locus_region::RegionKey;

use crate::render::Frame;
use crate::state::AppState;
use crate::views::gradient_ui::insert_stop;

/// How near the pointer takes a handle, and how far off the line a dragged
/// stop is removed, screen points.
const GRAB_PT: f32 = 9.0;
const REMOVE_PT: f32 = 48.0;
/// Segments drawn round a conic gradient's circle.
const ARC_STEPS: u32 = 64;

/// What is being dragged.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Part {
    From,
    To,
    /// An ellipse's minor axis.
    Ratio,
    Stop(usize),
}

/// A drag in progress: the region, its gradient when it began, the frame
/// (the region doesn't change during the drag) and the gradient now.
#[derive(Debug, Clone)]
pub(crate) struct GradientDrag {
    key: RegionKey,
    part: Part,
    start: Gradient,
    frame: GFrame,
    now: Gradient,
}

/// Where gradient parameter `t` is on the page: along the line, or round a
/// conic gradient's circle.
fn at(g: &Gradient, f: &GFrame, t: f64) -> Vec2 {
    let d = g.to - g.from;
    f.to_page(match g.kind {
        GradientKind::Conic => g.from + d.rotated(t * std::f64::consts::TAU),
        _ => g.from + d * t,
    })
}

/// The end of an ellipse's minor axis, in the frame.
fn minor(g: &Gradient) -> Option<Vec2> {
    let GradientKind::Elliptical { ratio } = g.kind else {
        return None;
    };
    Some(g.from + (g.to - g.from).perp() * ratio)
}

/// `g` with `part` dragged to page point `w`; `away` when the pointer is far
/// enough off the line to remove a stop, `steps` to turn in 15° steps.
fn dragged(g: &Gradient, f: &GFrame, part: Part, w: Vec2, away: bool, steps: bool) -> Gradient {
    let mut out = g.clone();
    let limit = |p: Vec2| Vec2::new(p.x.clamp(-100.0, 100.0), p.y.clamp(-100.0, 100.0));
    let p = limit(f.to_frame(w));
    match part {
        Part::From => {
            // A round gradient moves as a whole by its centre.
            if matches!(g.kind, GradientKind::Linear) {
                out.from = p;
            } else {
                out.from = p;
                out.to = limit(p + (g.to - g.from));
            }
        }
        Part::To => {
            out.to = p;
            if steps {
                // Measured on the page, where the angle is seen.
                let (a, b) = (f.to_page(g.from), w);
                let d = b - a;
                let step = std::f64::consts::PI / 12.0;
                let ang = (d.y.atan2(d.x) / step).round() * step;
                out.to = limit(f.to_frame(a + Vec2::from_angle(ang) * d.length()));
            }
        }
        Part::Ratio => {
            let axis = g.to - g.from;
            let len2 = axis.length_sq();
            if len2 > 0.0 {
                let r = (p - g.from).dot(axis.perp()).abs() / len2;
                out.kind = GradientKind::Elliptical {
                    ratio: r.clamp(0.01, 1.0),
                };
            }
        }
        Part::Stop(i) => {
            if away && out.stops.len() > 2 {
                out.stops.remove(i.min(out.stops.len() - 1));
            } else if let Some(s) = out.stops.get_mut(i) {
                // A round gradient's parameter is its distance; a stop
                // dragged there follows the pointer along the line instead.
                let mut line = g.clone();
                if !matches!(g.kind, GradientKind::Conic) {
                    line.kind = GradientKind::Linear;
                }
                s.pos = line.param(p).clamp(0.0, 1.0);
                out.stops.sort_by(|a, b| a.pos.total_cmp(&b.pos));
            }
        }
    }
    // Ends on top of each other are no gradient: keep the last good one.
    if out.validate().is_ok() {
        out
    } else {
        g.clone()
    }
}

impl AppState {
    /// The selected region whose gradient has handles: exactly one region,
    /// with Select, while fills are shown.
    fn gradient_target(&self) -> Option<(RegionKey, Gradient, GFrame)> {
        if !self.view.display.fills
            || self.selection.regions.combine.is_some()
            || self.modify().is_some()
            || self.tool() != crate::tools::Tool::Select
        {
            return None;
        }
        let mut picked = self.selection.regions.selected.iter();
        let key = picked.next().filter(|_| picked.next().is_none())?;
        let r = self.region(key)?;
        let (g, frame) = match self.region_gradient(r) {
            Some((g, frame, _)) => (g, frame),
            None => self.halftone_fade(r)?,
        };
        Some((key.clone(), g, frame))
    }

    /// A halftone's fade as a two-stop gradient, so the same handles move it
    /// (#1043). None for an even tone.
    fn halftone_fade(&self, r: &locus_region::Region) -> Option<(Gradient, GFrame)> {
        let fill = self.resolved_fill(&r.key)?;
        let colour = fill.painted()?;
        let h = fill.halftone.as_deref()?;
        let mut g = Gradient::linear_from(colour);
        g.kind = match h.tone {
            Tone::Even => return None,
            Tone::Linear => GradientKind::Linear,
            Tone::Radial => GradientKind::Radial,
        };
        (g.from, g.to) = (h.from, h.to);
        let shape = self.piece_shape(&r.key).unwrap_or(r);
        let frame = locus_doc::gradient::region_frame_at(shape, h.frame_angle, h.frame_flip)?;
        Some((g, frame))
    }

    /// The halftones being dragged, by a handle or a box of the Inspector:
    /// the preview the canvas draws.
    pub(crate) fn halftone_preview_now(&self, ctx: &egui::Context) -> Vec<(RegionKey, Halftone)> {
        if let Some(d) = &self.tools.gradient_drag {
            let Some(mut h) = self.resolved_fill(&d.key).and_then(|f| f.halftone) else {
                return Vec::new();
            };
            (h.from, h.to) = (d.now.from, d.now.to);
            return vec![(d.key.clone(), *h)];
        }
        self.tools
            .halftone_live
            .as_ref()
            // Dropped if the Inspector stopped being drawn mid-drag.
            .filter(|l| crate::dialog::pass_nr(ctx) <= l.pass + 1)
            .map(|l| l.pieces.clone())
            .unwrap_or_default()
    }

    /// The gradient being dragged on region `key`, if any: the preview.
    pub(crate) fn gradient_preview(&self, key: &RegionKey) -> Option<&Gradient> {
        self.tools
            .gradient_drag
            .as_ref()
            .filter(|d| d.key == *key)
            .map(|d| &d.now)
    }

    /// The handle at screen point `p`. Ends come before the stops on them.
    fn gradient_part(&self, g: &Gradient, f: &GFrame, p: Pos2, rect: Rect) -> Option<Part> {
        let near = |w: Vec2, r: f32| self.view.camera.to_screen(w, rect).distance(p) <= r;
        for (i, s) in g.stops.iter().enumerate() {
            // A stop away from the ends is the only thing there.
            let inside = s.pos > 0.0 && s.pos < 1.0;
            if inside && near(at(g, f, s.pos), GRAB_PT) {
                return Some(Part::Stop(i));
            }
        }
        if minor(g).is_some_and(|m| near(f.to_page(m), GRAB_PT)) {
            return Some(Part::Ratio);
        }
        if near(f.to_page(g.to), GRAB_PT) {
            return Some(Part::To);
        }
        near(f.to_page(g.from), GRAB_PT).then_some(Part::From)
    }

    /// Commit `g` to region `key`, keeping the rest of its fill.
    fn set_gradient(&mut self, key: &RegionKey, g: Gradient) -> bool {
        let Some(mut fill) = self.resolved_fill(key) else {
            return false;
        };
        match fill.halftone.as_deref_mut() {
            Some(h) => (h.from, h.to) = (g.from, g.to),
            None => fill.gradient = Some(Box::new(g)),
        }
        self.apply_reporting(&Command::SetRegionFill {
            regions: vec![key.clone()],
            fill: Some(fill),
        })
    }

    /// Pointer input on the handles, with Select. Returns true when the
    /// pointer was used here.
    pub(crate) fn gradient_pointer(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        rect: Rect,
    ) -> bool {
        if self.tools.gradient_drag.is_some() {
            self.gradient_drag_frame(ui, rect);
            return true;
        }
        let Some((key, g, frame)) = self.gradient_target() else {
            return false;
        };
        // Taken on the press, before Select starts a drag of its own.
        let press = ui
            .input(|i| i.pointer.primary_pressed())
            .then(|| ui.input(|i| i.pointer.press_origin()))
            .flatten()
            .filter(|_| resp.hovered());
        if let Some(part) = press.and_then(|p| self.gradient_part(&g, &frame, p, rect)) {
            self.tools.gradient_drag = Some(GradientDrag {
                key,
                part,
                start: g.clone(),
                frame,
                now: g,
            });
            return true;
        }
        let Some(p) = resp.hover_pos() else {
            return false;
        };
        if self.gradient_part(&g, &frame, p, rect).is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            return false;
        }
        if resp.double_clicked_by(egui::PointerButton::Primary)
            && let Some(t) = self.on_gradient_line(&g, &frame, p, rect)
        {
            let mut next = g;
            let halftone = self
                .resolved_fill(&key)
                .is_some_and(|f| f.halftone.is_some());
            if !halftone && insert_stop(&mut next, t) {
                self.set_gradient(&key, next);
            }
            return true;
        }
        false
    }

    /// The parameter of the point on the gradient's line under `p`.
    fn on_gradient_line(&self, g: &Gradient, f: &GFrame, p: Pos2, rect: Rect) -> Option<f64> {
        (0..=ARC_STEPS * 4)
            .map(|i| f64::from(i) / f64::from(ARC_STEPS * 4))
            .map(|t| (t, self.view.camera.to_screen(at(g, f, t), rect).distance(p)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .filter(|(_, d)| *d <= GRAB_PT)
            .map(|(t, _)| t)
    }

    fn gradient_drag_frame(&mut self, ui: &egui::Ui, rect: Rect) {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.tools.gradient_drag = None;
            return;
        }
        if let Some(p) = ui.input(|i| i.pointer.latest_pos())
            && let Some(d) = &self.tools.gradient_drag
        {
            let (key, part) = (d.key.clone(), d.part);
            let steps = ui.input(|i| i.modifiers.shift);
            let now = self.gradient_dragged_to(p, rect, steps);
            if let (Some(now), Some(d)) = (now, self.tools.gradient_drag.as_mut()) {
                debug_assert!(d.key == key && d.part == part);
                d.now = now;
            }
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            self.gradient_release();
        }
    }

    /// The dragged gradient with the pointer at `p`.
    fn gradient_dragged_to(&self, p: Pos2, rect: Rect, steps: bool) -> Option<Gradient> {
        let d = self.tools.gradient_drag.as_ref()?;
        let cam = &self.view.camera;
        let w = cam.to_world(p, rect);
        let away = (0..=ARC_STEPS)
            .map(|i| f64::from(i) / f64::from(ARC_STEPS))
            .map(|t| cam.to_screen(at(&d.start, &d.frame, t), rect).distance(p))
            .fold(f32::MAX, f32::min)
            > REMOVE_PT;
        Some(dragged(&d.start, &d.frame, d.part, w, away, steps))
    }

    /// The drag ended: one undo step, if it changed anything.
    fn gradient_release(&mut self) {
        if let Some(d) = self.tools.gradient_drag.take()
            && d.now != d.start
        {
            self.set_gradient(&d.key, d.now);
        }
    }

    /// The handles, over everything else.
    pub(crate) fn draw_gradient_handles(&self, frame: &Frame<'_>) {
        let Some((key, g, f)) = self.gradient_target() else {
            return;
        };
        let g = self.gradient_preview(&key).cloned().unwrap_or(g);
        let s = |w: Vec2| frame.view.to_screen(w, frame.rect);
        let p = frame.painter;
        // Dark under light, so it reads on any fill.
        let line = |pts: Vec<Pos2>| {
            p.add(egui::Shape::line(
                pts.clone(),
                Stroke::new(3.0, Color32::from_black_alpha(120)),
            ));
            p.add(egui::Shape::line(pts, Stroke::new(1.25, Color32::WHITE)));
        };
        let steps = if matches!(g.kind, GradientKind::Conic) {
            ARC_STEPS
        } else {
            1
        };
        line(
            (0..=steps)
                .map(|i| s(at(&g, &f, f64::from(i) / f64::from(steps))))
                .collect(),
        );
        let (from, to) = (s(f.to_page(g.from)), s(f.to_page(g.to)));
        if matches!(g.kind, GradientKind::Conic) {
            line(vec![from, to]);
        }
        let ring = |at: Pos2, r: f32, fill: Color32| {
            p.circle(at, r, fill, Stroke::new(1.5, Color32::WHITE));
            p.circle_stroke(
                at,
                r + 1.25,
                Stroke::new(1.0, Color32::from_black_alpha(160)),
            );
        };
        if let Some(m) = minor(&g) {
            let m = s(f.to_page(m));
            line(vec![from, m]);
            ring(m, 4.5, frame.pal.selected);
        }
        let colour = |c: [u8; 3]| Color32::from_rgb(c[0], c[1], c[2]);
        let end =
            |i: Option<&locus_doc::gradient::Stop>| i.map_or(Color32::GRAY, |s| colour(s.colour));
        ring(from, 6.0, end(g.stops.first()));
        ring(to, 6.0, end(g.stops.last()));
        for st in g.stops.iter().filter(|s| s.pos > 0.0 && s.pos < 1.0) {
            let c = s(at(&g, &f, st.pos));
            let r = Rect::from_center_size(c, egui::vec2(9.0, 9.0));
            p.rect_filled(r, 1.0, colour(st.colour));
            p.rect_stroke(
                r,
                1.0,
                Stroke::new(1.5, Color32::WHITE),
                egui::StrokeKind::Outside,
            );
            p.rect_stroke(
                r.expand(1.5),
                1.0,
                Stroke::new(1.0, Color32::from_black_alpha(160)),
                egui::StrokeKind::Outside,
            );
        }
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
    use locus_doc::region_fill::RegionFill;

    /// A 40 × 20 rectangle filled with a black-to-white gradient, selected.
    fn ready() -> (AppState, RegionKey) {
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::ZERO, Vec2::new(40.0, 20.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        let key = c.regions()[0].key.clone();
        let mut fill = RegionFill::colour([0, 0, 0]);
        fill.gradient = Some(Box::new(Gradient::linear_from([0, 0, 0])));
        assert!(c.apply_reporting(&Command::SetRegionFill {
            regions: vec![key.clone()],
            fill: Some(fill),
        }));
        c.selection.regions.selected.insert(key.clone());
        c.view.display.fills = true;
        (c, key)
    }

    fn gradient(c: &AppState, key: &RegionKey) -> Gradient {
        *c.resolved_fill(key).unwrap().gradient.unwrap()
    }

    /// Begin dragging `part`, drag to world `w`, and release.
    fn drag(c: &mut AppState, key: &RegionKey, part: Part, w: Vec2) {
        let (_, start, frame) = c.gradient_target().unwrap();
        c.tools.gradient_drag = Some(GradientDrag {
            key: key.clone(),
            part,
            now: dragged(&start, &frame, part, w, false, false),
            start,
            frame,
        });
        assert!(c.gradient_preview(key).is_some());
        c.gradient_release();
    }

    /// Dragging each handle is one undo step and lands where dropped.
    #[test]
    fn handles_set_the_gradient() {
        let (mut c, key) = ready();
        drag(&mut c, &key, Part::To, Vec2::new(40.0, 20.0));
        assert!(gradient(&c, &key).to.distance(Vec2::new(1.0, 1.0)) < 1e-9);
        assert_eq!(c.undo_label(), Some("Fill region"));
        c.undo();
        assert_eq!(gradient(&c, &key), Gradient::linear_from([0, 0, 0]));
        drag(&mut c, &key, Part::From, Vec2::new(10.0, 10.0));
        let g = gradient(&c, &key);
        assert!(g.from.distance(Vec2::new(0.25, 0.5)) < 1e-9);
        assert_eq!(g.to, Vec2::new(1.0, 0.5), "a linear end moves alone");
        // Dropped on the other end: refused, nothing changes.
        drag(&mut c, &key, Part::From, Vec2::new(40.0, 10.0));
        assert_eq!(gradient(&c, &key), g);
    }

    #[test]
    fn round_gradients_move_by_their_centre_and_ellipses_by_both_axes() {
        let (c, key) = ready();
        let (_, mut g, f) = c.gradient_target().unwrap();
        g.kind = GradientKind::Elliptical { ratio: 0.5 };
        g.from = Vec2::new(0.5, 0.5);
        g.to = Vec2::new(0.75, 0.5);
        let m = dragged(&g, &f, Part::From, Vec2::new(10.0, 10.0), false, false);
        assert!((m.to - m.from).distance(g.to - g.from) < 1e-12, "{m:?}");
        // The minor end at a quarter of the frame's height up.
        let at = f.to_page(minor(&g).unwrap());
        let same = dragged(&g, &f, Part::Ratio, at, false, false);
        assert_eq!(same, g, "dropped where it was");
        let w = f.to_page(Vec2::new(0.5, 0.75));
        let r = dragged(&g, &f, Part::Ratio, w, false, false);
        assert_eq!(r.kind, GradientKind::Elliptical { ratio: 1.0 });
        let _ = key;
    }

    /// Stops slide along the line, pass one another in order, and go when
    /// dragged away, but never below two.
    #[test]
    fn stops_slide_and_go() {
        let (c, _) = ready();
        let (_, mut g, f) = c.gradient_target().unwrap();
        assert!(insert_stop(&mut g, 0.5));
        let slid = dragged(&g, &f, Part::Stop(1), Vec2::new(8.0, 3.0), false, false);
        assert!((slid.stops[1].pos - 0.2).abs() < 1e-9);
        let gone = dragged(&g, &f, Part::Stop(1), Vec2::new(8.0, 300.0), true, false);
        assert_eq!(gone.stops.len(), 2);
        let kept = dragged(&gone, &f, Part::Stop(1), Vec2::new(8.0, 300.0), true, false);
        assert_eq!(kept.stops.len(), 2);
        // Round a conic circle, a stop follows the angle.
        g.kind = GradientKind::Conic;
        g.from = Vec2::new(0.5, 0.5);
        g.to = Vec2::new(1.0, 0.5);
        let w = at(&g, &f, 0.25);
        let turned = dragged(&g, &f, Part::Stop(1), w, false, false);
        assert!((turned.stops[1].pos - 0.25).abs() < 1e-9);
    }

    /// Only one selected region, with Select and fills shown, has handles.
    #[test]
    fn handles_show_for_one_filled_region() {
        let (mut c, key) = ready();
        assert!(c.gradient_target().is_some());
        c.view.display.fills = false;
        assert!(c.gradient_target().is_none());
        c.view.display.fills = true;
        c.set_tool(Tool::Line);
        assert!(c.gradient_target().is_none());
        c.set_tool(Tool::Select);
        c.selection.regions.selected.clear();
        assert!(c.gradient_target().is_none());
        c.selection.regions.selected.insert(key);
        assert!(c.gradient_target().is_some());
    }

    /// In real egui frames: press on the end handle, drag and release moves
    /// the gradient and nothing else.
    #[test]
    fn dragging_the_end_on_the_canvas() {
        use egui::{Event, PointerButton as B, RawInput, pos2, vec2};
        let (mut c, key) = ready();
        c.view.camera.center = Vec2::new(20.0, 10.0);
        c.view.camera.pt_per_mm = 8.0;
        let ctx = egui::Context::default();
        let settings = crate::settings::Settings::default();
        let mut t = 0.0;
        let mut frame = |c: &mut AppState, events: Vec<Event>| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 700.0))),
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
        c.view.camera.center = Vec2::new(20.0, 10.0);
        c.view.camera.pt_per_mm = 8.0;
        c.view.display.fills = true;
        frame(&mut c, Vec::new());
        c.selection.regions.selected.insert(key.clone());
        let before: Vec<_> = c
            .document()
            .entities()
            .iter()
            .map(|(_, e)| e.clone())
            .collect();
        let (from, to) = (
            c.view.camera.to_screen(Vec2::new(40.0, 10.0), c.view.rect),
            c.view.camera.to_screen(Vec2::new(30.0, 15.0), c.view.rect),
        );
        let btn = |pos, pressed| Event::PointerButton {
            pos,
            button: B::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut c, vec![Event::PointerMoved(from)]);
        frame(&mut c, vec![btn(from, true)]);
        assert!(c.tools.gradient_drag.is_some(), "{:?}", c.doc.notice);
        frame(&mut c, vec![Event::PointerMoved(to)]);
        frame(&mut c, vec![btn(to, false)]);
        let g = gradient(&c, &key);
        assert!(g.to.distance(Vec2::new(0.75, 0.75)) < 1e-3, "{g:?}");
        let after: Vec<_> = c
            .document()
            .entities()
            .iter()
            .map(|(_, e)| e.clone())
            .collect();
        assert_eq!(before, after, "the sketch didn't move");
        assert!(
            c.selection.regions.selected.contains(&key),
            "still selected"
        );
    }

    /// #1055: through a drag of a fade handle, of the outline or of the
    /// shape, slow dots are made once at most, on release; quick ones on
    /// every step.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn slow_dots_wait_for_the_release_of_any_drag() {
        use super::super::halftone_draw::test_hooks::{MADE, SLOW_MS};
        use crate::testutil::Cleared as _;
        use locus_doc::{Command, Document, Editor, Geom};

        let mut ed = Editor::new(Document::new());
        let mut add = |geom: Geom| {
            ed.apply(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                style: Default::default(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let pos = Vec2::ZERO;
        let center = add(Geom::Point { pos });
        let circle = add(Geom::Circle {
            center,
            radius: 20.0,
        });
        let mut c = AppState::default();
        c.load(ed.document().clone());
        let key = c.regions()[0].key.clone();
        assert!(c.apply_reporting(&Command::SetRegionFill {
            regions: vec![key.clone()],
            fill: Some(locus_doc::region_fill::RegionFill {
                halftone: Some(Box::default()),
                ..locus_doc::region_fill::RegionFill::colour([0, 0, 0])
            }),
        }));
        let ctx = egui::Context::default();
        let button = |pressed: bool| {
            let at = egui::pos2(5.0, 5.0);
            let input = egui::RawInput {
                events: vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::default(),
                    },
                ],
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |_| {}).cleared();
        };
        let mut far = 0.0_f64;
        for slow in [false, true] {
            SLOW_MS.set(if slow { -1.0 } else { f64::MAX });
            for drag in ["handle", "outline", "shape"] {
                c.halftones(&ctx);
                button(true);
                let before = MADE.get();
                for _ in 0..3 {
                    far += 1.0;
                    match drag {
                        "handle" => {
                            let r = &c.regions()[0];
                            let frame =
                                locus_doc::gradient::region_frame_at(r, 0.0, false).unwrap();
                            let start = Gradient::linear_from([0, 0, 0]);
                            let mut now = start.clone();
                            now.to = Vec2::new(1.0 + far / 100.0, 0.5);
                            c.tools.gradient_drag = Some(GradientDrag {
                                key: key.clone(),
                                part: Part::To,
                                start,
                                frame,
                                now,
                            });
                        }
                        "outline" => assert!(c.apply_reporting(&Command::ModifyEntity {
                            id: circle,
                            geom: Geom::Circle {
                                center,
                                radius: 20.0 + far,
                            },
                        })),
                        _ => assert!(c.apply_reporting(&Command::ModifyEntity {
                            id: center,
                            geom: Geom::Point {
                                pos: Vec2::new(far, 0.0),
                            },
                        })),
                    }
                    let shown = c.halftones(&ctx);
                    assert_eq!(shown.by_key.values().all(|s| s.held), slow, "{drag}");
                }
                c.tools.gradient_drag = None;
                button(false);
                let shown = c.halftones(&ctx);
                assert!(shown.by_key.values().all(|s| !s.held), "{drag}");
                let made = MADE.get() - before;
                match (slow, drag) {
                    // A drag that ends with the drawing and the preview as
                    // they were (Esc, or a handle let go of without a
                    // change) shows the dots kept and makes none.
                    (true, "handle") => assert_eq!(made, 0, "{drag}"),
                    (true, _) => assert_eq!(made, 1, "{drag}"),
                    (false, _) => assert!(made >= 3, "{drag}: {made}"),
                }
            }
        }
        SLOW_MS.set(f64::MAX);
    }

    /// #1055: from press to release the Inspector says the same, in the same
    /// places, with holes counted and with a halftone left out; after the
    /// release it says what is true then.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn the_inspector_stands_still_through_a_drag() {
        use super::super::halftone_draw::test_hooks::SLOW_MS;
        use crate::testutil::Cleared as _;
        use locus_doc::{Command, CutParams, Document, Editor, Geom, Operation};

        let mut ed = Editor::new(Document::new());
        let layer = ed
            .apply(&Command::AddLayer {
                name: "Cut".to_owned(),
                colour: [255, 0, 0],
                operation: Operation::Cut(CutParams::default()),
            })
            .unwrap()
            .layers[0];
        let mut add = |geom: Geom| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let center = add(Geom::Point { pos: Vec2::ZERO });
        let circle = add(Geom::Circle {
            center,
            radius: 100.0,
        });
        let mut c = AppState::default();
        c.load(ed.document().clone());
        let key = c.regions()[0].key.clone();
        c.selection.regions.selected.insert(key.clone());
        let ctx = egui::Context::default();
        let mut settings = crate::settings::Settings::default();
        let at = egui::pos2(2.0, 2.0);
        let colours = std::cell::RefCell::new(Vec::new());
        let mut frame = |c: &mut AppState, pressed: Option<bool>| {
            let events = pressed.map_or_else(Vec::new, |pressed| {
                vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::default(),
                    },
                ]
            });
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(300.0, 3000.0),
                )),
                events,
                ..Default::default()
            };
            let out = ctx
                .run_ui(input, |ui| c.region_style_ui(ui, &mut settings))
                .cleared();
            *colours.borrow_mut() = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => {
                        let format = &t.galley.job.sections.first()?.format;
                        Some((t.galley.text().to_owned(), format.color))
                    }
                    _ => None,
                })
                .collect();
            out.shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => {
                        // The area of the region does change with it.
                        let text = t.galley.text();
                        (!text.contains("area")).then(|| (text.to_owned(), t.pos.y))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let mut radius = 100.0;
        // The colour of the line holding `told`, as last laid out.
        let colour = |told: &str| {
            let colours = colours.borrow();
            colours.iter().find(|c| c.0.contains(told)).map(|c| c.1)
        };
        for (cut_holes, spacing, told) in [
            (true, 5.0, "to cut."),
            (true, 0.3, "Halftone left out"),
            // What an engraver makes of the dots (#1043).
            (false, 5.0, "to engrave."),
        ] {
            if !cut_holes {
                assert!(c.apply_reporting(&Command::SetLayerProps {
                    id: layer,
                    props: locus_doc::LayerProps {
                        operation: Some(Operation::Engrave(Default::default())),
                        ..Default::default()
                    },
                }));
            }
            assert!(c.apply_reporting(&Command::SetRegionFill {
                regions: vec![key.clone()],
                fill: Some(locus_doc::region_fill::RegionFill {
                    halftone: Some(Box::new(Halftone {
                        spacing,
                        largest: spacing * 0.6,
                        smallest: spacing * 0.2,
                        cut_holes,
                        ..Halftone::default()
                    })),
                    ..locus_doc::region_fill::RegionFill::colour([0, 0, 0])
                }),
            }));
            SLOW_MS.set(-1.0);
            frame(&mut c, None);
            let before = frame(&mut c, None);
            assert!(before.iter().any(|t| t.0.contains(told)), "{before:?}");
            let plain = colour(told);
            frame(&mut c, Some(true));
            for _ in 0..3 {
                radius += 5.0;
                assert!(c.apply_reporting(&Command::ModifyEntity {
                    id: circle,
                    geom: Geom::Circle { center, radius },
                }));
                assert_eq!(frame(&mut c, None), before);
            }
            // The counts of what a pen or an engraver does are greyed.
            if !cut_holes {
                assert_ne!(colour(told), plain);
            }
            frame(&mut c, Some(false));
            let after = frame(&mut c, None);
            assert_ne!(after, before, "{spacing}");
            assert!(after.iter().any(|t| t.0.contains(told)), "{after:?}");
        }
        SLOW_MS.set(f64::MAX);
    }

    /// #1043: an Engrave region over the limit says so in the Inspector.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn the_inspector_warns_of_dots_over_the_engrave_limit() {
        use super::super::halftone_draw::test_hooks::{MANY_CUT, MARK_LIMIT};
        use crate::testutil::Cleared as _;
        use locus_doc::{Command, Document, Editor, Geom, Operation};

        let mut ed = Editor::new(Document::new());
        let layer = ed
            .apply(&Command::AddLayer {
                name: "Engrave".to_owned(),
                colour: [255, 0, 0],
                operation: Operation::Engrave(Default::default()),
            })
            .unwrap()
            .layers[0];
        let mut add = |geom: Geom| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let center = add(Geom::Point { pos: Vec2::ZERO });
        add(Geom::Circle {
            center,
            radius: 20.0,
        });
        let mut c = AppState::default();
        c.load(ed.document().clone());
        let key = c.regions()[0].key.clone();
        c.selection.regions.selected.insert(key.clone());
        assert!(c.apply_reporting(&Command::SetRegionFill {
            regions: vec![key],
            fill: Some(locus_doc::region_fill::RegionFill {
                halftone: Some(Box::new(Halftone::default())),
                ..locus_doc::region_fill::RegionFill::colour([0, 0, 0])
            }),
        }));
        let ctx = egui::Context::default();
        let mut settings = crate::settings::Settings::default();
        let mut said = |c: &mut AppState, words: &str| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(300.0, 3000.0),
                )),
                ..Default::default()
            };
            let out = ctx
                .run_ui(input, |ui| c.region_style_ui(ui, &mut settings))
                .cleared();
            out.shapes.iter().any(|s| match &s.shape {
                egui::Shape::Text(t) => t.galley.text().contains(words),
                _ => false,
            })
        };
        let (over, many) = ("too many hatch lines", "Too many cut dots to check here.");
        said(&mut c, over);
        assert!(!said(&mut c, over));
        assert!(!said(&mut c, many));
        // With many cut dots, one line says they weren't checked.
        MANY_CUT.set(Some(0));
        ctx.data_mut(|d| d.clear());
        said(&mut c, many);
        assert!(said(&mut c, many));
        assert!(said(&mut c, "to engrave."));
        MARK_LIMIT.set(Some(3));
        // The counts are kept until something changes.
        ctx.data_mut(|d| d.clear());
        said(&mut c, over);
        // Still said, from the rough estimate.
        assert!(said(&mut c, over));
        // Dots left out aren't also said to be unchecked.
        assert!(!said(&mut c, many));
        MANY_CUT.set(None);
        MARK_LIMIT.set(None);
    }

    /// With one region left out over the limit and one engraved, the line
    /// about unchecked dots is for the engraved one only.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn unchecked_dots_are_only_those_still_marked() {
        use super::super::halftone_draw::test_hooks::{MANY_CUT, MARK_LIMIT};
        use locus_doc::{Command, Document, Editor, Geom, Operation};

        let mut ed = Editor::new(Document::new());
        let layer = ed
            .apply(&Command::AddLayer {
                name: "Engrave".to_owned(),
                colour: [255, 0, 0],
                operation: Operation::Engrave(Default::default()),
            })
            .unwrap()
            .layers[0];
        let mut add = |geom: Geom| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        for (x, radius) in [(0.0, 4.0), (100.0, 30.0)] {
            let center = add(Geom::Point {
                pos: Vec2::new(x, 0.0),
            });
            add(Geom::Circle { center, radius });
        }
        let mut c = AppState::default();
        c.load(ed.document().clone());
        let keys: Vec<_> = c.regions().iter().map(|r| r.key.clone()).collect();
        assert_eq!(keys.len(), 2);
        c.selection.regions.selected.extend(keys.iter().cloned());
        assert!(c.apply_reporting(&Command::SetRegionFill {
            regions: keys.clone(),
            fill: Some(locus_doc::region_fill::RegionFill {
                halftone: Some(Box::new(Halftone::default())),
                ..locus_doc::region_fill::RegionFill::colour([0, 0, 0])
            }),
        }));
        MANY_CUT.set(Some(0));
        // Room for the small circle's lines, not the big one's.
        MARK_LIMIT.set(Some(1000));
        let ctx = egui::Context::default();
        let counts = |keys: &[_]| c.mark_counts(&ctx, keys, None).0.unwrap();
        let each: Vec<_> = keys
            .iter()
            .map(|k| counts(std::slice::from_ref(k)))
            .collect();
        let left_out: Vec<_> = each.iter().filter(|m| m.over_engrave).collect();
        assert_eq!(left_out.len(), 1, "{each:?}");
        assert_eq!(left_out[0].unchecked, None);
        assert_eq!(left_out[0].said(), Vec::<String>::new());
        let both = counts(&keys);
        assert!(both.over_engrave && both.engraved[0] > 0, "{both:?}");
        assert!(
            both.said()
                .iter()
                .any(|l| l.starts_with("Too many cut dots")),
            "{both:?}"
        );
        MANY_CUT.set(None);
        MARK_LIMIT.set(None);
    }
}

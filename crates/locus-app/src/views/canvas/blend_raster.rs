// SPDX-License-Identifier: AGPL-3.0-or-later
//! Layer blending on the canvas (#459, #565): the **Raster preview**. egui's
//! painter has no blend modes, so while a visible Draw layer is blended or
//! see-through, the fills (and the strokes, while Stroke width is on) are
//! drawn in software into one picture, by the very code that writes a PNG
//! ([`locus_export::png::view`]), and shown in place of the plain fills.
//!
//! The picture belongs to one view: while panning or zooming the last one is
//! moved along, and a new one is drawn when the view has settled. It is kept
//! within [`MAX_PIXELS`]. If it can't be drawn, the plain fills show instead.

use crate::settings::{BlendRenderer, Settings};
use crate::state::AppState;
use crate::view::View;
use egui::{Color32, Painter, Rect, TextureHandle, pos2, vec2};
use locus_export::ExportModel;
use locus_geom::Vec2;

/// Most pixels the picture has; a larger canvas gets a coarser one.
const MAX_PIXELS: f64 = 4_000_000.0;
/// How long the view has to be still before it is drawn again, seconds.
const SETTLE: f64 = 0.12;

/// What the picture was made of.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Of {
    stamp: u64,
    pub(super) strokes: bool,
}

/// The picture on screen, and what it needs to be made again.
#[derive(Clone, Default)]
pub(crate) struct BlendRaster {
    /// The picture, what it was made of, and the part of the page it shows
    /// (bottom left and top right).
    shown: Option<(TextureHandle, Of, Vec2, Vec2)>,
    /// The view it was made for, and the canvas size and scale.
    view: Option<(View, egui::Vec2, f32)>,
    /// The view last frame, and when it last changed.
    last: Option<(View, f64)>,
    /// The drawing to rasterise, for one state of the document.
    model: Option<(u64, ExportModel)>,
    /// How many pictures were made (for tests).
    made: u64,
    /// GPU blending (#565), when it is chosen and can draw this canvas.
    pub(crate) gpu: super::blend_gpu::GpuBlend,
}

impl std::fmt::Debug for BlendRaster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlendRaster")
            .field("shown", &self.shown.is_some())
            .finish_non_exhaustive()
    }
}

/// The size of the picture of a canvas of `size` points at `ppp` pixels a
/// point: within [`MAX_PIXELS`].
fn picture_size(size: egui::Vec2, ppp: f32) -> Option<(u32, u32)> {
    let (w, h) = (
        f64::from(size.x) * f64::from(ppp),
        f64::from(size.y) * f64::from(ppp),
    );
    if !(w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0) {
        return None;
    }
    let k = (MAX_PIXELS / (w * h)).sqrt().min(1.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let px = |v: f64| (v * k).round().clamp(1.0, 16_384.0) as u32;
    Some((px(w), px(h)))
}

impl AppState {
    /// Does any visible layer need blending?
    fn blending_layers(&self) -> bool {
        self.doc.sketcher.document().layers().values().any(|l| {
            l.visible
                && matches!(l.operation, locus_doc::Operation::Draw)
                && (!l.blend.is_normal() || l.opacity < 1.0)
        })
    }

    /// Bring the picture up to date for this frame, or drop it when there is
    /// nothing to blend.
    pub(crate) fn refresh_blend(&mut self, ctx: &egui::Context, rect: Rect, settings: &Settings) {
        let wanted = settings.display.fills
            && !self.tools.dragging
            // The picture doesn't have a handle's live gradient.
            && self.tools.gradient_drag.is_none()
            && self.blending_layers();
        if !wanted {
            self.view.blend.shown = None;
            self.view.blend.model = None;
            self.view.blend.gpu.idle();
            return;
        }
        let now = ctx.input(|i| i.time);
        let cam = self.view.camera;
        let ppp = ctx.pixels_per_point();
        let of = Of {
            stamp: self.doc.scene_stamp,
            strokes: self.view.stroke_on,
        };
        if settings.blending() == BlendRenderer::Gpu {
            if self.gpu_frame(ctx, rect, ppp, of, now) {
                self.view.blend.shown = None;
                return;
            }
        } else {
            // Its last frame would otherwise stay drawn, frozen at the view
            // it was made for, over the Raster picture (#565).
            self.view.blend.gpu.idle();
        }
        if let Some(n) = self.view.blend.gpu.take_notice() {
            self.doc.notice = Some(n);
        }
        let moved = match self.view.blend.last {
            Some((v, at)) if v == cam => at,
            _ => now,
        };
        self.view.blend.last = Some((cam, moved));
        let here = (cam, rect.size(), ppp);
        let same = self
            .view
            .blend
            .shown
            .as_ref()
            .is_some_and(|(_, o, ..)| *o == of);
        if same && self.view.blend.view == Some(here) {
            return;
        }
        if same && now - moved < SETTLE {
            // Still moving: the last picture goes along.
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(SETTLE));
            return;
        }
        self.view.blend.shown = self.picture(ctx, rect, ppp, of);
        self.view.blend.view = Some(here);
    }

    /// The drawing to blend, for this state of the document.
    fn blend_model(&mut self, stamp: u64) {
        if self
            .view
            .blend
            .model
            .as_ref()
            .is_none_or(|(s, _)| *s != stamp)
        {
            let sk = &self.doc.sketcher;
            let m = locus_export::pipeline::collect_visible(
                sk.document(),
                sk.regions(),
                sk.region_fills(),
                sk.knocked_out(),
            );
            self.view.blend.model = Some((stamp, m));
        }
    }

    /// Readies the GPU's drawing for this frame; `false` if it can't draw
    /// it and the Raster preview should.
    fn gpu_frame(&mut self, ctx: &egui::Context, rect: Rect, ppp: f32, of: Of, now: f64) -> bool {
        self.blend_model(of.stamp);
        let Some((_, model)) = self.view.blend.model.as_ref() else {
            return false;
        };
        let cam = self.view.camera;
        let gpu = &mut self.view.blend.gpu;
        if !gpu.ready(model, of, &cam, rect, ppp, now) {
            return false;
        }
        if gpu.moving() {
            // Time the next frame back to back (the slow-frame watch).
            ctx.request_repaint();
        }
        true
    }

    fn picture(
        &mut self,
        ctx: &egui::Context,
        rect: Rect,
        ppp: f32,
        of: Of,
    ) -> Option<(TextureHandle, Of, Vec2, Vec2)> {
        self.blend_model(of.stamp);
        let (_, model) = self.view.blend.model.as_ref()?;
        let cam = self.view.camera;
        let (lo, hi) = (
            cam.to_world(rect.left_bottom(), rect),
            cam.to_world(rect.right_top(), rect),
        );
        let (w, h) = picture_size(rect.size(), ppp)?;
        let data = locus_export::png::view(model, lo, hi, (w, h), of.strokes)?;
        let size = [w as usize, h as usize];
        let img = egui::ColorImage::from_rgba_premultiplied(size, &data);
        let tex = match self.view.blend.shown.take() {
            Some((mut t, ..)) => {
                t.set(img, egui::TextureOptions::LINEAR);
                t
            }
            None => ctx.load_texture("locus-blend", img, egui::TextureOptions::LINEAR),
        };
        self.view.blend.made += 1;
        Some((tex, of, lo, hi))
    }

    /// Does the picture stand in for the plain fills and strokes?
    pub(crate) fn blend_shown(&self) -> bool {
        self.view.blend.shown.is_some() || self.view.blend.gpu.frame.is_some()
    }

    /// Show the picture, if there is one: `true` when it stands in for the
    /// plain fills.
    pub(crate) fn draw_blend(&self, painter: &Painter, rect: Rect) -> bool {
        if let Some(frame) = &self.view.blend.gpu.frame {
            painter.add(frame.callback(rect));
            return true;
        }
        let Some((tex, _, lo, hi)) = &self.view.blend.shown else {
            return false;
        };
        let cam = &self.view.camera;
        let at = Rect::from_two_pos(cam.to_screen(*lo, rect), cam.to_screen(*hi, rect));
        // A picture far off (a jump to another part) would overflow.
        if !at.is_finite() || at.width() > 1e6 {
            return false;
        }
        painter.image(
            tex.id(),
            at,
            Rect::from_min_size(pos2(0.0, 0.0), vec2(1.0, 1.0)),
            Color32::WHITE,
        );
        true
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
    use locus_doc::{BlendMode, Command, Document};

    #[test]
    fn the_picture_is_bounded() {
        let (w, h) = picture_size(vec2(8000.0, 4000.0), 2.0).unwrap();
        assert!(f64::from(w) * f64::from(h) <= MAX_PIXELS * 1.01);
        assert!((f64::from(w) / f64::from(h) - 2.0).abs() < 0.01);
        assert_eq!(picture_size(vec2(100.0, 50.0), 1.5), Some((150, 75)));
        assert!(picture_size(vec2(0.0, 50.0), 1.0).is_none());
        assert!(picture_size(vec2(f32::NAN, 50.0), 1.0).is_none());
    }

    /// A filled rectangle; with its layer at Multiply the picture is made
    /// once, kept while nothing changes, moved along while panning, made
    /// again when the view settles or the document changes, and gone when
    /// nothing is blended. In real egui frames.
    #[test]
    fn the_picture_is_made_only_when_needed() {
        let mut c = AppState::default();
        c.load(Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::ZERO, Vec2::new(40.0, 20.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        let key = c.regions()[0].key.clone();
        assert!(c.apply_reporting(&Command::SetRegionFill {
            regions: vec![key],
            fill: Some(RegionFill::colour([200, 0, 0])),
        }));
        let ctx = egui::Context::default();
        let settings = Settings::default();
        let mut t = 0.0;
        let mut frame = |c: &mut AppState, dt: f64| {
            t += dt;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))),
                time: Some(t),
                ..Default::default()
            };
            let mut status = crate::app::Status::default();
            let _ = ctx
                .run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
                .cleared();
        };
        for _ in 0..3 {
            frame(&mut c, 0.02);
        }
        assert!(c.view.blend.shown.is_none(), "nothing blended");
        let layer = Document::default_layer();
        let blend = |c: &mut AppState, blend, opacity| {
            assert!(c.apply_reporting(&Command::SetLayerBlend {
                id: layer,
                blend,
                opacity
            }));
        };
        blend(&mut c, BlendMode::Multiply, 1.0);
        for _ in 0..4 {
            frame(&mut c, 0.02);
        }
        assert!(c.view.blend.shown.is_some());
        assert_eq!(c.view.blend.made, 1, "kept while nothing changes");
        c.view.camera.pan_points(vec2(30.0, 0.0));
        frame(&mut c, 0.02);
        assert_eq!(c.view.blend.made, 1, "moved along");
        frame(&mut c, 0.5);
        assert_eq!(c.view.blend.made, 2, "the view settled");
        blend(&mut c, BlendMode::Multiply, 0.5);
        frame(&mut c, 0.02);
        assert_eq!(c.view.blend.made, 3, "the document changed");
        c.view.stroke_on = true;
        frame(&mut c, 0.02);
        assert_eq!(c.view.blend.made, 4, "with strokes");
        blend(&mut c, BlendMode::Normal, 1.0);
        frame(&mut c, 0.02);
        assert!(c.view.blend.shown.is_none());
    }

    /// #565: after GPU blending, choosing the Raster preview drops the GPU's
    /// last frame, which would otherwise stay drawn at its old view.
    #[test]
    fn the_raster_preview_takes_over_from_the_gpu() {
        let mut c = AppState::default();
        c.load(Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::ZERO, Vec2::new(40.0, 20.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        let key = c.regions()[0].key.clone();
        assert!(c.apply_reporting(&Command::SetRegionFill {
            regions: vec![key],
            fill: Some(RegionFill::colour([200, 0, 0])),
        }));
        assert!(c.apply_reporting(&Command::SetLayerBlend {
            id: Document::default_layer(),
            blend: BlendMode::Multiply,
            opacity: 1.0,
        }));
        c.view.blend.gpu.frame = Some(crate::views::canvas::blend_gpu::Frame::stale());
        let ctx = egui::Context::default();
        let settings = Settings::default();
        for t in [0.02, 0.04] {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))),
                time: Some(t),
                ..Default::default()
            };
            let mut status = crate::app::Status::default();
            let _ = ctx
                .run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
                .cleared();
        }
        assert!(c.view.blend.gpu.frame.is_none(), "the GPU's frame is gone");
        assert!(c.view.blend.shown.is_some(), "Raster draws it");
    }

    /// The canvas picture and the PNG export are the same pixels.
    #[test]
    fn the_picture_matches_the_png() {
        let mut c = AppState::default();
        c.load(Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::ZERO, Vec2::new(40.0, 20.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        let key = c.regions()[0].key.clone();
        let mut fill = RegionFill::colour([200, 0, 0]);
        fill.gradient = Some(Box::new(locus_doc::gradient::Gradient::linear_from([
            0, 60, 200,
        ])));
        assert!(c.apply_reporting(&Command::SetRegionFill {
            regions: vec![key],
            fill: Some(fill),
        }));
        assert!(c.apply_reporting(&Command::SetLayerBlend {
            id: Document::default_layer(),
            blend: BlendMode::Screen,
            opacity: 0.6,
        }));
        let sk = &c.doc.sketcher;
        let canvas = locus_export::pipeline::collect_visible(
            sk.document(),
            sk.regions(),
            sk.region_fills(),
            sk.knocked_out(),
        );
        let export = locus_export::prepare(c.document(), false).model;
        let (lo, hi) = (Vec2::new(-5.0, -5.0), Vec2::new(45.0, 25.0));
        for strokes in [true, false] {
            let a = locus_export::png::view(&canvas, lo, hi, (500, 300), strokes).unwrap();
            let b = locus_export::png::view(&export, lo, hi, (500, 300), strokes).unwrap();
            assert_eq!(a, b);
            assert!(a.iter().any(|v| *v != 0));
        }
    }
}

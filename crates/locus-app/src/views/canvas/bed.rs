// SPDX-License-Identifier: AGPL-3.0-or-later
//! Machine bed outline (#237, SPEC §7): the selected profile's bed drawn on
//! the canvas so geometry past the edge is visible before export.

use crate::settings::Settings;
use crate::state::AppState;
use egui::{Color32, Painter, Pos2, Rect, Stroke, StrokeKind};
use locus_geom::Vec2;

impl AppState {
    /// Draw the document's profile bed, if it has one. The origin corner is
    /// marked with a small filled square.
    pub(crate) fn draw_bed(&self, painter: &Painter, rect: Rect, dark: bool, settings: &Settings) {
        let Some(id) = self.doc.sketcher.document().profile() else {
            return;
        };
        let Some(bed) =
            locus_export::profile::find(id, &settings.library.machines).and_then(|p| p.bed)
        else {
            return;
        };
        // A placed job (#443) sits on the bed at its offset, so on the
        // sketch the bed is drawn back by that offset.
        let back = self
            .doc
            .sketcher
            .document()
            .placement()
            .unwrap_or(Vec2::ZERO);
        let r = bed.rect();
        let b = locus_geom::Aabb::from_points(r.min - back, r.max - back);
        let a = self
            .view
            .camera
            .to_screen(Vec2::new(b.min.x, b.max.y), rect);
        let c = self
            .view
            .camera
            .to_screen(Vec2::new(b.max.x, b.min.y), rect);
        let screen = Rect::from_two_pos(a, c);
        let colour = if dark {
            Color32::from_rgb(120, 200, 255)
        } else {
            Color32::from_rgb(0, 110, 190)
        };
        painter.rect_stroke(screen, 0.0, Stroke::new(1.5, colour), StrokeKind::Middle);
        let origin: Pos2 = self.view.camera.to_screen(bed.origin_point() - back, rect);
        painter.rect_filled(
            Rect::from_center_size(origin, egui::vec2(6.0, 6.0)),
            0.0,
            colour,
        );
    }

    /// Show the pen width / kerf of Draw and Cut layers at true scale.
    pub fn stroke_preview(&self) -> bool {
        self.view.stroke_on
    }

    pub fn set_stroke_preview(&mut self, on: bool) {
        self.view.stroke_on = on;
    }

    pub(crate) fn draw_stroke_preview(&self, frame: &crate::render::Frame<'_>) {
        // A cover's lower bands drew theirs with their fills (#875).
        let cover = &self.view.cover;
        self.draw_strokes_where(frame, |layer| cover.band(layer) == cover.top);
    }

    /// The stroke preview of the layers `keep` picks.
    pub(crate) fn draw_strokes_where(
        &self,
        frame: &crate::render::Frame<'_>,
        keep: impl Fn(locus_doc::LayerId) -> bool + Copy,
    ) {
        if !self.view.stroke_on {
            return;
        }
        let doc = self.doc.sketcher.document();
        // Caps and joins (#428): cached triangles, rebuilt when the scene is.
        let mut cache = self.doc.stroke_mesh.borrow_mut();
        cache.refresh(self.doc.scene_stamp, doc, &self.doc.scene);
        cache.skip = self.flag_hidden();
        // The blend picture has the strokes of Draw layers in it already.
        let kerfs = self.blend_shown();
        // Physical pixels: the samples are per pixel, not per point (#617).
        let ppp = f64::from(frame.painter.ctx().pixels_per_point());
        let px_per_mm = frame.view.pt_per_mm * ppp;
        frame.draw_triangles(cache.parts_where(kerfs, px_per_mm, keep));
        #[allow(clippy::cast_possible_truncation)]
        let hair = (1.0 / ppp) as f32;
        for (lines, colour) in cache.hairlines(kerfs, px_per_mm, keep) {
            for pts in lines {
                frame.world_polyline(pts, egui::Stroke::new(hair, colour), false);
            }
        }
    }
}

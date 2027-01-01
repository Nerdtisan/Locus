// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Machine preview pane (#443, SPEC §7): the document's machine bed at
//! true proportion with the job drawn on it as the machine will make it, and
//! the job's placement. Drag the design (it snaps to the bed's edges, centre
//! and corners) or type X / Y from the machine origin. Each placement is one
//! undoable `SetPlacement`, saved with the document and used by export. The
//! export dialog shows the same bed view ([`placement_ui`]).
//!
//! The bed view has its own zoom and pan (#529), with the main canvas's
//! controls (design §3.1): the wheel or a pinch zooms about the pointer,
//! middle-drag or Space + drag pans; Fit bed and Fit job are below it. It is
//! view state only, never part of the document (§11).

use crate::settings::{Settings, Units};
use crate::state::AppState;
use crate::view::View;
use crate::views::canvas::{
    FILLS_UNSEEN, LEAVE_OUT, LEAVE_OUT_TIP, MachinePath, draw_band, path_shape,
};
use egui::{Color32, PointerButton, Pos2, Rect, Sense, Stroke, Ui, vec2};
use locus_doc::{Command, OperationKind};
use locus_export::profile::{Bed, Origin};
use locus_geom::{Aabb, Vec2};

/// Snap distance, screen points.
const SNAP_PT: f64 = 8.0;

/// Transient state of one bed view (never part of the document, §11).
#[derive(Debug, Default)]
pub struct BedView {
    /// A drag in progress: the offset it started from and the pointer's
    /// travel so far, mm.
    drag: Option<(Vec2, Vec2)>,
    /// X / Y typed or dragged but not yet committed (one undo step per edit).
    pending: Option<Vec2>,
    /// The bed and the view of it once zoomed or panned; `None` fits the
    /// whole bed, also as the pane is resized. Another bed starts fitted.
    view: Option<(Vec2, View)>,
    /// Where the bed was last drawn, for the Fit buttons. A zoomed view is
    /// kept at the same zoom as this grows or shrinks (#559).
    rect: Option<Rect>,
    /// Say under the bed that the file has fills it doesn't show (#1078).
    pub(crate) fills_unseen: bool,
}

/// How far the view zooms: out to a quarter of, and in to 400 times, the
/// whole bed (a 400 mm bed down to a millimetre across).
const ZOOM_OUT: f64 = 0.25;
const ZOOM_IN: f64 = 400.0;

/// The view with the whole bed in it.
fn fit_bed(bed: &Bed, rect: Rect) -> View {
    let margin = 10.0;
    let scale = (f64::from(rect.width() - 2.0 * margin) / bed.width_mm)
        .min(f64::from(rect.height() - 2.0 * margin) / bed.height_mm);
    View {
        center: Vec2::new(bed.width_mm / 2.0, bed.height_mm / 2.0),
        pt_per_mm: scale.max(f64::MIN_POSITIVE),
    }
}

impl BedView {
    /// The view of `bed` drawn in `rect`.
    fn current(&self, bed: &Bed, rect: Rect) -> View {
        match self.view {
            Some((size, v)) if size == Vec2::new(bed.width_mm, bed.height_mm) => v,
            _ => fit_bed(bed, rect),
        }
    }

    /// Show `v`, kept within the zoom range and with some of the bed or of
    /// the job at `bounds` in sight, so neither can be lost.
    fn show(&mut self, bed: &Bed, bounds: Option<Aabb>, rect: Rect, mut v: View) {
        let fit = fit_bed(bed, rect).pt_per_mm;
        v.pt_per_mm = v.pt_per_mm.clamp(fit * ZOOM_OUT, fit * ZOOM_IN);
        let size = Vec2::new(bed.width_mm, bed.height_mm);
        let on_bed = Aabb::from_points(Vec2::ZERO, size);
        let all = bounds.map_or(on_bed, |b| b.union(on_bed));
        v.center = Vec2::new(
            v.center.x.clamp(all.min.x, all.max.x),
            v.center.y.clamp(all.min.y, all.max.y),
        );
        self.view = Some((size, v));
    }

    /// Where the bed was last drawn.
    #[cfg(test)]
    pub(crate) fn drawn(&self) -> Option<Rect> {
        self.rect
    }

    /// Where the bed was last drawn.
    #[cfg(test)]
    pub(crate) fn rect(&self) -> Option<Rect> {
        self.rect
    }

    /// The bed is drawn in `rect` now: a view zoomed in a rectangle of
    /// another size keeps its zoom percentage, so making the window smaller
    /// doesn't cut the bed off (#559).
    fn drawn_in(&mut self, bed: &Bed, rect: Rect) {
        if let (Some((_, v)), Some(was)) = (self.view.as_mut(), self.rect)
            && was.size() != rect.size()
        {
            let k = fit_bed(bed, rect).pt_per_mm / fit_bed(bed, was).pt_per_mm;
            if k.is_finite() && k > 0.0 {
                v.pt_per_mm *= k;
            }
        }
        self.rect = Some(rect);
    }

    /// Zoom by `factor`, keeping the point under `at` where it is.
    fn zoom(&mut self, bed: &Bed, bounds: Option<Aabb>, rect: Rect, at: Pos2, factor: f64) {
        let fit = fit_bed(bed, rect).pt_per_mm;
        let mut v = self.current(bed, rect);
        // Clamped first, so zooming at either limit doesn't pan.
        let to = (v.pt_per_mm * factor).clamp(fit * ZOOM_OUT, fit * ZOOM_IN);
        v.zoom_about(at, to / v.pt_per_mm, rect);
        self.show(bed, bounds, rect, v);
    }

    /// The zoom as a percentage: 100 % shows the whole bed.
    fn percent(&self, bed: &Bed, rect: Rect) -> f64 {
        100.0 * self.current(bed, rect).pt_per_mm / fit_bed(bed, rect).pt_per_mm
    }

    /// Pointer input that moves the view. Returns whether a pan has the
    /// pointer, so the job isn't dragged too.
    fn navigate(
        &mut self,
        ui: &Ui,
        resp: &egui::Response,
        bed: &Bed,
        bounds: Option<Aabb>,
        rect: Rect,
    ) -> bool {
        if let Some(g) = ui.input(|i| i.multi_touch())
            && rect.contains(g.center_pos)
        {
            let mut v = self.current(bed, rect);
            v.pan_points(g.translation_delta);
            self.show(bed, bounds, rect, v);
            self.zoom(bed, bounds, rect, g.center_pos, f64::from(g.zoom_delta));
            return true;
        }
        if let Some(at) = resp.hover_pos() {
            // Taken from the pane's scrolling, as the canvas takes it.
            let (scroll, zoom) = ui.input_mut(|i| {
                let s = i.smooth_scroll_delta.y;
                i.smooth_scroll_delta.y = 0.0;
                (s, i.zoom_delta())
            });
            let factor = f64::from(zoom) * (f64::from(scroll) * 0.0025).exp();
            if factor != 1.0 {
                self.zoom(bed, bounds, rect, at, factor);
            }
        }
        let space = ui.input(|i| i.key_down(egui::Key::Space));
        let panning = resp.dragged_by(PointerButton::Middle)
            || (space && self.drag.is_none() && resp.dragged_by(PointerButton::Primary));
        if panning {
            let mut v = self.current(bed, rect);
            v.pan_points(resp.drag_delta());
            self.show(bed, bounds, rect, v);
        }
        panning || (space && self.drag.is_none())
    }
}

/// The pane's state: its bed view.
#[derive(Debug, Default)]
pub struct MachinePanel {
    view: BedView,
}

/// The design's bounds on the bed: every machine path, as placed.
pub(crate) fn job_bounds(paths: &[MachinePath]) -> Option<Aabb> {
    paths
        .iter()
        .flat_map(|p| p.points.iter().copied())
        .fold(None, |acc: Option<Aabb>, p| {
            Some(acc.map_or_else(
                || Aabb::from_points(p, p),
                |b| b.union(Aabb::from_points(p, p)),
            ))
        })
}

/// What the machine marks: each path's bounds grown by half its width (the
/// pen on Draw, the kerf on Cut), for the fit check (#450): a stroke past
/// the bed edge doesn't fit even when its centre line does.
pub(crate) fn visual_bounds(paths: &[MachinePath]) -> Option<Aabb> {
    paths
        .iter()
        .filter_map(|p| {
            let b = job_bounds(std::slice::from_ref(p))?;
            let r = Vec2::new(1.0, 1.0) * (p.band.max(0.0) / 2.0);
            Some(Aabb::from_points(b.min - r, b.max + r))
        })
        .reduce(Aabb::union)
}

/// Snap `b` moved by `d` to the bed's edges and centre on each axis, within
/// `tol` mm. Returns the snapped move and the bed lines it snapped to.
pub(crate) fn snap(b: Aabb, d: Vec2, bed: &Bed, tol: f64) -> (Vec2, Option<f64>, Option<f64>) {
    let axis = |lo: f64, hi: f64, size: f64, d: f64| -> (f64, Option<f64>) {
        let mut best: Option<(f64, f64)> = None;
        for edge in [lo + d, (lo + hi) / 2.0 + d, hi + d] {
            for target in [0.0, size / 2.0, size] {
                let gap = target - edge;
                if gap.abs() <= tol && best.is_none_or(|(g, _)| gap.abs() < g.abs()) {
                    best = Some((gap, target));
                }
            }
        }
        best.map_or((d, None), |(gap, t)| (d + gap, Some(t)))
    };
    let (x, gx) = axis(b.min.x, b.max.x, bed.width_mm, d.x);
    let (y, gy) = axis(b.min.y, b.max.y, bed.height_mm, d.y);
    (Vec2::new(x, y), gx, gy)
}

/// The job's X / Y as the machine counts them: from the origin corner to the
/// design's nearest corner, positive into the bed.
pub(crate) fn job_xy(b: Aabb, bed: &Bed) -> Vec2 {
    let (left, bottom) = corner(bed.origin);
    Vec2::new(
        if left {
            b.min.x
        } else {
            bed.width_mm - b.max.x
        },
        if bottom {
            b.min.y
        } else {
            bed.height_mm - b.max.y
        },
    )
}

/// The move that puts the job at machine X / Y `xy`.
pub(crate) fn move_to(b: Aabb, bed: &Bed, xy: Vec2) -> Vec2 {
    let now = job_xy(b, bed);
    let (left, bottom) = corner(bed.origin);
    Vec2::new(
        if left { xy.x - now.x } else { now.x - xy.x },
        if bottom { xy.y - now.y } else { now.y - xy.y },
    )
}

const fn corner(o: Origin) -> (bool, bool) {
    match o {
        Origin::TopLeft => (true, false),
        Origin::TopRight => (false, false),
        Origin::BottomLeft => (true, true),
        Origin::BottomRight => (false, true),
    }
}

/// Does the placed design fit, and if not, why (SPEC §8 bed check).
pub(crate) fn fit_message(b: Aabb, bed: &Bed, units: Units) -> Option<String> {
    let (w, h) = (b.max.x - b.min.x, b.max.y - b.min.y);
    let tol = locus_geom::EXPORT_TOL;
    if w > bed.width_mm + tol || h > bed.height_mm + tol {
        return Some(format!(
            "The design is {} × {}, larger than the {} × {} bed: it doesn't fit.",
            units.format_len(w),
            units.format_len(h),
            units.format_len(bed.width_mm),
            units.format_len(bed.height_mm)
        ));
    }
    let past = [
        (-b.min.x, "left"),
        (b.max.x - bed.width_mm, "right"),
        (-b.min.y, "bottom"),
        (b.max.y - bed.height_mm, "top"),
    ]
    .into_iter()
    .filter(|(d, _)| *d > tol)
    .max_by(|a, b| a.0.total_cmp(&b.0))?;
    Some(format!(
        "The design reaches {} past the bed's {} edge: drag it back or press Centre.",
        units.format_len(past.0),
        past.1
    ))
}

/// A length field in the display units; the value is millimetres.
fn len_drag(ui: &mut Ui, mm: &mut f64, units: Units) -> egui::Response {
    crate::theme::length(ui, mm, units, f64::MIN..=f64::MAX, 0.5)
}

/// The width of a path's true-width band here, in points, or `None`: shown
/// only while **Stroke width** is on (#532), as on the canvas (#511), and
/// when it is wide enough to see.
pub(crate) fn bed_band(p: &MachinePath, scale: f64, widths: bool) -> Option<f32> {
    let px = p.band * scale;
    #[allow(clippy::cast_possible_truncation)]
    (widths && px >= 1.0).then_some(px as f32)
}

/// The bed at true proportion with the job on it, draggable. `paths` are
/// the machine paths as placed (bed coordinates), `offset` the placement
/// they were made with, `widths` whether Stroke width is on. Returns the
/// offset to commit when a drag ends.
fn bed_canvas(
    ui: &mut Ui,
    st: &mut BedView,
    bed: &Bed,
    paths: &[MachinePath],
    offset: Vec2,
    widths: bool,
    size: egui::Vec2,
) -> Option<Vec2> {
    let dark = ui.visuals().dark_mode;
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    st.drawn_in(bed, rect);
    let bounds = job_bounds(paths);
    let panning = st.navigate(ui, &resp, bed, bounds, rect);
    let view = st.current(bed, rect);
    let scale = view.pt_per_mm;
    let to = |p: Vec2| view.to_screen(p, rect);
    let painter = ui.painter_at(rect);
    let bed_rect = Rect::from_two_pos(to(Vec2::ZERO), to(Vec2::new(bed.width_mm, bed.height_mm)));
    let (fill, grid, edge) = if dark {
        (
            Color32::from_gray(38),
            Color32::from_gray(52),
            Color32::from_rgb(120, 200, 255),
        )
    } else {
        (
            Color32::from_gray(250),
            Color32::from_gray(228),
            Color32::from_rgb(0, 110, 190),
        )
    };
    painter.rect_filled(bed_rect, 2.0, fill);
    // The finest grid at least 6 points apart; only the lines in view.
    let step = [1.0, 10.0, 50.0]
        .into_iter()
        .find(|s| s * scale >= 6.0)
        .unwrap_or(50.0);
    let (lo, hi) = (
        view.to_world(rect.left_bottom(), rect),
        view.to_world(rect.right_top(), rect),
    );
    for x in grid_lines(lo.x, hi.x, bed.width_mm, step) {
        let x = to(Vec2::new(x, 0.0)).x;
        painter.vline(x, bed_rect.y_range(), Stroke::new(1.0, grid));
    }
    for y in grid_lines(lo.y, hi.y, bed.height_mm, step) {
        let y = to(Vec2::new(0.0, y)).y;
        painter.hline(bed_rect.x_range(), y, Stroke::new(1.0, grid));
    }
    painter.rect_stroke(
        bed_rect,
        2.0,
        Stroke::new(1.5, edge),
        egui::StrokeKind::Middle,
    );
    painter.rect_filled(
        Rect::from_center_size(to(bed.origin_point()), vec2(7.0, 7.0)),
        0.0,
        edge,
    );

    // The drag: the design follows the pointer, snapping to the bed.
    let visual = visual_bounds(paths);
    let tol = SNAP_PT / scale;
    if resp.drag_started_by(PointerButton::Primary) && bounds.is_some() && !panning {
        st.drag = Some((offset, Vec2::ZERO));
    }
    let mut guides = (None, None);
    let mut shift = Vec2::ZERO;
    if let (Some((start, travel)), Some(b)) = (st.drag.as_mut(), bounds) {
        // A pan with the middle button moves the view, not the job.
        let d = ui.input(|i| {
            let panned =
                i.pointer.middle_down() || i.pointer.button_released(PointerButton::Middle);
            if panned {
                egui::Vec2::ZERO
            } else {
                i.pointer.delta()
            }
        });
        *travel += Vec2::new(f64::from(d.x), -f64::from(d.y)) / scale;
        let want = *start + *travel - offset;
        let (snapped, gx, gy) = snap(b, want, bed, tol);
        shift = snapped;
        guides = (gx, gy);
    }
    let mut commit = None;
    // The drag lasts as long as the left button, whatever the others do (#1046).
    if !crate::views::canvas::left_held(ui)
        && let Some(_) = st.drag.take()
    {
        commit = Some(offset + shift);
    }
    if resp.hovered() && (bounds.is_some() || panning) {
        ui.ctx()
            .set_cursor_icon(if st.drag.is_some() || (panning && resp.dragged()) {
                egui::CursorIcon::Grabbing
            } else {
                egui::CursorIcon::Grab
            });
    }

    for p in paths.iter().filter(|p| p.shown_at(scale)) {
        let c = crate::views::op_chip::colour(p.kind, dark);
        let pts: Vec<Pos2> = p.points.iter().map(|q| to(*q + shift)).collect();
        if let Some(band) = bed_band(p, scale, widths) {
            let (path, c) = ((&p.chain, &p.line), c.gamma_multiply(0.3));
            draw_band(&painter, path, &p.under, |q| to(q + shift), scale, band, c);
        }
        // The halo of a path that follows its styled strokes, as on the
        // canvas (the legend's note is about both).
        if p.styled {
            let (line, c) = (locus_doc::LineStyle::default(), c.gamma_multiply(0.25));
            let path = (&p.chain, &line);
            draw_band(&painter, path, &[], |q| to(q + shift), scale, 5.0, c);
        }
        // Faint engrave fill (#455): its spacing reads, fills show through.
        let (width, c) = if p.hatch {
            (0.6, c.gamma_multiply(0.45))
        } else {
            (1.25, c)
        };
        if let Some(shape) = path_shape(&pts, Stroke::new(width, c)) {
            painter.add(shape);
        }
    }
    if let Some(b) = visual {
        let moved = Aabb::from_points(b.min + shift, b.max + shift);
        let fits = moved.min.x >= -locus_geom::EXPORT_TOL
            && moved.min.y >= -locus_geom::EXPORT_TOL
            && moved.max.x <= bed.width_mm + locus_geom::EXPORT_TOL
            && moved.max.y <= bed.height_mm + locus_geom::EXPORT_TOL;
        let colour = if fits {
            ui.visuals().weak_text_color()
        } else {
            ui.visuals().error_fg_color
        };
        // Just outside the job, so it never lies on an outline (#707).
        let r = Rect::from_two_pos(to(moved.min), to(moved.max)).expand(SIZE_GAP);
        for (a, b) in [
            (r.left_top(), r.right_top()),
            (r.right_top(), r.right_bottom()),
            (r.right_bottom(), r.left_bottom()),
            (r.left_bottom(), r.left_top()),
        ] {
            let Some((a, b)) = in_view(a, b, rect) else {
                continue;
            };
            painter.add(egui::Shape::dashed_line(
                &[a, b],
                Stroke::new(1.0, colour),
                4.0,
                3.0,
            ));
        }
        size_label(&painter, r, rect, colour, ui.visuals().extreme_bg_color);
    }
    let accent = ui.visuals().selection.stroke.color;
    if let Some(x) = guides.0 {
        painter.vline(
            to(Vec2::new(x, 0.0)).x,
            bed_rect.y_range(),
            Stroke::new(1.0, accent),
        );
    }
    if let Some(y) = guides.1 {
        painter.hline(
            bed_rect.x_range(),
            to(Vec2::new(0.0, y)).y,
            Stroke::new(1.0, accent),
        );
    }
    commit
}

/// How far outside the job its size box is drawn, in points.
const SIZE_GAP: f32 = 4.0;

/// What the dashed box `r` is (#707), above its top left corner, or inside
/// the view's edge when zoomed in past that.
fn size_label(painter: &egui::Painter, r: Rect, view: Rect, colour: Color32, back: Color32) {
    if !view.intersects(r) {
        return;
    }
    let font = egui::FontId::proportional(11.0);
    let text = painter.layout_no_wrap("Overall size".to_owned(), font, colour);
    let size = text.size();
    let last = (view.max - size - vec2(2.0, 2.0)).max(view.min);
    let at = (r.left_top() - vec2(0.0, size.y + 2.0)).clamp(view.min + vec2(2.0, 2.0), last);
    painter.rect_filled(Rect::from_min_size(at, size), 2.0, back);
    painter.galley(at, text, colour);
}

/// The grid lines of a bed `size` mm across between `lo` and `hi`, `step`
/// apart, without its edges.
fn grid_lines(lo: f64, hi: f64, size: f64, step: f64) -> impl Iterator<Item = f64> {
    let first = (lo / step).floor().max(1.0);
    let last = (hi / step).ceil().min((size / step).ceil() - 1.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let n = if last >= first {
        (last - first) as usize + 1
    } else {
        0
    };
    (0..n).map(move |i| (first + i as f64) * step)
}

/// The part of a horizontal or vertical line near `rect`: a zoomed-in
/// frame is far longer than the pane, and is dashed piece by piece.
fn in_view(a: Pos2, b: Pos2, rect: Rect) -> Option<(Pos2, Pos2)> {
    let near = rect.expand(16.0);
    let span = Rect::from_two_pos(a, b);
    if !near.intersects(span) {
        return None;
    }
    let clamp = |p: Pos2| {
        Pos2::new(
            p.x.clamp(near.left(), near.right()),
            p.y.clamp(near.top(), near.bottom()),
        )
    };
    Some((clamp(a), clamp(b)))
}

/// The bed view's own controls (#529): zoom out, the zoom, zoom in, Fit bed
/// and Fit job.
fn zoom_row(ui: &mut Ui, st: &mut BedView, bed: &Bed, paths: &[MachinePath]) {
    let Some(rect) = st.rect else {
        return;
    };
    let bounds = job_bounds(paths);
    ui.horizontal(|ui| {
        let hint = "Or the wheel over the bed; middle-drag or Space + drag pans";
        if ui.small_button("−").on_hover_text(hint).clicked() {
            st.zoom(bed, bounds, rect, rect.center(), 1.0 / 1.25);
        }
        ui.monospace(format!("{:.0}%", st.percent(bed, rect)))
            .on_hover_text("100% shows the whole bed");
        if ui.small_button("+").on_hover_text(hint).clicked() {
            st.zoom(bed, bounds, rect, rect.center(), 1.25);
        }
        if ui
            .small_button("Fit bed")
            .on_hover_text("Show the whole bed")
            .clicked()
        {
            st.view = None;
        }
        let job = visual_bounds(paths);
        if ui
            .add_enabled(job.is_some(), egui::Button::new("Fit job").small())
            .on_disabled_hover_text("There is nothing to show yet")
            .on_hover_text("Show the job as large as it fits")
            .clicked()
            && let Some(b) = job
        {
            let mut v = st.current(bed, rect);
            v.fit(b.min, b.max, rect);
            st.show(bed, bounds, rect, v);
        }
    });
}

/// How the bed view and its controls are laid out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BedLayout {
    /// The bed at its own proportion, at most this high, over the controls.
    Under(f32),
    /// The controls, then the bed filling the width and whatever is left of
    /// this height, with a sensible least size (#559).
    Fill(f32),
}

/// The least height of a bed that fills what is left.
const MIN_FILL: f32 = 140.0;

/// The bed view, the job's X / Y, Centre / To origin / Unplace and the fit
/// message: shared by the pane and the export dialog. Every change is one
/// `SetPlacement`; returns `true` when the document changed.
#[allow(clippy::too_many_arguments)]
pub fn placement_ui(
    ui: &mut Ui,
    st: &mut BedView,
    app: &mut AppState,
    units: Units,
    bed: &Bed,
    paths: &[MachinePath],
    offset: Vec2,
    layout: BedLayout,
) -> bool {
    let top = ui.cursor().top();
    let mut next = None;
    let widths = app.stroke_preview();
    let w = ui.available_width().max(120.0);
    if let BedLayout::Under(max_h) = layout {
        let h = (w * (bed.height_mm / bed.width_mm) as f32).clamp(80.0, max_h.max(80.0));
        if let Some(o) = bed_canvas(ui, st, bed, paths, offset, widths, vec2(w, h)) {
            next = Some(Some(o));
        }
        fills_note(ui, st);
    }
    zoom_row(ui, st, bed, paths);
    if let Some(n) = placement_controls(ui, st, app, units, bed, paths, offset) {
        next = Some(n);
    }
    if let BedLayout::Fill(height) = layout {
        let used = ui.cursor().top() - top;
        // (Two lines of text for the note, which wraps in a narrow window.)
        let note = if st.fills_unseen {
            2.0 * ui.text_style_height(&egui::TextStyle::Body) + ui.spacing().item_spacing.y
        } else {
            0.0
        };
        let h = (height - used - note - ui.spacing().item_spacing.y).max(MIN_FILL);
        if let Some(o) = bed_canvas(ui, st, bed, paths, offset, widths, vec2(w, h)) {
            next = Some(Some(o));
        }
        fills_note(ui, st);
    }
    match next {
        Some(offset) => app.apply_reporting(&Command::SetPlacement { offset }),
        None => false,
    }
}

/// The weak line under the bed picture (#1078).
fn fills_note(ui: &mut Ui, st: &BedView) {
    if st.fills_unseen {
        ui.weak(FILLS_UNSEEN);
    }
}

/// The job's X / Y, Centre / To origin / Unplace and the fit message: the
/// placement to set, if one was asked for.
fn placement_controls(
    ui: &mut Ui,
    st: &mut BedView,
    app: &AppState,
    units: Units,
    bed: &Bed,
    paths: &[MachinePath],
    offset: Vec2,
) -> Option<Option<Vec2>> {
    let mut next: Option<Option<Vec2>> = None;
    let bounds = job_bounds(paths);
    match bounds {
        None => {
            // The controls stay, greyed out with the reason, so they can be
            // found before there is anything to place (#517).
            let why = "Nothing to place: no exported layer has geometry";
            ui.add_enabled_ui(false, |ui| {
                ui.horizontal(|ui| {
                    let (mut x, mut y) = (0.0, 0.0);
                    ui.label("X");
                    len_drag(ui, &mut x, units).on_disabled_hover_text(why);
                    ui.label("Y");
                    len_drag(ui, &mut y, units).on_disabled_hover_text(why);
                });
                ui.horizontal(|ui| {
                    for label in ["Centre", "To origin", "Unplace"] {
                        ui.button(label).on_disabled_hover_text(why);
                    }
                });
            });
            ui.weak(format!("{why}."));
        }
        Some(b) => {
            ui.horizontal(|ui| {
                let now = job_xy(b, bed);
                let mut xy = st.pending.unwrap_or(now);
                ui.label("X");
                let rx = len_drag(ui, &mut xy.x, units);
                ui.label("Y");
                let ry = len_drag(ui, &mut xy.y, units);
                ui.weak(format!(
                    "from the {} origin",
                    bed.origin.name().to_lowercase()
                ))
                .on_hover_text(
                    "Measured from the machine's origin corner to the design's nearest corner",
                );
                if rx.changed() || ry.changed() {
                    st.pending = Some(xy);
                }
                let typed = (rx.changed() && !rx.dragged()) || (ry.changed() && !ry.dragged());
                let released = rx.drag_stopped() || ry.drag_stopped();
                if (typed || released)
                    && let Some(p) = st.pending.take()
                {
                    next = Some(Some(offset + move_to(b, bed, p)));
                }
            });
            ui.horizontal(|ui| {
                if ui
                    .button("Centre")
                    .on_hover_text("Centre the job on the bed")
                    .clicked()
                {
                    let mid = Vec2::new(bed.width_mm / 2.0, bed.height_mm / 2.0);
                    next = Some(Some(offset + mid - (b.min + b.max) * 0.5));
                }
                if ui
                    .button("To origin")
                    .on_hover_text("Put the job's corner on the machine origin")
                    .clicked()
                {
                    next = Some(Some(offset + move_to(b, bed, Vec2::ZERO)));
                }
                if ui
                    .add_enabled(
                        app.document().placement().is_some(),
                        egui::Button::new("Unplace"),
                    )
                    .on_disabled_hover_text("The job hasn't been placed")
                    .on_hover_text("Forget the placement: export frames the design itself again")
                    .clicked()
                {
                    next = Some(None);
                }
            });
            if app.document().placement().is_none() {
                ui.weak("Not placed yet: export frames the design itself. Drag it, or press Centre, to place it on the bed.");
            }
            match fit_message(visual_bounds(paths).unwrap_or(b), bed, units) {
                Some(m) => {
                    ui.colored_label(ui.visuals().error_fg_color, m);
                }
                None => {
                    ui.weak(format!(
                        "Fits the bed: {} × {}.",
                        units.format_len(b.max.x - b.min.x),
                        units.format_len(b.max.y - b.min.y)
                    ));
                }
            }
        }
    }
    next
}

impl MachinePanel {
    /// The pane. Returns `true` when "Manage profiles…" was picked.
    pub fn ui(&mut self, ui: &mut Ui, app: &mut AppState, settings: &Settings) -> bool {
        let profile = crate::views::machine_profile::current(app.document(), settings);
        let mut manage = false;
        crate::theme::form_row(ui, "Machine", |ui| {
            let text = profile
                .as_ref()
                .map_or_else(|| "None".to_owned(), |p| p.name.clone());
            let tip = profile.as_ref().map_or_else(
                || "Choose the machine this document is for".to_owned(),
                crate::views::machine_profile::summary,
            );
            manage = crate::views::machine_profile::picker_button(
                ui,
                "Preview machine",
                app,
                settings,
                egui::RichText::new(text),
                &tip,
            );
        });
        egui::ScrollArea::vertical().show(ui, |ui| crate::theme::follow_focus_in(ui, |ui| {
            // Only where there is a bed to draw; the canvas announces it.
            if app.view.machine_says && profile.as_ref().is_some_and(|p| p.bed.is_some()) {
                ui.strong(crate::views::canvas::UPDATING);
            }
            covered_ui(ui, app);
            match profile.as_ref().and_then(|p| p.bed.map(|b| (p, b))) {
                None if profile.is_none() => {
                    ui.weak("No machine profile set: choose the machine above to see its bed and place the job on it.");
                }
                None => {
                    ui.weak("This profile has no bed size, so there is nothing to place the job on.");
                    if ui.button("Set a bed in Machine profiles…").clicked() {
                        manage = true;
                    }
                }
                Some((_, bed)) => {
                    ui.weak(format!(
                        "Bed {} × {}, origin {}",
                        settings.units.format_len(bed.width_mm),
                        settings.units.format_len(bed.height_mm),
                        bed.origin.name().to_lowercase()
                    ));
                    let paths = app.view.machine.clone();
                    let offset = app.view.machine_offset;
                    self.view.fills_unseen = app.view.machine_fills_unseen;
                    // Centre and Fit work from the preview's paths, so
                    // not while those are out of date (#932).
                    ui.add_enabled_ui(!app.view.machine_updating, |ui| {
                        // Room under the picture for the buttons, and the note.
                        let under = if self.view.fills_unseen {
                            150.0
                        } else {
                            114.0
                        };
                        placement_ui(
                            ui,
                            &mut self.view,
                            app,
                            settings.units,
                            &bed,
                            &paths,
                            offset,
                            BedLayout::Under(ui.available_height().max(160.0) - under),
                        );
                    });
                }
            }
            ui.separator();
            legend_ui(ui, app, profile.as_ref());
        }));
        manage
    }
}

/// The Export window's **Leave out covered lines** (#877), here too while the
/// drawing has any, with a note while the preview leaves them out (#958):
/// without it a ticked box made half a drawing look lost.
fn covered_ui(ui: &mut Ui, app: &mut AppState) {
    if app.view.machine_covered == 0 {
        return;
    }
    let mut leave_out = app.view.leave_out_covered;
    if crate::theme::checkbox(ui, &mut leave_out, LEAVE_OUT)
        .on_hover_text(LEAVE_OUT_TIP)
        .changed()
    {
        app.set_leave_out_covered(leave_out);
    }
    if leave_out {
        // Blue, as the Export window's notes are (#893).
        let blue = crate::theme::tokens(ui).accent;
        ui.add(
            egui::Label::new(egui::RichText::new(LEFT_OUT).color(blue))
                .wrap()
                .sense(Sense::focusable_noninteractive()),
        );
    }
}

const LEFT_OUT: &str = "Covered lines are left out";

/// Each layer's operation in its colour (#420) and why the preview may look
/// like the sketch (#423).
fn legend_ui(ui: &mut Ui, app: &mut AppState, profile: Option<&locus_export::MachineProfile>) {
    let dark = ui.visuals().dark_mode;
    let mut switch: Option<(locus_doc::LayerId, locus_doc::StrokeStyles)> = None;
    let mut fill: Option<(locus_doc::LayerId, locus_doc::PlotFill)> = None;
    let plotter = profile.is_some_and(|p| p.plot_pen().is_some());
    for row in crate::views::canvas::legend(app.document()) {
        ui.horizontal(|ui| {
            let c = crate::views::op_chip::colour(row.kind, dark);
            let (dot, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            if row.idle {
                ui.painter()
                    .circle_stroke(dot.center(), 4.0, Stroke::new(1.2, c));
            } else {
                ui.painter().circle_filled(dot.center(), 4.5, c);
            }
            let short = egui::RichText::new(crate::views::op_chip::short(row.kind))
                .small()
                .color(if row.idle { c.gamma_multiply(0.5) } else { c });
            ui.add_sized(vec2(58.0, 14.0), egui::Label::new(short));
            let name = if row.idle && row.kind != OperationKind::Reference {
                format!("{} (not exported)", row.layer)
            } else if row.hidden {
                format!("{} (hidden)", row.layer)
            } else {
                row.layer.clone()
            };
            if row.idle || row.hidden {
                ui.weak(name);
            } else {
                ui.label(name);
            }
            // Stroke styles, one click away (#502).
            if let Some(cur) = row.stroke_styles {
                use locus_doc::StrokeStyles;
                for (v, label, tip) in [
                    (
                        StrokeStyles::Centreline,
                        "Centreline",
                        "Cut or mark the path itself; line styles are visual only",
                    ),
                    (
                        StrokeStyles::Styled,
                        "Styled",
                        "Cut or mark the strokes: dashes perforate, extra strokes cut in parallel, wide strokes cut their outline",
                    ),
                ] {
                    if ui
                        .selectable_label(cur == v, egui::RichText::new(label).small())
                        .on_hover_text(tip)
                        .clicked()
                        && cur != v
                    {
                        switch = Some((row.id, v));
                    }
                }
            }
            // Wide strokes on a pen plotter (#578).
            if let Some(cur) = row.plot_fill.filter(|_| plotter) {
                for (v, label, tip) in crate::views::properties::PLOT_FILLS {
                    if ui
                        .selectable_label(cur == v, egui::RichText::new(label).small())
                        .on_hover_text(tip)
                        .clicked()
                        && cur != v
                    {
                        fill = Some((row.id, v));
                    }
                }
            }
        });
    }
    if let Some((id, v)) = fill {
        app.set_plot_fill(id, v);
    }
    if let Some((id, v)) = switch {
        app.apply_reporting(&locus_doc::Command::SetLayerProps {
            id,
            props: locus_doc::LayerProps {
                stroke_styles: Some(v),
                ..locus_doc::LayerProps::default()
            },
        });
    }
    for n in &app.view.machine_notes {
        crate::views::gradient_ui::wrapped(ui, egui::RichText::new(n).weak());
    }
    if !app.stroke_preview() && app.view.machine.iter().any(|p| p.band > 0.0) {
        ui.weak(
            "Stroke width is off, so pen and kerf widths aren't drawn: turn it on to see them.",
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;

    fn bed(origin: Origin) -> Bed {
        Bed {
            width_mm: 400.0,
            height_mm: 300.0,
            origin,
        }
    }

    fn b(x0: f64, y0: f64, x1: f64, y1: f64) -> Aabb {
        Aabb::from_points(Vec2::new(x0, y0), Vec2::new(x1, y1))
    }

    /// A drag near an edge or the centre lands on it; far away it doesn't.
    #[test]
    fn drags_snap_to_edges_and_centre() {
        let job = b(10.0, 10.0, 50.0, 30.0);
        let bed = bed(Origin::TopLeft);
        let (d, gx, gy) = snap(job, Vec2::new(-8.0, 100.0), &bed, 3.0);
        assert_eq!(d.x, -10.0, "left edge");
        assert_eq!(gx, Some(0.0));
        assert_eq!(gy, None);
        assert_eq!(d.y, 100.0);
        // Centre on the bed's centre (job centre 30 → 200).
        let (d, gx, _) = snap(job, Vec2::new(169.0, 0.0), &bed, 3.0);
        assert_eq!(d.x, 170.0);
        assert_eq!(gx, Some(200.0));
    }

    /// X / Y count from the origin corner, inward, and round-trip.
    #[test]
    fn xy_counts_from_the_machine_origin() {
        let job = b(10.0, 20.0, 50.0, 60.0);
        assert_eq!(job_xy(job, &bed(Origin::BottomLeft)), Vec2::new(10.0, 20.0));
        assert_eq!(job_xy(job, &bed(Origin::TopLeft)), Vec2::new(10.0, 240.0));
        assert_eq!(job_xy(job, &bed(Origin::TopRight)), Vec2::new(350.0, 240.0));
        for o in Origin::ALL {
            let bed = bed(o);
            let d = move_to(job, &bed, Vec2::new(5.0, 7.0));
            let moved = Aabb::from_points(job.min + d, job.max + d);
            assert_eq!(job_xy(moved, &bed), Vec2::new(5.0, 7.0), "{o:?}");
        }
    }

    /// Regression (#532): with Stroke width off the pane draws no bands,
    /// whatever the layer's operation and Stroke styles. Only the canvas
    /// overlay checked the toggle (#511).
    #[test]
    fn the_pane_follows_the_stroke_width_toggle() {
        use locus_doc::{CutParams, Editor, Geom, LayerProps, Operation, StrokeStyles, Style};
        for op in [
            Operation::Draw,
            Operation::Cut(CutParams {
                kerf_width: 2.0,
                ..CutParams::default()
            }),
        ] {
            for styles in [StrokeStyles::Centreline, StrokeStyles::Styled] {
                let mut ed = Editor::new(locus_doc::Document::new());
                let layer = locus_doc::Document::default_layer();
                ed.apply(&Command::SetLayerProps {
                    id: layer,
                    props: LayerProps {
                        operation: Some(op),
                        stroke_styles: Some(styles),
                        ..LayerProps::default()
                    },
                })
                .unwrap();
                let mut add = |geom, style| {
                    ed.apply(&Command::AddEntity {
                        layer,
                        construction: false,
                        geom,
                        style,
                    })
                    .unwrap()
                    .entities[0]
                };
                let mut pt = |x| {
                    add(
                        Geom::Point {
                            pos: Vec2::new(x, 0.0),
                        },
                        Style::default(),
                    )
                };
                let (start, end) = (pt(0.0), pt(200.0));
                // The owner's line: 3 mm wide with an extra stroke.
                let mut style = Style {
                    width: 3.0,
                    ..Style::default()
                };
                style.line.extra = vec![locus_doc::StrokeLayer {
                    offset: 9.0,
                    ..locus_doc::StrokeLayer::default()
                }];
                add(Geom::Line { start, end }, style);
                let model = crate::views::canvas::preview_model(ed.document(), None);
                let ps = crate::views::canvas::machine_paths(&model);
                assert!(ps.iter().any(|p| p.band > 1.0), "{op:?} {styles:?}");
                assert!(
                    ps.iter().all(|p| bed_band(p, 4.0, false).is_none()),
                    "{op:?} {styles:?}: no band with the toggle off"
                );
                assert!(ps.iter().any(|p| bed_band(p, 4.0, true).is_some()));
            }
        }
    }

    #[test]
    fn fit_warnings_say_what_is_wrong() {
        let bed = bed(Origin::TopLeft);
        assert!(fit_message(b(0.0, 0.0, 400.0, 300.0), &bed, Units::Mm).is_none());
        let big = fit_message(b(0.0, 0.0, 450.0, 100.0), &bed, Units::Mm).unwrap();
        assert!(big.contains("doesn't fit"), "{big}");
        let past = fit_message(b(390.0, 0.0, 412.5, 10.0), &bed, Units::Mm).unwrap();
        // A 4 mm pen on a line along the bed's left edge: the centre line
        // fits, the stroke doesn't (#450).
        let line = MachinePath {
            points: vec![Vec2::new(0.0, 10.0), Vec2::new(0.0, 50.0)],
            kind: OperationKind::Draw,
            hatch: false,
            band: 4.0,
            row: None,
            styled: Default::default(),
            line: Default::default(),
            under: Vec::new(),
            chain: Default::default(),
        };
        let geom = job_bounds(std::slice::from_ref(&line)).unwrap();
        assert!(fit_message(geom, &bed, Units::Mm).is_none());
        let seen = visual_bounds(std::slice::from_ref(&line)).unwrap();
        let m = fit_message(seen, &bed, Units::Mm).unwrap();
        assert!(m.contains("2.000 mm") && m.contains("left"), "{m}");
        assert!(
            past.contains("12.500 mm") && past.contains("right"),
            "{past}"
        );
    }

    /// One frame of the bed view in egui, 300 × 400 points.
    struct Bench {
        ctx: egui::Context,
        st: BedView,
        bed: Bed,
        paths: Vec<MachinePath>,
        t: f64,
    }

    impl Bench {
        fn new() -> Self {
            Self {
                ctx: egui::Context::default(),
                st: BedView::default(),
                bed: bed(Origin::BottomLeft),
                paths: vec![MachinePath {
                    points: vec![Vec2::new(40.0, 40.0), Vec2::new(90.0, 60.0)],
                    kind: OperationKind::Draw,
                    hatch: false,
                    band: 0.3,
                    row: None,
                    styled: false,
                    line: Default::default(),
                    under: Vec::new(),
                    chain: Default::default(),
                }],
                t: 0.0,
            }
        }

        /// Runs a frame; the offset a job drag committed, if one ended.
        fn frame(&mut self, events: Vec<egui::Event>) -> Option<Vec2> {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 400.0))),
                time: Some(self.t),
                events,
                ..egui::RawInput::default()
            };
            self.t += 0.05;
            let (st, bed, paths) = (&mut self.st, &self.bed, &self.paths);
            let mut out = None;
            let _ = self
                .ctx
                .run_ui(input, |ui| {
                    out = bed_canvas(ui, st, bed, paths, Vec2::ZERO, true, vec2(280.0, 210.0));
                })
                .cleared();
            out
        }

        /// Where a frame writes `text`.
        fn label(&mut self, text: &str) -> Option<Rect> {
            let (st, bed, paths) = (&mut self.st, &self.bed, &self.paths);
            let out = self
                .ctx
                .run_ui(egui::RawInput::default(), |ui| {
                    let size = vec2(280.0, 210.0);
                    let _ = bed_canvas(ui, st, bed, paths, Vec2::ZERO, true, size);
                })
                .cleared();
            out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == text => Some(t.visual_bounding_rect()),
                _ => None,
            })
        }

        fn rect(&self) -> Rect {
            self.st.rect.unwrap()
        }

        fn drag(&mut self, button: PointerButton, from: Pos2, by: egui::Vec2) -> Option<Vec2> {
            let press = |pos, pressed| egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            self.frame(vec![egui::Event::PointerMoved(from)]);
            self.frame(vec![press(from, true)]);
            for i in 1..=4 {
                let at = from + by * (i as f32 / 4.0);
                self.frame(vec![egui::Event::PointerMoved(at)]);
            }
            let done = self.frame(vec![press(from + by, false)]);
            done.or(self.frame(Vec::new()))
        }
    }

    /// A mark too small to see apart still shows: a pen's touch, and a
    /// ring smaller than a third of a point.
    #[test]
    fn a_mark_smaller_than_a_point_shows_in_the_pane() {
        let mut b = Bench::new();
        let at = Vec2::new(200.0, 150.0);
        let ring = (0..=16)
            .map(|k| {
                let a = f64::from(k) * core::f64::consts::TAU / 16.0;
                at + Vec2::new(a.cos(), a.sin()) * 0.15
            })
            .collect();
        let plain = b.paths[0].clone();
        b.paths = [vec![at, at + Vec2::new(0.025, 0.0)], ring]
            .into_iter()
            .map(|points| MachinePath {
                points,
                ..plain.clone()
            })
            .collect();
        b.frame(Vec::new());
        let (rect, bed) = (b.rect(), b.bed);
        let now = b.st.current(&bed, rect).pt_per_mm;
        let bounds = job_bounds(&b.paths);
        b.st.zoom(&bed, bounds, rect, rect.center(), 1.0 / now);
        assert!((b.st.current(&bed, rect).pt_per_mm - 1.0).abs() < 1e-9);
        let (st, bed, paths) = (&mut b.st, &b.bed, &b.paths);
        let out = b
            .ctx
            .run_ui(egui::RawInput::default(), |ui| {
                let size = vec2(280.0, 210.0);
                let _ = bed_canvas(ui, st, bed, paths, Vec2::ZERO, true, size);
            })
            .cleared();
        let colour = crate::views::op_chip::colour(OperationKind::Draw, false);
        let dark = crate::views::op_chip::colour(OperationKind::Draw, true);
        let dots = out
            .shapes
            .iter()
            .filter(|s| {
                matches!(&s.shape, egui::Shape::Circle(c)
                    if (c.fill == colour || c.fill == dark) && c.radius > 0.0)
            })
            .count();
        assert_eq!(dots, 2);
    }

    /// #707: the dashed box says what it is, inside the view at any zoom.
    #[test]
    fn the_size_box_is_labelled_at_any_zoom() {
        let mut b = Bench::new();
        let _ = b.label("Overall size");
        for zoom in [1.0, 0.2, 4.0, 30.0] {
            let (rect, bed) = (b.rect(), b.bed);
            let bounds = job_bounds(&b.paths);
            b.st.zoom(&bed, bounds, rect, rect.center(), zoom);
            let at = b.label("Overall size");
            let r = b.st.current(&bed, rect);
            let job = Rect::from_two_pos(
                r.to_screen(Vec2::new(40.0, 40.0), rect),
                r.to_screen(Vec2::new(90.0, 60.0), rect),
            );
            assert_eq!(at.is_some(), rect.intersects(job), "{zoom}");
            assert!(
                at.is_none_or(|l| rect.expand(1.0).contains_rect(l)),
                "{zoom}: {at:?}"
            );
        }
    }

    /// #529: zooming keeps the point under the pointer and stays in range;
    /// Fit bed is 100 %; another bed starts fitted.
    #[test]
    fn the_bed_view_zooms_about_the_pointer() {
        let mut b = Bench::new();
        b.frame(Vec::new());
        let (rect, bed) = (b.rect(), b.bed);
        assert!((b.st.percent(&bed, rect) - 100.0).abs() < 1e-9);
        let at = rect.center() + vec2(40.0, -25.0);
        let under = b.st.current(&bed, rect).to_world(at, rect);
        b.st.zoom(&bed, None, rect, at, 8.0);
        assert!((b.st.percent(&bed, rect) - 800.0).abs() < 1e-6);
        let now = b.st.current(&bed, rect).to_world(at, rect);
        assert!(now.distance(under) < 1e-9, "{under:?} → {now:?}");
        b.st.zoom(&bed, None, rect, at, 1e9);
        assert!((b.st.percent(&bed, rect) - 100.0 * ZOOM_IN).abs() < 1e-3);
        b.frame(Vec::new());
        b.st.zoom(&bed, None, rect, at, 1e-9);
        assert!((b.st.percent(&bed, rect) - 100.0 * ZOOM_OUT).abs() < 1e-6);
        let mut other = bed;
        other.width_mm = 900.0;
        assert_eq!(b.st.current(&other, rect), fit_bed(&other, rect));
        // The wheel over the bed does the same.
        b.st.view = None;
        b.frame(vec![egui::Event::PointerMoved(at)]);
        b.frame(vec![egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, 120.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,

            source: egui::MouseWheelSource::Wheel,
        }]);
        for _ in 0..10 {
            b.frame(Vec::new());
        }
        assert!(b.st.percent(&bed, rect) > 105.0);
        let now = b.st.current(&bed, rect).to_world(at, rect);
        assert!(now.distance(under) < 1e-3, "{under:?} → {now:?}");
    }

    /// #559: a zoomed view keeps its zoom when its window changes size, so
    /// the bed isn't cut off; a fitted one refits.
    #[test]
    fn the_zoom_stays_the_same_as_the_window_changes() {
        let bed = bed(Origin::TopLeft);
        let mut st = BedView::default();
        let big = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 450.0));
        let small = Rect::from_min_size(Pos2::ZERO, vec2(300.0, 160.0));
        st.drawn_in(&bed, big);
        st.zoom(&bed, None, big, big.center(), 2.0);
        st.drawn_in(&bed, small);
        assert!((st.percent(&bed, small) - 200.0).abs() < 1e-6);
        st.drawn_in(&bed, big);
        assert!((st.percent(&bed, big) - 200.0).abs() < 1e-6);
        st.view = None;
        st.drawn_in(&bed, small);
        let v = st.current(&bed, small);
        for p in [Vec2::ZERO, Vec2::new(bed.width_mm, bed.height_mm)] {
            assert!(small.contains(v.to_screen(p, small)), "the whole bed shows");
        }
    }

    /// #1046: letting the middle button go in the middle of a drag of the job
    /// leaves the drag going; it commits once, when the left button goes.
    #[test]
    #[allow(clippy::expect_used)]
    fn a_middle_release_leaves_the_job_drag_going() {
        let mut b = Bench::new();
        b.frame(Vec::new());
        let (rect, bed) = (b.rect(), b.bed);
        let scale = b.st.current(&bed, rect).pt_per_mm;
        let from = rect.center();
        let button = |pos, button, pressed| egui::Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let to = |dx: f32| from + vec2(dx, -30.0);
        let steps = [
            vec![egui::Event::PointerMoved(from)],
            vec![button(from, PointerButton::Primary, true)],
            vec![egui::Event::PointerMoved(to(10.0))],
            vec![button(to(10.0), PointerButton::Middle, true)],
            vec![button(to(10.0), PointerButton::Middle, false)],
            vec![egui::Event::PointerMoved(to(40.0))],
        ];
        for events in steps {
            assert_eq!(b.frame(events), None, "nothing is committed yet");
        }
        let up = button(to(40.0), PointerButton::Primary, false);
        let moved = b.frame(vec![up]).expect("committed by the left release");
        let want = Vec2::new(40.0, 30.0) * (1.0 / scale);
        assert!(
            moved.distance(want) <= 2.0 * SNAP_PT / scale,
            "{moved:?} {want:?}"
        );
        assert_eq!(b.frame(Vec::new()), None, "once");
    }

    /// #529: a middle drag pans and leaves the job; a plain drag places the
    /// job by the distance dragged, at any zoom (#443).
    #[test]
    fn panning_moves_the_view_and_dragging_the_job() {
        for zoom in [1.0, 5.0] {
            let mut b = Bench::new();
            b.frame(Vec::new());
            let (rect, bed) = (b.rect(), b.bed);
            b.st.zoom(&bed, None, rect, rect.center(), zoom);
            let before = b.st.current(&bed, rect);
            let by = vec2(-20.0, 16.0);
            let moved = b.drag(PointerButton::Middle, rect.center(), by);
            assert_eq!(moved, None, "the job stays");
            let after = b.st.current(&bed, rect);
            let want = Vec2::new(20.0, 16.0) * (1.0 / before.pt_per_mm);
            assert!(
                (after.center - before.center).distance(want) < 1e-3,
                "{:?}",
                after.center - before.center
            );
            assert_eq!(after.pt_per_mm, before.pt_per_mm);
            // Far from every snap line: the job moves with the pointer.
            let moved = b
                .drag(PointerButton::Primary, rect.center(), vec2(24.0, -18.0))
                .unwrap();
            let want = Vec2::new(24.0, 18.0) * (1.0 / after.pt_per_mm);
            assert!(
                moved.distance(want) <= 2.0 * SNAP_PT / after.pt_per_mm,
                "{moved:?} {want:?}"
            );
            assert_eq!(b.st.current(&bed, rect), after, "the view stays");
        }
    }

    #[test]
    fn only_the_grid_and_frame_in_view_are_drawn() {
        assert_eq!(
            grid_lines(-5.0, 35.0, 40.0, 10.0).collect::<Vec<_>>(),
            [10.0, 20.0, 30.0]
        );
        assert_eq!(
            grid_lines(101.5, 103.0, 1000.0, 1.0).collect::<Vec<_>>(),
            [101.0, 102.0, 103.0]
        );
        assert_eq!(grid_lines(60.0, 90.0, 40.0, 10.0).count(), 0);
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(100.0, 100.0));
        let (a, b) = in_view(Pos2::new(-1e6, 50.0), Pos2::new(1e6, 50.0), rect).unwrap();
        assert!(b.x - a.x < 200.0);
        assert!(in_view(Pos2::new(-1e6, 500.0), Pos2::new(1e6, 500.0), rect).is_none());
    }

    /// The pane's placement is one undoable command, and the preview follows.
    #[test]
    fn placing_the_job_is_one_undo_step_and_moves_the_preview() {
        let settings = Settings::default();
        let mut app = AppState::default(); // the demo sketch
        assert!(app.choose_profile(Some("lightburn".into()), &settings));
        app.view.profile_offer = None;
        app.set_machine_preview(true);
        app.sync_machine_profile(&settings);
        let before = job_bounds(&app.view.machine).unwrap();
        let bed = locus_export::profile::find("lightburn", &[])
            .unwrap()
            .bed
            .unwrap();
        let mid = Vec2::new(bed.width_mm / 2.0, bed.height_mm / 2.0);
        let d = mid - (before.min + before.max) * 0.5;
        assert!(app.apply_reporting(&Command::SetPlacement { offset: Some(d) }));
        assert_eq!(app.view.machine_offset, d);
        let after = job_bounds(&app.view.machine).unwrap();
        assert!(((after.min + after.max) * 0.5 - mid).length() < 1e-6);
        assert_eq!(app.undo().as_deref(), Some("Place job on bed"));
        assert_eq!(app.document().placement(), None);
    }

    /// #517: with nothing to place the placement controls are still there,
    /// greyed out, instead of hidden.
    #[test]
    fn placement_controls_stay_when_there_is_nothing_to_place() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let app = AppState::default();
        let mut st = BedView::default();
        let bed = bed(Origin::BottomLeft);
        let out = ctx
            .run_ui(egui::RawInput::default(), |ui| {
                let none = placement_controls(ui, &mut st, &app, Units::Mm, &bed, &[], Vec2::ZERO);
                assert!(none.is_none());
            })
            .cleared();
        let nodes = out.platform_output.accesskit_update.unwrap().nodes;
        for label in ["Centre", "To origin", "Unplace"] {
            let node = nodes
                .iter()
                .find(|(_, n)| n.label() == Some(label))
                .unwrap_or_else(|| panic!("no {label} button"));
            assert!(node.1.is_disabled(), "{label} is enabled");
        }
    }
}

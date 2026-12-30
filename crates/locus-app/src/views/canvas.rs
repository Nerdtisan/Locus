// SPDX-License-Identifier: AGPL-3.0-or-later
//! The canvas view (design §7.3): paints the scene and overlays and turns
//! pointer, touch and key input into tool steps and commands (SPEC §11).

use crate::app::Status;
use crate::dialog::{Answer, Confirm, footer};
use crate::grid;
use crate::hit::{self, BoxMode, Mods};
use crate::infer;
use crate::modify_tool::Modify;
use crate::render::{Emphasis, Frame, Palette};
use crate::settings::{Settings, Units};
use crate::state::AppState;
use crate::tool::ToolEvent;
use crate::tools::{LineHint, Pick, Tool};
use egui::{PointerButton, Pos2, Sense, Stroke};
use locus_doc::Constraint;
use locus_geom::{Aabb, Vec2};

#[cfg(not(target_arch = "wasm32"))]
mod ai;
mod band;
mod bed;
mod blend_gpu;
mod blend_raster;
mod brush_size;
pub(crate) mod calibrate_tool;
mod centres;
#[cfg(test)]
mod contrast;
mod corner_dialog;
mod corner_handle;
pub(crate) mod cover;
pub(crate) mod dialog;
#[cfg(test)]
mod enter_tests;
mod gradient_handles;
mod group_drag;
mod halftone_draw;
pub(crate) mod images;
pub(crate) mod link_view;
mod machine;
mod manipulator;
mod mirror_tool;
mod offset_handle;
mod offset_tool;
mod offsets;
mod ovoid_dialog;
pub(crate) mod paint;
mod path_pattern_tool;
mod path_text_tool;
mod pattern_flags;
mod pattern_labels;
mod pattern_tool;
mod place;
pub(crate) use place::Placing;
pub mod plugin_objects;
mod polygon_dialog;
pub(crate) mod reach;
mod regions;
pub(crate) mod sharp;
mod star_dialog;
mod strokes;
mod text_dialog;
mod width_panel;
mod width_tool;

pub(crate) use band::{draw as draw_band, thin};
pub(crate) use blend_gpu::GpuBlend;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use blend_gpu::check::run as gpu_check;
pub(crate) use blend_raster::BlendRaster;
pub(crate) use brush_size::{SizeDrag, SizeTarget};
pub(crate) use calibrate_tool::CalibrateDraft;
pub(crate) use corner_handle::{CornerHandle, ResizePreview};
pub(crate) use dialog::count;
pub(crate) use gradient_handles::GradientDrag;
pub(crate) use group_drag::{GroupDrag, MoveWithout};
pub(crate) use halftone_draw::{HalftoneLive, HoleCounts};
#[cfg(test)]
pub(crate) use machine::preview_model;
pub(crate) use machine::{
    LEAVE_OUT, LEAVE_OUT_TIP, MachinePath, Preview, UPDATING, hatch_ignored, legend,
    paths as machine_paths, preview_of,
};
pub(crate) use manipulator::moved_shape;
pub(crate) use mirror_tool::MirrorDraft;
pub(crate) use offset_handle::{OffsetArrow, OffsetAxis, OffsetEdit};
pub(crate) use offset_tool::OffsetDraft;
pub(crate) use path_pattern_tool::{BY, By, PathPatternDraft, same_spread};
pub(crate) use path_text_tool::{PathTextDraft, Slide, too_long};
pub(crate) use pattern_flags::{FlagDrag, Flags};
pub(crate) use pattern_tool::PatternDraft;
pub(crate) use regions::RegionUi;
pub(crate) use strokes::StrokeMesh;
pub(crate) use width_tool::WidthDraft;

/// Pick radius while a finger drives the pointer (#251): a fingertip covers
/// far more than a mouse pixel. Mouse and pen keep `HIT_TOL_PT`.
const TOUCH_HIT_TOL_PT: f64 = 14.0;
/// A drag shorter than this is a click, not a box.
const MIN_BOX_PT: f32 = 4.0;
use crate::state::HIT_TOL_PT;

impl AppState {
    /// The refusal banner over the canvas: why, and the driven offer.
    pub(crate) fn refusal_banner(&mut self, ui: &egui::Ui, rect: egui::Rect) {
        let Some(r) = self.doc.refusal.clone() else {
            return;
        };
        let what = if r.as_driven.is_some() {
            "dimension"
        } else {
            "constraint"
        };
        let why = if r.redundant {
            format!(
                "is already implied by the {} highlighted constraint(s)",
                r.constraints.len()
            )
        } else {
            format!(
                "conflicts with the {} highlighted constraint(s)",
                r.constraints.len()
            )
        };
        let (mut add, mut free, mut dismiss) = (false, false, false);
        egui::Area::new(egui::Id::unique("refusal"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.left_top() + egui::vec2(12.0, 12.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    // Wrap clear of the command dialog in the top-right corner.
                    ui.set_max_width((rect.width() - 280.0).max(180.0));
                    ui.colored_label(
                        Palette::themed(ui.ctx(), ui.visuals().dark_mode).conflict,
                        r.message
                            .clone()
                            .unwrap_or_else(|| format!("This {what} {why}, so it was not added.")),
                    );
                    ui.horizontal(|ui| {
                        if r.as_driven.is_some()
                            && ui
                                .button("Add as driven")
                                .on_hover_text(
                                    "A driven (reference) dimension shows the measured value without constraining the sketch",
                                )
                                .clicked()
                        {
                            add = true;
                        }
                        if let Some(m) = &r.without {
                            free = ui
                                .button("Remove what holds it and move")
                                .on_hover_text(format!(
                                    "Removes {} and moves the selection, as one undo step",
                                    m.names
                                ))
                                .clicked();
                        }
                        dismiss = ui.button("Dismiss").clicked();
                    });
                });
            });
        if add && let Some(cmd) = r.as_driven {
            self.doc.refusal = None;
            self.apply_reporting(&cmd);
        } else if free && let Some(m) = r.without {
            self.doc.refusal = None;
            self.doc.notice = None;
            self.move_without(&m);
        } else if dismiss {
            self.doc.refusal = None;
        }
    }

    /// The inline value box (#70).
    pub(crate) fn dimension_editor(&mut self, ui: &egui::Ui, rect: egui::Rect, units: Units) {
        let notice = self.doc.notice.clone();
        let Some(edit) = self.tools.dim_edit.as_mut() else {
            return;
        };
        let id = egui::Id::unique("dim-edit-text");
        let at = self.view.camera.to_screen(edit.at, rect) + egui::vec2(14.0, -34.0);
        let (mut commit, mut cancel) = (false, false);
        egui::Area::new(egui::Id::unique("dim-edit"))
            .order(egui::Order::Foreground)
            .fixed_pos(at)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(edit.what);
                        let out = egui::TextEdit::singleline(&mut edit.text)
                            .id(id)
                            .desired_width(84.0)
                            .show(ui);
                        if edit.fresh {
                            out.response.request_focus();
                            let mut state = out.state.clone();
                            let end = edit.text.chars().count();
                            state
                                .cursor
                                .set_char_range(Some(egui::text::CCursorRange::two(
                                    egui::text::CCursor::new(0),
                                    egui::text::CCursor::new(end),
                                )));
                            state.store(ui.ctx(), id);
                            edit.fresh = false;
                        } else if out.response.lost_focus() {
                            if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                commit = true;
                            } else {
                                cancel = true;
                            }
                        }
                        ui.weak(if edit.angle { "°" } else { units.label() });
                    });
                    if let Some(msg) = &notice {
                        ui.colored_label(ui.visuals().error_fg_color, msg);
                    }
                });
            });
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            cancel = true;
        }
        if commit && let Some(mut edit) = self.tools.dim_edit.take() {
            if !self.commit_dimension(&edit, units) {
                // Keep the box open, with the error beneath it.
                edit.fresh = false;
                // Enter gave up the focus, and a box without it reads as
                // clicked away from on the next frame: take it back.
                ui.memory_mut(|m| m.request_focus(id));
                self.tools.dim_edit = Some(edit);
            }
        } else if cancel {
            self.tools.dim_edit = None;
        }
    }

    pub fn canvas_ui(&mut self, ui: &mut egui::Ui, settings: &Settings, status: &mut Status) {
        let (resp, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
        let resp = crate::theme::named(resp, "Drawing");
        self.view.canvas_id = Some(resp.id);
        // What is drawn, in one sentence, for a screen reader (#642).
        if self.view.summary.0 != self.doc.scene_stamp
            || self.view.summary.1 != Some(settings.units)
        {
            self.view.summary = (
                self.doc.scene_stamp,
                Some(settings.units),
                crate::views::objects::drawing_summary(self, settings.units),
            );
        }
        let summary = self.view.summary.2.clone();
        ui.ctx()
            .accesskit_node_builder(resp.id, |n| n.set_description(summary));
        self.announce_machine(ui);
        // Ctrl+F6 arrived here, or the canvas was clicked: it holds the
        // keyboard focus (#642), so its keys work.
        crate::theme::no_focus_ring(ui.ctx(), resp.id);
        if std::mem::take(&mut self.view.focus_canvas) || resp.clicked() || resp.drag_started() {
            resp.request_focus();
        }
        let rect = resp.rect;
        let dark = ui.visuals().dark_mode;
        // Only the Select tool follows the pointer over lines and areas. A
        // change of tool drops what was hovered, or its tint would stay on
        // while another tool draws.
        let in_use = (self.tool(), self.modify());
        if self.tools.hover_for.replace(in_use) != Some(in_use) {
            self.selection.hover = None;
            self.selection.regions.hover = None;
        }
        // The user's view settings (design §2.4): the navigation bar, View
        // menu and palette change them in `Settings`; hiding construction
        // takes it out of the scene, so picking skips it too.
        if settings.display != self.view.display {
            let rebuild = settings.display.construction != self.view.display.construction;
            self.view.display = settings.display;
            if rebuild {
                self.rebuild();
            }
        }
        let display = self.view.display;
        let pal = Palette::themed(ui.ctx(), dark);
        painter.rect_filled(rect, 0.0, pal.background);

        // A fit follows the canvas size only until the person does something
        // or the drawing is edited: the web canvas is not at its final size
        // on the first frames, but a panel resized later must leave the zoom
        // and centre alone (#914).
        self.view.used |= ui.input(|i| {
            i.pointer.any_pressed()
                || i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::Key { pressed: true, .. }))
        });
        let fitted = self.view.fit_size.x > 10.0;
        if fitted && (self.view.used || self.undo_label().is_some()) {
            self.view.auto_fit = false;
        }
        if self.view.auto_fit && rect.size() != self.view.fit_size && rect.width() > 10.0 {
            let (lo, hi) = self.fit_box();
            self.view.camera.fit(lo, hi, rect);
            // A fit asked for later (open, New, Fit) happens once.
            self.view.auto_fit = !self.view.used;
        }
        self.view.fit_size = rect.size();
        if rect.width() > 10.0
            && let Some(b) = self.view.reveal.take()
        {
            self.view.camera.reveal(b.min, b.max, rect);
        }

        // Touch: a second finger turns the sequence into a pinch/pan gesture
        // and keeps every tool out of it (#250, epic #30).
        let now = ui.input(|i| i.time);
        let step = ui.input(|i| self.view.touches.update(&i.events, now));
        let suppress = step.suppress;
        self.view.tol_pt = if self.view.touches.coarse(now) {
            TOUCH_HIT_TOL_PT
        } else {
            HIT_TOL_PT
        };
        // Never tighter than the snap ring itself (#662).
        self.view.close_pt = settings
            .drawing
            .close_distance_pt()
            .map(|pt| pt.max(self.view.tol_pt));
        if let Some(due) = self.view.touches.long_press_due(now) {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f64(due + 0.01));
        }
        if let Some(p) = step.long_press {
            self.open_marking(p, rect, false, now);
        }
        // Right-click opens the marking menu (design §3.1, §4, #290), or a
        // constraint symbol's own menu when it lands on one (#329).
        if !suppress
            && resp.hovered()
            && let Some(p) = ui.input(|i| {
                i.pointer
                    .button_pressed(PointerButton::Secondary)
                    .then(|| i.pointer.press_origin())
                    .flatten()
            })
        {
            match self.glyph_at(p) {
                Some((id, _)) => self.view.glyph_menu = Some((id, p)),
                None => self.open_marking(p, rect, true, now),
            }
        }
        let gesture = if self.view.touches.gesture_allowed() {
            ui.input(|i| i.multi_touch())
        } else {
            None
        };
        if let Some(g) = gesture {
            self.view
                .camera
                .gesture(g.center_pos, g.zoom_delta as f64, g.translation_delta, rect);
            self.view.auto_fit = false;
        }

        // Zoom about the cursor; middle-drag or Space + drag pans (design §3.1).
        let space = ui.input(|i| i.key_down(egui::Key::Space));
        let hover = resp.hover_pos();
        if let Some(hp) = hover.filter(|_| !suppress) {
            let (scroll, zoom) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            let factor = zoom as f64 * (scroll as f64 * 0.0025).exp();
            if factor != 1.0 {
                self.view.camera.zoom_about(hp, factor, rect);
                self.view.auto_fit = false;
            }
        }
        let pan = space || self.view.pan_mode;
        if self.view.pan_mode {
            if resp.hovered() {
                ui.ctx().set_cursor_icon(if resp.dragged() {
                    egui::CursorIcon::Grabbing
                } else {
                    egui::CursorIcon::Grab
                });
            }
            // Esc leaves Pan, as it leaves any tool, and is used up: a
            // panel behind it keeps what it was doing (#1006).
            if self.view.esc_here
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            {
                self.view.pan_mode = false;
            }
        }
        if resp.dragged_by(PointerButton::Middle)
            || (pan && resp.dragged_by(PointerButton::Primary))
        {
            self.view.camera.pan_points(resp.drag_delta());
            self.view.auto_fit = false;
        }

        if suppress {
            self.abandon_pointer_action();
        }
        self.view.pointer_over = resp.hovered();
        self.view.esc_here = esc_here(ui.ctx(), &resp);
        self.view.rect = rect;
        self.keep_tab_for_fields(ui, &resp);
        // Esc puts the eyedropper away, before it does anything else (#921).
        if self.tools.trace.dropping()
            && !ui.ctx().egui_wants_keyboard_input()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.tools.trace.stop_dropping();
        }
        self.canvas_keys(ui, &resp, settings.units);
        self.show_wanted_handles();
        if suppress || pan || self.view.marking.is_some() {
            // A gesture, a pan or the marking menu: no tool sees the pointer.
            self.tools.trace.swatch_off();
            if pan && !suppress && self.view.marking.is_none() {
                self.enter_while_panning(ui, &resp, settings.units);
            }
        } else if self.tools.trace.dropping() {
            self.dropper_input(ui, &resp, rect);
        } else if let Some(mode) = self.transform_mode() {
            self.transform_input(ui, &resp, rect, settings.units, mode);
        } else if let Some(circular) = self.pattern_kind() {
            self.pattern_input(ui, &resp, rect, settings.units, circular);
            self.refresh_pattern_preview(circular, settings.units);
        } else if self.modify() == Some(Modify::PatternOnPath) {
            if !self.flag_pointer(ui, &resp, rect, settings.units) {
                self.path_pattern_input(ui, &resp, rect, settings.units);
            }
            // A dragged flag draws its own copies: one rebuild a frame.
            if self.tools.pattern_flag.is_none() {
                self.refresh_path_pattern_preview(settings.units);
            }
        } else if self.modify() == Some(Modify::Calibrate) {
            self.calibrate_input(ui, &resp, rect, settings.units);
        } else if self.modify() == Some(Modify::TextOnPath) {
            self.path_text_input(ui, &resp, rect);
        } else if self.modify() == Some(Modify::Width) {
            self.width_input(ui, &resp, rect);
        } else if self.modify() == Some(Modify::Mirror) {
            self.mirror_input(ui, &resp, rect, settings.units);
            self.refresh_mirror_preview();
        } else if self.modify().is_some() {
            let used = match self.modify() {
                Some(Modify::Offset) => {
                    let used = self.offset_pointer(ui, &resp, rect, settings.units)
                        || self.offset_edit_pointer(ui, &resp, rect);
                    if !used {
                        self.offset_note_click(&resp, rect);
                    }
                    used
                }
                Some(m) if m.takes_two() => self.corner_pointer(ui, &resp, rect, m, settings.units),
                _ => false,
            };
            if !used {
                self.modify_input(ui, &resp, rect, settings.units);
            }
            self.refresh_offset_preview(settings.units);
            if let Some(m) = self.modify().filter(|m| m.takes_two()) {
                self.start_pending_corner_edit(settings.units);
                self.refresh_corner_resize(m, settings.units);
            }
        } else if self.tool() == Tool::Select {
            // A gradient's handles (#436) and an existing offset's arrow
            // (#444) take their drags first.
            if !self.brush_size_pointer(ui, &resp, rect)
                && !self.gradient_pointer(ui, &resp, rect)
                && !self.offset_edit_pointer(ui, &resp, rect)
                && !self.flag_pointer(ui, &resp, rect, settings.units)
            {
                self.offset_note_click(&resp, rect);
                self.pick_and_select(ui, &resp, rect, settings.units, true);
            }
        } else if self.tool() == Tool::Paint {
            self.paint_input(ui, &resp, rect, settings.expand_tol);
        } else {
            self.tool_input(ui, &resp, rect, settings);
        }

        self.brush_drop_input(ui, rect);
        self.refresh_offset_edit();
        self.refresh_pattern_flags(&resp, rect, settings.units);
        self.sync_machine_profile(settings);
        let painter = painter.with_clip_rect(rect);
        if display.grid {
            grid::draw(&painter, &self.view.camera, rect, dark);
        }
        self.refresh_blend(ui.ctx(), rect, settings);
        self.refresh_cover(settings.display.fills);
        // Reference images under everything else (#390).
        self.draw_images(ui.ctx(), &painter, rect, dark);
        self.draw_trace_backdrop(&painter, rect, &pal);
        let pointer = hover.map(|p| self.view.camera.to_world(p, rect));
        self.wake_centres(pointer);
        let frame = Frame {
            painter: &painter,
            view: &self.view.camera,
            rect,
            pal,
            units: settings.units,
        };
        let (hovered, lit_shape) = self.offset_hover();
        let selection = &self.selection.items;
        let highlight = &self.selection.highlight;
        let drop_path = &self.selection.drop_path;
        let replaced = &self.doc.scene.replaced;
        let unstroked = &self.doc.scene.unstroked;
        let hidden_sources = &self.doc.scene.hidden_sources;
        let (flag_constraints, flag_entities) = self.flagged();
        self.draw_regions(&painter, rect, dark);
        self.draw_bed(&painter, rect, dark, settings);
        self.draw_stroke_preview(&frame);
        self.draw_stroke_guides(&frame, ui.ctx());
        let dragged_away = self.flag_hidden();
        let emphasis = |item: &crate::scene::Item| {
            if item.asleep || dragged_away.contains(&item.id) {
                Emphasis::Hidden
            } else if flag_entities.contains(&item.id) {
                Emphasis::Conflict
            } else if selection.contains(item.id) {
                Emphasis::Selected
            } else if hovered == Some(item.id)
                || highlight.contains(&item.id)
                || drop_path.contains(&item.id)
            {
                Emphasis::Hover
            } else if (!display.points || item.derived_point)
                && item.handle.is_none()
                && matches!(item.shape, crate::scene::Shape::Point(_))
            {
                Emphasis::Hidden
            } else if !display.hidden_outlines && hidden_sources.contains(&item.id) {
                // Gone with the joined outline they made (#878).
                Emphasis::Hidden
            } else if replaced.curves.contains(&item.id) || replaced.kept.contains_key(&item.id) {
                Emphasis::Replaced
            } else if unstroked.contains(&item.id) {
                // Hover and selection show it whatever the toggle (#698).
                if display.hidden_outlines {
                    Emphasis::Unstroked
                } else {
                    Emphasis::Hidden
                }
            } else {
                Emphasis::None
            }
        };
        self.view.drawn = frame.draw_items(
            &self.doc.scene,
            emphasis,
            display.hidden_outlines,
            &self.view.cover,
        );
        self.draw_region_rims(&painter, rect, dark);
        // Over the sketch (#423): a Draw or uncompensated Cut path lies on
        // its sketch line, so drawn underneath it would never show.
        self.draw_machine(&painter, rect, dark);
        self.draw_joint_marks(&frame);
        let doc = self.doc.sketcher.document();
        let guides: Vec<(Vec2, Vec2)> = self
            .selection
            .handles
            .iter()
            .filter_map(|id| doc.cubic(*id))
            .flat_map(|c| [(c.p0, c.c0), (c.p1, c.c1)])
            .collect();
        frame.draw_handle_guides(&guides);
        frame.draw_handles(&self.doc.scene, emphasis);
        self.draw_trace_preview(&frame);
        let hot = hover
            .filter(|_| self.view.marking.is_none())
            .and_then(|p| self.glyph_at(p));
        let show = crate::render::Show {
            dimensions: display.dimensions,
            symbols: display.constraints,
        };
        let annots =
            frame.draw_annotations(&self.doc.scene, &flag_constraints, hot.map(|g| g.0), show);
        self.view.dim_rects = annots.dims;
        self.view.glyph_rects = annots.glyphs;
        // Hovering a symbol names it, like the CONSTRAIN group (#329).
        if let Some((_, symbol)) = hot
            && self.view.glyph_menu.is_none()
        {
            resp.clone()
                .on_hover_text_at_pointer(format!("{} constraint", symbol.name));
        }
        self.draw_tool_overlay(&frame, &painter);
        self.draw_swatch(&painter, rect);
        self.draw_group_drag(&frame);
        if let Some(mode) = self.transform_mode() {
            self.draw_manipulator(&frame, mode);
        }
        if let Some(m) = self.modify().filter(|m| m.takes_two()) {
            self.draw_corner_preview(&frame, m);
            self.draw_corner_handles(&frame, m);
        }
        frame.draw_lit(&lit_shape);
        frame.draw_marks_over(&self.doc.scene, emphasis, &lit_shape);
        self.draw_offset_draft(&frame);
        self.draw_offset_edit(&frame);
        if self.modify() == Some(Modify::Width) {
            self.draw_width(&frame, hover);
        }
        if self.modify() == Some(Modify::PatternOnPath) {
            self.draw_path_pattern(&frame);
        }
        if let Some(circular) = self.pattern_kind() {
            self.draw_pattern_draft(&frame, circular);
        }
        if self.modify() == Some(Modify::Mirror) {
            self.draw_mirror_draft(&frame);
        }
        if self.modify() == Some(Modify::Calibrate) {
            self.draw_calibrate_draft(&frame, settings.units);
        }
        if self.modify() == Some(Modify::TextOnPath) {
            self.draw_path_pick(&frame);
        }
        self.draw_slide(&frame);
        self.draw_pattern_flags(&frame);
        self.draw_gradient_handles(&frame);
        self.draw_brush_size_handle(&frame);
        // A box whose tool went away while it was held goes with the button.
        if !left_held(ui) {
            self.view.rubber = None;
        }
        if let (Some(start), Some(now)) = (self.view.rubber, drag_pos(ui)) {
            let start = self.view.camera.to_screen(start, rect);
            draw_rubber_band(&painter, &pal, start, now);
        }
        if display.rulers {
            grid::rulers(&painter, &self.view.camera, rect);
        }
        self.draw_offset_labels(&painter, rect, dark, settings.units);
        self.draw_pattern_labels(&painter, rect, dark, settings.units);
        self.dimension_editor(ui, rect, settings.units);
        self.refusal_banner(ui, rect);
        if let Some(mode) = self.transform_mode() {
            self.transform_dialog(ui, rect, mode, settings.units);
        }
        if let Some(m) = self.modify().filter(|m| m.takes_two()) {
            self.corner_dialog(ui, rect, m, settings.units);
        }
        if self.modify() == Some(Modify::Offset) {
            self.offset_dialog(ui, rect, settings.units);
        }
        if self.modify() == Some(Modify::PatternOnPath) {
            self.path_pattern_dialog(ui, rect, settings.units);
        }
        if let Some(circular) = self.pattern_kind() {
            self.pattern_dialog(ui, rect, circular, settings.units);
        }
        if self.modify() == Some(Modify::Mirror) {
            self.mirror_dialog(ui, rect);
        }
        self.polygon_dialog(ui, rect);
        self.star_dialog(ui, rect);
        self.ovoid_dialog(ui, rect);
        if self.modify() == Some(Modify::Width) {
            self.width_panel(ui, rect);
        }
        if self.modify() == Some(Modify::Calibrate) {
            self.calibrate_dialog(ui, rect, settings.units);
        }
        if self.modify() == Some(Modify::TextOnPath) {
            self.path_text_dialog(ui, rect);
        }
        self.text_dialog(ui, rect);
        self.glyph_menu(ui);
        self.delete_prompt(ui, rect);

        status.cursor = hover.map(|p| self.view.camera.to_world(p, rect));
        status.extent_mm = self.view.camera.extent_mm(rect);
        status.grid = grid::label(grid::minor_step(self.view.camera.pt_per_mm).0);
    }

    /// Asks before a delete that also removes recipes built on the
    /// selection (#365). Enter and Esc cancel; deleting takes a click or the
    /// Delete key (#517).
    fn delete_prompt(&mut self, ui: &egui::Ui, rect: egui::Rect) {
        let Some((_, n)) = self.tools.pending_delete else {
            return;
        };
        let mut answer = None;
        egui::Area::new(egui::Id::unique("delete-prompt"))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::CENTER_CENTER)
            .fixed_pos(rect.center())
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_max_width(320.0);
                    ui.label(if n == 1 {
                        "Deleting this also removes the offset or pattern built on it.".to_owned()
                    } else {
                        format!(
                            "Deleting this also removes the {n} offsets and patterns built on it."
                        )
                    });
                    ui.weak("It is one step: Undo brings everything back.");
                    let kind = Confirm::Destructive;
                    answer = footer(ui, "Delete", "Cancel", kind, Ok(()));
                });
            });
        // The Delete key that asked for this mustn't answer it, so only
        // from the next frame on.
        // By the main window's count: this one may have been closed (#847).
        let frame = ui.ctx().cumulative_frame_nr_for(egui::ViewportId::ROOT);
        let id = egui::Id::unique("delete-prompt-asked");
        let asked = ui.data_mut(|d| {
            let seen = d.get_temp::<(u64, u64)>(id);
            // A gap means this is a new prompt.
            let first = seen.filter(|(_, last)| *last + 1 >= frame);
            let first = first.map_or(frame, |(first, _)| first);
            d.insert_temp(id, (first, frame));
            first
        });
        if frame > asked
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Delete))
        {
            answer = Some(Answer::Confirm);
        }
        if let Some(answer) = answer {
            self.confirm_delete(answer == Answer::Confirm);
        }
    }

    /// The constraint symbol under screen point `p`, as drawn last frame.
    fn glyph_at(&self, p: Pos2) -> Option<(locus_doc::ConstraintId, crate::scene::Symbol)> {
        self.view
            .glyph_rects
            .iter()
            .rev()
            .find(|(_, _, r)| r.contains(p))
            .map(|&(id, symbol, _)| (id, symbol))
    }

    /// A constraint symbol's right-click menu (#329, Fusion: Delete). The
    /// deletion goes through the command API as one undo step (SPEC §11).
    fn glyph_menu(&mut self, ui: &egui::Ui) {
        let Some((id, at)) = self.view.glyph_menu else {
            return;
        };
        let Some(symbol) = self
            .doc
            .sketcher
            .document()
            .constraints()
            .get(&id)
            .and_then(crate::scene::glyph_symbol)
        else {
            // Gone (undone, or deleted elsewhere): nothing to offer.
            self.view.glyph_menu = None;
            return;
        };
        let mut delete = false;
        let area = egui::Area::new(egui::Id::unique("glyph_menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(at)
            .show(ui.ctx(), |ui| {
                egui::Frame::menu(ui.style()).show(ui, |ui| {
                    ui.weak(format!("{} constraint", symbol.name));
                    ui.separator();
                    delete = ui.button("Delete").clicked();
                });
            });
        let pressed_elsewhere = ui.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !area.response.rect.contains(p))
        });
        let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
        if delete {
            self.apply_reporting(&locus_doc::Command::RemoveConstraint { id });
        }
        // The press that opened the menu is this frame's own; keep it.
        let opening = ui.input(|i| i.pointer.button_pressed(PointerButton::Secondary))
            && ui.input(|i| i.pointer.press_origin()) == Some(at);
        if delete || escape || (pressed_elsewhere && !opening) {
            self.view.glyph_menu = None;
        }
    }

    /// Right-click or long press (design §3.1, §4; #251, #290): in Select,
    /// the thing under the pointer is selected first (unless it already is),
    /// then the marking menu opens there.
    pub(crate) fn open_marking(&mut self, at: Pos2, rect: egui::Rect, held: bool, now: f64) {
        if self.tool() == Tool::Select && self.modify().is_none() {
            let tol = self.pick_tol();
            let w = self.view.camera.to_world(at, rect);
            if let Some(id) = hit::pick(&self.doc.scene.items, w, tol)
                && !self.selection.items.contains(id)
            {
                self.selection.items.set_all([id]);
            }
        }
        self.view.marking = Some(crate::state::Marking {
            at,
            held,
            since: now,
            keys: false,
        });
    }

    /// Sticky on-screen Shift / Ctrl for touch selection (#251). Shown once
    /// a touch screen has been used; mouse sessions never see it.
    pub fn touch_modifiers_ui(&mut self, ui: &mut egui::Ui) {
        if !ui.input(|i| i.has_touch_screen()) {
            return;
        }
        ui.separator();
        ui.toggle_value(&mut self.view.touch_add, "Add")
            .on_hover_text("On-screen Shift: tapping adds to the selection");
        ui.toggle_value(&mut self.view.touch_toggle, "Toggle")
            .on_hover_text("On-screen Ctrl: tapping toggles selection membership");
    }

    /// A second finger landed: put back whatever the first one had started
    /// (a drag, a box, a pen handle) so the gesture can't edit anything.
    pub(crate) fn abandon_pointer_action(&mut self) {
        if self.tools.dragging {
            self.doc.sketcher.cancel_drag();
            self.tools.dragging = false;
            self.rebuild();
        }
        self.flag_cancel();
        self.view.rubber = None;
        self.tools.pen = None;
        self.selection.hover = None;
    }

    /// The View snap options at the current zoom (#647: shared by the
    /// drawing tools and point drags).
    pub(crate) fn snap_options(&self, auto: bool) -> infer::Options {
        let d = self.view.display;
        infer::Options {
            enabled: auto,
            tol: self.view.tol_pt / self.view.camera.pt_per_mm,
            geometry: d.snap_geometry,
            curves: d.snap_curves,
            // The minor grid step the user sees (status bar "Grid …").
            grid: d
                .snap_grid
                .then(|| grid::minor_step(self.view.camera.pt_per_mm).0),
        }
    }

    /// What the cursor designates for the active tool: snapped onto a point,
    /// or with inferred constraints (#68, #69). Holding Alt suppresses
    /// inference for the moment, like the global toggle.
    pub(crate) fn designate(&self, world: Vec2, auto: bool) -> Pick {
        let opts = self.snap_options(auto);
        let snap = self.tools.host.tool().snap();
        // Close the shape near its start, when the user turned that on
        // (#662): it wins over every other snap, the grid included.
        if let (Some(pt), Some(first)) = (self.view.close_pt, snap.close)
            && let Some(pos) = self.doc.scene.items.iter().find_map(|i| match i.shape {
                crate::scene::Shape::Point(p) if i.id == first => Some(p),
                _ => None,
            })
            && world.distance(pos) <= pt / self.view.camera.pt_per_mm
        {
            return Pick::at_point(pos, first);
        }
        let anchor = snap.anchor.map(|(pos, point)| infer::Anchor { pos, point });
        let pick = infer::infer(
            &self.doc.scene.items,
            opts,
            snap.kind,
            anchor,
            snap.curve,
            world,
        );
        // Measure reads what it snaps to and ties nothing to it.
        if snap.kind == Tool::Measure {
            pick
        } else {
            self.unjoined(pick)
        }
    }

    /// A snap without the joins the document would refuse: an offset's or
    /// plugin's output gives the position only (#993), and so does a curve
    /// that can't hold a point (#1000). Drawing tools and drags both pass
    /// their snaps through here.
    pub(crate) fn unjoined(&self, mut pick: Pick) -> Pick {
        let snapped = pick.point.is_some()
            || pick.on_curve.is_some()
            || pick.midpoint_of.is_some()
            || pick.line.is_some()
            || pick.host.is_some();
        if !snapped {
            return pick;
        }
        let doc = self.doc.sketcher.document();
        let made = doc.constraint_free_instances();
        let own = |id: Option<locus_doc::EntityId>| id.filter(|e| !made.contains(e));
        // Nor can a point be held on a Bézier (#1000).
        let holds = |id: Option<locus_doc::EntityId>| {
            own(id).filter(|e| {
                doc.entity(*e)
                    .is_some_and(|e| Constraint::POINT_ON.contains(&e.geom.kind()))
            })
        };
        pick.point = own(pick.point);
        pick.midpoint_of = own(pick.midpoint_of);
        pick.on_curve = holds(pick.on_curve);
        pick.on_curve2 = holds(pick.on_curve2);
        if pick.on_curve.is_none() {
            pick.on_curve = pick.on_curve2.take();
        }
        pick.line = pick.line.filter(|hint| match hint {
            LineHint::Tangent(e)
            | LineHint::TangentTo(e)
            | LineHint::Perpendicular(e)
            | LineHint::Parallel(e) => !made.contains(e),
            LineHint::Horizontal | LineHint::Vertical => true,
        });
        // A tangent arc still leaves in the output's direction.
        if let Some(host) = &mut pick.host {
            host.curve = own(host.curve);
        }
        pick
    }

    /// Clicks, typed values and keys while a drawing tool is active (#68).
    pub(crate) fn tool_input(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        rect: egui::Rect,
        settings: &Settings,
    ) {
        self.selection.hover = None;
        let auto = settings.auto_constrain && !ui.input(|i| i.modifiers.alt);
        self.tools.cursor = resp
            .hover_pos()
            .map(|p| self.designate(self.view.camera.to_world(p, rect), auto));
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        // A half-drawn shape is also finished or dropped by a drawing that has
        // the keyboard, wherever the pointer is (#854).
        if resp.hovered()
            || (resp.has_focus() && self.is_drawing())
            || (self.view.esc_here && ui.input(|i| i.key_pressed(egui::Key::Escape)))
            || !self.tools.typed.is_empty()
        {
            self.tool_keys(ui, settings.units);
        }
        if self.tool() == Tool::Bezier {
            self.pen_drag(ui, resp, rect, auto, settings.units);
        }
        if resp.clicked_by(PointerButton::Primary)
            && let Some(pick) = self.tools.cursor
        {
            self.tool_event(ToolEvent::Click(pick), None, settings.units);
            self.tools.typed.clear();
        }
    }

    /// A brush dragged from the Brushes pane (#613, design §5): the path
    /// under the pointer is drawn as hovered, and letting go over it selects
    /// that path for the pane to draw with the brush, as a click on the
    /// brush draws the selection: one undo step. Esc drops the brush. From
    /// the pane's own window, that window says where the pointer is.
    fn brush_drop_input(&mut self, ui: &egui::Ui, rect: egui::Rect) {
        self.selection.drop_path.clear();
        let ctx = ui.ctx();
        let (pick, pointer, released) = if let Some(far) = self.view.far_brush.take() {
            (far.pick, Some(far.at), far.released)
        } else {
            let Some(drag) = egui::DragAndDrop::payload::<crate::views::brushes::BrushDrag>(ctx)
            else {
                return;
            };
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                egui::DragAndDrop::clear_payload(ctx);
                return;
            }
            let released = ui.input(|i| i.pointer.any_released());
            (drag.0, ctx.pointer_latest_pos(), released)
        };
        // Over the canvas itself, not a window above it.
        let Some(p) =
            pointer.filter(|p| rect.contains(*p) && ctx.layer_id_at(*p) == Some(ui.layer_id()))
        else {
            return;
        };
        let tol = self.view.tol_pt / self.view.camera.pt_per_mm;
        let w = self.view.camera.to_world(p, rect);
        let Some(id) = hit::pick_curve(&self.doc.scene.items, w, tol) else {
            return;
        };
        let chain = self.chain_of(id);
        let path = if chain.is_empty() { vec![id] } else { chain };
        ctx.set_cursor_icon(egui::CursorIcon::Copy);
        if released {
            egui::DragAndDrop::clear_payload(ctx);
            self.selection.items.set_all(path);
            self.view.dropped_brush = Some(pick);
        } else {
            self.selection.drop_path = path.into_iter().collect();
        }
    }

    /// Clicks for the modify tools (SPEC §6.2): the curve under the pointer is
    /// trimmed, extended or broken as one undo step, and any constraint the
    /// step removes is named in the status bar (SPEC §4 rule 5).
    pub(crate) fn modify_input(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        rect: egui::Rect,
        units: Units,
    ) {
        let tol = self.view.tol_pt / self.view.camera.pt_per_mm;
        let at = resp.hover_pos().map(|p| self.view.camera.to_world(p, rect));
        self.selection.hover = at.and_then(|w| hit::pick_curve(&self.doc.scene.items, w, tol));
        self.tools.offset_at = at;
        // Esc drops a picked corner or offset first, then leaves the tool.
        if self.view.esc_here && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            if !self.corner_esc() && !self.offset_esc() {
                self.tool_event(ToolEvent::Esc, None, units);
            }
            return;
        }
        if resp.hovered() {
            ui.ctx().set_cursor_icon(if self.selection.hover.is_some() {
                egui::CursorIcon::PointingHand
            } else {
                egui::CursorIcon::Default
            });
        }
        if dialog::at_canvas(resp) {
            if (self.tools.corner_pick.is_some() || self.tools.corner_edit.is_some())
                && ui.input(|i| i.key_pressed(egui::Key::Enter))
            {
                if let Some(m) = self.modify() {
                    self.corner_ok(m, units);
                }
                return;
            }
            if self.tools.offset_draft.is_some() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                self.offset_ok(units);
                return;
            }
        }
        if !resp.clicked_by(PointerButton::Primary) {
            return;
        }
        if let Some(w) = at {
            let hover = self.selection.hover;
            self.tool_event(ToolEvent::Click(Pick::free(w)), hover, units);
        }
    }

    /// Click-drag with the pen: the press places the anchor, the drag pulls
    /// out its handle and the release commits the curve (#160).
    pub(crate) fn pen_drag(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        rect: egui::Rect,
        auto: bool,
        units: Units,
    ) {
        // A press of another button mid-drag moves egui's press: not a start.
        if self.tools.pen.is_none()
            && resp.drag_started_by(PointerButton::Primary)
            && let Some(o) = ui.input(|i| i.pointer.press_origin())
        {
            let pick = self.designate(self.view.camera.to_world(o, rect), auto);
            self.tools.pen = Some((pick, pick.pos));
        }
        if left_held(ui)
            && let (Some((pick, _)), Some(p)) = (self.tools.pen, drag_pos(ui))
        {
            self.tools.pen = Some((pick, self.view.camera.to_world(p, rect)));
        }
        if !left_held(ui)
            && let Some((pick, now)) = self.tools.pen.take()
        {
            self.tool_event(
                ToolEvent::Drag {
                    from: pick,
                    to: now,
                },
                None,
                units,
            );
            self.tools.typed.clear();
        }
    }

    /// Tab belongs to the heads-up fields while a shape is being sized
    /// (#334, #744). egui reads Tab for keyboard navigation before any
    /// widget runs, so `tool_keys` consuming it is too late: the canvas
    /// holds the focus, and says Tab is its own, for as long as that goes
    /// on. A field or button that has the focus already keeps it.
    fn keep_tab_for_fields(&self, ui: &egui::Ui, resp: &egui::Response) {
        let drawing = self.is_drawing();
        if drawing && resp.hovered() && ui.memory(|m| m.focused().is_none()) {
            resp.request_focus();
        }
        if resp.has_focus() {
            // The arrows are the canvas's too (pan, #642), or egui would
            // move the focus away with them.
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    resp.id,
                    egui::EventFilter {
                        tab: drawing,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        // Esc is the tool's or the selection's first (egui
                        // would drop the focus instead), and lets go once
                        // there is neither.
                        escape: drawing
                            || self.tool() != Tool::Select
                            || self.modify().is_some()
                            || self.view.pan_mode
                            || self.selection.regions.combine.is_some()
                            || self.selection.items.iter().next().is_some(),
                    },
                );
            });
        }
    }

    /// Panning takes the pointer from the tools, not Enter: whatever panel
    /// is waiting for it still gets it (#1006).
    fn enter_while_panning(&mut self, ui: &egui::Ui, resp: &egui::Response, units: Units) {
        let typing = self.transform_mode().is_some() && !self.tools.typed.is_empty();
        let waits = dialog::takes_keys(ui.ctx(), dialog::at_canvas(resp)) || typing;
        if !waits || !ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)) {
            return;
        }
        if let Some(mode) = self.transform_mode() {
            self.transform_enter(mode, units);
        } else if let Some(circular) = self.pattern_kind() {
            self.pattern_ok(circular, units);
        } else {
            match self.modify() {
                Some(Modify::PatternOnPath) => {
                    self.path_pattern_ok(units);
                }
                Some(Modify::Calibrate) => {
                    self.calibrate_ok(units);
                }
                Some(Modify::Mirror) => {
                    self.mirror_ok();
                }
                Some(m) if self.tools.corner_pick.is_some() || self.tools.corner_edit.is_some() => {
                    self.corner_ok(m, units);
                }
                Some(_) if self.tools.offset_draft.is_some() => {
                    self.offset_ok(units);
                }
                None if self.selection.regions.combine.is_some() => self.finish_combine(),
                _ => {}
            }
        }
    }

    /// The drawing area's own keys, for whoever has it focused (#642):
    /// with something selected the arrows nudge it (1 mm, Shift 10 mm; one
    /// undo step per press), otherwise they pan the view; Alt + arrows
    /// always pan (Shift: further). `+` and `-` zoom, `]` and `[` pick the
    /// next and previous object, Enter opens the Move values for the
    /// selection and Esc clears it. Plain keys, so only while the canvas
    /// itself has the focus, and never while a draw tool is taking typed
    /// values.
    fn canvas_keys(&mut self, ui: &egui::Ui, resp: &egui::Response, units: Units) {
        use egui::{Key, Modifiers};
        if !resp.has_focus() || self.is_drawing() || !self.tools.typed.is_empty() {
            return;
        }
        // A drag in progress owns Esc (it puts everything back) and the
        // arrows; a click now focuses the canvas, so this is common.
        if ui.input(|i| i.pointer.any_down()) {
            return;
        }
        if self.view.marking.is_some() {
            return;
        }
        /// Screen points per pan press, and millimetres per nudge.
        const STEP: f32 = 40.0;
        const NUDGE_MM: f64 = 1.0;
        let take = |keys: &[Key]| {
            ui.input_mut(|i| {
                keys.iter()
                    .map(|k| {
                        i.count_and_consume_key(Modifiers::NONE, *k)
                            + i.count_and_consume_key(Modifiers::SHIFT, *k)
                    })
                    .sum::<usize>()
            })
        };
        // Presses of one arrow as (plain, shift, alt, alt+shift).
        let arrow = |key: Key| {
            ui.input_mut(|i| {
                let alt_shift = Modifiers::ALT | Modifiers::SHIFT;
                // The most specific first: a pattern without Shift still
                // matches a press that has it.
                let (alt_shift_n, shift_n) = (
                    i.count_and_consume_key(alt_shift, key),
                    i.count_and_consume_key(Modifiers::SHIFT, key),
                );
                let alt_n = i.count_and_consume_key(Modifiers::ALT, key);
                [
                    i.count_and_consume_key(Modifiers::NONE, key),
                    shift_n,
                    alt_n,
                    alt_shift_n,
                ]
            })
        };
        let (left, right) = (arrow(Key::ArrowLeft), arrow(Key::ArrowRight));
        let (up, down) = (arrow(Key::ArrowUp), arrow(Key::ArrowDown));
        let sel: Vec<_> = self.selection.items.iter().collect();
        // Alt always pans; without a selection every arrow does.
        let pan_of = |c: [usize; 4]| {
            let (plain, shift) = if sel.is_empty() {
                (c[0] + c[2], c[1] + c[3])
            } else {
                (c[2], c[3])
            };
            (plain as f32 + 4.0 * shift as f32) * STEP
        };
        let nudge_of = |c: [usize; 4]| {
            if sel.is_empty() {
                0.0
            } else {
                (c[0] as f64 + 10.0 * c[1] as f64) * NUDGE_MM
            }
        };
        // Pan the view the way the arrow points: the drawing moves the
        // other way.
        let dx = pan_of(left) - pan_of(right);
        let dy = pan_of(up) - pan_of(down);
        if dx != 0.0 || dy != 0.0 {
            self.view.camera.pan_points(egui::vec2(dx, dy));
            self.view.auto_fit = false;
        }
        let (nx, ny) = (
            nudge_of(right) - nudge_of(left),
            nudge_of(up) - nudge_of(down),
        );
        if nx != 0.0 || ny != 0.0 {
            self.move_entities(&sel, Vec2::new(nx, ny), units);
        }
        // With a tool open, Esc and Enter are the tool's: this runs first,
        // so it would drop its selection, or take the key from it (#962).
        let tool_open = self.modify().is_some() || self.selection.regions.combine.is_some();
        let esc = ui.input(|i| i.key_pressed(Key::Escape));
        if esc && !tool_open && !sel.is_empty() {
            self.clear_selection();
        }
        if !tool_open
            && !sel.is_empty()
            && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter))
        {
            self.set_modify(Modify::Transform(crate::modify_tool::TransformMode::Move));
        }
        for _ in 0..take(&[Key::Plus, Key::Equals]) {
            self.zoom_by(1.25);
        }
        for _ in 0..take(&[Key::Minus]) {
            self.zoom_by(0.8);
        }
        // Ctrl+] / Ctrl+[: the points of the selected object, one by one.
        let (next_point, prev_point) = ui.input_mut(|i| {
            (
                i.count_and_consume_key(Modifiers::COMMAND, Key::CloseBracket),
                i.count_and_consume_key(Modifiers::COMMAND, Key::OpenBracket),
            )
        });
        for _ in 0..next_point {
            self.select_point_step(true, units);
        }
        for _ in 0..prev_point {
            self.select_point_step(false, units);
        }
        let mut stepped = next_point + prev_point > 0;
        for _ in 0..take(&[Key::CloseBracket]) {
            self.select_step(true);
            stepped = true;
        }
        for _ in 0..take(&[Key::OpenBracket]) {
            self.select_step(false);
            stepped = true;
        }
        if stepped {
            self.rebuild();
        }
    }

    pub(crate) fn tool_keys(&mut self, ui: &egui::Ui, units: Units) {
        use egui::Key;
        /// One keystroke of typing, in the order it arrived. Digits, Tab
        /// and Enter typed within one frame must apply in that order, or a
        /// value meant for the second field lands in the first (#356).
        enum Step {
            Text(String),
            Tab,
            Enter,
            Back,
            Esc,
        }
        let drawing = self.is_drawing();
        let steps: Vec<Step> = ui.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Text(t) => Some(Step::Text(t.clone())),
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } => match key {
                        Key::Tab if drawing && modifiers.is_none() => Some(Step::Tab),
                        Key::Enter => Some(Step::Enter),
                        Key::Backspace => Some(Step::Back),
                        Key::Escape => Some(Step::Esc),
                        _ => None,
                    },
                    _ => None,
                })
                .collect()
        });
        // Tab moves between the heads-up fields while sizing (#334); egui
        // would otherwise move keyboard focus.
        if drawing {
            ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Tab));
        }
        for step in steps {
            match step {
                Step::Text(t) => {
                    if self.is_drawing() {
                        self.tools
                            .typed
                            .extend(t.chars().filter(|c| c.is_ascii_digit() || *c == '.'));
                    }
                }
                Step::Back => {
                    self.tools.typed.pop();
                }
                Step::Tab => {
                    let value = std::mem::take(&mut self.tools.typed);
                    let mm = value
                        .parse::<f64>()
                        .ok()
                        .map(|v| self.typed_to_mm(v, units));
                    if !value.is_empty() && mm.is_none() {
                        self.doc.notice = Some(format!("\"{value}\" is not a number"));
                    }
                    self.tool_event(ToolEvent::Tab(mm), None, units);
                }
                Step::Enter => {
                    let sizing = self
                        .tools
                        .cursor
                        .is_some_and(|c| self.tools.host.tool().fields(c.pos).is_some());
                    let value = std::mem::take(&mut self.tools.typed);
                    if value.is_empty() && sizing {
                        // Enter places the shape with its locked sides (#334).
                        if let Some(at) = self.tools.cursor {
                            self.tool_event(ToolEvent::Click(at), None, units);
                        }
                    } else if value.is_empty() {
                        self.tool_event(ToolEvent::Enter, None, units);
                    } else if let Ok(v) = value.parse::<f64>() {
                        let mm = self.typed_to_mm(v, units);
                        let at = self.tools.cursor.unwrap_or_else(|| Pick::free(Vec2::ZERO));
                        self.tool_event(ToolEvent::Typed(mm, at), None, units);
                    } else {
                        self.doc.notice = Some(format!("\"{value}\" is not a number"));
                    }
                }
                Step::Esc => {
                    if !self.tools.typed.is_empty() {
                        self.tools.typed.clear();
                    } else {
                        // Cancels the step; with nothing pending, back to Select.
                        self.tool_event(ToolEvent::Esc, None, units);
                    }
                }
            }
        }
    }

    /// A typed number in mm: lengths are in the display units; a count
    /// field (a polygon's sides, #356) takes the number as typed.
    fn typed_to_mm(&self, v: f64, units: Units) -> f64 {
        let count = self.tools.cursor.is_some_and(|c| {
            self.tools
                .host
                .tool()
                .fields(c.pos)
                .is_some_and(|f| f.iter().any(|x| x.active && x.count))
        });
        match units {
            _ if count => v,
            Units::Mm => v,
            Units::Inch => v * 25.4,
        }
    }

    /// The snap square, inference guide and constraint badge for `pick`.
    fn draw_snap_marks(frame: &Frame<'_>, painter: &egui::Painter, pick: Pick) {
        if pick.point.is_some() || pick.origin {
            frame.draw_snap(pick.pos);
        }
        // Inference hint glyph (#69): what the shape will be constrained to.
        if let Some((a, b)) = pick.guide {
            // The inference guide (#357): a line's extension to the pick.
            let stroke = egui::Stroke::new(1.0, frame.pal.hover);
            let pts = [
                frame.view.to_screen(a, frame.rect),
                frame.view.to_screen(b, frame.rect),
            ];
            painter.extend(egui::Shape::dashed_line(&pts, stroke, 4.0, 4.0));
        }
        let badge = match (pick.line, pick.on_curve) {
            (Some(h), _) => Some(h.badge()),
            (None, _) if pick.midpoint_of.is_some() => Some(crate::scene::Symbol::MIDPOINT),
            // A point on a curve, or a snap onto a point: coincident.
            (None, Some(_)) => Some(crate::scene::Symbol::COINCIDENT),
            (None, None) => {
                (pick.point.is_some() || pick.origin).then_some(crate::scene::Symbol::COINCIDENT)
            }
        };
        if let Some(b) = badge {
            frame.draw_hint(pick.pos, b);
        }
    }

    pub(crate) fn draw_tool_overlay(&self, frame: &Frame<'_>, painter: &egui::Painter) {
        if self.tool() == Tool::Select {
            // A point drag shows its snap as the drawing tools do (#647).
            if self.tools.dragging
                && let Some(pick) = self.tools.drag_snap.as_ref().and_then(|d| d.pick)
            {
                Self::draw_snap_marks(frame, painter, pick);
            }
            return;
        }
        if self.tool() == Tool::Paint {
            self.draw_paint_preview(frame);
            return;
        }
        let Some(pick) = self.tools.cursor else {
            return;
        };
        let tool = self.tools.host.tool();
        let pen = self.tools.pen.map(|(anchor, now)| (anchor.pos, now));
        frame.draw_preview(&tool.preview(pick.pos, pen));
        Self::draw_snap_marks(frame, painter, pick);
        // Two fields while sizing (#334): "Width 40.00 · [Height 25▏]",
        // the active one bracketed, locked values marked with "=".
        let fields = tool.fields(pick.pos).map(|f| {
            f.iter()
                .map(|x| {
                    let v = if x.active && !self.tools.typed.is_empty() {
                        format!("{}|", self.tools.typed)
                    } else if x.count {
                        format!("{:.0}", x.mm)
                    } else {
                        frame.units.format_len(x.mm)
                    };
                    let v = if x.locked && !(x.active && !self.tools.typed.is_empty()) {
                        format!("= {v}")
                    } else {
                        v
                    };
                    if x.active {
                        format!("[{} {v}]", x.name)
                    } else {
                        format!("{} {v}", x.name)
                    }
                })
                .collect::<Vec<_>>()
                .join("  ")
        });
        let label = if let Some(f) = fields {
            Some(f)
        } else if self.tools.typed.is_empty() {
            tool.readout(pick.pos)
                .map(|(what, mm)| format!("{what} {}", frame.units.format_len(mm)))
        } else {
            let what = tool.readout(pick.pos).map_or("Value", |(w, _)| w);
            Some(format!("{what} {}|", self.tools.typed))
        };
        if let Some(text) = label {
            let at = frame.view.to_screen(pick.pos, frame.rect) + egui::vec2(14.0, -14.0);
            // Keep the label on the canvas near the right edge.
            let anchor = if at.x > frame.rect.right() - 170.0 {
                egui::Align2::RIGHT_BOTTOM
            } else {
                egui::Align2::LEFT_BOTTOM
            };
            painter.text(
                at - egui::vec2(
                    if anchor == egui::Align2::RIGHT_BOTTOM {
                        28.0
                    } else {
                        0.0
                    },
                    0.0,
                ),
                anchor,
                text,
                egui::FontId::monospace(13.0),
                frame.pal.hover,
            );
        }
    }

    /// One frame of a drag: re-solve towards the pointer; release records
    /// one undo step; Esc puts everything back (#71).
    pub(crate) fn drag_frame(&mut self, ui: &egui::Ui, rect: egui::Rect) {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.doc.sketcher.cancel_drag();
            self.tools.dragging = false;
            self.rebuild();
            return;
        }
        if left_held(ui)
            && let Some(p) = drag_pos(ui)
        {
            // Alt held: no snapping for now, so no join on release (#647).
            let snap = !ui.input(|i| i.modifiers.alt);
            let to = self.drag_snap(self.view.camera.to_world(p, rect), snap);
            match self.doc.sketcher.drag_to(to) {
                Ok(f) if f.converged => {
                    // A drag never removes entities, so the selection stays.
                    self.rebuild_moved(&f.moved);
                }
                Ok(_) => {}
                Err(e) => {
                    self.doc.sketcher.cancel_drag();
                    self.tools.dragging = false;
                    self.doc.notice = Some(e.to_string());
                    self.rebuild();
                    return;
                }
            }
        }
        if !left_held(ui) {
            self.tools.dragging = false;
            let join = !ui.input(|i| i.modifiers.alt);
            if let Err(e) = self.finish_drag(join) {
                self.doc.notice = Some(e.to_string());
            }
        }
    }

    /// The box, from frame to frame: it lasts while the left button is held,
    /// whatever the other buttons do, and its release selects (#1044). Esc
    /// cancels it.
    fn end_box(&mut self, ui: &egui::Ui, rect: egui::Rect, mods: Mods) {
        let Some(start) = self.view.rubber else {
            return;
        };
        let released = ui.input(|i| i.pointer.primary_released());
        let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
        if !esc && !released && left_held(ui) {
            return;
        }
        self.view.rubber = None;
        // Held back or out of focus, it just goes.
        if esc || !released || !ui.is_enabled() || !ui.input(|i| i.focused) {
            return;
        }
        let Some(end) = drag_pos(ui) else {
            return;
        };
        let from = self.view.camera.to_screen(start, rect);
        if (end - from).length() < MIN_BOX_PT {
            return;
        }
        let b = self.view.camera.to_world(end, rect);
        let mode = BoxMode::from_drag(from.x, end.x);
        let hits = hit::box_select(&self.doc.scene.items, Aabb::from_points(start, b), mode);
        self.selection.items.apply_box(&hits, mods);
    }

    /// Hover, click and box selection (#67). Left-drag is a rubber-band box;
    /// pan stays on middle/right-drag. With `drag_geometry`, a drag that
    /// starts on a curve or point drags it instead (Select, not the
    /// Move/Rotate/Scale tools, which drag their manipulator).
    pub(crate) fn pick_and_select(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        rect: egui::Rect,
        units: Units,
        drag_geometry: bool,
    ) {
        let mods = ui.input(|i| Mods {
            add: i.modifiers.shift || self.view.touch_add,
            toggle: i.modifiers.command || self.view.touch_toggle,
        });
        let tol = self.pick_tol();
        let pick_at = |this: &Self, p: Pos2| {
            let w = this.view.camera.to_world(p, rect);
            hit::pick(&this.doc.scene.items, w, tol)
        };

        if self.tools.dragging && self.tools.slide.is_some() {
            self.slide_frame(ui, rect);
            if self.tools.dragging || !resp.double_clicked_by(PointerButton::Primary) {
                return;
            }
        } else if self.tools.dragging {
            self.drag_frame(ui, rect);
            // A press on a curve starts a (still motionless) drag; its
            // release may complete a double-click, which selects the chain.
            if self.tools.dragging || !resp.double_clicked_by(PointerButton::Primary) {
                return;
            }
        }
        if self.tools.group.is_some() {
            if self.group_frame(ui, rect, units) {
                return;
            }
            // A press that never moved: a click on what was pressed.
            if !resp.double_clicked_by(PointerButton::Primary) {
                let hit = resp.interact_pointer_pos().and_then(|p| pick_at(self, p));
                if hit.is_some() {
                    self.selection.items.click(hit, mods);
                }
                return;
            }
        }
        if self.view.rubber.is_none() && resp.drag_started_by(PointerButton::Primary) {
            // The press, not where the drag threshold was crossed.
            let origin = ui.input(|i| i.pointer.press_origin());
            // A whole selection moves together (#591); Alt drags one part.
            let alone = mods.add || mods.toggle || ui.input(|i| i.modifiers.alt);
            let group = origin.filter(|_| drag_geometry && !alone).and_then(|o| {
                let w = self.view.camera.to_world(o, rect);
                // What can't move takes no drag (#950).
                let hit = pick_at(self, o).filter(|id| !self.is_locked(*id));
                self.group_at(hit, w).map(|ids| (ids, w))
            });
            match origin.filter(|_| drag_geometry).and_then(|o| {
                let hit = pick_at(self, o).filter(|id| !self.is_locked(*id));
                hit.map(|id| (o, id))
            }) {
                _ if group.is_some() => {
                    if let Some((ids, w)) = group {
                        self.begin_group_drag(ids, w);
                    }
                    return;
                }
                Some((o, id))
                    if {
                        let w = self.view.camera.to_world(o, rect);
                        // Alt on a joint takes this curve's end away (#646).
                        let detach = ui.input(|i| i.modifiers.alt) && !mods.add && !mods.toggle;
                        let grab = detach.then(|| self.detach_end(id, w)).flatten();
                        self.begin_drag(grab.unwrap_or(id), w)
                    } =>
                {
                    self.selection.items.set_all([id]);
                }
                // The box starts at the press too (#873).
                _ => {
                    // A drag that had only a locked object to take (#950).
                    let locked = origin
                        .filter(|_| drag_geometry)
                        .and_then(|o| pick_at(self, o))
                        .is_some_and(|id| self.is_locked(id));
                    if locked {
                        self.doc.notice =
                            Some("That layer is locked, so it can't be dragged".to_owned());
                    }
                    let camera = self.view.camera;
                    self.view.rubber = press_pos(ui, resp).map(|o| camera.to_world(o, rect));
                }
            }
        }
        let boxing = self.view.rubber.is_some();
        // While picking a boolean's regions only regions are hovered, as
        // only they are picked (#602).
        let picking = self.selection.regions.combine.is_some();
        self.selection.hover = match resp.hover_pos() {
            Some(p) if !boxing && !picking => pick_at(self, p),
            _ => None,
        };
        // Inside a region but off its curves: shade the region (#122).
        // (Regions a stroke left to be worked out wait for the pause: hover
        // doesn't bring the work back, a click does, #795.)
        self.selection.regions.hover = match resp.hover_pos() {
            Some(p)
                if !boxing
                    && self.selection.hover.is_none()
                    && !self.doc.sketcher.regions_pending() =>
            {
                self.region_at(self.view.camera.to_world(p, rect))
            }
            _ => None,
        };
        if self.selection.hover.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        // egui can call the release that ends a box a click, after another
        // button was pressed meanwhile: it is the box's.
        if !boxing
            && resp.double_clicked_by(PointerButton::Primary)
            && let Some(p) = resp.interact_pointer_pos()
            && let Some(&(rid, _)) = self.view.offset_rects.iter().find(|(_, r)| r.contains(p))
        {
            if self
                .doc
                .sketcher
                .document()
                .recipe(rid)
                .is_some_and(|r| r.kind.is_pattern())
            {
                self.edit_pattern(rid, units);
            } else {
                self.edit_offset(rid, units);
            }
        } else if !boxing
            && resp.double_clicked_by(PointerButton::Primary)
            && let Some(p) = resp.interact_pointer_pos()
            && let Some(&(id, _)) = self.view.dim_rects.iter().find(|(_, r)| r.contains(p))
        {
            self.edit_existing_dimension(id, units);
        } else if !boxing
            && resp.double_clicked_by(PointerButton::Primary)
            && let Some(p) = resp.interact_pointer_pos()
            && let Some(id) =
                pick_at(self, p).filter(|id| self.doc.sketcher.document().text(*id).is_some())
        {
            // Double-click placed text: edit it (design §3.1, §6.5; #222).
            self.open_text_dialog(id, true);
        } else if !boxing
            && resp.double_clicked_by(PointerButton::Primary)
            && self.selection.regions.combine.is_none()
            && let Some(p) = resp.interact_pointer_pos()
            && let Some(id) = pick_at(self, p)
        {
            // Double-click a curve: select its chain (design §3.1, #220).
            let chain = self.chain_of(id);
            if !chain.is_empty() {
                self.selection.items.apply_chain(&chain, id, mods);
            }
        } else if !boxing
            && resp.clicked_by(PointerButton::Primary)
            && let Some(p) = resp.interact_pointer_pos()
        {
            let hit = pick_at(self, p);
            let region = self.region_at(self.view.camera.to_world(p, rect));
            let plain = !(mods.add || mods.toggle);
            // A click on the drawing puts a lit boolean row out (#878).
            self.selection.regions.focus = None;
            if self.selection.regions.combine.is_some() {
                // Picking tool regions for a boolean (#124): the region
                // under the pointer, even on a curve. A click inside a thin
                // letter is within a curve's reach (#602: "Cut away 0").
                self.combine_click(region);
            } else if let Some(layer) = (hit.is_none() && region.is_none() && plain)
                .then(|| self.reference_image_at(self.view.camera.to_world(p, rect)))
                .flatten()
            {
                // A click on a reference image picks the reference (#463),
                // as its Browser row does: the Inspector shows it and the
                // Move / Rotate / Scale tools act on it. It never edits it.
                self.clear_selection();
                self.view.browser_layer = Some(layer);
            } else if hit.is_some() || region.is_none() {
                self.selection.items.click(hit, mods);
                if plain {
                    self.selection.regions.selected.clear();
                }
            } else {
                // Regions select alongside entities, by the same rules.
                self.selection.regions.click(region.as_ref(), mods);
                if plain {
                    self.selection.items.clear();
                }
            }
        }
        self.end_box(ui, rect, mods);

        if self.view.esc_here && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.selection.regions.combine.is_some() {
                self.cancel_combine();
            } else if self.close_text_dialog() {
                // Esc closes the Text dialog first.
            } else {
                self.doc.refusal = None;
                self.clear_selection();
            }
        }
        if dialog::at_canvas(resp)
            && ui.input(|i| i.key_pressed(egui::Key::Enter))
            && self.selection.regions.combine.is_some()
        {
            self.finish_combine();
        }
    }
}

/// Does Esc reach the drawing this frame (#854)? With the pointer over it,
/// or wherever the pointer is when the drawing had the keyboard, or nothing
/// did. Read from the last frame: Esc takes the focus from a field, and that
/// press is the field's.
fn esc_here(ctx: &egui::Context, drawing: &egui::Response) -> bool {
    drawing.hovered()
        || match crate::theme::last_focus(ctx) {
            Some(id) => id == drawing.id,
            None => ctx.memory(|m| m.top_modal_layer().is_none()),
        }
}

/// Is the left button still holding the drag it began? Not egui's
/// `dragged_by`: egui ends a drag when any button is let go, so a middle
/// button pan in the middle of one ended it (#1044). Also over when Locus
/// loses the focus, as the release may never arrive, or the canvas is held
/// back.
pub(crate) fn left_held(ui: &egui::Ui) -> bool {
    ui.is_enabled() && ui.input(|i| i.focused && i.pointer.primary_down())
}

/// Where the pointer of a [`left_held`] drag is, on or off the canvas.
pub(crate) fn drag_pos(ui: &egui::Ui) -> Option<Pos2> {
    ui.input(|i| i.pointer.interact_pos())
}

/// Where the primary press that this frame's click or drag belongs to
/// happened. egui clears `press_origin` on release, so on a click's frame
/// the pointer's own position stands in (a click doesn't move).
pub(crate) fn press_pos(ui: &egui::Ui, resp: &egui::Response) -> Option<Pos2> {
    ui.input(|i| i.pointer.press_origin())
        .or_else(|| resp.interact_pointer_pos())
}

/// Window boxes are solid blue, crossing boxes dashed green (Fusion style).
fn draw_rubber_band(painter: &egui::Painter, pal: &Palette, start: Pos2, now: Pos2) {
    let r = egui::Rect::from_two_pos(start, now);
    let window = BoxMode::from_drag(start.x, now.x) == BoxMode::Window;
    let c = if window { pal.window } else { pal.crossing };
    painter.rect_filled(r, 0.0, c.gamma_multiply(0.15));
    let stroke = Stroke::new(1.0, c);
    if window {
        painter.rect_stroke(r, 0.0, stroke, egui::StrokeKind::Inside);
    } else {
        let path = [
            r.left_top(),
            r.right_top(),
            r.right_bottom(),
            r.left_bottom(),
            r.left_top(),
        ];
        painter.extend(egui::Shape::dashed_line(&path, stroke, 6.0, 4.0));
    }
}

#[cfg(test)]
mod chain_tests {
    use super::*;
    use crate::app::Status;
    use crate::testutil::Cleared as _;
    use egui::{Event, PointerButton, RawInput, pos2, vec2};

    fn frame(c: &mut AppState, ctx: &egui::Context, t: f64, events: Vec<Event>) {
        let input = RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                pos2(0.0, 0.0),
                vec2(800.0, 600.0),
            )),
            time: Some(t),
            events,
            ..RawInput::default()
        };
        let settings = Settings::default();
        let mut status = Status::default();
        let _ = ctx
            .run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
            .cleared();
    }

    /// #878: while a joined shape's outline is hidden, the source lines it
    /// replaced follow Show hidden outlines; hovered or selected they show,
    /// as any hidden outline does (#698).
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_hidden_joined_outline_takes_its_source_lines_with_it() {
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        use locus_geom::Vec2;
        let ctx = egui::Context::default();
        let mut c = AppState::default();
        frame(&mut c, &ctx, 0.0, Vec::new());
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for (x, y) in [(0.0, 0.0), (40.0, 30.0), (20.0, 10.0), (60.0, 50.0)] {
            let click = ToolEvent::Click(Pick::free(Vec2::new(x, y)));
            c.tool_event(click, None, crate::settings::Units::Mm);
        }
        c.set_tool(Tool::Select);
        let a = c.region_at(Vec2::new(5.0, 5.0)).unwrap();
        let b = c.region_at(Vec2::new(50.0, 40.0)).unwrap();
        c.selection.regions.selected.insert(a);
        c.start_combine(locus_region::BoolOp::Union);
        c.combine_click(Some(b));
        c.finish_combine();
        c.selection.regions.selected.clear();
        let id = *c.document().booleans().keys().next().unwrap();
        let line = c
            .document()
            .entities()
            .iter()
            .find(|(id, _)| c.document().line(*id).is_some());
        let line = line.map(|(id, _)| id).unwrap();
        let mut t = 1.0;
        // The canvas takes its display flags from the settings each frame.
        let mut drawn = |c: &mut AppState, hidden: bool| {
            t += 0.02;
            let input = RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    pos2(0.0, 0.0),
                    vec2(800.0, 600.0),
                )),
                time: Some(t),
                ..RawInput::default()
            };
            let mut settings = Settings::default();
            settings.display.hidden_outlines = hidden;
            let mut status = Status::default();
            let _ = ctx
                .run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
                .cleared();
            c.view.drawn
        };
        let all = drawn(&mut c, true);
        assert_eq!(drawn(&mut c, false), all, "the outline shows");
        c.apply_result_style(
            &[id],
            locus_doc::StylePatch {
                stroke_on: Some(false),
                ..locus_doc::StylePatch::default()
            },
        );
        assert_eq!(drawn(&mut c, true), all, "faint");
        assert_eq!(drawn(&mut c, false), all - 8, "no source line");
        c.selection.items.set_all([line]);
        assert_eq!(drawn(&mut c, false), all - 7, "selected");
        c.selection.items.clear();
        // Still picked where it lies, so it can be hovered and selected.
        let at = c.document().line(line).unwrap().eval(0.1);
        assert_eq!(hit::pick(&c.doc.scene.items, at, c.pick_tol()), Some(line));
        // Keep sources: they are painted and drawn again.
        let mut result = c.document().boolean(id).unwrap().result.clone().unwrap();
        result.keep_sources = true;
        assert!(c.apply_reporting(&locus_doc::Command::SetBooleanResult {
            id,
            result: Some(result),
        }));
        c.rebuild();
        c.selection.hover = None;
        assert_eq!(drawn(&mut c, false), all, "kept sources");
    }

    /// #878: a line two joined shapes share stays while either outline shows.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_source_of_a_shown_joined_shape_stays() {
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        use locus_geom::Vec2;
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        let click = |c: &mut AppState, x: f64, y: f64| {
            let click = ToolEvent::Click(Pick::free(Vec2::new(x, y)));
            c.tool_event(click, None, crate::settings::Units::Mm);
        };
        c.set_tool(Tool::RectCorner);
        for (x, y) in [
            (0.0, 0.0),
            (40.0, 20.0),
            (-10.0, 5.0),
            (10.0, 15.0),
            (30.0, 5.0),
            (50.0, 15.0),
        ] {
            click(&mut c, x, y);
        }
        c.set_tool(Tool::Line);
        click(&mut c, 20.0, 0.0);
        click(&mut c, 20.0, 20.0);
        c.set_tool(Tool::Select);
        c.set_single_areas(true);
        // Each end of the split rectangle with the whole of its square.
        for (keep, add) in [
            ((15.0, 2.0), [(5.0, 10.0), (-5.0, 10.0)]),
            ((25.0, 2.0), [(35.0, 10.0), (45.0, 10.0)]),
        ] {
            c.selection.regions.selected.clear();
            let k = c.region_at(Vec2::new(keep.0, keep.1)).unwrap();
            c.selection.regions.selected.insert(k);
            c.start_combine(locus_region::BoolOp::Union);
            for (x, y) in add {
                let k = c.region_at(Vec2::new(x, y)).unwrap();
                c.combine_click(Some(k));
            }
            c.finish_combine();
        }
        let ids: Vec<_> = c.document().booleans().keys().copied().collect();
        assert_eq!(ids.len(), 2);
        let at = |c: &AppState, x: f64, y: f64| {
            hit::pick_curve(&c.doc.scene.items, Vec2::new(x, y), 0.01).unwrap()
        };
        // The rectangle's left side, the shared middle line.
        let (left, middle) = (at(&c, 0.0, 2.0), at(&c, 20.0, 10.0));
        let off = locus_doc::StylePatch {
            stroke_on: Some(false),
            ..locus_doc::StylePatch::default()
        };
        c.apply_result_style(&ids[..1], off.clone());
        assert!(c.doc.scene.hidden_sources.contains(&left));
        assert!(!c.doc.scene.hidden_sources.contains(&middle));
        c.apply_result_style(&ids[1..], off);
        assert!(c.doc.scene.hidden_sources.contains(&middle));
    }

    fn press(p: egui::Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos: p,
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// A selection box starts where the button went down, however far the
    /// pointer had got when the drag was recognised (#873).
    #[test]
    fn a_selection_box_starts_at_the_press() {
        let ctx = egui::Context::default();
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.view.camera.pt_per_mm = 10.0;
        c.set_tool(Tool::Bezier);
        for (x, y) in [(0.0, 0.0), (20.0, 0.0), (20.0, 10.0), (0.0, 10.0)] {
            let pick = c.designate(Vec2::new(x, y), true);
            c.tool_event(ToolEvent::Click(pick), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        frame(&mut c, &ctx, 0.0, Vec::new());
        // Just outside the top left and well past the bottom right.
        let at = |p| c.view.camera.to_screen(p, c.view.rect);
        let a = at(Vec2::new(0.0, 10.0)) + vec2(-8.0, -8.0);
        let b = at(Vec2::new(20.0, 0.0)) + vec2(30.0, 30.0);
        frame(&mut c, &ctx, 0.10, vec![Event::PointerMoved(a)]);
        frame(&mut c, &ctx, 0.12, vec![press(a, true)]);
        // One quick movement, the whole way.
        frame(&mut c, &ctx, 0.14, vec![Event::PointerMoved(b)]);
        frame(&mut c, &ctx, 0.16, vec![press(b, false)]);
        // Three curves and their four points.
        assert_eq!(c.selection.items.len(), 7, "{:?}", c.selection.items);
    }

    /// #878: a click on empty canvas puts a lit boolean row out, even when
    /// the row's click selected nothing.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_click_on_empty_canvas_puts_a_boolean_row_out() {
        let ctx = egui::Context::default();
        let mut c = AppState::default();
        frame(&mut c, &ctx, 0.0, Vec::new());
        let keys: Vec<_> = c.regions().iter().map(|r| r.key.clone()).collect();
        c.selection.regions.selected.insert(keys[0].clone());
        c.start_combine(locus_region::BoolOp::Union);
        c.combine_click(Some(keys[1].clone()));
        c.finish_combine();
        let id = *c.document().booleans().keys().next().unwrap();
        c.selection.regions.focus = Some((id, Default::default()));
        assert_eq!(c.lit_boolean(), Some(id));
        let p = c.view.rect.min + vec2(4.0, 4.0);
        for (i, ev) in [Event::PointerMoved(p), press(p, true), press(p, false)]
            .into_iter()
            .enumerate()
        {
            frame(&mut c, &ctx, 0.1 + i as f64 * 0.02, vec![ev]);
        }
        frame(&mut c, &ctx, 0.2, Vec::new());
        assert_eq!(c.lit_boolean(), None);
    }

    /// Double-clicking a curve selects its chain (design §3.1, #220).
    #[test]
    #[allow(clippy::expect_used)]
    fn double_click_selects_the_chain() {
        let ctx = egui::Context::default();
        let mut c = AppState::default();
        frame(&mut c, &ctx, 0.0, Vec::new());
        // The demo's top edge.
        let doc = c.document();
        let top = doc
            .entities()
            .iter()
            .find(|(id, e)| {
                matches!(e.geom, locus_doc::Geom::Line { .. })
                    && !e.construction
                    && doc
                        .line(*id)
                        .is_some_and(|l| l.a.y > 100.0 && l.b.y > 100.0)
            })
            .map(|(id, _)| id)
            .expect("a top edge");
        let l = c.document().line(top).expect("line");
        let p = c.view.camera.to_screen((l.a + l.b) * 0.5, c.view.rect);
        let mut t = 0.1;
        let mut step = |c: &mut AppState, ev: Vec<Event>| {
            frame(c, &ctx, t, ev);
            t += 0.02;
        };
        step(&mut c, vec![Event::PointerMoved(p)]);
        for _ in 0..2 {
            step(&mut c, vec![press(p, true)]);
            // Held for a few frames, as a real click is.
            step(&mut c, Vec::new());
            step(&mut c, Vec::new());
            step(&mut c, vec![press(p, false)]);
        }
        step(&mut c, Vec::new());
        assert_eq!(c.selection.items.len(), 4, "{:?}", c.selection.items);
    }

    /// Constraint symbols are hit-tested from the last frame; right-clicking
    /// one opens its own menu (Delete), not the marking menu, and Esc
    /// closes it (#329).
    #[test]
    #[allow(clippy::expect_used)]
    fn right_click_on_a_symbol_opens_its_menu() {
        let ctx = egui::Context::default();
        let mut c = AppState::default();
        frame(&mut c, &ctx, 0.0, Vec::new());
        let &(id, symbol, r) = c
            .view
            .glyph_rects
            .first()
            .expect("the demo shows constraint symbols");
        assert!(symbol.action.starts_with("constrain."));
        let p = r.center();
        assert_eq!(c.glyph_at(p), Some((id, symbol)));
        let right = |pressed| Event::PointerButton {
            pos: p,
            button: PointerButton::Secondary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut c, &ctx, 0.1, vec![Event::PointerMoved(p)]);
        frame(&mut c, &ctx, 0.12, vec![right(true)]);
        frame(&mut c, &ctx, 0.14, vec![right(false)]);
        assert_eq!(c.view.glyph_menu.map(|m| m.0), Some(id));
        assert!(c.view.marking.is_none(), "no marking menu over a symbol");
        let esc = Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut c, &ctx, 0.16, vec![esc]);
        assert!(c.view.glyph_menu.is_none());
        // Away from any symbol, right-click is the marking menu as before.
        let away = egui::pos2(5.0, 5.0);
        assert!(c.glyph_at(away).is_none());
    }

    /// #366: at start the view is centred on the origin; F6 then fits the
    /// content; a new document centres on the origin again.
    #[test]
    fn the_view_starts_and_renews_centred_on_the_origin() {
        let ctx = egui::Context::default();
        let mut c = AppState::default();
        frame(&mut c, &ctx, 0.0, Vec::new());
        assert!(
            c.view.camera.center.length() < 1e-9,
            "{:?}",
            c.view.camera.center
        );
        c.request_fit();
        frame(&mut c, &ctx, 0.1, Vec::new());
        assert!(
            c.view.camera.center.length() > 1.0,
            "F6 fits the demo's content"
        );
        c.load(locus_doc::Document::new());
        c.centre_on_origin();
        frame(&mut c, &ctx, 0.2, Vec::new());
        assert!(c.view.camera.center.length() < 1e-9);
    }

    fn frame_wide(
        c: &mut AppState,
        ctx: &egui::Context,
        t: f64,
        width: f32,
        events: Vec<egui::Event>,
    ) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                Pos2::ZERO,
                egui::vec2(width, 600.0),
            )),
            time: Some(t),
            events,
            ..egui::RawInput::default()
        };
        let settings = Settings::default();
        let mut status = crate::app::Status::default();
        let _ = ctx
            .run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
            .cleared();
    }

    fn a_press() -> Vec<egui::Event> {
        // Off the canvas, as a press on a panel's edge is.
        vec![egui::Event::PointerButton {
            pos: Pos2::new(5000.0, 5000.0),
            button: PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        }]
    }

    /// #914: before anything is done, the fit follows the canvas, which is
    /// how start-up reaches the final size.
    #[test]
    fn an_untouched_view_follows_the_canvas() {
        let ctx = egui::Context::default();
        let mut c = AppState::default();
        frame_wide(&mut c, &ctx, 0.0, 400.0, Vec::new());
        let small = c.view.camera;
        frame_wide(&mut c, &ctx, 0.1, 900.0, Vec::new());
        assert_ne!(c.view.camera, small);
    }

    /// #914: drawing, without panning or zooming, ends the fit.
    #[test]
    fn a_resize_after_drawing_keeps_the_view() {
        let ctx = egui::Context::default();
        let mut c = AppState::untitled();
        frame_wide(&mut c, &ctx, 0.0, 800.0, Vec::new());
        let before = c.view.camera;
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::ZERO, Vec2::new(40.0, 20.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        for (i, w) in [800.0, 900.0, 700.0].into_iter().enumerate() {
            frame_wide(&mut c, &ctx, 0.1 * (i + 1) as f64, w, Vec::new());
            assert_eq!(c.view.camera, before, "width {w}");
        }
    }

    /// #914: an opened document and Fit fit once, and the next resize (a
    /// press on a panel's edge) keeps the view.
    #[test]
    fn a_resize_after_opening_or_fit_keeps_the_view() {
        let ctx = egui::Context::default();
        let mut c = AppState::default();
        frame_wide(&mut c, &ctx, 0.0, 400.0, Vec::new());
        frame_wide(&mut c, &ctx, 0.1, 400.0, a_press());
        let start = c.view.camera;
        frame_wide(&mut c, &ctx, 0.2, 900.0, Vec::new());
        assert_eq!(c.view.camera, start);
        // Fit, or a file just opened: the next frame fits, once.
        c.request_fit();
        frame_wide(&mut c, &ctx, 0.3, 900.0, Vec::new());
        let fitted = c.view.camera;
        assert_ne!(fitted, start);
        frame_wide(&mut c, &ctx, 0.4, 250.0, Vec::new());
        assert_eq!(c.view.camera, fitted);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod typing_tests {
    use super::*;
    use crate::testutil::Cleared as _;
    use egui::{Event, Key, Modifiers, RawInput};

    fn key(k: Key) -> Event {
        Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    /// #356: Tab, a number and Enter typed within one frame apply in the
    /// order typed: the number goes to the Sides field Tab moved to, not
    /// to the radius.
    #[test]
    fn typing_in_one_frame_keeps_its_order() {
        let mut c = AppState::default();
        c.set_tool(Tool::Polygon);
        c.tool_event(ToolEvent::Click(Pick::free(Vec2::ZERO)), None, Units::Mm);
        c.tools.cursor = Some(Pick::free(Vec2::new(10.0, 0.0)));
        let ctx = egui::Context::default();
        let input = RawInput {
            events: vec![key(Key::Tab), Event::Text("8".into()), key(Key::Enter)],
            ..RawInput::default()
        };
        let _ = ctx
            .run_ui(input, |ui| c.tool_keys(ui, Units::Inch))
            .cleared();
        let tool = c.tools.host.tool();
        assert_eq!(tool.polygon().map(|p| p.0), Some(8), "sides, as typed");
        let f = tool.fields(Vec2::new(10.0, 0.0)).unwrap();
        assert!(!f[0].locked, "the radius was not set");
        assert!(f[0].active, "back on the radius after the count");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod snap_tests {
    use super::*;
    use locus_doc::{EntityId, Geom};

    /// The Bézier curves of the document, as (start, end) point ids.
    fn ends(c: &AppState) -> Vec<(EntityId, EntityId)> {
        c.doc
            .sketcher
            .document()
            .entities()
            .iter()
            .filter_map(|(_, e)| match e.geom {
                Geom::Bezier { start, end, .. } => Some((start, end)),
                _ => None,
            })
            .collect()
    }

    /// Regression (#646): zoomed in far, the point-snap radius (a few screen
    /// points) is smaller than half a grid step. A closing click just
    /// outside it missed the start point, and the grid rounded it onto the
    /// start's exact spot: a second point there, so the corner came apart
    /// when dragged. Through the real pick path, with grid snap on, the
    /// closing click must reuse the start point.
    #[test]
    fn pen_closing_click_reuses_the_start_point_when_zoomed_in() {
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.view.display.snap_grid = true;
        c.view.display.snap_geometry = true;
        c.view.camera.pt_per_mm = 700.0;
        let tol = c.view.tol_pt / c.view.camera.pt_per_mm;
        let step = grid::minor_step(c.view.camera.pt_per_mm).0;
        let miss = tol * 1.5;
        assert!(miss < step * 0.45, "tol {tol} step {step}: zoom in further");
        c.set_tool(Tool::Bezier);
        for (x, y) in [(0.0, 0.0), (20.0, 0.0), (20.0, 10.0), (0.0, 10.0)] {
            let pick = c.designate(Vec2::new(x * step, y * step), false);
            c.tool_event(ToolEvent::Click(pick), None, Units::Mm);
        }
        let close = c.designate(Vec2::new(miss, 0.0), false);
        c.tool_event(ToolEvent::Click(close), None, Units::Mm);
        let curves = ends(&c);
        assert_eq!(curves.len(), 4, "{curves:?}");
        let first = curves.iter().map(|e| e.0).min().unwrap();
        assert!(
            curves.iter().any(|e| e.1 == first),
            "the last curve ends on the start point: {curves:?}"
        );
        assert!(!c.is_drawing(), "closing ends the chain");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod close_tests {
    use super::*;
    use crate::testutil::Cleared as _;
    use locus_doc::{EntityId, Geom};

    /// A pen square at 10 pt/mm, drawn up to its fourth corner, with grid
    /// snap on and the close distance `close_pt` (None: the option off).
    fn square(close_pt: Option<f64>) -> AppState {
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.view.display.snap_grid = true;
        c.view.display.snap_geometry = true;
        c.view.camera.pt_per_mm = 10.0;
        c.view.close_pt = close_pt;
        c.set_tool(Tool::Bezier);
        for (x, y) in [(0.0, 0.0), (20.0, 0.0), (20.0, 10.0), (0.0, 10.0)] {
            let pick = c.designate(Vec2::new(x, y), true);
            c.tool_event(ToolEvent::Click(pick), None, Units::Mm);
        }
        c
    }

    fn first_point(c: &AppState) -> EntityId {
        c.doc
            .sketcher
            .document()
            .entities()
            .iter()
            .filter_map(|(_, e)| match e.geom {
                Geom::Bezier { start, .. } => Some(start),
                _ => None,
            })
            .min()
            .unwrap()
    }

    fn points(c: &AppState) -> usize {
        c.doc
            .sketcher
            .document()
            .entities()
            .iter()
            .filter(|(_, e)| matches!(e.geom, Geom::Point { .. }))
            .count()
    }

    /// #662: with "Close shapes near the start" on, a click 10 pt from the
    /// first point (outside the 6 pt snap ring) closes the shape on it.
    #[test]
    fn a_click_near_the_start_closes_the_shape_when_turned_on() {
        let near = Vec2::new(0.7, 0.7); // 9.9 pt from the start
        let mut c = square(Some(12.0));
        let first = first_point(&c);
        let before = points(&c);
        let pick = c.designate(near, true);
        assert_eq!(pick.point, Some(first), "the close marker shows");
        c.tool_event(ToolEvent::Click(pick), None, Units::Mm);
        assert!(!c.is_drawing(), "closing ends the chain");
        // The closing curve's two handles, and no new end point.
        assert_eq!(points(&c), before + 2, "no extra end point");
        // Outside the distance: not the start.
        let mut c = square(Some(12.0));
        assert_ne!(c.designate(Vec2::new(1.5, 0.0), true).point, Some(first));
        // Off: the same click makes a new point and the pen goes on.
        let mut off = square(None);
        let pick = off.designate(near, true);
        assert_ne!(pick.point, Some(first_point(&off)));
        off.tool_event(ToolEvent::Click(pick), None, Units::Mm);
        assert!(off.is_drawing());
        // Just after the first click there is nothing to close yet.
        c.set_tool(Tool::Select);
        c.set_tool(Tool::Bezier);
        let pick = c.designate(Vec2::new(50.0, 50.0), true);
        c.tool_event(ToolEvent::Click(pick), None, Units::Mm);
        assert_eq!(c.tools.host.tool().snap().close, None);
    }

    /// #662: the Line tool's chains close the same way.
    #[test]
    fn a_line_chain_closes_near_its_start() {
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.view.camera.pt_per_mm = 10.0;
        c.view.close_pt = Some(12.0);
        c.set_tool(Tool::Line);
        for (x, y) in [(0.0, 0.0), (20.0, 0.0), (20.0, 10.0)] {
            let pick = c.designate(Vec2::new(x, y), true);
            c.tool_event(ToolEvent::Click(pick), None, Units::Mm);
        }
        let pick = c.designate(Vec2::new(0.8, 0.5), true);
        assert!(pick.point.is_some());
        c.tool_event(ToolEvent::Click(pick), None, Units::Mm);
        assert!(!c.is_drawing(), "closed: the chain ends");
    }

    /// #517: the delete prompt takes Enter and Esc as Cancel; only the
    /// Delete key (or a click) deletes, and not the press that asked.
    #[test]
    fn enter_cancels_a_delete_and_the_delete_key_confirms_it() {
        use egui::{Event, Key, Modifiers, RawInput};
        let press = |key| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        for keys in [vec![Key::Enter], vec![Key::Escape], vec![Key::Delete]] {
            let mut app = AppState::default();
            let ctx = egui::Context::default();
            let cmd = locus_doc::Command::SetKeepOverlaps { on: true };
            app.tools.pending_delete = Some((cmd, 1));
            let frame = |app: &mut AppState, events: Vec<Event>| {
                let input = RawInput {
                    events,
                    ..RawInput::default()
                };
                let _ = ctx
                    .run_ui(input, |ui| {
                        let rect = ui.max_rect();
                        app.delete_prompt(ui, rect);
                    })
                    .cleared();
            };
            // The press that asked is ignored.
            frame(&mut app, vec![press(Key::Delete)]);
            assert!(app.tools.pending_delete.is_some());
            frame(&mut app, keys.iter().map(|k| press(*k)).collect());
            assert!(app.tools.pending_delete.is_none(), "{keys:?}");
            let deleted = app.document().keeps_overlaps();
            assert_eq!(deleted, keys == [Key::Delete], "{keys:?}");
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod value_box_tests {
    use super::*;
    use crate::modify_tool::Modify;
    use crate::testutil::Cleared as _;
    use egui::{Event, Key, Modifiers, RawInput, pos2, vec2};

    fn key(k: Key, pressed: bool) -> Event {
        Event::Key {
            key: k,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    fn run(c: &mut AppState, ctx: &egui::Context, t: &mut f64, events: Vec<Event>) {
        *t += 0.05;
        let input = RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                pos2(0.0, 0.0),
                vec2(800.0, 600.0),
            )),
            time: Some(*t),
            events,
            ..RawInput::default()
        };
        let settings = Settings::default();
        let mut status = Status::default();
        let _ = ctx
            .run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
            .cleared();
    }

    fn enter(c: &mut AppState, ctx: &egui::Context, t: &mut f64) {
        run(c, ctx, t, vec![key(Key::Enter, true)]);
        run(c, ctx, t, vec![key(Key::Enter, false)]);
        for _ in 0..3 {
            run(c, ctx, t, Vec::new());
        }
    }

    /// A rectangle offset by 2, its distance box open and focused.
    fn offset_box() -> (AppState, egui::Context, f64) {
        let ctx = egui::Context::default();
        let mut c = AppState::default();
        let mut t = 0.0;
        run(&mut c, &ctx, &mut t, Vec::new());
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::ZERO, Vec2::new(20.0, 10.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_modify(Modify::Offset);
        let bottom = c
            .document()
            .entities()
            .iter()
            .find(|(id, _)| c.document().line(*id).is_some_and(|l| l.a.y == l.b.y))
            .map(|(id, _)| id)
            .unwrap();
        let at = Pick::free(Vec2::new(10.0, 0.0));
        c.tool_event(ToolEvent::Click(at), Some(bottom), Units::Mm);
        c.tools.corner.text.offset = "2".to_owned();
        assert!(c.offset_ok(Units::Mm));
        let rid = c.offset_selected().unwrap();
        c.edit_offset(rid, Units::Mm);
        for _ in 0..3 {
            run(&mut c, &ctx, &mut t, Vec::new());
        }
        (c, ctx, t)
    }

    /// The a44 screen run: a refused value leaves the box open with the text
    /// still there and the reason shown, so it can be put right.
    #[test]
    fn a_refused_value_keeps_the_box_open() {
        let (mut c, ctx, mut t) = offset_box();
        let rid = c.offset_selected().unwrap();
        run(&mut c, &ctx, &mut t, vec![Event::Text("spattern".into())]);
        enter(&mut c, &ctx, &mut t);
        let edit = c.tools.dim_edit.as_ref().unwrap();
        assert_eq!(edit.text, "spattern");
        let why = c.doc.notice.as_deref().unwrap_or_default();
        assert!(why.contains("spattern"), "{why}");
        assert_eq!(c.offset_params(rid).map(|p| p.0), Some(2.0));
        // Typing carries on in the box, after the refused text.
        for _ in 0.."spattern".len() {
            run(&mut c, &ctx, &mut t, vec![key(Key::Backspace, true)]);
            run(&mut c, &ctx, &mut t, vec![key(Key::Backspace, false)]);
        }
        run(&mut c, &ctx, &mut t, vec![Event::Text("3".into())]);
        assert_eq!(c.tools.dim_edit.as_ref().unwrap().text, "3");
        enter(&mut c, &ctx, &mut t);
        assert!(c.tools.dim_edit.is_none(), "a good value closes it");
        assert_eq!(c.offset_params(rid).map(|p| p.0), Some(3.0));
    }

    /// Type a value that is refused over the box's own, press Enter, and
    /// expect the box still up with the reason; then put it right.
    fn refused_then_fixed(c: &mut AppState, ctx: &egui::Context, t: &mut f64, good: &str) {
        for _ in 0..3 {
            run(c, ctx, t, Vec::new());
        }
        run(c, ctx, t, vec![Event::Text("spattern".into())]);
        enter(c, ctx, t);
        let edit = c.tools.dim_edit.as_ref().unwrap();
        assert_eq!(edit.text, "spattern");
        assert!(c.doc.notice.is_some());
        for _ in 0.."spattern".len() {
            run(c, ctx, t, vec![key(Key::Backspace, true)]);
            run(c, ctx, t, vec![key(Key::Backspace, false)]);
        }
        run(c, ctx, t, vec![Event::Text(good.into())]);
        enter(c, ctx, t);
        assert!(c.tools.dim_edit.is_none(), "a good value closes it");
    }

    /// A blank drawing holding one 20 × 10 rectangle, and its bottom edge.
    fn rectangle() -> (AppState, egui::Context, f64, locus_doc::EntityId) {
        let ctx = egui::Context::default();
        let mut c = AppState::default();
        let mut t = 0.0;
        run(&mut c, &ctx, &mut t, Vec::new());
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::ZERO, Vec2::new(20.0, 10.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        let bottom = c
            .document()
            .entities()
            .iter()
            .find(|(id, _)| {
                c.document()
                    .line(*id)
                    .is_some_and(|l| l.a.y == 0.0 && l.b.y == 0.0)
            })
            .map(|(id, _)| id)
            .unwrap();
        (c, ctx, t, bottom)
    }

    #[test]
    fn a_refused_dimension_keeps_the_box_open() {
        let (mut c, ctx, mut t, bottom) = rectangle();
        c.selection.items.set_all([bottom]);
        c.start_dimension(Units::Mm);
        refused_then_fixed(&mut c, &ctx, &mut t, "25");
        // And editing the one just made.
        let id = *c
            .document()
            .constraints()
            .iter()
            .find(|(_, k)| k.dimension().is_some())
            .unwrap()
            .0;
        c.edit_existing_dimension(id, Units::Mm);
        refused_then_fixed(&mut c, &ctx, &mut t, "30");
        let now = c.document().constraint(id).unwrap().dimension().unwrap();
        assert_eq!(now.value, 30.0);
    }

    #[test]
    fn a_refused_pattern_value_keeps_the_box_open() {
        let (mut c, ctx, mut t, bottom) = rectangle();
        assert!(c.apply_reporting(&locus_doc::Command::AddRecipe {
            kind: locus_doc::RecipeKind::Linear {
                dir1: locus_doc::LinearDir {
                    axis: locus_doc::Axis::Y,
                    count: "3".into(),
                    spacing: "30".into(),
                    symmetric: false,
                },
                dir2: None,
            },
            sources: vec![bottom],
        }));
        let rid = *c.document().recipes().keys().next().unwrap();
        c.edit_pattern(rid, Units::Mm);
        refused_then_fixed(&mut c, &ctx, &mut t, "4, 30");
        assert_eq!(c.document().recipe(rid).unwrap().active, 3);
    }

    /// The fillet panel is not a pop-up box: it stays for another try.
    #[test]
    fn a_refused_fillet_radius_keeps_the_panel_open() {
        let (mut c, ctx, mut t, _) = rectangle();
        c.set_modify(Modify::Fillet);
        let sides: Vec<_> = c
            .document()
            .entities()
            .iter()
            .filter(|(id, _)| {
                c.document()
                    .line(*id)
                    .is_some_and(|l| l.a.length() < 1e-9 || l.b.length() < 1e-9)
            })
            .map(|(id, _)| id)
            .collect();
        for id in sides {
            let at = ToolEvent::Click(Pick::free(Vec2::ZERO));
            c.tool_event(at, Some(id), Units::Mm);
        }
        for _ in 0..3 {
            run(&mut c, &ctx, &mut t, Vec::new());
        }
        run(&mut c, &ctx, &mut t, vec![Event::Text("spattern".into())]);
        enter(&mut c, &ctx, &mut t);
        assert!(c.tools.corner_pick.is_some(), "the panel is still up");
        assert_eq!(c.tools.corner.text.radius, "spattern");
    }

    /// Nor is the panel for a new offset.
    #[test]
    fn a_refused_new_offset_keeps_the_panel_open() {
        let (mut c, ctx, mut t, bottom) = rectangle();
        c.set_modify(Modify::Offset);
        let at = Pick::free(Vec2::new(10.0, 0.0));
        c.tool_event(ToolEvent::Click(at), Some(bottom), Units::Mm);
        for _ in 0..3 {
            run(&mut c, &ctx, &mut t, Vec::new());
        }
        run(&mut c, &ctx, &mut t, vec![Event::Text("spattern".into())]);
        enter(&mut c, &ctx, &mut t);
        assert!(c.tools.offset_draft.is_some(), "the panel is still up");
        assert_eq!(c.tools.corner.text.offset, "spattern");
        assert!(c.document().recipes().is_empty());
    }

    /// #950: a locked layer's objects give way to unlocked ones under the
    /// pointer, and no sweep takes them.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn locked_objects_give_way_and_are_not_swept() {
        use locus_doc::{Command, Geom};
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        let own = c.active_layer();
        c.apply_reporting(&Command::AddLayer {
            name: "Trace".to_owned(),
            colour: Default::default(),
            operation: locus_doc::Operation::Reference,
        });
        let trace = *c.document().layers().keys().find(|l| **l != own).unwrap();
        let line = |c: &mut AppState, layer, a: Vec2, b: Vec2| {
            let point = |c: &mut AppState, pos| {
                let id = locus_doc::EntityId::new(c.document().next_id());
                c.apply_reporting(&Command::AddEntity {
                    layer,
                    construction: false,
                    geom: Geom::Point { pos },
                    style: Default::default(),
                });
                id
            };
            let (start, end) = (point(c, a), point(c, b));
            let id = locus_doc::EntityId::new(c.document().next_id());
            c.apply_reporting(&Command::AddEntity {
                layer,
                construction: false,
                geom: Geom::Line { start, end },
                style: Default::default(),
            });
            (id, start, end)
        };
        // The trace first, so it has the lower ids and would win a tie. Its
        // end lies just off the drawing's line.
        let (under, under_end, _) = line(&mut c, trace, Vec2::new(5.0, 0.05), Vec2::new(5.0, 20.0));
        let (mine, start, end) = line(&mut c, own, Vec2::ZERO, Vec2::new(10.0, 0.0));
        c.apply_reporting(&Command::SetLayerLocked {
            id: trace,
            locked: true,
        });
        let at = |c: &AppState, p| hit::pick(&c.doc.scene.items, p, c.pick_tol());
        assert_eq!(
            at(&c, Vec2::new(5.0, 0.05)),
            Some(mine),
            "over a locked point"
        );
        assert_eq!(
            at(&c, Vec2::new(5.0, 20.0)).map(|i| c.is_locked(i)),
            Some(true)
        );
        assert_eq!(
            at(&c, Vec2::new(5.0, 10.0)),
            Some(under),
            "alone, it is picked"
        );
        assert!(c.is_locked(under_end));
        let all = Aabb::from_points(Vec2::new(-5.0, -5.0), Vec2::new(30.0, 30.0));
        let mut own_ids = vec![start, end, mine];
        own_ids.sort();
        for mode in [BoxMode::Window, BoxMode::Crossing] {
            let mut got = hit::box_select(&c.doc.scene.items, all, mode);
            got.sort();
            assert_eq!(got, own_ids);
        }
        c.select_all();
        assert_eq!(c.selection.items.iter().count(), 3);
    }
}

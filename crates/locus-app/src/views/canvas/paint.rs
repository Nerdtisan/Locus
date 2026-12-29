// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Paint brush tool (#434, m6-design §5, Shift+B): a freehand drag
//! becomes one chain of Bézier curves with a width profile (SPEC §7), or
//! with **Contour** on, the stroke's closed outline. One undo step (§11).
//!
//! The drag is sampled once a frame (position, time and a pen's force);
//! [`locus_stroke::freehand`] does the smoothing, fitting and widths. The
//! palette's settings are the tool's, kept for the session and never
//! stored in the document.

use crate::state::AppState;
use crate::touch::Contact;
use egui::PointerButton;
use locus_doc::{Command, EntityId, Geom, LayerId, Style};
use locus_stroke::{Freehand, FreehandOptions, Sample};

/// The palette (m6-design §5): kept between uses, never in the document.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaintSettings {
    /// 0 (follow the hand) to 100 (smoothest).
    pub smoothing: f64,
    /// Commit the stroke's outline as a closed shape instead of a path.
    pub contour: bool,
    /// Without a pen, a fast stroke comes out a little thinner.
    pub speed_width: bool,
}

impl Default for PaintSettings {
    fn default() -> Self {
        Self {
            smoothing: 50.0,
            contour: false,
            speed_width: true,
        }
    }
}

/// A stroke being painted: its samples and the zoom it was drawn at.
#[derive(Clone, Debug, Default)]
pub struct PaintStroke {
    pub samples: Vec<Sample>,
    pub mm_per_px: f64,
    /// The preview as drawn so far, in world mm: one piece per sample, made
    /// as it arrives and never remade (#791). Not the document.
    pub preview: Vec<[locus_geom::Vec2; 3]>,
    /// Samples already in `preview`, and the smoothed width factor there.
    fed: usize,
    factor: f64,
}

/// How the live Paint stroke is drawn (#791).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewLook {
    /// At its real width, as finished strokes with "Stroke width" on.
    Width,
    /// A thin line, as finished strokes with "Stroke width" off.
    Hairline,
}

/// The preview stops growing at this many triangles: a stroke that long is
/// still committed whole, it just draws its last stretch plainly.
const PREVIEW_MAX_TRIS: usize = 400_000;
/// How fast the previewed width follows the samples' (the fit smooths the
/// widths over about eight pixels; one step per frame is about one).
const PREVIEW_FOLLOW: f64 = 0.35;

impl PaintStroke {
    /// Extends the preview with the samples added since the last call, in
    /// `style` as it will be drawn (brush resolved from the document).
    /// Costs what the new samples cost, not the stroke's length.
    pub fn extend_preview(&mut self, style: &locus_doc::Style, o: FreehandOptions) {
        use locus_stroke::{Chain, LineStyle, Pressure, PressurePoint};
        let pen = self
            .samples
            .iter()
            .any(|p| p.pressure.is_some_and(|f| f > 0.0 && f < 1.0));
        let nib = style
            .line
            .brush
            .as_ref()
            .and_then(|u| u.resolved.as_deref())
            .is_some_and(|b| matches!(b.kind, locus_stroke::BrushKind::Calligraphic { .. }));
        let limits = locus_stroke::Limits::default();
        while self.fed < self.samples.len() {
            let i = self.fed;
            self.fed += 1;
            if i == 0 || self.preview.len() >= PREVIEW_MAX_TRIS {
                self.factor = locus_stroke::width_factor(&self.samples, 0, pen, o);
                continue;
            }
            let (a, b) = (self.samples[i - 1], self.samples[i]);
            let target = locus_stroke::width_factor(&self.samples, i, pen, o);
            self.factor += (target - self.factor) * PREVIEW_FOLLOW;
            let chain = Chain {
                segs: vec![locus_region::Seg::Line { a: a.pos, b: b.pos }],
                closed: false,
            };
            // Translucent, round caps would overlap and show darker joints:
            // butt ends keep every point covered about once.
            let mut line = LineStyle {
                cap: if style.opacity < 1.0 {
                    locus_doc::Cap::Butt
                } else {
                    locus_doc::Cap::Round
                },
                ..LineStyle::default()
            };
            let mut width = style.width;
            if nib {
                // The nib's own size and angle, its size by the pen's
                // pressure over this piece (a mouse has none: plain size).
                line.brush.clone_from(&style.line.brush);
                if pen {
                    let p = |s: &Sample| s.pressure.unwrap_or(0.5).clamp(0.0, 1.0);
                    line.pressure = Some(Pressure {
                        points: vec![
                            PressurePoint::new(0.0, p(&a)),
                            PressurePoint::new(1.0, p(&b)),
                        ],
                    });
                }
            } else {
                // A plain line (or a brush that isn't a nib): the style's
                // width times the pen's or the speed's factor.
                width *= self.factor;
            }
            let tol = (0.25 * o.mm_per_px).max(1e-4);
            let _ = locus_stroke::mesh(&chain, width, &line, tol, &limits, &mut self.preview);
        }
    }
}

/// The command that adds `f` to `layer` with `style` (the profile set,
/// when it has one), and with `contour` (the Expand tolerance) expands it
/// to its outline in the same step. Ids are predicted from `next`, as the
/// drawing tools do.
pub(crate) fn stroke_command(
    next: u64,
    layer: LayerId,
    style: &Style,
    construction: bool,
    f: &Freehand,
    contour: Option<f64>,
) -> Command {
    let mut style = style.clone();
    if style.line.brush.is_none() {
        style.line.profile.clone_from(&f.profile);
    }
    // Kept whatever the drawing style is, so a nib put on later can use it
    // (#688); a mouse stroke has none and clears any left in the style.
    style.line.pressure.clone_from(&f.pressure);
    let mut id = next;
    let mut commands = Vec::with_capacity(f.cubics.len() * 4 + 2);
    let mut add = |commands: &mut Vec<Command>, geom: Geom| {
        commands.push(Command::AddEntity {
            layer,
            construction,
            geom,
            style: style.clone(),
        });
        let e = EntityId::new(id);
        id += 1;
        e
    };
    let mut curves = Vec::with_capacity(f.cubics.len());
    let mut prev: Option<EntityId> = None;
    for c in &f.cubics {
        let start = match prev {
            Some(p) => p,
            None => add(&mut commands, Geom::Point { pos: c.p0 }),
        };
        let start_ctrl = add(&mut commands, Geom::Point { pos: c.c0 });
        let end_ctrl = add(&mut commands, Geom::Point { pos: c.c1 });
        let end = add(&mut commands, Geom::Point { pos: c.p1 });
        curves.push(add(
            &mut commands,
            Geom::Bezier {
                start,
                start_ctrl,
                end_ctrl,
                end,
            },
        ));
        prev = Some(end);
    }
    if let Some(tol) = contour {
        commands.push(Command::ExpandStyle {
            entities: curves,
            tol,
            mode: locus_doc::expand::ExpandMode::default(),
        });
    }
    Command::Compound {
        label: if contour.is_some() {
            "Paint contour".to_owned()
        } else {
            "Paint stroke".to_owned()
        },
        commands,
    }
}

/// Adds a frame's sample, unless the hand and the pen's pressure are where
/// they were: holding still must not grow the stroke (and the preview line
/// drawn every frame) by a sample per frame. The fit merges repeats anyway,
/// so the stroke is the same (#688, owner b11 "laggy").
fn add_sample(s: &mut PaintStroke, new: Sample) {
    if s.samples
        .last()
        .is_some_and(|l| l.pos == new.pos && l.pressure == new.pressure)
    {
        return;
    }
    s.samples.push(new);
}

impl AppState {
    /// Drags with the Paint brush: press starts a stroke, each frame adds
    /// a sample, release commits it.
    pub(crate) fn paint_input(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        rect: egui::Rect,
        expand_tol: f64,
    ) {
        let (time, force) = ui.input(|i| {
            let force = i.events.iter().rev().find_map(|e| match e {
                egui::Event::Touch { force, .. } if Contact::from_force(*force) == Contact::Pen => {
                    force.map(f64::from)
                }
                _ => None,
            });
            (i.time, force)
        });
        if force.is_some() {
            crate::touch::note_pen_pressure(ui.ctx());
        }
        let world = |p: egui::Pos2| self.view.camera.to_world(p, rect);
        if resp.drag_started_by(PointerButton::Primary)
            && let Some(o) = ui.input(|i| i.pointer.press_origin())
        {
            self.tools.paint_stroke = Some(PaintStroke {
                samples: vec![Sample {
                    pos: world(o),
                    time,
                    pressure: force,
                }],
                mm_per_px: 1.0 / self.view.camera.pt_per_mm,
                ..PaintStroke::default()
            });
        }
        if resp.dragged_by(PointerButton::Primary)
            && let Some(p) = resp.interact_pointer_pos()
        {
            let pos = world(p);
            if let Some(s) = self.tools.paint_stroke.as_mut()
                && s.samples.len() < locus_stroke::MAX_SAMPLES * 4
            {
                add_sample(
                    s,
                    Sample {
                        pos,
                        time,
                        pressure: force,
                    },
                );
            }
        }
        // The preview takes the new samples (#791): the width as it will be.
        if self.tools.paint_stroke.is_some() {
            let style = self.document().resolved(self.drawing_style());
            let p = self.tools.paint;
            if let Some(s) = self.tools.paint_stroke.as_mut() {
                let o = FreehandOptions {
                    smoothing: p.smoothing,
                    mm_per_px: s.mm_per_px,
                    speed_width: p.speed_width,
                };
                s.extend_preview(&style, o);
            }
        }
        if resp.drag_stopped_by(PointerButton::Primary)
            && let Some(s) = self.tools.paint_stroke.take()
        {
            self.paint_commit(&s, expand_tol);
        }
        // Esc drops a stroke in progress, else leaves the tool.
        if ui.input(|i| i.key_pressed(egui::Key::Escape))
            && self.tools.paint_stroke.take().is_none()
        {
            self.set_tool(crate::tools::Tool::Select);
        }
    }

    /// Fit `s` and add it as one undo step; a failure goes to the status bar.
    pub(crate) fn paint_commit(&mut self, s: &PaintStroke, expand_tol: f64) {
        let p = self.tools.paint;
        let o = FreehandOptions {
            smoothing: p.smoothing,
            mm_per_px: s.mm_per_px,
            speed_width: p.speed_width,
        };
        let f = match locus_stroke::freehand(&s.samples, o) {
            Ok(Some(f)) => f,
            Ok(None) => return,
            Err(e) => {
                self.doc.notice = Some(e.to_string());
                return;
            }
        };
        let cmd = stroke_command(
            self.document().next_id(),
            self.active_layer(),
            &self.drawing_style(),
            self.doc.construction_linetype,
            &f,
            p.contour.then_some(expand_tol),
        );
        match self.apply_stroke(&cmd) {
            Ok(()) => self.doc.notice = None,
            Err(e) => self.doc.notice = Some(e.to_string()),
        }
    }

    /// How the stroke being painted is shown: at its width when the
    /// "Stroke width" view option is on, else as a thin line (#791).
    pub(crate) fn paint_preview(&self) -> PreviewLook {
        if self.stroke_preview() {
            PreviewLook::Width
        } else {
            PreviewLook::Hairline
        }
    }

    /// The colour the finished stroke will have: the style's own, or the
    /// active layer's, at the style's opacity (#791).
    pub(crate) fn paint_preview_colour(&self) -> [u8; 4] {
        let style = self.drawing_style();
        let [r, g, b] = match style.stroke {
            locus_doc::Stroke::Colour(c) => c,
            locus_doc::Stroke::ByLayer => self
                .document()
                .layer(self.active_layer())
                .map_or([0, 0, 0], |l| l.colour),
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let a = (style.opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        [r, g, b, a]
    }

    /// The stroke being painted, drawn as the hand goes.
    pub(crate) fn draw_paint_preview(&self, frame: &crate::render::Frame<'_>) {
        let Some(s) = &self.tools.paint_stroke else {
            return;
        };
        // Like finished lines, the preview follows "Stroke width": off, it is
        // the thin line the stroke will be, so release is no jump (#791).
        if self.paint_preview() == PreviewLook::Hairline {
            let pts: Vec<egui::Pos2> = s
                .samples
                .iter()
                .map(|p| frame.view.to_screen(p.pos, frame.rect))
                .collect();
            frame.painter.add(egui::Shape::line(
                pts,
                egui::Stroke::new(1.5, frame.pal.hover),
            ));
            return;
        }
        // The stroke as it will be (#791), in its own colour or its layer's.
        let [r, g, b, a] = self.paint_preview_colour();
        frame.draw_triangles(std::iter::once((
            s.preview.as_slice(),
            egui::Color32::from_rgba_unmultiplied(r, g, b, a),
        )));
    }

    /// The palette in the tool strip (m6-design §5).
    pub(crate) fn paint_options_ui(&mut self, ui: &mut egui::Ui) {
        // Whose options these are, so the row is easy to find.
        ui.label(egui::RichText::new("Paint brush").strong());
        let p = &mut self.tools.paint;
        smoothing_ui(ui, &mut p.smoothing);
        crate::theme::checkbox(ui, &mut p.contour, "Contour").on_hover_text(
            "Add the stroke's outline as a closed shape instead of a path with a width",
        );
        crate::theme::checkbox(ui, &mut p.speed_width, "Speed affects width")
            .on_hover_text("With a mouse, a fast stroke comes out a little thinner");
    }
}

/// The Smoothing slider with its label and number, whole in a narrow pane
/// (#1015): on a row of their own when the current one is too short, with a
/// shorter slider when even that is.
fn smoothing_ui(ui: &mut egui::Ui, value: &mut f64) {
    // The pane, not the content: a wide row elsewhere makes the content wider.
    let right = ui.max_rect().right().min(ui.clip_rect().right());
    let usual = ui.spacing().slider_width;
    let gap = ui.spacing().item_spacing.x;
    let font = egui::TextStyle::Body.resolve(ui.style());
    let label = ui
        .painter()
        .layout_no_wrap("Smoothing".to_owned(), font, egui::Color32::PLACEHOLDER)
        .size()
        .x;
    let beside = label + gap + gap + ui.spacing().interact_size.x;
    if ui.cursor().left() + beside + usual > right && ui.cursor().left() > ui.max_rect().left() {
        ui.end_row();
    }
    ui.label("Smoothing");
    let room = right - ui.max_rect().left() - beside;
    ui.spacing_mut().slider_width = usual.min(room).max(MIN_SLIDER);
    crate::theme::slider(ui, egui::Slider::new(value, 0.0..=100.0).integer())
        .on_hover_text("How much the stroke evens out your hand: 0 follows it exactly");
    ui.spacing_mut().slider_width = usual;
}

/// Below this a slider can no longer be dragged to a value.
const MIN_SLIDER: f32 = 40.0;

#[cfg(test)]
#[allow(clippy::unwrap_used)] // fixtures built in the test
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;
    use crate::tools::Tool;
    use locus_geom::Vec2;

    fn wave() -> Vec<Sample> {
        (0..120)
            .map(|i| {
                let x = i as f64 * 0.5;
                Sample {
                    pos: Vec2::new(x, 5.0 * (x / 8.0).sin()),
                    time: if i < 60 {
                        i as f64 * 0.05
                    } else {
                        3.0 + (i - 60) as f64 * 0.002
                    },
                    pressure: None,
                }
            })
            .collect()
    }

    fn stroke() -> PaintStroke {
        PaintStroke {
            samples: wave(),
            mm_per_px: 0.1,
            ..PaintStroke::default()
        }
    }

    /// A frame at `time`, the pointer held down or not, driving the regions.
    fn frame(c: &mut AppState, ctx: &egui::Context, time: f64, button: Option<bool>) {
        let mut input = egui::RawInput {
            time: Some(time),
            ..egui::RawInput::default()
        };
        if let Some(pressed) = button {
            input.events.push(egui::Event::PointerButton {
                pos: egui::pos2(10.0, 10.0),
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
        }
        let _ = ctx.run_ui(input, |ui| c.drive_regions(ui.ctx())).cleared();
    }

    /// A released stroke leaves the regions to the pause (#795): not while
    /// the pointer is down, and once it has rested they are worked out and
    /// the rest of the rebuild follows. The document is as with `apply`.
    #[test]
    fn a_stroke_waits_for_a_pause_and_never_for_a_pointer_that_is_down() {
        let mut c = AppState::default();
        c.set_tool(Tool::Paint);
        let mut now = AppState::default();
        now.set_tool(Tool::Paint);
        c.paint_commit(&stroke(), 0.01);
        now.paint_commit(&stroke(), 0.01);
        assert!(c.doc.sketcher.regions_pending());
        let ctx = egui::Context::default();
        frame(&mut c, &ctx, 1.0, None);
        frame(&mut c, &ctx, 1.1, None);
        assert!(c.doc.sketcher.regions_pending(), "not before the pause");
        // A pointer held down (the next stroke begun) keeps waiting.
        frame(&mut c, &ctx, 1.5, Some(true));
        frame(&mut c, &ctx, 2.5, None);
        assert!(c.doc.sketcher.regions_pending(), "never while it is down");
        // Released: the pause starts again, then ends.
        frame(&mut c, &ctx, 3.0, Some(false));
        frame(&mut c, &ctx, 3.1, None);
        assert!(c.doc.sketcher.regions_pending());
        frame(&mut c, &ctx, 3.5, None);
        assert!(!c.doc.sketcher.regions_pending());
        assert!(!c.doc.regions_followup);
        assert_eq!(c.regions().len(), now.regions().len());
        assert_eq!(
            locus_doc::file::save(c.document()).unwrap(),
            locus_doc::file::save(now.document()).unwrap()
        );
    }

    /// One stroke is one undo step: a chain of joined Béziers, all with
    /// the drawing style's width and the stroke's profile.
    #[test]
    fn a_stroke_is_one_step_of_joined_curves_with_a_profile() {
        let mut c = AppState::default();
        c.set_tool(Tool::Paint);
        let before = c.document().entities().len();
        c.paint_commit(&stroke(), 0.01);
        let doc = c.document();
        let curves: Vec<_> = doc
            .entities()
            .iter()
            .filter(|(_, e)| matches!(e.geom, Geom::Bezier { .. }))
            .collect();
        assert!(!curves.is_empty());
        for (_, e) in &curves {
            let p = e.style.line.profile.as_ref().unwrap();
            assert!(p.validate().is_ok());
        }
        // Joined end to end: each curve starts where the last one ended.
        let ends: Vec<(EntityId, EntityId)> = curves
            .iter()
            .filter_map(|(_, e)| match e.geom {
                Geom::Bezier { start, end, .. } => Some((start, end)),
                _ => None,
            })
            .collect();
        for w in ends.windows(2) {
            assert_eq!(w[0].1, w[1].0);
        }
        assert_eq!(c.undo_label(), Some("Paint stroke"));
        c.undo();
        assert_eq!(c.document().entities().len(), before);
    }

    /// A pen's force along the stroke.
    fn pen_stroke() -> PaintStroke {
        let mut s = stroke();
        let n = s.samples.len() as f64;
        for (i, p) in s.samples.iter_mut().enumerate() {
            p.pressure = Some(0.15 + 0.7 * i as f64 / n);
        }
        s
    }

    fn pressures(c: &AppState) -> Vec<Option<locus_stroke::Pressure>> {
        c.document()
            .entities()
            .iter()
            .filter(|(_, e)| matches!(e.geom, Geom::Bezier { .. }))
            .map(|(_, e)| e.style.line.pressure.clone())
            .collect()
    }

    /// The pen's pressure is kept on every curve of the stroke (#688), the
    /// same value so they stay one stroke; a mouse keeps none.
    #[test]
    fn a_pen_stroke_keeps_its_pressure_and_a_mouse_stroke_none() {
        let mut c = AppState::default();
        c.set_tool(Tool::Paint);
        c.paint_commit(&pen_stroke(), 0.01);
        let all = pressures(&c);
        assert!(all.len() > 1);
        let first = all[0].clone().unwrap();
        assert!(first.validate().is_ok());
        assert!(first.at(1.0) > first.at(0.0) + 0.3, "a rising force");
        assert!(all.iter().all(|p| p.as_ref() == Some(&first)));
        // Carrying it makes no difference to what joins into a stroke.
        let strokes = c.document().strokes().len();
        c.undo();
        c.paint_commit(&stroke(), 0.01);
        assert!(pressures(&c).iter().all(Option::is_none));
        assert_eq!(c.document().strokes().len(), strokes);
    }

    /// With a nib on, the width profile is left out but the pressure is
    /// kept, so taking the brush off, or changing it, loses nothing.
    #[test]
    fn pressure_is_kept_whatever_brush_is_on() {
        let mut c = AppState::default();
        c.set_tool(Tool::Paint);
        c.apply_reporting(&Command::AddBrush {
            brush: locus_stroke::Brush {
                name: "Nib".to_owned(),
                uid: 0,
                kind: locus_stroke::BrushKind::Calligraphic {
                    angle: 0.5,
                    roundness: 0.2,
                    size: 2.0,
                    variation: locus_stroke::Variation::Fixed,
                },
            },
            apply: Vec::new(),
        });
        let id = c
            .document()
            .brushes()
            .keys()
            .map(|b| b.get())
            .max()
            .unwrap();
        c.doc.current_style.line.brush = Some(locus_stroke::BrushUse::new(id));
        c.paint_commit(&pen_stroke(), 0.01);
        let doc = c.document();
        let curves: Vec<_> = doc
            .entities()
            .iter()
            .filter(|(_, e)| matches!(e.geom, Geom::Bezier { .. }))
            .collect();
        assert!(!curves.is_empty());
        for (_, e) in curves {
            assert!(e.style.line.profile.is_none() && e.style.line.brush.is_some());
            assert!(e.style.line.pressure.is_some());
        }
    }

    /// Contour: the outline, closed, in the same single step; no Béziers
    /// with a profile are left.
    #[test]
    fn contour_commits_the_closed_outline_in_one_step() {
        let mut c = AppState::default();
        c.set_tool(Tool::Paint);
        c.tools.paint.contour = true;
        let before = c.document().entities().len();
        c.paint_commit(&stroke(), 0.01);
        assert_eq!(c.undo_label(), Some("Paint contour"));
        let doc = c.document();
        assert!(doc.entities().len() > before + 4);
        assert!(
            doc.entities()
                .iter()
                .all(|(_, e)| e.style.line.profile.is_none())
        );
        c.undo();
        assert_eq!(c.document().entities().len(), before);
    }

    /// A click (no movement) adds nothing and no undo step.
    #[test]
    fn a_click_adds_nothing() {
        let mut c = AppState::default();
        c.set_tool(Tool::Paint);
        let before = c.document().entities().len();
        let dot = PaintStroke {
            samples: vec![
                Sample {
                    pos: Vec2::new(1.0, 1.0),
                    time: 0.0,
                    pressure: None,
                };
                3
            ],
            mm_per_px: 0.1,
            ..PaintStroke::default()
        };
        c.paint_commit(&dot, 0.01);
        assert_eq!(c.document().entities().len(), before);
        assert_eq!(c.undo_label(), None);
    }

    /// Real canvas frames: a mouse drag with the Paint brush (Shift+B
    /// picks it, B alone still toggles the Brushes pane) gives one stroke
    /// of joined curves with a width profile, as one undo step.
    #[test]
    fn a_mouse_drag_paints_one_stroke() {
        use egui::{Event, Pos2, Rect};
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.view.auto_fit = false;
        c.view.camera.center = Vec2::new(0.0, 0.0);
        c.view.camera.pt_per_mm = 5.0;
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let mut frame = |c: &mut AppState, events: Vec<Event>, dt: f64| {
            t += dt;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0))),
                time: Some(t),
                events,
                ..egui::RawInput::default()
            };
            let settings = crate::settings::Settings::default();
            let mut status = crate::app::Status::default();
            let _ = ctx
                .run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
                .cleared();
        };
        frame(&mut c, vec![], 0.02);
        c.set_tool(Tool::Paint);
        let before = c.document().entities().len();
        let s = |c: &AppState, w| c.view.camera.to_screen(w, c.view.rect);
        let at = |k: usize| {
            let x = -40.0 + k as f64;
            Vec2::new(x, 10.0 * (x / 12.0).sin())
        };
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let p0 = s(&c, at(0));
        frame(&mut c, vec![Event::PointerMoved(p0)], 0.02);
        frame(&mut c, vec![button(p0, true)], 0.02);
        for k in 1..=80 {
            let p = s(&c, at(k));
            // The second half three times faster.
            frame(
                &mut c,
                vec![Event::PointerMoved(p)],
                if k < 40 { 0.03 } else { 0.01 },
            );
            if k == 1 {
                assert!(c.tools.paint_stroke.is_some(), "the drag started a stroke");
            }
        }
        let p1 = s(&c, at(80));
        frame(&mut c, vec![button(p1, false)], 0.02);
        frame(&mut c, vec![], 0.02);
        assert!(c.tools.paint_stroke.is_none());
        assert_eq!(c.undo_label(), Some("Paint stroke"));
        let doc = c.document();
        let curves: Vec<_> = doc
            .entities()
            .iter()
            .filter(|(_, e)| matches!(e.geom, Geom::Bezier { .. }))
            .collect();
        assert!(!curves.is_empty() && doc.entities().len() > before);
        assert!(curves.iter().all(|(_, e)| {
            e.style
                .line
                .profile
                .as_ref()
                .is_some_and(|p| p.validate().is_ok())
        }));
        assert_eq!(
            c.tool(),
            Tool::Paint,
            "the tool stays on for the next stroke"
        );
    }
    /// The pen-pressure hint stays until a pen has reported pressure.
    #[test]
    fn the_pen_hint_goes_once_pressure_is_seen() {
        let ctx = egui::Context::default();
        assert!(!crate::touch::pen_pressure_seen(&ctx));
        crate::touch::note_pen_pressure(&ctx);
        assert!(crate::touch::pen_pressure_seen(&ctx));
    }

    /// Holding the pen still adds no samples; moving or pressing harder does.
    #[test]
    fn a_still_hand_adds_no_samples() {
        let mut s = PaintStroke::default();
        let at = |x: f64, p: Option<f64>| Sample {
            pos: Vec2::new(x, 0.0),
            time: 0.0,
            pressure: p,
        };
        add_sample(&mut s, at(0.0, Some(0.4)));
        add_sample(&mut s, at(0.0, Some(0.4)));
        add_sample(&mut s, at(0.0, Some(0.4)));
        assert_eq!(s.samples.len(), 1);
        add_sample(&mut s, at(0.0, Some(0.6)));
        add_sample(&mut s, at(1.0, Some(0.6)));
        assert_eq!(s.samples.len(), 3);
    }

    /// Timing, not a check (#688, owner b11 "laggy"): commit a long pen
    /// stroke, put a pressure nib on it, and build the canvas triangles.
    /// `cargo test --release -p locus-app -- --ignored paint_timing --nocapture`
    #[test]
    #[ignore = "timing log"]
    fn paint_timing() {
        use std::collections::BTreeSet;
        use std::time::Instant;
        for n in [300_usize, 1200, 4000] {
            let mut c = AppState::default();
            c.set_tool(Tool::Paint);
            let samples: Vec<Sample> = (0..n)
                .map(|i| {
                    let x = i as f64 * 0.15;
                    Sample {
                        pos: Vec2::new(x, 12.0 * (x / 9.0).sin()),
                        time: i as f64 * 0.008,
                        pressure: Some(0.5 + 0.4 * (i as f64 / 40.0).sin()),
                    }
                })
                .collect();
            let s = PaintStroke {
                samples,
                mm_per_px: 0.1,
                ..PaintStroke::default()
            };
            let t0 = Instant::now();
            c.paint_commit(&s, 0.01);
            let commit = t0.elapsed();
            let ids: Vec<EntityId> = c
                .document()
                .entities()
                .iter()
                .filter(|(_, e)| matches!(e.geom, Geom::Bezier { .. }))
                .map(|(i, _)| i)
                .collect();
            let nib = crate::views::brush_ui::new_nib(c.document(), 0.8);
            let t1 = Instant::now();
            c.add_brush(nib, &ids);
            let brush = t1.elapsed();
            let doc = c.document();
            let scene = crate::scene::Scene::build(doc, &BTreeSet::new(), &BTreeSet::new());
            let mut m = crate::views::canvas::strokes::StrokeMesh::default();
            let t2 = Instant::now();
            m.refresh(1, doc, &scene);
            let tris: usize = m.parts(false, f64::INFINITY).map(|(t, _)| t.len()).sum();
            let mesh = t2.elapsed();
            let t3 = Instant::now();
            m.refresh(2, doc, &scene);
            let _ = m.parts(false, f64::INFINITY).count();
            let again = t3.elapsed();
            std::println!(
                "samples {n}: curves {}, commit {:?}, add brush {:?}, mesh {:?} ({tris} tris), unchanged refresh {:?}",
                ids.len(),
                commit,
                brush,
                mesh,
                again
            );
        }
    }
    /// Timing, not a check: egui's cost of the live preview polyline
    /// (`draw_paint_preview`) at `n` samples, every frame of a drag.
    #[test]
    #[ignore = "timing log"]
    fn preview_line_timing() {
        use std::time::Instant;
        for (n, w) in [
            (300_usize, 3.0_f32),
            (1200, 3.0),
            (4000, 3.0),
            (4000, 40.0),
            (16000, 40.0),
        ] {
            let pts: Vec<egui::Pos2> = (0..n)
                .map(|i| egui::pos2(i as f32 * 0.2, 80.0 + 40.0 * (i as f32 / 30.0).sin()))
                .collect();
            let ctx = egui::Context::default();
            let t0 = Instant::now();
            let mut tris = 0;
            for _ in 0..20 {
                let out = ctx
                    .run_ui(egui::RawInput::default(), |ui| {
                        ui.painter().add(egui::Shape::line(
                            pts.clone(),
                            egui::Stroke::new(w, egui::Color32::RED),
                        ));
                    })
                    .cleared();
                let jobs = ctx.tessellate(out.shapes, 1.0);
                tris = jobs
                    .iter()
                    .map(|j| match &j.primitive {
                        egui::epaint::Primitive::Mesh(m) => m.indices.len() / 3,
                        _ => 0,
                    })
                    .sum::<usize>();
            }
            std::println!(
                "preview {n} pts, width {w}: {:?} per frame, {tris} tris",
                t0.elapsed() / 20
            );
        }
    }
    /// The preview's width across the path at `x`: the extent in y of its
    /// triangles within a thin slice of a horizontal stroke.
    fn preview_width_at(tris: &[[Vec2; 3]], x: f64) -> f64 {
        let (mut lo, mut hi) = (f64::MAX, f64::MIN);
        for t in tris {
            for p in t {
                if (p.x - x).abs() < 0.05 {
                    lo = lo.min(p.y);
                    hi = hi.max(p.y);
                }
            }
        }
        hi - lo
    }

    /// A straight horizontal stroke of `n` samples, 0.5 mm apart, with a
    /// pressure that swings (a pen) or none (a mouse at a steady speed).
    fn straight(n: usize, pen: bool) -> Vec<Sample> {
        (0..n)
            .map(|i| Sample {
                pos: Vec2::new(i as f64 * 0.5, 0.0),
                time: i as f64 * 0.016,
                pressure: pen.then(|| 0.5 + 0.4 * (i as f64 / 25.0).sin()),
            })
            .collect()
    }

    fn live(samples: &[Sample], style: &locus_doc::Style, o: FreehandOptions) -> Vec<[Vec2; 3]> {
        let mut s = PaintStroke {
            mm_per_px: o.mm_per_px,
            ..PaintStroke::default()
        };
        // As the hand moves: a sample per frame.
        for p in samples {
            s.samples.push(*p);
            s.extend_preview(style, o);
        }
        s.preview
    }

    /// The preview's width follows the finished stroke's profile: measured
    /// at every 10th sample, short and long, pen and mouse, within a stated
    /// tolerance (#791). Prints the largest difference.
    #[test]
    fn the_preview_width_matches_the_finished_stroke() {
        let style = locus_doc::Style {
            width: 1.0,
            ..locus_doc::Style::default()
        };
        let o = FreehandOptions {
            smoothing: 50.0,
            mm_per_px: 0.1,
            speed_width: true,
        };
        let mut worst = 0.0_f64;
        for (n, pen) in [(60_usize, true), (60, false), (1500, true), (1500, false)] {
            let samples = straight(n, pen);
            let tris = live(&samples, &style, o);
            let f = locus_stroke::freehand(&samples, o).unwrap().unwrap();
            let total = (n - 1) as f64 * 0.5;
            let mut case = 0.0_f64;
            for i in (8..n - 8).step_by(10) {
                let x = i as f64 * 0.5;
                let want = f.profile.as_ref().map_or(1.0, |p| {
                    let (l, r) = p.at(x / total);
                    (l + r) / 2.0
                });
                let got = preview_width_at(&tris, x);
                let d = (got - style.width * want).abs();
                worst = worst.max(d);
                case = case.max(d);
                assert!(
                    d < 0.15,
                    "n {n} pen {pen} x {x}: {got} vs {}",
                    style.width * want
                );
            }
            std::println!("  n {n} pen {pen}: largest difference {case:.3} mm");
        }
        std::println!("largest preview width difference: {worst:.3} mm (stroke width 1 mm)");
    }

    /// A mouse stroke with a pressure nib draws at the nib's plain size, as
    /// the finished stroke does (no pressure to follow).
    #[test]
    fn a_mouse_stroke_with_a_pressure_nib_previews_at_plain_size() {
        use locus_stroke::{Brush, BrushKind, BrushUse, Variation};
        let mut u = BrushUse::new(1);
        u.resolved = Some(std::sync::Arc::new(Brush {
            name: "n".to_owned(),
            uid: 0,
            kind: BrushKind::Calligraphic {
                angle: 0.0,
                roundness: 1.0,
                size: 2.0,
                variation: Variation::Pressure { amount: 0.8 },
            },
        }));
        let mut style = locus_doc::Style::default();
        style.line.brush = Some(u);
        let o = FreehandOptions {
            smoothing: 50.0,
            mm_per_px: 0.1,
            speed_width: true,
        };
        let tris = live(&straight(40, false), &style, o);
        let w = preview_width_at(&tris, 10.0);
        assert!((w - 2.0).abs() < 0.05, "{w}");
    }

    /// The preview is not the document: nothing is added until release, and
    /// Esc drops it with the stroke.
    #[test]
    fn the_preview_changes_no_document_and_esc_drops_it() {
        let mut c = AppState::default();
        c.set_tool(Tool::Paint);
        let before = c.document().entities().len();
        let mut s = stroke();
        s.extend_preview(
            &locus_doc::Style::default(),
            FreehandOptions {
                smoothing: 50.0,
                mm_per_px: 0.1,
                speed_width: true,
            },
        );
        assert!(!s.preview.is_empty());
        c.tools.paint_stroke = Some(s);
        assert_eq!(c.document().entities().len(), before);
        assert_eq!(c.undo_label(), None);
        c.tools.paint_stroke = None;
        assert!(c.tools.paint_stroke.is_none());
    }

    /// Timing, not a check: the cost of one frame's new sample, and of
    /// mapping the whole preview, at stroke lengths (#791, 16 ms budget).
    /// `cargo test --release -p locus-app -- --ignored live_preview_timing --nocapture`
    #[test]
    #[ignore = "timing log"]
    fn live_preview_timing() {
        use locus_stroke::{Brush, BrushKind, BrushUse, Variation};
        use std::time::Instant;
        let mut u = BrushUse::new(1);
        u.resolved = Some(std::sync::Arc::new(Brush {
            name: "n".to_owned(),
            uid: 0,
            kind: BrushKind::Calligraphic {
                angle: 0.7,
                roundness: 0.3,
                size: 2.0,
                variation: Variation::Pressure { amount: 0.8 },
            },
        }));
        let mut nib = locus_doc::Style::default();
        nib.line.brush = Some(u);
        let plain = locus_doc::Style::default();
        let o = FreehandOptions {
            smoothing: 50.0,
            mm_per_px: 0.1,
            speed_width: true,
        };
        for (label, style) in [("plain", &plain), ("nib", &nib)] {
            for n in [300_usize, 1200, 4000, 16000] {
                let samples: Vec<Sample> = (0..n)
                    .map(|i| Sample {
                        pos: Vec2::new(i as f64 * 0.15, 12.0 * (i as f64 / 60.0).sin()),
                        time: i as f64 * 0.008,
                        pressure: Some(0.5 + 0.4 * (i as f64 / 40.0).sin()),
                    })
                    .collect();
                let mut s = PaintStroke {
                    mm_per_px: 0.1,
                    ..PaintStroke::default()
                };
                let mut worst = std::time::Duration::ZERO;
                let t0 = Instant::now();
                for p in &samples {
                    s.samples.push(*p);
                    let t = Instant::now();
                    s.extend_preview(style, o);
                    worst = worst.max(t.elapsed());
                }
                let all = t0.elapsed();
                // Mapping every triangle to the screen, as a frame draws.
                let t = Instant::now();
                let mapped: usize = s
                    .preview
                    .iter()
                    .filter(|tri| tri.iter().any(|p| p.x > -1e9))
                    .map(|tri| tri.iter().map(|p| (p.x * 3.0) as i64).sum::<i64>() as usize & 1)
                    .sum();
                let map = t.elapsed();
                std::println!(
                    "{label} {n} samples: {} tris, worst new-sample cost {worst:?}, mean {:?}, whole preview map {map:?} ({mapped})",
                    s.preview.len(),
                    all / n as u32
                );
            }
        }
    }

    /// The live stroke follows the "Stroke width" option, as finished lines
    /// do: off it is a thin line, on it has its width (#791).
    #[test]
    fn the_preview_follows_the_stroke_width_option() {
        let mut c = AppState::default();
        c.set_tool(Tool::Paint);
        let on = c.stroke_preview();
        let look = |c: &AppState| c.paint_preview();
        let want = |on| {
            if on {
                PreviewLook::Width
            } else {
                PreviewLook::Hairline
            }
        };
        assert_eq!(look(&c), want(on));
        c.set_stroke_preview(!on);
        assert_eq!(look(&c), want(!on));
        c.set_stroke_preview(on);
        assert_eq!(look(&c), want(on));
    }

    /// The live stroke has the colour the finished one will: the style's
    /// own, else its layer's (#791).
    #[test]
    fn the_preview_has_the_strokes_colour() {
        let mut c = AppState::default();
        c.set_tool(Tool::Paint);
        let by_layer = c.paint_preview_colour();
        let layer = c.document().layer(c.active_layer()).map(|l| l.colour);
        assert_eq!(Some([by_layer[0], by_layer[1], by_layer[2]]), layer);
        assert_eq!(by_layer[3], 255);
        c.doc.current_style.stroke = locus_doc::Stroke::Colour([12, 200, 99]);
        c.doc.current_style.opacity = 0.5;
        assert_eq!(c.paint_preview_colour(), [12, 200, 99, 128]);
    }

    /// Real input route (#791): pointer down, moves, an Esc key event, more
    /// moves, pointer up. Nothing is painted, no undo step, no preview left,
    /// and Esc stayed in the tool (it dropped the stroke, not the tool).
    #[test]
    fn esc_mid_stroke_leaves_nothing_behind() {
        use egui::{Event, Pos2, Rect};
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.view.auto_fit = false;
        c.view.camera.center = Vec2::new(0.0, 0.0);
        c.view.camera.pt_per_mm = 5.0;
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let mut frame = |c: &mut AppState, events: Vec<Event>| {
            t += 0.02;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0))),
                time: Some(t),
                events,
                ..egui::RawInput::default()
            };
            let settings = crate::settings::Settings::default();
            let mut status = crate::app::Status::default();
            let _ = ctx
                .run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
                .cleared();
        };
        frame(&mut c, vec![]);
        c.set_tool(Tool::Paint);
        let before = c.document().entities().len();
        let s =
            |c: &AppState, x: f64, y: f64| c.view.camera.to_screen(Vec2::new(x, y), c.view.rect);
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let p0 = s(&c, -30.0, 0.0);
        frame(&mut c, vec![Event::PointerMoved(p0)]);
        frame(&mut c, vec![button(p0, true)]);
        for k in 1..=30 {
            let p = s(&c, -30.0 + k as f64, 8.0 * (k as f64 / 5.0).sin());
            frame(&mut c, vec![Event::PointerMoved(p)]);
        }
        let live = c.tools.paint_stroke.as_ref().map_or(0, |s| s.preview.len());
        assert!(live > 0, "a preview while drawing");
        frame(
            &mut c,
            vec![Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(
            c.tools.paint_stroke.is_none(),
            "Esc dropped the stroke and its preview"
        );
        for k in 31..=40 {
            let p = s(&c, -30.0 + k as f64, 3.0);
            frame(&mut c, vec![Event::PointerMoved(p)]);
        }
        let p1 = s(&c, 10.0, 3.0);
        frame(&mut c, vec![button(p1, false)]);
        frame(&mut c, vec![]);
        assert!(c.tools.paint_stroke.is_none(), "no stroke after release");
        assert_eq!(c.document().entities().len(), before, "nothing painted");
        assert_eq!(c.undo_label(), None, "no undo step");
        assert_eq!(c.tool(), Tool::Paint, "Esc kept the tool");
    }
}

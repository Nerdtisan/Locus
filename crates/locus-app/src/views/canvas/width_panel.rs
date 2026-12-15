// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Width tool's command panel (#524, ADR 0017, M6 design §4): docked to
//! the canvas's top-right corner like every command dialog (#330), so what
//! the tool does isn't hidden behind modifiers. **Sides** picks whether a
//! drag or a typed width changes both sides of the stroke or one of them;
//! the selected width point's width and position are typed here, and points
//! are added and deleted. Each change is one `SetStyle`, one undo step
//! (SPEC §11).

use super::dialog::{Header, close_footer, command_dialog, row, segmented};
use super::width_tool::{MIN_GAP, Sides, inserted_at, moved_to, set_sides};
use crate::state::AppState;
use crate::theme::LengthField as _;
use crate::theme::{Edit, number};
use locus_stroke::{MAX_SIDE_FACTOR, MAX_WIDTH_POINTS, WidthPoint, WidthProfile};

/// What each drag does, under the fields.
const HINT: &str = "Drag a handle across the path for the width, along it to move the point. Ctrl: only slide the point. Alt: one side.";

/// The width the panel's field shows for `pt` on a stroke `width` mm wide:
/// the whole width, or one side's reach.
fn shown_width(pt: &WidthPoint, sides: Sides, width: f64) -> f64 {
    let f = match sides {
        Sides::Both => pt.left + pt.right,
        Sides::Left => pt.left,
        Sides::Right => pt.right,
    };
    f * width / 2.0
}

/// Point `i` given the typed width `mm`: the whole width, half on each side,
/// or one side's reach.
fn typed_width(
    p: &WidthProfile,
    i: usize,
    sides: Sides,
    mm: f64,
    width: f64,
) -> Option<WidthProfile> {
    let half = width / 2.0;
    if half <= 0.0 || !mm.is_finite() || mm < 0.0 {
        return None;
    }
    match sides {
        Sides::Both => set_sides(p, i, Some(mm / width), Some(mm / width)),
        Sides::Left => set_sides(p, i, Some(mm / half), None),
        Sides::Right => set_sides(p, i, None, Some(mm / half)),
    }
}

/// Where **Add point** adds: half way from the focused point to the next
/// (from the last point, to the one before), else in the widest gap.
fn add_at(p: &WidthProfile, focus: Option<usize>) -> Option<f64> {
    let gap = |k: usize| Some((p.points.get(k)?.t, p.points.get(k + 1)?.t));
    let last = p.points.len().checked_sub(2)?;
    let widest = || {
        (0..=last)
            .filter_map(gap)
            .max_by(|x, y| (x.1 - x.0).total_cmp(&(y.1 - y.0)))
    };
    let (a, b) = match focus {
        // A gap too small to split (#560): the point still goes somewhere.
        Some(i) => gap(i.min(last))
            .filter(|(a, b)| (b - a) / 2.0 >= MIN_GAP)
            .or_else(widest)?,
        None => widest()?,
    };
    Some(a.midpoint(b))
}

/// What the panel asks for.
enum Ask {
    Sides(Sides),
    Width(Edit),
    Position(Edit),
    Focus { back: bool },
    Add,
    Delete,
    Close,
}

impl AppState {
    /// The Width tool's panel, while the tool runs on a stroke.
    pub(crate) fn width_panel(&mut self, ui: &egui::Ui, rect: egui::Rect) {
        let Some(t) = self.tools.width.target() else {
            return;
        };
        let Some((profile, _)) = self.tools.width.shown() else {
            return;
        };
        let (width, n) = (t.width, profile.points.len());
        let focus = self.tools.width.focus.filter(|i| *i < n);
        let point = focus.and_then(|i| profile.points.get(i).copied());
        // The end points stay at 0 and 100 % (§4).
        let inner = focus.is_some_and(|i| i > 0 && i + 1 < n);
        let sides = self.tools.width.sides;
        let mut ask = None;
        command_dialog(
            ui,
            rect,
            Header::new("modify.width", "Width tool"),
            |_| {},
            |ui| {
                row(ui, "Sides", |ui| {
                    ask = segmented(
                        ui,
                        sides,
                        &[
                            (Sides::Both, "Both"),
                            (Sides::Left, "Left"),
                            (Sides::Right, "Right"),
                        ],
                    )
                    .map(Ask::Sides);
                });
                row(ui, "Point", |ui| {
                    let mut step = |ui: &mut egui::Ui, text: &str, tip: &str, back: bool| {
                        if ui.small_button(text).on_hover_text(tip).clicked() {
                            ask = Some(Ask::Focus { back });
                        }
                    };
                    step(ui, "<", "Previous point (Shift+Tab)", true);
                    step(ui, ">", "Next point (Tab)", false);
                    match focus {
                        Some(i) => ui.label(format!("{} of {n}", i + 1)),
                        None => ui.weak(format!("none of {n}")),
                    };
                });
                row(ui, "Width", |ui| {
                    let mm = point.map_or(0.0, |p| shown_width(&p, sides, width));
                    let tip = match sides {
                        Sides::Both => {
                            "The whole width here, half on each side. Drag or click to type"
                        }
                        Sides::Left => {
                            "How far the left side reaches from the path. Drag or click to type"
                        }
                        Sides::Right => {
                            "How far the right side reaches from the path. Drag or click to type"
                        }
                    };
                    let units = crate::theme::units(ui);
                    let (r, edit) = number(ui, "width", mm, point.is_some(), |f| {
                        f.speed(0.02)
                            .range(0.0..=MAX_SIDE_FACTOR * width)
                            .max_decimals(3)
                            .length(units)
                    });
                    r.on_hover_text(tip)
                        .on_disabled_hover_text("Click a handle first");
                    if let Some(e) = edit {
                        ask = Some(Ask::Width(e));
                    }
                });
                row(ui, "Position", |ui| {
                    let pc = point.map_or(0.0, |p| p.t * 100.0);
                    let (r, edit) = number(ui, "position", pc, inner, |f| {
                        f.speed(0.1).range(0.0..=100.0).max_decimals(2).suffix(" %")
                    });
                    r.on_hover_text("Along the path, from its start. Drag or click to type")
                        .on_disabled_hover_text("Only points between the two ends move");
                    if let Some(e) = edit {
                        ask = Some(Ask::Position(e));
                    }
                });
                row(ui, "", |ui| {
                    if ui
                        .add_enabled(n < MAX_WIDTH_POINTS, egui::Button::new("Add point"))
                        .on_hover_text("Half way to the next point. Or click the stroke's edge")
                        .clicked()
                    {
                        ask = Some(Ask::Add);
                    }
                    if ui
                        .add_enabled(inner, egui::Button::new("Delete point"))
                        .on_hover_text("Remove the selected point (Delete)")
                        .on_disabled_hover_text("Select a point between the two ends")
                        .clicked()
                    {
                        ask = Some(Ask::Delete);
                    }
                });
                ui.weak(HINT);
                if close_footer(ui) {
                    ask = Some(Ask::Close);
                }
            },
        );
        // A drag in progress owns the profile until its release.
        if let Some(ask) = ask
            && !self.tools.width.dragging()
        {
            self.width_ask(&ask);
        }
    }

    /// **Add point**: beside the selected point, or in the widest gap.
    pub(crate) fn width_add_point(&mut self) {
        let Some(t) = self.tools.width.target() else {
            return;
        };
        let p = t.profile.clone();
        match add_at(&p, self.tools.width.focus).and_then(|u| inserted_at(&p, u)) {
            Some((q, k)) => {
                if self.width_commit(q) {
                    self.tools.width.focus = Some(k);
                }
            }
            None => {
                self.doc.notice = Some("No room for another width point there".to_owned());
            }
        }
        self.width_sync();
    }

    /// A number field's edit: the preview follows a drag, and the release
    /// (or a typed value) is one commit.
    fn width_number(&mut self, e: Edit, profile: impl Fn(f64) -> Option<WidthProfile>) {
        match e {
            Edit::Live(v) => {
                if let Some(q) = profile(v) {
                    self.width_preview(q);
                }
            }
            Edit::Done(v) => {
                self.tools.width.clear_preview();
                if let Some(q) = profile(v) {
                    self.width_commit(q);
                }
            }
        }
    }

    fn width_ask(&mut self, ask: &Ask) {
        let Some(t) = self.tools.width.target() else {
            return;
        };
        let (p, width) = (t.profile.clone(), t.width);
        let focus = self.tools.width.focus;
        let sides = self.tools.width.sides;
        match *ask {
            Ask::Sides(s) => self.tools.width.sides = s,
            Ask::Focus { back } => self.width_cycle_focus(back),
            Ask::Width(e) => {
                let q = |mm| focus.and_then(|i| typed_width(&p, i, sides, mm, width));
                self.width_number(e, q);
            }
            Ask::Position(e) => {
                let q = |pc: f64| focus.and_then(|i| moved_to(&p, i, pc / 100.0));
                self.width_number(e, q);
            }
            Ask::Add => {
                self.width_add_point();
            }
            Ask::Delete => {
                self.width_delete_focus();
            }
            Ask::Close => {
                self.set_tool(crate::tools::Tool::Select);
                return;
            }
        }
        self.width_sync();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;

    fn p() -> WidthProfile {
        WidthProfile {
            points: vec![
                WidthPoint::even(0.0, 1.0),
                WidthPoint::new(0.5, 1.0, 2.0),
                WidthPoint::even(1.0, 1.0),
            ],
            seed: None,
            alone: false,
        }
    }

    /// #524: the Width field reads and sets the whole width, or one side.
    #[test]
    fn the_typed_width_follows_the_sides_switch() {
        let q = p();
        let w = |s| shown_width(&q.points[1], s, 2.0);
        assert_eq!(w(Sides::Both), 3.0);
        assert_eq!(w(Sides::Left), 1.0);
        assert_eq!(w(Sides::Right), 2.0);
        let at = |s, mm| {
            let r = typed_width(&q, 1, s, mm, 2.0).unwrap().points[1];
            (r.left, r.right)
        };
        assert_eq!(at(Sides::Both, 5.0), (2.5, 2.5));
        assert_eq!(at(Sides::Left, 5.0), (5.0, 2.0));
        assert_eq!(at(Sides::Right, 5.0), (1.0, 5.0));
        assert!(typed_width(&q, 1, Sides::Both, -1.0, 2.0).is_none());
        assert!(typed_width(&q, 1, Sides::Both, f64::NAN, 2.0).is_none());
        assert!(typed_width(&q, 9, Sides::Both, 1.0, 2.0).is_none());
    }

    /// #524: Add point goes half way to the next point.
    #[test]
    fn add_point_picks_its_gap() {
        let mut q = p();
        q.points[1].t = 0.2;
        assert_eq!(add_at(&q, Some(0)), Some(0.1));
        assert_eq!(add_at(&q, Some(1)), Some(0.6));
        assert_eq!(add_at(&q, Some(2)), Some(0.6), "from the last, back");
        assert_eq!(add_at(&q, None), Some(0.6), "the widest gap");
        q.points[1].t = MIN_GAP;
        let mid = (1.0 + MIN_GAP) / 2.0;
        assert_eq!(add_at(&q, Some(0)), Some(mid), "no room there (#560)");
    }

    // ── the real panel over the real canvas, driven with the mouse ──

    /// The canvas and its panel in a headless window.
    struct Rig {
        app: AppState,
        ctx: egui::Context,
        settings: crate::settings::Settings,
        status: crate::app::Status,
        clock: f64,
        /// The text drawn last frame, with where.
        texts: Vec<(String, egui::Rect)>,
    }

    impl Rig {
        fn new(app: AppState) -> Self {
            let mut r = Self {
                app,
                ctx: egui::Context::default(),
                settings: crate::settings::Settings::default(),
                status: crate::app::Status::default(),
                clock: 0.0,
                texts: Vec::new(),
            };
            for _ in 0..4 {
                r.frame(Vec::new());
            }
            // Left of the panel, so it covers no handle.
            r.app.view.auto_fit = false;
            r.app.view.camera.pt_per_mm = 5.0;
            r.app.view.camera.center = locus_geom::Vec2::new(40.0, 0.0);
            r
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            self.clock += 1.0 / 60.0;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 800.0),
                )),
                time: Some(self.clock),
                events,
                ..Default::default()
            };
            let (app, settings, status) = (&mut self.app, &mut self.settings, &mut self.status);
            let out = self
                .ctx
                .run_ui(input, |ui| app.canvas_ui(ui, settings, status))
                .cleared();
            self.texts = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => {
                        Some((t.galley.text().to_owned(), t.visual_bounding_rect()))
                    }
                    _ => None,
                })
                .collect();
        }

        fn at(&self, text: &str) -> egui::Pos2 {
            self.texts
                .iter()
                // A number field by its unit.
                .find(|(t, _)| t == text || text.starts_with(' ') && t.ends_with(text))
                .unwrap_or_else(|| panic!("no {text:?} in {:?}", self.texts))
                .1
                .center()
        }

        fn button(p: egui::Pos2, pressed: bool) -> egui::Event {
            egui::Event::PointerButton {
                pos: p,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }
        }

        fn click(&mut self, p: egui::Pos2) {
            self.frame(vec![egui::Event::PointerMoved(p)]);
            self.frame(vec![Self::button(p, true)]);
            self.frame(vec![Self::button(p, false)]);
            self.frame(Vec::new());
            // Past a double click.
            self.clock += 1.0;
            self.frame(Vec::new());
        }

        fn drag(&mut self, from: egui::Pos2, dx: f32) {
            self.frame(vec![egui::Event::PointerMoved(from)]);
            self.frame(vec![Self::button(from, true)]);
            for i in 1..=10 {
                #[allow(clippy::cast_precision_loss)]
                let p = from + egui::vec2(dx * i as f32 / 10.0, 0.0);
                self.frame(vec![egui::Event::PointerMoved(p)]);
            }
            self.frame(vec![Self::button(from + egui::vec2(dx, 0.0), false)]);
            self.frame(Vec::new());
        }

        fn points(&self) -> Vec<WidthPoint> {
            let t = self.app.tools.width.target().unwrap();
            t.profile.points.clone()
        }

        /// Where point `i`'s left handle is on screen.
        fn handle(&self, i: usize) -> egui::Pos2 {
            let t = self.app.tools.width.target().unwrap();
            let w = self
                .app
                .width_handles(&t.profile)
                .into_iter()
                .find(|(k, _, _)| *k == i)
                .unwrap()
                .2;
            self.app.view.camera.to_screen(w, self.app.view.rect)
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Kind {
        Line,
        Rect,
        Circle,
        Bezier,
        Spline,
    }

    /// A stroke 4 mm wide, selected.
    fn stroke(kind: Kind) -> AppState {
        use locus_doc::{Command, Document, Editor, Geom, Style};
        use locus_geom::Vec2;
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let mut add = |geom, width| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                geom,
                style: Style {
                    width,
                    ..Style::default()
                },
            })
            .unwrap()
            .entities[0]
        };
        let pt = |add: &mut dyn FnMut(Geom, f64) -> locus_doc::EntityId, x: f64, y: f64| {
            add(
                Geom::Point {
                    pos: Vec2::new(x, y),
                },
                0.4,
            )
        };
        let mut ids = Vec::new();
        match kind {
            Kind::Line | Kind::Rect => {
                let pos: &[(f64, f64)] = match kind {
                    Kind::Line => &[(-30.0, 0.0), (30.0, 10.0)],
                    _ => &[(-30.0, -20.0), (30.0, -20.0), (30.0, 20.0), (-30.0, 20.0)],
                };
                let pts: Vec<_> = pos.iter().map(|(x, y)| pt(&mut add, *x, *y)).collect();
                let n = pts.len();
                let m = if n > 2 { n } else { n - 1 };
                for i in 0..m {
                    ids.push(add(
                        Geom::Line {
                            start: pts[i],
                            end: pts[(i + 1) % n],
                        },
                        4.0,
                    ));
                }
            }
            Kind::Circle => {
                let center = pt(&mut add, 0.0, 0.0);
                ids.push(add(
                    Geom::Circle {
                        center,
                        radius: 25.0,
                    },
                    4.0,
                ));
            }
            Kind::Bezier | Kind::Spline => {
                let n = if matches!(kind, Kind::Spline) { 3 } else { 1 };
                let mut start = pt(&mut add, -30.0, 0.0);
                for i in 0..n {
                    let x = -30.0 + 20.0 * f64::from(i);
                    let a = pt(&mut add, x + 6.0, 15.0);
                    let b = pt(&mut add, x + 14.0, -15.0);
                    let end = pt(&mut add, x + 20.0, 0.0);
                    ids.push(add(
                        Geom::Bezier {
                            start,
                            start_ctrl: a,
                            end_ctrl: b,
                            end,
                        },
                        4.0,
                    ));
                    start = end;
                }
            }
        }
        let mut app = AppState::default();
        app.load(ed.into_document());
        app.select_entities(&ids[..1]);
        app
    }

    /// #560: click a diamond, then Add point: a point joins it whichever one
    /// is selected, the first included, as often as it's clicked.
    #[test]
    fn add_point_works_from_the_panel_on_every_point() {
        for kind in [
            Kind::Line,
            Kind::Rect,
            Kind::Circle,
            Kind::Bezier,
            Kind::Spline,
        ] {
            for preset in [
                locus_stroke::ProfilePreset::Uniform,
                locus_stroke::ProfilePreset::TaperBoth,
                locus_stroke::ProfilePreset::Pressure,
            ] {
                for which in 0..3 {
                    let mut r = Rig::new(stroke(kind));
                    r.app.set_modify(crate::modify_tool::Modify::Width);
                    if preset != locus_stroke::ProfilePreset::Uniform {
                        r.app.width_commit(preset.profile(1));
                        r.app.width_sync();
                    }
                    for _ in 0..3 {
                        r.frame(Vec::new());
                    }
                    for round in 0..3 {
                        let n = r.points().len();
                        let i = [0, n / 2, n - 1][which];
                        let what = format!("{kind:?} {preset:?} point {i}/{n} #{round}");
                        let h = r.handle(i);
                        r.click(h);
                        assert!(
                            r.app.tools.width.focus.is_some(),
                            "{what}: clicked at {h:?}"
                        );
                        let b = r.at("Add point");
                        r.click(b);
                        for _ in 0..5 {
                            r.frame(Vec::new());
                        }
                        assert_eq!(r.points().len(), n + 1, "{what}: {:?}", r.app.doc.notice);
                    }
                }
            }
        }
    }

    /// #560: Width and Position follow a mouse drag, as every number field
    /// does, with one undo step per drag.
    #[test]
    fn the_number_fields_drag() {
        let mut r = Rig::new(stroke(Kind::Line));
        r.app.set_modify(crate::modify_tool::Modify::Width);
        r.app
            .width_commit(locus_stroke::ProfilePreset::Bulge.profile(0));
        r.app.width_sync();
        for _ in 0..3 {
            r.frame(Vec::new());
        }
        let h = r.handle(1);
        r.click(h);
        assert_eq!(r.app.tools.width.focus, Some(1));
        let before = r.points();
        let f = r.at(" mm");
        r.drag(f, 40.0);
        let wider = r.points();
        assert!(
            wider[1].left > before[1].left && wider[1].right > before[1].right,
            "{before:?} {wider:?}"
        );
        assert_eq!(wider[1].t, before[1].t);
        let f = r.at(" %");
        r.drag(f, 40.0);
        let moved = r.points();
        assert!(moved[1].t > wider[1].t, "{moved:?}");
        assert_eq!(moved[1].left, wider[1].left);
        // One undo step each.
        r.app.undo();
        r.frame(Vec::new());
        assert_eq!(r.points(), wider);
        r.app.undo();
        r.frame(Vec::new());
        assert_eq!(r.points(), before);
    }
}

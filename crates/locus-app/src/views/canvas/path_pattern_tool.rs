// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pattern on Path (#629, SPEC §6.2.1): copies of the selection along a line,
//! curve or chain of curves.
//!
//! The objects are selected before or while the tool is active, then the path
//! is one click (its connected chain; Alt takes just that curve, as for text
//! on a path). The dialog's values preview live, and OK or Enter adds the
//! recipe as one command (§11). Afterwards they are edited in the Browser's
//! Recipes rows.

use crate::render::Frame;
use crate::scene::Shape;
use crate::settings::Units;
use crate::state::{AppState, to_stored};
use crate::theme::DragStep;
use egui::{PointerButton, Rect};
use locus_doc::path_text;
use locus_doc::{Command, EntityId, Geom, RecipeKind, Rotation, Spread};

/// Count, a distance apart, or a percentage of the objects' size apart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum By {
    #[default]
    Count,
    Spacing,
    Percent,
}

pub(crate) const BY: [(By, &str); 3] = [
    (By::Count, "Count"),
    (By::Spacing, "Spacing"),
    (By::Percent, "% of size"),
];

/// What the percentage means, on hover.
pub(crate) const PERCENT_HINT: &str = "Centre to centre, as a percentage of the objects' size \
     along the path. At 100 the copies touch on a straight run.";

/// A number to type into a box: three decimals at most.
fn short(v: f64) -> String {
    format!("{}", (v * 1000.0).round() / 1000.0)
}

/// The spread of `to`'s kind that keeps the copies of `kind` as near as can
/// be to where they are (#755); None if the pattern doesn't work out.
pub(crate) fn same_spread(
    doc: &locus_doc::Document,
    kind: &RecipeKind,
    sources: &[EntityId],
    to: By,
    units: Units,
) -> Option<Spread> {
    let m = locus_doc::path_pattern::measure(doc, kind, sources)?;
    // One copy has no distance to the next.
    let apart = m.step > 0.0;
    Some(match to {
        By::Count => Spread::Count(m.count.max(1).to_string()),
        By::Spacing if apart => {
            let v = match units {
                Units::Mm => m.step,
                Units::Inch => m.step / 25.4,
            };
            Spread::Spacing(to_stored(&short(v), units))
        }
        By::Percent if apart && m.size > 0.0 => Spread::Percent(short(m.step / m.size * 100.0)),
        _ => return None,
    })
}

impl AppState {
    /// Switch the dialog's Count, Spacing or %, starting the new box from
    /// where the copies are now.
    pub(crate) fn switch_spread(&mut self, to: By, units: Units) {
        if let Ok((kind, sources)) = self.path_pattern_kind(units)
            && let Some(spread) =
                same_spread(self.doc.sketcher.document(), &kind, &sources, to, units)
        {
            let d = &mut self.tools.path_pattern;
            match spread {
                Spread::Count(s) => d.count = s,
                Spread::Spacing(s) => d.spacing = crate::state::to_display(&s, units),
                Spread::Percent(s) => d.percent = s,
            }
        }
        self.tools.path_pattern.by = to;
    }
}

/// The tool's values. They stay for the next pattern; the path does not.
#[derive(Clone, Debug)]
pub struct PathPatternDraft {
    /// The path, once clicked.
    pub curves: Vec<EntityId>,
    /// The curves a click would take now, highlighted on the canvas.
    pub hover: Vec<EntityId>,
    /// The next clicks select objects; otherwise a click picks the path.
    pub objects: bool,
    /// How the copies are spread: which of the three below is used.
    pub by: By,
    pub count: String,
    pub spacing: String,
    /// Of the objects' size along the path (#755).
    pub percent: String,
    pub start: String,
    pub end: String,
    pub offset: String,
    pub rotation: Rotation,
    /// Against the way the copies would run by default (left to right).
    pub flip: bool,
    pub include_fill: bool,
    pub include_style: bool,
    preview: Option<(String, Result<Vec<Shape>, String>)>,
}

impl Default for PathPatternDraft {
    fn default() -> Self {
        Self {
            curves: Vec::new(),
            hover: Vec::new(),
            objects: true,
            by: By::Count,
            count: "6".to_owned(),
            spacing: "20".to_owned(),
            percent: "150".to_owned(),
            start: "0".to_owned(),
            end: "0".to_owned(),
            offset: "0".to_owned(),
            rotation: Rotation::default(),
            flip: false,
            include_fill: true,
            include_style: true,
            preview: None,
        }
    }
}

impl PathPatternDraft {
    /// A fresh run. With objects already selected, the path is next.
    pub fn begin(&mut self, selected: bool) {
        self.curves.clear();
        self.hover.clear();
        self.preview = None;
        self.objects = !selected;
        self.whole_path();
    }

    /// Start and End belong to the path they were set on.
    fn whole_path(&mut self) {
        self.start = "0".to_owned();
        self.end = "0".to_owned();
    }
}

impl AppState {
    /// The pattern the dialog describes, and what it copies.
    pub(super) fn path_pattern_kind(
        &self,
        units: Units,
    ) -> Result<(RecipeKind, Vec<EntityId>), String> {
        let sources: Vec<EntityId> = self.selection.items.iter().collect();
        if sources.is_empty() {
            return Err("Select the objects to copy".to_owned());
        }
        let d = &self.tools.path_pattern;
        if d.curves.is_empty() {
            return Err("Pick the path".to_owned());
        }
        let doc = self.doc.sketcher.document();
        let kind = RecipeKind::AlongPath {
            curves: d.curves.clone(),
            spread: match d.by {
                By::Count => Spread::Count(d.count.clone()),
                By::Spacing => Spread::Spacing(to_stored(&d.spacing, units)),
                By::Percent => Spread::Percent(d.percent.clone()),
            },
            start: to_stored(&d.start, units),
            end: to_stored(&d.end, units),
            offset: to_stored(&d.offset, units),
            rotation: d.rotation,
            flip: d.flip,
            reverse: path_text::runs_leftwards(doc, &d.curves),
        };
        Ok((kind, sources))
    }

    fn path_pattern_command(&self, units: Units) -> Result<Command, String> {
        let (kind, sources) = self.path_pattern_kind(units)?;
        let d = &self.tools.path_pattern;
        Ok(crate::views::recipes::with_include(
            self.doc.sketcher.document(),
            Command::AddRecipe { kind, sources },
            d.include_fill,
            d.include_style,
            true,
        ))
    }

    /// Take the chain through `curve` as the path, or `alone` just the curve.
    pub(crate) fn pick_pattern_path(&mut self, curve: EntityId, alone: bool) {
        let curves = self.pattern_path_at(curve, alone);
        if curves.iter().any(|c| self.selection.items.contains(*c)) {
            self.doc.notice = Some(
                "That path is one of the selected objects. Pick another, or deselect it".to_owned(),
            );
            return;
        }
        self.doc.notice = None;
        let d = &mut self.tools.path_pattern;
        if !d.curves.is_empty() && d.curves != curves {
            d.whole_path();
        }
        d.curves = curves;
    }

    fn pattern_path_at(&self, curve: EntityId, alone: bool) -> Vec<EntityId> {
        let chain = path_text::chain_through(self.doc.sketcher.document(), curve);
        if alone || chain.is_empty() {
            vec![curve]
        } else {
            chain
        }
    }

    pub(crate) fn path_pattern_ok(&mut self, units: Units) -> bool {
        let cmd = match self.path_pattern_command(units) {
            Ok(c) => c,
            Err(why) => {
                self.doc.notice = Some(why);
                return false;
            }
        };
        if self.apply_reporting(&cmd) {
            self.selection.items.clear();
            self.set_tool(crate::tools::Tool::Select);
            true
        } else {
            false
        }
    }

    pub(crate) fn path_pattern_input(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        rect: Rect,
        units: Units,
    ) {
        let (esc, enter) =
            super::dialog::esc_enter(ui.ctx(), super::dialog::at_canvas(resp), self.view.esc_here);
        if esc {
            self.set_tool(crate::tools::Tool::Select);
            return;
        }
        if enter {
            self.path_pattern_ok(units);
            return;
        }
        if self.tools.path_pattern.objects {
            self.tools.path_pattern.hover.clear();
            self.pick_and_select(ui, resp, rect, units, false);
            return;
        }
        let curve_tol = self.view.tol_pt / self.view.camera.pt_per_mm;
        let doc = self.doc.sketcher.document();
        let target = resp
            .hover_pos()
            .map(|p| self.view.camera.to_world(p, rect))
            .and_then(|w| crate::hit::pick_curve(&self.doc.scene.items, w, curve_tol))
            .filter(|id| {
                doc.driven_by(*id).is_none()
                    && matches!(
                        doc.entity(*id).map(|e| &e.geom),
                        Some(
                            Geom::Line { .. }
                                | Geom::Arc { .. }
                                | Geom::Circle { .. }
                                | Geom::Bezier { .. }
                        )
                    )
            });
        let alone = ui.input(|i| i.modifiers.alt);
        self.tools.path_pattern.hover = target
            .map(|c| self.pattern_path_at(c, alone))
            .unwrap_or_default();
        if resp.hovered() {
            ui.ctx().set_cursor_icon(if target.is_some() {
                egui::CursorIcon::PointingHand
            } else {
                egui::CursorIcon::Crosshair
            });
        }
        if resp.clicked_by(PointerButton::Primary) {
            match target {
                Some(c) => self.pick_pattern_path(c, alone),
                None => {
                    self.doc.notice =
                        Some("Click a line, arc, circle, shape or curve for the path".to_owned());
                }
            }
        }
    }

    /// Recompute the preview when the values, the picks or the sketch changed.
    pub(crate) fn refresh_path_pattern_preview(&mut self, units: Units) {
        let Ok(cmd) = self.path_pattern_command(units) else {
            self.tools.path_pattern.preview = None;
            return;
        };
        let key = format!("{} {cmd:?}", self.doc.scene_stamp);
        let cached = self.tools.path_pattern.preview.as_ref();
        if cached.is_some_and(|(k, _)| *k == key) {
            return;
        }
        let shapes = super::pattern_tool::try_recipe_preview(self.doc.sketcher.document(), &cmd);
        self.tools.path_pattern.preview = Some((key, shapes));
    }

    /// The copies to come, and the path picked or under the pointer.
    pub(crate) fn draw_path_pattern(&self, frame: &Frame<'_>) {
        let d = &self.tools.path_pattern;
        // Stale while a flag is dragged, which draws its own.
        if self.tools.pattern_flag.is_none()
            && let Some((_, Ok(shapes))) = &d.preview
        {
            frame.draw_preview(shapes);
        }
        let shapes: Vec<Shape> = self
            .doc
            .scene
            .items
            .iter()
            .filter(|i| d.curves.contains(&i.id) || d.hover.contains(&i.id))
            .map(|i| i.shape)
            .collect();
        frame.draw_preview(&shapes);
    }

    pub(crate) fn path_pattern_dialog(&mut self, ui: &egui::Ui, rect: Rect, units: Units) {
        let selected = self.selection.items.iter().count();
        let doc = self.doc.sketcher.document();
        let objects = super::dialog::objects(doc, self.selection.items.iter());
        let refused = match &self.tools.path_pattern.preview {
            Some((_, Err(why))) => Some(why.clone()),
            _ => None,
        };
        let error = self.path_pattern_command(units).err().or(refused);
        let (mut ok, mut cancel, mut clear) = (false, false, false);
        let mut switch = None;
        let unit = units.label();
        let header = super::dialog::Header::new("sketch.pattern_path", "Pattern on Path");
        super::dialog::command_dialog(
            ui,
            rect,
            header,
            |_| {},
            |ui| {
                use super::dialog::{count, footer, row, segmented, selection};
                let d = &mut self.tools.path_pattern;
                row(ui, "Objects", |ui| {
                    let text = objects.clone();
                    let (pick, x) = selection(ui, &text, selected > 0, d.objects);
                    if pick {
                        d.objects = true;
                    }
                    clear = x;
                });
                row(ui, "Path", |ui| {
                    let text = if d.curves.is_empty() {
                        "Pick a path".to_owned()
                    } else {
                        count(d.curves.len(), "curve", "curves")
                    };
                    let (pick, x) = selection(ui, &text, !d.curves.is_empty(), !d.objects);
                    if pick {
                        d.objects = false;
                    }
                    if x {
                        d.curves.clear();
                        d.whole_path();
                        d.objects = false;
                    }
                });
                let field = |ui: &mut egui::Ui, text: &mut String, step: DragStep| {
                    let r = ui
                        .add(egui::TextEdit::singleline(text).desired_width(64.0))
                        .on_hover_text("A number, or an expression over parameters");
                    crate::theme::drag_text(ui, &r, text, step);
                    super::dialog::field_enter(ui, &r);
                };
                row(ui, "Spread", |ui| {
                    switch = segmented(ui, d.by, &BY).filter(|v| *v != d.by);
                });
                match d.by {
                    By::Spacing => row(ui, "Every", |ui| {
                        field(ui, &mut d.spacing, DragStep::length(units, 0.1));
                        ui.weak(unit);
                    }),
                    By::Percent => row(ui, "Every", |ui| {
                        field(ui, &mut d.percent, DragStep::count(1.0));
                        ui.weak("% of size").on_hover_text(PERCENT_HINT);
                    }),
                    By::Count => row(ui, "Quantity", |ui| {
                        field(ui, &mut d.count, DragStep::count(1.0));
                    }),
                }
                row(ui, "Start", |ui| {
                    field(ui, &mut d.start, DragStep::length(units, 0.0));
                    ui.weak(unit);
                });
                row(ui, "End", |ui| {
                    field(ui, &mut d.end, DragStep::length(units, 0.0));
                    ui.weak(unit);
                });
                row(ui, "Offset", |ui| {
                    field(ui, &mut d.offset, DragStep::length(units, -1e6));
                    ui.weak(unit);
                });
                row(ui, "Rotation", |ui| {
                    crate::views::recipes::rotation_box(ui, &mut d.rotation);
                });
                row(ui, "", |ui| {
                    crate::theme::checkbox(ui, &mut d.flip, "Flip direction");
                });
                row(ui, "Include", |ui| {
                    crate::views::recipes::include_boxes(
                        ui,
                        &mut d.include_fill,
                        &mut d.include_style,
                    );
                });
                if d.objects {
                    ui.weak("Select the objects, then click Pick a path.");
                } else if d.curves.is_empty() {
                    ui.weak("Click the path on the canvas.");
                }
                if let Some(why) = &error {
                    ui.colored_label(ui.visuals().error_fg_color, why);
                }
                (ok, cancel) = footer(ui, error.as_deref().map_or(Ok(()), Err));
            },
        );
        if let Some(to) = switch {
            self.switch_spread(to, units);
        }
        if clear {
            self.clear_selection();
            self.tools.path_pattern.objects = true;
        }
        let field = super::dialog::take_enter(ui.ctx());
        if ok || field.is_some() {
            let applied = self.path_pattern_ok(units);
            super::dialog::keep_refused(ui.ctx(), field, applied);
        } else if cancel {
            self.set_tool(crate::tools::Tool::Select);
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)] // a missing copy should fail loudly
mod tests {
    use super::*;
    use crate::modify_tool::Modify;
    use crate::tool::ToolEvent;
    use crate::tools::{Pick, Tool};
    use locus_doc::Document;
    use locus_geom::Vec2;

    fn draw(c: &mut AppState, tool: Tool, at: [Vec2; 2]) {
        c.set_tool(tool);
        for p in at {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
    }

    fn of(c: &AppState, pred: impl Fn(&Geom) -> bool) -> Vec<EntityId> {
        let doc = c.doc.sketcher.document();
        doc.entities()
            .iter()
            .filter(|(_, e)| pred(&e.geom))
            .map(|(id, _)| id)
            .collect()
    }

    /// A circle selected, a line drawn right to left, and the tool active.
    fn ready() -> (AppState, EntityId) {
        let mut c = AppState::default();
        c.load(Document::new());
        draw(
            &mut c,
            Tool::Line,
            [Vec2::new(200.0, 0.0), Vec2::new(0.0, 7.0)],
        );
        draw(
            &mut c,
            Tool::Circle,
            [Vec2::new(-80.0, 90.0), Vec2::new(-70.0, 90.0)],
        );
        let line = of(&c, |g| matches!(g, Geom::Line { .. }))[0];
        let circles = of(&c, |g| matches!(g, Geom::Circle { .. }));
        c.selection.items.set_all(circles);
        c.set_modify(Modify::PatternOnPath);
        (c, line)
    }

    #[test]
    fn with_objects_selected_the_path_is_the_next_pick() {
        let (c, _) = ready();
        assert!(!c.tools.path_pattern.objects);
        assert_eq!(
            c.path_pattern_command(Units::Mm).err().as_deref(),
            Some("Pick the path")
        );
    }

    #[test]
    fn a_pattern_on_a_path_previews_then_commits_one_step() {
        let (mut c, line) = ready();
        c.pick_pattern_path(line, false);
        c.refresh_path_pattern_preview(Units::Mm);
        let Some((_, Ok(shapes))) = &c.tools.path_pattern.preview else {
            panic!("a preview");
        };
        assert_eq!(shapes.len(), 6);
        let before = of(&c, |_| true).len();
        assert!(c.path_pattern_ok(Units::Mm));
        assert_eq!(of(&c, |g| matches!(g, Geom::Circle { .. })).len(), 7);
        assert_eq!(c.modify(), None);
        assert!(c.doc.sketcher.undo().is_ok());
        assert_eq!(of(&c, |_| true).len(), before);
    }

    /// The copies run left to right however the path was drawn, and Flip
    /// direction sends them the other way.
    #[test]
    fn copies_run_left_to_right_unless_flipped() {
        for flip in [false, true] {
            let (mut c, line) = ready();
            c.pick_pattern_path(line, false);
            c.tools.path_pattern.by = By::Spacing;
            c.tools.path_pattern.spacing = "150".to_owned();
            c.tools.path_pattern.flip = flip;
            assert!(c.path_pattern_ok(Units::Mm));
            let doc = c.doc.sketcher.document();
            let (_, r) = doc.recipes().iter().next().expect("a recipe");
            let first = r
                .instances()
                .find_map(|e| doc.circle(e))
                .expect("a copy")
                .center;
            assert_eq!(first.x > 100.0, flip, "{first:?}");
        }
    }

    /// The Browser's "flip direction" box shows the stored `flip`, so the
    /// automatic left-to-right reversal must not end up in it (#629).
    #[test]
    fn the_automatic_reversal_is_not_shown_as_a_flip() {
        for ticked in [false, true] {
            let (mut c, line) = ready();
            c.pick_pattern_path(line, false);
            c.tools.path_pattern.flip = ticked;
            assert!(c.path_pattern_ok(Units::Mm));
            let doc = c.doc.sketcher.document();
            let (_, r) = doc.recipes().iter().next().expect("a recipe");
            let RecipeKind::AlongPath { flip, reverse, .. } = &r.kind else {
                panic!("a pattern on a path");
            };
            assert!(*reverse, "the line was drawn right to left");
            assert_eq!(*flip, ticked);
        }
    }

    #[test]
    fn new_patterns_lie_along_the_path_and_the_choice_is_stored() {
        assert_eq!(PathPatternDraft::default().rotation, Rotation::Along);
        for choice in [Rotation::Along, Rotation::FromStart, Rotation::Upright] {
            let (mut c, line) = ready();
            c.pick_pattern_path(line, false);
            c.tools.path_pattern.rotation = choice;
            assert!(c.path_pattern_ok(Units::Mm));
            let doc = c.doc.sketcher.document();
            let (_, r) = doc.recipes().iter().next().expect("a recipe");
            let RecipeKind::AlongPath { rotation, .. } = &r.kind else {
                panic!("a pattern on a path");
            };
            assert_eq!(*rotation, choice);
        }
    }

    #[test]
    fn a_selected_object_cannot_be_its_own_path() {
        let (mut c, line) = ready();
        c.selection.items.set_all([line]);
        c.pick_pattern_path(line, false);
        assert!(c.tools.path_pattern.curves.is_empty());
        assert!(c.doc.notice.is_some());
    }

    #[test]
    fn a_count_past_the_limit_says_why() {
        let (mut c, line) = ready();
        c.pick_pattern_path(line, false);
        c.tools.path_pattern.count = "20000".to_owned();
        c.refresh_path_pattern_preview(Units::Mm);
        assert!(matches!(c.tools.path_pattern.preview, Some((_, Err(_)))));
    }
}

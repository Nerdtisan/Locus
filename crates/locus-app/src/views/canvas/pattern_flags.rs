// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Start and End flags of a pattern on a path (#755, SPEC §6.2.1).
//!
//! They show while the Pattern on Path dialog previews, and on a finished
//! pattern whose copies are selected. A drag is the one text on a path has:
//! the pointer is taken along the path, the copies preview live, Esc puts
//! them back. In the dialog it writes the Start or End box; on a finished
//! pattern the release is one `EditRecipe` (one undo step, SPEC §11). As
//! with the offset arrow, a drag leaves a plain number where an expression
//! was.
//!
//! Start stands to the left of travel and End to the right, so both can be
//! taken where they meet. The boxes are the keyboard and screen reader way.

use super::manipulator::moved_shape;
use super::offset_tool::GRAB_PT;
use crate::render::Frame;
use crate::scene::Shape;
use crate::settings::Units;
use crate::state::{AppState, to_stored};
use crate::tools::Tool;
use egui::{Align, Align2, FontId, Pos2, Rect, Stroke, Vec2 as EVec2};
use locus_doc::path_pattern::{self, Ends};
use locus_doc::transform::Transform;
use locus_doc::{Command, EntityId, RecipeId, RecipeKind, path_text};
use locus_geom::{Aabb, Vec2};
use locus_region::Region;
use std::collections::BTreeSet;

/// From the path to a flag's head, screen points.
const STEM_PT: f32 = 16.0;
const HEAD_PT: f32 = 5.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    Start,
    Finish,
}

impl End {
    fn name(self) -> &'static str {
        match self {
            Self::Start => "Start",
            Self::Finish => "End",
        }
    }
}

/// Whose flags: the dialog's draft, or a finished pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Whose {
    Draft,
    Recipe(RecipeId),
}

/// One flag: where it stands on the path, the way travel goes there and the
/// distance it stands for, mm.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Flag {
    pub at: Vec2,
    pub along: Vec2,
    pub mm: f64,
}

/// The flags to draw this frame.
#[derive(Clone, Debug)]
pub(crate) struct Flags {
    pub start: Flag,
    pub end: Flag,
    pub whose: Whose,
    /// The one under the pointer or being dragged, which says its value.
    pub named: Option<End>,
}

/// A flag being dragged.
#[derive(Clone, Debug)]
pub(crate) struct FlagDrag {
    pub whose: Whose,
    pub end: End,
    /// The pattern as it was, and as dragged so far (the last allowed).
    before: RecipeKind,
    kind: RecipeKind,
    sources: Vec<EntityId>,
    /// The dialog's Start and End boxes as they were.
    boxes: (String, String),
    preview: Vec<Shape>,
    /// A finished pattern's old copies, not drawn while the preview is.
    hidden: BTreeSet<EntityId>,
    /// The box round each of those copies, and the path's curves: for their
    /// fills, which the path may cut in pieces.
    boxes_of_copies: Vec<Aabb>,
    path: BTreeSet<EntityId>,
}

/// Where a flag's name goes: outwards from the path, past the head, and
/// inside `area` even by its edge. Where moving it in would cover the head,
/// it goes on the head's other side.
fn name_box(head: Pos2, out: EVec2, size: EVec2, area: Rect) -> Rect {
    let side = |v: f32| match v {
        v if v > 0.4 => Align::Min,
        v if v < -0.4 => Align::Max,
        _ => Align::Center,
    };
    let placed = |out: EVec2| {
        let at = Align2([side(out.x), side(out.y)]).anchor_size(head + out * (HEAD_PT + 4.0), size);
        // As far as it sticks out, on whichever sides.
        let back = (area.min - at.min).max(EVec2::ZERO) + (area.max - at.max).min(EVec2::ZERO);
        at.translate(back)
    };
    let dot = Rect::from_center_size(head, EVec2::splat(2.0 * HEAD_PT));
    let at = placed(out);
    if at.intersects(dot) { placed(-out) } else { at }
}

/// The point `s` mm along `pts` and the unit way of travel there.
fn point_at(pts: &[Vec2], s: f64) -> (Vec2, Vec2) {
    let mut left = s.max(0.0);
    let mut here = (Vec2::ZERO, Vec2::new(1.0, 0.0));
    for w in pts.windows(2) {
        let len = w[0].distance(w[1]);
        let Some(dir) = (w[1] - w[0]).normalized(1e-9) else {
            continue;
        };
        here = (w[0] + dir * left.min(len), dir);
        if left <= len {
            break;
        }
        left -= len;
    }
    here
}

/// The distance, mm, that dragging `end` to `s` mm along the path sets,
/// rounded to `step`. `snap` is how near End comes to Start on a closed path
/// before it means all the way round.
fn dragged(ends: &Ends, end: End, s: f64, step: f64, snap: f64) -> f64 {
    let round = |v: f64| (v / step).round() * step;
    // Short of the other flag by a step, so there is path left to copy onto.
    let limit = |v: f64| ((v / step - 1.0).ceil() * step).max(0.0);
    match (end, ends.closed) {
        // Kept within one lap.
        (End::Start, true) => {
            let v = round(s).rem_euclid(ends.length);
            if ends.length - v < step / 2.0 { 0.0 } else { v }
        }
        (End::Start, false) => round(s).clamp(0.0, limit(ends.length - ends.end)),
        (End::Finish, false) => round(ends.length - s).clamp(0.0, limit(ends.length - ends.start)),
        (End::Finish, true) => {
            let back = (ends.start_at - s).rem_euclid(ends.length);
            if back <= snap || ends.length - back <= snap {
                0.0
            } else {
                round(back).clamp(0.0, limit(ends.length))
            }
        }
    }
}

/// A dragged distance as the box shows it: rounded in the units shown.
fn text_of(mm: f64, units: Units) -> String {
    let v = match units {
        Units::Mm => mm,
        Units::Inch => mm / 25.4,
    };
    let v = (v * 1e4).round() / 1e4;
    // No "-0".
    format!("{}", if v == 0.0 { 0.0 } else { v })
}

/// The drag's step, mm: 0.1 mm or 0.01 in; ten times that with Shift.
fn step(units: Units, coarse: bool) -> f64 {
    let fine = match units {
        Units::Mm => 0.1,
        Units::Inch => 0.254,
    };
    if coarse { fine * 10.0 } else { fine }
}

fn with_end(kind: &RecipeKind, end: End, text: String) -> RecipeKind {
    let mut k = kind.clone();
    if let RecipeKind::AlongPath {
        start, end: finish, ..
    } = &mut k
    {
        match end {
            End::Start => *start = text,
            End::Finish => *finish = text,
        }
    }
    k
}

impl AppState {
    /// Whether nothing of `ids` is on a hidden or locked layer.
    fn all_editable(&self, ids: impl IntoIterator<Item = EntityId>) -> bool {
        let doc = self.doc.sketcher.document();
        ids.into_iter().all(|id| {
            doc.entity(id)
                .and_then(|e| doc.layer(e.layer))
                .is_none_or(|l| l.visible && !l.locked)
        })
    }

    /// The pattern whose flags show, and what it copies: the dialog's, or
    /// with Select the one every selected curve belongs to. None while it
    /// can't be edited.
    fn flag_target(&self, units: Units) -> Option<(Whose, RecipeKind, Vec<EntityId>)> {
        let doc = self.doc.sketcher.document();
        if self.modify() == Some(crate::modify_tool::Modify::PatternOnPath) {
            if self.tools.path_pattern.objects {
                return None;
            }
            let (kind, sources) = self.path_pattern_kind(units).ok()?;
            return self.all_editable(sources.iter().copied()).then_some((
                Whose::Draft,
                kind,
                sources,
            ));
        }
        if self.modify().is_some() || self.tool() != Tool::Select {
            return None;
        }
        let rid = self
            .selection
            .items
            .iter()
            .find_map(|id| doc.driven_by(id))?;
        let r = doc.recipe(rid)?;
        // Its copies, and nothing else but what they were copied from.
        let originals = locus_doc::recipe::closure(doc, &r.sources);
        if !self
            .selection
            .items
            .iter()
            .all(|id| doc.driven_by(id) == Some(rid) || originals.contains(&id))
        {
            return None;
        }
        if !matches!(r.kind, RecipeKind::AlongPath { .. }) {
            return None;
        }
        self.all_editable(r.sources.iter().copied().chain(r.instances()))
            .then(|| (Whose::Recipe(rid), r.kind.clone(), r.sources.clone()))
    }

    fn flags_of(&self, whose: Whose, kind: &RecipeKind) -> Option<(Ends, Flags)> {
        let ends = path_pattern::ends(self.doc.sketcher.document(), kind)?;
        let flag = |s: f64, mm: f64| {
            let (at, along) = point_at(&ends.path, s);
            Flag { at, along, mm }
        };
        let flags = Flags {
            start: flag(ends.start_at, ends.start),
            end: flag(ends.end_at, ends.end),
            whose,
            named: None,
        };
        Some((ends, flags))
    }

    /// Where a flag's head is on screen.
    fn head(&self, f: &Flag, end: End, rect: Rect) -> Pos2 {
        let cam = self.view.camera;
        let at = cam.to_screen(f.at, rect);
        let ahead = cam.to_screen(f.at + f.along, rect) - at;
        let ahead = if ahead.length() > 0.0 {
            ahead.normalized()
        } else {
            EVec2::X
        };
        // Left of travel, on a screen whose y runs down.
        let left = EVec2::new(ahead.y, -ahead.x);
        at + match end {
            End::Start => left * STEM_PT,
            End::Finish => -left * STEM_PT,
        }
    }

    /// The flag whose head is at `p`.
    fn flag_at(&self, flags: &Flags, p: Pos2, rect: Rect) -> Option<End> {
        [(End::Start, &flags.start), (End::Finish, &flags.end)]
            .into_iter()
            .map(|(end, f)| (end, self.head(f, end, rect).distance(p)))
            .filter(|(_, d)| *d <= GRAB_PT)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(end, _)| end)
    }

    /// Start dragging a flag.
    pub(crate) fn flag_begin(&mut self, end: End, units: Units) -> bool {
        let Some((whose, kind, sources)) = self.flag_target(units) else {
            return false;
        };
        let doc = self.doc.sketcher.document();
        let hidden = match whose {
            Whose::Recipe(rid) => doc
                .recipe(rid)
                .map(|r| r.instances().collect())
                .unwrap_or_default(),
            Whose::Draft => BTreeSet::new(),
        };
        let boxes_of_copies = match whose {
            Whose::Recipe(rid) => doc.recipe(rid).map(|r| {
                let one = |set: &Vec<EntityId>| {
                    self.doc
                        .scene
                        .items
                        .iter()
                        .filter(|i| set.contains(&i.id))
                        .map(|i| i.bbox)
                        .reduce(Aabb::union)
                };
                r.pool.iter().take(r.active).filter_map(one).collect()
            }),
            Whose::Draft => None,
        }
        .unwrap_or_default();
        let path = match &kind {
            RecipeKind::AlongPath { curves, .. } => curves.iter().copied().collect(),
            _ => BTreeSet::new(),
        };
        // As in other drags, what was lit under the pointer before the press
        // goes out: the hover isn't followed while a flag is held.
        self.selection.hover = None;
        self.selection.regions.hover = None;
        self.tools.path_pattern.hover.clear();
        let d = &self.tools.path_pattern;
        self.tools.pattern_flag = Some(FlagDrag {
            whose,
            end,
            before: kind.clone(),
            kind,
            sources,
            boxes: (d.start.clone(), d.end.clone()),
            preview: Vec::new(),
            hidden,
            boxes_of_copies,
            path,
        });
        true
    }

    /// Whether `region` is a fill of an old copy, or of a piece of one: its
    /// outline is made of their curves and the path's, and lies within one
    /// copy's box (so a closed path's own disc stays).
    pub(super) fn flag_hides_region(&self, region: &Region) -> bool {
        let Some(d) = &self.tools.pattern_flag else {
            return false;
        };
        if d.preview.is_empty() {
            return false;
        }
        let mut any = false;
        for id in &region.key.bounds {
            let id = EntityId::new(*id);
            if d.hidden.contains(&id) {
                any = true;
            } else if !d.path.contains(&id) {
                return false;
            }
        }
        if !any {
            return false;
        }
        let points = region.outer.flatten(1e-3);
        d.boxes_of_copies.iter().any(|b| {
            points.iter().all(|p| {
                p.x >= b.min.x - 1e-3
                    && p.x <= b.max.x + 1e-3
                    && p.y >= b.min.y - 1e-3
                    && p.y <= b.max.y + 1e-3
            })
        })
    }

    /// The old copies a drag stands in for, if there is one.
    pub(crate) fn flag_hidden(&self) -> BTreeSet<EntityId> {
        self.tools
            .pattern_flag
            .as_ref()
            .filter(|d| !d.preview.is_empty())
            .map(|d| d.hidden.clone())
            .unwrap_or_default()
    }

    /// The drag at world point `w`.
    pub(crate) fn flag_drag_to(&mut self, w: Vec2, units: Units, coarse: bool) {
        let Some(drag) = &self.tools.pattern_flag else {
            return;
        };
        let Some(ends) = path_pattern::ends(self.doc.sketcher.document(), &drag.kind) else {
            return;
        };
        let s = path_text::along(&ends.path, w);
        let snap = f64::from(GRAB_PT) / self.view.camera.pt_per_mm;
        let mm = dragged(&ends, drag.end, s, step(units, coarse), snap);
        let text = text_of(mm, units);
        let next = with_end(&drag.kind, drag.end, to_stored(&text, units));
        if next == drag.kind && !drag.preview.is_empty() {
            return;
        }
        let end = drag.end;
        match self.flag_preview(drag.whose, &next, &drag.sources) {
            Ok(shapes) => {
                if drag.whose == Whose::Draft {
                    let d = &mut self.tools.path_pattern;
                    match end {
                        End::Start => d.start = text,
                        End::Finish => d.end = text,
                    }
                }
                if let Some(drag) = self.tools.pattern_flag.as_mut() {
                    drag.kind = next;
                    drag.preview = shapes;
                }
                self.doc.notice = None;
            }
            // Held at the last allowed place.
            Err(why) => self.doc.notice = Some(format!("{} stops here: {why}", end.name())),
        }
    }

    /// The copies `kind` would make, or why the drag can't go there.
    fn flag_preview(
        &self,
        whose: Whose,
        kind: &RecipeKind,
        sources: &[EntityId],
    ) -> Result<Vec<Shape>, String> {
        let doc = self.doc.sketcher.document();
        let copies = path_pattern::copies(doc, kind, sources).map_err(|e| e.to_string())?;
        let mut suppressed = Default::default();
        if let Whose::Recipe(rid) = whose
            && let Some(r) = doc.recipe(rid)
        {
            suppressed = r.suppressed.clone();
            // The same rule as the command: a copy with something attached
            // can't go away.
            for k in copies.len()..r.active {
                let Some(set) = r.pool.get(k).filter(|_| r.is_live(k)) else {
                    continue;
                };
                let held = set.iter().any(|id| {
                    let (entities, constraints) = doc.dependents(*id);
                    !constraints.is_empty() || entities.iter().any(|e| !set.contains(e))
                });
                if held {
                    return Err("something is attached to a copy that would go away".to_owned());
                }
            }
        }
        let copied = locus_doc::recipe::copied(doc, kind, sources);
        let shapes: Vec<Shape> = self
            .doc
            .scene
            .items
            .iter()
            .filter(|i| copied.contains(&i.id))
            .map(|i| i.shape)
            .collect();
        let mut out = Vec::with_capacity(shapes.len() * copies.len());
        for (k, (center, angle, shift)) in copies.into_iter().enumerate() {
            if suppressed.contains(&k) {
                continue;
            }
            let turn = Transform::Rotate { center, angle };
            let carry = Transform::Move(shift);
            out.extend(
                shapes
                    .iter()
                    .map(|s| moved_shape(&moved_shape(s, &turn), &carry)),
            );
        }
        Ok(out)
    }

    /// Release: a finished pattern takes the dragged value as one undo step.
    /// The dialog's box already has it.
    pub(crate) fn flag_release(&mut self) -> bool {
        let Some(drag) = self.tools.pattern_flag.take() else {
            return false;
        };
        match drag.whose {
            Whose::Recipe(id) if drag.kind != drag.before => {
                let done = self.apply_reporting(&Command::EditRecipe {
                    id,
                    kind: drag.kind,
                });
                self.keep_a_copy_selected(id);
                done
            }
            _ => false,
        }
    }

    /// The flags show for a selected copy. If the drag took away every one
    /// that was selected, take the last copy there is.
    fn keep_a_copy_selected(&mut self, id: RecipeId) {
        let doc = self.doc.sketcher.document();
        let Some(r) = doc.recipe(id) else {
            return;
        };
        if self
            .selection
            .items
            .iter()
            .any(|e| doc.driven_by(e) == Some(id))
        {
            return;
        }
        let last = (0..r.active).rev().find(|k| r.is_live(*k));
        if let Some(copy) = last.and_then(|k| r.pool.get(k)) {
            self.selection.items.set_all(copy.clone());
        }
    }

    /// Esc: nothing changes, and the dialog's boxes are as they were.
    pub(crate) fn flag_cancel(&mut self) {
        let Some(drag) = self.tools.pattern_flag.take() else {
            return;
        };
        if drag.whose == Whose::Draft {
            let d = &mut self.tools.path_pattern;
            (d.start, d.end) = drag.boxes;
        }
        self.doc.notice = None;
    }

    /// Pointer input on the flags. True when the pointer was used here.
    pub(crate) fn flag_pointer(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        rect: Rect,
        units: Units,
    ) -> bool {
        let cam = self.view.camera;
        if self.tools.pattern_flag.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            // Esc is the drag's, not the tool's.
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                self.flag_cancel();
                return true;
            }
            if let Some(p) = ui.input(|i| i.pointer.latest_pos()) {
                let coarse = ui.input(|i| i.modifiers.shift);
                self.flag_drag_to(cam.to_world(p, rect), units, coarse);
            }
            if !ui.input(|i| i.pointer.primary_down()) {
                self.flag_release();
            }
            return true;
        }
        let Some(flags) = self.tools.pattern_flags.as_ref() else {
            return false;
        };
        let at = |p: Pos2| self.flag_at(flags, p, rect);
        // Taken on the press, so nothing under the flag is dragged instead.
        let pressed = resp.hovered() && ui.input(|i| i.pointer.primary_pressed());
        if pressed && let Some(end) = ui.input(|i| i.pointer.press_origin()).and_then(at) {
            return self.flag_begin(end, units);
        }
        let over = resp.hover_pos().and_then(at).is_some();
        if over {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        // A click or a release on a flag picks nothing.
        over && resp.clicked()
    }

    /// Work out this frame's flags (after input, before drawing).
    pub(crate) fn refresh_pattern_flags(
        &mut self,
        resp: &egui::Response,
        rect: Rect,
        units: Units,
    ) {
        let drag = self.tools.pattern_flag.as_ref();
        let target = drag
            .map(|d| (d.whose, d.kind.clone()))
            .or_else(|| self.flag_target(units).map(|t| (t.0, t.1)));
        let held = drag.map(|d| d.end);
        self.tools.pattern_flags = target.and_then(|(whose, kind)| {
            let (_, mut flags) = self.flags_of(whose, &kind)?;
            flags.named =
                held.or_else(|| resp.hover_pos().and_then(|p| self.flag_at(&flags, p, rect)));
            Some(flags)
        });
    }

    /// The flags, and the drag's preview.
    pub(crate) fn draw_pattern_flags(&self, frame: &Frame<'_>) {
        if let Some(d) = &self.tools.pattern_flag {
            frame.draw_preview(&d.preview);
        }
        let Some(flags) = &self.tools.pattern_flags else {
            return;
        };
        let (c, p) = (frame.pal.selected, frame.painter);
        for (end, f) in [(End::Start, &flags.start), (End::Finish, &flags.end)] {
            let at = frame.view.to_screen(f.at, frame.rect);
            let head = self.head(f, end, frame.rect);
            p.line_segment([at, head], Stroke::new(1.5, c));
            p.circle_filled(at, 2.5, c);
            // Start filled, End hollow.
            let fill = match end {
                End::Start => c,
                End::Finish => frame.pal.background,
            };
            p.circle(head, HEAD_PT, fill, Stroke::new(2.0, c));
            if flags.named == Some(end) {
                // Outwards from the path, past the head.
                let out = (head - at).normalized();
                let text = p.layout_no_wrap(
                    format!("{} {}", end.name(), frame.units.format_len(f.mm)),
                    FontId::monospace(13.0),
                    frame.pal.hover,
                );
                let at = name_box(head, out, text.size(), frame.rect);
                p.galley(at.min, text, frame.pal.hover);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // fixtures built in the test
mod tests {
    use super::*;
    use crate::modify_tool::Modify;
    use crate::testutil::Cleared as _;
    use crate::tool::ToolEvent;
    use crate::tools::Pick;
    use crate::views::canvas::{By, same_spread};
    use egui::{Event, Key, Modifiers, PointerButton, RawInput, pos2, vec2};
    use locus_doc::{Document, Spread};

    fn draw(c: &mut AppState, tool: Tool, at: [Vec2; 2]) {
        c.set_tool(tool);
        for p in at {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
    }

    fn of(c: &AppState, pred: impl Fn(&locus_doc::Geom) -> bool) -> Vec<EntityId> {
        let doc = c.doc.sketcher.document();
        doc.entities()
            .iter()
            .filter(|(_, e)| pred(&e.geom))
            .map(|(id, _)| id)
            .collect()
    }

    /// The canvas with a 100 mm line along x, a 6 mm circle beside it and
    /// the tool's dialog previewing.
    struct Canvas {
        c: AppState,
        ctx: egui::Context,
        t: f64,
    }

    impl Canvas {
        fn new() -> Self {
            let mut c = AppState::default();
            c.load(Document::new());
            draw(&mut c, Tool::Line, [Vec2::ZERO, Vec2::new(100.0, 0.0)]);
            draw(
                &mut c,
                Tool::Circle,
                [Vec2::new(20.0, 40.0), Vec2::new(23.0, 40.0)],
            );
            let line = of(&c, |g| matches!(g, locus_doc::Geom::Line { .. }))[0];
            let circles = of(&c, |g| matches!(g, locus_doc::Geom::Circle { .. }));
            c.selection.items.set_all(circles);
            c.set_modify(Modify::PatternOnPath);
            c.pick_pattern_path(line, false);
            c.view.camera.center = Vec2::new(50.0, 0.0);
            c.view.camera.pt_per_mm = 6.0;
            let mut new = Self {
                c,
                ctx: egui::Context::default(),
                t: 0.0,
            };
            new.frame(Vec::new());
            new.frame(Vec::new());
            new
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.t += 0.05;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 800.0))),
                time: Some(self.t),
                events,
                ..RawInput::default()
            };
            let settings = crate::settings::Settings::default();
            let mut status = crate::app::Status::default();
            let c = &mut self.c;
            let _ = self
                .ctx
                .run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
                .cleared();
        }

        fn head(&self, end: End) -> Pos2 {
            let flags = self.c.tools.pattern_flags.as_ref().expect("flags show");
            let f = match end {
                End::Start => &flags.start,
                End::Finish => &flags.end,
            };
            self.c.head(f, end, self.c.view.rect)
        }

        fn over(&self, x: f64) -> Pos2 {
            self.c
                .view
                .camera
                .to_screen(Vec2::new(x, 0.0), self.c.view.rect)
        }

        fn button(&mut self, pos: Pos2, pressed: bool) {
            self.frame(vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }

        /// Press on the flag and move so that it stands at `x` mm.
        fn hold(&mut self, end: End, x: f64) -> Pos2 {
            let from = self.head(end);
            let to = self.over(x);
            let to = pos2(to.x, from.y);
            self.frame(vec![Event::PointerMoved(from)]);
            self.button(from, true);
            assert!(
                self.c.tools.pattern_flag.is_some(),
                "{:?}",
                self.c.doc.notice
            );
            self.frame(vec![Event::PointerMoved(to)]);
            self.frame(Vec::new());
            to
        }

        fn drag(&mut self, end: End, x: f64) {
            let to = self.hold(end, x);
            self.button(to, false);
            self.frame(Vec::new());
        }

        /// OK the dialog and select the copies.
        fn finish(&mut self) -> RecipeId {
            assert!(self.c.path_pattern_ok(Units::Mm), "{:?}", self.c.doc.notice);
            let (id, copies) = {
                let doc = self.c.doc.sketcher.document();
                let (id, r) = doc.recipes().iter().next().unwrap();
                (*id, r.instances().collect::<Vec<_>>())
            };
            self.c.selection.items.set_all(copies);
            self.frame(Vec::new());
            id
        }

        fn kind(&self, id: RecipeId) -> RecipeKind {
            let doc = self.c.doc.sketcher.document();
            doc.recipe(id).unwrap().kind.clone()
        }
    }

    fn ends(kind: &RecipeKind) -> (&str, &str) {
        match kind {
            RecipeKind::AlongPath { start, end, .. } => (start, end),
            _ => panic!("not a pattern on a path"),
        }
    }

    #[test]
    fn dragging_in_the_dialog_writes_the_boxes_and_adds_nothing() {
        let mut k = Canvas::new();
        k.drag(End::Start, 20.0);
        assert_eq!(k.c.tools.path_pattern.start, "20");
        k.drag(End::Finish, 70.0);
        assert_eq!(k.c.tools.path_pattern.end, "30");
        assert!(k.c.doc.sketcher.document().recipes().is_empty());
    }

    #[test]
    fn a_finished_patterns_flag_is_one_undo_step_and_replaces_an_expression() {
        let mut k = Canvas::new();
        k.c.tools.path_pattern.start = "5 + 5".to_owned();
        k.frame(Vec::new());
        let id = k.finish();
        assert_eq!(ends(&k.kind(id)).0, "5 + 5");
        k.drag(End::Start, 20.0);
        assert_eq!(ends(&k.kind(id)).0, "20", "{:?}", k.c.doc.notice);
        k.c.undo().unwrap();
        assert_eq!(ends(&k.kind(id)).0, "5 + 5");
    }

    #[test]
    fn esc_puts_a_drag_back() {
        let mut k = Canvas::new();
        k.hold(End::Start, 20.0);
        assert_eq!(k.c.tools.path_pattern.start, "20");
        k.frame(vec![Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }]);
        assert!(k.c.tools.pattern_flag.is_none());
        assert_eq!(k.c.tools.path_pattern.start, "0");
        assert_eq!(k.c.modify(), Some(Modify::PatternOnPath), "the tool stays");
    }

    #[test]
    fn on_an_open_path_neither_end_passes_the_other() {
        let mut k = Canvas::new();
        k.c.tools.path_pattern.end = "30".to_owned();
        k.frame(Vec::new());
        k.drag(End::Start, 95.0);
        assert_eq!(k.c.tools.path_pattern.start, "69.9");
    }

    #[test]
    fn a_closed_path_keeps_start_in_one_lap_and_snaps_end_to_all_round() {
        let ends = Ends {
            path: Vec::new(),
            closed: true,
            length: 100.0,
            start_at: 90.0,
            end_at: 70.0,
            start: 90.0,
            end: 20.0,
        };
        assert_eq!(dragged(&ends, End::Start, 100.0, 0.1, 1.0), 0.0);
        assert!((dragged(&ends, End::Start, 5.04, 0.1, 1.0) - 5.0).abs() < 1e-9);
        // End is measured back from Start.
        assert!((dragged(&ends, End::Finish, 60.0, 0.1, 1.0) - 30.0).abs() < 1e-9);
        assert_eq!(dragged(&ends, End::Finish, 90.5, 0.1, 1.0), 0.0);
        assert_eq!(dragged(&ends, End::Finish, 89.5, 0.1, 1.0), 0.0);
    }

    #[test]
    fn no_flags_when_it_cannot_be_edited() {
        let mut k = Canvas::new();
        let id = k.finish();
        assert!(k.c.tools.pattern_flags.is_some());
        k.c.set_tool(Tool::Line);
        k.frame(Vec::new());
        assert!(k.c.tools.pattern_flags.is_none(), "another tool");
        k.c.set_tool(Tool::Select);
        let copies: Vec<_> = {
            let doc = k.c.doc.sketcher.document();
            doc.recipe(id).unwrap().instances().collect()
        };
        k.c.selection.items.set_all(copies);
        assert!(k.c.apply_reporting(&Command::SetLayerLocked {
            id: Document::default_layer(),
            locked: true,
        }));
        k.frame(Vec::new());
        assert!(k.c.tools.pattern_flags.is_none(), "a locked layer");
    }

    #[test]
    fn a_count_keeps_its_copies_and_a_spacing_changes_their_number() {
        let mut k = Canvas::new();
        let id = k.finish();
        let copies = |k: &Canvas| {
            let doc = k.c.doc.sketcher.document();
            doc.recipe(id).unwrap().instances().count()
        };
        let six = copies(&k);
        k.drag(End::Finish, 50.0);
        assert_eq!(copies(&k), six);
        assert_eq!(ends(&k.kind(id)).1, "50");
        let mut kind = k.kind(id);
        if let RecipeKind::AlongPath { spread, end, .. } = &mut kind {
            *spread = Spread::Spacing("10".to_owned());
            *end = "0".to_owned();
        }
        assert!(k.c.apply_reporting(&Command::EditRecipe { id, kind }));
        let many = copies(&k);
        let selected: Vec<_> = {
            let doc = k.c.doc.sketcher.document();
            doc.recipe(id).unwrap().instances().collect()
        };
        k.c.selection.items.set_all(selected);
        k.frame(Vec::new());
        k.drag(End::Finish, 50.0);
        assert!(copies(&k) < many);
    }

    #[test]
    fn a_drag_stops_before_a_copy_with_something_attached_goes() {
        let mut k = Canvas::new();
        k.c.tools.path_pattern.by = By::Spacing;
        k.c.tools.path_pattern.spacing = "20".to_owned();
        k.frame(Vec::new());
        let id = k.finish();
        // Something drawn from the last copy's centre.
        let centre = {
            let doc = k.c.doc.sketcher.document();
            let last = doc.recipe(id).unwrap().instances().filter(|e| {
                matches!(
                    doc.entity(*e).map(|x| &x.geom),
                    Some(locus_doc::Geom::Circle { .. })
                )
            });
            let last = last.last().unwrap();
            doc.entity(last).unwrap().geom.point_refs()[0]
        };
        assert!(k.c.apply_reporting(&Command::AddConstraint {
            constraint: locus_doc::Constraint::Fix { point: centre },
        }));
        k.frame(Vec::new());
        let before = k.kind(id);
        k.drag(End::Finish, 50.0);
        let why = k.c.doc.notice.clone().unwrap_or_default();
        assert!(why.starts_with("End stops here"), "{why}");
        let (_, end) = ends(&before);
        assert_eq!(ends(&k.kind(id)).1, end);
    }

    /// How many items the canvas drew in the last frame.
    fn drawn(k: &Canvas) -> usize {
        k.c.view.drawn
    }

    #[test]
    fn a_finished_patterns_old_copies_are_hidden_while_dragging() {
        let mut k = Canvas::new();
        k.finish();
        let all = drawn(&k);
        let to = k.hold(End::Start, 20.0);
        assert!(drawn(&k) < all, "{} of {all}", drawn(&k));
        // Their fills too; the original keeps its own.
        let regions = k.c.doc.sketcher.regions();
        let hidden = regions.iter().filter(|r| k.c.flag_hides_region(r));
        assert_eq!(hidden.count() + 1, regions.len());
        k.frame(vec![Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }]);
        k.button(to, false);
        k.frame(Vec::new());
        assert_eq!(drawn(&k), all);
    }

    #[test]
    fn the_originals_selected_with_the_copies_still_show_flags() {
        let mut k = Canvas::new();
        let id = k.finish();
        let (mut ids, sources) = {
            let r = k.c.doc.sketcher.document().recipe(id).unwrap();
            (r.instances().collect::<Vec<_>>(), r.sources.clone())
        };
        ids.extend(sources);
        k.c.selection.items.set_all(ids.clone());
        k.frame(Vec::new());
        assert!(k.c.tools.pattern_flags.is_some());
        // Anything else with them, and they go.
        ids.extend(of(&k.c, |g| matches!(g, locus_doc::Geom::Line { .. })));
        k.c.selection.items.set_all(ids);
        k.frame(Vec::new());
        assert!(k.c.tools.pattern_flags.is_none());
    }

    #[test]
    fn no_flags_on_a_hidden_layer() {
        let mut k = Canvas::new();
        let id = k.finish();
        let copies: Vec<_> = {
            let doc = k.c.doc.sketcher.document();
            doc.recipe(id).unwrap().instances().collect()
        };
        assert!(k.c.apply_reporting(&Command::SetLayerProps {
            id: Document::default_layer(),
            props: locus_doc::LayerProps {
                visible: Some(false),
                ..Default::default()
            },
        }));
        k.c.selection.items.set_all(copies);
        k.frame(Vec::new());
        assert!(k.c.tools.pattern_flags.is_none());
    }

    #[test]
    fn a_deleted_copy_stays_away_in_the_preview_and_after() {
        let mut k = Canvas::new();
        let id = k.finish();
        assert!(k.c.apply_reporting(&Command::SetInstanceSuppressed {
            id,
            index: 2,
            suppressed: true,
        }));
        let copies = |k: &Canvas| {
            let doc = k.c.doc.sketcher.document();
            doc.recipe(id).unwrap().instances().collect::<Vec<_>>()
        };
        let before = copies(&k);
        k.c.selection.items.set_all(before.clone());
        k.frame(Vec::new());
        let to = k.hold(End::Finish, 50.0);
        let drag = k.c.tools.pattern_flag.as_ref().unwrap();
        let circles = drag
            .preview
            .iter()
            .filter(|s| matches!(s, Shape::Circle(_)))
            .count();
        // Six copies less the deleted one; the original is the first.
        let kept = before
            .iter()
            .filter(|e| k.c.doc.sketcher.document().circle(**e).is_some())
            .count();
        assert_eq!(circles, kept);
        k.button(to, false);
        k.frame(Vec::new());
        assert_eq!(copies(&k).len(), before.len());
    }

    /// The label sits where the Start flag does.
    #[test]
    fn a_pattern_showing_flags_draws_no_label() {
        let mut k = Canvas::new();
        let id = k.finish();
        let labelled = |k: &Canvas| k.c.view.offset_rects.iter().any(|(r, _)| *r == id);
        assert!(!labelled(&k));
        k.c.selection.items.clear();
        k.frame(Vec::new());
        assert!(labelled(&k));
    }

    #[test]
    fn a_drag_that_takes_the_selected_copy_selects_one_still_there() {
        let mut k = Canvas::new();
        k.c.tools.path_pattern.by = By::Spacing;
        k.c.tools.path_pattern.spacing = "20".to_owned();
        k.frame(Vec::new());
        let id = k.finish();
        let last = {
            let r = k.c.doc.sketcher.document().recipe(id).unwrap();
            r.pool[r.active - 1].clone()
        };
        k.c.selection.items.set_all(last);
        k.frame(Vec::new());
        k.drag(End::Finish, 50.0);
        assert!(k.c.tools.pattern_flags.is_some(), "after the release");
        k.c.undo().unwrap();
        k.frame(Vec::new());
        assert!(k.c.tools.pattern_flags.is_some(), "after Undo");
    }

    #[test]
    fn a_new_window_or_another_path_starts_from_the_whole_path() {
        let mut k = Canvas::new();
        let set = |k: &mut Canvas| {
            k.c.tools.path_pattern.start = "10".to_owned();
            k.c.tools.path_pattern.end = "20".to_owned();
        };
        let boxes = |k: &Canvas| {
            let d = &k.c.tools.path_pattern;
            (d.start.clone(), d.end.clone())
        };
        let zero = ("0".to_owned(), "0".to_owned());
        let first = k.c.tools.path_pattern.curves[0];
        set(&mut k);
        k.c.pick_pattern_path(first, false);
        assert_eq!(boxes(&k).0, "10", "the same path again");
        draw(
            &mut k.c,
            Tool::Line,
            [Vec2::new(0.0, -20.0), Vec2::new(100.0, -20.0)],
        );
        let lines = of(&k.c, |g| matches!(g, locus_doc::Geom::Line { .. }));
        let other = *lines.iter().find(|l| **l != first).unwrap();
        let circles = of(&k.c, |g| matches!(g, locus_doc::Geom::Circle { .. }));
        k.c.selection.items.set_all(circles);
        k.c.set_modify(Modify::PatternOnPath);
        assert_eq!(boxes(&k), zero, "the window opening");
        k.c.pick_pattern_path(first, false);
        set(&mut k);
        k.c.pick_pattern_path(other, false);
        assert_eq!(boxes(&k), zero, "another path");
    }

    #[test]
    fn a_flags_name_stays_inside_the_drawing_area_and_off_its_head() {
        let area = Rect::from_min_size(pos2(100.0, 50.0), vec2(400.0, 300.0));
        let size = vec2(110.0, 16.0);
        let slant = std::f32::consts::FRAC_1_SQRT_2;
        let outs = [
            vec2(1.0, 0.0),
            vec2(-1.0, 0.0),
            vec2(0.0, 1.0),
            vec2(0.0, -1.0),
            vec2(slant, slant),
            vec2(-slant, -slant),
            vec2(slant, -slant),
            vec2(-slant, slant),
        ];
        let heads = [
            // Each edge, then two corners.
            pos2(104.0, 200.0),
            pos2(496.0, 200.0),
            pos2(300.0, 54.0),
            pos2(300.0, 346.0),
            pos2(104.0, 54.0),
            pos2(496.0, 346.0),
        ];
        for head in heads {
            for out in outs {
                let at = name_box(head, out, size, area);
                assert!(area.contains_rect(at), "{head:?} {out:?}: {at:?}");
                let dot = Rect::from_center_size(head, EVec2::splat(2.0 * HEAD_PT));
                assert!(
                    !at.intersects(dot),
                    "over the head {head:?} {out:?}: {at:?}"
                );
            }
        }
        // With room, it stays where it was: past the head.
        let at = name_box(pos2(300.0, 200.0), vec2(1.0, 0.0), size, area);
        assert_eq!(at.left_center(), pos2(300.0 + HEAD_PT + 4.0, 200.0));
    }

    #[test]
    fn holding_a_flag_puts_out_what_the_pointer_had_lit() {
        let mut k = Canvas::new();
        let inside = k.c.region_at(Vec2::new(20.0, 40.0));
        let line = of(&k.c, |g| matches!(g, locus_doc::Geom::Line { .. }))[0];
        for finished in [false, true] {
            if finished {
                k.finish();
            }
            k.c.selection.hover = Some(line);
            k.c.selection.regions.hover = inside.clone();
            k.c.tools.path_pattern.hover = vec![line];
            assert!(k.c.selection.regions.hover.is_some());
            assert!(k.c.flag_begin(End::Start, Units::Mm));
            assert_eq!(k.c.selection.hover, None, "finished: {finished}");
            assert_eq!(k.c.selection.regions.hover, None, "finished: {finished}");
            assert!(k.c.tools.path_pattern.hover.is_empty());
            k.c.flag_cancel();
        }
    }

    /// A spacing of 20 on a 10 mm object is 200 %.
    #[test]
    fn switching_the_spread_keeps_the_copies_where_they_are() {
        let k = Canvas::new();
        let c = &k.c;
        let doc = c.doc.sketcher.document();
        let (mut kind, sources) = c.path_pattern_kind(Units::Mm).unwrap();
        if let RecipeKind::AlongPath { spread, .. } = &mut kind {
            *spread = Spread::Spacing("12".to_owned());
        }
        assert_eq!(
            same_spread(doc, &kind, &sources, By::Percent, Units::Mm),
            Some(Spread::Percent("200".to_owned()))
        );
        assert_eq!(
            same_spread(doc, &kind, &sources, By::Count, Units::Mm),
            Some(Spread::Count("9".to_owned()))
        );
    }
}

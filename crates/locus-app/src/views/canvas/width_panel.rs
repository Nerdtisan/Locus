// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Width tool's command panel (#524, ADR 0017, M6 design §4): docked to
//! the canvas's top-right corner like every command dialog (#330), so what
//! the tool does isn't hidden behind modifiers. **Sides** picks whether a
//! drag or a typed width changes both sides of the stroke or one of them;
//! the selected width point's width and position are typed here, and points
//! are added and deleted. Each change is one `SetStyle`, one undo step
//! (SPEC §11).

use super::dialog::{Header, close_footer, command_dialog, row, segmented};
use super::width_tool::{Sides, inserted_at, moved_to, set_sides};
use crate::state::AppState;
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
    let (a, b) = match focus {
        Some(i) => gap(i.min(last))?,
        None => (0..=last)
            .filter_map(gap)
            .max_by(|x, y| (x.1 - x.0).total_cmp(&(y.1 - y.0)))?,
    };
    Some(a.midpoint(b))
}

/// What the panel asks for.
enum Ask {
    Sides(Sides),
    Width(f64),
    Position(f64),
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
                    let mut mm = point.map_or(0.0, |p| shown_width(&p, sides, width));
                    let tip = match sides {
                        Sides::Both => "The whole width here, half on each side. Click to type",
                        Sides::Left => "How far the left side reaches from the path. Click to type",
                        Sides::Right => {
                            "How far the right side reaches from the path. Click to type"
                        }
                    };
                    // Typed, not dragged: each change is one undo step.
                    let field = egui::DragValue::new(&mut mm)
                        .speed(0.0)
                        .range(0.0..=MAX_SIDE_FACTOR * width)
                        .max_decimals(3)
                        .update_while_editing(false)
                        .suffix(" mm");
                    if ui
                        .add_enabled(point.is_some(), field)
                        .on_hover_text(tip)
                        .on_disabled_hover_text("Click a handle first")
                        .changed()
                    {
                        ask = Some(Ask::Width(mm));
                    }
                });
                row(ui, "Position", |ui| {
                    let mut pc = point.map_or(0.0, |p| p.t * 100.0);
                    let field = egui::DragValue::new(&mut pc)
                        .speed(0.0)
                        .range(0.0..=100.0)
                        .max_decimals(2)
                        .update_while_editing(false)
                        .suffix(" %");
                    if ui
                        .add_enabled(inner, field)
                        .on_hover_text("Along the path, from its start. Click to type")
                        .on_disabled_hover_text("Only points between the two ends move")
                        .changed()
                    {
                        ask = Some(Ask::Position(pc / 100.0));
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
            Ask::Width(mm) => {
                if let Some(q) = focus.and_then(|i| typed_width(&p, i, sides, mm, width)) {
                    self.width_commit(q);
                }
            }
            Ask::Position(u) => {
                if let Some(q) = focus.and_then(|i| moved_to(&p, i, u)) {
                    self.width_commit(q);
                }
            }
            Ask::Add => match add_at(&p, focus).and_then(|u| inserted_at(&p, u)) {
                Some((q, k)) => {
                    if self.width_commit(q) {
                        self.tools.width.focus = Some(k);
                    }
                }
                None => {
                    self.doc.notice = Some("No room for another width point there".to_owned());
                }
            },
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
    }
}

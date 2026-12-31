// SPDX-License-Identifier: AGPL-3.0-or-later
//! The halftone settings under the Inspector's region Fill fields (#1043):
//! Pattern, Spacing, Angle, Smallest dot, Largest dot, Tone, Whole dots only,
//! Cut dots out as holes and what to keep between them.
//! With several regions selected an edit changes only that setting of each
//! one's halftone ([`HalftonePatch`]).

use crate::theme::LengthField as _;
use egui::{DragValue, Ui};
use locus_doc::halftone::{DotPattern, Halftone, MIN_DOT, MIN_DOT_GAP, Tone};
use locus_doc::region_fill::RegionFill;
use locus_region::RegionKey;

/// An edit of the settings that changed.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct HalftonePatch {
    pattern: Option<DotPattern>,
    spacing: Option<f64>,
    angle: Option<f64>,
    smallest: Option<f64>,
    largest: Option<f64>,
    tone: Option<Tone>,
    whole: Option<bool>,
    rotate: Option<bool>,
    cut: Option<bool>,
    keep: Option<f64>,
}

impl HalftonePatch {
    pub(crate) fn apply(&self, h: &Halftone) -> Halftone {
        let mut out = h.clone();
        out.pattern = self.pattern.unwrap_or(out.pattern);
        out.spacing = self.spacing.unwrap_or(out.spacing);
        out.angle = self.angle.unwrap_or(out.angle);
        out.smallest = self.smallest.unwrap_or(out.smallest);
        out.largest = self.largest.unwrap_or(out.largest);
        out.tone = self.tone.unwrap_or(out.tone);
        out.whole_dots = self.whole.unwrap_or(out.whole_dots);
        out.rotate_with_shape = self.rotate.unwrap_or(out.rotate_with_shape);
        out.cut_holes = self.cut.unwrap_or(out.cut_holes);
        out.keep = self.keep.unwrap_or(out.keep);
        // Turning to a radial tone starts it from the middle, and back.
        if let Some(tone) = self.tone
            && tone != h.tone
        {
            use locus_geom::Vec2;
            let (from, to) = match tone {
                Tone::Radial => (Vec2::new(0.5, 0.5), Vec2::new(1.0, 0.5)),
                Tone::Linear => (Vec2::new(0.0, 0.5), Vec2::new(1.0, 0.5)),
                Tone::Even => (out.from, out.to),
            };
            (out.from, out.to) = (from, to);
        }
        out
    }

    pub(crate) fn merge(&mut self, e: HalftonePatch) {
        self.pattern = e.pattern.or(self.pattern);
        self.spacing = e.spacing.or(self.spacing);
        self.angle = e.angle.or(self.angle);
        self.smallest = e.smallest.or(self.smallest);
        self.largest = e.largest.or(self.largest);
        self.tone = e.tone.or(self.tone);
        self.whole = e.whole.or(self.whole);
        self.rotate = e.rotate.or(self.rotate);
        self.cut = e.cut.or(self.cut);
        self.keep = e.keep.or(self.keep);
    }
}

/// Why the halftone `h` can't be had, in words for the panel.
fn refusal(h: &Halftone) -> Option<String> {
    let bad = h.validate().err()?;
    Some(if h.largest > h.spacing - MIN_DOT_GAP + 1e-9 {
        format!(
            "The largest dot must be at least {MIN_DOT_GAP} mm smaller than the spacing, \
             so dots don't touch."
        )
    } else if h.keep < MIN_DOT_GAP {
        format!("Keep at least {MIN_DOT_GAP} mm between holes.")
    } else if h.smallest > h.largest {
        "The smallest dot can't be larger than the largest.".to_owned()
    } else {
        bad.to_string()
    })
}

fn same<T: PartialEq + Copy>(v: impl Iterator<Item = T>) -> Option<T> {
    let mut v = v.peekable();
    let first = *v.peek()?;
    v.all(|x| x == first).then_some(first)
}

/// What is said under the sizes when upright dots are drawn smaller than
/// asked, so they don't touch.
fn limit_note(hs: &[&Halftone], units: crate::settings::Units) -> Option<String> {
    // (With no room at all, the panel's "left out" warning says it.)
    let h = hs
        .iter()
        .filter(|h| h.dot_limit() >= MIN_DOT && h.largest > h.dot_limit() + 1e-9)
        .min_by(|a, b| a.dot_limit().total_cmp(&b.dot_limit()))?;
    let shapes = match h.pattern {
        DotPattern::Square => "Squares",
        DotPattern::Diamond => "Diamonds",
        DotPattern::Circle => "Circles",
        DotPattern::Line => "Lines",
    };
    Some(format!(
        "{shapes} at {} degrees are drawn at most {}",
        (h.angle * 100.0).round() / 100.0,
        units.format_len(h.dot_limit())
    ))
}

/// A value typed into a box and refused, while the box is still open on it.
#[derive(Debug, Clone)]
struct Kept {
    value: f64,
    why: String,
    /// The stored values it was typed over.
    over: Vec<f64>,
    /// The pass it was last on show.
    pass: u64,
}

/// The value nearest `to` that `allowed` takes, going from `from`: where a
/// drag stops. `None` if `from` itself isn't taken.
fn nearest_allowed(from: f64, to: f64, allowed: impl Fn(f64) -> bool) -> Option<f64> {
    if allowed(to) {
        return Some(to);
    }
    if !allowed(from) {
        return None;
    }
    let (mut ok, mut bad) = (from, to);
    for _ in 0..60 {
        let mid = f64::midpoint(ok, bad);
        if allowed(mid) {
            ok = mid;
        } else {
            bad = mid;
        }
    }
    // The limit is a round figure more often than not.
    let round = (ok * 1e6).round() / 1e6;
    Some(if allowed(round) { round } else { ok })
}

/// A length or angle box for the selection `id` names. A typed value `check`
/// refuses stays in the box, which stays open, with the reason under it,
/// until the box is left (Esc too) or the stored value changes. A drag stops
/// at the nearest allowed value.
fn number(
    ui: &mut Ui,
    id: egui::Id,
    label: &str,
    values: &[f64],
    angle: bool,
    check: &dyn Fn(f64) -> Option<String>,
) -> (Option<f64>, Option<egui::Response>) {
    let pass = ui.ctx().cumulative_pass_nr();
    let kept = ui
        .data(|d| d.get_temp::<Kept>(id))
        .filter(|k| k.over == values && pass <= k.pass + 1);
    let shared = same(values.iter().copied());
    let stored = shared.unwrap_or_else(|| values.first().copied().unwrap_or_default());
    let mut value = kept.as_ref().map_or(stored, |k| k.value);
    let mut out = None;
    let mut response = None;
    let mut next = kept.map(|k| Kept { pass, ..k });
    crate::theme::form_row(ui, label, |ui| {
        let field = DragValue::new(&mut value)
            .update_while_editing(false)
            .speed(if angle { 1.0 } else { 0.05 });
        let field = if angle {
            field.suffix("°")
        } else {
            field.length(crate::theme::units(ui))
        };
        let r = crate::theme::named(ui.add(field), &format!("Halftone {}", label.to_lowercase()));
        let (enter, escape) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::Escape),
            )
        });
        let mut reopened = false;
        if escape && r.lost_focus() {
            next = None;
        } else if r.changed() {
            match check(value) {
                None => {
                    next = None;
                    out = Some(value);
                }
                Some(_) if r.dragged() || r.drag_stopped() => {
                    next = None;
                    out = nearest_allowed(stored, value, |v| check(v).is_none())
                        .filter(|v| shared != Some(*v));
                }
                // Typed, then Enter: the box stays open on it. Leaving the
                // box any other way drops it.
                Some(why) if enter || r.has_focus() => {
                    next = Some(Kept {
                        value,
                        why,
                        over: values.to_vec(),
                        pass,
                    });
                    r.request_focus();
                    reopened = true;
                }
                Some(_) => next = None,
            }
        }
        if !reopened && !r.has_focus() {
            next = None;
        }
        if shared.is_none() {
            crate::views::gradient_ui::differ(ui);
        }
        response = Some(r);
    });
    match &next {
        Some(k) => {
            ui.data_mut(|d| d.insert_temp(id, k.clone()));
            let colour = ui.visuals().warn_fg_color;
            crate::views::gradient_ui::wrapped(ui, egui::RichText::new(&k.why).color(colour));
        }
        None => ui.data_mut(|d| d.remove::<Kept>(id)),
    }
    (out, response)
}

/// The settings of the selected regions' halftones. Returns this frame's
/// edit. Nothing is shown while none has one.
pub(crate) fn fields(
    ui: &mut Ui,
    shown: &[Option<RegionFill>],
    selected: &[RegionKey],
) -> Option<HalftonePatch> {
    // A refused value belongs to the regions it was typed for.
    let id = |label: &str| egui::Id::unique(("locus.halftone.refused", label, selected));
    let hs: Vec<&Halftone> = shown
        .iter()
        .flatten()
        .filter(|f| f.painted().is_some())
        .filter_map(|f| f.halftone.as_deref())
        .collect();
    let first = *hs.first()?;
    let mut out = HalftonePatch::default();
    crate::theme::form_row(ui, "Pattern", |ui| {
        let kind = same(hs.iter().map(|h| h.pattern));
        let choices = [
            (DotPattern::Circle, "Circle"),
            (DotPattern::Square, "Square"),
            (DotPattern::Diamond, "Diamond"),
            (DotPattern::Line, "Line"),
        ]
        .map(|(p, n)| (Some(p), n));
        if let Some(p) = crate::theme::segmented(ui, kind, &choices) {
            out.pattern = p;
        }
        if kind.is_none() {
            crate::views::gradient_ui::differ(ui);
        }
    });
    // A value is taken only if every selected halftone can have it.
    let check = |set: fn(&mut HalftonePatch, f64)| {
        let hs = &hs;
        move |v: f64| {
            let mut p = HalftonePatch::default();
            set(&mut p, v);
            hs.iter().find_map(|h| refusal(&p.apply(h)))
        }
    };
    let of = |get: fn(&Halftone) -> f64| hs.iter().map(|h| get(h)).collect::<Vec<_>>();
    out.spacing = number(
        ui,
        id("Spacing"),
        "Spacing",
        &of(|h| h.spacing),
        false,
        &check(|p, v| p.spacing = Some(v)),
    )
    .0;
    out.angle = number(
        ui,
        id("Angle"),
        "Angle",
        &of(|h| h.angle),
        true,
        &check(|p, v| p.angle = Some(v)),
    )
    .0;
    let tone = same(hs.iter().map(|h| h.tone));
    ui.add_enabled_ui(tone != Some(Tone::Even), |ui| {
        out.smallest = number(
            ui,
            id("Smallest dot"),
            "Smallest dot",
            &of(|h| h.smallest),
            false,
            &check(|p, v| p.smallest = Some(v)),
        )
        .0;
    });
    out.largest = number(
        ui,
        id("Largest dot"),
        "Largest dot",
        &of(|h| h.largest),
        false,
        &check(|p, v| p.largest = Some(v)),
    )
    .0;
    if let Some(note) = limit_note(&hs, crate::theme::units(ui)) {
        crate::views::gradient_ui::wrapped(ui, egui::RichText::new(note).weak());
    }
    crate::theme::form_row(ui, "Tone", |ui| {
        let choices = [
            (Tone::Even, "Even"),
            (Tone::Linear, "Linear"),
            (Tone::Radial, "Radial"),
        ]
        .map(|(t, n)| (Some(t), n));
        if let Some(t) = crate::theme::segmented(ui, tone, &choices) {
            out.tone = t;
        }
        if tone.is_none() {
            crate::views::gradient_ui::differ(ui);
        }
    });
    let lines = hs.iter().all(|h| h.pattern == DotPattern::Line);
    crate::theme::whole_controls(ui, |ui| {
        let whole = same(hs.iter().map(|h| h.whole_dots));
        let mut on = whole.unwrap_or(false);
        ui.add_enabled_ui(!lines, |ui| {
            if crate::theme::checkbox(ui, &mut on, "Whole dots only")
                .on_hover_text("Leave out the dots the outline would cut")
                .on_disabled_hover_text("Lines are always cut at the outline")
                .changed()
            {
                out.whole = Some(on);
            }
        });
        let rotate = same(hs.iter().map(|h| h.rotate_with_shape));
        let mut on = rotate.unwrap_or(first.rotate_with_shape);
        if crate::theme::checkbox(ui, &mut on, "Rotate with shape")
            .on_hover_text("Follows Rotate and Mirror")
            .changed()
        {
            out.rotate = Some(on);
        }
        let cut = same(hs.iter().map(|h| h.cut_holes));
        let mut on = cut.unwrap_or(false);
        if crate::theme::checkbox(ui, &mut on, "Cut dots out as holes")
            .on_hover_text(
                "On Cut and Drag knife layers. Off, only the outline is cut. On, a solid \
                 edge is kept: dots that would break it are left out, and lines become \
                 slots that stop short of it.",
            )
            .changed()
        {
            out.cut = Some(on);
        }
    });
    if hs.iter().any(|h| h.cut_holes) {
        out.keep = number(
            ui,
            id("Keep at least"),
            "Keep at least",
            &of(|h| h.keep),
            false,
            &check(|p, v| p.keep = Some(v)),
        )
        .0;
        crate::views::gradient_ui::wrapped(
            ui,
            egui::RichText::new("Material kept between holes and to the edge").weak(),
        );
    }
    (out != HalftonePatch::default()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One pass showing a spacing box over `stored`; values of 2 and up are
    /// taken.
    #[allow(clippy::unwrap_used)]
    fn pass(
        ctx: &egui::Context,
        time: &mut f64,
        events: Vec<egui::Event>,
        stored: f64,
    ) -> (Option<f64>, egui::Response) {
        use crate::testutil::Cleared as _;
        *time += 0.5;
        let mut out = None;
        let input = egui::RawInput {
            time: Some(*time),
            events,
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 300.0),
            )),
            ..egui::RawInput::default()
        };
        let _ = ctx
            .run_ui(input, |ui| {
                let check = |v: f64| (v < 2.0).then(|| "too tight".to_owned());
                out = Some(number(
                    ui,
                    egui::Id::unique("test.box"),
                    "Spacing",
                    &[stored],
                    false,
                    &check,
                ));
            })
            .cleared();
        let (value, r) = out.unwrap();
        (value, r.unwrap())
    }

    fn button(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    fn click(ctx: &egui::Context, time: &mut f64, at: egui::Pos2, stored: f64) {
        use egui::Event::PointerMoved;
        pass(ctx, time, vec![PointerMoved(at)], stored);
        pass(ctx, time, vec![button(at, true)], stored);
        pass(ctx, time, vec![button(at, false)], stored);
    }

    fn type_and_enter(ctx: &egui::Context, time: &mut f64, text: &str, stored: f64) {
        let at = pass(ctx, time, vec![], stored).1.rect.center();
        click(ctx, time, at, stored);
        pass(ctx, time, vec![], stored);
        let select_all = key(egui::Key::A, egui::Modifiers::COMMAND);
        pass(ctx, time, vec![select_all], stored);
        pass(ctx, time, vec![egui::Event::Text(text.to_owned())], stored);
        let enter = key(egui::Key::Enter, egui::Modifiers::NONE);
        pass(ctx, time, vec![enter], stored);
        pass(ctx, time, vec![], stored);
    }

    fn kept(ctx: &egui::Context) -> Option<f64> {
        ctx.data(|d| d.get_temp::<Kept>(egui::Id::unique("test.box")))
            .map(|k| k.value)
    }

    #[test]
    fn a_refused_value_stays_only_while_its_box_is_open() {
        let ctx = egui::Context::default();
        let mut time = 0.0;
        for leave in ["click", "escape", "stored"] {
            type_and_enter(&ctx, &mut time, "1", 3.0);
            assert_eq!(kept(&ctx), Some(1.0), "{leave}");
            assert!(pass(&ctx, &mut time, vec![], 3.0).1.has_focus(), "{leave}");
            match leave {
                "click" => click(&ctx, &mut time, egui::pos2(390.0, 290.0), 3.0),
                "escape" => {
                    let esc = key(egui::Key::Escape, egui::Modifiers::NONE);
                    pass(&ctx, &mut time, vec![esc], 3.0);
                }
                _ => {
                    pass(&ctx, &mut time, vec![], 4.0);
                }
            }
            pass(&ctx, &mut time, vec![], 3.0);
            assert_eq!(kept(&ctx), None, "{leave}");
        }
    }

    #[test]
    fn a_drag_stops_at_the_nearest_allowed_value() {
        use egui::Event::PointerMoved;
        let ctx = egui::Context::default();
        let mut time = 0.0;
        let at = pass(&ctx, &mut time, vec![], 3.0).1.rect.center();
        pass(&ctx, &mut time, vec![PointerMoved(at)], 3.0);
        pass(&ctx, &mut time, vec![button(at, true)], 3.0);
        let far = at - egui::vec2(300.0, 0.0);
        let (value, r) = pass(&ctx, &mut time, vec![PointerMoved(far)], 3.0);
        assert!(r.dragged());
        assert_eq!(value, Some(2.0));
        assert_eq!(kept(&ctx), None);
        assert_eq!(nearest_allowed(1.69, 1.0, |v| v >= 1.7), None);
        assert_eq!(nearest_allowed(3.0, 0.0, |v| v >= 1.7 - 1e-9), Some(1.7));
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn the_note_names_the_figure_only_when_the_limit_bites() {
        let units = crate::settings::Units::Mm;
        let circle = Halftone::default();
        assert_eq!(limit_note(&[&circle], units), None);
        let square = Halftone {
            pattern: DotPattern::Square,
            ..circle.clone()
        };
        let note = limit_note(&[&circle, &square], units).unwrap();
        assert!(
            note.starts_with("Squares at 45 degrees are drawn at most 1.31"),
            "{note}"
        );
        assert_eq!(refusal(&square), None);
    }

    #[test]
    fn a_patch_changes_only_what_was_edited_and_bad_values_are_named() {
        let h = Halftone {
            pattern: DotPattern::Square,
            ..Halftone::default()
        };
        let p = HalftonePatch {
            spacing: Some(3.0),
            ..HalftonePatch::default()
        };
        assert_eq!(
            p.apply(&h),
            Halftone {
                spacing: 3.0,
                ..h.clone()
            }
        );
        assert_eq!(refusal(&p.apply(&h)), None);
        let tight = HalftonePatch {
            spacing: Some(1.65),
            ..HalftonePatch::default()
        };
        assert!(refusal(&tight.apply(&h)).is_some_and(|w| w.contains("smaller than the spacing")));
        let big = HalftonePatch {
            smallest: Some(1.7),
            ..HalftonePatch::default()
        };
        assert!(refusal(&big.apply(&h)).is_some_and(|w| w.contains("smallest")));
        let radial = HalftonePatch {
            tone: Some(Tone::Radial),
            ..HalftonePatch::default()
        };
        assert_eq!(radial.apply(&h).from, locus_geom::Vec2::new(0.5, 0.5));
    }
}

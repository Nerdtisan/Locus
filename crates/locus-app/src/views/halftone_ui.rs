// SPDX-License-Identifier: AGPL-3.0-or-later
//! The halftone settings under the Inspector's region Fill fields (#1043):
//! Pattern, Spacing, Angle, Smallest dot, Largest dot, Tone, Whole dots only.
//! With several regions selected an edit changes only that setting of each
//! one's halftone ([`HalftonePatch`]).

use crate::theme::LengthField as _;
use egui::{DragValue, Ui};
use locus_doc::halftone::{DotPattern, Halftone, MIN_DOT_GAP, Tone};
use locus_doc::region_fill::RegionFill;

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
    let h = hs
        .iter()
        .filter(|h| h.largest > h.dot_limit() + 1e-9)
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

/// A length or angle box. A value `check` refuses stays in the box, which
/// stays open, with the reason under it.
fn number(
    ui: &mut Ui,
    label: &str,
    values: &[f64],
    angle: bool,
    check: &dyn Fn(f64) -> Option<String>,
) -> Option<f64> {
    let id = egui::Id::unique(("locus.halftone.refused", label));
    let kept: Option<(f64, String)> = ui.data(|d| d.get_temp(id));
    let shared = same(values.iter().copied());
    let mut value = kept
        .as_ref()
        .map(|k| k.0)
        .or(shared)
        .unwrap_or_else(|| values.first().copied().unwrap_or_default());
    let mut out = None;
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
        if r.changed() {
            match check(value) {
                None => {
                    ui.data_mut(|d| d.remove::<(f64, String)>(id));
                    out = Some(value);
                }
                Some(why) => {
                    ui.data_mut(|d| d.insert_temp(id, (value, why)));
                    r.request_focus();
                }
            }
        }
        if shared.is_none() {
            crate::views::gradient_ui::differ(ui);
        }
    });
    if let Some((_, why)) = ui.data(|d| d.get_temp::<(f64, String)>(id)) {
        let colour = ui.visuals().warn_fg_color;
        crate::views::gradient_ui::wrapped(ui, egui::RichText::new(why).color(colour));
    }
    out
}

/// The settings of the selected regions' halftones. Returns this frame's
/// edit. Nothing is shown while none has one.
pub(crate) fn fields(ui: &mut Ui, shown: &[Option<RegionFill>]) -> Option<HalftonePatch> {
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
        "Spacing",
        &of(|h| h.spacing),
        false,
        &check(|p, v| p.spacing = Some(v)),
    );
    out.angle = number(
        ui,
        "Angle",
        &of(|h| h.angle),
        true,
        &check(|p, v| p.angle = Some(v)),
    );
    let tone = same(hs.iter().map(|h| h.tone));
    ui.add_enabled_ui(tone != Some(Tone::Even), |ui| {
        out.smallest = number(
            ui,
            "Smallest dot",
            &of(|h| h.smallest),
            false,
            &check(|p, v| p.smallest = Some(v)),
        );
    });
    out.largest = number(
        ui,
        "Largest dot",
        &of(|h| h.largest),
        false,
        &check(|p, v| p.largest = Some(v)),
    );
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
    });
    (out != HalftonePatch::default()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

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

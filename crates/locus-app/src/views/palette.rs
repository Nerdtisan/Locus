// SPDX-License-Identifier: AGPL-3.0-or-later
//! The sketch palette pane (M5 design §2, #331): Linetype Normal |
//! Construction, the active tool's options, then tick boxes in two columns,
//! the "Show ..." ones together in the second (#1077). Every control is a
//! registry toggle, so the palette, the View menu and the navigation bar
//! can't disagree (design §2.4, §7.1).

use crate::actions::{Cx, Registry};
use crate::views::canvas::dialog;

/// The checkboxes that aren't "Show ...", with the palette's own labels: the
/// first column, top to bottom (#1077).
const LEFT: &[(&str, &str)] = &[
    ("view.grid", "Sketch grid"),
    ("view.snap_grid", "Snap"),
    ("view.snap_curves", "Snap to curves"),
    ("constrain.auto", "Auto-constrain"),
    ("view.stroke_width", "Stroke width"),
];

/// The "Show ..." ones: the second column, or under the first where the
/// pane has room for one.
const RIGHT: &[(&str, &str)] = &[
    ("view.points", "Show points"),
    ("view.profiles", "Show profiles"),
    ("view.dimensions", "Show dimensions"),
    ("view.constraints", "Show constraints"),
    ("view.construction", "Show construction"),
    ("view.fills", "Show fills"),
    ("view.hidden_outlines", "Show hidden outlines"),
];

/// The linetype switch's action: on means construction (design §6.10).
const LINETYPE: &str = "sketch.linetype_construction";

/// Between the two columns.
const GAP: f32 = 10.0;
/// The least the second column may have: a tick box and "construction".
const MIN_SECOND: f32 = 105.0;

pub fn ui(ui: &mut egui::Ui, reg: &Registry, cx: &mut Cx<'_>) {
    if let Some(a) = reg.get(LINETYPE) {
        let construction = reg.is_on(a, cx.state, cx.settings);
        dialog::row(ui, "Linetype", |ui| {
            let picked = dialog::segmented(
                ui,
                construction,
                &[(false, "Normal"), (true, "Construction")],
            );
            if picked.is_some() {
                reg.run(a, cx);
            }
        });
    }
    // The active tool's options (polygon sides, slot width…).
    ui.horizontal_wrapped(|ui| cx.state.tool_options_ui(ui, false));
    // Two columns, each filled downwards, so Tab and a screen reader go down
    // one and then the other. The second's words wrap where they don't fit
    // (#1031); where even that is too tight, one column.
    let room = ui.available_width() - first_column(ui) - GAP;
    if room < MIN_SECOND {
        let width = ui.available_width();
        column(ui, width, LEFT.iter().chain(RIGHT), reg, cx);
        return;
    }
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = GAP;
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for entry in LEFT {
                tick(ui, entry, reg, cx);
            }
        });
        column(ui, room, RIGHT.iter(), reg, cx);
    });
}

/// Tick boxes one under another, their words wrapped to `width`.
fn column<'a>(
    ui: &mut egui::Ui,
    width: f32,
    entries: impl Iterator<Item = &'a (&'static str, &'static str)>,
    reg: &Registry,
    cx: &mut Cx<'_>,
) {
    ui.vertical(|ui| {
        ui.set_max_width(width);
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
        for entry in entries {
            tick(ui, entry, reg, cx);
        }
    });
}

fn tick(ui: &mut egui::Ui, (id, label): &(&str, &str), reg: &Registry, cx: &mut Cx<'_>) {
    let Some(a) = reg.get(id) else {
        return;
    };
    let mut on = reg.is_on(a, cx.state, cx.settings);
    let hover = if a.hint.is_empty() {
        a.label.to_string()
    } else {
        a.hint.to_string()
    };
    if crate::theme::checkbox(ui, &mut on, *label)
        .on_hover_text(&hover)
        .changed()
    {
        reg.run(a, cx);
    }
}

/// The width the first column's widest tick box takes.
fn first_column(ui: &egui::Ui) -> f32 {
    let widest = LEFT
        .iter()
        .map(|(_, label)| {
            egui::WidgetText::from(*label)
                .into_galley(
                    ui,
                    Some(egui::TextWrapMode::Extend),
                    f32::INFINITY,
                    egui::TextStyle::Button,
                )
                .size()
                .x
        })
        .fold(0.0, f32::max);
    ui.spacing().icon_width + ui.spacing().icon_spacing + widest
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::ActionKind;
    use crate::settings::Settings;
    use crate::state::AppState;
    use crate::testutil::Cleared as _;

    #[test]
    fn every_palette_item_is_a_registered_toggle() {
        let reg = Registry::default();
        for id in LEFT
            .iter()
            .chain(RIGHT)
            .map(|(id, _)| *id)
            .chain([LINETYPE])
        {
            assert!(
                reg.get(id)
                    .is_some_and(|a| a.op.kind() == ActionKind::Toggle),
                "{id}"
            );
        }
    }

    /// #1031: at the palette's default width and narrower, every tick box's
    /// words are all there and inside the pane.
    #[test]
    fn every_label_of_the_palette_fits_the_pane() {
        let mut wrong = Vec::new();
        for width in [300.0, 260.0, 240.0, 232.0, 200.0, 150.0, 120.0] {
            let texts = drawn(width);
            for (_, label) in LEFT.iter().chain(RIGHT) {
                let shown = texts.iter().find(|t| t.galley.text() == *label);
                match shown {
                    Some(t) if t.galley.elided => wrong.push(format!("{width}: {label} is cut")),
                    Some(t) if t.pos.x + t.galley.rect.right() > width + 0.5 => {
                        wrong.push(format!(
                            "{width}: {label} ends at {}",
                            t.pos.x + t.galley.rect.right()
                        ))
                    }
                    Some(_) => {}
                    None => wrong.push(format!("{width}: no {label}")),
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// The text the palette draws at `width`.
    fn drawn(width: f32) -> Vec<egui::epaint::TextShape> {
        let reg = Registry::default();
        let (mut state, mut settings) = (AppState::default(), Settings::default());
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut shapes = Vec::new();
        for _ in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 900.0),
                )),
                ..egui::RawInput::default()
            };
            shapes = ctx
                .run_ui(input, |ui| {
                    let mut cx = Cx {
                        state: &mut state,
                        settings: &mut settings,
                        plugins: None,
                    };
                    super::ui(ui, &reg, &mut cx);
                })
                .cleared()
                .shapes;
        }
        shapes
            .into_iter()
            .filter_map(|c| match c.shape {
                egui::Shape::Text(t) => Some(t),
                _ => None,
            })
            .collect()
    }

    /// Where each box's words start, each found once.
    fn places(width: f32, entries: &[(&str, &str)]) -> Vec<egui::Pos2> {
        let texts = drawn(width);
        entries
            .iter()
            .map(|(_, label)| {
                let found: Vec<_> = texts.iter().filter(|t| t.galley.text() == *label).collect();
                assert_eq!(found.len(), 1, "{width}: {label}");
                found[0].pos
            })
            .collect()
    }

    fn downwards(at: &[egui::Pos2]) -> bool {
        at.windows(2)
            .all(|w| (w[0].x - w[1].x).abs() < 0.5 && w[0].y < w[1].y)
    }

    /// #1077: the "Show ..." boxes together in the second column, and under
    /// the others where there is room for one.
    #[test]
    fn the_show_boxes_are_together() {
        assert!(RIGHT.iter().all(|(_, label)| label.starts_with("Show ")));
        assert!(LEFT.iter().all(|(_, label)| !label.starts_with("Show ")));
        let (left, right) = (places(300.0, LEFT), places(300.0, RIGHT));
        assert!(downwards(&left) && downwards(&right));
        assert!(right[0].x > left[0].x);
        assert!((right[0].y - left[0].y).abs() < 0.5, "side by side");
        let all: Vec<_> = [LEFT, RIGHT].concat();
        assert!(downwards(&places(120.0, &all)));
    }
}

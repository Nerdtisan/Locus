// SPDX-License-Identifier: AGPL-3.0-or-later
//! The sketch palette pane (M5 design §2, #331), laid out as the approved
//! mockup: Linetype Normal | Construction, the active tool's options, then
//! two columns of checkboxes (Sketch grid, Snap, Auto-constrain, Show
//! profiles / points / dimensions / constraints / construction, Stroke
//! width). Every control is a registry toggle, so the palette, the View
//! menu and the navigation bar can't disagree (design §2.4, §7.1).

use crate::actions::{Cx, Registry};
use crate::views::canvas::dialog;

/// The checkboxes, in the mockup's order (read across, two per row), with
/// the palette's own labels.
const CHECKS: &[(&str, &str)] = &[
    ("view.grid", "Sketch grid"),
    ("view.snap_grid", "Snap"),
    ("constrain.auto", "Auto-constrain"),
    ("view.profiles", "Show profiles"),
    ("view.points", "Show points"),
    ("view.dimensions", "Show dimensions"),
    ("view.constraints", "Show constraints"),
    ("view.construction", "Show construction"),
    ("view.stroke_width", "Stroke width"),
    ("view.fills", "Show fills"),
    ("view.snap_curves", "Snap to curves"),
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
    // Two columns as in the mockup. The second's words wrap where they don't
    // fit (#1031); where even that is too tight, one column.
    let room = ui.available_width() - first_column(ui) - GAP;
    let cols = if room < MIN_SECOND { 1 } else { 2 };
    let room = if cols == 1 {
        ui.available_width()
    } else {
        room
    };
    egui::Grid::new("palette-checks")
        .num_columns(cols)
        .spacing([GAP, 2.0])
        .show(ui, |ui| {
            for (i, (id, label)) in CHECKS.iter().enumerate() {
                if let Some(a) = reg.get(id) {
                    let mut on = reg.is_on(a, cx.state, cx.settings);
                    let hover = if a.hint.is_empty() {
                        a.label.to_string()
                    } else {
                        a.hint.to_string()
                    };
                    let mut tick = |ui: &mut egui::Ui| {
                        if crate::theme::checkbox(ui, &mut on, *label)
                            .on_hover_text(&hover)
                            .changed()
                        {
                            reg.run(a, cx);
                        }
                    };
                    if i % cols == 1 || cols == 1 {
                        ui.vertical(|ui| {
                            ui.set_max_width(room);
                            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                            tick(ui);
                        });
                    } else {
                        tick(ui);
                    }
                }
                if i % cols == cols - 1 {
                    ui.end_row();
                }
            }
        });
}

/// The width the first column's widest tick box takes.
fn first_column(ui: &egui::Ui) -> f32 {
    let widest = CHECKS
        .iter()
        .step_by(2)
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
        for id in CHECKS.iter().map(|(id, _)| *id).chain([LINETYPE]) {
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
        let reg = Registry::default();
        let mut wrong = Vec::new();
        for width in [300.0, 260.0, 240.0, 232.0, 200.0, 150.0, 120.0] {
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
            let texts: Vec<_> = shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Text(t) => Some(t),
                    _ => None,
                })
                .collect();
            for (_, label) in CHECKS {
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
}

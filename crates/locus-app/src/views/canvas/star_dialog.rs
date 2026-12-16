// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Star command dialog (#624): while the Star tool runs, the canvas's
//! top-right corner shows the presets, the point count, the inner radius as
//! a share of the outer one, and the two roundings.

use super::dialog::{Header, close_footer, command_dialog, row};
use crate::star::{Options, POINTS, PRESETS};
use crate::state::AppState;
use crate::tools::Tool;

impl AppState {
    pub(crate) fn star_dialog(&mut self, ui: &egui::Ui, rect: egui::Rect) {
        if self.tool() != Tool::Star {
            return;
        }
        let Some(before) = self.tools.host.tool().star() else {
            return;
        };
        let mut now = before;
        let mut close = false;
        command_dialog(
            ui,
            rect,
            Header::new("sketch.star", "Star"),
            |_| {},
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (name, preset) in PRESETS {
                        if ui.selectable_label(now == preset, name).clicked() {
                            now = preset;
                        }
                    }
                });
                row(ui, "Points", |ui| {
                    ui.add(egui::DragValue::new(&mut now.points).range(POINTS))
                        .on_hover_text("Also typed while drawing: Tab to the Points field");
                });
                let mut percent = now.ratio * 100.0;
                row(ui, "Inner", |ui| {
                    let edited = ui
                        .add(
                            egui::DragValue::new(&mut percent)
                                .range(1.0..=99.0)
                                .suffix(" %")
                                .max_decimals(1),
                        )
                        .on_hover_text(
                            "The inner radius as a share of the outer one. \
                             For a radius in mm, Tab to the Inner field while drawing",
                        )
                        .changed();
                    if edited {
                        now.ratio = percent / 100.0;
                    }
                });
                let round = |ui: &mut egui::Ui, label: &str, mm: &mut f64| {
                    row(ui, label, |ui| {
                        ui.add(
                            egui::DragValue::new(mm)
                                .range(0.0..=1000.0)
                                .speed(0.1)
                                .suffix(" mm")
                                .max_decimals(2),
                        )
                        .on_hover_text("0 is sharp");
                    });
                };
                round(ui, "Round points", &mut now.round_points);
                round(ui, "Round inner", &mut now.round_inner);
                ui.weak("Click the centre, then the tip of a point.");
                close = close_footer(ui);
            },
        );
        if now != before {
            let now: Options = now.clamped();
            self.tools.host.tool_mut().set_star_options(now);
        }
        if close {
            self.set_tool(Tool::Select);
        }
    }
}

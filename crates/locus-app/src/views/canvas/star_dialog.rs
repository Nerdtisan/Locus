// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Star command dialog (#624): while the Star tool runs, the canvas's
//! top-right corner shows the presets, the point count, the inner radius as
//! a share of the outer one, and the two roundings.

use super::dialog::{Header, close_footer, command_dialog, row};
use crate::star::{Options, POINTS, PRESETS};
use crate::state::AppState;
use crate::tools::Tool;

/// The preset buttons. All on one row: one that wraps to a second row is
/// easily missed (#624), so the labels stay short enough for the dialog.
fn presets(ui: &mut egui::Ui, now: &mut Options) -> Vec<egui::Rect> {
    ui.horizontal_wrapped(|ui| {
        PRESETS
            .iter()
            .map(|&(name, preset)| {
                let r = ui.selectable_label(*now == preset, name);
                if r.clicked() {
                    *now = preset;
                }
                r.rect
            })
            .collect()
    })
    .inner
}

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
                presets(ui, &mut now);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_presets_fit_on_one_row() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut rects = Vec::new();
        // The first frame only measures the dialog.
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 800.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let rect = ui.max_rect();
                let header = Header::new("sketch.star", "Star");
                rects = command_dialog(
                    ui,
                    rect,
                    header,
                    |_| {},
                    |ui| presets(ui, &mut Options::default()),
                );
            });
            out.textures_delta.clear();
        }
        assert_eq!(rects.len(), PRESETS.len());
        for (r, (name, _)) in rects.iter().zip(PRESETS) {
            assert_eq!(r.top(), rects[0].top(), "{name} wrapped: {rects:?}");
        }
    }
}

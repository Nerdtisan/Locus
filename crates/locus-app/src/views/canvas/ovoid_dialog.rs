// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Ovoid command dialog (#648): how round the small end is, and which
//! end that is.

use super::dialog::{Header, close_footer, command_dialog, row};
use crate::oval::{Kind, SMALL};
use crate::state::AppState;
use crate::tools::Tool;

impl AppState {
    pub(crate) fn ovoid_dialog(&mut self, ui: &egui::Ui, rect: egui::Rect) {
        let tool = self.tool();
        if !matches!(tool.oval(), Some((Kind::Ovoid, _))) {
            return;
        }
        let Some(before) = self.tools.host.tool().ovoid() else {
            return;
        };
        let mut now = before;
        let icon = match tool {
            Tool::OvoidBox => "sketch.ovoid_2pt",
            Tool::OvoidEnds => "sketch.ovoid_3pt",
            _ => "sketch.ovoid",
        };
        let mut close = false;
        command_dialog(
            ui,
            rect,
            Header::new(icon, "Ovoid"),
            |_| {},
            |ui| {
                let mut percent = now.small * 100.0;
                row(ui, "Small end", |ui| {
                    let edited = ui
                        .add(
                            egui::DragValue::new(&mut percent)
                                .range(SMALL.start() * 100.0..=SMALL.end() * 100.0)
                                .suffix(" %")
                                .max_decimals(0),
                        )
                        .on_hover_text("The small end's size as a share of the big end's")
                        .changed();
                    if edited {
                        now.small = percent / 100.0;
                    }
                });
                row(ui, "Flip", |ui| {
                    crate::theme::checkbox(ui, &mut now.flip, "")
                        .on_hover_text("Put the small end at the other end");
                });
                close = close_footer(ui);
            },
        );
        if now != before {
            self.tools.host.tool_mut().set_ovoid_options(now);
        }
        if close {
            self.set_tool(Tool::Select);
        }
    }
}

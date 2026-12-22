// SPDX-License-Identifier: AGPL-3.0-or-later
//! The active tool's options in the tool strip: polygon sides. Move, Rotate,
//! Scale, Fillet, Chamfer, Offset, Pattern, Mirror and Text have their own
//! command dialog on the canvas (design §6.5–6.9).

use crate::state::AppState;

impl AppState {
    /// The active tool's options, after the tool strip's buttons. The Paint
    /// brush's own options live in the Inspector (m6-design §5); `paint_here`
    /// brings them in too, for when the Inspector isn't on show.
    pub fn tool_options_ui(&mut self, ui: &mut egui::Ui, paint_here: bool) {
        if paint_here && self.tool() == crate::tools::Tool::Paint {
            self.paint_options_ui(ui);
        }
        self.tools.host.tool_mut().dialog(ui);
    }
}

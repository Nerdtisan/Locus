// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Preferences window (#565): the app's own settings in one place, never
//! the document's. It is a real OS window like the other dialogs (#285), and
//! everything in it stays reachable where it was before too. Settings are
//! stored and loaded leniently as they always were ([`Settings`]).

use crate::settings::{BlendRenderer, Settings, Theme, Units};
use egui::Ui;

/// What the window asks the app to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    Mcp,
    Profiles,
    /// Export library…, Import library… and Undo import (#571).
    ExportLibrary,
    ImportLibrary,
    UndoImport,
}

/// The window.
#[derive(Debug, Default)]
pub struct Preferences {
    open: bool,
}

impl Preferences {
    pub fn open(&mut self) {
        self.open = true;
    }

    /// Draw it while it is open. `can_undo`: an import can still be undone.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        settings: &mut Settings,
        can_undo: bool,
    ) -> Option<Ask> {
        if !self.open {
            return None;
        }
        let mut open = self.open;
        let mut ask = None;
        crate::dialog::Dialog::new("Preferences")
            .open(&mut open)
            .default_size([460.0, 520.0])
            .min_size([340.0, 260.0])
            .collapsible(false)
            .resizable(true)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| ask = contents(ui, settings, can_undo));
            });
        self.open = open;
        ask
    }
}

fn section(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui)) {
    egui::CollapsingHeader::new(egui::RichText::new(title).strong())
        .id_salt(("preferences", title))
        .default_open(true)
        .show(ui, add);
}

fn contents(ui: &mut Ui, settings: &mut Settings, can_undo: bool) -> Option<Ask> {
    use crate::views::canvas::dialog::{row, segmented};
    let mut ask = None;
    section(ui, "General", |ui| {
        row(ui, "Units", |ui| {
            let choices = Units::ALL.map(|u| (u, u.label()));
            if let Some(u) = segmented(ui, settings.units, &choices) {
                settings.units = u;
            }
        });
        row(ui, "Theme", |ui| {
            let choices = Theme::ALL.map(|t| (t, t.label()));
            if let Some(t) = segmented(ui, settings.theme, &choices) {
                settings.theme = t;
                // The main window's, and so every window's.
                ui.ctx().set_theme(t.preference());
            }
        });
    });
    section(ui, "Drawing", |ui| {
        crate::theme::checkbox(
            ui,
            &mut settings.auto_constrain,
            "Add constraints while drawing",
        )
        .on_hover_text("Coincident, horizontal, vertical and so on, as you draw");
        crate::theme::checkbox(ui, &mut settings.display.snap_grid, "Snap to grid");
        crate::theme::checkbox(ui, &mut settings.display.snap_geometry, "Snap to geometry");
        crate::theme::checkbox(ui, &mut settings.display.snap_curves, "Snap to curves")
            .on_hover_text("With Snap to geometry: lines and curves snap too, not only points");
        // #662: off by default, so nothing changes unless the user asks.
        let d = &mut settings.drawing;
        crate::theme::checkbox(ui, &mut d.close_near_start, "Close shapes near the start")
            .on_hover_text(concat!(
                "With the Line or Bézier Pen, a click this close to the first point closes ",
                "the shape on it, even where the grid or a curve is nearer",
            ));
        ui.add_enabled_ui(d.close_near_start, |ui| {
            row(ui, "Close distance", |ui| {
                ui.add(
                    egui::DragValue::new(&mut d.close_pt)
                        .range(crate::settings::Drawing::CLOSE_PT)
                        .speed(0.5)
                        .max_decimals(0)
                        .suffix(" pt"),
                )
                .on_hover_text("How near the first point a click must be, on screen");
            });
        });
    });
    section(ui, "Geometry", |ui| {
        row(ui, "Expand tolerance", |ui| {
            use locus_doc::expand::{MAX_EXPAND_TOL, MIN_EXPAND_TOL};
            ui.add(
                egui::DragValue::new(&mut settings.expand_tol)
                    .range(MIN_EXPAND_TOL..=MAX_EXPAND_TOL)
                    .speed(0.001)
                    .suffix(" mm"),
            )
            .on_hover_text("How closely Expand to geometry follows curved strokes")
        });
    });
    section(ui, "Layer blending", |ui| {
        ui.label("How blend modes and layer opacity are drawn on the canvas:");
        for r in BlendRenderer::ALL {
            let why = r.unavailable();
            let resp = ui
                .add_enabled(
                    why.is_none(),
                    egui::RadioButton::new(settings.blending() == r, r.label()),
                )
                .on_hover_text(r.hint());
            if let Some(why) = why {
                resp.on_disabled_hover_text(why);
                ui.indent("why", |ui| ui.weak(why));
            } else if resp.clicked() {
                settings.blend_renderer = r;
            }
        }
        ui.weak("Export and machine output are the same either way.");
    });
    section(ui, "Library", |ui| {
        ui.label(
            "Your gradients and brushes, in one file you can back up, share or take to              another computer.",
        );
        ui.horizontal(|ui| {
            if ui.button("Export library…").clicked() {
                ask = Some(Ask::ExportLibrary);
            }
            if ui
                .button("Import library…")
                .on_hover_text("Add from a .locuslib or .locusbrush file. Nothing is replaced unless you choose to")
                .clicked()
            {
                ask = Some(Ask::ImportLibrary);
            }
        });
        if can_undo {
            if ui
                .button("Undo import")
                .on_hover_text("Restores the whole library to how it was just before the import")
                .clicked()
            {
                ask = Some(Ask::UndoImport);
            }
            ui.weak(
                "Puts the whole library back as it was just before the import: every                  gradient and brush, not only the imported ones.",
            );
        }
    });
    section(ui, "Machines and automation", |ui| {
        ui.horizontal(|ui| {
            if ui.button("Machine profiles…").clicked() {
                ask = Some(Ask::Profiles);
            }
            let mcp = ui.add_enabled(
                !cfg!(target_arch = "wasm32"),
                egui::Button::new("MCP server…"),
            );
            if mcp
                .on_disabled_hover_text("The MCP server runs in the desktop app only")
                .clicked()
            {
                ask = Some(Ask::Mcp);
            }
        });
    });
    ask
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// #565: it opens, draws every section, and the renderer that isn't
    /// there is disabled.
    #[test]
    fn the_window_opens_and_greys_out_gpu() {
        use egui::accesskit::Role;
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut p = Preferences::default();
        let mut s = Settings::default();
        let frame = |p: &mut Preferences, s: &mut Settings| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 900.0),
                )),
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                let ctx = ui.ctx().clone();
                p.show(&ctx, s, true);
            })
        };
        let _ = frame(&mut p, &mut s);
        let id = egui::Id::new(("locus-dialog", "Preferences"));
        assert!(ctx.memory(|m| m.area_rect(id)).is_none(), "closed");
        p.open();
        let _ = frame(&mut p, &mut s);
        let out = frame(&mut p, &mut s);
        let tree = out.platform_output.accesskit_update.unwrap();
        let radio = |label: &str| {
            tree.nodes
                .iter()
                .find(|(_, n)| {
                    n.role() == Role::RadioButton && n.label().is_some_and(|l| l == label)
                })
                .map(|(_, n)| n.is_disabled())
        };
        assert_eq!(radio("Raster preview"), Some(false));
        assert_eq!(radio("GPU blending"), Some(true));
    }
}

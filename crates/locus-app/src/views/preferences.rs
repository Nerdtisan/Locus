// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Preferences window (#565): the app's own settings in one place, never
//! the document's. It is a real OS window like the other dialogs (#285), and
//! everything in it stays reachable where it was before too. Settings are
//! stored and loaded leniently as they always were ([`Settings`]).

use crate::settings::{BlendRenderer, Contrast, ReduceMotion, Settings, Theme, Units};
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
    /// The library's folder (#571), desktop only.
    #[cfg(not(target_arch = "wasm32"))]
    ShowLibrary,
    #[cfg(not(target_arch = "wasm32"))]
    ChangeLibraryFolder,
    #[cfg(not(target_arch = "wasm32"))]
    OwnLibraryFolder,
    #[cfg(not(target_arch = "wasm32"))]
    RetryLibrary,
}

/// The library's place and state, for the Library section.
#[derive(Debug, Default)]
pub struct LibraryInfo {
    /// An import can still be undone.
    pub can_undo: bool,
    /// Where the file is.
    #[cfg(not(target_arch = "wasm32"))]
    pub place: Option<crate::library_folder::Place>,
}

/// The window.
#[derive(Debug, Default)]
pub struct Preferences {
    open: bool,
    /// The user just asked for it: bring it to the front (#712).
    front: bool,
}

impl Preferences {
    pub fn open(&mut self) {
        self.open = true;
        self.front = true;
    }

    #[cfg(test)]
    pub(crate) fn close_window(&mut self) {
        self.open = false;
    }

    /// Draw it while it is open.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        settings: &mut Settings,
        library: &LibraryInfo,
    ) -> Option<Ask> {
        if !self.open {
            return None;
        }
        let mut open = self.open;
        let mut ask = None;
        let mut esc = false;
        crate::dialog::Dialog::new("Preferences")
            .front(std::mem::take(&mut self.front))
            .open(&mut open)
            .default_size([460.0, 520.0])
            .min_size([340.0, 260.0])
            .collapsible(false)
            .resizable(true)
            .show(ctx, |ui| {
                // Changes apply as they are made, so only Esc: it closes.
                let kind = crate::dialog::Confirm::Primary;
                esc = crate::dialog::keys(ui, kind, false).is_some();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        crate::theme::follow_focus_in(ui, |ui| {
                            ask = contents(ui, settings, library)
                        })
                    });
            });
        self.open = open && !esc;
        ask
    }
}

fn section(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui)) {
    egui::CollapsingHeader::new(egui::RichText::new(title).strong())
        .id_salt(("preferences", title))
        .default_open(true)
        .show(ui, add);
}

fn contents(ui: &mut Ui, settings: &mut Settings, library: &LibraryInfo) -> Option<Ask> {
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
        row(ui, "Contrast", |ui| {
            let choices = Contrast::CHOICES
                .iter()
                .map(|c| (*c, c.label()))
                .collect::<Vec<_>>();
            if let Some(c) = segmented(ui, settings.contrast.offered(), &choices) {
                settings.contrast = c;
                crate::theme::set_high_contrast(
                    ui.ctx(),
                    c.high(crate::theme::system_wants_contrast()),
                );
            }
        });
        row(ui, "Reduce motion", |ui| {
            let choices = ReduceMotion::CHOICES
                .iter()
                .map(|m| (*m, m.label()))
                .collect::<Vec<_>>();
            if let Some(m) = segmented(ui, settings.reduce_motion.offered(), &choices) {
                settings.reduce_motion = m;
                crate::theme::set_reduced_motion(
                    ui.ctx(),
                    m.reduced(crate::theme::system_reduces_motion()),
                );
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
                let r = ui
                    .add(
                        egui::DragValue::new(&mut d.close_pt)
                            .range(crate::settings::Drawing::CLOSE_PT)
                            .speed(0.5)
                            .max_decimals(0)
                            .suffix(" pt"),
                    )
                    .on_hover_text("How near the first point a click must be, on screen");
                crate::theme::named(r, "Close distance");
            });
        });
    });
    section(ui, "Geometry", |ui| {
        row(ui, "Expand tolerance", |ui| {
            use locus_doc::expand::{MAX_EXPAND_TOL, MIN_EXPAND_TOL};
            let range = MIN_EXPAND_TOL..=MAX_EXPAND_TOL;
            let units = settings.units;
            let r = crate::theme::length(ui, &mut settings.expand_tol, units, range, 0.001)
                .on_hover_text("How closely Expand to geometry follows curved strokes");
            crate::theme::named(r, "Expand tolerance")
        });
    });
    section(ui, "Layer blending", |ui| {
        ui.label("How blend modes and layer opacity are drawn on the canvas:");
        for r in BlendRenderer::ALL {
            let why = settings.unavailable(r);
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
            "Your gradients, brushes, machine profiles and toolbar pins, in one file you can back up, share or take to another computer.",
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
        if library.can_undo {
            if ui
                .button("Undo import")
                .on_hover_text("Restores the whole library to how it was just before the import")
                .clicked()
            {
                ask = Some(Ask::UndoImport);
            }
            ui.weak(
                "Puts the whole library back as it was just before the import: every gradient, brush, machine profile and toolbar pin, not only the imported ones.",
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(place) = &library.place {
            ui.add_space(4.0);
            ask = place_ui(ui, place).or(ask);
        }
        #[cfg(target_arch = "wasm32")]
        ui.weak("Kept in this browser. Export it to have a copy of your own.");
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

/// Where the library file is, and the choice of folder (ADR 0020 §4).
#[cfg(not(target_arch = "wasm32"))]
fn place_ui(ui: &mut Ui, place: &crate::library_folder::Place) -> Option<Ask> {
    use crate::library_folder::Link;
    let mut ask = None;
    ui.label("Kept in:");
    ui.add(egui::Label::new(egui::RichText::new(&place.path).weak()).wrap());
    let mut away = false;
    match &place.chosen {
        Some(Link::Away(why)) => {
            away = true;
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!("This folder can't be used now: {why}. Locus uses its own copy, and your changes go to the folder when it is back."),
            );
            if ui.button("Try again").clicked() {
                ask = Some(Ask::RetryLibrary);
            }
        }
        Some(Link::Checking) => {
            ui.weak("Looking at the folder…");
        }
        Some(Link::Online) | None => {}
    }
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(!away, egui::Button::new("Show in folder"))
            .clicked()
        {
            ask = Some(Ask::ShowLibrary);
        }
        if ui
            .button("Change folder…")
            .on_hover_text(
                "Keep the library in a cloud or network folder, to share it between your computers",
            )
            .clicked()
        {
            ask = Some(Ask::ChangeLibraryFolder);
        }
        if place.chosen.is_some()
            && ui
                .button("Use Locus's own folder")
                .on_hover_text(
                    "Keeps your library as it is now. The file in the other folder is left there",
                )
                .clicked()
        {
            ask = Some(Ask::OwnLibraryFolder);
        }
    });
    ask
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;

    /// #565: it opens, draws every section, and the renderer that isn't
    /// there is disabled.
    #[test]
    fn the_window_opens_and_greys_out_gpu() {
        use egui::accesskit::Role;
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut p = Preferences::default();
        let mut s = Settings::default();
        let info = LibraryInfo {
            can_undo: true,
            place: Some(crate::library_folder::Place {
                path: "library.locuslib".to_owned(),
                chosen: None,
            }),
        };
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
                p.show(&ctx, s, &info);
            })
            .cleared()
        };
        let _ = frame(&mut p, &mut s);
        let id = egui::Id::unique(("locus-dialog", "Preferences"));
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

    /// #517: at its smallest the window cuts nothing off.
    #[test]
    fn preferences_fit_their_minimum_width() {
        let ctx = egui::Context::default();
        let mut settings = Settings::default();
        let library = LibraryInfo::default();
        // The minimum width, less the window's margins.
        let width = 324.0;
        let mut frame = || {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 2000.0),
                )),
                ..egui::RawInput::default()
            };
            ctx.run_ui(input, |ui| {
                contents(ui, &mut settings, &library);
            })
            .cleared()
        };
        let _ = frame();
        let over: Vec<String> = frame()
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.visual_bounding_rect().right() > width => {
                    Some(t.galley.text().to_owned())
                }
                _ => None,
            })
            .collect();
        assert!(over.is_empty(), "{over:?}");
    }
}

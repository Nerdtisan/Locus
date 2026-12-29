// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Constraints pane: every constraint, conflicting ones in red, with
//! driven toggles and removal (#72).

use crate::constrain;
use crate::render::Palette;
use crate::settings::Settings;
use crate::state::AppState;
use locus_doc::{Command, Edge, EntityId};

impl AppState {
    /// The constraints panel: every constraint, conflicting ones in red,
    /// with driven toggles and removal (#72).
    pub fn constraints_ui(&mut self, ui: &mut egui::Ui, settings: &Settings) {
        let (flagged, _) = self.flagged();
        let doc = self.doc.sketcher.document();
        if doc.constraints().is_empty() {
            ui.weak("No constraints yet.");
            return;
        }
        let red = Palette::themed(ui.ctx(), ui.visuals().dark_mode).conflict;
        let mut select: Option<Vec<EntityId>> = None;
        let mut action: Option<Command> = None;
        // No scroll area of its own: the pane or the Browser around it
        // scrolls, and one inside them left a box one row high (#888).
        crate::theme::follow_focus_in(ui, |ui| {
            for (&id, c) in doc.constraints() {
                let show = |ui: &mut egui::Ui| {
                    let text = constrain::describe(doc, c, settings.units);
                    let text = if flagged.contains(&id) {
                        egui::RichText::new(text).color(red)
                    } else {
                        egui::RichText::new(text)
                    };
                    let row = egui::Button::selectable(false, text).wrap();
                    let said = if c.dimension().is_some() {
                        ui.add(row)
                    } else {
                        // #1031: room is kept for the button beside them.
                        let button = egui::WidgetText::from("✕")
                            .into_galley(ui, None, f32::INFINITY, egui::TextStyle::Button)
                            .size()
                            .x
                            + 2.0 * ui.spacing().button_padding.x;
                        let room = ui.available_width() - button - ui.spacing().item_spacing.x;
                        ui.scope(|ui| {
                            ui.set_max_width(room);
                            ui.add(row)
                        })
                        .inner
                    };
                    if said.clicked() {
                        select = Some(c.references());
                    }
                    if let Some(d) = c.dimension() {
                        if c.has_stroke_edge(doc) {
                            let mut edge = d.edge;
                            crate::theme::pick_one(
                                crate::theme::FitsWindow::fits(
                                    egui::ComboBox::from_id_salt(("dim-edge", id)),
                                    ui,
                                )
                                .selected_text(edge.name())
                                .width(96.0),
                                ui,
                                |ui| {
                                    for e in Edge::ALL {
                                        ui.selectable_value(&mut edge, e, e.name());
                                    }
                                },
                            )
                            .response
                            .on_hover_text(
                                "Measure to the centreline or to the edge of the pen line / cut",
                            );
                            if edge != d.edge {
                                action = Some(Command::SetDimensionEdge { id, edge });
                            }
                        }
                        let mut driven = d.driven;
                        if crate::theme::checkbox(ui, &mut driven, "driven")
                            .on_hover_text("Measured instead of enforced")
                            .changed()
                        {
                            action = Some(Command::SetDriven { id, driven });
                        }
                    }
                    if ui.small_button("✕").on_hover_text("Remove").clicked() {
                        action = Some(Command::RemoveConstraint { id });
                    }
                };
                // #888: a dimension's words wrap, and its controls go below
                // them where the pane is too narrow for one line.
                if c.dimension().is_some() {
                    crate::theme::whole_controls(ui, show);
                } else {
                    ui.horizontal(show);
                }
            }
        });
        if let Some(ids) = select {
            self.selection.items.set_all(ids);
        }
        if let Some(cmd) = action {
            self.apply_reporting(&cmd);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::testutil::Cleared as _;
    use locus_doc::{Constraint, Geom};
    use locus_geom::Vec2;

    /// A point joined to another: its row's words are long.
    fn joined() -> AppState {
        let mut state = AppState::default();
        state.load(locus_doc::Document::new());
        let layer = state.active_layer();
        let mut point = |x: f64| {
            let made = state
                .doc
                .sketcher
                .apply(&Command::AddEntity {
                    layer,
                    construction: false,
                    geom: Geom::Point {
                        pos: Vec2::new(x, 0.0),
                    },
                    style: locus_doc::Style::default(),
                })
                .unwrap();
            made.entities[0]
        };
        let (a, b) = (point(0.0), point(10.0));
        state
            .doc
            .sketcher
            .apply(&Command::AddConstraint {
                constraint: Constraint::Coincident { a, b },
            })
            .unwrap();
        state
    }

    /// #1031: the remove button stays beside its words, which wrap where the
    /// pane is narrow.
    #[test]
    fn the_remove_button_stays_beside_long_words() {
        let mut wrong = Vec::new();
        for width in [300.0, 235.0, 180.0, 150.0, 110.0] {
            let mut state = joined();
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            let mut shapes = Vec::new();
            for _ in 0..4 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 400.0),
                    )),
                    ..egui::RawInput::default()
                };
                shapes = ctx
                    .run_ui(input, |ui| state.constraints_ui(ui, &Settings::default()))
                    .cleared()
                    .shapes;
            }
            let find = |want: &dyn Fn(&str) -> bool| {
                shapes.iter().find_map(|c| match &c.shape {
                    egui::Shape::Text(t) if want(t.galley.text()) => {
                        Some((t.galley.rect.translate(t.pos.to_vec2()), t.galley.elided))
                    }
                    _ => None,
                })
            };
            let (words, cut) = find(&|t| t.starts_with("coincident")).unwrap();
            let (x, _) = find(&|t| t == "✕").unwrap();
            if cut || words.right() > width + 0.5 || x.right() > width + 0.5 {
                wrong.push(format!(
                    "{width}: words {words:?} (cut {cut}), button {x:?}"
                ));
            }
            if x.left() < words.right() || x.top() > words.bottom() || x.bottom() < words.top() {
                wrong.push(format!("{width}: button {x:?} is not beside {words:?}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}

// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Inspector pane (M5 design §2.1, #331): document and current style
//! when nothing is selected; header, layer, construction, geometry, style
//! and constraints for curves; the editor, layer and style for text.

use crate::settings::{Settings, Units};
use crate::state::AppState;
use crate::theme::LengthField as _;
use crate::views::text_ui::{self, TextSettings};
use locus_doc::{Command, Constraint, Document, EntityId, Geom};
use locus_geom::Vec2;

/// A section heading in the mockup's style (`.sec h4`): small capitals,
/// muted, with an optional control at the right end.
pub(crate) fn section(ui: &mut egui::Ui, title: &str, right: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(title.to_uppercase())
                .size(10.5)
                .strong()
                .color(ui.visuals().weak_text_color()),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), right);
    });
}

/// A small coloured badge (`.badge`): FREE, CONSTRUCTION, RE-EDITABLE…
fn badge(ui: &mut egui::Ui, text: &str, colour: egui::Color32) {
    egui::Frame::new()
        .fill(colour.gamma_multiply(0.18))
        .corner_radius(3.0)
        .inner_margin(egui::Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(10.0).strong().color(colour));
        });
}

/// A layer's colour swatch (`.sw`).
fn swatch(ui: &mut egui::Ui, rgb: [u8; 3]) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
    ui.painter()
        .rect_filled(r, 2.0, egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
}

/// The sketch's solve state as a pill (`.pill`), in the status colour:
/// shared by the Inspector and the status bar (SPEC §5 Solver UX).
pub(crate) fn solve_pill(ui: &mut egui::Ui, state: &AppState) {
    let st = state.doc.sketcher.state();
    let v = ui.visuals();
    let (text, colour) = match st.status {
        locus_doc::Status::FullyConstrained => (
            "Fully constrained".to_owned(),
            egui::Color32::from_rgb(47, 138, 76),
        ),
        locus_doc::Status::UnderConstrained => (
            format!("Under-constrained · {} DOF", st.dof),
            v.hyperlink_color,
        ),
        _ => (state.solve_summary(), v.error_fg_color),
    };
    egui::Frame::new()
        .fill(colour.gamma_multiply(0.16))
        .corner_radius(10.0)
        .inner_margin(egui::Margin::symmetric(8, 1))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(11.0).strong().color(colour));
        });
}

/// How closely Expand to geometry follows curved strokes.
fn expand_tolerance(ui: &mut egui::Ui, settings: &mut Settings) {
    use locus_doc::expand::{MAX_EXPAND_TOL, MIN_EXPAND_TOL};
    let r = ui.add(
        egui::DragValue::new(&mut settings.expand_tol).update_while_editing(false)
            .range(MIN_EXPAND_TOL..=MAX_EXPAND_TOL)
            .speed(0.001)
            .length(crate::theme::units(ui)),
    )
    .on_hover_text(
        "How closely Expand to geometry follows curved strokes. Smaller is more exact, with more nodes to edit. Export always uses 0.001 mm.",
    );
    crate::theme::named(r, "Expand tolerance");
}

/// The Filled strokes choices (#578): label and hint, shared by the layer's
/// Inspector and the Machine preview pane.
pub(crate) const PLOT_FILLS: [(locus_doc::PlotFill, &str, &str); 3] = [
    (
        locus_doc::PlotFill::OutlineHatch,
        "Outline + hatch",
        "A pen plotter draws a wide stroke's outline, then lines that fill it",
    ),
    (
        locus_doc::PlotFill::Outline,
        "Outline",
        "A pen plotter draws a wide stroke's outline only",
    ),
    (
        locus_doc::PlotFill::Centreline,
        "Centreline",
        "A pen plotter draws once along the path, whatever its width",
    ),
];

impl AppState {
    /// How a plotter draws `layer`'s wide strokes (#578): one undo step.
    pub(crate) fn set_plot_fill(&mut self, layer: locus_doc::LayerId, v: locus_doc::PlotFill) {
        self.apply_reporting(&Command::SetLayerProps {
            id: layer,
            props: locus_doc::LayerProps {
                plot_fill: Some(v),
                ..locus_doc::LayerProps::default()
            },
        });
    }

    /// The Inspector (M5 design §2.1, #331): changes with the selection.
    /// Nothing selected: Document and the current Style. Curves: a header
    /// with type, count and state, Layer, Construction, Geometry, Style and
    /// the constraints on them. Text: its editor, Layer and Style.
    pub fn properties_ui(&mut self, ui: &mut egui::Ui, settings: &mut Settings) {
        let selected_text = self
            .selection
            .items
            .iter()
            .next()
            .filter(|_| self.selection.items.len() == 1)
            .and_then(|id| {
                let (t, anchor, dir) = self.doc.sketcher.document().text(id)?;
                Some((id, anchor, dir, t.clone()))
            });
        let regions = !self.selection.regions.selected.is_empty();
        // The brush in use keeps its settings on screen (#918): where no
        // Style section will carry them, they come first.
        let style_follows = selected_text.is_some()
            || (!regions
                && (!self.selection.items.is_empty() || self.view.browser_layer.is_none()));
        if !style_follows && self.tool() == crate::tools::Tool::Paint {
            ui.horizontal_wrapped(|ui| self.paint_options_ui(ui));
            ui.separator();
        }
        if let Some(s) = self.region_summary() {
            ui.label(s);
        }
        if self.selection.items.is_empty() {
            if let Some(layer) = self.view.browser_layer.filter(|_| !regions) {
                // A layer picked in the Browser (design §2.1, #326).
                self.layer_section(ui, layer);
            } else if !regions {
                self.document_section(ui, settings);
                ui.separator();
                self.style_ui(ui, &mut settings.brush_edit_all, &mut settings.library);
            } else {
                // Regions alone (#370): their fill, and a boolean result's
                // outline (#602).
                ui.separator();
                self.region_style_ui(ui, settings);
                self.result_style_ui(ui, &mut settings.library);
            }
            self.tools.text_edit = None;
            return;
        }
        if let Some((id, anchor, dir, text)) = selected_text {
            let shown: String = text.content.chars().take(24).collect();
            section(ui, &format!("Text · \u{201c}{shown}\u{201d}"), |ui| {
                badge(ui, "RE-EDITABLE", ui.visuals().hyperlink_color);
            });
            if self.tools.text_dialog == Some(id) {
                ui.weak("Editing in the Text dialog on the canvas.");
            } else {
                self.edit_text(ui, id, anchor, dir, &text, false);
                if ui
                    .button("Edit in dialog")
                    .on_hover_text("Or double-click the text on the canvas")
                    .clicked()
                {
                    self.open_text_dialog(id, true);
                }
            }
            if text.create_regions
                && let Some(why) = locus_doc::text_regions::problem(&text)
            {
                ui.colored_label(ui.visuals().warn_fg_color, why);
            }
            self.text_path_rows(ui, id, &text);
            self.layer_row(ui);
            // Text switches between normal and construction too (#363).
            self.construction_row(ui);
            ui.separator();
            self.style_ui(ui, &mut settings.brush_edit_all, &mut settings.library);
            self.expand_row(ui, settings);
            return;
        }
        self.tools.text_edit = None;
        self.selection_header(ui);
        self.layer_row(ui);
        self.construction_row(ui);
        ui.separator();
        section(ui, "Geometry", |_| {});
        self.geometry_rows(ui, settings.units);
        if !regions {
            ui.separator();
            self.style_ui(ui, &mut settings.brush_edit_all, &mut settings.library);
            self.expand_row(ui, settings);
        }
        ui.separator();
        self.constraints_section(ui, settings.units);
    }

    /// The Construction checkbox (X): one command per click (design §2.1,
    /// §6.10; #289).
    fn construction_row(&mut self, ui: &mut egui::Ui) {
        if let (Some(cmd), Some((all, mixed))) =
            (self.construction_toggle(), self.construction_state())
        {
            // Normal/Construction (design §2.1, §6.10; #289): one command per
            // click. The box reads the same entities the click changes, recipe
            // outputs included (#471): it used to skip those, read nothing,
            // and show an empty selection as all-construction.
            let mut on = all;
            let toggled = crate::views::canvas::dialog::row(ui, "Construction", |ui| {
                ui.add(crate::theme::Checkbox::new(&mut on, "X").mixed(mixed))
                    .on_hover_text("Drawn dashed, takes constraints, never exported (X)")
                    .changed()
            });
            if toggled {
                self.apply_reporting(&cmd);
            }
        }
    }

    /// Text on a path (#392): its side, direction and offset, and Detach.
    /// Each change is one command.
    fn text_path_rows(&mut self, ui: &mut egui::Ui, id: EntityId, text: &locus_doc::TextData) {
        use crate::views::canvas::dialog::{row, segmented};
        use locus_doc::path_text::PathSide;
        let Some(p) = text.path.as_deref() else {
            return;
        };
        let mut next = (p.side, p.flip, p.offset);
        row(ui, "On path", |ui| {
            ui.label(crate::views::canvas::dialog::count(
                p.curves.len(),
                "curve",
                "curves",
            ))
        });
        if let Some(why) = crate::views::canvas::too_long(self.doc.sketcher.document(), id) {
            ui.colored_label(ui.visuals().warn_fg_color, why);
        }
        row(ui, "Side", |ui| {
            if let Some(s) = segmented(
                ui,
                p.side,
                &[(PathSide::Above, "Above"), (PathSide::Below, "Below")],
            ) {
                next.0 = s;
            }
        });
        row(ui, "", |ui| {
            crate::theme::checkbox(ui, &mut next.1, "Flip direction")
        });
        let mut offset = p.offset;
        let r = row(ui, "Offset", |ui| {
            ui.add(
                egui::DragValue::new(&mut offset)
                    .update_while_editing(false)
                    .speed(0.1)
                    .length(crate::theme::units(ui)),
            )
            .on_hover_text("How far along the path; or drag the text on the canvas")
        });
        if r.drag_stopped() || (r.changed() && !r.dragged()) {
            next.2 = offset;
        }
        if next != (p.side, p.flip, p.offset) {
            let (side, flip, offset) = next;
            match self.text_path_command(id, "Change text on path", |t| {
                if let Some(p) = t.path.as_mut() {
                    p.side = side;
                    p.flip = flip;
                    p.offset = offset;
                }
            }) {
                Ok(cmd) => {
                    self.apply_reporting(&cmd);
                }
                Err(why) => self.doc.notice = Some(why),
            }
        }
        if ui
            .button("Detach from path")
            .on_hover_text("Back to straight text at its anchor")
            .clicked()
        {
            self.detach_text(id);
        }
    }

    /// A Draw layer's blend mode and opacity (#459, design §8). Each change
    /// is one command.
    fn layer_blend_rows(
        &mut self,
        ui: &mut egui::Ui,
        id: locus_doc::LayerId,
        l: &locus_doc::document::Layer,
    ) {
        use crate::views::canvas::dialog::row;
        if !matches!(l.operation, locus_doc::Operation::Draw) {
            return;
        }
        let mut blend = l.blend;
        row(ui, "Blending", |ui| {
            let combo = crate::theme::pick_one(
                crate::theme::FitsWindow::fits(
                    egui::ComboBox::from_id_salt(("layer-blend", id)),
                    ui,
                )
                .selected_text(blend.name()),
                ui,
                |ui| {
                    for m in locus_doc::BlendMode::ALL {
                        ui.selectable_value(&mut blend, m, m.name());
                    }
                },
            )
            .response
            .on_hover_text(
                "How the layer combines with those under it. Visual only: machines ignore it",
            );
            crate::theme::named(combo, "Blending")
        });
        if blend != l.blend {
            self.apply_reporting(&Command::SetLayerBlend {
                id,
                blend,
                opacity: l.opacity,
            });
        }
        let mut pct = l.opacity * 100.0;
        let r = row(ui, "Opacity", |ui| {
            ui.add(
                egui::DragValue::new(&mut pct)
                    .update_while_editing(false)
                    .range(0.0..=100.0)
                    .suffix(" %"),
            )
        });
        let want = (pct / 100.0).clamp(0.0, 1.0);
        let key = egui::Id::unique(("layer-opacity", id));
        self.apply_live(ui, &r, key, l.opacity, want, |opacity| {
            Command::SetLayerBlend { id, blend, opacity }
        });
        let mut cover = l.cover_below;
        let ticked = row(ui, "Covering", |ui| {
            crate::theme::checkbox(ui, &mut cover, "Cover layers below")
                .on_hover_text(
                    "Changes the picture only: covered lines are still in the drawing and a plotter still draws them",
                )
                .changed()
        });
        if ticked {
            self.apply_reporting(&Command::SetLayerProps {
                id,
                props: locus_doc::LayerProps {
                    cover_below: Some(cover),
                    ..locus_doc::LayerProps::default()
                },
            });
        }
    }

    /// Apply a slider's or number's value as it moves, so that it is seen at
    /// once, with the whole gesture one undo step (#972). `now` is what the
    /// document holds and `want` what the control says.
    fn apply_live(
        &mut self,
        ui: &egui::Ui,
        r: &egui::Response,
        key: egui::Id,
        now: f64,
        want: f64,
        cmd: impl Fn(f64) -> locus_doc::Command,
    ) {
        // The undo depth after our last step, its value and the one before.
        let held: Option<(usize, f64, f64)> = ui.data(|d| d.get_temp(key));
        let begun = r.drag_started() || ui.input(|i| i.pointer.any_pressed());
        let held = held.filter(|_| !begun && (r.has_focus() || r.dragged() || r.changed()));
        if held.is_none() {
            ui.data_mut(|d| d.remove::<(usize, f64, f64)>(key));
        }
        if !r.changed() || (want - now).abs() <= 1e-9 {
            return;
        }
        // Take our own last step back, so that this one replaces it.
        let before = match held {
            Some((depth, value, before))
                if depth == self.doc.sketcher.editor().undo_len()
                    && value == now
                    && self.doc.sketcher.take_back().is_ok() =>
            {
                before
            }
            _ => now,
        };
        if (want - before).abs() <= 1e-9 {
            ui.data_mut(|d| d.remove::<(usize, f64, f64)>(key));
            self.rebuild();
        } else if self.apply_reporting(&cmd(want)) {
            let depth = self.doc.sketcher.editor().undo_len();
            ui.data_mut(|d| d.insert_temp(key, (depth, want, before)));
        }
    }

    /// The layers that cut this one's regions and knock out its fills, and
    /// the document's All layers interact (#459, design §8).
    fn layer_region_rows(
        &mut self,
        ui: &mut egui::Ui,
        id: locus_doc::LayerId,
        l: &locus_doc::document::Layer,
    ) {
        use crate::views::canvas::dialog::row;
        let doc = self.doc.sketcher.document();
        let others: Vec<(locus_doc::LayerId, String)> = doc
            .layer_order()
            .into_iter()
            .filter(|o| *o != id)
            .filter_map(|o| doc.layer(o).map(|x| (o, x.name.clone())))
            .collect();
        if others.is_empty() || matches!(l.operation, locus_doc::Operation::Reference) {
            return;
        }
        let interact = doc.layers_interact();
        let mut all = interact;
        row(ui, "Regions", |ui| {
            crate::theme::checkbox(ui, &mut all, "All layers interact").on_hover_text(
                "For the whole document: every layer's shapes divide every other layer's regions",
            )
        });
        let mut links = l.regions.clone();
        let facts = self.link_facts(id);
        // Marked on the canvas while a row is hovered, and for a moment
        // after a tick (#597).
        let mut hovered = layer_list(
            ui,
            ("Cut by", id),
            "These layers' outlines split this layer's regions into pieces. Each piece keeps the same fill until you fill it differently",
            !interact,
            &others,
            &mut links.cut_by,
        );
        AppState::link_notes(ui, &facts.cut);
        hovered |= layer_list(
            ui,
            ("Knock out by", id),
            "These layers' closed shapes are taken out of this layer's fills and engraving. A fill of their own above it covers the hole",
            true,
            &others,
            &mut links.knockout_by,
        );
        AppState::link_notes(ui, &facts.knock);
        if hovered {
            self.mark_links(ui, id, false);
        }
        if interact || !l.regions.is_empty() {
            let mut on = self.see_result(id);
            row(ui, "", |ui| {
                if crate::theme::checkbox(ui, &mut on, "See the result")
                    .on_hover_text(
                        "Hide the linked layers' fills on the canvas while this layer is picked here. Nothing in the document changes; blending isn't shown meanwhile",
                    )
                    .changed()
                {
                    self.set_see_result(id, on);
                }
            });
        }
        // Both directions at once (design §8).
        let mut both = None;
        if !interact {
            row(ui, "", |ui| {
                crate::theme::menu_button(ui, "Interact with", |ui| {
                    for (o, name) in &others {
                        if ui.button(name).clicked() {
                            both = Some(*o);
                            ui.close();
                        }
                    }
                })
                .response
                .on_hover_text("Each cuts the other's regions")
            });
        }
        if interact {
            ui.weak("All layers interact, so Cut by isn't used.");
        }
        if matches!(l.operation, locus_doc::Operation::Engrave(_)) && !links.knockout_by.is_empty()
        {
            ui.weak("The engraving changes: see Machine preview.");
        }
        if all != interact {
            self.apply_reporting(&Command::SetLayersInteract { on: all });
        }
        if let Some(o) = both {
            self.layers_interact_with(id, o);
            return;
        }
        let links = links.sorted();
        if links != l.regions {
            self.apply_reporting(&Command::SetLayerRegions { id, links });
            self.link_facts(id);
            self.mark_links(ui, id, true);
        }
    }

    /// Make layers `a` and `b` cut each other's regions (#459), as one undo
    /// step.
    fn layers_interact_with(&mut self, a: locus_doc::LayerId, b: locus_doc::LayerId) {
        let doc = self.doc.sketcher.document();
        let cut = |id, by| {
            let mut links = doc.layer(id)?.regions.clone();
            links.cut_by.push(by);
            let links = links.sorted();
            Some(Command::SetLayerRegions { id, links })
        };
        let commands: Vec<Command> = [cut(a, b), cut(b, a)].into_iter().flatten().collect();
        self.apply_reporting(&Command::Compound {
            label: "Layers interact".to_owned(),
            commands,
        });
    }

    /// A layer picked in the Browser (design §2.1): name, operation,
    /// export and order. Export is one undoable command (SPEC §11); the
    /// operation's parameters are edited from the layer's row menu.
    fn layer_section(&mut self, ui: &mut egui::Ui, id: locus_doc::LayerId) {
        use crate::views::canvas::dialog::row;
        let Some(l) = self.doc.sketcher.document().layer(id).cloned() else {
            // Deleted or undone away.
            self.view.browser_layer = None;
            return;
        };
        section(ui, "Layer", |_| {});
        row(ui, "Name", |ui| {
            swatch(ui, l.colour);
            ui.label(&l.name);
        });
        row(ui, "Operation", |ui| ui.label(l.operation.kind().name()));
        if l.cover_below && !l.covers_below() {
            ui.label(
                "Cover layers below is off while this is not a Draw layer. It comes back if you make it a Draw layer again.",
            );
        }
        let mut export = l.export_enabled;
        let toggled = row(ui, "Export", |ui| {
            crate::theme::checkbox(ui, &mut export, "Include in export").changed()
        });
        if toggled {
            self.apply_reporting(&Command::SetLayerProps {
                id,
                props: locus_doc::LayerProps {
                    export_enabled: Some(export),
                    ..locus_doc::LayerProps::default()
                },
            });
        }
        // Machine layers: cut the centreline or the styled outline (#428,
        // design §8; owner default Centreline).
        if matches!(
            l.operation,
            locus_doc::Operation::Cut(_)
                | locus_doc::Operation::Score
                | locus_doc::Operation::Engrave(_)
                | locus_doc::Operation::DragKnife(_)
        ) {
            use locus_doc::StrokeStyles;
            let picked = row(ui, "Stroke styles", |ui| {
                let mut picked = None;
                for (v, label, tip) in [
                    (
                        StrokeStyles::Centreline,
                        "Centreline",
                        "Cut or mark the path itself; line styles are visual only",
                    ),
                    (
                        StrokeStyles::Styled,
                        "Styled",
                        "Cut or mark each stroke's outline: width, caps and joins become real (Engrave hatches it)",
                    ),
                ] {
                    if ui
                        .radio(l.stroke_styles == v, label)
                        .on_hover_text(tip)
                        .clicked()
                    {
                        picked = Some(v);
                    }
                }
                picked
            });
            if let Some(v) = picked.filter(|v| *v != l.stroke_styles) {
                self.apply_reporting(&Command::SetLayerProps {
                    id,
                    props: locus_doc::LayerProps {
                        stroke_styles: Some(v),
                        ..locus_doc::LayerProps::default()
                    },
                });
            }
        }
        // Draw layers: wide strokes on a pen plotter (#578, design §8).
        if matches!(l.operation, locus_doc::Operation::Draw) {
            let picked = row(ui, "Filled strokes", |ui| {
                let mut picked = None;
                ui.vertical(|ui| {
                    for (v, label, tip) in PLOT_FILLS {
                        if ui
                            .radio(l.plot_fill == v, label)
                            .on_hover_text(tip)
                            .clicked()
                        {
                            picked = Some(v);
                        }
                    }
                    ui.weak("On a pen plotter, for strokes wider than the pen");
                });
                picked
            });
            if let Some(v) = picked.filter(|v| *v != l.plot_fill) {
                self.set_plot_fill(id, v);
            }
        }
        self.layer_blend_rows(ui, id, &l);
        self.layer_region_rows(ui, id, &l);
        row(ui, "Order", |ui| {
            ui.monospace((l.export_order + 1).to_string())
        });
        let state = match (l.visible, l.locked) {
            (true, false) => "Visible",
            (true, true) => "Visible, locked",
            (false, false) => "Hidden",
            (false, true) => "Hidden, locked",
        };
        row(ui, "State", |ui| ui.label(state));
        // The shapes' Move / Rotate / Scale tools place a whole reference
        // (#463), with its manipulator and typed values.
        if matches!(l.operation, locus_doc::Operation::Reference) {
            use crate::modify_tool::{Modify, TransformMode};
            let pick = row(ui, "Place", |ui| {
                let mut pick = None;
                for (mode, label, tip) in [
                    (
                        TransformMode::Move,
                        "Move",
                        "Move this reference: drag an arrow or type X / Y",
                    ),
                    (
                        TransformMode::Rotate,
                        "Rotate",
                        "Turn this reference: drag the ring or type an angle",
                    ),
                    (
                        TransformMode::Scale,
                        "Scale",
                        "Scale this reference: drag the handle or type a factor",
                    ),
                ] {
                    if ui.button(label).on_hover_text(tip).clicked() {
                        pick = Some(mode);
                    }
                }
                pick
            });
            if let Some(mode) = pick {
                self.clear_selection();
                self.set_modify(Modify::Transform(mode));
                self.view.browser_layer = Some(id);
            }
        }
        // Auto trace (#461) for an image reference.
        if self.doc.sketcher.document().image(id).is_some()
            && ui
                .button("Auto trace…")
                .on_hover_text("Turn this image into lines and curves you can edit")
                .clicked()
        {
            self.open_trace(Some(id));
        }
        // A reference's scale from a known distance (#391), high in the
        // section so a short Inspector doesn't clip it.
        if matches!(l.operation, locus_doc::Operation::Reference)
            && ui
                .button("Calibrate…")
                .on_hover_text(
                    "Click two points on this reference and type the real distance between them",
                )
                .clicked()
        {
            self.set_modify(crate::modify_tool::Modify::Calibrate);
            self.view.browser_layer = Some(id);
            self.tools.calibrate.begin(Some(id));
        }
        ui.weak(
            "Operation settings: right-click the layer in the Browser, then Operation settings…",
        );
        self.image_section(ui, id);
    }

    /// A reference image's opacity and size (#390). Opacity is applied as the
    /// slider moves (#972); a size or position is held while the field is
    /// dragged or typed in, then applied as one command (SPEC §11).
    fn image_section(&mut self, ui: &mut egui::Ui, id: locus_doc::LayerId) {
        use crate::views::canvas::dialog::row;
        let Some(img) = self.doc.sketcher.document().image(id).cloned() else {
            return;
        };
        section(ui, "Image", |_| {});
        row(ui, "Pixels", |ui| {
            ui.label(format!("{} × {} px", img.width_px, img.height_px))
        });
        let mut opacity = img.placement.opacity * 100.0;
        let r = row(ui, "Opacity", |ui| {
            crate::theme::slider(
                ui,
                egui::Slider::new(&mut opacity, 0.0..=100.0)
                    .update_while_editing(false)
                    .suffix(" %"),
            )
        });
        let key = egui::Id::unique(("image-opacity", id.get()));
        let want = (opacity / 100.0).clamp(0.0, 1.0);
        let placement = img.placement;
        self.apply_live(ui, &r, key, placement.opacity, want, |opacity| {
            Command::SetImagePlacement {
                layer: id,
                placement: locus_doc::ImagePlacement {
                    opacity,
                    ..placement
                },
            }
        });
        // Size (#463): Uniform keeps the aspect; off, Width and Height are
        // free. A typed size scales about the same pivot as Calibrate
        // (#468): the centre by default, or the anchor corner.
        use crate::views::canvas::calibrate_tool::Pivot;
        let size_key = egui::Id::unique(("image-size", id.get()));
        let now = img.size_mm();
        let (mut w, mut h) = ui.data(|d| d.get_temp(size_key)).unwrap_or((now.x, now.y));
        let mut uniform = self.tools.transform.uniform;
        let mut sized = false;
        row(ui, "Uniform", |ui| {
            crate::theme::checkbox(ui, &mut uniform, "")
                .on_hover_text("Off: type the width and height separately")
        });
        self.tools.transform.uniform = uniform;
        let field = |ui: &mut egui::Ui, v: &mut f64| {
            ui.add(
                egui::DragValue::new(v)
                    .update_while_editing(false)
                    .range(0.001..=1.0e6)
                    .speed(0.1)
                    .length(crate::theme::units(ui)),
            )
            .changed()
        };
        if row(ui, "Width", |ui| field(ui, &mut w)) {
            sized = true;
            if uniform && now.x > 0.0 {
                h = now.y * w / now.x;
            }
        }
        if row(ui, "Height", |ui| field(ui, &mut h)) {
            sized = true;
            if uniform && now.y > 0.0 {
                w = now.x * h / now.y;
            }
        }
        if sized {
            ui.data_mut(|d| d.insert_temp(size_key, (w, h)));
        }
        let corner = self.tools.calibrate.pivot == Pivot::AnchorCorner;
        row(ui, "Scale about", |ui| {
            if let Some(c) = crate::views::canvas::dialog::segmented(
                ui,
                corner,
                &[(false, "Centre"), (true, "Anchor corner")],
            ) {
                self.tools.calibrate.pivot = if c {
                    Pivot::AnchorCorner
                } else {
                    Pivot::Centre
                };
            }
        });
        ui.weak(if corner {
            "Type a size: the image keeps its anchor corner. Or Calibrate from a known distance."
        } else {
            "Type a size: the image keeps its centre. Or Calibrate from a known distance."
        });
        let settled = !ui.input(|i| i.pointer.any_down()) && ui.memory(|m| m.focused().is_none());
        self.image_position(ui, id, &img, settled);
        if settled && let Some((w, h)) = ui.data(|d| d.get_temp::<(f64, f64)>(size_key)) {
            ui.data_mut(|d| d.remove::<(f64, f64)>(size_key));
            if let Some(transform) = size_transform(&img, w, h, uniform, corner) {
                self.apply_reporting(&Command::TransformReference {
                    layer: id,
                    transform,
                });
            }
        }
    }

    /// A reference image's centre and angle (#463). Typing or dragging a
    /// value is held until it settles, then commits one `TransformReference`
    /// (a move, or a turn about the centre), as the Move and Rotate tools do.
    fn image_position(
        &mut self,
        ui: &mut egui::Ui,
        id: locus_doc::LayerId,
        img: &locus_doc::RefImage,
        settled: bool,
    ) {
        use crate::views::canvas::dialog::row;
        use locus_doc::transform::Transform;
        let key = egui::Id::unique(("image-position", id.get()));
        let c = img.centre();
        let now = (c.x, c.y, img.placement.rotation.to_degrees());
        let (mut x, mut y, mut deg) = ui.data(|d| d.get_temp(key)).unwrap_or(now);
        let mut changed = false;
        for (label, v) in [("Centre X", &mut x), ("Centre Y", &mut y)] {
            changed |= row(ui, label, |ui| {
                ui.add(
                    egui::DragValue::new(v)
                        .update_while_editing(false)
                        .speed(0.1)
                        .length(crate::theme::units(ui)),
                )
                .changed()
            });
        }
        changed |= row(ui, "Angle", |ui| {
            ui.add(
                egui::DragValue::new(&mut deg)
                    .update_while_editing(false)
                    .speed(1.0)
                    .suffix("°"),
            )
            .on_hover_text("Counter-clockwise, about the image's centre")
            .changed()
        });
        if changed {
            ui.data_mut(|d| d.insert_temp(key, (x, y, deg)));
        }
        if !settled || ui.data(|d| d.get_temp::<(f64, f64, f64)>(key)).is_none() {
            return;
        }
        ui.data_mut(|d| d.remove::<(f64, f64, f64)>(key));
        let finite = x.is_finite() && y.is_finite() && deg.is_finite();
        let transform = if !finite {
            None
        } else if (x, y) != (now.0, now.1) {
            Some(Transform::Move(Vec2::new(x - now.0, y - now.1)))
        } else if deg != now.2 {
            Some(Transform::Rotate {
                center: c,
                angle: (deg - now.2).to_radians(),
            })
        } else {
            None
        };
        if let Some(transform) = transform {
            self.apply_reporting(&Command::TransformReference {
                layer: id,
                transform,
            });
        }
    }

    /// Nothing selected (design §2.1): sketch status, the document's
    /// machine profile, the active layer and the display units.
    fn document_section(&mut self, ui: &mut egui::Ui, settings: &mut Settings) {
        use crate::views::canvas::dialog::{row, segmented};
        section(ui, "Document", |_| {});
        row(ui, "Sketch", |ui| solve_pill(ui, self));
        let profile = crate::views::machine_profile::current(self.document(), settings);
        let text = profile
            .as_ref()
            .map_or_else(|| "None".to_owned(), |p| p.name.clone());
        let tip = profile.as_ref().map_or_else(
            || "Choose the machine this document is for (saved with it)".to_owned(),
            crate::views::machine_profile::summary,
        );
        let manage = row(ui, "Machine", |ui| {
            crate::views::machine_profile::picker_button(
                ui,
                "Machine",
                self,
                settings,
                egui::RichText::new(text),
                &tip,
            )
        });
        if manage {
            self.view.shell.push(crate::actions::Shell::Profiles);
        }
        let doc = self.doc.sketcher.document();
        let layer = doc
            .layer(self.doc.active_layer)
            .map(|l| (l.colour, l.name.clone()));
        row(ui, "Active layer", |ui| match layer {
            Some((c, name)) => {
                swatch(ui, c);
                ui.label(name);
            }
            None => {
                ui.weak("—");
            }
        });
        row(ui, "Units", |ui| {
            if let Some(u) = segmented(
                ui,
                settings.units,
                &[(Units::Mm, "mm"), (Units::Inch, "in")],
            ) {
                settings.units = u;
            }
        });
        // Expand to geometry's tolerance (#428, owner default 0.01 mm).
        row(ui, "Expand tolerance", |ui| expand_tolerance(ui, settings));
        // Where a see-through path's style changes (#619).
        let doc = self.doc.sketcher.document();
        let on = !doc.keeps_overlaps();
        if crate::views::style::merge_overlaps_box(ui, doc) {
            self.apply_reporting(&locus_doc::Command::SetKeepOverlaps { on });
        }
    }

    /// Expand to geometry, in sight (#562): the button, why it can't run,
    /// and its tolerance beside it.
    fn expand_row(&mut self, ui: &mut egui::Ui, settings: &mut Settings) {
        let can = self.can_expand();
        let key = ui.ctx().format_shortcut(&egui::KeyboardShortcut::new(
            egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
            egui::Key::E,
        ));
        ui.horizontal_wrapped(|ui| {
            let r = ui
                .add_enabled(can.is_ok(), egui::Button::new("Expand to geometry"))
                .on_hover_text(format!(
                    "Turn this stroke into editable curves of its outline ({key})"
                ));
            let clicked = r.clicked();
            if let Err(why) = &can {
                r.on_disabled_hover_text(why);
            }
            ui.weak("within");
            expand_tolerance(ui, settings);
            if clicked {
                self.expand_selection(settings.expand_tol, false);
            }
        });
    }

    /// The header for a selection of curves: what and how many, and a
    /// badge for its state (CONSTRUCTION, FULLY CONSTRAINED or FREE).
    fn selection_header(&self, ui: &mut egui::Ui) {
        let doc = self.doc.sketcher.document();
        let ids: Vec<EntityId> = self.selection.items.iter().collect();
        let kinds: std::collections::BTreeSet<&str> = ids
            .iter()
            .filter_map(|id| doc.entity(*id))
            .map(|e| kind_name(&e.geom))
            .collect();
        let what = match (kinds.len(), kinds.first()) {
            (1, Some(k)) => (*k).to_owned(),
            _ => "Selection".to_owned(),
        };
        let n = ids.len();
        let title = if n == 1 {
            what
        } else {
            format!("{what} · {n} items")
        };
        let items: Vec<&crate::scene::Item> = self
            .doc
            .scene
            .items
            .iter()
            .filter(|i| self.selection.items.contains(i.id))
            .collect();
        let v = ui.visuals().clone();
        section(ui, &title, |ui| {
            if !items.is_empty() && items.iter().all(|i| i.construction) {
                badge(ui, "CONSTRUCTION", egui::Color32::from_rgb(210, 122, 28));
            } else if !items.is_empty() && items.iter().all(|i| i.constrained) {
                badge(ui, "FULLY CONSTRAINED", v.weak_text_color());
            } else {
                badge(ui, "FREE", v.hyperlink_color);
            }
        });
    }

    /// The selection's layer, or "—" when it spans several.
    fn layer_row(&self, ui: &mut egui::Ui) {
        let doc = self.doc.sketcher.document();
        let layers: std::collections::BTreeSet<_> = self
            .selection
            .items
            .iter()
            .filter_map(|id| doc.entity(id).map(|e| e.layer))
            .collect();
        let one = (layers.len() == 1)
            .then(|| layers.first().and_then(|l| doc.layer(*l)))
            .flatten();
        crate::views::canvas::dialog::row(ui, "Layer", |ui| match one {
            Some(l) => {
                swatch(ui, l.colour);
                ui.label(&l.name);
            }
            None => {
                ui.weak("—")
                    .on_hover_text("The selection spans several layers");
            }
        });
    }

    /// Geometry rows: one item's measurements, or the bounds of many.
    fn geometry_rows(&mut self, ui: &mut egui::Ui, units: Units) {
        use crate::views::canvas::dialog::row;
        let ids: Vec<EntityId> = self.selection.items.iter().collect();
        if let [id] = ids[..]
            && let Some(pos) = self.doc.sketcher.document().point_pos(id)
            && matches!(
                self.doc.sketcher.document().entity(id).map(|e| &e.geom),
                Some(Geom::Point { .. })
            )
        {
            // A point's position can be typed: the same move as dragging
            // it, so constraints hold it or refuse it by name (#642).
            let mut at = (pos.x, pos.y);
            let mut edited = false;
            for (name, value) in [("X", &mut at.0), ("Y", &mut at.1)] {
                let r = row(ui, name, |ui| {
                    let r = ui.add(
                        egui::DragValue::new(value)
                            .update_while_editing(false)
                            .speed(0.1)
                            .length(crate::theme::units(ui)),
                    );
                    crate::theme::named(r, &format!("Point {name}"))
                });
                edited |= r.drag_stopped() || (r.changed() && !r.dragged());
            }
            if edited && (at.0 != pos.x || at.1 != pos.y) {
                self.move_entities(&[id], Vec2::new(at.0 - pos.x, at.1 - pos.y), units);
            }
            ui.weak("Add a driving value with Dimension (D).");
            return;
        }
        let doc = self.doc.sketcher.document();
        if let [id] = ids[..] {
            for (k, v) in describe(doc, id, units)
                .into_iter()
                .filter(|(k, _)| !matches!(k.as_str(), "ID" | "Type" | "Layer" | "Construction"))
            {
                row(ui, &k, |ui| ui.monospace(v));
            }
            ui.weak("Add a driving value with Dimension (D).");
            return;
        }
        let bbox = self
            .doc
            .scene
            .items
            .iter()
            .filter(|i| self.selection.items.contains(i.id))
            .map(|i| i.bbox)
            .reduce(locus_geom::Aabb::union);
        if let Some(b) = bbox {
            row(ui, "Bounds", |ui| {
                ui.monospace(format!(
                    "{} × {}",
                    units.format_len(b.width()),
                    units.format_len(b.height())
                ))
            });
        }
        let mut counts = [0usize; 6];
        for id in &ids {
            if let Some(e) = doc.entity(*id) {
                counts[e.geom.kind() as usize] += 1;
            }
        }
        let parts: Vec<String> = ["points", "lines", "circles", "arcs", "Béziers", "texts"]
            .iter()
            .zip(counts)
            .filter(|(_, c)| *c > 0)
            .map(|(name, c)| format!("{c} {name}"))
            .collect();
        row(ui, "Contains", |ui| ui.label(parts.join(", ")));
    }

    /// The constraints touching the selection (design §2.1), by name.
    fn constraints_section(&self, ui: &mut egui::Ui, units: Units) {
        let doc = self.doc.sketcher.document();
        let names: Vec<String> = doc
            .constraints()
            .values()
            .filter(|c| {
                c.references()
                    .iter()
                    .any(|r| self.selection.items.contains(*r))
            })
            // By kind, with no catch-all: a new one has to be decided on.
            .filter_map(|c| match c {
                // No symbol on the canvas: the Browser's own words (#1024).
                Constraint::Coincident { .. } => Some(crate::constrain::describe(doc, c, units)),
                // An ellipse's own build, not the user's to add or remove.
                Constraint::ScaledOffset { .. } => None,
                Constraint::Distance { .. }
                | Constraint::HorizontalDistance { .. }
                | Constraint::VerticalDistance { .. }
                | Constraint::Angle { .. }
                | Constraint::Radius { .. }
                | Constraint::Diameter { .. } => c
                    .dimension()
                    .map(|d| format!("Dimension {}", units.format_len(d.value))),
                Constraint::PointOnCurve { .. }
                | Constraint::Horizontal { .. }
                | Constraint::Vertical { .. }
                | Constraint::Parallel { .. }
                | Constraint::Perpendicular { .. }
                | Constraint::Tangent { .. }
                | Constraint::Collinear { .. }
                | Constraint::Concentric { .. }
                | Constraint::Equal { .. }
                | Constraint::Symmetric { .. }
                | Constraint::Midpoint { .. }
                | Constraint::Fix { .. } => {
                    crate::scene::glyph_symbol(c).map(|s| s.name.to_owned())
                }
            })
            .collect();
        let n = names.len();
        section(ui, "Constraints", |ui| {
            ui.weak(n.to_string());
        });
        if names.is_empty() {
            ui.weak("None. Add them from CONSTRAIN or the marking menu.");
        } else {
            ui.label(egui::RichText::new(names.join(" · ")).size(11.5));
        }
    }

    /// Edit the selected text's content, font and style. Style changes apply
    /// at once; the content applies when its field loses focus, so one edit
    /// is one undo step (SPEC §11). With the font missing only the font can
    /// change (the content can't be re-laid out), and picking one re-lays
    /// the saved text out in it.
    pub(crate) fn edit_text(
        &mut self,
        ui: &mut egui::Ui,
        id: EntityId,
        anchor: EntityId,
        dir: EntityId,
        stored: &locus_doc::TextData,
        focus: bool,
    ) {
        let live = TextSettings::from_data(stored);
        let (mut s, seen) = match self.tools.text_edit.take() {
            Some(b) if b.id == id => (b.shown, b.stored),
            _ => (live.clone(), live.clone()),
        };
        let typing = ui.memory(|m| m.focused().is_some());
        if live != seen {
            // Undo, redo or another edit changed the text under the controls
            // (#745): show it, keeping only content that is still being typed.
            let typed = (typing && live.content == seen.content).then_some(s.content);
            s = live.clone();
            if let Some(content) = typed {
                s.content = content;
            }
        } else if s.content != live.content && !typing {
            s = live.clone();
        }
        let missing = self.tools.fonts.missing(&stored.font);
        let mut edited = text_ui::controls(ui, &mut s, &mut self.tools.fonts, !missing, 3, focus);
        if s.content != stored.content
            && !missing
            && ui
                .button("Apply text")
                .on_hover_text("Ctrl+Enter, or click away from the field")
                .clicked()
        {
            edited.content_done = true;
        }
        if edited.commit() && s != TextSettings::from_data(stored) {
            self.doc.notice = self.commit_text_edit(id, anchor, dir, stored, &s).err();
        }
        self.tools.text_edit = Some(text_ui::TextBuffer {
            id,
            shown: s,
            stored: live,
        });
    }

    /// Apply the Text dialog's / Inspector's settings `s` to the stored text
    /// as one undo step. The stored text is edited, not rebuilt, so text on
    /// a path keeps its binding (#415).
    pub(crate) fn commit_text_edit(
        &mut self,
        id: EntityId,
        anchor: EntityId,
        dir: EntityId,
        stored: &locus_doc::TextData,
        s: &TextSettings,
    ) -> Result<(), String> {
        let text = s
            .apply_to(stored, &self.tools.fonts.library)
            .map_err(|e| e.to_string())?;
        let cmd = self.text_edit_command(id, anchor, dir, stored, text);
        self.apply(&cmd).map_err(|e| e.to_string())
    }
}

impl AppState {
    /// The command for an edited text. A new alignment keeps the text
    /// block where it is and lines up its lines inside it (#362, Fusion):
    /// the anchor is moved by how far the block's left edge would jump, in
    /// one undo step, instead of the text swinging round the anchor.
    pub(crate) fn text_edit_command(
        &self,
        id: EntityId,
        anchor: EntityId,
        dir: EntityId,
        stored: &locus_doc::TextData,
        text: locus_doc::TextData,
    ) -> Command {
        use locus_text::Align;
        let left = |a: Align, w: f64| match a {
            Align::Left => 0.0,
            Align::Center => -w / 2.0,
            Align::Right => -w,
        };
        let shift = left(stored.align, stored.layout.width) - left(text.align, text.layout.width);
        // On a path the alignment places the text along the path, not
        // about its anchor (#392), so the anchor stays put.
        let shift = if text.path.is_some() { 0.0 } else { shift };
        let modify = Command::ModifyEntity {
            id,
            geom: Geom::Text {
                anchor,
                dir,
                text: Box::new(text),
            },
        };
        let doc = self.doc.sketcher.document();
        let along = doc
            .point_pos(anchor)
            .zip(doc.point_pos(dir))
            .and_then(|(a, d)| (d - a).normalized(1e-12));
        let Some(u) = along.filter(|_| shift.abs() > 1e-9) else {
            return modify;
        };
        match locus_doc::transform::transform(
            doc,
            &[id],
            locus_doc::transform::Transform::Move(u * shift),
            false,
        ) {
            Ok(plan) => Command::Compound {
                label: "Align text".to_owned(),
                commands: vec![modify, plan.command],
            },
            // The anchor can't move (it is held by constraints): align
            // about it instead.
            Err(_) => modify,
        }
    }
}

/// A drop-down of layers to tick (#459).
fn layer_list(
    ui: &mut egui::Ui,
    id: (&'static str, locus_doc::LayerId),
    tip: &str,
    on: bool,
    others: &[(locus_doc::LayerId, String)],
    picked: &mut Vec<locus_doc::LayerId>,
) -> bool {
    use crate::views::canvas::dialog::{count, row};
    row(ui, id.0, |ui| {
        ui.add_enabled_ui(on, |ui| {
            let text = match picked.len() {
                0 => "None".to_owned(),
                n => count(n, "layer", "layers"),
            };
            // Several picks: it stays open.
            #[allow(clippy::disallowed_methods)]
            let combo = crate::theme::FitsWindow::fits(egui::ComboBox::from_id_salt(id), ui)
                .selected_text(text)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show_ui(ui, |ui| {
                    for (o, name) in others {
                        let mut ticked = picked.contains(o);
                        if crate::theme::checkbox(ui, &mut ticked, name).changed() {
                            picked.retain(|x| x != o);
                            if ticked {
                                picked.push(*o);
                            }
                        }
                    }
                    crate::theme::tab_into(ui);
                })
                .response
                .on_hover_ui(|ui| {
                    ui.set_max_width(260.0);
                    crate::views::canvas::link_view::picture(ui, id.0 != "Cut by");
                    ui.label(tip);
                });
            crate::theme::named(combo, id.0).hovered()
        })
        .inner
    })
}

/// An entity kind's name, as the Inspector header shows it.
fn kind_name(g: &Geom) -> &'static str {
    match g {
        Geom::Point { .. } => "Point",
        Geom::Line { .. } => "Line",
        Geom::Circle { .. } => "Circle",
        Geom::Arc { .. } => "Arc",
        Geom::Bezier { .. } => "Bézier",
        Geom::Text { .. } => "Text",
    }
}

/// Label/value rows for the properties panel.
pub(crate) fn describe(doc: &Document, id: EntityId, units: Units) -> Vec<(String, String)> {
    let Some(e) = doc.entity(id) else {
        return Vec::new();
    };
    let pt = |p: Vec2| format!("{}, {}", units.format_len(p.x), units.format_len(p.y));
    let kind = kind_name(&e.geom);
    let mut rows = vec![
        ("ID".to_owned(), id.to_string()),
        ("Type".to_owned(), kind.to_owned()),
    ];
    if let Some(l) = doc.layer(e.layer) {
        rows.push(("Layer".to_owned(), l.name.clone()));
    }
    rows.push((
        "Construction".to_owned(),
        if e.construction { "yes" } else { "no" }.to_owned(),
    ));
    match e.geom {
        Geom::Point { pos } => rows.push(("Position".to_owned(), pt(pos))),
        Geom::Line { .. } => {
            if let Some(l) = doc.line(id) {
                rows.push(("Start".to_owned(), pt(l.a)));
                rows.push(("End".to_owned(), pt(l.b)));
                rows.push(("Length".to_owned(), units.format_len(l.length())));
                let ang = (l.b - l.a).angle().to_degrees();
                rows.push(("Angle".to_owned(), format!("{ang:.2}°")));
            }
        }
        Geom::Circle { .. } => {
            if let Some(c) = doc.circle(id) {
                rows.push(("Centre".to_owned(), pt(c.center)));
                rows.push(("Radius".to_owned(), units.format_len(c.radius)));
                rows.push(("Diameter".to_owned(), units.format_len(c.radius * 2.0)));
            }
        }
        Geom::Arc { .. } => {
            if let Some(a) = doc.arc(id) {
                rows.push(("Centre".to_owned(), pt(a.center)));
                rows.push(("Radius".to_owned(), units.format_len(a.radius())));
                rows.push((
                    "Sweep".to_owned(),
                    format!("{:.2}°", a.sweep().to_degrees()),
                ));
            }
        }
        Geom::Bezier { .. } => {
            if let Some(c) = doc.cubic(id) {
                rows.push(("Start".to_owned(), pt(c.p0)));
                rows.push(("End".to_owned(), pt(c.p1)));
                rows.push(("Length".to_owned(), units.format_len(c.length())));
            }
        }
        Geom::Text { .. } => {
            if let Some((t, anchor, _)) = doc.text(id) {
                rows.push(("Text".to_owned(), t.content.clone()));
                rows.push(("Font".to_owned(), t.font.display_name()));
                rows.push(("Size".to_owned(), units.format_len(t.size)));
                if let Some(p) = doc.point_pos(anchor) {
                    rows.push(("Anchor".to_owned(), pt(p)));
                }
            }
        }
    }
    rows
}

/// The scale that makes `img` `w` × `h` mm (#463, #468): uniform (from
/// the width) or free along the image's own edges, about its centre or,
/// with `corner`, its drawn anchor corner. `None` when nothing changes or
/// a size isn't usable.
fn size_transform(
    img: &locus_doc::RefImage,
    w: f64,
    h: f64,
    uniform: bool,
    corner: bool,
) -> Option<locus_doc::transform::Transform> {
    use locus_doc::transform::Transform;
    let now = img.size_mm();
    let (sx, sy) = (w / now.x, h / now.y);
    if ![sx, sy].iter().all(|f| f.is_finite() && *f > 0.0) {
        return None;
    }
    let center = if corner {
        img.corners()[0]
    } else {
        img.centre()
    };
    if uniform || (sx - sy).abs() <= 1e-12 * sx {
        ((sx - 1.0).abs() > 1e-12).then_some(Transform::Scale { center, factor: sx })
    } else {
        Some(Transform::Stretch {
            center,
            sx,
            sy,
            angle: img.placement.rotation,
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;

    /// #391: a Reference layer's Calibrate… button in the Inspector starts
    /// the tool on that layer, clicked in real egui frames.
    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn the_calibrate_button_starts_the_tool_on_the_layer() {
        use egui::{Event, PointerButton, RawInput, accesskit::Role, pos2, vec2};
        let mut state = AppState::default();
        state.load(locus_doc::Document::new());
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10mm" height="10mm" viewBox="0 0 10 10"><line x1="0" y1="5" x2="10" y2="5" stroke="black"/></svg>"#;
        let (cmd, _) = locus_import::reference_command(state.document(), "plan.svg", svg).unwrap();
        state.apply(&cmd).unwrap();
        let layer = *state
            .document()
            .layers()
            .iter()
            .find(|(_, l)| matches!(l.operation, locus_doc::Operation::Reference))
            .unwrap()
            .0;
        state.view.browser_layer = Some(layer);
        let mut settings = Settings::default();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut t = 0.0;
        let mut frame = |state: &mut AppState, events: Vec<Event>| {
            let input = RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    pos2(0.0, 0.0),
                    vec2(400.0, 900.0),
                )),
                time: Some(t),
                events,
                ..RawInput::default()
            };
            t += 0.05;
            ctx.run_ui(input, |ui| state.properties_ui(ui, &mut settings))
                .cleared()
        };
        let _ = frame(&mut state, Vec::new());
        let out = frame(&mut state, Vec::new());
        let tree = out
            .platform_output
            .accesskit_update
            .expect("accesskit tree");
        let at = tree
            .nodes
            .iter()
            .find(|(_, n)| {
                n.role() == Role::Button && n.label().is_some_and(|l| l.contains("Calibrate"))
            })
            .and_then(|(_, n)| n.bounds())
            .map(|b| pos2(((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32))
            .expect("a Calibrate button");
        let btn = |pressed| Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let _ = frame(&mut state, vec![Event::PointerMoved(at)]);
        let _ = frame(&mut state, vec![btn(true)]);
        let _ = frame(&mut state, vec![btn(false)]);
        assert_eq!(state.modify(), Some(crate::modify_tool::Modify::Calibrate));
        assert_eq!(state.tools.calibrate.layer, Some(layer));
    }

    /// #875: the tick box is there on a Draw layer under its name, ticking
    /// is one undo step, and a layer that stops being Draw says so.
    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn a_draw_layer_can_cover_the_layers_below() {
        use locus_doc::{Command, LayerProps, Operation};
        let mut state = AppState::default();
        state.load(locus_doc::Document::new());
        let id = locus_doc::Document::default_layer();
        state.view.browser_layer = Some(id);
        let mut settings = Settings::default();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let said = |state: &mut AppState, settings: &mut Settings, text: &str| {
            let out = ctx
                .run_ui(egui::RawInput::default(), |ui| {
                    state.properties_ui(ui, settings);
                })
                .cleared();
            let tree = out.platform_output.accesskit_update.expect("accesskit");
            tree.nodes.iter().any(|(_, n)| {
                n.label()
                    .or_else(|| n.value())
                    .is_some_and(|l| l.contains(text))
            })
        };
        let _ = said(&mut state, &mut settings, "");
        assert!(said(&mut state, &mut settings, "Cover layers below"));
        let set = |props| Command::SetLayerProps { id, props };
        assert!(state.apply_reporting(&set(LayerProps {
            cover_below: Some(true),
            ..LayerProps::default()
        })));
        assert_eq!(state.undo_label(), Some("Change layer"));
        assert!(state.apply_reporting(&set(LayerProps {
            operation: Some(Operation::Cut(Default::default())),
            ..LayerProps::default()
        })));
        let notice = state.doc.notice.clone().expect("it says so");
        assert!(notice.contains("no longer covers"), "{notice}");
        assert!(said(&mut state, &mut settings, "Cover layers below is off"));
        state.undo();
        assert!(state.document().layer(id).unwrap().covers_below());
    }

    /// #468, #463: a typed size keeps the centre or the anchor corner,
    /// uniformly or free along the image's edges.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_typed_size_scales_uniformly_or_freely() {
        use locus_doc::transform::Transform;
        // 4 × 2 px at 1 mm, centred on 0,0 (the pixels aren't read).
        let img = locus_doc::RefImage {
            format: locus_doc::image::ImageFormat::Png,
            width_px: 4,
            height_px: 2,
            data: std::sync::Arc::from(Vec::new()),
            placement: locus_doc::ImagePlacement {
                origin: locus_geom::Vec2::new(-2.0, -1.0),
                mm_per_px: 1.0,
                opacity: 1.0,
                rotation: 0.0,
                mm_per_px_y: None,
            },
            svg: None,
        };
        let c = img.centre();
        assert_eq!(
            super::size_transform(&img, 8.0, 4.0, true, false),
            Some(Transform::Scale {
                center: c,
                factor: 2.0
            })
        );
        let k = super::size_transform(&img, 8.0, 4.0, true, true).unwrap();
        assert!(matches!(k, Transform::Scale { center, .. } if center == img.corners()[0]));
        assert_eq!(
            super::size_transform(&img, 8.0, 3.0, false, false),
            Some(Transform::Stretch {
                center: c,
                sx: 2.0,
                sy: 1.5,
                angle: 0.0
            })
        );
        assert_eq!(super::size_transform(&img, 4.0, 2.0, false, false), None);
        assert_eq!(
            super::size_transform(&img, f64::NAN, 2.0, true, false),
            None
        );
    }

    /// #370, #451: selecting a region shows its own Fill; setting it fills
    /// the region and no object.
    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn a_selected_region_shows_and_takes_its_fill() {
        use egui::accesskit::Role;
        use locus_doc::{Command, Fill};
        let mut state = AppState::default();
        let mut settings = Settings::default();
        let key = state
            .regions()
            .first()
            .expect("the demo has regions")
            .key
            .clone();
        state.selection.regions.selected.insert(key.clone());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut frame = || {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                state.properties_ui(ui, &mut settings);
            })
            .cleared()
        };
        let _ = frame();
        let out = frame();
        let tree = out
            .platform_output
            .accesskit_update
            .expect("accesskit tree");
        let has = |role: Role, text: &str| {
            tree.nodes.iter().any(|(_, n)| {
                let said = |t: Option<&str>| t.is_some_and(|t| t.to_lowercase().contains(text));
                n.role() == role && (text.is_empty() || said(n.label()) || said(n.value()))
            })
        };
        assert!(has(Role::Label, "fill"), "a Fill section");
        assert!(has(Role::CheckBox, ""), "the fill on/off box");
        // The region has its own fill (#451): set it, and it is filled.
        let region = state.region(&key).unwrap().clone();
        assert!(state.region_fill(&region).is_none());
        assert!(state.apply_reporting(&Command::SetRegionFill {
            regions: vec![key.clone()],
            fill: Some(locus_doc::region_fill::RegionFill {
                fill: Fill::Colour([200, 40, 40]),
                opacity: 0.6,
                gradient: None,
                halftone: None,
            }),
        }));
        let region = state.region(&key).unwrap().clone();
        let c = state.region_fill(&region).expect("filled");
        assert_eq!(c, egui::Color32::from_rgba_unmultiplied(200, 40, 40, 153));
        assert_eq!(state.undo_label(), Some("Fill region"));
        // The panel still draws with the fill set, and no object got one.
        frame_again(&mut state, &mut settings, &ctx);
        assert!(
            state
                .document()
                .entities()
                .iter()
                .all(|(_, e)| e.style.fill == Fill::None)
        );
    }

    /// #972: dragging an opacity changes the document at once, and letting
    /// go leaves one undo step, with the focus still where it was.
    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn a_dragged_opacity_shows_at_once_and_is_one_undo_step() {
        use egui::accesskit::Role;
        for picture in [true, false] {
            let mut state = AppState::default();
            state.load(locus_doc::Document::new());
            let mut png = std::io::Cursor::new(Vec::new());
            image::RgbaImage::new(4, 4)
                .write_to(&mut png, image::ImageFormat::Png)
                .unwrap();
            let layer = if picture {
                let (cmd, _) = locus_import::reference_command_at(
                    state.document(),
                    "p.png",
                    png.get_ref(),
                    Vec2::ZERO,
                )
                .unwrap();
                state.apply(&cmd).unwrap();
                *state.document().images().keys().next().unwrap()
            } else {
                locus_doc::Document::default_layer()
            };
            state.view.browser_layer = Some(layer);
            let value = |state: &AppState| {
                let doc = state.document();
                if picture {
                    doc.image(layer).unwrap().placement.opacity
                } else {
                    doc.layer(layer).unwrap().opacity
                }
            };
            let mut settings = Settings::default();
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let mut frame = |state: &mut AppState, events: Vec<egui::Event>| {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 2000.0),
                    )),
                    events,
                    ..Default::default()
                };
                ctx.run_ui(input, |ui| state.properties_ui(ui, &mut settings))
                    .cleared()
            };
            let _ = frame(&mut state, Vec::new());
            let out = frame(&mut state, Vec::new());
            let tree = out.platform_output.accesskit_update.expect("accesskit");
            let role = if picture {
                Role::Slider
            } else {
                Role::SpinButton
            };
            let b = tree
                .nodes
                .iter()
                .find(|(_, n)| n.role() == role)
                .and_then(|(_, n)| n.bounds())
                .expect("the opacity control");
            let at = |x: f64| egui::pos2(x as f32, ((b.y0 + b.y1) / 2.0) as f32);
            // The slider starts at its rail; the number where it is.
            let from = if picture {
                b.x0 + 40.0
            } else {
                (b.x0 + b.x1) / 2.0
            };
            let (start, undo) = (value(&state), state.doc.sketcher.editor().undo_len());
            let button = |pos, pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let _ = frame(&mut state, vec![egui::Event::PointerMoved(at(from))]);
            let _ = frame(&mut state, vec![button(at(from), true)]);
            for k in 1..=4 {
                let to = at(from - f64::from(k) * 8.0);
                let _ = frame(&mut state, vec![egui::Event::PointerMoved(to)]);
            }
            assert_ne!(value(&state), start, "seen while dragging: {picture}");
            let _ = frame(&mut state, vec![button(at(from - 32.0), false)]);
            let _ = frame(&mut state, Vec::new());
            assert_eq!(
                state.doc.sketcher.editor().undo_len(),
                undo + 1,
                "one step: {picture}"
            );
            state.undo();
            assert_eq!(value(&state), start, "{picture}");
        }
    }

    fn frame_again(state: &mut AppState, settings: &mut Settings, ctx: &egui::Context) {
        let _ = ctx
            .run_ui(egui::RawInput::default(), |ui| {
                state.properties_ui(ui, settings);
            })
            .cleared();
    }

    /// The Inspector draws each context of design §2.1 without panicking:
    /// nothing selected (Document + current style), one curve, many
    /// curves; and the Document section's units switch is the setting.
    #[test]
    fn inspector_contexts_render() {
        let ctx = egui::Context::default();
        let mut state = AppState::default();
        let mut settings = Settings::default();
        let frame = |state: &mut AppState, settings: &mut Settings| {
            let _ = ctx
                .run_ui(egui::RawInput::default(), |ui| {
                    state.properties_ui(ui, settings);
                })
                .cleared();
        };
        frame(&mut state, &mut settings);
        let ids: Vec<EntityId> = state.doc.scene.items.iter().map(|i| i.id).collect();
        assert!(ids.len() > 2, "the demo has geometry");
        state.selection.items.set_all(ids.iter().copied().take(1));
        frame(&mut state, &mut settings);
        state.selection.items.set_all(ids.iter().copied());
        frame(&mut state, &mut settings);
        // A layer picked in the Browser is the subject when nothing is selected.
        state.clear_selection();
        state.view.browser_layer = Some(state.doc.active_layer);
        frame(&mut state, &mut settings);
        assert!(state.view.browser_layer.is_some());
        assert_eq!(settings.units, Units::Mm);
    }

    /// #362: changing alignment keeps the text block in place (its left
    /// edge doesn't jump), and Right ends the lines at the block's right.
    #[test]
    #[allow(clippy::expect_used)]
    fn changing_alignment_keeps_the_text_in_place() {
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        use locus_text::Align;
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::Text);
        c.tools.text_settings.content = "ab
abcd"
            .to_owned();
        c.tool_event(
            ToolEvent::Click(Pick::free(Vec2::new(10.0, 5.0))),
            None,
            Units::Mm,
        );
        c.close_text_dialog();
        let doc = c.doc.sketcher.document();
        let id = doc
            .entities()
            .iter()
            .find(|(_, e)| matches!(e.geom, Geom::Text { .. }))
            .map(|(id, _)| id)
            .expect("a text");
        let before = doc.text_geometry(id).and_then(|g| g.bbox()).expect("bbox");
        let (stored, anchor, dir) = doc
            .text(id)
            .map(|(t, a, d)| (t.clone(), a, d))
            .expect("text");
        let right = stored
            .edited(&locus_text::BundledProvider, |t| t.align = Align::Right)
            .expect("relaid out");
        let cmd = c.text_edit_command(id, anchor, dir, &stored, right);
        assert!(c.apply_reporting(&cmd));
        let after = c
            .doc
            .sketcher
            .document()
            .text_geometry(id)
            .and_then(|g| g.bbox())
            .expect("bbox");
        assert!(
            (after.min.x - before.min.x).abs() < 0.05,
            "{before:?} -> {after:?}"
        );
        // The right edge moves only by the last glyph's side bearing.
        assert!(
            (after.max.x - before.max.x).abs() < 0.5,
            "{before:?} -> {after:?}"
        );
        assert_eq!(c.undo_label(), Some("Align text"));
    }

    /// #363: text switches between normal and construction both ways,
    /// through the Normal/Construction action (X) and the Inspector row.
    #[test]
    #[allow(clippy::expect_used)]
    fn text_toggles_between_normal_and_construction() {
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        for start_construction in [false, true] {
            let mut c = AppState::default();
            c.load(locus_doc::Document::new());
            c.doc.construction_linetype = start_construction;
            c.set_tool(Tool::Text);
            c.tools.text_settings.content = "Hi".to_owned();
            c.tool_event(ToolEvent::Click(Pick::free(Vec2::ZERO)), None, Units::Mm);
            c.close_text_dialog();
            let id = c
                .doc
                .sketcher
                .document()
                .entities()
                .iter()
                .find(|(_, e)| matches!(e.geom, Geom::Text { .. }))
                .map(|(id, _)| id)
                .expect("a text");
            let is_cons =
                |c: &AppState| c.doc.sketcher.document().entity(id).map(|e| e.construction);
            assert_eq!(is_cons(&c), Some(start_construction));
            c.selection.items.set_all([id]);
            let reg = crate::actions::Registry::default();
            let mut settings = Settings::default();
            let mut cx = crate::actions::Cx {
                state: &mut c,
                settings: &mut settings,
                plugins: None,
            };
            reg.run(reg.get("modify.construction").expect("X"), &mut cx);
            assert_eq!(is_cons(&c), Some(!start_construction));
            // The Inspector shows the row for a selected text.
            let ctx = egui::Context::default();
            let _ = ctx
                .run_ui(egui::RawInput::default(), |ui| {
                    c.properties_ui(ui, &mut settings);
                })
                .cleared();
            assert!(c.construction_toggle().is_some());
        }
    }

    #[test]
    fn kind_names_read_as_in_the_header() {
        let doc = crate::demo::sketch();
        let names: std::collections::BTreeSet<&str> = doc
            .entities()
            .iter()
            .map(|(_, e)| kind_name(&e.geom))
            .collect();
        assert!(names.contains("Line") && names.contains("Circle"));
    }

    /// Two points joined onto one end of a line, and the ids of the three.
    fn joined() -> (AppState, [EntityId; 3]) {
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        let mut add = |geom| {
            let cmd = locus_doc::Command::AddEntity {
                layer: locus_doc::Document::default_layer(),
                construction: false,
                style: Default::default(),
                geom,
            };
            c.doc.sketcher.apply(&cmd).unwrap().entities[0]
        };
        let point = |x, y| locus_doc::Geom::Point {
            pos: locus_geom::Vec2::new(x, y),
        };
        let (start, end) = (add(point(0.0, 0.0)), add(point(10.0, 0.0)));
        add(locus_doc::Geom::Line { start, end });
        let (p, q) = (add(point(10.0, 0.0)), add(point(10.0, 0.0)));
        for other in [p, q] {
            c.doc
                .sketcher
                .apply(&locus_doc::Command::AddConstraint {
                    constraint: locus_doc::Constraint::Coincident { a: other, b: end },
                })
                .unwrap();
        }
        c.rebuild();
        (c, [end, p, q])
    }

    /// What the Constraints section says for the selection.
    fn constraint_texts(c: &AppState) -> Vec<String> {
        let ctx = egui::Context::default();
        let out = ctx
            .run_ui(egui::RawInput::default(), |ui| {
                c.constraints_section(ui, Units::Mm);
            })
            .cleared();
        crate::testutil::texts_of(&out.shapes)
            .into_iter()
            .map(|t| t.0)
            .collect()
    }

    /// #1024: a join is listed and counted, in the Browser's words, each
    /// once.
    #[test]
    fn joins_are_listed_and_counted_in_the_browsers_words() {
        let (mut c, [end, p, _]) = joined();
        let doc = c.doc.sketcher.document();
        let words: Vec<String> = doc
            .constraints()
            .values()
            .map(|k| crate::constrain::describe(doc, k, Units::Mm))
            .collect();
        assert_eq!(words.len(), 2);
        for (picked, want) in [
            (vec![p], &words[..1]),
            (vec![end], &words[..]),
            (vec![end, p], &words[..]),
        ] {
            c.selection.items.set_all(picked);
            let said = constraint_texts(&c);
            assert!(said.contains(&want.len().to_string()), "{said:?}");
            let listed = said.join(" ");
            for w in want {
                assert_eq!(listed.matches(w.as_str()).count(), 1, "{w} in {said:?}");
            }
        }
    }

    /// What the change does to ordinary shapes: a rectangle's corners are
    /// one point each, so nothing new is listed for it.
    #[test]
    fn a_rectangle_gains_no_joins() {
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(crate::tools::Tool::RectCorner);
        for p in [(0.0, 0.0), (20.0, 10.0)] {
            c.tool_event(
                crate::tool::ToolEvent::Click(crate::tools::Pick::free(locus_geom::Vec2::new(
                    p.0, p.1,
                ))),
                None,
                Units::Mm,
            );
        }
        c.set_tool(crate::tools::Tool::Select);
        let kinds: Vec<_> = c
            .doc
            .sketcher
            .document()
            .constraints()
            .values()
            .map(|k| k.name())
            .collect();
        assert!(!kinds.contains(&"coincident"), "{kinds:?}");
        c.select_all();
        let said = constraint_texts(&c);
        assert_eq!(said[1], "4", "{said:?}");
    }

    /// A shape drawn by `tool`, clicked out, with everything selected.
    fn all_of(tool: crate::tools::Tool) -> AppState {
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(tool);
        for (x, y) in [(0.0, 0.0), (20.0, 0.0), (0.0, 10.0), (0.0, 12.0)] {
            let at = crate::tools::Pick::free(locus_geom::Vec2::new(x, y));
            c.tool_event(crate::tool::ToolEvent::Click(at), None, Units::Mm);
            if !c.doc.sketcher.document().constraints().is_empty() {
                break;
            }
        }
        c.set_tool(crate::tools::Tool::Select);
        c.rebuild();
        c.select_all();
        c
    }

    /// #1024: an ellipse's own scaled offsets stay out, and a slot gains
    /// nothing.
    #[test]
    fn an_ellipse_and_a_slot_say_what_they_did() {
        let mut c = all_of(crate::tools::Tool::Ellipse);
        let said = constraint_texts(&c);
        assert_eq!(said[1..], ["3", "Midpoint · Midpoint · Perpendicular"]);
        let centre = c
            .doc
            .sketcher
            .document()
            .entities()
            .iter()
            .find(|(_, e)| matches!(e.geom, locus_doc::Geom::Point { .. }))
            .map(|(id, _)| id);
        c.selection.items.set_all(centre);
        assert_eq!(constraint_texts(&c)[1..], ["2", "Midpoint · Midpoint"]);
        let said = constraint_texts(&all_of(crate::tools::Tool::Slot));
        assert_eq!(said[1], "5", "{said:?}");
    }
}

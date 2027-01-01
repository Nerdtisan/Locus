// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Parameters panel (#171; SPEC §5): named values usable in dimensions.
//!
//! Every action is a `Sketcher` command, so each is one undo step. Text is
//! held in a draft while a box has focus and committed when focus leaves it,
//! so typing is not one undo step per keystroke.

use crate::state::AppState;
use crate::theme::{DragStep, Edit};
use egui::{TextEdit, Ui};
use locus_doc::Command;
use std::collections::BTreeMap;

/// Transient panel state (never part of the document, SPEC §11).
#[derive(Debug, Default)]
pub struct ParametersView {
    new_name: String,
    new_expr: String,
    /// Text being edited: (parameter, 0 = name / 1 = expression) → draft.
    drafts: BTreeMap<(String, u8), String>,
}

pub(crate) fn trimmed(v: f64) -> String {
    let s = format!("{v:.4}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

impl ParametersView {
    /// Draw the pane. Transient state is dropped when another document loads.
    pub fn ui(&mut self, ui: &mut Ui, app: &mut AppState) {
        let mut cmds: Vec<Command> = Vec::new();
        {
            let doc = app.doc.sketcher.document();
            let st = &mut *self;
            ui.label("Name a value once, use it in any dimension: material * 2 + 0.2");
            ui.separator();
            if doc.parameters().is_empty() {
                ui.weak("No parameters yet.");
            }
            for (name, p) in doc.parameters() {
                // Rows are known by name: a rename taken on the press (#1070)
                // reorders them, and the release must not act on another row.
                ui.push_id(name, |ui| {
                    ui.horizontal(|ui| {
                        let mut field = |ui: &mut Ui, which: u8, current: &str, width: f32| {
                            let key = (name.clone(), which);
                            let mut text = st
                                .drafts
                                .get(&key)
                                .cloned()
                                .unwrap_or_else(|| current.to_owned());
                            let r = ui.add(TextEdit::singleline(&mut text).desired_width(width));
                            let part = if which == 0 { "name" } else { "value" };
                            let r = crate::theme::named(r, &format!("Parameter {name}, {part}"));
                            if r.has_focus() || r.changed() {
                                st.drafts.insert(key.clone(), text.clone());
                            }
                            // A value (not a name) can be dragged: one edit (#588).
                            let drag = (which == 1)
                                .then(|| {
                                    let step = DragStep::length(crate::settings::Units::Mm, -1e6);
                                    crate::theme::drag_text(ui, &r, &mut text, step)
                                })
                                .flatten();
                            if let Some(Edit::Live(_)) = drag {
                                st.drafts.insert(key.clone(), text.clone());
                            }
                            if r.lost_focus() || matches!(drag, Some(Edit::Done(_))) {
                                st.drafts.remove(&key);
                                // Esc puts it back as it was (#517).
                                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                                    return None;
                                }
                                if text != current {
                                    return Some(text);
                                }
                            }
                            None
                        };
                        if let Some(to) = field(ui, 0, name, 90.0) {
                            cmds.push(Command::RenameParameter {
                                from: name.clone(),
                                to,
                            });
                        }
                        ui.label("=");
                        if let Some(expr) = field(ui, 1, &p.expr, 140.0) {
                            cmds.push(Command::SetParameter {
                                name: name.clone(),
                                expr,
                            });
                        }
                        ui.weak(format!("→ {}", trimmed(p.value)));
                        if ui
                            .small_button("✖")
                            .on_hover_text("Delete (refused while in use)")
                            .clicked()
                        {
                            cmds.push(Command::RemoveParameter { name: name.clone() });
                        }
                    });
                });
            }
            ui.separator();
            ui.horizontal(|ui| {
                let r = ui.add(
                    TextEdit::singleline(&mut st.new_name)
                        .hint_text("name")
                        .desired_width(90.0),
                );
                crate::theme::named(r, "New parameter name");
                ui.label("=");
                let r = ui.add(
                    TextEdit::singleline(&mut st.new_expr)
                        .hint_text("expression")
                        .desired_width(140.0),
                );
                let r = crate::theme::named(r, "New parameter value");
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let ready = !st.new_name.trim().is_empty() && !st.new_expr.trim().is_empty();
                if (ui
                    .add_enabled(ready, egui::Button::new("+ Add"))
                    .on_disabled_hover_text("Give it a name and an expression")
                    .clicked()
                    || enter)
                    && ready
                {
                    cmds.push(Command::SetParameter {
                        name: st.new_name.trim().to_owned(),
                        expr: st.new_expr.trim().to_owned(),
                    });
                    st.new_name.clear();
                    st.new_expr.clear();
                }
            });
        }
        for cmd in &cmds {
            app.apply_reporting(cmd);
        }
    }
}

// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Browser's Objects list (#642 stage 5): every object in the drawing as
//! a named row, grouped by layer, so a screen reader or a keyboard user can
//! learn what is drawn and pick it without the canvas. It is the text model
//! of the drawing; the canvas stays the picture.
//!
//! The rows follow the canvas selection both ways. Only the rows in view are
//! built (`show_rows`), and the row list is rebuilt only when the scene is,
//! so a file with 10 000 objects stays fast (§6.2.1).

use crate::settings::Units;
use crate::state::AppState;
use egui::Ui;
use locus_doc::{EntityId, EntityKind, LayerId};

/// One line of the list: a layer's heading, or an object under it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    Layer(LayerId),
    Object(EntityId),
}

/// The list's cached rows, keyed on the scene they were built from.
#[derive(Default)]
pub struct ObjectsView {
    stamp: Option<u64>,
    rows: Vec<Row>,
    objects: usize,
    /// The selection the list last showed: a change that did not come from
    /// a click in the list scrolls it to the selected object, once.
    seen: Vec<EntityId>,
    /// Where the list was scrolled to and how tall it is, from last frame.
    view: (f32, f32),
}

/// The objects as the list and the drawing summary count them: what `]`
/// walks, minus the end points and centres that belong to a line, circle or
/// arc (they are reached with Ctrl+]), and each object once.
pub(crate) fn objects(state: &AppState) -> Vec<EntityId> {
    let mut seen = std::collections::HashSet::new();
    state
        .doc
        .scene
        .items
        .iter()
        .filter(|i| !i.owned_point && !i.derived_point && i.handle.is_none())
        .map(|i| i.id)
        .filter(|id| seen.insert(*id))
        .collect()
}

/// "Line 6, 40.000 mm": what an object is and its main size.
pub(crate) fn label(state: &AppState, id: EntityId, units: Units) -> String {
    let doc = state.document();
    let name = crate::constrain::entity_name(doc, id);
    let size = match doc.entity(id).map(|e| e.geom.kind()) {
        Some(EntityKind::Line) => doc.line(id).map(|l| units.format_len(l.length())),
        Some(EntityKind::Circle) => doc
            .circle(id)
            .map(|c| format!("diameter {}", units.format_len(c.radius * 2.0))),
        Some(EntityKind::Arc) => doc
            .arc(id)
            .map(|a| format!("radius {}", units.format_len(a.radius()))),
        Some(EntityKind::Bezier) => doc.cubic(id).map(|c| units.format_len(c.length())),
        Some(EntityKind::Text) => doc.text(id).map(|(t, ..)| format!("\"{}\"", t.content)),
        Some(EntityKind::Point) => doc
            .point_pos(id)
            .map(|p| format!("{}, {}", units.format_len(p.x), units.format_len(p.y))),
        None => None,
    };
    match size {
        Some(s) => format!("{name}, {s}"),
        None => name,
    }
}

fn pick_key() -> egui::Id {
    egui::Id::unique("objects-list-pick")
}

/// The Objects list just changed the selection: the row itself says
/// "selected", so [`picked_here`] lets the status line skip saying it too.
fn note_pick(ctx: &egui::Context) {
    let now = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(pick_key(), now));
}

/// Was the selection changed by the Objects list in the last few frames?
pub(crate) fn picked_here(ctx: &egui::Context) -> bool {
    let now = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<u64>(pick_key()))
        .is_some_and(|at| now.saturating_sub(at) <= 3)
}

/// What is selected, said in words: "Nothing selected", "Line 6 selected",
/// "3 selected: Line 6, Circle 7 and 1 more".
/// "1 region selected", "24 regions selected".
pub(crate) fn regions_selected_text(n: usize) -> String {
    format!("{n} {} selected", if n == 1 { "region" } else { "regions" })
}

pub(crate) fn selection_text(state: &AppState) -> String {
    let doc = state.document();
    let ids: Vec<EntityId> = state.selection.items.iter().collect();
    let regions = state.selection.regions.selected.len();
    match ids.len() {
        // "24 regions selected" (#817).
        0 if regions > 0 => regions_selected_text(regions),
        0 => "Nothing selected".to_owned(),
        1 => format!("{} selected", crate::constrain::entity_name(doc, ids[0])),
        n => {
            // Shapes before points: "Line 4, Circle 7 and 3 more" tells more
            // than the end points that Select all also picks up.
            let is_point = |id: &&EntityId| {
                doc.entity(**id)
                    .is_some_and(|e| e.geom.kind() == EntityKind::Point)
            };
            let (points, shapes): (Vec<&EntityId>, Vec<&EntityId>) =
                ids.iter().partition(|id| is_point(id));
            // Only when nothing but points is selected are points named.
            let from = if shapes.is_empty() { points } else { shapes };
            let names: Vec<String> = from
                .into_iter()
                .take(3)
                .map(|id| crate::constrain::entity_name(doc, *id))
                .collect();
            let more = n - names.len();
            if more == 0 {
                format!("{n} selected: {}", names.join(", "))
            } else {
                format!("{n} selected: {} and {more} more", names.join(", "))
            }
        }
    }
}

/// One sentence about the whole drawing, for the canvas's description:
/// "12 objects, 3 closed regions, fully constrained, 240 by 160 mm".
pub(crate) fn drawing_summary(state: &AppState, units: Units) -> String {
    let n = objects(state).len();
    let regions = state.region_count();
    let plural =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut parts = vec![plural(n, "object", "objects")];
    if regions > 0 {
        parts.push(plural(regions, "closed region", "closed regions"));
    }
    let st = state.doc.sketcher.state();
    parts.push(match st.status {
        locus_doc::Status::FullyConstrained => "fully constrained".to_owned(),
        locus_doc::Status::UnderConstrained => format!("{} degrees of freedom", st.dof),
        _ => state.solve_summary(),
    });
    let mut bounds: Option<locus_geom::bbox::Aabb> = None;
    for i in state.doc.scene.items.iter().filter(|i| !i.derived_point) {
        bounds = Some(bounds.map_or(i.bbox, |b| b.union(i.bbox)));
    }
    if let Some(b) = bounds.filter(|b| b.width() > 0.0 || b.height() > 0.0) {
        parts.push(format!(
            "{} by {}",
            units.format_len(b.width()),
            units.format_len(b.height())
        ));
    }
    parts.join(", ")
}

impl ObjectsView {
    /// The rows for the current scene, rebuilt only when it changed.
    fn rows(&mut self, state: &AppState) -> &[Row] {
        if self.stamp != Some(state.doc.scene_stamp) {
            let doc = state.document();
            let ids = objects(state);
            self.objects = ids.len();
            let mut by_layer: std::collections::BTreeMap<LayerId, Vec<EntityId>> =
                std::collections::BTreeMap::new();
            for id in ids {
                if let Some(e) = doc.entity(id) {
                    by_layer.entry(e.layer).or_default().push(id);
                }
            }
            self.rows.clear();
            for (layer, ids) in by_layer {
                self.rows.push(Row::Layer(layer));
                self.rows.extend(ids.into_iter().map(Row::Object));
            }
            self.stamp = Some(state.doc.scene_stamp);
        }
        &self.rows
    }

    /// How many objects the list has (the section badge).
    pub fn count(&mut self, state: &AppState) -> usize {
        self.rows(state);
        self.objects
    }

    /// Draw the list. A click selects the object (Ctrl or Shift adds it to
    /// or takes it from the selection), as a click on the canvas does.
    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState, units: Units) {
        let rows: Vec<Row> = self.rows(state).to_vec();
        if rows.is_empty() {
            ui.weak("Nothing drawn yet.");
            return;
        }
        // `show_rows` takes the row without the spacing and adds it itself.
        let row = ui.text_style_height(&egui::TextStyle::Body);
        let height = row + ui.spacing().item_spacing.y;
        let mut clicked: Option<(EntityId, bool)> = None;
        // The canvas (or ] / [) changed the selection: show the first
        // selected object, unless it is already in view (#642 stage 5).
        let now: Vec<EntityId> = state.selection.items.iter().collect();
        let mut area = egui::ScrollArea::vertical()
            .id_salt("objects-list")
            .max_height(260.0)
            .auto_shrink([false, true]);
        if now != self.seen {
            if let Some(at) = rows
                .iter()
                .position(|r| matches!(r, Row::Object(id) if now.contains(id)))
            {
                let (top, tall) = self.view;
                let y = at as f32 * height;
                if y < top || y + height > top + tall {
                    area = area.vertical_scroll_offset((y - (tall - height) / 2.0).max(0.0));
                }
            }
            self.seen = now;
        }
        let out = area.show_rows(ui, row, rows.len(), |ui, range| {
            for row in &rows[range] {
                match *row {
                    Row::Layer(l) => {
                        let name = state
                            .document()
                            .layer(l)
                            .map_or_else(|| "Layer".to_owned(), |l| l.name.clone());
                        ui.weak(name);
                    }
                    Row::Object(id) => {
                        let selected = state.selection.items.contains(id);
                        let text = label(state, id, units);
                        let layer = state
                            .document()
                            .entity(id)
                            .and_then(|e| state.document().layer(e.layer))
                            .map(|l| l.name.clone())
                            .unwrap_or_default();
                        let r = ui.selectable_label(selected, &text);
                        let full = format!("{text}, {layer}");
                        r.widget_info(|| {
                            egui::WidgetInfo::selected(egui::Role::ListItem, true, selected, &full)
                        });
                        let r = crate::theme::named(r, &full);
                        // egui reports `selected` as a toggle, which a screen
                        // reader reads as "checked"; a list item is selected
                        // or not (#642).
                        r.ctx.accesskit_node_builder(r.id, |n| {
                            n.clear_toggled();
                            n.set_selected(selected);
                        });
                        if r.clicked() {
                            let m = crate::theme::modifiers_at_click(ui);
                            let add = m.command || m.shift;
                            clicked = Some((id, add));
                        }
                    }
                }
            }
        });
        self.view = (out.state.clamped_offset().y, out.inner_rect.height());
        if let Some((id, add)) = clicked {
            let mut now: Vec<EntityId> = state.selection.items.iter().collect();
            if !add {
                now = vec![id];
            } else if let Some(at) = now.iter().position(|x| *x == id) {
                now.remove(at);
            } else {
                now.push(id);
            }
            // The list made this change: it does not scroll to it, and the
            // row says it is selected, so the status bar stays quiet (#642).
            note_pick(ui.ctx());
            self.seen = now.clone();
            state.selection.items.set_all(now);
            state.selection.regions.selected.clear();
            state.rebuild();
        }
    }
}

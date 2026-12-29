// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Browser's Objects list (#642 stage 5): every object in the drawing as
//! a named row, grouped by layer, so a screen reader or a keyboard user can
//! learn what is drawn and pick it without the canvas. It is the text model
//! of the drawing; the canvas stays the picture.
//!
//! The rows follow the canvas selection both ways. Only the rows in view are
//! built (`show_rows`), and the row list is rebuilt only when the scene is,
//! so a file with 10 000 objects stays fast (§6.2.1).
//!
//! Because off-screen rows don't exist, the list is one Tab stop with a cursor
//! of its own (#842): the arrows, Page Up / Down, Home and End walk every
//! object, scrolling as they go. A screen reader is told the whole list's
//! size, each row's place in it and which row the cursor is on.

use crate::settings::Units;
use crate::state::AppState;
use egui::accesskit::{Action, Role};
use egui::{Id, Key, Modifiers, Sense, Ui, UiBuilder};
use locus_doc::{EntityId, EntityKind, LayerId};

/// The list scrolls beyond this height.
const LIST_HEIGHT: f32 = 260.0;

/// One line of the list: a layer's heading, or an object under it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    Layer(LayerId),
    /// An object and its place among the objects, headings not counted.
    Object(EntityId, usize),
}

/// The list's cached rows, keyed on the scene they were built from.
#[derive(Default)]
pub struct ObjectsView {
    stamp: Option<u64>,
    rows: Vec<Row>,
    /// Each object's line in `rows`, by its place among the objects.
    lines: Vec<usize>,
    /// The keyboard's row (#842): the object, or none once it has gone.
    cursor: Option<EntityId>,
    /// The cursor's place, kept when its object goes, so that the next
    /// arrow press carries on from there.
    at: usize,
    /// The last pass in which the list had the keyboard focus. A pass
    /// number, so that a list that was not drawn does not count.
    had_focus: Option<u64>,
    /// A row was clicked and nothing outside the list since.
    armed: bool,
    /// Passes left in which to keep the list scrolled into the pane, after
    /// "Go to Objects list": its section may still be opening.
    reveal: u8,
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
    let now = crate::dialog::pass_nr(ctx);
    ctx.data_mut(|d| d.insert_temp(pick_key(), now));
}

/// Was the selection changed by the Objects list in the last few frames?
pub(crate) fn picked_here(ctx: &egui::Context) -> bool {
    let now = crate::dialog::pass_nr(ctx);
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
    for i in state.doc.scene.items.iter() {
        if i.derived_point || i.centre_of.is_some() {
            continue;
        }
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
    fn refresh(&mut self, state: &AppState) {
        if self.stamp != Some(state.doc.scene_stamp) {
            let doc = state.document();
            let ids = objects(state);
            let mut by_layer: std::collections::BTreeMap<LayerId, Vec<EntityId>> =
                std::collections::BTreeMap::new();
            for id in ids {
                if let Some(e) = doc.entity(id) {
                    by_layer.entry(e.layer).or_default().push(id);
                }
            }
            self.rows.clear();
            self.lines.clear();
            let mut found = None;
            for (layer, ids) in by_layer {
                self.rows.push(Row::Layer(layer));
                for id in ids {
                    let at = self.lines.len();
                    if self.cursor == Some(id) {
                        found = Some(at);
                    }
                    self.lines.push(self.rows.len());
                    self.rows.push(Row::Object(id, at));
                }
            }
            // A cursor whose object has gone (deleted, undone, hidden) is on
            // no row: never on another object unasked (#842).
            match found {
                Some(at) => self.at = at,
                None => {
                    self.cursor = None;
                    self.at = self.at.min(self.lines.len());
                }
            }
            self.stamp = Some(state.doc.scene_stamp);
        }
    }

    /// How many objects the list has (the section badge).
    pub fn count(&mut self, state: &AppState) -> usize {
        self.refresh(state);
        self.lines.len()
    }

    /// The object at a place among the objects.
    fn object(&self, at: usize) -> Option<EntityId> {
        match self.lines.get(at).and_then(|&line| self.rows.get(line)) {
            Some(Row::Object(id, _)) => Some(*id),
            _ => None,
        }
    }

    /// The focus has just arrived: the row it was last on, or else the first
    /// selected one, or else the first.
    fn enter(&mut self, state: &AppState) {
        if self.cursor.is_some() {
            return;
        }
        let selected = self.rows.iter().find_map(|r| match r {
            Row::Object(id, at) if state.selection.items.contains(*id) => Some(*at),
            _ => None,
        });
        self.at = selected.unwrap_or(0);
        self.cursor = self.object(self.at);
    }

    /// The list's own keys while it has the focus. Returns the row to bring
    /// into view and the pick asked for, if any.
    fn keys(&mut self, ui: &Ui, page: usize) -> (bool, Option<(EntityId, bool)>) {
        let Some(last) = self.lines.len().checked_sub(1) else {
            return (false, None);
        };
        let at = self.at.min(last);
        let gone = self.cursor.is_none();
        let (to, pick) = ui.input_mut(|i| {
            let mut hit = |m, k| i.consume_key(m, k);
            let none = Modifiers::NONE;
            let to = if hit(none, Key::ArrowDown) {
                Some(if gone { at } else { at + 1 })
            } else if hit(none, Key::ArrowUp) {
                Some(at.saturating_sub(1))
            } else if hit(none, Key::PageDown) {
                Some(at + page)
            } else if hit(none, Key::PageUp) {
                Some(at.saturating_sub(page))
            } else if hit(none, Key::Home) {
                Some(0)
            } else if hit(none, Key::End) {
                Some(last)
            } else {
                None
            };
            // As the mouse: plain picks the one, Ctrl or Shift adds or
            // takes away. The modified chords first: a plain match would
            // swallow Shift too.
            let mut pick = None;
            for key in [Key::Enter, Key::Space] {
                if hit(Modifiers::COMMAND, key) || hit(Modifiers::SHIFT, key) {
                    pick = Some(true);
                } else if hit(none, key) {
                    pick = Some(false);
                }
            }
            (to, pick)
        });
        if let Some(to) = to {
            self.at = to.min(last);
            self.cursor = self.object(self.at);
        }
        let pick = self.cursor.zip(pick);
        (to.is_some() || pick.is_some(), pick)
    }

    /// Draw the list. A click selects the object (Ctrl or Shift adds it to
    /// or takes it from the selection), as a click on the canvas does; so do
    /// Enter and Space on the cursor's row.
    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState, units: Units) {
        self.refresh(state);
        let count = self.lines.len();
        if self.rows.is_empty() {
            ui.weak("Nothing drawn yet.");
            self.had_focus = None;
            self.armed = false;
            state.view.list_delete = None;
            state.view.go_to_objects = false;
            return;
        }
        // Every line is this tall, headings too, or `show_rows` cannot say
        // where a row is. It takes the row without the spacing.
        let spacing = ui.spacing();
        let row = (ui.text_style_height(&egui::TextStyle::Body) + 2.0 * spacing.button_padding.y)
            .max(spacing.interact_size.y);
        let pitch = row + spacing.item_spacing.y;
        let tall = if self.view.1 > 0.0 {
            self.view.1
        } else {
            LIST_HEIGHT
        };

        let list = ui.make_persistent_id("objects-listbox");
        if std::mem::take(&mut state.view.go_to_objects) {
            ui.memory_mut(|m| m.request_focus(list));
            self.reveal = 30;
        }
        crate::theme::no_focus_ring(ui.ctx(), list);
        let focused = ui.memory(|m| m.has_focus(list));
        let mut follow = false;
        let mut pick: Option<(EntityId, bool)> = None;
        let pass = crate::dialog::pass_nr(ui.ctx());
        if focused {
            if self.had_focus.is_none_or(|p| p + 1 < pass) {
                self.enter(state);
                follow = true;
            }
            // The arrows are the list's, or egui would move the focus away
            // with them. Tab is not: the list is one stop.
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    list,
                    egui::EventFilter {
                        vertical_arrows: true,
                        horizontal_arrows: true,
                        escape: true,
                        ..Default::default()
                    },
                );
            });
            let (moved, chosen) = self.keys(ui, ((tall / pitch) as usize).max(1));
            follow |= moved;
            pick = chosen;
            // Esc goes back to the drawing, and only that: a shape half
            // drawn and the selection stay as they are (#842).
            if state.marking().is_none()
                && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
            {
                state.view.focus_canvas = true;
                ui.memory_mut(|m| m.surrender_focus(list));
                ui.ctx().request_repaint();
            }
        }
        self.had_focus = focused.then_some(pass);
        if focused {
            // The list's id has no widget of its own for the pane to find.
            state.view.browser_focus = Some(pass);
        }

        // The canvas (or ] / [) changed the selection: show the first
        // selected object, unless it is already in view (#642 stage 5).
        let now: Vec<EntityId> = state.selection.items.iter().collect();
        let mut offset = None;
        if now != self.seen {
            if let Some(line) = self
                .rows
                .iter()
                .position(|r| matches!(r, Row::Object(id, _) if now.contains(id)))
            {
                let (top, tall) = self.view;
                let y = line as f32 * pitch;
                if y < top || y + row > top + tall {
                    offset = Some((y - (tall - row) / 2.0).max(0.0));
                }
            }
            self.seen = now;
        }
        if follow && let Some(&line) = self.lines.get(self.at) {
            let y = line as f32 * pitch;
            // The first row of a layer brings its heading with it.
            let head = match line.checked_sub(1).and_then(|l| self.rows.get(l)) {
                Some(Row::Layer(_)) => y - pitch,
                _ => y,
            };
            let top = self.view.0;
            if head < top {
                offset = Some(head);
            } else if y + row > top + tall {
                offset = Some(y + row - tall);
            }
        }

        let mut cursor_row: Option<Id> = None;
        let shown = ui.scope_builder(
            UiBuilder::new()
                .scope_id(list)
                .sense(Sense::focusable_noninteractive()),
            |ui| {
                // Before the rows, so that they sit inside it in the tree.
                ui.ctx().accesskit_node_builder(list, |n| {
                    n.set_role(Role::ListBox);
                    n.set_label("Objects list");
                    n.set_size_of_set(count);
                    n.set_multiselectable();
                    n.add_action(Action::Focus);
                });
                let mut area = egui::ScrollArea::vertical()
                    .id_salt("objects-list")
                    .max_height(LIST_HEIGHT)
                    .auto_shrink([false, true]);
                if let Some(y) = offset {
                    area = area.vertical_scroll_offset(y);
                }
                area.show_rows(ui, row, self.rows.len(), |ui, range| {
                    for line in &self.rows[range] {
                        match *line {
                            Row::Layer(l) => {
                                let name = state
                                    .document()
                                    .layer(l)
                                    .map_or_else(|| "Layer".to_owned(), |l| l.name.clone());
                                ui.allocate_ui_with_layout(
                                    egui::vec2(ui.available_width(), row),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.set_min_height(row);
                                        ui.add(egui::Label::new(egui::RichText::new(name).weak()));
                                    },
                                );
                            }
                            Row::Object(id, at) => {
                                let selected = state.selection.items.contains(id);
                                let text = label(state, id, units);
                                let layer = state
                                    .document()
                                    .entity(id)
                                    .and_then(|e| state.document().layer(e.layer))
                                    .map(|l| l.name.clone())
                                    .unwrap_or_default();
                                let full = format!("{text}, {layer}");
                                // Clickable but no Tab stop, and the id is the
                                // object's, so scrolling doesn't hand it on.
                                let r = ui
                                    .scope_builder(
                                        UiBuilder::new().scope_id(list.with(("row", id))),
                                        |ui| {
                                            ui.add(
                                                egui::Button::selectable(selected, &text)
                                                    .sense(Sense::CLICK)
                                                    .min_size(egui::vec2(0.0, row))
                                                    .truncate(),
                                            )
                                        },
                                    )
                                    .inner;
                                r.widget_info(|| {
                                    egui::WidgetInfo::selected(
                                        Role::ListBoxOption,
                                        true,
                                        selected,
                                        &full,
                                    )
                                });
                                let r = crate::theme::named(r, &full);
                                // egui reports `selected` as a toggle, which a
                                // screen reader reads as "checked"; a list item
                                // is selected or not (#642).
                                r.ctx.accesskit_node_builder(r.id, |n| {
                                    n.clear_toggled();
                                    n.set_selected(selected);
                                    n.set_position_in_set(at);
                                    n.add_action(Action::Focus);
                                });
                                // A screen reader asked for this row's focus:
                                // the list holds it, with the cursor here.
                                if ui.input(|i| i.has_accesskit_action_request(r.id, Action::Focus))
                                {
                                    self.cursor = Some(id);
                                    self.at = at;
                                    ui.memory_mut(|m| m.request_focus(list));
                                }
                                if self.cursor == Some(id) {
                                    cursor_row = Some(r.id);
                                    if focused && crate::theme::window_in_use(ui.ctx()) {
                                        crate::theme::paint_ring(
                                            ui.painter(),
                                            r.rect,
                                            crate::theme::RingSide::Inside,
                                        );
                                    }
                                }
                                if r.clicked() {
                                    let m = crate::theme::modifiers_at_click(ui);
                                    pick = Some((id, m.command || m.shift));
                                    self.armed = true;
                                    self.cursor = Some(id);
                                    self.at = at;
                                }
                            }
                        }
                    }
                })
            },
        );
        shown
            .response
            .widget_info(|| egui::WidgetInfo::labeled(Role::ListBox, true, "Objects list"));
        if self.reveal > 0 {
            self.reveal -= 1;
            ui.scroll_to_rect(shown.response.rect, None);
            ui.ctx().request_repaint();
        }
        // What the list takes up. The scroll area's inner rect is its full
        // height even with two rows in it, over the sections below.
        let box_ = shown.response.rect;
        let out = shown.inner;
        self.view = (out.state.clamped_offset().y, out.inner_rect.height());
        let has_focus = ui.memory(|m| m.has_focus(list));
        // A click on a row does not take the focus (the tool keys must keep
        // working), so remember it for Delete until something else is used.
        let area = box_.intersect(ui.clip_rect());
        let pressed_outside = ui.input(|i| {
            i.pointer.any_pressed() && i.pointer.interact_pos().is_none_or(|p| !area.contains(p))
        });
        let elsewhere = ui.memory(|m| m.focused().is_some_and(|f| f != list));
        self.armed &= !pressed_outside && !elsewhere;
        state.view.list_delete = (has_focus || self.armed).then_some(pass);
        if has_focus && crate::theme::window_in_use(ui.ctx()) {
            ui.painter().rect_stroke(
                box_,
                4.0,
                egui::Stroke::new(
                    crate::theme::FOCUS_RING,
                    ui.visuals().selection.stroke.color,
                ),
                egui::StrokeKind::Outside,
            );
            // Only a row that exists: scrolled away, the list itself has
            // the focus rather than some other object.
            if let Some(row) = cursor_row {
                ui.ctx().accesskit_node_builder(list, |n| {
                    n.set_active_descendant(row.accesskit_id());
                });
            }
        }
        if has_focus != focused {
            ui.ctx().request_repaint();
        }
        if let Some((id, add)) = pick {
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

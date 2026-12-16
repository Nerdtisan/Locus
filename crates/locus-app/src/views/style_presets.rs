// SPDX-License-Identifier: AGPL-3.0-or-later

//! The user's own dash and extra-stroke presets (#721, ADR 0020): saving,
//! renaming, reordering and deleting them in the library, and the controls
//! for it under the Style section's preset pictures.

use egui::Ui;
use locus_export::library::{LibDash, LibStrokes, MAX_DASHES, MAX_STROKE_PRESETS};
use locus_stroke::{Dash, StrokeLayer};
use serde::Serialize;

use crate::settings::MAX_PRESET_NAME;

/// What the two kinds of saved preset have in common.
pub(crate) trait Preset {
    /// What is saved, without its name.
    type Content: Clone + Serialize;
    const MAX: usize;
    fn new(uid: u64, name: String, content: Self::Content) -> Self;
    fn uid(&self) -> u64;
    fn name(&self) -> &str;
    fn set_name(&mut self, name: String);
}

impl Preset for LibDash {
    type Content = Dash;
    const MAX: usize = MAX_DASHES;
    fn new(uid: u64, name: String, dash: Dash) -> Self {
        Self { uid, name, dash }
    }
    fn uid(&self) -> u64 {
        self.uid
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn set_name(&mut self, name: String) {
        self.name = name;
    }
}

impl Preset for LibStrokes {
    type Content = Vec<StrokeLayer>;
    const MAX: usize = MAX_STROKE_PRESETS;
    fn new(uid: u64, name: String, strokes: Vec<StrokeLayer>) -> Self {
        Self { uid, name, strokes }
    }
    fn uid(&self) -> u64 {
        self.uid
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn set_name(&mut self, name: String) {
        self.name = name;
    }
}

/// The extra strokes a saved preset gives a line. They are kept and applied
/// in millimetres as they were set; scaling with the line's width, if it is
/// ever wanted, belongs in these two functions and nowhere else.
pub(crate) fn strokes_for(saved: &LibStrokes, _line_width: f64) -> Vec<StrokeLayer> {
    saved.strokes.clone()
}

/// The inverse of [`strokes_for`]: what is kept of a line's extra strokes.
pub(crate) fn strokes_to_keep(rows: &[StrokeLayer], _line_width: f64) -> Vec<StrokeLayer> {
    rows.to_vec()
}

/// `name` trimmed, if preset `but` (or a new one) may be called it.
fn usable<T: Preset>(
    list: &[T],
    builtin: &[&str],
    but: Option<u64>,
    name: &str,
) -> Result<String, &'static str> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Type a name for it.");
    }
    if name.chars().count() > MAX_PRESET_NAME || name.chars().any(char::is_control) {
        return Err("That name is too long or has characters that can't be used.");
    }
    let same = |other: &str| other.trim().to_lowercase() == name.to_lowercase();
    if builtin.iter().any(|b| same(b)) {
        return Err("A built-in preset has that name.");
    }
    if list.iter().any(|p| Some(p.uid()) != but && same(p.name())) {
        return Err("You already have a preset with that name.");
    }
    Ok(name.to_owned())
}

/// Adds `content` as preset `name`, after the ones there.
pub(crate) fn add<T: Preset>(
    list: &mut Vec<T>,
    builtin: &[&str],
    name: &str,
    content: T::Content,
) -> Result<(), &'static str> {
    let name = usable(list, builtin, None, name)?;
    if list.len() >= T::MAX {
        return Err("The library is full: delete a preset first.");
    }
    let taken: Vec<u64> = list.iter().map(Preset::uid).collect();
    let uid = crate::settings::content_uid(&(&name, &content), &taken);
    list.push(T::new(uid, name, content));
    Ok(())
}

pub(crate) fn rename<T: Preset>(
    list: &mut [T],
    builtin: &[&str],
    uid: u64,
    name: &str,
) -> Result<(), &'static str> {
    let name = usable(list, builtin, Some(uid), name)?;
    if let Some(p) = list.iter_mut().find(|p| p.uid() == uid) {
        p.set_name(name);
    }
    Ok(())
}

/// Moves the preset one place earlier or later, if there is a place.
pub(crate) fn shift<T: Preset>(list: &mut [T], uid: u64, later: bool) {
    let Some(i) = list.iter().position(|p| p.uid() == uid) else {
        return;
    };
    let to = if later {
        Some(i + 1).filter(|t| *t < list.len())
    } else {
        i.checked_sub(1)
    };
    if let Some(to) = to {
        list.swap(i, to);
    }
}

/// The controls' state between frames.
#[derive(Debug, Clone, Default)]
struct State {
    /// The name being typed for a new preset, while Save preset… is open.
    save: Option<String>,
    /// The new name being typed for the chosen preset.
    rename: Option<String>,
    /// The saved preset last clicked: its buttons show under the pictures.
    chosen: Option<u64>,
    /// Why the last Save or Rename wasn't done.
    refused: Option<&'static str>,
}

fn id(kind: &str) -> egui::Id {
    egui::Id::unique(("locus.style-presets", kind))
}

/// A saved preset was clicked: its buttons show from now on.
pub(crate) fn clicked(ui: &Ui, kind: &str, uid: u64) {
    let key = id(kind);
    let mut state: State = ui.data(|d| d.get_temp(key)).unwrap_or_default();
    state.chosen = Some(uid);
    state.rename = None;
    state.refused = None;
    ui.data_mut(|d| d.insert_temp(key, state));
}

/// A name box with its button and Cancel. `Some(true)` to go ahead,
/// `Some(false)` to give up.
fn name_box(ui: &mut Ui, id: egui::Id, name: &mut String, go: &str) -> Option<bool> {
    let mut answer = None;
    ui.horizontal_wrapped(|ui| {
        let r = ui.add(
            egui::TextEdit::singleline(name)
                .id(id)
                .hint_text("Name")
                .char_limit(MAX_PRESET_NAME)
                .desired_width(120.0),
        );
        let key = |k| r.lost_focus() && ui.input(|i| i.key_pressed(k));
        let (enter, esc) = (key(egui::Key::Enter), key(egui::Key::Escape));
        if ui.button(go).clicked() || enter {
            answer = Some(true);
        }
        if ui.button("Cancel").clicked() || esc {
            answer = Some(false);
        }
    });
    answer
}

/// Under a grid of presets: the chosen saved preset's Rename, Move and
/// Delete, and Save preset… for `current`. `none` says what to do first
/// when there is nothing to save.
pub(crate) fn controls<T: Preset>(
    ui: &mut Ui,
    kind: &str,
    list: &mut Vec<T>,
    builtin: &[&str],
    current: Option<T::Content>,
    none: &str,
) {
    let key = id(kind);
    let mut state: State = ui.data(|d| d.get_temp(key)).unwrap_or_default();
    let chosen = state.chosen.and_then(|u| {
        let i = list.iter().position(|p| p.uid() == u)?;
        Some((u, i, list[i].name().to_owned()))
    });
    if let Some((uid, i, name)) = chosen {
        if let Some(mut typed) = state.rename.take() {
            match name_box(ui, key.with("rename"), &mut typed, "Rename") {
                Some(true) => match rename(list, builtin, uid, &typed) {
                    Ok(()) => state.refused = None,
                    Err(why) => {
                        state.refused = Some(why);
                        state.rename = Some(typed);
                    }
                },
                Some(false) => state.refused = None,
                None => state.rename = Some(typed),
            }
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.weak(format!("{name}:"));
                if ui.small_button("Rename").clicked() {
                    state.rename = Some(name.clone());
                    state.save = None;
                    state.refused = None;
                }
                if ui
                    .add_enabled(i > 0, egui::Button::new("Move left").small())
                    .on_disabled_hover_text("It is the first of yours")
                    .clicked()
                {
                    shift(list, uid, false);
                }
                if ui
                    .add_enabled(i + 1 < list.len(), egui::Button::new("Move right").small())
                    .on_disabled_hover_text("It is the last of yours")
                    .clicked()
                {
                    shift(list, uid, true);
                }
                if ui
                    .small_button("Delete")
                    .on_hover_text("Remove it from your presets. Drawings that use it don't change")
                    .clicked()
                {
                    list.retain(|p| p.uid() != uid);
                    state.chosen = None;
                }
            });
        }
    }
    if let Some(mut typed) = state.save.take() {
        match (name_box(ui, key.with("save"), &mut typed, "Save"), current) {
            (Some(true), Some(content)) => match add(list, builtin, &typed, content) {
                Ok(()) => {
                    state.refused = None;
                    state.chosen = list.last().map(Preset::uid);
                }
                Err(why) => {
                    state.refused = Some(why);
                    state.save = Some(typed);
                }
            },
            // Cancelled, or what was to be saved is gone.
            (Some(_), _) | (None, None) => state.refused = None,
            (None, Some(_)) => state.save = Some(typed),
        }
    } else if ui
        .add_enabled(current.is_some(), egui::Button::new("Save preset…").small())
        .on_hover_text("Keep this in your library, to use in any drawing")
        .on_disabled_hover_text(none)
        .clicked()
    {
        state.save = Some(String::new());
        state.rename = None;
        state.refused = None;
        ui.memory_mut(|m| m.request_focus(key.with("save")));
    }
    if let Some(why) = state.refused {
        let warn = ui.visuals().warn_fg_color;
        ui.colored_label(warn, why);
    }
    ui.data_mut(|d| d.insert_temp(key, state));
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use locus_stroke::DashAlign;

    fn dash(on: f64) -> Dash {
        Dash::new(&[on, 2.0], 0.5, DashAlign::Exact).unwrap()
    }

    fn names(list: &[LibDash]) -> Vec<&str> {
        list.iter().map(|p| p.name.as_str()).collect()
    }

    fn three() -> Vec<LibDash> {
        let mut list = Vec::new();
        for n in ["A", "B", "C"] {
            add(&mut list, &[], n, dash(3.0)).unwrap();
        }
        list
    }

    #[test]
    fn a_preset_is_saved_after_the_others_with_a_uid_of_its_own() {
        let list = three();
        assert_eq!(names(&list), ["A", "B", "C"]);
        let uids: std::collections::BTreeSet<u64> = list.iter().map(|p| p.uid).collect();
        assert_eq!(uids.len(), 3);
        assert!(!uids.contains(&0));
    }

    #[test]
    fn blank_taken_and_built_in_names_are_refused() {
        let mut list = three();
        for name in ["", "  ", " a ", "Solid", &"x".repeat(99), "a\nb"] {
            assert!(
                add(&mut list, &["Solid"], name, dash(1.0)).is_err(),
                "{name:?}"
            );
        }
        assert_eq!(names(&list), ["A", "B", "C"]);
    }

    #[test]
    fn a_full_list_takes_no_more() {
        let mut list: Vec<LibDash> = (1..=MAX_DASHES as u64)
            .map(|u| LibDash::new(u, format!("p{u}"), dash(1.0)))
            .collect();
        assert!(add(&mut list, &[], "one more", dash(1.0)).is_err());
        assert_eq!(list.len(), MAX_DASHES);
    }

    #[test]
    fn renaming_keeps_the_uid_and_place() {
        let mut list = three();
        let uid = list[1].uid;
        rename(&mut list, &[], uid, " Fold ").unwrap();
        assert_eq!(names(&list), ["A", "Fold", "C"]);
        assert_eq!(list[1].uid, uid);
        // Its own name in other capitals is fine; another's isn't.
        rename(&mut list, &[], uid, "FOLD").unwrap();
        assert!(rename(&mut list, &[], uid, "c").is_err());
        assert!(rename(&mut list, &[], uid, "").is_err());
        assert_eq!(names(&list), ["A", "FOLD", "C"]);
    }

    #[test]
    fn presets_move_and_stop_at_both_ends() {
        let mut list = three();
        let (a, c) = (list[0].uid, list[2].uid);
        shift(&mut list, a, false);
        shift(&mut list, c, true);
        assert_eq!(names(&list), ["A", "B", "C"]);
        shift(&mut list, a, true);
        assert_eq!(names(&list), ["B", "A", "C"]);
        shift(&mut list, c, false);
        assert_eq!(names(&list), ["B", "C", "A"]);
    }

    /// #721: a stroke preset keeps the millimetres it was saved with,
    /// whatever the width of the line it goes on.
    #[test]
    fn a_stroke_preset_keeps_its_millimetres() {
        let rows = vec![StrokeLayer {
            offset: 2.5,
            width: 0.3,
            ..StrokeLayer::default()
        }];
        let saved = LibStrokes::new(1, "Rails".into(), strokes_to_keep(&rows, 0.4));
        assert_eq!(strokes_for(&saved, 4.0), rows);
    }
}

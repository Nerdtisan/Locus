// SPDX-License-Identifier: AGPL-3.0-or-later
//! Machine profiles (SPEC §7, #236, #238, #286): the list of choices,
//! importing a single profile `.json`, and the profile manager dialog
//! (M5 design §6.4).
//!
//! User profiles are JSON in app settings (owner decision; on the web that
//! is the browser storage eframe uses). Built-in presets are read-only but
//! can be duplicated. Imported files and stored settings are untrusted: the
//! model validates and bounds them, and a user profile may not reuse a
//! preset's id, so a preset can never be shadowed. A profile's id never
//! changes once made, because documents store it (§10).

use crate::settings::{MAX_USER_PROFILES, Settings};
use locus_doc::OperationKind;
use locus_export::MachineProfile;
use locus_export::profile::{self, Bed, MachineKind, Origin, ProfileUnits, is_builtin};

/// Presets first, then the user's own, in settings order.
pub(super) fn all(settings: &Settings) -> Vec<MachineProfile> {
    let mut v = profile::presets();
    v.extend(settings.library.machines.iter().cloned());
    v
}

/// Add (or replace, by id) an imported profile. Returns its id.
///
/// # Errors
/// A message safe to show: invalid file, preset id clash or too many profiles.
pub(super) fn import(text: &str, settings: &mut Settings) -> Result<String, String> {
    let p = MachineProfile::from_json(text)
        .map_err(|e| format!("Could not import the profile: {e}."))?;
    if is_builtin(&p.id) {
        return Err(
            "That profile uses the id of a built-in preset; change its id first.".to_owned(),
        );
    }
    let id = p.id.clone();
    match settings.library.machines.iter().position(|q| q.id == id) {
        Some(i) => settings.library.machines[i] = p,
        None if settings.library.machines.len() >= MAX_USER_PROFILES => {
            return Err("Too many user profiles.".to_owned());
        }
        None => settings.library.machines.push(p),
    }
    Ok(id)
}

/// A profile id from a display name: lower-case `a-z 0-9 -`, never empty,
/// at most 48 bytes (ids allow 64; room for a `-2` suffix).
fn slug(name: &str) -> String {
    let mut s = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            s.push(c);
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
        if s.len() >= 48 {
            break;
        }
    }
    let s = s.trim_end_matches('-').to_owned();
    if s.is_empty() {
        "profile".to_owned()
    } else {
        s
    }
}

/// An id based on `name` that no preset or user profile has.
fn unique_id(name: &str, settings: &Settings) -> String {
    let base = slug(name);
    let taken = |id: &str| is_builtin(id) || settings.library.machines.iter().any(|p| p.id == id);
    if !taken(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|id| !taken(id))
        .unwrap_or(base)
}

/// A name no other profile shows: "X copy", "X copy 2", …
fn unique_name(name: &str, settings: &Settings) -> String {
    let taken = |n: &str| all(settings).iter().any(|p| p.name == n);
    let stem: String = name.chars().take(profile::MAX_NAME_CHARS - 8).collect();
    let first = format!("{stem} copy");
    if !taken(&first) {
        return first;
    }
    (2..)
        .map(|n| format!("{stem} copy {n}"))
        .find(|n| !taken(n))
        .unwrap_or(first)
}

/// A new user profile copied from `src` (a preset or a user profile).
///
/// # Errors
/// When the user already has [`MAX_USER_PROFILES`].
fn duplicate(src: &MachineProfile, settings: &mut Settings) -> Result<String, String> {
    if settings.library.machines.len() >= MAX_USER_PROFILES {
        return Err("Too many user profiles.".to_owned());
    }
    let mut p = src.clone();
    p.name = unique_name(&src.name, settings);
    p.id = unique_id(&p.name, settings);
    let id = p.id.clone();
    settings.library.machines.push(p);
    Ok(id)
}

/// A blank user profile: SVG, millimetres, no bed.
fn new_profile(settings: &mut Settings) -> Result<String, String> {
    let blank = MachineProfile {
        id: String::new(),
        name: "My machine".to_owned(),
        format: "svg".to_owned(),
        units: ProfileUnits::Mm,
        machine: MachineKind::Generic,
        colours: Default::default(),
        bed: None,
        defaults: Default::default(),
        hairlines: Default::default(),
    };
    let id = duplicate(&blank, settings)?;
    // "My machine copy" reads oddly for the first new one.
    let free = !all(settings).iter().any(|p| p.name == blank.name);
    if free && let Some(p) = settings.library.machines.iter_mut().find(|p| p.id == id) {
        p.name.clone_from(&blank.name);
    }
    Ok(id)
}

/// Store an edited user profile. The id is the one it was made with.
///
/// # Errors
/// The validation message, or that the profile is a preset or gone.
fn store(draft: &MachineProfile, settings: &mut Settings) -> Result<(), String> {
    if is_builtin(&draft.id) {
        return Err("Built-in presets are read-only; duplicate it to edit.".to_owned());
    }
    draft
        .validate()
        .map_err(|e| format!("Can't save the profile: {e}."))?;
    match settings
        .library
        .machines
        .iter_mut()
        .find(|p| p.id == draft.id)
    {
        Some(p) => {
            *p = draft.clone();
            Ok(())
        }
        None => Err("That profile no longer exists.".to_owned()),
    }
}

/// What the manager asks its owner to do (file dialogs live in `FileIo`).
#[derive(Debug, PartialEq)]
pub(super) enum Request {
    /// Pick a `.json` to import.
    Import,
    /// Save this profile as a `.json`.
    Export(MachineProfile),
    /// A profile changed or went away: refresh anything showing it.
    Changed(String),
}

/// What the user asked for while edits were unsaved.
#[derive(Debug, Clone, PartialEq)]
enum Leave {
    /// Close the dialog.
    Close,
    /// Show this profile instead.
    Select(String),
}

/// The answer to "save your changes?".
#[derive(Debug, Clone, Copy)]
enum Answer {
    Save,
    Discard,
    Cancel,
}

/// The profile manager dialog's state (design §6.4).
#[derive(Debug, Default)]
pub(super) struct Manager {
    open: bool,
    /// The user just asked for it: bring it to the front (#712).
    front: bool,
    selected: Option<String>,
    /// The edits to the selected user profile, not yet saved.
    draft: Option<MachineProfile>,
    /// The draft differs from the saved profile.
    dirty: bool,
    /// Waiting to be told what to do with unsaved edits.
    leaving: Option<Leave>,
    /// Waiting for "Delete" to be confirmed.
    confirm_delete: bool,
    message: Option<String>,
}

impl Manager {
    pub(super) fn open(&mut self, select: Option<&str>) {
        self.open = true;
        self.front = true;
        if let Some(id) = select {
            self.select(id.to_owned());
        }
    }

    /// Edits not yet saved.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))] // no quit there
    pub(super) fn unsaved(&self) -> bool {
        self.dirty && self.draft.is_some()
    }

    /// Store the edits, for the quit prompt. On failure the dialog comes
    /// up saying why, and the edits stay.
    pub(super) fn save_edits(&mut self, settings: &mut Settings) -> bool {
        let Some(p) = &self.draft else { return true };
        match store(p, settings) {
            Ok(()) => {
                self.dirty = false;
                self.draft = None;
                true
            }
            Err(e) => {
                self.message = Some(e);
                self.open = true;
                self.front = true;
                false
            }
        }
    }

    /// An unsaved edit of the saved profile `p`.
    #[cfg(test)]
    pub(super) fn edit_for_test(&mut self, p: MachineProfile) {
        self.open(Some(&p.id));
        self.draft = Some(p);
        self.dirty = true;
    }

    /// Show `id`, asking first if that would drop unsaved edits.
    fn select(&mut self, id: String) {
        if self.dirty && self.selected.as_deref() != Some(id.as_str()) {
            self.leaving = Some(Leave::Select(id));
            self.front = true;
            return;
        }
        if self.selected.as_deref() != Some(id.as_str()) {
            self.draft = None;
        }
        self.selected = Some(id);
        self.confirm_delete = false;
    }

    /// Close, asking first if that would drop unsaved edits.
    fn close(&mut self) {
        if self.dirty {
            self.leaving = Some(Leave::Close);
            self.front = true;
            return;
        }
        self.open = false;
        self.draft = None;
        self.leaving = None;
        self.message = None;
    }

    /// Act on the answer to "save your changes?". A save that fails keeps
    /// the edits and asks again.
    fn answer(&mut self, answer: Answer, settings: &mut Settings, out: &mut Vec<Request>) {
        match answer {
            Answer::Cancel => {
                self.leaving = None;
                return;
            }
            Answer::Save => {
                let Some(p) = &self.draft else { return };
                if let Err(e) = store(p, settings) {
                    self.message = Some(e);
                    return;
                }
                out.push(Request::Changed(p.id.clone()));
                self.message = None;
            }
            Answer::Discard => {}
        }
        self.dirty = false;
        self.draft = None;
        match self.leaving.take() {
            Some(Leave::Close) => self.close(),
            Some(Leave::Select(id)) => self.select(id),
            None => {}
        }
    }

    /// The "save your changes?" line, while something waits on it.
    fn ask(&mut self, ui: &mut egui::Ui, settings: &mut Settings, out: &mut Vec<Request>) {
        if self.leaving.is_none() {
            return;
        }
        let Some(p) = &self.draft else {
            self.leaving = None;
            return;
        };
        let valid = p.validate().is_ok();
        let mut answer = None;
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!("Save your changes to \u{201c}{}\u{201d}?", p.name),
            );
            if ui.add_enabled(valid, egui::Button::new("Save")).clicked() {
                answer = Some(Answer::Save);
            }
            if ui.button("Discard").clicked() {
                answer = Some(Answer::Discard);
            }
            if ui.button("Cancel").clicked() {
                answer = Some(Answer::Cancel);
            }
        });
        ui.separator();
        if let Some(a) = answer {
            self.answer(a, settings, out);
        }
    }

    /// Imported from a file: select it.
    pub(super) fn imported(&mut self, id: String) {
        self.message = Some("Profile imported.".to_owned());
        self.select(id);
    }

    pub(super) fn error(&mut self, msg: String) {
        self.message = Some(msg);
    }

    /// Draw the dialog. Returns what the owner should do.
    pub(super) fn window(
        &mut self,
        ctx: &egui::Context,
        settings: &mut Settings,
        exporters: &locus_export::Registry,
    ) -> Vec<Request> {
        let mut out = Vec::new();
        if !self.open {
            return out;
        }
        let mut open = true;
        let mut esc = false;
        crate::dialog::Dialog::new("Machine profiles")
            .front(std::mem::take(&mut self.front))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([640.0, 460.0])
            .min_size([520.0, 320.0])
            .show(ctx, |ui| {
                esc = crate::dialog::closes(ui);
                if let Some(m) = &self.message {
                    ui.colored_label(ui.visuals().warn_fg_color, m);
                }
                self.ask(ui, settings, &mut out);
                ui.columns(2, |cols| {
                    self.list(&mut cols[0], settings, &mut out);
                    self.editor(&mut cols[1], settings, exporters, &mut out);
                });
            });
        // Esc closes it too (#517); unsaved edits ask first (#712), and Esc
        // on that question is its Cancel.
        if esc && self.leaving.is_some() {
            self.answer(Answer::Cancel, settings, &mut out);
        } else if !open || esc {
            self.close();
        }
        out
    }

    /// Left: user profiles, then presets (locked), and the actions.
    fn list(&mut self, ui: &mut egui::Ui, settings: &mut Settings, out: &mut Vec<Request>) {
        ui.strong("Your profiles");
        if settings.library.machines.is_empty() {
            ui.weak("None yet. Duplicate a preset or start a new one.");
        }
        let mut pick = None;
        for p in &settings.library.machines {
            let on = self.selected.as_deref() == Some(p.id.as_str());
            if ui.selectable_label(on, &p.name).clicked() {
                pick = Some(p.id.clone());
            }
        }
        ui.add_space(6.0);
        ui.strong("Built-in presets");
        for p in profile::presets() {
            let on = self.selected.as_deref() == Some(p.id.as_str());
            if ui
                .selectable_label(on, format!("{} (read-only)", p.name))
                .clicked()
            {
                pick = Some(p.id);
            }
        }
        if let Some(id) = pick {
            self.select(id);
        }
        ui.separator();
        let sel = self
            .selected
            .as_deref()
            .and_then(|id| profile::find(id, &settings.library.machines));
        let user = sel.as_ref().is_some_and(|p| !is_builtin(&p.id));
        ui.horizontal_wrapped(|ui| {
            if ui.button("New").clicked() {
                match new_profile(settings) {
                    Ok(id) => self.select(id),
                    Err(e) => self.message = Some(e),
                }
            }
            if ui
                .add_enabled(sel.is_some(), egui::Button::new("Duplicate"))
                .on_disabled_hover_text("Choose a profile first")
                .clicked()
                && let Some(src) = &sel
            {
                match duplicate(src, settings) {
                    Ok(id) => self.select(id),
                    Err(e) => self.message = Some(e),
                }
            }
            if ui
                .add_enabled(user, egui::Button::new("Delete"))
                .on_disabled_hover_text("Only your own profiles can be deleted")
                .clicked()
            {
                self.confirm_delete = true;
            }
            if ui.button("Import .json…").clicked() {
                out.push(Request::Import);
            }
            if ui
                .add_enabled(sel.is_some(), egui::Button::new("Export .json…"))
                .on_disabled_hover_text("Choose a profile first")
                .clicked()
                && let Some(p) = &sel
            {
                // Export what is saved, not unsaved edits.
                out.push(Request::Export(p.clone()));
            }
        });
        if self.confirm_delete
            && let Some(p) = sel.filter(|p| !is_builtin(&p.id))
        {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "Delete \u{201c}{}\u{201d}? This can't be undone.",
                    p.name
                ));
                if ui.button("Delete").clicked() {
                    settings.library.machines.retain(|q| q.id != p.id);
                    out.push(Request::Changed(p.id.clone()));
                    self.selected = None;
                    self.draft = None;
                    self.dirty = false;
                    self.leaving = None;
                    self.confirm_delete = false;
                }
                let kind = crate::dialog::Confirm::Destructive;
                if ui.button("Cancel").clicked() || crate::dialog::keys(ui, kind, false).is_some() {
                    self.confirm_delete = false;
                }
            });
        }
    }

    /// Right: the selected profile's fields. Presets show read-only.
    fn editor(
        &mut self,
        ui: &mut egui::Ui,
        settings: &mut Settings,
        exporters: &locus_export::Registry,
        out: &mut Vec<Request>,
    ) {
        let Some(id) = self.selected.clone() else {
            ui.weak("Select a profile.");
            return;
        };
        let Some(saved) = profile::find(&id, &settings.library.machines) else {
            self.selected = None;
            return;
        };
        let builtin = is_builtin(&id);
        if builtin {
            ui.horizontal(|ui| {
                ui.weak("Built-in preset: read-only.");
                if ui.button("Duplicate to edit").clicked() {
                    match duplicate(&saved, settings) {
                        Ok(id) => self.select(id),
                        Err(e) => self.message = Some(e),
                    }
                }
            });
        }
        let mut p = self
            .draft
            .clone()
            .filter(|d| d.id == id)
            .unwrap_or_else(|| saved.clone());
        // Above the fields, so they can't scroll out of sight (#712).
        if !builtin {
            let check = p.validate();
            ui.horizontal(|ui| {
                let dirty = p != saved;
                if ui
                    .add_enabled(dirty && check.is_ok(), egui::Button::new("Save"))
                    .on_disabled_hover_text("Nothing to save, or a field is wrong")
                    .clicked()
                {
                    match store(&p, settings) {
                        Ok(()) => {
                            out.push(Request::Changed(p.id.clone()));
                            self.message = None;
                        }
                        Err(e) => self.message = Some(e),
                    }
                }
                if ui
                    .add_enabled(dirty, egui::Button::new("Revert"))
                    .on_disabled_hover_text("Nothing has changed")
                    .clicked()
                {
                    p = saved.clone();
                }
            });
            if let Err(e) = &check {
                ui.colored_label(ui.visuals().error_fg_color, e.to_string());
            }
            ui.separator();
        }
        egui::ScrollArea::vertical()
            .id_salt("profile-editor")
            .show(ui, |ui| {
                crate::theme::follow_focus_in(ui, |ui| {
                    ui.add_enabled_ui(!builtin, |ui| fields(ui, &mut p, exporters));
                })
            });
        // What is saved now, after a Save above.
        let stored = profile::find(&id, &settings.library.machines).unwrap_or(saved);
        self.dirty = !builtin && p != stored;
        if !builtin {
            self.draft = Some(p);
        }
    }
}

/// Lengths are shown in the profile's own units (SPEC §4: stored as mm).
fn len_edit(ui: &mut egui::Ui, mm: &mut f64, units: ProfileUnits, max_mm: f64) {
    let (k, suffix, speed) = match units {
        ProfileUnits::Mm => (1.0, " mm", 0.1),
        ProfileUnits::Inch => (25.4, " in", 0.005),
    };
    let mut v = *mm / k;
    if ui
        .add(
            egui::DragValue::new(&mut v)
                .speed(speed)
                .range(0.0..=max_mm / k)
                .suffix(suffix)
                .max_decimals(4),
        )
        .changed()
    {
        *mm = v * k;
    }
}

/// An optional length: a checkbox, then the value.
fn opt_len(ui: &mut egui::Ui, label: &str, v: &mut Option<f64>, default: f64, units: ProfileUnits) {
    ui.horizontal(|ui| {
        let mut on = v.is_some();
        if crate::theme::checkbox(ui, &mut on, label).changed() {
            *v = on.then_some(default);
        }
        if let Some(x) = v {
            len_edit(ui, x, units, profile::MAX_DEFAULT_MM);
        }
    });
}

fn fields(ui: &mut egui::Ui, p: &mut MachineProfile, exporters: &locus_export::Registry) {
    egui::Grid::new("profile-fields")
        .num_columns(2)
        .spacing([12.0, 6.0])
        .show(ui, |ui| {
            ui.label("Name");
            ui.add(
                egui::TextEdit::singleline(&mut p.name)
                    .char_limit(profile::MAX_NAME_CHARS)
                    .desired_width(220.0),
            );
            ui.end_row();
            ui.label("Id");
            ui.weak(&p.id)
                .on_hover_text("Documents remember a profile by its id, so it never changes.");
            ui.end_row();
            ui.label("Format");
            let installed = exporters.get(&p.format).map(|e| e.name().to_owned());
            crate::theme::pick_one(
                crate::theme::FitsWindow::fits(egui::ComboBox::from_id_salt("profile-format"), ui)
                    .selected_text(
                        installed.unwrap_or_else(|| format!("{} (not installed)", p.format)),
                    ),
                ui,
                |ui| {
                    for e in exporters.iter() {
                        ui.selectable_value(&mut p.format, e.id().to_owned(), e.name());
                    }
                },
            );
            ui.end_row();
            ui.label("Machine");
            crate::theme::pick_one(
                crate::theme::FitsWindow::fits(egui::ComboBox::from_id_salt("profile-machine"), ui)
                    .selected_text(p.machine.name()),
                ui,
                |ui| {
                    for m in MachineKind::ALL {
                        ui.selectable_value(&mut p.machine, m, m.name());
                    }
                },
            )
            .response
            .on_hover_text(
                "Sets the operation new layers get and the operations layers can use (SPEC §7)",
            );
            ui.end_row();
            ui.label("Units");
            let units = [(ProfileUnits::Mm, "mm"), (ProfileUnits::Inch, "in")];
            if let Some(u) = crate::theme::segmented(ui, p.units, &units) {
                p.units = u;
            }
            ui.end_row();
        });
    ui.separator();
    let mut has_bed = p.bed.is_some();
    if crate::theme::checkbox(ui, &mut has_bed, "Bed").changed() {
        p.bed = has_bed.then_some(Bed {
            width_mm: 400.0,
            height_mm: 400.0,
            origin: Origin::TopLeft,
        });
    }
    if let Some(bed) = &mut p.bed {
        ui.horizontal(|ui| {
            ui.label("Size");
            len_edit(ui, &mut bed.width_mm, p.units, profile::MAX_BED_MM);
            ui.label("×");
            len_edit(ui, &mut bed.height_mm, p.units, profile::MAX_BED_MM);
        });
        ui.horizontal(|ui| {
            ui.label("Origin");
            // A 2 × 2 picker laid out as the bed is seen (design §6.4).
            egui::Grid::new("profile-origin").show(ui, |ui| {
                for row in [
                    [Origin::TopLeft, Origin::TopRight],
                    [Origin::BottomLeft, Origin::BottomRight],
                ] {
                    for o in row {
                        ui.selectable_value(&mut bed.origin, o, o.name())
                            .on_hover_text("The machine's zero, looking at the bed");
                    }
                    ui.end_row();
                }
            });
        });
    }
    ui.separator();
    ui.strong("Operations");
    egui::Grid::new("profile-ops")
        .num_columns(3)
        .striped(true)
        .show(ui, |ui| {
            ui.weak("");
            ui.weak("Colour");
            ui.weak("Hairline");
            ui.end_row();
            for op in OperationKind::ALL {
                if op == OperationKind::Reference {
                    continue; // never exported
                }
                ui.label(op.name());
                ui.horizontal(|ui| {
                    let mut on = p.colours.contains_key(&op);
                    if crate::theme::checkbox(ui, &mut on, "")
                        .on_hover_text("Unticked: the layer keeps its own colour")
                        .changed()
                    {
                        if on {
                            p.colours.insert(op, [0, 0, 0]);
                        } else {
                            p.colours.remove(&op);
                        }
                    }
                    if let Some(c) = p.colours.get_mut(&op) {
                        let sw = crate::theme::swatch(ui, c);
                        crate::theme::named(sw, &format!("{} colour", op.name()));
                    }
                });
                if op == OperationKind::Draw {
                    ui.weak("each object's own");
                } else {
                    let mut v = p.hairlines.get(&op).copied();
                    opt_len(ui, "", &mut v, 0.01, p.units);
                    match v {
                        Some(w) => p.hairlines.insert(op, w),
                        None => p.hairlines.remove(&op),
                    };
                }
                ui.end_row();
            }
        });
    ui.separator();
    ui.strong("Defaults for new layers");
    opt_len(ui, "Kerf", &mut p.defaults.kerf_mm, 0.1, p.units);
    opt_len(
        ui,
        "Blade offset",
        &mut p.defaults.blade_offset_mm,
        0.25,
        p.units,
    );
    opt_len(ui, "Pen width", &mut p.defaults.pen_width_mm, 0.3, p.units);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;

    #[test]
    fn import_adds_replaces_and_refuses_presets() {
        let mut s = Settings::default();
        let mut p = profile::find("generic-svg", &[]).unwrap();
        // A preset id is refused.
        assert!(import(&p.to_json().unwrap(), &mut s).is_err());
        p.id = "mine".into();
        assert_eq!(import(&p.to_json().unwrap(), &mut s).unwrap(), "mine");
        p.name = "Renamed".into();
        import(&p.to_json().unwrap(), &mut s).unwrap();
        assert_eq!(s.library.machines.len(), 1);
        assert_eq!(s.library.machines[0].name, "Renamed");
        assert_eq!(all(&s).last().unwrap().id, "mine");
        // Garbage never panics.
        assert!(import("{\"id\": 1", &mut s).is_err());
    }

    /// #712: unsaved edits are only dropped when the user says so.
    #[test]
    fn leaving_unsaved_edits_asks_first() {
        let mut s = Settings::default();
        let a = new_profile(&mut s).unwrap();
        let b = new_profile(&mut s).unwrap();
        let mut m = Manager::default();
        m.open(Some(&a));
        let edit = |m: &mut Manager, s: &Settings| {
            let mut p = profile::find(&a, &s.library.machines).unwrap();
            p.name = "Changed".into();
            m.draft = Some(p);
            m.dirty = true;
        };
        let name = |s: &Settings| profile::find(&a, &s.library.machines).unwrap().name;
        let before = name(&s);
        let mut out = Vec::new();

        // Another profile: Cancel stays, with the edits.
        edit(&mut m, &s);
        m.select(b.clone());
        assert_eq!(m.selected.as_deref(), Some(a.as_str()));
        m.answer(Answer::Cancel, &mut s, &mut out);
        assert!(m.leaving.is_none() && m.dirty && m.draft.is_some());

        // Close, then Discard: nothing saved.
        m.close();
        assert!(m.open, "it asks first");
        m.answer(Answer::Discard, &mut s, &mut out);
        assert!(!m.open);
        assert_eq!(name(&s), before);
        assert!(out.is_empty());

        // Another profile, then Save: saved, and on to it.
        m.open(Some(&a));
        edit(&mut m, &s);
        m.select(b.clone());
        m.answer(Answer::Save, &mut s, &mut out);
        assert_eq!(name(&s), "Changed");
        assert_eq!(m.selected.as_deref(), Some(b.as_str()));
        assert_eq!(out, vec![Request::Changed(a.clone())]);
        m.close();
        assert!(!m.open, "nothing unsaved, no question");
    }

    /// #712 with #517: Esc closes the dialog, and with unsaved edits it asks
    /// first; Esc on the question cancels it, a second Esc closes nothing
    /// that has edits, and with nothing unsaved Esc just closes.
    #[test]
    fn esc_with_unsaved_edits_asks_first() {
        let ctx = egui::Context::default();
        let registry = locus_export::Registry::builtin();
        let mut s = Settings::default();
        let a = new_profile(&mut s).unwrap();
        let mut m = Manager::default();
        m.open(Some(&a));
        let frame = |m: &mut Manager, s: &mut Settings, esc: bool| {
            let mut input = egui::RawInput::default();
            if esc {
                input.events.push(egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let _ = ctx
                .run_ui(input, |ui| {
                    m.window(ui.ctx(), s, &registry);
                })
                .cleared();
        };
        frame(&mut m, &mut s, false);
        // An edit that isn't saved.
        let mut p = profile::find(&a, &s.library.machines).unwrap();
        p.name = "Changed".into();
        m.draft = Some(p);
        frame(&mut m, &mut s, false);
        assert!(m.unsaved());
        // Esc: asks, and stays open with the edit.
        frame(&mut m, &mut s, true);
        assert!(m.open && m.leaving == Some(Leave::Close) && m.draft.is_some());
        // Esc on the question is its Cancel.
        frame(&mut m, &mut s, true);
        assert!(m.open && m.leaving.is_none() && m.draft.is_some());
        // Nothing unsaved: Esc closes.
        m.draft = None;
        frame(&mut m, &mut s, false);
        assert!(!m.unsaved());
        frame(&mut m, &mut s, true);
        assert!(!m.open);
    }

    #[test]
    fn slugs_are_valid_ids() {
        for (name, want) in [
            ("LightBurn — Shop Laser!", "lightburn-shop-laser"),
            ("  ", "profile"),
            ("Ünïcode 12\"", "n-code-12"),
        ] {
            assert_eq!(slug(name), want);
            assert!(locus_doc::check_profile_id(&slug(name)).is_ok());
        }
        assert!(slug(&"x".repeat(500)).len() <= 48);
    }

    #[test]
    fn duplicating_a_preset_makes_an_editable_copy() {
        let mut s = Settings::default();
        let src = profile::presets()[0].clone();
        let id = duplicate(&src, &mut s).unwrap();
        assert!(!is_builtin(&id));
        let copy = s.library.machines.iter().find(|p| p.id == id).unwrap();
        assert_eq!(copy.name, format!("{} copy", src.name));
        assert_eq!(copy.colours, src.colours);
        assert!(copy.validate().is_ok());
        // Again: a fresh id and name.
        let id2 = duplicate(&src, &mut s).unwrap();
        assert_ne!(id, id2);
        assert_eq!(s.library.machines[1].name, format!("{} copy 2", src.name));
    }

    #[test]
    fn new_profiles_are_valid_and_unique() {
        let mut s = Settings::default();
        let a = new_profile(&mut s).unwrap();
        let b = new_profile(&mut s).unwrap();
        assert_ne!(a, b);
        assert!(s.library.machines.iter().all(|p| p.validate().is_ok()));
        assert_eq!(s.library.machines[0].name, "My machine");
    }

    #[test]
    fn store_validates_and_refuses_presets() {
        let mut s = Settings::default();
        let id = new_profile(&mut s).unwrap();
        let mut p = s.library.machines[0].clone();
        p.bed = Some(Bed {
            width_mm: 600.0,
            height_mm: 300.0,
            origin: Origin::BottomRight,
        });
        store(&p, &mut s).unwrap();
        assert_eq!(s.library.machines[0].bed, p.bed);
        // Invalid: refused, stored copy unchanged.
        let mut bad = p.clone();
        bad.name = String::new();
        assert!(store(&bad, &mut s).is_err());
        assert_eq!(s.library.machines[0].name, "My machine");
        // A preset can't be overwritten, nor a deleted one resurrected.
        assert!(store(&profile::presets()[0], &mut s).is_err());
        s.library.machines.retain(|q| q.id != id);
        assert!(store(&p, &mut s).is_err());
    }

    #[test]
    fn duplicating_stops_at_the_limit() {
        let mut s = Settings::default();
        for _ in 0..MAX_USER_PROFILES {
            new_profile(&mut s).unwrap();
        }
        assert!(new_profile(&mut s).is_err());
        assert!(duplicate(&profile::presets()[0], &mut s).is_err());
    }
}

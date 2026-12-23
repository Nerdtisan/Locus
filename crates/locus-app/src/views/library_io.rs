// SPDX-License-Identifier: AGPL-3.0-or-later
//! Export library… and Import library… (#571 step 3, ADR 0020 §6): the
//! windows that pick what goes into a `.locuslib` file, and what comes in
//! from one, clashes and all. Nothing is replaced unless the user says so,
//! and an import can be undone from Preferences.
//!
//! The file's text is untrusted: `locus_export::library` bounds and checks
//! it. Nothing from it is logged.

use std::collections::BTreeSet;

use egui::{RichText, Ui};
use locus_export::library::{self, Choice, Fate, ImportPlan, Incoming, LibKind, Library, Skipped};

use crate::settings::Settings;

/// The kinds, in the order the windows list them.
pub const KINDS: [LibKind; 7] = LibKind::ALL;

/// The export window: which kinds go into the file.
#[derive(Debug)]
struct Export {
    ticked: BTreeSet<LibKind>,
    /// The user just asked for it: bring it to the front (#712).
    front: bool,
}

/// The import window: the file's library and what to do with each item.
#[derive(Debug)]
struct Import {
    theirs: Library,
    skipped: Skipped,
    plan: ImportPlan,
    choices: Vec<Choice>,
    /// The user just asked for it: bring it to the front (#712).
    front: bool,
}

/// An import that can still be undone: the library before it, and after.
#[derive(Debug, Clone)]
struct Undo {
    before: Library,
    after: Library,
}

/// What the windows ask the app to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out {
    /// Save `text` as a file, suggesting `name`.
    Write { name: String, text: String },
}

/// Export library…, Import library… and Undo import.
#[derive(Debug, Default)]
pub struct LibraryIo {
    export: Option<Export>,
    import: Option<Import>,
    undo: Option<Undo>,
}

impl LibraryIo {
    pub fn open_export(&mut self) {
        self.export = Some(Export {
            ticked: KINDS.into_iter().collect(),
            front: true,
        });
    }

    /// Reads a picked file and opens the import window, or says why not.
    /// `name` is the file's name, used only to tell a `.locusbrush` file.
    pub fn start_import(&mut self, name: &str, text: &str, settings: &Settings) -> Option<String> {
        let read = if name.to_lowercase().ends_with(".locusbrush") {
            library::from_brush_file(text)
        } else {
            library::parse(text).map_err(|e| e.to_string())
        };
        let (theirs, skipped) = match read {
            Ok(r) => r,
            Err(why) => return Some(format!("Could not import: {why}.")),
        };
        let plan = library::plan_import(&settings.library, &theirs, &KINDS);
        let choices = plan.items.iter().map(default_choice).collect();
        self.import = Some(Import {
            theirs,
            skipped,
            plan,
            choices,
            front: true,
        });
        None
    }

    /// Undo import is offered until the library changes again.
    #[must_use]
    pub fn can_undo(&self, settings: &Settings) -> bool {
        self.undo
            .as_ref()
            .is_some_and(|u| u.after == settings.library)
    }

    /// Puts the whole library back as it was just before the import.
    pub fn undo(&mut self, settings: &mut Settings) -> Option<String> {
        let u = self.undo.take()?;
        if u.after != settings.library {
            return None;
        }
        settings.library = u.before;
        Some("The library is back as it was before the import".to_owned())
    }

    /// Draws the open windows. Returns a file to write, and a notice.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        settings: &mut Settings,
    ) -> (Option<Out>, Option<String>) {
        let mut out = None;
        let mut notice = None;
        if let Some(e) = self.export.as_mut() {
            let mut open = true;
            let mut done = false;
            crate::dialog::Dialog::new("Export library")
                .front(std::mem::take(&mut e.front))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    done = crate::dialog::closes(ui);
                    if let Some(o) = export_ui(ui, e, &settings.library, &mut done) {
                        out = Some(o);
                        done = true;
                    }
                });
            if !open || done {
                self.export = None;
            }
        }
        if let Some(i) = self.import.as_mut() {
            let mut open = true;
            let mut result = None;
            crate::dialog::Dialog::new("Import library")
                .front(std::mem::take(&mut i.front))
                .open(&mut open)
                .default_size([480.0, 460.0])
                .min_size([360.0, 240.0])
                .collapsible(false)
                .resizable(true)
                .show(ctx, |ui| {
                    let esc = crate::dialog::closes(ui);
                    result = import_ui(ui, i, &settings.library).or(esc.then_some(Step::Cancel));
                });
            match result {
                Some(Step::Import) => {
                    let done =
                        library::apply_import(&settings.library, &i.theirs, &i.plan, &i.choices);
                    if done.added + done.replaced > 0 {
                        self.undo = Some(Undo {
                            before: settings.library.clone(),
                            after: done.library.clone(),
                        });
                        settings.library = done.library;
                    }
                    notice = Some(summary(done.added, done.replaced, done.full));
                    self.import = None;
                }
                Some(Step::Cancel) => self.import = None,
                None if !open => self.import = None,
                None => {}
            }
        }
        (out, notice)
    }
}

fn default_choice(i: &Incoming) -> Choice {
    // Keep both, unless the kind can't: then nothing changes unasked.
    if matches!(i.fate, Fate::Clash { .. }) && !i.can_keep_both {
        Choice::Skip
    } else {
        Choice::KeepBoth
    }
}

/// What the import did, in a sentence.
fn summary(added: usize, replaced: usize, full: usize) -> String {
    let mut parts = Vec::new();
    if added > 0 {
        parts.push(format!("added {}", items(added)));
    }
    if replaced > 0 {
        parts.push(format!("replaced {}", items(replaced)));
    }
    let mut s = if parts.is_empty() {
        "Nothing was imported".to_owned()
    } else {
        let mut s = format!("Library import: {}", parts.join(", "));
        s.push_str(". Preferences ▸ Library can undo it");
        s
    };
    if full > 0 {
        s.push_str(&format!(". {} left out: the library is full", items(full)));
    }
    s
}

fn items(n: usize) -> String {
    if n == 1 {
        "1 item".to_owned()
    } else {
        format!("{n} items")
    }
}

/// The file name an export suggests: the kind's when it is one.
fn file_name(kinds: &BTreeSet<LibKind>) -> String {
    match kinds.iter().collect::<Vec<_>>().as_slice() {
        [LibKind::Gradients] => "gradients.locuslib".to_owned(),
        [LibKind::Dashes] => "dash-presets.locuslib".to_owned(),
        [LibKind::Strokes] => "stroke-presets.locuslib".to_owned(),
        [LibKind::Brushes] => "brushes.locuslib".to_owned(),
        [LibKind::Schemes] => "colour-schemes.locuslib".to_owned(),
        [LibKind::Machines] => "machine-profiles.locuslib".to_owned(),
        [LibKind::Toolbar] => "toolbar-pins.locuslib".to_owned(),
        _ => "library.locuslib".to_owned(),
    }
}

fn export_ui(ui: &mut Ui, e: &mut Export, lib: &Library, close: &mut bool) -> Option<Out> {
    ui.label("What goes into the file:");
    for kind in KINDS {
        let n = kind.len(lib);
        let mut on = e.ticked.contains(&kind);
        let label = format!("{} ({})", kind.label(), kind.count(n));
        if ui
            .add_enabled(n > 0, crate::theme::Checkbox::new(&mut on, label))
            .clicked()
        {
            if on {
                e.ticked.insert(kind);
            } else {
                e.ticked.remove(&kind);
            }
        }
    }
    ui.weak("Tick one kind to share just that, such as a set of gradients.");
    ui.weak("Settings of this computer, such as the MCP server's, are never in it.");
    let chosen: Vec<LibKind> = e
        .ticked
        .iter()
        .copied()
        .filter(|k| k.len(lib) > 0)
        .collect();
    ui.separator();
    let go = ui
        .horizontal(|ui| {
            let go = ui
                .add_enabled(!chosen.is_empty(), egui::Button::new("Export…"))
                .on_disabled_hover_text("Nothing to export")
                .clicked();
            // With an empty library everything else here is greyed: the
            // keyboard has this to be on (#847).
            *close |= ui.button("Close").clicked();
            go
        })
        .inner;
    go.then(|| Out::Write {
        name: file_name(&chosen.iter().copied().collect()),
        text: library::write(&library::subset(lib, &chosen)),
    })
}

enum Step {
    Import,
    Cancel,
}

fn import_ui(ui: &mut Ui, i: &mut Import, ours: &Library) -> Option<Step> {
    let bad = i.skipped.total();
    if bad > 0 {
        let line = if bad == 1 {
            "1 item in the file couldn't be read and was skipped.".to_owned()
        } else {
            format!("{bad} items in the file couldn't be read and were skipped.")
        };
        ui.label(RichText::new(line).color(ui.visuals().warn_fg_color));
        for s in i.skipped.sentences() {
            ui.weak(s);
        }
    }
    if i.plan.already > 0 {
        ui.weak(format!(
            "{} in your library already, exactly as in the file.",
            if i.plan.already == 1 {
                "1 item is".to_owned()
            } else {
                format!("{} items are", i.plan.already)
            }
        ));
    }
    if i.plan.items.is_empty() {
        ui.label("There is nothing new to import from this file.");
        ui.separator();
        return ui.button("Close").clicked().then_some(Step::Cancel);
    }
    let clashes = i
        .plan
        .items
        .iter()
        .filter(|x| matches!(x.fate, Fate::Clash { .. }))
        .count();
    if clashes > 0 {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "{} clash with yours. For all:",
                if clashes == 1 {
                    "1 item".to_owned()
                } else {
                    format!("{clashes} items")
                }
            ));
            for (c, label) in [
                (Choice::KeepBoth, "Keep both"),
                (Choice::Replace, "Replace"),
                (Choice::Skip, "Skip"),
            ] {
                if ui.small_button(label).clicked() {
                    for (x, ch) in i.plan.items.iter().zip(&mut i.choices) {
                        if matches!(x.fate, Fate::Clash { .. })
                            && (c != Choice::KeepBoth || x.can_keep_both)
                        {
                            *ch = c;
                        }
                    }
                }
            }
        });
    }
    ui.separator();
    let bottom = ui.spacing().interact_size.y * 2.5;
    egui::ScrollArea::vertical()
        .max_height((ui.available_height() - bottom).max(80.0))
        .auto_shrink([false, true])
        .show(ui, |ui| {
            crate::theme::follow_focus_in(ui, |ui| {
                for kind in KINDS {
                    let rows: Vec<usize> = (0..i.plan.items.len())
                        .filter(|n| i.plan.items[*n].kind == kind)
                        .collect();
                    if rows.is_empty() {
                        continue;
                    }
                    ui.label(RichText::new(kind.label()).strong());
                    for n in rows {
                        let item = i.plan.items[n].clone();
                        ui.push_id(("import", n), |ui| {
                            item_row(ui, &item, &i.theirs, ours, &mut i.choices[n]);
                        });
                    }
                }
            })
        });
    ui.separator();
    let (added, replaced) =
        i.plan
            .items
            .iter()
            .zip(&i.choices)
            .fold((0, 0), |(a, r), (x, c)| match (x.fate, c) {
                (_, Choice::Skip) => (a, r),
                (Fate::Clash { .. }, Choice::Replace) => (a, r + 1),
                (Fate::Clash { .. }, Choice::KeepBoth) if !x.can_keep_both => (a, r),
                _ => (a + 1, r),
            });
    let mut step = None;
    ui.horizontal(|ui| {
        let what = summary(added, replaced, 0);
        let go = ui
            .add_enabled(added + replaced > 0, egui::Button::new("Import"))
            .on_hover_text(what)
            .on_disabled_hover_text("Nothing is ticked");
        if go.clicked() {
            step = Some(Step::Import);
        }
        if ui.button("Cancel").clicked() {
            step = Some(Step::Cancel);
        }
        ui.weak(format!(
            "Adds {}, replaces {}",
            items(added),
            items(replaced)
        ));
    });
    step
}

/// The item's picture, if its kind has one.
fn picture(ui: &mut Ui, lib: &Library, kind: LibKind, index: usize) {
    match kind {
        LibKind::Gradients => {
            if let Some(g) = lib.gradients.get(index) {
                crate::views::gradient_ui::strip(ui, &g.gradient);
            }
        }
        LibKind::Brushes => {
            if let Some(b) = lib.brushes.get(index) {
                crate::views::brush_ui::picture(ui, b, egui::vec2(48.0, 20.0));
            }
        }
        LibKind::Schemes => {
            if let Some(s) = lib.schemes.get(index) {
                crate::views::colours::strip(ui, &s.colours);
            }
        }
        LibKind::Dashes => {
            if let Some(d) = lib.dashes.get(index) {
                crate::views::style::dash_picture(ui, &d.dash);
            }
        }
        LibKind::Strokes => {
            if let Some(s) = lib.strokes.get(index) {
                crate::views::style::strokes_picture(ui, &s.strokes);
            }
        }
        LibKind::Machines | LibKind::Toolbar => {}
    }
}

/// What a person needs to tell the item from another, where it has no
/// picture: a profile's format and bed, a toolbar group's pins.
fn details(lib: &Library, kind: LibKind, i: usize) -> Option<String> {
    match kind {
        LibKind::Gradients | LibKind::Dashes | LibKind::Strokes | LibKind::Brushes => None,
        LibKind::Schemes => lib.schemes.get(i).map(|s| match s.colours.len() {
            1 => "1 colour".to_owned(),
            n => format!("{n} colours"),
        }),
        LibKind::Machines => lib.machines.get(i).map(|m| {
            let format = m.format.to_uppercase();
            m.bed.as_ref().map_or(format.clone(), |b| {
                format!("{format}, bed {} × {} mm", b.width_mm, b.height_mm)
            })
        }),
        LibKind::Toolbar => lib.toolbar.get(i).map(|t| match t.pins.len() {
            1 => "1 pin".to_owned(),
            n => format!("{n} pins"),
        }),
    }
}

fn item_row(ui: &mut Ui, item: &Incoming, theirs: &Library, ours: &Library, choice: &mut Choice) {
    match item.fate {
        Fate::New => {
            ui.horizontal(|ui| {
                let mut on = *choice != Choice::Skip;
                picture(ui, theirs, item.kind, item.index);
                if crate::theme::checkbox(ui, &mut on, name_of(theirs, item.kind, item.index))
                    .changed()
                {
                    *choice = if on { Choice::KeepBoth } else { Choice::Skip };
                }
                if let Some(d) = details(theirs, item.kind, item.index) {
                    ui.weak(d);
                }
                ui.weak("new");
            });
        }
        Fate::Clash { ours: j, by_name } => {
            ui.horizontal_wrapped(|ui| {
                picture(ui, theirs, item.kind, item.index);
                ui.label(name_of(theirs, item.kind, item.index));
                if let Some(d) = details(theirs, item.kind, item.index) {
                    ui.weak(d);
                }
                let why = if item.kind == LibKind::Toolbar {
                    "is different from yours"
                } else if by_name {
                    "has the name of one of yours"
                } else {
                    "is a changed copy of one of yours"
                };
                ui.weak(why).on_hover_ui(|ui| {
                    ui.label("Yours:");
                    ui.horizontal(|ui| {
                        picture(ui, ours, item.kind, j);
                        ui.label(name_of(ours, item.kind, j));
                        if let Some(d) = details(ours, item.kind, j) {
                            ui.weak(d);
                        }
                    });
                });
            });
            // The choices on a line of their own, so they never cover the
            // text in a narrow window.
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                if item.can_keep_both {
                    ui.radio_value(choice, Choice::KeepBoth, "Keep both")
                        .on_hover_text("Add it beside yours, renamed if the name is taken");
                }
                ui.radio_value(choice, Choice::Replace, "Replace")
                    .on_hover_text("Put it in place of yours");
                ui.radio_value(choice, Choice::Skip, "Skip");
            });
        }
    }
}

fn name_of(lib: &Library, kind: LibKind, i: usize) -> String {
    match kind {
        LibKind::Gradients => lib.gradients.get(i).map(|g| g.name.clone()),
        LibKind::Dashes => lib.dashes.get(i).map(|d| d.name.clone()),
        LibKind::Strokes => lib.strokes.get(i).map(|s| s.name.clone()),
        LibKind::Brushes => lib.brushes.get(i).map(|b| b.name.clone()),
        LibKind::Schemes => lib.schemes.get(i).map(|s| s.name.clone()),
        LibKind::Machines => lib.machines.get(i).map(|m| m.name.clone()),
        LibKind::Toolbar => lib
            .toolbar
            .get(i)
            .map(|t| crate::toolbar::group_name(&t.group)),
    }
    .unwrap_or_default()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;
    use locus_doc::gradient::Gradient;
    use locus_export::library::LibGradient;

    fn g(uid: u64, name: &str, blue: u8) -> LibGradient {
        LibGradient {
            uid,
            name: name.to_owned(),
            with_type: false,
            gradient: Gradient::linear_from([0, 0, blue]),
        }
    }

    fn settings_with(gradients: Vec<LibGradient>) -> Settings {
        let mut s = Settings::default();
        s.library.gradients = gradients;
        s
    }

    fn file(gradients: Vec<LibGradient>) -> String {
        library::write(&Library {
            gradients,
            ..Library::default()
        })
    }

    #[test]
    fn an_import_keeps_both_by_default_and_can_be_undone_whole() {
        let mut s = settings_with(vec![g(1, "Sea", 0)]);
        let before = s.library.clone();
        let mut io = LibraryIo::default();
        let text = file(vec![g(1, "Sea", 90), g(2, "Dawn", 7)]);
        assert_eq!(io.start_import("x.locuslib", &text, &s), None);
        let i = io.import.as_mut().unwrap();
        assert_eq!(i.choices, [Choice::KeepBoth, Choice::KeepBoth]);
        let done = library::apply_import(&s.library, &i.theirs, &i.plan, &i.choices);
        io.undo = Some(Undo {
            before: s.library.clone(),
            after: done.library.clone(),
        });
        s.library = done.library;
        assert_eq!(s.library.gradients.len(), 3);
        assert_eq!(s.library.gradients[0], before.gradients[0]);
        assert!(io.can_undo(&s));
        assert!(io.undo(&mut s).is_some());
        assert_eq!(s.library, before);
        assert!(!io.can_undo(&s));
    }

    #[test]
    fn undo_is_offered_only_until_the_library_changes() {
        let mut s = settings_with(vec![g(1, "Sea", 0)]);
        let mut io = LibraryIo {
            undo: Some(Undo {
                before: Library::default(),
                after: s.library.clone(),
            }),
            ..LibraryIo::default()
        };
        assert!(io.can_undo(&s));
        s.library.gradients.push(g(5, "Later", 1));
        assert!(!io.can_undo(&s));
        assert_eq!(io.undo(&mut s), None, "a later change is never undone");
        assert_eq!(s.library.gradients.len(), 2);
    }

    #[test]
    fn a_bad_file_is_refused_with_a_reason() {
        let s = Settings::default();
        let mut io = LibraryIo::default();
        let why = io.start_import("x.locuslib", "not json", &s).unwrap();
        assert!(why.contains("not a Locus library"), "{why}");
        assert!(io.import.is_none());
    }

    #[test]
    fn bad_items_are_counted_for_the_preview() {
        let s = Settings::default();
        let mut io = LibraryIo::default();
        let text = r#"{"locuslib":1,"kinds":{"gradients":[{"uid":0},{"bad":true}]}}"#;
        assert_eq!(io.start_import("x.locuslib", text, &s), None);
        assert_eq!(io.import.as_ref().unwrap().skipped.total(), 2);
    }

    #[test]
    fn a_brush_file_imports_its_brushes() {
        let s = Settings::default();
        let mut io = LibraryIo::default();
        let mut b = locus_export::brushes::starters()[0].clone();
        b.uid = 5000;
        let text = locus_export::brushes::write(&[b]).unwrap();
        assert_eq!(io.start_import("Set.LOCUSBRUSH", &text, &s), None);
        assert_eq!(io.import.as_ref().unwrap().plan.items.len(), 1);
    }

    #[test]
    fn one_kind_exports_under_its_own_name() {
        let k = |v: &[LibKind]| v.iter().copied().collect::<BTreeSet<_>>();
        assert_eq!(file_name(&k(&[LibKind::Gradients])), "gradients.locuslib");
        assert_eq!(file_name(&k(&KINDS)), "library.locuslib");
    }

    /// #571 step 4: a toolbar group can't be kept twice, so nothing happens
    /// to it unasked; a profile's id survives Replace, for documents.
    #[test]
    fn profiles_and_pins_import_too() {
        use locus_export::library::ToolbarGroup;
        let machine = |id: &str, name: &str, format: &str| {
            let mut p = locus_export::profile::presets().remove(0);
            (p.id, p.name, p.format) = (id.into(), name.into(), format.into());
            p
        };
        let pins = |p: &str| ToolbarGroup {
            group: "select".into(),
            pins: vec![p.into()],
        };
        let mut s = Settings::default();
        s.library.machines = vec![machine("mine", "Laser", "svg")];
        s.library.toolbar = vec![pins("select.chain")];
        let text = library::write(&Library {
            machines: vec![
                machine("theirs", "Laser", "dxf"),
                machine("new", "Plotter", "svg"),
            ],
            toolbar: vec![pins("select.select")],
            ..Library::default()
        });
        let mut io = LibraryIo::default();
        assert_eq!(io.start_import("x.locuslib", &text, &s), None);
        let i = io.import.as_mut().unwrap();
        assert_eq!(
            i.choices,
            [Choice::KeepBoth, Choice::KeepBoth, Choice::Skip]
        );
        i.choices = vec![Choice::Replace, Choice::KeepBoth, Choice::Replace];
        let done = library::apply_import(&s.library, &i.theirs, &i.plan, &i.choices).library;
        assert_eq!(done.machines[0].id, "mine");
        assert_eq!(done.machines[0].format, "dxf");
        assert_eq!(done.machines[1].id, "new");
        assert_eq!(done.toolbar, [pins("select.select")]);
        assert_eq!(name_of(&done, LibKind::Toolbar, 0), "Select");
        assert_eq!(
            details(&done, LibKind::Toolbar, 0).as_deref(),
            Some("1 pin")
        );
    }

    #[test]
    fn everything_is_ticked_for_export() {
        let mut io = LibraryIo::default();
        io.open_export();
        assert_eq!(io.export.unwrap().ticked.len(), LibKind::ALL.len());
    }

    #[test]
    fn the_windows_draw() {
        let ctx = egui::Context::default();
        let mut s = settings_with(vec![g(1, "Sea", 0)]);
        let mut io = LibraryIo::default();
        io.open_export();
        let text = file(vec![g(1, "Sea", 90), g(2, "Dawn", 7)]);
        assert_eq!(io.start_import("x.locuslib", &text, &s), None);
        for _ in 0..2 {
            let _ = ctx
                .run_ui(egui::RawInput::default(), |ui| {
                    let ctx = ui.ctx().clone();
                    let _ = io.show(&ctx, &mut s);
                })
                .cleared();
        }
        assert!(io.export.is_some() && io.import.is_some(), "still open");
    }

    /// B8 hands-on: in a narrow window the choices sat over the clash's
    /// text. They have a line of their own now.
    #[test]
    fn a_clash_row_never_covers_its_text() {
        let lib = |blue| Library {
            gradients: vec![g(1, "Sea", blue)],
            ..Library::default()
        };
        let (ours, theirs) = (lib(0), lib(90));
        let item = Incoming {
            kind: LibKind::Gradients,
            index: 0,
            name: "Sea".to_owned(),
            fate: Fate::Clash {
                ours: 0,
                by_name: false,
            },
            can_keep_both: true,
        };
        for width in [220.0, 300.0, 600.0] {
            let ctx = egui::Context::default();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 400.0),
                )),
                ..egui::RawInput::default()
            };
            let mut choice = Choice::KeepBoth;
            let out = ctx
                .run_ui(input, |ui| item_row(ui, &item, &theirs, &ours, &mut choice))
                .cleared();
            let texts: Vec<(String, egui::Rect)> = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some((
                        t.galley.text().to_owned(),
                        egui::Rect::from_min_size(t.pos, t.galley.size()),
                    )),
                    _ => None,
                })
                .collect();
            let why = texts
                .iter()
                .filter(|(t, _)| t.contains("changed copy") || t == "Sea")
                .map(|(_, r)| *r)
                .collect::<Vec<_>>();
            let picks = texts
                .iter()
                .filter(|(t, _)| ["Keep both", "Replace", "Skip"].contains(&t.as_str()))
                .map(|(_, r)| *r)
                .collect::<Vec<_>>();
            assert_eq!((why.len(), picks.len()), (2, 3), "{texts:?}");
            for w in &why {
                for p in &picks {
                    assert!(!w.intersects(*p), "{w:?} under {p:?} at {width}");
                }
            }
        }
    }

    /// B8 hands-on: a run of spaces had crept into a sentence.
    #[test]
    fn library_texts_have_no_runs_of_spaces() {
        for src in [
            include_str!("library_io.rs"),
            include_str!("preferences.rs"),
        ] {
            for line in src.lines().filter(|l| !l.trim_start().starts_with("//")) {
                for (n, quoted) in line.split('"').enumerate() {
                    let words = quoted.trim();
                    assert!(n % 2 == 0 || !words.contains("  "), "{line}");
                }
            }
        }
    }
}

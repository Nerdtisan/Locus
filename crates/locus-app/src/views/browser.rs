// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Browser (#326, M5 design §2): one tree on the left, as Fusion's.
//!
//! ```text
//! ▾ coaster-tray
//!   ▾ Layers          +
//!   ▾ Objects        12
//!   ▾ Parameters      3
//!   ▾ Recipes         4
//!   ▸ Regions         7
//!   ▸ Constraints    38
//! ```
//!
//! Each section header shows its count (Layers shows + to add one). The
//! rows are drawn by the views that own them; this module only lays out the
//! tree, so the Parameters and Constraints panes, still available from
//! View ▸ Panes, never disagree with it.

use crate::actions::Shell;
use crate::layout::Tab;
use crate::settings::Settings;
use crate::state::AppState;
use crate::views::icons;
use crate::views::layers::LayersView;
use crate::views::objects::ObjectsView;
use crate::views::parameters::trimmed;
use crate::views::recipes::RecipesView;
use egui::Ui;

/// The Browser's widget state.
#[derive(Default)]
pub struct BrowserView {
    pub layers: LayersView,
    pub objects: ObjectsView,
    pub recipes: RecipesView,
}

/// What a section header shows at its right end.
enum Badge {
    Count(usize),
    /// A + button, with its hover text; true when clicked.
    Add(&'static str),
}

/// The Objects section's state id. A new one when the default went from open
/// to closed ("objects"), so a copy that remembered the old default (every
/// build that had the list) starts closed too.
const OBJECTS_KEY: &str = "objects-list";

/// A collapsible section: title, then its badge right-aligned. Returns true
/// when the badge's + was clicked.
fn section(
    ui: &mut Ui,
    key: &str,
    title: &str,
    badge: Badge,
    open: bool,
    take_focus: bool,
    body: impl FnOnce(&mut Ui),
) -> bool {
    let id = ui.make_persistent_id(("browser", key));
    let mut add = false;
    let mut fold = false;
    // The Objects heading is read with its count, as it is seen.
    let spoken = match &badge {
        Badge::Count(n) if key == OBJECTS_KEY => format!("{title}, {n}"),
        _ => title.to_owned(),
    };
    let (toggle, ..) =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, open)
            .show_header(ui, |ui| {
                fold = heading(ui, title);
                ui.with_layout(
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| match badge {
                        Badge::Count(n) => {
                            ui.weak(n.to_string());
                        }
                        Badge::Add(tip) => {
                            let (rect, r) = ui
                                .allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::click());
                            let c = if r.hovered() {
                                ui.visuals().strong_text_color()
                            } else {
                                ui.visuals().weak_text_color()
                            };
                            icons::paint(ui.painter(), rect.shrink(2.0), "ui.add", "+", c);
                            r.widget_info(|| {
                                egui::WidgetInfo::labeled(egui::Role::Button, true, tip)
                            });
                            add = crate::theme::named(r.on_hover_text(tip), tip).clicked();
                        }
                    },
                );
            })
            .body(body);
    if fold {
        flip(ui, id, open);
    }
    // Its name, and whether it is open or closed, for a screen reader (#642).
    let state =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, open);
    let named = crate::theme::name_fold(toggle, &spoken, state.is_open());
    if take_focus {
        named.request_focus();
        named.scroll_to_me(None);
    }
    add
}

impl BrowserView {
    /// Draw the tree. `doc_name` is the open file's name, or "Untitled".
    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState, settings: &Settings, doc_name: &str) {
        let root = ui.make_persistent_id("browser-root");
        // "Go to Objects list" (#842): open the way to it first.
        let go = state.view.go_to_objects;
        if go {
            open_now(ui.ctx(), root);
        }
        let mut fold = false;
        let (toggle, ..) =
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), root, true)
                .show_header(ui, |ui| {
                    fold = heading(ui, egui::RichText::new(doc_name).strong());
                })
                .body(|ui| {
                    let add = section(
                        ui,
                        "layers",
                        "Layers",
                        Badge::Add("Add a layer"),
                        true,
                        false,
                        |ui| self.layers.ui(ui, state, settings),
                    );
                    if add {
                        self.layers.request_add();
                    }
                    // The drawing as text (#642 stage 5): closed by default (it
                    // gets long quickly), and egui remembers it once the user
                    // opens or closes it. Picking in the drawing never opens
                    // it; opened, it shows the selected row.
                    let n = self.objects.count(state);
                    if go {
                        open_now(ui.ctx(), ui.make_persistent_id(("browser", OBJECTS_KEY)));
                    }
                    // With nothing drawn there is no list: its heading is
                    // where the keyboard lands.
                    let empty = go && n == 0;
                    if empty {
                        state.view.go_to_objects = false;
                    }
                    let count = Badge::Count(n);
                    section(ui, OBJECTS_KEY, "Objects", count, false, empty, |ui| {
                        self.objects.ui(ui, state, settings.units);
                    });
                    let n = state.document().parameters().len();
                    section(
                        ui,
                        "parameters",
                        "Parameters",
                        Badge::Count(n),
                        true,
                        false,
                        |ui| parameter_rows(ui, state),
                    );
                    let n = state.document().recipes().len();
                    section(
                        ui,
                        "recipes",
                        "Recipes",
                        Badge::Count(n),
                        true,
                        false,
                        |ui| {
                            self.recipes.ui(ui, state, settings.units);
                        },
                    );
                    let n = state.region_count();
                    section(
                        ui,
                        "regions",
                        "Regions",
                        Badge::Count(n),
                        false,
                        false,
                        |ui| {
                            state.regions_ui(ui);
                        },
                    );
                    let n = state.document().constraints().len();
                    section(
                        ui,
                        "constraints",
                        "Constraints",
                        Badge::Count(n),
                        false,
                        false,
                        |ui| state.constraints_ui(ui, settings),
                    );
                });
        if fold {
            flip(ui, root, true);
        }
        let open =
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), root, true)
                .is_open();
        crate::theme::name_fold(toggle, doc_name, open);
        ui.add_space(6.0);
        ui.weak(
            "Layers hold operation settings only. Style (colour, pen, fill) lives on each object.",
        );
    }
}

/// A heading's words. A click on them opens or shuts what is under them, as
/// the arrow does; true when clicked. The arrow stays the keyboard's stop.
fn heading(ui: &mut Ui, text: impl Into<egui::WidgetText>) -> bool {
    let words = egui::Label::new(text)
        .selectable(false)
        .sense(egui::Sense::CLICK);
    ui.add(words).clicked()
}

/// Open a section that is shut, or shut one that is open.
fn flip(ui: &Ui, id: egui::Id, open: bool) {
    let mut s =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, open);
    s.toggle(ui);
    s.store(ui.ctx());
}

/// Open a collapsing section at once.
fn open_now(ctx: &egui::Context, id: egui::Id) {
    let mut s = egui::collapsing_header::CollapsingState::load_with_default_open(ctx, id, true);
    s.set_open(true);
    s.store(ctx);
}

/// The parameters as `name = expression` rows (mockup); double-click or
/// "Edit parameters…" opens the Parameters pane to change them.
fn parameter_rows(ui: &mut Ui, state: &mut AppState) {
    let mut edit = false;
    let doc = state.document();
    if doc.parameters().is_empty() {
        ui.weak("Name a value once, use it in any dimension.");
    }
    for (name, p) in doc.parameters() {
        let text = egui::RichText::new(format!("{name} = {}", p.expr)).monospace();
        let r = ui
            .selectable_label(false, text)
            .on_hover_text(format!("= {}\nDouble-click to edit", trimmed(p.value)));
        edit |= r.double_clicked();
        crate::theme::context_menu(&r, |ui| {
            if ui.button("Edit parameters…").clicked() {
                edit = true;
                ui.close();
            }
        });
    }
    if ui
        .small_button("Edit parameters…")
        .on_hover_text("Add, rename or change parameters in the Parameters pane")
        .clicked()
    {
        edit = true;
    }
    if edit {
        state.view.shell.push(Shell::ShowPane(Tab::Parameters));
    }
}

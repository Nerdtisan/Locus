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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Cleared;
    use locus_doc::{Command, LayerProps, RecipeKind};

    /// A drawing with something long in every section.
    fn full() -> AppState {
        let mut c = AppState::default();
        c.load(crate::demo::sketch());
        let line = c
            .document()
            .entities()
            .iter()
            .find(|(_, e)| matches!(e.geom, locus_doc::Geom::Line { .. }))
            .map(|(id, _)| id);
        let Some(line) = line else {
            panic!("the demo has a line");
        };
        assert!(c.apply_reporting(&Command::SetLayerProps {
            id: c.active_layer(),
            props: LayerProps {
                name: Some("Engraved lettering".to_owned()),
                ..LayerProps::default()
            },
        }));
        assert!(c.apply_reporting(&Command::SetParameter {
            name: "material_thickness".to_owned(),
            expr: "3.175 + 0.25".to_owned(),
        }));
        assert!(c.apply_reporting(&Command::AddRecipe {
            sources: vec![line],
            kind: RecipeKind::Offset {
                distance: 3.425,
                sharp: false,
                expr: Some("material_thickness + 0.125".to_owned()),
                of: None,
            },
        }));
        assert!(c.apply_reporting(&Command::AddRecipe {
            sources: vec![line],
            kind: RecipeKind::Linear {
                dir1: locus_doc::LinearDir {
                    axis: locus_doc::Axis::X,
                    count: "3".to_owned(),
                    spacing: "material_thickness * 4".to_owned(),
                    symmetric: false,
                },
                dir2: None,
            },
        }));
        c
    }

    /// What a screen reader is told is on the pane: (left, right, top,
    /// bottom, is it a control, its words).
    type Node = (f64, f64, f64, f64, bool, String);

    /// The Browser at `width`, every section open, as the dock shows it.
    fn drawn(width: f32) -> (Vec<Node>, Vec<(String, f32)>) {
        let mut state = full();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        ctx.all_styles_mut(|s| s.animation_time = 0.0);
        let mut view = BrowserView::default();
        let settings = Settings::default();
        let mut frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 2000.0),
                )),
                events,
                ..egui::RawInput::default()
            };
            ctx.run_ui(input, |ui| {
                egui::ScrollArea::both()
                    .auto_shrink(false)
                    .show(ui, |ui| view.ui(ui, &mut state, &settings, "Untitled"));
            })
            .cleared()
        };
        let mut out = frame(Vec::new());
        for heading in ["Regions", "Constraints"] {
            let at = out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == heading => {
                    Some(t.pos + t.galley.rect.center().to_vec2())
                }
                _ => None,
            });
            let Some(at) = at else {
                panic!("no {heading} heading");
            };
            for pressed in [true, false] {
                frame(vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
            out = frame(vec![egui::Event::PointerGone]);
        }
        // Each recipe's settings too.
        for settings_of in ["Offset 1 settings", "Linear pattern 1 settings"] {
            out = frame(Vec::new());
            let nodes = out
                .platform_output
                .accesskit_update
                .take()
                .map_or_else(Vec::new, |t| t.nodes);
            let at = nodes
                .iter()
                .find(|(_, n)| n.label() == Some(settings_of))
                .and_then(|(_, n)| n.bounds());
            let Some(b) = at else {
                let names: Vec<_> = nodes.iter().filter_map(|(_, n)| n.label()).collect();
                panic!("no arrow for {settings_of}: {names:?}");
            };
            let at = egui::pos2((b.x0 + 4.0) as f32, ((b.y0 + b.y1) / 2.0) as f32);
            for pressed in [true, false] {
                frame(vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
            frame(vec![egui::Event::PointerGone]);
        }
        for _ in 0..4 {
            out = frame(Vec::new());
        }
        let texts = out
            .shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::Text(t) => {
                    let right = t.pos.x + t.galley.rect.right();
                    // Words longer than their text box are clipped by it.
                    let clip = c.clip_rect.right();
                    let right = if clip < width - 1.0 {
                        right.min(clip)
                    } else {
                        right
                    };
                    Some((t.galley.text().to_owned(), right))
                }
                _ => None,
            })
            .collect();
        let Some(tree) = out.platform_output.accesskit_update else {
            panic!("no AccessKit tree");
        };
        let nodes = tree
            .nodes
            .iter()
            .filter_map(|(_, n)| {
                use egui::accesskit::Role;
                let control = matches!(
                    n.role(),
                    Role::Button | Role::CheckBox | Role::ComboBox | Role::ColorWell
                );
                if !control && n.role() != Role::Label {
                    return None;
                }
                let b = n.bounds()?;
                let name = n.label().or(n.value()).unwrap_or_default().to_owned();
                Some((b.x0, b.x1, b.y0, b.y1, control, name))
            })
            .collect();
        (nodes, texts)
    }

    /// #888: at the Browser's default width and at its narrowest, nothing in
    /// any row runs off the pane or lies over its neighbour.
    #[test]
    fn every_row_of_the_browser_fits_the_pane() {
        let mut wrong = Vec::new();
        for width in [235.0, 150.0] {
            let (nodes, texts) = drawn(width);
            for (text, right) in &texts {
                if *right > width + 0.5 {
                    wrong.push(format!("{width}: text {text:?} ends at {right}"));
                }
            }
            for n in &nodes {
                if n.1 > f64::from(width) + 0.5 {
                    wrong.push(format!("{width}: {:?} {}..{} y{}", n.5, n.0, n.1, n.2));
                }
                if n.4 && n.1 - n.0 < 8.0 {
                    wrong.push(format!("{width}: {:?} is {} wide", n.5, n.1 - n.0));
                }
            }
            for (i, a) in nodes.iter().enumerate() {
                for b in &nodes[i + 1..] {
                    let across = a.1.min(b.1) - a.0.max(b.0);
                    let down = a.3.min(b.3) - a.2.max(b.2);
                    if across > 1.0 && down > 1.0 {
                        wrong.push(format!("{width}: {:?} lies over {:?}", a.5, b.5));
                    }
                }
            }
            let said = |w: &str| nodes.iter().any(|n| n.5.contains(w));
            for w in [
                "Engraved lettering",
                "operation",
                "count 1",
                "Offset 1",
                "Explode",
                "Remove",
                "diameter",
            ] {
                if !said(w) {
                    wrong.push(format!("{width}: no {w:?}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
    /// #888, #875: the name comes first. A layer that covers the ones below
    /// keeps its whole name, its chips moving to the line below to make room.
    #[test]
    fn a_covering_layers_name_is_not_cut_by_its_chips() {
        let mut state = AppState::default();
        assert!(state.apply_reporting(&Command::SetLayerProps {
            id: state.active_layer(),
            props: LayerProps {
                name: Some("Foreground artwork".to_owned()),
                cover_below: Some(true),
                ..LayerProps::default()
            },
        }));
        let ctx = egui::Context::default();
        let mut view = BrowserView::default();
        let settings = Settings::default();
        let mut shapes = Vec::new();
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(300.0, 600.0),
                )),
                ..egui::RawInput::default()
            };
            shapes = ctx
                .run_ui(input, |ui| view.ui(ui, &mut state, &settings, "Untitled"))
                .cleared()
                .shapes;
        }
        let find = |want: &str| {
            shapes.iter().find_map(|c| match &c.shape {
                egui::Shape::Text(t) if t.galley.text() == want => Some((t.pos.y, t.galley.elided)),
                _ => None,
            })
        };
        let (Some(name), Some(covers)) = (find("Foreground artwork"), find("covers")) else {
            panic!("the row shows its name and its note");
        };
        assert!(!name.1, "the name is cut short");
        assert!(covers.0 > name.0 + 8.0, "the note is on the line below");
    }

    /// #888: the constraint list is as tall as its rows. A scroll area of its
    /// own left it one row high in a short Browser.
    #[test]
    fn the_constraint_list_does_not_scroll_inside_the_browser() {
        let mut state = full();
        let rows = state.document().constraints().len();
        assert!(rows > 4, "{rows}");
        let ctx = egui::Context::default();
        let mut tall = 0.0;
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(235.0, 40.0),
                )),
                ..egui::RawInput::default()
            };
            let _ = ctx
                .run_ui(input, |ui| {
                    state.constraints_ui(ui, &Settings::default());
                    tall = ui.min_rect().height();
                })
                .cleared();
        }
        assert!(tall > 16.0 * rows as f32, "{tall} for {rows} rows");
    }
}

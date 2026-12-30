// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Browser's Recipes rows (#168, #169, #326; SPEC §6.2.1, M5 design §2):
//! every pattern, mirror, offset and plugin object, one row each. Clicking a
//! row selects its geometry; right-clicking also opens the marking menu.
//! Expanding a row edits a pattern's count / spacing / angle as expressions
//! over the parameters, suppresses single copies, and explodes or removes
//! any recipe. Patterns are made with Create ▸ Rectangular / Circular
//! Pattern (#221). Every action is one `Sketcher` command, so one undo step.
//! Text is held in a draft while a box has focus and committed when focus
//! leaves it.

use crate::settings::Units;
use crate::state::{AppState, to_display, to_stored};
use crate::theme::{DragStep, Edit};
use crate::views::canvas::{BY, By, same_spread};
use crate::views::icons;
use egui::{TextEdit, Ui};
use locus_doc::{
    Axis, Command, Document, EntityId, LinearDir, Recipe, RecipeId, RecipeKind, Rotation, Spread,
};
use std::collections::BTreeMap;

/// How many suppress checkboxes one pattern shows (the rest stay usable via
/// the count).
const SHOWN_COPIES: usize = 48;

/// Transient state (never part of the document, SPEC §11).
#[derive(Debug, Default)]
pub struct RecipesView {
    drafts: BTreeMap<(RecipeId, u8), String>,
}

/// The editable expression boxes of a pattern: (label, current text).
fn fields(kind: &RecipeKind) -> Vec<(&'static str, String)> {
    match kind {
        RecipeKind::Linear { dir1, dir2 } => {
            let mut v = vec![
                ("count 1", dir1.count.clone()),
                ("spacing 1", dir1.spacing.clone()),
            ];
            if let Some(d) = dir2 {
                v.push(("count 2", d.count.clone()));
                v.push(("spacing 2", d.spacing.clone()));
            }
            v
        }
        RecipeKind::Circular { count, angle, .. } => {
            vec![("count", count.clone()), ("angle °", angle.clone())]
        }
        RecipeKind::AlongPath {
            spread,
            start,
            end,
            offset,
            ..
        } => vec![
            match spread {
                Spread::Count(n) => ("count", n.clone()),
                Spread::Spacing(mm) => ("spacing", mm.clone()),
                Spread::Percent(p) => ("% of size", p.clone()),
            },
            ("start", start.clone()),
            ("end", end.clone()),
            ("offset", offset.clone()),
        ],
        _ => Vec::new(),
    }
}

/// `kind` with expression box `idx` (as numbered by [`fields`]) set to `text`.
pub(crate) fn with_field(kind: &RecipeKind, idx: usize, text: String) -> RecipeKind {
    let mut k = kind.clone();
    match &mut k {
        RecipeKind::Linear { dir1, dir2 } => match idx {
            0 => dir1.count = text,
            1 => dir1.spacing = text,
            2 => {
                if let Some(d) = dir2 {
                    d.count = text;
                }
            }
            _ => {
                if let Some(d) = dir2 {
                    d.spacing = text;
                }
            }
        },
        RecipeKind::Circular { count, angle, .. } => {
            if idx == 0 {
                *count = text;
            } else {
                *angle = text;
            }
        }
        RecipeKind::AlongPath {
            spread,
            start,
            end,
            offset,
            ..
        } => match idx {
            0 => match spread {
                Spread::Count(s) | Spread::Spacing(s) | Spread::Percent(s) => *s = text,
            },
            1 => *start = text,
            2 => *end = text,
            _ => *offset = text,
        },
        _ => {}
    }
    k
}

/// A row's short summary, right-aligned as in the mockup ("2×2", "−3 mm").
fn detail(r: &Recipe, units: Units) -> String {
    match &r.kind {
        RecipeKind::Linear { dir1, dir2 } => match dir2 {
            Some(d) => format!("{}×{}", dir1.count.trim(), d.count.trim()),
            None => format!("{}×", dir1.count.trim()),
        },
        RecipeKind::Circular { count, .. }
        | RecipeKind::AlongPath {
            spread: Spread::Count(count),
            ..
        } => format!("{}×", count.trim()),
        RecipeKind::AlongPath {
            spread: Spread::Spacing(mm),
            ..
        } => format!("every {}", mm.trim()),
        RecipeKind::AlongPath {
            spread: Spread::Percent(p),
            ..
        } => format!("every {}%", p.trim()),
        RecipeKind::Offset { distance, expr, .. } => match expr {
            Some(e) => e.clone(),
            None => units.format_len(*distance),
        },
        RecipeKind::Mirror { .. } => format!("{} copied", r.sources.len()),
        RecipeKind::Generated { .. } | RecipeKind::Modified { .. } => "plugin".to_owned(),
    }
}

/// Everything a recipe is made of and makes: its sources and its copies.
fn geometry(r: &Recipe) -> Vec<EntityId> {
    r.sources.iter().copied().chain(r.instances()).collect()
}

impl RecipesView {
    /// Draw the rows. `ui` is the Recipes section of the Browser.
    pub fn ui(&mut self, ui: &mut Ui, app: &mut AppState, units: Units) {
        let mut cmds: Vec<Command> = Vec::new();
        let mut select: Option<Vec<EntityId>> = None;
        let mut marking: Option<egui::Pos2> = None;
        {
            let doc = app.doc.sketcher.document();
            let st = &mut *self;
            if doc.recipes().is_empty() {
                ui.weak("Patterns, mirrors, offsets and plugin objects appear here.");
            }
            // Numbered per kind, as Fusion names browser features.
            let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
            for (rid, r) in doc.recipes() {
                let n = seen.entry(r.kind.name()).or_default();
                *n += 1;
                // A global id, so the Timeline's Edit can open the row (#446).
                let id = egui::Id::unique(("browser-recipe", *rid));
                let (toggle, ..) =
                    egui::collapsing_header::CollapsingState::load_with_default_open(
                        ui.ctx(),
                        id,
                        false,
                    )
                    .show_header(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let (slot, _) =
                            ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                        let c = ui.visuals().text_color();
                        icons::paint(ui.painter(), slot, icons::recipe(&r.kind), "", c);
                        // #888: the name is cut short rather than pushing
                        // the pane wider; hovering says all of the row.
                        let detail = detail(r, units);
                        let name = format!("{} {n}", r.kind.name());
                        let row = egui::Button::selectable(false, &name).truncate();
                        let row = ui.add(row).on_hover_text(format!(
                            "{name}: {detail}\nClick to select its geometry; \
                             right-click for the marking menu"
                        ));
                        if row.clicked() {
                            select = Some(geometry(r));
                        }
                        if row.secondary_clicked() {
                            select = Some(geometry(r));
                            marking = row.interact_pointer_pos();
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.available_width() >= 24.0 {
                                let detail = egui::RichText::new(detail).weak();
                                ui.add(egui::Label::new(detail).truncate());
                            }
                        });
                    })
                    .body(|ui| st.editor(ui, doc, *rid, r, units, &mut cmds));
                let open = egui::collapsing_header::CollapsingState::load_with_default_open(
                    ui.ctx(),
                    id,
                    false,
                )
                .is_open();
                crate::theme::name_fold(toggle, &format!("{} {n} settings", r.kind.name()), open);
            }
        }
        if let Some(ids) = select {
            app.selection.items.set_all(ids);
        }
        if let Some(at) = marking {
            let now = ui.input(|i| i.time);
            app.view.marking = Some(crate::state::Marking {
                at,
                held: false,
                since: now,
                keys: false,
            });
        }
        for cmd in &cmds {
            app.apply_reporting(cmd);
        }
    }

    /// One recipe's settings: a pattern's expressions and copies, then
    /// Explode and Remove for every kind.
    fn editor(
        &mut self,
        ui: &mut Ui,
        doc: &Document,
        rid: RecipeId,
        r: &Recipe,
        units: Units,
        cmds: &mut Vec<Command>,
    ) {
        for (i, (label, current)) in fields(&r.kind).into_iter().enumerate() {
            // #888: the box goes below its label where both don't fit.
            crate::theme::whole_controls(ui, |ui| {
                ui.label(label);
                let is_len =
                    matches!(label, "start" | "end" | "offset") || label.starts_with("spacing");
                let current = if is_len {
                    to_display(&current, units)
                } else {
                    current
                };
                let key = (rid, u8::try_from(i).unwrap_or(0));
                let mut t = self
                    .drafts
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| current.clone());
                let width = ui.max_rect().width().min(110.0);
                let resp = ui.add(TextEdit::singleline(&mut t).desired_width(width));
                if resp.has_focus() || resp.changed() {
                    self.drafts.insert(key, t.clone());
                }
                // A drag over it is one edit, when it is let go (#588).
                let step = match label {
                    l if l.starts_with("count") => DragStep::count(2.0),
                    l if l.starts_with('%') => DragStep::count(1.0),
                    l if l.starts_with("angle") => DragStep::degrees(),
                    _ => DragStep::length(units, -1e6),
                };
                let drag = crate::theme::drag_text(ui, &resp, &mut t, step);
                if let Some(Edit::Live(_)) = drag {
                    self.drafts.insert(key, t.clone());
                }
                if resp.lost_focus() || matches!(drag, Some(Edit::Done(_))) {
                    self.drafts.remove(&key);
                    if t != current {
                        cmds.push(Command::EditRecipe {
                            id: rid,
                            kind: with_field(
                                &r.kind,
                                i,
                                if is_len { to_stored(&t, units) } else { t },
                            ),
                        });
                    }
                }
            });
        }
        if let Some(kind) = linear_options(ui, &r.kind).or_else(|| path_options(ui, doc, r, units))
        {
            cmds.push(Command::EditRecipe { id: rid, kind });
        }
        if let RecipeKind::Circular {
            symmetric, rotate, ..
        } = &r.kind
        {
            let (mut s, mut ro) = (*symmetric, *rotate);
            let a = crate::theme::checkbox(ui, &mut s, "symmetric").changed();
            let b = crate::theme::checkbox(ui, &mut ro, "rotate copies").changed();
            if a || b {
                let mut k = r.kind.clone();
                if let RecipeKind::Circular {
                    symmetric, rotate, ..
                } = &mut k
                {
                    *symmetric = s;
                    *rotate = ro;
                }
                cmds.push(Command::EditRecipe { id: rid, kind: k });
            }
        }
        if r.can_include() {
            // What the copies take from their source (#536, #563).
            let (mut fill, mut style) = (r.include_fill, r.follows_style());
            if include_boxes(ui, &mut fill, &mut style) {
                cmds.push(Command::SetRecipeInclude {
                    id: rid,
                    fill,
                    style,
                });
            }
        }
        if r.kind.is_pattern() {
            ui.label(format!("{} copies (untick to suppress)", r.active));
            ui.horizontal_wrapped(|ui| {
                for k in 0..r.active.min(SHOWN_COPIES) {
                    let mut on = !r.suppressed.contains(&k);
                    if crate::theme::checkbox(ui, &mut on, (k + 1).to_string()).changed() {
                        cmds.push(Command::SetInstanceSuppressed {
                            id: rid,
                            index: k,
                            suppressed: !on,
                        });
                    }
                }
            });
        }
        crate::theme::whole_controls(ui, |ui| {
            if ui
                .button("Explode")
                .on_hover_text("Turn the copies into ordinary geometry")
                .clicked()
            {
                cmds.push(Command::ExplodeRecipe { id: rid });
            }
            if ui
                .button("Remove")
                .on_hover_text("Delete the copies; the sources stay")
                .clicked()
            {
                cmds.push(Command::RemoveRecipe { id: rid });
            }
        });
    }
}

/// How a pattern on a path turns its copies, in its dialog and its row.
pub(crate) fn rotation_box(ui: &mut Ui, value: &mut Rotation) {
    let label = |r: Rotation| match r {
        Rotation::Along => "Lie along path",
        Rotation::FromStart => "Turn from start",
        Rotation::Upright => "Upright",
    };
    crate::theme::pick_one(
        crate::theme::FitsWindow::fits(egui::ComboBox::from_id_salt("path-pattern-rotation"), ui)
            .selected_text(label(*value)),
        ui,
        |ui| {
            for r in [Rotation::Along, Rotation::FromStart, Rotation::Upright] {
                ui.selectable_value(value, r, label(r));
            }
        },
    );
}

/// A pattern on a path's switches (#629), and the kind they change it to.
fn path_options(ui: &mut Ui, doc: &Document, r: &Recipe, units: Units) -> Option<RecipeKind> {
    let kind = &r.kind;
    let mut next = kind.clone();
    let RecipeKind::AlongPath {
        spread,
        rotation,
        flip,
        ..
    } = &mut next
    else {
        return None;
    };
    crate::theme::whole_controls(ui, |ui| {
        let by = match spread {
            Spread::Count(_) => By::Count,
            Spread::Spacing(_) => By::Spacing,
            Spread::Percent(_) => By::Percent,
        };
        if let Some(to) = crate::theme::segmented(ui, by, &BY).filter(|to| *to != by) {
            // The copies stay where they are, as near as the new way can
            // say it (#755).
            *spread = same_spread(doc, kind, &r.sources, to, units).unwrap_or_else(|| match to {
                By::Count => Spread::Count("6".to_owned()),
                By::Spacing => Spread::Spacing("20".to_owned()),
                By::Percent => Spread::Percent("150".to_owned()),
            });
        }
    });
    crate::theme::whole_controls(ui, |ui| {
        ui.label("rotation");
        rotation_box(ui, rotation);
    });
    crate::theme::checkbox(ui, flip, "flip direction");
    (next != *kind).then_some(next)
}

/// A rectangular pattern's other options, as when it is made (#588): each
/// direction's axis and Symmetric, and whether there is a second one. The
/// kind they change it to. A picked direction line stays until X or Y is
/// chosen: picking one needs the canvas.
fn linear_options(ui: &mut Ui, kind: &RecipeKind) -> Option<RecipeKind> {
    let RecipeKind::Linear { dir1, dir2 } = kind else {
        return None;
    };
    let (mut one, mut two) = (dir1.clone(), dir2.clone());
    let mut second = two.is_some();
    let row = |ui: &mut Ui, label: &str, d: &mut LinearDir| {
        crate::theme::whole_controls(ui, |ui| {
            ui.label(label);
            let now = match d.axis {
                Axis::X => 0u8,
                Axis::Y => 1,
                Axis::Line(_) => 2,
            };
            let line = [(0, "X"), (1, "Y"), (2, "Line")];
            let opts = if now == 2 { &line[..] } else { &line[..2] };
            match crate::theme::segmented(ui, now, opts) {
                Some(0) => d.axis = Axis::X,
                Some(1) => d.axis = Axis::Y,
                _ => {}
            }
            crate::theme::checkbox(ui, &mut d.symmetric, "symmetric");
        });
    };
    row(ui, "direction 1", &mut one);
    crate::theme::checkbox(ui, &mut second, "second direction");
    if second && two.is_none() {
        two = Some(LinearDir {
            axis: Axis::Y,
            count: "2".to_owned(),
            spacing: "20".to_owned(),
            symmetric: false,
        });
    } else if !second {
        two = None;
    }
    if let Some(d) = &mut two {
        row(ui, "direction 2", d);
    }
    let next = RecipeKind::Linear {
        dir1: one,
        dir2: two,
    };
    (next != *kind).then_some(next)
}

/// The Include options, the same wherever they are: the timeline and the
/// Pattern, Mirror and Offset dialogs. Returns whether either changed.
pub(crate) fn include_boxes(ui: &mut Ui, fill: &mut bool, style: &mut bool) -> bool {
    let a = crate::theme::checkbox(ui, fill, "Region fill")
        .on_hover_text(INCLUDE_FILL_HINT)
        .changed();
    let b = crate::theme::checkbox(ui, style, "Style")
        .on_hover_text(INCLUDE_STYLE_HINT)
        .changed();
    a || b
}

/// `add` (the recipe's creation) with the Include options, where they differ
/// from what a new recipe has (`fill` off, `style` as `starts`). The recipe
/// takes the next ID, as a new recipe always does.
pub(crate) fn with_include(
    doc: &locus_doc::Document,
    add: Command,
    fill: bool,
    style: bool,
    starts: bool,
) -> Command {
    if !fill && style == starts {
        return add;
    }
    let id = RecipeId::new(doc.next_id());
    Command::Compound {
        label: add.label(),
        commands: vec![add, Command::SetRecipeInclude { id, fill, style }],
    }
}

/// What the options do (#536).
pub(crate) const INCLUDE_FILL_HINT: &str = "The copies take the source's region fill, opacity and \
     gradient, and follow it. Filling a copy's own region overrides it.";
pub(crate) const INCLUDE_STYLE_HINT: &str = "The copies take the source's stroke style and follow \
     it. Off, they have the default style.";

#[cfg(test)]
mod tests {
    use super::*;
    use locus_doc::{Axis, LinearDir};

    fn recipe(kind: RecipeKind) -> Recipe {
        Recipe {
            kind,
            sources: Vec::new(),
            pool: Vec::new(),
            active: 0,
            suppressed: Default::default(),
            constraints: Vec::new(),
            feature_suppressed: false,
            include_fill: false,
            include_style: true,
            offset_style: None,
        }
    }

    fn dir(count: &str) -> LinearDir {
        LinearDir {
            axis: Axis::X,
            count: count.to_owned(),
            spacing: "10".to_owned(),
            symmetric: false,
        }
    }

    /// #892: Explode and Remove wrap whole in the narrowest pane.
    #[test]
    fn explode_and_remove_stay_whole_in_a_narrow_pane() {
        let r = recipe(RecipeKind::Offset {
            distance: -3.0,
            sharp: false,
            expr: None,
            of: None,
        });
        let mut view = RecipesView::default();
        let texts = crate::testutil::narrow_texts(|ui| {
            // As deep as a row's body in the Browser.
            ui.indent("body", |ui| {
                ui.indent("deeper", |ui| {
                    let mut cmds = Vec::new();
                    let doc = locus_doc::Document::new();
                    view.editor(ui, &doc, RecipeId::new(1), &r, Units::Mm, &mut cmds);
                });
            });
        });
        crate::testutil::assert_whole(&texts, &["Explode", "Remove"]);
    }

    /// The mockup's right-hand summaries: "2×2", "−3 mm".
    #[test]
    fn rows_summarise_their_recipe() {
        let grid = recipe(RecipeKind::Linear {
            dir1: dir("2"),
            dir2: Some(dir(" 2 ")),
        });
        assert_eq!(detail(&grid, Units::Mm), "2×2");
        let offset = recipe(RecipeKind::Offset {
            distance: -3.0,
            sharp: false,
            expr: None,
            of: None,
        });
        assert_eq!(detail(&offset, Units::Mm), Units::Mm.format_len(-3.0));
        let named = recipe(RecipeKind::Offset {
            distance: -3.0,
            sharp: false,
            expr: Some("-kerf".to_owned()),
            of: None,
        });
        assert_eq!(detail(&named, Units::Mm), "-kerf");
    }
}

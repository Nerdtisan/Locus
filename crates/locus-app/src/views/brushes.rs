// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Brushes pane (#435, M6 design §5, ADR 0019 decision 1): the
//! document's own brushes and the user's library, with the bundled starters.
//!
//! Clicking a brush draws the selection with it (or makes it the current
//! style with nothing selected); a library brush is copied into the document
//! first, so the file opens anywhere. Document changes are commands, one
//! undo step each (SPEC §11). The library is user settings, not the
//! document, so changing it is not undoable.

use super::brush_ui::{self, Ask};
use crate::actions::Shell;
use crate::settings::Settings;
use crate::state::AppState;
use egui::{RichText, ScrollArea, TextEdit, Ui};
use locus_doc::brush_art::{ArtDir, artwork};
use locus_doc::{
    ArtColour, ArtFit, Artwork, Brush, BrushId, BrushKind, BrushUse, Command, PatternFit, Span,
};
use locus_export::brushes as library;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Show {
    #[default]
    All,
    Document,
    Library,
}

/// A brush in the pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pick {
    Doc(BrushId),
    /// By uid: bundled or the user's.
    Lib(u64),
}

/// Transient pane state (never part of the document, SPEC §11).
#[derive(Debug, Default)]
pub struct BrushesView {
    search: String,
    show: Show,
    picked: Option<Pick>,
    /// The name being typed, for the picked brush.
    name: Option<(Pick, String)>,
    /// A used brush that asked to be deleted.
    confirm: Option<BrushId>,
    /// The brush being made from the selection.
    draft: Option<Draft>,
    /// How a tile set from the selection is read (#433).
    tile: (ArtDir, bool),
}

/// The kinds of brush made from artwork.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Type {
    Art,
    Scatter,
    Pattern,
}

impl Type {
    fn name(self) -> &'static str {
        match self {
            Self::Art => "Art",
            Self::Pattern => "Pattern",
            Self::Scatter => "Scatter",
        }
    }

    /// A brush of this kind with `art`, its options at their defaults.
    fn kind(self, art: Artwork) -> BrushKind {
        match self {
            Self::Art => BrushKind::Art {
                art,
                fit: ArtFit::Stretch,
                start_len: 0.0,
                end_len: 0.0,
                colour: ArtColour::Keep,
            },
            // Copies half their length apart.
            Self::Scatter => BrushKind::Scatter {
                size: Span::fixed(1.0),
                spacing: Span::fixed(art.length * 1.5),
                offset: Span::fixed(0.0),
                rotation: Span::fixed(0.0),
                along: true,
                colour: ArtColour::Keep,
                art,
            },
            Self::Pattern => BrushKind::Pattern {
                side: art,
                outer: None,
                inner: None,
                start: None,
                end: None,
                fit: PatternFit::Stretch,
                spacing: 0.0,
                colour: ArtColour::Keep,
            },
        }
    }
}

/// A brush's main artwork.
fn main_art(kind: &mut BrushKind) -> Option<&mut Artwork> {
    match kind {
        BrushKind::Calligraphic { .. } => None,
        BrushKind::Art { art, .. } | BrushKind::Scatter { art, .. } => Some(art),
        BrushKind::Pattern { side, .. } => Some(side),
    }
}

/// Which way runs along the path, and whether closed shapes are filled; did
/// it change?
fn reading(ui: &mut Ui, dir: &mut ArtDir, fill_closed: &mut bool) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.weak("Along the path");
        for (v, label, tip) in [
            (
                ArtDir::Right,
                "→",
                "Left to right on the page runs along the path",
            ),
            (
                ArtDir::Up,
                "↑",
                "Bottom to top on the page runs along the path",
            ),
            (
                ArtDir::Left,
                "←",
                "Right to left on the page runs along the path",
            ),
            (
                ArtDir::Down,
                "↓",
                "Top to bottom on the page runs along the path",
            ),
        ] {
            if ui
                .selectable_label(*dir == v, label)
                .on_hover_text(tip)
                .clicked()
            {
                *dir = v;
                changed = true;
            }
        }
    });
    changed
        | crate::theme::checkbox(ui, fill_closed, "Fill closed shapes")
            .on_hover_text("Closed shapes become solid; a region's own fill is always kept")
            .changed()
}

/// New from selection (#431): what is asked before the brush is made.
#[derive(Debug)]
struct Draft {
    ids: Vec<locus_doc::EntityId>,
    dir: ArtDir,
    fill_closed: bool,
    of: Type,
    brush: Result<Brush, String>,
}

impl Draft {
    fn new(app: &AppState, ids: Vec<locus_doc::EntityId>) -> Self {
        let mut d = Self {
            ids,
            dir: ArtDir::Right,
            fill_closed: false,
            of: Type::Art,
            brush: Err(String::new()),
        };
        d.rebuild(app);
        d
    }

    /// The artwork again, keeping the name and options.
    fn rebuild(&mut self, app: &AppState) {
        let doc = app.document();
        self.brush = match artwork(doc, &self.ids, self.dir, self.fill_closed) {
            Err(e) => Err(e.to_string()),
            Ok(art) => Ok(match self.brush.as_ref().ok().cloned() {
                Some(mut b) => {
                    if let Some(a) = main_art(&mut b.kind) {
                        *a = art;
                    }
                    b
                }
                None => Brush {
                    name: self.name(app),
                    uid: 0,
                    kind: self.of.kind(art),
                },
            }),
        };
    }

    /// "Art 1", the first that is free.
    fn name(&self, app: &AppState) -> String {
        (1..)
            .map(|i| format!("{} {i}", self.of.name()))
            .find(|n| app.document().brushes().values().all(|b| b.name != *n))
            .unwrap_or_default()
    }

    /// Makes it another kind of brush, with the same artwork.
    fn retype(&mut self, app: &AppState, of: Type) {
        let old = self.name(app);
        self.of = of;
        let new = self.name(app);
        if let Ok(b) = &mut self.brush
            && let Some(art) = main_art(&mut b.kind)
        {
            b.kind = of.kind(art.clone());
            // A name of its own stays.
            if b.name == old {
                b.name = new;
            }
        }
    }
}

/// The library as shown: the bundled starters, then the user's own.
fn all_library(settings: &Settings) -> Vec<Brush> {
    let mut v = library::starters();
    v.extend(settings.brushes.iter().cloned());
    v
}

/// The document's copy of library brush `uid`.
fn doc_copy(app: &AppState, uid: u64) -> Option<BrushId> {
    app.document()
        .brushes()
        .iter()
        .find(|(_, b)| uid != 0 && b.uid == uid)
        .map(|(id, _)| *id)
}

impl AppState {
    /// Draw the selection with one of the document's brushes, or make it the
    /// current style's.
    pub(crate) fn apply_doc_brush(&mut self, id: BrushId) {
        let ids = crate::views::style::styled(self.document(), &self.selected());
        self.brush_ask(&ids, Ask::Use(Some(brush_ui::new_use(self.document(), id))));
    }

    /// The same for a library brush: its document copy if there is one, else
    /// a new copy, added and applied in one step.
    pub(crate) fn apply_library_brush(&mut self, b: &Brush) {
        if let Some(id) = doc_copy(self, b.uid) {
            self.apply_doc_brush(id);
            return;
        }
        let ids = crate::views::style::styled(self.document(), &self.selected());
        self.add_brush(b.clone(), &ids);
    }

    /// Add `brush` and draw `ids` with it (none: the current style).
    pub(crate) fn add_brush(
        &mut self,
        brush: Brush,
        ids: &[locus_doc::EntityId],
    ) -> Option<BrushId> {
        let before = self.document().brushes().clone();
        let ok = self.apply_reporting(&Command::AddBrush {
            brush,
            apply: ids.to_vec(),
        });
        let new = self
            .document()
            .brushes()
            .keys()
            .copied()
            .find(|b| !before.contains_key(b))
            .filter(|_| ok)?;
        if ids.is_empty() {
            self.doc.current_style.line.brush = Some(BrushUse::new(new.get()));
        }
        Some(new)
    }

    /// Save a document brush to the library: over its library twin when it
    /// has one of the user's, else as a new one, which it is then linked to.
    pub(crate) fn save_brush_to_library(&mut self, id: BrushId, settings: &mut Settings) {
        let Some(b) = self.document().brush(id).cloned() else {
            return;
        };
        if let Some(twin) = settings.brushes.iter_mut().find(|x| x.uid == b.uid) {
            *twin = b;
            return;
        }
        if settings.brushes.len() >= library::MAX_LIBRARY_BRUSHES {
            self.doc.notice = Some("The brush library is full".to_owned());
            return;
        }
        let b = Brush {
            uid: library::next_uid(&settings.brushes),
            ..b
        };
        settings.brushes.push(b.clone());
        self.apply_reporting(&Command::EditBrush { id, brush: b });
    }
}

/// The selected shapes as a tile.
fn tile(app: &AppState, dir: ArtDir, fill_closed: bool) -> Result<Artwork, String> {
    let ids = app.brush_sources();
    if ids.is_empty() {
        return Err("Select the shapes for the tile first".to_owned());
    }
    artwork(app.document(), &ids, dir, fill_closed).map_err(|e| e.to_string())
}

/// A copy's name: "Nib 1 copy".
fn copy_of(b: &Brush) -> Brush {
    let mut name: String = b
        .name
        .chars()
        .take(locus_stroke::MAX_BRUSH_NAME - 5)
        .collect();
    name.push_str(" copy");
    Brush {
        name,
        uid: 0,
        ..b.clone()
    }
}

impl BrushesView {
    pub fn ui(&mut self, ui: &mut Ui, app: &mut AppState, settings: &mut Settings) {
        ui.horizontal(|ui| {
            ui.add(
                TextEdit::singleline(&mut self.search)
                    .hint_text("Search")
                    .desired_width(90.0),
            );
            if let Some(s) = crate::theme::segmented(
                ui,
                self.show,
                &[
                    (Show::All, "All"),
                    (Show::Document, "Document"),
                    (Show::Library, "Library"),
                ],
            ) {
                self.show = s;
            }
        });
        ui.separator();
        let needle = self.search.trim().to_lowercase();
        let hit = |b: &Brush| needle.is_empty() || b.name.to_lowercase().contains(&needle);
        let mut clicked = None;
        ScrollArea::vertical()
            .max_height((ui.available_height() - 210.0).max(80.0))
            .auto_shrink([false, true])
            .show(ui, |ui| {
                if self.show != Show::Library {
                    ui.label(RichText::new("IN THIS DOCUMENT").small().strong());
                    let mut any = false;
                    for (id, b) in app.document().brushes().iter().filter(|(_, b)| hit(b)) {
                        any = true;
                        let n = app.document().brush_users(*id).len();
                        let uses = super::canvas::count(n, "use", "uses");
                        if self.row(ui, Pick::Doc(*id), b, &uses) {
                            clicked = Some(Pick::Doc(*id));
                        }
                    }
                    if !any {
                        ui.weak("None yet. Click a library brush to use it.");
                    }
                }
                if self.show != Show::Document {
                    ui.add_space(4.0);
                    ui.label(RichText::new("LIBRARY").small().strong());
                    for b in all_library(settings).iter().filter(|b| hit(b)) {
                        let tag = if library::is_starter(b.uid) {
                            "bundled"
                        } else {
                            ""
                        };
                        if self.row(ui, Pick::Lib(b.uid), b, tag) {
                            clicked = Some(Pick::Lib(b.uid));
                        }
                    }
                }
            });
        if let Some(p) = clicked {
            self.picked = Some(p);
            self.confirm = None;
            match p {
                Pick::Doc(id) => app.apply_doc_brush(id),
                Pick::Lib(uid) => {
                    if let Some(b) = all_library(settings).into_iter().find(|b| b.uid == uid) {
                        app.apply_library_brush(&b);
                    }
                }
            }
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("New nib")
                .on_hover_text("A calligraphic brush; draws the selection with it")
                .clicked()
            {
                let ids = crate::views::style::styled(app.document(), &app.selected());
                let nib = brush_ui::new_nib(app.document(), app.stroke_width_of(&ids));
                self.picked = app.add_brush(nib, &ids).map(Pick::Doc);
            }
            let ids = app.brush_sources();
            if ui
                .add_enabled(!ids.is_empty(), egui::Button::new("New from selection"))
                .on_hover_text("Make a brush that draws the selected shapes along a path")
                .on_disabled_hover_text("Select the shapes to make a brush from first")
                .clicked()
            {
                self.draft = Some(Draft::new(app, ids));
            }
            if ui
                .button("Import…")
                .on_hover_text("Add the brushes of a .locusbrush file to the library")
                .clicked()
            {
                app.view.shell.push(Shell::ImportBrushes);
            }
        });
        if self.draft.is_some() {
            self.draft_ui(ui, app);
            return;
        }
        self.details(ui, app, settings);
    }

    /// New from selection: the options, a preview, then Create or Cancel.
    fn draft_ui(&mut self, ui: &mut Ui, app: &mut AppState) {
        let Some(mut d) = self.draft.take() else {
            return;
        };
        ui.separator();
        ui.label(RichText::new("New brush from selection").strong());
        let (mut create, mut cancel) = (false, false);
        ui.horizontal(|ui| {
            ui.weak("Type");
            let types = [Type::Art, Type::Scatter, Type::Pattern].map(|t| (t, t.name()));
            if let Some(of) = crate::theme::segmented(ui, d.of, &types) {
                d.retype(app, of);
            }
        });
        ui.weak(match d.of {
            Type::Art => "One copy, stretched along the whole path.",
            Type::Scatter => "Copies along the path, evenly or at random.",
            Type::Pattern => "Tiles repeated along the path, with corner and end tiles.",
        });
        if reading(ui, &mut d.dir, &mut d.fill_closed) {
            d.rebuild(app);
        }
        let (dir, fill_closed) = (d.dir, d.fill_closed);
        let make = || tile(app, dir, fill_closed);
        let mut side = None;
        match &mut d.brush {
            Err(e) => {
                ui.label(e.as_str());
            }
            Ok(b) => {
                let width = ui.available_width().clamp(80.0, 260.0);
                brush_ui::picture(ui, b, egui::vec2(width, 90.0));
                ui.horizontal(|ui| {
                    ui.weak("Name");
                    ui.add(
                        TextEdit::singleline(&mut b.name)
                            .char_limit(locus_stroke::MAX_BRUSH_NAME)
                            .desired_width(160.0),
                    );
                });
                if let Some(mut new) = brush_ui::fields(ui, b, Some(&make)) {
                    if main_art(&mut new.kind) != main_art(&mut b.kind) {
                        side = Some(app.brush_sources());
                    }
                    *b = new;
                }
            }
        }
        // The side tile set again: the arrows now turn those shapes.
        if let Some(ids) = side {
            d.ids = ids;
        }
        ui.horizontal(|ui| {
            create = ui
                .add_enabled(d.brush.is_ok(), egui::Button::new("Create brush"))
                .on_hover_text("Add it to this document; then select a path and click it")
                .clicked();
            cancel = ui.button("Cancel").clicked();
        });
        if create && let Ok(b) = d.brush.clone() {
            let current = app.doc.current_style.line.brush.clone();
            self.picked = app.add_brush(b, &[]).map(Pick::Doc);
            // The artwork stays as it is, and drawing goes on as before.
            app.doc.current_style.line.brush = current;
            app.doc.notice =
                Some("Brush made: select a path and click the brush to use it".to_owned());
        } else if !cancel {
            self.draft = Some(d);
        }
    }

    /// One brush in the list; was it clicked?
    fn row(&self, ui: &mut Ui, pick: Pick, b: &Brush, tag: &str) -> bool {
        ui.horizontal(|ui| {
            brush_ui::picture(ui, b, egui::vec2(64.0, 34.0));
            let on = self.picked == Some(pick);
            let hit = ui
                .selectable_label(on, &b.name)
                .on_hover_text("Click to draw the selection with it")
                .clicked();
            ui.weak(tag);
            hit
        })
        .inner
    }

    /// The picked brush: its fields and what can be done with it.
    fn details(&mut self, ui: &mut Ui, app: &mut AppState, settings: &mut Settings) {
        let Some(pick) = self.picked else {
            ui.weak("Click a brush to draw the selection with it.");
            return;
        };
        let brush = match pick {
            Pick::Doc(id) => app.document().brush(id).cloned(),
            Pick::Lib(uid) => all_library(settings).into_iter().find(|b| b.uid == uid),
        };
        // Undone, deleted or another document.
        let Some(brush) = brush else {
            self.picked = None;
            return;
        };
        let locked = matches!(pick, Pick::Lib(uid) if library::is_starter(uid));
        let mut edited = None;
        if locked {
            ui.label(RichText::new(&brush.name).strong());
            ui.weak("Bundled, read only. Duplicate it to change it.");
        } else {
            edited = self.name_field(ui, pick, &brush);
            if matches!(
                brush.kind,
                BrushKind::Pattern { .. } | BrushKind::Scatter { .. }
            ) {
                reading(ui, &mut self.tile.0, &mut self.tile.1);
            }
            let (dir, fill_closed) = self.tile;
            let make = || tile(app, dir, fill_closed);
            let of = edited.as_ref().unwrap_or(&brush);
            if let Some(b) = brush_ui::fields(ui, of, Some(&make)) {
                edited = Some(b);
            }
        }
        if let Some(b) = edited.filter(|b| b.validate().is_ok()) {
            match pick {
                Pick::Doc(id) => {
                    app.apply_reporting(&Command::EditBrush { id, brush: b });
                }
                Pick::Lib(uid) => {
                    if let Some(x) = settings.brushes.iter_mut().find(|x| x.uid == uid) {
                        *x = b;
                    }
                }
            }
        }
        ui.horizontal_wrapped(|ui| {
            if ui.button("Duplicate").clicked() {
                self.duplicate(app, settings, pick, &brush);
            }
            if ui
                .add_enabled(!locked, egui::Button::new("Delete"))
                .clicked()
            {
                self.delete(app, settings, pick);
            }
            if ui
                .button("Export…")
                .on_hover_text("Write it to a .locusbrush file")
                .clicked()
            {
                app.view.brush_export = vec![brush.clone()];
                app.view.shell.push(Shell::ExportBrushes);
            }
            if let Pick::Doc(id) = pick {
                let twin = all_library(settings)
                    .into_iter()
                    .find(|b| brush.uid != 0 && b.uid == brush.uid);
                let differs = twin.as_ref().is_some_and(|t| *t != brush);
                if twin.is_none() || differs {
                    let tip = if differs && !library::is_starter(brush.uid) {
                        "Change the library's copy to match this one"
                    } else {
                        "Keep it for other documents"
                    };
                    if ui.button("Save to library").on_hover_text(tip).clicked() {
                        app.save_brush_to_library(id, settings);
                    }
                }
                if let Some(t) = twin.filter(|_| differs)
                    && ui
                        .button("Update from library")
                        .on_hover_text("Change this document's copy to match the library")
                        .clicked()
                {
                    app.apply_reporting(&Command::EditBrush { id, brush: t });
                }
            }
        });
        if let (Pick::Doc(id), true) = (
            pick,
            matches!(self.confirm, Some(c) if Pick::Doc(c) == pick),
        ) {
            let n = app.document().brush_users(id).len();
            ui.horizontal_wrapped(|ui| {
                let uses = super::canvas::count(n, "object uses", "objects use");
                ui.label(format!("{uses} it."));
                if ui.button("Replace with plain stroke").clicked() {
                    self.confirm = None;
                    self.picked = None;
                    app.apply_reporting(&Command::RemoveBrush {
                        id,
                        replace_with_plain: true,
                    });
                }
                if ui.button("Cancel").clicked() {
                    self.confirm = None;
                }
            });
        }
    }

    /// The name, committed when the field is left; the renamed brush then.
    fn name_field(&mut self, ui: &mut Ui, pick: Pick, brush: &Brush) -> Option<Brush> {
        let mut text = match &self.name {
            Some((p, t)) if *p == pick => t.clone(),
            _ => brush.name.clone(),
        };
        let r = ui.add(
            TextEdit::singleline(&mut text)
                .char_limit(locus_stroke::MAX_BRUSH_NAME)
                .desired_width(160.0),
        );
        if r.has_focus() {
            self.name = Some((pick, text));
            return None;
        }
        let typed = self.name.take().filter(|(p, _)| *p == pick)?;
        let name = typed.1.trim().to_owned();
        (!name.is_empty() && name != brush.name).then(|| Brush {
            name,
            ..brush.clone()
        })
    }

    fn duplicate(&mut self, app: &mut AppState, settings: &mut Settings, pick: Pick, b: &Brush) {
        match pick {
            Pick::Doc(_) => {
                let current = app.doc.current_style.line.brush.clone();
                self.picked = app.add_brush(copy_of(b), &[]).map(Pick::Doc);
                // A copy isn't a pick: drawing goes on as before.
                app.doc.current_style.line.brush = current;
            }
            Pick::Lib(_) => {
                if settings.brushes.len() >= library::MAX_LIBRARY_BRUSHES {
                    app.doc.notice = Some("The brush library is full".to_owned());
                    return;
                }
                let copy = Brush {
                    uid: library::next_uid(&settings.brushes),
                    ..copy_of(b)
                };
                self.picked = Some(Pick::Lib(copy.uid));
                settings.brushes.push(copy);
            }
        }
    }

    fn delete(&mut self, app: &mut AppState, settings: &mut Settings, pick: Pick) {
        match pick {
            Pick::Doc(id) if !app.document().brush_users(id).is_empty() => {
                self.confirm = Some(id);
            }
            Pick::Doc(id) => {
                self.picked = None;
                app.apply_reporting(&Command::RemoveBrush {
                    id,
                    replace_with_plain: false,
                });
            }
            Pick::Lib(uid) => {
                self.picked = None;
                settings.brushes.retain(|b| b.uid != uid);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use locus_doc::{Document, Editor, Geom, Style};
    use locus_geom::Vec2;

    fn app_with_line() -> (AppState, locus_doc::EntityId) {
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let mut add = |geom| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                geom,
                style: Style::default(),
            })
            .unwrap()
            .entities[0]
        };
        let a = add(Geom::Point { pos: Vec2::ZERO });
        let b = add(Geom::Point {
            pos: Vec2::new(9.0, 4.0),
        });
        let l = add(Geom::Line { start: a, end: b });
        let mut app = AppState::default();
        app.load(ed.into_document());
        app.select_entities(&[l]);
        (app, l)
    }

    /// #435: a library brush is copied in once, applied in one step, and
    /// reused after that.
    #[test]
    fn a_library_brush_is_copied_in_once_and_applied() {
        let (mut app, l) = app_with_line();
        let s = library::starters();
        app.apply_library_brush(&s[0]);
        assert_eq!(app.document().brushes().len(), 1);
        let id = *app.document().brushes().keys().next().unwrap();
        assert_eq!(app.document().brush_users(id), vec![l]);
        app.undo();
        assert!(app.document().brushes().is_empty(), "one undo step");
        app.redo();
        app.apply_library_brush(&s[1]);
        app.apply_library_brush(&s[0]);
        assert_eq!(app.document().brushes().len(), 2, "its copy is reused");
        assert_eq!(app.document().brush_users(id), vec![l]);
    }

    /// With nothing selected a brush becomes the current style's.
    #[test]
    fn with_nothing_selected_it_becomes_the_current_style() {
        let mut app = AppState::default();
        app.apply_library_brush(&library::starters()[0]);
        let id = *app.document().brushes().keys().next().unwrap();
        assert_eq!(
            app.drawing_style().line.brush,
            Some(BrushUse::new(id.get()))
        );
    }

    /// Save to library links the document's copy; saving again updates the
    /// library's, and a bundled brush is never overwritten.
    #[test]
    fn save_to_library_links_and_then_updates() {
        let (mut app, _) = app_with_line();
        let mut settings = Settings::default();
        app.apply_library_brush(&library::starters()[0]);
        let id = *app.document().brushes().keys().next().unwrap();
        app.save_brush_to_library(id, &mut settings);
        assert_eq!(settings.brushes.len(), 1);
        let uid = settings.brushes[0].uid;
        assert!(!library::is_starter(uid));
        assert_eq!(app.document().brush(id).unwrap().uid, uid);
        let mut b = app.document().brush(id).unwrap().clone();
        b.name = "Mine".to_owned();
        app.brush_ask(&[], Ask::Edit(id, b));
        app.save_brush_to_library(id, &mut settings);
        assert_eq!(settings.brushes.len(), 1);
        assert_eq!(settings.brushes[0].name, "Mine");
        assert_eq!(library::starters()[0].name, "Broad nib 45°");
    }

    /// Deleting a used brush asks first; duplicating leaves drawing alone.
    #[test]
    fn delete_asks_while_used_and_duplicate_keeps_the_current_style() {
        let (mut app, l) = app_with_line();
        let mut settings = Settings::default();
        app.apply_library_brush(&library::starters()[0]);
        let id = *app.document().brushes().keys().next().unwrap();
        let mut v = BrushesView::default();
        v.delete(&mut app, &mut settings, Pick::Doc(id));
        assert_eq!(v.confirm, Some(id));
        assert_eq!(app.document().brush_users(id), vec![l], "still there");
        let before = app.doc.current_style.line.brush.clone();
        let b = app.document().brush(id).unwrap().clone();
        v.duplicate(&mut app, &mut settings, Pick::Doc(id), &b);
        assert_eq!(app.document().brushes().len(), 2);
        assert_eq!(app.doc.current_style.line.brush, before);
        // A bundled brush duplicates into the user's library.
        v.duplicate(
            &mut app,
            &mut settings,
            Pick::Lib(1),
            &library::starters()[0],
        );
        assert_eq!(settings.brushes.len(), 1);
        let uid = settings.brushes[0].uid;
        v.delete(&mut app, &mut settings, Pick::Lib(uid));
        assert!(settings.brushes.is_empty());
    }

    /// #433: New from selection makes either type of the same artwork, under
    /// its own default name, and a tile comes from what is selected now.
    #[test]
    fn a_draft_changes_type_and_tiles_come_from_the_selection() {
        let (mut app, l) = app_with_line();
        let mut d = Draft::new(&app, vec![l]);
        let art = main_art(&mut d.brush.clone().unwrap().kind).cloned();
        d.retype(&app, Type::Pattern);
        let mut b = d.brush.clone().unwrap();
        assert_eq!(b.name, "Pattern 1");
        assert_eq!(main_art(&mut b.kind).cloned(), art);
        assert!(b.validate().is_ok());
        d.rebuild(&app);
        assert!(matches!(d.brush.unwrap().kind, BrushKind::Pattern { .. }));
        assert!(tile(&app, ArtDir::Right, false).is_ok());
        app.select_entities(&[]);
        assert!(tile(&app, ArtDir::Right, false).is_err());
    }

    /// #432: each time a random brush is applied it gets a seed of its own.
    #[test]
    fn a_random_brush_is_seeded_anew_each_time_it_is_applied() {
        let (mut app, l) = app_with_line();
        let leaves = library::starters()
            .into_iter()
            .find(|b| b.name == "Leaves")
            .unwrap();
        app.apply_library_brush(&leaves);
        let id = *app.document().brushes().keys().next().unwrap();
        let seed = |app: &AppState| {
            let e = app.document().entity(l).unwrap();
            e.style.line.brush.as_ref().unwrap().seed
        };
        let first = seed(&app);
        app.apply_doc_brush(id);
        assert_ne!(seed(&app), first);
        app.undo();
        assert_eq!(seed(&app), first, "one undo step");
    }

    /// #615, the owner's case: Leaves set to Size 115 to 232 % through the
    /// app changes the canvas strokes the next frame draws, and undo puts
    /// the small leaves back.
    #[test]
    fn an_edited_brush_redraws_the_canvas() {
        let (mut app, _) = app_with_line();
        let layer = Document::default_layer();
        app.apply_reporting(&Command::SetLayerProps {
            id: layer,
            props: locus_doc::LayerProps {
                operation: Some(locus_doc::Operation::Draw),
                ..locus_doc::LayerProps::default()
            },
        });
        let leaves = library::starters()
            .into_iter()
            .find(|b| b.name == "Leaves")
            .unwrap();
        app.apply_library_brush(&leaves);
        let id = *app.document().brushes().keys().next().unwrap();
        let drawn = |app: &AppState| {
            let mut m = app.doc.stroke_mesh.borrow_mut();
            m.refresh(app.doc.scene_stamp, app.document(), &app.doc.scene);
            m.parts(false)
                .flat_map(|(t, _)| t.to_vec())
                .collect::<Vec<_>>()
        };
        let small = drawn(&app);
        assert!(!small.is_empty());
        let mut b = leaves.clone();
        if let locus_stroke::BrushKind::Scatter { size, .. } = &mut b.kind {
            *size = locus_stroke::Span {
                min: 1.15,
                max: 2.32,
            };
        }
        assert!(app.apply_reporting(&Command::EditBrush { id, brush: b }));
        let large = drawn(&app);
        assert_ne!(large, small, "the canvas follows the edit");
        let fresh = {
            let mut m = crate::views::canvas::StrokeMesh::default();
            m.refresh(0, app.document(), &app.doc.scene);
            m.parts(false)
                .flat_map(|(t, _)| t.to_vec())
                .collect::<Vec<_>>()
        };
        assert_eq!(large, fresh);
        app.undo();
        assert_eq!(drawn(&app), small, "undo");
    }

    #[test]
    fn copies_keep_within_the_name_limit() {
        let mut b = library::starters()[0].clone();
        b.name = "é".repeat(locus_stroke::MAX_BRUSH_NAME);
        assert!(copy_of(&b).validate().is_ok());
    }
}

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
use egui::{RichText, ScrollArea, Sense, TextEdit, Ui};
use locus_doc::brush_art::{ArtDir, artwork_with, has_line_style, line_weight};
use locus_doc::{
    ArtColour, ArtFit, Artwork, Brush, BrushId, BrushKind, BrushUse, Command, EntityId, PatternFit,
    Span,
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Pick {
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
    tile: Reading,
    /// The kind of the last brush made from the selection (#616).
    kind: Option<Type>,
    /// A library brush was clicked while the document has only an edited
    /// copy of it: its uid, that copy (#616) and what it was clicked for.
    ask: Option<(u64, BrushId, Vec<EntityId>)>,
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
            Self::Art => "Art brush",
            Self::Pattern => "Pattern brush",
            Self::Scatter => "Scatter brush",
        }
    }

    /// One line on what it draws.
    fn tip(self) -> &'static str {
        match self {
            Self::Art => "One copy, stretched along the whole path.",
            Self::Scatter => "Copies along the path, evenly or at random.",
            Self::Pattern => "Tiles repeated along the path, with corner and end tiles.",
        }
    }

    /// A brush of this kind with `art`, its options at their defaults.
    fn kind(self, art: Artwork) -> BrushKind {
        match self {
            Self::Art => BrushKind::Art {
                taper: Default::default(),
                art,
                fit: ArtFit::Stretch,
                start_len: 0.0,
                end_len: 0.0,
                colour: ArtColour::Keep,
            },
            // Copies half their length apart.
            Self::Scatter => BrushKind::Scatter {
                side: Default::default(),
                size: Span::fixed(1.0),
                spacing: Span::fixed(art.length * 1.5),
                offset: Span::fixed(0.0),
                rotation: Span::fixed(0.0),
                along: true,
                colour: ArtColour::Keep,
                jitter: locus_stroke::ColourJitter::Off,
                max_colours: locus_stroke::DEFAULT_MAX_COLOURS,
                art,
            },
            Self::Pattern => BrushKind::Pattern {
                mirror: false,
                offset: 0.0,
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

/// How selected shapes are read as artwork (#433, #618).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Reading {
    /// Which way on the page runs along the path.
    dir: ArtDir,
    /// Closed shapes become solid.
    fill_closed: bool,
    /// Dashes, extra strokes, caps and the like are kept as shapes (#618).
    keep_style: bool,
    /// Every line thin whatever its width (Ignore line widths, #665).
    thin_lines: bool,
}

impl Default for Reading {
    fn default() -> Self {
        Self {
            dir: ArtDir::Right,
            fill_closed: false,
            keep_style: true,
            thin_lines: false,
        }
    }
}

/// Which way runs along the path, whether closed shapes are filled and,
/// when `styled` (the selection has a line style), whether it is kept; did
/// it change?
fn reading(ui: &mut Ui, r: &mut Reading, styled: bool) -> bool {
    let dir = &mut r.dir;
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
    changed |= crate::theme::checkbox(ui, &mut r.fill_closed, "Fill closed shapes")
        .on_hover_text("Closed shapes become solid; a region's own fill is always kept")
        .changed();
    if styled {
        changed |= crate::theme::checkbox(ui, &mut r.keep_style, "Keep line style")
            .on_hover_text(concat!(
                "Dashes, extra strokes, caps, joins and width profiles stay as drawn. ",
                "Off: each line is a plain stroke at its width"
            ))
            .changed();
    }
    changed |= crate::theme::checkbox(ui, &mut r.thin_lines, "Ignore line widths")
        .on_hover_text("Every line becomes a thin outline, whatever its width")
        .changed();
    changed
}

/// Lines at least this share of the artwork's size wide look heavy in a
/// brush (#665).
const HEAVY_LINES: f64 = 0.1;

/// What to say when lines `width` mm wide are heavy for artwork `across`
/// mm (#665): the canvas shows lines thin unless Stroke width is on, so a
/// small drawing's brush can surprise.
fn heavy_note(width: f64, across: f64) -> Option<String> {
    (width >= across * HEAVY_LINES).then(|| {
        format!(
            concat!(
                "The lines are {width:.2} mm wide on artwork {across:.2} mm across, ",
                "so they look heavy in the brush. Draw the artwork larger, ",
                "make its lines thinner, or tick Ignore line widths."
            ),
            width = width,
            across = across,
        )
    })
}

/// New from selection (#431): what is asked before the brush is made.
#[derive(Debug)]
struct Draft {
    ids: Vec<locus_doc::EntityId>,
    read: Reading,
    of: Type,
    brush: Result<Brush, String>,
    /// Shown in the pane; another brush picked keeps it, hidden (#616).
    shown: bool,
}

impl Draft {
    fn new(app: &AppState, ids: Vec<locus_doc::EntityId>, of: Type) -> Self {
        let mut d = Self {
            ids,
            read: Reading::default(),
            of,
            brush: Err(String::new()),
            shown: true,
        };
        d.rebuild(app);
        d
    }

    /// The artwork again, keeping the name and options.
    fn rebuild(&mut self, app: &AppState) {
        let doc = app.document();
        let r = self.read;
        let art = artwork_with(
            doc,
            &self.ids,
            r.dir,
            r.fill_closed,
            r.keep_style,
            r.thin_lines,
        );
        self.brush = match art {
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

    /// "Art brush 1", the first that is free.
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
    v.extend(settings.library.brushes.iter().cloned());
    v
}

/// The document's copy of library brush `b`, as the library has it.
fn doc_copy(app: &AppState, b: &Brush) -> Option<BrushId> {
    app.document()
        .brushes()
        .iter()
        .find(|(_, d)| b.uid != 0 && *d == b)
        .map(|(id, _)| *id)
}

/// A document copy of library brush `uid`, edited or not.
fn linked_copy(app: &AppState, uid: u64) -> Option<BrushId> {
    app.document()
        .brushes()
        .iter()
        .find(|(_, b)| uid != 0 && b.uid == uid)
        .map(|(id, _)| *id)
}

/// The library's brush a document brush was copied from.
fn twin(settings: &Settings, b: &Brush) -> Option<Brush> {
    all_library(settings)
        .into_iter()
        .find(|t| b.uid != 0 && t.uid == b.uid)
}

/// What puts a document copy back as its library brush has it: "Restore
/// original" for a bundled brush, else "Update from library".
fn restore_label(uid: u64) -> &'static str {
    if library::is_starter(uid) {
        "Restore original"
    } else {
        "Update from library"
    }
}

impl AppState {
    /// Is a tool that draws new lines active? Then a picked brush is for
    /// those, whatever is selected (#705, owner 2026-12-15).
    pub(crate) fn draws_new(&self) -> bool {
        use crate::tools::Tool;
        !matches!(self.tool(), Tool::Select | Tool::Measure)
    }

    /// What a brush picked now draws: the selection, or nothing yet, which
    /// makes it the brush new lines get.
    pub(crate) fn brush_targets(&self) -> Vec<EntityId> {
        if self.draws_new() {
            return Vec::new();
        }
        crate::views::style::styled(self.document(), &self.selected())
    }

    /// Draw `ids` with one of the document's brushes, or with none make it
    /// the current style's.
    pub(crate) fn apply_doc_brush(&mut self, id: BrushId, ids: &[EntityId]) {
        self.brush_ask(ids, Ask::Use(Some(brush_ui::new_use(self.document(), id))));
    }

    /// The same for a library brush, as the library has it (#616): its
    /// document copy when that matches, else a new copy, added and applied
    /// in one step. When the document has only an edited copy nothing is
    /// done and that copy is returned, for the pane to ask what to do.
    pub(crate) fn apply_library_brush(&mut self, b: &Brush, ids: &[EntityId]) -> Option<BrushId> {
        if let Some(id) = doc_copy(self, b) {
            self.apply_doc_brush(id, ids);
            return None;
        }
        if let Some(id) = linked_copy(self, b.uid) {
            return Some(id);
        }
        self.add_brush(b.clone(), ids);
        None
    }

    /// Put document brush `id` back as `original` and draw `ids` with it, in one undo step (#616).
    pub(crate) fn restore_and_apply(&mut self, id: BrushId, original: Brush, ids: &[EntityId]) {
        let edit = Command::EditBrush {
            id,
            brush: original,
        };
        if ids.is_empty() {
            if self.apply_reporting(&edit) {
                self.doc.current_style.line.brush = Some(brush_ui::new_use(self.document(), id));
            }
            return;
        }
        let draw = Command::SetStyle {
            entities: ids.to_vec(),
            patch: locus_doc::StylePatch {
                brush: Some(Some(brush_ui::new_use(self.document(), id))),
                ..locus_doc::StylePatch::default()
            },
        };
        self.apply_reporting(&Command::Compound {
            label: "Restore brush".to_owned(),
            commands: vec![edit, draw],
        });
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
        if let Some(twin) = settings.library.brushes.iter_mut().find(|x| x.uid == b.uid) {
            *twin = b;
            return;
        }
        if settings.library.brushes.len() >= library::MAX_LIBRARY_BRUSHES {
            self.doc.notice = Some("The brush library is full".to_owned());
            return;
        }
        let b = Brush {
            uid: library::next_uid(&settings.library.brushes),
            ..b
        };
        settings.library.brushes.push(b.clone());
        self.apply_reporting(&Command::EditBrush { id, brush: b });
    }
}

/// The selected shapes as a tile.
fn tile(app: &AppState, r: Reading) -> Result<Artwork, String> {
    let ids = app.brush_sources();
    if ids.is_empty() {
        return Err("Select the shapes for the tile first".to_owned());
    }
    artwork_with(
        app.document(),
        &ids,
        r.dir,
        r.fill_closed,
        r.keep_style,
        r.thin_lines,
    )
    .map_err(|e| e.to_string())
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

/// How many paths are drawn with brush `id`. `brush_users` also lists a new
/// line's end points, which show no brush, and each side of a rectangle.
pub(crate) fn brush_paths(doc: &locus_doc::Document, id: BrushId) -> usize {
    let mut seen = std::collections::BTreeSet::new();
    let mut n = 0;
    for e in doc.brush_users(id) {
        if seen.contains(&e) {
            continue;
        }
        // Empty for a point, which draws nothing.
        let path = crate::chain::chain(doc, e);
        n += usize::from(!path.is_empty());
        seen.extend(path);
    }
    n
}

/// Which brush new lines get (#705), and, as the canvas draws them thin
/// while **Stroke width** is off, the way to see it.
fn new_lines_note(ui: &mut Ui, app: &mut AppState) {
    if !app.draws_new() {
        return;
    }
    let Some(name) = app
        .drawing_style()
        .line
        .brush
        .and_then(|u| Some(app.document().brush(BrushId::new(u.brush))?.name.clone()))
    else {
        return;
    };
    ui.weak(format!("New lines are drawn with {name}."));
    if app.stroke_preview() {
        return;
    }
    let mut show = false;
    ui.horizontal_wrapped(|ui| {
        ui.weak("They look thin: Stroke width is off.");
        show = ui
            .small_button("Show stroke width")
            .on_hover_text("Draw strokes at their true width (View ▸ Stroke width)")
            .clicked();
    });
    if show {
        app.set_stroke_preview(true);
    }
}

/// A brush being dragged from the pane while that is in a window of its own
/// (#613). The system gives the whole drag's pointer to that window, so the
/// main one never sees it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FarBrush {
    pub(crate) pick: Pick,
    /// The pointer in the main window's points.
    pub(crate) at: egui::Pos2,
    pub(crate) released: bool,
}

/// Where a window's inside is on the desktop, and its scale: each screen may
/// have its own, so windows only share pixels.
#[derive(Clone, Copy, Debug)]
pub(crate) struct OnDesktop {
    inside: egui::Rect,
    scale: f32,
}

impl OnDesktop {
    /// The window drawn now; `None` where the system doesn't say (Wayland).
    pub(crate) fn of(ctx: &egui::Context) -> Option<Self> {
        Some(Self {
            inside: ctx.input(|i| i.viewport().inner_rect)?,
            scale: ctx.pixels_per_point(),
        })
    }

    /// `p`, in this window's points, in `other`'s.
    fn point_in(self, p: egui::Pos2, other: Self) -> egui::Pos2 {
        let px = (self.inside.min + p.to_vec2()).to_vec2() * self.scale;
        (px / other.scale - other.inside.min.to_vec2()).to_pos2()
    }
}

/// A brush being dragged out of the pane, and the window the drag began in.
/// Locus keeps it: egui drops its drag payload when any button is let go
/// (#1046).
#[derive(Clone, Copy)]
struct Held {
    pick: Pick,
    window: egui::ViewportId,
}

fn held_id() -> egui::Id {
    egui::Id::unique("locus.brush.held")
}

fn hold(ctx: &egui::Context, pick: Pick) {
    let window = ctx.viewport_id();
    ctx.data_mut(|d| d.insert_temp(held_id(), Held { pick, window }));
}

fn let_go(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<Held>(held_id()));
}

fn held_here(ctx: &egui::Context) -> Option<Held> {
    ctx.data(|d| d.get_temp::<Held>(held_id()))
        .filter(|h| h.window == ctx.viewport_id())
}

/// Esc drops a brush this window is dragging, and does nothing else.
pub(crate) fn esc_drops_brush(ctx: &egui::Context) {
    if held_here(ctx).is_some()
        && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
    {
        let_go(ctx);
    }
}

/// The brush a drag begun in this window holds, and whether the left button
/// was let go this frame, which is said once. Gone too when Locus loses the
/// focus, as the release may never arrive.
pub(crate) fn held_brush(ctx: &egui::Context) -> Option<(Pick, bool)> {
    let held = held_here(ctx)?;
    let (down, released, focused) = ctx.input(|i| {
        let p = &i.pointer;
        (p.primary_down(), p.primary_released(), i.focused)
    });
    if released || !down || !focused {
        let_go(ctx);
    }
    (focused && (released || down)).then_some((held.pick, released))
}

/// The brush being dragged out of this window, the pane's own, for the main
/// window's canvas. `None` while the pointer is still over this one.
pub(crate) fn far_brush(ctx: &egui::Context, main: OnDesktop) -> Option<FarBrush> {
    esc_drops_brush(ctx);
    let (pick, released) = held_brush(ctx)?;
    let here = OnDesktop::of(ctx)?;
    // Not the latest position: let go outside the window, Windows says in the
    // same frame that the pointer left, which clears that one.
    let p = ctx.input(|i| i.pointer.interact_pos())?;
    if egui::Rect::from_min_size(egui::Pos2::ZERO, here.inside.size()).contains(p) {
        return None;
    }
    Some(FarBrush {
        pick,
        at: here.point_in(p, main),
        released,
    })
}

/// A row's id, the same from frame to frame.
pub(crate) fn row_id(pick: Pick) -> egui::Id {
    egui::Id::unique(("locus.brush.row", pick))
}

impl BrushesView {
    pub fn ui(&mut self, ui: &mut Ui, app: &mut AppState, settings: &mut Settings) {
        ui.horizontal(|ui| {
            let r = ui.add(
                TextEdit::singleline(&mut self.search)
                    .hint_text("Search")
                    .desired_width(90.0),
            );
            crate::theme::named(r, "Search brushes");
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
        let new = app.brush_targets().is_empty();
        ScrollArea::vertical()
            .max_height((ui.available_height() - 210.0).max(80.0))
            .auto_shrink([false, true])
            .show(ui, |ui| {
                crate::theme::follow_focus_in(ui, |ui| {
                    if self.show != Show::Library {
                        ui.label(RichText::new("IN THIS DOCUMENT").small().strong());
                        let mut any = false;
                        for (id, b) in app.document().brushes().iter().filter(|(_, b)| hit(b)) {
                            any = true;
                            let n = brush_paths(app.document(), *id);
                            let mut tag = super::canvas::count(n, "use", "uses");
                            if twin(settings, b).is_some_and(|t| t != *b) {
                                tag.push_str(", edited");
                            }
                            if self.row(ui, Pick::Doc(*id), b, &tag, new) {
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
                            if self.row(ui, Pick::Lib(b.uid), b, tag, new) {
                                clicked = Some(Pick::Lib(b.uid));
                            }
                        }
                    }
                })
            });
        let mut ids = app.brush_targets();
        // Dropped on a path: the canvas selected it; draw it, whichever tool
        // is active.
        if let Some(p) = app.view.dropped_brush.take() {
            clicked = Some(p);
            ids = crate::views::style::styled(app.document(), &app.selected());
        }
        if let Some(p) = clicked {
            self.picked = Some(p);
            self.confirm = None;
            self.ask = None;
            // The draft waits, hidden, so the picked brush's fields show.
            if let Some(d) = &mut self.draft {
                d.shown = false;
            }
            match p {
                Pick::Doc(id) => app.apply_doc_brush(id, &ids),
                Pick::Lib(uid) => {
                    if let Some(b) = all_library(settings).into_iter().find(|b| b.uid == uid)
                        && let Some(copy) = app.apply_library_brush(&b, &ids)
                    {
                        self.ask = Some((uid, copy, ids));
                    }
                }
            }
        }
        self.ask_ui(ui, app, settings);
        new_lines_note(ui, app);
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("New nib")
                .on_hover_text(if app.draws_new() {
                    "A calligraphic brush; new lines are drawn with it"
                } else {
                    "A calligraphic brush; draws the selection with it"
                })
                .clicked()
            {
                let ids = app.brush_targets();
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
                self.draft = Some(Draft::new(app, ids, self.kind.unwrap_or(Type::Art)));
            }
            if ui
                .button("Import…")
                .on_hover_text("Add the brushes of a .locusbrush file to the library")
                .clicked()
            {
                app.view.shell.push(Shell::ImportBrushes);
            }
        });
        match &mut self.draft {
            Some(d) if d.shown => {
                self.draft_ui(ui, app);
                return;
            }
            Some(d) => {
                let (mut back, mut drop) = (false, false);
                ui.horizontal_wrapped(|ui| {
                    ui.label("Unfinished: New brush from selection.");
                    back = ui.button("Continue").clicked();
                    drop = ui.button("Discard").clicked();
                });
                d.shown = back;
                if drop {
                    self.draft = None;
                }
                if back {
                    return;
                }
            }
            None => {}
        }
        self.details(ui, app, settings);
    }

    /// The question a library brush with only an edited document copy asks
    /// (#616): use that copy, put it back as the library has it, or add the
    /// library's as another brush.
    fn ask_ui(&mut self, ui: &mut Ui, app: &mut AppState, settings: &Settings) {
        let Some((uid, copy, ids)) = self.ask.clone() else {
            return;
        };
        let original = all_library(settings).into_iter().find(|b| b.uid == uid);
        let (Some(original), Some(edited)) = (original, app.document().brush(copy).cloned()) else {
            self.ask = None;
            return;
        };
        ui.separator();
        ui.label(format!(
            "This document has an edited copy of {}. Which one?",
            original.name
        ));
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Use the edited copy")
                .on_hover_text("Draw with this document's edited copy")
                .clicked()
            {
                self.ask = None;
                self.picked = Some(Pick::Doc(copy));
                app.apply_doc_brush(copy, &ids);
            }
            if ui
                .button(restore_label(uid))
                .on_hover_text(
                    "Change this document's copy back to the library's; every use in this document changes",
                )
                .clicked()
            {
                self.ask = None;
                self.picked = Some(Pick::Doc(copy));
                app.restore_and_apply(copy, original.clone(), &ids);
            }
            if ui
                .button("Add as another brush")
                .on_hover_text(format!(
                    "Keep the edited {} and add the library's as a second brush",
                    edited.name
                ))
                .clicked()
            {
                self.ask = None;
                self.picked = app.add_brush(original.clone(), &ids).map(Pick::Doc);
            }
            if ui.button("Cancel").clicked() {
                self.ask = None;
            }
        });
    }

    /// New from selection: the kind first, then the options, a preview, then
    /// Create or Cancel.
    fn draft_ui(&mut self, ui: &mut Ui, app: &mut AppState) {
        let Some(mut d) = self.draft.take() else {
            return;
        };
        ui.separator();
        ui.label(RichText::new("New brush from selection").strong());
        let (mut create, mut cancel) = (false, false);
        // The kind as pictures, one line each (#616).
        let w = ((ui.available_width() - 8.0) / 3.0).max(60.0);
        let art = d.brush.as_ref().ok().and_then(|b| {
            let mut k = b.kind.clone();
            main_art(&mut k).cloned()
        });
        let mut of = None;
        ui.horizontal(|ui| {
            for t in [Type::Art, Type::Scatter, Type::Pattern] {
                let id = egui::Id::unique(("locus.brush.type", t.name()));
                let size = egui::vec2(w - 8.0, 36.0);
                let shown = art.as_ref().map(|art| Brush {
                    name: String::new(),
                    uid: 0,
                    kind: t.kind(art.clone()),
                });
                let r = brush_ui::card(ui, id, d.of == t, |ui| {
                    ui.set_width(w - 4.0);
                    ui.vertical(|ui| {
                        if let Some(shown) = &shown {
                            brush_ui::picture(ui, shown, size);
                        }
                        let name = RichText::new(t.name()).strong();
                        ui.add(egui::Label::new(name).selectable(false));
                        let tip = RichText::new(t.tip()).small();
                        ui.add(egui::Label::new(tip).wrap().selectable(false));
                    });
                });
                // Larger on hover (#655).
                let r = r.on_hover_ui(|ui| {
                    ui.label(t.tip());
                    if let Some(shown) = &shown {
                        brush_ui::enlarged(ui, shown, size);
                    }
                });
                if r.clicked() {
                    of = Some(t);
                }
            }
        });
        if let Some(t) = of.filter(|t| *t != d.of) {
            d.retype(app, t);
        }
        self.kind = Some(d.of);
        let styled = has_line_style(app.document(), &d.ids);
        if reading(ui, &mut d.read, styled) {
            d.rebuild(app);
        }
        let read = d.read;
        let make = || tile(app, read);
        let mut side = None;
        match &mut d.brush {
            Err(e) => {
                ui.label(e.as_str());
            }
            Ok(b) => {
                brush_ui::samples(ui, b, ui.available_width().clamp(120.0, 320.0));
                let heavy = line_weight(app.document(), &d.ids)
                    .filter(|_| !read.thin_lines)
                    .and_then(|(width, across)| heavy_note(width, across));
                if let Some(note) = heavy {
                    ui.add(egui::Label::new(note).wrap());
                }
                ui.horizontal(|ui| {
                    ui.weak("Name");
                    let r = ui.add(
                        TextEdit::singleline(&mut b.name)
                            .char_limit(locus_stroke::MAX_BRUSH_NAME)
                            .desired_width(160.0),
                    );
                    crate::theme::named(r, "Brush name");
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
                .on_disabled_hover_text("Fix what is said above first")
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

    /// One brush in the list, picture, name and tag one click target
    /// (#616); was it clicked?
    fn row(&self, ui: &mut Ui, pick: Pick, b: &Brush, tag: &str, new: bool) -> bool {
        let on = self.picked == Some(pick);
        let size = egui::vec2(64.0, 34.0);
        let r = brush_ui::card_sensing(ui, row_id(pick), on, Sense::click_and_drag(), |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                brush_ui::picture(ui, b, size);
                // Not selectable text: a click anywhere is the row's.
                ui.add(egui::Label::new(&b.name).selectable(false));
                ui.add(egui::Label::new(RichText::new(tag).weak()).selectable(false));
            });
        });
        // Resting on the row, or reaching it with Tab, shows the picture
        // larger (#655).
        // Dragged onto a path, it draws that path (#613, design §5).
        if r.drag_started_by(egui::PointerButton::Primary) {
            hold(ui.ctx(), pick);
        }
        let tip = |ui: &mut Ui| {
            ui.label(if new {
                "Click to draw new lines with it, or drag it onto a path"
            } else {
                "Click to draw the selection with it, or drag it onto a path"
            });
            brush_ui::enlarged(ui, b, size);
        };
        if r.has_focus() {
            r.show_tooltip_ui(tip);
            return r.clicked();
        }
        r.on_hover_ui(tip).clicked()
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
        brush_ui::samples(ui, &brush, ui.available_width().clamp(120.0, 320.0));
        // What an edit here reaches (#616).
        let reach = match pick {
            Pick::Lib(_) if locked => "Bundled, read only. Duplicate it to change it.".to_owned(),
            Pick::Lib(_) => {
                "Changes here change the library's brush; documents keep their own copies."
                    .to_owned()
            }
            Pick::Doc(id) => {
                let n = brush_paths(app.document(), id);
                format!(
                    "Changes here redraw {} in this document, and nothing else.",
                    super::canvas::count(n, "use", "uses")
                )
            }
        };
        if locked {
            ui.label(RichText::new(&brush.name).strong());
        }
        ui.weak(format!("{}. {reach}", brush_ui::kind_name(&brush.kind)));
        if !locked {
            edited = self.name_field(ui, pick, &brush);
            if matches!(
                brush.kind,
                BrushKind::Pattern { .. } | BrushKind::Scatter { .. }
            ) {
                let styled = has_line_style(app.document(), &app.brush_sources());
                reading(ui, &mut self.tile, styled);
            }
            let read = self.tile;
            let make = || tile(app, read);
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
                    if let Some(x) = settings.library.brushes.iter_mut().find(|x| x.uid == uid) {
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
                .add_enabled(!locked, egui::Button::new("Delete")).on_disabled_hover_text("Bundled brushes can't be deleted")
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
                let twin = twin(settings, &brush);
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
                        .button(restore_label(brush.uid))
                        .on_hover_text(
                            "Change this document's copy back to the library's; every use in this document changes",
                        )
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
            let n = brush_paths(app.document(), id);
            ui.horizontal_wrapped(|ui| {
                let uses = super::canvas::count(n, "path uses", "paths use");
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
        let r = crate::theme::named(r, "Brush name");
        if r.has_focus() {
            self.name = Some((pick, text));
            return None;
        }
        // Esc leaves the name as it was (#517).
        if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.name = None;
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
                if settings.library.brushes.len() >= library::MAX_LIBRARY_BRUSHES {
                    app.doc.notice = Some("The brush library is full".to_owned());
                    return;
                }
                let copy = Brush {
                    uid: library::next_uid(&settings.library.brushes),
                    ..copy_of(b)
                };
                self.picked = Some(Pick::Lib(copy.uid));
                settings.library.brushes.push(copy);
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
                settings.library.brushes.retain(|b| b.uid != uid);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;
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
        app.apply_library_brush(&s[0], &app.brush_targets());
        assert_eq!(app.document().brushes().len(), 1);
        let id = *app.document().brushes().keys().next().unwrap();
        assert_eq!(app.document().brush_users(id), vec![l]);
        app.undo();
        assert!(app.document().brushes().is_empty(), "one undo step");
        app.redo();
        app.apply_library_brush(&s[1], &app.brush_targets());
        app.apply_library_brush(&s[0], &app.brush_targets());
        assert_eq!(app.document().brushes().len(), 2, "its copy is reused");
        assert_eq!(app.document().brush_users(id), vec![l]);
    }

    /// #688 (owner, b11): the pen brushes are in the Brushes panel's library,
    /// and a new nib, from the panel or the Inspector, is a pressure nib.
    #[test]
    fn the_panel_offers_pressure_nibs_and_new_nibs_are_pressure_nibs() {
        use locus_stroke::{BrushKind, Variation};
        let pressure = |b: &locus_stroke::Brush| {
            matches!(
                b.kind,
                BrushKind::Calligraphic {
                    variation: Variation::Pressure { .. },
                    ..
                }
            )
        };
        let (mut app, _) = app_with_line();
        let pens: Vec<_> = library::starters().into_iter().filter(pressure).collect();
        assert!(
            pens.len() >= 2,
            "bundled pen brushes in the panel's library"
        );
        app.apply_library_brush(&pens[0], &app.brush_targets());
        let doc = app.document();
        assert!(
            doc.brushes()
                .values()
                .any(|b| b.name == pens[0].name && pressure(b))
        );
        let nib = brush_ui::new_nib(app.document(), 0.4);
        assert!(pressure(&nib), "New nib draws by pen pressure");
    }

    /// With nothing selected a brush becomes the current style's.
    #[test]
    fn with_nothing_selected_it_becomes_the_current_style() {
        let mut app = AppState::default();
        app.apply_library_brush(&library::starters()[0], &app.brush_targets());
        let id = *app.document().brushes().keys().next().unwrap();
        assert_eq!(
            app.drawing_style().line.brush,
            Some(BrushUse::new(id.get()))
        );
    }

    /// #705: the pane says which brush new lines get and why they look thin,
    /// and its button shows their width.
    #[test]
    fn the_pane_says_what_new_lines_get() {
        let (mut app, _) = app_with_line();
        app.set_tool(crate::tools::Tool::Line);
        app.apply_library_brush(&library::starters()[0], &app.brush_targets());
        let name = library::starters()[0].name.clone();
        let mut v = BrushesView::default();
        let mut settings = Settings::default();
        let ctx = egui::Context::default();
        let mut says = |app: &mut AppState, t: &str| {
            let out = ctx
                .run_ui(egui::RawInput::default(), |ui| {
                    v.ui(ui, app, &mut settings);
                })
                .cleared();
            out.shapes.iter().any(|s| match &s.shape {
                egui::Shape::Text(x) => x.galley.text().contains(t),
                _ => false,
            })
        };
        let gets = format!("New lines are drawn with {name}.");
        assert!(says(&mut app, &gets));
        assert!(says(&mut app, "They look thin"));
        app.set_stroke_preview(true);
        assert!(says(&mut app, &gets) && !says(&mut app, "They look thin"));
        app.set_tool(crate::tools::Tool::Select);
        assert!(!says(&mut app, &gets));
    }

    /// A path counts once, however many entities carry the brush.
    #[test]
    fn a_brush_use_is_a_path() {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::Pick as At;
        use crate::tools::Tool;
        let mut app = AppState::default();
        app.set_tool(Tool::Line);
        let b = app.apply_library_brush(&library::starters()[0], &[]);
        assert_eq!(b, None);
        let id = app.document().brushes().iter().next().unwrap().0;
        let id = *id;
        let draw = |app: &mut AppState, tool, at: &[(f64, f64)]| {
            app.set_tool(tool);
            for &(x, y) in at {
                let p = At::free(Vec2::new(x, y));
                app.tool_event(ToolEvent::Click(p), None, Units::Mm);
            }
            app.set_tool(Tool::Select);
            brush_paths(app.document(), id)
        };
        assert_eq!(draw(&mut app, Tool::Line, &[(0.0, 0.0), (30.0, 0.0)]), 1);
        let rect = [(0.0, 10.0), (30.0, 20.0)];
        assert_eq!(draw(&mut app, Tool::RectCorner, &rect), 2);
        let circle = [(60.0, 0.0), (70.0, 0.0)];
        assert_eq!(draw(&mut app, Tool::Circle, &circle), 3);
    }

    /// #705: with a drawing tool active a picked brush is for new lines, and
    /// the selected line stays as it is; with Select it draws the selection.
    #[test]
    fn a_drawing_tool_takes_the_picked_brush() {
        use crate::tools::Tool;
        let (mut app, l) = app_with_line();
        let brush = |app: &AppState| {
            let e = app.document().entity(l).unwrap();
            e.style.line.brush.is_some()
        };
        assert_eq!(app.brush_targets(), [l]);
        for tool in Tool::DRAWING {
            app.set_tool(tool);
            assert!(app.brush_targets().is_empty(), "{tool:?}");
        }
        app.apply_library_brush(&library::starters()[0], &app.brush_targets());
        assert!(!brush(&app));
        assert!(app.drawing_style().line.brush.is_some());
        app.set_tool(Tool::Select);
        app.apply_library_brush(&library::starters()[1], &app.brush_targets());
        assert!(brush(&app));
    }

    /// Save to library links the document's copy; saving again updates the
    /// library's, and a bundled brush is never overwritten.
    #[test]
    fn save_to_library_links_and_then_updates() {
        let (mut app, _) = app_with_line();
        let mut settings = Settings::default();
        app.apply_library_brush(&library::starters()[0], &app.brush_targets());
        let id = *app.document().brushes().keys().next().unwrap();
        app.save_brush_to_library(id, &mut settings);
        assert_eq!(settings.library.brushes.len(), 1);
        let uid = settings.library.brushes[0].uid;
        assert!(!library::is_starter(uid));
        assert_eq!(app.document().brush(id).unwrap().uid, uid);
        let mut b = app.document().brush(id).unwrap().clone();
        b.name = "Mine".to_owned();
        app.brush_ask(&[], Ask::Edit(id, b));
        app.save_brush_to_library(id, &mut settings);
        assert_eq!(settings.library.brushes.len(), 1);
        assert_eq!(settings.library.brushes[0].name, "Mine");
        assert_eq!(library::starters()[0].name, "Broad nib 45°");
    }

    /// Deleting a used brush asks first; duplicating leaves drawing alone.
    #[test]
    fn delete_asks_while_used_and_duplicate_keeps_the_current_style() {
        let (mut app, l) = app_with_line();
        let mut settings = Settings::default();
        app.apply_library_brush(&library::starters()[0], &app.brush_targets());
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
        assert_eq!(settings.library.brushes.len(), 1);
        let uid = settings.library.brushes[0].uid;
        v.delete(&mut app, &mut settings, Pick::Lib(uid));
        assert!(settings.library.brushes.is_empty());
    }

    /// #433: New from selection makes either type of the same artwork, under
    /// its own default name, and a tile comes from what is selected now.
    #[test]
    fn a_draft_changes_type_and_tiles_come_from_the_selection() {
        let (mut app, l) = app_with_line();
        let mut d = Draft::new(&app, vec![l], Type::Art);
        let art = main_art(&mut d.brush.clone().unwrap().kind).cloned();
        d.retype(&app, Type::Pattern);
        let mut b = d.brush.clone().unwrap();
        assert_eq!(b.name, "Pattern brush 1");
        assert_eq!(main_art(&mut b.kind).cloned(), art);
        assert!(b.validate().is_ok());
        d.rebuild(&app);
        assert!(matches!(d.brush.unwrap().kind, BrushKind::Pattern { .. }));
        assert!(tile(&app, Reading::default()).is_ok());
        app.select_entities(&[]);
        assert!(tile(&app, Reading::default()).is_err());
    }

    /// #432: each time a random brush is applied it gets a seed of its own.
    #[test]
    fn a_random_brush_is_seeded_anew_each_time_it_is_applied() {
        let (mut app, l) = app_with_line();
        let leaves = library::starters()
            .into_iter()
            .find(|b| b.name == "Leaves")
            .unwrap();
        app.apply_library_brush(&leaves, &app.brush_targets());
        let id = *app.document().brushes().keys().next().unwrap();
        let seed = |app: &AppState| {
            let e = app.document().entity(l).unwrap();
            e.style.line.brush.as_ref().unwrap().seed
        };
        let first = seed(&app);
        app.apply_doc_brush(id, &app.brush_targets());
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
        app.apply_library_brush(&leaves, &app.brush_targets());
        let id = *app.document().brushes().keys().next().unwrap();
        let drawn = |app: &AppState| {
            let mut m = app.doc.stroke_mesh.borrow_mut();
            m.refresh(app.doc.scene_stamp, app.document(), &app.doc.scene);
            m.parts(false, f64::INFINITY)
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
            m.parts(false, f64::INFINITY)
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

    /// Drives the real Brushes pane, a frame at a time (#616, #621).
    struct Pane {
        ctx: egui::Context,
        v: BrushesView,
        settings: Settings,
        time: f64,
    }

    impl Pane {
        fn new() -> Self {
            Self {
                ctx: egui::Context::default(),
                v: BrushesView::default(),
                settings: Settings::default(),
                time: 0.0,
            }
        }

        fn frame(&mut self, app: &mut AppState, events: Vec<egui::Event>) {
            self.time += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(320.0, 2400.0),
                )),
                time: Some(self.time),
                events,
                ..egui::RawInput::default()
            };
            let (v, settings) = (&mut self.v, &mut self.settings);
            let _ = self
                .ctx
                .run_ui(input, |ui| v.ui(ui, app, settings))
                .cleared();
        }

        fn click(&mut self, app: &mut AppState, at: egui::Pos2) {
            let press = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            self.frame(app, vec![egui::Event::PointerMoved(at), press(true)]);
            self.frame(app, vec![press(false)]);
            self.frame(app, vec![]);
        }

        fn rect(&self, id: egui::Id) -> egui::Rect {
            self.ctx.read_response(id).unwrap().rect
        }

        /// The widest brush picture drawn this frame, in points: a picture
        /// is the one kind of mesh the pane draws (#655).
        fn widest_picture(&mut self, app: &mut AppState, events: Vec<egui::Event>) -> f32 {
            self.pictures(app, events)
                .iter()
                .map(egui::Rect::width)
                .fold(0.0, f32::max)
        }

        /// Where each brush picture drawn this frame lies.
        fn pictures(&mut self, app: &mut AppState, events: Vec<egui::Event>) -> Vec<egui::Rect> {
            self.time += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(320.0, 2400.0),
                )),
                time: Some(self.time),
                events,
                ..egui::RawInput::default()
            };
            let (v, settings) = (&mut self.v, &mut self.settings);
            let out = self
                .ctx
                .run_ui(input, |ui| v.ui(ui, app, settings))
                .cleared();
            out.shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Mesh(m) if !m.vertices.is_empty() => Some(m.calc_bounds()),
                    _ => None,
                })
                .collect()
        }

        /// Is `text` drawn this frame, as one piece of text?
        fn shows(&mut self, app: &mut AppState, text: &str) -> bool {
            self.time += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(320.0, 2400.0),
                )),
                time: Some(self.time),
                ..egui::RawInput::default()
            };
            let (v, settings) = (&mut self.v, &mut self.settings);
            let out = self
                .ctx
                .run_ui(input, |ui| v.ui(ui, app, settings))
                .cleared();
            out.shapes.iter().any(|c| match &c.shape {
                egui::Shape::Text(t) => t.galley.text() == text,
                _ => false,
            })
        }

        /// The centre of the widget labelled `label`, as a screen reader
        /// finds it; `None` when it isn't shown.
        fn labelled(&mut self, app: &mut AppState, label: &str) -> Option<egui::Pos2> {
            self.ctx.enable_accesskit();
            self.time += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(320.0, 2400.0),
                )),
                time: Some(self.time),
                ..egui::RawInput::default()
            };
            let (v, settings) = (&mut self.v, &mut self.settings);
            let out = self
                .ctx
                .run_ui(input, |ui| v.ui(ui, app, settings))
                .cleared();
            let tree = out.platform_output.accesskit_update?;
            tree.nodes
                .iter()
                .find(|(_, n)| n.label().is_some_and(|l| l == label))
                .and_then(|(_, n)| n.bounds())
                .map(|b| egui::pos2(b.x0.midpoint(b.x1) as f32, b.y0.midpoint(b.y1) as f32))
        }
    }

    /// The bundled starter named `name`.
    fn starter(name: &str) -> Brush {
        library::starters()
            .into_iter()
            .find(|b| b.name == name)
            .unwrap()
    }

    /// #616 item 4: the picture, the name and the tag are one click target;
    /// Enter on a focused row clicks it too.
    #[test]
    fn the_whole_row_is_one_click_target() {
        let (mut app, l) = app_with_line();
        let mut p = Pane::new();
        p.frame(&mut app, vec![]);
        let rope = starter("Rope");
        let id = row_id(Pick::Lib(rope.uid));
        let r = p.rect(id);
        // On the picture, at the row's left.
        p.click(&mut app, egui::pos2(r.left() + 20.0, r.center().y));
        assert_eq!(p.v.picked, Some(Pick::Lib(rope.uid)), "picture");
        assert_eq!(app.document().brushes().len(), 1);
        let copy = *app.document().brushes().keys().next().unwrap();
        assert_eq!(app.document().brush_users(copy), vec![l]);
        // On the tag of the document's row ("1 use"), towards its right.
        let doc = row_id(Pick::Doc(copy));
        p.frame(&mut app, vec![]);
        let r = p.rect(doc);
        p.v.picked = None;
        p.click(&mut app, egui::pos2(r.right() - 10.0, r.center().y));
        assert_eq!(p.v.picked, Some(Pick::Doc(copy)), "tag");
        // On the name, between the two.
        p.v.picked = None;
        p.click(&mut app, egui::pos2(r.left() + 90.0, r.center().y));
        assert_eq!(p.v.picked, Some(Pick::Doc(copy)), "name");
        // The keyboard: a focused row clicks on Enter.
        let marker = starter("Flat marker");
        let id = row_id(Pick::Lib(marker.uid));
        p.ctx.memory_mut(|m| m.request_focus(id));
        p.frame(&mut app, vec![]);
        assert!(p.ctx.memory(|m| m.has_focus(id)), "a row takes focus");
        let enter = |pressed| egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        p.frame(&mut app, vec![enter(true)]);
        p.frame(&mut app, vec![enter(false)]);
        assert_eq!(p.v.picked, Some(Pick::Lib(marker.uid)), "Enter");
    }

    /// #655: resting on a row shows its picture larger, and so does
    /// focusing the row with the keyboard.
    #[test]
    fn a_brush_picture_shows_larger_on_hover_and_focus() {
        let (mut app, _) = app_with_line();
        let mut p = Pane::new();
        p.frame(&mut app, vec![]);
        let row = p.rect(row_id(Pick::Lib(starter("Rope").uid)));
        assert!(p.widest_picture(&mut app, vec![]) <= 64.0, "rows only");
        let at = egui::pos2(row.left() + 20.0, row.center().y);
        // Moved there once, then resting past the tooltip delay.
        p.frame(&mut app, vec![egui::Event::PointerMoved(at)]);
        for _ in 0..8 {
            p.frame(&mut app, vec![]);
        }
        let big = p.widest_picture(&mut app, vec![]);
        assert!(big > 64.0 * 2.0, "hover: {big}");
        // The keyboard: the pointer gone, a focused row shows the same.
        p.frame(&mut app, vec![egui::Event::PointerGone]);
        for _ in 0..8 {
            p.frame(&mut app, vec![]);
        }
        assert!(p.widest_picture(&mut app, vec![]) <= 64.0, "closed");
        let id = row_id(Pick::Lib(starter("Frame").uid));
        p.ctx.memory_mut(|m| m.request_focus(id));
        p.frame(&mut app, vec![]);
        let big = p.widest_picture(&mut app, vec![]);
        assert!(big > 64.0 * 2.0, "focus: {big}");
    }

    /// #665: the New from selection previews show larger on hover too, as
    /// the brush rows do (#655).
    #[test]
    fn a_new_brush_preview_shows_larger_on_hover() {
        let (mut app, l) = app_with_line();
        let mut p = Pane::new();
        p.v.draft = Some(Draft::new(&app, vec![l], Type::Art));
        // Proportional: no kept-ends picture (#613) among the previews.
        if let Some(Ok(b)) = p.v.draft.as_mut().map(|d| &mut d.brush)
            && let BrushKind::Art { fit, .. } = &mut b.kind
        {
            *fit = locus_doc::ArtFit::Proportional;
        }
        p.frame(&mut app, vec![]);
        let shown = p.pictures(&mut app, vec![]);
        let small = shown.iter().map(egui::Rect::width).fold(0.0, f32::max);
        // The lowest picture is the preview along a straight line.
        let line = shown
            .iter()
            .max_by(|a, b| a.bottom().total_cmp(&b.bottom()))
            .unwrap()
            .center();
        p.frame(&mut app, vec![egui::Event::PointerMoved(line)]);
        for _ in 0..8 {
            p.frame(&mut app, vec![]);
        }
        let big = p.widest_picture(&mut app, vec![]);
        assert!(big > small * 2.0, "hover: {big} against {small}");
    }

    /// #616 item 1: clicking a bundled brush whose document copy was edited
    /// asks, and does nothing else until answered. Restore original puts
    /// the copy back and draws with it in one undo step; Add as another
    /// brush keeps both, and the library row then uses the original.
    #[test]
    fn a_bundled_click_never_uses_an_edited_copy_unasked() {
        let (mut app, l) = app_with_line();
        let rope = starter("Rope");
        assert!(
            app.apply_library_brush(&rope, &app.brush_targets())
                .is_none()
        );
        let copy = *app.document().brushes().keys().next().unwrap();
        let mut edited = rope.clone();
        if let BrushKind::Pattern { spacing, fit, .. } = &mut edited.kind {
            *spacing = 14.1;
            *fit = PatternFit::Approximate;
        }
        assert!(app.apply_reporting(&Command::EditBrush {
            id: copy,
            brush: edited.clone(),
        }));
        app.apply_reporting(&Command::SetStyle {
            entities: vec![l],
            patch: locus_doc::StylePatch {
                brush: Some(None),
                ..locus_doc::StylePatch::default()
            },
        });
        // Through the pane: the row click asks.
        let mut p = Pane::new();
        p.frame(&mut app, vec![]);
        let r = p.rect(row_id(Pick::Lib(rope.uid)));
        p.click(&mut app, r.center());
        assert_eq!(p.v.ask.as_ref().map(|a| (a.0, a.1)), Some((rope.uid, copy)));
        assert_eq!(app.document().brush(copy), Some(&edited), "nothing yet");
        assert!(app.document().brush_users(copy).is_empty());
        // The edited copy says so in its row and offers the original.
        assert_eq!(twin(&p.settings, &edited), Some(rope.clone()));
        assert_eq!(restore_label(rope.uid), "Restore original");
        // Restore original: one step.
        app.restore_and_apply(copy, rope.clone(), &app.brush_targets());
        assert_eq!(app.document().brush(copy), Some(&rope));
        assert_eq!(app.document().brush_users(copy), vec![l]);
        app.undo();
        assert_eq!(app.document().brush(copy), Some(&edited));
        assert!(app.document().brush_users(copy).is_empty(), "one undo step");
        // Add as another brush: both stay; the library row then uses it.
        let second = app.add_brush(rope.clone(), &[l]).unwrap();
        assert_eq!(app.document().brushes().len(), 2);
        assert!(
            app.apply_library_brush(&rope, &app.brush_targets())
                .is_none(),
            "no question"
        );
        assert_eq!(app.document().brush_users(second), vec![l]);
        assert_eq!(app.document().brush(copy), Some(&edited), "kept");
    }

    /// #616 item 2: with New from selection open, picking a brush shows that
    /// brush's fields; the draft waits and comes back with Continue.
    #[test]
    fn picking_a_brush_with_a_draft_open_shows_its_fields() {
        let (mut app, l) = app_with_line();
        let mut p = Pane::new();
        p.v.draft = Some(Draft::new(&app, vec![l], Type::Pattern));
        p.frame(&mut app, vec![]);
        let marker = starter("Flat marker");
        let r = p.rect(row_id(Pick::Lib(marker.uid)));
        p.click(&mut app, r.center());
        assert_eq!(p.v.picked, Some(Pick::Lib(marker.uid)));
        let d = p.v.draft.as_ref().unwrap();
        assert!(!d.shown, "the draft waits");
        assert_eq!(d.of, Type::Pattern, "unchanged");
        p.v.draft.as_mut().unwrap().shown = true;
        p.frame(&mut app, vec![]);
        assert!(p.v.draft.as_ref().unwrap().shown);
    }

    /// #616 item 3: the kinds are cards; a click on one's picture makes the
    /// draft that kind, and the next draft starts on it.
    #[test]
    fn the_kind_is_picked_from_cards_and_remembered() {
        let (mut app, l) = app_with_line();
        let mut p = Pane::new();
        p.v.draft = Some(Draft::new(&app, vec![l], Type::Art));
        p.frame(&mut app, vec![]);
        let card = egui::Id::unique(("locus.brush.type", Type::Pattern.name()));
        let r = p.rect(card);
        p.click(&mut app, egui::pos2(r.center().x, r.top() + 12.0));
        let d = p.v.draft.as_ref().unwrap();
        assert_eq!(d.of, Type::Pattern);
        assert_eq!(d.brush.as_ref().unwrap().name, "Pattern brush 1");
        assert_eq!(p.v.kind, Some(Type::Pattern));
        assert_eq!(
            Draft::new(&app, vec![l], p.v.kind.unwrap_or(Type::Art)).of,
            Type::Pattern
        );
    }

    /// #616 item 5: the samples along a straight line and a curve both draw.
    #[test]
    fn a_straight_sample_draws_too() {
        for b in library::starters() {
            if matches!(b.kind, BrushKind::Calligraphic { .. }) {
                continue;
            }
            assert!(!brush_ui::straight(&b).is_empty(), "{}", b.name);
        }
    }

    /// #618: a dashed line offers Keep line style, on: the brush keeps each
    /// dash. Clicking it off gives the plain stroke back.
    #[test]
    fn keep_line_style_is_offered_for_a_dashed_line_and_ticked() {
        let (mut app, l) = app_with_line();
        let mut p = Pane::new();
        p.v.draft = Some(Draft::new(&app, vec![l], Type::Art));
        assert!(p.labelled(&mut app, "Keep line style").is_none(), "plain");
        let dash = locus_stroke::Dash::new(&[1.0, 0.5], 0.0, Default::default()).unwrap();
        app.apply(&Command::SetStyle {
            entities: vec![l],
            patch: locus_doc::StylePatch {
                dash: Some(Some(dash)),
                ..Default::default()
            },
        })
        .unwrap();
        p.v.draft = Some(Draft::new(&app, vec![l], Type::Art));
        let shapes = |p: &Pane| match &p.v.draft.as_ref().unwrap().brush.as_ref().unwrap().kind {
            BrushKind::Art { art, .. } => art.shapes.len(),
            _ => 0,
        };
        assert!(shapes(&p) > 3, "one shape per dash");
        let at = p.labelled(&mut app, "Keep line style").unwrap();
        p.click(&mut app, at);
        assert!(!p.v.draft.as_ref().unwrap().read.keep_style);
        assert_eq!(shapes(&p), 1, "the plain line");
    }

    /// #665: lines wide for the artwork get a note with the sizes and the
    /// advice; Ignore line widths draws them thin and the note goes.
    #[test]
    fn wide_lines_get_a_note_and_can_be_drawn_thin() {
        let (mut app, l) = app_with_line();
        app.apply(&Command::SetStyle {
            entities: vec![l],
            patch: locus_doc::StylePatch {
                width: Some(2.0),
                ..Default::default()
            },
        })
        .unwrap();
        let mut p = Pane::new();
        p.v.draft = Some(Draft::new(&app, vec![l], Type::Art));
        // The line runs 9 mm across and 4 mm up.
        let note = heavy_note(2.0, 9.0).unwrap();
        assert!(
            note.contains("2.00 mm") && note.contains("9.00 mm") && !note.contains("  "),
            "{note}"
        );
        assert!(p.shows(&mut app, &note), "the note shows");
        let width = |p: &Pane| match &p.v.draft.as_ref().unwrap().brush.as_ref().unwrap().kind {
            BrushKind::Art { art, .. } => art.shapes[0].width,
            _ => None,
        };
        assert_eq!(width(&p), Some(2.0));
        let at = p.labelled(&mut app, "Ignore line widths").unwrap();
        p.click(&mut app, at);
        assert!(p.v.draft.as_ref().unwrap().read.thin_lines);
        assert_eq!(width(&p), Some(9.0 * locus_doc::brush_art::THIN_LINE));
        assert!(!p.shows(&mut app, &note), "no note when thin");
        // Thin for the artwork: no note.
        assert!(heavy_note(0.4, 60.0).is_none());
    }

    /// #613 (design §5): a brush dragged from the pane onto a path draws
    /// that path's whole chain, in one undo step, whatever was selected; the
    /// path is drawn as hovered on the way.
    #[test]
    fn a_brush_dropped_on_a_path_draws_that_path() {
        for tool in [crate::tools::Tool::Select, crate::tools::Tool::Line] {
            brush_dropped_with(tool, Between::Nothing);
        }
    }

    /// #1046: letting the middle button go on the way leaves the brush held,
    /// and nothing is drawn with it until the left button goes.
    #[test]
    fn a_middle_release_leaves_the_brush_held() {
        brush_dropped_with(crate::tools::Tool::Select, Between::Middle);
    }

    /// #1046: Esc still drops it, after a middle release too.
    #[test]
    fn esc_drops_a_brush_being_dragged() {
        brush_dropped_with(crate::tools::Tool::Select, Between::Escape);
    }

    /// What happens while the brush is over the path.
    #[derive(Clone, Copy, PartialEq)]
    enum Between {
        Nothing,
        Middle,
        Escape,
    }

    fn brush_dropped_with(tool: crate::tools::Tool, between: Between) {
        let (mut app, l) = app_with_line();
        app.select_entities(&[]);
        app.set_tool(tool);
        let mut v = BrushesView::default();
        let mut settings = Settings::default();
        let ctx = egui::Context::default();
        let mut time = 0.0;
        let mut frame = |app: &mut AppState, events: Vec<egui::Event>| {
            time += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 700.0),
                )),
                time: Some(time),
                events,
                ..egui::RawInput::default()
            };
            let _ = ctx
                .run_ui(input, |ui| {
                    let at = |x0: f32, x1: f32| {
                        egui::UiBuilder::new()
                            .max_rect(egui::Rect::from_x_y_ranges(x0..=x1, 0.0..=700.0))
                    };
                    ui.scope_builder(at(0.0, 320.0), |ui| {
                        ui.set_clip_rect(ui.max_rect());
                        v.ui(ui, app, &mut settings);
                    });
                    ui.scope_builder(at(340.0, 900.0), |ui| {
                        let mut status = crate::app::Status::default();
                        app.canvas_ui(ui, &Settings::default(), &mut status);
                    });
                })
                .cleared();
        };
        frame(&mut app, vec![]);
        frame(&mut app, vec![]);
        let starter = library::starters()[0].clone();
        let row = ctx
            .read_response(row_id(Pick::Lib(starter.uid)))
            .unwrap()
            .rect
            .left_center()
            + egui::vec2(20.0, 0.0);
        let mid = app
            .view
            .camera
            .to_screen(Vec2::new(4.5, 2.0), app.view.rect);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(
            &mut app,
            vec![egui::Event::PointerMoved(row), button(row, true)],
        );
        for k in 1..=8 {
            let t = k as f32 / 8.0;
            frame(&mut app, vec![egui::Event::PointerMoved(row.lerp(mid, t))]);
        }
        assert!(
            app.selection.drop_path.contains(&l),
            "the path shows hovered"
        );
        if between != Between::Nothing {
            for pressed in [true, false] {
                let middle = egui::Event::PointerButton {
                    pos: mid,
                    button: egui::PointerButton::Middle,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                frame(&mut app, vec![middle]);
            }
            frame(&mut app, vec![]);
            assert!(app.selection.drop_path.contains(&l), "still held");
            let e = app.document().entity(l).unwrap();
            assert!(e.style.line.brush.is_none(), "not drawn yet");
        }
        if between == Between::Escape {
            let esc = egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            frame(&mut app, vec![esc]);
            frame(&mut app, vec![button(mid, false)]);
            frame(&mut app, vec![]);
            assert!(app.selection.drop_path.is_empty());
            let e = app.document().entity(l).unwrap();
            assert!(e.style.line.brush.is_none(), "dropped by Esc");
            return;
        }
        frame(&mut app, vec![button(mid, false)]);
        frame(&mut app, vec![]);
        assert!(app.selection.drop_path.is_empty());
        let e = app.document().entity(l).unwrap();
        let used = e.style.line.brush.as_ref().map(|u| u.brush);
        let copy = app.document().brushes().keys().next().map(|id| id.get());
        assert!(
            used.is_some() && used == copy,
            "the line is drawn with the brush"
        );
        // One undo step takes it all back.
        app.undo();
        let e = app.document().entity(l).unwrap();
        assert!(e.style.line.brush.is_none());
        assert!(app.document().brushes().is_empty());
    }

    /// #613: selected text is something to make a brush from, and New from
    /// selection makes one of its letters.
    #[test]
    fn a_brush_can_be_made_from_text() {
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
        let anchor = add(Geom::Point { pos: Vec2::ZERO });
        let dir = add(Geom::Point {
            pos: Vec2::new(10.0, 0.0),
        });
        let text = locus_doc::TextData::new(
            "Lo",
            locus_text::FontRef::bundled(locus_text::BundledFont::Figtree),
            10.0,
            locus_text::Align::Left,
            1.0,
            &locus_text::BundledProvider,
        )
        .unwrap();
        let t = add(Geom::Text {
            anchor,
            dir,
            text: Box::new(text),
        });
        let mut app = AppState::default();
        app.load(ed.into_document());
        app.select_entities(&[t]);
        assert_eq!(app.brush_sources(), vec![t]);
        let d = Draft::new(&app, app.brush_sources(), Type::Art);
        let b = d.brush.as_ref().unwrap();
        let BrushKind::Art { art, .. } = &b.kind else {
            panic!("an art brush");
        };
        // L, and O with its counter.
        assert_eq!(art.shapes.len(), 2);
        assert!(art.shapes.iter().any(|s| s.loops.len() == 2));
    }
}

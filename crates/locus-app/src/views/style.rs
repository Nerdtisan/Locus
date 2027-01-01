// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Inspector's Style section (design §2.1, §6.2; #287): stroke colour,
//! stroke width, pen and opacity of the selection, or the current style new
//! geometry gets while nothing is selected. Objects have no fill: a selected
//! region's Fill section sets its own fill and opacity (#451).
//!
//! Edits to the selection are held until the pointer is released and no
//! field has focus, then applied as one `SetStyle` command, so dragging a
//! value or a colour is one undo step (SPEC §11). An edit still held when the
//! selection moves on, or when the drawing is saved, exported or undone, is
//! applied to what it was made on (#1070). A mixed selection shows
//! "—" for a field its objects don't share; editing it sets that field on
//! all of them and leaves the others alone.

use crate::state::AppState;
use crate::theme::LengthField as _;
use egui::{DragValue, Ui};
use locus_doc::region_fill::RegionFill;
use locus_doc::{Align, Cap, Dash, DashAlign, Join, StrokeLayer, StrokeStyles};
use locus_doc::{
    Command, Document, EntityId, Fill, Geom, OperationKind, Stroke, Style, StylePatch,
    operation::MAX_PEN,
};
use locus_export::library::{LibDash, LibStrokes, Library};
use locus_region::RegionKey;
use locus_stroke::{DEFAULT_MITER, MAX_MITER, MIN_MITER, ProfilePreset, WidthProfile};
use std::collections::{BTreeSet, HashMap, HashSet};

/// One field across the selection: `None` when the objects differ.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Shared {
    pub stroke: Option<Stroke>,
    pub width: Option<f64>,
    pub pen: Option<u32>,
    pub opacity: Option<f64>,
    pub cap: Option<Cap>,
    pub join: Option<Join>,
    pub align: Option<Align>,
    /// `None` when the objects differ; `Some(None)` is solid.
    pub dash: Option<Option<Dash>>,
    /// Extra strokes (#429); `None` when the objects differ.
    pub extra: Option<Vec<StrokeLayer>>,
    /// Width profile (#426); `None` when the objects differ, `Some(None)`
    /// uniform.
    pub profile: Option<Option<WidthProfile>>,
    /// Brush (#430); `None` when the objects differ, `Some(None)` plain.
    pub brush: Option<Option<locus_doc::BrushUse>>,
    /// Outline hidden (#698); `None` when the objects differ.
    pub stroke_off: Option<bool>,
}

impl Shared {
    fn of(styles: &[Style]) -> Self {
        fn same<T: PartialEq + Copy>(v: impl Iterator<Item = T>) -> Option<T> {
            let mut v = v.peekable();
            let first = *v.peek()?;
            v.all(|x| x == first).then_some(first)
        }
        Self {
            stroke: same(styles.iter().map(|s| s.stroke)),
            width: same(styles.iter().map(|s| s.width)),
            pen: same(styles.iter().map(|s| s.pen)),
            opacity: same(styles.iter().map(|s| s.opacity)),
            cap: same(styles.iter().map(|s| s.line.cap)),
            join: same(styles.iter().map(|s| s.line.join)),
            align: same(styles.iter().map(|s| s.line.align)),
            dash: same(styles.iter().map(|s| s.line.dash)),
            extra: {
                let mut it = styles.iter().map(|s| &s.line.extra);
                let first = it.next();
                first.filter(|f| it.all(|x| x == *f)).cloned()
            },
            profile: {
                let mut it = styles.iter().map(|s| &s.line.profile);
                let first = it.next();
                first.filter(|f| it.all(|x| x == *f)).cloned()
            },
            brush: {
                let mut it = styles.iter().map(|s| &s.line.brush);
                let first = it.next();
                first.filter(|f| it.all(|x| x == *f)).cloned()
            },
            stroke_off: same(styles.iter().map(|s| s.stroke_off)),
        }
    }

    fn with(mut self, p: &StylePatch) -> Self {
        self.stroke = p.stroke.or(self.stroke);
        self.width = p.width.or(self.width);
        self.pen = p.pen.or(self.pen);
        self.opacity = p.opacity.or(self.opacity);
        self.cap = p.cap.or(self.cap);
        self.join = p.join.or(self.join);
        self.align = p.align.or(self.align);
        self.dash = p.dash.or(self.dash);
        if let Some(x) = &p.extra {
            self.extra = Some(x.clone());
        }
        if let Some(x) = &p.profile {
            self.profile = Some(x.clone());
        }
        if let Some(on) = p.stroke_on {
            self.stroke_off = Some(!on);
        }
        self
    }
}

/// A row the brush replaces (design §3: a nib shapes the width, ends,
/// corners and dashes): says so, and how to get it back, instead of its
/// fields (#561).
fn set_by_the_brush(ui: &mut Ui, s: &Shared, why: &str) -> bool {
    let brushed = matches!(s.brush, Some(Some(_)));
    if brushed {
        ui.weak("Set by the brush").on_hover_text(format!(
            "With a brush, {why}. Set Brush to None to choose here."
        ));
        ui.end_row();
    }
    brushed
}

/// One `SetBooleanResult` for each of `ids`, its outline patched.
fn result_commands(
    doc: &Document,
    ids: &[locus_doc::BooleanId],
    patch: impl Fn(&Style) -> StylePatch,
) -> Vec<Command> {
    ids.iter()
        .filter_map(|id| {
            let mut result = doc.boolean(*id)?.result.clone()?;
            let each = patch(&result.style);
            result.style = result.style.patched(&each);
            Some(Command::SetBooleanResult {
                id: *id,
                result: Some(result),
            })
        })
        .collect()
}

/// The entities a style edit applies to: the selection without bare points,
/// which are never drawn or exported.
pub(crate) fn styled(doc: &Document, ids: &[EntityId]) -> Vec<EntityId> {
    ids.iter()
        .copied()
        .filter(|id| {
            doc.entity(*id)
                .is_some_and(|e| !matches!(e.geom, Geom::Point { .. }))
        })
        .collect()
}

/// The entities a style edit lands on: `ids`, plus, when the patch sets a
/// profile that strokes along the chain (Uniform, or not **This curve**,
/// #527), every curve of each selected curve's chain on the same layer.
/// Deduplicated, in selection then walk order, so it is deterministic.
fn profile_targets(
    doc: &Document,
    ids: &[EntityId],
    patch: &StylePatch,
    path_alone: bool,
) -> Vec<EntityId> {
    let mut out: Vec<EntityId> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push = |id: EntityId, out: &mut Vec<EntityId>| {
        if seen.insert(id) {
            out.push(id);
        }
    };
    for id in ids {
        push(*id, &mut out);
    }
    let chained = patch
        .profile
        .as_ref()
        .is_some_and(|p| !p.as_ref().is_some_and(|p| p.alone));
    if chained {
        for id in ids {
            for m in doc.profile_chain(*id) {
                push(m, &mut out);
            }
        }
    }
    // Cap, join, alignment and dashes belong to a whole path (#619): set on
    // one curve, they would split it into strokes that overlap where they
    // meet.
    if path_wide(patch) && !path_alone {
        let paths = Paths::new(doc);
        for id in ids {
            for m in paths.of(*id) {
                push(*m, &mut out);
            }
        }
    }
    out
}

/// Does `patch` set a style that belongs to a whole path (#619)?
fn path_wide(patch: &StylePatch) -> bool {
    patch.cap.is_some()
        || patch.join.is_some()
        || patch.align.is_some()
        || patch.dash.is_some()
        // A shape's outline is hidden whole (#698).
        || patch.stroke_on.is_some()
}

/// The document's paths, each found once: `path_of` for every curve of a
/// large selection is quadratic (#633).
struct Paths {
    paths: Vec<Vec<EntityId>>,
    of: std::collections::HashMap<EntityId, usize>,
}

impl Paths {
    fn new(doc: &Document) -> Self {
        let paths = doc.all_paths();
        let of = paths
            .iter()
            .enumerate()
            .flat_map(|(k, p)| p.iter().map(move |id| (*id, k)))
            .collect();
        Self { paths, of }
    }

    /// The path `id` is part of, as `Document::path_of`.
    fn of(&self, id: EntityId) -> &[EntityId] {
        self.of
            .get(&id)
            .map_or(&[][..], |k| self.paths[*k].as_slice())
    }
}

/// Is a path of `ids` more than one stroke by its styles (#619): another
/// width, pen or line style along it, or a **This curve** profile? Whether
/// the outline shows doesn't count.
#[cfg(test)]
fn path_split(doc: &Document, ids: &[EntityId]) -> bool {
    path_split_in(doc, &Paths::new(doc), ids)
}

fn path_split_in(doc: &Document, paths: &Paths, ids: &[EntityId]) -> bool {
    let key = |id: &EntityId| {
        doc.entity(*id).map(|e| {
            let s = doc.drawn_style(e);
            (s.width, s.pen, s.line)
        })
    };
    ids.iter().any(|id| {
        let path = paths.of(*id);
        let first = path.first().and_then(key);
        let alone =
            |(_, _, l): &(f64, u32, locus_doc::LineStyle)| l.varying().is_some_and(|p| p.alone);
        path.len() > 1
            && (first.as_ref().is_some_and(alone) || path.iter().any(|m| key(m) != first))
    })
}

/// Do see-through strokes overlap along a path of `ids` (#619), merged or
/// not?
fn path_overlaps_in(doc: &Document, paths: &Paths, ids: &[EntityId]) -> bool {
    let joints = doc.stroke_joints(&doc.strokes());
    !joints.is_empty()
        && ids.iter().any(|id| {
            let path = paths.of(*id);
            joints.iter().any(|j| path.contains(&j.curves.0))
        })
}

/// **Merge overlaps** (#619), the document's setting; `true` when clicked.
pub(crate) fn merge_overlaps_box(ui: &mut Ui, doc: &Document) -> bool {
    let mut on = !doc.keeps_overlaps();
    crate::theme::checkbox(ui, &mut on, "Merge overlaps")
        .on_hover_text("For the whole document, on screen and in exports. On: a see-through path stays even where its style changes. Off: the overlap is darker, and a diamond on the canvas marks it while Stroke width is on")
        .changed()
}

/// Would a path-wide edit of `ids` reach curves that aren't selected?
fn path_reaches_more_in(paths: &Paths, ids: &[EntityId]) -> bool {
    let selected: std::collections::HashSet<EntityId> = ids.iter().copied().collect();
    ids.iter()
        .any(|id| paths.of(*id).iter().any(|m| !selected.contains(m)))
}

/// What the Inspector shows of the paths a selection is on (#619).
#[derive(Debug, Clone)]
pub(crate) struct PathFacts {
    /// What it was worked out for.
    stamp: u64,
    ids: Vec<EntityId>,
    reaches: bool,
    split: bool,
    overlaps: bool,
    /// How many times the paths were walked, for the test.
    pub(crate) walks: u32,
}

impl AppState {
    /// The path facts for `ids`, worked out again only when the drawing or
    /// the selection changed. Every frame it was a walk of all curves for
    /// each selected curve, so a selected trace froze the app (#633).
    fn path_facts(&mut self, ids: &[EntityId]) -> (bool, bool, bool) {
        let stamp = self.doc.scene_stamp;
        if let Some(f) = &self.view.path_facts
            && f.stamp == stamp
            && f.ids == ids
        {
            return (f.reaches, f.split, f.overlaps);
        }
        let doc = self.doc.sketcher.document();
        let paths = Paths::new(doc);
        let split = path_split_in(doc, &paths, ids);
        let f = PathFacts {
            stamp,
            ids: ids.to_vec(),
            reaches: path_reaches_more_in(&paths, ids),
            split,
            overlaps: split && path_overlaps_in(doc, &paths, ids),
            walks: self.view.path_facts.as_ref().map_or(0, |f| f.walks) + 1,
        };
        let out = (f.reaches, f.split, f.overlaps);
        self.view.path_facts = Some(f);
        out
    }
}

/// Is any of `ids` on a layer whose export ignores object style (SPEC §7:
/// machine layers export in the profile's colour and hairline)?
fn on_machine_layer(doc: &Document, ids: &[EntityId]) -> bool {
    ids.iter().any(|id| {
        doc.entity(*id)
            .and_then(|e| doc.layer(e.layer))
            .is_some_and(|l| {
                !matches!(
                    l.operation.kind(),
                    OperationKind::Draw | OperationKind::Reference
                )
            })
    })
}

/// Inspector edits not yet applied, each with what it was made on (#1070):
/// they outlast the selection, and go with the drawing.
#[derive(Debug, Default)]
pub(crate) struct HeldEdits {
    /// Line style of selected curves.
    style: Option<(Vec<EntityId>, StylePatch)>,
    /// Outline style of boolean results (#602).
    outline: Option<(Vec<locus_doc::BooleanId>, StylePatch)>,
    /// Fill of selected regions (#451).
    fill: Option<(Vec<RegionKey>, FillPatch)>,
    /// When the recovery copy found the newest held edit waiting, in egui's
    /// time; `None` again once a held edit changes.
    since: Option<f64>,
}

/// Seconds a held edit waits, unchanged, before the recovery copy and the
/// autosave take it (#1070).
const HELD_WAIT: f64 = 5.0;

impl HeldEdits {
    pub(crate) fn is_empty(&self) -> bool {
        self.style.is_none() && self.outline.is_none() && self.fill.is_none()
    }

    /// The line style held for exactly `ids`, for the canvas to preview.
    pub(crate) fn style_for(&self, ids: &[EntityId]) -> Option<&StylePatch> {
        self.style
            .as_ref()
            .filter(|(of, _)| of == ids)
            .map(|(_, p)| p)
    }
}

/// An edit and what it was made on.
type Held<K, P> = Option<(Vec<K>, P)>;

/// The edit held in `slot` for `ids`, or none of one.
fn held_for<K: PartialEq, P: Clone + Default>(slot: &Held<K, P>, ids: &[K]) -> P {
    slot.as_ref()
        .filter(|(of, _)| of == ids)
        .map(|(_, p)| p.clone())
        .unwrap_or_default()
}

/// Holds `pending` for `ids` in `slot`, and says what to apply now: first
/// another selection's edit that this one would replace, then this one once
/// `settled`. With nothing pending another selection's edit is left for
/// [`AppState::flush_left_edits`], never dropped (#1070).
fn hold<K: PartialEq, P: PartialEq>(
    ctx: &egui::Context,
    since: &mut Option<f64>,
    slot: &mut Held<K, P>,
    ids: Vec<K>,
    pending: Option<P>,
    settled: bool,
) -> [Held<K, P>; 2] {
    let theirs = slot.as_ref().is_some_and(|(of, _)| *of != ids);
    let Some(pending) = pending else {
        if theirs {
            ctx.request_repaint();
        } else {
            *slot = None;
        }
        return [None, None];
    };
    let first = if theirs { slot.take() } else { None };
    if settled {
        *slot = None;
        [first, Some((ids, pending))]
    } else {
        // The wait starts again with each change.
        if !matches!(slot, Some((of, p)) if *of == ids && *p == pending) {
            *since = None;
        }
        *slot = Some((ids, pending));
        [first, None]
    }
}

/// Whose line settings a selection of curves stands for (#878). With Keep
/// sources off a joined shape draws its outline itself, not its sources.
struct LineTargets {
    /// Curves that draw themselves.
    own: Vec<EntityId>,
    /// Joined shapes whose outline a selected curve forms.
    joined: Vec<locus_doc::BooleanId>,
    /// Selected curves inside a joined shape, which draw nothing.
    inside: usize,
}

impl AppState {
    /// The Style section: the selection's style, or the current style.
    pub(crate) fn style_ui(&mut self, ui: &mut Ui, edit_all: &mut bool, lib: &mut Library) {
        let ids = styled(self.doc.sketcher.document(), &self.selected());
        let nothing = self.selection.items.is_empty();
        let picking = self.tools.eyedropper;
        let mut toggle = false;
        crate::views::properties::section(ui, "Style", |ui| {
            // Painted: no bundled font has a drop or pipette (#385).
            toggle = crate::views::nav_bar::icon_button(ui, "ui.eyedropper", "Eyedropper", picking)
                .on_hover_text(if nothing {
                    "Eyedropper: click an object to make its style the current style"
                } else {
                    "Eyedropper: click an object to copy its style to the selection"
                })
                .clicked();
        });
        if toggle {
            self.tools.eyedropper = !picking;
        }
        // The Paint brush's options for the next stroke (m6-design §5): tool
        // state, not the selection's style, so no command and no undo step.
        if self.tool() == crate::tools::Tool::Paint {
            ui.horizontal_wrapped(|ui| self.paint_options_ui(ui));
            ui.separator();
        }
        let doc = self.doc.sketcher.document();
        if nothing {
            // Shown as drawing uses it, without a brush the document no
            // longer has (#678). Written back only on an edit, so an undone
            // New brush comes back with Redo.
            let shown = self.drawing_style();
            let shared = Shared::of(std::slice::from_ref(&shown));
            let size = self.brush_size_target();
            let ask = super::brush_ui::row(ui, doc, &shared, size.as_ref(), None);
            let patch = fields(ui, shared, [0, 0, 0], lib, &mut None);
            let s = shown.clone().patched(&patch);
            if s != shown && s.validate().is_ok() {
                self.doc.current_style = s;
            }
            if let Some(ask) = ask {
                self.brush_ask(&[], ask);
            }
            ui.weak("Current style: new geometry is drawn with it. Pick a style with the eyedropper to change it.");
            return;
        }
        if ids.is_empty() {
            ui.weak("Points have no style.");
            return;
        }
        self.edit_styles(ui, ids, edit_all, lib);
    }

    /// Edit the style of `ids`, held until the pointer is released and no
    /// field has focus, then applied as one `SetStyle` (one undo step).
    fn edit_styles(
        &mut self,
        ui: &mut Ui,
        ids: Vec<EntityId>,
        edit_all: &mut bool,
        lib: &mut Library,
    ) {
        let LineTargets {
            own,
            joined,
            inside,
        } = self.line_targets(&ids);
        if !joined.is_empty() {
            ui.strong("Joined shape's outline");
            if !own.is_empty() {
                ui.weak("A change also goes to the other selected lines.");
            }
        }
        if inside > 0 {
            ui.weak(match inside {
                1 => "A selected line is inside a joined shape, so it isn't drawn.".to_owned(),
                n => format!("{n} selected lines are inside a joined shape, so they aren't drawn."),
            });
        }
        if own.is_empty() {
            self.outline_fields(ui, &joined, lib);
            return;
        }
        let doc = self.doc.sketcher.document();
        let styles: Vec<Style> = own
            .iter()
            .filter_map(|id| doc.entity(*id).map(|e| e.style.clone()))
            .chain(
                joined
                    .iter()
                    .filter_map(|id| Some(doc.boolean(*id)?.result.as_ref()?.style.clone())),
            )
            .collect();
        let layer_colour = own
            .first()
            .and_then(|id| doc.entity(*id))
            .and_then(|e| doc.layer(e.layer))
            .map_or([0, 0, 0], |l| l.colour);
        let machine = on_machine_layer(doc, &own);
        let (reaches, split, overlaps) = self.path_facts(&own);
        let doc = self.doc.sketcher.document();
        let keeps = doc.keeps_overlaps();
        // A held edit only belongs to the selection it was made on.
        let mut pending: StylePatch = held_for(&self.tools.held.style, &ids);
        let shown = Shared::of(&styles).with(&pending);
        let size = self.brush_size_target();
        let ask = super::brush_ui::row(ui, doc, &shown, size.as_ref(), Some(edit_all));
        // The canvas draws plain lines until Stroke width is on, so a brush
        // or a width shape seems to do nothing (owner test, #430).
        let mut show = false;
        let shaped = styles
            .iter()
            .any(|s| s.line.brush.is_some() || s.line.varying().is_some());
        if shaped && !self.stroke_preview() {
            ui.horizontal_wrapped(|ui| {
                ui.weak("Shown as a thin line: Stroke width is off.");
                show = ui
                    .small_button("Show stroke width")
                    .on_hover_text("Draw strokes at their true width (View ▸ Stroke width)")
                    .clicked();
            });
        }
        let mut scaled = None;
        let edit = fields(ui, shown, layer_colour, lib, &mut scaled);
        merge(&mut pending, &edit);
        // #619: cap, join, alignment and dashes reach the connected path, so
        // it stays one stroke; This curve keeps them on the selection.
        let (mut one_style, mut merge_click) = (false, false);
        if reaches {
            let alone = &mut self.view.path_alone;
            ui.horizontal_wrapped(|ui| {
                ui.label("Cap, join, align, dashes and Show outline apply to:");
                for (v, label, hint) in [
                    (
                        false,
                        "Whole path",
                        "Every curve connected to the selection, so the path stays one even stroke",
                    ),
                    (
                        true,
                        "This curve",
                        "Only the selected curves: where they meet the rest, the strokes overlap",
                    ),
                ] {
                    if ui
                        .selectable_label(*alone == v, label)
                        .on_hover_text(hint)
                        .clicked()
                    {
                        *alone = v;
                    }
                }
            });
        }
        if split {
            ui.horizontal_wrapped(|ui| {
                ui.weak(match (overlaps, keeps) {
                    (false, _) => "This path has more than one stroke style.",
                    (true, false) => "This path has more than one stroke style. The overlaps where they meet are merged.",
                    (true, true) => "This path has more than one stroke style, so it darkens where they meet.",
                });
                one_style = ui
                    .small_button("Use one style for this path")
                    .on_hover_text("Give the whole path this curve's width and line style. Colour, opacity and Show outline stay as they are")
                    .clicked();
            });
            if overlaps {
                merge_click = merge_overlaps_box(ui, doc);
            }
        }
        if machine {
            ui.weak("Cut, Score, Engrave and Drag-knife layers export in the machine profile's colour and hairline.");
        }
        if let Some(sentence) = machine_row(doc, &own) {
            ui.weak(sentence);
        }
        // The layer's Stroke styles, switchable right here (#502).
        let mut switch = None;
        if let Some((layer, cur)) = machine_layer(doc, &own) {
            ui.horizontal(|ui| {
                ui.label("Stroke styles");
                for (v, label) in [
                    (StrokeStyles::Centreline, "Centreline"),
                    (StrokeStyles::Styled, "Styled"),
                ] {
                    if ui.selectable_label(cur == v, label).clicked() && cur != v {
                        switch = Some((layer, v));
                    }
                }
            })
            .response
            .on_hover_text("For the whole layer: cut the path itself, or the styled strokes (dashes perforate, extra strokes cut in parallel, wide strokes cut their outline)");
        }
        let settled = settled(ui, self.view.canvas_id);
        if show {
            self.set_stroke_preview(true);
        }
        if merge_click {
            self.apply_reporting(&Command::SetKeepOverlaps { on: !keeps });
        }
        if one_style {
            self.one_style_for_path(&own);
        }
        if let Some(ask) = ask {
            self.brush_ask(&own, ask);
        }
        if let Some(preset) = scaled {
            self.apply_scaled_strokes(&ids, &preset);
        }
        let pending = (!pending.is_empty()).then_some(pending);
        let now = hold(
            ui.ctx(),
            &mut self.tools.held.since,
            &mut self.tools.held.style,
            ids,
            pending,
            settled,
        );
        for (ids, patch) in now.into_iter().flatten() {
            self.apply_held_style(ids, patch);
        }
        if let Some((id, v)) = switch {
            self.apply_reporting(&Command::SetLayerProps {
                id,
                props: locus_doc::LayerProps {
                    stroke_styles: Some(v),
                    ..locus_doc::LayerProps::default()
                },
            });
        }
    }

    /// The Outline section (#602): the outline style of the boolean
    /// results among the selected regions, with the same fields as an
    /// object's style, held until settled like them, then one undo step.
    pub(crate) fn result_style_ui(&mut self, ui: &mut Ui, lib: &mut Library) {
        let ids = self.selected_results();
        if ids.is_empty() {
            return;
        }
        ui.separator();
        crate::views::properties::section(ui, "Outline", |_| {});
        self.outline_fields(ui, &ids, lib);
    }

    /// The boolean results among the selected regions.
    fn selected_results(&self) -> Vec<locus_doc::BooleanId> {
        let doc = self.doc.sketcher.document();
        let mut ids: Vec<locus_doc::BooleanId> = self
            .selection
            .regions
            .selected
            .iter()
            .filter_map(|k| locus_doc::boolean::result_of(doc, k))
            .collect();
        ids.dedup();
        ids
    }

    /// The fields of the outline of booleans `ids`' results.
    fn outline_fields(&mut self, ui: &mut Ui, ids: &[locus_doc::BooleanId], lib: &mut Library) {
        let doc = self.doc.sketcher.document();
        let styles: Vec<Style> = ids
            .iter()
            .filter_map(|id| doc.boolean(*id)?.result.as_ref().map(|r| r.style.clone()))
            .collect();
        if styles.is_empty() {
            return;
        }
        let layer_colour = self
            .doc
            .sketcher
            .regions()
            .iter()
            .find(|r| {
                locus_doc::boolean::result_of(doc, &r.key).is_some_and(|id| ids.contains(&id))
            })
            .and_then(|r| locus_doc::regions::layer_of(doc, r))
            .and_then(|l| doc.layer(l))
            .map_or([0, 0, 0], |l| l.colour);
        let ids = ids.to_vec();
        let mut pending: StylePatch = held_for(&self.tools.held.outline, &ids);
        let mut scaled = None;
        let shown = Shared::of(&styles).with(&pending);
        let edit = fields(ui, shown, layer_colour, lib, &mut scaled);
        merge(&mut pending, &edit);
        if let Some(preset) = scaled {
            self.apply_result_styles(&ids, |s| scaled_patch(&preset, s));
        }
        let settled = settled(ui, self.view.canvas_id);
        let pending = (!pending.is_empty()).then_some(pending);
        let now = hold(
            ui.ctx(),
            &mut self.tools.held.since,
            &mut self.tools.held.outline,
            ids,
            pending,
            settled,
        );
        for (ids, patch) in now.into_iter().flatten() {
            self.apply_held_outline(ids, patch);
        }
    }

    /// Apply every held edit to what it was made on (#1070): before a save,
    /// an export, closing or a step through the history.
    pub(crate) fn flush_held_edits(&mut self) {
        let held = std::mem::take(&mut self.tools.held);
        if let Some((ids, patch)) = held.style {
            self.apply_held_style(ids, patch);
        }
        if let Some((ids, patch)) = held.outline {
            self.apply_held_outline(ids, patch);
        }
        if let Some((keys, patch)) = held.fill {
            self.apply_held_fill(keys, patch);
        }
    }

    /// A held edit is in the recovery copy and the autosave too (#1070):
    /// applied once it has waited [`HELD_WAIT`] unchanged, never under a drag.
    pub(crate) fn flush_waiting_edits(&mut self, ctx: &egui::Context) {
        if self.tools.held.is_empty() {
            self.tools.held.since = None;
            return;
        }
        let (now, down) = ctx.input(|i| (i.time, i.pointer.any_down()));
        let waited = now - *self.tools.held.since.get_or_insert(now);
        if !down && waited >= HELD_WAIT {
            self.flush_held_edits();
        } else {
            let left = (HELD_WAIT - waited).max(0.5);
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
        }
    }

    /// Apply the held edits whose selection has moved on (#1070), once the
    /// pointer is up. Called once a frame, ahead of the panes.
    pub(crate) fn flush_left_edits(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        let doc = self.doc.sketcher.document();
        let style_left = self
            .tools
            .held
            .style
            .as_ref()
            .is_some_and(|(of, _)| *of != styled(doc, &self.selected()));
        if style_left && let Some((ids, patch)) = self.tools.held.style.take() {
            self.apply_held_style(ids, patch);
        }
        // Held for selected regions, or for curves that form an outline.
        let outline_left = self.tools.held.outline.as_ref().is_some_and(|(of, _)| {
            let doc = self.doc.sketcher.document();
            *of != self.selected_results()
                && *of != self.line_targets(&styled(doc, &self.selected())).joined
        });
        if outline_left && let Some((ids, patch)) = self.tools.held.outline.take() {
            self.apply_held_outline(ids, patch);
        }
        let fill_left = self
            .tools
            .held
            .fill
            .as_ref()
            .is_some_and(|(of, _)| !of.iter().eq(self.selection.regions.selected.iter()));
        if fill_left && let Some((keys, patch)) = self.tools.held.fill.take() {
            self.apply_held_fill(keys, patch);
        }
    }

    /// A held line style, on those of `ids` that still exist.
    fn apply_held_style(&mut self, mut ids: Vec<EntityId>, patch: StylePatch) {
        let doc = self.doc.sketcher.document();
        ids.retain(|id| doc.entity(*id).is_some());
        if !ids.is_empty() {
            self.apply_style_patch(&ids, patch);
        }
    }

    /// A held outline style, on those of the booleans `ids` that still exist.
    fn apply_held_outline(&mut self, mut ids: Vec<locus_doc::BooleanId>, patch: StylePatch) {
        let doc = self.doc.sketcher.document();
        ids.retain(|id| doc.boolean(*id).is_some());
        if !ids.is_empty() {
            self.apply_result_style(&ids, patch);
        }
    }

    /// A held fill, on those of the regions `keys` that still exist, as one
    /// undo step.
    fn apply_held_fill(&mut self, mut keys: Vec<RegionKey>, patch: FillPatch) {
        // A region on a hidden layer isn't worked out, but its fill is there.
        let doc = self.doc.sketcher.document();
        keys.retain(|k| self.region(k).is_some() || doc.region_fill(k).is_some());
        let Some(first) = keys.first() else {
            return;
        };
        let fallback = self.region_layer_colour(first);
        let doc = self.doc.sketcher.document();
        let commands: Vec<Command> = keys
            .iter()
            .filter_map(|k| {
                // What the region shows (#457): stored, or kept from a split.
                let stored = doc.region_fill(k).cloned();
                let shown = match self.region(k) {
                    Some(_) => self.resolved_fill(k),
                    None => stored.clone(),
                };
                let mut next = patch.apply(shown.clone(), fallback);
                // Removing an inherited fill stores "no fill", or the split
                // region's fill would show through again (#457).
                if next.is_none() && shown.is_some() && stored.is_none() {
                    next = Some(RegionFill {
                        fill: Fill::None,
                        opacity: 1.0,
                        gradient: None,
                        halftone: None,
                    });
                }
                (next != stored).then(|| Command::SetRegionFill {
                    regions: vec![k.clone()],
                    fill: next,
                })
            })
            .collect();
        if !commands.is_empty() {
            self.apply_reporting(&Command::Compound {
                label: "Fill region".to_owned(),
                commands,
            });
        }
    }

    /// Patch the outline style of booleans `ids`' results (#602), one
    /// `SetBooleanResult` each, as one undo step.
    pub(crate) fn apply_result_style(&mut self, ids: &[locus_doc::BooleanId], patch: StylePatch) {
        self.apply_result_styles(ids, |_| patch.clone());
    }

    /// Give each of `ids` a saved preset's extra strokes at its own width
    /// (#721), as one undo step.
    fn apply_scaled_strokes(&mut self, ids: &[EntityId], preset: &LibStrokes) {
        let LineTargets { own, joined, .. } = self.line_targets(ids);
        let doc = self.doc.sketcher.document();
        let mut commands: Vec<Command> = own
            .iter()
            .filter_map(|id| {
                Some(Command::SetStyle {
                    entities: vec![*id],
                    patch: scaled_patch(preset, &doc.entity(*id)?.style),
                })
            })
            .collect();
        commands.extend(result_commands(doc, &joined, |s| scaled_patch(preset, s)));
        if !commands.is_empty() {
            self.apply_reporting(&Command::Compound {
                label: "Change style".to_owned(),
                commands,
            });
        }
        if !joined.is_empty() {
            self.rebuild();
        }
    }

    fn apply_result_styles(
        &mut self,
        ids: &[locus_doc::BooleanId],
        patch: impl Fn(&Style) -> StylePatch,
    ) {
        let commands = result_commands(self.doc.sketcher.document(), ids, patch);
        if commands.is_empty() {
            return;
        }
        self.apply_reporting(&Command::Compound {
            label: "Outline style".to_owned(),
            commands,
        });
        self.rebuild();
    }

    /// Expand the gradients of `regions` to geometry (#436), as one undo
    /// step; those without one (or with nothing to expand) are skipped, and
    /// the first reason is shown when none could be.
    pub(crate) fn expand_gradients(
        &mut self,
        regions: &[RegionKey],
        what: locus_export::gradient_expand::ExpandGradient,
    ) -> bool {
        // Each on the document the last one left, as the IDs depend on it.
        let mut scratch = locus_doc::Editor::new(self.doc.sketcher.document().clone());
        let mut commands = Vec::new();
        let mut why = None;
        for k in regions {
            let made = locus_export::gradient_expand::expand_gradient(scratch.document(), k, what)
                .and_then(|c| scratch.apply(&c).map(|_| c).map_err(|e| e.to_string()));
            match made {
                Ok(c) => commands.push(c),
                Err(e) => why = why.or(Some(e)),
            }
        }
        if commands.is_empty() {
            self.doc.notice = why;
            return false;
        }
        self.selection.regions.selected.clear();
        self.apply_reporting(&Command::Compound {
            label: "Expand gradient".to_owned(),
            commands,
        })
    }

    /// Apply an Inspector style edit to `ids` as one `SetStyle` (one undo
    /// step). A profile that isn't **This curve** reaches the whole chain of
    /// every selected curve (#527), so a connected outline is one stroke.
    pub(crate) fn apply_style_patch(&mut self, ids: &[EntityId], patch: StylePatch) {
        let LineTargets { own, joined, .. } = self.line_targets(ids);
        let mut entities = profile_targets(
            self.doc.sketcher.document(),
            &own,
            &patch,
            self.view.path_alone,
        );
        // A path must not reach into the sources a joined shape replaced.
        let replaced = self.doc.sketcher.replaced();
        entities.retain(|e| own.contains(e) || !replaced.curves.contains(e));
        self.set_line_style(entities, &joined, patch);
    }

    /// `patch` on `entities` and on the outlines of booleans `joined`, as
    /// one undo step.
    fn set_line_style(
        &mut self,
        entities: Vec<EntityId>,
        joined: &[locus_doc::BooleanId],
        patch: StylePatch,
    ) {
        if joined.is_empty() {
            if !entities.is_empty() {
                self.apply_reporting(&Command::SetStyle { entities, patch });
            }
            return;
        }
        let mut commands = result_commands(self.doc.sketcher.document(), joined, |_| patch.clone());
        if !entities.is_empty() {
            commands.push(Command::SetStyle { entities, patch });
        }
        self.apply_reporting(&Command::Compound {
            label: "Outline style".to_owned(),
            commands,
        });
        self.rebuild();
    }

    /// Sorts the curves `ids` into those that draw themselves, those that
    /// form a joined shape's outline and those inside one (#878). A curve can
    /// be both of the first two: partly its own line, partly the outline.
    fn line_targets(&self, ids: &[EntityId]) -> LineTargets {
        let mut out = LineTargets {
            own: Vec::new(),
            joined: Vec::new(),
            inside: 0,
        };
        let doc = self.doc.sketcher.document();
        let replaces = |id| {
            doc.boolean(id)
                .and_then(|b| b.result.as_ref())
                .is_some_and(|r| !r.keep_sources)
        };
        if !doc.booleans().keys().any(|id| replaces(*id)) {
            out.own = ids.to_vec();
            return out;
        }
        let replaced = self.doc.sketcher.replaced();
        let picked: HashSet<u64> = ids.iter().map(|id| id.get()).collect();
        let mut forms: HashMap<u64, Vec<locus_doc::BooleanId>> = HashMap::new();
        for r in self.doc.sketcher.regions() {
            let Some(id) = locus_doc::boolean::result_of(doc, &r.key).filter(|id| replaces(*id))
            else {
                continue;
            };
            for e in std::iter::once(&r.outer)
                .chain(&r.holes)
                .flat_map(|l| &l.edges)
                .filter(|e| picked.contains(&e.source))
            {
                forms.entry(e.source).or_default().push(id);
            }
        }
        let mut joined = BTreeSet::new();
        for &id in ids {
            let draws = !replaced.curves.contains(&id);
            match forms.get(&id.get()) {
                Some(of) => joined.extend(of.iter().copied()),
                None if !draws => out.inside += 1,
                None => {}
            }
            if draws {
                out.own.push(id);
            }
        }
        out.joined = joined.into_iter().collect();
        out
    }

    /// **Use one style for this path** (#619): every curve of the selected
    /// curves' paths takes the first one's width, pen and line style, so the
    /// path is one stroke again. Its **This curve** profile then runs along
    /// the whole path. Colour, opacity and Show outline stay. One undo step.
    pub(crate) fn one_style_for_path(&mut self, ids: &[EntityId]) {
        let doc = self.doc.sketcher.document();
        let Some(mut style) = ids
            .first()
            .and_then(|id| doc.entity(*id))
            .map(|e| e.style.clone())
        else {
            return;
        };
        if let Some(p) = &mut style.line.profile {
            p.alone = false;
        }
        let mut entities: Vec<EntityId> = Vec::new();
        let paths = Paths::new(doc);
        let mut seen = std::collections::HashSet::new();
        for id in ids {
            for m in paths.of(*id) {
                if seen.insert(*m) {
                    entities.push(*m);
                }
            }
        }
        if entities.is_empty() {
            return;
        }
        self.apply_reporting(&Command::SetStyle {
            entities,
            patch: StylePatch {
                stroke: None,
                fill: None,
                opacity: None,
                stroke_on: None,
                ..StylePatch::all(style)
            },
        });
    }

    /// Selected regions (#370, #451, design §2.1): their own Fill and
    /// Opacity. Each region is filled on its own; holes stay open and
    /// strokes always draw above every fill. An edit is held like a style
    /// edit and applied as one command (one undo step).
    pub(crate) fn region_style_ui(
        &mut self,
        ui: &mut Ui,
        settings: &mut crate::settings::Settings,
    ) {
        let keys: Vec<RegionKey> = self.selection.regions.selected.iter().cloned().collect();
        crate::views::properties::section(ui, "Fill", |_| {});
        if keys.is_empty() {
            return;
        }
        let doc = self.doc.sketcher.document();
        // What each region shows (#457): stored, or kept from a split.
        let fills: Vec<Option<RegionFill>> = keys.iter().map(|k| self.resolved_fill(k)).collect();
        let stored: Vec<Option<RegionFill>> =
            keys.iter().map(|k| doc.region_fill(k).cloned()).collect();
        let fallback = self.region_layer_colour(&keys[0]);
        let regions = keys.clone();
        let mut pending: FillPatch = held_for(&self.tools.held.fill, &keys);
        let shown: Vec<Option<RegionFill>> = fills
            .iter()
            .map(|f| pending.apply(f.clone(), fallback))
            .collect();
        let mut edit = region_fields(ui, &shown, fallback);
        // #1043: what the holes of the selected halftones come to.
        // Held through a drag, the lines stay as they were, greyed (#1055).
        let halftoned = shown.iter().flatten().any(|f| f.halftone.is_some());
        let (counts, held) = if halftoned {
            self.hole_counts(ui.ctx(), &keys)
        } else {
            (None, false)
        };
        // And what a pen or an engraver does with them.
        let machine = crate::views::machine_profile::current(doc, settings);
        let pen = machine.as_ref().and_then(|p| p.plot_pen());
        // #1078: a machine's file of lines only has no dots, except a pen's.
        let lines_only = machine
            .as_ref()
            .filter(|p| !p.keeps_fills() && p.plot_pen().is_none());
        let (marks, marks_held) = if halftoned {
            self.mark_counts(ui.ctx(), &keys, pen)
        } else {
            (None, false)
        };
        let grey = ui.visuals().weak_text_color().gamma_multiply(0.6);
        // #889: say when the colour beside Fill is for the screen only.
        // Each with whether it is a warning.
        let mut notes: Vec<(String, bool)> = Vec::new();
        for (k, f) in keys.iter().zip(&shown) {
            let Some(f) = f.as_ref().filter(|f| f.painted().is_some()) else {
                continue;
            };
            let layer = self
                .region(k)
                .and_then(|r| locus_doc::regions::layer_of(doc, r))
                .and_then(|id| doc.layer(id));
            let hatched = f.gradient.as_deref().is_some_and(|g| {
                matches!(
                    g.machine,
                    locus_doc::gradient::GradientMachine::Hatch { .. }
                )
            });
            let Some(layer) = layer else {
                continue;
            };
            let cut = f
                .halftone
                .as_deref()
                .filter(|h| locus_export::halftone::hole_rule(&layer.operation, h.keep).is_some());
            let note = match cut {
                // What is cut is said below, once for all of them.
                Some(h) if h.cut_holes => None,
                Some(_) => Some((HALFTONE_OUTLINE_ONLY.to_owned(), true)),
                None if f.halftone.is_some()
                    && layer.operation == locus_doc::Operation::Draw
                    && lines_only.is_some() =>
                {
                    lines_only.map(|p| (halftone_not_in(&p.format), true))
                }
                // Engraved dots are said below, like holes.
                None if f.halftone.is_some() && locus_export::engraves_hatch(&layer.operation) => {
                    None
                }
                None => screen_only_note(&layer.operation, hatched).map(|n| (n, true)),
            };
            if let Some(note) = note
                && !notes.contains(&note)
            {
                notes.push(note);
            }
        }
        if let Some(c) = counts {
            // Only where there are some: with no room, the line below says so.
            for (some, note) in [(c.holes, HOLES_CUT), (c.slots, SLOTS_CUT)] {
                if some > 0 {
                    notes.push((note.to_owned(), false));
                }
            }
        }
        if let Some(m) = marks {
            let drawn = if m.outlines {
                [DOTS_OUTLINED, LINES_OUTLINED]
            } else {
                [DOTS_DRAWN, LINES_DRAWN]
            };
            let said = drawn.into_iter().zip(m.drawn);
            let engraved = [DOTS_ENGRAVED, LINES_ENGRAVED].into_iter().zip(m.engraved);
            for (note, some) in said.chain(engraved) {
                if some > 0 {
                    notes.push((note.to_owned(), false));
                }
            }
        }
        // A scope is one widget however many notes it holds, so those after
        // it keep their ids and the keyboard its place (#854).
        ui.scope(|ui| {
            for (note, warn) in notes {
                let of_counts = note == HOLES_CUT || note == SLOTS_CUT;
                let of_marks = [
                    DOTS_DRAWN,
                    DOTS_OUTLINED,
                    DOTS_ENGRAVED,
                    LINES_DRAWN,
                    LINES_OUTLINED,
                    LINES_ENGRAVED,
                ]
                .contains(&note.as_str());
                let text = egui::RichText::new(note);
                let text = if warn {
                    text.color(ui.visuals().warn_fg_color)
                } else if (held && of_counts) || (marks_held && of_marks) {
                    text.color(grey)
                } else {
                    text
                };
                // Focusable, so the keyboard and a screen reader come to it.
                ui.add(
                    egui::Label::new(text)
                        .wrap()
                        .sense(egui::Sense::focusable_noninteractive()),
                );
            }
        });
        // The gradient (#436): an edit changes that part of every selected
        // region's own gradient.
        edit.gradient = crate::views::gradient_ui::fields(ui, &shown, fallback);
        edit.halftone = crate::views::halftone_ui::fields(ui, &shown, &keys);
        let over = marks.map(|m| m.warnings()).unwrap_or_default();
        let said = counts.map(|c| (c.said(), held)).into_iter();
        for (lines, held) in said.chain(marks.map(|m| (m.said(), marks_held))) {
            for line in lines {
                let text = egui::RichText::new(line).weak();
                let text = if held { text.color(grey) } else { text };
                crate::views::gradient_ui::wrapped(ui, text);
            }
        }
        for line in over {
            let text = egui::RichText::new(line).color(ui.visuals().warn_fg_color);
            crate::views::gradient_ui::wrapped(ui, text);
        }
        // Never silent (#1043): dots over a limit aren't drawn or exported.
        // (Asked only for a halftone: it needs the regions worked out.)
        if shown.iter().flatten().any(|f| f.halftone.is_some()) {
            let halftones = self.halftones(ui.ctx());
            let of = || {
                keys.iter()
                    .filter_map(|k| halftones.by_key.get(&self.piece_key(k)))
            };
            let id = egui::Id::unique("locus.halftone.left-out");
            // Through a drag, what was said before it (#1055).
            let held = of().any(|s| s.held);
            let refused = if held {
                ui.data(|d| {
                    d.get_temp::<(Vec<RegionKey>, Option<locus_export::halftone::Refused>)>(id)
                })
                .filter(|(sel, _)| *sel == keys)
                .and_then(|(_, r)| r)
            } else {
                let now = of().find_map(|s| s.refused);
                ui.data_mut(|d| d.insert_temp(id, (keys.clone(), now)));
                now
            };
            if let Some(refused) = refused {
                let warn = ui.visuals().warn_fg_color;
                let warn = if held { warn.gamma_multiply(0.5) } else { warn };
                let text = format!("Halftone left out: {refused}.");
                crate::views::gradient_ui::wrapped(ui, egui::RichText::new(text).color(warn));
            }
        }
        if let Some(g) = crate::views::gradient_ui::presets_row(ui, &shown, settings) {
            match &mut edit.gradient {
                Some(e) => e.merge(g),
                none => *none = Some(g),
            }
        }
        // Where a hatch would be drawn, layer by layer (#572).
        use crate::views::gradient_ui::{HatchFix, HatchUse};
        let mut hatched: Vec<HatchUse> = Vec::new();
        let made = self.shown_hatch(ui.ctx());
        for (k, f) in keys.iter().zip(&shown) {
            let g = f.as_ref().and_then(|f| f.gradient.as_deref()).filter(|g| {
                matches!(
                    g.machine,
                    locus_doc::gradient::GradientMachine::Hatch { .. }
                )
            });
            let layer = self
                .region(k)
                .and_then(|r| locus_doc::regions::layer_of(doc, r))
                .and_then(|id| doc.layer(id).map(|l| (id, l)));
            let (Some(g), Some((id, l))) = (g, layer) else {
                continue;
            };
            let dense = made.iter().find(|h| h.key == *k).and_then(|h| h.too_dense);
            match hatched.iter_mut().find(|h| {
                h.layer == id
                    && h.always == g.hatch_always
                    && h.too_dense.is_some() == dense.is_some()
            }) {
                Some(h) => {
                    h.regions += 1;
                    // The spacing that fits them all.
                    if let (Some(a), Some(b)) = (&mut h.too_dense, dense)
                        && b.fits > a.fits
                    {
                        *a = b;
                    }
                }
                None => hatched.push(HatchUse {
                    layer: id,
                    name: l.name.clone(),
                    op: l.operation,
                    always: g.hatch_always,
                    regions: 1,
                    too_dense: dense,
                }),
            }
        }
        let profile = crate::views::machine_profile::current(doc, settings);
        let fix = crate::views::gradient_ui::hatch_notes(ui, &hatched, profile.as_ref());
        let patch = match fix {
            Some(HatchFix::Always) => {
                Some(crate::views::gradient_ui::GradientPatch::always_lines())
            }
            Some(HatchFix::DarkSpacing(mm)) => {
                Some(crate::views::gradient_ui::GradientPatch::dark_spacing(mm))
            }
            _ => None,
        };
        if let Some(p) = patch {
            match &mut edit.gradient {
                Some(e) => e.merge(p),
                none => *none = Some(p),
            }
        }
        let expand = crate::views::gradient_ui::expand_row(ui, &shown);
        // At the click on Halftone only: a stored one is never changed.
        let chosen = edit
            .gradient
            .as_ref()
            .is_some_and(|g| g.chosen() == Some(crate::views::gradient_ui::Type::Halftone));
        if chosen {
            edit.start = self.fitting_halftone(&keys, &shown);
            let drawing = self.doc.generation;
            let note = edit
                .start
                .as_ref()
                .map(|h| (drawing, keys.clone(), h.spacing));
            ui.data_mut(|d| match note {
                Some(note) => {
                    d.insert_temp(egui::Id::unique(FITTED), note);
                }
                None => d.remove::<(u64, Vec<RegionKey>, f64)>(egui::Id::unique(FITTED)),
            });
        }
        // Said while the fill keeps the spacing it was given.
        let fitted = ui
            .data(|d| d.get_temp::<(u64, Vec<RegionKey>, f64)>(egui::Id::unique(FITTED)))
            .filter(|(drawing, of, mm)| {
                // (Or still stored: a box mid-drag takes no line away.)
                *drawing == self.doc.generation
                    && *of == keys
                    && shown.iter().chain(&stored).flatten().any(|f| {
                        f.halftone
                            .as_ref()
                            .is_some_and(|h| h.spacing.to_bits() == mm.to_bits())
                    })
            });
        if let Some((_, _, mm)) = fitted {
            let line = format!("Spacing set to {mm:.1} mm so the dots fit this large shape.");
            crate::views::gradient_ui::wrapped(ui, egui::RichText::new(line).weak());
        }
        pending.merge(edit);
        self.preview_held_halftones(ui, &keys, &fills, &pending, fallback);
        let settled = settled(ui, self.view.canvas_id);
        let pending = (pending != FillPatch::default()).then_some(pending);
        let now = hold(
            ui.ctx(),
            &mut self.tools.held.since,
            &mut self.tools.held.fill,
            keys,
            pending,
            settled,
        );
        for (keys, patch) in now.into_iter().flatten() {
            self.apply_held_fill(keys, patch);
        }
        if let Some(what) = expand {
            self.expand_gradients(&regions, what);
        }
        if let Some(HatchFix::Operation(id, kind)) = fix {
            let op = crate::views::layers::operation_for(kind, profile.as_ref());
            self.apply_reporting(&Command::SetLayerProps {
                id,
                props: locus_doc::LayerProps {
                    operation: Some(op),
                    ..locus_doc::LayerProps::default()
                },
            });
        }
        ui.weak("Each region has its own fill; lines always draw above fills.");
        if !settings.display.fills {
            ui.weak("Fills are hidden on the canvas: turn on Show fills in the Sketch palette.");
        }
    }

    /// The eyedropper's click (design §6.2): copy `from`'s style to the
    /// selection as one command, or make it the current style when nothing
    /// is selected. Points have no style and are ignored.
    pub(crate) fn eyedrop(&mut self, from: EntityId) {
        self.tools.eyedropper = false;
        // A line forming a joined outline looks as the outline does (#878).
        let picked = self.line_targets(&[from]);
        let doc = self.doc.sketcher.document();
        let shown = picked
            .joined
            .first()
            .filter(|_| picked.own.is_empty())
            .and_then(|id| Some(doc.boolean(*id)?.result.as_ref()?.style.clone()));
        let Some(style) = doc
            .entity(from)
            .filter(|e| !matches!(e.geom, Geom::Point { .. }))
            .map(|e| shown.unwrap_or_else(|| e.style.clone()))
        else {
            return;
        };
        let ids: Vec<EntityId> = styled(doc, &self.selected())
            .into_iter()
            .filter(|id| *id != from)
            .collect();
        if self.selection.items.is_empty() {
            self.doc.current_style = style;
        } else if !ids.is_empty() {
            let LineTargets { own, joined, .. } = self.line_targets(&ids);
            self.set_line_style(own, &joined, StylePatch::all(style));
        }
    }
}

/// Whether an edit held while a box was dragged or typed in is over: the
/// pointer is up and nothing has the keyboard but the drawing. A click on
/// the canvas gives it the focus (#642), and a drag doesn't take it away,
/// so a focused canvas is no edit in progress (#1043).
pub(crate) fn settled(ui: &Ui, canvas: Option<egui::Id>) -> bool {
    !ui.input(|i| i.pointer.any_down())
        && ui.memory(|m| m.focused().is_none_or(|f| Some(f) == canvas))
}

/// The most dots made anew on each step of a drag; over this they are made
/// when it ends. About 14 ms of a frame.
const LIVE_DOTS: f64 = 20_000.0;

impl AppState {
    /// The halftone to start these regions with, where the usual one would
    /// have too many dots in one of those that have none yet (#1055).
    fn fitting_halftone(
        &self,
        keys: &[RegionKey],
        shown: &[Option<RegionFill>],
    ) -> Option<locus_doc::halftone::Halftone> {
        let usual = locus_doc::halftone::Halftone::default();
        keys.iter()
            .zip(shown)
            .filter(|(_, f)| f.as_ref().is_none_or(|f| f.halftone.is_none()))
            .filter_map(|(k, _)| {
                let r = self.piece_shape(k).or_else(|| self.region(k))?;
                let frame = locus_doc::gradient::region_frame_at(r, 0.0, false)?;
                let loops = std::iter::once(&r.outer).chain(&r.holes).cloned().collect();
                let area = locus_region::Area { loops };
                Some(locus_export::halftone::fitting(&area, &usual, &frame))
            })
            .max_by(|a, b| a.spacing.total_cmp(&b.spacing))
            .filter(|h| h.spacing > usual.spacing)
    }

    /// Show the dots a halftone box is being dragged to, before anything is
    /// stored (#1043). A typed value shows once it is entered.
    fn preview_held_halftones(
        &mut self,
        ui: &Ui,
        keys: &[RegionKey],
        fills: &[Option<RegionFill>],
        pending: &FillPatch,
        fallback: [u8; 3],
    ) {
        let dragging = pending.halftone.is_some() && ui.input(|i| i.pointer.any_down());
        let mut dots = 0.0;
        let pieces: Vec<_> = keys
            .iter()
            .zip(fills)
            .filter(|_| dragging)
            .filter_map(|(k, f)| {
                let h = *pending.apply(f.clone(), fallback)?.halftone?;
                dots += self.region(k)?.area() / (h.spacing * h.spacing);
                Some((self.piece_key(k), h))
            })
            .collect();
        let live =
            (!pieces.is_empty() && dots <= LIVE_DOTS).then(|| crate::views::canvas::HalftoneLive {
                pass: crate::dialog::pass_nr(ui.ctx()),
                pieces,
            });
        let pieces_of =
            |l: &Option<crate::views::canvas::HalftoneLive>| l.as_ref().map(|l| l.pieces.clone());
        // The canvas may have been drawn already this frame.
        if pieces_of(&live) != pieces_of(&self.tools.halftone_live) {
            ui.ctx().request_repaint();
        }
        self.tools.halftone_live = live;
    }

    /// A click on a colour in the Colours pane (#623): the fill of the
    /// selected regions, or of the closed shapes that are selected whole,
    /// and with `stroke` the outline of the selected curves. One undo step
    /// (SPEC §11). With nothing selected an outline colour becomes the
    /// current style's.
    pub(crate) fn apply_scheme_colour(&mut self, rgb: [u8; 3], stroke: bool) {
        let doc = self.doc.sketcher.document();
        let mut ids = styled(doc, &self.selected());
        if stroke {
            // A click inside a shape selects its region and none of its
            // curves: the outline is the curves around the region.
            if ids.is_empty() && !self.selection.regions.selected.is_empty() {
                let mut seen = std::collections::HashSet::new();
                let picked = &self.selection.regions.selected;
                ids = self
                    .regions()
                    .iter()
                    .filter(|r| picked.contains(&r.key))
                    .flat_map(|r| std::iter::once(&r.outer).chain(&r.holes))
                    .flat_map(|l| &l.edges)
                    .map(|e| EntityId::new(e.source))
                    .filter(|id| seen.insert(*id))
                    .collect();
            }
            if !ids.is_empty() {
                let patch = StylePatch {
                    stroke: Some(locus_doc::Stroke::Colour(rgb)),
                    ..StylePatch::default()
                };
                self.apply_style_patch(&ids, patch);
            } else if self.selection.items.is_empty() && self.selection.regions.selected.is_empty()
            {
                self.doc.current_style.stroke = locus_doc::Stroke::Colour(rgb);
                self.doc.notice = Some("New lines will be drawn in this colour.".to_owned());
            } else {
                self.doc.notice =
                    Some("Select a line or shape to give its outline this colour.".to_owned());
            }
            return;
        }
        let mut keys: Vec<RegionKey> = self.selection.regions.selected.iter().cloned().collect();
        if keys.is_empty() && !ids.is_empty() {
            let picked: std::collections::HashSet<EntityId> = ids.iter().copied().collect();
            keys = self
                .regions()
                .iter()
                .filter(|r| {
                    r.outer
                        .edges
                        .iter()
                        .all(|e| picked.contains(&EntityId::new(e.source)))
                })
                .map(|r| r.key.clone())
                .collect();
        }
        if keys.is_empty() {
            self.doc.notice = Some(
                "Select a closed shape or a region to fill it. \
                 Shift+click a colour for the outline."
                    .to_owned(),
            );
            return;
        }
        let patch = FillPatch {
            on: Some(true),
            colour: Some(rgb),
            ..FillPatch::default()
        };
        let commands: Vec<Command> = keys
            .into_iter()
            .filter_map(|k| {
                let next = patch.apply(self.resolved_fill(&k), rgb);
                (next.as_ref() != self.doc.sketcher.document().region_fill(&k)).then(|| {
                    Command::SetRegionFill {
                        regions: vec![k],
                        fill: next,
                    }
                })
            })
            .collect();
        if commands.is_empty() {
            return;
        }
        self.apply_reporting(&Command::Compound {
            label: "Fill region".to_owned(),
            commands,
        });
    }
}

/// A held edit of selected regions' fills (#451): fill on or off, a colour,
/// an opacity. `None` leaves that part as each region has it.
#[derive(Debug, Clone, PartialEq, Default)]
struct FillPatch {
    on: Option<bool>,
    colour: Option<[u8; 3]>,
    opacity: Option<f64>,
    /// The parts of a gradient that were edited (#436).
    gradient: Option<crate::views::gradient_ui::GradientPatch>,
    /// The settings of a halftone that were edited (#1043).
    halftone: Option<crate::views::halftone_ui::HalftonePatch>,
    /// What a halftone newly chosen starts as, when the usual one has too
    /// many dots for these regions (#1055).
    start: Option<locus_doc::halftone::Halftone>,
}

impl FillPatch {
    /// The region's fill with this edit. Turning a fill on keeps its own
    /// colour (#388); one that never had a colour gets `fallback`. A fill
    /// that is off and opaque is no fill at all.
    fn apply(&self, f: Option<RegionFill>, fallback: [u8; 3]) -> Option<RegionFill> {
        let mut r = f.unwrap_or(RegionFill {
            fill: Fill::None,
            opacity: 1.0,
            gradient: None,
            halftone: None,
        });
        if let Some(on) = self.on {
            r.fill = r.fill.switched(on, Some(fallback));
        }
        if let Some(c) = self.colour {
            r.fill = Fill::Colour(c);
        }
        if let Some(o) = self.opacity {
            r.opacity = o.clamp(0.0, 1.0);
        }
        if self.gradient.as_ref().is_some_and(|g| g.make.is_some()) && r.painted().is_none() {
            r.fill = r.fill.switched(true, Some(fallback));
        }
        // Only a fill that is on has a gradient or a halftone to edit.
        if let Some(g) = self.gradient.as_ref().filter(|_| r.painted().is_some()) {
            use crate::views::gradient_ui::Type;
            let base = r.fill.colour().unwrap_or(fallback);
            r.gradient = g.apply(r.gradient.as_deref(), base).map(Box::new);
            // A fill is one or the other.
            match g.chosen() {
                Some(Type::Halftone) => {
                    r.halftone
                        .get_or_insert_with(|| Box::new(self.start.clone().unwrap_or_default()));
                }
                Some(_) => r.halftone = None,
                None if r.gradient.is_some() => r.halftone = None,
                None => {}
            }
        }
        if let Some(p) = &self.halftone
            && let Some(h) = r.halftone.as_deref_mut()
        {
            let next = p.apply(h);
            // Never one the drawing would refuse.
            if next.validate().is_ok() {
                *h = next;
            }
        }
        (r.fill != Fill::None || r.opacity < 1.0).then_some(r)
    }

    /// Keep what was edited before and add this frame's edits; a colour
    /// picked after a switch is the colour.
    fn merge(&mut self, edit: FillPatch) {
        if edit.on.is_some() {
            self.on = edit.on;
            self.colour = None;
        }
        self.colour = edit.colour.or(self.colour);
        self.start = edit.start.or(self.start.take());
        self.opacity = edit.opacity.or(self.opacity);
        if let Some(h) = edit.halftone {
            match &mut self.halftone {
                Some(held) => held.merge(h),
                none => *none = Some(h),
            }
        }
        if let Some(g) = edit.gradient {
            match &mut self.gradient {
                Some(held) => held.merge(g),
                none => *none = Some(g),
            }
        }
    }
}

/// Beside Fill for a halftone on a layer that could cut it, box off (#1043).
const HALFTONE_OUTLINE_ONLY: &str = "Only the outline is cut. Tick Cut dots out as holes to \
     cut the dots, or change the layer to Draw to export the colour.";
/// Beside a Draw layer's halftone for a machine whose format has no fills
/// (#1078).
fn halftone_not_in(format: &str) -> String {
    format!(
        "{} files hold lines only, so these dots won't be in the file.",
        format.to_uppercase()
    )
}

/// Where the panel remembers the spacing a new halftone was given (#1055).
const FITTED: &str = "locus.halftone.fitted";
/// What a pen or an engraver does with the dots, or the lines (#1043).
const DOTS_DRAWN: &str = "The dots are drawn with the pen.";
const DOTS_OUTLINED: &str = "Each dot's outline is drawn with the pen.";
const DOTS_ENGRAVED: &str = "The dots are engraved. Their colour isn't exported.";
const LINES_DRAWN: &str = "The lines are drawn with the pen.";
const LINES_OUTLINED: &str = "Each line's outline is drawn with the pen.";
const LINES_ENGRAVED: &str = "The lines are engraved. Their colour isn't exported.";
/// The same with the box ticked, and there are holes, or slots.
const HOLES_CUT: &str = "The dots are cut out as holes. Their colour isn't exported.";
const SLOTS_CUT: &str = "The lines are cut out as slots. Their colour isn't exported.";

/// What to say beside Fill (#889): a layer that isn't a Draw layer writes no
/// fill colour (SPEC §6.3, §7). `hatched`: the fill is a gradient with hatch
/// settings, which an Engrave layer can engrave as lines.
fn screen_only_note(op: &locus_doc::Operation, hatched: bool) -> Option<String> {
    use locus_doc::Operation;
    if matches!(op, Operation::Draw | Operation::Reference) {
        return None;
    }
    let kind = op.kind().name();
    let why = if hatched && locus_export::engraves_hatch(op) {
        format!(
            "because the layer is {kind}: a hatched gradient is engraved as lines, not as colour"
        )
    } else if matches!(op, Operation::Engrave(_)) {
        format!("because the layer is {kind}: its own settings decide what is engraved")
    } else {
        format!("because the layer is {kind}")
    };
    Some(format!(
        "This colour shows on screen only and isn't exported, {why}. \
         To export it to SVG, PDF or PNG, change the layer to Draw."
    ))
}

/// The region Fill fields: on/off, colour and opacity, "—" where the
/// selected regions differ. Returns this frame's edits.
fn region_fields(ui: &mut Ui, shown: &[Option<RegionFill>], fallback: [u8; 3]) -> FillPatch {
    fn same<T: PartialEq + Copy>(v: impl Iterator<Item = T>) -> Option<T> {
        let mut v = v.peekable();
        let first = *v.peek()?;
        v.all(|x| x == first).then_some(first)
    }
    let painted = |f: &Option<RegionFill>| f.as_ref().and_then(RegionFill::painted);
    let on = same(shown.iter().map(|f| painted(f).is_some()));
    let colour = same(
        shown
            .iter()
            .map(|f| f.as_ref().and_then(|f| f.fill.colour())),
    );
    let opacity = same(shown.iter().map(|f| f.as_ref().map_or(1.0, |f| f.opacity)));
    let mut out = FillPatch::default();
    egui::Grid::new("region-fill-fields")
        .num_columns(2)
        .show(ui, |ui| {
            // The word toggles it too: the box alone is about 10 px (#642).
            let word = ui.add(egui::Label::new("Fill").sense(egui::Sense::click()));
            ui.horizontal(|ui| {
                let mut v = on.unwrap_or(false);
                if word.clicked() {
                    v = !v;
                    out.on = Some(v);
                }
                if crate::theme::checkbox(ui, &mut v, "")
                    .on_hover_text("Fill this region (lines always draw above it)")
                    .changed()
                {
                    out.on = Some(v);
                }
                let mut c = colour.flatten().unwrap_or(fallback);
                if v && crate::theme::named(crate::theme::swatch(ui, &mut c), "Fill colour")
                    .changed()
                {
                    out.colour = Some(c);
                }
                if on.is_none() || colour.is_none() {
                    ui.weak("—").on_hover_text("The selected regions differ");
                }
            });
            ui.end_row();
            ui.label("Opacity");
            ui.horizontal(|ui| {
                let mut o = opacity.unwrap_or(1.0) * 100.0;
                let r = ui
                    .add(
                        DragValue::new(&mut o)
                            .update_while_editing(false)
                            .range(0.0..=100.0)
                            .suffix(" %"),
                    )
                    .on_hover_text("The fill's opacity");
                if crate::theme::named(r, "Fill opacity").changed() {
                    out.opacity = Some((o / 100.0).clamp(0.0, 1.0));
                }
                if opacity.is_none() {
                    ui.weak("—").on_hover_text("The selected regions differ");
                }
            });
            ui.end_row();
        });
    out
}

/// Keep what was edited before and add this frame's edits.
fn merge(into: &mut StylePatch, edit: &StylePatch) {
    *into = StylePatch {
        stroke: edit.stroke.or(into.stroke),
        width: edit.width.or(into.width),
        pen: edit.pen.or(into.pen),
        fill: edit.fill.or(into.fill),
        opacity: edit.opacity.or(into.opacity),
        // A colour picked after a switch is the colour: the switch's
        // keep-each-colour rule no longer applies (#388).
        fill_on: if edit.fill.is_some() && edit.fill_on.is_none() {
            None
        } else {
            edit.fill_on.or(into.fill_on)
        },
        align: edit.align.or(into.align),
        cap: edit.cap.or(into.cap),
        join: edit.join.or(into.join),
        dash: edit.dash.or(into.dash),
        extra: edit.extra.clone().or_else(|| into.extra.clone()),
        profile: edit.profile.clone().or_else(|| into.profile.clone()),
        brush: edit.brush.clone().or_else(|| into.brush.clone()),
        stroke_on: edit.stroke_on.or(into.stroke_on),
    };
}

/// The selection's one machine layer (Cut, Score, Engrave, Drag knife) and
/// its Stroke styles, or `None` for any other or a mixed selection (#502).
fn machine_layer(doc: &Document, ids: &[EntityId]) -> Option<(locus_doc::LayerId, StrokeStyles)> {
    let mut layers = ids.iter().filter_map(|id| doc.entity(*id).map(|e| e.layer));
    let first = layers.next()?;
    if layers.any(|l| l != first) {
        return None;
    }
    let l = doc.layer(first)?;
    matches!(
        l.operation.kind(),
        OperationKind::Cut
            | OperationKind::Score
            | OperationKind::Engrave
            | OperationKind::DragKnife
    )
    .then_some((first, l.stroke_styles))
}

/// The Machine row (design §3): what the object's layer does with its line
/// style (#428). `None` for a mixed-layer selection.
fn machine_row(doc: &Document, ids: &[EntityId]) -> Option<String> {
    let layer = ids
        .iter()
        .filter_map(|id| doc.entity(*id).map(|e| e.layer))
        .try_fold(None, |acc: Option<locus_doc::LayerId>, l| match acc {
            Some(a) if a != l => Err(()),
            _ => Ok(Some(l)),
        })
        .ok()
        .flatten()?;
    let l = doc.layer(layer)?;
    let kind = l.operation.kind();
    Some(match kind {
        OperationKind::Draw => {
            "Draw layer: SVG, PDF and PNG draw the caps and joins; a pen plotter draws strokes wider than its pen as the layer's Filled strokes setting says."
                .to_owned()
        }
        OperationKind::Reference => return None,
        _ => match l.stroke_styles {
            StrokeStyles::Centreline => format!(
                "{} layer: cuts the centreline (Stroke styles: Centreline, in the layer's Inspector).",
                kind.name()
            ),
            StrokeStyles::Styled => format!(
                "{} layer: cuts the stroke's outline (Stroke styles: Styled).",
                kind.name()
            ),
        },
    })
}

/// The Caps & joins row (design §3, #428): cap, join, miter limit, align.
fn caps_joins(ui: &mut Ui, s: &Shared, out: &mut StylePatch, mixed: &dyn Fn(&mut Ui, bool)) {
    ui.label("Cap");
    if set_by_the_brush(ui, s, "the nib itself shapes the ends and corners") {
        return;
    }
    ui.horizontal(|ui| {
        for (c, name, tip) in [
            (Cap::Butt, "Butt", "Flat, at the end point"),
            (Cap::Round, "Round", "A half disc, as a round pen draws"),
            (Cap::Square, "Square", "Flat, half the width past the end"),
        ] {
            let r = ui
                .selectable_label(s.cap == Some(c), name)
                .on_hover_text(tip);
            if crate::theme::named(r, &format!("{name} cap")).clicked() {
                out.cap = Some(c);
            }
        }
        mixed(ui, s.cap.is_none());
    });
    ui.end_row();

    ui.label("Join");
    ui.horizontal(|ui| {
        let miter = match s.join {
            Some(Join::Miter { limit }) => Some(limit),
            _ => None,
        };
        let r = ui
            .selectable_label(miter.is_some(), "Miter")
            .on_hover_text("Sharp corners, bevelled past the miter limit");
        if crate::theme::named(r, "Miter join").clicked() {
            out.join = Some(Join::Miter {
                limit: miter.unwrap_or(DEFAULT_MITER),
            });
        }
        let r = ui
            .selectable_label(s.join == Some(Join::Round), "Round")
            .on_hover_text("Rounded corners");
        if crate::theme::named(r, "Round join").clicked() {
            out.join = Some(Join::Round);
        }
        let r = ui
            .selectable_label(s.join == Some(Join::Bevel), "Bevel")
            .on_hover_text("Corners cut straight across");
        if crate::theme::named(r, "Bevel join").clicked() {
            out.join = Some(Join::Bevel);
        }
        if let Some(mut limit) = miter
            && ui
                .add(
                    DragValue::new(&mut limit)
                        .update_while_editing(false)
                        .range(MIN_MITER..=MAX_MITER)
                        .speed(0.1),
                )
                .on_hover_text("Miter limit: the longest miter, in stroke widths")
                .changed()
        {
            out.join = Some(Join::Miter { limit });
        }
        mixed(ui, s.join.is_none());
    });
    ui.end_row();

    ui.label("Align");
    ui.horizontal(|ui| {
        for (a, name, tip) in [
            (Align::Centre, "Centre", "The stroke straddles the path"),
            (
                Align::Inside,
                "Inside",
                "Closed paths: the stroke lies inside",
            ),
            (
                Align::Outside,
                "Outside",
                "Closed paths: the stroke lies outside",
            ),
        ] {
            if ui
                .selectable_label(s.align == Some(a), name)
                .on_hover_text(tip)
                .clicked()
            {
                out.align = Some(a);
            }
        }
        mixed(ui, s.align.is_none());
    });
    ui.end_row();
}

/// Dash presets (design §3): name and dash/gap pairs, mm.
const DASH_PRESETS: [(&str, &[f64]); 5] = [
    ("Dash 3/2", &[3.0, 2.0]),
    ("Dot", &[0.0, 1.5]),
    ("Dash-dot", &[3.0, 1.5, 0.0, 1.5]),
    ("Long dash", &[8.0, 3.0]),
    ("Fine 1/1", &[1.0, 1.0]),
];

/// The names a saved dash preset can't take.
fn dash_names() -> Vec<&'static str> {
    std::iter::once("Solid")
        .chain(DASH_PRESETS.iter().map(|(n, _)| *n))
        .collect()
}

/// Solid, the built-in dash presets and then the user's own (#721), as a
/// grid of pictures (#517). `Some(None)` is Solid. A built-in one keeps the
/// phase and corner alignment of `current`; a saved one brings its own.
fn dash_grid(
    ui: &mut Ui,
    solid: bool,
    current: Option<Dash>,
    saved: &[LibDash],
) -> Option<Option<Dash>> {
    let n = 1 + DASH_PRESETS.len();
    let pattern = |i: usize| -> &[f64] {
        match i {
            0 => &[],
            i if i < n => DASH_PRESETS[i - 1].1,
            i => saved[i - n].dash.pattern(),
        }
    };
    let cells: Vec<crate::theme::PresetCell<'_>> = dash_names()
        .into_iter()
        .chain(saved.iter().map(|p| p.name.as_str()))
        .enumerate()
        .map(|(i, name)| crate::theme::PresetCell {
            name,
            tip: match i {
                0 => "No dashes".to_owned(),
                i if i < n => "Dashes".to_owned(),
                _ => format!("{name}: one of your presets"),
            },
            selected: match i {
                0 => solid,
                i if i < n => current.is_some_and(|d| d.pattern() == pattern(i)),
                i => current == Some(saved[i - n].dash),
            },
        })
        .collect();
    let ink = ui.visuals().text_color();
    let paint = |p: &egui::Painter, r: egui::Rect, i: usize| paint_dashes(p, r, pattern(i), ink);
    let Some(crate::theme::Click::Pick(at)) = crate::theme::preset_grid(ui, &cells, &paint) else {
        return None;
    };
    if at == 0 {
        return Some(None);
    }
    if let Some(p) = at.checked_sub(n).and_then(|i| saved.get(i)) {
        super::style_presets::clicked(ui, "dashes", p.uid);
        return Some(Some(p.dash));
    }
    let (phase, align) = current.map_or((0.0, DashAlign::Exact), |d| (d.phase, d.align));
    Some(Dash::new(pattern(at), phase, align).ok())
}

/// A saved dash preset's picture, for the library's Import list.
pub(crate) fn dash_picture(ui: &mut Ui, dash: &Dash) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(48.0, 20.0), egui::Sense::hover());
    paint_dashes(ui.painter(), r, dash.pattern(), ui.visuals().text_color());
}

/// A saved stroke preset's picture, for the library's Import list.
pub(crate) fn strokes_picture(ui: &mut Ui, rows: &[StrokeLayer]) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(48.0, 20.0), egui::Sense::hover());
    paint_strokes(ui.painter(), r, rows, ui.visuals().text_color());
}

/// A dash pattern (mm) drawn along the middle of `r`; solid when empty.
fn paint_dashes(p: &egui::Painter, r: egui::Rect, pattern: &[f64], ink: egui::Color32) {
    const PX_PER_MM: f32 = 2.5;
    let (x0, x1, y) = (r.left() + 2.0, r.right() - 2.0, r.center().y);
    let stroke = egui::Stroke::new(2.0, ink);
    let total: f64 = pattern.iter().sum();
    if pattern.len() < 2 || total <= 0.0 {
        p.line_segment([egui::pos2(x0, y), egui::pos2(x1, y)], stroke);
        return;
    }
    let (mut x, mut i) = (x0, 0_usize);
    while x < x1 && i < 400 {
        #[allow(clippy::cast_possible_truncation)]
        let len = pattern[i % pattern.len()] as f32 * PX_PER_MM;
        if i % 2 == 0 {
            if len <= 0.0 {
                p.circle_filled(egui::pos2(x, y), 1.4, ink);
            } else {
                p.line_segment([egui::pos2(x, y), egui::pos2((x + len).min(x1), y)], stroke);
            }
        }
        x += len;
        i += 1;
    }
}

/// An extra-stroke preset as a picture: the path in the middle and the
/// parallel lines either side, to scale (#517).
fn paint_strokes(p: &egui::Painter, r: egui::Rect, rows: &[StrokeLayer], ink: egui::Color32) {
    let reach = rows
        .iter()
        .map(|l| l.offset.abs() + l.width / 2.0)
        .fold(0.4_f64, f64::max);
    #[allow(clippy::cast_possible_truncation)]
    let k = (r.height() / 2.0 - 1.0) / reach as f32;
    let (x0, x1) = (r.left() + 2.0, r.right() - 2.0);
    let line = |y: f32, w: f32, c: egui::Color32| {
        p.line_segment(
            [egui::pos2(x0, y), egui::pos2(x1, y)],
            egui::Stroke::new(w.max(1.0), c),
        );
    };
    line(r.center().y, 2.0, ink);
    for l in rows {
        #[allow(clippy::cast_possible_truncation)]
        let (off, w) = (l.offset as f32 * k, l.width as f32 * k);
        // + is left of travel, which is up on the screen.
        line(r.center().y - off, w, ink.gamma_multiply(0.75));
    }
}

/// The Profile row (design §3, #426): Uniform or a preset, a small graph of
/// the width along the path (left side up, right side down), and Flip,
/// Mirror and Reseed. The points are edited on the canvas with the Width
/// tool (Shift+W).
fn profile_row(ui: &mut Ui, s: &Shared, out: &mut StylePatch, mixed: &dyn Fn(&mut Ui, bool)) {
    ui.label("Width shape");
    if set_by_the_brush(ui, s, "its nib sets the width along the path") {
        return;
    }
    ui.vertical(|ui| {
        let current = s.profile.clone().flatten();
        ui.spacing_mut().item_spacing.x = 3.0;
        // Every shape in sight, as a picture of the stroke (#561). Two rows:
        // a grid cell has no width to wrap at.
        for row in ProfilePreset::ALL.chunks(4) {
            ui.horizontal(|ui| {
                for &p in row {
                    let shape = p.profile(7);
                    let on = match (&s.profile, &current) {
                        (None, _) => false,
                        (_, Some(c)) => c.preset() == Some(p),
                        (Some(_), None) => p == ProfilePreset::Uniform,
                    };
                    if shape_button(ui, &shape, on, p.label()).clicked() {
                        out.profile = Some(match p {
                            ProfilePreset::Uniform => None,
                            // A new seed each time it's picked; the chain /
                            // This curve choice is kept.
                            _ => Some(WidthProfile {
                                alone: current.as_ref().is_some_and(|c| c.alone),
                                ..p.profile(next_seed(current.as_ref()))
                            }),
                        });
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            if current.as_ref().is_some_and(|c| c.preset().is_none()) {
                ui.weak("Custom");
            }
            mixed(ui, s.profile.is_none());
        });
        ui.weak("Shift+W (Width tool): drag the stroke's edges to shape it");
        let Some(p) = current else {
            return;
        };
        profile_graph(ui, &p);
        // Whole path or This curve (#527): whether the connected curves are
        // one stroke the profile runs along, or this curve strokes alone.
        ui.horizontal_wrapped(|ui| {
            ui.label("Apply to:");
            for (alone, label, hint) in [
                (
                    false,
                    "Whole path",
                    "The connected curves are one stroke: the profile runs along the whole chain",
                ),
                (
                    true,
                    "This curve",
                    "Only this curve: it strokes alone along its own length",
                ),
            ] {
                if ui
                    .selectable_label(p.alone == alone, label)
                    .on_hover_text(hint)
                    .clicked()
                    && p.alone != alone
                {
                    out.profile = Some(Some(WidthProfile { alone, ..p.clone() }));
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui
                .small_button("Flip")
                .on_hover_text("Reverse the profile along the path")
                .clicked()
            {
                out.profile = Some(Some(p.flipped()));
            }
            if ui
                .small_button("Mirror")
                .on_hover_text("Copy the left side's widths to the right side")
                .clicked()
            {
                out.profile = Some(Some(p.mirrored()));
            }
            if p.seed.is_some()
                && ui
                    .small_button("Reseed")
                    .on_hover_text("Another random pressure profile")
                    .clicked()
            {
                out.profile = Some(Some(WidthProfile {
                    alone: p.alone,
                    ..ProfilePreset::Pressure.profile(next_seed(Some(&p)))
                }));
            }
        });
        ui.weak("Shift+W (Width tool) edits the points on the canvas");
    });
    ui.end_row();
}

/// A seed different from the current profile's, the same on every run.
fn next_seed(current: Option<&WidthProfile>) -> u64 {
    current
        .and_then(|p| p.seed)
        .unwrap_or(0)
        .wrapping_add(0x9E37_79B9_7F4A_7C15)
}

/// A width shape as a picture button: the stroke it makes, its name in the
/// tooltip (#561).
fn shape_button(ui: &mut Ui, p: &WidthProfile, on: bool, name: &str) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(egui::vec2(34.0, 20.0), egui::Sense::click());
    let v = ui.style().interact_selectable(&r, on);
    ui.painter().rect(
        rect,
        3.0,
        v.weak_bg_fill,
        v.bg_stroke,
        egui::StrokeKind::Inside,
    );
    let inner = rect.shrink2(egui::vec2(4.0, 3.5));
    let top = p.max_factor().max(1.0);
    let n = 24;
    let mut mesh = egui::Mesh::default();
    for i in 0..=n {
        let t = f64::from(i) / f64::from(n);
        let (l, r) = p.at(t);
        #[allow(clippy::cast_possible_truncation)]
        let y = |f: f64| (f / top) as f32 * inner.height() * 0.5;
        #[allow(clippy::cast_possible_truncation)]
        let x = inner.left() + inner.width() * t as f32;
        let c = inner.center().y;
        mesh.colored_vertex(egui::pos2(x, c - y(l).max(0.4)), v.text_color());
        mesh.colored_vertex(egui::pos2(x, c + y(r).max(0.4)), v.text_color());
        if i > 0 {
            let k = 2 * u32::try_from(i).unwrap_or(0);
            mesh.add_triangle(k - 2, k - 1, k);
            mesh.add_triangle(k - 1, k, k + 1);
        }
    }
    ui.painter().add(mesh);
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, name));
    r.on_hover_text(name)
}

/// The profile as a small graph: the left side above the axis, the right
/// side below, over the path's length; dots at the width points.
fn profile_graph(ui: &mut Ui, p: &WidthProfile) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(180.0, 44.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let v = ui.visuals();
    painter.rect_filled(rect, 3.0, v.extreme_bg_color);
    let mid = rect.center().y;
    let top = p.max_factor().max(1.0);
    let x = |t: f64| rect.left() + 4.0 + (rect.width() - 8.0) * t as f32;
    let y = |f: f64, side: f32| mid - side * (rect.height() * 0.5 - 3.0) * (f / top) as f32;
    painter.line_segment(
        [egui::pos2(rect.left(), mid), egui::pos2(rect.right(), mid)],
        egui::Stroke::new(1.0, v.weak_text_color()),
    );
    let n = 60;
    let mut fill = Vec::with_capacity(2 * n + 2);
    for i in 0..=n {
        let t = i as f64 / n as f64;
        fill.push(egui::pos2(x(t), y(p.at(t).0, 1.0)));
    }
    for i in (0..=n).rev() {
        let t = i as f64 / n as f64;
        fill.push(egui::pos2(x(t), y(p.at(t).1, -1.0)));
    }
    painter.add(egui::Shape::closed_line(
        fill,
        egui::Stroke::new(1.5, v.selection.bg_fill),
    ));
    for w in &p.points {
        for (f, side) in [(w.left, 1.0), (w.right, -1.0)] {
            painter.circle_filled(egui::pos2(x(w.t), y(f, side)), 2.5, v.selection.bg_fill);
        }
    }
}

/// The Dashes row (design §3, #427): Solid or a preset, then the dash/gap
/// pairs, the phase and Align to corners.
fn dashes_row(
    ui: &mut Ui,
    s: &Shared,
    out: &mut StylePatch,
    mixed: &dyn Fn(&mut Ui, bool),
    lib: &mut Library,
) {
    ui.label("Dashes");
    if set_by_the_brush(ui, s, "a brushed stroke is solid") {
        return;
    }
    ui.vertical(|ui| {
        let current = s.dash.flatten();
        if let Some(c) = dash_grid(ui, s.dash == Some(None), current, &lib.dashes) {
            out.dash = Some(c);
        }
        super::style_presets::controls(
            ui,
            "dashes",
            &mut lib.dashes,
            &dash_names(),
            current,
            "Give the line the dashes you want first",
        );
        mixed(ui, s.dash.is_none());
        let Some(d) = current else {
            return;
        };
        // Dash/gap pairs: edit in place; a blank pair at the end adds one.
        let mut vals: Vec<f64> = d.pattern().to_vec();
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            for (i, v) in vals.iter_mut().enumerate() {
                let tip = if i % 2 == 0 { "Dash, mm" } else { "Gap, mm" };
                changed |= ui
                    .add(
                        DragValue::new(v).update_while_editing(false)
                            .range(0.0..=locus_stroke::MAX_DASH_LEN)
                            .speed(0.05)
                            .length(crate::theme::units(ui)),
                    )
                    .on_hover_text(tip)
                    .changed();
            }
            if vals.len() < 2 * locus_stroke::MAX_DASH_PAIRS
                && ui.small_button("+").on_hover_text("Add a dash/gap pair").clicked()
            {
                vals.extend([1.0, 1.0]);
                changed = true;
            }
            if vals.len() > 2 && ui.small_button("−").on_hover_text("Remove the last pair").clicked() {
                vals.truncate(vals.len() - 2);
                changed = true;
            }
        });
        let mut phase = d.phase;
        let mut corners = d.align == DashAlign::Corners;
        crate::theme::form_row(ui, "Phase", |ui| {
            changed |= ui
                .add_enabled(
                    !corners,
                    DragValue::new(&mut phase).update_while_editing(false)
                        .range(-locus_stroke::MAX_DASH_LEN..=locus_stroke::MAX_DASH_LEN)
                        .speed(0.05)
                        .length(crate::theme::units(ui)),
                )
                .on_hover_text("Shifts the pattern along the path")
                .on_disabled_hover_text("Untick Align to corners to set it")
                .changed();
            changed |= crate::theme::checkbox(ui, &mut corners, "Align to corners")
                .on_hover_text("Fit the pattern between corners, with a dash centred on every corner and path end")
                .changed();
        });
        if changed {
            let align = if corners {
                DashAlign::Corners
            } else {
                DashAlign::Exact
            };
            // An invalid pattern (all zero) is simply not applied.
            if let Ok(nd) = Dash::new(&vals, phase, align) {
                out.dash = Some(Some(nd));
            }
        }
    });
    ui.end_row();
}

/// The Strokes list (design §3, #429): the object's own stroke, then each
/// extra stroke with its offset, width, colour, pen and dash. Rows paint in
/// list order; Up and Down reorder, Remove drops a row, + adds a copy of the last row offset
/// by its width. At most 15 extra strokes.
fn strokes_row(
    ui: &mut Ui,
    s: &Shared,
    out: &mut StylePatch,
    mixed: &dyn Fn(&mut Ui, bool),
    lib: &mut Library,
    scaled: &mut Option<LibStrokes>,
) {
    ui.label("Strokes");
    ui.vertical(|ui| {
        ui.weak("Extra parallel strokes along the path: double lines, road markings, borders.");
        let Some(mut rows) = s.extra.clone() else {
            mixed(ui, true);
            return;
        };
        // Presets (owner request 2026-11-25): a start that shows the idea,
        // sized from the object's own width.
        let w = s.width.unwrap_or(locus_doc::style::DEFAULT_WIDTH);
        let mut preset: Option<Vec<StrokeLayer>> = None;
        let line = |offset: f64, width: f64| StrokeLayer {
            offset,
            width,
            ..StrokeLayer::default()
        };
        let mut presets: Vec<(&str, &str, Vec<StrokeLayer>)> = vec![
            (
                "Double line",
                "A second line beside the path, a gap of two widths away",
                vec![line(3.0 * w, w)],
            ),
            (
                "Road",
                "Two edge lines 3 mm either side; dash the path itself under Dashes for a centre line",
                vec![line(3.0, w), line(-3.0, w)],
            ),
            (
                "Border",
                "Thin lines just inside and outside the path",
                vec![line(2.0 * w, 0.5 * w), line(-2.0 * w, 0.5 * w)],
            ),
        ];
        // The user's own (#721), after the built-in ones.
        let built_in = presets.len();
        for p in &lib.strokes {
            presets.push((
                p.name.as_str(),
                "One of your presets",
                super::style_presets::strokes_for(p, s.width),
            ));
        }
        let yours = built_in..presets.len();
        if !rows.is_empty() {
            presets.push(("None", "Remove every extra stroke", Vec::new()));
        }
        let cells: Vec<crate::theme::PresetCell<'_>> = presets
            .iter()
            .map(|(name, tip, _)| crate::theme::PresetCell {
                name,
                tip: (*tip).to_owned(),
                selected: false,
            })
            .collect();
        let ink = ui.visuals().text_color();
        let paint = |p: &egui::Painter, r: egui::Rect, i: usize| paint_strokes(p, r, &presets[i].2, ink);
        let mut picked = None;
        if let Some(crate::theme::Click::Pick(i)) = crate::theme::preset_grid(ui, &cells, &paint) {
            preset = Some(presets[i].2.clone());
            if yours.contains(&i) {
                picked = Some(lib.strokes[i - built_in].uid);
            }
        }
        if let Some(uid) = picked {
            super::style_presets::clicked(ui, "strokes", uid);
            if s.width.is_none()
                && let Some(p) = lib.strokes.iter().find(|p| p.uid == uid && p.scale)
            {
                *scaled = Some(p.clone());
                preset = None;
            }
        }
        drop(cells);
        drop(presets);
        super::style_presets::controls(
            ui,
            "strokes",
            &mut lib.strokes,
            &["Double line", "Road", "Border", "None"],
            (!rows.is_empty()).then(|| super::style_presets::strokes_to_keep(&rows, s.width)),
            "Add the extra strokes you want first",
        );
        if let Some(p) = preset {
            out.extra = Some(p);
            return;
        }
        ui.weak("1. The object's own stroke (width and colour above). Dashed lines on the canvas show where extra strokes run.");
        let mut changed = false;
        let mut action: Option<(usize, i32)> = None; // (row, -1 up / +1 down / 0 remove)
        for (i, r) in rows.iter_mut().enumerate() {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("{}.", i + 2));
                changed |= ui
                    .add(
                        DragValue::new(&mut r.offset).update_while_editing(false)
                            .range(-locus_stroke::MAX_WIDTH..=locus_stroke::MAX_WIDTH)
                            .speed(0.05)
                            .prefix("offset ")
                            .length(crate::theme::units(ui)),
                    )
                    .on_hover_text("Distance from the path: + is left of travel (outside on a clockwise shape)")
                    .changed();
                let field = ui
                    .add(
                        DragValue::new(&mut r.width).update_while_editing(false)
                            .range(0.001..=locus_stroke::MAX_WIDTH)
                            .speed(0.01)
                            .prefix("w ")
                            .length(crate::theme::units(ui)),
                    )
                    .on_hover_text("This stroke's width");
                changed |= crate::theme::named(field, &format!("Stroke {} width", i + 1)).changed();
                let mut own = r.colour.is_none();
                if crate::theme::checkbox(ui, &mut own, "Object colour").changed() {
                    r.colour = if own { None } else { Some([0, 0, 0]) };
                    changed = true;
                }
                if let Some(c) = &mut r.colour {
                    let name = format!("Stroke {} colour", i + 1);
                    changed |= crate::theme::named(crate::theme::swatch(ui, c), &name).changed();
                }
                let mut pen = r.pen.unwrap_or(0);
                if ui
                    .add(DragValue::new(&mut pen).update_while_editing(false).range(0..=MAX_PEN).prefix("pen "))
                    .on_hover_text("Plotter pen; 0 uses the object's pen")
                    .changed()
                {
                    r.pen = (pen > 0).then_some(pen);
                    changed = true;
                }
                let name = r.dash.map_or("Solid", |d| {
                    let saved = lib.dashes.iter().find(|p| p.dash == d);
                    let built = DASH_PRESETS.iter().find(|(_, p)| *p == d.pattern());
                    saved
                        .map(|p| p.name.as_str())
                        .or(built.map(|(n, _)| *n))
                        .unwrap_or("Custom")
                });
                let combo = crate::theme::pick_one(
crate::theme::FitsWindow::fits(egui::ComboBox::from_id_salt(("stroke-dash", i)), ui)
                    .selected_text(name),
ui,
|ui| {
                        if let Some(c) = dash_grid(ui, r.dash.is_none(), r.dash, &lib.dashes) {
                            r.dash = c;
                            changed = true;
                            ui.close();
                        }
                    });
                crate::theme::named(combo.response, &format!("Stroke {} dashes", i + 1));
                if ui.small_button("Up").on_hover_text("Paint earlier").clicked() {
                    action = Some((i, -1));
                }
                if ui.small_button("Down").on_hover_text("Paint later").clicked() {
                    action = Some((i, 1));
                }
                if ui.small_button("Remove").on_hover_text("Remove this stroke").clicked() {
                    action = Some((i, 0));
                }
            });
        }
        if let Some((i, d)) = action {
            match d {
                0 => {
                    rows.remove(i);
                }
                -1 if i > 0 => rows.swap(i, i - 1),
                1 if i + 1 < rows.len() => rows.swap(i, i + 1),
                _ => {}
            }
            changed = true;
        }
        if rows.len() < locus_stroke::MAX_STROKE_LAYERS
            && ui
                .button("+ Add stroke")
                .on_hover_text("A copy of the last stroke, offset by its width")
                .clicked()
        {
            let next = rows.last().map_or(
                StrokeLayer {
                    offset: 1.0,
                    ..StrokeLayer::default()
                },
                |l| StrokeLayer {
                    // Next to the last stroke, on the same side, a width further.
                    offset: if l.offset >= 0.0 {
                        l.offset + l.width
                    } else {
                        l.offset - l.width
                    },
                    ..*l
                },
            );
            rows.push(next);
            changed = true;
        }
        if changed && rows.iter().all(|r| r.validate().is_ok()) {
            out.extra = Some(rows);
        }
    });
    ui.end_row();
}

/// Draw the fields; returns what the user changed this frame. Objects
/// have no Fill: regions do (#451).
/// A saved preset's extra strokes for a line styled `style` (#721).
fn scaled_patch(preset: &LibStrokes, style: &Style) -> StylePatch {
    StylePatch {
        extra: Some(super::style_presets::strokes_for(preset, Some(style.width))),
        ..StylePatch::default()
    }
}

/// `scaled` is set instead of the patch's extra strokes when the preset
/// picked scales and the lines differ in width: one patch can't say that.
fn fields(
    ui: &mut Ui,
    s: Shared,
    layer_colour: [u8; 3],
    lib: &mut Library,
    scaled: &mut Option<LibStrokes>,
) -> StylePatch {
    let mut out = StylePatch::default();
    let mixed = |ui: &mut Ui, m: bool| {
        if m {
            ui.weak("—").on_hover_text("The selected objects differ");
        }
    };
    egui::Grid::new("style-fields")
        .num_columns(2)
        .show(ui, |ui| {
            {
                // #698: hides the line only; the fill it bounds stays.
                ui.label("Outline");
                ui.horizontal(|ui| {
                    let mut shown = s.stroke_off != Some(true);
                    if crate::theme::checkbox(ui, &mut shown, "Show outline")
                        .on_hover_text(
                            "Off hides the outline only: the fill inside still shows and exports, and the curves still take constraints and snap. A hidden outline isn't drawn, cut or plotted.",
                        )
                        .changed()
                    {
                        out.stroke_on = Some(shown);
                    }
                    if s.stroke_off == Some(true) {
                        ui.weak("Hidden: only the fill shows");
                    }
                    mixed(ui, s.stroke_off.is_none());
                });
                ui.end_row();

                ui.label("Stroke");
                ui.horizontal(|ui| {
                    let mut by_layer = s.stroke == Some(Stroke::ByLayer);
                    if crate::theme::checkbox(ui, &mut by_layer, "Layer")
                        .on_hover_text("Use the layer's colour")
                        .changed()
                    {
                        out.stroke = Some(if by_layer {
                            Stroke::ByLayer
                        } else {
                            Stroke::Colour(layer_colour)
                        });
                    }
                    let mut c = match s.stroke {
                        Some(Stroke::Colour(c)) => c,
                        _ => layer_colour,
                    };
                    if crate::theme::named(crate::theme::swatch(ui, &mut c), "Stroke colour").changed() {
                        out.stroke = Some(Stroke::Colour(c));
                    }
                    mixed(ui, s.stroke.is_none());
                });
                ui.end_row();

                ui.label("Width");
                // #625: a brush has its own Size; Width does nothing to it.
                if !set_by_the_brush(ui, &s, "Size, under Brush, sets how wide the line is") {
                    ui.horizontal(|ui| {
                        let mut w = s.width.unwrap_or(locus_doc::style::DEFAULT_WIDTH);
                        let r = ui.add(
                            DragValue::new(&mut w).update_while_editing(false)
                                .range(0.001..=1000.0)
                                .speed(0.01)
                                .length(crate::theme::units(ui)),
                        );
                        if crate::theme::named(r, "Width").changed() {
                            out.width = Some(w);
                        }
                        mixed(ui, s.width.is_none());
                    });
                    ui.end_row();
                }

                ui.label("Pen");
                ui.horizontal(|ui| {
                    let mut p = s.pen.unwrap_or(1);
                    let r = ui
                        .add(DragValue::new(&mut p).update_while_editing(false).range(1..=MAX_PEN))
                        .on_hover_text("Plotter pen number");
                    if crate::theme::named(r, "Pen").changed()
                    {
                        out.pen = Some(p);
                    }
                    mixed(ui, s.pen.is_none());
                });
                ui.end_row();
            }

            profile_row(ui, &s, &mut out, &mixed);
            caps_joins(ui, &s, &mut out, &mixed);
            dashes_row(ui, &s, &mut out, &mixed, lib);
            strokes_row(ui, &s, &mut out, &mixed, lib, scaled);

            ui.label("Opacity");
            ui.horizontal(|ui| {
                let mut o = s.opacity.unwrap_or(1.0) * 100.0;
                let r = ui.add(DragValue::new(&mut o).update_while_editing(false).range(0.0..=100.0).suffix(" %"));
                if crate::theme::named(r, "Opacity").changed()
                {
                    out.opacity = Some((o / 100.0).clamp(0.0, 1.0));
                }
                mixed(ui, s.opacity.is_none());
            });
            ui.end_row();
        });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;

    /// #623: a colour from a scheme fills a closed shape that is selected
    /// whole, or with Shift colours its outline, each one undo step.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_scheme_colour_fills_or_strokes_the_selection_in_one_step() {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [locus_geom::Vec2::ZERO, locus_geom::Vec2::new(20.0, 10.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        let key = c.regions()[0].key.clone();
        let edges: Vec<EntityId> = c.regions()[0]
            .outer
            .edges
            .iter()
            .map(|e| EntityId::new(e.source))
            .collect();
        let rgb = [183, 65, 14];
        let select = |c: &mut AppState, ids: &[EntityId]| {
            c.selection.items.clear();
            c.selection.regions.selected.clear();
            c.selection.items.set_all(ids.iter().copied());
        };
        let filled = |c: &AppState| {
            c.resolved_fill(&key)
                .and_then(|f| f.painted().is_some().then(|| f.fill.colour()).flatten())
        };

        // Part of the outline is not the shape: nothing is filled.
        select(&mut c, &edges[..1]);
        c.apply_scheme_colour(rgb, false);
        assert_eq!(filled(&c), None);
        assert!(c.doc.notice.take().is_some(), "it says why");

        select(&mut c, &edges);
        c.apply_scheme_colour(rgb, false);
        assert_eq!(filled(&c), Some(rgb));
        c.undo();
        assert_eq!(filled(&c), None, "one undo takes the fill off");

        // A selected region too.
        select(&mut c, &[]);
        c.selection.regions.selected.insert(key.clone());
        c.apply_scheme_colour(rgb, false);
        assert_eq!(filled(&c), Some(rgb));
        c.undo();

        select(&mut c, &edges);
        c.apply_scheme_colour(rgb, true);
        let strokes = |c: &AppState| -> Vec<locus_doc::Stroke> {
            edges
                .iter()
                .map(|id| c.document().entity(*id).unwrap().style.stroke)
                .collect()
        };
        assert_eq!(
            strokes(&c),
            vec![locus_doc::Stroke::Colour(rgb); edges.len()]
        );
        assert_eq!(filled(&c), None, "the outline only");
        c.undo();
        assert_eq!(strokes(&c), vec![locus_doc::Stroke::ByLayer; edges.len()]);

        // With nothing selected, it is what new lines get.
        select(&mut c, &[]);
        c.apply_scheme_colour(rgb, true);
        assert_eq!(c.doc.current_style.stroke, locus_doc::Stroke::Colour(rgb));
    }

    /// #889: the line beside Fill, for each layer operation.
    #[test]
    fn the_screen_only_note_is_right_for_each_layer_operation() {
        use locus_doc::OperationKind;
        for kind in OperationKind::ALL {
            let op = kind.default_operation();
            for hatched in [false, true] {
                let note = screen_only_note(&op, hatched);
                if matches!(kind, OperationKind::Draw | OperationKind::Reference) {
                    assert_eq!(note, None);
                    continue;
                }
                let Some(note) = note else {
                    panic!("no note for {}", kind.name());
                };
                assert!(note.contains("isn't exported"), "{note}");
                assert!(note.contains(kind.name()), "{note}");
                assert!(note.contains("change the layer to Draw"), "{note}");
                assert_eq!(
                    note.contains("engraved as lines"),
                    hatched && kind == OperationKind::Engrave,
                    "{note}"
                );
            }
        }
    }

    /// #451, #388: a region's fill goes off and on keeping its colour; one
    /// that never had a colour gets the fallback; a colour picked after a
    /// switch is the colour; opacity alone makes a fill entry.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn region_fill_edits_keep_each_colour() {
        let red = Some(RegionFill {
            fill: Fill::Colour([200, 0, 0]),
            opacity: 0.5,
            gradient: None,
            halftone: None,
        });
        let off = FillPatch {
            on: Some(false),
            ..FillPatch::default()
        };
        let on = FillPatch {
            on: Some(true),
            ..FillPatch::default()
        };
        let hidden = off.apply(red.clone(), [9, 9, 9]);
        assert_eq!(hidden.clone().unwrap().fill, Fill::Off([200, 0, 0]));
        assert_eq!(on.apply(hidden, [9, 9, 9]), red);
        assert_eq!(
            on.apply(None, [9, 9, 9]).unwrap().fill,
            Fill::Colour([9, 9, 9])
        );
        let mut p = on;
        p.merge(FillPatch {
            colour: Some([0, 0, 255]),
            ..FillPatch::default()
        });
        assert_eq!(
            p.apply(None, [9, 9, 9]).unwrap().fill,
            Fill::Colour([0, 0, 255])
        );
        let faint = FillPatch {
            opacity: Some(0.3),
            ..FillPatch::default()
        };
        assert_eq!(
            faint.apply(None, [9, 9, 9]),
            Some(RegionFill {
                fill: Fill::None,
                opacity: 0.3,
                gradient: None,
                halftone: None,
            })
        );
        assert_eq!(off.apply(None, [9, 9, 9]), None);
    }
    use locus_geom::Vec2;

    fn line(c: &mut AppState, y: f64, style: Style) -> EntityId {
        let layer = c.active_layer();
        let pt = |c: &mut AppState, x: f64| {
            c.apply_reporting(&Command::AddEntity {
                layer,
                construction: false,
                geom: Geom::Point {
                    pos: Vec2::new(x, y),
                },
                style: Style::default(),
            });
            last(c)
        };
        let (a, b) = (pt(c, 0.0), pt(c, 10.0));
        c.apply_reporting(&Command::AddEntity {
            layer,
            construction: false,
            geom: Geom::Line { start: a, end: b },
            style,
        });
        last(c)
    }

    /// #721: a scaling stroke preset on lines of different widths fits each
    /// line, and is still one undo step.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_scaling_stroke_preset_fits_each_line() {
        let mut c = AppState::default();
        let wide = |w: f64| Style {
            width: w,
            ..Style::default()
        };
        let ids = [line(&mut c, 0.0, wide(0.5)), line(&mut c, 20.0, wide(2.0))];
        let preset = LibStrokes {
            uid: 1,
            name: "Rails".to_owned(),
            strokes: vec![locus_stroke::StrokeLayer {
                offset: 3.0,
                width: 0.5,
                ..locus_stroke::StrokeLayer::default()
            }],
            scale: true,
            line_width: Some(0.5),
        };
        c.apply_scaled_strokes(&ids, &preset);
        let extra = |c: &AppState, id| c.document().entity(id).unwrap().style.line.extra.clone();
        assert_eq!(extra(&c, ids[0]), preset.strokes);
        let big = extra(&c, ids[1]);
        assert!((big[0].offset - 12.0).abs() < 1e-12);
        assert!((big[0].width - 2.0).abs() < 1e-12);
        c.undo();
        assert!(extra(&c, ids[0]).is_empty());
        assert!(extra(&c, ids[1]).is_empty());
    }

    fn last(c: &AppState) -> EntityId {
        c.document()
            .entities()
            .iter()
            .map(|(i, _)| i)
            .last()
            .unwrap_or(EntityId::new(0))
    }

    #[test]
    fn shared_fields_are_none_where_objects_differ() {
        let red = Style {
            stroke: Stroke::Colour([255, 0, 0]),
            ..Style::default()
        };
        let s = Shared::of(&[red, Style::default()]);
        assert_eq!(s.stroke, None);
        assert_eq!(s.width, Some(0.4));
        let s = s.with(&StylePatch {
            stroke: Some(Stroke::ByLayer),
            ..StylePatch::default()
        });
        assert_eq!(s.stroke, Some(Stroke::ByLayer));
    }

    /// New geometry takes the current style (design §6.2, §9 #5).
    #[test]
    fn drawn_geometry_takes_the_current_style() {
        let mut c = AppState::default();
        let st = Style {
            width: 1.2,
            pen: 3,
            ..Style::default()
        };
        c.doc.current_style = st.clone();
        c.set_tool(crate::tools::Tool::Line);
        for x in [0.0, 20.0] {
            c.tool_event(
                crate::tool::ToolEvent::Click(crate::tools::Pick::free(Vec2::new(x, 300.0))),
                None,
                crate::settings::Units::Mm,
            );
        }
        let line = c
            .document()
            .entities()
            .iter()
            .filter(|(_, e)| matches!(e.geom, Geom::Line { .. }))
            .last()
            .map(|(_, e)| e.style.clone());
        assert_eq!(line, Some(st));
    }

    /// #502: an object on a Cut layer offers its layer's Stroke styles in
    /// the Style section; on a Draw layer it doesn't.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn stroke_styles_are_offered_for_machine_layer_objects() {
        let mut c = AppState::default();
        let id = line(&mut c, 0.0, Style::default());
        let doc = c.document();
        assert!(machine_layer(doc, &[id]).is_none(), "Draw layer");
        let layer = doc.entity(id).unwrap().layer;
        c.apply_reporting(&Command::SetLayerProps {
            id: layer,
            props: locus_doc::LayerProps {
                operation: Some(locus_doc::Operation::Cut(Default::default())),
                ..locus_doc::LayerProps::default()
            },
        });
        assert_eq!(
            machine_layer(c.document(), &[id]),
            Some((layer, StrokeStyles::Centreline))
        );
    }

    /// The eyedropper copies a style to the selection as one undo step, or
    /// to the current style with nothing selected.
    #[test]
    fn the_eyedropper_copies_a_style() {
        let mut c = AppState::default();
        let red = Style {
            stroke: Stroke::Colour([255, 0, 0]),
            width: 0.9,
            ..Style::default()
        };
        let src = line(&mut c, 0.0, red.clone());
        let a = line(&mut c, 5.0, Style::default());
        let b = line(&mut c, 10.0, Style::default());
        c.selection.items.set_all([a, b]);
        c.tools.eyedropper = true;
        c.eyedrop(src);
        assert!(!c.tools.eyedropper);
        for id in [a, b] {
            assert_eq!(
                c.document().entity(id).map(|e| e.style.clone()),
                Some(red.clone())
            );
        }
        c.undo();
        for id in [a, b] {
            assert_eq!(
                c.document().entity(id).map(|e| e.style.clone()),
                Some(Style::default()),
                "one undo restores both"
            );
        }
        c.selection.items.clear();
        c.eyedrop(src);
        assert_eq!(c.doc.current_style, red);
    }

    /// A closed rectangle of four lines sharing corner points.
    fn rect(c: &mut AppState, style: &Style) -> [EntityId; 4] {
        let layer = c.active_layer();
        let pt = |c: &mut AppState, x: f64, y: f64| {
            c.apply_reporting(&Command::AddEntity {
                layer,
                construction: false,
                geom: Geom::Point {
                    pos: Vec2::new(x, y),
                },
                style: Style::default(),
            });
            last(c)
        };
        let p = [
            pt(c, 0.0, 100.0),
            pt(c, 20.0, 100.0),
            pt(c, 20.0, 120.0),
            pt(c, 0.0, 120.0),
        ];
        let side = |c: &mut AppState, i: usize| {
            c.apply_reporting(&Command::AddEntity {
                layer,
                construction: false,
                geom: Geom::Line {
                    start: p[i],
                    end: p[(i + 1) % 4],
                },
                style: style.clone(),
            });
            last(c)
        };
        [side(c, 0), side(c, 1), side(c, 2), side(c, 3)]
    }

    fn bulge(alone: bool) -> WidthProfile {
        WidthProfile {
            alone,
            ..ProfilePreset::TaperBoth.profile(1)
        }
    }

    fn profile_patch(p: WidthProfile) -> StylePatch {
        StylePatch {
            profile: Some(Some(p)),
            ..StylePatch::default()
        }
    }

    fn profile_of(c: &AppState, id: EntityId) -> Option<WidthProfile> {
        c.document()
            .entity(id)
            .and_then(|e| e.style.line.profile.clone())
    }

    /// #527: a profile set on one side of a connected outline reaches the
    /// whole chain, in one undo step.
    #[test]
    fn a_profile_on_one_side_reaches_the_whole_chain() {
        let mut c = AppState::default();
        let sides = rect(&mut c, &Style::default());
        c.apply_style_patch(&[sides[0]], profile_patch(bulge(false)));
        for id in sides {
            assert_eq!(profile_of(&c, id), Some(bulge(false)));
        }
        c.undo();
        for id in sides {
            assert_eq!(profile_of(&c, id), None, "one undo step");
        }
    }

    /// #527: This curve (alone) changes only the selected side.
    #[test]
    fn this_curve_changes_only_the_selected_side() {
        let mut c = AppState::default();
        let sides = rect(&mut c, &Style::default());
        c.apply_style_patch(&[sides[1]], profile_patch(bulge(true)));
        assert_eq!(profile_of(&c, sides[1]), Some(bulge(true)));
        for id in [sides[0], sides[2], sides[3]] {
            assert_eq!(profile_of(&c, id), None);
        }
    }

    /// Unconnected curves: every selected curve gets the profile, and
    /// nothing else does.
    #[test]
    fn a_profile_applies_to_every_selected_curve() {
        let mut c = AppState::default();
        let a = line(&mut c, 0.0, Style::default());
        let b = line(&mut c, 5.0, Style::default());
        let other = line(&mut c, 10.0, Style::default());
        c.apply_style_patch(&[a, b], profile_patch(bulge(false)));
        assert_eq!(profile_of(&c, a), Some(bulge(false)));
        assert_eq!(profile_of(&c, b), Some(bulge(false)));
        assert_eq!(profile_of(&c, other), None);
    }

    /// Setting Uniform on one side clears the chain's profile too.
    #[test]
    fn uniform_reaches_the_whole_chain() {
        let mut c = AppState::default();
        let sides = rect(&mut c, &Style::default());
        c.apply_style_patch(&sides, profile_patch(bulge(false)));
        c.apply_style_patch(
            &[sides[2]],
            StylePatch {
                profile: Some(None),
                ..StylePatch::default()
            },
        );
        for id in sides {
            assert_eq!(profile_of(&c, id), None);
        }
    }

    /// #737: typing in the Width field applies on Enter, not per keystroke,
    /// so Esc can put the old value back.
    // egui's `debug` style exists in debug builds only.
    #[cfg(debug_assertions)]
    #[test]
    fn esc_in_the_width_field_keeps_the_old_width() {
        use egui::{Event, Key, Modifiers, PointerButton};
        let key = |k| Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        for (end, want) in [(Key::Escape, None), (Key::Enter, Some(7.0))] {
            let ctx = egui::Context::default();
            // Records each widget's label, to find the field by it.
            ctx.all_styles_mut(|s| s.debug.show_interactive_widgets = true);
            let shared = Shared {
                width: Some(0.4),
                ..Shared::default()
            };
            let mut lib = Library::default();
            let applied = std::cell::Cell::new(None);
            let mut frame = |events: Vec<Event>| {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(500.0, 400.0),
                    )),
                    events,
                    ..Default::default()
                };
                let _ = ctx
                    .run_ui(input, |ui| {
                        let patch = fields(ui, shared.clone(), [0, 0, 0], &mut lib, &mut None);
                        applied.set(applied.get().or(patch.width));
                    })
                    .cleared();
            };
            frame(Vec::new());
            frame(Vec::new());
            // The field is the draggable, focusable widget on the label's row.
            let at = ctx.viewport(|v| {
                let all = || v.prev_pass.widgets.layers().flat_map(|(_, w)| w.iter());
                let label = all()
                    .find(|w| {
                        v.prev_pass
                            .widgets
                            .info(w.id)
                            .is_some_and(|i| i.label.as_deref() == Some("Width"))
                    })?
                    .interact_rect;
                all()
                    .find(|w| {
                        w.sense.is_focusable()
                            && w.interact_rect.min.x > label.max.x
                            && (w.interact_rect.center().y - label.center().y).abs() < 10.0
                    })
                    .map(|w| w.interact_rect.center())
            });
            let Some(at) = at else {
                panic!("no Width field");
            };
            let button = |pressed| Event::PointerButton {
                pos: at,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            frame(vec![Event::PointerMoved(at)]);
            frame(vec![button(true)]);
            frame(vec![button(false)]);
            frame(Vec::new());
            assert!(ctx.memory(|m| m.focused()).is_some(), "a click opens it");
            frame(vec![Event::Text("7".into())]);
            frame(Vec::new());
            assert_eq!(applied.get(), None, "typing applies nothing yet");
            frame(vec![key(end)]);
            frame(Vec::new());
            frame(Vec::new());
            assert_eq!(applied.get(), want, "{end:?}");
        }
    }

    /// #561: every width shape is a button in sight: clicking along the row
    /// reaches each preset, and with a brush set the row says why it's off.
    #[test]
    fn every_width_shape_is_a_button() {
        let shared = |brush| Shared {
            profile: Some(None),
            brush: Some(brush),
            ..Shared::default()
        };
        let run = |s: &Shared, click: Option<egui::Pos2>, ctx: &egui::Context| {
            let mut out = StylePatch::default();
            let mut frame = |events| {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(500.0, 200.0),
                    )),
                    events,
                    ..Default::default()
                };
                let mut patch = StylePatch::default();
                let _ = ctx
                    .run_ui(input, |ui| {
                        egui::Grid::new("g").show(ui, |ui| {
                            profile_row(ui, s, &mut patch, &|_, _| {});
                        });
                    })
                    .cleared();
                if patch.profile.is_some() {
                    out = patch;
                }
            };
            frame(Vec::new());
            if let Some(pos) = click {
                let button = |pressed| egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                frame(vec![egui::Event::PointerMoved(pos)]);
                frame(vec![button(true)]);
                frame(vec![button(false)]);
            }
            out
        };
        let ctx = egui::Context::default();
        let mut found = Vec::new();
        for y in [10.0, 34.0] {
            for i in 0..100 {
                #[allow(clippy::cast_precision_loss)]
                let at = egui::pos2(i as f32 * 5.0, y);
                if let Some(Some(p)) = run(&shared(None), Some(at), &ctx).profile
                    && let Some(p) = p.preset()
                    && !found.contains(&p)
                {
                    found.push(p);
                }
            }
        }
        for p in ProfilePreset::ALL {
            if p != ProfilePreset::Uniform {
                assert!(found.contains(&p), "{p:?} not in {found:?}");
            }
        }
        let brushed = shared(Some(locus_doc::BrushUse::new(3)));
        for i in 0..50 {
            #[allow(clippy::cast_precision_loss)]
            let at = egui::pos2(i as f32 * 10.0, 12.0);
            assert!(run(&brushed, Some(at), &ctx).profile.is_none());
        }
    }

    fn cap_of(c: &AppState, id: EntityId) -> Cap {
        c.document()
            .entity(id)
            .map_or(Cap::Round, |e| e.style.line.cap)
    }

    fn butt() -> StylePatch {
        StylePatch {
            cap: Some(Cap::Butt),
            ..StylePatch::default()
        }
    }

    /// #619: a cap set on one side of a connected outline reaches the whole
    /// path in one undo step, so it stays one even stroke.
    #[test]
    fn a_cap_on_one_side_reaches_the_whole_path() {
        let mut c = AppState::default();
        let sides = rect(&mut c, &Style::default());
        let before = c.document().strokes().len();
        c.apply_style_patch(&[sides[0]], butt());
        for id in sides {
            assert_eq!(cap_of(&c, id), Cap::Butt);
        }
        assert_eq!(c.document().strokes().len(), before, "still one stroke");
        c.undo();
        for id in sides {
            assert_eq!(cap_of(&c, id), Cap::Round, "one undo step");
        }
    }

    /// #698: Show outline off on one side hides the whole shape's outline
    /// in one undo step, so its fill shows alone; the canvas paints no stroke
    /// for it and draws its sketch lines as a guide.
    #[test]
    fn hiding_one_side_hides_the_whole_outline() {
        let mut c = AppState::default();
        let sides = rect(&mut c, &Style::default());
        let hidden = |c: &AppState, id: EntityId| {
            c.document().entity(id).is_some_and(|e| e.style.stroke_off)
        };
        let stroked = |c: &AppState| {
            let mut mesh = crate::views::canvas::StrokeMesh::default();
            mesh.refresh(1, c.document(), &c.doc.scene);
            mesh.parts(false, f64::INFINITY)
                .map(|(t, _)| t.len())
                .sum::<usize>()
        };
        let before = stroked(&c);
        c.apply_style_patch(
            &[sides[0]],
            StylePatch {
                stroke_on: Some(false),
                ..StylePatch::default()
            },
        );
        for id in sides {
            assert!(hidden(&c, id));
            assert!(c.doc.scene.unstroked.contains(&id));
        }
        let after = stroked(&c);
        assert!(
            after < before,
            "the rectangle's stroke is gone: {after} of {before}"
        );
        c.undo();
        for id in sides {
            assert!(!hidden(&c, id), "one undo step");
        }
        assert!(c.doc.scene.unstroked.is_empty());
        assert_eq!(stroked(&c), before);
    }

    /// #619: This curve keeps the edit on the selected side.
    #[test]
    fn this_curve_keeps_a_cap_on_one_side() {
        let mut c = AppState::default();
        let sides = rect(&mut c, &Style::default());
        c.view.path_alone = true;
        c.apply_style_patch(&[sides[0]], butt());
        assert_eq!(cap_of(&c, sides[0]), Cap::Butt);
        assert_eq!(cap_of(&c, sides[1]), Cap::Round);
    }

    /// #619: a path already split by style becomes one stroke with Use one
    /// style for this path, in one undo step.
    #[test]
    fn one_style_for_a_split_path() {
        let mut c = AppState::default();
        let sides = rect(&mut c, &Style::default());
        let one = c.document().strokes().len();
        c.view.path_alone = true;
        c.apply_style_patch(&[sides[2]], butt());
        assert!(c.document().strokes().len() > one, "split");
        c.one_style_for_path(&[sides[0]]);
        assert_eq!(c.document().strokes().len(), one);
        for id in sides {
            assert_eq!(cap_of(&c, id), Cap::Round, "the selected side's style");
        }
        c.undo();
        assert_eq!(cap_of(&c, sides[2]), Cap::Butt, "one undo step");
    }

    /// #633: the Inspector works out a selection's paths once, not every
    /// frame, and again only when the drawing or the selection changes; the
    /// answers are those of `path_of`.
    #[test]
    fn a_big_selection_walks_the_paths_once() {
        let mut c = AppState::default();
        let sides = rect(&mut c, &Style::default());
        let all: Vec<EntityId> = c
            .document()
            .entities()
            .iter()
            .filter(|(_, e)| !matches!(e.geom, Geom::Point { .. }))
            .map(|(i, _)| i)
            .collect();
        for _ in 0..10 {
            c.path_facts(&all);
        }
        assert_eq!(c.view.path_facts.as_ref().map(|f| f.walks), Some(1));
        // A smaller selection is another question.
        let (reaches, ..) = c.path_facts(&sides[..1]);
        assert_eq!(c.view.path_facts.as_ref().map(|f| f.walks), Some(2));
        assert!(reaches, "one side runs on into the others");
        assert!(!c.path_facts(&all).0, "all of it: nothing more to reach");
        // The drawing changed: worked out again.
        c.doc.scene_stamp += 1;
        c.path_facts(&all);
        assert_eq!(c.view.path_facts.as_ref().map(|f| f.walks), Some(4));
        // The same as asking each curve.
        let paths = Paths::new(c.document());
        for id in &all {
            assert_eq!(paths.of(*id), c.document().path_of(*id).as_slice());
        }
    }

    /// #619: a width or a This curve profile splits a path too. One style
    /// takes them along, and leaves colour, opacity and Show outline.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn one_style_takes_the_width_and_a_profile_along() {
        let mut c = AppState::default();
        let sides = rect(&mut c, &Style::default());
        let one = c.document().strokes().len();
        assert!(!path_split(c.document(), &sides));
        let set = |c: &mut AppState, ids: Vec<EntityId>, patch| {
            assert!(c.apply_reporting(&Command::SetStyle {
                entities: ids,
                patch
            }));
        };
        let mut profile = locus_stroke::ProfilePreset::TaperEnd.profile(0);
        profile.alone = true;
        set(
            &mut c,
            vec![sides[0]],
            StylePatch {
                width: Some(3.0),
                profile: Some(Some(profile)),
                ..StylePatch::default()
            },
        );
        set(
            &mut c,
            vec![sides[2]],
            StylePatch {
                stroke_on: Some(false),
                ..StylePatch::default()
            },
        );
        assert!(path_split(c.document(), &[sides[1]]));
        c.one_style_for_path(&[sides[0]]);
        assert!(!path_split(c.document(), &[sides[1]]));
        for id in &sides {
            let s = &c.document().entity(*id).unwrap().style;
            assert_eq!(s.width, 3.0);
            assert!(s.line.varying().is_some_and(|p| !p.alone));
            assert_eq!(s.stroke_off, *id == sides[2], "Show outline stays");
        }
        let show = StylePatch {
            stroke_on: Some(true),
            ..StylePatch::default()
        };
        set(&mut c, sides.to_vec(), show);
        assert_eq!(c.document().strokes().len(), one);
    }

    /// The Inspector at its default width: no line of it runs off the edge
    /// (the "This curve" button did, and widened the text under it).
    #[test]
    fn the_inspector_fits_its_width() {
        let mut c = AppState::default();
        let faded = Style {
            opacity: 0.4,
            ..Style::default()
        };
        let sides = rect(&mut c, &faded);
        c.view.path_alone = true;
        c.apply_style_patch(&[sides[2]], butt());
        c.select_entities(&[sides[0]]);
        let mut settings = crate::settings::Settings::default();
        let ctx = egui::Context::default();
        let width = 300.0;
        let mut frame = || {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(width, 2400.0),
                )),
                ..egui::RawInput::default()
            };
            ctx.run_ui(input, |ui| c.properties_ui(ui, &mut settings))
                .cleared()
        };
        let _ = frame();
        let over: Vec<String> = frame()
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.visual_bounding_rect().right() > width => {
                    Some(t.galley.text().to_owned())
                }
                _ => None,
            })
            .collect();
        assert!(over.is_empty(), "{over:?}");
    }

    /// #619: the Inspector says what the overlaps do, and its Merge overlaps
    /// box changes it for the document, in one undo step. With nothing
    /// selected the box is in the Document section.
    #[test]
    #[allow(clippy::unwrap_used, clippy::cast_possible_truncation)]
    fn merge_overlaps_is_in_the_inspector() {
        use egui::{Event, PointerButton, RawInput, pos2, vec2};
        let mut c = AppState::default();
        let faded = Style {
            opacity: 0.4,
            ..Style::default()
        };
        let sides = rect(&mut c, &faded);
        c.view.path_alone = true;
        c.apply_style_patch(&[sides[2]], butt());
        let mut settings = crate::settings::Settings::default();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut t = 0.0;
        let mut frame = |c: &mut AppState, events: Vec<Event>| {
            t += 0.05;
            let input = RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    pos2(0.0, 0.0),
                    vec2(400.0, 2400.0),
                )),
                time: Some(t),
                events,
                ..RawInput::default()
            };
            let out = ctx
                .run_ui(input, |ui| c.properties_ui(ui, &mut settings))
                .cleared();
            out.platform_output.accesskit_update.unwrap().nodes
        };
        for ids in [vec![sides[0]], Vec::new()] {
            c.select_entities(&ids);
            for keeps in [false, true] {
                assert_eq!(c.document().keeps_overlaps(), keeps);
                let _ = frame(&mut c, Vec::new());
                let nodes = frame(&mut c, Vec::new());
                let says = |t: &str| {
                    nodes.iter().any(|(_, n)| {
                        n.label().is_some_and(|l| l.contains(t))
                            || n.value().is_some_and(|l| l.contains(t))
                    })
                };
                assert_eq!(says("it darkens where they meet"), keeps && !ids.is_empty());
                assert_eq!(says("are merged"), !keeps && !ids.is_empty());
                let boxes: Vec<_> = nodes
                    .iter()
                    .filter(|(_, n)| n.label().is_some_and(|l| l == "Merge overlaps"))
                    .filter_map(|(_, n)| n.bounds())
                    .collect();
                assert_eq!(boxes.len(), 1);
                let b = boxes[0];
                let at = pos2(b.x0.midpoint(b.x1) as f32, b.y0.midpoint(b.y1) as f32);
                let btn = |pressed| Event::PointerButton {
                    pos: at,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                let _ = frame(&mut c, vec![Event::PointerMoved(at)]);
                let _ = frame(&mut c, vec![btn(true)]);
                let _ = frame(&mut c, vec![btn(false)]);
                assert_eq!(c.document().keeps_overlaps(), !keeps, "clicked");
            }
        }
        assert_eq!(c.undo_label(), Some("Merge stroke overlaps"));
        c.undo();
        assert!(c.document().keeps_overlaps(), "one undo step");
    }

    /// #619: the Inspector offers Use one style for this path on a split
    /// path, and the button makes it one stroke.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn the_inspector_button_makes_a_split_path_one_style() {
        use egui::{Event, PointerButton, RawInput, pos2, vec2};
        let mut c = AppState::default();
        let sides = rect(&mut c, &Style::default());
        c.view.path_alone = true;
        c.apply_style_patch(&[sides[2]], butt());
        c.select_entities(&[sides[0]]);
        let mut settings = crate::settings::Settings::default();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut t = 0.0;
        let mut frame = |c: &mut AppState, events: Vec<Event>| {
            t += 0.05;
            let input = RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    pos2(0.0, 0.0),
                    vec2(400.0, 2400.0),
                )),
                time: Some(t),
                events,
                ..RawInput::default()
            };
            ctx.run_ui(input, |ui| c.properties_ui(ui, &mut settings))
                .cleared()
        };
        let _ = frame(&mut c, Vec::new());
        let out = frame(&mut c, Vec::new());
        let tree = out.platform_output.accesskit_update.unwrap();
        let at = tree
            .nodes
            .iter()
            .find(|(_, n)| {
                n.label()
                    .is_some_and(|l| l == "Use one style for this path")
            })
            .and_then(|(_, n)| n.bounds())
            .map(|b| pos2(b.x0.midpoint(b.x1) as f32, b.y0.midpoint(b.y1) as f32))
            .unwrap();
        let btn = |pressed| Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let _ = frame(&mut c, vec![Event::PointerMoved(at)]);
        let _ = frame(&mut c, vec![btn(true)]);
        let _ = frame(&mut c, vec![btn(false)]);
        assert_eq!(cap_of(&c, sides[2]), Cap::Round);
    }

    /// #602: a boolean's result has its own outline style, edited in the
    /// Inspector's Outline section when its region is selected; an edit is
    /// one undo step, and the canvas strokes the result with it.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_result_outline_style_is_edited_in_the_inspector() {
        use crate::settings::{Settings, Units};
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        use locus_region::BoolOp;
        let mut c = AppState::default();
        c.load(Document::new());
        c.set_tool(Tool::RectCorner);
        // The third rectangle is the plain region: the part of the second
        // that the first doesn't cover is hidden by the subtract (#1054).
        for p in [
            (0.0, 0.0),
            (40.0, 30.0),
            (20.0, 10.0),
            (60.0, 50.0),
            (80.0, 0.0),
            (100.0, 20.0),
        ] {
            let p = Vec2::new(p.0, p.1);
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        let a = c.region_at(Vec2::new(5.0, 5.0)).unwrap();
        let b = c.region_at(Vec2::new(30.0, 20.0)).unwrap();
        c.selection.regions.selected.insert(a.clone());
        c.start_combine(BoolOp::Subtract);
        c.combine_click(Some(b));
        c.finish_combine();
        let id = *c.document().booleans().keys().next().unwrap();
        let width = |c: &AppState| {
            c.document()
                .boolean(id)
                .unwrap()
                .result
                .as_ref()
                .unwrap()
                .style
                .width
        };
        let result = c.region_at(Vec2::new(5.0, 5.0)).unwrap();
        assert_eq!(result.bounds, [id.get()]);
        // The Inspector shows an Outline section for it, and not for a
        // plain region.
        let shows = |c: &mut AppState| {
            let ctx = egui::Context::default();
            let mut settings = Settings::default();
            let out = ctx
                .run_ui(egui::RawInput::default(), |ui| {
                    c.properties_ui(ui, &mut settings);
                })
                .cleared();
            out.shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == "OUTLINE"))
        };
        c.selection.regions.selected.clear();
        c.selection.regions.selected.insert(result.clone());
        assert!(shows(&mut c));
        c.selection.regions.selected.clear();
        c.selection
            .regions
            .selected
            .insert(c.region_at(Vec2::new(90.0, 10.0)).unwrap());
        assert!(!shows(&mut c));
        // An edit: one step, on the result only.
        let before = width(&c);
        c.apply_result_style(
            &[id],
            StylePatch {
                width: Some(1.5),
                ..StylePatch::default()
            },
        );
        assert_eq!(width(&c), 1.5);
        assert_eq!(c.doc.scene.results[0].style.width, 1.5);
        c.undo();
        assert_eq!(width(&c), before);
        // Show outline off (#698): the canvas strokes it no more.
        let stroked = |c: &AppState| {
            let mut m = crate::views::canvas::StrokeMesh::default();
            m.refresh(1, c.document(), &c.doc.scene);
            m.parts(false, f64::INFINITY)
                .map(|(t, _)| t.len())
                .sum::<usize>()
        };
        let shown = stroked(&c);
        c.apply_result_style(
            &[id],
            StylePatch {
                stroke_on: Some(false),
                ..StylePatch::default()
            },
        );
        assert!(stroked(&c) < shown);
    }

    /// A (0,0)–(40,30) and B (20,10)–(60,20) as one Union: B's left side
    /// is inside it. Also a loose line. Returns the boolean, A's left side,
    /// B's left side and the loose line.
    #[allow(clippy::unwrap_used)]
    fn joined_squares() -> (AppState, locus_doc::BooleanId, [EntityId; 3]) {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        let mut c = AppState::default();
        c.load(Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [(0.0, 0.0), (40.0, 30.0), (20.0, 10.0), (60.0, 20.0)] {
            let p = Vec2::new(p.0, p.1);
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Line);
        for p in [(80.0, 0.0), (80.0, 30.0)] {
            let p = Vec2::new(p.0, p.1);
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        let a = c.region_at(Vec2::new(5.0, 5.0)).unwrap();
        let b = c.region_at(Vec2::new(50.0, 15.0)).unwrap();
        c.selection.regions.selected.insert(a);
        c.start_combine(locus_region::BoolOp::Union);
        c.combine_click(Some(b));
        c.finish_combine();
        c.selection.regions.selected.clear();
        let id = *c.document().booleans().keys().next().unwrap();
        let upright = |x: f64| {
            let doc = c.document();
            let at = |p| {
                doc.entity(p).and_then(|e| match e.geom {
                    Geom::Point { pos } => Some(pos),
                    _ => None,
                })
            };
            doc.entities()
                .iter()
                .find(|(_, e)| {
                    matches!(e.geom, Geom::Line { start, end }
                        if [start, end].iter().all(|&p| at(p).is_some_and(|q| (q.x - x).abs() < 1e-9)))
                })
                .map(|(id, _)| id)
                .unwrap()
        };
        let lines = [upright(0.0), upright(20.0), upright(80.0)];
        (c, id, lines)
    }

    fn outputs(c: &AppState) -> (Vec<u8>, Vec<u8>, String, String) {
        let lb = locus_export::profile::find("lightburn", &[]);
        (
            locus_export::to_svg(c.document()),
            locus_export::to_dxf(c.document()),
            // What Machine preview runs.
            format!(
                "{:?}",
                locus_export::prepare_for(c.document(), false, lb.as_ref())
                    .model
                    .layers
                    .iter()
                    .map(|l| &l.paths)
                    .collect::<Vec<_>>()
            ),
            // What the canvas strokes.
            format!(
                "{:?}",
                c.doc
                    .scene
                    .results
                    .iter()
                    .map(|r| &r.style)
                    .collect::<Vec<_>>()
            ),
        )
    }

    /// #878: with Keep sources off, a line that forms a joined shape's
    /// outline doesn't draw, so its line settings are the joined outline's:
    /// canvas, SVG, DXF and Machine preview change as for the Outline
    /// section, the line itself doesn't, and one undo puts it back.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_line_forming_a_joined_outline_styles_the_outline() {
        let patches = [
            StylePatch {
                stroke_on: Some(false),
                ..StylePatch::default()
            },
            StylePatch {
                stroke: Some(Stroke::Colour([200, 0, 0])),
                ..StylePatch::default()
            },
            StylePatch {
                width: Some(2.0),
                ..StylePatch::default()
            },
            StylePatch {
                pen: Some(3),
                ..StylePatch::default()
            },
        ];
        let (mut c, id, [left, inner, loose]) = joined_squares();
        let styles = |c: &AppState| {
            (
                c.document().entity(left).unwrap().style.clone(),
                c.document().entity(inner).unwrap().style.clone(),
                c.document().entity(loose).unwrap().style.clone(),
                c.document()
                    .boolean(id)
                    .unwrap()
                    .result
                    .as_ref()
                    .unwrap()
                    .style
                    .clone(),
            )
        };
        let pieces = |c: &AppState| {
            (
                c.doc.sketcher.regions().len(),
                c.doc.sketcher.replaced().pieces.list.len(),
            )
        };
        for patch in patches {
            let (before, out_before, divided) = (styles(&c), outputs(&c), pieces(&c));
            c.apply_result_style(&[id], patch.clone());
            let (wanted, out_wanted) = (styles(&c), outputs(&c));
            c.undo();
            // The line forming the outline, with a line inside the shape and
            // a loose one: each its own way.
            c.apply_style_patch(&[left, inner, loose], patch.clone());
            let after = styles(&c);
            assert_eq!(after.0, before.0, "the source line: {patch:?}");
            assert_eq!(after.1, before.1, "the line inside: {patch:?}");
            assert_ne!(after.2, before.2, "the loose line: {patch:?}");
            assert_eq!(after.3, wanted.3, "the joined outline: {patch:?}");
            c.undo();
            assert_eq!(styles(&c), before, "one step: {patch:?}");
            assert_eq!(outputs(&c), out_before, "{patch:?}");
            c.apply_style_patch(&[left], patch.clone());
            assert_eq!(outputs(&c), out_wanted, "{patch:?}");
            assert_eq!(pieces(&c), divided, "still divided: {patch:?}");
            c.undo();
        }
        // Keep sources on: the sources draw, so the line takes the change.
        let mut result = c.document().boolean(id).unwrap().result.clone().unwrap();
        result.keep_sources = true;
        assert!(c.apply_reporting(&Command::SetBooleanResult {
            id,
            result: Some(result),
        }));
        c.rebuild();
        let before = styles(&c);
        c.apply_style_patch(
            &[left],
            StylePatch {
                width: Some(2.0),
                ..StylePatch::default()
            },
        );
        assert_eq!(styles(&c).0.width, 2.0);
        assert_eq!(styles(&c).3, before.3);
    }

    /// #878: the Inspector says whose settings it shows.
    #[test]
    fn the_inspector_names_a_joined_outline_and_a_line_inside() {
        let (mut c, _, [left, inner, loose]) = joined_squares();
        let mut texts = |picked: &[EntityId]| {
            c.selection.items.set_all(picked.iter().copied());
            let ctx = egui::Context::default();
            let mut settings = crate::settings::Settings::default();
            let out = ctx
                .run_ui(egui::RawInput::default(), |ui| {
                    c.properties_ui(ui, &mut settings);
                })
                .cleared();
            out.shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let t = texts(&[left]);
        assert!(t.contains("Joined shape's outline"), "{t}");
        assert!(t.contains("Show outline"), "{t}");
        let t = texts(&[inner]);
        assert!(t.contains("inside a joined shape"), "{t}");
        assert!(!t.contains("Show outline"), "{t}");
        let t = texts(&[loose]);
        assert!(!t.contains("oined shape"), "{t}");
        assert!(t.contains("Show outline"), "{t}");
    }

    /// #517: the dash presets are a grid of pictures; a click gives Solid or
    /// the pattern, and the chosen one is marked.
    #[test]
    fn the_dash_grid_gives_the_clicked_pattern() {
        let ctx = egui::Context::default();
        let size = crate::theme::PRESET_CELL;
        let frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 200.0),
                )),
                events,
                ..egui::RawInput::default()
            };
            let mut got = None;
            let _ = ctx
                .run_ui(input, |ui| got = dash_grid(ui, false, None, &[]))
                .cleared();
            got
        };
        let _ = frame(Vec::new());
        // The second cell, after Solid: the first preset.
        let at = egui::pos2(size.x * 1.5 + 4.0, size.y / 2.0);
        let press = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut got = None;
        for e in [
            vec![egui::Event::PointerMoved(at)],
            vec![press(true)],
            vec![press(false)],
            Vec::new(),
        ] {
            got = got.or(frame(e));
        }
        let want = Dash::new(DASH_PRESETS[0].1, 0.0, DashAlign::Exact).ok();
        assert_eq!(got, Some(want));
    }

    /// #721: a saved preset goes on as an ordinary style edit, so it is one
    /// undo step, and the drawing keeps the dashes themselves.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn applying_a_saved_preset_is_one_undo_step() {
        let mut c = AppState::default();
        let id = line(&mut c, 0.0, Style::default());
        let before = c.document().entity(id).unwrap().style.clone();
        let dash = Dash::new(&[7.0, 1.0], 0.5, DashAlign::Exact).unwrap();
        let mut lib = Library::default();
        super::super::style_presets::add(&mut lib.dashes, &dash_names(), "Stitch", dash).unwrap();
        c.apply_style_patch(
            &[id],
            StylePatch {
                dash: Some(Some(lib.dashes[0].dash)),
                ..StylePatch::default()
            },
        );
        assert_eq!(c.document().entity(id).unwrap().style.line.dash, Some(dash));
        c.undo();
        assert_eq!(c.document().entity(id).unwrap().style, before);
    }
}

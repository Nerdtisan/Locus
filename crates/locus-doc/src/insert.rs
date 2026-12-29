// SPDX-License-Identifier: AGPL-3.0-or-later

//! Another drawing inserted into the open one, as one undo step (#942).
//!
//! Every kind of ID comes from one counter (ADR-0003), so adding the open
//! drawing's `next_id` to every incoming ID renumbers them all without a
//! clash. Each type that holds an ID is taken apart field by field below, so
//! a new field doesn't compile until it is looked at here.
//!
//! The incoming layers go above the existing ones and keep their own order.
//! The machine, bed placement, view, units and the two drawing-wide switches
//! stay the open drawing's.

use std::collections::{BTreeMap, BTreeSet};

use crate::boolean::{Boolean, Picked, PickedArea};
use crate::command::{Applied, Patch, record};
use crate::constraint::Constraint;
use crate::document::{Document, MAX_LAYER_NAME, Parameter};
use crate::entity::{Entity, Geom};
use crate::error::DocError;
use crate::follow::{Follow, Source};
use crate::ids::{BooleanId, BrushId, ConstraintId, EntityId, LayerId, MAX_ID, RecipeId};
use crate::recipe::{Axis, LinearDir, Recipe, RecipeKind};
use crate::{expr, params};
use locus_geom::Vec2;
use locus_region::RegionKey;

/// What changed on the way in, for the one line the user is told.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InsertNotes {
    /// Layers renamed because the name was taken.
    pub renamed_layers: usize,
    /// Parameters renamed because the value differed: old and new name.
    pub renamed_parameters: Vec<(String, String)>,
    /// Brushes renamed because the name was taken by a different one.
    pub renamed_brushes: usize,
    /// Fix constraints that came in: what they pin can't be dragged.
    pub fixed_points: usize,
    /// The other drawing was set up for another machine.
    pub other_machine: bool,
    /// Only one of the two has layers cutting each other.
    pub layers_interact_differs: bool,
    /// Only one of the two keeps stroke overlaps.
    pub keep_overlaps_differs: bool,
}

fn invalid(what: impl Into<String>) -> DocError {
    DocError::Invalid(what.into())
}

/// The incoming drawing's numbers, moved past the open one's.
#[derive(Clone, Copy)]
struct Shift {
    by: u64,
}

impl Shift {
    fn raw(self, id: u64) -> u64 {
        id + self.by
    }
    fn e(self, id: &mut EntityId) {
        *id = EntityId::new(self.raw(id.get()));
    }
    fn all(self, ids: &mut [EntityId]) {
        ids.iter_mut().for_each(|i| self.e(i));
    }
    fn numbers(self, ids: &mut [u64]) {
        ids.iter_mut().for_each(|i| *i = self.raw(*i));
    }
    fn layer(self, id: LayerId) -> LayerId {
        LayerId::new(self.raw(id.get()))
    }
    fn constraint(self, id: ConstraintId) -> ConstraintId {
        ConstraintId::new(self.raw(id.get()))
    }
    fn recipe(self, id: RecipeId) -> RecipeId {
        RecipeId::new(self.raw(id.get()))
    }
    fn key(self, mut k: RegionKey) -> RegionKey {
        self.numbers(&mut k.bounds);
        k
    }
}

/// `name`, or `name` with the first free number after `sep`, within `max`
/// bytes.
fn free_name(name: &str, sep: &str, max: usize, taken: &BTreeSet<String>) -> String {
    let mut out = name.to_owned();
    let mut n = 1u64;
    while taken.contains(&out) {
        n += 1;
        let tail = format!("{sep}{n}");
        let mut end = max.saturating_sub(tail.len()).min(name.len());
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        out = format!("{}{tail}", &name[..end]);
    }
    out
}

/// Which incoming parameters must be renamed, and to what. One is reused only
/// if the open drawing's has the same value and nothing it is worked out from
/// is renamed.
fn parameter_renames(open: &Document, incoming: &Document) -> BTreeMap<String, String> {
    let same = |a: f64, b: f64| (a - b).abs() <= 1e-9 * a.abs().max(1.0);
    let mut differ: BTreeSet<String> = incoming
        .parameters
        .iter()
        .filter(|(n, p)| {
            open.parameters
                .get(*n)
                .is_some_and(|o| !same(o.value, p.value))
        })
        .map(|(n, _)| n.clone())
        .collect();
    loop {
        let more: Vec<String> = incoming
            .parameters
            .iter()
            .filter(|(n, _)| open.parameters.contains_key(*n) && !differ.contains(*n))
            .filter(|(_, p)| {
                expr::parse(&p.expr)
                    .is_ok_and(|e| e.references().iter().any(|r| differ.contains(r)))
            })
            .map(|(n, _)| n.clone())
            .collect();
        if more.is_empty() {
            break;
        }
        differ.extend(more);
    }
    let mut taken: BTreeSet<String> = open
        .parameters
        .keys()
        .chain(incoming.parameters.keys())
        .cloned()
        .collect();
    differ
        .into_iter()
        .map(|old| {
            let new = free_name(&old, "_", params::MAX_NAME, &taken);
            taken.insert(new.clone());
            (old, new)
        })
        .collect()
}

fn renamed(src: &str, names: &BTreeMap<String, String>) -> String {
    // New names are free in both drawings, so one after another is safe.
    names.iter().fold(src.to_owned(), |s, (old, new)| {
        params::rename_in(&s, old, new)
    })
}

fn entity(mut e: Entity, by: Shift, brushes: &BTreeMap<u64, u64>) -> Entity {
    let Entity {
        layer,
        construction: _,
        geom,
        style,
    } = &mut e;
    *layer = by.layer(*layer);
    if let Some(b) = &mut style.line.brush {
        b.brush = brushes
            .get(&b.brush)
            .copied()
            .unwrap_or_else(|| by.raw(b.brush));
    }
    match geom {
        Geom::Point { pos: _ } => {}
        Geom::Line { start, end } => {
            by.e(start);
            by.e(end);
        }
        Geom::Circle { center, radius: _ } => by.e(center),
        Geom::Arc { center, start, end } => {
            by.e(center);
            by.e(start);
            by.e(end);
        }
        Geom::Bezier {
            start,
            start_ctrl,
            end_ctrl,
            end,
        } => {
            by.e(start);
            by.e(start_ctrl);
            by.e(end_ctrl);
            by.e(end);
        }
        Geom::Text { anchor, dir, text } => {
            by.e(anchor);
            by.e(dir);
            if let Some(p) = &mut text.path {
                by.all(&mut p.curves);
            }
        }
    }
    e
}

fn constraint(mut c: Constraint, by: Shift) -> Constraint {
    use Constraint as C;
    match &mut c {
        C::Coincident { a, b }
        | C::Parallel { a, b }
        | C::Perpendicular { a, b }
        | C::Tangent { a, b }
        | C::Collinear { a, b }
        | C::Concentric { a, b }
        | C::Equal { a, b } => {
            by.e(a);
            by.e(b);
        }
        C::PointOnCurve { point, curve } => {
            by.e(point);
            by.e(curve);
        }
        C::Horizontal { line } | C::Vertical { line } => by.e(line),
        C::Symmetric { a, b, axis } => {
            by.e(a);
            by.e(b);
            by.e(axis);
        }
        C::Midpoint { point, line } => {
            by.e(point);
            by.e(line);
        }
        C::Fix { point } => by.e(point),
        C::ScaledOffset {
            point,
            from,
            a,
            b,
            factor: _,
        } => {
            by.e(point);
            by.e(from);
            by.e(a);
            by.e(b);
        }
        C::Distance { a, b, dim: _ }
        | C::HorizontalDistance { a, b, dim: _ }
        | C::VerticalDistance { a, b, dim: _ }
        | C::Angle { a, b, dim: _ } => {
            by.e(a);
            by.e(b);
        }
        C::Radius { curve, dim: _ } | C::Diameter { curve, dim: _ } => by.e(curve),
    }
    c
}

fn recipe(mut r: Recipe, by: Shift, names: &BTreeMap<String, String>) -> Recipe {
    r.kind = r.kind.map_expressions(&|s| renamed(s, names));
    let Recipe {
        kind,
        sources,
        pool,
        active: _,
        suppressed: _,
        constraints,
        feature_suppressed: _,
        include_fill: _,
        include_style: _,
        offset_style: _,
    } = &mut r;
    match kind {
        RecipeKind::Mirror { axis } => by.e(axis),
        RecipeKind::Circular {
            centre,
            count: _,
            angle: _,
            symmetric: _,
            rotate: _,
        } => by.e(centre),
        RecipeKind::AlongPath {
            curves,
            spread: _,
            start: _,
            end: _,
            offset: _,
            rotation: _,
            flip: _,
            reverse: _,
        } => by.all(curves),
        // A row or a column may run along a line.
        RecipeKind::Linear { dir1, dir2 } => {
            for LinearDir {
                axis,
                count: _,
                spacing: _,
                symmetric: _,
            } in std::iter::once(dir1).chain(dir2)
            {
                match axis {
                    Axis::Line(line) => by.e(line),
                    Axis::X | Axis::Y => {}
                }
            }
        }
        RecipeKind::Offset {
            of,
            distance: _,
            sharp: _,
            expr: _,
        } => {
            if let Some(id) = of {
                *id = BooleanId::new(by.raw(id.get()));
            }
        }
        // Their output refers to its own points by index.
        RecipeKind::Generated { .. } | RecipeKind::Modified { .. } => {}
    }
    by.all(sources);
    pool.iter_mut().for_each(|copy| by.all(copy));
    constraints.iter_mut().for_each(|c| *c = by.constraint(*c));
    r
}

fn boolean(mut b: Boolean, by: Shift, brushes: &BTreeMap<u64, u64>) -> Boolean {
    let Boolean {
        op: _,
        targets,
        tools,
        result,
        follow,
        picked,
        old_search: _,
    } = &mut b;
    for k in targets.iter_mut().chain(tools) {
        by.numbers(&mut k.bounds);
    }
    if let Some(brush) = result.as_mut().and_then(|r| r.style.line.brush.as_mut()) {
        brush.brush = brushes
            .get(&brush.brush)
            .copied()
            .unwrap_or_else(|| by.raw(brush.brush));
    }
    if let Some(Follow { targets, tools }) = follow {
        for s in targets.iter_mut().chain(tools) {
            match s {
                Source::Shape { outline, holes } => {
                    by.numbers(outline);
                    holes.iter_mut().for_each(|h| by.numbers(h));
                }
                Source::Region(k) => by.numbers(&mut k.bounds),
            }
        }
    }
    if let Some(Picked {
        removes,
        targets,
        tools,
    }) = picked
    {
        by.numbers(removes);
        for PickedArea { key, left: _ } in targets.iter_mut().chain(tools) {
            by.numbers(&mut key.bounds);
        }
    }
    b
}

/// Put `text`, another drawing, into `doc`. The caller undoes the patches on
/// an error.
pub(crate) fn insert(
    doc: &mut Document,
    text: &str,
    offset: Vec2,
    patches: &mut Vec<Patch>,
    out: &mut Applied,
) -> Result<InsertNotes, DocError> {
    for v in [offset.x, offset.y] {
        if !v.is_finite() {
            return Err(DocError::BadValue {
                what: "offset",
                value: v,
            });
        }
    }
    let incoming = crate::file::load(text).map_err(|e| invalid(e.to_string()))?;
    // Both drawings' contents, embedded pictures included, have to fit in
    // one file that Open will take. Checked before anything is copied.
    let open = crate::file::save(doc).map_err(|e| invalid(e.to_string()))?;
    if open.len().saturating_add(text.len()) > crate::file::MAX_FILE_BYTES {
        return Err(invalid("the two drawings together are too large"));
    }
    if doc.images.len() + incoming.images.len() > crate::image::MAX_IMAGES {
        return Err(invalid(format!(
            "a drawing holds at most {} pictures",
            crate::image::MAX_IMAGES
        )));
    }
    let used: BTreeSet<LayerId> = incoming
        .entities
        .iter()
        .map(|(_, e)| e.layer)
        .chain(incoming.images.keys().copied())
        .collect();
    if used.is_empty() {
        return Err(invalid("there is nothing in that drawing"));
    }
    let by = Shift { by: doc.next_id };
    let next_id = doc
        .next_id
        .checked_add(incoming.next_id)
        .filter(|n| *n <= MAX_ID)
        .ok_or(DocError::IdSpaceExhausted)?;

    let mut notes = InsertNotes {
        other_machine: incoming.profile.is_some() && incoming.profile != doc.profile,
        layers_interact_differs: incoming.layers_interact != doc.layers_interact,
        keep_overlaps_differs: incoming.keep_overlaps != doc.keep_overlaps,
        ..InsertNotes::default()
    };

    // Brushes: an identical one is reused.
    let mut brushes: BTreeMap<u64, u64> = BTreeMap::new();
    let mut brush_names: BTreeSet<String> = doc.brushes.values().map(|b| b.name.clone()).collect();
    for (id, brush) in &incoming.brushes {
        if let Some((same, _)) = doc.brushes.iter().find(|(_, b)| *b == brush) {
            brushes.insert(id.get(), same.get());
            continue;
        }
        if doc.brushes.len() >= crate::brush::MAX_BRUSHES {
            return Err(invalid(format!(
                "a drawing holds at most {} brushes",
                crate::brush::MAX_BRUSHES
            )));
        }
        let mut brush = brush.clone();
        let name = free_name(&brush.name, " ", MAX_LAYER_NAME, &brush_names);
        notes.renamed_brushes += usize::from(name != brush.name);
        brush.name = name;
        brush_names.insert(brush.name.clone());
        let new = BrushId::new(by.raw(id.get()));
        record(
            doc,
            patches,
            Patch::Brush {
                id: new,
                before: None,
                after: Some(brush),
            },
        );
        brushes.insert(id.get(), new.get());
        out.brushes.push(new);
    }

    let names = parameter_renames(doc, &incoming);
    for (name, p) in &incoming.parameters {
        let new = names.get(name).unwrap_or(name);
        if doc.parameters.contains_key(new) {
            continue;
        }
        record(
            doc,
            patches,
            Patch::Parameter {
                name: new.clone(),
                before: None,
                after: Some(Parameter {
                    expr: renamed(&p.expr, &names),
                    ..p.clone()
                }),
            },
        );
    }
    notes.renamed_parameters = names.clone().into_iter().collect();
    if doc.parameters.len() > params::MAX_PARAMETERS {
        return Err(invalid(format!(
            "a drawing holds at most {} parameters",
            params::MAX_PARAMETERS
        )));
    }

    // Layers, above what is there.
    let mut layer_names: BTreeSet<String> = doc.layers.values().map(|l| l.name.clone()).collect();
    let top = doc
        .layers
        .values()
        .map(|l| l.export_order)
        .max()
        .map_or(0, |m| m.saturating_add(1));
    let order = incoming
        .layer_order()
        .into_iter()
        .filter(|id| used.contains(id));
    for (rank, id) in (0u32..).zip(order) {
        let Some(layer) = incoming.layer(id) else {
            continue;
        };
        let mut layer = layer.clone();
        let name = free_name(&layer.name, " ", MAX_LAYER_NAME, &layer_names);
        notes.renamed_layers += usize::from(name != layer.name);
        layer.name = name;
        layer_names.insert(layer.name.clone());
        layer.export_order = top.saturating_add(rank);
        for links in [&mut layer.regions.cut_by, &mut layer.regions.knockout_by] {
            links.retain(|l| used.contains(l));
            links.iter_mut().for_each(|l| *l = by.layer(*l));
        }
        let new = by.layer(id);
        record(
            doc,
            patches,
            Patch::Layer {
                id: new,
                before: None,
                after: Some(layer),
            },
        );
        out.layers.push(new);
    }

    for (id, e) in incoming.entities.iter() {
        let new = EntityId::new(by.raw(id.get()));
        let mut e = entity(e.clone(), by, &brushes);
        // Every page position is a point's, a picture's or a modifier's
        // cached output; all else refers to IDs or is relative. All of it
        // moves together, so every constraint still holds.
        if let Geom::Point { pos } = &mut e.geom {
            *pos += offset;
        }
        record(
            doc,
            patches,
            Patch::Entity {
                id: new,
                before: None,
                after: Some(e),
            },
        );
        out.entities.push(new);
    }
    for (id, c) in &incoming.constraints {
        let new = by.constraint(*id);
        notes.fixed_points += usize::from(matches!(c, Constraint::Fix { .. }));
        record(
            doc,
            patches,
            Patch::Constraint {
                id: new,
                before: None,
                after: Some(constraint(c.clone(), by)),
            },
        );
        out.constraints.push(new);
    }
    for (id, src) in &incoming.dim_exprs {
        record(
            doc,
            patches,
            Patch::DimExpr {
                id: by.constraint(*id),
                before: None,
                after: Some(renamed(src, &names)),
            },
        );
    }
    let order_matters = !doc.recipe_order.is_empty() || !incoming.recipe_order.is_empty();
    let mut features = doc.recipe_order();
    features.extend(incoming.recipe_order().into_iter().map(|r| by.recipe(r)));
    for (id, r) in &incoming.recipes {
        let new = by.recipe(*id);
        let mut r = recipe(r.clone(), by, &names);
        if let RecipeKind::Modified {
            input_hash, output, ..
        } = &mut r.kind
        {
            output.points.iter_mut().for_each(|p| *p += offset);
            // One that was up to date stays so: its input moved with it.
            if !crate::generated::is_stale(&incoming, *id)
                && let Ok(input) = crate::generated::modifier_input(doc, &r.sources)
            {
                *input_hash = crate::generated::input_hash(&input);
            }
        }
        record(
            doc,
            patches,
            Patch::Recipe {
                id: new,
                before: None,
                after: Some(r),
            },
        );
        out.recipes.push(new);
    }
    if order_matters {
        let before = doc.recipe_order.clone();
        record(
            doc,
            patches,
            Patch::RecipeOrder {
                before,
                after: features,
            },
        );
    }
    for (id, b) in &incoming.booleans {
        let new = BooleanId::new(by.raw(id.get()));
        record(
            doc,
            patches,
            Patch::Boolean {
                id: new,
                before: None,
                after: Some(boolean(b.clone(), by, &brushes)),
            },
        );
        out.booleans.push(new);
    }
    for (layer, image) in &incoming.images {
        record(
            doc,
            patches,
            Patch::Image {
                layer: by.layer(*layer),
                before: None,
                after: Some({
                    let mut image = image.clone();
                    image.placement.origin += offset;
                    image
                }),
            },
        );
    }
    for (key, fill) in &incoming.region_fills {
        record(
            doc,
            patches,
            Patch::RegionFill {
                key: by.key(key.clone()),
                before: None,
                after: Some(fill.clone()),
            },
        );
    }

    // IDs are only spent once the result is known to be a drawing Open takes.
    let before = doc.next_id;
    doc.next_id = next_id;
    if let Err(e) = crate::file::validate(doc) {
        doc.next_id = before;
        return Err(invalid(e.to_string()));
    }
    Ok(notes)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::command::{Command, Editor, LayerProps};
    use crate::image::{ImageFormat, ImagePlacement, RefImage};
    use crate::operation::{Operation, OperationKind};
    use locus_stroke::{Brush, BrushKind, Variation};

    const L: LayerId = Document::default_layer();

    fn run(ed: &mut Editor, cmd: Command) -> Applied {
        ed.apply(&cmd).unwrap()
    }

    fn point(ed: &mut Editor, layer: LayerId) -> EntityId {
        run(
            ed,
            Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom: Geom::Point { pos: Vec2::ZERO },
            },
        )
        .entities[0]
    }

    /// A drawing with one point on its layer.
    fn drawing() -> Editor {
        let mut ed = Editor::new(Document::new());
        point(&mut ed, L);
        ed
    }

    fn set(ed: &mut Editor, name: &str, expr: &str) {
        run(
            ed,
            Command::SetParameter {
                name: name.to_owned(),
                expr: expr.to_owned(),
            },
        );
    }

    fn insert_of(ed: &Editor) -> Command {
        Command::InsertDrawing {
            text: crate::file::save(ed.document()).unwrap(),
            offset: Vec2::ZERO,
        }
    }

    fn take(into: &mut Editor, from: &Editor) -> (Applied, InsertNotes) {
        let applied = into.apply(&insert_of(from)).unwrap();
        let notes = applied.inserted.clone().unwrap();
        (applied, notes)
    }

    fn names(ed: &Editor) -> Vec<String> {
        let doc = ed.document();
        doc.layer_order()
            .into_iter()
            .map(|id| doc.layer(id).unwrap().name.clone())
            .collect()
    }

    /// Refused, and nothing is changed or left on the undo stack.
    fn refused(into: &mut Editor, cmd: &Command) -> String {
        let before = into.document().clone();
        let steps = into.undo_len();
        let err = into.apply(cmd).unwrap_err().to_string();
        assert_eq!(*into.document(), before);
        assert_eq!(into.undo_len(), steps);
        err
    }

    #[test]
    fn layers_go_above_in_their_own_order_and_are_renamed_on_a_clash() {
        let mut open = drawing();
        run(
            &mut open,
            Command::AddLayer {
                name: "Layer 1 2".to_owned(),
                colour: [0; 3],
                operation: Operation::Score,
            },
        );
        let mut other = drawing();
        let score = run(
            &mut other,
            Command::AddLayer {
                name: "Fold".to_owned(),
                colour: [1, 2, 3],
                operation: Operation::Score,
            },
        )
        .layers[0];
        point(&mut other, score);
        run(
            &mut other,
            Command::AddLayer {
                name: "Empty".to_owned(),
                colour: [0; 3],
                operation: Operation::Score,
            },
        );
        run(
            &mut other,
            Command::SetLayerProps {
                id: L,
                props: LayerProps {
                    cover_below: Some(true),
                    ..LayerProps::default()
                },
            },
        );
        let (_, notes) = take(&mut open, &other);
        assert_eq!(names(&open), ["Layer 1", "Layer 1 2", "Layer 1 3", "Fold"]);
        assert_eq!(notes.renamed_layers, 1);
        let order = open.document().layer_order();
        let third = open.document().layer(order[2]).unwrap();
        assert!(third.covers_below());
        let fold = open.document().layer(order[3]).unwrap();
        assert_eq!(fold.colour, [1, 2, 3]);
        assert_eq!(fold.operation.kind(), OperationKind::Score);
    }

    #[test]
    fn a_parameter_is_shared_when_equal_and_renamed_when_not() {
        let mut open = drawing();
        set(&mut open, "w", "10");
        set(&mut open, "gap", "2");
        set(&mut open, "h", "5");
        set(&mut open, "w_2", "1");
        let mut other = drawing();
        set(&mut other, "w", "30");
        set(&mut other, "gap", "2");
        // Worth 15 here and 5 there, so it can't be shared either.
        set(&mut other, "h", "w / 2");
        let (_, notes) = take(&mut open, &other);
        let p = open.document().parameters();
        assert_eq!(p["w"].value, 10.0);
        assert_eq!(p["gap"].value, 2.0);
        assert_eq!(p["h"].value, 5.0);
        assert_eq!(p["w_3"].value, 30.0);
        assert_eq!(p["h_2"].expr, "w_3 / 2");
        assert_eq!(p.len(), 6);
        assert_eq!(
            notes.renamed_parameters,
            [
                ("h".to_owned(), "h_2".to_owned()),
                ("w".to_owned(), "w_3".to_owned())
            ]
        );
    }

    fn brush(ed: &mut Editor, name: &str, size: f64) {
        run(
            ed,
            Command::AddBrush {
                brush: Brush {
                    name: name.to_owned(),
                    uid: 0,
                    kind: BrushKind::Calligraphic {
                        angle: 0.5,
                        roundness: 0.2,
                        size,
                        variation: Variation::Fixed,
                    },
                },
                apply: Vec::new(),
            },
        );
    }

    #[test]
    fn an_identical_brush_is_shared_and_a_different_one_renamed() {
        let mut open = drawing();
        brush(&mut open, "Nib", 2.0);
        brush(&mut open, "Pen", 1.0);
        let mut other = drawing();
        brush(&mut other, "Nib", 2.0);
        brush(&mut other, "Pen", 3.0);
        let (_, notes) = take(&mut open, &other);
        let got: Vec<&str> = open
            .document()
            .brushes()
            .values()
            .map(|b| b.name.as_str())
            .collect();
        assert_eq!(got, ["Nib", "Pen", "Pen 2"]);
        assert_eq!(notes.renamed_brushes, 1);
    }

    #[test]
    fn more_brushes_than_a_drawing_holds_are_refused() {
        let mut open = drawing();
        let mut other = drawing();
        for i in 0..crate::brush::MAX_BRUSHES {
            brush(&mut open, &format!("a{i}"), 1.0);
        }
        brush(&mut other, "one more", 1.0);
        assert!(refused(&mut open, &insert_of(&other)).contains("brushes"));
    }

    fn picture(ed: &mut Editor, data: &[u8]) -> LayerId {
        let layer = run(
            ed,
            Command::AddLayer {
                name: "Picture".to_owned(),
                colour: [0; 3],
                operation: Operation::Reference,
            },
        )
        .layers[0];
        run(
            ed,
            Command::AddImage {
                layer,
                image: Box::new(RefImage {
                    format: ImageFormat::Png,
                    width_px: 1,
                    height_px: 1,
                    data: data.into(),
                    placement: ImagePlacement {
                        origin: Vec2::ZERO,
                        mm_per_px: 1.0,
                        opacity: 0.5,
                        rotation: 0.0,
                        mm_per_px_y: None,
                    },
                    svg: None,
                }),
            },
        );
        layer
    }

    #[test]
    fn a_picture_comes_in_unchanged_and_no_more_than_fit() {
        let data = b"\x89PNG\r\n\x1a\nxyz";
        let mut other = Editor::new(Document::new());
        picture(&mut other, data);
        let mut open = drawing();
        take(&mut open, &other);
        let got: Vec<&[u8]> = open
            .document()
            .images()
            .values()
            .map(|i| &*i.data)
            .collect();
        assert_eq!(got, [data.as_slice()]);
        for _ in 1..crate::image::MAX_IMAGES {
            take(&mut open, &other);
        }
        assert!(refused(&mut open, &insert_of(&other)).contains("pictures"));
    }

    #[test]
    fn what_the_person_should_be_told_is_noted() {
        let mut open = drawing();
        let mut other = drawing();
        let p = point(&mut other, L);
        run(
            &mut other,
            Command::AddConstraint {
                constraint: Constraint::Fix { point: p },
            },
        );
        run(&mut other, Command::SetLayersInteract { on: true });
        run(&mut other, Command::SetKeepOverlaps { on: true });
        run(
            &mut other,
            Command::SetProfile {
                id: Some("another".to_owned()),
            },
        );
        let interact = open.document().layers_interact();
        let (_, notes) = take(&mut open, &other);
        assert_eq!(notes.fixed_points, 1);
        assert!(notes.other_machine);
        assert!(notes.keep_overlaps_differs);
        assert_eq!(notes.layers_interact_differs, !interact);
        assert_eq!(open.document().layers_interact(), interact);
        assert_eq!(open.document().profile(), None);

        // Nothing to say when nothing was changed or left behind.
        let mut plain = Editor::new(Document::new());
        let (_, notes) = take(&mut plain, &drawing());
        assert_eq!(
            notes,
            InsertNotes {
                renamed_layers: 1,
                ..InsertNotes::default()
            }
        );
    }

    #[test]
    fn a_file_that_cannot_be_used_changes_nothing() {
        let mut open = drawing();
        let good = crate::file::save(drawing().document()).unwrap();
        let newer = good.replacen(
            &format!("format_version: {}", crate::file::CURRENT_VERSION),
            &format!("format_version: {}", crate::file::CURRENT_VERSION + 1),
            1,
        );
        assert_ne!(newer, good);
        for text in [
            String::new(),
            "not a drawing".to_owned(),
            good[..good.len() / 2].to_owned(),
            newer,
            crate::file::save(&Document::new()).unwrap(),
        ] {
            refused(
                &mut open,
                &Command::InsertDrawing {
                    text,
                    offset: Vec2::ZERO,
                },
            );
        }
    }

    #[test]
    fn a_command_holding_an_insert_says_so() {
        let insert = Command::InsertDrawing {
            text: String::new(),
            offset: Default::default(),
        };
        let held = |c: Command| Command::Compound {
            label: "x".to_owned(),
            commands: vec![c],
        };
        assert!(insert.inserts_a_drawing());
        assert!(held(held(insert)).inserts_a_drawing());
        assert!(!held(Command::SetKeepOverlaps { on: true }).inserts_a_drawing());
    }

    /// #942: the offset moves every point and picture, pinned ones too, and
    /// a command without one reads as none.
    #[test]
    fn the_offset_moves_points_and_pictures_and_defaults_to_none() {
        let mut other = drawing();
        let p = point(&mut other, L);
        run(
            &mut other,
            Command::AddConstraint {
                constraint: Constraint::Fix { point: p },
            },
        );
        let text = crate::file::save(other.document()).unwrap();
        let by = Vec2::new(12.0, -7.0);
        let mut open = Editor::new(Document::new());
        let applied = open
            .apply(&Command::InsertDrawing {
                text: text.clone(),
                offset: by,
            })
            .unwrap();
        for id in applied.entities {
            assert!(matches!(
                open.document().entity(id).unwrap().geom,
                Geom::Point { pos } if pos == by
            ));
        }
        let old: Command = ron::from_str("InsertDrawing(text: \"x\")").unwrap();
        assert_eq!(
            old,
            Command::InsertDrawing {
                text: "x".to_owned(),
                offset: Vec2::ZERO,
            }
        );
    }

    /// #942: taking a step back leaves the document as it was, ID counter
    /// included, with nothing to redo.
    #[test]
    fn taking_the_insert_back_leaves_no_trace() {
        let other = drawing();
        let mut open = drawing();
        let before = open.document().clone();
        open.apply(&insert_of(&other)).unwrap();
        open.take_back().unwrap();
        assert_eq!(*open.document(), before);
        assert_eq!(open.redo_len(), 0);
        // And through the solving path, which the app uses.
        let mut sketcher = crate::Sketcher::new(before.clone());
        sketcher.apply(&insert_of(&other)).unwrap();
        sketcher.take_back().unwrap();
        assert_eq!(*sketcher.document(), before);
    }
}

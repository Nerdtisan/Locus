// SPDX-License-Identifier: AGPL-3.0-or-later
//! A flat, render-ready snapshot of a [`Document`] (#66).
//!
//! Drawing and hit-testing want resolved geometry (points looked up, bounding
//! boxes computed) in a cache-friendly `Vec`, not a `BTreeMap` walk with
//! point-entity indirection every frame. The scene is rebuilt after every
//! successful command; it is derived state and never edited (SPEC §11).

use locus_doc::{Constraint, ConstraintId, Document, Edge, EntityId, Geom, LayerId};
use locus_geom::{Aabb, Arc, Circle, Cubic, Line, Vec2};
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    Point(Vec2),
    Line(Line),
    Circle(Circle),
    Arc(Arc),
    Cubic(Cubic),
}

impl Shape {
    pub fn bbox(&self) -> Aabb {
        match self {
            Shape::Point(p) => Aabb::from_point(*p),
            Shape::Line(l) => Aabb::from_points(l.a, l.b),
            Shape::Circle(c) => c.bbox(),
            Shape::Arc(a) => a.bbox(),
            Shape::Cubic(c) => c.bbox(),
        }
    }
}

/// What [`Scene::patch`] remade.
pub struct Patched {
    /// The items given new shapes, by place in [`Scene::items`].
    pub items: Vec<usize>,
    /// Were the joined shapes' outlines made again?
    pub joined: bool,
}

#[derive(Clone, Debug)]
pub struct Item {
    #[allow(dead_code)] // key for picking and selection (#67)
    pub id: EntityId,
    pub shape: Shape,
    pub construction: bool,
    /// On a locked layer: it gives way to anything that can be changed when
    /// picking, and a sweep leaves it out (§4, #950).
    pub locked: bool,
    /// Drawn in the fully-constrained colour (SPEC §5): see [`Scene::build`].
    pub constrained: bool,
    /// A point that belongs to a line, circle or arc (an endpoint or centre).
    pub owned_point: bool,
    /// A point of an offset's or plugin's output (#369): can't be edited,
    /// so it isn't drawn (a Bézier's offset is dozens of biarc joints and
    /// centres); it still snaps.
    pub derived_point: bool,
    /// The arc this point is the centre of, when nothing else uses it
    /// (#1023): it takes no part in the drawing's extent, and while
    /// `asleep` it is neither drawn nor picked.
    pub centre_of: Option<EntityId>,
    pub asleep: bool,
    /// The defining end points of a line or arc, for inference (#69).
    pub ends: Option<(EntityId, EntityId)>,
    /// A segment of a text's outline or its path guide (#473): drawn and
    /// picked as the text, but no curve to snap onto, since a point can't
    /// lie on a text.
    pub text: bool,
    /// An end point or control point of a Bézier whose handles show
    /// (#160): drawn as a handle and picked with the larger handle
    /// tolerance (#470, M6 design §12).
    pub handle: Option<Handle>,
    pub bbox: Aabb,
}

/// How a Bézier handle is drawn (#470, M6 design §12).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    /// An end point (anchor): a square.
    Anchor,
    /// A control point: a circle.
    Control,
}

/// What a dimension annotation measures; positions are already resolved.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DimKind {
    /// Aligned distance between two anchors.
    Distance {
        a: Vec2,
        b: Vec2,
    },
    Horizontal {
        a: Vec2,
        b: Vec2,
    },
    Vertical {
        a: Vec2,
        b: Vec2,
    },
    Radius {
        center: Vec2,
        radius: f64,
    },
    Diameter {
        center: Vec2,
        radius: f64,
    },
    Angle {
        at: Vec2,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Annot {
    /// Constraint symbol badge (#329). `slot` spaces several on one anchor.
    Glyph {
        id: ConstraintId,
        at: Vec2,
        slot: u8,
        symbol: Symbol,
    },
    Dim {
        id: ConstraintId,
        kind: DimKind,
        value: f64,
        driven: bool,
        /// Which edge the value is measured to (#240).
        edge: Edge,
    },
}

#[derive(Clone, Debug, Default)]
pub struct Scene {
    pub items: Vec<Item>,
    pub annots: Vec<Annot>,
    pub bounds: Option<Aabb>,
    /// Whether any item is a lone arc centre (#1023): without one there is
    /// nothing to wake.
    pub lone_centres: bool,
    /// Curves a boolean's result replaces (#602): drawn dimmed and dashed,
    /// with no stroke. Set by `AppState::rebuild` from the sketch's regions.
    pub replaced: std::sync::Arc<locus_doc::boolean::Replaced>,
    /// Booleans' results (#602), stroked in their own style.
    pub results: Vec<ResultStroke>,
    /// Objects whose outline is hidden (#698): no stroke, and their sketch
    /// line is a faint guide.
    pub unstroked: HashSet<EntityId>,
    /// Source lines of joined shapes whose outlines are all hidden (#878):
    /// drawn as hidden outlines are.
    pub hidden_sources: HashSet<EntityId>,
    /// The boxes of [`Scene::results`] together.
    results_bounds: Option<Aabb>,
    /// Which items each entity shapes, for [`Scene::patch`]: made on a
    /// drag's first movement and gone with the scene.
    users: Option<Users>,
}

/// What [`Scene::patch`] looks up.
#[derive(Clone, Debug, Default)]
struct Users {
    /// An item's own entity and its points, to the items.
    items: HashMap<EntityId, Vec<usize>>,
    /// Text on a path follows its path by way of its outline, which the items
    /// don't show: then only a full build will do.
    text_on_path: bool,
}

/// A boolean's result as the stroke preview draws it (#602): its loops on
/// its layer, in its outline style. `tag` is the boolean's ID.
#[derive(Clone, Debug, PartialEq)]
pub struct ResultStroke {
    pub tag: EntityId,
    pub layer: locus_doc::LayerId,
    pub style: locus_doc::style::Style,
    /// Its outline as export writes it (#602).
    pub paths: Vec<locus_export::pipeline::ExportPath>,
}

/// The symbol a constraint shows on the canvas (#329): the CONSTRAIN
/// group's icon (`action`, drawn by `views::icons`) and its name for the
/// hover text. Constraints have no letters (M5 design §2, owner decision).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Symbol {
    pub action: &'static str,
    pub name: &'static str,
}

impl Symbol {
    pub const COINCIDENT: Symbol = Symbol {
        action: "constrain.coincident",
        name: "Coincident",
    };
    pub const HORIZONTAL: Symbol = Symbol {
        action: "constrain.horizontal",
        name: "Horizontal",
    };
    pub const VERTICAL: Symbol = Symbol {
        action: "constrain.vertical",
        name: "Vertical",
    };
    pub const TANGENT: Symbol = Symbol {
        action: "constrain.tangent",
        name: "Tangent",
    };
    pub const MIDPOINT: Symbol = Symbol {
        action: "constrain.midpoint",
        name: "Midpoint",
    };
    pub const PERPENDICULAR: Symbol = Symbol {
        action: "constrain.perpendicular",
        name: "Perpendicular",
    };
    pub const PARALLEL: Symbol = Symbol {
        action: "constrain.parallel",
        name: "Parallel",
    };
}

/// A text's outline as drawable shapes: lines and cubics, one per segment.
pub fn text_shapes(g: &locus_text::TextGeometry) -> Vec<Shape> {
    let mut out = Vec::new();
    for c in &g.contours {
        let mut from = c.start;
        for s in &c.segs {
            out.push(match *s {
                locus_text::Seg::Line { end } => Shape::Line(Line::new(from, end)),
                locus_text::Seg::Cubic { c0, c1, end } => {
                    Shape::Cubic(Cubic::new(from, c0, c1, end))
                }
            });
            from = s.end();
        }
    }
    out
}

pub fn glyph_symbol(c: &Constraint) -> Option<Symbol> {
    let s = |action, name| Symbol { action, name };
    Some(match c {
        // Coincident points share identity in the model; no badge needed.
        Constraint::Coincident { .. } => return None,
        // Fusion shows a point on a curve with the coincident symbol.
        Constraint::PointOnCurve { .. } => Symbol::COINCIDENT,
        Constraint::Horizontal { .. } => Symbol::HORIZONTAL,
        Constraint::Vertical { .. } => Symbol::VERTICAL,
        Constraint::Parallel { .. } => s("constrain.parallel", "Parallel"),
        Constraint::Perpendicular { .. } => s("constrain.perpendicular", "Perpendicular"),
        Constraint::Tangent { .. } => Symbol::TANGENT,
        Constraint::Collinear { .. } => s("constrain.collinear", "Collinear"),
        Constraint::Concentric { .. } => s("constrain.concentric", "Concentric"),
        Constraint::Equal { .. } => s("constrain.equal", "Equal"),
        Constraint::Symmetric { .. } => s("constrain.symmetric", "Symmetric"),
        Constraint::Midpoint { .. } => s("constrain.midpoint", "Midpoint"),
        Constraint::Fix { .. } => s("constrain.fix", "Fix"),
        _ => return None,
    })
}

impl Scene {
    /// Where a constraint's glyph or dimension attaches to an entity.
    fn anchor(doc: &Document, id: EntityId) -> Option<Vec2> {
        match doc.entity(id)?.geom {
            Geom::Point { pos } => Some(pos),
            Geom::Line { .. } => doc.line(id).map(|l| l.eval(0.5)),
            Geom::Circle { .. } => doc.circle(id).map(|c| c.center),
            Geom::Arc { .. } => doc.arc(id).map(|a| a.eval(0.5)),
            Geom::Bezier { .. } => doc.cubic(id).map(|c| c.eval(0.5)),
            Geom::Text { anchor, .. } => doc.point_pos(anchor),
        }
    }

    /// Build the scene. Hidden layers are skipped. `fully_constrained` is the
    /// solver's set of entities that can no longer move (SPEC §5): they are
    /// drawn in the fully-constrained colour.
    ///
    /// A Bézier's control points are left out unless the curve is in
    /// `handles` (it, or one of its points, is selected): handles show only
    /// for the selected curve (#160).
    #[cfg(test)]
    pub fn build(
        doc: &Document,
        fully_constrained: &BTreeSet<EntityId>,
        handles: &BTreeSet<EntityId>,
    ) -> Self {
        Self::build_showing(doc, fully_constrained, handles, true)
    }

    /// [`Scene::build`], leaving construction geometry out when
    /// `construction` is false (Display ▾ Construction geometry, #328): it
    /// is neither drawn nor picked, and neither are its symbols.
    pub fn build_showing(
        doc: &Document,
        fully_constrained: &BTreeSet<EntityId>,
        handles: &BTreeSet<EntityId>,
        construction: bool,
    ) -> Self {
        let hidden = hidden_controls(doc, handles);
        let handle_of = handle_roles(doc, handles);
        let owned: HashSet<EntityId> = doc
            .entities()
            .iter()
            .flat_map(|(_, e)| e.geom.point_refs())
            .collect();

        let derived = derived_points(doc);
        let lone = doc.lone_arc_centres();
        let parked = parked_baselines(doc);
        let mut items = Vec::with_capacity(doc.entities().len());
        let mut bounds: Option<Aabb> = None;
        // Drawn in layer order (#462): earlier layers in the export order
        // go underneath, as in the exported SVG (#291).
        let rank: HashMap<LayerId, usize> = doc
            .layer_order()
            .into_iter()
            .enumerate()
            .map(|(i, l)| (l, i))
            .collect();
        let mut entities: Vec<_> = doc.entities().iter().collect();
        entities.sort_by_key(|(id, e)| (rank.get(&e.layer).copied(), *id));
        for (id, e) in entities {
            if doc.layer(e.layer).is_some_and(|l| !l.visible)
                || hidden.contains(&id)
                || parked.contains(&id)
                || (!construction && e.construction)
            {
                continue;
            }
            let shape = match e.geom {
                // Text draws as its cached outline: one item per segment, all
                // carrying the text's id so any of them picks the text (#180).
                Geom::Text { .. } => {
                    let Some(g) = doc.text_geometry(id) else {
                        continue;
                    };
                    let constrained = fully_constrained.contains(&id);
                    // Text on a path (#416): its dashed alignment guide
                    // sits on the path, standing in for the parked
                    // baseline. It carries the text's id, so clicking it
                    // picks the text and dragging it slides the text.
                    let guide = doc
                        .text_path_guide(id)
                        .filter(|_| construction)
                        .map(|(a, b)| (Shape::Line(Line::new(a, b)), true));
                    let outline = text_shapes(&g).into_iter().map(|s| (s, e.construction));
                    for (shape, construction) in outline.chain(guide) {
                        {
                            let bbox = shape.bbox();
                            bounds = Some(bounds.map_or(bbox, |b| b.union(bbox)));
                            items.push(Item {
                                id,
                                shape,
                                construction,
                                locked: doc.layer(e.layer).is_some_and(|l| l.locked),
                                constrained,
                                owned_point: false,
                                derived_point: false,
                                centre_of: None,
                                asleep: false,
                                ends: None,
                                text: true,
                                handle: None,
                                bbox,
                            });
                        }
                    }
                    continue;
                }
                _ => match shape_of(doc, id, &e.geom) {
                    Some(s) => s,
                    None => continue,
                },
            };
            let item = curve_item(
                doc,
                id,
                shape,
                fully_constrained.contains(&id),
                owned.contains(&id),
                derived.contains(&id),
                lone.get(&id).copied(),
                handle_of.get(&id).copied(),
            );
            let Some(item) = item else { continue };
            if item.centre_of.is_none() {
                bounds = Some(bounds.map_or(item.bbox, |b| b.union(item.bbox)));
            }
            items.push(item);
        }

        let annots = annots_of(doc, construction, &parked);
        Self {
            items,
            annots,
            bounds,
            lone_centres: !lone.is_empty(),
            replaced: std::sync::Arc::default(),
            results: Vec::new(),
            hidden_sources: HashSet::new(),
            results_bounds: None,
            users: None,
            unstroked: doc
                .entities()
                .iter()
                .filter(|(_, e)| e.style.stroke_off && !e.construction)
                .map(|(id, _)| id)
                .collect(),
        }
    }

    /// Shows the handles of the Béziers in `handles` and no others, as
    /// building the scene again would, where nothing but the selection has
    /// changed (#1041): only control points come and go, so the joined
    /// shapes' outlines and everything stroked stay as they are. Says where
    /// each item that was there went.
    pub fn show_handles(
        &mut self,
        doc: &Document,
        construction: bool,
        fully_constrained: &BTreeSet<EntityId>,
        handles: &BTreeSet<EntityId>,
    ) -> Vec<Option<usize>> {
        let hidden = hidden_controls(doc, handles);
        let handle_of = handle_roles(doc, handles);
        let parked = parked_baselines(doc);
        let derived = derived_points(doc);
        let rank: HashMap<LayerId, usize> = doc
            .layer_order()
            .into_iter()
            .enumerate()
            .map(|(i, l)| (l, i))
            .collect();
        // Where an entity's items go in the drawing order.
        let key = |id: EntityId| (doc.entity(id).and_then(|e| rank.get(&e.layer).copied()), id);
        let there: HashSet<EntityId> = self.items.iter().map(|i| i.id).collect();
        let mut came: Vec<Item> = doc
            .entities()
            .iter()
            .filter_map(|(_, e)| match e.geom {
                Geom::Bezier {
                    start_ctrl,
                    end_ctrl,
                    ..
                } => Some([start_ctrl, end_ctrl]),
                _ => None,
            })
            .flatten()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|id| !hidden.contains(id) && !there.contains(id) && !parked.contains(id))
            .filter_map(|id| {
                let e = doc.entity(id)?;
                if doc.layer(e.layer).is_some_and(|l| !l.visible)
                    || (!construction && e.construction)
                {
                    return None;
                }
                curve_item(
                    doc,
                    id,
                    shape_of(doc, id, &e.geom)?,
                    fully_constrained.contains(&id),
                    true,
                    derived.contains(&id),
                    None,
                    handle_of.get(&id).copied(),
                )
            })
            .collect();
        came.sort_by_key(|i| key(i.id));
        let mut came = came.into_iter().peekable();
        let old = std::mem::take(&mut self.items);
        let mut went = vec![None; old.len()];
        self.items.reserve(old.len());
        for (n, mut item) in old.into_iter().enumerate() {
            if hidden.contains(&item.id) {
                continue;
            }
            while let Some(new) = came.next_if(|new| key(new.id) < key(item.id)) {
                self.items.push(new);
            }
            if matches!(item.shape, Shape::Point(_)) && !item.text {
                item.handle = handle_of.get(&item.id).copied();
            }
            went[n] = Some(self.items.len());
            self.items.push(item);
        }
        self.items.extend(came);
        let drawn = self.items.iter().filter(|i| i.centre_of.is_none());
        self.bounds = drawn
            .map(|i| i.bbox)
            .chain(self.results_bounds)
            .reduce(Aabb::union);
        self.users = None;
        went
    }

    /// Brings the scene up to date after a drag frame that changed only the
    /// positions of the points, and radii of the circles, in `moved` (#732),
    /// as building it again would. The joined shapes' outlines are kept
    /// unless one of `moved`'s curves is a source of one or comes near one:
    /// regions wait for the drag to end, so nothing else changes them.
    ///
    /// Says which items it remade, or None when it can't tell, leaving the
    /// scene as it was: build it again.
    pub fn patch(
        &mut self,
        doc: &Document,
        construction: bool,
        moved: &[EntityId],
        regions: &[locus_region::Region],
    ) -> Option<Patched> {
        let users = self.users.get_or_insert_with(|| users_of(doc, &self.items));
        if users.text_on_path {
            return None;
        }
        let touched: BTreeSet<usize> = moved
            .iter()
            .filter_map(|id| users.items.get(id))
            .flatten()
            .copied()
            .collect();
        let mut shapes = Vec::with_capacity(touched.len());
        for &i in &touched {
            let item = &self.items[i];
            let shape = doc
                .entity(item.id)
                .filter(|_| !item.text)
                .and_then(|e| shape_of(doc, item.id, &e.geom));
            shapes.push((i, shape?));
        }
        let joined = !self.results.is_empty()
            && shapes.iter().any(|&(i, shape)| {
                let item = &self.items[i];
                let near = |b: Aabb| {
                    self.results_bounds.is_some_and(|r| {
                        b.min.x <= r.max.x
                            && b.max.x >= r.min.x
                            && b.min.y <= r.max.y
                            && b.max.y >= r.min.y
                    })
                };
                !matches!(shape, Shape::Point(_))
                    && (self.replaced.sources.contains(&item.id)
                        || self.replaced.curves.contains(&item.id)
                        || self.replaced.kept.contains_key(&item.id)
                        || near(item.bbox)
                        || near(shape.bbox()))
            });
        let items = shapes.iter().map(|&(i, _)| i).collect();
        for (i, shape) in shapes {
            self.items[i].shape = shape;
            self.items[i].bbox = shape.bbox();
        }
        self.annots = annots_of(doc, construction, &HashSet::new());
        let drawn = self.items.iter().filter(|i| i.centre_of.is_none());
        self.bounds = drawn.map(|i| i.bbox).reduce(Aabb::union);
        if joined {
            self.results.clear();
            self.results_bounds = None;
            let replaced = self.replaced.clone();
            self.add_results(doc, regions, replaced);
        } else if let Some(r) = self.results_bounds {
            self.bounds = Some(self.bounds.map_or(r, |b| b.union(r)));
        }
        Some(Patched { items, joined })
    }

    /// Marks what booleans' results replace and adds the results' strokes
    /// (#602), from the sketch's `regions` and what they replace
    /// ([`locus_doc::Sketcher::replaced`]).
    pub fn add_results(
        &mut self,
        doc: &Document,
        regions: &[locus_region::Region],
        replaced: std::sync::Arc<locus_doc::boolean::Replaced>,
    ) {
        if !doc.booleans().values().any(|b| b.result.is_some()) {
            return;
        }
        self.replaced = replaced;
        self.hidden_sources = hidden_sources(doc, regions, &self.replaced);
        for r in regions {
            let Some(id) = locus_doc::boolean::result_of(doc, &r.key) else {
                continue;
            };
            let (Some(res), Some(layer)) = (
                doc.boolean(id).and_then(|b| b.result.as_ref()),
                locus_doc::regions::layer_of(doc, r),
            ) else {
                continue;
            };
            if doc.layer(layer).is_some_and(|l| !l.visible) {
                continue;
            }
            let loops: Vec<locus_region::Loop> =
                std::iter::once(&r.outer).chain(&r.holes).cloned().collect();
            if let Some(b) = loops
                .iter()
                .filter_map(locus_region::Loop::bbox)
                .reduce(Aabb::union)
            {
                self.bounds = Some(self.bounds.map_or(b, |x| x.union(b)));
                self.results_bounds = Some(self.results_bounds.map_or(b, |x| x.union(b)));
            }
            let paths = loops
                .iter()
                .flat_map(|l| locus_export::pipeline::result_paths(doc, &self.replaced, id, l))
                .collect();
            self.results.push(ResultStroke {
                tag: EntityId::new(id.get()),
                layer,
                style: doc.resolved(res.style.clone()),
                paths,
            });
        }
    }
}

/// The control points left out while only the Béziers in `handles` show
/// theirs.
fn hidden_controls(doc: &Document, handles: &BTreeSet<EntityId>) -> HashSet<EntityId> {
    doc.entities()
        .iter()
        .filter(|(id, _)| !handles.contains(id))
        .filter_map(|(_, e)| match e.geom {
            Geom::Bezier {
                start_ctrl,
                end_ctrl,
                ..
            } => Some([start_ctrl, end_ctrl]),
            _ => None,
        })
        .flatten()
        .collect()
}

/// How each point of the Béziers in `handles` is drawn.
fn handle_roles(doc: &Document, handles: &BTreeSet<EntityId>) -> HashMap<EntityId, Handle> {
    let mut handle_of = HashMap::new();
    for id in handles {
        if let Some(Geom::Bezier {
            start,
            start_ctrl,
            end_ctrl,
            end,
        }) = doc.entity(*id).map(|e| &e.geom)
        {
            for a in [start, end] {
                handle_of.entry(*a).or_insert(Handle::Anchor);
            }
            for c in [start_ctrl, end_ctrl] {
                handle_of.insert(*c, Handle::Control);
            }
        }
    }
    handle_of
}

/// Outputs written from their sources rather than solved: offsets and
/// plugin geometry. Pattern copies stay, as they take constraints.
fn derived_points(doc: &Document) -> HashSet<EntityId> {
    doc.recipes()
        .values()
        .filter(|r| {
            matches!(
                r.kind,
                locus_doc::RecipeKind::Offset { .. }
                    | locus_doc::RecipeKind::Generated { .. }
                    | locus_doc::RecipeKind::Modified { .. }
            )
        })
        .flat_map(|r| r.instances().collect::<Vec<_>>())
        .collect()
}

/// The item of a curve or point that draws as `shape`.
#[allow(clippy::too_many_arguments)]
fn curve_item(
    doc: &Document,
    id: EntityId,
    shape: Shape,
    constrained: bool,
    owned: bool,
    derived: bool,
    centre_of: Option<EntityId>,
    handle: Option<Handle>,
) -> Option<Item> {
    let e = doc.entity(id)?;
    let point = matches!(shape, Shape::Point(_));
    Some(Item {
        id,
        shape,
        construction: e.construction,
        locked: doc.layer(e.layer).is_some_and(|l| l.locked),
        constrained,
        owned_point: point && owned,
        derived_point: point && derived,
        centre_of,
        asleep: centre_of.is_some(),
        ends: match e.geom {
            Geom::Line { start, end }
            | Geom::Arc { start, end, .. }
            | Geom::Bezier { start, end, .. } => Some((start, end)),
            _ => None,
        },
        text: false,
        handle: handle.filter(|_| point),
        bbox: shape.bbox(),
    })
}

/// A curve's or point's shape in `doc`; none for text, which is many.
fn shape_of(doc: &Document, id: EntityId, geom: &Geom) -> Option<Shape> {
    match *geom {
        Geom::Text { .. } => None,
        Geom::Point { pos } => Some(Shape::Point(pos)),
        Geom::Line { .. } => doc.line(id).map(Shape::Line),
        Geom::Circle { .. } => doc.circle(id).map(Shape::Circle),
        Geom::Arc { .. } => doc.arc(id).map(Shape::Arc),
        Geom::Bezier { .. } => doc.cubic(id).map(Shape::Cubic),
    }
}

/// The constraint symbols and dimensions of `doc`, where they are drawn.
fn annots_of(doc: &Document, construction: bool, parked: &HashSet<EntityId>) -> Vec<Annot> {
    let mut annots = Vec::new();
    let mut slots: HashMap<EntityId, u8> = HashMap::new();
    for (&cid, c) in doc.constraints() {
        // Nothing marks geometry that isn't drawn: a hidden layer's
        // (#358), or construction geometry while it is hidden.
        let off = |r: &EntityId| {
            doc.entity(*r).is_some_and(|e| {
                (!construction && e.construction) || doc.layer(e.layer).is_some_and(|l| !l.visible)
            })
        };
        if c.references().iter().any(|r| off(r) || parked.contains(r)) {
            continue;
        }
        if let Some(symbol) = glyph_symbol(c) {
            if let Some(&first) = c.references().first()
                && let Some(at) = Scene::anchor(doc, first)
            {
                let slot = slots.entry(first).or_insert(0);
                annots.push(Annot::Glyph {
                    id: cid,
                    at,
                    slot: *slot,
                    symbol,
                });
                *slot = slot.saturating_add(1);
            }
            continue;
        }
        let pos = |id| Scene::anchor(doc, id);
        let dim = c.dimension();
        let kind = match c {
            Constraint::Distance { a, b, .. } => pos(*a)
                .zip(pos(*b))
                .map(|(a, b)| DimKind::Distance { a, b }),
            Constraint::HorizontalDistance { a, b, .. } => pos(*a)
                .zip(pos(*b))
                .map(|(a, b)| DimKind::Horizontal { a, b }),
            Constraint::VerticalDistance { a, b, .. } => pos(*a)
                .zip(pos(*b))
                .map(|(a, b)| DimKind::Vertical { a, b }),
            // Drawn on the edge being measured, not the centreline (#240).
            Constraint::Radius { curve, .. } => {
                curve_centre(doc, *curve).map(|(center, radius)| DimKind::Radius {
                    center,
                    radius: radius - doc.edge_offset(c),
                })
            }
            Constraint::Diameter { curve, .. } => {
                curve_centre(doc, *curve).map(|(center, radius)| DimKind::Diameter {
                    center,
                    radius: radius - doc.edge_offset(c) / 2.0,
                })
            }
            Constraint::Angle { a, .. } => pos(*a).map(|at| DimKind::Angle { at }),
            _ => None,
        };
        if let (Some(kind), Some(dim)) = (kind, dim) {
            annots.push(Annot::Dim {
                id: cid,
                kind,
                value: dim.value,
                driven: dim.driven,
                edge: dim.edge,
            });
        }
    }
    annots
}

fn users_of(doc: &Document, items: &[Item]) -> Users {
    let mut users = Users {
        text_on_path: doc
            .entities()
            .iter()
            .any(|(id, _)| doc.text_path_guide(id).is_some()),
        ..Users::default()
    };
    for (i, item) in items.iter().enumerate() {
        let points = doc.entity(item.id).map(|e| e.geom.point_refs());
        for id in std::iter::once(item.id).chain(points.into_iter().flatten()) {
            users.items.entry(id).or_default().push(i);
        }
    }
    users
}

/// The curves [`Scene::hidden_sources`] holds: those `replaced` whole that
/// bound a source of a joined shape with a hidden outline, and of none whose
/// outline shows.
fn hidden_sources(
    doc: &Document,
    regions: &[locus_region::Region],
    replaced: &locus_doc::boolean::Replaced,
) -> HashSet<EntityId> {
    let live: HashSet<_> = regions
        .iter()
        .filter_map(|r| locus_doc::boolean::result_of(doc, &r.key))
        .collect();
    let (mut hidden, mut shown) = (HashSet::new(), HashSet::new());
    for (id, b) in doc.booleans() {
        let Some(res) = b
            .result
            .as_ref()
            .filter(|r| !r.keep_sources && live.contains(id))
        else {
            continue;
        };
        let of = if doc.resolved(res.style.clone()).stroke_off {
            &mut hidden
        } else {
            &mut shown
        };
        // A source that is another result is keyed by that boolean, whose
        // own sources speak for it.
        of.extend(
            b.targets
                .iter()
                .chain(&b.tools)
                .filter(|k| locus_doc::boolean::result_of(doc, k).is_none())
                .flat_map(|k| &k.bounds)
                .map(|&e| EntityId::new(e)),
        );
    }
    hidden.retain(|e| !shown.contains(e) && replaced.curves.contains(e));
    hidden
}

impl From<locus_doc::boolean::Stretch> for Shape {
    fn from(s: locus_doc::boolean::Stretch) -> Self {
        use locus_doc::boolean::Stretch;
        match s {
            Stretch::Line(l) => Shape::Line(l),
            Stretch::Arc(a) => Shape::Arc(a),
            Stretch::Cubic(c) => Shape::Cubic(c),
        }
    }
}

/// What text on a path leaves behind (#416): the construction baseline the
/// Text tool drew from its anchor, and the anchor and direction points when
/// nothing else uses them. They keep the text's own placement, where Detach
/// puts it back, so they are parked out of sight (not drawn, picked or
/// marked) while the text is bound; the guide on the path replaces them.
/// A text whose path is broken is drawn at its anchor and parks nothing.
fn parked_baselines(doc: &Document) -> HashSet<EntityId> {
    let mut users: HashMap<EntityId, Vec<EntityId>> = HashMap::new();
    for (id, e) in doc.entities().iter() {
        for p in e.geom.point_refs() {
            users.entry(p).or_default().push(id);
        }
    }
    let mut out = HashSet::new();
    for (id, e) in doc.entities().iter() {
        let Geom::Text { anchor, dir, .. } = e.geom else {
            continue;
        };
        if doc.text_path_guide(id).is_none() {
            continue;
        }
        let ends = [anchor, dir];
        let baselines: Vec<EntityId> = users
            .get(&anchor)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&l| {
                doc.entity(l).is_some_and(|le| {
                    le.construction
                        && matches!(le.geom, Geom::Line { start, end }
                            if ends.contains(&start) && ends.contains(&end) && start != end)
                })
            })
            .collect();
        for p in ends {
            if users
                .get(&p)
                .is_some_and(|u| u.iter().all(|x| *x == id || baselines.contains(x)))
            {
                out.insert(p);
            }
        }
        out.extend(baselines);
    }
    out
}

fn curve_centre(doc: &Document, id: EntityId) -> Option<(Vec2, f64)> {
    doc.circle(id)
        .map(|c| (c.center, c.radius))
        .or_else(|| doc.arc(id).map(|a| (a.center, a.radius())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo;

    fn solved(doc: &Document) -> BTreeSet<EntityId> {
        locus_doc::Sketcher::new(doc.clone())
            .state()
            .fully_constrained
            .clone()
    }

    #[test]
    fn demo_scene_resolves_geometry_and_flags() {
        let doc = demo::sketch();
        let scene = Scene::build(&doc, &solved(&doc), &BTreeSet::new());
        assert_eq!(scene.items.len(), doc.entities().len());
        assert!(scene.items.iter().any(|i| i.construction));
        // The fixed-and-sized hole is the one constrained circle.
        let circles: Vec<_> = scene
            .items
            .iter()
            .filter(|i| matches!(i.shape, Shape::Circle(_)))
            .collect();
        assert_eq!(circles.len(), 1);
        assert!(circles[0].constrained);
        // Glyphs and dimensions were produced from the constraints.
        assert!(
            scene
                .annots
                .iter()
                .any(|a| matches!(a, Annot::Glyph { .. }))
        );
        assert!(scene.annots.iter().any(|a| matches!(a, Annot::Dim { .. })));
        let b = scene.bounds.unwrap_or_else(|| Aabb::from_point(Vec2::ZERO));
        assert!(b.width() > 190.0 && b.height() > 110.0);
    }

    #[test]
    fn demo_sketch_has_no_redundant_or_conflicting_constraints() {
        let s = locus_doc::Sketcher::new(demo::sketch());
        assert!(s.state().converged);
        assert!(s.state().redundant.is_empty() && s.state().conflicts.is_empty());
    }

    #[test]
    fn owned_points_are_flagged_and_free_points_are_not() {
        let scene = Scene::build(&demo::sketch(), &BTreeSet::new(), &BTreeSet::new());
        let free = scene
            .items
            .iter()
            .filter(|i| matches!(i.shape, Shape::Point(_)) && !i.owned_point)
            .count();
        assert_eq!(free, 1);
    }

    #[test]
    fn empty_document_has_no_bounds() {
        let scene = Scene::build(&Document::new(), &BTreeSet::new(), &BTreeSet::new());
        assert!(scene.items.is_empty() && scene.bounds.is_none());
    }

    #[test]
    fn stress_scene_has_thousands_of_curves() {
        let scene = Scene::build(&demo::stress(500), &BTreeSet::new(), &BTreeSet::new());
        let curves = scene
            .items
            .iter()
            .filter(|i| !matches!(i.shape, Shape::Point(_)))
            .count();
        assert!(curves >= 495, "{curves}");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn bezier_handles_show_only_for_listed_curves() {
        use locus_doc::{Command, Editor};
        let mut ed = Editor::new(Document::new());
        let mut add = |geom| {
            ed.apply(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                style: Default::default(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let pt = |x| Geom::Point {
            pos: Vec2::new(x, 0.0),
        };
        let p = [add(pt(0.0)), add(pt(1.0)), add(pt(2.0)), add(pt(3.0))];
        let curve = add(Geom::Bezier {
            start: p[0],
            start_ctrl: p[1],
            end_ctrl: p[2],
            end: p[3],
        });
        let doc = ed.into_document();
        let points = |s: &Scene| {
            s.items
                .iter()
                .filter(|i| matches!(i.shape, Shape::Point(_)))
                .count()
        };
        let hidden = Scene::build(&doc, &BTreeSet::new(), &BTreeSet::new());
        assert_eq!(points(&hidden), 2);
        let shown = Scene::build(&doc, &BTreeSet::new(), &BTreeSet::from([curve]));
        assert_eq!(points(&shown), 4);
        // #470: the shown curve's ends are anchors and its controls are
        // control handles; hidden curves mark nothing.
        let kind =
            |s: &Scene, id: EntityId| s.items.iter().find(|i| i.id == id).and_then(|i| i.handle);
        assert_eq!(kind(&shown, p[0]), Some(Handle::Anchor));
        assert_eq!(kind(&shown, p[1]), Some(Handle::Control));
        assert_eq!(kind(&shown, p[2]), Some(Handle::Control));
        assert_eq!(kind(&shown, p[3]), Some(Handle::Anchor));
        assert!(hidden.items.iter().all(|i| i.handle.is_none()));
    }

    /// A stroke-edge radius is drawn on the edge it measures (#240).
    #[test]
    #[allow(clippy::unwrap_used)]
    fn edge_radius_dimension_is_drawn_on_the_edge() {
        use locus_doc::{Command, CutParams, Edge, LayerProps, Operation, Sketcher};
        let mut s = Sketcher::new(demo::sketch());
        let radius = s
            .document()
            .constraints()
            .iter()
            .find(|(_, c)| matches!(c, Constraint::Radius { .. }))
            .map(|(id, _)| *id)
            .unwrap();
        s.apply(&Command::SetLayerProps {
            id: Document::default_layer(),
            props: LayerProps {
                operation: Some(Operation::Cut(CutParams {
                    kerf_width: 1.0,
                    ..CutParams::default()
                })),
                ..LayerProps::default()
            },
        })
        .unwrap();
        s.apply(&Command::SetDimensionEdge {
            id: radius,
            edge: Edge::Outside,
        })
        .unwrap();
        let doc = s.document();
        let radius_id = radius;
        let scene = Scene::build(doc, &BTreeSet::new(), &BTreeSet::new());
        let Some(Constraint::Radius { curve, .. }) = doc.constraint(radius) else {
            unreachable!()
        };
        let centre_r = doc
            .circle(*curve)
            .map(|c| c.radius)
            .or_else(|| doc.arc(*curve).map(|a| a.radius()))
            .unwrap();
        let (shown, edge) = scene
            .annots
            .iter()
            .find_map(|a| match a {
                Annot::Dim {
                    id,
                    kind: DimKind::Radius { radius, .. },
                    edge,
                    ..
                } if *id == radius_id => Some((*radius, *edge)),
                _ => None,
            })
            .unwrap();
        assert_eq!(edge, Edge::Outside);
        assert!(
            (shown - (centre_r + 0.5)).abs() < 1e-9,
            "{shown} vs {centre_r}"
        );
    }

    /// Constraints show the CONSTRAIN group's symbols, never letters
    /// (#329, owner decision): every glyph names a drawn ribbon icon.
    #[test]
    fn glyphs_are_symbols_with_icons() {
        let scene = Scene::build(&demo::sketch(), &BTreeSet::new(), &BTreeSet::new());
        let mut n = 0;
        for a in &scene.annots {
            if let Annot::Glyph { symbol, .. } = a {
                n += 1;
                assert!(symbol.action.starts_with("constrain."), "{symbol:?}");
                assert!(symbol.name.len() > 2, "a name, not a letter: {symbol:?}");
                assert!(crate::views::icons::has_icon(symbol.action), "{symbol:?}");
            }
        }
        assert!(n > 0);
        for s in [
            Symbol::COINCIDENT,
            Symbol::HORIZONTAL,
            Symbol::VERTICAL,
            Symbol::TANGENT,
        ] {
            assert!(crate::views::icons::has_icon(s.action), "{s:?}");
        }
    }

    /// Handles come and go without the scene being built again (#1041), and
    /// it must be what building it again gives: at one curve, at the most
    /// that show handles and at one past it, on a hidden layer and with
    /// construction off.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn showing_handles_is_the_rebuilt_scene() {
        use crate::state::AppState;
        use locus_doc::{Command, LayerProps};
        let mut doc = Document::new();
        let shown = Document::default_layer();
        let mut editor = locus_doc::Editor::new(std::mem::take(&mut doc));
        let apply = |editor: &mut locus_doc::Editor, cmd: Command| editor.apply(&cmd).unwrap();
        let hidden = apply(
            &mut editor,
            Command::AddLayer {
                name: "hidden".to_owned(),
                colour: [0, 0, 0],
                operation: locus_doc::Operation::Draw,
            },
        )
        .layers[0];
        let add = |editor: &mut locus_doc::Editor, layer, construction, geom| {
            apply(
                editor,
                Command::AddEntity {
                    layer,
                    construction,
                    geom,
                    style: Default::default(),
                },
            )
            .entities[0]
        };
        let mut curves = Vec::new();
        for n in 0..516u32 {
            let layer = if n == 3 { hidden } else { shown };
            let x = f64::from(n % 40) * 12.0;
            let y = f64::from(n / 40) * 12.0;
            let p = [(0.0, 0.0), (3.0, 5.0), (7.0, -5.0), (10.0, 0.0)].map(|(dx, dy)| {
                let pos = Vec2::new(x + dx, y + dy);
                add(&mut editor, layer, false, Geom::Point { pos })
            });
            let geom = Geom::Bezier {
                start: p[0],
                start_ctrl: p[1],
                end_ctrl: p[2],
                end: p[3],
            };
            curves.push(add(&mut editor, layer, n == 5, geom));
        }
        apply(
            &mut editor,
            Command::SetLayerProps {
                id: hidden,
                props: LayerProps {
                    visible: Some(false),
                    ..Default::default()
                },
            },
        );
        // A control point of the first curve, kept selected while it is shown:
        // past the most that show handles it goes, and isn't left selected.
        let Some(Geom::Bezier { start_ctrl, .. }) =
            editor.document().entity(curves[0]).map(|e| e.geom.clone())
        else {
            unreachable!()
        };
        for construction in [true, false] {
            let mut c = AppState::default();
            c.load(editor.document().clone());
            c.view.display.construction = construction;
            c.rebuild();
            // One curve, a few, the most, one too many, many more, one
            // again, none. Curves 3 and 5 are the hidden and the
            // construction one.
            const MOST: usize = crate::state::MAX_HANDLE_BEZIERS;
            let mut dropped = false;
            for take in [0..1, 2..7, 0..MOST, 0..MOST + 1, 0..513, 8..9, 0..0] {
                let say = format!("{take:?}, construction {construction}");
                let mut boxed = curves[take].to_vec();
                let held = c.doc.scene.items.iter().any(|i| i.id == start_ctrl);
                if held {
                    boxed.push(start_ctrl);
                }
                c.selection.items.apply_box(&boxed, Default::default());
                let before = c.selection.items.clone();
                let (stamp, shown) = (c.doc.scene_stamp, c.doc.sketcher.document().clone());
                c.doc
                    .stroke_mesh
                    .get_mut()
                    .refresh(stamp, &shown, &c.doc.scene);
                // Where the handles don't change, nothing is built or
                // patched, so a box round a hidden curve stays as it is.
                let changes = c.wanted_handles() != c.selection.handles;
                c.show_wanted_handles();
                let selected: Vec<_> = c.selection.items.iter().collect();
                dropped |= held && !selected.contains(&start_ctrl);
                assert!(c.view.summary.1.is_none(), "said again: {say}");
                assert_eq!(c.doc.scene_stamp, stamp, "nothing to remake: {say}");
                let got = c.doc.scene.clone();
                // The stroke bands run along the items' new places.
                let mut fresh = crate::views::canvas::StrokeMesh::default();
                fresh.refresh(stamp, &shown, &got);
                let kept = c.doc.stroke_mesh.get_mut().places();
                assert_eq!(kept, fresh.places(), "{say}");
                c.selection.items = before;
                c.rebuild();
                let rebuilt: Vec<_> = c.selection.items.iter().collect();
                if changes {
                    assert_eq!(selected, rebuilt, "{say}");
                }
                assert_eq!(
                    format!("{:?}", got.items),
                    format!("{:?}", c.doc.scene.items),
                    "{say}"
                );
                assert_eq!(got.bounds, c.doc.scene.bounds, "{say}");
                c.doc.scene = got;
            }
            assert!(
                dropped,
                "a selected control point went with its curve's handles"
            );
        }
    }

    /// A drag remakes only what moved (#732): after every movement the scene
    /// must be what building it again gives. A chain of fixed-length lines
    /// carries a drag far from the pointer, two circles make a joined shape,
    /// and the drags move points and centres in and out of its way.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_patched_scene_is_the_rebuilt_one() {
        use crate::state::AppState;
        use locus_doc::{Command, Dimension};
        let mut c = AppState::default();
        c.load(Document::new());
        let layer = c.active_layer();
        let add = |c: &mut AppState, geom| {
            let id = EntityId::new(c.doc.sketcher.document().next_id());
            assert!(c.apply_reporting(&Command::AddEntity {
                layer,
                construction: false,
                geom,
                style: Default::default(),
            }));
            id
        };
        let point = |c: &mut AppState, x, y| {
            add(
                c,
                Geom::Point {
                    pos: Vec2::new(x, y),
                },
            )
        };
        let mut dragged = Vec::new();
        for (x, radius) in [(0.0, 10.0), (12.0, 10.0)] {
            let center = point(&mut c, x, 0.0);
            add(&mut c, Geom::Circle { center, radius });
            dragged.push(center);
        }
        let chain: Vec<EntityId> = (0..8)
            .map(|k| {
                point(
                    &mut c,
                    -60.0 + 9.0 * f64::from(k),
                    30.0 + f64::from(k % 2) * 4.0,
                )
            })
            .collect();
        for w in chain.windows(2) {
            add(
                &mut c,
                Geom::Line {
                    start: w[0],
                    end: w[1],
                },
            );
            let length = c
                .doc
                .sketcher
                .document()
                .point_pos(w[0])
                .unwrap()
                .distance(c.doc.sketcher.document().point_pos(w[1]).unwrap());
            assert!(c.apply_reporting(&Command::AddConstraint {
                constraint: Constraint::Distance {
                    a: w[0],
                    b: w[1],
                    dim: Dimension::driving(length),
                },
            }));
        }
        dragged.extend([chain[0], chain[7], chain[3]]);
        let start = point(&mut c, 40.0, -20.0);
        let start_ctrl = point(&mut c, 45.0, -5.0);
        let end_ctrl = point(&mut c, 55.0, -35.0);
        let end = point(&mut c, 60.0, -20.0);
        add(
            &mut c,
            Geom::Bezier {
                start,
                start_ctrl,
                end_ctrl,
                end,
            },
        );
        dragged.extend([start, end]);
        let targets = c.doc.sketcher.regions().iter().map(|r| r.key.clone());
        let targets: Vec<_> = targets.collect();
        assert!(targets.len() > 1, "the circles overlap");
        assert!(c.apply_reporting(&Command::AddBoolean {
            boolean: locus_doc::boolean::Boolean {
                op: locus_region::BoolOp::Union,
                targets: vec![targets[0].clone()],
                tools: targets[1..].to_vec(),
                result: Some(locus_doc::boolean::BooleanResult {
                    style: Default::default(),
                    keep_sources: false,
                    fill_over: false,
                }),
                follow: None,
                picked: None,
                old_search: false,
            },
        }));
        assert!(!c.doc.scene.results.is_empty(), "a joined shape to keep");

        // The stroke bands as drawn, some as triangles, some as hairlines.
        let bands = |c: &AppState, m: &mut crate::views::canvas::StrokeMesh| {
            m.refresh(c.doc.scene_stamp, c.doc.sketcher.document(), &c.doc.scene);
            m.drawn_at(2.0)
        };
        let _ = bands(&c, &mut c.doc.stroke_mesh.borrow_mut());
        let mut patched_bands = 0;
        let mut patched_frames = 0;
        for (n, &id) in dragged.iter().enumerate() {
            let from = c.doc.sketcher.document().point_pos(id).unwrap();
            assert!(c.begin_drag(id, from));
            for k in 1..=6 {
                let step = Vec2::new(3.0 * (n % 3) as f64 - 2.0, 2.5) * f64::from(k);
                let f = c.doc.sketcher.drag_to(from + step).unwrap();
                c.rebuild_moved(&f.moved);
                patched_bands += usize::from(c.doc.stroke_mesh.borrow().is_of(c.doc.scene_stamp));
                let got_bands = bands(&c, &mut c.doc.stroke_mesh.borrow_mut());
                patched_frames += usize::from(c.doc.scene.users.is_some());
                let patched = c.doc.scene.clone();
                c.rebuild();
                let fresh = bands(&c, &mut Default::default());
                let built = std::mem::replace(&mut c.doc.scene, patched);
                // The app's bands up to date again, as a frame leaves them.
                let _ = bands(&c, &mut c.doc.stroke_mesh.borrow_mut());
                let got = &c.doc.scene;
                let say = format!("drag {n}, movement {k}");
                assert_eq!(got_bands, fresh, "{say}");
                assert_eq!(
                    format!("{:?}", got.items),
                    format!("{:?}", built.items),
                    "{say}"
                );
                assert_eq!(
                    format!("{:?}", got.annots),
                    format!("{:?}", built.annots),
                    "{say}"
                );
                assert_eq!(got.bounds, built.bounds, "{say}");
                assert_eq!(got.results, built.results, "{say}");
                assert_eq!(got.replaced, built.replaced, "{say}");
                assert_eq!(got.hidden_sources, built.hidden_sources, "{say}");
                assert_eq!(got.unstroked, built.unstroked, "{say}");
            }
            c.finish_drag(false).unwrap();
        }
        assert!(patched_frames > 30, "patched only {patched_frames} frames");
        // The chain's and the curve's; the circles' join makes all again.
        assert!(
            patched_bands >= 30,
            "patched the bands of only {patched_bands}"
        );
    }
}

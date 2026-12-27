// SPDX-License-Identifier: AGPL-3.0-or-later

//! An offset of a joined shape follows it (#939; SPEC §6.2, §11).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use locus_doc::boolean::BooleanResult;
use locus_doc::recipe::RecipeKind;
use locus_doc::region_fill::RegionFill;
use locus_doc::style::{Fill, Stroke};
use locus_doc::{Boolean, Command, Document, EntityId, Geom, RecipeId, Sketcher};
use locus_geom::Vec2;
use locus_region::{BoolOp, RegionKey};

fn add(s: &mut Sketcher, geom: Geom) -> EntityId {
    s.apply(&Command::AddEntity {
        layer: Document::default_layer(),
        construction: false,
        style: Default::default(),
        geom,
    })
    .unwrap()
    .entities[0]
}

fn pt(s: &mut Sketcher, x: f64, y: f64) -> EntityId {
    add(
        s,
        Geom::Point {
            pos: Vec2::new(x, y),
        },
    )
}

/// A circle and its centre point.
fn circle(s: &mut Sketcher, x: f64, radius: f64) -> (EntityId, EntityId) {
    let center = pt(s, x, 0.0);
    (add(s, Geom::Circle { center, radius }), center)
}

fn union(s: &mut Sketcher, targets: Vec<RegionKey>) -> locus_doc::BooleanId {
    s.apply(&Command::AddBoolean {
        boolean: Boolean {
            op: BoolOp::Union,
            targets,
            tools: Vec::new(),
            result: Some(BooleanResult {
                style: Default::default(),
                keep_sources: false,
                fill_over: false,
            }),
            follow: None,
            picked: None,
        },
    })
    .unwrap()
    .booleans[0]
}

/// The offset's curves' radii, smallest first.
fn radii(s: &Sketcher, id: RecipeId) -> Vec<f64> {
    let doc = s.document();
    let r = doc.recipe(id).unwrap();
    let mut out: Vec<f64> = r
        .instances()
        .filter_map(|e| match doc.entity(e)?.geom {
            Geom::Circle { radius, .. } => Some(radius),
            _ => None,
        })
        .collect();
    out.sort_by(f64::total_cmp);
    out
}

/// A ring (10 and 4 mm circles) joined to itself, offset 1 mm outwards:
/// (sketcher, outer circle, its centre, recipe).
fn offset_ring() -> (Sketcher, EntityId, EntityId, RecipeId) {
    let mut s = Sketcher::new(Document::new());
    let (outer, centre) = circle(&mut s, 0.0, 10.0);
    add(
        &mut s,
        Geom::Circle {
            center: centre,
            radius: 4.0,
        },
    );
    // The band between the two circles only.
    let ring = s
        .regions()
        .iter()
        .find(|r| r.contains(Vec2::new(7.0, 0.0)))
        .unwrap()
        .key
        .clone();
    let of = union(&mut s, vec![ring]);
    let id = s
        .apply(&Command::AddRecipe {
            kind: RecipeKind::Offset {
                distance: 1.0,
                sharp: true,
                expr: None,
                of: Some(of),
            },
            sources: Vec::new(),
        })
        .unwrap()
        .recipes[0];
    (s, outer, centre, id)
}

#[test]
fn every_outline_is_offset_and_follows_in_one_undo_step() {
    let (mut s, outer, centre, id) = offset_ring();
    assert_eq!(radii(&s, id), [3.0, 11.0]);
    let before = s.document().clone();
    s.apply(&Command::ModifyEntity {
        id: outer,
        geom: Geom::Circle {
            center: centre,
            radius: 20.0,
        },
    })
    .unwrap();
    assert_eq!(radii(&s, id), [3.0, 21.0]);
    let after = s.document().clone();
    s.undo().unwrap();
    assert_eq!(s.document(), &before);
    s.redo().unwrap();
    assert_eq!(s.document(), &after);
}

/// Without its hole the ring is a disc, though the old offset of the hole
/// still lies in it when the shape looks for its sources.
#[test]
fn a_deleted_hole_leaves_one_outline() {
    let (mut s, _, _, id) = offset_ring();
    let inner = s
        .document()
        .entities()
        .iter()
        .find_map(|(e, x)| {
            matches!(x.geom, Geom::Circle { radius, .. } if radius == 4.0).then_some(e)
        })
        .unwrap();
    s.apply(&Command::DeleteEntity { id: inner }).unwrap();
    assert_eq!(radii(&s, id), [11.0]);
}

#[test]
fn with_no_shape_the_last_copies_stay_and_say_why() {
    let (mut s, outer, _, id) = offset_ring();
    let inner = s
        .document()
        .entities()
        .iter()
        .find_map(|(e, x)| {
            matches!(x.geom, Geom::Circle { radius, .. } if radius == 4.0).then_some(e)
        })
        .unwrap();
    s.apply(&Command::DeleteEntity { id: inner }).unwrap();
    s.apply(&Command::DeleteEntity { id: outer }).unwrap();
    assert_eq!(radii(&s, id), [11.0]);
    assert!(s.editor().recipe_failures().contains_key(&id));
}

/// An offset drawn inside the shape is no hole of it, and doesn't move it.
#[test]
fn an_inward_offset_leaves_its_shape_alone() {
    for fill_over in [false, true] {
        let mut s = Sketcher::new(Document::new());
        let (disc, centre) = circle(&mut s, 0.0, 10.0);
        let key = s.regions()[0].key.clone();
        let of = union(&mut s, vec![key]);
        let mut b = s.document().boolean(of).unwrap().clone();
        b.result.as_mut().unwrap().fill_over = fill_over;
        s.apply(&Command::EditBoolean { id: of, boolean: b })
            .unwrap();
        let id = s
            .apply(&Command::AddRecipe {
                kind: RecipeKind::Offset {
                    distance: -2.0,
                    sharp: true,
                    expr: None,
                    of: Some(of),
                },
                sources: Vec::new(),
            })
            .unwrap()
            .recipes[0];
        for radius in [10.0, 14.0, 6.0, 9.0] {
            s.apply(&Command::ModifyEntity {
                id: disc,
                geom: Geom::Circle {
                    center: centre,
                    radius,
                },
            })
            .unwrap();
            assert_eq!(radii(&s, id), [radius - 2.0], "fill over {fill_over}");
            let area = s.boolean_results()[&of].as_ref().unwrap().area();
            let whole = core::f64::consts::PI * radius * radius;
            assert!((area - whole).abs() < 1e-6, "{area} for {radius}");
        }
        assert!(s.editor().recipe_failures().is_empty());
    }
}

/// The colour of each of the offset's circles.
fn strokes(s: &Sketcher, id: RecipeId) -> Vec<Stroke> {
    let doc = s.document();
    doc.recipe(id)
        .unwrap()
        .instances()
        .filter_map(|e| doc.entity(e))
        .filter(|e| matches!(e.geom, Geom::Circle { .. }))
        .map(|e| e.style.stroke)
        .collect()
}

fn recolour(s: &mut Sketcher, rgb: [u8; 3]) {
    let (&id, b) = s.document().booleans().iter().next().unwrap();
    let mut result = b.result.clone().unwrap();
    result.style.stroke = Stroke::Colour(rgb);
    s.apply(&Command::SetBooleanResult {
        id,
        result: Some(result),
    })
    .unwrap();
}

#[test]
fn include_style_follows_the_shape() {
    let (mut s, _, _, id) = offset_ring();
    let red = Stroke::Colour([200, 0, 0]);
    recolour(&mut s, [200, 0, 0]);
    assert!(strokes(&s, id).iter().all(|c| *c == Stroke::ByLayer));
    for style in [true, false, true] {
        s.apply(&Command::SetRecipeInclude {
            id,
            fill: false,
            style,
        })
        .unwrap();
        let want = if style { red } else { Stroke::ByLayer };
        assert_eq!(strokes(&s, id), [want, want]);
    }
    recolour(&mut s, [0, 0, 200]);
    let blue = Stroke::Colour([0, 0, 200]);
    assert_eq!(strokes(&s, id), [blue, blue]);
}

#[test]
fn include_region_fill_follows_the_shape() {
    let mut s = Sketcher::new(Document::new());
    circle(&mut s, 0.0, 10.0);
    let key = s.regions()[0].key.clone();
    let of = union(&mut s, vec![key]);
    let id = s
        .apply(&Command::AddRecipe {
            kind: RecipeKind::Offset {
                distance: -2.0,
                sharp: true,
                expr: None,
                of: Some(of),
            },
            sources: Vec::new(),
        })
        .unwrap()
        .recipes[0];
    s.apply(&Command::SetRecipeInclude {
        id,
        fill: true,
        style: false,
    })
    .unwrap();
    let shape = RegionKey {
        bounds: vec![of.get()],
        index: 0,
    };
    let inside_offset = |s: &Sketcher| {
        let i = s
            .regions()
            .iter()
            .position(|r| {
                r.key.bounds.iter().all(|b| {
                    s.document()
                        .recipe(id)
                        .unwrap()
                        .instances()
                        .any(|e| e.get() == *b)
                })
            })
            .unwrap();
        s.region_fills()[i].as_ref().map(|f| f.fill)
    };
    assert_eq!(inside_offset(&s), None);
    for rgb in [[1, 2, 3], [4, 5, 6]] {
        s.apply(&Command::SetRegionFill {
            regions: vec![shape.clone()],
            fill: Some(RegionFill {
                fill: Fill::Colour(rgb),
                opacity: 1.0,
                gradient: None,
            }),
        })
        .unwrap();
        assert_eq!(inside_offset(&s), Some(Fill::Colour(rgb)));
    }
}

#[test]
fn the_offset_goes_with_its_shape_and_undo_brings_it_back() {
    let (mut s, _, _, id) = offset_ring();
    let (&of, b) = s.document().booleans().iter().next().unwrap();
    let mut plain = b.clone();
    plain.result = None;
    let before = s.document().clone();
    let copies: Vec<EntityId> = before.recipe(id).unwrap().instances().collect();
    for cmd in [
        Command::RemoveBoolean { id: of },
        Command::SetBooleanResult {
            id: of,
            result: None,
        },
        Command::EditBoolean {
            id: of,
            boolean: plain,
        },
    ] {
        s.apply(&cmd).unwrap();
        assert!(s.document().recipe(id).is_none(), "{cmd:?}");
        assert!(copies.iter().all(|e| s.document().entity(*e).is_none()));
        s.undo().unwrap();
        assert_eq!(s.document(), &before);
    }
}

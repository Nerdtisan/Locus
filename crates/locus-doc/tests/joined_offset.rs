// SPDX-License-Identifier: AGPL-3.0-or-later

//! An offset of a joined shape follows it (#939; SPEC §6.2, §11).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use locus_doc::boolean::BooleanResult;
use locus_doc::recipe::RecipeKind;
use locus_doc::region_fill::RegionFill;
use locus_doc::style::{Fill, Stroke};
use locus_doc::{Boolean, Command, Constraint, Document, EntityId, Geom, RecipeId, Sketcher};
use locus_geom::Vec2;
use locus_region::{Area, BoolOp, Join, RegionKey};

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
            old_search: false,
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
            // Platforms differ in the last digits.
            Geom::Circle { radius, .. } => Some((radius * 1e9).round() / 1e9),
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
                halftone: None,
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

fn length(s: &Sketcher, id: RecipeId) -> f64 {
    let doc = s.document();
    let at = |p| doc.point_pos(p).unwrap();
    doc.recipe(id)
        .unwrap()
        .instances()
        .filter_map(|e| doc.entity(e))
        .map(|e| match e.geom {
            Geom::Line { start, end } => at(start).distance(at(end)),
            Geom::Circle { radius, .. } => core::f64::consts::TAU * radius,
            Geom::Arc { center, start, end } => {
                let (c, a, b) = (at(center), at(start), at(end));
                let turn = (b - c).y.atan2((b - c).x) - (a - c).y.atan2((a - c).x);
                c.distance(a) * turn.rem_euclid(core::f64::consts::TAU)
            }
            _ => 0.0,
        })
        .sum()
}

/// The offset is the offset of the shape as it is now, and another edit
/// elsewhere writes nothing new.
#[track_caller]
fn check(s: &mut Sketcher, of: locus_doc::BooleanId, id: RecipeId, distance: f64) {
    // With no shape (areas that moved apart, not followed) the last copies
    // stay, and say why.
    if s.boolean_results()[&of].is_err() {
        assert!(s.editor().recipe_failures().contains_key(&id));
        assert!(s.document().recipe(id).unwrap().active > 0);
        return;
    }
    let why = s.editor().recipe_failures();
    assert!(why.is_empty(), "{why:?}");
    let shape: Area = s.boolean_results()[&of].clone().unwrap();
    let want: f64 = locus_region::offset(&shape, distance, Join::Miter { limit: 4.0 })
        .loops
        .iter()
        .flat_map(|l| &l.edges)
        .map(|e| e.seg.length())
        .sum();
    let got = length(s, id);
    assert!(
        (got - want).abs() < 1e-6,
        "offset {got}, the shape's {want}"
    );
    let copies = s.document().recipe(id).unwrap().clone();
    let made: Vec<_> = copies
        .instances()
        .map(|e| s.document().entity(e).cloned())
        .collect();
    pt(s, 500.0, 500.0);
    assert_eq!(s.document().recipe(id), Some(&copies));
    let again: Vec<_> = copies
        .instances()
        .map(|e| s.document().entity(e).cloned())
        .collect();
    assert_eq!(made, again);
}

/// Two 10 mm circles 12 mm apart, joined, offset by `distance`:
/// (sketcher, the circles' centres, the shape, the offset).
fn pair(distance: f64, follow: bool) -> (Sketcher, [EntityId; 2], locus_doc::BooleanId, RecipeId) {
    let mut s = Sketcher::new(Document::new());
    let (_, a) = circle(&mut s, 0.0, 10.0);
    let (_, b) = circle(&mut s, 12.0, 10.0);
    let keys = s.regions().iter().map(|r| r.key.clone()).collect();
    let of = union(&mut s, keys);
    if follow {
        s.apply(&Command::SetBooleanFollow { id: of, on: true })
            .unwrap();
    }
    let id = s
        .apply(&Command::AddRecipe {
            kind: RecipeKind::Offset {
                distance,
                sharp: true,
                expr: None,
                of: Some(of),
            },
            sources: Vec::new(),
        })
        .unwrap()
        .recipes[0];
    (s, [a, b], of, id)
}

fn move_to(s: &mut Sketcher, point: EntityId, x: f64, y: f64) {
    s.apply(&Command::ModifyEntity {
        id: point,
        geom: Geom::Point {
            pos: Vec2::new(x, y),
        },
    })
    .unwrap();
}

#[test]
fn a_union_made_a_subtraction_takes_its_offset_with_it() {
    for distance in [1.0, -1.0] {
        let (mut s, _, of, id) = pair(distance, false);
        check(&mut s, of, id, distance);
        let at = |x: f64| {
            s.regions()
                .iter()
                .filter(|r| {
                    r.contains(Vec2::new(x, 0.0))
                        && locus_doc::boolean::result_of(s.document(), &r.key).is_none()
                })
                .map(|r| r.key.clone())
                .next()
                .unwrap()
        };
        let mut b = s.document().boolean(of).unwrap().clone();
        let lens = at(6.0);
        b.op = BoolOp::Subtract;
        b.targets = vec![at(-6.0), lens.clone()];
        b.tools = vec![at(18.0), lens];
        s.apply(&Command::EditBoolean { id: of, boolean: b })
            .unwrap();
        check(&mut s, of, id, distance);
    }
}

#[test]
fn a_shape_that_splits_in_two_is_offset_in_two() {
    let follow = true;
    {
        for distance in [1.0, -1.0] {
            let (mut s, [_, b], of, id) = pair(distance, follow);
            move_to(&mut s, b, 40.0, 0.0);
            check(&mut s, of, id, distance);
            assert_eq!(
                radii(&s, id),
                [10.0 + distance, 10.0 + distance],
                "follow {follow}"
            );
            move_to(&mut s, b, 12.0, 0.0);
            check(&mut s, of, id, distance);
        }
    }
}

#[test]
fn following_on_and_off_keeps_the_offset_right() {
    for distance in [1.0, -1.0] {
        let (mut s, [_, b], of, id) = pair(distance, true);
        for (on, x) in [(false, 14.0), (true, 9.0), (false, 13.0)] {
            s.apply(&Command::SetBooleanFollow { id: of, on }).unwrap();
            move_to(&mut s, b, x, 1.0);
            check(&mut s, of, id, distance);
        }
    }
}

/// The offset's own lines are good sources for another joined shape.
#[test]
fn a_shape_made_of_the_offset_follows_through() {
    let (mut s, [_, b], of, id) = pair(1.0, false);
    let outline: Vec<u64> = s
        .document()
        .recipe(id)
        .unwrap()
        .instances()
        .map(EntityId::get)
        .collect();
    let keys = s
        .regions()
        .iter()
        .filter(|r| r.key.bounds.iter().all(|c| outline.contains(c)))
        .map(|r| r.key.clone())
        .collect::<Vec<_>>();
    assert!(!keys.is_empty());
    let outer = union(&mut s, keys);
    let second = s
        .apply(&Command::AddRecipe {
            kind: RecipeKind::Offset {
                distance: 2.0,
                sharp: true,
                expr: None,
                of: Some(outer),
            },
            sources: Vec::new(),
        })
        .unwrap()
        .recipes[0];
    check(&mut s, outer, second, 2.0);
    move_to(&mut s, b, 14.0, 0.0);
    check(&mut s, of, id, 1.0);
    check(&mut s, outer, second, 2.0);
}

#[test]
fn many_edits_with_undo_and_redo_stay_in_step() {
    let mut seed = 7_u64;
    let mut next = |n: u64| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) % n
    };
    for (distance, follow) in [(1.5, false), (-1.5, false), (1.5, true), (-1.5, true)] {
        let (mut s, centres, of, id) = pair(distance, follow);
        for _ in 0..40 {
            let before = s.document().clone();
            let which = centres[next(2) as usize];
            let (x, y) = (next(15) as f64, next(7) as f64);
            move_to(&mut s, which, x, y);
            let after = s.document().clone();
            check(&mut s, of, id, distance);
            if next(3) == 0 {
                // The far point `check` added (with a shape), then the move.
                if s.boolean_results()[&of].is_ok() {
                    s.undo().unwrap();
                }
                s.undo().unwrap();
                assert_eq!(s.document().entities(), before.entities());
                s.redo().unwrap();
                assert_eq!(s.document().entities(), after.entities());
            }
        }
    }
}

/// The second look after an edit leaves the solver's analysis alone; it must
/// read the same as one made from scratch.
#[test]
fn the_solve_state_is_right_after_the_offset_is_written() {
    let (mut s, outer, centre, _) = offset_ring();
    s.apply(&Command::ModifyEntity {
        id: outer,
        geom: Geom::Circle {
            center: centre,
            radius: 20.0,
        },
    })
    .unwrap();
    let fresh = Sketcher::new(s.document().clone());
    assert_eq!(s.state(), fresh.state());
}

/// A change made to a drawing with a joined offset.
#[derive(Debug, Clone, Copy)]
enum Edit {
    /// Drag one circle's centre by so much.
    Drag(usize, i32, i32),
    Radius(usize, u32),
    Undo,
    Redo,
    /// Pin a point, or hold the loose line flat.
    Constrain(usize),
    Unconstrain(usize),
}

fn any_edit() -> impl proptest::strategy::Strategy<Value = Edit> {
    use proptest::prelude::*;
    prop_oneof![
        (0usize..2, -12i32..12, -12i32..12).prop_map(|(c, x, y)| Edit::Drag(c, x, y)),
        (0usize..2, 4u32..16).prop_map(|(c, r)| Edit::Radius(c, r)),
        Just(Edit::Undo),
        Just(Edit::Redo),
        (0usize..5).prop_map(Edit::Constrain),
        (0usize..5).prop_map(Edit::Unconstrain),
    ]
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

    /// The looks after an edit that carry sources and write offsets don't run
    /// the solver again (#939); status, degrees of freedom and which lines are
    /// fixed must still read as a fresh analysis of the drawing would.
    #[test]
    fn the_solve_state_matches_a_fresh_one_after_any_edit(
        edits in proptest::collection::vec(any_edit(), 1..12),
    ) {
        let mut s = Sketcher::new(Document::new());
        let circles = [circle(&mut s, 0.0, 10.0), circle(&mut s, 14.0, 8.0)];
        let ends = [pt(&mut s, -30.0, 20.0), pt(&mut s, -5.0, 23.0)];
        let line = add(&mut s, Geom::Line { start: ends[0], end: ends[1] });
        let targets = s.regions().iter().map(|r| r.key.clone()).collect();
        let of = union(&mut s, targets);
        s.apply(&Command::SetBooleanFollow { id: of, on: true }).unwrap();
        s.apply(&Command::AddRecipe {
            kind: RecipeKind::Offset { distance: 1.0, sharp: true, expr: None, of: Some(of) },
            sources: Vec::new(),
        })
        .unwrap();
        let pins = [circles[0].1, circles[1].1, ends[0], ends[1]];
        let mut held = [None; 5];
        for edit in edits {
            // A refusal (nothing to undo, a redundant constraint) changes
            // nothing, and the state must still be right.
            match edit {
                Edit::Drag(c, x, y) => {
                    let centre = circles[c].1;
                    let Some(at) = s.document().point_pos(centre) else { continue };
                    if s.begin_drag(centre).is_ok() {
                        let to = at + Vec2::new(f64::from(x), f64::from(y));
                        let _ = s.drag_to(to);
                        s.end_drag().unwrap();
                    }
                }
                Edit::Radius(c, r) => {
                    let (id, center) = circles[c];
                    let geom = Geom::Circle { center, radius: f64::from(r) };
                    let _ = s.apply(&Command::ModifyEntity { id, geom });
                }
                Edit::Undo => {
                    let _ = s.undo();
                }
                Edit::Redo => {
                    let _ = s.redo();
                }
                Edit::Constrain(n) => {
                    let constraint = pins.get(n).map_or(
                        Constraint::Horizontal { line },
                        |&point| Constraint::Fix { point },
                    );
                    if let Ok(a) = s.apply(&Command::AddConstraint { constraint }) {
                        held[n] = a.constraints.first().copied();
                    }
                }
                Edit::Unconstrain(n) => {
                    if let Some(id) = held[n].take() {
                        let _ = s.apply(&Command::RemoveConstraint { id });
                    }
                }
            }
            let fresh = Sketcher::new(s.document().clone());
            let (now, want) = (s.state(), fresh.state());
            proptest::prop_assert_eq!(now.status, want.status, "after {:?}", edit);
            proptest::prop_assert_eq!(now.dof, want.dof, "after {:?}", edit);
            proptest::prop_assert_eq!(&now.fully_constrained, &want.fully_constrained);
            proptest::prop_assert_eq!(&now.redundant, &want.redundant);
            proptest::prop_assert_eq!(&now.conflicts, &want.conflicts);
        }
    }
}

// SPDX-License-Identifier: AGPL-3.0-or-later

//! What was seen empty stays empty when an edit splits the filled area round
//! it (#1050, SPEC §4).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use locus_doc::boolean::BooleanResult;
use locus_doc::gradient::Gradient;
use locus_doc::halftone::Halftone;
use locus_doc::recipe::RecipeKind;
use locus_doc::region_fill::{RegionFill, resolve};
use locus_doc::{
    Boolean, Command, Constraint, Dimension, Document, EntityId, Geom, LayerId, Operation,
    RegionLinks, Sketcher, modify,
};
use locus_geom::Vec2;
use locus_region::BoolOp;

const RED: [u8; 3] = [200, 0, 0];
const BLUE: [u8; 3] = [0, 0, 200];

fn add_on(layer: LayerId, geom: Geom) -> Command {
    Command::AddEntity {
        layer,
        construction: false,
        style: Default::default(),
        geom,
    }
}

fn add(s: &mut Sketcher, geom: Geom) -> EntityId {
    s.apply(&add_on(Document::default_layer(), geom))
        .unwrap()
        .entities[0]
}

fn point(s: &mut Sketcher, x: f64, y: f64) -> EntityId {
    add(
        s,
        Geom::Point {
            pos: Vec2::new(x, y),
        },
    )
}

/// One command drawing a line, points and all.
fn stroke(s: &Sketcher, layer: LayerId, a: (f64, f64), b: (f64, f64)) -> Command {
    let n = s.document().next_id();
    let p = |(x, y): (f64, f64)| Geom::Point {
        pos: Vec2::new(x, y),
    };
    Command::Compound {
        label: "Paint stroke".to_owned(),
        commands: vec![
            add_on(layer, p(a)),
            add_on(layer, p(b)),
            add_on(
                layer,
                Geom::Line {
                    start: EntityId::new(n),
                    end: EntityId::new(n + 1),
                },
            ),
        ],
    }
}

/// A line; its start, end and own id.
fn line(s: &mut Sketcher, a: (f64, f64), b: (f64, f64)) -> [EntityId; 3] {
    let cmd = stroke(s, Document::default_layer(), a, b);
    let ids = s.apply(&cmd).unwrap().entities;
    [ids[0], ids[1], ids[2]]
}

/// The line that crosses the plate and a hole in its middle.
fn across(s: &mut Sketcher) -> [EntityId; 3] {
    line(s, (-5.0, 15.0), (45.0, 15.0))
}

fn rect(s: &mut Sketcher) {
    let p = [(0.0, 0.0), (40.0, 0.0), (40.0, 30.0), (0.0, 30.0)].map(|(x, y)| point(s, x, y));
    for i in 0..4 {
        add(
            s,
            Geom::Line {
                start: p[i],
                end: p[(i + 1) % 4],
            },
        );
    }
}

fn circle(s: &mut Sketcher, x: f64, y: f64, radius: f64) -> EntityId {
    let center = point(s, x, y);
    add(s, Geom::Circle { center, radius })
}

/// Fills the region holding (`x`, `y`).
fn fill(s: &mut Sketcher, x: f64, y: f64, colour: [u8; 3]) {
    let key = s
        .regions()
        .iter()
        .find(|r| r.contains(Vec2::new(x, y)))
        .unwrap()
        .key
        .clone();
    s.apply(&Command::SetRegionFill {
        regions: vec![key],
        fill: Some(RegionFill::colour(colour)),
    })
    .unwrap();
}

/// The colour seen at (`x`, `y`).
fn seen(s: &Sketcher, x: f64, y: f64) -> Option<[u8; 3]> {
    let regions = s.regions();
    let fills = resolve(s.document(), regions);
    regions
        .iter()
        .zip(&fills)
        .find(|(r, _)| r.contains(Vec2::new(x, y)))
        .and_then(|(_, f)| f.as_ref())
        .and_then(RegionFill::painted)
}

/// A filled plate with an empty hole of radius 6 about (20, 15).
fn ring() -> (Sketcher, EntityId) {
    let mut s = Sketcher::new(Document::new());
    rect(&mut s);
    let hole = circle(&mut s, 20.0, 15.0, 6.0);
    fill(&mut s, 2.0, 2.0, RED);
    (s, hole)
}

/// Both halves of the hole empty, both halves of the ring filled.
fn assert_ring_split(s: &Sketcher) {
    assert_eq!(seen(s, 20.0, 18.0), None, "upper half of the hole");
    assert_eq!(seen(s, 20.0, 12.0), None, "lower half of the hole");
    assert_eq!(seen(s, 2.0, 25.0), Some(RED), "upper ring");
    assert_eq!(seen(s, 2.0, 5.0), Some(RED), "lower ring");
}

/// The file as saved, less the next free id, which no undo gives back.
fn saved(s: &Sketcher) -> String {
    let text = locus_doc::file::save(s.document()).unwrap();
    text.lines()
        .filter(|l| !l.trim_start().starts_with("next_id:"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_line_across_a_ring_leaves_the_hole_empty() {
    let (mut s, _) = ring();
    across(&mut s);
    assert_ring_split(&s);
}

#[test]
fn a_circle_drawn_after_the_fill_is_empty_and_stays_so() {
    let mut s = Sketcher::new(Document::new());
    rect(&mut s);
    fill(&mut s, 2.0, 2.0, RED);
    circle(&mut s, 20.0, 15.0, 6.0);
    assert_eq!(seen(&s, 20.0, 15.0), None, "before the line");
    across(&mut s);
    assert_ring_split(&s);
}

#[test]
fn two_holes_stay_empty() {
    let mut s = Sketcher::new(Document::new());
    rect(&mut s);
    circle(&mut s, 10.0, 15.0, 4.0);
    circle(&mut s, 30.0, 15.0, 4.0);
    fill(&mut s, 2.0, 2.0, RED);
    across(&mut s);
    for x in [10.0, 30.0] {
        assert_eq!(seen(&s, x, 17.0), None);
        assert_eq!(seen(&s, x, 13.0), None);
    }
    assert_eq!(seen(&s, 20.0, 17.0), Some(RED));
    assert_eq!(seen(&s, 20.0, 13.0), Some(RED));
}

#[test]
fn a_filled_shape_in_the_hole_keeps_its_fill_and_the_band_stays_empty() {
    let (mut s, _) = ring();
    circle(&mut s, 20.0, 15.0, 2.0);
    fill(&mut s, 20.0, 15.0, BLUE);
    across(&mut s);
    assert_eq!(seen(&s, 20.0, 16.0), Some(BLUE));
    assert_eq!(seen(&s, 20.0, 14.0), Some(BLUE));
    assert_eq!(seen(&s, 20.0, 19.0), None);
    assert_eq!(seen(&s, 20.0, 11.0), None);
    assert_eq!(seen(&s, 2.0, 25.0), Some(RED));
}

#[test]
fn a_second_line_and_a_line_moved_off_keep_the_hole_empty() {
    let (mut s, _) = ring();
    let [a, b, _] = across(&mut s);
    line(&mut s, (20.0, -5.0), (20.0, 35.0));
    for (x, y) in [(18.0, 17.0), (22.0, 17.0), (18.0, 13.0), (22.0, 13.0)] {
        assert_eq!(seen(&s, x, y), None, "({x}, {y})");
    }
    assert_eq!(seen(&s, 2.0, 25.0), Some(RED));
    assert_eq!(seen(&s, 38.0, 5.0), Some(RED));
    s.undo().unwrap();
    // Dragged above the plate, its ends one after the other.
    for p in [a, b] {
        let x = s.document().point_pos(p).unwrap().x;
        s.begin_drag(p).unwrap();
        s.drag_to(Vec2::new(x, 40.0)).unwrap();
        s.end_drag().unwrap();
    }
    assert_eq!(seen(&s, 20.0, 15.0), None, "the whole hole");
    assert_eq!(seen(&s, 2.0, 2.0), Some(RED));
}

#[test]
fn a_line_taken_away_gives_the_ring_back_and_a_hole_taken_away_fills() {
    let (mut s, hole) = ring();
    let [_, _, l] = across(&mut s);
    s.apply(&Command::DeleteEntity { id: l }).unwrap();
    assert_eq!(seen(&s, 20.0, 15.0), None);
    assert_eq!(seen(&s, 2.0, 2.0), Some(RED));
    across(&mut s);
    assert_ring_split(&s);
    s.apply(&Command::DeleteEntity { id: hole }).unwrap();
    assert_eq!(seen(&s, 20.0, 18.0), Some(RED));
    assert_eq!(seen(&s, 20.0, 12.0), Some(RED));
    s.undo().unwrap();
    assert_ring_split(&s);
}

#[test]
fn undo_redo_and_a_reload_are_exact() {
    let (mut s, _) = ring();
    let before = saved(&s);
    let cmd = stroke(&s, Document::default_layer(), (-5.0, 15.0), (45.0, 15.0));
    s.apply(&cmd).unwrap();
    let after = saved(&s);
    s.undo().unwrap();
    assert_eq!(saved(&s), before);
    s.redo().unwrap();
    assert_eq!(saved(&s), after);
    let file = locus_doc::file::save(s.document()).unwrap();
    let loaded = Sketcher::new(locus_doc::file::load(&file).unwrap());
    assert_eq!(saved(&loaded), after);
    assert_ring_split(&loaded);
}

#[test]
fn what_was_painted_stays_painted() {
    // A shape across the outline, and one drawn in an area already split.
    let mut s = Sketcher::new(Document::new());
    rect(&mut s);
    fill(&mut s, 2.0, 2.0, RED);
    circle(&mut s, 40.0, 15.0, 6.0);
    assert_eq!(seen(&s, 37.0, 15.0), Some(RED), "across the outline");
    across(&mut s);
    circle(&mut s, 10.0, 22.0, 4.0);
    assert_eq!(seen(&s, 10.0, 22.0), Some(RED), "drawn after the split");
    line(&mut s, (10.0, -5.0), (10.0, 35.0));
    assert_eq!(seen(&s, 8.0, 22.0), Some(RED));
    assert_eq!(seen(&s, 12.0, 22.0), Some(RED));
}

#[test]
fn a_trim_keeps_the_hole_empty() {
    let (mut s, _) = ring();
    let [_, _, l] = across(&mut s);
    // The part of the line inside the hole goes.
    let plan = modify::trim(s.document(), l, Vec2::new(20.0, 15.0)).unwrap();
    s.apply(&plan.command).unwrap();
    assert_eq!(seen(&s, 20.0, 18.0), None);
    assert_eq!(seen(&s, 20.0, 12.0), None);
    assert_eq!(seen(&s, 2.0, 25.0), Some(RED));
    assert_eq!(seen(&s, 2.0, 5.0), Some(RED));
}

#[test]
fn a_dimension_change_keeps_the_hole_empty() {
    let (mut s, _) = ring();
    let [a, b, _] = line(&mut s, (-5.0, 15.0), (10.0, 15.0));
    assert_eq!(seen(&s, 20.0, 15.0), None);
    let c = s
        .apply(&Command::AddConstraint {
            constraint: Constraint::Distance {
                a,
                b,
                dim: Dimension::driving(15.0),
            },
        })
        .unwrap()
        .constraints[0];
    s.apply(&Command::SetDimension {
        id: c,
        value: 100.0,
    })
    .unwrap();
    assert_ring_split(&s);
}

#[test]
fn cut_by_another_layer_keeps_the_hole_empty() {
    let (mut s, _) = ring();
    let other = s
        .apply(&Command::AddLayer {
            name: "Cutter".to_owned(),
            colour: BLUE,
            operation: Operation::Score,
        })
        .unwrap()
        .layers[0];
    let cmd = stroke(&s, other, (-5.0, 15.0), (45.0, 15.0));
    s.apply(&cmd).unwrap();
    s.apply(&Command::SetLayerRegions {
        id: Document::default_layer(),
        links: RegionLinks {
            cut_by: vec![other],
            knockout_by: Vec::new(),
        },
    })
    .unwrap();
    assert_ring_split(&s);
    s.undo().unwrap();
    assert_eq!(seen(&s, 20.0, 15.0), None);
}

/// Strokes that leave their regions for the pause come out as ones applied
/// at once, and each undoes by itself.
#[test]
fn deferred_strokes_keep_the_hole_empty() {
    let strokes = [
        ((-5.0, 15.0), (45.0, 15.0)),
        ((18.0, -5.0), (18.0, 35.0)),
        ((-5.0, 18.0), (45.0, 18.0)),
    ];
    let run = |deferred: bool| {
        let (mut s, _) = ring();
        let mut states = vec![saved(&s)];
        for (a, b) in strokes {
            let cmd = stroke(&s, Document::default_layer(), a, b);
            if deferred {
                s.apply_deferred(&cmd).unwrap();
                assert!(s.regions_pending());
            } else {
                s.apply(&cmd).unwrap();
            }
            states.push(saved(&s));
        }
        (s, states)
    };
    let (mut s, states) = run(true);
    assert_eq!(states, run(false).1);
    s.settle_regions();
    let holes = [
        (16.0, 16.0),
        (22.0, 16.0),
        (22.0, 19.5),
        (16.0, 12.0),
        (22.0, 12.0),
    ];
    let empty = |s: &Sketcher| {
        for (x, y) in holes {
            assert_eq!(seen(s, x, y), None, "({x}, {y})");
        }
        assert_eq!(seen(s, 2.0, 25.0), Some(RED));
    };
    empty(&s);
    for state in states.iter().rev().skip(1) {
        s.undo().unwrap();
        assert_eq!(&saved(&s), state);
        empty(&s);
    }
    for state in states.iter().skip(1) {
        s.redo().unwrap();
        assert_eq!(&saved(&s), state);
        empty(&s);
    }
}

#[test]
fn a_line_across_a_mirrored_ring_leaves_its_hole_empty() {
    let (mut s, _) = ring();
    let sources: Vec<EntityId> = s
        .document()
        .entities()
        .iter()
        .filter(|(_, e)| !matches!(e.geom, Geom::Point { .. }))
        .map(|(id, _)| id)
        .collect();
    let [a, b, axis] = line(&mut s, (50.0, -30.0), (50.0, 60.0));
    let _ = (a, b);
    s.apply(&Command::SetConstruction {
        entities: vec![axis],
        construction: true,
    })
    .unwrap();
    let mirror = s
        .apply(&Command::AddRecipe {
            kind: RecipeKind::Mirror { axis },
            sources,
        })
        .unwrap()
        .recipes[0];
    s.apply(&Command::SetRecipeInclude {
        id: mirror,
        fill: true,
        style: false,
    })
    .unwrap();
    assert_eq!(seen(&s, 62.0, 2.0), Some(RED), "the copy is filled");
    assert_eq!(seen(&s, 80.0, 15.0), None, "and its hole is not");
    line(&mut s, (55.0, 15.0), (105.0, 15.0));
    assert_eq!(seen(&s, 80.0, 18.0), None);
    assert_eq!(seen(&s, 80.0, 12.0), None);
    assert_eq!(seen(&s, 62.0, 25.0), Some(RED));
    assert_eq!(seen(&s, 62.0, 5.0), Some(RED));
}

/// Every colour among the areas at (`x`, `y`): a joined shape lies over the
/// faces it was made from.
fn colours_at(s: &Sketcher, x: f64, y: f64) -> Vec<[u8; 3]> {
    let regions = s.regions();
    regions
        .iter()
        .zip(resolve(s.document(), regions))
        .filter(|(r, _)| r.contains(Vec2::new(x, y)))
        .filter_map(|(_, f)| f.and_then(|f| f.painted()))
        .collect()
}

/// A joined shape's own fill is not judged here (#1050 changes nothing of
/// it): its hole is as empty after a line across as before.
#[test]
fn a_line_across_a_joined_shape_leaves_it_as_it_was() {
    let mut s = Sketcher::new(Document::new());
    rect(&mut s);
    circle(&mut s, 20.0, 15.0, 6.0);
    let at = |s: &Sketcher, x, y| {
        s.regions()
            .iter()
            .find(|r| r.contains(Vec2::new(x, y)))
            .unwrap()
            .key
            .clone()
    };
    let (outer, disc) = (at(&s, 2.0, 2.0), at(&s, 20.0, 15.0));
    let id = s
        .apply(&Command::AddBoolean {
            boolean: Boolean {
                op: BoolOp::Subtract,
                targets: vec![outer, disc.clone()],
                tools: vec![disc],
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
        .booleans[0];
    s.apply(&Command::SetRegionFill {
        regions: vec![locus_region::RegionKey {
            bounds: vec![id.get()],
            index: 0,
        }],
        fill: Some(RegionFill::colour(RED)),
    })
    .unwrap();
    let points = [(20.0, 18.0), (20.0, 12.0), (2.0, 25.0), (2.0, 5.0)];
    let before: Vec<_> = points.iter().map(|&(x, y)| colours_at(&s, x, y)).collect();
    across(&mut s);
    let after: Vec<_> = points.iter().map(|&(x, y)| colours_at(&s, x, y)).collect();
    println!("JOINED before {before:?} after {after:?}");
    assert_eq!(before, [vec![], vec![], vec![RED], vec![RED]]);
    assert_eq!(after, before);
}

#[test]
fn a_hole_cut_open_leaves_the_merged_piece_painted() {
    let (mut s, hole) = ring();
    across(&mut s);
    let plan = modify::trim(s.document(), hole, Vec2::new(20.0, 21.0)).unwrap();
    s.apply(&plan.command).unwrap();
    assert_eq!(seen(&s, 20.0, 18.0), Some(RED), "one piece with the ring");
    assert_eq!(seen(&s, 2.0, 25.0), Some(RED));
    assert_eq!(seen(&s, 20.0, 12.0), None, "still closed below");
}

#[test]
fn a_hole_in_a_hole_stays_empty() {
    let (mut s, _) = ring();
    circle(&mut s, 20.0, 15.0, 4.0);
    fill(&mut s, 20.0, 15.0, BLUE);
    circle(&mut s, 20.0, 15.0, 2.0);
    across(&mut s);
    for up in [1.0, -1.0] {
        assert_eq!(seen(&s, 20.0, 15.0 + 5.0 * up), None);
        assert_eq!(seen(&s, 20.0, 15.0 + 3.0 * up), Some(BLUE));
        assert_eq!(seen(&s, 20.0, 15.0 + up), None);
    }
    assert_eq!(seen(&s, 2.0, 25.0), Some(RED));
}

#[test]
fn a_gradient_ring_split_leaves_its_hole_empty() {
    let mut s = Sketcher::new(Document::new());
    rect(&mut s);
    circle(&mut s, 20.0, 15.0, 6.0);
    let gradient = RegionFill {
        gradient: Some(Box::new(Gradient::linear_from(RED))),
        ..RegionFill::colour(RED)
    };
    let key = s
        .regions()
        .iter()
        .find(|r| r.contains(Vec2::new(2.0, 2.0)))
        .unwrap()
        .key
        .clone();
    s.apply(&Command::SetRegionFill {
        regions: vec![key],
        fill: Some(gradient.clone()),
    })
    .unwrap();
    across(&mut s);
    assert_ring_split(&s);
    let fills = resolve(s.document(), s.regions());
    let passed = fills.iter().flatten().filter(|f| **f == gradient).count();
    assert_eq!(passed, 2, "both halves of the ring");
}

#[test]
fn a_halftone_ring_split_leaves_its_hole_empty() {
    let mut s = Sketcher::new(Document::new());
    rect(&mut s);
    circle(&mut s, 20.0, 15.0, 6.0);
    let halftone = RegionFill {
        halftone: Some(Box::new(Halftone::default())),
        ..RegionFill::colour(RED)
    };
    let key = s
        .regions()
        .iter()
        .find(|r| r.contains(Vec2::new(2.0, 2.0)))
        .unwrap()
        .key
        .clone();
    s.apply(&Command::SetRegionFill {
        regions: vec![key],
        fill: Some(halftone.clone()),
    })
    .unwrap();
    across(&mut s);
    assert_ring_split(&s);
    let fills = resolve(s.document(), s.regions());
    let passed = fills.iter().flatten().filter(|f| **f == halftone).count();
    assert_eq!(passed, 2, "both halves of the ring");
}

#[test]
fn a_drag_that_brings_a_line_across_keeps_the_hole_empty() {
    let (mut s, _) = ring();
    let [_, b, _] = line(&mut s, (-5.0, 15.0), (10.0, 15.0));
    let before = saved(&s);
    s.begin_drag(b).unwrap();
    s.drag_to(Vec2::new(45.0, 15.0)).unwrap();
    s.end_drag().unwrap();
    assert_ring_split(&s);
    s.undo().unwrap();
    assert_eq!(saved(&s), before);
    s.redo().unwrap();
    assert_ring_split(&s);
}

// SPDX-License-Identifier: AGPL-3.0-or-later

//! Booleans that follow their shapes (#708; SPEC §6.3, §10).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use locus_doc::boolean::BooleanResult;
use locus_doc::region_fill::RegionFill;
use locus_doc::{Boolean, BooleanError, BooleanId, Command, Document, EntityId, Geom, Sketcher};
use locus_geom::Vec2;
use locus_region::{BoolOp, RegionKey};
use std::collections::BTreeSet;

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

struct Rect {
    points: [EntityId; 4],
    lines: [EntityId; 4],
}

fn rect(s: &mut Sketcher, x: f64, y: f64, w: f64, h: f64) -> Rect {
    let points = [(x, y), (x + w, y), (x + w, y + h), (x, y + h)].map(|(x, y)| {
        add(
            s,
            Geom::Point {
                pos: Vec2::new(x, y),
            },
        )
    });
    let lines = [0, 1, 2, 3].map(|i| {
        add(
            s,
            Geom::Line {
                start: points[i],
                end: points[(i + 1) % 4],
            },
        )
    });
    Rect { points, lines }
}

fn move_to(s: &mut Sketcher, r: &Rect, x: f64, y: f64, w: f64, h: f64) {
    let commands = r
        .points
        .iter()
        .zip([(x, y), (x + w, y), (x + w, y + h), (x, y + h)])
        .map(|(id, (x, y))| Command::ModifyEntity {
            id: *id,
            geom: Geom::Point {
                pos: Vec2::new(x, y),
            },
        })
        .collect();
    s.apply(&Command::Compound {
        label: "Move".to_owned(),
        commands,
    })
    .unwrap();
}

fn key_at(s: &Sketcher, x: f64, y: f64) -> RegionKey {
    let q = Vec2::new(x, y);
    s.regions()
        .iter()
        .find(|r| r.contains(q) && locus_doc::boolean::result_of(s.document(), &r.key).is_none())
        .unwrap()
        .key
        .clone()
}

fn shape_at(s: &Sketcher, x: f64, y: f64) -> Vec<RegionKey> {
    s.shapes()
        .grow(&BTreeSet::from([key_at(s, x, y)]))
        .into_iter()
        .collect()
}

fn make(s: &mut Sketcher, op: BoolOp, targets: Vec<RegionKey>, tools: Vec<RegionKey>) -> BooleanId {
    s.apply(&Command::AddBoolean {
        boolean: Boolean {
            op,
            targets,
            tools,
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

fn follow(s: &mut Sketcher, id: BooleanId, on: bool) {
    s.apply(&Command::SetBooleanFollow { id, on }).unwrap();
}

/// The two rectangles of #708, and a whole-shape boolean of them.
fn pair(op: BoolOp) -> (Sketcher, Rect, Rect, BooleanId) {
    let mut s = Sketcher::new(Document::new());
    let a = rect(&mut s, 0.0, 0.0, 40.0, 30.0);
    let b = rect(&mut s, 20.0, 10.0, 40.0, 40.0);
    let (first, second) = (shape_at(&s, 5.0, 5.0), shape_at(&s, 55.0, 45.0));
    let id = make(&mut s, op, first, second);
    (s, a, b, id)
}

/// The result's area, or `None` while it has none.
fn area(s: &Sketcher, id: BooleanId) -> Option<f64> {
    let a = s.boolean_results()[&id].as_ref().ok()?.area();
    Some((a * 1e6).round() / 1e6)
}

const OPS: [BoolOp; 3] = [BoolOp::Subtract, BoolOp::Union, BoolOp::Intersect];

/// The table in #708, with Follow shapes on.
#[test]
fn following_booleans_keep_working_apart() {
    let want = [
        [800.0, 900.0, 1200.0, 800.0],
        [2400.0, 2500.0, 2800.0, 2400.0],
        [400.0, 300.0, 0.0, 400.0],
    ];
    for (op, want) in OPS.into_iter().zip(want) {
        let (mut s, _, b, id) = pair(op);
        follow(&mut s, id, true);
        for (dx, want) in [0.0, 5.0, 100.0, 0.0].into_iter().zip(want) {
            move_to(&mut s, &b, 20.0 + dx, 10.0, 40.0, 40.0);
            assert_eq!(area(&s, id), Some(want), "{op:?} at {dx}");
        }
    }
}

/// The same table with it off: as before #708.
#[test]
fn booleans_of_areas_stop_while_apart() {
    let want = [[800.0, 900.0], [2400.0, 2500.0], [400.0, 300.0]];
    for (op, want) in OPS.into_iter().zip(want) {
        let (mut s, _, b, id) = pair(op);
        assert_eq!(area(&s, id), Some(want[0]));
        move_to(&mut s, &b, 25.0, 10.0, 40.0, 40.0);
        assert_eq!(area(&s, id), Some(want[1]));
        move_to(&mut s, &b, 120.0, 10.0, 40.0, 40.0);
        assert!(matches!(
            &s.boolean_results()[&id],
            Err(BooleanError::MissingRegions(m)) if m.len() == 2
        ));
        move_to(&mut s, &b, 20.0, 10.0, 40.0, 40.0);
        assert_eq!(area(&s, id), Some(want[0]));
    }
}

#[test]
fn single_areas_cannot_follow() {
    let mut s = Sketcher::new(Document::new());
    rect(&mut s, 0.0, 0.0, 40.0, 30.0);
    let b = rect(&mut s, 20.0, 10.0, 40.0, 40.0);
    let targets = vec![key_at(&s, 5.0, 5.0)];
    let tools = vec![key_at(&s, 55.0, 45.0)];
    let id = make(&mut s, BoolOp::Subtract, targets, tools);
    let before = s.document().clone();
    let e = s
        .apply(&Command::SetBooleanFollow { id, on: true })
        .unwrap_err();
    assert!(e.to_string().contains("single areas"), "{e}");
    assert_eq!(s.document(), &before);
    assert_eq!(area(&s, id), Some(800.0));
    move_to(&mut s, &b, 120.0, 10.0, 40.0, 40.0);
    move_to(&mut s, &b, 20.0, 10.0, 40.0, 40.0);
    assert!(s.document().boolean(id).unwrap().follow.is_none());
}

#[test]
fn switching_is_one_step_and_changes_no_result() {
    let (mut s, _, b, id) = pair(BoolOp::Union);
    let before = s.document().clone();
    follow(&mut s, id, true);
    assert_eq!(area(&s, id), Some(2400.0));
    assert_eq!(s.undo().unwrap(), "Follow shapes");
    assert_eq!(s.document(), &before);
    s.redo().unwrap();
    move_to(&mut s, &b, 120.0, 10.0, 40.0, 40.0);
    // Off keeps the areas it has at that moment: the two rectangles.
    follow(&mut s, id, false);
    assert_eq!(area(&s, id), Some(2800.0));
}

#[test]
fn undo_and_redo_of_pulling_apart() {
    let (mut s, _, b, id) = pair(BoolOp::Subtract);
    follow(&mut s, id, true);
    let before = s.document().clone();
    move_to(&mut s, &b, 120.0, 10.0, 40.0, 40.0);
    let apart = s.document().clone();
    s.undo().unwrap();
    assert_eq!(s.document(), &before);
    assert_eq!(area(&s, id), Some(800.0));
    s.redo().unwrap();
    assert_eq!(s.document(), &apart);
    assert_eq!(area(&s, id), Some(1200.0));
}

/// A drag is one step too, and the sources follow when it ends.
#[test]
fn a_drag_follows() {
    let mut s = Sketcher::new(Document::new());
    rect(&mut s, 0.0, 0.0, 40.0, 30.0);
    let c = add(
        &mut s,
        Geom::Point {
            pos: Vec2::new(40.0, 15.0),
        },
    );
    add(
        &mut s,
        Geom::Circle {
            center: c,
            radius: 10.0,
        },
    );
    let (first, second) = (shape_at(&s, 5.0, 5.0), shape_at(&s, 48.0, 15.0));
    let id = make(&mut s, BoolOp::Subtract, first, second);
    follow(&mut s, id, true);
    let before = s.document().clone();
    s.begin_drag(c).unwrap();
    s.drag_to(Vec2::new(150.0, 15.0)).unwrap();
    s.end_drag().unwrap();
    assert_eq!(area(&s, id), Some(1200.0));
    s.undo().unwrap();
    assert_eq!(s.document(), &before);
}

#[test]
fn an_opened_outline_has_no_result_until_it_is_closed_again() {
    let (mut s, a, _, id) = pair(BoolOp::Subtract);
    follow(&mut s, id, true);
    s.apply(&Command::DeleteEntity { id: a.lines[0] }).unwrap();
    assert_eq!(s.boolean_results()[&id], Err(BooleanError::ShapeLost));
    let replaced = locus_doc::boolean::replaced(s.document(), s.regions());
    assert!(replaced.is_empty(), "sources are drawn and exported");
    s.undo().unwrap();
    assert_eq!(area(&s, id), Some(800.0));
}

#[test]
fn a_deleted_shape_has_no_result() {
    let (mut s, _, b, id) = pair(BoolOp::Subtract);
    follow(&mut s, id, true);
    s.apply(&Command::Compound {
        label: "Delete".to_owned(),
        commands: b
            .lines
            .iter()
            .map(|id| Command::DeleteEntity { id: *id })
            .collect(),
    })
    .unwrap();
    assert_eq!(s.boolean_results()[&id], Err(BooleanError::ShapeLost));
    s.undo().unwrap();
    assert_eq!(area(&s, id), Some(800.0));
}

/// An outline that swaps one of its curves for two new ones is found again.
#[test]
fn an_outline_with_new_curves_is_followed() {
    let (mut s, a, b, id) = pair(BoolOp::Subtract);
    follow(&mut s, id, true);
    let mid = Vec2::new(10.0, 0.0);
    let layer = Document::default_layer();
    let next = EntityId::new(s.document().next_id());
    let line = |start, end| Command::AddEntity {
        layer,
        construction: false,
        style: Default::default(),
        geom: Geom::Line { start, end },
    };
    s.apply(&Command::Compound {
        label: "Break".to_owned(),
        commands: vec![
            Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom: Geom::Point { pos: mid },
            },
            line(a.points[0], next),
            line(next, a.points[1]),
            Command::DeleteEntity { id: a.lines[0] },
        ],
    })
    .unwrap();
    assert_eq!(area(&s, id), Some(800.0));
    move_to(&mut s, &b, 120.0, 10.0, 40.0, 40.0);
    assert_eq!(area(&s, id), Some(1200.0));
}

#[test]
fn a_line_across_a_followed_shape_leaves_it_whole() {
    let (mut s, _, b, id) = pair(BoolOp::Subtract);
    follow(&mut s, id, true);
    move_to(&mut s, &b, 120.0, 10.0, 40.0, 40.0);
    let p = [(-5.0, 15.0), (45.0, 15.0)].map(|(x, y)| {
        add(
            &mut s,
            Geom::Point {
                pos: Vec2::new(x, y),
            },
        )
    });
    add(
        &mut s,
        Geom::Line {
            start: p[0],
            end: p[1],
        },
    );
    assert_eq!(area(&s, id), Some(1200.0));
}

/// Holes are the ones there when the shape was picked.
#[test]
fn holes_are_fixed_at_pick_time() {
    let mut s = Sketcher::new(Document::new());
    rect(&mut s, 0.0, 0.0, 100.0, 100.0);
    let hole = rect(&mut s, 10.0, 10.0, 10.0, 10.0);
    rect(&mut s, 200.0, 0.0, 10.0, 10.0);
    let (first, second) = (shape_at(&s, 50.0, 50.0), shape_at(&s, 205.0, 5.0));
    let id = make(&mut s, BoolOp::Union, first, second);
    follow(&mut s, id, true);
    assert_eq!(area(&s, id), Some(10_000.0));
    move_to(&mut s, &hole, 40.0, 40.0, 20.0, 20.0);
    assert_eq!(area(&s, id), Some(9_700.0));
    // One drawn inside afterwards is not a hole.
    rect(&mut s, 70.0, 70.0, 10.0, 10.0);
    assert_eq!(area(&s, id), Some(9_700.0));
    // The picked hole's shape deleted: it fills in.
    s.apply(&Command::Compound {
        label: "Delete".to_owned(),
        commands: hole
            .lines
            .iter()
            .map(|id| Command::DeleteEntity { id: *id })
            .collect(),
    })
    .unwrap();
    assert_eq!(area(&s, id), Some(10_100.0));
}

fn fill_of(s: &Sketcher, id: BooleanId) -> Vec<Option<[u8; 3]>> {
    s.regions()
        .iter()
        .filter(|r| r.key.bounds == [id.get()])
        .map(|r| {
            let fill = s.document().region_fills().get(&r.key);
            fill.and_then(RegionFill::painted)
        })
        .collect()
}

fn paint(s: &mut Sketcher, id: BooleanId) {
    s.apply(&Command::SetRegionFill {
        regions: vec![RegionKey {
            bounds: vec![id.get()],
            index: 0,
        }],
        fill: Some(RegionFill::colour([255, 0, 0])),
    })
    .unwrap();
}

#[test]
fn a_union_keeps_its_fill_when_it_splits_and_rejoins() {
    let (mut s, _, b, id) = pair(BoolOp::Union);
    follow(&mut s, id, true);
    paint(&mut s, id);
    move_to(&mut s, &b, 120.0, 10.0, 40.0, 40.0);
    assert_eq!(fill_of(&s, id), vec![Some([255, 0, 0]); 2]);
    move_to(&mut s, &b, 20.0, 10.0, 40.0, 40.0);
    assert_eq!(fill_of(&s, id), vec![Some([255, 0, 0])]);
}

#[test]
fn an_intersect_keeps_its_fill_while_it_is_empty() {
    let (mut s, _, b, id) = pair(BoolOp::Intersect);
    follow(&mut s, id, true);
    paint(&mut s, id);
    move_to(&mut s, &b, 120.0, 10.0, 40.0, 40.0);
    assert_eq!(area(&s, id), Some(0.0));
    let replaced = locus_doc::boolean::replaced(s.document(), s.regions());
    assert!(replaced.is_empty(), "both shapes are drawn and cut");
    move_to(&mut s, &b, 20.0, 10.0, 40.0, 40.0);
    assert_eq!(fill_of(&s, id), vec![Some([255, 0, 0])]);
}

#[test]
fn a_boolean_of_a_following_result_follows_too() {
    let (mut s, _, b, id) = pair(BoolOp::Union);
    follow(&mut s, id, true);
    rect(&mut s, 0.0, 200.0, 10.0, 10.0);
    let result = RegionKey {
        bounds: vec![id.get()],
        index: 0,
    };
    let other = shape_at(&s, 5.0, 205.0);
    let outer = make(&mut s, BoolOp::Union, vec![result], other);
    follow(&mut s, outer, true);
    assert_eq!(area(&s, outer), Some(2500.0));
    move_to(&mut s, &b, 25.0, 10.0, 40.0, 40.0);
    assert_eq!(area(&s, outer), Some(2600.0));
}

#[test]
fn save_load_save_is_byte_identical_and_still_follows() {
    let (mut s, _, b, id) = pair(BoolOp::Subtract);
    follow(&mut s, id, true);
    let text = locus_doc::file::save(s.document()).unwrap();
    assert!(text.contains("follow: Some("));
    let doc = locus_doc::file::load(&text).unwrap();
    assert_eq!(locus_doc::file::save(&doc).unwrap(), text);
    let mut s = Sketcher::new(doc);
    move_to(&mut s, &b, 120.0, 10.0, 40.0, 40.0);
    assert_eq!(area(&s, id), Some(1200.0));
}

#[test]
fn an_oversized_follow_is_refused() {
    let (mut s, _, _, id) = pair(BoolOp::Union);
    let mut boolean = s.document().boolean(id).unwrap().clone();
    boolean.follow = Some(locus_doc::follow::Follow {
        targets: vec![locus_doc::follow::Source::Shape {
            outline: vec![1; 200_001],
            holes: Vec::new(),
        }],
        tools: Vec::new(),
    });
    assert!(s.apply(&Command::EditBoolean { id, boolean }).is_err());
}

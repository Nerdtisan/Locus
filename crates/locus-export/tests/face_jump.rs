// SPDX-License-Identifier: AGPL-3.0-or-later
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation
)]
//! A fill or a boolean source stays on its own piece when shapes move
//! (#868, SPEC §6.3).

use locus_doc::boolean::{BooleanResult, result_of};
use locus_doc::region_fill::{RegionFill, resolve};
use locus_doc::{
    Boolean, BooleanId, Command, Document, EntityId, Geom, Sketcher, regions::regions,
};
use locus_export::{IssueKind, prepare, validate};
use locus_geom::Vec2;
use locus_region::{BoolOp, Region, RegionKey};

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

fn point(s: &mut Sketcher, x: f64, y: f64) -> EntityId {
    add(
        s,
        Geom::Point {
            pos: Vec2::new(x, y),
        },
    )
}

fn rect(s: &mut Sketcher, [x0, y0, x1, y1]: [f64; 4]) {
    let p = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].map(|(x, y)| point(s, x, y));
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
    add(s, Geom::Circle { center, radius });
    center
}

/// Move every point through `to`, as one command, as the Move and Rotate
/// tools do.
fn transform(s: &mut Sketcher, to: impl Fn(Vec2) -> Vec2) {
    let commands = s
        .document()
        .entities()
        .iter()
        .filter_map(|(id, e)| match e.geom {
            Geom::Point { pos } => Some(Command::ModifyEntity {
                id,
                geom: Geom::Point { pos: to(pos) },
            }),
            _ => None,
        })
        .collect();
    s.apply(&Command::Compound {
        label: "Move".to_owned(),
        commands,
    })
    .unwrap();
}

fn turn(p: Vec2, angle: f64) -> Vec2 {
    let (sin, cos) = angle.sin_cos();
    Vec2::new(p.x * cos - p.y * sin, p.x * sin + p.y * cos)
}

/// The 43 transforms #868 was reproduced with.
fn transforms() -> Vec<Box<dyn Fn(Vec2) -> Vec2>> {
    let mut out: Vec<Box<dyn Fn(Vec2) -> Vec2>> = Vec::new();
    for i in 0..40u32 {
        let by = Vec2::new(f64::from(i) * 13.37 - 251.0, f64::from(i % 7) * 31.9 - 95.3);
        out.push(Box::new(move |p| p + by));
    }
    out.push(Box::new(|p| turn(p, 1.0)));
    out.push(Box::new(|p| turn(p, std::f64::consts::PI)));
    out.push(Box::new(|p: Vec2| Vec2::new(-p.x, p.y)));
    out
}

const RECT: [f64; 4] = [671.05, 8.12, 1142.01, 203.75];
const CENTRE: (f64, f64) = (954.62, -60.28);
const RADIUS: f64 = 166.42;

/// A point of the circle's half below the rectangle.
const OUTSIDE: (f64, f64) = (954.62, -100.0);

fn halves() -> Sketcher {
    let mut s = Sketcher::new(Document::new());
    rect(&mut s, RECT);
    circle(&mut s, CENTRE.0, CENTRE.1, RADIUS);
    s
}

fn at(s: &Sketcher, p: Vec2) -> Region {
    regions(s.document())
        .into_iter()
        .filter(|r| result_of(s.document(), &r.key).is_none() && r.contains(p))
        .min_by(|a, b| a.area().total_cmp(&b.area()))
        .unwrap()
}

fn filled_at(s: &Sketcher) -> Vec<RegionKey> {
    let all = regions(s.document());
    resolve(s.document(), &all)
        .into_iter()
        .zip(all)
        .filter_map(|(f, r)| f.map(|_| r.key))
        .collect()
}

#[test]
fn a_fill_stays_on_its_half_through_every_transform() {
    let outside = Vec2::new(OUTSIDE.0, OUTSIDE.1);
    let mut wrong = Vec::new();
    for (n, to) in transforms().iter().enumerate() {
        let mut s = halves();
        let key = at(&s, outside).key;
        s.apply(&Command::SetRegionFill {
            regions: vec![key.clone()],
            fill: Some(RegionFill::colour([0, 0, 0])),
        })
        .unwrap();
        let fills = s.document().region_fills().clone();
        transform(&mut s, to);
        if filled_at(&s) != vec![at(&s, to(outside)).key] {
            wrong.push(n);
        }
        s.undo().unwrap();
        assert_eq!(s.document().region_fills(), &fills, "undo, transform {n}");
    }
    assert_eq!(wrong, Vec::<usize>::new());
}

fn outside_boolean(s: &mut Sketcher) -> BooleanId {
    let targets = vec![at(s, Vec2::new(OUTSIDE.0, OUTSIDE.1)).key];
    let boolean = Boolean {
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
    };
    s.apply(&Command::AddBoolean { boolean }).unwrap().booleans[0]
}

#[test]
fn a_boolean_keeps_its_half_through_every_transform() {
    let outside = Vec2::new(OUTSIDE.0, OUTSIDE.1);
    let mut wrong = Vec::new();
    for (n, to) in transforms().iter().enumerate() {
        let mut s = halves();
        let id = outside_boolean(&mut s);
        transform(&mut s, to);
        let want = vec![at(&s, to(outside)).key];
        if s.document().boolean(id).unwrap().targets != want {
            wrong.push(n);
        }
    }
    assert_eq!(wrong, Vec::<usize>::new());
}

fn joined(follow: bool) -> (Sketcher, BooleanId, EntityId) {
    let mut s = Sketcher::new(Document::new());
    let (a, b) = ([70.0, 60.0, 250.0, 250.0], [170.0, 160.0, 350.0, 340.0]);
    rect(&mut s, a);
    rect(&mut s, b);
    let keys = |s: &Sketcher, [x0, y0, x1, y1]: [f64; 4]| -> Vec<RegionKey> {
        regions(s.document())
            .into_iter()
            .filter(|r| {
                r.outer.bbox().is_some_and(|b| {
                    b.min.x >= x0 && b.min.y >= y0 && b.max.x <= x1 && b.max.y <= y1
                })
            })
            .map(|r| r.key)
            .collect()
    };
    let boolean = Boolean {
        op: BoolOp::Union,
        targets: keys(&s, a),
        tools: keys(&s, b),
        result: Some(BooleanResult {
            style: Default::default(),
            keep_sources: false,
            fill_over: false,
        }),
        follow: None,
        picked: None,
        old_search: false,
    };
    let id = s.apply(&Command::AddBoolean { boolean }).unwrap().booleans[0];
    s.apply(&Command::SetBooleanFollow { id, on: follow })
        .unwrap();
    let hole = circle(&mut s, 120.0, 120.0, 20.0);
    (s, id, hole)
}

/// The result's area, `None` when the joined shape is broken.
fn result_area(s: &Sketcher, id: BooleanId) -> Option<f64> {
    s.boolean_results()
        .get(&id)?
        .as_ref()
        .ok()
        .map(|a| a.area())
}

const UNION: f64 = 180.0 * 190.0 + 180.0 * 180.0 - 80.0 * 90.0;
const HOLE: f64 = 20.0 * 20.0 * std::f64::consts::PI;

#[test]
fn dragging_a_hole_across_the_outline_does_not_break_the_shape() {
    let (mut s, id, hole) = joined(false);
    assert!((result_area(&s, id).unwrap() - (UNION - HOLE)).abs() < 1e-6);
    s.apply(&Command::ModifyEntity {
        id: hole,
        geom: Geom::Point {
            pos: Vec2::new(80.0, 190.0),
        },
    })
    .unwrap();
    // Across the outline it is no hole inside the shape: the shape is whole.
    assert!((result_area(&s, id).expect("broken") - UNION).abs() < 1e-6);
}

#[test]
fn a_line_drawn_across_later_does_not_change_the_shape() {
    let (mut s, id, _) = joined(false);
    let a = point(&mut s, 40.0, 100.0);
    let b = point(&mut s, 400.0, 330.0);
    add(&mut s, Geom::Line { start: a, end: b });
    let area = result_area(&s, id).expect("broken");
    assert!((area - (UNION - HOLE)).abs() < 1e-6, "{area}");
}

#[test]
fn the_export_checks_name_a_broken_joined_shape() {
    for follow in [true, false] {
        let (mut s, _, _) = joined(follow);
        let checks = |s: &Sketcher| {
            let model = prepare(s.document(), false).model;
            validate(&model)
                .of_kind(IssueKind::BrokenBoolean)
                .map(|i| i.message.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(checks(&s), Vec::<String>::new());
        // Open the first square: the joined shape has nothing to be.
        let side = s
            .document()
            .entities()
            .iter()
            .find(|(_, e)| matches!(e.geom, Geom::Line { .. }))
            .unwrap()
            .0;
        s.apply(&Command::DeleteEntity { id: side }).unwrap();
        let found = checks(&s);
        assert_eq!(found.len(), 1, "follow {follow}");
        assert!(found[0].contains("Union is broken"), "{found:?}");
        assert!(found[0].contains("cut whole"), "{found:?}");
    }
}

/// Only the circle moves, so no transform carries both curves: the sides do.
#[test]
fn a_fill_and_a_source_stay_outside_when_only_the_circle_moves() {
    for dx in [-40.0, -0.5, 0.5, 13.0, 25.0] {
        let mut s = halves();
        let key = at(&s, Vec2::new(OUTSIDE.0, OUTSIDE.1)).key;
        s.apply(&Command::SetRegionFill {
            regions: vec![key],
            fill: Some(RegionFill::colour([0, 0, 0])),
        })
        .unwrap();
        let id = outside_boolean(&mut s);
        let centre = s
            .document()
            .entities()
            .iter()
            .find_map(|(_, e)| match e.geom {
                Geom::Circle { center, .. } => Some(center),
                _ => None,
            })
            .unwrap();
        s.begin_drag(centre).unwrap();
        s.drag_to(Vec2::new(CENTRE.0 + dx, CENTRE.1)).unwrap();
        s.end_drag().unwrap();
        let want = at(&s, Vec2::new(OUTSIDE.0 + dx, OUTSIDE.1)).key;
        assert_eq!(filled_at(&s).first(), Some(&want), "dx {dx}");
        assert_eq!(s.document().boolean(id).unwrap().targets, vec![want]);
    }
}

/// Rectangles, circles and lines on a grid.
#[derive(Debug, Clone)]
enum Drawn {
    Rect([i32; 4]),
    Circle(i32, i32, i32),
    Line([i32; 4]),
}

fn drawn() -> impl proptest::strategy::Strategy<Value = Drawn> {
    use proptest::prelude::*;
    let at = 0i32..8;
    prop_oneof![
        (at.clone(), at.clone(), 1i32..5, 1i32..5).prop_map(|(x, y, w, h)| Drawn::Rect([
            x,
            y,
            x + w,
            y + h
        ])),
        (at.clone(), at.clone(), 1i32..4).prop_map(|(x, y, r)| Drawn::Circle(x, y, r)),
        (at.clone(), at.clone(), at.clone(), at).prop_map(|(a, b, c, d)| Drawn::Line([a, b, c, d])),
    ]
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config {
        cases: std::env::var("PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(256),
        max_global_rejects: 1 << 24,
        ..proptest::test_runner::Config::default()
    })]

    /// Every fill and every picked area stays on its own piece through any
    /// move, turn, mirror or scale.
    #[test]
    fn every_fill_and_source_stays_on_its_piece(
        drawing in proptest::collection::vec(drawn(), 2..5),
        angle in 0.0..std::f64::consts::TAU,
        (dx, dy) in (-500.0..500.0f64, -500.0..500.0f64),
        scale in 0.5..3.0f64,
        mirrored in proptest::bool::ANY,
        picked in 0usize..32,
    ) {
        let mut s = Sketcher::new(Document::new());
        for d in &drawing {
            match *d {
                Drawn::Rect([a, b, c, e]) => rect(&mut s, [a, b, c, e].map(|v| f64::from(v) * 20.0)),
                Drawn::Circle(x, y, r) => {
                    // Off the grid, and no radius a whole number of steps,
                    // so that nothing only touches: at a touch the region
                    // search itself may name other curves after a turn.
                    circle(
                        &mut s,
                        f64::from(x) * 20.0 + 3.1,
                        f64::from(y) * 20.0 + 6.7,
                        f64::from(r) * 19.3 - 0.45,
                    );
                }
                Drawn::Line([a, b, c, e]) => {
                    proptest::prop_assume!((a, b) != (c, e));
                    let p = point(&mut s, f64::from(a) * 20.0 - 2.0, f64::from(b) * 20.0 - 5.0);
                    let q = point(&mut s, f64::from(c) * 20.0 + 1.0, f64::from(e) * 20.0 + 4.0);
                    add(&mut s, Geom::Line { start: p, end: q });
                }
            }
        }
        // With every point on one line, a half turn and a mirror are the
        // same move.
        let points: Vec<Vec2> = s.document().entities().iter().filter_map(|(_, e)| match e.geom {
            Geom::Point { pos } => Some(pos),
            _ => None,
        }).collect();
        proptest::prop_assume!(points.iter().any(|p| {
            let (a, b) = (points[1] - points[0], *p - points[0]);
            (a.x * b.y - a.y * b.x).abs() > 1.0
        }));
        let faces = regions(s.document());
        // Slivers are at the limit of what a region search can tell apart.
        proptest::prop_assume!(!faces.is_empty() && faces.len() <= 200);
        proptest::prop_assume!(faces.iter().all(|r| r.area() > 1.0));
        for (i, r) in faces.iter().enumerate() {
            let fill = RegionFill::colour([i as u8, 1, 2]);
            s.apply(&Command::SetRegionFill { regions: vec![r.key.clone()], fill: Some(fill) }).unwrap();
        }
        let one = &faces[picked % faces.len()];
        let boolean = Boolean {
            op: BoolOp::Union,
            targets: vec![one.key.clone()],
            tools: Vec::new(),
            result: Some(BooleanResult { style: Default::default(), keep_sources: false, fill_over: false }),
            follow: None,
            picked: None,
            old_search: false,
        };
        let id = s.apply(&Command::AddBoolean { boolean }).unwrap().booleans[0];
        let inside = |r: &Region| locus_doc::region_fill::interior_point(r).unwrap();
        let was: Vec<(Vec2, [u8; 3])> = faces
            .iter()
            .enumerate()
            .map(|(i, r)| (inside(r), [i as u8, 1, 2]))
            .collect();
        let at_one = inside(one);
        let to = |p: Vec2| {
            let p = if mirrored { Vec2::new(-p.x, p.y) } else { p };
            turn(p, angle) * scale + Vec2::new(dx, dy)
        };
        // Points and radii in one step, as the Scale tool does.
        let commands = s
            .document()
            .entities()
            .iter()
            .filter_map(|(id, e)| {
                let geom = match e.geom {
                    Geom::Point { pos } => Geom::Point { pos: to(pos) },
                    Geom::Circle { center, radius } => Geom::Circle { center, radius: radius * scale },
                    _ => return None,
                };
                Some(Command::ModifyEntity { id, geom })
            })
            .collect();
        s.apply(&Command::Compound { label: "Move".to_owned(), commands }).unwrap();
        let now = regions(s.document());
        let fills = resolve(s.document(), &now);
        for (p, colour) in was {
            let r = at(&s, to(p));
            let i = now.iter().position(|x| x.key == r.key).unwrap();
            let got = fills[i].as_ref().and_then(RegionFill::painted);
            proptest::prop_assert_eq!(got, Some(colour));
        }
        let targets = &s.document().boolean(id).unwrap().targets;
        let want = at(&s, to(at_one)).key;
        proptest::prop_assert!(targets.contains(&want), "{:?} {:?}", targets, want);
    }
}

/// With Follow shapes off, a shape drawn inside a joined shape is its own
/// area: its fill shows, on the canvas and in exports.
#[test]
fn a_shape_inside_an_unfollowed_union_keeps_its_own_fill() {
    const YELLOW: [u8; 3] = [255, 220, 0];
    const RED: [u8; 3] = [255, 0, 0];
    let mut s = Sketcher::new(Document::new());
    let (a, b) = ([70.0, 60.0, 250.0, 250.0], [170.0, 160.0, 350.0, 340.0]);
    rect(&mut s, a);
    rect(&mut s, b);
    let boolean = Boolean {
        op: BoolOp::Union,
        targets: vec![
            at(&s, Vec2::new(80.0, 70.0)).key,
            at(&s, Vec2::new(200.0, 200.0)).key,
        ],
        tools: vec![
            at(&s, Vec2::new(340.0, 330.0)).key,
            at(&s, Vec2::new(200.0, 200.0)).key,
        ],
        result: Some(BooleanResult {
            style: Default::default(),
            keep_sources: false,
            fill_over: false,
        }),
        follow: None,
        picked: None,
        old_search: false,
    };
    let id = s.apply(&Command::AddBoolean { boolean }).unwrap().booleans[0];
    let fill = |s: &mut Sketcher, key: RegionKey, colour| {
        s.apply(&Command::SetRegionFill {
            regions: vec![key],
            fill: Some(RegionFill::colour(colour)),
        })
        .unwrap();
    };
    let result = |s: &Sketcher| {
        regions(s.document())
            .into_iter()
            .find(|r| result_of(s.document(), &r.key) == Some(id))
            .unwrap()
    };
    let key = result(&s).key;
    fill(&mut s, key, YELLOW);
    circle(&mut s, 120.0, 120.0, 20.0);
    let disc = at(&s, Vec2::new(120.0, 120.0)).key;
    fill(&mut s, disc.clone(), RED);
    assert_eq!(result(&s).holes.len(), 1);
    let all = regions(s.document());
    let red = all.iter().position(|r| r.key == disc).unwrap();
    assert_eq!(
        resolve(s.document(), &all)[red]
            .as_ref()
            .and_then(RegionFill::painted),
        Some(RED)
    );
    let model = prepare(s.document(), false).model;
    let fills: Vec<([u8; 3], usize)> = model
        .fills
        .iter()
        .map(|f| (f.colour, f.paths.len()))
        .collect();
    assert_eq!(fills.len(), 2, "{fills:?}");
    assert!(
        fills.contains(&(YELLOW, 2)) && fills.contains(&(RED, 1)),
        "{fills:?}"
    );
}

/// A ring joined to itself and offset, well clear of everything else, so
/// that a move makes the edit write an offset too (#939).
fn offset_ring_aside(s: &mut Sketcher) {
    let centre = circle(s, 3000.0, 3000.0, 100.0);
    add(
        s,
        Geom::Circle {
            center: centre,
            radius: 40.0,
        },
    );
    let band = at(s, Vec2::new(3070.0, 3000.0)).key;
    let boolean = Boolean {
        op: BoolOp::Union,
        targets: vec![band],
        tools: Vec::new(),
        result: Some(BooleanResult {
            style: Default::default(),
            keep_sources: false,
            fill_over: false,
        }),
        follow: None,
        picked: None,
        old_search: false,
    };
    let of = s.apply(&Command::AddBoolean { boolean }).unwrap().booleans[0];
    s.apply(&Command::AddRecipe {
        kind: locus_doc::recipe::RecipeKind::Offset {
            distance: 10.0,
            sharp: true,
            expr: None,
            of: Some(of),
        },
        sources: Vec::new(),
    })
    .unwrap();
}

/// The second look for faces, made after a joined shape's offset is written,
/// must not move a fill or a source back again (#939).
#[test]
fn an_offset_elsewhere_leaves_fills_and_sources_on_their_halves() {
    let outside = Vec2::new(OUTSIDE.0, OUTSIDE.1);
    let mut wrong = Vec::new();
    for (n, to) in transforms().iter().enumerate() {
        let mut s = halves();
        let id = outside_boolean(&mut s);
        let key = at(&s, outside).key;
        s.apply(&Command::SetRegionFill {
            regions: vec![key],
            fill: Some(RegionFill::colour([0, 0, 0])),
        })
        .unwrap();
        offset_ring_aside(&mut s);
        let driven: Vec<EntityId> = s
            .document()
            .recipes()
            .values()
            .flat_map(|r| r.instances().collect::<Vec<_>>())
            .collect();
        let commands = s
            .document()
            .entities()
            .iter()
            .filter_map(|(e, entity)| match entity.geom {
                Geom::Point { pos } if !driven.contains(&e) => Some(Command::ModifyEntity {
                    id: e,
                    geom: Geom::Point { pos: to(pos) },
                }),
                _ => None,
            })
            .collect();
        s.apply(&Command::Compound {
            label: "Move".to_owned(),
            commands,
        })
        .unwrap();
        let want = at(&s, to(outside)).key;
        let fill = s.document().region_fills().keys().any(|k| *k == want);
        if s.document().boolean(id).unwrap().targets != vec![want] || !fill {
            wrong.push(n);
        }
    }
    assert_eq!(wrong, Vec::<usize>::new());
}

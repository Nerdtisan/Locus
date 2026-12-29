// SPDX-License-Identifier: AGPL-3.0-or-later
#![allow(clippy::unwrap_used, clippy::expect_used)]
#![allow(dead_code)]
//! Every piece keeps its own colour (#870, second round, SPEC §6.3): a
//! piece is what visible lines close off, and a click colours it alone.

use locus_doc::boolean::{BooleanResult, result_of};
use locus_doc::region_fill::RegionFill;
use locus_doc::{
    Boolean, BooleanId, Command, Constraint, Dimension, Document, EngraveMode, EngraveParams,
    EntityId, Geom, LayerId, Operation, Sketcher, regions::regions,
};
use locus_export::{ExportModel, Shape, prepare};
use locus_geom::Vec2;
use locus_region::{BoolOp, RegionKey};

const YELLOW: [u8; 3] = [255, 220, 0];
const RED: [u8; 3] = [255, 0, 0];
const BLUE: [u8; 3] = [0, 0, 255];

fn add_on(s: &mut Sketcher, layer: LayerId, geom: Geom) -> EntityId {
    s.apply(&Command::AddEntity {
        layer,
        construction: false,
        style: Default::default(),
        geom,
    })
    .unwrap()
    .entities[0]
}

fn point(s: &mut Sketcher, layer: LayerId, x: f64, y: f64) -> EntityId {
    add_on(
        s,
        layer,
        Geom::Point {
            pos: Vec2::new(x, y),
        },
    )
}

fn rect(s: &mut Sketcher, layer: LayerId, [x0, y0, x1, y1]: [f64; 4]) {
    let p = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].map(|(x, y)| point(s, layer, x, y));
    for i in 0..4 {
        add_on(
            s,
            layer,
            Geom::Line {
                start: p[i],
                end: p[(i + 1) % 4],
            },
        );
    }
}

/// The circle's centre point.
fn circle(s: &mut Sketcher, layer: LayerId, (x, y): (f64, f64), radius: f64) -> EntityId {
    let center = point(s, layer, x, y);
    add_on(s, layer, Geom::Circle { center, radius });
    center
}

fn face(s: &Sketcher, layer: LayerId, p: (f64, f64)) -> RegionKey {
    regions(s.document())
        .into_iter()
        .filter(|r| {
            result_of(s.document(), &r.key).is_none()
                && locus_doc::regions::layer_of(s.document(), r) == Some(layer)
                && r.contains(Vec2::new(p.0, p.1))
        })
        .min_by(|a, b| a.area().total_cmp(&b.area()))
        .unwrap()
        .key
}

fn fill(s: &mut Sketcher, key: RegionKey, colour: [u8; 3]) {
    s.apply(&Command::SetRegionFill {
        regions: vec![key],
        fill: Some(RegionFill::colour(colour)),
    })
    .unwrap();
}

struct Joined {
    s: Sketcher,
    id: BooleanId,
    layer: LayerId,
}

fn engrave() -> Operation {
    Operation::Engrave(EngraveParams {
        hatch_spacing: 1.0,
        hatch_angle: 0.0,
        mode: EngraveMode::Fill,
        ..Default::default()
    })
}

/// Two overlapping 100 mm squares joined, filled yellow, on a layer doing
/// `operation`.
fn joined(follow: bool, operation: Operation) -> Joined {
    let mut s = Sketcher::new(Document::new());
    let layer = s
        .apply(&Command::AddLayer {
            name: "Art".to_owned(),
            colour: [0, 0, 0],
            operation,
        })
        .unwrap()
        .layers[0];
    rect(&mut s, layer, [0.0, 0.0, 100.0, 100.0]);
    rect(&mut s, layer, [60.0, 60.0, 160.0, 160.0]);
    let both = face(&s, layer, (80.0, 80.0));
    let boolean = Boolean {
        op: BoolOp::Union,
        targets: vec![face(&s, layer, (10.0, 10.0)), both.clone()],
        tools: vec![face(&s, layer, (150.0, 150.0)), both],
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
    let key = RegionKey {
        bounds: vec![id.get()],
        index: 0,
    };
    fill(&mut s, key, YELLOW);
    Joined { s, id, layer }
}

fn fill_over(j: &mut Joined, on: bool) {
    let mut result =
        j.s.document()
            .boolean(j.id)
            .unwrap()
            .result
            .clone()
            .unwrap();
    result.fill_over = on;
    j.s.apply(&Command::SetBooleanResult {
        id: j.id,
        result: Some(result),
    })
    .unwrap();
}

fn model(j: &Joined) -> ExportModel {
    prepare(j.s.document(), false).model
}

fn polyline(shape: &Shape) -> Vec<Vec2> {
    let n = 256;
    match shape {
        Shape::Line(l) => vec![l.a, l.b],
        Shape::Circle(c) => (0..=n)
            .map(|i| {
                let a = f64::from(i) / f64::from(n) * std::f64::consts::TAU;
                c.center + Vec2::new(a.cos(), a.sin()) * c.radius
            })
            .collect(),
        Shape::Arc(a) => {
            let c = a.center;
            let from = (a.start - c).y.atan2((a.start - c).x);
            let to = (a.end - c).y.atan2((a.end - c).x);
            let sweep = (to - from).rem_euclid(std::f64::consts::TAU);
            let r = (a.start - c).length();
            (0..=n)
                .map(|i| {
                    let t = from + sweep * f64::from(i) / f64::from(n);
                    c + Vec2::new(t.cos(), t.sin()) * r
                })
                .collect()
        }
        Shape::Cubic(_) => unreachable!("no Béziers here"),
    }
}

/// The colour on top at `p`, by the even-odd rule the writers use.
fn painted(m: &ExportModel, p: (f64, f64)) -> Option<[u8; 3]> {
    let inside = |shape: &Shape| {
        polyline(shape)
            .windows(2)
            .filter(|w| {
                (w[0].y > p.1) != (w[1].y > p.1)
                    && p.0 < w[0].x + (p.1 - w[0].y) / (w[1].y - w[0].y) * (w[1].x - w[0].x)
            })
            .count()
    };
    m.fills
        .iter()
        .rfind(|f| {
            f.paths
                .iter()
                .flat_map(|q| &q.segs)
                .map(|s| inside(&s.shape))
                .sum::<usize>()
                % 2
                == 1
        })
        .map(|f| f.colour)
}

/// The face a click at `p` takes on the canvas: the smallest there that
/// isn't hidden under a result.
fn clicked(s: &Sketcher, p: (f64, f64)) -> RegionKey {
    clicked_in(s, &s.replaced(), p)
}

fn clicked_in(s: &Sketcher, replaced: &locus_doc::boolean::Replaced, p: (f64, f64)) -> RegionKey {
    s.regions()
        .iter()
        .filter(|r| r.contains(Vec2::new(p.0, p.1)))
        .min_by(|a, b| {
            let under = |r: &locus_region::Region| replaced.hides(&r.key);
            under(a)
                .cmp(&under(b))
                .then(a.area().abs().total_cmp(&b.area().abs()))
        })
        .unwrap()
        .key
        .clone()
}

/// **Fill over holes** off and on.
const OVERS: &[bool] = &[false, true];

/// A click on the face at `p`, choosing `colour`.
fn click(j: &mut Joined, p: (f64, f64), colour: [u8; 3]) {
    let k = clicked(&j.s, p);
    fill(&mut j.s, k, colour);
}

fn name(c: Option<[u8; 3]>) -> &'static str {
    match c {
        Some(RED) => "red",
        Some(BLUE) => "blue",
        Some(YELLOW) => "yellow",
        Some(_) => "other",
        None => "none",
    }
}

/// What the canvas and the export show at `p`.
fn seen(j: &Joined, p: (f64, f64)) -> String {
    seen_in(j, &j.s.replaced(), &model(j), p)
}

/// [`seen`], for many points of one drawing.
fn seen_in(
    j: &Joined,
    replaced: &locus_doc::boolean::Replaced,
    exported: &ExportModel,
    p: (f64, f64),
) -> String {
    let key = clicked_in(&j.s, replaced, p);
    let i = j.s.regions().iter().position(|r| r.key == key).unwrap();
    let mut canvas = j.s.region_fills()[i].as_ref().and_then(RegionFill::painted);
    // An uncoloured face paints nothing, so the result under it shows.
    if canvas.is_none() {
        let at = Vec2::new(p.0, p.1);
        canvas =
            j.s.regions()
                .iter()
                .zip(j.s.region_fills())
                .zip(j.s.knocked_out())
                .filter(|((r, _), _)| result_of(j.s.document(), &r.key).is_some())
                // What is painted of a result: over its holes too, when
                // **Fill over holes** is ticked.
                .filter(|((r, _), painted)| {
                    painted.as_ref().map_or_else(
                        || r.contains(at),
                        |a| a.loops.iter().map(|l| l.winding(at)).sum::<i32>() != 0,
                    )
                })
                .find_map(|((_, f), _)| f.as_ref().and_then(RegionFill::painted));
    }
    let export = painted(exported, p);
    if canvas == export {
        name(export).to_owned()
    } else {
        format!("canvas {} / export {}", name(canvas), name(export))
    }
}

/// Runs `act` for every Follow and Fill over holes setting, and compares
/// what is at each point.
fn pieces(act: impl Fn(&mut Joined), want: &[Want]) {
    let mut wrong = Vec::new();
    for follow in [true, false] {
        for &over in OVERS {
            let mut j = joined(follow, Operation::Draw);
            fill_over(&mut j, over);
            act(&mut j);
            // The joined shape's body keeps its own colour throughout.
            let want: Vec<_> = want.iter().copied().chain([(BODY, Some(YELLOW))]).collect();
            let got: Vec<String> = want.iter().map(|&(p, _)| seen(&j, p)).collect();
            let expected: Vec<&str> = want.iter().map(|&(_, c)| name(c)).collect();
            if got != expected {
                wrong.push(format!(
                    "SEEN follow {follow} over {over}: {got:?} want {expected:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

fn line(j: &mut Joined, a: (f64, f64), b: (f64, f64)) {
    let (s, l) = (&mut j.s, j.layer);
    let start = point(s, l, a.0, a.1);
    let end = point(s, l, b.0, b.1);
    add_on(s, l, Geom::Line { start, end });
}

/// A circle of radius 10 on the joined shape's layer.
fn ring(j: &mut Joined, at: (f64, f64)) -> EntityId {
    circle(&mut j.s, j.layer, at, 10.0)
}

/// A point of the joined shape away from everything.
/// A point and the colour it should show.
type Want = ((f64, f64), Option<[u8; 3]>);

const BODY: (f64, f64) = (10.0, 80.0);
/// Across the joined shape's left side.
const SIDE: (f64, f64) = (0.0, 30.0);
const SIDE_IN: (f64, f64) = (5.0, 30.0);
const SIDE_OUT: (f64, f64) = (-5.0, 30.0);
/// Clear of the joined shape.
const ALONE: (f64, f64) = (-40.0, 30.0);
/// An inside corner, where the two squares' sides cross.
const CORNER: (f64, f64) = (100.0, 60.0);
const CORNER_OUT: (f64, f64) = (104.0, 56.0);
const CORNER_IN: [(f64, f64); 3] = [(96.0, 56.0), (96.0, 64.0), (104.0, 64.0)];
const DISC: (f64, f64) = (30.0, 30.0);

#[test]
fn c1_crossing_circle_inside_coloured_first() {
    pieces(
        |j| {
            ring(j, SIDE);
            click(j, SIDE_IN, RED);
            click(j, SIDE_OUT, BLUE);
        },
        &[(SIDE_IN, Some(RED)), (SIDE_OUT, Some(BLUE))],
    );
}

#[test]
fn c2_crossing_circle_outside_coloured_first() {
    pieces(
        |j| {
            ring(j, SIDE);
            click(j, SIDE_OUT, BLUE);
            click(j, SIDE_IN, RED);
        },
        &[(SIDE_IN, Some(RED)), (SIDE_OUT, Some(BLUE))],
    );
}

#[test]
fn c3_crossing_circle_one_half_only() {
    pieces(
        |j| {
            ring(j, SIDE);
            click(j, SIDE_OUT, BLUE);
        },
        &[(SIDE_IN, Some(YELLOW)), (SIDE_OUT, Some(BLUE))],
    );
}

#[test]
fn c4_line_across_a_circle_on_its_own() {
    pieces(
        |j| {
            ring(j, ALONE);
            line(j, (-40.0, 10.0), (-40.0, 50.0));
            click(j, (-45.0, 30.0), RED);
            click(j, (-35.0, 30.0), BLUE);
        },
        &[((-45.0, 30.0), Some(RED)), ((-35.0, 30.0), Some(BLUE))],
    );
}

#[test]
fn c5_line_drawn_across_a_filled_circle_then_one_half_changed() {
    pieces(
        |j| {
            ring(j, ALONE);
            click(j, ALONE, RED);
            line(j, (-40.0, 10.0), (-40.0, 50.0));
            click(j, (-35.0, 30.0), BLUE);
        },
        &[((-45.0, 30.0), Some(RED)), ((-35.0, 30.0), Some(BLUE))],
    );
}

#[test]
fn c6_line_across_a_hole() {
    pieces(
        |j| {
            ring(j, DISC);
            line(j, (30.0, 15.0), (30.0, 45.0));
            click(j, (25.0, 30.0), RED);
            click(j, (35.0, 30.0), BLUE);
        },
        &[((25.0, 30.0), Some(RED)), ((35.0, 30.0), Some(BLUE))],
    );
}

#[test]
fn c7_line_across_a_crossing_circle() {
    pieces(
        |j| {
            ring(j, SIDE);
            line(j, (-20.0, 30.0), (20.0, 30.0));
            click(j, (5.0, 35.0), RED);
            click(j, (5.0, 25.0), BLUE);
        },
        &[((5.0, 35.0), Some(RED)), ((5.0, 25.0), Some(BLUE))],
    );
}

fn corner_want(out: [u8; 3], inside: [u8; 3]) -> [Want; 4] {
    [
        (CORNER_OUT, Some(out)),
        (CORNER_IN[0], Some(inside)),
        (CORNER_IN[1], Some(inside)),
        (CORNER_IN[2], Some(inside)),
    ]
}

#[test]
fn c8_corner_circle_is_two_pieces_inside_first() {
    pieces(
        |j| {
            ring(j, CORNER);
            click(j, CORNER_IN[1], RED);
            click(j, CORNER_OUT, BLUE);
        },
        &corner_want(BLUE, RED),
    );
}

#[test]
fn c9_corner_circle_is_two_pieces_outside_first() {
    pieces(
        |j| {
            ring(j, CORNER);
            click(j, CORNER_OUT, BLUE);
            click(j, CORNER_IN[1], RED);
        },
        &corner_want(BLUE, RED),
    );
}

#[test]
fn d1_owner_corner_circle_moved_there_then_one_piece_changed() {
    pieces(
        |j| {
            let c = ring(j, DISC);
            click(j, DISC, RED);
            drag(j, c, CORNER);
            click(j, CORNER_OUT, BLUE);
        },
        &corner_want(BLUE, RED),
    );
}

#[test]
fn d2_owner_red_hole_and_a_circle_on_another_layer() {
    pieces(
        |j| {
            ring(j, DISC);
            click(j, DISC, RED);
            let other = add_layer(&mut j.s);
            circle(&mut j.s, other, (130.0, 60.0), 20.0);
            let k = face(&j.s, other, (140.0, 50.0));
            fill(&mut j.s, k, BLUE);
        },
        &[(DISC, Some(RED))],
    );
}

#[test]
fn d3_owner_circle_on_a_side_with_a_line_along_it() {
    pieces(
        |j| {
            ring(j, (30.0, 0.0));
            line(j, (22.0, 0.0), (38.0, 0.0));
            click(j, (30.0, 5.0), RED);
            click(j, (30.0, -5.0), BLUE);
        },
        &[((30.0, 5.0), Some(RED)), ((30.0, -5.0), Some(BLUE))],
    );
}

#[test]
fn e1_filled_circle_moved_across_the_side_keeps_its_colour() {
    pieces(
        |j| {
            let c = ring(j, DISC);
            click(j, DISC, RED);
            drag(j, c, SIDE);
        },
        &[(SIDE_IN, Some(RED)), (SIDE_OUT, Some(RED))],
    );
}

#[test]
fn e2_filled_circle_moved_right_off_the_joined_shape_keeps_its_colour() {
    pieces(
        |j| {
            let c = ring(j, DISC);
            click(j, DISC, RED);
            drag(j, c, ALONE);
        },
        &[(ALONE, Some(RED))],
    );
}

fn add_layer(s: &mut Sketcher) -> LayerId {
    s.apply(&Command::AddLayer {
        name: "Second".to_owned(),
        colour: [0, 0, 0],
        operation: Operation::Draw,
    })
    .unwrap()
    .layers[0]
}

fn drag(j: &mut Joined, point: EntityId, to: (f64, f64)) {
    j.s.begin_drag(point).unwrap();
    j.s.drag_to(Vec2::new(to.0, to.1)).unwrap();
    j.s.end_drag().unwrap();
}

/// A square with no joined shape, and what `act` draws and colours on it.
fn plain(act: impl Fn(&mut Sketcher, LayerId), want: &[Want]) {
    let mut s = Sketcher::new(Document::new());
    let l = Document::default_layer();
    rect(&mut s, l, [0.0, 0.0, 100.0, 100.0]);
    act(&mut s, l);
    let m = prepare(s.document(), false).model;
    let got: Vec<&str> = want.iter().map(|&(p, _)| name(painted(&m, p))).collect();
    let expected: Vec<&str> = want.iter().map(|&(_, c)| name(c)).collect();
    assert_eq!(got, expected, "\nSEEN {got:?} want {expected:?}");
}

fn tap(s: &mut Sketcher, p: (f64, f64), colour: [u8; 3]) {
    let k = clicked(s, p);
    fill(s, k, colour);
}

#[test]
fn p1_plain_square_and_crossing_circle_three_colours() {
    plain(
        |s, l| {
            circle(s, l, SIDE, 10.0);
            tap(s, BODY, YELLOW);
            tap(s, SIDE_IN, RED);
            tap(s, SIDE_OUT, BLUE);
        },
        &[
            (SIDE_IN, Some(RED)),
            (SIDE_OUT, Some(BLUE)),
            (BODY, Some(YELLOW)),
        ],
    );
}

#[test]
fn p2_plain_square_filled_circle_drawn_across_it_one_half_coloured() {
    plain(
        |s, l| {
            tap(s, BODY, YELLOW);
            circle(s, l, SIDE, 10.0);
            tap(s, SIDE_OUT, BLUE);
        },
        &[
            (SIDE_IN, Some(YELLOW)),
            (SIDE_OUT, Some(BLUE)),
            (BODY, Some(YELLOW)),
        ],
    );
}

#[test]
fn p3_plain_square_with_a_line_across_its_inner_circle() {
    plain(
        |s, l| {
            circle(s, l, DISC, 10.0);
            let a = point(s, l, 30.0, 15.0);
            let b = point(s, l, 30.0, 45.0);
            add_on(s, l, Geom::Line { start: a, end: b });
            tap(s, (25.0, 30.0), RED);
            tap(s, (35.0, 30.0), BLUE);
        },
        &[((25.0, 30.0), Some(RED)), ((35.0, 30.0), Some(BLUE))],
    );
}

/// The export's total line length.
fn drawn(j: &Joined) -> f64 {
    model(j)
        .layers
        .iter()
        .flat_map(|l| &l.paths)
        .flat_map(|p| &p.segs)
        .map(|s| s.start().distance(s.end()))
        .sum()
}

fn results(j: &Joined) -> Vec<f64> {
    j.s.regions()
        .iter()
        .filter(|r| result_of(j.s.document(), &r.key).is_some())
        .map(locus_region::Region::area)
        .collect()
}

/// A line across the body parts its colour, not the shape: the joined shape
/// is still one, its outline as it was, whatever the layer does with it.
#[test]
fn a_line_across_the_body_leaves_the_joined_shape_one() {
    for operation in [
        Operation::Draw,
        Operation::Cut(Default::default()),
        Operation::Engrave(Default::default()),
    ] {
        for follow in [true, false] {
            let mut j = joined(follow, operation);
            let (before, area) = (drawn(&j), results(&j));
            let key = RegionKey {
                bounds: vec![j.id.get()],
                index: 0,
            };
            line(&mut j, (-10.0, 30.0), (30.0, -10.0));
            assert_eq!(results(&j), area, "{operation:?} {follow}");
            let added = drawn(&j) - before;
            assert!(
                (added - 40.0 * std::f64::consts::SQRT_2).abs() < 1e-6,
                "{operation:?} {follow}: {added}"
            );
            assert!(j.s.regions().iter().any(|r| r.key == key));
            assert_eq!(
                painted(&model(&j), (5.0, 5.0)),
                painted(&model(&j), (BODY.0, BODY.1))
            );
            assert_eq!(
                j.s.document()
                    .boolean(j.id)
                    .is_some_and(|b| b.follow.is_some()),
                follow
            );
        }
    }
}

/// A piece of several faces is one fill, and its gradient runs across it.
#[test]
fn a_piece_is_painted_as_one_with_one_gradient() {
    let mut j = joined(true, Operation::Draw);
    let at = |p: (f64, f64)| Vec2::new(p.0, p.1);
    // A circle on the inside corner: the lines through it are hidden, so
    // its inner part is one piece of several faces.
    ring(&mut j, CORNER);
    let key = clicked(&j.s, CORNER_IN[0]);
    let mut fill = RegionFill::colour([255, 0, 0]);
    fill.gradient = Some(Box::new(locus_doc::gradient::Gradient::linear_from([
        255, 0, 0,
    ])));
    j.s.apply(&Command::SetRegionFill {
        regions: vec![key],
        fill: Some(fill),
    })
    .unwrap();
    let m = model(&j);
    let over: Vec<_> = m.fills.iter().filter(|f| f.gradient.is_some()).collect();
    assert_eq!(over.len(), 1);
    let frame = over[0].gradient.as_ref().unwrap().1;
    for p in CORNER_IN {
        let uv = frame.to_frame(at(p));
        assert!((0.0..=1.0).contains(&uv.x) && (0.0..=1.0).contains(&uv.y));
    }
}

/// #886: a filled circle dragged so that other lines cross it keeps its
/// colour, joined shape or none, and Undo gives back the earlier fill.
#[test]
fn a_dragged_circle_keeps_its_colour_without_a_joined_shape() {
    const AT: (f64, f64) = (80.0, 80.0);
    let mut s = Sketcher::new(Document::new());
    let layer = Document::default_layer();
    rect(&mut s, layer, [0.0, 0.0, 100.0, 100.0]);
    rect(&mut s, layer, [60.0, 60.0, 160.0, 160.0]);
    let c = circle(&mut s, layer, AT, 25.0);
    let key = clicked(&s, (88.0, 86.0));
    fill(&mut s, key, RED);
    let red = |s: &Sketcher, at: (f64, f64)| {
        s.regions()
            .iter()
            .zip(s.region_fills())
            .filter(|(r, _)| r.contains(Vec2::new(at.0, at.1)))
            .any(|(_, f)| f.as_ref().and_then(RegionFill::painted) == Some(RED))
    };
    let stored = s.document().region_fills().clone();
    let (one, two) = ((60.0, 100.0), (100.0, 30.0));
    for to in [one, two] {
        s.begin_drag(c).unwrap();
        s.drag_to(Vec2::new(to.0, to.1)).unwrap();
        s.end_drag().unwrap();
        // The piece that overlaps the old red one most is red.
        assert!(red(&s, (to.0 + 8.0, to.1 + 6.0)), "{to:?}");
    }
    s.undo().unwrap();
    s.undo().unwrap();
    assert_eq!(s.document().region_fills(), &stored);
}

/// What the sketcher keeps of the pieces is what a fresh working-out gives.
fn kept_is_fresh(s: &Sketcher, when: &str) {
    let kept = s.replaced();
    let fresh = locus_doc::boolean::replaced(s.document(), s.regions());
    let facts = |r: &locus_doc::boolean::Replaced| {
        format!(
            "{:?} {:?} {:?} {:?}",
            r.regions,
            r.curves,
            r.sources,
            r.pieces.list.iter().map(|p| &p.faces).collect::<Vec<_>>()
        )
    };
    assert_eq!(facts(&kept), facts(&fresh), "{when}");
}

/// The grouping worked out once an edit is never that of another drawing.
#[test]
fn the_kept_pieces_never_outlive_their_drawing() {
    let mut j = joined(true, Operation::Draw);
    kept_is_fresh(&j.s, "joined");
    let c = ring(&mut j, CORNER);
    kept_is_fresh(&j.s, "a circle drawn");
    click(&mut j, (CORNER.0 + 4.3, CORNER.1 + 2.1), RED);
    kept_is_fresh(&j.s, "coloured");
    j.s.begin_drag(c).unwrap();
    j.s.drag_to(Vec2::new(DISC.0, DISC.1)).unwrap();
    kept_is_fresh(&j.s, "mid-drag");
    j.s.end_drag().unwrap();
    kept_is_fresh(&j.s, "dragged");
    j.s.undo().unwrap();
    kept_is_fresh(&j.s, "undone");
    j.s.redo().unwrap();
    kept_is_fresh(&j.s, "redone");
    // Another file: the same ids, other lines.
    j.s = Sketcher::new(joined(false, Operation::Draw).s.document().clone());
    kept_is_fresh(&j.s, "another file");
}

/// The ways one shape can be edited.
const EDITS: &[&str] = &[
    "move",
    "turn",
    "resize whole",
    "drag corner",
    "drag side",
    "change dimension",
];

/// A rectangle drawn from (-50, 10) to (-10, 50), clear of the joined shape,
/// its corners anticlockwise from the bottom left.
fn box_outside(j: &mut Joined) -> [EntityId; 4] {
    let p = [(-50.0, 10.0), (-10.0, 10.0), (-10.0, 50.0), (-50.0, 50.0)]
        .map(|(x, y)| point(&mut j.s, j.layer, x, y));
    for i in 0..4 {
        let line = Geom::Line {
            start: p[i],
            end: p[(i + 1) % 4],
        };
        add_on(&mut j.s, j.layer, line);
    }
    p
}

fn place(j: &mut Joined, points: &[EntityId], to: &[(f64, f64)]) {
    let commands = points
        .iter()
        .zip(to)
        .map(|(&id, &(x, y))| Command::ModifyEntity {
            id,
            geom: Geom::Point {
                pos: Vec2::new(x, y),
            },
        })
        .collect();
    j.s.apply(&Command::Compound {
        label: "Place".to_owned(),
        commands,
    })
    .unwrap();
}

/// Edit the box so that it reaches into the joined shape.
fn reshape(j: &mut Joined, p: [EntityId; 4], edit: &str) {
    match edit {
        "move" => {
            j.s.begin_drag_with(p[0], &p[1..]).unwrap();
            j.s.drag_to(Vec2::new(-20.0, 10.0)).unwrap();
            j.s.end_drag().unwrap();
        }
        "turn" => place(
            j,
            &p,
            &[(10.0, -10.0), (10.0, 30.0), (-30.0, 30.0), (-30.0, -10.0)],
        ),
        "resize whole" => place(
            j,
            &p,
            &[(-70.0, -10.0), (10.0, -10.0), (10.0, 70.0), (-70.0, 70.0)],
        ),
        "drag corner" => drag(j, p[2], (30.0, 80.0)),
        "drag side" => {
            j.s.begin_drag_with(p[1], &p[2..3]).unwrap();
            j.s.drag_to(Vec2::new(30.0, 10.0)).unwrap();
            j.s.end_drag().unwrap();
        }
        _ => {
            let id =
                j.s.apply(&Command::AddConstraint {
                    constraint: Constraint::Distance {
                        a: p[0],
                        b: p[1],
                        dim: Dimension::driving(40.0),
                    },
                })
                .unwrap()
                .constraints[0];
            j.s.apply(&Command::SetDimension { id, value: 90.0 })
                .unwrap();
        }
    }
}

/// What shows at a point inside the box's four corners, outside the joined
/// shape and in it.
fn box_shows(j: &Joined, corners: [EntityId; 4]) -> [String; 2] {
    let at = corners.map(|p| j.s.document().point_pos(p).unwrap());
    let inside = |p: Vec2| {
        (0..4).all(|i| {
            let (a, b) = (at[i], at[(i + 1) % 4]);
            (b - a).cross(p - a) > 0.5
        })
    };
    let find = |want_in: bool| {
        (-70..40)
            .flat_map(|x| (-20..90).map(move |y| (f64::from(x) + 0.37, f64::from(y) + 0.41)))
            .find(|&(x, y)| inside(Vec2::new(x, y)) && (x > 0.0 && y > 0.0) == want_in)
    };
    [false, true].map(|want| find(want).map_or_else(|| "-".to_owned(), |p| seen(j, p)))
}

#[test]
fn an_edited_shape_keeps_its_colour_in_every_new_piece() {
    let mut got = Vec::new();
    for &edit in EDITS {
        for follow in [true, false] {
            let mut j = joined(follow, Operation::Draw);
            let p = box_outside(&mut j);
            click(&mut j, (-30.0, 30.0), RED);
            let was = j.s.document().region_fills().clone();
            reshape(&mut j, p, edit);
            got.push((edit, follow, box_shows(&j, p)));
            while j.s.document().region_fills() != &was {
                j.s.undo().unwrap();
            }
        }
    }
    let red = || name(Some(RED)).to_owned();
    let want: Vec<_> = EDITS
        .iter()
        .flat_map(|&e| [true, false].map(|f| (e, f, [red(), red()])))
        .collect();
    assert_eq!(got, want);
}

/// A shape stretched or grown until the joined shape's lines cut it into
/// more pieces than it had.
#[test]
fn a_shape_cut_into_more_pieces_keeps_its_colour_in_all() {
    for follow in [true, false] {
        // Out across both arms: outside on the left, inside, outside again.
        let mut j = joined(follow, Operation::Draw);
        let p = box_outside(&mut j);
        click(&mut j, (-30.0, 30.0), RED);
        j.s.begin_drag_with(p[1], &p[2..3]).unwrap();
        j.s.drag_to(Vec2::new(200.0, 10.0)).unwrap();
        j.s.end_drag().unwrap();
        for at in [(-30.0, 30.0), (50.0, 30.0), (180.0, 30.0)] {
            assert_eq!(seen(&j, at), "red", "stretched, follow {follow}, {at:?}");
        }
        // Right round the whole of the joined shape.
        j.s.undo().unwrap();
        place(
            &mut j,
            &p,
            &[
                (-50.0, -40.0),
                (190.0, -40.0),
                (190.0, 190.0),
                (-50.0, 190.0),
            ],
        );
        // Its lines no longer cross the joined shape, which keeps its own
        // fill inside it.
        assert_eq!(seen(&j, (-30.0, 30.0)), "red", "around, follow {follow}");
        assert_eq!(seen(&j, (30.0, 30.0)), "yellow", "within, follow {follow}");

        // A circle made bigger.
        let mut j = joined(follow, Operation::Draw);
        let c = circle(&mut j.s, j.layer, (-15.0, 30.0), 10.0);
        click(&mut j, (-15.0, 30.0), RED);
        let ring =
            j.s.document()
                .entities()
                .iter()
                .find(|(_, e)| matches!(e.geom, Geom::Circle { center, .. } if center == c))
                .map(|(id, _)| id)
                .unwrap();
        j.s.apply(&Command::ModifyEntity {
            id: ring,
            geom: Geom::Circle {
                center: c,
                radius: 30.0,
            },
        })
        .unwrap();
        for at in [(-30.0, 30.0), (10.0, 30.0)] {
            assert_eq!(seen(&j, at), "red", "grown, follow {follow}, {at:?}");
        }
    }
}

/// Two colours, one each side of the outline, through the same edits.
#[test]
fn an_edited_shape_keeps_each_sides_colour() {
    let mut got = Vec::new();
    for &edit in EDITS {
        let mut j = joined(true, Operation::Draw);
        let p = box_outside(&mut j);
        // Across the outline to begin with, so that each side can be coloured.
        place(
            &mut j,
            &p,
            &[(-20.0, 10.0), (20.0, 10.0), (20.0, 50.0), (-20.0, 50.0)],
        );
        click(&mut j, (-10.0, 30.0), RED);
        click(&mut j, (10.0, 30.0), BLUE);
        match edit {
            "move" => {
                j.s.begin_drag_with(p[0], &p[1..]).unwrap();
                j.s.drag_to(Vec2::new(-20.0, 30.0)).unwrap();
                j.s.end_drag().unwrap();
            }
            "turn" => place(
                &mut j,
                &p,
                &[(20.0, 50.0), (-20.0, 50.0), (-20.0, 10.0), (20.0, 10.0)],
            ),
            "resize whole" => place(
                &mut j,
                &p,
                &[(-40.0, -10.0), (40.0, -10.0), (40.0, 70.0), (-40.0, 70.0)],
            ),
            "drag corner" => drag(&mut j, p[2], (50.0, 80.0)),
            "drag side" => {
                j.s.begin_drag_with(p[1], &p[2..3]).unwrap();
                j.s.drag_to(Vec2::new(50.0, 10.0)).unwrap();
                j.s.end_drag().unwrap();
            }
            _ => reshape(&mut j, p, edit),
        }
        got.push((edit, box_shows(&j, p)));
    }
    // Turned half round, each side's colour goes with it to the other side.
    let want: Vec<_> = EDITS
        .iter()
        .map(|&e| {
            let [out, within] = if e == "turn" {
                [BLUE, RED]
            } else {
                [RED, BLUE]
            };
            (
                e,
                [name(Some(out)).to_owned(), name(Some(within)).to_owned()],
            )
        })
        .collect();
    assert_eq!(got, want);
}

/// Canvas and export agree all over, and no line is written twice.
fn agreed(j: &Joined) -> Result<(), String> {
    let (replaced, exported) = (j.s.replaced(), model(j));
    for x in 0..24 {
        for y in 0..24 {
            // Off the round numbers the shapes are drawn on.
            let p = (-38.3 + 8.71 * f64::from(x), -36.9 + 8.63 * f64::from(y));
            if !j
                .s
                .regions()
                .iter()
                .any(|r| r.contains(Vec2::new(p.0, p.1)))
            {
                continue;
            }
            let seen = seen_in(j, &replaced, &exported, p);
            if seen.contains('/') {
                return Err(format!("{seen} at {p:?}"));
            }
        }
    }
    let twice = locus_export::validate::validate(&exported)
        .issues
        .iter()
        .filter(|i| i.message.contains("double cut"))
        .count();
    if twice > 0 {
        return Err(format!("{twice} lines twice"));
    }
    Ok(())
}

const PLACES: [(f64, f64); 6] = [SIDE, CORNER, DISC, ALONE, (60.0, 30.0), (100.0, 100.0)];

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config {
        cases: std::env::var("PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(48),
        ..proptest::test_runner::Config::default()
    })]

    /// Pieces coloured one by one, with a shape dragged and lines added, on
    /// any setting: each keeps its colour, the canvas and the export agree,
    /// no line is written twice, and Undo gives back the colours exactly.
    #[test]
    fn pieces_keep_their_colours(
        at in 0usize..6, to in 0usize..6, across in 0usize..3,
        clicks in proptest::collection::vec((0usize..6, proptest::bool::ANY), 1..5),
        follow in proptest::bool::ANY, over in proptest::bool::ANY,
    ) {
        let mut j = joined(follow, Operation::Draw);
        let c = ring(&mut j, PLACES[at]);
        if across == 1 {
            line(&mut j, (-10.0, 30.0), (30.0, -10.0));
        } else if across == 2 {
            line(&mut j, (-20.0, 33.7), (120.0, 61.3));
        }
        fill_over(&mut j, over);
        let before = j.s.document().region_fills().clone();
        let mut given: Vec<(RegionKey, (f64, f64), [u8; 3])> = Vec::new();
        let mut steps = 0;
        let spots = [(4.3, 2.1), (-4.1, 3.7), (-3.9, -4.2), (4.4, -3.1), (-20.0, 20.0), (15.0, 1.3)];
        for &(spot, red) in &clicks {
            let (dx, dy) = spots[spot];
            let p = (PLACES[at].0 + dx, PLACES[at].1 + dy);
            if !j.s.regions().iter().any(|r| r.contains(Vec2::new(p.0, p.1))) {
                continue;
            }
            let key = clicked(&j.s, p);
            let colour = if red { RED } else { BLUE };
            // A later click in the same piece takes the place of an earlier.
            let pieces = j.s.replaced();
            let piece = |k: &RegionKey| pieces.pieces.of(k).map(|p| p.faces.clone());
            let same = |k: &RegionKey| *k == key || piece(k).is_some() && piece(k) == piece(&key);
            given.retain(|(k, ..)| !same(k));
            let was = j.s.document().region_fills().clone();
            click(&mut j, p, colour);
            // Choosing the colour a face has records no step.
            steps += usize::from(*j.s.document().region_fills() != was);
            given.push((key, p, colour));
        }
        for (_, p, colour) in &given {
            proptest::prop_assert_eq!(seen(&j, *p), name(Some(*colour)), "at {:?}", p);
        }
        proptest::prop_assert_eq!(agreed(&j), Ok(()));

        let coloured = j.s.document().region_fills().clone();
        if to != at {
            drag(&mut j, c, PLACES[to]);
            proptest::prop_assert_eq!(agreed(&j), Ok(()), "dragged");
            j.s.undo().unwrap();
            proptest::prop_assert_eq!(j.s.document().region_fills(), &coloured);
            j.s.redo().unwrap();
            proptest::prop_assert_eq!(agreed(&j), Ok(()), "redone");
            j.s.undo().unwrap();
        }
        for _ in 0..steps {
            j.s.undo().unwrap();
        }
        proptest::prop_assert_eq!(j.s.document().region_fills(), &before);
    }
}

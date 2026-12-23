// SPDX-License-Identifier: AGPL-3.0-or-later
//! What is drawn of a boolean's sources when other things are drawn round
//! them, across them or along their sides (#866, SPEC 6.3; owner
//! 2026-12-23): a stretch beside a replaced area goes, and the result's
//! outline, drawn whole, is what is left of it. Every line is drawn exactly
//! once.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use locus_doc::LayerProps;
use locus_doc::boolean::BooleanResult;
use locus_doc::{
    Boolean, BooleanId, Command, Document, EntityId, Geom, LayerId, Operation, Sketcher,
};
use locus_export::boolean_convert::convert_to_shapes;
use locus_export::pipeline::Shape;
use locus_export::validate::IssueKind;
use locus_export::{ExportModel, prepare, to_dxf_model, to_pdf_model, to_svg_model};
use locus_geom::Vec2;
use locus_region::{BoolOp, RegionKey};

/// A box, lower-left and upper-right.
type Boxed = [f64; 4];
const A: Boxed = [0.0, 0.0, 60.0, 60.0];
const B: Boxed = [30.0, 30.0, 90.0, 90.0];
const BORDER: Boxed = [-30.0, -30.0, 150.0, 130.0];
/// Inside the border, clear of the boolean: a second hole in the same area.
const OTHER: Boxed = [110.0, 0.0, 130.0, 20.0];
const OPS: [BoolOp; 3] = [BoolOp::Union, BoolOp::Subtract, BoolOp::Intersect];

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

fn rect(s: &mut Sketcher, [x0, y0, x1, y1]: Boxed) {
    let p = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].map(|(x, y)| {
        add(
            s,
            Geom::Point {
                pos: Vec2::new(x, y),
            },
        )
    });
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

/// The keys of the areas inside a box: the whole shape, as a pick takes it.
fn keys_in(s: &Sketcher, [x0, y0, x1, y1]: Boxed) -> Vec<RegionKey> {
    s.regions()
        .iter()
        .filter(|r| {
            r.outer
                .bbox()
                .is_some_and(|b| b.min.x >= x0 && b.min.y >= y0 && b.max.x <= x1 && b.max.y <= y1)
        })
        .map(|r| r.key.clone())
        .collect()
}

/// `A` and `B` under `op`, following their shapes, with `frame` drawn before
/// the boolean is made or after.
fn drawing(op: BoolOp, frame: &[Boxed], before: bool) -> (Sketcher, BooleanId) {
    let mut s = Sketcher::new(Document::new());
    let draw = |s: &mut Sketcher| {
        for f in frame {
            rect(s, *f);
        }
    };
    if before {
        draw(&mut s);
    }
    rect(&mut s, A);
    rect(&mut s, B);
    let boolean = Boolean {
        op,
        targets: keys_in(&s, A),
        tools: keys_in(&s, B),
        result: Some(BooleanResult {
            style: Default::default(),
            keep_sources: false,
        }),
        follow: None,
    };
    let id = s.apply(&Command::AddBoolean { boolean }).unwrap().booleans[0];
    s.apply(&Command::SetBooleanFollow { id, on: true })
        .unwrap();
    if !before {
        draw(&mut s);
    }
    (s, id)
}

/// How often each 1 mm piece of line is drawn (every shape here is on a whole
/// millimetre grid), keyed by twice its midpoint.
fn pieces(m: &ExportModel) -> BTreeMap<(i64, i64), usize> {
    let mut out = BTreeMap::new();
    for p in m.layers.iter().flat_map(|l| &l.paths) {
        for s in &p.segs {
            let Shape::Line(l) = s.shape else {
                panic!("only lines here");
            };
            let n = l.a.distance(l.b).round() as usize;
            for i in 0..n {
                let mid = l.a.lerp(l.b, (i as f64 + 0.5) / n as f64);
                let key = ((2.0 * mid.x).round() as i64, (2.0 * mid.y).round() as i64);
                *out.entry(key).or_insert(0) += 1;
            }
        }
    }
    out
}

fn model(s: &Sketcher) -> ExportModel {
    prepare(s.document(), false).model
}

/// What should be drawn: the boolean as it is alone, and each frame box.
fn expected(op: BoolOp, frame: &[Boxed]) -> BTreeMap<(i64, i64), usize> {
    let mut want = pieces(&model(&drawing(op, &[], true).0));
    let mut s = Sketcher::new(Document::new());
    for f in frame {
        rect(&mut s, *f);
    }
    want.extend(pieces(&model(&s)));
    want
}

fn cases() -> impl Iterator<Item = (BoolOp, &'static [Boxed], bool)> {
    const FRAMES: [&[Boxed]; 2] = [&[BORDER], &[BORDER, OTHER]];
    OPS.into_iter().flat_map(|op| {
        FRAMES
            .into_iter()
            .flat_map(move |f| [true, false].map(move |before| (op, f, before)))
    })
}

#[test]
fn a_boolean_alone_draws_its_outline_once() {
    for (op, length) in OPS.into_iter().zip([360, 240, 120]) {
        let got = pieces(&model(&drawing(op, &[], true).0));
        assert_eq!(got.len(), length, "{op:?}");
        assert!(got.values().all(|n| *n == 1), "{op:?}");
    }
}

#[test]
fn a_border_leaves_the_boolean_as_it_was() {
    let wrong: Vec<String> = cases()
        .filter_map(|(op, frame, before)| {
            let (got, want) = (
                pieces(&model(&drawing(op, frame, before).0)),
                expected(op, frame),
            );
            (got != want).then(|| {
                format!(
                    "{op:?} frames {} before {before}: {} pieces, want {}",
                    frame.len(),
                    got.len(),
                    want.len()
                )
            })
        })
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn convert_to_shapes_inside_a_border_cuts_the_same() {
    for (op, frame, before) in cases() {
        let (mut s, id) = drawing(op, frame, before);
        let cmd = convert_to_shapes(s.document(), id).unwrap();
        s.apply(&cmd).unwrap();
        assert!(s.document().booleans().is_empty());
        assert_eq!(
            pieces(&model(&s)),
            expected(op, frame),
            "{op:?} {} {before}",
            frame.len()
        );
    }
}

/// The length of every line a text export draws: `read` turns one line of the
/// file into a command and a point.
fn walked(text: &str, read: impl Fn(&str) -> Vec<(char, f64, f64)>) -> f64 {
    let (mut at, mut start, mut total) = (Vec2::new(0.0, 0.0), Vec2::new(0.0, 0.0), 0.0);
    for (c, x, y) in text.lines().flat_map(read) {
        let p = Vec2::new(x, y);
        match c {
            'M' => start = p,
            'L' => total += at.distance(p),
            _ => total += at.distance(start),
        }
        at = if c == 'Z' { start } else { p };
    }
    total
}

#[test]
fn svg_pdf_and_dxf_agree() {
    let (s, _) = drawing(BoolOp::Union, &[BORDER], false);
    let m = model(&s);
    // The union's outline and the border.
    let want = 360.0 + 2.0 * (180.0 + 160.0);

    let svg = String::from_utf8(to_svg_model(&m)).unwrap();
    let svg_length = walked(&svg, |line| {
        let Some(d) = line.split(" d=\"").nth(1).and_then(|d| d.split('"').next()) else {
            return Vec::new();
        };
        let mut words = d.split_whitespace();
        let mut out = Vec::new();
        while let Some(c) = words.next() {
            let c = c.chars().next().unwrap();
            if c == 'Z' {
                out.push((c, 0.0, 0.0));
            } else {
                let mut n = || words.next().unwrap().parse::<f64>().unwrap();
                out.push((c, n(), n()));
            }
        }
        out
    });
    assert!((svg_length - want).abs() < 0.01, "svg {svg_length}");

    let pdf = String::from_utf8_lossy(&to_pdf_model(&m)).into_owned();
    let pdf_length = walked(&pdf, |line| {
        let w: Vec<&str> = line.split_whitespace().collect();
        match w.as_slice() {
            [x, y, op @ ("m" | "l")] => {
                let c = if *op == "m" { 'M' } else { 'L' };
                vec![(c, x.parse().unwrap(), y.parse().unwrap())]
            }
            ["h"] => vec![('Z', 0.0, 0.0)],
            _ => Vec::new(),
        }
    }) * 25.4
        / 72.0;
    assert!((pdf_length - want).abs() < 0.01, "pdf {pdf_length}");

    let dxf = String::from_utf8(to_dxf_model(&m)).unwrap();
    let codes: Vec<&str> = dxf.lines().map(str::trim).collect();
    let mut dxf_length = 0.0;
    for entity in dxf.split("\nLINE").skip(1) {
        let v: Vec<&str> = entity.lines().map(str::trim).skip(1).collect();
        let at = |code: &str| -> f64 {
            v.chunks(2)
                .find(|p| p[0] == code)
                .map(|p| p[1].parse().unwrap())
                .unwrap()
        };
        dxf_length += Vec2::new(at("10"), at("20")).distance(Vec2::new(at("11"), at("21")));
    }
    assert!(!codes.is_empty());
    assert!((dxf_length - want).abs() < 0.01, "dxf {dxf_length}");
}

// --- Lines across, inside and along --------------------------------------

fn circle(s: &mut Sketcher, x: f64, y: f64, radius: f64) {
    let center = add(
        s,
        Geom::Point {
            pos: Vec2::new(x, y),
        },
    );
    add(s, Geom::Circle { center, radius });
}

/// Lines joined end to end through `at`, with points of their own.
fn chain(s: &mut Sketcher, layer: LayerId, at: &[(f64, f64)]) {
    let mut add = |geom| {
        s.apply(&Command::AddEntity {
            layer,
            construction: false,
            style: Default::default(),
            geom,
        })
        .unwrap()
        .entities[0]
    };
    let p: Vec<EntityId> = at
        .iter()
        .map(|&(x, y)| {
            add(Geom::Point {
                pos: Vec2::new(x, y),
            })
        })
        .collect();
    for w in p.windows(2) {
        add(Geom::Line {
            start: w[0],
            end: w[1],
        });
    }
}

/// The length of the lines drawn, and of everything else.
fn lengths(m: &ExportModel) -> (f64, f64) {
    let (mut lines, mut curves) = (0.0, 0.0);
    for p in m.layers.iter().flat_map(|l| &l.paths) {
        for s in &p.segs {
            match s.shape {
                Shape::Line(l) => lines += l.a.distance(l.b),
                other => curves += other.length(),
            }
        }
    }
    (lines, curves)
}

fn cut_layer(s: &mut Sketcher) {
    s.apply(&Command::SetLayerProps {
        id: Document::default_layer(),
        props: LayerProps {
            operation: Some(Operation::Cut(Default::default())),
            ..Default::default()
        },
    })
    .unwrap();
}

fn open_path_errors(s: &Sketcher) -> usize {
    prepare(s.document(), false)
        .report
        .of_kind(IssueKind::OpenPath)
        .count()
}

// --- Shapes drawn afterwards ---------------------------------------------

/// Circles across the edges, well inside, and round everything: the
/// result's outline and the whole circle, each cut once. A hole drawn
/// inside a joined shape is cut.
#[test]
fn a_circle_drawn_later_is_cut_in_full() {
    for (op, outline) in OPS.into_iter().zip([360.0, 240.0, 120.0]) {
        for (x, y, r) in [
            (60.0, 30.0, 12.0),
            // In the overlap, and in `A` alone.
            (45.0, 45.0, 5.0),
            (15.0, 15.0, 5.0),
            // Across what a subtract or an intersect throws away.
            (80.0, 80.0, 15.0),
            (10.0, 10.0, 15.0),
            (45.0, 45.0, 200.0),
        ] {
            let (mut s, _) = drawing(op, &[], false);
            cut_layer(&mut s);
            circle(&mut s, x, y, r);
            let (lines, curves) = lengths(&model(&s));
            assert!(
                (lines - outline).abs() < 1e-6,
                "{op:?} {x} {y} {r}: {lines}"
            );
            assert!(
                (curves - std::f64::consts::TAU * r).abs() < 1e-6,
                "{op:?} {x} {y} {r}: {curves}"
            );
            assert_eq!(open_path_errors(&s), 0, "{op:?} {x} {y} {r}");
        }
    }
}

/// Lines and boxes inside, and two lines closing a triangle on a hidden
/// side: all cut in full. The triangle is then open, and the checks say so.
#[test]
fn lines_drawn_later_inside_are_cut_in_full() {
    for (at, open) in [
        (&[(30.0, 40.0), (45.0, 45.0), (30.0, 50.0)][..], 1),
        (&[(10.0, 20.0), (20.0, 30.0)][..], 1),
        (
            &[
                (65.0, 65.0),
                (75.0, 65.0),
                (75.0, 75.0),
                (65.0, 75.0),
                (65.0, 65.0),
            ][..],
            0,
        ),
    ] {
        let (mut s, _) = drawing(BoolOp::Union, &[], false);
        cut_layer(&mut s);
        chain(&mut s, Document::default_layer(), at);
        let added: f64 = at
            .windows(2)
            .map(|w| Vec2::new(w[0].0, w[0].1).distance(Vec2::new(w[1].0, w[1].1)))
            .sum();
        let (lines, _) = lengths(&model(&s));
        assert!((lines - 360.0 - added).abs() < 1e-6, "{at:?}: {lines}");
        assert_eq!(open_path_errors(&s), open, "{at:?}");
    }
}

/// With Follow shapes off, a circle inside is a hole in the result: the
/// circle cuts it, and the outline leaves it out.
#[test]
fn a_hole_drawn_later_is_cut_once_with_follow_off() {
    for (x, y) in [(45.0, 45.0), (15.0, 15.0)] {
        let (mut s, id) = drawing(BoolOp::Union, &[], false);
        s.apply(&Command::SetBooleanFollow { id, on: false })
            .unwrap();
        circle(&mut s, x, y, 5.0);
        let (lines, curves) = lengths(&model(&s));
        assert!((lines - 360.0).abs() < 1e-6, "{x}: {lines}");
        assert!(
            (curves - std::f64::consts::TAU * 5.0).abs() < 1e-6,
            "{x}: {curves}"
        );
    }
}

/// A circle drawn before the union and left out of it is a hole in it,
/// and is cut once.
#[test]
fn a_hole_from_before_is_cut_once() {
    for follow in [true, false] {
        let mut s = Sketcher::new(Document::new());
        cut_layer(&mut s);
        circle(&mut s, 15.0, 15.0, 5.0);
        rect(&mut s, A);
        rect(&mut s, B);
        let not_disc = |s: &Sketcher, of| {
            keys_in(s, of)
                .into_iter()
                .filter(|k| {
                    s.regions()
                        .iter()
                        .any(|r| r.key == *k && r.outer.edges.len() > 1)
                })
                .collect::<Vec<_>>()
        };
        let boolean = Boolean {
            op: BoolOp::Union,
            targets: not_disc(&s, A),
            tools: not_disc(&s, B),
            result: Some(BooleanResult {
                style: Default::default(),
                keep_sources: false,
            }),
            follow: None,
        };
        let id = s.apply(&Command::AddBoolean { boolean }).unwrap().booleans[0];
        s.apply(&Command::SetBooleanFollow { id, on: follow })
            .unwrap();
        let (lines, curves) = lengths(&model(&s));
        assert!((lines - 360.0).abs() < 1e-6, "{follow}: {lines}");
        assert!(
            (curves - std::f64::consts::TAU * 5.0).abs() < 1e-6,
            "{follow}: {curves}"
        );
    }
}

/// A box on a side that a subtract throws away loses that side, and the
/// checks say it won't cut out.
#[test]
fn a_shape_on_a_thrown_away_side_is_reported_open() {
    let (mut s, _) = drawing(BoolOp::Subtract, &[], false);
    cut_layer(&mut s);
    chain(
        &mut s,
        Document::default_layer(),
        &[(90.0, 40.0), (105.0, 40.0), (105.0, 60.0), (90.0, 60.0)],
    );
    assert_eq!(open_path_errors(&s), 1);
}

/// Three sides of a box on `A`'s right side, outside the union.
const NEIGHBOUR: [(f64, f64); 4] = [(60.0, 0.0), (75.0, 0.0), (75.0, 20.0), (60.0, 20.0)];
/// The same with a fourth side of its own, over `A`'s.
const CLOSED_NEIGHBOUR: [(f64, f64); 5] = [
    (60.0, 0.0),
    (75.0, 0.0),
    (75.0, 20.0),
    (60.0, 20.0),
    (60.0, 0.0),
];

#[test]
fn a_shared_side_is_cut_once_and_the_neighbour_stays_closed() {
    for at in [&NEIGHBOUR[..], &CLOSED_NEIGHBOUR] {
        let (mut s, _) = drawing(BoolOp::Union, &[], false);
        cut_layer(&mut s);
        chain(&mut s, Document::default_layer(), at);
        let got = pieces(&model(&s));
        assert_eq!(got.len(), 360 + 15 + 15 + 20);
        assert!(got.values().all(|n| *n == 1), "{at:?}");
        assert_eq!(open_path_errors(&s), 0, "{at:?}");
    }
}

fn hide_outline(s: &mut Sketcher, id: BooleanId) {
    let mut result = s.document().booleans()[&id].result.clone().unwrap();
    result.style.stroke_off = true;
    s.apply(&Command::SetBooleanResult {
        id,
        result: Some(result),
    })
    .unwrap();
}

#[test]
fn with_the_outline_off_the_neighbour_keeps_its_side() {
    for at in [&NEIGHBOUR[..], &CLOSED_NEIGHBOUR] {
        let (mut s, id) = drawing(BoolOp::Union, &[], false);
        cut_layer(&mut s);
        chain(&mut s, Document::default_layer(), at);
        hide_outline(&mut s, id);
        let got = pieces(&model(&s));
        // The neighbour alone, closed.
        assert_eq!(got.len(), 2 * (15 + 20), "{at:?}");
        assert!(got.values().all(|n| *n == 1), "{at:?}");
        assert_eq!(open_path_errors(&s), 0, "{at:?}");
    }
}

/// The result goes on `A`'s layer; `B` and a box on its side are on
/// another. The box's side is still cut there.
#[test]
fn a_neighbour_on_another_layer_than_the_result_keeps_its_side() {
    {
        let op = BoolOp::Union;
        let mut s = Sketcher::new(Document::new());
        let other = s
            .apply(&Command::AddLayer {
                name: "Second".to_owned(),
                colour: [0, 0, 255],
                operation: Operation::Cut(Default::default()),
            })
            .unwrap()
            .layers[0];
        cut_layer(&mut s);
        rect(&mut s, A);
        let [x0, y0, x1, y1] = B;
        chain(
            &mut s,
            other,
            &[(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)],
        );
        let boolean = Boolean {
            op,
            targets: keys_in(&s, A),
            tools: keys_in(&s, B),
            result: Some(BooleanResult {
                style: Default::default(),
                keep_sources: false,
            }),
            follow: None,
        };
        s.apply(&Command::AddBoolean { boolean }).unwrap();
        chain(
            &mut s,
            other,
            &[(90.0, 40.0), (105.0, 40.0), (105.0, 60.0), (90.0, 60.0)],
        );
        let m = model(&s);
        let mut on_second = m.clone();
        on_second.layers.retain(|l| l.id == other);
        let got = pieces(&on_second);
        assert_eq!(got.len(), 2 * (15 + 20), "{got:?}");
        assert!(got.values().all(|n| *n == 1));
        let mut on_first = m;
        on_first.layers.retain(|l| l.id != other);
        assert_eq!(pieces(&on_first).len(), 360);
        assert_eq!(open_path_errors(&s), 0);
    }
}

/// Only the sources' own curves are looked at, however much else is drawn
/// (the cost on a big trace).
#[test]
fn only_the_sources_curves_are_worked_on() {
    let (mut s, _) = drawing(BoolOp::Union, &[], false);
    for i in 0..300 {
        let x = 200.0 + f64::from(i % 20) * 10.0;
        let y = f64::from(i / 20) * 10.0;
        circle(&mut s, x, y, 3.0);
    }
    // And some within the union's own box.
    for i in 0..10 {
        circle(&mut s, 5.0 + f64::from(i) * 8.0, 75.0, 1.0);
    }
    let cut = locus_doc::boolean::replaced(s.document(), s.regions());
    assert_eq!(cut.projected, 8);
}

// --- A line cut part of the way ------------------------------------------

/// Two overlapping boxes, the second's bottom side an arch when `arched`,
/// and `A` alone minus the overlap, from single areas. `B`'s bottom is then
/// kept only where it is outside `A`.
fn single_areas(arched: bool) -> (Sketcher, BooleanId) {
    let mut s = Sketcher::new(Document::new());
    rect(&mut s, A);
    let [x0, y0, x1, y1] = B;
    if arched {
        let point = |s: &mut Sketcher, x: f64, y: f64| {
            add(
                s,
                Geom::Point {
                    pos: Vec2::new(x, y),
                },
            )
        };
        let p = [
            point(&mut s, x0, y0),
            point(&mut s, x0 + 20.0, y0 - 10.0),
            point(&mut s, x1 - 20.0, y0 - 10.0),
            point(&mut s, x1, y0),
        ];
        add(
            &mut s,
            Geom::Bezier {
                start: p[0],
                start_ctrl: p[1],
                end_ctrl: p[2],
                end: p[3],
            },
        );
        let top = [point(&mut s, x1, y1), point(&mut s, x0, y1)];
        for (start, end) in [(p[3], top[0]), (top[0], top[1]), (top[1], p[0])] {
            add(&mut s, Geom::Line { start, end });
        }
    } else {
        rect(&mut s, B);
    }
    let key = |x: f64, y: f64| {
        s.regions()
            .iter()
            .find(|r| r.contains(Vec2::new(x, y)))
            .unwrap()
            .key
            .clone()
    };
    let boolean = Boolean {
        op: BoolOp::Subtract,
        targets: vec![key(5.0, 5.0), key(45.0, 45.0)],
        tools: vec![key(45.0, 45.0)],
        result: Some(BooleanResult {
            style: Default::default(),
            keep_sources: false,
        }),
        follow: None,
    };
    let id = s.apply(&Command::AddBoolean { boolean }).unwrap().booleans[0];
    (s, id)
}

/// The kept part of a line is a path of its own from the cut, so its dashes
/// start again there; a Bezier is split, not refitted.
#[test]
fn a_line_cut_part_way_starts_again_at_the_cut() {
    for arched in [false, true] {
        let (s, _) = single_areas(arched);
        let cut = locus_doc::boolean::replaced(s.document(), s.regions());
        let (_, left) = cut.kept.iter().next().unwrap();
        assert_eq!(left.len(), 1, "{left:?}");
        let shape = Shape::from(left[0]);
        let (a, b) = match shape {
            Shape::Line(l) => (l.a, l.b),
            Shape::Cubic(c) => (c.p0, c.p1),
            other => panic!("{other:?}"),
        };
        let (from, to) = if a.x < b.x { (a, b) } else { (b, a) };
        assert!((from.x - 60.0).abs() < 1e-2, "{from:?}");
        assert!((to.x - 90.0).abs() < 1e-6, "{to:?}");
        assert_eq!(matches!(shape, Shape::Cubic(_)), arched);
    }
}

#[test]
fn convert_to_shapes_splits_a_line_cut_part_way() {
    let (mut s, id) = single_areas(false);
    let before = pieces(&model(&s));
    assert!(before.values().all(|n| *n == 1));
    let command = convert_to_shapes(s.document(), id).unwrap();
    s.apply(&command).unwrap();
    assert!(s.document().booleans().is_empty());
    assert_eq!(pieces(&model(&s)), before);
}

/// Splitting a line would take the ground from under another boolean.
#[test]
fn convert_to_shapes_refuses_to_split_what_another_boolean_uses() {
    let (mut s, id) = single_areas(false);
    rect(&mut s, OTHER);
    let key = |x: f64, y: f64| {
        s.regions()
            .iter()
            .find(|r| r.contains(Vec2::new(x, y)))
            .unwrap()
            .key
            .clone()
    };
    let boolean = Boolean {
        op: BoolOp::Union,
        targets: vec![key(75.0, 75.0)],
        tools: vec![key(120.0, 10.0)],
        result: None,
        follow: None,
    };
    s.apply(&Command::AddBoolean { boolean }).unwrap();
    let said = convert_to_shapes(s.document(), id).unwrap_err();
    assert!(said.contains("Another boolean"), "{said}");
}

// --- Against the rule worked out from the areas --------------------------

/// A box on a 10 mm grid, so that sides often run along one another.
fn grid_box() -> impl proptest::strategy::Strategy<Value = Boxed> {
    use proptest::prelude::*;
    (0..6, 0..6, 1..4, 1..4)
        .prop_map(|(x, y, w, h)| [x, y, x + w, y + h].map(|v| f64::from(v) * 10.0))
}

/// The 1 mm pieces of a box's sides, keyed as [`pieces`] keys them: twice the
/// midpoint.
fn sides([x0, y0, x1, y1]: Boxed) -> Vec<(i64, i64)> {
    let twice = |v: f64| (2.0 * v).round() as i64;
    let mut out = Vec::new();
    for i in 0..(x1 - x0).round() as i64 {
        let x = twice(x0) + 2 * i + 1;
        out.extend([(x, twice(y0)), (x, twice(y1))]);
    }
    for i in 0..(y1 - y0).round() as i64 {
        let y = twice(y0) + 2 * i + 1;
        out.extend([(twice(x0), y), (twice(x1), y)]);
    }
    out
}

fn inside([x0, y0, x1, y1]: Boxed, (x, y): (f64, f64)) -> bool {
    x > x0 && x < x1 && y > y0 && y < y1
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]

    /// Two boxes, a boolean, then a third box anywhere. Drawn: where the
    /// result's inside changes, and the third box's own sides. Once each.
    #[test]
    fn what_is_drawn_follows_from_the_areas(
        a in grid_box(), b in grid_box(), c in grid_box(), op in 0usize..3,
    ) {
        let op = OPS[op];
        proptest::prop_assume!(a != b);
        let mut s = Sketcher::new(Document::new());
        rect(&mut s, a);
        rect(&mut s, b);
        let boolean = Boolean {
            op,
            targets: keys_in(&s, a),
            tools: keys_in(&s, b),
            result: Some(BooleanResult {
                style: Default::default(),
                keep_sources: false,
            }),
            follow: None,
        };
        let id = s.apply(&Command::AddBoolean { boolean }).unwrap().booleans[0];
        s.apply(&Command::SetBooleanFollow { id, on: true }).unwrap();
        // Nothing is replaced by a boolean without a result.
        proptest::prop_assume!(s.regions().iter().any(|r| r.key.bounds == [id.get()]));
        rect(&mut s, c);
        proptest::prop_assume!(s.regions().iter().any(|r| r.key.bounds == [id.get()]));

        let result = |p| {
            let (in_a, in_b) = (inside(a, p), inside(b, p));
            match op {
                BoolOp::Union => in_a || in_b,
                BoolOp::Subtract => in_a && !in_b,
                BoolOp::Intersect => in_a && in_b,
            }
        };
        let m = model(&s);
        let got = pieces(&m);
        // A point of the outline: the result differs on its two sides.
        let off = |(kx, ky): (i64, i64)| {
            let (x, y) = (kx as f64 / 2.0, ky as f64 / 2.0);
            if kx % 2 != 0 {
                ((x, y + 0.25), (x, y - 0.25))
            } else {
                ((x + 0.25, y), (x - 0.25, y))
            }
        };
        let mut want = BTreeMap::new();
        for k in sides(a).into_iter().chain(sides(b)) {
            let (p, q) = off(k);
            if result(p) != result(q) {
                want.insert(k, 1);
            }
        }
        // The later box is cut in full.
        for k in sides(c) {
            want.insert(k, 1);
        }
        proptest::prop_assert_eq!(got, want);
    }
}

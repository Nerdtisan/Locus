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
use locus_region::{BoolOp, Region, RegionKey, Seg};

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
            fill_over: false,
        }),
        follow: None,
        picked: None,
        old_search: false,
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

/// A point inside `r`, just off the middle of one of its outer edges.
fn within(r: &Region) -> Option<Vec2> {
    r.outer.edges.iter().find_map(|e| {
        let (mid, along) = match e.seg {
            Seg::Line { a, b } => (a + (b - a) * 0.5, b - a),
            Seg::Arc {
                center,
                radius,
                start,
                sweep,
            } => {
                let out = Vec2::from_angle(start + sweep / 2.0);
                (center + out * radius, Vec2::new(-out.y, out.x))
            }
        };
        let off = Vec2::new(-along.y, along.x) * (1e-5 / along.distance(Vec2::new(0.0, 0.0)));
        [mid + off, mid - off].into_iter().find(|&p| r.contains(p))
    })
}

/// Each area inside `of`, the pieces other curves cut a square into
/// included, which `keys_in`'s boxes would miss.
fn areas_in(s: &Sketcher, [x0, y0, x1, y1]: Boxed) -> Vec<RegionKey> {
    s.regions()
        .iter()
        .filter(|r| within(r).is_some_and(|p| p.x > x0 && p.x < x1 && p.y > y0 && p.y < y1))
        .map(|r| r.key.clone())
        .collect()
}

/// Circles drawn before the boolean and not picked, crossing both squares:
/// one stays inside the union, so only its curves tell it from a source.
/// Picking the pieces on both sides of it gives the same keys, so it is
/// kept then too (a leftover line, never a missing cut).
#[test]
fn a_shape_from_before_that_was_not_picked_is_cut() {
    let mut followed = 0;
    for (x, y, r) in [(45.0, 45.0, 20.0), (60.0, 30.0, 12.0)] {
        for op in OPS {
            for follow in [true, false] {
                let mut s = Sketcher::new(Document::new());
                cut_layer(&mut s);
                circle(&mut s, x, y, r);
                rect(&mut s, A);
                rect(&mut s, B);
                let boolean = Boolean {
                    op,
                    targets: areas_in(&s, A),
                    tools: areas_in(&s, B),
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
                // Refused where the areas make no whole shape.
                if follow {
                    followed +=
                        usize::from(s.apply(&Command::SetBooleanFollow { id, on: true }).is_ok());
                }
                let (_, curves) = lengths(&model(&s));
                assert!(
                    (curves - std::f64::consts::TAU * r).abs() < 1e-6,
                    "{op:?} {follow} {r}: {curves}"
                );
            }
        }
    }
    eprintln!("followed {followed} of 6");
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
                fill_over: false,
            }),
            follow: None,
            picked: None,
            old_search: false,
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
                fill_over: false,
            }),
            follow: None,
            picked: None,
            old_search: false,
        };
        let id = s.apply(&Command::AddBoolean { boolean }).unwrap().booleans[0];
        s.apply(&Command::SetBooleanFollow { id, on: true })
            .unwrap();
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
        targets: vec![key(5.0, 5.0)],
        tools: vec![key(45.0, 45.0)],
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
        picked: None,
        old_search: false,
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
                fill_over: false,
            }),
            follow: None,
            picked: None,
            old_search: false,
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

// --- Every mode ------------------------------------------------------------

#[derive(Debug, Clone)]
enum Extra {
    Disc(f64, f64, f64),
    Box(f64, f64, f64, f64),
    Line(f64, f64, f64, f64),
}

impl Extra {
    /// Whether it is a closed shape wholly inside `of`.
    fn inside(&self, [x0, y0, x1, y1]: Boxed) -> bool {
        let [a, b, c, d] = match *self {
            Extra::Disc(x, y, r) => [x - r, y - r, x + r, y + r],
            Extra::Box(a, b, c, d) => [a, b, c, d],
            Extra::Line(..) => return false,
        };
        a > x0 && b > y0 && c < x1 && d < y1
    }

    fn holds(&self, p: Vec2) -> bool {
        match *self {
            Extra::Disc(x, y, r) => p.distance(Vec2::new(x, y)) < r,
            Extra::Box(a, b, c, d) => p.x > a && p.x < c && p.y > b && p.y < d,
            Extra::Line(..) => false,
        }
    }
}

/// Coordinates on a grid of five, so shapes cross and nest often. `n` shifts
/// each shape, so no two lie along each other.
fn extras(n: f64) -> impl proptest::strategy::Strategy<Value = Extra> {
    use proptest::prelude::*;
    let at = move || (-2i32..20).prop_map(move |v| f64::from(v) * 5.0 + n);
    let size = || (1i32..12).prop_map(|v| f64::from(v) * 5.0);
    prop_oneof![
        (at(), at(), size()).prop_map(|(x, y, r)| Extra::Disc(x, y, r)),
        (at(), at(), size(), size()).prop_map(|(x, y, w, h)| Extra::Box(x, y, x + w, y + h)),
        (at(), at(), size(), size()).prop_map(|(x, y, w, h)| Extra::Line(x, y, x + w, y + h)),
    ]
}

fn draw(s: &mut Sketcher, e: &Extra) -> Vec<EntityId> {
    let had: std::collections::BTreeSet<EntityId> =
        s.document().entities().iter().map(|(id, _)| id).collect();
    match *e {
        Extra::Disc(x, y, r) => {
            circle(s, x, y, r);
        }
        Extra::Box(x0, y0, x1, y1) => {
            rect(s, [x0, y0, x1, y1]);
        }
        Extra::Line(x0, y0, x1, y1) => {
            chain(s, Document::default_layer(), &[(x0, y0), (x1, y1)]);
        }
    }
    s.document()
        .entities()
        .iter()
        .filter(|(id, e)| !had.contains(id) && !matches!(e.geom, Geom::Point { .. }))
        .map(|(id, _)| id)
        .collect()
}

/// Of 97 points along curve `id`, how many the export cuts, and how many it
/// cuts twice.
fn cut_points(s: &Sketcher, model: &ExportModel, id: EntityId) -> (usize, usize) {
    let (mut once, mut twice) = (0, 0);
    for i in 0..97 {
        let t = (f64::from(i) + 0.377) / 97.0;
        let q = match s.document().line(id) {
            Some(l) => l.a + (l.b - l.a) * t,
            None => {
                let c = s.document().circle(id).unwrap();
                c.center + Vec2::from_angle(t * std::f64::consts::TAU) * c.radius
            }
        };
        let n = model
            .layers
            .iter()
            .flat_map(|l| &l.paths)
            .flat_map(|p| &p.segs)
            .filter(|seg| match seg.shape {
                Shape::Line(l) => l.distance_to(q) < 1e-6,
                Shape::Arc(a) => a.closest_point(q).distance(q) < 1e-6,
                Shape::Circle(c) => c.closest_point(q).distance(q) < 1e-6,
                Shape::Cubic(c) => c.distance_to(q) < 1e-6,
            })
            .count();
        once += usize::from(n > 0);
        twice += usize::from(n > 1);
    }
    (once, twice)
}

/// Move the points curve `id` hangs on.
fn shift(s: &mut Sketcher, id: EntityId, to: impl Fn(Vec2) -> Vec2) {
    let points = match s.document().entity(id).map(|e| e.geom.clone()) {
        Some(Geom::Line { start, end }) => vec![start, end],
        Some(Geom::Circle { center, .. }) => vec![center],
        _ => Vec::new(),
    };
    for id in points {
        if let Some(Geom::Point { pos }) = s.document().entity(id).map(|e| e.geom.clone()) {
            let geom = Geom::Point { pos: to(pos) };
            let _ = s.apply(&Command::ModifyEntity { id, geom });
        }
    }
}

/// Whether straight line `id` runs along another line for part of its length.
fn lies_along(s: &Sketcher, id: EntityId) -> bool {
    let doc = s.document();
    let Some(l) = doc.line(id) else {
        return false;
    };
    let way = (l.b - l.a) * (1.0 / l.a.distance(l.b));
    let off = |p: Vec2| ((p.x - l.a.x) * way.y - (p.y - l.a.y) * way.x).abs();
    let along = |p: Vec2| (p.x - l.a.x) * way.x + (p.y - l.a.y) * way.y;
    doc.entities().iter().any(|(other, e)| {
        other != id
            && !e.construction
            && doc.line(other).is_some_and(|o| {
                let (from, to) = (along(o.a), along(o.b));
                off(o.a) < 1e-9
                    && off(o.b) < 1e-9
                    && from.max(to).min(l.a.distance(l.b)) - from.min(to).max(0.0) > 1e-9
            })
    })
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config {
        cases: std::env::var("BOOLEAN_CASES").ok().and_then(|n| n.parse().ok()).unwrap_or(128),
        failure_persistence: None,
        ..Default::default()
    })]

    /// Whatever isn't one of the picked shapes is cut once, over its whole
    /// length, in every mode, whatever is drawn, moved, turned or deleted
    /// afterwards.
    #[test]
    fn every_other_curve_is_cut_once_in_full(
        op in 0usize..3,
        mode in 0usize..3,
        (bx, by) in (1i32..11, 1i32..11),
        before in proptest::collection::vec(extras(1.0), 0..2),
        before_two in proptest::collection::vec(extras(2.0), 0..2),
        later in proptest::collection::vec(extras(3.0), 0..2),
        later_two in proptest::collection::vec(extras(4.0), 0..2),
        mask in proptest::collection::vec(proptest::bool::weighted(0.7), 64),
        then in proptest::option::of((0usize..10, 0usize..3, -6i32..7, -6i32..7)),
    ) {
        let op = OPS[op];
        let b = [f64::from(bx) * 5.0, f64::from(by) * 5.0];
        let b = [b[0], b[1], b[0] + 60.0, b[1] + 60.0];
        let mut s = Sketcher::new(Document::new());
        cut_layer(&mut s);
        let mut other = Vec::new();
        for e in before.iter().chain(&before_two) {
            other.extend(draw(&mut s, e));
        }
        let had: std::collections::BTreeSet<EntityId> =
            s.document().entities().iter().map(|(id, _)| id).collect();
        rect(&mut s, A);
        rect(&mut s, b);
        let squares: Vec<EntityId> = s
            .document()
            .entities()
            .iter()
            .filter(|(id, e)| !had.contains(id) && !matches!(e.geom, Geom::Point { .. }))
            .map(|(id, _)| id)
            .collect();
        // Picking a whole square leaves a shape nested in it as a hole.
        let picked = |of: Boxed| {
            let mut keys = areas_in(&s, of);
            keys.retain(|k| {
                let at = s.regions().iter().find(|r| r.key == *k).and_then(within);
                !at.is_some_and(|p| {
                    before
                        .iter()
                        .chain(&before_two)
                        .any(|e| mode != 2 && e.inside(of) && e.holds(p))
                })
            });
            keys
        };
        let (mut targets, mut tools) = (picked(A), picked(b));
        // Mode 2: some of the areas only, as single areas are picked.
        let mut bounding = std::collections::BTreeSet::new();
        if mode == 2 {
            let mut i = 0;
            let mut some = |_: &RegionKey| {
                i += 1;
                mask[i % mask.len()]
            };
            targets.retain(&mut some);
            tools.retain(&mut some);
            bounding.extend(
                targets.iter().chain(&tools).flat_map(|k| k.bounds.iter().copied()),
            );
        }
        proptest::prop_assume!(!targets.is_empty() && !tools.is_empty());
        let boolean = Boolean {
            op,
            targets,
            tools,
            result: Some(BooleanResult { style: Default::default(), keep_sources: false, fill_over: false }),
            follow: None,
            picked: None,
            old_search: false,
        };
        let added = s.apply(&Command::AddBoolean { boolean });
        proptest::prop_assume!(added.is_ok());
        let id = added.unwrap().booleans[0];
        if mode == 0 {
            // Refused where the areas make no whole shape.
            let _ = s.apply(&Command::SetBooleanFollow { id, on: true });
        }
        // Single areas: a curve round a picked area may have been a source.
        other.retain(|e| !bounding.contains(&e.get()));
        for e in later.iter().chain(&later_two) {
            other.extend(draw(&mut s, e));
        }
        // Afterwards something is moved, turned or deleted: a shape that was
        // not picked, or a side of a square.
        if let Some((which, how, dx, dy)) = then {
            let target = other
                .get(which)
                .copied()
                .unwrap_or_else(|| squares[which % squares.len()]);
            let by = Vec2::new(f64::from(dx) * 5.0, f64::from(dy) * 5.0);
            match how {
                0 => shift(&mut s, target, |p| p + by),
                1 => {
                    let turn = f64::from(dx) * 0.3;
                    let about = Vec2::new(30.0, 30.0) + by;
                    shift(&mut s, target, |p| {
                        let d = p - about;
                        about + Vec2::from_angle(d.y.atan2(d.x) + turn) * d.distance(Vec2::new(0.0, 0.0))
                    });
                }
                _ => {
                    if s.apply(&Command::DeleteEntity { id: target }).is_ok() {
                        other.retain(|&c| c != target);
                    }
                }
            }
        }
        let model = model(&s);
        for c in other {
            if s.document().line(c).is_some_and(|l| l.a.distance(l.b) < 1e-6) {
                continue;
            }
            let (once, twice) = cut_points(&s, &model, c);
            proptest::prop_assert_eq!(once, 97, "curve {} is not cut in full", c.get());
            // A point where curves cross may be met twice. Two lines drawn
            // along each other are two cuts, as they were drawn.
            proptest::prop_assert!(twice <= 2 || lies_along(&s, c), "curve {} is cut twice: {} points", c.get(), twice);
        }
    }
}

/// Drawings the property test above lost a cut on, kept: the circle, a
/// second square at `b`, and one shape drawn afterwards.
#[test]
fn a_shape_nobody_picked_survives_holes_and_later_edits() {
    for (op, follow, b, disc, later) in [
        // A hole in the second square, clear of the first.
        (1, true, [40.0, 10.0, 100.0, 70.0], (67.0, 17.0, 5.0), None),
        // A hole in the second square that the first partly covers.
        (0, true, [15.0, 10.0, 75.0, 70.0], (52.0, 25.6, 10.0), None),
        (0, false, [15.0, 10.0, 75.0, 70.0], (52.0, 25.6, 10.0), None),
        // A later shape cuts one half of the circle, so the other half is
        // left with the number a stored key still names (#868).
        (
            0,
            false,
            [5.0, 5.0, 65.0, 65.0],
            (52.0, 25.6, 10.0),
            Some(Extra::Box(38.0, 0.9, 43.0, 25.9)),
        ),
        (
            0,
            false,
            [15.0, 10.0, 75.0, 70.0],
            (46.0, 46.0, 20.0),
            Some(Extra::Box(4.0, 4.0, 29.0, 39.0)),
        ),
    ] {
        let mut s = Sketcher::new(Document::new());
        cut_layer(&mut s);
        let circle = draw(&mut s, &Extra::Disc(disc.0, disc.1, disc.2))[0];
        rect(&mut s, A);
        rect(&mut s, b);
        // Whole squares: a circle wholly inside one is a hole in it.
        let picked = |of: Boxed| {
            let mut keys = areas_in(&s, of);
            let hole = Extra::Disc(disc.0, disc.1, disc.2);
            keys.retain(|k| {
                let at = s.regions().iter().find(|r| r.key == *k).and_then(within);
                !(hole.inside(of) && at.is_some_and(|p| hole.holds(p)))
            });
            keys
        };
        let boolean = Boolean {
            op: OPS[op],
            targets: picked(A),
            tools: picked(b),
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
        if follow {
            let _ = s.apply(&Command::SetBooleanFollow { id, on: true });
        }
        if let Some(e) = &later {
            draw(&mut s, e);
        }
        let (once, twice) = cut_points(&s, &model(&s), circle);
        assert_eq!(once, 97, "{op} {follow} {disc:?} {later:?}");
        assert!(twice <= 2, "{op} {follow} {disc:?}: {twice}");
    }
}

/// Two areas picked one by one and joined: the line between them was merged
/// across, so it goes.
#[test]
fn a_line_between_two_single_areas_joined_goes() {
    let mut s = Sketcher::new(Document::new());
    cut_layer(&mut s);
    circle(&mut s, 60.0, 30.0, 12.0);
    rect(&mut s, A);
    let at = |s: &Sketcher, x: f64| {
        s.regions()
            .iter()
            .find(|r| r.contains(Vec2::new(x, 30.0)))
            .unwrap()
            .key
            .clone()
    };
    let boolean = Boolean {
        op: BoolOp::Union,
        targets: vec![at(&s, 10.0)],
        tools: vec![at(&s, 55.0)],
        result: Some(BooleanResult {
            style: Default::default(),
            keep_sources: false,
            fill_over: false,
        }),
        follow: None,
        picked: None,
        old_search: false,
    };
    s.apply(&Command::AddBoolean { boolean }).unwrap();
    // Half the circle was between the two areas; the other half bounds
    // neither and stays.
    let (_, curves) = lengths(&model(&s));
    assert!(
        (curves - std::f64::consts::TAU * 6.0).abs() < 1e-6,
        "{curves}"
    );
}

/// A union of `A` and `B`, Follow shapes off, with its sides' line ids in the
/// order drawn: `A`'s four, then `B`'s.
fn joined() -> (Sketcher, BooleanId, Vec<EntityId>) {
    let mut s = Sketcher::new(Document::new());
    cut_layer(&mut s);
    rect(&mut s, A);
    rect(&mut s, B);
    let lines = curves(&s);
    let boolean = Boolean {
        op: BoolOp::Union,
        targets: areas_in(&s, A),
        tools: areas_in(&s, B),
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
    (s, id, lines)
}

fn curves(s: &Sketcher) -> Vec<EntityId> {
    s.document()
        .entities()
        .iter()
        .filter(|(_, e)| !matches!(e.geom, Geom::Point { .. }))
        .map(|(id, _)| id)
        .collect()
}

fn cut_length(s: &Sketcher) -> f64 {
    lengths(&model(s)).0
}

fn picked(s: &Sketcher, id: BooleanId) -> locus_doc::Picked {
    s.document().boolean(id).unwrap().picked.clone().unwrap()
}

/// Both squares whole: all eight sides may lose stretches, and each square is
/// one face of the sides alone, however the whole drawing cuts it up.
#[test]
fn the_picks_are_stored_apart_from_what_is_drawn_later() {
    let (mut s, id, lines) = joined();
    let stored = picked(&s, id);
    assert_eq!(
        stored.removes,
        lines.iter().map(|l| l.get()).collect::<Vec<_>>()
    );
    assert_eq!((stored.targets.len(), stored.tools.len()), (2, 2));
    for a in stored.targets.iter().chain(&stored.tools) {
        assert_eq!(a.left.len(), a.key.bounds.len());
    }
    circle(&mut s, 60.0, 15.0, 8.0);
    assert_eq!(picked(&s, id), stored);
    // Moving the second square keeps which side of each curve a face is on.
    let sides = |p: &locus_doc::Picked| -> Vec<(Vec<u64>, Vec<bool>)> {
        p.targets
            .iter()
            .chain(&p.tools)
            .map(|a| (a.key.bounds.clone(), a.left.clone()))
            .collect()
    };
    for line in &lines[4..] {
        shift(&mut s, *line, |p| p + Vec2::new(1.0, 0.0));
    }
    assert_eq!(sides(&picked(&s, id)), sides(&stored));
}

/// A picked side split in pieces stays picked: the drawing cuts the same, and
/// undo, redo and reopening keep it so.
#[test]
fn a_picked_side_split_or_trimmed_stays_picked() {
    let (mut s, id, lines) = joined();
    let was = cut_length(&s);
    let before = picked(&s, id);
    // A's top side, inside B from x = 30.
    let side = lines[2];
    let split = locus_doc::modify::split(s.document(), side, Vec2::new(10.0, 60.0));
    let split =
        split.or_else(|_| locus_doc::modify::split(s.document(), side, Vec2::new(45.0, 60.0)));
    s.apply(&split.unwrap().command).unwrap();
    let after = picked(&s, id);
    assert!(after.removes.len() > before.removes.len(), "{after:?}");
    assert!((cut_length(&s) - was).abs() < 1e-6, "{}", cut_length(&s));
    s.undo().unwrap();
    assert_eq!(picked(&s, id), before);
    s.redo().unwrap();
    assert_eq!(picked(&s, id), after);
    let text = locus_doc::file::save(s.document()).unwrap();
    let again = Sketcher::new(locus_doc::file::load(&text).unwrap());
    assert_eq!(picked(&again, id), after);
    assert!((cut_length(&again) - was).abs() < 1e-6);
    // Trim the part inside the other square away: what is left is still picked.
    let (mut s, _, lines) = joined();
    let trim = locus_doc::modify::trim(s.document(), lines[2], Vec2::new(45.0, 60.0));
    s.apply(&trim.unwrap().command).unwrap();
    // That opens A, so the union has no result and every line left is cut.
    assert!((cut_length(&s) - 450.0).abs() < 1e-6, "{}", cut_length(&s));
}

/// A copy of a picked side, a line drawn over one, a mirrored and a repeated
/// circle are not picked: each is cut in full.
#[test]
fn copies_of_picked_curves_are_cut_in_full() {
    let (mut s, id, lines) = joined();
    let stored = picked(&s, id);
    // Over A's top side, inside B.
    let over = draw(&mut s, &Extra::Line(30.0, 60.0, 60.0, 60.0))[0];
    let copy = draw(&mut s, &Extra::Line(0.0, 100.0, 60.0, 100.0))[0];
    let disc = draw(&mut s, &Extra::Disc(60.0, 60.0, 8.0))[0];
    let axis = lines[0];
    let mirrored = s
        .apply(&Command::AddRecipe {
            kind: locus_doc::RecipeKind::Mirror { axis },
            sources: vec![disc],
        })
        .unwrap();
    assert_eq!(picked(&s, id), stored);
    let m = model(&s);
    let mut all = vec![over, copy, disc];
    all.extend(
        mirrored
            .entities
            .iter()
            .copied()
            .filter(|e| s.document().circle(*e).is_some()),
    );
    for c in all {
        assert_eq!(cut_points(&s, &m, c).0, 97, "{}", c.get());
    }
}

#[test]
fn a_filleted_or_deleted_picked_side_cuts_everything_left() {
    let (mut s, _, lines) = joined();
    let plan = locus_doc::corner::fillet(s.document(), lines[0], lines[1], 5.0).unwrap();
    s.apply(&plan.command).unwrap();
    let m = model(&s);
    let arc = curves(&s)
        .into_iter()
        .find(|c| s.document().arc(*c).is_some())
        .unwrap();
    assert!(!m.layers.is_empty() && s.document().arc(arc).is_some());
    let (mut s, _, lines) = joined();
    s.apply(&Command::DeleteEntity { id: lines[0] }).unwrap();
    let m = model(&s);
    for c in curves(&s) {
        assert_eq!(cut_points(&s, &m, c).0, 97, "{}", c.get());
    }
}

/// `text` without its `picked` entries, as an older build wrote it.
fn without_picks(text: &str) -> String {
    let mut out = text.to_owned();
    while let Some(start) = out.find("picked: Some((") {
        let mut depth = 0;
        let end = out[start..]
            .char_indices()
            .find(|(_, c)| {
                match c {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => return false,
                }
                depth == 0
            })
            .map(|(i, _)| start + i + 1)
            .unwrap();
        let comma = usize::from(out[end..].starts_with(','));
        out.replace_range(start..end + comma, "");
    }
    out.replace("format_version: 54", "format_version: 53")
}

fn old_findings(s: &Sketcher) -> usize {
    locus_export::validate(&model(s))
        .of_kind(IssueKind::OldBoolean)
        .count()
}

/// A file from before v54 removes no line, says so, and Edit then Apply, with
/// the same picks, fixes it.
#[test]
fn an_older_file_cuts_every_line_until_edit_and_apply() {
    let (s, id, _) = joined();
    let fixed = cut_length(&s);
    let text = without_picks(&locus_doc::file::save(s.document()).unwrap());
    assert!(!text.contains("picked"), "{text}");
    let mut old = Sketcher::new(locus_doc::file::load(&text).unwrap());
    assert!(old.document().boolean(id).unwrap().picked.is_none());
    assert!(
        (cut_length(&old) - 480.0).abs() < 1e-6,
        "{}",
        cut_length(&old)
    );
    assert_eq!(old_findings(&old), 1);
    let boolean = old.document().boolean(id).unwrap().clone();
    old.apply(&Command::EditBoolean { id, boolean }).unwrap();
    assert!((cut_length(&old) - fixed).abs() < 1e-6);
    assert_eq!(old_findings(&old), 0);
    old.undo().unwrap();
    assert_eq!(old_findings(&old), 1);
}

/// Picks naming curves that don't exist, points, or nothing that closes load,
/// and remove no line.
#[test]
fn nonsense_picks_load_and_keep_every_line() {
    let (s, id, lines) = joined();
    let text = locus_doc::file::save(s.document()).unwrap();
    let start = text.find("removes: [").unwrap();
    let end = start + text[start..].find(']').unwrap() + 1;
    for nonsense in [
        "removes: [999999, 1, 2, 18446744073709551615]",
        "removes: []",
    ] {
        let mut bad = text.clone();
        bad.replace_range(start..end, nonsense);
        let bad = Sketcher::new(locus_doc::file::load(&bad).unwrap());
        let m = model(&bad);
        for &c in &lines {
            assert_eq!(cut_points(&bad, &m, c).0, 97, "{nonsense}");
        }
        assert!(bad.document().boolean(id).is_some());
    }
}

/// Turning Follow shapes off stores the shapes followed until then, not what
/// was drawn inside them since.
#[test]
fn follow_shapes_off_keeps_the_followed_outlines_as_the_picks() {
    let (mut s, id, lines) = joined();
    s.apply(&Command::SetBooleanFollow { id, on: true })
        .unwrap();
    let hole = draw(&mut s, &Extra::Disc(15.0, 15.0, 5.0))[0];
    s.apply(&Command::SetBooleanFollow { id, on: false })
        .unwrap();
    assert_eq!(
        picked(&s, id).removes,
        lines.iter().map(|l| l.get()).collect::<Vec<_>>()
    );
    assert_eq!(cut_points(&s, &model(&s), hole).0, 97);
}

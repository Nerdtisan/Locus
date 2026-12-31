// SPDX-License-Identifier: AGPL-3.0-or-later
//! #1043: halftone dots cut out as holes on Cut and Drag knife layers
//! (SPEC §6.3, §7, §8).
#![allow(clippy::unwrap_used)]

use locus_doc::halftone::{DotPattern, Halftone, Tone};
use locus_doc::region_fill::RegionFill;
use locus_doc::{
    Command, Compensation, CutParams, Document, DragKnifeParams, Editor, Geom, LayerProps,
    Operation,
};
use locus_export::{ExportModel, IssueKind, Prepared, Shape, prepare, to_dxf_model, validate};
use locus_export::{Severity, travel_length};
use locus_geom::Vec2;

fn dots(spacing: f64, largest: f64) -> Halftone {
    Halftone {
        tone: Tone::Even,
        angle: 0.0,
        spacing,
        smallest: 0.0,
        largest,
        cut_holes: true,
        ..Halftone::default()
    }
}

fn cut(kerf: f64, compensation: Compensation) -> Operation {
    Operation::Cut(CutParams {
        kerf_width: kerf,
        compensation,
        passes: 1,
    })
}

/// A circle of radius `r` about the origin, halftoned with `h`, on a layer
/// with `op`.
fn disc(r: f64, h: Halftone, op: Operation) -> Editor {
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
    let center = add(Geom::Point { pos: Vec2::ZERO });
    add(Geom::Circle { center, radius: r });
    let regions = locus_doc::regions::regions(ed.document())
        .iter()
        .map(|r| r.key.clone())
        .collect();
    ed.apply(&Command::SetRegionFill {
        regions,
        fill: Some(RegionFill {
            halftone: Some(Box::new(h)),
            ..RegionFill::colour([200, 0, 0])
        }),
    })
    .unwrap();
    ed.apply(&Command::SetLayerProps {
        id: Document::default_layer(),
        props: LayerProps {
            operation: Some(op),
            ..Default::default()
        },
    })
    .unwrap();
    ed
}

fn made(ed: &Editor) -> Prepared {
    prepare(ed.document(), false)
}

/// The circles of the only layer, without the outline (the widest).
fn holes(model: &ExportModel, outline: f64) -> Vec<(Vec2, f64)> {
    model.layers[0]
        .paths
        .iter()
        .filter_map(|p| match p.segs[..] {
            [ref s] => match s.shape {
                Shape::Circle(c) if (c.radius - outline).abs() > 1.0 => Some((c.center, c.radius)),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// The least material between two holes, and between a hole and the outline.
fn least(holes: &[(Vec2, f64)], outline: f64) -> (f64, f64) {
    let between = holes
        .iter()
        .enumerate()
        .flat_map(|(i, a)| {
            holes[i + 1..]
                .iter()
                .map(move |b| a.0.distance(b.0) - a.1 - b.1)
        })
        .fold(f64::MAX, f64::min);
    let edge = holes
        .iter()
        .map(|h| outline - h.0.distance(Vec2::ZERO) - h.1)
        .fold(f64::MAX, f64::min);
    (between, edge)
}

#[test]
fn with_the_box_off_only_the_outline_is_cut() {
    let h = Halftone {
        cut_holes: false,
        ..dots(2.0, 1.0)
    };
    let p = made(&disc(20.0, h, cut(0.0, Compensation::None)));
    assert_eq!(p.model.layers[0].paths.len(), 1);
    assert_eq!(p.model.lost_fills(None).len(), 1);
    assert!(p.model.layers[0].hole_notes.is_empty());
    let said = p.model.left_out("svg", None, false);
    assert!(said[0].halftone, "{said:?}");
    assert!(
        said[0].message.contains("Tick Cut dots out as holes"),
        "{said:?}"
    );
    assert!(p.model.left_out("dxf", None, false)[0].halftone);
}

#[test]
fn holes_keep_their_distance_from_each_other_and_the_edge_and_go_first() {
    let p = made(&disc(20.0, dots(2.0, 1.0), cut(0.0, Compensation::None)));
    let found = holes(&p.model, 20.0);
    assert!(found.len() > 200, "{}", found.len());
    let paths = &p.model.layers[0].paths;
    assert_eq!(paths.len(), found.len() + 1);
    assert!(matches!(paths.last().unwrap().segs[0].shape, Shape::Circle(c) if c.radius == 20.0));
    let (between, edge) = least(&found, 20.0);
    assert!(
        between >= 0.5 - 1e-9 && edge >= 0.5 - 1e-9,
        "{between} {edge}"
    );
    let note = &p.model.layers[0].hole_notes[0];
    assert_eq!((note.cut, note.small, note.smaller), (found.len(), 0, 0));
    assert!(note.edge > 0);
    assert!(p.model.lost_fills(None).is_empty());
    assert!(p.model.fills.is_empty());
    assert!(!p.blocked() && validate(&p.model).counts().errors == 0);
}

#[test]
fn dots_too_big_for_the_material_kept_are_cut_smaller() {
    let ed = disc(20.0, dots(2.0, 1.9), cut(0.0, Compensation::None));
    let p = made(&ed);
    let found = holes(&p.model, 20.0);
    assert!(found.iter().all(|h| h.1 <= 0.75 + 1e-9));
    assert_eq!(p.model.layers[0].hole_notes[0].smaller, found.len());
    let fill = ed.document().region_fills().values().next().unwrap();
    assert_eq!(fill.halftone.as_ref().unwrap().largest, 1.9);
}

#[test]
fn what_is_left_after_the_burn_is_kept_between_holes_and_at_the_edge() {
    const KERF: f64 = 0.2;
    // (compensation, the hole's path radius, the outline's path radius)
    for (compensation, hole, outline) in [
        (Compensation::None, 0.5, 20.0),
        (Compensation::Outside, 0.4, 20.1),
        (Compensation::Inside, 0.6, 19.9),
    ] {
        let p = made(&disc(20.0, dots(2.0, 1.0), cut(KERF, compensation)));
        let found = holes(&p.model, 20.0);
        assert!(!found.is_empty(), "{compensation:?}");
        assert!(
            found.iter().all(|h| (h.1 - hole).abs() < 1e-9),
            "{compensation:?} {}",
            found[0].1
        );
        let path = p.model.layers[0].paths.last().unwrap().bbox().unwrap();
        assert!(
            ((path.max.x - path.min.x) / 2.0 - outline).abs() < 1e-3,
            "{compensation:?} {path:?}"
        );
        // The beam takes half the kerf each side of every path.
        let (between, edge) = least(&found, outline);
        let (between, edge) = (between - KERF, edge - KERF);
        assert!(between >= 0.5 - 1e-9, "{compensation:?} {between}");
        assert!(edge >= 0.5 - 1e-9, "{compensation:?} {edge}");
        // And no more than that is asked of the holes.
        assert!(between < 0.5 + 0.55, "{compensation:?} {between}");
    }
}

#[test]
fn dots_too_small_to_cut_are_left_out_and_said() {
    let p = made(&disc(20.0, dots(2.0, 0.25), cut(0.0, Compensation::None)));
    let note = &p.model.layers[0].hole_notes[0];
    assert_eq!(note.cut, 0);
    assert!(note.small > 200);
    assert_eq!(p.model.layers[0].paths.len(), 1);
    assert!(
        p.report.issues.iter().any(|i| {
            i.kind == IssueKind::HalftoneHoles && i.message.contains("too small to cut")
        })
    );
}

#[test]
fn a_drag_knife_cuts_them_with_its_blade_offset() {
    let knife = |o| Operation::DragKnife(DragKnifeParams { blade_offset: o });
    let p = made(&disc(20.0, dots(2.0, 1.2), knife(0.25)));
    let note = &p.model.layers[0].hole_notes[0];
    assert!(note.cut > 200 && note.small == 0, "{note:?}");
    let small = made(&disc(20.0, dots(2.0, 0.9), knife(0.25)));
    assert_eq!(small.model.layers[0].hole_notes[0].cut, 0);
}

#[test]
fn squares_and_diamonds_are_cut_as_their_shapes() {
    for pattern in [DotPattern::Square, DotPattern::Diamond] {
        let h = Halftone {
            pattern,
            ..dots(3.0, 2.0)
        };
        let p = made(&disc(20.0, h, cut(0.0, Compensation::None)));
        let paths = &p.model.layers[0].paths;
        assert!(paths.len() > 50, "{pattern:?} {}", paths.len());
        for hole in &paths[..paths.len() - 1] {
            assert_eq!(hole.segs.len(), 4);
            assert!(hole.segs.iter().all(|s| {
                matches!(s.shape, Shape::Line(l) if l.a.distance(Vec2::ZERO) <= 19.5 + 1e-6)
            }));
        }
    }
}

/// The point `t` of the way along a line, arc or circle.
fn at(shape: &Shape, t: f64) -> Vec2 {
    match shape {
        Shape::Line(l) => l.a + (l.b - l.a) * t,
        Shape::Arc(a) => a.center + Vec2::from_angle(a.start_angle() + a.sweep() * t) * a.radius(),
        Shape::Circle(c) => c.center + Vec2::from_angle(std::f64::consts::TAU * t) * c.radius,
        Shape::Cubic(_) => Vec2::ZERO,
    }
}

/// Every drawn point of the paths but the outlines, from the middle.
fn reaches(model: &ExportModel, rims: &[f64]) -> Vec<f64> {
    model.layers[0]
        .paths
        .iter()
        .filter(|p| {
            !p.segs.iter().all(|s| {
                let r = at(&s.shape, 0.5).distance(Vec2::ZERO);
                rims.iter().any(|rim| (r - rim).abs() < 0.3)
            })
        })
        .flat_map(|p| &p.segs)
        .flat_map(|s| (0..=8).map(|k| at(&s.shape, f64::from(k) / 8.0).distance(Vec2::ZERO)))
        .collect()
}

fn lines(largest: f64) -> Halftone {
    Halftone {
        pattern: DotPattern::Line,
        ..dots(2.0, largest)
    }
}

#[test]
fn lines_are_cut_as_slots_with_a_solid_rim_round_the_shape_and_its_holes() {
    // A ring: a circle of 8 inside one of 20, the ring filled.
    let mut ed = disc(20.0, lines(1.0), cut(0.0, Compensation::None));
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
    let center = add(Geom::Point { pos: Vec2::ZERO });
    add(Geom::Circle {
        center,
        radius: 8.0,
    });
    let p = made(&ed);
    let note = &p.model.layers[0].hole_notes[0];
    assert!(note.slots && note.cut > 20, "{note:?}");
    assert_eq!(p.model.layers[0].paths.len(), note.cut + 2);
    let reach = reaches(&p.model, &[20.0, 8.0]);
    let (near, far) = reach
        .iter()
        .fold((f64::MAX, f64::MIN), |(a, b), r| (a.min(*r), b.max(*r)));
    assert!(near >= 8.5 - 1e-3 && far <= 19.5 + 1e-3, "{near} {far}");
    assert!(near < 8.8 && far > 19.2, "{near} {far}");
    assert!(p.model.lost_fills(None).is_empty());
}

#[test]
fn slots_too_narrow_to_cut_are_left_out_and_counted() {
    let p = made(&disc(20.0, lines(0.25), cut(0.0, Compensation::None)));
    let note = &p.model.layers[0].hole_notes[0];
    assert_eq!(note.cut, 0);
    assert!(note.small > 10, "{note:?}");
    assert!(
        p.report.issues.iter().any(|i| {
            i.kind == IssueKind::HalftoneHoles && i.message.contains("slots left out")
        })
    );
}

#[test]
fn dxf_holds_the_holes_as_circles() {
    let p = made(&disc(20.0, dots(2.0, 1.0), cut(0.0, Compensation::None)));
    let dxf = String::from_utf8(to_dxf_model(&p.model)).unwrap();
    assert_eq!(
        dxf.matches("\nCIRCLE\n").count(),
        p.model.layers[0].paths.len()
    );
}

#[test]
fn more_than_a_thousand_holes_warn_without_blocking() {
    let p = made(&disc(60.0, dots(2.0, 1.0), cut(0.0, Compensation::None)));
    let said: Vec<_> = p
        .report
        .issues
        .iter()
        .filter(|i| i.kind == IssueKind::HalftoneHoles && i.severity == Severity::Warning)
        .collect();
    assert_eq!(said.len(), 1);
    assert!(
        said[0].message.contains("halftone holes"),
        "{}",
        said[0].message
    );
    assert!(!p.blocked());
}

#[test]
fn the_machine_goes_back_and_forth_the_same_way_every_time() {
    // About 100 x 100 mm.
    let ed = disc(56.0, dots(2.0, 1.0), cut(0.0, Compensation::None));
    let p = made(&ed);
    assert_eq!(made(&ed).model.layers[0].paths, p.model.layers[0].paths);
    let mut rows = p.model.clone();
    let paths = &mut rows.layers[0].paths;
    paths.pop();
    let went = travel_length(&rows);
    // Every row from the left, as they were before.
    rows.layers[0].paths.sort_by(|a, b| {
        let (a, b) = (a.start(), b.start());
        a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x))
    });
    let flying_back = travel_length(&rows);
    assert!(went < 0.6 * flying_back, "{went} {flying_back}");
}

#[test]
fn a_line_ending_inside_the_halftone_is_said_to_cross_its_holes() {
    let mut ed = disc(20.0, dots(2.0, 1.0), cut(0.0, Compensation::None));
    let crossing = |p: &Prepared| {
        p.report
            .issues
            .iter()
            .find(|i| i.kind == IssueKind::SelfIntersection)
            .map(|i| i.message.clone())
    };
    assert_eq!(crossing(&made(&ed)), None);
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
    // Along a row of holes, both ends inside.
    let start = add(Geom::Point {
        pos: Vec2::new(-5.0, 0.0),
    });
    let end = add(Geom::Point {
        pos: Vec2::new(5.0, 0.0),
    });
    add(Geom::Line { start, end });
    let said = crossing(&made(&ed)).unwrap();
    assert!(said.contains("cross 5 halftone holes"), "{said}");
}

#[test]
fn no_room_for_holes_is_not_called_too_many_dots() {
    let mut h = dots(2.0, 1.0);
    h.keep = 2.0;
    let p = made(&disc(20.0, h, cut(0.0, Compensation::None)));
    let said: Vec<_> = p
        .report
        .issues
        .iter()
        .filter(|i| i.kind == IssueKind::HalftoneDots)
        .map(|i| i.message.as_str())
        .collect();
    assert_eq!(
        said,
        ["halftone left out: no room for holes: make the spacing larger or keep less between them"]
    );
}

#[test]
fn smaller_holes_say_what_they_keep() {
    let p = made(&disc(20.0, dots(2.0, 1.6), cut(0.0, Compensation::None)));
    let said = p
        .report
        .issues
        .iter()
        .find(|i| i.message.contains("cut smaller than shown"))
        .map(|i| i.message.clone())
        .unwrap();
    assert!(
        said.ends_with("cut smaller than shown, to keep 0.50 mm between them"),
        "{said}"
    );
}

/// Figures for #1043, not a check: run with
/// `cargo test --release -p locus-export --test halftone_holes -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn time_ten_thousand_holes() {
    use std::time::Instant;
    let ed = disc(113.0, dots(2.0, 1.0), cut(0.2, Compensation::Outside));
    let t = Instant::now();
    let p = made(&ed);
    println!(
        "prepare with holes: {:?}, {} holes",
        t.elapsed(),
        p.model.layers[0].hole_notes[0].cut
    );
    // What it would cost were the holes ordinary paths.
    let t = Instant::now();
    let report = validate(&p.model);
    println!(
        "validate every path: {:?} ({} errors)",
        t.elapsed(),
        report.counts().errors
    );
    let mut model = p.model.clone();
    let t = Instant::now();
    locus_export::order(&mut model);
    println!("order every path: {:?}", t.elapsed());
}

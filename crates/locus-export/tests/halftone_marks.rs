// SPDX-License-Identifier: AGPL-3.0-or-later
//! #1043: halftone dots drawn by a pen plotter and engraved by an Engrave
//! layer (SPEC §6.3, §7, §8).
#![allow(clippy::unwrap_used)]

use locus_doc::halftone::{DotPattern, Halftone, Tone};
use locus_doc::region_fill::RegionFill;
use locus_doc::{
    Command, Document, Editor, EngraveMode, EngraveParams, Geom, LayerProps, Operation,
};
use locus_export::{
    ExportPath, IssueKind, Prepared, Shape, prepare_for, to_dxf_model, to_pdf_model, to_svg_model,
};
use locus_geom::Vec2;

fn halftone(spacing: f64, largest: f64) -> Halftone {
    Halftone {
        tone: Tone::Even,
        angle: 0.0,
        spacing,
        smallest: 0.0,
        largest,
        ..Halftone::default()
    }
}

fn add(ed: &mut Editor, geom: Geom) -> locus_doc::EntityId {
    ed.apply(&Command::AddEntity {
        layer: Document::default_layer(),
        construction: false,
        style: Default::default(),
        geom,
    })
    .unwrap()
    .entities[0]
}

/// Circles of radius 10 about each of `at`; those with a halftone filled.
fn discs(at: &[(f64, Option<Halftone>)], op: Operation) -> Editor {
    let mut ed = Editor::new(Document::new());
    for (x, h) in at {
        let center = add(
            &mut ed,
            Geom::Point {
                pos: Vec2::new(*x, 0.0),
            },
        );
        add(
            &mut ed,
            Geom::Circle {
                center,
                radius: 10.0,
            },
        );
        let Some(h) = h else { continue };
        let regions = locus_doc::regions::regions(ed.document())
            .iter()
            .filter(|r| r.outer.winding(Vec2::new(*x, 0.0)) != 0)
            .map(|r| r.key.clone())
            .collect();
        ed.apply(&Command::SetRegionFill {
            regions,
            fill: Some(RegionFill {
                halftone: Some(Box::new(h.clone())),
                ..RegionFill::colour([200, 0, 0])
            }),
        })
        .unwrap();
    }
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

fn engrave(spacing: f64, mode: EngraveMode) -> Operation {
    Operation::Engrave(EngraveParams {
        hatch_spacing: spacing,
        mode,
        ..EngraveParams::default()
    })
}

fn plotted(ed: &Editor, auto_fix: bool) -> Prepared {
    let plotter = locus_export::profile::find("hpgl", &[]).unwrap();
    prepare_for(ed.document(), auto_fix, Some(&plotter))
}

fn paths(p: &Prepared) -> &[ExportPath] {
    &p.model.layers[0].paths
}

fn is_touch(p: &ExportPath) -> bool {
    p.segs.len() == 1 && (p.segs[0].shape.length() - 0.025).abs() < 1e-9
}

fn clean(p: &Prepared) {
    for kind in [
        IssueKind::Degenerate,
        IssueKind::DuplicateSegment,
        IssueKind::OpenPath,
    ] {
        assert_eq!(p.report.of_kind(kind).count(), 0, "{kind:?}");
    }
}

fn said(p: &Prepared, what: &str) -> bool {
    p.report.issues.iter().any(|i| i.message.contains(what))
}

#[test]
fn a_dot_narrower_than_the_pen_is_one_touch_in_every_writer() {
    let ed = discs(&[(0.0, Some(halftone(1.0, 0.3)))], Operation::Draw);
    let p = plotted(&ed, false);
    let touches = paths(&p).iter().filter(|p| is_touch(p)).count();
    assert!(touches > 250, "{touches}");
    clean(&p);
    assert!(said(
        &p,
        "no wider than the pen: drawn one pen wide, wider than shown"
    ));
    // Auto-fix drops short and doubled segments; not these.
    let fixed = plotted(&ed, true);
    assert_eq!(
        paths(&fixed).iter().filter(|p| is_touch(p)).count(),
        touches
    );

    let dxf = String::from_utf8(to_dxf_model(&p.model)).unwrap();
    let lines = dxf.lines().filter(|l| l.trim() == "LINE").count();
    assert!(lines >= touches, "{lines}");
    let svg = String::from_utf8(to_svg_model(&p.model)).unwrap();
    assert!(svg.matches('M').count() >= touches);
    assert!(svg.contains("stroke-linecap=\"round\""));
    assert!(!to_pdf_model(&p.model).is_empty());
}

#[test]
fn a_pen_covers_a_wide_dot_and_stays_inside_it() {
    let ed = discs(&[(0.0, Some(halftone(2.0, 1.6)))], Operation::Draw);
    let p = plotted(&ed, false);
    clean(&p);
    // The dot at the middle of the disc.
    let near: Vec<&ExportPath> = paths(&p)
        .iter()
        .filter(|p| {
            p.segs.iter().all(|s| {
                let b = s.shape.bbox();
                b.min.length() < 1.2 && b.max.length() < 1.2
            })
        })
        .collect();
    assert!(!near.is_empty());
    let pen = 0.4;
    let off = |q: Vec2| {
        near.iter()
            .flat_map(|p| &p.segs)
            .map(|s| match s.shape {
                Shape::Circle(c) => (q.distance(c.center) - c.radius).abs(),
                Shape::Line(l) => q.distance((l.a + l.b) * 0.5),
                _ => f64::INFINITY,
            })
            .fold(f64::INFINITY, f64::min)
    };
    for k in 0..=40 {
        let r = 0.8 * f64::from(k) / 40.0;
        assert!(off(Vec2::new(r, 0.0)) <= pen / 2.0 + 0.02, "bare at {r}");
    }
    for s in near.iter().flat_map(|p| &p.segs) {
        if let Shape::Circle(c) = s.shape {
            assert!(c.radius + pen / 2.0 <= 0.8 + 1e-9);
        }
    }
}

/// Every engraved line's middle is on a dot of the 2 mm grid.
fn on_dots(lines: &[ExportPath], radius: f64) {
    for s in lines.iter().flat_map(|p| &p.segs) {
        let Shape::Line(l) = s.shape else {
            panic!("{:?}", s.shape)
        };
        let m = (l.a + l.b) * 0.5;
        let dot = Vec2::new((m.x / 2.0).round() * 2.0, (m.y / 2.0).round() * 2.0);
        assert!(m.distance(dot) <= radius + 1e-6, "{m:?}");
    }
}

#[test]
fn an_engrave_layer_engraves_only_the_dots() {
    let ed = discs(
        &[(0.0, Some(halftone(2.0, 1.6)))],
        engrave(0.1, EngraveMode::Fill),
    );
    let p = prepare_for(ed.document(), false, None);
    assert!(paths(&p).len() > 100);
    on_dots(paths(&p), 0.8);
    assert!(said(&p, "only the dots are engraved"));
    assert!(p.model.lost_fills(None).is_empty());
    let again = prepare_for(ed.document(), false, None);
    assert_eq!(to_svg_model(&p.model), to_svg_model(&again.model));
}

#[test]
fn a_dot_no_hatch_line_crosses_is_one_line() {
    let ed = discs(
        &[(0.0, Some(halftone(2.0, 0.6)))],
        engrave(7.0, EngraveMode::Fill),
    );
    let p = prepare_for(ed.document(), false, None);
    assert!(said(&p, "engraved as one line"));
    on_dots(paths(&p), 0.3);
    assert!(paths(&p).len() > 50);
}

#[test]
fn plain_shapes_beside_a_halftone_are_engraved_as_before() {
    let op = engrave(0.5, EngraveMode::Fill);
    let alone = discs(&[(30.0, None)], op);
    let both = discs(&[(0.0, Some(halftone(2.0, 1.6))), (30.0, None)], op);
    let plain = |ed: &Editor| {
        let p = prepare_for(ed.document(), false, None);
        let mut ends: Vec<String> = paths(&p)
            .iter()
            .flat_map(|p| &p.segs)
            .filter(|s| s.shape.bbox().min.x >= 19.0)
            .map(|s| {
                let b = s.shape.bbox();
                // Cut round the dots' area, the ends come back within rounding.
                format!(
                    "{:.9} {:.9} {:.9} {:.9}",
                    b.min.x, b.min.y, b.max.x, b.max.y
                )
            })
            .collect();
        ends.sort();
        ends
    };
    assert!(!plain(&alone).is_empty());
    assert_eq!(plain(&alone), plain(&both));
}

#[test]
fn line_mode_leaves_the_dots_out_and_line_fill_traces_them() {
    let h = halftone(2.0, 1.6);
    let line = discs(&[(0.0, Some(h.clone()))], engrave(0.1, EngraveMode::Line));
    let p = prepare_for(line.document(), false, None);
    assert_eq!(p.model.lost_fills(None).len(), 1);
    assert_eq!(paths(&p).len(), 1, "the outline only");

    let both = discs(&[(0.0, Some(h))], engrave(0.1, EngraveMode::LineFill));
    let p = prepare_for(both.document(), false, None);
    let traced = paths(&p)
        .iter()
        .flat_map(|p| &p.segs)
        .filter(|s| matches!(s.shape, Shape::Arc(a) if a.center.length() < 1e-6))
        .count();
    assert!(traced >= 2, "{traced}");
}

/// Horizontal lines of `largest` wide, 2 mm apart.
fn strips(tone: Tone, smallest: f64, largest: f64) -> Halftone {
    Halftone {
        pattern: DotPattern::Line,
        tone,
        smallest,
        ..halftone(2.0, largest)
    }
}

/// The lines inside the disc's outline: each open path's ends.
fn open_lines(p: &Prepared) -> Vec<(Vec2, Vec2)> {
    paths(p)
        .iter()
        .filter(|p| !p.closed)
        .map(|p| (p.start(), p.end()))
        .collect()
}

#[test]
fn a_strip_thinner_than_the_pen_is_one_line_and_rows_go_back_and_forth() {
    let ed = discs(
        &[(0.0, Some(strips(Tone::Even, 0.0, 0.1)))],
        Operation::Draw,
    );
    let p = plotted(&ed, false);
    clean(&p);
    assert!(said(&p, "halftone lines no wider than the pen"));
    let mut lines = open_lines(&p);
    // One for each row, and nothing but them and the outline.
    assert_eq!(lines.len() + 1, paths(&p).len());
    lines.sort_by(|a, b| a.0.y.total_cmp(&b.0.y));
    assert!(lines.len() >= 9, "{}", lines.len());
    for pair in lines.windows(2) {
        assert!((pair[1].0.y - pair[0].0.y - 2.0).abs() < 1e-6, "{pair:?}");
        assert!(
            (pair[0].1.x - pair[0].0.x) * (pair[1].1.x - pair[1].0.x) < 0.0,
            "{pair:?}"
        );
    }
}

#[test]
fn a_fading_strip_has_no_bare_part_and_no_doubled_stretch() {
    let ed = discs(
        &[(0.0, Some(strips(Tone::Linear, 0.1, 1.6)))],
        Operation::Draw,
    );
    let p = plotted(&ed, false);
    let inked = |q: Vec2| {
        paths(&p)
            .iter()
            .flat_map(|p| &p.segs)
            .any(|s| match s.shape {
                Shape::Line(l) => {
                    let d = l.b - l.a;
                    let t = ((q - l.a).dot(d) / d.dot(d)).clamp(0.0, 1.0);
                    q.distance(l.a + d * t) <= 0.2 + 0.02
                }
                _ => false,
            })
    };
    // Where each segment along the row crosses x, near the middle row.
    let crossing = |x: f64| -> Vec<f64> {
        paths(&p)
            .iter()
            .flat_map(|p| &p.segs)
            .filter_map(|s| {
                let Shape::Line(l) = s.shape else { return None };
                // Not the fill's 45 degree lines.
                if (l.b.y - l.a.y).abs() > 0.2 * (l.b.x - l.a.x).abs() {
                    return None;
                }
                let t = (x - l.a.x) / (l.b.x - l.a.x);
                let y = l.a.y + (l.b.y - l.a.y) * t;
                ((0.0..=1.0).contains(&t) && y.abs() < 1.0).then_some(y)
            })
            .collect()
    };
    let mut doubled = 0;
    for k in -18..=18 {
        let x = f64::from(k) * 0.5 + 0.013;
        assert!(inked(Vec2::new(x, 0.0)), "bare at {x}");
        let mut ys = crossing(x);
        ys.sort_by(f64::total_cmp);
        doubled += usize::from(ys.windows(2).any(|w| w[1] - w[0] < 0.02));
    }
    // Only where the two parts meet.
    assert!(doubled <= 1, "{doubled}");
}

#[test]
fn a_dot_cut_thinner_than_the_pen_is_one_touch() {
    // A 6.7 x 6 rectangle: the diamonds at x = ±4 keep a tip 0.15 mm deep.
    let mut ed = Editor::new(Document::new());
    let (x, y) = (3.35, 3.0);
    let corners = [(-x, -y), (x, -y), (x, y), (-x, y)];
    let points = corners.map(|(x, y)| {
        add(
            &mut ed,
            Geom::Point {
                pos: Vec2::new(x, y),
            },
        )
    });
    for i in 0..4 {
        add(
            &mut ed,
            Geom::Line {
                start: points[i],
                end: points[(i + 1) % 4],
            },
        );
    }
    let regions = locus_doc::regions::regions(ed.document())
        .iter()
        .map(|r| r.key.clone())
        .collect();
    ed.apply(&Command::SetRegionFill {
        regions,
        fill: Some(RegionFill {
            halftone: Some(Box::new(Halftone {
                pattern: DotPattern::Diamond,
                ..halftone(2.0, 1.6)
            })),
            ..RegionFill::colour([200, 0, 0])
        }),
    })
    .unwrap();
    let p = plotted(&ed, false);
    assert!(said(&p, "6 halftone dots no wider than the pen"));
    let at_the_edge: Vec<&ExportPath> = paths(&p)
        .iter()
        .filter(|p| p.segs.iter().all(|s| s.shape.bbox().min.x.abs() > 3.0))
        .filter(|p| is_touch(p))
        .collect();
    assert_eq!(at_the_edge.len(), 6);
}

/// Not a check: what engraving about 10,000 dots costs as the hatch gets
/// finer, to set the cap from (#1043). Run in release with `--ignored`.
#[test]
#[ignore = "a timing, run by hand"]
fn engrave_cap_timing() {
    use std::time::Instant;

    for hatch in [0.5, 0.2, 0.1, 0.085, 0.05] {
        let mut ed = Editor::new(Document::new());
        let center = add(&mut ed, Geom::Point { pos: Vec2::ZERO });
        add(
            &mut ed,
            Geom::Circle {
                center,
                radius: 113.0,
            },
        );
        let regions = locus_doc::regions::regions(ed.document())
            .iter()
            .map(|r| r.key.clone())
            .collect();
        ed.apply(&Command::SetRegionFill {
            regions,
            fill: Some(RegionFill {
                halftone: Some(Box::new(halftone(2.0, 1.6))),
                ..RegionFill::colour([0, 0, 0])
            }),
        })
        .unwrap();
        ed.apply(&Command::SetLayerProps {
            id: Document::default_layer(),
            props: LayerProps {
                operation: Some(engrave(hatch, EngraveMode::Fill)),
                ..Default::default()
            },
        })
        .unwrap();
        let start = Instant::now();
        let p = prepare_for(ed.document(), false, None);
        let prepared = start.elapsed();
        let lines = paths(&p).len();
        let start = Instant::now();
        let svg = to_svg_model(&p.model);
        let written = start.elapsed();
        println!(
            "hatch {hatch} mm: {lines} lines, prepare {prepared:?}, SVG {written:?}, {} bytes, \
             over the cap: {}",
            svg.len(),
            said(&p, "too many hatch lines"),
        );
    }
}

/// An export of the selection keeps that shape's dots, and only those.
#[test]
fn a_selection_export_keeps_only_its_own_dots() {
    for op in [Operation::Draw, engrave(0.2, EngraveMode::Fill)] {
        let h = Some(halftone(2.0, 1.6));
        let ed = discs(&[(0.0, h.clone()), (40.0, h)], op);
        let p = plotted(&ed, false);
        // The first disc's circle and its centre.
        let keep = ed
            .document()
            .entities()
            .iter()
            .map(|(id, _)| id)
            .take(2)
            .collect();
        let part = p.model.only(&keep);
        let segs: Vec<_> = part.layers[0].paths.iter().flat_map(|p| &p.segs).collect();
        assert!(segs.len() > 50, "{}", segs.len());
        assert!(segs.iter().all(|s| s.shape.bbox().max.x < 11.0));
        assert_eq!(part.layers[0].dot_notes.len(), 1);
    }
}

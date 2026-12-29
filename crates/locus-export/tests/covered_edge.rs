// SPDX-License-Identifier: AGPL-3.0-or-later
//! **Leave out covered lines** for a machine (#877): in DXF, plotter output
//! and any export with a machine profile, lines stop at the covering shape's
//! edge, whatever the stroke width. A picture (SVG, PDF, PNG with no machine)
//! keeps a stroke wherever part of its width shows.
#![allow(clippy::unwrap_used)]

use locus_doc::boolean::{Boolean, BooleanResult};
use locus_doc::region_fill::RegionFill;
use locus_doc::{Command, Document, Editor, Geom, LayerId, LayerProps, OperationKind, Style};
use locus_export::pipeline::{ExportModel, ExportPath};
use locus_export::{
    GradientsAs, IssueKind, LeaveOut, MachineProfile, Prepared, prepare_export, to_svg_model,
};
use locus_geom::Vec2;
use locus_region::BoolOp;
use proptest::prelude::*;

/// How far inside the cover a written line may reach, mm.
const TOL: f64 = 0.01;
const LOW: LayerId = Document::default_layer();

fn layer(ed: &mut Editor, kind: OperationKind) -> LayerId {
    let n = ed.document().layers().len();
    ed.apply(&Command::AddLayer {
        name: format!("{kind:?} {n}"),
        colour: [0, 0, 0],
        operation: kind.default_operation(),
    })
    .unwrap()
    .layers[0]
}

fn add(ed: &mut Editor, layer: LayerId, geom: Geom, style: &Style) -> locus_doc::EntityId {
    ed.apply(&Command::AddEntity {
        layer,
        construction: false,
        geom,
        style: style.clone(),
    })
    .unwrap()
    .entities[0]
}

fn point(ed: &mut Editor, layer: LayerId, x: f64, y: f64) -> locus_doc::EntityId {
    let pos = Vec2::new(x, y);
    add(ed, layer, Geom::Point { pos }, &Style::default())
}

fn wide(width: f64) -> Style {
    Style {
        width,
        ..Style::default()
    }
}

fn line(ed: &mut Editor, layer: LayerId, a: (f64, f64), b: (f64, f64), style: &Style) {
    let start = point(ed, layer, a.0, a.1);
    let end = point(ed, layer, b.0, b.1);
    add(ed, layer, Geom::Line { start, end }, style);
}

fn rect(ed: &mut Editor, layer: LayerId, lo: (f64, f64), hi: (f64, f64)) {
    let p = [lo, (hi.0, lo.1), hi, (lo.0, hi.1)].map(|(x, y)| point(ed, layer, x, y));
    for i in 0..4 {
        add(
            ed,
            layer,
            Geom::Line {
                start: p[i],
                end: p[(i + 1) % 4],
            },
            &Style::default(),
        );
    }
}

fn circle(ed: &mut Editor, layer: LayerId, at: (f64, f64), radius: f64, style: &Style) {
    let center = point(ed, layer, at.0, at.1);
    add(ed, layer, Geom::Circle { center, radius }, style);
}

/// A new Draw layer that covers, its shapes filled after `draw` makes them.
fn cover(ed: &mut Editor, draw: impl FnOnce(&mut Editor, LayerId)) -> LayerId {
    let id = layer(ed, OperationKind::Draw);
    draw(ed, id);
    let regions = locus_doc::regions::regions(ed.document())
        .into_iter()
        .filter(|r| locus_doc::regions::layer_of(ed.document(), r) == Some(id))
        .map(|r| r.key)
        .collect();
    ed.apply(&Command::SetRegionFill {
        regions,
        fill: Some(RegionFill::colour([0, 255, 255])),
    })
    .unwrap();
    ed.apply(&Command::SetLayerProps {
        id,
        props: LayerProps {
            cover_below: Some(true),
            ..Default::default()
        },
    })
    .unwrap();
    id
}

fn new() -> Editor {
    Editor::new(Document::new())
}

fn profile(id: &str) -> MachineProfile {
    locus_export::profile::find(id, &[]).unwrap()
}

/// The machines that write lines only.
const MACHINES: [&str; 2] = ["generic-dxf", "hpgl"];

fn ready(ed: &Editor, machine: Option<&str>, leave_out: bool) -> Prepared {
    let p = machine.map(profile);
    prepare_export(
        ed.document(),
        false,
        p.as_ref(),
        GradientsAs::Gradient,
        leave_out,
    )
}

/// Points along every written path of the Draw layers but `covers`.
fn written(m: &ExportModel, covers: LayerId) -> Vec<Vec2> {
    let mut out = Vec::new();
    for l in m.layers.iter().filter(|l| l.id != covers && !l.machine) {
        for p in &l.paths {
            out.extend(sample(m, p));
        }
    }
    out
}

fn sample(m: &ExportModel, p: &ExportPath) -> Vec<Vec2> {
    let mut out = Vec::new();
    for s in m.chain(p).segs {
        let n = (s.length() / 0.05).ceil().max(1.0) as usize;
        out.extend((0..=n).map(|i| s.at(i as f64 / n as f64)));
    }
    out
}

/// How deep inside a shape `q` is; negative outside.
type Depth = Box<dyn Fn(Vec2) -> f64>;

fn disc(x: f64, y: f64, r: f64) -> Depth {
    Box::new(move |q| r - q.distance(Vec2::new(x, y)))
}

fn block(lo: (f64, f64), hi: (f64, f64)) -> Depth {
    Box::new(move |q: Vec2| (q.x - lo.0).min(hi.0 - q.x).min(q.y - lo.1).min(hi.1 - q.y))
}

#[track_caller]
fn nothing_inside(m: &ExportModel, covers: LayerId, depth: &Depth) {
    let all = written(m, covers);
    assert!(!all.is_empty(), "something is still written");
    let worst = all.iter().map(|&q| depth(q)).fold(f64::MIN, f64::max);
    assert!(worst <= TOL, "a written line reaches {worst} mm inside");
}

/// For both machines: ticked, nothing is written inside the cover, and what
/// reached into it unticked is still there outside.
#[track_caller]
fn stops_at_the_edge(ed: &Editor, covers: LayerId, depth: Depth) {
    for machine in MACHINES {
        let off = ready(ed, Some(machine), false);
        let on = ready(ed, Some(machine), true);
        let worst = written(&off.model, covers)
            .iter()
            .map(|&q| depth(q))
            .fold(f64::MIN, f64::max);
        assert!(worst > TOL, "{machine}: nothing to trim");
        assert!(off.covered > 0, "{machine}: counted");
        nothing_inside(&on.model, covers, &depth);
        // It comes up to the edge: no gap is left.
        let nearest = written(&on.model, covers)
            .iter()
            .map(|&q| -depth(q))
            .fold(f64::MAX, f64::min);
        assert!(nearest < 0.1, "{machine}: stops {nearest} mm short");
    }
}

/// Picture 1: a joined shape with a wide outline under a filled circle.
#[test]
fn a_joined_shape_under_a_circle() {
    let mut ed = new();
    rect(&mut ed, LOW, (5.0, 10.0), (27.0, 32.0));
    rect(&mut ed, LOW, (18.0, 20.0), (40.0, 42.0));
    let regions = locus_doc::regions::regions(ed.document());
    let targets = vec![regions[0].key.clone()];
    let tools = regions[1..].iter().map(|r| r.key.clone()).collect();
    ed.apply(&Command::AddBoolean {
        boolean: Boolean {
            op: BoolOp::Union,
            targets,
            tools,
            result: Some(BooleanResult {
                style: wide(6.0),
                keep_sources: false,
                fill_over: false,
            }),
            follow: None,
            picked: None,
            old_search: false,
        },
    })
    .unwrap();
    let top = cover(&mut ed, |ed, id| {
        circle(ed, id, (34.0, 17.0), 11.0, &Style::default());
    });
    stops_at_the_edge(&ed, top, disc(34.0, 17.0, 11.0));
}

/// Picture 2: a thick line under a circle with a thick outline of its own.
#[test]
fn a_thick_line_under_a_circle() {
    let mut ed = new();
    line(&mut ed, LOW, (5.0, 25.0), (45.0, 25.0), &wide(3.0));
    let top = cover(&mut ed, |ed, id| {
        circle(ed, id, (25.0, 25.0), 13.0, &wide(4.0));
    });
    stops_at_the_edge(&ed, top, disc(25.0, 25.0, 13.0));
}

/// Picture 5: a very wide slanted line into a filled rectangle.
#[test]
fn a_slanted_wide_line_into_a_rectangle() {
    let mut ed = new();
    line(&mut ed, LOW, (4.0, 12.0), (44.0, 38.0), &wide(8.0));
    let top = cover(&mut ed, |ed, id| rect(ed, id, (18.0, 14.0), (32.0, 38.0)));
    stops_at_the_edge(&ed, top, block((18.0, 14.0), (32.0, 38.0)));
    // On a plotter the stroke is outline and hatch, and neither reaches in.
    let on = ready(&ed, Some("hpgl"), true).model;
    let low = on.layers.iter().find(|l| l.id == LOW).unwrap();
    assert!(low.paths.len() > 20, "outline and hatch");
}

/// Picture 8: a Cut line, written in full, and a Draw line under a circle.
#[test]
fn a_draw_line_beside_a_cut_line() {
    let mut ed = new();
    let cut = layer(&mut ed, OperationKind::Cut);
    rect(&mut ed, cut, (4.0, 25.0), (46.0, 30.0));
    line(&mut ed, LOW, (4.0, 19.0), (46.0, 19.0), &Style::default());
    let top = cover(&mut ed, |ed, id| {
        circle(ed, id, (25.0, 22.0), 13.0, &Style::default());
    });
    stops_at_the_edge(&ed, top, disc(25.0, 22.0, 13.0));
}

/// Picture 10: one wide line under the circle and one above it.
#[test]
fn a_line_below_and_a_line_above() {
    let mut ed = new();
    line(&mut ed, LOW, (4.0, 18.0), (46.0, 18.0), &wide(3.0));
    let top = cover(&mut ed, |ed, id| {
        circle(ed, id, (25.0, 25.0), 14.0, &Style::default());
    });
    let depth = disc(25.0, 25.0, 14.0);
    stops_at_the_edge(&ed, top, depth);
    let above = layer(&mut ed, OperationKind::Draw);
    line(&mut ed, above, (4.0, 30.0), (46.0, 30.0), &wide(3.0));
    for machine in MACHINES {
        let (off, on) = (
            ready(&ed, Some(machine), false),
            ready(&ed, Some(machine), true),
        );
        let paths = |p: &Prepared| {
            let l = p.model.layers.iter().find(|l| l.id == above).unwrap();
            l.paths.len()
        };
        assert_eq!(paths(&off), paths(&on), "{machine}: the higher line stays");
    }
}

#[test]
fn a_dashed_line_and_a_line_that_ends_inside() {
    let mut dashed = wide(2.0);
    dashed.line.dash =
        Some(locus_stroke::Dash::new(&[3.0, 1.0], 0.0, locus_stroke::DashAlign::Exact).unwrap());
    let mut ed = new();
    line(&mut ed, LOW, (0.0, 0.0), (40.0, 0.0), &dashed);
    line(&mut ed, LOW, (0.0, 3.0), (15.0, 3.0), &wide(2.0));
    let top = cover(&mut ed, |ed, id| rect(ed, id, (10.0, -5.0), (20.0, 8.0)));
    stops_at_the_edge(&ed, top, block((10.0, -5.0), (20.0, 8.0)));
}

/// A line along the edge, and one tangent to a circle, only touch: they stay.
#[test]
fn a_line_that_only_touches_the_edge_stays() {
    let mut ed = new();
    line(&mut ed, LOW, (0.0, 0.0), (30.0, 0.0), &wide(3.0));
    line(&mut ed, LOW, (30.0, 20.0), (60.0, 20.0), &wide(3.0));
    cover(&mut ed, |ed, id| {
        rect(ed, id, (5.0, 0.0), (25.0, 10.0));
        circle(ed, id, (45.0, 25.0), 5.0, &Style::default());
    });
    for machine in MACHINES {
        let (off, on) = (
            ready(&ed, Some(machine), false),
            ready(&ed, Some(machine), true),
        );
        let centre = |p: &Prepared| {
            let l = p.model.layers.iter().find(|l| l.id == LOW).unwrap();
            l.paths
                .iter()
                .flat_map(|x| sample(&p.model, x))
                .filter(|q| q.y == 0.0 || q.y == 20.0)
                .count()
        };
        // On a plotter only the part of the stroke inside the shape goes.
        if machine == "generic-dxf" {
            assert_eq!(off.covered, 0, "{machine}");
            assert_eq!(centre(&off), centre(&on), "{machine}");
        }
    }
}

/// A picture with no machine is left as b41 wrote it.
#[test]
fn a_picture_in_pixels_keeps_what_b41_kept() {
    let mut ed = new();
    line(&mut ed, LOW, (4.0, 12.0), (44.0, 38.0), &wide(8.0));
    line(&mut ed, LOW, (0.0, 25.0), (50.0, 25.0), &Style::default());
    line(&mut ed, LOW, (20.0, 36.5), (30.0, 36.5), &wide(8.0));
    cover(&mut ed, |ed, id| rect(ed, id, (18.0, 14.0), (32.0, 38.0)));
    let pixels = prepare_export(
        ed.document(),
        false,
        None,
        GradientsAs::Gradient,
        LeaveOut::HiddenInPixels,
    );
    let svg = String::from_utf8(to_svg_model(&pixels.model)).unwrap();
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/covered_b41.svg"
    );
    if std::env::var_os("LOCUS_BLESS").is_some() {
        std::fs::write(file, &svg).unwrap();
    }
    assert_eq!(
        svg,
        std::fs::read_to_string(file).unwrap().replace("\r\n", "\n")
    );
}

/// One count for every format, by the machine's rule: a wide line just
/// inside the edge is counted although a picture can't trim it.
#[test]
fn the_count_is_the_machines() {
    let mut ed = new();
    line(&mut ed, LOW, (10.0, 4.0), (20.0, 4.0), &wide(4.0));
    cover(&mut ed, |ed, id| rect(ed, id, (0.0, -5.0), (30.0, 5.0)));
    for machine in [None, Some("generic-svg"), Some("generic-dxf")] {
        let p = ready(&ed, machine, false);
        assert_eq!(p.covered, 1, "{machine:?}");
        assert!(
            p.report
                .issues
                .iter()
                .any(|i| i.kind == IssueKind::CoveredLines && i.message.starts_with("1 ")),
            "{machine:?}"
        );
    }
}

/// With a picture's lines left out, what a machine would still cut away is
/// counted for the note; with a machine nothing is left.
#[test]
fn the_ends_a_picture_keeps_are_counted() {
    // Wholly inside, whole width and all: nothing is left.
    let mut ed = new();
    line(&mut ed, LOW, (12.0, 0.0), (18.0, 0.0), &wide(2.0));
    cover(&mut ed, |ed, id| rect(ed, id, (10.0, -5.0), (20.0, 5.0)));
    let on = ready(&ed, None, true);
    assert_eq!((on.covered, on.left_under), (1, 0));

    // Three lines into the cover. The two that cross it stop at its edges;
    // the third is too near its edge to trim in a picture.
    let mut ed = new();
    line(&mut ed, LOW, (0.0, 0.0), (30.0, 0.0), &wide(4.0));
    line(&mut ed, LOW, (0.0, 2.0), (30.0, 2.0), &Style::default());
    line(&mut ed, LOW, (12.0, 4.0), (18.0, 4.0), &wide(4.0));
    cover(&mut ed, |ed, id| rect(ed, id, (10.0, -5.0), (20.0, 5.0)));
    assert_eq!(ready(&ed, None, false).left_under, 0, "unticked");
    for plain in [None, Some("generic-svg")] {
        let on = ready(&ed, plain, true);
        assert_eq!((on.covered, on.left_under), (3, 1), "{plain:?}");
        assert!(on.under.is_empty());
    }
    for machine in MACHINES.into_iter().chain(["lightburn"]) {
        let on = ready(&ed, Some(machine), true);
        assert_eq!(on.left_under, 0, "{machine}");
        assert!(!on.under.is_empty(), "{machine}");
        assert!(
            on.report
                .issues
                .iter()
                .all(|i| i.kind != IssueKind::CoveredLines),
            "{machine}"
        );
    }
}

/// A machine's SVG (laser) is trimmed at the edge too, and a caller with no
/// profile gets the same lines by asking for the edge.
#[test]
fn a_machine_svg_and_the_edge_rule_write_the_same_lines() {
    let mut ed = new();
    line(&mut ed, LOW, (0.0, 0.0), (30.0, 0.0), &wide(4.0));
    let top = cover(&mut ed, |ed, id| rect(ed, id, (10.0, -5.0), (20.0, 5.0)));
    let lasered = ready(&ed, Some("lightburn"), true).model;
    nothing_inside(&lasered, top, &block((10.0, -5.0), (20.0, 5.0)));
    let edge = prepare_export(
        ed.document(),
        false,
        None,
        GradientsAs::Gradient,
        LeaveOut::AtTheEdge,
    );
    let dxf = ready(&ed, Some("generic-dxf"), true);
    assert_eq!(written(&edge.model, top), written(&dxf.model, top));
    assert_eq!(edge.covered, dxf.covered);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Over any rectangle, for both machines: nothing is written inside it,
    /// and every part of the line outside it still is.
    #[test]
    fn a_machine_writes_exactly_what_is_outside(
        a in (-30.0..30.0, -30.0..30.0),
        b in (-30.0..30.0, -30.0..30.0),
        lo in (-20.0..10.0, -20.0..10.0),
        size in (2.0..30.0, 2.0..30.0),
        width in 0.2..3.0,
    ) {
        let (a, b): (Vec2, Vec2) = (Vec2::new(a.0, a.1), Vec2::new(b.0, b.1));
        prop_assume!(a.distance(b) > 1.0);
        let hi = (lo.0 + size.0, lo.1 + size.1);
        let mut ed = new();
        line(&mut ed, LOW, (a.x, a.y), (b.x, b.y), &wide(width));
        let top = cover(&mut ed, |ed, id| rect(ed, id, lo, hi));
        let depth = block(lo, hi);
        for machine in MACHINES {
            let on = ready(&ed, Some(machine), true).model;
            for q in written(&on, top) {
                prop_assert!(depth(q) <= TOL, "{machine}: {q:?} is inside");
            }
        }
        let on = ready(&ed, Some("generic-dxf"), true).model;
        let left = written(&on, top);
        for i in 0..=100 {
            let q = a.lerp(b, f64::from(i) / 100.0);
            if depth(q) < -0.05 {
                prop_assert!(
                    left.iter().any(|p| p.distance(q) < 0.06),
                    "{q:?} is outside and not written"
                );
            }
        }
    }
}

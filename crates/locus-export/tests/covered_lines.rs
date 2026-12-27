// SPDX-License-Identifier: AGPL-3.0-or-later
//! **Leave out covered lines** (#877): only what a solid fill above a Draw
//! line hides completely goes, and the check counts the same lines.
#![allow(clippy::unwrap_used)]

use std::f64::consts::TAU;

use locus_doc::layer_links::BlendMode;
use locus_doc::region_fill::RegionFill;
use locus_doc::{Command, Document, Editor, Geom, LayerId, LayerProps, OperationKind, Style};
use locus_export::pipeline::ExportModel;
use locus_export::{
    GradientsAs, IssueKind, LeaveOut, Prepared, prepare, prepare_export, to_svg_model,
};
use locus_geom::Vec2;
use proptest::prelude::*;

const L1: LayerId = Document::default_layer();
/// The default stroke's half width, mm.
const HALF: f64 = 0.2;

fn layer(ed: &mut Editor, kind: OperationKind) -> LayerId {
    ed.apply(&Command::AddLayer {
        name: format!("{kind:?}"),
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
    add(
        ed,
        layer,
        Geom::Point {
            pos: Vec2::new(x, y),
        },
        &Style::default(),
    )
}

fn line(ed: &mut Editor, layer: LayerId, a: (f64, f64), b: (f64, f64), style: &Style) {
    let start = point(ed, layer, a.0, a.1);
    let end = point(ed, layer, b.0, b.1);
    add(ed, layer, Geom::Line { start, end }, style);
}

fn polygon(ed: &mut Editor, layer: LayerId, corners: &[(f64, f64)], style: &Style) {
    let p: Vec<_> = corners
        .iter()
        .map(|&(x, y)| point(ed, layer, x, y))
        .collect();
    for i in 0..p.len() {
        add(
            ed,
            layer,
            Geom::Line {
                start: p[i],
                end: p[(i + 1) % p.len()],
            },
            style,
        );
    }
}

fn rect(ed: &mut Editor, layer: LayerId, lo: (f64, f64), hi: (f64, f64)) {
    polygon(
        ed,
        layer,
        &[lo, (hi.0, lo.1), hi, (lo.0, hi.1)],
        &Style::default(),
    );
}

fn circle(ed: &mut Editor, layer: LayerId, x: f64, y: f64, radius: f64) {
    let center = point(ed, layer, x, y);
    add(
        ed,
        layer,
        Geom::Circle { center, radius },
        &Style::default(),
    );
}

fn fill_with(ed: &mut Editor, id: LayerId, fill: RegionFill) {
    let regions = locus_doc::regions::regions(ed.document())
        .into_iter()
        .filter(|r| locus_doc::regions::layer_of(ed.document(), r) == Some(id))
        .map(|r| r.key)
        .collect();
    ed.apply(&Command::SetRegionFill {
        regions,
        fill: Some(fill),
    })
    .unwrap();
}

/// A new Draw layer that covers, its shapes filled after `draw` makes them.
fn cover(ed: &mut Editor, draw: impl FnOnce(&mut Editor, LayerId)) -> LayerId {
    let id = layer(ed, OperationKind::Draw);
    draw(ed, id);
    fill_with(ed, id, RegionFill::colour([0, 255, 255]));
    set(
        ed,
        id,
        LayerProps {
            cover_below: Some(true),
            ..Default::default()
        },
    );
    id
}

fn set(ed: &mut Editor, id: LayerId, props: LayerProps) {
    ed.apply(&Command::SetLayerProps { id, props }).unwrap();
}

fn ready(ed: &Editor, leave_out: bool) -> Prepared {
    // The whole-width rule, a picture in pixels; `covered_square.rs` has the
    // vector picture's.
    let rule = if leave_out {
        LeaveOut::HiddenInPixels
    } else {
        LeaveOut::Nothing
    };
    prepare_export(ed.document(), false, None, GradientsAs::Gradient, rule)
}

fn length(m: &ExportModel, layer: LayerId) -> f64 {
    m.layers
        .iter()
        .filter(|l| l.id == layer)
        .flat_map(|l| &l.paths)
        .flat_map(|p| &p.segs)
        .map(|s| s.shape.length())
        .sum()
}

/// The count the check reports, from its message.
fn counted(p: &Prepared) -> usize {
    p.report
        .issues
        .iter()
        .find(|i| i.kind == IssueKind::CoveredLines)
        .map_or(0, |i| i.message.split(' ').next().unwrap().parse().unwrap())
}

/// What `layer` loses, and the count the check gave for the whole drawing.
fn lost(ed: &Editor, layer: LayerId) -> (f64, usize) {
    let (off, on) = (ready(ed, false), ready(ed, true));
    assert_eq!(counted(&on), 0, "nothing covered is left to report");
    (
        length(&off.model, layer) - length(&on.model, layer),
        counted(&off),
    )
}

#[track_caller]
fn close(a: f64, b: f64) {
    assert!((a - b).abs() < 0.02, "{a} != {b}");
}

/// A 20 mm square on `layer`, and a filled circle of radius 5 over the middle
/// of its right side.
fn square_and_circle(kind: OperationKind) -> (Editor, LayerId, LayerId) {
    let mut ed = Editor::new(Document::new());
    let low = if kind == OperationKind::Draw {
        L1
    } else {
        layer(&mut ed, kind)
    };
    rect(&mut ed, low, (0.0, 0.0), (20.0, 20.0));
    let top = cover(&mut ed, |ed, id| circle(ed, id, 20.0, 10.0, 5.0));
    (ed, low, top)
}

#[test]
fn the_outline_under_a_fill_is_trimmed_and_the_cover_keeps_its_own() {
    let (ed, low, top) = square_and_circle(OperationKind::Draw);
    let (gone, n) = lost(&ed, low);
    // Hidden only while the whole width is inside: half a width short of the
    // circle's edge at each end.
    close(gone, 2.0 * (5.0 - HALF));
    assert_eq!(n, 1);
    close(lost(&ed, top).0, 0.0);
    close(length(&ready(&ed, true).model, top), TAU * 5.0);
}

#[test]
fn a_machine_layers_line_is_written_in_full() {
    for kind in [
        OperationKind::Cut,
        OperationKind::Score,
        OperationKind::Engrave,
        OperationKind::DragKnife,
    ] {
        let (ed, low, _) = square_and_circle(kind);
        let (gone, n) = lost(&ed, low);
        close(gone, 0.0);
        assert_eq!(n, 0, "{kind:?}");
    }
}

#[test]
fn off_and_nothing_covered_write_the_same_file() {
    let (ed, ..) = square_and_circle(OperationKind::Draw);
    let svg = |m: &ExportModel| to_svg_model(m);
    assert_eq!(
        svg(&ready(&ed, false).model),
        svg(&prepare(ed.document(), false).model)
    );
    let mut bare = Editor::new(Document::new());
    rect(&mut bare, L1, (0.0, 0.0), (20.0, 20.0));
    assert_eq!(ready(&bare, true).model, ready(&bare, false).model);
}

#[test]
fn a_fill_that_shows_through_or_is_not_there_leaves_the_line() {
    let half = RegionFill {
        opacity: 0.5,
        ..RegionFill::colour([0, 255, 255])
    };
    let (mut ed, low, top) = square_and_circle(OperationKind::Draw);
    fill_with(&mut ed, top, half);
    close(lost(&ed, low).0, 0.0);

    for (blend, opacity) in [(BlendMode::Normal, 0.9), (BlendMode::Multiply, 1.0)] {
        let (mut ed, low, top) = square_and_circle(OperationKind::Draw);
        ed.apply(&Command::SetLayerBlend {
            id: top,
            blend,
            opacity,
        })
        .unwrap();
        close(lost(&ed, low).0, 0.0);
    }

    let (mut ed, low, top) = square_and_circle(OperationKind::Draw);
    set(
        &mut ed,
        top,
        LayerProps {
            visible: Some(false),
            ..Default::default()
        },
    );
    close(lost(&ed, low).0, 0.0);

    // A shape with a line and no fill.
    let mut ed = Editor::new(Document::new());
    rect(&mut ed, L1, (0.0, 0.0), (20.0, 20.0));
    let top = layer(&mut ed, OperationKind::Draw);
    circle(&mut ed, top, 20.0, 10.0, 5.0);
    set(
        &mut ed,
        top,
        LayerProps {
            cover_below: Some(true),
            ..Default::default()
        },
    );
    close(lost(&ed, L1).0, 0.0);
}

#[test]
fn a_wide_line_goes_only_where_its_whole_width_is_hidden() {
    let wide = Style {
        width: 4.0,
        ..Style::default()
    };
    // Its centre line is just under the cover, its upper half is not.
    let mut ed = Editor::new(Document::new());
    line(&mut ed, L1, (0.0, 0.0), (30.0, 0.0), &wide);
    cover(&mut ed, |ed, id| rect(ed, id, (10.0, -5.0), (20.0, 1.0)));
    close(lost(&ed, L1).0, 0.0);
    // Wholly under: all of it but half a width at each edge of the cover
    // goes, less where the round end must still fit.
    let mut ed = Editor::new(Document::new());
    line(&mut ed, L1, (0.0, 0.0), (30.0, 0.0), &wide);
    cover(&mut ed, |ed, id| rect(ed, id, (10.0, -5.0), (20.0, 5.0)));
    let (gone, n) = lost(&ed, L1);
    close(gone, 10.0 - 4.0);
    assert_eq!(n, 1);
}

#[test]
fn lines_alone_and_the_same_layer_hide_nothing() {
    let wide = Style {
        width: 4.0,
        ..Style::default()
    };
    let mut ed = Editor::new(Document::new());
    line(&mut ed, L1, (0.0, 0.0), (30.0, 0.0), &wide);
    let top = layer(&mut ed, OperationKind::Draw);
    line(&mut ed, top, (15.0, -10.0), (15.0, 10.0), &wide);
    set(
        &mut ed,
        top,
        LayerProps {
            cover_below: Some(true),
            ..Default::default()
        },
    );
    close(lost(&ed, L1).0, 0.0);
    // A line across a fill of its own layer stays, ticked or not.
    let mut ed = Editor::new(Document::new());
    let top = cover(&mut ed, |ed, id| rect(ed, id, (0.0, 0.0), (10.0, 10.0)));
    line(&mut ed, top, (-5.0, 5.0), (15.0, 5.0), &Style::default());
    close(lost(&ed, top).0, 0.0);
}

/// Two fills that only together hide a stretch, and a layer above the cover
/// that neither covers nor is covered.
#[test]
fn fills_side_by_side_cover_as_one_and_a_higher_line_stays() {
    let mut ed = Editor::new(Document::new());
    line(&mut ed, L1, (0.0, 0.0), (30.0, 0.0), &Style::default());
    cover(&mut ed, |ed, id| {
        rect(ed, id, (5.0, -5.0), (15.0, 5.0));
        rect(ed, id, (15.0, -5.0), (25.0, 5.0));
    });
    let above = layer(&mut ed, OperationKind::Draw);
    line(&mut ed, above, (0.0, 1.0), (30.0, 1.0), &Style::default());
    let (gone, n) = lost(&ed, L1);
    close(gone, 20.0 - 2.0 * HALF);
    assert_eq!(n, 1);
    close(lost(&ed, above).0, 0.0);
    let on = ready(&ed, true).model;
    let low = on.layers.iter().find(|l| l.id == L1).unwrap();
    assert_eq!(low.paths.len(), 2, "what stays on each side");
}

#[test]
fn a_circle_and_a_bezier_keep_exactly_what_shows() {
    let mut ed = Editor::new(Document::new());
    circle(&mut ed, L1, 0.0, 0.0, 10.0);
    cover(&mut ed, |ed, id| rect(ed, id, (5.0, -20.0), (20.0, 20.0)));
    let (gone, _) = lost(&ed, L1);
    close(gone, 2.0 * 10.0 * ((5.0 + HALF) / 10.0_f64).acos());
    let on = ready(&ed, true).model;
    let low = on.layers.iter().find(|l| l.id == L1).unwrap();
    assert_eq!(low.paths.len(), 1, "one arc, across the circle's seam");

    let mut ed = Editor::new(Document::new());
    let [start, start_ctrl, end_ctrl, end] =
        [(0.0, 0.0), (10.0, 0.0), (20.0, 0.0), (30.0, 0.0)].map(|(x, y)| point(&mut ed, L1, x, y));
    add(
        &mut ed,
        L1,
        Geom::Bezier {
            start,
            start_ctrl,
            end_ctrl,
            end,
        },
        &Style::default(),
    );
    cover(&mut ed, |ed, id| rect(ed, id, (10.0, -5.0), (20.0, 5.0)));
    close(lost(&ed, L1).0, 10.0 - 2.0 * HALF);
}

/// The dashes that stay are where they were: none is moved or restarted.
#[test]
fn a_dashed_lines_dashes_do_not_move() {
    let mut style = Style::default();
    style.line.dash =
        Some(locus_stroke::Dash::new(&[3.0, 1.0], 0.0, locus_stroke::DashAlign::Exact).unwrap());
    let mut ed = Editor::new(Document::new());
    line(&mut ed, L1, (0.0, 0.0), (40.0, 0.0), &style);
    cover(&mut ed, |ed, id| rect(ed, id, (10.0, -5.0), (20.0, 5.0)));
    let ends = |m: &ExportModel| -> Vec<(f64, f64)> {
        m.layers
            .iter()
            .find(|l| l.id == L1)
            .unwrap()
            .paths
            .iter()
            .flat_map(|p| &p.segs)
            .map(|s| (s.start().x, s.end().x))
            .collect()
    };
    let all = ends(&ready(&ed, false).model.dashes_as_paths(false));
    let left = ends(&ready(&ed, true).model.dashes_as_paths(false));
    for (a, b) in &left {
        assert!(
            all.iter().any(|(c, d)| *a >= c - 1e-6 && *b <= d + 1e-6),
            "{a}..{b} is not part of a dash of {all:?}"
        );
    }
    assert!(left.len() < all.len());
}

#[test]
fn a_plotter_trims_at_the_edge() {
    let (ed, low, _) = square_and_circle(OperationKind::Draw);
    let plotter = locus_export::profile::find("hpgl", &[]).unwrap();
    let get = |leave_out| {
        prepare_export(
            ed.document(),
            false,
            Some(&plotter),
            GradientsAs::Gradient,
            leave_out,
        )
    };
    close(
        length(&get(false).model, low) - length(&get(true).model, low),
        2.0 * 5.0,
    );
}

fn distance_in(q: Vec2, lo: Vec2, hi: Vec2) -> f64 {
    (q.x - lo.x).min(hi.x - q.x).min(q.y - lo.y).min(hi.y - q.y)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Over any rectangle: every point of a Draw line whose width shows is
    /// still written, every hidden one is not, and a Cut line is whole.
    #[test]
    fn only_what_is_hidden_goes(
        a in (-30.0..30.0, -30.0..30.0),
        b in (-30.0..30.0, -30.0..30.0),
        lo in (-20.0..10.0, -20.0..10.0),
        size in (2.0..30.0, 2.0..30.0),
        width in 0.2..3.0,
    ) {
        let (a, b): (Vec2, Vec2) = (Vec2::new(a.0, a.1), Vec2::new(b.0, b.1));
        prop_assume!(a.distance(b) > 1.0);
        let lo = Vec2::new(lo.0, lo.1);
        let hi = lo + Vec2::new(size.0, size.1);
        let style = Style { width, ..Style::default() };
        let mut ed = Editor::new(Document::new());
        line(&mut ed, L1, (a.x, a.y), (b.x, b.y), &style);
        let cut = layer(&mut ed, OperationKind::Cut);
        line(&mut ed, cut, (a.x, a.y), (b.x, b.y), &style);
        cover(&mut ed, |ed, id| rect(ed, id, (lo.x, lo.y), (hi.x, hi.y)));
        let on = ready(&ed, true).model;
        prop_assert!((length(&on, cut) - a.distance(b)).abs() < 1e-6);
        let left: Vec<_> = on
            .layers
            .iter()
            .filter(|l| l.id == L1)
            .flat_map(|l| &l.paths)
            .flat_map(|p| &p.segs)
            .map(|s| (s.start(), s.end()))
            .collect();
        for i in 0..=200 {
            let q = a.lerp(b, f64::from(i) / 200.0);
            let written = left.iter().any(|&(s, e)| {
                let t = ((q - s).dot(e - s) / (e - s).length_sq()).clamp(0.0, 1.0);
                q.distance(s.lerp(e, t)) < 1e-6
            });
            let inside = distance_in(q, lo, hi);
            // Within the export tolerance of the edge either is right.
            if inside < width / 2.0 - 0.02 {
                prop_assert!(written, "{q:?} shows but is left out");
            }
            if inside > width / 2.0 + 0.02 {
                prop_assert!(!written, "{q:?} is hidden but written");
            }
        }
    }
}

// SPDX-License-Identifier: AGPL-3.0-or-later
//! **Leave out covered lines** in a vector picture (#877): a cut end stops at
//! the cover's edge, or runs under it only as far as a square cap needs, and
//! the picture looks as it did.
#![allow(clippy::unwrap_used)]

use locus_doc::region_fill::RegionFill;
use locus_doc::{Command, Document, Editor, Geom, LayerProps, OperationKind, Style};
use locus_export::pipeline::{ExportLayer, ExportModel};
use locus_export::{GradientsAs, LeaveOut, prepare_export};
use locus_geom::Vec2;
use locus_stroke::Cap;

/// The most a cut end may differ from the unticked picture, mm, with a hair
/// over for the sampling.
const GAP: f64 = 0.06;

/// What hides: everything at or right of x = 0, or a disc about the origin.
#[derive(Clone, Copy)]
enum Cover {
    HalfPlane,
    Disc(f64),
}

impl Cover {
    fn hides(self, q: Vec2, slack: f64) -> bool {
        match self {
            Cover::HalfPlane => q.x >= -slack && q.y.abs() <= 80.0,
            Cover::Disc(r) => q.length() <= r + slack,
        }
    }
}

/// A line's ends and style.
type Line = ((f64, f64), (f64, f64), Style);

/// `lines` under `cover`.
fn drawing(cover: Cover, lines: &[Line]) -> Editor {
    let mut ed = Editor::new(Document::new());
    let top = ed
        .apply(&Command::AddLayer {
            name: "Cover".to_owned(),
            colour: [0, 0, 0],
            operation: OperationKind::Draw.default_operation(),
        })
        .unwrap()
        .layers[0];
    let mut add = |layer, geom, style: &Style| {
        ed.apply(&Command::AddEntity {
            layer,
            construction: false,
            geom,
            style: style.clone(),
        })
        .unwrap()
        .entities[0]
    };
    let low = Document::default_layer();
    for (a, b, style) in lines {
        let start = add(low, point(a.0, a.1), &Style::default());
        let end = add(low, point(b.0, b.1), &Style::default());
        add(low, Geom::Line { start, end }, style);
    }
    match cover {
        Cover::HalfPlane => {
            let p = [(0.0, -80.0), (80.0, -80.0), (80.0, 80.0), (0.0, 80.0)]
                .map(|(x, y)| add(top, point(x, y), &Style::default()));
            for i in 0..4 {
                let geom = Geom::Line {
                    start: p[i],
                    end: p[(i + 1) % 4],
                };
                add(top, geom, &Style::default());
            }
        }
        Cover::Disc(radius) => {
            let center = add(top, point(0.0, 0.0), &Style::default());
            add(top, Geom::Circle { center, radius }, &Style::default());
        }
    }
    let regions = locus_doc::regions::regions(ed.document())
        .into_iter()
        .filter(|r| locus_doc::regions::layer_of(ed.document(), r) == Some(top))
        .map(|r| r.key)
        .collect();
    ed.apply(&Command::SetRegionFill {
        regions,
        fill: Some(RegionFill::colour([0, 255, 255])),
    })
    .unwrap();
    ed.apply(&Command::SetLayerProps {
        id: top,
        props: LayerProps {
            cover_below: Some(true),
            ..Default::default()
        },
    })
    .unwrap();
    ed
}

fn point(x: f64, y: f64) -> Geom {
    Geom::Point {
        pos: Vec2::new(x, y),
    }
}

fn wide(width: f64, cap: Cap) -> Style {
    let mut s = Style {
        width,
        ..Style::default()
    };
    s.line.cap = cap;
    s
}

fn ready(ed: &Editor, leave_out: LeaveOut) -> ExportModel {
    prepare_export(ed.document(), false, None, GradientsAs::Gradient, leave_out).model
}

fn low(m: &ExportModel) -> &ExportLayer {
    m.layers
        .iter()
        .find(|l| l.id == Document::default_layer())
        .unwrap()
}

/// Whether the lines of `layer`, all straight, paint `q` when their widths
/// are `grow` mm more.
fn painted(layer: &ExportLayer, q: Vec2, grow: f64) -> bool {
    layer.paths.iter().any(|p| {
        let paint = layer.paint(p);
        let h = paint.width / 2.0 + grow;
        p.segs.iter().any(|s| {
            let (a, b) = (s.start(), s.end());
            let length = a.distance(b);
            let d = (b - a).normalized(0.0).unwrap();
            let along = (q - a).dot(d);
            let across = (q - a).dot(Vec2::new(-d.y, d.x)).abs();
            let past = if paint.line.cap == Cap::Square {
                h
            } else {
                grow
            };
            (across <= h && along >= -past && along <= length + past)
                || (paint.line.cap == Cap::Round && (q.distance(a) <= h || q.distance(b) <= h))
        })
    })
}

/// Every point outside the cover is painted in both pictures or neither.
#[track_caller]
fn looks_the_same(cover: Cover, off: &ExportModel, on: &ExportModel, case: &str) {
    let (off, on) = (low(off), low(on));
    let step = 0.11;
    for i in -300..100 {
        for j in -400..400 {
            let q = Vec2::new(f64::from(i) * step, f64::from(j) * step);
            if cover.hides(q, GAP) {
                continue;
            }
            assert!(
                !painted(off, q, -GAP) || painted(on, q, GAP),
                "a gap at {q:?}: {case}"
            );
            assert!(
                !painted(on, q, -GAP) || painted(off, q, GAP),
                "ink that was not there at {q:?}: {case}"
            );
        }
    }
}

fn length(m: &ExportModel) -> f64 {
    low(m)
        .paths
        .iter()
        .flat_map(|p| &p.segs)
        .map(|s| s.shape.length())
        .sum()
}

#[test]
fn lines_at_every_angle_look_as_they_did_and_stop_sooner() {
    for degrees in [0.0_f64, 30.0, 45.0, 60.0, 75.0] {
        for width in [1.0, 6.0, 12.0] {
            for cap in [Cap::Round, Cap::Butt, Cap::Square] {
                let (sin, cos) = degrees.to_radians().sin_cos();
                let ed = drawing(
                    Cover::HalfPlane,
                    &[(
                        (-30.0 * cos, -30.0 * sin),
                        (30.0 * cos, 30.0 * sin),
                        wide(width, cap),
                    )],
                );
                let off = ready(&ed, LeaveOut::Nothing);
                let pixels = ready(&ed, LeaveOut::HiddenInPixels);
                let on = ready(&ed, LeaveOut::Hidden);
                looks_the_same(
                    Cover::HalfPlane,
                    &off,
                    &on,
                    &format!("{degrees} {width} {cap:?}"),
                );
                assert!(
                    length(&on) <= length(&pixels) + 1e-6,
                    "{degrees} {width} {cap:?}"
                );
            }
        }
    }
}

#[test]
fn a_curved_edge_stops_the_thick_line_later_than_the_thin_ones() {
    let lines: Vec<_> = [(1.0, 16.0), (6.0, -2.0), (12.0, -20.0)]
        .map(|(w, y)| ((-50.0, y), (0.0, y), wide(w, Cap::Round)))
        .into();
    let cover = Cover::Disc(28.0);
    let ed = drawing(cover, &lines);
    let off = ready(&ed, LeaveOut::Nothing);
    let pixels = ready(&ed, LeaveOut::HiddenInPixels);
    let on = ready(&ed, LeaveOut::Hidden);
    looks_the_same(cover, &off, &on, "curved");
    // How far each line runs under the disc.
    let under = |m: &ExportModel, y: f64| {
        low(m)
            .paths
            .iter()
            .flat_map(|p| &p.segs)
            .filter(|s| (s.start().y - y).abs() < 1.0)
            .flat_map(|s| [s.start(), s.end()])
            .map(|q| 28.0 - q.length())
            .fold(0.0, f64::max)
    };
    let ys: Vec<f64> = low(&off).paths.iter().map(|p| p.start().y).collect();
    assert_eq!(ys.len(), 3);
    // Paths are ordered for travel: take them by width.
    let by_width = |w: f64| {
        let p = low(&off)
            .paths
            .iter()
            .find(|p| (low(&off).paint(p).width - w).abs() < 1e-9)
            .unwrap();
        p.start().y
    };
    for w in [1.0, 6.0] {
        // The square's corner sticks out a little from a curve.
        assert!(under(&on, by_width(w)) < w / 4.0, "width {w}");
    }
    let thick = by_width(12.0);
    assert!(under(&on, thick) < under(&pixels, thick) - 1.0);
}

#[test]
fn a_path_with_no_other_end_takes_the_cap_and_otherwise_a_short_piece_does() {
    // A line whose two ends are both cut: no extra piece.
    let both = drawing(
        Cover::Disc(10.0),
        &[((-30.0, 0.0), (30.0, 0.0), wide(1.0, Cap::Round))],
    );
    let between = ready(&both, LeaveOut::Hidden);
    let paths = &low(&between).paths;
    assert_eq!(paths.len(), 2);
    let pieces: Vec<f64> = paths.iter().map(|p| p.segs[0].shape.length()).collect();
    assert!(pieces.iter().all(|l| *l > 10.0), "{pieces:?}");
    // Its far end keeps a round cap, so the square one needs its own piece.
    for p in paths {
        assert_eq!(low(&between).paint(p).line.cap, Cap::Round);
    }

    // A square-capped original is cut and left as it is.
    let square = drawing(
        Cover::HalfPlane,
        &[((-30.0, 0.0), (30.0, 0.0), wide(6.0, Cap::Square))],
    );
    assert_eq!(low(&ready(&square, LeaveOut::Hidden)).paths.len(), 1);
}

#[test]
fn a_tip_that_shows_past_the_far_side_of_the_cover_stays() {
    // Each line's far end is inside the disc, its wide cap or square corner
    // not quite.
    for cap in [Cap::Round, Cap::Square] {
        for end in [5.0, 7.5, 9.0] {
            let cover = Cover::Disc(10.0);
            let ed = drawing(cover, &[((-30.0, 0.0), (end, 0.0), wide(6.0, cap))]);
            let off = ready(&ed, LeaveOut::Nothing);
            let on = ready(&ed, LeaveOut::Hidden);
            looks_the_same(cover, &off, &on, &format!("tip {end} {cap:?}"));
        }
    }
}

#[test]
fn no_stretch_is_written_twice() {
    let ed = drawing(
        Cover::HalfPlane,
        &[((-30.0, -10.0), (30.0, 10.0), wide(12.0, Cap::Round))],
    );
    let on = ready(&ed, LeaveOut::Hidden);
    let paths = &low(&on).paths;
    assert_eq!(paths.len(), 2, "the line and its end piece");
    let whole: f64 = length(&on);
    let far = paths
        .iter()
        .flat_map(|p| [p.start(), p.end()])
        .map(|q| q.distance(Vec2::new(-30.0, -10.0)))
        .fold(0.0, f64::max);
    assert!((whole - far).abs() < 1e-6, "{whole} != {far}");
}

#[test]
fn a_see_through_line_and_a_picture_in_pixels_stay_as_they_were() {
    let mut faint = wide(6.0, Cap::Round);
    faint.opacity = 0.5;
    let ed = drawing(Cover::HalfPlane, &[((-30.0, 0.0), (30.0, 0.0), faint)]);
    let (vector, pixels) = (
        ready(&ed, LeaveOut::Hidden),
        ready(&ed, LeaveOut::HiddenInPixels),
    );
    assert_eq!(low(&vector).paths, low(&pixels).paths);

    // In pixels the cut stays where the whole width is inside.
    let ed = drawing(
        Cover::HalfPlane,
        &[((-30.0, 0.0), (30.0, 0.0), wide(6.0, Cap::Round))],
    );
    let pixels = ready(&ed, LeaveOut::HiddenInPixels);
    assert_eq!(low(&pixels).paths.len(), 1);
    assert!((length(&pixels) - 33.0).abs() < 0.02, "{}", length(&pixels));
}

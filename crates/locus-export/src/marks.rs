// SPDX-License-Identifier: AGPL-3.0-or-later

//! Halftone dots as a machine marks them (#1043, SPEC §6.3, §7): a pen
//! draws them, an Engrave layer hatches them in place of the whole area.
//!
//! The marks join [`ExportLayer::holes`], which is kept apart until the file
//! is written: the checks, the joining of paths and the cutting order compare
//! every path with every other, and would take thousands of tiny marks for
//! duplicates, short or open paths.

use crate::ops::{Fillable, MAX_HATCH_LINES, crossings, rings, scan};
use crate::pipeline::{
    DotFill, DotNote, ExportLayer, ExportModel, ExportPath, Paint, PathSeg, Shape, dot_fill,
    loop_path,
};
use crate::plot::{Job, MAX_PLOT_LINES};
use locus_doc::{Cap, EngraveMode, EngraveParams, EntityId, LayerId, Operation, Overlap, PlotFill};
use locus_geom::{Circle, Line, Vec2};
use locus_region::{Area, Loop, Seg};
use locus_stroke::{Chain, LineStyle};

/// One touch of the pen or beam: a line this long, mm (one HPGL unit). A path
/// of no length is dropped by many programs.
pub const TOUCH: f64 = 0.025;

/// Turn every Draw and Engrave layer's dots into marks. `pen` is a plotter's
/// pen width, mm; without one, Draw layers get nothing here.
pub(crate) fn mark_dots(model: &mut ExportModel, pen: Option<f64>) {
    let pen = pen.filter(|p| p.is_finite() && *p > 0.0);
    // Both bounds are for the whole job.
    let mut pen_lines = MAX_PLOT_LINES;
    let mut engrave_lines = MAX_HATCH_LINES;
    for layer in &mut model.layers {
        let fills = std::mem::take(&mut layer.dot_fills);
        for fill in fills {
            let made = match (layer.operation, pen) {
                (Operation::Engrave(p), _) if p.hatch_spacing > 0.0 => {
                    engrave(&fill, &p, pen, &mut engrave_lines, false)
                }
                (Operation::Draw, Some(pen)) => {
                    Some(draw(layer, &fill, pen, &mut pen_lines, false))
                }
                _ => None,
            };
            if let Some((paths, note)) = made {
                layer.dot_notes.push(note);
                layer.holes.push(paths);
            }
        }
    }
}

/// What a layer with `op` would do with one region's dots, for the words
/// beside the fill: the file's own counts, without making the marks that
/// can't change them. `None` where the dots are neither drawn nor engraved.
#[must_use]
pub fn dot_note(
    dots: &crate::halftone::Dots,
    op: Operation,
    plot_fill: PlotFill,
    pen: Option<f64>,
) -> Option<DotNote> {
    let pen = pen.filter(|p| p.is_finite() && *p > 0.0);
    let fill = dot_fill(dots, &[], [0; 3]);
    let mut left = MAX_HATCH_LINES;
    match (op, pen) {
        (Operation::Engrave(p), _) if p.hatch_spacing > 0.0 => {
            engrave(&fill, &p, pen, &mut left, true).map(|m| m.1)
        }
        (Operation::Draw, Some(pen)) => {
            let mut layer = ExportLayer::new(LayerId::new(0), String::new(), [0; 3], op);
            layer.plot_fill = plot_fill;
            Some(draw(&layer, &fill, pen, &mut left, true).1)
        }
        _ => None,
    }
}

/// The rows of a region's dots, every other one run backwards.
fn back_and_forth(fill: &DotFill) -> impl Iterator<Item = &Vec<Loop>> {
    fill.rows.iter().enumerate().flat_map(|(i, row)| {
        let mut row: Vec<&Vec<Loop>> = row.iter().collect();
        if i % 2 == 1 {
            row.reverse();
        }
        row
    })
}

/// A dot whose sides all touch one circle: a circle, a square or a diamond
/// that the outline hasn't cut.
struct Round {
    centre: Vec2,
    /// The radius of the circle inside it.
    inner: f64,
    /// Its corners; none for a circle.
    corners: Vec<Vec2>,
}

fn round(dot: &[Loop]) -> Option<Round> {
    let [l] = dot else {
        return None;
    };
    if let Some(Seg::Arc { center, radius, .. }) = l.edges.first().map(|e| e.seg) {
        let mut turned = 0.0;
        for e in &l.edges {
            let Seg::Arc {
                center: c,
                radius: r,
                sweep,
                ..
            } = e.seg
            else {
                return None;
            };
            if c.distance(center) > 1e-9 || (r - radius).abs() > 1e-9 {
                return None;
            }
            turned += sweep;
        }
        return (turned.abs() >= core::f64::consts::TAU - 1e-6).then(|| Round {
            centre: center,
            inner: radius,
            corners: Vec::new(),
        });
    }
    let corners: Vec<Vec2> = l
        .edges
        .iter()
        .map(|e| match e.seg {
            Seg::Line { a, .. } => Some(a),
            Seg::Arc { .. } => None,
        })
        .collect::<Option<_>>()?;
    if corners.len() != 4 {
        return None;
    }
    let centre = corners.iter().fold(Vec2::ZERO, |s, c| s + *c) / 4.0;
    let mut inner = None;
    for (a, b) in corners.iter().zip(corners.iter().cycle().skip(1)) {
        let side = (*b - *a).normalized(1e-9)?;
        // Counter-clockwise, so the centre is on the left of every side.
        let d = side.cross(centre - *a);
        if d <= 0.0 || (d - *inner.get_or_insert(d)).abs() > 1e-6 {
            return None;
        }
    }
    Some(Round {
        centre,
        inner: inner?,
        corners,
    })
}

impl Round {
    /// Its outline drawn in to `inner` from the centre.
    fn ring(&self, inner: f64, entity: EntityId, paint: &Paint) -> ExportPath {
        let shapes: Vec<Shape> = if self.corners.is_empty() {
            vec![Shape::Circle(Circle {
                center: self.centre,
                radius: inner,
            })]
        } else {
            let at = |c: &Vec2| self.centre + (*c - self.centre) * (inner / self.inner);
            self.corners
                .iter()
                .zip(self.corners.iter().cycle().skip(1))
                .map(|(a, b)| Shape::Line(Line::new(at(a), at(b))))
                .collect()
        };
        ExportPath {
            segs: shapes
                .into_iter()
                .map(|shape| PathSeg {
                    entity,
                    shape,
                    reversed: false,
                })
                .collect(),
            closed: true,
            paint: Some(paint.clone()),
        }
    }
}

fn touch(at: Vec2, entity: EntityId, paint: Option<Paint>) -> ExportPath {
    let half = Vec2::new(TOUCH / 2.0, 0.0);
    ExportPath {
        segs: vec![PathSeg {
            entity,
            shape: Shape::Line(Line::new(at - half, at + half)),
            reversed: false,
        }],
        closed: false,
        paint,
    }
}

/// A point inside the dot: its middle, or, for a crescent, just in from a
/// side.
fn inside(area: &Area) -> Option<Vec2> {
    let points: Vec<Vec2> = area.loops.first()?.flatten(TOUCH);
    #[allow(clippy::cast_precision_loss)]
    let middle = points.iter().fold(Vec2::ZERO, |s, p| s + *p) / points.len().max(1) as f64;
    if !points.is_empty() && area.contains(middle) {
        return Some(middle);
    }
    let edge = area.loops.first()?.edges.first()?;
    let at = edge.seg.at(0.5);
    let along = (edge.seg.at(0.501) - edge.seg.at(0.499)).normalized(1e-12)?;
    Some(at + along.perp() * (TOUCH / 2.0))
}

/// A region's dots as a pen draws them: the ink ends where each dot does.
fn draw(
    layer: &ExportLayer,
    fill: &DotFill,
    pen: f64,
    left: &mut usize,
    counting: bool,
) -> (Vec<ExportPath>, DotNote) {
    let entity = fill.entities.first().copied().unwrap_or(EntityId::new(0));
    // The shape's own pen number, the fill's colour and the machine's pen.
    let paint = Paint {
        stroke: fill.colour,
        width: pen,
        opacity: 1.0,
        line: LineStyle {
            cap: Cap::Round,
            ..LineStyle::default()
        },
        hatch: false,
        ..layer.paint(&touch(Vec2::ZERO, entity, None))
    };
    // Outline and Centreline, which fill no wide stroke, fill no dot either.
    let filled = layer.plot_fill == PlotFill::OutlineHatch;
    let job = Job {
        entity,
        pen,
        fill: filled,
        paint: &paint,
    };
    let mut note = note(fill, true);
    let mut out = Vec::new();
    for dot in back_and_forth(fill) {
        note.dots += 1;
        if let Some(r) = round(dot) {
            if 2.0 * r.inner <= pen {
                note.touched += 1;
                out.push(touch(r.centre, entity, Some(paint.clone())));
                continue;
            }
            if counting {
                continue;
            }
            let mut inner = (r.inner - pen / 2.0).max(TOUCH / 2.0);
            out.push(r.ring(inner, entity, &paint));
            if !filled {
                continue;
            }
            while inner - pen > TOUCH && *left > 0 {
                inner -= pen;
                *left -= 1;
                out.push(r.ring(inner, entity, &paint));
            }
            // What the last ring leaves bare in the middle.
            if inner > pen / 2.0 {
                if *left == 0 {
                    note.over = true;
                } else {
                    out.push(touch(r.centre, entity, Some(paint.clone())));
                }
            }
            continue;
        }
        // Cut by the outline, or a strip: as a wide stroke is drawn (#578),
        // its edge traced where it is narrower than the pen.
        let area = Area { loops: dot.clone() };
        let edge = dot
            .iter()
            .map(|l| Chain {
                segs: l.edges.iter().map(|e| e.seg).collect(),
                closed: true,
            })
            .collect();
        let before = out.len();
        if let Some(made) = job.area(&area, Some(edge), true) {
            out.extend(made.lines);
            match made.hatch {
                Some(h) if h.len() <= *left => {
                    *left -= h.len();
                    out.extend(h);
                }
                _ => note.over = true,
            }
        }
        if out.len() == before
            && let Some(at) = inside(&area)
        {
            note.touched += 1;
            out.push(touch(at, entity, Some(paint.clone())));
        }
    }
    (out, note)
}

fn note(fill: &DotFill, pen: bool) -> DotNote {
    DotNote {
        entities: fill.entities.clone(),
        pen,
        dots: 0,
        touched: 0,
        single: 0,
        over: false,
    }
}

/// The line through the dot's middle at `angle`, where it is inside.
fn middle_line(area: &Area, angle: f64, entity: EntityId) -> Vec<ExportPath> {
    let Some(at) = inside(area) else {
        return Vec::new();
    };
    let along = Vec2::from_angle(angle);
    let reach = area
        .loops
        .iter()
        .filter_map(Loop::bbox)
        .map(|b| b.min.distance(b.max))
        .fold(0.0, f64::max)
        + 1.0;
    let through = Line::new(at - along * reach, at + along * reach);
    let mut hits: Vec<f64> = area
        .edges()
        .flat_map(|e| crossings(&through, &e.seg))
        .map(|p| (p - at).dot(along))
        .collect();
    hits.sort_by(f64::total_cmp);
    hits.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
    let paths: Vec<ExportPath> = hits
        .chunks_exact(2)
        .map(|h| ExportPath {
            segs: vec![PathSeg {
                entity,
                shape: Shape::Line(Line::new(at + along * h[0], at + along * h[1])),
                reversed: false,
            }],
            closed: false,
            paint: None,
        })
        .collect();
    if paths.is_empty() {
        vec![touch(at, entity, None)]
    } else {
        paths
    }
}

/// A region's dots as an Engrave layer marks them, by its own settings.
/// Past `left` lines the region's dots are left out whole, never in part.
fn engrave(
    fill: &DotFill,
    p: &EngraveParams,
    pen: Option<f64>,
    left: &mut usize,
    counting: bool,
) -> Option<(Vec<ExportPath>, DotNote)> {
    if p.mode == EngraveMode::Line {
        return None;
    }
    let entity = fill.entities.first().copied().unwrap_or(EntityId::new(0));
    let mut note = note(fill, false);
    let mut out = Vec::new();
    let angle = p.hatch_angle.to_radians();
    for dot in back_and_forth(fill) {
        note.dots += 1;
        // A dot this wide has lines across it whatever the settings.
        if counting && round(dot).is_some_and(|r| r.inner >= p.hatch_spacing) {
            continue;
        }
        let area = Area { loops: dot.clone() };
        // A plotter's Engrave layer: a dot no wider than the pen.
        if let Some(pen) = pen
            && round(dot).is_some_and(|r| 2.0 * r.inner <= pen)
            && let Some(at) = inside(&area)
        {
            note.touched += 1;
            out.push(touch(at, entity, None));
        } else {
            let mut lines = match p.mode {
                EngraveMode::OffsetFill => rings(&area, p.hatch_spacing),
                _ => {
                    let shape = Fillable {
                        area: area.clone(),
                        overlap: Overlap::EvenOdd,
                    };
                    let mut lines = scan(&shape, p.hatch_spacing, angle);
                    if p.crosshatch {
                        let across = angle + core::f64::consts::FRAC_PI_2;
                        lines.extend(scan(&shape, p.hatch_spacing, across));
                    }
                    lines
                }
            };
            if lines.is_empty() {
                note.single += 1;
                lines = middle_line(&area, angle, entity);
            }
            out.append(&mut lines);
            // Line + Fill traces each dot, as it does any shape.
            if p.mode == EngraveMode::LineFill {
                out.extend(dot.iter().filter_map(loop_path));
            }
        }
        if out.len() > *left {
            note.over = true;
            note.dots = 0;
            note.touched = 0;
            note.single = 0;
            return Some((Vec::new(), note));
        }
    }
    *left -= out.len();
    Some((out, note))
}

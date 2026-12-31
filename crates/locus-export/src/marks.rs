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
    Dot, DotFill, DotNote, ExportLayer, ExportModel, ExportPath, Paint, PathSeg, Shape, dot_fill,
    loop_path,
};
use crate::plot::{Job, MAX_PLOT_LINES};
use locus_doc::{Cap, EngraveMode, EngraveParams, EntityId, LayerId, Operation, Overlap, PlotFill};
use locus_geom::{Circle, Line, Vec2};
use locus_region::{Area, Edge, Join, Loop, Seg};
use locus_stroke::LineStyle;

/// One touch of the pen or beam: a line this long, mm (one HPGL unit). A path
/// of no length is dropped by many programs.
pub const TOUCH: f64 = 0.025;

/// The lines a job's dots may still take: a plotter's fill lines, and an
/// engraver's hatch lines.
#[derive(Debug, Clone, Copy)]
pub struct DotBudget {
    pub pen: usize,
    pub engrave: usize,
}

impl Default for DotBudget {
    fn default() -> Self {
        Self {
            pen: MAX_PLOT_LINES,
            engrave: MAX_HATCH_LINES,
        }
    }
}

/// What a file says of dots left as outlines, or left out, over a limit;
/// the Inspector says the same. `kind` is "dots", "lines" or both.
#[must_use]
pub fn over_words(pen: bool, kind: &str) -> String {
    if pen {
        format!(
            "too many lines to fill the halftone {kind}: some are outlines only; use a wider \
             pen in the machine profile, or a larger spacing"
        )
    } else {
        "halftone left out: too many hatch lines; use a larger hatch spacing on the layer, or a \
         larger halftone spacing"
            .to_owned()
    }
}

/// Turn every Draw and Engrave layer's dots into marks. `pen` is a plotter's
/// pen width, mm; without one, Draw layers get nothing here.
pub(crate) fn mark_dots(model: &mut ExportModel, pen: Option<f64>) {
    // Both bounds are for the whole job.
    mark_dots_within(model, pen, DotBudget::default());
}

pub(crate) fn mark_dots_within(model: &mut ExportModel, pen: Option<f64>, mut left: DotBudget) {
    let pen = pen.filter(|p| p.is_finite() && *p > 0.0);
    for layer in &mut model.layers {
        let fills = std::mem::take(&mut layer.dot_fills);
        for fill in fills {
            let made = match (layer.operation, pen) {
                (Operation::Engrave(p), _) if p.hatch_spacing > 0.0 => {
                    engrave(&fill, &p, pen, &mut left.engrave, false)
                }
                (Operation::Draw, Some(pen)) => Some(draw(layer, &fill, pen, &mut left.pen, false)),
                _ => None,
            };
            if let Some((mut paths, note)) = made {
                // A dot's own edges name no object; an export of the
                // selection keeps marks by the region's.
                if let Some(&entity) = fill.entities.first() {
                    for s in paths.iter_mut().flat_map(|p| &mut p.segs) {
                        s.entity = entity;
                    }
                }
                layer.dot_notes.push(note);
                layer.holes.push(paths);
            }
        }
    }
}

/// What a layer with `op` would do with one region's dots, for the words
/// beside the fill: the file's counts without making its lines, and an
/// estimate of those lines against what is `left` of the job's limit (the
/// file's own warning has the last word). `None` where the dots are neither
/// drawn nor engraved.
#[must_use]
pub fn dot_note(
    dots: &crate::halftone::Dots,
    op: Operation,
    plot_fill: PlotFill,
    pen: Option<f64>,
    left: &mut DotBudget,
) -> Option<DotNote> {
    let pen = pen.filter(|p| p.is_finite() && *p > 0.0);
    let fill = dot_fill(dots, &[], [0; 3]);
    match (op, pen) {
        (Operation::Engrave(p), _) if p.hatch_spacing > 0.0 => {
            engrave(&fill, &p, pen, &mut left.engrave, true).map(|m| m.1)
        }
        (Operation::Draw, Some(pen)) => {
            let mut layer = ExportLayer::new(LayerId::new(0), String::new(), [0; 3], op);
            layer.plot_fill = plot_fill;
            Some(draw(&layer, &fill, pen, &mut left.pen, true).1)
        }
        _ => None,
    }
}

/// The rows of a region's dots, every other one run backwards; whether this
/// one is.
fn back_and_forth(fill: &DotFill) -> impl Iterator<Item = (bool, &Dot)> {
    fill.rows.iter().enumerate().flat_map(|(i, row)| {
        let back = i % 2 == 1;
        let mut row: Vec<&Dot> = row.iter().collect();
        if back {
            row.reverse();
        }
        row.into_iter().map(move |d| (back, d))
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
    for (back, dot) in back_and_forth(fill) {
        note.dots += 1;
        if !dot.spine.is_empty() {
            if counting {
                count_strip(&job, dot, left, &mut note);
            } else {
                strip(&job, dot, back, left, &mut note, &mut out);
            }
            continue;
        }
        if let Some(r) = round(&dot.loops) {
            if 2.0 * r.inner <= pen {
                note.touched += 1;
                out.push(touch(r.centre, entity, Some(paint.clone())));
                continue;
            }
            let mut inner = (r.inner - pen / 2.0).max(TOUCH / 2.0);
            if counting {
                if filled {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let lines = ((inner - TOUCH) / pen).floor().max(0.0) as usize;
                    take(left, lines, &mut note);
                }
                continue;
            }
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
        // Cut by the outline: as a wide stroke is filled (#578).
        let area = Area {
            loops: dot.loops.clone(),
        };
        if counting {
            // Only whether the pen's outline fits, never the fill itself.
            if too_thin(&area, pen) {
                note.touched += 1;
            } else if filled {
                take(left, fill_lines(&area, pen), &mut note);
            }
            continue;
        }
        if !wide(&job, &area, left, &mut note, &mut out) {
            note.touched += 1;
            out.extend(narrow(&area, pen, entity, &paint));
        }
    }
    (out, note)
}

/// Whether nowhere is wide enough for a pen's outline inside `area`.
fn too_thin(area: &Area, pen: f64) -> bool {
    locus_region::offset(area, -pen / 2.0, Join::Round)
        .loops
        .is_empty()
}

/// About how many fill lines a pen takes for `area`: its hatch's rows, less
/// those the outline covers.
fn fill_lines(area: &Area, pen: f64) -> usize {
    rows(area, pen, core::f64::consts::FRAC_PI_4).saturating_sub(2)
}

/// How many hatch lines `spacing` apart at `angle` cross `area`.
fn rows(area: &Area, spacing: f64, angle: f64) -> usize {
    let square = Vec2::from_angle(angle).perp();
    let (lo, hi) = area
        .loops
        .iter()
        .flat_map(|l| l.flatten(TOUCH))
        .map(|p| p.dot(square))
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), x| {
            (lo.min(x), hi.max(x))
        });
    // A line along the very edge is the outline, not a hatch line.
    let n = ((hi - TOUCH / 4.0) / spacing).floor() - ((lo + TOUCH / 4.0) / spacing).ceil() + 1.0;
    if n.is_finite() && n > 0.0 {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let n = n as usize;
        n
    } else {
        0
    }
}

/// Take `lines` from what is left, or say there are too many.
fn take(left: &mut usize, lines: usize, note: &mut DotNote) {
    match left.checked_sub(lines) {
        Some(rest) => *left = rest,
        None => note.over = true,
    }
}

/// What [`strip`] would say of a strip, without making its lines.
fn count_strip(job: &Job<'_>, dot: &Dot, left: &mut usize, note: &mut DotNote) {
    let broad = runs(&dot.spine, job.pen + TOUCH).iter().any(|r| r.0);
    for piece in pieces(dot) {
        if !broad || too_thin(&piece, job.pen) {
            note.touched += 1;
        } else if job.fill {
            take(left, fill_lines(&piece, job.pen), note);
        }
    }
}

/// Each piece the outline leaves of a strip, with its holes.
fn pieces(dot: &Dot) -> impl Iterator<Item = Area> {
    dot.loops.iter().filter(|l| l.area() > 0.0).map(|outer| {
        let holes = dot.loops.iter().filter(|h| {
            h.area() < 0.0
                && h.edges
                    .first()
                    .is_some_and(|e| outer.winding(e.seg.at(0.5)) != 0)
        });
        Area {
            loops: std::iter::once(outer).chain(holes).cloned().collect(),
        }
    })
}

/// `area` as outline and hatch. False when it is nowhere wider than the pen,
/// and nothing was drawn.
fn wide(
    job: &Job<'_>,
    area: &Area,
    left: &mut usize,
    note: &mut DotNote,
    out: &mut Vec<ExportPath>,
) -> bool {
    let Some(made) = job.area(area, None, false) else {
        return false;
    };
    if made.lines.is_empty() {
        return false;
    }
    out.extend(made.lines);
    match made.hatch {
        Some(h) if h.len() <= *left => {
            *left -= h.len();
            out.extend(h);
        }
        _ => note.over = true,
    }
    true
}

/// A piece thinner than the pen everywhere: one line along it where it is
/// longer than the pen, else one touch. Never its two edges.
fn narrow(area: &Area, pen: f64, entity: EntityId, paint: &Paint) -> Vec<ExportPath> {
    let points: Vec<Vec2> = area
        .loops
        .first()
        .map(|l| l.flatten(TOUCH))
        .unwrap_or_default();
    // Its length and direction: the two points farthest apart.
    let step = points.len().div_ceil(128).max(1);
    let few: Vec<Vec2> = points.iter().copied().step_by(step).collect();
    let (length, along) = few
        .iter()
        .flat_map(|a| few.iter().map(move |b| *b - *a))
        .map(|d| (d.length(), d))
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .unwrap_or((0.0, Vec2::ZERO));
    if length > pen {
        let mut lines = middle_line(area, along.y.atan2(along.x), entity);
        for p in &mut lines {
            p.paint = Some(paint.clone());
        }
        return lines;
    }
    inside(area)
        .map(|at| touch(at, entity, Some(paint.clone())))
        .into_iter()
        .collect()
}

/// A stretch of a strip: its points and widths.
type Run = Vec<(Vec2, f64)>;

/// A strip's middle, cut where it becomes as thin as `limit`: each run, and
/// whether it is wider.
fn runs(spine: &[(Vec2, f64)], limit: f64) -> Vec<(bool, Run)> {
    let mut out: Vec<(bool, Run)> = Vec::new();
    let mut add = |is: bool, a: (Vec2, f64), b: (Vec2, f64)| match out.last_mut() {
        Some((was, run)) if *was == is => run.push(b),
        _ => out.push((is, vec![a, b])),
    };
    for pair in spine.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let (from, to) = (a.1 > limit, b.1 > limit);
        if from == to {
            add(from, a, b);
        } else {
            let t = (limit - a.1) / (b.1 - a.1);
            let m = (a.0 + (b.0 - a.0) * t, limit);
            add(from, a, m);
            add(to, m, b);
        }
    }
    out
}

/// The strip along `run`.
fn band(run: &[(Vec2, f64)]) -> Option<Area> {
    let (first, last) = (run.first()?, run.last()?);
    let n = (last.0 - first.0).normalized(1e-9)?.perp();
    // Right side out, then back along the left: counter-clockwise.
    let points: Vec<Vec2> = run
        .iter()
        .map(|&(p, w)| p - n * (w / 2.0))
        .chain(run.iter().rev().map(|&(p, w)| p + n * (w / 2.0)))
        .collect();
    let edges = points
        .iter()
        .zip(points.iter().cycle().skip(1))
        .filter(|(a, b)| a.distance(**b) > locus_region::SNAP)
        .map(|(a, b)| Edge {
            seg: Seg::Line { a: *a, b: *b },
            source: 0,
        })
        .collect();
    Some(Area {
        loops: vec![Loop { edges }],
    })
}

/// The stretches of the line `a`..`b` inside `area`, in order.
fn within(area: &Area, a: Vec2, b: Vec2) -> Vec<(Vec2, Vec2)> {
    let Some(along) = (b - a).normalized(1e-9) else {
        return Vec::new();
    };
    let line = Line::new(a, b);
    let length = a.distance(b);
    let mut at: Vec<f64> = area
        .edges()
        .flat_map(|e| crossings(&line, &e.seg))
        .map(|p| (p - a).dot(along))
        .filter(|t| *t > 1e-9 && *t < length - 1e-9)
        .chain([0.0, length])
        .collect();
    at.sort_by(f64::total_cmp);
    at.dedup_by(|x, y| (*x - *y).abs() < 1e-9);
    let mut out: Vec<(Vec2, Vec2)> = Vec::new();
    for t in at.windows(2) {
        let (p, q) = (a + along * t[0], a + along * t[1]);
        if !area.contains((p + q) * 0.5) {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.1.distance(p) < 1e-9 => last.1 = q,
            _ => out.push((p, q)),
        }
    }
    out
}

/// A strip as a pen draws it: outline and hatch where it is wider than the
/// pen, one line along its middle where it isn't. `back` runs that line the
/// other way, so the pen comes back along the next row.
fn strip(
    job: &Job<'_>,
    dot: &Dot,
    back: bool,
    left: &mut usize,
    note: &mut DotNote,
    out: &mut Vec<ExportPath>,
) {
    let (pen, entity) = (job.pen, job.entity);
    // Under one plotter unit wider than the pen, an outline's two sides
    // would be the same line.
    let mut stretches = runs(&dot.spine, pen + TOUCH);
    if back {
        stretches.reverse();
    }
    for piece in pieces(dot) {
        let before = out.len();
        let mut broad = false;
        for (is_wide, run) in &stretches {
            if *is_wide {
                // A strip wide from end to end is its own piece; a stretch
                // of one is clipped out of it.
                let part = match (run.first(), run.last()) {
                    _ if stretches.len() == 1 => Some(piece.clone()),
                    (Some(a), Some(b)) => {
                        crate::halftone::between(&piece, a.0, b.0).or_else(|| {
                            band(run).map(|band| {
                                locus_region::boolean(
                                    &band,
                                    &piece,
                                    locus_region::BoolOp::Intersect,
                                )
                            })
                        })
                    }
                    _ => None,
                };
                let Some(part) = part else { continue };
                broad |= wide(job, &part, left, note, out);
                continue;
            }
            let (Some(first), Some(last)) = (run.first(), run.last()) else {
                continue;
            };
            let mut lines = within(&piece, first.0, last.0);
            if back {
                lines.reverse();
                for l in &mut lines {
                    *l = (l.1, l.0);
                }
            }
            out.extend(lines.into_iter().map(|(a, b)| ExportPath {
                segs: vec![PathSeg {
                    entity,
                    shape: Shape::Line(Line::new(a, b)),
                    reversed: false,
                }],
                closed: false,
                paint: Some(job.paint.clone()),
            }));
        }
        // Only a middle line, or cut too thin beside its middle.
        if !broad {
            note.touched += 1;
            if out.len() == before {
                out.extend(narrow(&piece, pen, entity, job.paint));
            }
        }
    }
}

fn note(fill: &DotFill, pen: bool) -> DotNote {
    DotNote {
        entities: fill.entities.clone(),
        pen,
        lines: fill.lines,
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
        .as_chunks::<2>()
        .0
        .iter()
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

/// About how many rings an offset fill makes: none, or one for each
/// `spacing` across half the narrower side.
fn ring_count(area: &Area, spacing: f64) -> usize {
    if locus_region::offset(area, -spacing, Join::Round).is_empty() {
        return 0;
    }
    let narrow = area
        .loops
        .iter()
        .filter_map(Loop::bbox)
        .map(|b| (b.max.x - b.min.x).min(b.max.y - b.min.y))
        .fold(0.0, f64::max);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let n = (narrow / 2.0 / spacing).floor().max(1.0) as usize;
    n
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
    // Lines only estimated, when counting.
    let mut estimated = 0;
    for (_, dot) in back_and_forth(fill) {
        let dot = &dot.loops;
        note.dots += 1;
        let area = Area { loops: dot.clone() };
        // A plotter's Engrave layer: a dot no wider than the pen.
        if let Some(pen) = pen
            && round(dot).is_some_and(|r| 2.0 * r.inner <= pen)
            && let Some(at) = inside(&area)
        {
            note.touched += 1;
            out.push(touch(at, entity, None));
        } else if counting {
            // Only whether a hatch line crosses, and about how many.
            let across = angle + core::f64::consts::FRAC_PI_2;
            let mut lines = match p.mode {
                EngraveMode::OffsetFill => ring_count(&area, p.hatch_spacing),
                // A dot this wide is crossed whatever the angle.
                _ if round(dot).is_some_and(|r| r.inner >= p.hatch_spacing) => {
                    let n = rows(&area, p.hatch_spacing, angle);
                    if p.crosshatch {
                        n + rows(&area, p.hatch_spacing, across)
                    } else {
                        n
                    }
                }
                // Else only the file's own hatch can tell.
                _ => {
                    let shape = Fillable {
                        area: area.clone(),
                        overlap: Overlap::EvenOdd,
                    };
                    let n = scan(&shape, p.hatch_spacing, angle).len();
                    if p.crosshatch {
                        n + scan(&shape, p.hatch_spacing, across).len()
                    } else {
                        n
                    }
                }
            };
            if lines == 0 {
                note.single += 1;
                lines = 1;
            }
            if p.mode == EngraveMode::LineFill {
                lines += dot.len();
            }
            estimated += lines;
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
        if out.len() + estimated > *left {
            note.over = true;
            note.dots = 0;
            note.touched = 0;
            note.single = 0;
            return Some((Vec::new(), note));
        }
    }
    *left -= out.len() + estimated;
    Some((out, note))
}

#[cfg(test)]
mod tests {
    use super::engrave as engrave_marks;
    use super::*;
    use locus_doc::halftone::{DotPattern, Halftone, Tone};
    use locus_doc::region_fill::RegionFill;
    use locus_doc::{Command, Document, Editor, Geom, LayerProps};

    /// A disc of radius 10 with a halftone, on the default layer set to `op`.
    #[allow(clippy::unwrap_used)]
    fn disc(h: Halftone, op: Operation) -> ExportModel {
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let add = |ed: &mut Editor, geom| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let center = add(&mut ed, Geom::Point { pos: Vec2::ZERO });
        add(
            &mut ed,
            Geom::Circle {
                center,
                radius: 10.0,
            },
        );
        let regions = locus_doc::regions::regions(ed.document())
            .iter()
            .map(|r| r.key.clone())
            .collect();
        ed.apply(&Command::SetRegionFill {
            regions,
            fill: Some(RegionFill {
                halftone: Some(Box::new(h)),
                ..RegionFill::colour([0, 0, 0])
            }),
        })
        .unwrap();
        ed.apply(&Command::SetLayerProps {
            id: layer,
            props: LayerProps {
                operation: Some(op),
                ..Default::default()
            },
        })
        .unwrap();
        let (mut model, _) = crate::pipeline::collect_searched(ed.document());
        if op == Operation::Draw {
            model.pen_halftones();
        }
        model
    }

    /// The Inspector's counts are the file's (#1043): the same dots, touches
    /// and single lines, though counting makes no fill.
    #[test]
    fn counting_says_what_the_file_says() {
        let engrave = |spacing: f64, mode: EngraveMode, crosshatch: bool, angle: f64| {
            Operation::Engrave(EngraveParams {
                hatch_spacing: spacing,
                hatch_angle: angle,
                crosshatch,
                mode,
                ..EngraveParams::default()
            })
        };
        let mut ops = vec![(Operation::Draw, Some(0.4))];
        for spacing in [0.3, 0.7, 1.1] {
            for angle in [0.0, 30.0, 45.0] {
                for pen in [None, Some(0.4)] {
                    ops.push((engrave(spacing, EngraveMode::Fill, false, angle), pen));
                    ops.push((engrave(spacing, EngraveMode::Fill, true, angle), pen));
                    ops.push((engrave(spacing, EngraveMode::OffsetFill, false, angle), pen));
                    ops.push((engrave(spacing, EngraveMode::LineFill, false, angle), pen));
                }
            }
        }
        let shapes = [
            DotPattern::Circle,
            DotPattern::Square,
            DotPattern::Diamond,
            DotPattern::Line,
        ];
        let mut wrong = Vec::new();
        for pattern in shapes {
            for (smallest, largest) in [(0.0, 1.6), (0.2, 0.9), (0.6, 0.6)] {
                let h = Halftone {
                    pattern,
                    tone: if smallest < largest {
                        Tone::Radial
                    } else {
                        Tone::Even
                    },
                    angle: 0.0,
                    spacing: 2.0,
                    smallest,
                    largest,
                    ..Halftone::default()
                };
                for &(op, pen) in &ops {
                    let model = disc(h.clone(), op);
                    let layer = &model.layers[0];
                    let budget = 1_000_000;
                    for fill in &layer.dot_fills {
                        let (mut l1, mut l2) = (budget, budget);
                        let made = |counting, left: &mut usize| match op {
                            Operation::Engrave(p) => engrave_marks(fill, &p, pen, left, counting),
                            _ => Some(draw(layer, fill, pen.unwrap_or(0.4), left, counting)),
                        };
                        let file = made(false, &mut l1).map(|m| m.1);
                        let said = made(true, &mut l2).map(|m| m.1);
                        let few = |n: &Option<DotNote>| {
                            n.as_ref().map(|n| (n.dots, n.touched, n.single, n.over))
                        };
                        let what = format!("{pattern:?} {smallest}-{largest} {op:?} pen {pen:?}");
                        if few(&file) != few(&said) {
                            wrong.push(format!(
                                "{what}: file {:?} said {:?}",
                                few(&file),
                                few(&said)
                            ));
                        }
                        println!(
                            "lines: {what}: file {} estimate {}",
                            budget - l1,
                            budget - l2
                        );
                    }
                    assert!(!layer.dot_fills.is_empty(), "{op:?}");
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// Not a check: what the Inspector's count and the export take on a
    /// large drawing, named by `LOCUS_MEASURE_LCS`. Run in release.
    #[test]
    #[ignore = "a timing, run by hand"]
    #[allow(clippy::unwrap_used)]
    fn count_timing() {
        use std::time::Instant;
        let Ok(path) = std::env::var("LOCUS_MEASURE_LCS") else {
            return;
        };
        let text = std::fs::read_to_string(path).unwrap();
        let loaded = locus_doc::file::load(&text).unwrap();
        let pen = crate::profile::find("hpgl", &[]).unwrap();
        let engraving = Operation::Engrave(EngraveParams::default());
        for pattern in [DotPattern::Circle, DotPattern::Line] {
            for (op, machine) in [(Operation::Draw, Some(&pen)), (engraving, None)] {
                let mut ed = Editor::new(loaded.clone());
                // The band round the holes.
                let regions = locus_doc::regions::regions(ed.document())
                    .iter()
                    .filter(|r| r.contains(Vec2::new(9.0, 9.0)))
                    .map(|r| r.key.clone())
                    .collect();
                ed.apply(&Command::SetRegionFill {
                    regions,
                    fill: Some(RegionFill {
                        halftone: Some(Box::new(Halftone {
                            pattern,
                            spacing: 7.4,
                            smallest: 1.0,
                            largest: 6.0,
                            ..Halftone::default()
                        })),
                        ..RegionFill::colour([0, 0, 0])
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
                let (mut model, _) = crate::pipeline::collect_searched(ed.document());
                if machine.is_some() {
                    model.pen_halftones();
                }
                let width = machine.and_then(|p| p.plot_pen());
                let layer = &model.layers[0];
                let start = Instant::now();
                let mut dots = 0;
                let mut left = DotBudget::default();
                for fill in &layer.dot_fills {
                    let note = match (op, width) {
                        (Operation::Engrave(p), _) => {
                            super::engrave(fill, &p, width, &mut left.engrave, true).map(|m| m.1)
                        }
                        (_, Some(w)) => Some(draw(layer, fill, w, &mut left.pen, true).1),
                        _ => None,
                    };
                    let note = note.unwrap();
                    dots += note.dots;
                    println!(
                        "over {} touched {} single {}",
                        note.over, note.touched, note.single
                    );
                }
                let counted = start.elapsed();
                let start = Instant::now();
                let p = crate::prepare::prepare_for(ed.document(), false, machine);
                let exported = start.elapsed();
                let lines: usize = p.model.layers.iter().map(|l| l.paths.len()).sum();
                println!(
                    "{pattern:?} {op:?}: {dots} dots, count {counted:?}, export {exported:?}, \
                     {lines} paths"
                );
            }
        }
    }
}

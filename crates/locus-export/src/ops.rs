// SPDX-License-Identifier: AGPL-3.0-or-later

//! Operation transforms (SPEC §8 "Apply operation transforms", §7): kerf
//! compensation on Cut layers, blade offset on drag-knife layers and hatch
//! fill on Engrave layers. Each rewrites an [`ExportLayer`]'s paths; the
//! document is never touched (SPEC §11).
//!
//! Offsets use the Locus-owned engine in `locus-region` (ADR 0010), so arcs
//! come out as arcs.

use crate::gradient_hatch::GradientArea;
use crate::pipeline::{ExportLayer, ExportModel, ExportPath, PathSeg, Reach, Shape};
use core::f64::consts::TAU;
use locus_doc::{Compensation, EngraveMode, EngraveParams, EntityId, Operation, Overlap};
use locus_geom::{Arc, Circle, EXPORT_TOL, Line, Piece, Vec2};
use locus_region::{Area, Edge, Join, Loop, Seg};
use std::collections::BTreeSet;

/// Applies every layer's operation transform.
pub fn apply_operations(model: &mut ExportModel) {
    for layer in &mut model.layers {
        holes(layer);
        match layer.operation {
            Operation::Cut(p) if p.compensation != Compensation::None && p.kerf_width > 0.0 => {
                kerf(layer, p.kerf_width / 2.0, p.compensation);
            }
            Operation::DragKnife(p) if p.blade_offset > 0.0 => blade(layer, p.blade_offset),
            Operation::Engrave(p) if p.hatch_spacing > 0.0 => engrave(layer, &p),
            _ => {}
        }
    }
}

// ── Conversions ─────────────────────────────────────────────────────────

/// A path segment as region pieces in travel order (a Bézier as its biarcs).
fn segs_of(s: &PathSeg) -> Vec<Seg> {
    let one = |shape: &Shape| -> Option<Seg> {
        match *shape {
            Shape::Line(l) => Some(Seg::Line { a: l.a, b: l.b }),
            Shape::Arc(a) => Some(Seg::Arc {
                center: a.center,
                radius: a.radius(),
                start: a.start_angle(),
                sweep: a.sweep(),
            }),
            Shape::Circle(c) => Some(Seg::Arc {
                center: c.center,
                radius: c.radius,
                start: 0.0,
                sweep: TAU,
            }),
            Shape::Cubic(_) => None,
        }
    };
    // A Bézier's clockwise biarc pieces are stored with their ends swapped
    // (arcs are CCW): turn them back so the pieces join in travel order.
    let mut out: Vec<Seg> = match s.shape {
        Shape::Cubic(c) => c
            .to_pieces_oriented(EXPORT_TOL)
            .into_iter()
            .filter_map(|(p, back)| {
                let shape = match p {
                    Piece::Line(l) => Shape::Line(l),
                    Piece::Arc(a) => Shape::Arc(a),
                };
                one(&shape).map(|seg| if back { seg.reversed() } else { seg })
            })
            .collect(),
        _ => one(&s.shape).into_iter().collect(),
    };
    if s.reversed {
        out.reverse();
        for p in &mut out {
            *p = p.reversed();
        }
    }
    out
}

/// A closed path as a loop. Gaps the chaining allowed (up to `EXPORT_TOL`)
/// are bridged with short lines so the loop is exactly closed.
fn loop_of(p: &ExportPath) -> Loop {
    let mut edges: Vec<Edge> = Vec::new();
    for s in &p.segs {
        for seg in segs_of(s) {
            if let Some(last) = edges.last()
                && last.seg.end().distance(seg.start()) > locus_region::SNAP
            {
                edges.push(Edge {
                    seg: Seg::Line {
                        a: last.seg.end(),
                        b: seg.start(),
                    },
                    source: s.entity.get(),
                });
            }
            edges.push(Edge {
                seg,
                source: s.entity.get(),
            });
        }
    }
    if let (Some(first), Some(last)) = (edges.first(), edges.last()) {
        let (a, b) = (last.seg.end(), first.seg.start());
        if a.distance(b) > locus_region::SNAP {
            let source = last.source;
            edges.push(Edge {
                seg: Seg::Line { a, b },
                source,
            });
        }
    }
    Loop { edges }
}

/// A region piece back as an export segment.
fn path_seg(e: &Edge) -> PathSeg {
    let entity = EntityId::new(e.source);
    match e.seg {
        Seg::Line { a, b } => PathSeg {
            entity,
            shape: Shape::Line(Line::new(a, b)),
            reversed: false,
        },
        Seg::Arc {
            center,
            radius,
            sweep,
            ..
        } if sweep.abs() >= TAU - 1e-12 => PathSeg {
            entity,
            shape: Shape::Circle(Circle::new(center, radius)),
            reversed: sweep < 0.0,
        },
        Seg::Arc { center, sweep, .. } => {
            let (s, t) = (e.seg.start(), e.seg.end());
            if sweep >= 0.0 {
                PathSeg {
                    entity,
                    shape: Shape::Arc(Arc::new(center, s, t)),
                    reversed: false,
                }
            } else {
                PathSeg {
                    entity,
                    shape: Shape::Arc(Arc::new(center, t, s)),
                    reversed: true,
                }
            }
        }
    }
}

fn path_of(l: &Loop) -> ExportPath {
    ExportPath {
        segs: l.edges.iter().map(path_seg).collect(),
        closed: true,
        paint: Default::default(),
    }
}

/// A point just inside the path's first segment, for nesting tests: its
/// midpoint (off every other path unless they overlap).
fn probe(l: &Loop) -> Option<Vec2> {
    l.edges.first().map(|e| e.seg.at(0.5))
}

/// How many other closed loops each loop lies inside (0 = outer contour,
/// 1 = hole, 2 = part inside a hole, …).
fn depths(loops: &[Loop]) -> Vec<usize> {
    loops
        .iter()
        .enumerate()
        .map(|(i, l)| {
            probe(l).map_or(0, |q| {
                loops
                    .iter()
                    .enumerate()
                    .filter(|(j, o)| *j != i && o.winding(q) != 0)
                    .count()
            })
        })
        .collect()
}

// ── Kerf (#173) ─────────────────────────────────────────────────────────

/// Kerf compensation (SPEC §7 Cut): each closed path is offset on its own by
/// half the kerf, with round joins (the beam is round). With `Outside`
/// compensation the parts are the material inside outer contours, so outer
/// contours (even nesting depth) grow and holes (odd depth) shrink; `Inside`
/// is the reverse. Open paths are left alone (validation reports them). A
/// hole that closes up entirely disappears.
fn kerf(layer: &mut ExportLayer, half: f64, comp: Compensation) {
    let (closed, open): (Vec<ExportPath>, Vec<ExportPath>) =
        layer.paths.drain(..).partition(|p| p.closed);
    let loops: Vec<Loop> = closed.iter().map(loop_of).collect();
    let depth = depths(&loops);
    let mut out = open;
    for (l, d) in loops.iter().zip(depth) {
        let ccw = if l.area() < 0.0 {
            l.reversed()
        } else {
            l.clone()
        };
        let grow = (d % 2 == 0) == (comp == Compensation::Outside);
        let r = locus_region::offset(
            &Area { loops: vec![ccw] },
            if grow { half } else { -half },
            Join::Round,
        );
        out.extend(r.loops.iter().map(path_of));
    }
    layer.paths = out;
}

/// Kerf or blade offset for a halftone's holes (#1043). Each is a hole, so
/// none needs its depth worked out: `Outside` shrinks them all, `Inside`
/// grows them all.
fn holes(layer: &mut ExportLayer) {
    match layer.operation {
        Operation::Cut(p) if p.compensation != Compensation::None && p.kerf_width > 0.0 => {
            let half = p.kerf_width / 2.0;
            let by = if p.compensation == Compensation::Outside {
                -half
            } else {
                half
            };
            for region in &mut layer.holes {
                *region = region.iter().flat_map(|h| offset_hole(h, by)).collect();
            }
        }
        Operation::DragKnife(p) if p.blade_offset > 0.0 => {
            for h in layer.holes.iter_mut().flatten() {
                *h = blade_path(h, p.blade_offset);
            }
        }
        _ => {}
    }
}

fn offset_hole(hole: &ExportPath, by: f64) -> Vec<ExportPath> {
    if let [
        PathSeg {
            entity,
            shape: Shape::Circle(c),
            reversed,
        },
    ] = hole.segs[..]
    {
        let radius = c.radius + by;
        return (radius > 0.0)
            .then(|| ExportPath {
                segs: vec![PathSeg {
                    entity,
                    shape: Shape::Circle(Circle {
                        center: c.center,
                        radius,
                    }),
                    reversed,
                }],
                closed: true,
                paint: hole.paint.clone(),
            })
            .into_iter()
            .collect();
    }
    let area = Area {
        loops: vec![loop_of(hole)],
    };
    locus_region::offset(&area, by, Join::Round)
        .loops
        .iter()
        .map(path_of)
        .collect()
}

// ── Drag-knife blade offset (#174) ──────────────────────────────────────

/// Turns sharper than this (radians) get a swivel arc; gentler ones are
/// joined straight, as the blade follows them on its own. 10° is a common
/// cutter-driver default.
pub const SWIVEL_MIN: f64 = 10.0 * core::f64::consts::PI / 180.0;

/// Blade-offset compensation (SPEC §7 drag-knife). A drag knife's tip trails
/// the holder by the blade offset `o`, so the holder is driven ahead of the
/// tip along the direction of travel: lines shift by `o` along themselves,
/// arcs ride on a circle of radius √(r² + o²) turned ahead by atan(o/r), and
/// at turns sharper than [`SWIVEL_MIN`] the holder swivels on an arc of
/// radius `o` about the corner, which brings the tip round to the new
/// direction and leaves a sharp corner in the vinyl.
fn blade(layer: &mut ExportLayer, o: f64) {
    for p in &mut layer.paths {
        *p = blade_path(p, o);
    }
}

/// The holder's path for one piece.
fn ahead(seg: &Seg, o: f64) -> Seg {
    match *seg {
        Seg::Line { a, b } => {
            let u = (b - a).normalized(0.0).unwrap_or(Vec2::ZERO) * o;
            Seg::Line { a: a + u, b: b + u }
        }
        Seg::Arc {
            center,
            radius,
            start,
            sweep,
        } => Seg::Arc {
            center,
            radius: radius.hypot(o),
            start: start + (o / radius).atan() * sweep.signum(),
            sweep,
        },
    }
}

fn blade_path(p: &ExportPath, o: f64) -> ExportPath {
    let pieces: Vec<(u64, Seg)> = p
        .segs
        .iter()
        .flat_map(|s| segs_of(s).into_iter().map(move |g| (s.entity.get(), g)))
        .collect();
    let n = pieces.len();
    let mut out: Vec<Edge> = Vec::new();
    for (i, &(source, seg)) in pieces.iter().enumerate() {
        let holder = ahead(&seg, o);
        if i > 0 || p.closed {
            let prev = pieces[(i + n - 1) % n].1;
            let corner = seg.start();
            let (t1, t2) = (prev.tangent(1.0), seg.tangent(0.0));
            let turn = t1.cross(t2).atan2(t1.dot(t2));
            let from = out
                .last()
                .map_or_else(|| ahead(&prev, o).end(), |e| e.seg.end());
            if turn.abs() > SWIVEL_MIN {
                out.push(Edge {
                    seg: Seg::Arc {
                        center: corner,
                        radius: o,
                        start: t1.angle(),
                        sweep: turn,
                    },
                    source,
                });
            } else if from.distance(holder.start()) > locus_region::SNAP {
                out.push(Edge {
                    seg: Seg::Line {
                        a: from,
                        b: holder.start(),
                    },
                    source,
                });
            }
        }
        out.push(Edge {
            seg: holder,
            source,
        });
    }
    ExportPath {
        segs: out.iter().map(path_seg).collect(),
        closed: p.closed,
        paint: Default::default(),
    }
}

// ── Hatch fill (#175) ───────────────────────────────────────────────────

/// Engrave (SPEC §7, #175, #455), by mode: **Fill** hatches the inside,
/// **Line** keeps only the outline, **Line + Fill** both, **Offset fill**
/// fills with concentric rings. Open paths can't be filled and are always
/// kept. The closed paths form one area by the layer's overlap rule
/// ([`engrave_area`]).
///
/// The hatch: parallel lines `spacing` apart at the hatch angle, and again
/// at +90° for a crosshatch, on a global grid (multiples of the spacing from
/// the origin) so neighbouring shapes line up. Alternate lines run in
/// opposite directions; the order stage then minimises travel.
fn engrave(layer: &mut ExportLayer, p: &EngraveParams) {
    // A hidden outline isn't marked, but its inside is engraved (#698, owner
    // 2026-12-14).
    let hidden = std::mem::take(&mut layer.hidden_loops);
    let under = std::mem::take(&mut layer.under_results);
    let loops: Vec<Loop> = layer
        .paths
        .iter()
        .filter(|q| q.closed)
        .chain(&hidden)
        .flat_map(|q| beside_results(q, &under))
        .chain(std::mem::take(&mut layer.result_loops))
        .map(|l| if l.area() >= 0.0 { l } else { l.reversed() })
        .collect();
    if !p.mode.line() {
        // Not marked, but kept for the preview (#531).
        // So are the drawn sides of an outline with a hidden one.
        let sides: BTreeSet<EntityId> = hidden.iter().flat_map(ExportPath::entities).collect();
        let (closed, mut open): (Vec<_>, Vec<_>) = layer.paths.drain(..).partition(|q| q.closed);
        open.retain(|q| !q.entities().iter().all(|e| sides.contains(e)));
        layer.paths = open;
        layer.edges = closed;
    }
    let areas = std::mem::take(&mut layer.gradient_areas);
    // Knocked-out areas (#459) are left out like gradient ones, and hatched
    // with nothing; a gradient's own hatch leaves them out already.
    let masks: Vec<GradientArea> = std::mem::take(&mut layer.knockouts)
        .into_iter()
        .map(|loops| GradientArea {
            loops,
            hatch: Vec::new(),
        })
        .collect();
    // A region with a gradient hatch takes it instead of the layer's own
    // fill (#436), also when its outline is hidden (#698) and leaves no loop
    // here. Line mode fills nothing.
    if p.mode != EngraveMode::Line {
        layer
            .paths
            .extend(areas.iter().flat_map(|a| a.hatch.iter().cloned()));
    }
    if loops.is_empty() {
        return;
    }
    let own = layer.paths.len();
    let shape = Fillable {
        area: Area { loops },
        overlap: p.overlap,
    };
    match p.mode {
        EngraveMode::Line => {}
        EngraveMode::Fill | EngraveMode::LineFill => {
            let a = p.hatch_angle.to_radians();
            let mut lines = scan(&shape, p.hatch_spacing, a);
            if p.crosshatch {
                lines.extend(scan(
                    &shape,
                    p.hatch_spacing,
                    a + core::f64::consts::FRAC_PI_2,
                ));
            }
            layer.paths.extend(outside(outside(lines, &areas), &masks));
        }
        EngraveMode::OffsetFill => {
            let mut area = shape.area();
            for a in areas.iter().chain(&masks) {
                let mut loops = a.loops.iter();
                let one = |l: &Loop| Area {
                    loops: vec![if l.area() >= 0.0 {
                        l.clone()
                    } else {
                        l.reversed()
                    }],
                };
                let Some(mut cut) = loops.next().map(one) else {
                    continue;
                };
                for hole in loops {
                    cut = locus_region::boolean(&cut, &one(hole), locus_region::BoolOp::Subtract);
                }
                area = locus_region::boolean(&area, &cut, locus_region::BoolOp::Subtract);
            }
            layer.paths.extend(rings(&area, p.hatch_spacing));
        }
    }
    if p.mode != EngraveMode::Line {
        engraved_inside(layer, own, &hidden, &shape);
        layer.edges.extend(hidden);
    }
}

/// Which hidden outlines (#698) the fill, `layer.paths` from `own` on, shows:
/// those a line starts on, and those inside a filled one.
fn engraved_inside(layer: &mut ExportLayer, own: usize, hidden: &[ExportPath], shape: &Fillable) {
    let marked: BTreeSet<EntityId> = layer.paths[own..]
        .iter()
        .flat_map(|q| &q.segs)
        .map(|s| s.entity)
        .collect();
    if marked.is_empty() {
        return;
    }
    let seen: BTreeSet<EntityId> = hidden
        .iter()
        .filter(|h| {
            h.entities().iter().any(|e| marked.contains(e))
                || probe(&loop_of(h)).is_some_and(|q| {
                    let around = |l: &&Loop| l.winding(q) != 0;
                    let mine = |l: &&Loop| l.edges.iter().any(|e| e.seg.distance(q) <= EXPORT_TOL);
                    shape
                        .area
                        .loops
                        .iter()
                        .filter(|l| !mine(l))
                        .any(|l| around(&l))
                })
        })
        .flat_map(ExportPath::entities)
        .collect();
    for u in &mut layer.unstroked {
        if u.entities.iter().any(|e| seen.contains(e)) {
            u.reach = Reach::Lines;
        }
    }
}

/// What a closed outline adds to the engraving: all of it, or, for a shape a
/// joined shape holds or crosses (#870), only what lies outside that.
fn beside_results(q: &ExportPath, under: &[(BTreeSet<EntityId>, Area)]) -> Vec<Loop> {
    let entities = q.entities();
    let mut bases = under
        .iter()
        .filter(|(of, _)| entities.iter().all(|e| of.contains(e)))
        .peekable();
    if bases.peek().is_none() {
        return vec![loop_of(q)];
    }
    let l = loop_of(q);
    let l = if l.area() >= 0.0 { l } else { l.reversed() };
    bases
        .fold(Area { loops: vec![l] }, |left, (_, base)| {
            locus_region::boolean(&left, base, locus_region::BoolOp::Subtract)
        })
        .loops
}

/// An Engrave layer's closed outlines (each counter-clockwise) and its
/// overlap rule (#455). **Even-odd**: a point is engraved when an odd number
/// of outlines hold it, so holes stay empty, islands in holes are engraved
/// again and two crossing shapes leave their overlap empty (LightBurn's
/// default). **Union**: a point inside any outline is engraved.
pub(crate) struct Fillable {
    pub(crate) area: Area,
    pub(crate) overlap: Overlap,
}

impl Fillable {
    fn contains(&self, q: Vec2) -> bool {
        let n = self.area.loops.iter().filter(|l| l.winding(q) != 0).count();
        match self.overlap {
            Overlap::EvenOdd => n % 2 == 1,
            Overlap::Union => n > 0,
        }
    }

    /// The engraved area as one region set, for offset fill: the outlines
    /// exclusive-or'd (even-odd) or unioned.
    fn area(&self) -> Area {
        let one = |l: &Loop| Area {
            loops: vec![l.clone()],
        };
        match self.overlap {
            Overlap::Union => {
                locus_region::union_all(&self.area.loops.iter().map(one).collect::<Vec<_>>())
            }
            Overlap::EvenOdd => self.area.loops.iter().fold(Area::default(), |acc, l| {
                let b = one(l);
                let left = locus_region::boolean(&acc, &b, locus_region::BoolOp::Subtract);
                let right = locus_region::boolean(&b, &acc, locus_region::BoolOp::Subtract);
                locus_region::union_all(&[left, right])
            }),
        }
    }
}

/// Most offset-fill rings in one fill (untrusted input, CLAUDE.md): over
/// it, no rings are made.
pub const MAX_RINGS: usize = 2_000;

/// Offset fill (#455): the area's boundary moved inward by `spacing`, then
/// `2·spacing`, … until nothing is left, each ring a closed path.
pub(crate) fn rings(area: &Area, spacing: f64) -> Vec<ExportPath> {
    let mut out = Vec::new();
    for k in 1..=MAX_RINGS {
        #[allow(clippy::cast_precision_loss)]
        let inner = locus_region::offset(area, -spacing * k as f64, Join::Round);
        if inner.is_empty() {
            return out;
        }
        out.extend(inner.loops.iter().map(path_of));
        if out.len() > MAX_HATCH_LINES {
            break;
        }
    }
    // Too many rings for this spacing: none, like the hatch's limit.
    Vec::new()
}

/// Most hatch lines in one fill, so a tiny spacing on a large part can't
/// exhaust memory (untrusted input, CLAUDE.md). Over it, no hatch is made.
pub const MAX_HATCH_LINES: usize = 200_000;

/// Where segment `l` crosses region piece `s`.
pub(crate) fn crossings(l: &Line, s: &Seg) -> Vec<Vec2> {
    match *s {
        Seg::Line { a, b } => l.intersect_line(&Line::new(a, b)).into_iter().collect(),
        Seg::Arc {
            center,
            radius,
            sweep,
            ..
        } if sweep.abs() >= TAU - 1e-12 => l.intersect_circle(&Circle::new(center, radius)),
        Seg::Arc { center, sweep, .. } => {
            let (p, q) = (s.start(), s.end());
            let arc = if sweep >= 0.0 {
                Arc::new(center, p, q)
            } else {
                Arc::new(center, q, p)
            };
            l.intersect_arc(&arc)
        }
    }
}

/// Hatch lines `spacing` apart at `angle` (radians) inside `area`, even-odd,
/// on the document's grid (gradient hatch, #436).
pub(crate) fn scan_even_odd(area: Area, spacing: f64, angle: f64) -> Vec<ExportPath> {
    let shape = Fillable {
        area,
        overlap: Overlap::EvenOdd,
    };
    scan(&shape, spacing, angle)
}

/// The parts of hatch lines `paths` outside every gradient area (#436).
fn outside(paths: Vec<ExportPath>, areas: &[GradientArea]) -> Vec<ExportPath> {
    if areas.is_empty() {
        return paths;
    }
    let inside = |q: Vec2| {
        areas
            .iter()
            .any(|a| a.loops.iter().filter(|l| l.winding(q) != 0).count() % 2 == 1)
    };
    let mut out = Vec::new();
    for p in paths {
        let Some(Shape::Line(l)) = p.segs.first().map(|s| s.shape) else {
            out.push(p);
            continue;
        };
        let len = l.a.distance(l.b);
        let mut cuts: Vec<f64> = areas
            .iter()
            .flat_map(|a| &a.loops)
            .flat_map(|lp| &lp.edges)
            .flat_map(|e| crossings(&l, &e.seg))
            .map(|q| q.distance(l.a) / len)
            .chain([0.0, 1.0])
            .collect();
        cuts.sort_by(f64::total_cmp);
        let mut kept: Vec<(f64, f64)> = Vec::new();
        for w in cuts.windows(2) {
            let (t0, t1) = (w[0], w[1]);
            if (t1 - t0) * len <= EXPORT_TOL || inside(l.a.lerp(l.b, (t0 + t1) / 2.0)) {
                continue;
            }
            match kept.last_mut() {
                Some(last) if (last.1 - t0).abs() * len <= EXPORT_TOL => last.1 = t1,
                _ => kept.push((t0, t1)),
            }
        }
        if p.segs[0].reversed {
            kept.reverse();
        }
        for (t0, t1) in kept {
            let mut piece = p.clone();
            piece.segs[0].shape = Shape::Line(Line::new(l.a.lerp(l.b, t0), l.a.lerp(l.b, t1)));
            out.push(piece);
        }
    }
    out
}

pub(crate) fn scan(shape: &Fillable, spacing: f64, angle: f64) -> Vec<ExportPath> {
    let area = &shape.area;
    let dir = Vec2::from_angle(angle);
    let nrm = dir.perp();
    let Some(bb) = area
        .loops
        .iter()
        .filter_map(Loop::bbox)
        .reduce(locus_geom::Aabb::union)
    else {
        return Vec::new();
    };
    let corners = [
        bb.min,
        Vec2::new(bb.max.x, bb.min.y),
        bb.max,
        Vec2::new(bb.min.x, bb.max.y),
    ];
    let span = |v: Vec2| {
        corners
            .iter()
            .map(|c| c.dot(v))
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), x| {
                (lo.min(x), hi.max(x))
            })
    };
    let ((lo, hi), (dlo, dhi)) = (span(nrm), span(dir));
    let first = (lo / spacing).ceil();
    let count = ((hi / spacing).floor() - first + 1.0).max(0.0);
    if !count.is_finite() || count > MAX_HATCH_LINES as f64 {
        return Vec::new();
    }
    let edges: Vec<&Edge> = area.edges().collect();
    let mut out = Vec::new();
    for k in 0..count as usize {
        let c = (first + k as f64) * spacing;
        let base = nrm * c;
        let l = Line::new(base + dir * (dlo - 1.0), base + dir * (dhi + 1.0));
        let mut hits: Vec<(f64, u64)> = edges
            .iter()
            .flat_map(|e| {
                crossings(&l, &e.seg)
                    .into_iter()
                    .map(|q| (q.dot(dir), e.source))
            })
            .collect();
        hits.sort_by(|x, y| x.0.total_cmp(&y.0));
        hits.dedup_by(|y, x| (y.0 - x.0).abs() <= 1e-9);
        // Inside spans along the row, touching ones merged.
        let mut spans: Vec<(f64, f64, u64)> = Vec::new();
        for w in hits.windows(2) {
            let (t0, t1) = (w[0].0, w[1].0);
            let mid = base + dir * ((t0 + t1) / 2.0);
            // Spans along an outline edge are already drawn by the outline.
            let on_edge = edges
                .iter()
                .any(|e| e.seg.distance(mid) <= EXPORT_TOL / 2.0);
            if t1 - t0 <= EXPORT_TOL || on_edge || !shape.contains(mid) {
                continue;
            }
            match spans.last_mut() {
                Some(last) if (last.1 - t0).abs() <= 1e-9 => last.1 = t1,
                _ => spans.push((t0, t1, w[0].1)),
            }
        }
        let mut row: Vec<PathSeg> = spans
            .into_iter()
            .map(|(t0, t1, src)| PathSeg {
                entity: EntityId::new(src),
                shape: Shape::Line(Line::new(base + dir * t0, base + dir * t1)),
                reversed: false,
            })
            .collect();
        if k % 2 == 1 {
            row.reverse();
            for s in &mut row {
                s.reversed = true;
            }
        }
        out.extend(row.into_iter().map(|s| ExportPath {
            segs: vec![s],
            closed: false,
            paint: Default::default(),
        }));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::chain;
    use locus_doc::{CutParams, LayerId};

    fn v(x: f64, y: f64) -> Vec2 {
        Vec2::new(x, y)
    }

    /// Regression (#222, the "stray arc"): a Bézier's clockwise biarc
    /// pieces are stored with their ends swapped, so taking them as they
    /// come reversed them, and the loop "bridged" the gap with a line.
    #[test]
    fn bezier_pieces_follow_the_curve() {
        // An S: one bend each way, so it has clockwise and CCW pieces.
        let s = PathSeg {
            entity: locus_doc::EntityId::new(1),
            shape: Shape::Cubic(locus_geom::Cubic::new(
                v(0.0, 0.0),
                v(10.0, 10.0),
                v(10.0, -10.0),
                v(20.0, 0.0),
            )),
            reversed: false,
        };
        for reversed in [false, true] {
            let segs = segs_of(&PathSeg { reversed, ..s });
            assert!(segs.len() > 1);
            let (start, end) = if reversed {
                (v(20.0, 0.0), v(0.0, 0.0))
            } else {
                (v(0.0, 0.0), v(20.0, 0.0))
            };
            assert!(segs[0].start().distance(start) < 1e-9);
            assert!(segs.last().unwrap().end().distance(end) < 1e-9);
            for w in segs.windows(2) {
                assert!(
                    w[0].end().distance(w[1].start()) < 1e-9,
                    "pieces must join in travel order: {w:?}"
                );
            }
            // Every piece stays close to the curve (no long way round).
            let total: f64 = segs.iter().map(Seg::length).sum();
            assert!(total < 30.0, "length {total}");
        }
    }

    pub(super) fn layer(op: Operation, shapes: Vec<Shape>) -> ExportLayer {
        let segs = shapes
            .into_iter()
            .enumerate()
            .map(|(i, shape)| PathSeg {
                entity: EntityId::new(100 + i as u64),
                shape,
                reversed: false,
            })
            .collect();
        let mut l = ExportLayer::new(LayerId::new(1), "L".to_owned(), [0, 0, 0], op);
        l.paths = chain(segs);
        l
    }

    pub(super) fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<Shape> {
        let p = [v(x0, y0), v(x1, y0), v(x1, y1), v(x0, y1)];
        (0..4)
            .map(|i| Shape::Line(Line::new(p[i], p[(i + 1) % 4])))
            .collect()
    }

    fn cut(kerf: f64, comp: Compensation) -> Operation {
        Operation::Cut(CutParams {
            kerf_width: kerf,
            compensation: comp,
            passes: 1,
        })
    }

    fn area(l: &ExportLayer) -> f64 {
        l.paths.iter().map(|p| loop_of(p).area().abs()).sum()
    }

    #[test]
    fn outside_kerf_grows_parts_and_shrinks_holes() {
        // A 40×20 plate with a 10×10 hole and a circle part inside the hole.
        let mut shapes = rect(0.0, 0.0, 40.0, 20.0);
        shapes.extend(rect(5.0, 5.0, 15.0, 15.0));
        shapes.push(Shape::Circle(Circle::new(v(30.0, 10.0), 4.0)));
        let mut l = layer(cut(0.2, Compensation::Outside), shapes);
        let mut m = ExportModel {
            layers: vec![l.clone()],
            ..Default::default()
        };
        apply_operations(&mut m);
        l = m.layers.remove(0);
        assert_eq!(l.paths.len(), 3);
        let bbs: Vec<_> = l.paths.iter().map(|p| p.bbox().unwrap()).collect();
        // Plate grows by 0.1 all round (round corners).
        assert!(
            bbs.iter()
                .any(|b| (b.min.x + 0.1).abs() < 1e-9 && (b.max.x - 40.1).abs() < 1e-9)
        );
        // The hole shrinks by 0.1 with sharp corners.
        assert!(
            bbs.iter()
                .any(|b| (b.min.x - 5.1).abs() < 1e-9 && (b.max.x - 14.9).abs() < 1e-9)
        );
        // The circle is a hole in the plate (depth 1): it shrinks.
        let c = l
            .paths
            .iter()
            .find_map(|p| match p.segs[0].shape {
                Shape::Circle(c) => Some(c),
                _ => None,
            })
            .unwrap();
        assert!((c.radius - 3.9).abs() < 1e-9);
        // Arcs stay arcs: the plate's corners are four true arcs.
        assert!(
            l.paths
                .iter()
                .flat_map(|p| &p.segs)
                .filter(|s| matches!(s.shape, Shape::Arc(_)))
                .count()
                == 4
        );
    }

    #[test]
    fn inside_kerf_is_the_reverse_and_none_is_untouched() {
        let shapes = rect(0.0, 0.0, 10.0, 10.0);
        let mut m = ExportModel {
            layers: vec![layer(cut(0.4, Compensation::Inside), shapes.clone())],
            ..Default::default()
        };
        apply_operations(&mut m);
        assert!((area(&m.layers[0]) - 9.6 * 9.6).abs() < 1e-9);
        let before = layer(cut(0.4, Compensation::None), shapes);
        let mut m = ExportModel {
            layers: vec![before.clone()],
            ..Default::default()
        };
        apply_operations(&mut m);
        assert_eq!(m.layers[0], before);
    }

    #[test]
    fn nested_part_in_a_hole_grows() {
        // Plate, hole, and a part inside the hole (depth 2): the part grows.
        let mut shapes = rect(0.0, 0.0, 50.0, 50.0);
        shapes.extend(rect(10.0, 10.0, 40.0, 40.0));
        shapes.extend(rect(20.0, 20.0, 30.0, 30.0));
        let mut m = ExportModel {
            layers: vec![layer(cut(0.2, Compensation::Outside), shapes)],
            ..Default::default()
        };
        apply_operations(&mut m);
        let inner = m.layers[0]
            .paths
            .iter()
            .map(|p| p.bbox().unwrap())
            .find(|b| b.min.x > 15.0)
            .unwrap();
        assert!((inner.min.x - 19.9).abs() < 1e-9 && (inner.max.x - 30.1).abs() < 1e-9);
    }

    fn knife(o: f64) -> Operation {
        Operation::DragKnife(locus_doc::DragKnifeParams { blade_offset: o })
    }

    #[test]
    fn blade_offset_swivels_at_sharp_corners() {
        // A 10×10 square cut CCW: four 90° turns, each gets a swivel arc of
        // radius 0.25 about the corner; the sides shift 0.25 ahead.
        let mut m = ExportModel {
            layers: vec![layer(knife(0.25), rect(0.0, 0.0, 10.0, 10.0))],
            ..Default::default()
        };
        apply_operations(&mut m);
        let p = &m.layers[0].paths[0];
        assert!(p.closed);
        let arcs: Vec<Arc> = p
            .segs
            .iter()
            .filter_map(|s| match s.shape {
                Shape::Arc(a) => Some(a),
                _ => None,
            })
            .collect();
        assert_eq!(arcs.len(), 4);
        assert!(arcs.iter().all(|a| (a.radius() - 0.25).abs() < 1e-12));
        assert!(arcs.iter().any(|a| a.center.approx_eq(v(10.0, 0.0), 1e-12)));
        // Each side is the original shifted ahead by the offset.
        assert!(p.segs.iter().any(|s| matches!(s.shape, Shape::Line(l)
            if l.a.approx_eq(v(0.25, 0.0), 1e-12) && l.b.approx_eq(v(10.25, 0.0), 1e-12))));
        // The path is continuous.
        for w in p.segs.windows(2) {
            assert!(w[0].end().distance(w[1].start()) < 1e-9);
        }
    }

    #[test]
    fn blade_offset_on_arcs_and_gentle_turns() {
        // A circle: one bigger concentric circle, no swivel.
        let mut m = ExportModel {
            layers: vec![layer(
                knife(0.3),
                vec![Shape::Circle(Circle::new(v(0.0, 0.0), 4.0))],
            )],
            ..Default::default()
        };
        apply_operations(&mut m);
        let Shape::Circle(c) = m.layers[0].paths[0].segs[0].shape else {
            panic!()
        };
        assert!((c.radius - 4.0f64.hypot(0.3)).abs() < 1e-12);
        // A 5° bend in an open polyline: joined straight, no swivel arc.
        let a = v(0.0, 0.0);
        let b = v(10.0, 0.0);
        let c2 = b + Vec2::from_angle(5f64.to_radians()) * 10.0;
        let mut m = ExportModel {
            layers: vec![layer(
                knife(0.3),
                vec![Shape::Line(Line::new(a, b)), Shape::Line(Line::new(b, c2))],
            )],
            ..Default::default()
        };
        apply_operations(&mut m);
        let p = &m.layers[0].paths[0];
        assert!(!p.closed);
        assert!(p.segs.iter().all(|s| matches!(s.shape, Shape::Line(_))));
        assert_eq!(p.segs.len(), 3);
    }

    fn engrave(spacing: f64, angle: f64, cross: bool) -> Operation {
        Operation::Engrave(locus_doc::EngraveParams {
            hatch_spacing: spacing,
            hatch_angle: angle,
            crosshatch: cross,
            mode: EngraveMode::LineFill,
            overlap: Overlap::EvenOdd,
        })
    }

    fn hatches(l: &ExportLayer) -> Vec<Line> {
        l.paths
            .iter()
            .filter(|p| !p.closed)
            .filter_map(|p| match p.segs[0].shape {
                Shape::Line(l) => Some(l),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn hatch_fills_and_respects_holes() {
        // 10×10 square with a 3.5×3.5 hole in the middle, spacing 1.
        let mut shapes = rect(0.0, 0.0, 10.0, 10.0);
        shapes.extend(rect(3.25, 3.25, 6.75, 6.75));
        let mut m = ExportModel {
            layers: vec![layer(engrave(1.0, 0.0, false), shapes)],
            ..Default::default()
        };
        apply_operations(&mut m);
        let hs = hatches(&m.layers[0]);
        // Lines at y = 1..9 (y = 0 and 10 lie on the boundary); the rows
        // through the hole (y = 4, 5, 6) are split in two.
        assert_eq!(hs.len(), 9 + 3);
        let total: f64 = hs.iter().map(Line::length).sum();
        assert!((total - (9.0 * 10.0 - 3.0 * 3.5)).abs() < 1e-9);
        // Nothing inside the hole.
        assert!(hs.iter().all(|l| {
            let m = l.eval(0.5);
            !(m.x > 3.25 && m.x < 6.75 && m.y > 3.25 && m.y < 6.75)
        }));
        // Alternate rows run opposite ways.
        let dirs: Vec<bool> = m.layers[0]
            .paths
            .iter()
            .filter(|p| !p.closed)
            .map(|p| p.start().x < p.end().x)
            .collect();
        assert!(dirs.windows(2).any(|w| w[0] != w[1]));
        // Outlines are kept.
        assert_eq!(m.layers[0].paths.iter().filter(|p| p.closed).count(), 2);
    }

    #[test]
    fn crosshatch_at_an_angle_and_round_shapes() {
        let shapes = vec![Shape::Circle(Circle::new(v(0.0, 0.0), 5.0))];
        let mut m = ExportModel {
            layers: vec![layer(engrave(0.5, 30.0, true), shapes)],
            ..Default::default()
        };
        apply_operations(&mut m);
        let hs = hatches(&m.layers[0]);
        // Every end lies on the circle; both directions are present.
        assert!(
            hs.iter()
                .all(|l| (l.a.length() - 5.0).abs() < 1e-9 && (l.b.length() - 5.0).abs() < 1e-9)
        );
        let dir = |l: &Line| (l.b - l.a).angle().rem_euclid(core::f64::consts::PI);
        let a30 = 30f64.to_radians();
        assert!(hs.iter().any(|l| (dir(l) - a30).abs() < 1e-9));
        assert!(
            hs.iter()
                .any(|l| (dir(l) - a30 - core::f64::consts::FRAC_PI_2).abs() < 1e-9)
        );
        // Total hatch length ≈ disc area / spacing, for each of the passes.
        let total: f64 = hs.iter().map(Line::length).sum();
        let want = 2.0 * core::f64::consts::PI * 25.0 / 0.5;
        assert!((total - want).abs() / want < 0.02, "{total} vs {want}");
    }

    #[test]
    fn a_row_along_an_edge_is_one_line() {
        // The hole's top and bottom edges lie on hatch rows y = 3 and 7.
        let mut shapes = rect(0.0, 0.0, 10.0, 10.0);
        shapes.extend(rect(3.0, 3.0, 7.0, 7.5));
        let mut m = ExportModel {
            layers: vec![layer(engrave(1.0, 0.0, false), shapes)],
            ..Default::default()
        };
        apply_operations(&mut m);
        let at = |y: f64| {
            hatches(&m.layers[0])
                .iter()
                .filter(|l| (l.a.y - y).abs() < 1e-9)
                .count()
        };
        assert!(at(3.0) <= 2);
        assert_eq!(at(2.0), 1);
    }

    #[test]
    fn absurd_hatch_density_is_refused() {
        let mut m = ExportModel {
            layers: vec![layer(
                engrave(1e-6, 0.0, false),
                rect(0.0, 0.0, 1000.0, 1000.0),
            )],
            ..Default::default()
        };
        apply_operations(&mut m);
        assert!(hatches(&m.layers[0]).is_empty());
    }

    #[test]
    fn a_hole_narrower_than_the_kerf_disappears_and_open_paths_stay() {
        let mut shapes = rect(0.0, 0.0, 20.0, 20.0);
        shapes.extend(rect(5.0, 5.0, 5.15, 15.0));
        shapes.push(Shape::Line(Line::new(v(30.0, 0.0), v(40.0, 0.0))));
        let mut m = ExportModel {
            layers: vec![layer(cut(0.2, Compensation::Outside), shapes)],
            ..Default::default()
        };
        apply_operations(&mut m);
        let l = &m.layers[0];
        assert_eq!(l.paths.iter().filter(|p| p.closed).count(), 1);
        assert_eq!(l.paths.iter().filter(|p| !p.closed).count(), 1);
    }
}

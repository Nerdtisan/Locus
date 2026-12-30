// SPDX-License-Identifier: AGPL-3.0-or-later
//! **Leave out covered lines** (#877): the parts of Draw lines that solid
//! fills above them ([`ExportModel::bands`], #875) hide (SPEC §8).
//!
//! One test for everything: the check's count, the trimmed file and Machine
//! preview all come from [`work_out`], by one of two rules ([`Rule`]). What a
//! machine draws stops at the covering shape's edge. A picture keeps a
//! stretch unless its whole width is inside, and keeps the line where that
//! can't be told (a brush, a width profile, an outline beside its path).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::f64::consts::{SQRT_2, TAU};

use locus_doc::{EntityId, LayerId};
use locus_geom::{Aabb, Arc, Cubic, EXPORT_TOL, Line, Piece, Vec2};
use locus_region::{Area, Edge, Loop, Seg, union_all};
use locus_stroke::{Align, Cap, Join};
use std::sync::Arc as Shared;

use crate::pieces::Pieces;
use crate::pipeline::{ExportFill, ExportLayer, ExportModel, ExportPath, PathSeg, Shape};

/// Slack on "the whole width is inside", mm.
const EPS: f64 = 1e-6;

/// The most a picture's cut end may leave unpainted outside the cover, mm:
/// under a pixel at 300 dpi.
const NO_VISIBLE_GAP: f64 = 0.05;

/// Length of the piece that carries a square cap, mm, when the path's other
/// end shows and must keep its own cap. Long enough that rounding in the file
/// can't turn it, and the wide cap with it.
const STUB: f64 = 0.1;

/// Which lines **Leave out covered lines** takes out of a file (SPEC §8).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LeaveOut {
    /// The box is unticked.
    #[default]
    Nothing,
    /// A vector picture: what can go without the picture changing. A cut
    /// end stops at the cover's edge, or as little under it as a square
    /// cap needs.
    Hidden,
    /// A picture in pixels: only what is hidden with its whole width.
    HiddenInPixels,
    /// What a machine draws: everything inside the covering shape.
    AtTheEdge,
}

/// The box as ticked or not. A ticked box is a picture's rule, which an
/// export with a machine profile turns into the machine's.
impl From<bool> for LeaveOut {
    fn from(ticked: bool) -> Self {
        if ticked { Self::Hidden } else { Self::Nothing }
    }
}

/// Which lines the box takes out of a file in `format` (SPEC §8): in a
/// picture with no machine, only what can go without the picture changing; in
/// everything a machine draws, all that is inside the covering shape. One
/// rule for the Export window, `locus-cli` and MCP (#931).
#[must_use]
pub fn leave_out_for(
    format: &str,
    profile: Option<&crate::MachineProfile>,
    ticked: bool,
) -> LeaveOut {
    let picture = !profile.is_some_and(|p| p.is_machine());
    match format {
        _ if !ticked => LeaveOut::Nothing,
        "svg" | "pdf" if picture => LeaveOut::Hidden,
        "png" if picture => LeaveOut::HiddenInPixels,
        _ => LeaveOut::AtTheEdge,
    }
}

/// How a hidden stretch is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rule {
    /// The whole width of the ink is inside. `square` moves each cut end
    /// back towards the edge and finishes it with a square cap.
    Picture { square: bool },
    /// The line itself is inside, whatever its width. `outlines` when the
    /// writer fills the outline of a shaped or aligned stroke: trimming its
    /// path would change the shape drawn outside the cover, so it stays.
    Machine { outlines: bool },
}

/// The lines with something left out, each by its entity and segment, and how
/// long that is, mm.
type Lost = BTreeMap<(EntityId, usize), f64>;

/// What replaces one path.
pub(crate) struct Change {
    layer: usize,
    path: usize,
    paths: Vec<ExportPath>,
    lost: Lost,
}

/// What is hidden under one rule.
#[derive(Default)]
pub(crate) struct Hidden {
    changes: Vec<Change>,
    /// Each layer that has a cover above it, with that cover.
    under: BTreeMap<LayerId, Shared<Area>>,
}

impl Hidden {
    /// How many lines have a hidden part.
    pub(crate) fn count(&self) -> usize {
        self.changes.iter().map(|c| c.lost.len()).sum()
    }

    /// [`Hidden::count`] with the lines that only `drawn`, the same model
    /// after a plotter filled its wide strokes, finds something to cut in.
    pub(crate) fn count_with(&self, model: &ExportModel, drawn: &Hidden) -> usize {
        let entities = |h: &Hidden| -> BTreeSet<(usize, EntityId)> {
            h.changes
                .iter()
                .flat_map(|c| c.lost.keys().map(|k| (c.layer, k.0)))
                .collect()
        };
        debug_assert!(drawn.changes.iter().all(|c| c.layer < model.layers.len()));
        self.count() + entities(drawn).difference(&entities(self)).count()
    }

    /// How many of these lines would still be in a file that left out only
    /// what `picture` does.
    pub(crate) fn left_by(&self, picture: &Hidden) -> usize {
        let taken: BTreeMap<_, f64> = picture
            .changes
            .iter()
            .flat_map(|c| c.lost.iter().map(|(k, v)| ((c.layer, c.path, *k), *v)))
            .collect();
        self.changes
            .iter()
            .flat_map(|c| c.lost.iter().map(|(k, v)| ((c.layer, c.path, *k), *v)))
            .filter(|(k, v)| taken.get(k).is_none_or(|t| v - t > 2.0 * EXPORT_TOL))
            .count()
    }

    /// Trim the hidden parts out of `model`, leaving everything else as it
    /// was. Returns the covers.
    pub(crate) fn apply(self, model: &mut ExportModel) -> BTreeMap<LayerId, Shared<Area>> {
        // From the back, so the earlier indices still hold.
        for c in self.changes.into_iter().rev() {
            model.layers[c.layer].paths.splice(c.path..=c.path, c.paths);
        }
        self.under
    }
}

/// How many lines have a hidden part, which "Leave out covered lines" would
/// trim or remove: by the machine's rule, for every format.
#[must_use]
pub fn covered_lines(model: &ExportModel) -> usize {
    work_out(model, Rule::Machine { outlines: false }).count()
}

/// Every path with something hidden, in layer and path order.
pub(crate) fn work_out(model: &ExportModel, rule: Rule) -> Hidden {
    let bands = model.bands();
    if bands.len() < 2 {
        return Hidden::default();
    }
    let index: BTreeMap<_, _> = model
        .layers
        .iter()
        .enumerate()
        .map(|(i, l)| (l.id, i))
        .collect();
    let blended: BTreeSet<_> = model
        .layers
        .iter()
        .filter(|l| l.blended())
        .map(|l| l.id)
        .collect();
    let mut out = Vec::new();
    let mut under = BTreeMap::new();
    for (b, band) in bands.iter().enumerate() {
        // A machine's lines are always written in full.
        let layers: Vec<&&ExportLayer> = band
            .layers
            .iter()
            .filter(|l| !l.machine && l.uses_object_style() && !l.paths.is_empty())
            .collect();
        if layers.is_empty() {
            continue;
        }
        let above: Vec<Area> = bands[b + 1..]
            .iter()
            .flat_map(|b| &b.fills)
            .filter(|f| solid(f) && !blended.contains(&f.layer))
            .map(|f| area(f, &model.pieces))
            .collect();
        if above.is_empty() {
            continue;
        }
        let cover = Covering::new(union_meeting(above));
        for &l in &layers {
            let layer = index[&l.id];
            for (path, p) in l.paths.iter().enumerate() {
                if let Some((paths, lost)) = trim(l, p, &cover, rule, &model.pieces) {
                    out.push(Change {
                        layer,
                        path,
                        paths,
                        lost,
                    });
                }
            }
        }
        let area = Shared::new(cover.area);
        under.extend(layers.iter().map(|l| (l.id, area.clone())));
    }
    out.sort_by_key(|c| (c.layer, c.path));
    Hidden {
        changes: out,
        under,
    }
}

/// The union of `areas`, running the boolean only on those whose boxes meet:
/// one that stands alone, as most of a trace's do, is its own union.
fn union_meeting(areas: Vec<Area>) -> Area {
    let boxes: Vec<Option<Aabb>> = areas
        .iter()
        .map(|a| a.loops.iter().filter_map(Loop::bbox).reduce(Aabb::union))
        .collect();
    let mut order: Vec<(usize, Aabb)> = boxes
        .iter()
        .enumerate()
        .filter_map(|(i, b)| Some((i, (*b)?)))
        .collect();
    order.sort_by(|a, b| a.1.min.x.total_cmp(&b.1.min.x).then(a.0.cmp(&b.0)));
    // Group by meeting boxes, sweeping left to right.
    let mut group: Vec<usize> = (0..areas.len()).collect();
    fn root(group: &mut [usize], mut i: usize) -> usize {
        while group[i] != i {
            group[i] = group[group[i]];
            i = group[i];
        }
        i
    }
    let mut live: Vec<(usize, Aabb)> = Vec::new();
    for (i, b) in order {
        live.retain(|(_, a)| a.max.x >= b.min.x);
        for (j, a) in &live {
            if meet(a, &b) {
                let (x, y) = (root(&mut group, i), root(&mut group, *j));
                group[x] = y;
            }
        }
        live.push((i, b));
    }
    let mut sets: BTreeMap<usize, Vec<Area>> = BTreeMap::new();
    for (i, a) in areas.into_iter().enumerate() {
        sets.entry(root(&mut group, i)).or_default().push(a);
    }
    let loops = sets
        .into_values()
        .flat_map(|set| match <[Area; 1]>::try_from(set) {
            Ok([one]) => one.loops,
            Err(set) => union_all(&set).loops,
        })
        // [`Covering`] keeps one box for each loop.
        .filter(|l: &Loop| !l.edges.is_empty())
        .collect();
    Area { loops }
}

/// Does nothing show through this fill?
fn solid(f: &ExportFill) -> bool {
    f.opacity >= 1.0
        // What is below shows through a halftone's gaps (#1043).
        && f.halftone.is_none()
        && f.gradient
            .as_ref()
            .is_none_or(|(g, _)| g.stops.iter().all(|s| s.opacity >= 1.0))
}

/// A fill as an area: its first loop counter-clockwise, its holes clockwise.
fn area(f: &ExportFill, made: &Pieces) -> Area {
    let loops = f
        .paths
        .iter()
        .enumerate()
        .map(|(i, path)| {
            let mut edges = Vec::new();
            for s in &path.segs {
                let mut segs: Vec<Seg> = oriented(&s.shape, made)
                    .into_iter()
                    .flat_map(|(p, back)| {
                        let segs = segs_of(&p);
                        if back {
                            segs.iter().rev().map(Seg::reversed).collect()
                        } else {
                            segs
                        }
                    })
                    .collect();
                if s.reversed {
                    segs = segs.iter().rev().map(Seg::reversed).collect();
                }
                edges.extend(segs.into_iter().map(|seg| Edge { seg, source: 0 }));
            }
            let l = Loop { edges };
            if (l.area() > 0.0) == (i == 0) {
                l
            } else {
                l.reversed()
            }
        })
        .collect();
    Area { loops }
}

/// [`Shape::pieces_oriented`], with a Bézier's kept ones where there are any.
fn oriented(shape: &Shape, made: &Pieces) -> Vec<(Shape, bool)> {
    match shape {
        Shape::Cubic(c) => made
            .oriented(c)
            .into_iter()
            .map(|(p, back)| match p {
                Piece::Line(l) => (Shape::Line(l), back),
                Piece::Arc(a) => (Shape::Arc(a), back),
            })
            .collect(),
        other => vec![(*other, false)],
    }
}

/// A line, arc or circle as boundary pieces (a circle as two halves).
fn segs_of(shape: &Shape) -> Vec<Seg> {
    match *shape {
        Shape::Line(l) => vec![Seg::Line { a: l.a, b: l.b }],
        Shape::Arc(a) => vec![Seg::Arc {
            center: a.center,
            radius: a.radius(),
            start: a.start_angle(),
            sweep: a.sweep(),
        }],
        Shape::Circle(c) => [0.0, TAU / 2.0]
            .map(|start| Seg::Arc {
                center: c.center,
                radius: c.radius,
                start,
                sweep: TAU / 2.0,
            })
            .to_vec(),
        Shape::Cubic(_) => Vec::new(),
    }
}

/// The union of the covering fills, with a grid over its boundary so a long
/// trace is not tested against every edge.
struct Covering {
    area: Area,
    edges: Vec<(Seg, Aabb)>,
    loops: Vec<Aabb>,
    /// The loops whose boxes meet each cell, so that a trace as the cover is
    /// not asked loop by loop.
    loop_grid: HashMap<(i32, i32), Vec<usize>>,
    cell: f64,
    origin: Vec2,
    grid: HashMap<(i32, i32), Vec<usize>>,
    bbox: Option<Aabb>,
}

impl Covering {
    fn new(area: Area) -> Self {
        let edges: Vec<(Seg, Aabb)> = area.edges().map(|e| (e.seg, e.seg.bbox())).collect();
        // Every loop of a union has edges, so the two stay in step.
        let loops = area.loops.iter().filter_map(Loop::bbox).collect();
        let bbox = edges.iter().map(|e| e.1).reduce(Aabb::union);
        let (origin, cell) = bbox.map_or((Vec2::ZERO, 1.0), |b| {
            let size = b.max - b.min;
            // About one edge a cell.
            let per = (edges.len() as f64).sqrt().ceil().max(1.0);
            (b.min, (size.x.max(size.y) / per).max(EXPORT_TOL))
        });
        let mut this = Covering {
            area,
            edges,
            loops,
            cell,
            origin,
            grid: HashMap::new(),
            loop_grid: HashMap::new(),
            bbox,
        };
        for i in 0..this.edges.len() {
            let (lo, hi) = this.cells(&this.edges[i].1);
            for x in lo.0..=hi.0 {
                for y in lo.1..=hi.1 {
                    this.grid.entry((x, y)).or_default().push(i);
                }
            }
        }
        for i in 0..this.loops.len() {
            let (lo, hi) = this.cells(&this.loops[i]);
            for x in lo.0..=hi.0 {
                for y in lo.1..=hi.1 {
                    this.loop_grid.entry((x, y)).or_default().push(i);
                }
            }
        }
        this
    }

    fn cells(&self, b: &Aabb) -> ((i32, i32), (i32, i32)) {
        let at = |p: Vec2| {
            (
                ((p.x - self.origin.x) / self.cell).floor() as i32,
                ((p.y - self.origin.y) / self.cell).floor() as i32,
            )
        };
        (at(b.min), at(b.max))
    }

    /// The boundary pieces whose boxes meet `b`.
    fn near(&self, b: &Aabb) -> Vec<usize> {
        let Some(all) = self.bbox.filter(|a| meet(a, b)) else {
            return Vec::new();
        };
        let clipped = Aabb::from_points(
            Vec2::new(b.min.x.max(all.min.x), b.min.y.max(all.min.y)),
            Vec2::new(b.max.x.min(all.max.x), b.max.y.min(all.max.y)),
        );
        let (lo, hi) = self.cells(&clipped);
        let mut out = Vec::new();
        for x in lo.0..=hi.0 {
            for y in lo.1..=hi.1 {
                if let Some(v) = self.grid.get(&(x, y)) {
                    out.extend(v.iter().copied().filter(|&i| meet(&self.edges[i].1, b)));
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    fn contains(&self, q: Vec2) -> bool {
        let at = Aabb::from_points(q, q);
        let (cell, _) = self.cells(&at);
        self.loop_grid
            .get(&cell)
            .into_iter()
            .flatten()
            .filter(|&&i| meet(&self.loops[i], &at))
            .map(|&i| self.area.loops[i].winding(q))
            .sum::<i32>()
            != 0
    }

    /// The stretches of `seg` (as `t0..t1` of it) where a disc of radius `r`
    /// stays inside.
    fn hidden(&self, seg: &Seg, r: f64) -> Vec<(f64, f64)> {
        let grow = Vec2::new(r, r);
        let b = seg.bbox();
        let b = Aabb::from_points(b.min - grow, b.max + grow);
        // With no boundary near, the whole piece is in or out.
        let near = self.near(&b);
        let mut cuts = vec![0.0, 1.0];
        for &i in &near {
            boundary_cuts(seg, &self.edges[i].0, r, &mut cuts);
        }
        cuts.sort_by(f64::total_cmp);
        let mut out: Vec<(f64, f64)> = Vec::new();
        let length = seg.length();
        for w in cuts.windows(2) {
            let (a, z) = (w[0], w[1]);
            if (z - a) * length <= EPS {
                continue;
            }
            let mid = seg.at((a + z) / 2.0);
            if !self.contains(mid)
                || near
                    .iter()
                    .any(|&i| self.edges[i].0.distance(mid) < r - EPS)
            {
                continue;
            }
            match out.last_mut() {
                Some(last) if (a - last.1) * length <= EPS => last.1 = z,
                _ => out.push((a, z)),
            }
        }
        out
    }
}

fn meet(a: &Aabb, b: &Aabb) -> bool {
    a.max.x >= b.min.x && a.min.x <= b.max.x && a.max.y >= b.min.y && a.min.y <= b.max.y
}

/// Where along `seg` its distance to the boundary piece `edge` can pass `r`:
/// crossings with the lines and circles `r` away from it. More cuts than
/// needed do no harm; each stretch between two is tested.
fn boundary_cuts(seg: &Seg, edge: &Seg, r: f64, out: &mut Vec<f64>) {
    match *edge {
        Seg::Line { a, b } => {
            if let Some(u) = (b - a).normalized(EPS) {
                let n = Vec2::new(-u.y, u.x) * r;
                cut_line(seg, a + n, u, out);
                cut_line(seg, a - n, u, out);
            }
        }
        Seg::Arc { center, radius, .. } => {
            cut_circle(seg, center, radius + r, out);
            if radius > r {
                cut_circle(seg, center, radius - r, out);
            }
        }
    }
    cut_circle(seg, edge.start(), r, out);
    cut_circle(seg, edge.end(), r, out);
}

fn push(seg: &Seg, t: f64, out: &mut Vec<f64>) {
    // On an arc, `param_of` of a point off its sweep is outside 0..1.
    if t > 0.0 && t < 1.0 && seg.length() > 0.0 {
        out.push(t);
    }
}

/// Where `seg` crosses the endless line through `q` along the unit `u`.
fn cut_line(seg: &Seg, q: Vec2, u: Vec2, out: &mut Vec<f64>) {
    match *seg {
        Seg::Line { a, b } => {
            let den = (b - a).cross(u);
            if den != 0.0 {
                push(seg, (q - a).cross(u) / den, out);
            }
        }
        Seg::Arc { center, radius, .. } => {
            let along = (center - q).dot(u);
            let foot = q + u * along;
            let h2 = radius * radius - (center - foot).length_sq();
            if h2 >= 0.0 {
                let h = h2.sqrt();
                for p in [foot + u * h, foot - u * h] {
                    push(seg, seg.param_of(p), out);
                }
            }
        }
    }
}

/// Where `seg` crosses the circle of radius `rho` about `k`.
fn cut_circle(seg: &Seg, k: Vec2, rho: f64, out: &mut Vec<f64>) {
    match *seg {
        Seg::Line { a, b } => {
            let d = b - a;
            let f = a - k;
            let (qa, qb, qc) = (d.length_sq(), 2.0 * f.dot(d), f.length_sq() - rho * rho);
            let disc = qb * qb - 4.0 * qa * qc;
            if qa > 0.0 && disc >= 0.0 {
                let s = disc.sqrt();
                push(seg, (-qb - s) / (2.0 * qa), out);
                push(seg, (-qb + s) / (2.0 * qa), out);
            }
        }
        Seg::Arc { center, radius, .. } => {
            let d = k - center;
            let dist = d.length();
            if dist <= EPS {
                return;
            }
            let x = (dist * dist + radius * radius - rho * rho) / (2.0 * dist);
            let h2 = radius * radius - x * x;
            if h2 >= 0.0 {
                let u = d * (1.0 / dist);
                let n = Vec2::new(-u.y, u.x) * h2.sqrt();
                for p in [center + u * x + n, center + u * x - n] {
                    push(seg, seg.param_of(p), out);
                }
            }
        }
    }
}

/// How far inside the cover a point of `path` must be to be hidden, `None`
/// when that can't be told well enough to cut it.
fn reach(layer: &ExportLayer, path: &ExportPath, rule: Rule) -> Option<f64> {
    if let Rule::Machine { outlines } = rule {
        // Short of the edge by less than the export tolerance, so that a
        // line along it, or one that only touches it, stays.
        return (!(outlines && layer.outline(path).is_some())).then_some(EXPORT_TOL / 2.0);
    }
    let paint = layer.paint(path);
    let line = &paint.line;
    if line.shaped() || line.brush.is_some() || (path.closed && line.align != Align::Centre) {
        return None;
    }
    let half = paint.width.max(0.0) / 2.0;
    let cap = if line.cap == Cap::Square { SQRT_2 } else { 1.0 };
    let join = match line.join {
        Join::Miter { limit } if path.segs.len() > 1 => limit.max(1.0),
        _ => 1.0,
    };
    Some(half * cap.max(join))
}

/// `path` without its hidden parts, `None` when nothing of it is hidden. Its
/// extra strokes are trimmed each by their own width, and a dashed line dash
/// by dash, so the dashes that stay don't move.
fn trim(
    layer: &ExportLayer,
    path: &ExportPath,
    cover: &Covering,
    rule: Rule,
    made: &Pieces,
) -> Option<(Vec<ExportPath>, Lost)> {
    let paint = layer.paint(path);
    let extras = if path.paint.is_none() {
        layer.extra_stroke_paths(path)
    } else {
        Vec::new()
    };
    let mut own = path.clone();
    if !extras.is_empty() {
        let mut p = paint;
        p.line.extra.clear();
        own.paint = Some(p);
    }
    let mut lost = BTreeMap::new();
    let mut out = Vec::new();
    for stroke in std::iter::once(own).chain(extras) {
        let Some(r) = reach(layer, &stroke, rule) else {
            out.push(stroke);
            continue;
        };
        // A square cap overlaps the line it ends, which would darken a
        // see-through one.
        let own_paint = layer.paint(&stroke);
        let square = (rule == Rule::Picture { square: true }
            && (own_paint.line.cap == Cap::Square || own_paint.opacity >= 1.0))
            .then(|| (own_paint.width.max(0.0) / 2.0, own_paint.line.cap))
            .filter(|s| s.0 > NO_VISIBLE_GAP);
        // Untouched, a dashed line stays one path with its pattern.
        let dashes = layer.dash_paths(&stroke);
        let parts = match &dashes {
            Some(d) => d.clone(),
            None if layer.paint(&stroke).line.dash.is_some() => {
                out.push(stroke);
                continue;
            }
            None => vec![stroke.clone()],
        };
        let mut kept = Vec::new();
        let mut any = false;
        for part in &parts {
            match cut_path(part, r, square, cover, made) {
                Some(Cut {
                    mut paths,
                    hit,
                    moved,
                }) => {
                    any = true;
                    if square.is_some() {
                        square_ends(layer, part, &mut paths, &moved);
                    }
                    for (i, entity, length) in hit {
                        let key = (entity, if dashes.is_some() { 0 } else { i });
                        *lost.entry(key).or_insert(0.0) += length;
                    }
                    kept.extend(paths);
                }
                None => kept.push(part.clone()),
            }
        }
        if any {
            out.extend(kept);
        } else {
            out.push(stroke);
        }
    }
    (!lost.is_empty()).then_some((out, lost))
}

/// One solid path cut: what stays, as paths, which of its segments lost
/// something, and which ends of each path a square cap is to finish.
struct Cut {
    paths: Vec<ExportPath>,
    hit: Vec<(usize, EntityId, f64)>,
    moved: Vec<(End, End)>,
}

/// What a cut end can do about a square cap.
#[derive(Debug, Clone, Copy, Default)]
struct End {
    /// It looks right only with one.
    needs: bool,
    /// It looks right with one.
    takes: bool,
}

/// [`Cut`] of one path, `None` when nothing is hidden. `square` is half the
/// line's width, and its cap, where its cut ends may move to the edge.
fn cut_path(
    path: &ExportPath,
    r: f64,
    square: Option<(f64, Cap)>,
    cover: &Covering,
    made: &Pieces,
) -> Option<Cut> {
    let mut hit = Vec::new();
    // Each kept stretch, with whether it reaches its segment's start and end.
    let mut stretches: Vec<(PathSeg, bool, bool)> = Vec::new();
    // Beside each, whether its start and end were squared.
    let mut ends: Vec<(End, End)> = Vec::new();
    for (i, s) in path.segs.iter().enumerate() {
        match shown(&s.shape, r, square, cover, made) {
            None => {
                stretches.push((*s, true, true));
                ends.push(Default::default());
            }
            Some(mut kept) => {
                let left: f64 = kept.iter().map(|k| k.shape.length()).sum();
                hit.push((i, s.entity, (s.shape.length() - left).max(0.0)));
                if s.reversed {
                    kept.reverse();
                }
                for k in kept {
                    let (mut first, mut last) = (k.from_start, k.to_end);
                    let mut squared = (k.start, k.end);
                    if s.reversed {
                        (first, last) = (last, first);
                        squared = (squared.1, squared.0);
                    }
                    stretches.push((
                        PathSeg {
                            shape: k.shape,
                            ..*s
                        },
                        first,
                        last,
                    ));
                    ends.push(squared);
                }
            }
        }
    }
    if hit.is_empty() {
        return None;
    }
    let mut runs: Vec<Vec<PathSeg>> = Vec::new();
    let mut moved: Vec<(End, End)> = Vec::new();
    let mut open = false;
    for (&(seg, first, last), &(start, end)) in stretches.iter().zip(&ends) {
        match (runs.last_mut(), moved.last_mut()) {
            (Some(run), Some(m))
                if open && first && run.last().is_some_and(|p| joined(p.end(), seg.start())) =>
            {
                run.push(seg);
                m.1 = end;
            }
            _ => {
                runs.push(vec![seg]);
                moved.push((start, end));
            }
        }
        open = last;
    }
    // A closed path's two ends, when both stayed, are one stroke.
    if path.closed
        && runs.len() > 1
        && stretches.first().is_some_and(|s| s.1)
        && stretches.last().is_some_and(|s| s.2)
        && let Some(mut head) = runs.pop()
    {
        head.append(&mut runs[0]);
        runs[0] = head;
        if let Some(m) = moved.pop() {
            moved[0].0 = m.0;
        }
    }
    let paths = runs
        .into_iter()
        .map(|segs| ExportPath {
            segs,
            closed: false,
            paint: path.paint.clone(),
        })
        .collect();
    Some(Cut { paths, hit, moved })
}

fn joined(a: Vec2, b: Vec2) -> bool {
    a.distance(b) <= EXPORT_TOL
}

/// A part of a shape that shows, in the shape's own direction.
struct Shown {
    shape: Shape,
    /// Whether it reaches the shape's start and end.
    from_start: bool,
    to_end: bool,
    start: End,
    end: End,
}

/// The stretches of `shape` where a disc of radius `r` is inside, as
/// parameters of the shape: 0..1.
fn hidden_of(shape: &Shape, r: f64, cover: &Covering, made: &Pieces) -> Option<Vec<(f64, f64)>> {
    Some(match *shape {
        Shape::Line(_) | Shape::Arc(_) => {
            let seg = segs_of(shape).into_iter().next()?;
            cover.hidden(&seg, r)
        }
        Shape::Circle(_) => {
            let halves = segs_of(shape);
            let mut all: Vec<(f64, f64)> = Vec::new();
            for (k, seg) in halves.iter().enumerate() {
                let base = k as f64 / 2.0;
                for (a, z) in cover.hidden(seg, r) {
                    let (a, z) = (base + a / 2.0, base + z / 2.0);
                    match all.last_mut() {
                        Some(last) if a - last.1 <= 1e-9 => last.1 = z,
                        _ => all.push((a, z)),
                    }
                }
            }
            all
        }
        Shape::Cubic(c) => hidden_cubic(&c, r, cover, made),
    })
}

/// What shows of one shape. `None` when all of it does.
fn shown(
    shape: &Shape,
    r: f64,
    square: Option<(f64, Cap)>,
    cover: &Covering,
    made: &Pieces,
) -> Option<Vec<Shown>> {
    let box_ = shape.bbox();
    cover.bbox.filter(|c| meet(c, &box_))?;
    let hidden = hidden_of(shape, r, cover, made)?;
    // A sliver shorter than the export tolerance is not worth a cut.
    let length = shape.length();
    let hidden: Vec<_> = hidden
        .into_iter()
        .filter(|(a, z)| (z - a) * length > EXPORT_TOL)
        .collect();
    if hidden.is_empty() {
        return None;
    }
    // Each hidden stretch, with what its two ends can do. An end may stop
    // short of where the whole width is inside, never past it.
    let mut hidden: Vec<(f64, f64, End, End)> = hidden
        .into_iter()
        .map(|(a, z)| (a, z, End::default(), End::default()))
        .collect();
    if let Some((h, cap)) = square {
        // Where the line itself is inside.
        let inner = hidden_of(shape, EXPORT_TOL / 2.0, cover, made)?;
        for s in &mut hidden {
            let Some(&(a0, z0)) = inner
                .iter()
                .find(|i| i.0 <= s.0 + 1e-6 && i.1 >= s.1 - 1e-6)
            else {
                continue;
            };
            let (a, z) = (s.0, s.1);
            // With its own cap where that stops as soon as a square one.
            let cut = |hidden: f64, edge: f64, side: f64| {
                let squared = square_end(shape, hidden, edge, side, h, Cap::Square, cover);
                let own = square_end(shape, hidden, edge, side, h, cap, cover);
                match (own, squared) {
                    (Some(o), Some(q)) if (o - q).abs() * length <= STUB => Some((
                        o,
                        End {
                            needs: false,
                            takes: square_fits(shape, o, hidden, side, h, Cap::Square, cover),
                        },
                    )),
                    (_, Some(q)) => Some((
                        q,
                        End {
                            needs: true,
                            takes: true,
                        },
                    )),
                    (Some(o), None) => Some((o, End::default())),
                    (None, None) => None,
                }
            };
            // A cut end never reaches the line's own end: what is left there
            // is the tip that shows past the cover.
            let tip = 2.0 * EXPORT_TOL / length.max(EXPORT_TOL);
            if a > 1e-9
                && let Some((t, end)) = cut(a, a0.max(tip).min(a), 1.0)
            {
                (s.0, s.2) = (t, end);
            }
            if z < 1.0 - 1e-9
                && let Some((t, end)) = cut(z, z0.min(1.0 - tip).max(z), -1.0)
            {
                (s.1, s.3) = (t, end);
            }
        }
    }
    let mut kept = Vec::new();
    let (mut from, mut squared) = (0.0, End::default());
    let last = (1.0, 1.0, End::default(), End::default());
    for (a, z, at_a, at_z) in hidden.into_iter().chain([last]) {
        if (a - from) * length > EXPORT_TOL {
            kept.push((from, a, squared, at_a));
        }
        (from, squared) = (z, at_z);
    }
    let at_start = |t: f64| t <= 0.0;
    let at_end = |t: f64| t >= 1.0;
    // A circle's two ends meet: what spans them is one arc.
    if let Shape::Circle(c) = *shape
        && kept.len() > 1
        && at_start(kept[0].0)
        && at_end(kept[kept.len() - 1].1)
    {
        let head = kept.pop()?;
        kept[0] = (head.0, 1.0 + kept[0].1, head.2, kept[0].3);
        let at = |t: f64| c.center + Vec2::from_angle(t * TAU) * c.radius;
        return Some(
            kept.into_iter()
                .map(|(a, z, start, end)| Shown {
                    shape: Shape::Arc(Arc::new(c.center, at(a), at(z))),
                    from_start: false,
                    to_end: false,
                    start,
                    end,
                })
                .collect(),
        );
    }
    Some(
        kept.into_iter()
            .map(|(a, z, start, end)| Shown {
                shape: part(shape, a, z),
                from_start: at_start(a),
                to_end: at_end(z),
                start,
                end,
            })
            .collect(),
    )
}

/// The point of `shape` at `t`, 0..1.
fn point_at(shape: &Shape, t: f64) -> Vec2 {
    match *shape {
        Shape::Line(l) => l.a.lerp(l.b, t),
        Shape::Arc(a) => a.center + Vec2::from_angle(a.start_angle() + t * a.sweep()) * a.radius(),
        Shape::Circle(c) => c.center + Vec2::from_angle(t * TAU) * c.radius,
        Shape::Cubic(c) => c.eval(t),
    }
}

/// How far `q` is from the centre line of `shape`.
fn centre_distance(shape: &Shape, q: Vec2) -> f64 {
    match shape {
        Shape::Cubic(c) => (0..=64)
            .map(|i| c.eval(f64::from(i) / 64.0).distance(q))
            .fold(f64::INFINITY, f64::min),
        other => segs_of(other)
            .iter()
            .map(|s| s.distance(q))
            .fold(f64::INFINITY, f64::min),
    }
}

/// Where a line of half-width `h` can stop with `cap` and look as it did:
/// the nearest such parameter to `edge`, where the line meets the cover,
/// going from `hidden`, where its whole width is inside. `side` is 1 when the
/// cover lies towards larger parameters. `None` when no such end will do.
fn square_end(
    shape: &Shape,
    hidden: f64,
    edge: f64,
    side: f64,
    h: f64,
    cap: Cap,
    cover: &Covering,
) -> Option<f64> {
    let fits = |t: f64| square_fits(shape, t, hidden, side, h, cap, cover);
    if !fits(hidden) {
        return None;
    }
    if fits(edge) {
        return Some(edge);
    }
    let (mut no, mut yes) = (edge, hidden);
    for _ in 0..24 {
        let mid = (no + yes) / 2.0;
        if fits(mid) {
            yes = mid;
        } else {
            no = mid;
        }
    }
    Some(yes)
}

/// Whether an end at `t` with `cap` paints all of the line that shows, and
/// nothing that shows besides.
fn square_fits(
    shape: &Shape,
    t: f64,
    hidden: f64,
    side: f64,
    h: f64,
    cap: Cap,
    cover: &Covering,
) -> bool {
    let length = shape.length();
    let tangent = |u: f64| {
        let d = 1e-6;
        (point_at(shape, (u + d).min(1.0)) - point_at(shape, (u - d).max(0.0))).normalized(0.0)
    };
    let Some(along) = tangent(t) else {
        return false;
    };
    let (p, d) = (point_at(shape, t), along * side);
    let n = Vec2::new(-d.y, d.x);
    let covered = |q: Vec2| {
        let slack = Vec2::new(NO_VISIBLE_GAP, NO_VISIBLE_GAP);
        cover.contains(q)
            || cover
                .near(&Aabb::from_points(q - slack, q + slack))
                .iter()
                .any(|&i| cover.edges[i].0.distance(q) <= NO_VISIBLE_GAP)
    };
    // What the end paints, a hair over for rounding.
    const HAIR: f64 = 1e-6;
    let painted = |q: Vec2| {
        let from = q - p;
        let (x, y) = (from.dot(d), from.dot(n).abs());
        let wide = y <= h + HAIR;
        match cap {
            Cap::Butt => wide && x <= HAIR,
            Cap::Square => wide && x <= h + HAIR,
            Cap::Round => wide && (x <= 0.0 || x.hypot(y) <= h + HAIR),
        }
    };
    let ahead = if side > 0.0 { 1.0 - t } else { t } * length;
    let behind = length - ahead;
    // Whether the line as it was inked the point `reach` on from the end and
    // `y` half-widths across. On a curve, near enough.
    let was = |reach: f64, y: f64| {
        let q = p + d * reach + n * (y * h);
        let room = if reach > 0.0 { ahead } else { behind };
        reach.abs() <= room + EPS && centre_distance(shape, q) <= h + NO_VISIBLE_GAP
    };
    // The line just past the end's outline must be covered: a sliver there
    // can slip between the cross-sections below.
    const AROUND: u32 = 48;
    let past = h + NO_VISIBLE_GAP * 1e-3;
    for k in 0..=AROUND {
        let k = f64::from(k) / f64::from(AROUND);
        let (x, y) = match cap {
            Cap::Butt => (NO_VISIBLE_GAP * 1e-3, 2.0 * k - 1.0),
            Cap::Square => (past, 2.0 * k - 1.0),
            Cap::Round => {
                let (sin, cos) = (k * TAU / 2.0).sin_cos();
                (sin * past, cos * past / h)
            }
        };
        let q = p + d * x + n * (y * h);
        if was(x, y) && !covered(q) {
            return false;
        }
    }
    let across = [-1.0, -0.5, 0.0, 0.5, 1.0];
    // The line beyond the end, and beside it on a curve, must be covered.
    const STEPS: u32 = 24;
    let square_reach = t + side * h / length;
    let samples = (0..=STEPS)
        .map(|k| t + (hidden - t) * f64::from(k) / f64::from(STEPS))
        .chain(((square_reach - t) * (square_reach - hidden) < 0.0).then_some(square_reach));
    for u in samples {
        let Some(tu) = tangent(u) else { continue };
        let (pu, nu) = (point_at(shape, u), Vec2::new(-tu.y, tu.x));
        for y in across {
            let q = pu + nu * (y * h);
            if !painted(q) && !covered(q) {
                return false;
            }
        }
    }
    // The cap paints only where the line did, or under the cover.
    let inked = |reach: f64, y: f64| was(reach, y) || covered(p + d * reach + n * (y * h));
    match cap {
        Cap::Butt => true,
        Cap::Round => (0..=12).all(|k| {
            let (sin, cos) = (f64::from(k) / 12.0 * TAU / 2.0).sin_cos();
            inked(sin * h, cos)
        }),
        // The piece that carries a square cap reaches as far behind the end
        // as in front, and its own length further.
        Cap::Square => [-1.0, -0.5, 0.5, 1.0].into_iter().all(|x| {
            let reach = if x > 0.0 { x * h } else { x * h - STUB };
            across.into_iter().all(|y| inked(reach, y))
        }),
    }
}

/// Finishes the ends of `paths`, cut from `was`, that need a square cap. A
/// path whose open ends both take one takes the cap itself; otherwise the
/// last [`STUB`] of each end that needs it carries it, so the other end keeps
/// its own.
fn square_ends(
    layer: &ExportLayer,
    was: &ExportPath,
    paths: &mut Vec<ExportPath>,
    moved: &[(End, End)],
) {
    let mut paint = layer.paint(was);
    if paint.line.cap == Cap::Square {
        return;
    }
    paint.line.cap = Cap::Square;
    paint.line.dash = None;
    paint.line.extra.clear();
    let mut stubs = Vec::new();
    for (path, &(start, end)) in paths.iter_mut().zip(moved) {
        if !(start.needs || end.needs) {
            continue;
        }
        if start.takes && end.takes {
            let mut own = layer.paint(path);
            own.line.cap = Cap::Square;
            path.paint = Some(own);
            continue;
        }
        for (needs, at_end) in [(start.needs, false), (end.needs, true)] {
            let i = if at_end {
                path.segs.len().checked_sub(1)
            } else {
                Some(0)
            };
            let Some(seg) = i.and_then(|i| path.segs.get_mut(i)) else {
                continue;
            };
            if !needs {
                continue;
            }
            // The travel end of a reversed segment is its shape's start.
            let low = at_end == seg.reversed;
            let t = (STUB / seg.shape.length()).min(0.5);
            let (stub, rest) = if low {
                (part(&seg.shape, 0.0, t), part(&seg.shape, t, 1.0))
            } else {
                (
                    part(&seg.shape, 1.0 - t, 1.0),
                    part(&seg.shape, 0.0, 1.0 - t),
                )
            };
            seg.shape = rest;
            stubs.push(ExportPath {
                segs: vec![PathSeg {
                    shape: stub,
                    ..*seg
                }],
                closed: false,
                paint: Some(paint.clone()),
            });
        }
    }
    paths.extend(stubs);
}

/// The stretch `a..z` of `shape`.
fn part(shape: &Shape, a: f64, z: f64) -> Shape {
    match *shape {
        Shape::Line(l) => Shape::Line(Line::new(l.a.lerp(l.b, a), l.a.lerp(l.b, z))),
        Shape::Arc(arc) => {
            let at = |t: f64| {
                arc.center + Vec2::from_angle(arc.start_angle() + t * arc.sweep()) * arc.radius()
            };
            Shape::Arc(Arc::new(arc.center, at(a), at(z)))
        }
        Shape::Circle(c) => {
            let at = |t: f64| c.center + Vec2::from_angle(t * TAU) * c.radius;
            Shape::Arc(Arc::new(c.center, at(a), at(z)))
        }
        Shape::Cubic(c) => {
            let upto = if z >= 1.0 { c } else { c.split(z).0 };
            Shape::Cubic(if a <= 0.0 { upto } else { upto.split(a / z).1 })
        }
    }
}

/// A Bézier's hidden stretches as its own parameter, found on its arc pieces.
fn hidden_cubic(c: &Cubic, r: f64, cover: &Covering, made: &Pieces) -> Vec<(f64, f64)> {
    // With no boundary near, the whole curve is in or out.
    let b = c.bbox();
    let grow = Vec2::new(r, r);
    if cover
        .near(&Aabb::from_points(b.min - grow, b.max + grow))
        .is_empty()
    {
        return if cover.contains(c.eval(0.5)) {
            vec![(0.0, 1.0)]
        } else {
            Vec::new()
        };
    }
    let pieces = oriented(&Shape::Cubic(*c), made);
    let total: f64 = pieces.iter().map(|p| p.0.length()).sum();
    if total <= 0.0 {
        return Vec::new();
    }
    // Hidden stretches by length along the pieces, in travel order.
    let mut spans: Vec<(Vec2, Vec2, f64, f64)> = Vec::new();
    let mut before = 0.0;
    for (p, back) in &pieces {
        let len = p.length();
        for seg in segs_of(p) {
            let seg = if *back { seg.reversed() } else { seg };
            for (a, z) in cover.hidden(&seg, r) {
                let (from, to) = (before + a * len, before + z * len);
                match spans.last_mut() {
                    Some(last) if from - last.3 <= EPS => (last.1, last.3) = (seg.at(z), to),
                    _ => spans.push((seg.at(a), seg.at(z), from, to)),
                }
            }
        }
        before += len;
    }
    spans
        .into_iter()
        .map(|(a, z, from, to)| {
            let t = |p: Vec2, s: f64| {
                if s <= EPS {
                    0.0
                } else if s >= total - EPS {
                    1.0
                } else {
                    param_on(c, p, s / total)
                }
            };
            (t(a, from), t(z, to))
        })
        .filter(|(a, z)| z > a)
        .collect()
}

/// The parameter of `c` nearest `p`, the closest of several to `guess`.
fn param_on(c: &Cubic, p: Vec2, guess: f64) -> f64 {
    const N: u32 = 128;
    let score = |t: f64| c.eval(t).distance(p) + (t - guess).abs() * EXPORT_TOL;
    let mut best = (0..=N)
        .map(|i| f64::from(i) / f64::from(N))
        .min_by(|a, b| score(*a).total_cmp(&score(*b)))
        .unwrap_or(guess);
    let mut step = 1.0 / f64::from(N);
    for _ in 0..40 {
        step /= 2.0;
        for t in [best - step, best + step] {
            let t = t.clamp(0.0, 1.0);
            if c.eval(t).distance(p) < c.eval(best).distance(p) {
                best = t;
            }
        }
    }
    best
}

// SPDX-License-Identifier: AGPL-3.0-or-later

//! The dots of a halftone fill (#1043, SPEC §6.3): one function, used by the
//! canvas, SVG, PDF and PNG, so every view agrees.
//!
//! Dots sit on a square grid laid from the region's frame: its origin at the
//! frame's centre, its axes the frame's turned by the fill's angle. They are
//! real shapes (arcs for circles). One that the outline reaches is cut by it;
//! the rest are used as they are. The order is by grid row, then along the
//! row, so the same input always gives the same output (SPEC §10).

use locus_doc::boolean::Replaced;
use locus_doc::gradient::{Frame, region_frame_at};
use locus_doc::halftone::{DotPattern, Halftone, MAX_SPACING, MIN_DOT, MIN_SPACING, Tone};
use locus_doc::region_fill::RegionFill;
use locus_doc::{Compensation, Document, Operation};
use locus_geom::Vec2;
use locus_region::{Area, BoolOp, Edge, Join, Loop, Region, Seg, boolean, offset};
use std::collections::BTreeMap;
use std::f64::consts::{PI, SQRT_2};
use std::rc::Rc;

/// Most dots in one region. A line pattern counts the points it is sampled at.
pub const MAX_HALFTONE_DOTS: usize = 50_000;
/// Most dots in one file.
pub const MAX_FILE_DOTS: usize = 200_000;
/// Most grid places looked at for one region: a thin region across a large
/// box has far more places than dots (untrusted input).
const MAX_PLACES: f64 = 2_000_000.0;
/// Grid cells a side of the tiles the area is cut into, so a dot meets only
/// the outline near it.
const TILE: i64 = 16;
/// Dots are cut from smaller tiles, so each meets little of the outline.
const DOT_TILE: i64 = 4;

/// A halftone with more dots than the limit: none are made.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TooManyDots {
    /// How many it would have (an estimate when far over).
    pub dots: usize,
    /// A spacing, mm, that fits.
    pub fits: f64,
}

impl std::fmt::Display for TooManyDots {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "too many dots ({}); a spacing of {:.2} mm fits",
            self.dots, self.fits
        )
    }
}

/// Why holes came out smaller than shown, ending its line: `kept` is what
/// each asked to keep between them, mm.
#[must_use]
pub fn to_keep(kept: impl IntoIterator<Item = f64>) -> String {
    let mut kept = kept.into_iter();
    let first = kept.next();
    match first {
        Some(k) if kept.all(|o| o.to_bits() == k.to_bits()) => {
            format!("to keep {k:.2} mm between them")
        }
        _ => "to keep enough between them".to_owned(),
    }
}

/// Why a halftone has no dots.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Refused {
    /// Over a limit.
    TooMany(TooManyDots),
    /// Not one dot [`MIN_DOT`] wide can stand at this spacing and angle
    /// without touching the next.
    NoRoom,
    /// Holes (#1043): what is kept between them leaves none that wide.
    NoRoomForHoles,
}

impl From<TooManyDots> for Refused {
    fn from(e: TooManyDots) -> Self {
        Self::TooMany(e)
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooMany(e) => e.fmt(f),
            Self::NoRoom => f.write_str("no dots fit at this spacing and angle"),
            Self::NoRoomForHoles => {
                f.write_str("no room for holes: make the spacing larger or keep less between them")
            }
        }
    }
}

/// The dots of one region.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Dots {
    /// Outer loops run counter-clockwise, holes (a hole in the region
    /// inside one dot) clockwise. They don't overlap one another.
    pub loops: Vec<Loop>,
    /// Where each dot, or strip, ends in `loops`.
    pub ends: Vec<usize>,
    /// How many dots, for the limits.
    pub count: usize,
    /// Where each grid row ends in `ends`, so a machine can go back and forth.
    pub rows: Vec<usize>,
    /// A line pattern: the middle of each strip in `ends`, as points and the
    /// strip's width at each, straight between them. Empty for dots.
    pub spines: Vec<Vec<(Vec2, f64)>>,
}

/// The grid: page = origin + x·gx + y·gy.
struct Grid {
    origin: Vec2,
    gx: Vec2,
    gy: Vec2,
    s: f64,
}

impl Grid {
    fn page(&self, x: f64, y: f64) -> Vec2 {
        self.origin + self.gx * x + self.gy * y
    }

    fn local(&self, p: Vec2) -> (f64, f64) {
        let q = p - self.origin;
        (q.dot(self.gx), q.dot(self.gy))
    }

    /// The box of `area` in grid coordinates: (min x, min y, max x, max y).
    fn bounds(&self, area: &Area) -> Option<(f64, f64, f64, f64)> {
        let mut b: Option<(f64, f64, f64, f64)> = None;
        for e in area.edges() {
            // Exact for lines; an arc's samples miss at most a sliver, which
            // the margin of one cell round the box takes in.
            for k in 0..=8 {
                let (x, y) = self.local(e.seg.at(f64::from(k) / 8.0));
                let (a, c, d, f) = b.unwrap_or((x, y, x, y));
                b = Some((a.min(x), c.min(y), d.max(x), f.max(y)));
            }
        }
        b.filter(|b| [b.0, b.1, b.2, b.3].iter().all(|v| v.is_finite()))
    }

    /// The grid-aligned rectangle from (x0, y0) to (x1, y1).
    fn rect(&self, x0: f64, y0: f64, x1: f64, y1: f64) -> Area {
        polygon(vec![
            self.page(x0, y0),
            self.page(x1, y0),
            self.page(x1, y1),
            self.page(x0, y1),
        ])
    }
}

/// A closed polygon, turned counter-clockwise.
fn polygon(mut pts: Vec<Vec2>) -> Area {
    let twice: f64 = pts
        .iter()
        .zip(pts.iter().cycle().skip(1))
        .map(|(a, b)| a.cross(*b))
        .sum();
    if twice < 0.0 {
        pts.reverse();
    }
    let edges = pts
        .iter()
        .zip(pts.iter().cycle().skip(1))
        .map(|(a, b)| Edge {
            seg: Seg::Line { a: *a, b: *b },
            source: 0,
        })
        .collect();
    Area {
        loops: vec![Loop { edges }],
    }
}

/// A circle as two half arcs, counter-clockwise.
fn circle(center: Vec2, radius: f64) -> Area {
    let half = |start: f64| Edge {
        seg: Seg::Arc {
            center,
            radius,
            start,
            sweep: PI,
        },
        source: 0,
    };
    Area {
        loops: vec![Loop {
            edges: vec![half(0.0), half(PI)],
        }],
    }
}

/// One dot of size `d` at `c`, and how far it reaches from there. Squares
/// and diamonds stand along `axes`, the frame's, not the grid's.
fn dot(pattern: DotPattern, (ux, uy): (Vec2, Vec2), c: Vec2, d: f64) -> (Area, f64) {
    let h = d / 2.0;
    let (x, y) = (ux * h, uy * h);
    match pattern {
        DotPattern::Square => (
            polygon(vec![c - x - y, c + x - y, c + x + y, c - x + y]),
            h * SQRT_2,
        ),
        DotPattern::Diamond => (polygon(vec![c - y, c + x, c + y, c - x]), h),
        // (Lines are strips, made apart.)
        DotPattern::Circle | DotPattern::Line => (circle(c, h), h),
    }
}

/// Is a cut piece narrower than [`MIN_DOT`] anywhere across it? The least
/// width of its outline, or twice its mean width for a curved sliver.
fn sliver(l: &Loop) -> bool {
    let pts = l.flatten(MIN_DOT / 5.0);
    let length: f64 = l.edges.iter().map(|e| e.seg.length()).sum();
    if pts.len() < 3 || length <= 0.0 {
        return true;
    }
    if 4.0 * l.area().abs() / length < MIN_DOT {
        return true;
    }
    // Least width: across some edge's direction, the spread of all points.
    // (A dot's piece has few points.)
    let step = pts.len().div_ceil(128);
    pts.iter()
        .zip(pts.iter().cycle().skip(1))
        .step_by(step)
        .filter_map(|(a, b)| (*b - *a).normalized(1e-9))
        .any(|d| {
            let n = d.perp();
            let (lo, hi) = pts.iter().fold((f64::MAX, f64::MIN), |(lo, hi), p| {
                let v = p.dot(n);
                (lo.min(v), hi.max(v))
            });
            hi - lo < MIN_DOT
        })
}

/// Keep what is left of a cut shape: its loops that are wide enough.
fn keep_wide(cut: Area, out: &mut Vec<Loop>) -> bool {
    let before = out.len();
    let mut holes = Vec::new();
    for l in cut.loops {
        if l.area() < 0.0 {
            holes.push(l);
        } else if !sliver(&l) {
            out.push(l);
        }
    }
    if out.len() > before {
        out.append(&mut holes);
        true
    } else {
        false
    }
}

/// The area near one tile of the grid: the part of the region in it, and the
/// outline pieces that reach it.
struct Tile {
    /// Outline pieces within reach of the tile's dots.
    near: Vec<Seg>,
    /// The region cut to the tile; `None` when no outline comes near, and
    /// then `inside` says for the whole tile.
    part: Option<Area>,
    inside: bool,
}

fn too_many(dots: f64, spacing: f64, limit: usize) -> TooManyDots {
    #[allow(clippy::cast_precision_loss)]
    let factor = (dots / limit as f64).max(1.0).sqrt();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    TooManyDots {
        dots: dots.min(1e12) as usize,
        fits: (spacing * factor / 0.05 + 1.0).ceil() * 0.05,
    }
}

/// The grid of a halftone over one area.
struct Laid {
    grid: Grid,
    /// The frame's axes, which squares and diamonds stand along.
    axes: (Vec2, Vec2),
    /// The area's box in grid coordinates.
    bounds: (f64, f64, f64, f64),
}

/// Lay the grid. `None` when there is nothing to lay it on.
fn lay(area: &Area, h: &Halftone, frame: &Frame) -> Result<Option<Laid>, Refused> {
    let (Some(ux), Some(uy)) = (frame.ax.normalized(1e-12), frame.ay.normalized(1e-12)) else {
        return Ok(None);
    };
    let (sin, cos) = h.angle.to_radians().sin_cos();
    let grid = Grid {
        origin: frame.to_page(Vec2::new(0.5, 0.5)),
        gx: ux * cos + uy * sin,
        gy: uy * cos - ux * sin,
        s: h.spacing.max(MIN_SPACING),
    };
    let Some(bounds) = grid.bounds(area) else {
        return Ok(None);
    };
    let (x0, y0, x1, y1) = bounds;
    let s = grid.s;
    let places = ((x1 - x0) / s + 1.0) * ((y1 - y0) / s + 1.0);
    if !(places.is_finite() && places <= MAX_PLACES) {
        return Err(too_many(places, s, MAX_HALFTONE_DOTS).into());
    }
    Ok(Some(Laid {
        grid,
        axes: (ux, uy),
        bounds,
    }))
}

/// The grid places along one axis, `lo..hi` mm.
fn span(lo: f64, hi: f64, s: f64) -> std::ops::RangeInclusive<i64> {
    #[allow(clippy::cast_possible_truncation)]
    let range = (lo / s).floor() as i64..=(hi / s).ceil() as i64;
    range
}

mod clip;

/// Where a halftone's time goes, in test builds only (#1055).
#[cfg(test)]
mod probe {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::time::{Duration, Instant};

    /// Time, calls, edges in and edges out.
    pub type Spent = (Duration, usize, usize, usize);

    thread_local! {
        static SPENT: RefCell<BTreeMap<(&'static str, u32), Spent>> =
            const { RefCell::new(BTreeMap::new()) };
    }

    pub fn add(what: &'static str, level: u32, since: Instant, edges: (usize, usize)) {
        SPENT.with_borrow_mut(|s| {
            let e = s.entry((what, level)).or_default();
            e.0 += since.elapsed();
            e.1 += 1;
            e.2 += edges.0;
            e.3 += edges.1;
        });
    }

    pub fn take() -> BTreeMap<(&'static str, u32), Spent> {
        SPENT.take()
    }
}

/// Cuts an area into the tiles or bands of a grid by halves: each node is cut
/// from its parent's part and looks only at its parent's outline, so a large,
/// detailed region isn't cut whole once for every tile (#1055).
struct Cutter<'a> {
    area: &'a Area,
    grid: &'a Grid,
    /// Bands of rows: the columns they all span. Tiles otherwise.
    across: Option<(f64, f64)>,
    /// Rows or columns in a tile, or rows in a band.
    size: i64,
    /// The level whose parent is the whole area.
    top: u32,
    nodes: BTreeMap<(u32, i64, i64), Rc<Tile>>,
}

impl<'a> Cutter<'a> {
    fn new(
        area: &'a Area,
        grid: &'a Grid,
        (x0, y0, x1, y1): (f64, f64, f64, f64),
        bands: bool,
    ) -> Self {
        let size = if bands { TILE } else { DOT_TILE };
        #[allow(clippy::cast_precision_loss)]
        let side = size as f64 * grid.s;
        let wide = if bands { 0.0 } else { x1 - x0 };
        let tiles = (wide.max(y1 - y0) / side).ceil() + 2.0;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let top = (tiles.max(1.0).log2().ceil() as u32).min(20);
        Self {
            area,
            grid,
            across: bands.then_some((x0, x1)),
            size,
            top,
            nodes: BTreeMap::new(),
        }
    }

    /// The tile (row, column), or the band (row, 0).
    fn tile(&mut self, key: (i64, i64)) -> Rc<Tile> {
        #[cfg(test)]
        if tests::OLD_CUT.get() {
            return Rc::new(tests::old_cut(self, key));
        }
        self.node(0, key.0, key.1)
    }

    fn node(&mut self, level: u32, row: i64, col: i64) -> Rc<Tile> {
        if let Some(t) = self.nodes.get(&(level, row, col)) {
            return t.clone();
        }
        let parent = (level < self.top).then(|| {
            let col = if self.across.is_some() { 0 } else { col >> 1 };
            self.node(level + 1, row >> 1, col)
        });
        let made = Rc::new(self.make(level, row, col, parent.as_deref()));
        self.nodes.insert((level, row, col), made.clone());
        made
    }

    fn make(&self, level: u32, row: i64, col: i64, parent: Option<&Tile>) -> Tile {
        let (grid, s) = (self.grid, self.grid.s);
        #[allow(clippy::cast_precision_loss)]
        let tile = self.size as f64 * s;
        let count = f64::from(1_u32 << level);
        let side = tile * count;
        // A parent reaches further out than its children, so their sides
        // never lie along its own.
        let margin = s * f64::from(level + 1);
        #[allow(clippy::cast_precision_loss)]
        let (tx, ty) = (col as f64 * side, row as f64 * side);
        let (lx, hx) = match self.across {
            Some((x0, x1)) => (x0 - margin, x1 + margin),
            None => (tx - margin, tx + side + margin),
        };
        let (ly, hy) = (ty - margin, ty + side + margin);
        let base = match parent {
            Some(Tile {
                part: None, inside, ..
            }) => {
                return Tile {
                    near: Vec::new(),
                    part: None,
                    inside: *inside,
                };
            }
            Some(p) => p.part.as_ref().unwrap_or(self.area),
            None => self.area,
        };
        let cut = || {
            #[cfg(test)]
            let started = std::time::Instant::now();
            let (ox, oy) = (grid.gx.dot(grid.origin), grid.gy.dot(grid.origin));
            let sides = [
                (grid.gx, ox + lx),
                (grid.gx * -1.0, -(ox + hx)),
                (grid.gy, oy + ly),
                (grid.gy * -1.0, -(oy + hy)),
            ];
            // Far less than the margin, so never out to the parent's side.
            let part = clip::keep(base, &sides, s * 0.0137).unwrap_or_else(|| {
                #[cfg(test)]
                probe::add("fallback", level, std::time::Instant::now(), (0, 0));
                boolean(base, &grid.rect(lx, ly, hx, hy), BoolOp::Intersect)
            });
            #[cfg(test)]
            probe::add(
                "cut",
                level,
                started,
                (base.edges().count(), part.edges().count()),
            );
            part
        };
        if self.across.is_some() {
            return Tile {
                near: Vec::new(),
                part: Some(cut()),
                inside: false,
            };
        }
        let mid = grid.page(tx + side / 2.0, ty + side / 2.0);
        // Within this of the middle lies everything within reach of any of
        // the tiles under this node.
        let reach = (count - 1.0) * tile / 2.0 * SQRT_2 + (tile / 2.0 + s) * SQRT_2;
        let within = |seg: &Seg| seg.distance(mid) <= reach;
        #[cfg(test)]
        let started = std::time::Instant::now();
        let near: Vec<Seg> = match parent {
            Some(p) => p.near.iter().filter(|g| within(g)).copied().collect(),
            None => self.area.edges().map(|e| e.seg).filter(within).collect(),
        };
        #[cfg(test)]
        probe::add(
            "near",
            level,
            started,
            (parent.map_or(0, |p| p.near.len()), near.len()),
        );
        if near.is_empty() {
            Tile {
                near,
                part: None,
                inside: base.contains(mid),
            }
        } else {
            Tile {
                near,
                part: Some(cut()),
                inside: false,
            }
        }
    }
}

/// The stretches of each row that are inside an area, rows asked for from the
/// lowest up: its outline in grid coordinates, sorted once.
struct Scan {
    /// Lower end, upper end, and +1 or −1 for the way it runs.
    sides: Vec<(Vec2, Vec2, i32)>,
    next: usize,
    open: Vec<usize>,
    /// The last row asked for.
    last: f64,
}

impl Scan {
    fn new(area: &Area, grid: &Grid) -> Self {
        let mut sides = Vec::new();
        let mut points = Vec::new();
        for e in area.edges() {
            points.clear();
            e.seg.flatten_into(MIN_DOT / 5.0, &mut points);
            points.push(e.seg.end());
            for pair in points.windows(2) {
                let (x, y) = grid.local(pair[0]);
                let (u, v) = grid.local(pair[1]);
                let (a, b) = (Vec2::new(x, y), Vec2::new(u, v));
                if a.y < b.y {
                    sides.push((a, b, 1));
                } else if b.y < a.y {
                    sides.push((b, a, -1));
                }
            }
        }
        sides.sort_by(|a, b| a.0.y.total_cmp(&b.0.y));
        Self {
            sides,
            next: 0,
            open: Vec::new(),
            last: f64::NEG_INFINITY,
        }
    }

    fn row(&mut self, y: f64) -> Vec<(f64, f64)> {
        debug_assert!(y >= self.last, "rows are asked for from the lowest up");
        self.last = y;
        while self.sides.get(self.next).is_some_and(|s| s.0.y <= y) {
            self.open.push(self.next);
            self.next += 1;
        }
        let sides = &self.sides;
        self.open.retain(|&i| sides[i].1.y > y);
        let mut at: Vec<(f64, i32)> = self
            .open
            .iter()
            .map(|&i| {
                let (a, b, turn) = sides[i];
                (a.x + (b.x - a.x) * (y - a.y) / (b.y - a.y), turn)
            })
            .collect();
        at.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut out = Vec::new();
        let (mut winding, mut from) = (0, 0.0);
        for (x, turn) in at {
            if winding == 0 {
                from = x;
            }
            winding += turn;
            if winding == 0 {
                out.push((from, x));
            }
        }
        out
    }
}

/// Is `x` inside one of a row's stretches, `spare` in from its ends?
fn held(row: &[(f64, f64)], x: f64, spare: f64) -> bool {
    let i = row.partition_point(|r| r.1 < x + spare);
    row.get(i).is_some_and(|r| r.0 <= x - spare)
}

/// Are there surely more than the limit? Counts the places whose dot the
/// outline can't take away: its centre [`MIN_DOT`] inside every way. Never
/// says so of a region that would fit.
fn surely_over(area: &Area, h: &Halftone, frame: &Frame, laid: &Laid) -> Option<TooManyDots> {
    let (grid, (x0, y0, x1, y1)) = (&laid.grid, laid.bounds);
    let s = grid.s;
    // Too few places to matter, or a tone the outline decides.
    if h.whole_dots || ((x1 - x0) / s + 1.0) * ((y1 - y0) / s + 1.0) <= MAX_HALFTONE_DOTS as f64 {
        return None;
    }
    let mut scan = Scan::new(area, grid);
    let mut count = 0_usize;
    for j in span(y0, y1, s) {
        #[allow(clippy::cast_precision_loss)]
        let y = j as f64 * s;
        let (below, row, above) = (scan.row(y - MIN_DOT), scan.row(y), scan.row(y + MIN_DOT));
        for &(a, b) in &row {
            for i in span(a, b, s) {
                #[allow(clippy::cast_precision_loss)]
                let x = i as f64 * s;
                if held(&row, x, MIN_DOT)
                    && held(&below, x, 0.0)
                    && held(&above, x, 0.0)
                    && h.size_at(frame.to_frame(grid.page(x, y))) >= 4.0 * MIN_DOT
                {
                    count += 1;
                }
            }
            // Clearly over, not by a hair.
            if count > MAX_HALFTONE_DOTS + MAX_HALFTONE_DOTS / 50 {
                #[allow(clippy::cast_precision_loss)]
                let all = (area.area().abs() / (s * s)).max((MAX_HALFTONE_DOTS + 1) as f64);
                return Some(too_many(all, s, MAX_HALFTONE_DOTS));
            }
        }
    }
    None
}

/// About how many dots `h` makes, those the outline cuts included; past
/// `cap`, anything over it.
fn about(area: &Area, h: &Halftone, frame: &Frame, cap: usize) -> usize {
    let Ok(laid) = lay(area, h, frame) else {
        return cap + 1;
    };
    let Some(Laid {
        grid,
        bounds: (_, y0, _, y1),
        ..
    }) = laid
    else {
        return 0;
    };
    let (s, r) = (grid.s, h.largest.min(h.dot_limit()) / 2.0);
    let mut scan = Scan::new(area, &grid);
    let mut count = 0;
    for j in span(y0, y1, s) {
        #[allow(clippy::cast_precision_loss)]
        let y = j as f64 * s;
        // Lines across the widest dot's disc, lowest first.
        let rows = [-3.0, -2.0, -1.0, 0.0, 1.0, 2.0, 3.0]
            .map(|k| (r * k / 3.0, scan.row(y + r * k / 3.0)));
        let mut near: Vec<(f64, f64)> = rows
            .iter()
            .flat_map(|(_, row)| row.iter().map(|&(a, b)| (a - r, b + r)))
            .collect();
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut done = i64::MIN;
        for (a, b) in near {
            #[allow(clippy::cast_possible_truncation)]
            let (from, to) = ((a / s).ceil() as i64, (b / s).floor() as i64);
            for i in from.max(done.saturating_add(1))..=to {
                #[allow(clippy::cast_precision_loss)]
                let x = i as f64 * s;
                // Does this place's own dot, smaller along a fade, reach in?
                let own = h.size_at(frame.to_frame(grid.page(x, y))) / 2.0;
                if 2.0 * own >= MIN_DOT
                    && rows.iter().any(|(dy, row)| {
                        dy.abs() <= own && touches(row, x, (own * own - dy * dy).sqrt())
                    })
                {
                    count += 1;
                }
            }
            done = done.max(to);
        }
        if count > cap {
            break;
        }
    }
    count
}

/// Is `x` within `by` of one of a row's stretches?
fn touches(row: &[(f64, f64)], x: f64, by: f64) -> bool {
    let i = row.partition_point(|r| r.1 + by < x);
    row.get(i).is_some_and(|r| r.0 - by <= x)
}

/// `h` for a new fill of `area`: itself where it fits, else at the smallest
/// spacing that does, its sizes in proportion (#1055).
#[must_use]
pub fn fitting(area: &Area, h: &Halftone, frame: &Frame) -> Halftone {
    let at = |spacing: f64| {
        let k = spacing / h.spacing;
        Halftone {
            spacing,
            smallest: h.smallest * k,
            largest: h.largest * k,
            ..h.clone()
        }
    };
    // A little under the limit: the estimate can miss a sliver.
    let cap = MAX_HALFTONE_DOTS - MAX_HALFTONE_DOTS / 25;
    let room = |spacing: f64| about(area, &at(spacing), frame, cap) <= cap;
    if h.validate().is_err() || room(h.spacing) {
        return h.clone();
    }
    let (mut low, mut high) = (h.spacing, MAX_SPACING);
    while high - low > 0.05 {
        let mid = low.midpoint(high);
        if room(mid) {
            high = mid;
        } else {
            low = mid;
        }
    }
    at((high / 0.1).ceil() * 0.1)
}

/// How a machine layer cuts a halftone's dots out as holes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HoleRule {
    /// Between the drawn paths of two holes, and between a hole's and the
    /// outline, mm: what is to be kept, and what the machine takes of it.
    pub gap: f64,
    /// A dot narrower than this is left out, mm.
    pub least: f64,
}

/// The least hole the machine can be asked for when nothing says how wide
/// its cut is, mm. An estimate until a test cut (#1043).
const LEAST_HOLE: f64 = 0.3;
/// How much wider than the kerf a compensated hole must be, mm. An estimate.
const OVER_KERF: f64 = 0.1;
/// A drag knife's least hole, in blade offsets: smaller ones tear or can't
/// be weeded. An estimate.
const LEAST_IN_OFFSETS: f64 = 4.0;

/// The rule for holes on a layer with `op`, keeping `keep` mm of material.
/// `None` for an operation that doesn't cut holes.
#[must_use]
pub fn hole_rule(op: &Operation, keep: f64) -> Option<HoleRule> {
    match op {
        Operation::Cut(c) => {
            let kerf = c.kerf_width.max(0.0);
            // The burn takes half the kerf each side of the path, which
            // compensation has moved: out of the hole, or into the material.
            let taken = match c.compensation {
                Compensation::None => kerf,
                Compensation::Outside => 0.0,
                Compensation::Inside => 2.0 * kerf,
            };
            let least = if c.compensation != Compensation::None && kerf > 0.0 {
                kerf + OVER_KERF
            } else {
                LEAST_HOLE
            };
            Some(HoleRule {
                gap: keep + taken,
                least,
            })
        }
        Operation::DragKnife(k) => Some(HoleRule {
            gap: keep,
            least: (LEAST_IN_OFFSETS * k.blade_offset).max(MIN_DOT),
        }),
        _ => None,
    }
}

/// The holes of one region, as drawn (before kerf or blade offset). A line
/// pattern's are slots, and the counts are of slots.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Holes {
    /// One counter-clockwise loop for each hole or slot.
    pub loops: Vec<Loop>,
    /// Dots left out as too small to cut.
    pub small: usize,
    /// Dots left out to keep a solid edge.
    pub edge: usize,
    /// Holes cut smaller than the dot shown.
    pub smaller: usize,
}

/// The dots of `h` over `area` as holes: none closer than `rule.gap` to
/// another or to the outline. A line pattern's strips become slots that
/// stop `rule.gap` short of the outline and of every hole in the shape.
///
/// # Errors
/// [`Refused`] as [`dots`].
pub fn holes(area: &Area, h: &Halftone, frame: &Frame, rule: HoleRule) -> Result<Holes, Refused> {
    let mut out = Holes::default();
    if h.validate().is_err() {
        return Ok(out);
    }
    let limit = h.limit_with_gap(rule.gap);
    if limit < MIN_DOT {
        return Err(Refused::NoRoomForHoles);
    }
    let shown = h.dot_limit();
    let Some(Laid {
        grid,
        axes,
        bounds: (x0, y0, x1, y1),
    }) = lay(area, h, frame)?
    else {
        return Ok(out);
    };
    let s = grid.s;
    if h.pattern == DotPattern::Line {
        return slots(area, h, frame, &grid, (x0, y0, x1, y1), rule);
    }
    let mut tiles = Cutter::new(area, &grid, (x0, y0, x1, y1), false);
    // The machine goes back and forth: every other row runs the other way.
    let mut back = false;
    for j in span(y0, y1, s) {
        let row = out.loops.len();
        for i in span(x0, x1, s) {
            #[allow(clippy::cast_precision_loss)]
            let c = grid.page(i as f64 * s, j as f64 * s);
            let at = frame.to_frame(c);
            let d = h.size_within(at, limit);
            if d < MIN_DOT {
                continue;
            }
            let key = (j.div_euclid(tiles.size), i.div_euclid(tiles.size));
            let tile = tiles.tile(key);
            let inside = match &tile.part {
                None => tile.inside,
                Some(part) => part.contains(c),
            };
            // The circle round the dot, and the one inside it.
            let (far, near) = match h.pattern {
                DotPattern::Square => (d / 2.0 * SQRT_2, d / 2.0),
                DotPattern::Diamond => (d / 2.0, d / 2.0 / SQRT_2),
                DotPattern::Circle | DotPattern::Line => (d / 2.0, d / 2.0),
            };
            let outline = tile
                .near
                .iter()
                .map(|seg| seg.distance(c))
                .fold(f64::INFINITY, f64::min);
            // Not one the fill would show at all.
            if !inside && outline > far {
                continue;
            }
            let (shape, _) = dot(h.pattern, axes, c, d);
            let clear = inside
                && (outline >= far + rule.gap - 1e-9
                    || (outline >= near + rule.gap - 1e-9
                        && far > near
                        && tile.part.as_ref().is_some_and(|part| {
                            let grown = offset(&shape, rule.gap, Join::Round);
                            let kept = boolean(&grown, part, BoolOp::Intersect);
                            (kept.area() - grown.area()).abs() <= grown.area() * 1e-6
                        })));
            if !clear {
                out.edge += 1;
            } else if d < rule.least {
                out.small += 1;
            } else {
                if h.size_within(at, shown) > d + 1e-9 {
                    out.smaller += 1;
                }
                out.loops.extend(shape.loops);
                if out.loops.len() > MAX_HALFTONE_DOTS {
                    #[allow(clippy::cast_precision_loss)]
                    let all = (area.area().abs() / (s * s)).max(out.loops.len() as f64);
                    return Err(too_many(all, s, MAX_HALFTONE_DOTS).into());
                }
            }
        }
        turn_row(&mut out.loops[row..], &mut back);
    }
    Ok(out)
}

/// Reverse every other row that has anything in it.
fn turn_row(row: &mut [Loop], back: &mut bool) {
    if row.is_empty() {
        return;
    }
    if *back {
        row.reverse();
    }
    *back = !*back;
}

/// The dots of `h` over `area`, its frame `frame`.
///
/// # Errors
/// [`Refused`] over [`MAX_HALFTONE_DOTS`], or when no dot can be drawn.
pub fn dots(area: &Area, h: &Halftone, frame: &Frame) -> Result<Dots, Refused> {
    if h.validate().is_err() {
        return Ok(Dots::default());
    }
    if h.dot_limit() < MIN_DOT {
        return Err(Refused::NoRoom);
    }
    let Some(laid) = lay(area, h, frame)? else {
        return Ok(Dots::default());
    };
    if h.pattern != DotPattern::Line
        && let Some(over) = surely_over(area, h, frame, &laid)
    {
        return Err(over.into());
    }
    let Laid {
        grid,
        axes: (ux, uy),
        bounds: (x0, y0, x1, y1),
    } = laid;
    let s = grid.s;
    if h.pattern == DotPattern::Line {
        return lines(area, h, frame, &grid, (x0, y0, x1, y1));
    }
    let size_at = |p: Vec2| h.size_at(frame.to_frame(p));
    // Within this of its centre, any of the fill's dots may touch.
    let widest = h.largest / 2.0 * SQRT_2;
    let mut tiles = Cutter::new(area, &grid, (x0, y0, x1, y1), false);
    let mut out = Dots::default();
    let mut counted = 0_usize;
    for j in span(y0, y1, s) {
        for i in span(x0, x1, s) {
            #[allow(clippy::cast_precision_loss)]
            let (x, y) = (i as f64 * s, j as f64 * s);
            let c = grid.page(x, y);
            let d = size_at(c);
            if d < MIN_DOT {
                continue;
            }
            let key = (j.div_euclid(tiles.size), i.div_euclid(tiles.size));
            let tile = tiles.tile(key);
            // Nothing of the outline within its reach: wholly in or out. A
            // hole or letter smaller than the dot and lying in it is within
            // reach too. The reach is the circle round the shape, so it
            // holds however the shape stands.
            let reach = if h.pattern == DotPattern::Square {
                d / 2.0 * SQRT_2
            } else {
                d / 2.0
            };
            #[cfg(test)]
            let started = std::time::Instant::now();
            let crossed =
                tile.part.is_some() && tile.near.iter().any(|seg| seg.distance(c) <= reach);
            #[cfg(test)]
            probe::add("crossed?", 0, started, (tile.near.len(), 0));
            let inside = match &tile.part {
                None => tile.inside,
                Some(part) => !crossed && part.contains(c),
            };
            debug_assert!(reach <= widest + 1e-9);
            if inside {
                out.loops.extend(dot(h.pattern, (ux, uy), c, d).0.loops);
            } else if crossed {
                let (shape, _) = dot(h.pattern, (ux, uy), c, d);
                let Some(part) = &tile.part else { continue };
                #[cfg(test)]
                let started = std::time::Instant::now();
                let cut = boolean(&shape, part, BoolOp::Intersect);
                #[cfg(test)]
                probe::add(
                    "dot cut",
                    0,
                    started,
                    (part.edges().count(), cut.edges().count()),
                );
                if cut.is_empty() {
                    continue;
                }
                if h.whole_dots {
                    // Whole only: the cut took nothing off it.
                    if (cut.area() - shape.area()).abs() > shape.area() * 1e-6 {
                        continue;
                    }
                    out.loops.extend(shape.loops);
                } else if !keep_wide(cut, &mut out.loops) {
                    continue;
                }
            } else {
                continue;
            }
            out.ends.push(out.loops.len());
            counted += 1;
            if counted > MAX_HALFTONE_DOTS {
                // Say how many there would be: the area's share of places.
                #[allow(clippy::cast_precision_loss)]
                let all = (area.area().abs() / (s * s)).max(counted as f64);
                return Err(too_many(all, s, MAX_HALFTONE_DOTS).into());
            }
        }
        out.rows.push(out.ends.len());
    }
    out.count = counted;
    Ok(out)
}

/// The slice of a band that the row at `y` can touch.
fn row_of(part: &Area, grid: &Grid, y: f64) -> Option<Area> {
    let at = grid.gy.dot(grid.origin) + y;
    let reach = 0.6 * grid.s;
    let sides = [(grid.gy, at - reach), (grid.gy * -1.0, -(at + reach))];
    clip::keep(part, &sides, grid.s * 0.0137)
}

/// What of a cut strip lies between `a` and `b`, two points along its
/// middle: the straight-line clip, and `None` where only `boolean` can tell.
pub(crate) fn between(piece: &Area, a: Vec2, b: Vec2) -> Option<Area> {
    let along = (b - a).normalized(1e-9)?;
    let sides = [(along, along.dot(a)), (along * -1.0, -along.dot(b))];
    clip::keep(piece, &sides, TOUCH_NUDGE)
}

/// How far a side of [`between`] that can't be cut along is moved, mm.
const TOUCH_NUDGE: f64 = 1e-3;

/// The line pattern as slots: each row's strip, cut to the area drawn in by
/// `rule.gap`, so a solid rim is left round the outline and every hole.
fn slots(
    area: &Area,
    h: &Halftone,
    frame: &Frame,
    grid: &Grid,
    (x0, y0, x1, y1): (f64, f64, f64, f64),
    rule: HoleRule,
) -> Result<Holes, Refused> {
    let s = grid.s;
    let step = s / 2.0;
    let (limit, shown) = (h.limit_with_gap(rule.gap), h.dot_limit());
    let inner = offset(area, -rule.gap, Join::Round);
    let mut out = Holes::default();
    if inner.is_empty() {
        return Ok(out);
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let samples = (((x1 - x0) / step).ceil() as usize).max(1) + 2;
    let (start, end) = (x0 - s, x1 + s);
    #[allow(clippy::cast_precision_loss)]
    let each = (end - start) / samples as f64;
    let mut counted = 0_usize;
    let mut bands = Cutter::new(&inner, grid, (x0, y0, x1, y1), true);
    let mut back = false;
    for j in span(y0, y1, s) {
        let row = out.loops.len();
        let band = bands.tile((j.div_euclid(TILE), 0));
        let Some(part) = &band.part else { continue };
        #[allow(clippy::cast_precision_loss)]
        let y = j as f64 * s;
        let slice = row_of(part, grid, y);
        let part = slice.as_ref().unwrap_or(part);
        if part.is_empty() {
            continue;
        }
        // (x, half width) along the row: where the slot is wide enough to
        // cut, and where it shows but isn't.
        let mut run: Vec<(f64, f64)> = Vec::new();
        let mut narrow: Option<(f64, f64)> = None;
        let mut cut_smaller = false;
        for k in 0..=samples + 1 {
            #[allow(clippy::cast_precision_loss)]
            let x = start + each * k as f64;
            let at = frame.to_frame(grid.page(x, y));
            let w = if k <= samples {
                h.size_within(at, limit)
            } else {
                0.0
            };
            if w >= MIN_DOT && w < rule.least {
                let from = narrow.map_or(x, |n| n.0);
                narrow = Some((from, x));
            } else if let Some((from, to)) = narrow.take()
                && part.contains(grid.page(f64::midpoint(from, to), y))
            {
                out.small += 1;
            }
            if w >= rule.least {
                cut_smaller |= h.size_within(at, shown) > w + 1e-9;
                push_sample(&mut run, x, w);
                continue;
            }
            if run.len() > 1 {
                counted += run.len();
                if counted > MAX_HALFTONE_DOTS {
                    #[allow(clippy::cast_precision_loss)]
                    let all = (area.area().abs() / (s * step)).max(counted as f64);
                    return Err(too_many(all, s, MAX_HALFTONE_DOTS).into());
                }
                #[cfg(test)]
                let started = std::time::Instant::now();
                let cut = boolean(&strip(grid, &run, y), part, BoolOp::Intersect);
                #[cfg(test)]
                probe::add(
                    "strip cut",
                    0,
                    started,
                    (part.edges().count(), cut.edges().count()),
                );
                for l in cut.loops {
                    if l.area() <= 0.0 || sliver(&l) {
                        continue;
                    }
                    let (lo, hi) = l
                        .flatten(MIN_DOT)
                        .iter()
                        .map(|p| grid.local(*p).0)
                        .fold((f64::MAX, f64::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)));
                    if hi - lo < rule.least {
                        out.small += 1;
                        continue;
                    }
                    out.smaller += usize::from(cut_smaller);
                    out.loops.push(l);
                }
            }
            run.clear();
            cut_smaller = false;
        }
        turn_row(&mut out.loops[row..], &mut back);
    }
    Ok(out)
}

/// Add a point of a row's strip; points on a straight taper aren't needed.
fn push_sample(run: &mut Vec<(f64, f64)>, x: f64, w: f64) {
    if let [.., a, b] = run[..] {
        let at_b = a.1 + (w / 2.0 - a.1) * (b.0 - a.0) / (x - a.0);
        if (at_b - b.1).abs() < 1e-4 {
            run.pop();
        }
    }
    run.push((x, w / 2.0));
}

/// The strip along row `y` through `run`'s points.
fn strip(grid: &Grid, run: &[(f64, f64)], y: f64) -> Area {
    polygon(
        run.iter()
            .map(|(x, w)| grid.page(*x, y - w))
            .chain(run.iter().rev().map(|(x, w)| grid.page(*x, y + w)))
            .collect(),
    )
}

/// The line pattern: a strip along each grid row, as wide as the tone there.
fn lines(
    area: &Area,
    h: &Halftone,
    frame: &Frame,
    grid: &Grid,
    (x0, y0, x1, y1): (f64, f64, f64, f64),
) -> Result<Dots, Refused> {
    let s = grid.s;
    let step = s / 2.0;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let samples = if h.tone == Tone::Even {
        1
    } else {
        (((x1 - x0) / step).ceil() as usize).max(1) + 2
    };
    #[allow(clippy::cast_possible_truncation)]
    let rows = (y0 / s).floor() as i64..=(y1 / s).ceil() as i64;
    let mut out = Dots::default();
    let mut counted = 0_usize;
    // The area cut to a band of rows, so a strip meets only the outline near.
    let mut bands = Cutter::new(area, grid, (x0, y0, x1, y1), true);
    for j in rows {
        let band = bands.tile((j.div_euclid(TILE), 0));
        let Some(part) = &band.part else { continue };
        #[allow(clippy::cast_precision_loss)]
        let y = j as f64 * s;
        let slice = row_of(part, grid, y);
        let part = slice.as_ref().unwrap_or(part);
        if part.is_empty() {
            continue;
        }
        // (x, half width) along the row.
        let mut run: Vec<(f64, f64)> = Vec::new();
        let (start, end) = (x0 - s, x1 + s);
        #[allow(clippy::cast_precision_loss)]
        let each = (end - start) / samples as f64;
        for k in 0..=samples + 1 {
            #[allow(clippy::cast_precision_loss)]
            let x = start + each * k as f64;
            let w = if k <= samples {
                h.size_at(frame.to_frame(grid.page(x, y)))
            } else {
                0.0
            };
            if w >= MIN_DOT {
                push_sample(&mut run, x, w);
                continue;
            }
            if run.len() > 1 {
                counted += run.len();
                if counted > MAX_HALFTONE_DOTS {
                    #[allow(clippy::cast_precision_loss)]
                    let all = (area.area().abs() / (s * step)).max(counted as f64);
                    return Err(too_many(all, s, MAX_HALFTONE_DOTS).into());
                }
                #[cfg(test)]
                let started = std::time::Instant::now();
                let cut = boolean(&strip(grid, &run, y), part, BoolOp::Intersect);
                #[cfg(test)]
                probe::add(
                    "strip cut",
                    0,
                    started,
                    (part.edges().count(), cut.edges().count()),
                );
                if keep_wide(cut, &mut out.loops) {
                    out.ends.push(out.loops.len());
                    out.spines.push(
                        run.iter()
                            .map(|&(x, w)| (grid.page(x, y), 2.0 * w))
                            .collect(),
                    );
                }
            }
            run.clear();
        }
        out.rows.push(out.ends.len());
    }
    out.count = counted;
    Ok(out)
}

/// One region that is painted with a halftone.
#[derive(Debug)]
pub struct HalftoneArea<'a> {
    /// Its index in the regions, which are in document order.
    pub region: usize,
    /// What is painted: the region, or what knockouts leave of it.
    pub area: Area,
    pub halftone: &'a Halftone,
    pub frame: Frame,
}

/// The regions painted with a halftone, in document order, whatever their
/// layer: the canvas and every export take the same list, so the file's
/// limit ([`file_limit`]) picks the same regions everywhere.
pub fn painted<'a>(
    doc: &Document,
    regions: &[Region],
    fills: &'a [Option<RegionFill>],
    knocked: &[Option<Area>],
    replaced: &Replaced,
) -> Vec<HalftoneArea<'a>> {
    fills
        .iter()
        .enumerate()
        .take(regions.len())
        .filter_map(|(i, fill)| {
            let fill = fill.as_ref()?;
            let halftone = fill.halftone.as_deref()?;
            fill.painted()?;
            if replaced.regions.contains(&regions[i].key) {
                return None;
            }
            let (r, left) = replaced.pieces.painted(regions, i, knocked)?;
            locus_doc::regions::layer_of(doc, r)?;
            let frame = region_frame_at(r, halftone.frame_angle, halftone.frame_flip)?;
            Some(HalftoneArea {
                region: i,
                area: left.unwrap_or_else(|| crate::gradient_hatch::area_of(r)),
                halftone,
                frame,
            })
        })
        .collect()
}

/// The file's limit: given each halftone's dot count and spacing, in
/// document order, which of them go without their dots. A region that
/// doesn't fit in what is left is refused; a later, smaller one may still
/// fit. `None` in `made` is a region already over its own limit.
#[must_use]
pub fn file_limit(made: &[(Option<usize>, f64)]) -> Vec<Option<TooManyDots>> {
    let all: usize = made.iter().filter_map(|m| m.0).sum();
    let mut used = 0;
    made.iter()
        .map(|&(count, spacing)| {
            let count = count?;
            if used + count <= MAX_FILE_DOTS {
                used += count;
                None
            } else {
                // The spacing at which all of them would fit.
                Some(TooManyDots {
                    dots: all,
                    ..too_many(all as f64, spacing, MAX_FILE_DOTS)
                })
            }
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    pub(super) fn square_at(x: f64, y: f64, side: f64) -> Area {
        polygon(vec![
            Vec2::new(x, y),
            Vec2::new(x + side, y),
            Vec2::new(x + side, y + side),
            Vec2::new(x, y + side),
        ])
    }

    /// `outer` with `hole` taken out.
    fn holed(outer: &Area, hole: &Area) -> Area {
        boolean(outer, hole, BoolOp::Subtract)
    }

    fn frame_of(a: &Area) -> Frame {
        let pts: Vec<Vec2> = a
            .edges()
            .flat_map(|e| (0..=8).map(move |k| e.seg.at(f64::from(k) / 8.0)))
            .collect();
        Frame::fit(&pts, 0.0, false).unwrap()
    }

    fn made(a: &Area, h: &Halftone) -> Dots {
        dots(a, h, &frame_of(a)).unwrap()
    }

    fn even(pattern: DotPattern) -> Halftone {
        Halftone {
            pattern,
            tone: Tone::Even,
            angle: 0.0,
            spacing: 2.0,
            smallest: 0.0,
            largest: 1.0,
            ..Halftone::default()
        }
    }

    fn filled(d: &Dots) -> f64 {
        d.loops.iter().map(Loop::area).sum()
    }

    /// The least distance between the outlines of two different dots.
    fn closest(d: &Dots) -> f64 {
        let pts: Vec<Vec<Vec2>> = d.loops.iter().map(|l| l.flatten(0.002)).collect();
        let mut least = f64::MAX;
        for (i, a) in d.loops.iter().enumerate() {
            for (j, b) in pts.iter().enumerate() {
                if i != j {
                    for p in b {
                        for e in &a.edges {
                            least = least.min(e.seg.distance(*p));
                        }
                    }
                }
            }
        }
        least
    }

    #[test]
    fn no_pattern_touches_at_any_angle() {
        let a = square_at(0.0, 0.0, 12.0);
        for pattern in [
            DotPattern::Circle,
            DotPattern::Square,
            DotPattern::Diamond,
            DotPattern::Line,
        ] {
            for angle in [0.0, 15.0, 45.0, 90.0, 137.0] {
                let h = Halftone {
                    largest: 1.9,
                    angle,
                    ..even(pattern)
                };
                let d = made(&a, &h);
                assert!(d.loops.len() > 3, "{pattern:?} {angle}");
                assert!(closest(&d) >= 0.1 - 1e-3, "{pattern:?} {angle}");
            }
        }
    }

    #[test]
    fn upright_dots_never_touch_at_any_angle() {
        let a = square_at(0.0, 0.0, 14.0);
        for pattern in [DotPattern::Square, DotPattern::Diamond] {
            for tenth in 0..=36 {
                let angle = f64::from(tenth) * 2.5;
                let h = Halftone {
                    largest: 1.9,
                    angle,
                    ..even(pattern)
                };
                let d = made(&a, &h);
                assert!(d.loops.len() > 20, "{pattern:?} {angle}");
                assert!(closest(&d) >= 0.1 - 1e-3, "{pattern:?} {angle}");
                // Drawn at the limit, not smaller than need be.
                let widest = d
                    .loops
                    .iter()
                    .map(|l| {
                        let b = l.bbox().unwrap();
                        b.max.x - b.min.x
                    })
                    .fold(0.0, f64::max);
                assert!(
                    (widest - h.dot_limit().min(1.9)).abs() < 1e-6,
                    "{pattern:?} {angle}: {widest}"
                );
            }
        }
    }

    #[test]
    fn a_square_is_upright_in_the_frame_whatever_the_grid_does() {
        let a = square_at(0.0, 0.0, 12.0);
        for (pattern, corners) in [(DotPattern::Square, 1.0), (DotPattern::Diamond, 0.0)] {
            let h = Halftone {
                angle: 30.0,
                ..even(pattern)
            };
            // Turned with the frame by a quarter of a right angle.
            let turn: f64 = 22.5_f64.to_radians();
            let frame = Frame::fit(&[Vec2::ZERO, Vec2::new(12.0, 12.0)], turn, false).unwrap();
            let whole = Halftone {
                whole_dots: true,
                ..h
            };
            let d = dots(&a, &whole, &frame).unwrap();
            assert!(!d.loops.is_empty());
            for l in &d.loops {
                for e in &l.edges {
                    let v = (e.seg.at(1.0) - e.seg.at(0.0)).normalized(1e-9).unwrap();
                    // A side's angle from the frame: 0° or 90° for a square,
                    // 45° for a diamond.
                    let off = (v.y.atan2(v.x) - turn).rem_euclid(PI / 2.0);
                    let off = off.min(PI / 2.0 - off);
                    let want = if corners > 0.0 { 0.0 } else { PI / 4.0 };
                    assert!((off - want).abs() < 1e-6, "{pattern:?} {off}");
                }
            }
        }
    }

    #[test]
    fn a_fade_over_the_limit_still_runs_its_whole_length() {
        let h = Halftone {
            pattern: DotPattern::Square,
            ..Halftone::default()
        };
        let limit = 2.0 * std::f64::consts::FRAC_1_SQRT_2 - 0.1;
        assert!((h.dot_limit() - limit).abs() < 1e-12);
        let at = |x: f64| h.size_at(Vec2::new(x, 0.5));
        assert!((at(0.0) - limit).abs() < 1e-12);
        assert!((at(0.5) - (limit + 0.4) / 2.0).abs() < 1e-12);
        assert!((at(1.0) - 0.4).abs() < 1e-12);
    }

    #[test]
    fn a_hole_by_a_squares_corner_is_left_clear() {
        let outer = square_at(0.0, 0.0, 20.0);
        for angle in [45.0, 30.0] {
            let h = Halftone {
                angle,
                largest: 1.8,
                ..even(DotPattern::Square)
            };
            // The middle dot is at (10, 10), upright: a pinhole just inside
            // its corner, outside the circle of half its side.
            let half = h.dot_limit().min(1.8) / 2.0;
            let at = 10.0 + half - 0.09;
            let pin = square_at(at - 0.08, at - 0.08, 0.16);
            let d = made(&holed(&outer, &pin), &h);
            assert!(closest(&d) > 0.0);
            let centre = Vec2::new(at, at);
            for l in &d.loops {
                let pts = l.flatten(0.01);
                for p in &pts {
                    assert!(
                        (p.x - at).abs() > 0.079 || (p.y - at).abs() > 0.079,
                        "{angle}: {p:?}"
                    );
                }
            }
            let cut = d
                .loops
                .iter()
                .any(|l| l.area() < 0.0 && l.bbox().unwrap().min.distance(centre) < 0.2);
            assert!(cut, "{angle}: the pinhole is a hole in the dot");
        }
    }

    #[test]
    fn a_spacing_too_tight_for_any_upright_square_says_so() {
        let a = square_at(0.0, 0.0, 4.0);
        let h = Halftone {
            pattern: DotPattern::Square,
            spacing: 0.2,
            smallest: 0.05,
            largest: 0.1,
            ..Halftone::default()
        };
        assert!(h.validate().is_ok() && h.dot_limit() < MIN_DOT);
        assert_eq!(dots(&a, &h, &frame_of(&a)), Err(Refused::NoRoom));
        let square_on = Halftone { angle: 0.0, ..h };
        assert!(!made(&a, &square_on).loops.is_empty());
    }

    #[test]
    fn dots_are_real_shapes_cut_at_the_outline() {
        let a = square_at(0.0, 0.0, 20.0);
        let h = even(DotPattern::Circle);
        let d = made(&a, &h);
        // A dot in the middle is two arcs.
        let arcs = d
            .loops
            .iter()
            .filter(|l| l.edges.len() == 2 && l.edges.iter().all(|e| e.seg.is_arc()))
            .count();
        assert!(arcs >= 81, "{arcs}");
        // Nothing reaches outside, and the cut ones are there.
        assert!(d.loops.len() > arcs);
        for l in &d.loops {
            let b = l.bbox().unwrap();
            assert!(b.min.x > -1e-6 && b.max.x < 20.0 + 1e-6, "{b:?}");
        }
        let whole = made(
            &a,
            &Halftone {
                whole_dots: true,
                ..h
            },
        );
        assert_eq!(whole.loops.len(), arcs);
    }

    #[test]
    fn the_same_input_gives_the_same_dots_and_a_moved_shape_keeps_them() {
        let a = square_at(0.0, 0.0, 15.0);
        let h = Halftone {
            angle: 30.0,
            ..Halftone::default()
        };
        assert_eq!(made(&a, &h), made(&a, &h));
        let b = square_at(101.3, -47.9, 15.0);
        let (at_a, at_b) = (made(&a, &h), made(&b, &h));
        assert_eq!(at_a.loops.len(), at_b.loops.len());
        assert!((filled(&at_a) - filled(&at_b)).abs() < 1e-6);
    }

    #[test]
    fn holes_and_a_hole_smaller_than_a_dot_are_left_clear() {
        let outer = square_at(0.0, 0.0, 20.0);
        let h = Halftone {
            largest: 1.8,
            ..even(DotPattern::Circle)
        };
        // A large hole.
        let ring = holed(&outer, &square_at(5.0, 5.0, 10.0));
        let d = made(&ring, &h);
        for l in &d.loops {
            for p in l.flatten(0.01) {
                assert!(
                    !(p.x > 5.01 && p.x < 14.99 && p.y > 5.01 && p.y < 14.99),
                    "{p:?}"
                );
            }
        }
        // A hole that no edge of the dot crosses: the grid's middle dot is
        // at the frame's centre.
        let pin = holed(&outer, &square_at(9.8, 9.8, 0.4));
        let d = made(&pin, &h);
        let at_centre: Vec<&Loop> = d
            .loops
            .iter()
            .filter(|l| {
                let b = l.bbox().unwrap();
                ((b.min + b.max) * 0.5).distance(Vec2::new(10.0, 10.0)) < 0.5
            })
            .collect();
        assert_eq!(at_centre.len(), 2, "the dot and the hole in it");
        let area: f64 = at_centre.iter().map(|l| l.area()).sum();
        assert!((area - (PI * 0.81 - 0.16)).abs() < 1e-3, "{area}");
    }

    #[test]
    fn slivers_are_left_out() {
        // The outline cuts a column of dots 0.02 mm in from their edges.
        let h = even(DotPattern::Square);
        let a = square_at(0.0, 0.0, 9.0);
        let narrow = Area {
            loops: square_at(0.0, 0.0, 9.04).loops,
        };
        for area in [a, narrow] {
            for l in made(&area, &h).loops {
                let b = l.bbox().unwrap();
                assert!(b.max.x - b.min.x >= MIN_DOT && b.max.y - b.min.y >= MIN_DOT);
            }
        }
        assert!(sliver(&square_at(0.0, 0.0, 0.04).loops[0]));
        assert!(!sliver(&square_at(0.0, 0.0, 0.06).loops[0]));
    }

    #[test]
    fn lines_ignore_whole_dots_and_taper() {
        let a = square_at(0.0, 0.0, 20.0);
        let h = Halftone {
            pattern: DotPattern::Line,
            angle: 0.0,
            ..Halftone::default()
        };
        let d = made(&a, &h);
        assert!(d.loops.len() >= 9, "{}", d.loops.len());
        assert_eq!(
            d,
            made(
                &a,
                &Halftone {
                    whole_dots: true,
                    ..h
                }
            )
        );
        // Wider at the left than at the right.
        let b = d.loops[3].bbox().unwrap();
        let ys = |x: f64| {
            let v: Vec<f64> = d.loops[3]
                .flatten(0.01)
                .iter()
                .filter(|p| (p.x - x).abs() < 1e-6)
                .map(|p| p.y)
                .collect();
            v.iter().copied().fold(f64::MIN, f64::max) - v.iter().copied().fold(f64::MAX, f64::min)
        };
        assert!(ys(b.min.x) > ys(b.max.x), "{} {}", ys(b.min.x), ys(b.max.x));
    }

    #[test]
    fn the_file_limit_refuses_in_document_order() {
        let made = [
            (Some(MAX_FILE_DOTS - 10), 1.0),
            (Some(50), 1.0),
            (None, 1.0),
            (Some(10), 1.0),
            (Some(1), 1.0),
        ];
        let out = file_limit(&made);
        let refused: Vec<bool> = out.iter().map(Option::is_some).collect();
        assert_eq!(refused, [false, true, false, false, true]);
        let e = out[1].unwrap();
        assert_eq!(e.dots, MAX_FILE_DOTS + 51);
        assert!(e.fits > 1.0, "{}", e.fits);
    }

    #[test]
    fn too_many_dots_makes_none_and_says_what_fits() {
        let a = square_at(0.0, 0.0, 600.0);
        let h = even(DotPattern::Circle);
        let Err(Refused::TooMany(e)) = dots(&a, &h, &frame_of(&a)) else {
            panic!("over the limit");
        };
        assert!(e.dots > MAX_HALFTONE_DOTS);
        let fits = Halftone {
            spacing: e.fits,
            ..h.clone()
        };
        let ok = dots(&a, &fits, &frame_of(&a)).unwrap();
        assert!(ok.count <= MAX_HALFTONE_DOTS && ok.count > MAX_HALFTONE_DOTS / 2);
        // A huge box is refused without looking at every place.
        let huge = square_at(0.0, 0.0, 1.0e7);
        assert!(dots(&huge, &h, &frame_of(&huge)).is_err());
    }

    /// A made-up net of 3 mm bands, `cells` square holes a side, 50 mm apart:
    /// 1.8 m across and 5,200 edges at 36 (#1055). Much wider, and the grid
    /// over its box alone is refused at 2 mm, before any of this.
    fn net(cells: u32) -> Area {
        let mut area = square_at(0.0, 0.0, f64::from(cells) * 50.0 + 3.0);
        for i in 0..cells {
            for j in 0..cells {
                let hole = square_at(f64::from(i) * 50.0 + 3.0, f64::from(j) * 50.0 + 3.0, 47.0);
                let mut hole = hole.loops;
                area.loops.extend(hole.pop().map(|l| l.reversed()));
            }
        }
        area
    }

    /// A net as large as a traced drawing gets: 1.8 m across, 18 mm bands
    /// and about 50,000 edges, every hole's side wavy.
    fn wavy_net(cells: u32, pieces: u32, wave: f64, uneven: f64) -> Area {
        let cell = 1800.0 / f64::from(cells);
        let side = cell - 18.0;
        let mut area = square_at(0.0, 0.0, 1800.0 + 18.0);
        for i in 0..cells {
            for j in 0..cells {
                let c = [
                    Vec2::new(f64::from(i) * cell + 18.0, f64::from(j) * cell + 18.0),
                    Vec2::new(side, 0.0),
                    Vec2::new(0.0, side),
                ];
                let corners = [c[0], c[0] + c[1], c[0] + c[1] + c[2], c[0] + c[2]];
                let mut points = Vec::new();
                for k in 0..4 {
                    let (a, b) = (corners[k], corners[(k + 1) % 4]);
                    let out = (b - a).perp() * (wave / side);
                    for n in 0..pieces {
                        // Steps from very short to long.
                        let slid = uneven * (f64::from(n) * 2.4).sin() * 0.49;
                        let t = (f64::from(n) + slid) / f64::from(pieces);
                        points.push(a.lerp(b, t) + out * (t * 16.0 * PI).sin());
                    }
                }
                let mut hole = polygon(points).loops;
                area.loops.extend(hole.pop().map(|l| l.reversed()));
            }
        }
        area
    }

    /// Where the time goes on a detailed region: `cargo test --release -p
    /// locus-export wavy_net_split -- --ignored --nocapture`.
    #[test]
    #[ignore = "timing, run by hand"]
    fn wavy_net_split() {
        for (cells, pieces, wave, uneven) in
            [(14, 64, 2.0, 0.0), (14, 64, 6.0, 0.0), (5, 500, 6.0, 1.0)]
        {
            let area = wavy_net(cells, pieces, wave, uneven);
            let frame = frame_of(&area);
            let fits = fitting(&area, &Halftone::default(), &frame);
            println!(
                "{} edges, {cells} cells, wave {wave}, spacing {}",
                area.edges().count(),
                fits.spacing
            );
            let lines = Halftone {
                pattern: DotPattern::Line,
                ..fits.clone()
            };
            for (what, h) in [("dots", &fits), ("lines", &lines)] {
                probe::take();
                let start = std::time::Instant::now();
                let made = dots(&area, h, &frame).map(|d| d.count);
                let all = start.elapsed();
                println!("{what}: {all:?}, {made:?}");
                let mut known = std::time::Duration::ZERO;
                for ((name, level), (time, calls, into, out)) in probe::take() {
                    known += time;
                    println!(
                        "  {name} level {level}: {time:?}, {calls} calls, \
                         edges in {into}, out {out}"
                    );
                }
                println!("  the rest: {:?}", all.saturating_sub(known));
            }
        }
    }

    /// A rough star with holes, from `seed`.
    pub(super) fn rough(seed: u64) -> Area {
        let mut state = seed;
        let mut next = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            f64::from(u32::try_from(state >> 40).unwrap()) / f64::from(1_u32 << 24)
        };
        let ring = |c: Vec2, r: f64, n: u32, next: &mut dyn FnMut() -> f64| {
            polygon(
                (0..n)
                    .map(|k| {
                        let a = 2.0 * PI * f64::from(k) / f64::from(n);
                        c + Vec2::from_angle(a) * (r * (0.5 + 0.5 * next()))
                    })
                    .collect(),
            )
        };
        let mut area = ring(Vec2::ZERO, 200.0, 90, &mut next);
        for c in [Vec2::new(30.0, 20.0), Vec2::new(-40.0, -25.0)] {
            let hole = ring(c, 20.0, 12, &mut next);
            area = holed(&area, &hole);
        }
        area
    }

    #[test]
    fn a_tile_cut_by_halves_is_the_one_cut_from_the_whole_region() {
        for seed in 1..=4 {
            let area = rough(seed);
            let h = Halftone {
                spacing: 2.0,
                ..Halftone::default()
            };
            let laid = lay(&area, &h, &frame_of(&area)).unwrap().unwrap();
            let (grid, s) = (&laid.grid, laid.grid.s);
            let (x0, y0, x1, y1) = laid.bounds;
            let mut cutter = Cutter::new(&area, grid, laid.bounds, false);
            let side = cutter.size as f64 * s;
            for row in (y0 / side).floor() as i64..=(y1 / side).floor() as i64 {
                for col in (x0 / side).floor() as i64..=(x1 / side).floor() as i64 {
                    let made = cutter.tile((row, col));
                    let (tx, ty) = (col as f64 * side, row as f64 * side);
                    let rect = grid.rect(tx - s, ty - s, tx + side + s, ty + side + s);
                    let whole = boolean(&area, &rect, BoolOp::Intersect);
                    match &made.part {
                        Some(part) => {
                            assert!((part.area() - whole.area()).abs() < 1e-6, "{row} {col}");
                        }
                        None => {
                            let all = if made.inside { rect.area() } else { 0.0 };
                            assert!((all - whole.area()).abs() < 1e-6, "{row} {col}");
                        }
                    }
                }
            }
        }
    }

    thread_local! {
        /// Cut every tile and band from the whole region, as before #1055.
        pub(super) static OLD_CUT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    pub(super) fn old_cut(c: &Cutter<'_>, key: (i64, i64)) -> Tile {
        let (area, grid, s) = (c.area, c.grid, c.grid.s);
        #[allow(clippy::cast_precision_loss)]
        let (tx, ty) = ((key.1 * c.size) as f64 * s, (key.0 * c.size) as f64 * s);
        #[allow(clippy::cast_precision_loss)]
        let side = c.size as f64 * s;
        let (ly, hy) = (ty - s, ty + side + s);
        if let Some((x0, x1)) = c.across {
            let rect = grid.rect(x0 - s, ly, x1 + s, hy);
            return Tile {
                near: Vec::new(),
                part: Some(boolean(area, &rect, BoolOp::Intersect)),
                inside: false,
            };
        }
        let (lx, hx) = (tx - s, tx + side + s);
        let mid = grid.page((lx + hx) / 2.0, (ly + hy) / 2.0);
        let reach = (hx - lx) / 2.0 * SQRT_2;
        let near: Vec<Seg> = area
            .edges()
            .filter(|e| e.seg.distance(mid) <= reach)
            .map(|e| e.seg)
            .collect();
        if near.is_empty() {
            Tile {
                near,
                part: None,
                inside: area.contains(mid),
            }
        } else {
            Tile {
                near,
                part: Some(boolean(area, &grid.rect(lx, ly, hx, hy), BoolOp::Intersect)),
                inside: false,
            }
        }
    }

    fn old<T>(f: impl FnOnce() -> T) -> T {
        OLD_CUT.set(true);
        let out = f();
        OLD_CUT.set(false);
        out
    }

    /// A loop's area, length and box.
    fn measure(l: &Loop) -> (f64, f64, [f64; 4]) {
        let tol = locus_geom::EXPORT_TOL;
        let b = l
            .flatten(tol / 4.0)
            .iter()
            .fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, p| {
                [b[0].min(p.x), b[1].min(p.y), b[2].max(p.x), b[3].max(p.y)]
            });
        let length = l.edges.iter().map(|e| e.seg.length()).sum();
        (l.area(), length, b)
    }

    fn same_loops(new: &[Loop], was: &[Loop], what: &str) {
        let tol = locus_geom::EXPORT_TOL;
        assert_eq!(new.len(), was.len(), "{what}");
        for (i, (a, b)) in new.iter().zip(was).enumerate() {
            let ((area, length, box_a), (other, _, box_b)) = (measure(a), measure(b));
            assert!(
                (area - other).abs() <= tol * length,
                "{what} {i}: {area} {other}"
            );
            for (p, q) in box_a.iter().zip(box_b) {
                assert!((p - q).abs() <= tol, "{what} {i}: {box_a:?} {box_b:?}");
            }
        }
    }

    #[test]
    fn the_dots_lines_and_holes_are_those_cut_from_the_whole_region() {
        for seed in 1..=4 {
            let area = rough(seed);
            let frame = frame_of(&area);
            let circles = Halftone::default();
            let squares = Halftone {
                pattern: DotPattern::Square,
                angle: 30.0,
                largest: 1.3,
                ..Halftone::default()
            };
            let lines = Halftone {
                pattern: DotPattern::Line,
                ..Halftone::default()
            };
            for h in [&circles, &squares, &lines] {
                let what = format!("{seed} {:?}", h.pattern);
                let new = dots(&area, h, &frame).unwrap();
                let was = old(|| dots(&area, h, &frame)).unwrap();
                assert!(new.count > 0, "{what}");
                assert_eq!((new.count, &new.ends), (was.count, &was.ends), "{what}");
                same_loops(&new.loops, &was.loops, &what);
            }
            let rule = HoleRule {
                gap: 0.5,
                least: 0.3,
            };
            for h in [&circles, &lines] {
                let what = format!("{seed} holes {:?}", h.pattern);
                let new = holes(&area, h, &frame, rule).unwrap();
                let was = old(|| holes(&area, h, &frame, rule)).unwrap();
                assert!(!new.loops.is_empty(), "{what}");
                assert_eq!(
                    (new.small, new.edge, new.smaller),
                    (was.small, was.edge, was.smaller),
                    "{what}"
                );
                same_loops(&new.loops, &was.loops, &what);
            }
        }
    }

    #[test]
    fn rows_are_counted_near_the_smallest_spacing() {
        let area = square_at(0.0, 0.0, 100.0);
        let frame = frame_of(&area);
        let even = |spacing: f64, size: f64| Halftone {
            spacing,
            smallest: size,
            largest: size,
            tone: Tone::Even,
            ..Halftone::default()
        };
        let made = dots(&area, &even(0.35, 0.25), &frame);
        assert!(matches!(made, Err(Refused::TooMany(_))), "{made:?}");
        let h = fitting(&area, &even(MIN_SPACING, 0.1), &frame);
        assert!(h.spacing > MIN_SPACING);
    }

    #[test]
    fn a_huge_net_is_refused_before_any_dot_is_made() {
        let area = net(36);
        let h = Halftone::default();
        let start = std::time::Instant::now();
        let made = dots(&area, &h, &frame_of(&area));
        assert!(matches!(made, Err(Refused::TooMany(_))), "{made:?}");
        // Generous: it took minutes before.
        assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    }

    #[test]
    fn a_region_that_fits_is_not_refused() {
        // A frame 600 mm across: more grid places than the limit, and just
        // under 50,000 dots.
        let area = holed(&square_at(0.0, 0.0, 600.0), &square_at(88.0, 88.0, 424.0));
        for whole_dots in [false, true] {
            let h = Halftone {
                tone: Tone::Even,
                angle: 0.0,
                whole_dots,
                ..Halftone::default()
            };
            assert!(dots(&area, &h, &frame_of(&area)).is_ok(), "{whole_dots}");
        }
    }

    #[test]
    fn a_new_halftone_on_a_huge_region_starts_at_a_spacing_that_fits() {
        let small = square_at(0.0, 0.0, 100.0);
        let new = Halftone::default();
        assert_eq!(fitting(&small, &new, &frame_of(&small)), new);
        let large = net(36);
        let frame = frame_of(&large);
        let h = fitting(&large, &new, &frame);
        assert!(h.spacing > 2.0, "{}", h.spacing);
        assert!((h.largest / h.spacing - 0.8).abs() < 1e-9);
        assert!((h.smallest / h.spacing - 0.2).abs() < 1e-9);
        let made = dots(&large, &h, &frame).unwrap();
        // Not far above the smallest that fits.
        assert!(made.count > MAX_HALFTONE_DOTS / 2, "{}", made.count);
    }

    /// Timings for the ticket: `cargo test --release -p locus-export
    /// huge_net_timings -- --ignored --nocapture`.
    #[test]
    #[ignore = "timing, run by hand"]
    fn huge_net_timings() {
        let area = net(36);
        let frame = frame_of(&area);
        let time = |what: &str, h: &Halftone| {
            let start = std::time::Instant::now();
            let made = dots(&area, h, &frame);
            let took = start.elapsed();
            println!("{what}: {took:?}, {:?}", made.map(|d| d.count));
        };
        time("2 mm, refused", &Halftone::default());
        let start = std::time::Instant::now();
        let fits = fitting(&area, &Halftone::default(), &frame);
        println!("fitting: {:?}, spacing {}", start.elapsed(), fits.spacing);
        time("circles just under the limit", &fits);
        // The finest a drag still shows live (20,000 by area).
        let spacing = (area.area() / 20_000.0).sqrt();
        let k = spacing / 2.0;
        let live = Halftone {
            spacing,
            smallest: 0.4 * k,
            largest: 1.6 * k,
            ..Halftone::default()
        };
        time("one frame of a live drag", &live);
        // What a click on Halftone does: fit, then the canvas's dots.
        let start = std::time::Instant::now();
        let again = fitting(&area, &Halftone::default(), &frame);
        let made = dots(&area, &again, &frame).map(|d| d.count);
        println!("the click as a whole: {:?}, {made:?}", start.elapsed());
        let pattern = DotPattern::Line;
        time(
            "lines",
            &Halftone {
                pattern,
                ..fits.clone()
            },
        );
        let start = std::time::Instant::now();
        let rule = HoleRule {
            gap: 0.5,
            least: 0.3,
        };
        let made = holes(&area, &fits, &frame, rule).map(|h| h.loops.len());
        println!("holes: {:?}, {made:?}", start.elapsed());
    }
}

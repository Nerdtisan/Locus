// SPDX-License-Identifier: AGPL-3.0-or-later
//! Regions and booleans in the canvas (SPEC §6.3; #122, #124).
//!
//! Regions (the faces `locus-region` finds after each solve) are shaded on
//! hover and selected by clicking inside them, holes respected, alongside
//! entity selection. Booleans are made with a Fusion-style "combine": the
//! selected regions' whole shapes (#706) become the targets, the user clicks
//! the shapes to use on them, sees
//! the result previewed, and applies it as one `AddBoolean` command. Recipe
//! results are drawn filled and outlined in their own colour, and the Regions
//! panel lists recipes to edit or delete.

use crate::hit::Mods;
use crate::render::{CASING_PT, FULL_LOOK_MAX, HALO_PT, HOVER_W, Palette, SELECTED_W};
use crate::state::AppState;
use crate::view::View;
use egui::{Color32, Mesh, Painter, Pos2, Rect, Stroke, Ui};
use locus_doc::boolean::Idle;
use locus_doc::recipe::RecipeKind;
use locus_doc::shapes::Shapes;
use locus_doc::{Boolean, BooleanId, Command, EntityId, LayerId};
use locus_geom::Vec2;
use locus_region::{Area, BoolOp, Loop, Region, RegionKey};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::Arc;

/// Screen-space flatness for fills and outlines, in points.
pub(crate) const FLAT_PT: f64 = 0.25;

/// The hatch on the canvas: the scene it is for, its lines.
type Hatch = (u64, Arc<Vec<HatchShown>>);

/// One region's gradient hatch on the canvas.
pub(crate) struct HatchShown {
    pub(crate) key: RegionKey,
    op: locus_doc::Operation,
    /// Lines: Always.
    always: bool,
    /// The region's bounds: its label stays inside what shows of them.
    bbox: locus_geom::Aabb,
    /// The closest spacing, mm: lines closer than ~2 px fade to a tint.
    spacing: f64,
    /// Each line, and whether the gradient under it is light (drawn dark).
    pub(crate) lines: Vec<(Vec2, Vec2, bool)>,
    /// Too dense to make (#620): no lines, and every view says so.
    pub(crate) too_dense: Option<locus_export::gradient_hatch::TooDense>,
}

/// A combine in progress: targets fixed, tools being picked.
#[derive(Debug, Clone)]
pub(crate) struct Combine {
    pub op: BoolOp,
    pub targets: Vec<RegionKey>,
    pub tools: BTreeSet<RegionKey>,
    /// The recipe being edited, if this combine edits one.
    pub editing: Option<BooleanId>,
    /// The regions selected when it was started, which `targets` grew from
    /// (#706). Empty once the sides are what the user made them otherwise.
    pub from: BTreeSet<RegionKey>,
}

/// Region selection and boolean tool state. UI only, never in the document.
#[derive(Debug, Default)]
pub(crate) struct RegionUi {
    pub selected: BTreeSet<RegionKey>,
    pub hover: Option<RegionKey>,
    pub combine: Option<Combine>,
    /// The boolean whose row was clicked, with the regions that click
    /// selected. Read it through [`AppState::lit_boolean`]: the row is lit
    /// only while those are still what is selected (#878).
    pub focus: Option<(BooleanId, BTreeSet<RegionKey>)>,
    /// Boolean picks take single regions, not whole shapes (#706).
    pub single: bool,
    /// The document's shapes, and the booleans that cut nothing away, each
    /// for the scene it was worked out on.
    shapes: RefCell<Option<(u64, Arc<Shapes>)>>,
    /// The shaded look of the selected regions and their total area, each
    /// for what it was worked out on (#817): "Select all regions" on a trace
    /// is thousands, and a frame that changed nothing reuses them.
    shade: RefCell<Option<Shade>>,
    /// The view of the last frame that drew the shade: while it moves, the
    /// kept shade follows it instead of being worked out again (#832).
    seen: std::cell::Cell<Option<[u64; 3]>>,
    area: RefCell<Option<(u64, f64)>>,
    idle: RefCell<Option<(u64, Arc<BTreeSet<BooleanId>>)>>,
    /// The booleans Fill over holes has something to cover (#1060).
    fillable: RefCell<Option<(u64, Arc<BTreeSet<BooleanId>>)>>,
    /// How many things each side of each boolean was picked as (#1063).
    counts: RefCell<Option<(u64, Arc<PickedCounts>)>>,
    /// Why each boolean that isn't following its shapes can't (#708).
    unfollowable: RefCell<Option<(u64, Arc<Unfollowables>)>>,
}

/// The selected regions' shaded look, in screen points for the view it was
/// built at.
#[derive(Debug)]
struct Shade {
    sig: u64,
    view: View,
    mesh: Arc<Mesh>,
}

type PickedCounts = std::collections::BTreeMap<BooleanId, (usize, usize)>;

type Unfollowables = std::collections::BTreeMap<BooleanId, locus_doc::follow::Unfollowable>;

impl RegionUi {
    /// A click on a region (or empty space): the entity-selection rules.
    pub fn click(&mut self, hit: Option<&RegionKey>, mods: Mods) {
        match (hit, mods) {
            (None, m) if m.add || m.toggle => {}
            (None, _) => self.selected.clear(),
            (Some(k), m) if m.toggle => {
                if !self.selected.remove(k) {
                    self.selected.insert(k.clone());
                }
            }
            (Some(k), m) if m.add => {
                self.selected.insert(k.clone());
            }
            (Some(k), _) => {
                self.selected.clear();
                self.selected.insert(k.clone());
            }
        }
    }
}

/// The op's name for buttons and labels.
pub(crate) fn op_name(op: BoolOp) -> &'static str {
    match op {
        BoolOp::Union => "Union",
        BoolOp::Subtract => "Subtract",
        BoolOp::Intersect => "Intersect",
    }
}

/// What each side of a boolean is (#592): the targets, then the tools.
fn sides(op: BoolOp) -> (&'static str, &'static str) {
    match op {
        BoolOp::Union => ("Shapes", "Add"),
        BoolOp::Subtract => ("Keep", "Cut away"),
        BoolOp::Intersect => ("Keep", "Only inside"),
    }
}

/// Why a boolean came out empty (#592).
/// Why a union of one thing can't be applied.
const NEEDS_A_SECOND: &str = "Union needs a second shape: click one to add it.";

fn empty_reason(op: BoolOp) -> &'static str {
    match op {
        BoolOp::Union => "Nothing left: the shapes have no area.",
        BoolOp::Subtract => "Nothing left: what you keep is entirely inside what you cut away.",
        BoolOp::Intersect => "The Intersect is empty: the shapes don't overlap.",
    }
}

/// A row whose controls move to the next line whole, never squeezed.
fn whole_controls(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.horizontal_wrapped(|ui| {
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        add(ui);
    });
}

/// The Follow shapes switch (#708).
const FOLLOW_TIP: &str = "On: the result follows the shapes you picked, even when you pull \
    them apart.\n\
    Off: it uses the areas it was made from, and stops while they don't exist.";

/// The Fill over holes switch (#870).
const FILL_OVER_TIP: &str = "On: the result covers closed shapes inside it that you didn't pick, \
    in fill and engraving.\n\
    Off: they are left out.\n\
    A shape with a fill of its own shows it either way. Holes on other layers aren't affected.";

/// Why it has nothing to switch on a boolean from an older file.
const FILL_OVER_UNKNOWN: &str = "What was picked for this boolean isn't stored: \
    Edit it and press Apply first.";

/// Why it has nothing to switch: no shape it could cover (#1060).
const FILL_OVER_NOTHING: &str = "There are no other shapes inside to fill.";

/// The same, of a Subtract that cuts something away.
const FILL_OVER_CUT: &str =
    "There are no other shapes inside to fill. The part you cut away stays empty.";

/// Why Fill over holes is greyed, if it is. A ticked box can always be
/// unticked; an older file's own reason comes first (#1060).
fn fill_over_blocked(
    knows: bool,
    ticked: bool,
    fillable: bool,
    cuts: bool,
) -> Option<&'static str> {
    if !knows {
        Some(FILL_OVER_UNKNOWN)
    } else if ticked || fillable {
        None
    } else if cuts {
        Some(FILL_OVER_CUT)
    } else {
        Some(FILL_OVER_NOTHING)
    }
}

/// Said on a row in place of a result, while a source is on a hidden layer
/// (#1063).
const LAYER_HIDDEN: &str = "The layer is hidden.";

/// Why a subtract changes nothing (#706).
const CUTS_NOTHING: &str = "Nothing is cut away: the two sides don't overlap.";

/// Said while setting up a subtract of what is already a hole (#1054).
const ALREADY_A_HOLE: &str =
    "This is already a hole in the shape you keep. Apply makes them one shape.";

/// What to click next while setting a boolean up (#602).
fn pick_prompt(op: BoolOp, picked: usize) -> &'static str {
    match (op, picked) {
        (BoolOp::Subtract, 0) => "Click what to cut away.",
        (BoolOp::Intersect, 0) => "Click the shapes to keep only what is inside them.",
        (BoolOp::Union, 0) => "Click shapes to add.",
        _ => "Click another to add it, or a picked one to drop it.",
    }
}

fn is_empty(area: &Area) -> bool {
    area.loops.is_empty()
}

fn with_alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

/// Colours of the region overlays, by theme.
pub(crate) struct Tints {
    pub(crate) hover: Color32,
    pub(crate) selected: Color32,
    pub(crate) target: Color32,
    pub(crate) tool: Color32,
    pub(crate) result: Color32,
}

impl Tints {
    /// The tints of the theme the canvas is drawn in, high contrast
    /// included: each is 3.2:1 or better against the canvas (4.7:1 in high
    /// contrast), which a test holds (#642).
    pub(crate) fn themed(ctx: &egui::Context, dark: bool) -> Self {
        Self::with(dark, crate::theme::high_contrast(ctx))
    }

    pub(crate) fn with(dark: bool, high: bool) -> Self {
        let rgb = Color32::from_rgb;
        match (dark, high) {
            (true, _) => Self {
                hover: rgb(240, 180, 40),
                selected: rgb(240, 120, 30),
                target: rgb(70, 130, 240),
                tool: rgb(230, 70, 70),
                result: rgb(45, 200, 190),
            },
            (false, false) => Self {
                hover: rgb(175, 131, 29),
                selected: rgb(216, 108, 27),
                target: rgb(70, 130, 240),
                tool: rgb(230, 70, 70),
                result: rgb(0, 140, 135),
            },
            (false, true) => Self {
                hover: rgb(144, 108, 24),
                selected: rgb(177, 88, 22),
                target: rgb(60, 111, 206),
                tool: rgb(204, 62, 62),
                result: rgb(0, 127, 122),
            },
        }
    }
}

/// Fill loops (non-zero rule, so holes stay open) with one scanline quad per
/// screen point row. egui only fills convex paths, and a sketch region is
/// rarely convex; this keeps the fill exact to a point without a
/// tessellation dependency.
fn fill(painter: &Painter, view: &View, rect: Rect, loops: &[Loop], colour: Color32) {
    fill_with(painter, view, rect, loops, &|_| colour, false);
}

/// [`fill`] with a colour per point (a gradient, #436): each span is cut
/// into pieces a few points wide, each in the colour at its middle.
fn fill_with(
    painter: &Painter,
    view: &View,
    rect: Rect,
    loops: &[Loop],
    colour_at: &dyn Fn(Vec2) -> Color32,
    varies: bool,
) {
    let mut mesh = Mesh::default();
    let refs: Vec<&Loop> = loops.iter().collect();
    fill_into(
        &mut mesh,
        view,
        rect,
        &refs,
        &mut Scratch::default(),
        colour_at,
        varies,
    );
    painter.add(mesh);
}

/// [`fill_with`] adding to `mesh`: several regions of one colour can share a
/// mesh (their quads keep their order, so see-through areas blend as when
/// drawn one by one).
/// `mesh`, built for `from`, moved and scaled to `to` (#832): the same
/// shape a whole-view change would draw, to the point's width.
fn carried(mesh: &Mesh, from: &View, to: &View, rect: Rect) -> Mesh {
    let k = to.pt_per_mm / from.pt_per_mm;
    let c = rect.center();
    let dx = (from.center.x - to.center.x) * to.pt_per_mm;
    let dy = -(from.center.y - to.center.y) * to.pt_per_mm;
    let mut out = mesh.clone();
    for v in &mut out.vertices {
        v.pos = Pos2::new(
            (f64::from(c.x) + (f64::from(v.pos.x - c.x)) * k + dx) as f32,
            (f64::from(c.y) + (f64::from(v.pos.y - c.y)) * k + dy) as f32,
        );
    }
    out
}

fn fill_into(
    mesh: &mut Mesh,
    view: &View,
    rect: Rect,
    loops: &[&Loop],
    sc: &mut Scratch,
    colour_at: &dyn Fn(Vec2) -> Color32,
    varies: bool,
) {
    const PIECE_PT: f32 = 3.0;
    spans_refs(
        view,
        rect,
        loops,
        sc,
        &mut |l, r, y| {
            if !varies {
                mesh.add_colored_rect(
                    Rect::from_min_max(Pos2::new(l, y - 0.5), Pos2::new(r, y + 0.5)),
                    colour_at(Vec2::ZERO),
                );
                return;
            }
            let mut a = l;
            while a < r {
                let b = (a + PIECE_PT).min(r);
                let mid = view.to_world(Pos2::new((a + b) / 2.0, y), rect);
                mesh.add_colored_rect(
                    Rect::from_min_max(Pos2::new(a, y - 0.5), Pos2::new(b, y + 0.5)),
                    colour_at(mid),
                );
                a = b;
            }
        },
        &mut 0,
    );
}

/// Diagonal stripes over `loops` (#602): a band of `colour` edged in
/// white, so a boolean's sides read over any fill, light or dark, and by
/// their direction (`slope` +1 or -1) as well as their colour.
fn stripes(
    painter: &Painter,
    view: &View,
    rect: Rect,
    loops: &[Loop],
    colour: Color32,
    slope: f32,
) {
    const PERIOD: f32 = 10.0;
    const BAND: f32 = 3.0;
    const EDGE: f32 = 1.5;
    let white = Color32::from_rgba_unmultiplied(255, 255, 255, 190);
    let mut mesh = Mesh::default();
    spans(view, rect, loops, &mut |l, r, y| {
        let shift = slope * y;
        let mut x0 = ((l + shift) / PERIOD).floor() * PERIOD - shift - PERIOD;
        while x0 < r {
            for (a, b, c) in [
                (x0, x0 + BAND, colour),
                (x0 + BAND, x0 + BAND + EDGE, white),
            ] {
                let (a, b) = (a.max(l), b.min(r));
                if b > a {
                    mesh.add_colored_rect(
                        Rect::from_min_max(Pos2::new(a, y - 0.5), Pos2::new(b, y + 0.5)),
                        c,
                    );
                }
            }
            x0 += PERIOD;
        }
    });
    painter.add(mesh);
}

/// Each screen row's inside spans of `loops` (non-zero rule), as
/// `(left, right, y)` in screen points, clipped to `rect`. Rows are found
/// in world space (f64) against the exact line and arc edges, so fills stay
/// exact at any zoom without flattening (#333, #338); only the clipped
/// spans are narrowed to screen points.
fn spans(view: &View, rect: Rect, loops: &[Loop], out: &mut dyn FnMut(f32, f32, f32)) {
    spans_counting(view, rect, loops, out, &mut 0);
}

/// [`spans`], counting the edge-against-row tests it made in `visits` (the
/// budget a test holds it to). Each row meets only the edges whose y range
/// reaches it, kept in a short active list, so the work follows rows plus
/// crossings, not rows times edges (#795). The spans are those of
/// [`spans_every_edge`], in the same order.
fn spans_counting(
    view: &View,
    rect: Rect,
    loops: &[Loop],
    out: &mut dyn FnMut(f32, f32, f32),
    visits: &mut usize,
) {
    let refs: Vec<&Loop> = loops.iter().collect();
    spans_refs(view, rect, &refs, &mut Scratch::default(), out, visits);
}

/// The buffers a scanline fill works in, kept between regions so drawing
/// hundreds of them a frame doesn't allocate hundreds of times (#795).
#[derive(Default)]
struct Scratch {
    pieces: Vec<Piece>,
    /// `(lowest, highest)` world y of each piece, a little wider than exact.
    ranges: Vec<(f64, f64)>,
    by_top: Vec<usize>,
    active: Vec<usize>,
    xs: Vec<(f64, i32)>,
}

/// What an edge contributes to a row: a line, or the part of an arc on one
/// side of the circle where y rises or falls steadily. Splitting arcs there
/// means a row finds its crossing with one square root, no trigonometry
/// (which costs several times more in the Windows build) (#795).
#[derive(Clone, Copy)]
enum Piece {
    Line {
        a: Vec2,
        b: Vec2,
    },
    Arc {
        cx: f64,
        cy: f64,
        r: f64,
        /// The right-hand side of the circle (else the left).
        right: bool,
        dw: i32,
        lo: f64,
        hi: f64,
        lo_in: bool,
        hi_in: bool,
    },
    /// Anything odd (not finite): the plain test.
    Raw(locus_region::Seg),
}

impl Piece {
    fn cross(&self, y: f64, out: &mut Vec<(f64, i32)>) {
        match *self {
            Piece::Line { a, b } => {
                if (a.y <= y) != (b.y <= y) {
                    let x = a.x + (y - a.y) / (b.y - a.y) * (b.x - a.x);
                    out.push((x, if b.y > a.y { 1 } else { -1 }));
                }
            }
            Piece::Arc {
                cx,
                cy,
                r,
                right,
                dw,
                lo,
                hi,
                lo_in,
                hi_in,
            } => {
                let dy = y - cy;
                if dy.abs() >= r {
                    return;
                }
                if !((y > lo || (lo_in && y == lo)) && (y < hi || (hi_in && y == hi))) {
                    return;
                }
                let dx = (r * r - dy * dy).sqrt();
                out.push((if right { cx + dx } else { cx - dx }, dw));
            }
            Piece::Raw(seg) => crossings(&seg, y, out),
        }
    }
}

/// [`spans`] over borrowed loops, in caller-owned buffers.
fn spans_refs(
    view: &View,
    rect: Rect,
    loops: &[&Loop],
    sc: &mut Scratch,
    out: &mut dyn FnMut(f32, f32, f32),
    visits: &mut usize,
) {
    if !(view.pt_per_mm.is_finite() && view.pt_per_mm > 0.0) {
        let owned: Vec<Loop> = loops.iter().map(|l| (*l).clone()).collect();
        return spans_every_edge(view, rect, &owned, out);
    }
    let Some(bb) = loops
        .iter()
        .filter_map(|l| l.bbox())
        .reduce(locus_geom::Aabb::union)
    else {
        return;
    };
    let top = (view.to_screen(Vec2::new(0.0, bb.max.y), rect).y).max(rect.top());
    let bottom = (view.to_screen(Vec2::new(0.0, bb.min.y), rect).y).min(rect.bottom());
    if top.is_nan() || bottom.is_nan() || top >= bottom {
        return;
    }
    let cx = f64::from(rect.center().x);
    let to_x = |wx: f64| (cx + (wx - view.center.x) * view.pt_per_mm) as f32;
    // Wholly left or right of the view: every span would be clipped away.
    // (Edges left of the view still count for the winding inside it, so
    // only the region's whole width may be tested, never single edges.)
    if to_x(bb.max.x) < rect.left() || to_x(bb.min.x) > rect.right() {
        return;
    }
    // Every edge with its y range (world); rows run down the screen, so
    // world y falls. Edges stay in their original order, which is what the
    // crossings are gathered in (equal x keep it, as before); `by_top` is
    // only to find them.
    sc.pieces.clear();
    sc.ranges.clear();
    for e in loops.iter().flat_map(|l| &l.edges) {
        push_pieces(&e.seg, &mut sc.pieces, &mut sc.ranges);
    }
    sc.by_top.clear();
    sc.by_top.extend(0..sc.pieces.len());
    let ranges = &sc.ranges;
    sc.by_top
        .sort_by(|&a, &b| ranges[b].1.total_cmp(&ranges[a].1));
    sc.active.clear();
    let mut next = 0;
    let mut y = top.floor() + 0.5;
    while y < bottom {
        let wy = view.to_world(Pos2::new(rect.center().x, y), rect).y;
        // Edges whose top is at or above this row come in; those wholly
        // above it (below on screen) leave.
        while next < sc.by_top.len() && sc.ranges[sc.by_top[next]].1 >= wy {
            sc.active.push(sc.by_top[next]);
            next += 1;
        }
        let ranges = &sc.ranges;
        sc.active.retain(|&i| ranges[i].0 <= wy);
        sc.active.sort_unstable();
        sc.xs.clear();
        for &i in &sc.active {
            *visits += 1;
            sc.pieces[i].cross(wy, &mut sc.xs);
        }
        sc.xs.sort_by(|p, q| p.0.total_cmp(&q.0));
        let (mut w, mut start) = (0, 0.0);
        for &(x, dw) in &sc.xs {
            if w == 0 {
                start = x;
            }
            w += dw;
            if w == 0 {
                let l = to_x(start).max(rect.left());
                let r = to_x(x).min(rect.right());
                if r > l {
                    out(l, r, y);
                }
            }
        }
        y += 1.0;
    }
}

/// Add the pieces of `seg` and their y ranges (a little wider than exact, so
/// a row on an end still meets it).
fn push_pieces(seg: &locus_region::Seg, pieces: &mut Vec<Piece>, ranges: &mut Vec<(f64, f64)>) {
    use locus_region::Seg;
    use std::f64::consts::{FRAC_PI_2, TAU};
    let pad = |lo: f64, hi: f64, scale: f64| {
        let p = 1e-9 * (1.0 + scale);
        (lo - p, hi + p)
    };
    match *seg {
        Seg::Line { a, b } => {
            if a.y.is_finite() && b.y.is_finite() {
                let (lo, hi) = (a.y.min(b.y), a.y.max(b.y));
                ranges.push(pad(lo, hi, lo.abs().max(hi.abs())));
            } else {
                ranges.push((f64::NEG_INFINITY, f64::INFINITY));
            }
            pieces.push(Piece::Line { a, b });
        }
        Seg::Arc {
            center,
            radius,
            start,
            sweep,
        } => {
            if !(center.x.is_finite()
                && center.y.is_finite()
                && radius.is_finite()
                && start.is_finite()
                && sweep.is_finite())
            {
                pieces.push(Piece::Raw(*seg));
                ranges.push((f64::NEG_INFINITY, f64::INFINITY));
                return;
            }
            // No row meets these.
            if sweep == 0.0 || radius <= 0.0 {
                return;
            }
            // A turn or more is the whole circle.
            let span = sweep.abs().min(TAU);
            let ccw = sweep > 0.0;
            let (lo, hi) = if ccw {
                (start, start + span)
            } else {
                (start - span, start)
            };
            let y_at = |t: f64| center.y + radius * t.sin();
            let mut k = ((lo + FRAC_PI_2) / TAU).floor();
            while k * TAU - FRAC_PI_2 < hi {
                let base = k * TAU;
                for (right, b0, b1) in [
                    (true, base - FRAC_PI_2, base + FRAC_PI_2),
                    (false, base + FRAC_PI_2, base + 3.0 * FRAC_PI_2),
                ] {
                    let (t0, t1) = (lo.max(b0), hi.min(b1));
                    if t0 >= t1 {
                        continue;
                    }
                    // Angle order is arc order: start in, end out (or the
                    // other way for a clockwise arc).
                    let first_in = ccw && t0 == lo;
                    let last_in = !ccw && t1 == hi;
                    let (ya, yb) = (y_at(t0), y_at(t1));
                    let (ylo, yhi, lo_in, hi_in) = if right {
                        (ya, yb, first_in, last_in)
                    } else {
                        (yb, ya, last_in, first_in)
                    };
                    // y grows with the angle where cos > 0; reversed for a
                    // clockwise sweep.
                    let dw = if right == ccw { 1 } else { -1 };
                    ranges.push(pad(ylo, yhi, radius.abs() + center.y.abs()));
                    pieces.push(Piece::Arc {
                        cx: center.x,
                        cy: center.y,
                        r: radius,
                        right,
                        dw,
                        lo: ylo,
                        hi: yhi,
                        lo_in,
                        hi_in,
                    });
                }
                k += 1.0;
            }
        }
    }
}

/// The plain scanline: every row against every edge. Kept for a view the
/// sweep can't order, and as the oracle the tests hold [`spans`] to.
fn spans_every_edge(view: &View, rect: Rect, loops: &[Loop], out: &mut dyn FnMut(f32, f32, f32)) {
    let Some(bb) = loops
        .iter()
        .filter_map(Loop::bbox)
        .reduce(locus_geom::Aabb::union)
    else {
        return;
    };
    let top = (view.to_screen(Vec2::new(0.0, bb.max.y), rect).y).max(rect.top());
    let bottom = (view.to_screen(Vec2::new(0.0, bb.min.y), rect).y).min(rect.bottom());
    if top.is_nan() || bottom.is_nan() || top >= bottom {
        return;
    }
    let cx = f64::from(rect.center().x);
    let to_x = |wx: f64| (cx + (wx - view.center.x) * view.pt_per_mm) as f32;
    let mut xs: Vec<(f64, i32)> = Vec::new();
    let mut y = top.floor() + 0.5;
    while y < bottom {
        let wy = view.to_world(Pos2::new(rect.center().x, y), rect).y;
        xs.clear();
        for l in loops {
            for e in &l.edges {
                crossings(&e.seg, wy, &mut xs);
            }
        }
        xs.sort_by(|p, q| p.0.total_cmp(&q.0));
        let (mut w, mut start) = (0, 0.0);
        for &(x, dw) in &xs {
            if w == 0 {
                start = x;
            }
            w += dw;
            if w == 0 {
                let l = to_x(start).max(rect.left());
                let r = to_x(x).min(rect.right());
                if r > l {
                    out(l, r, y);
                }
            }
        }
        y += 1.0;
    }
}

/// Where `seg` crosses the horizontal line at world `y`: x and the
/// direction it crosses (+1 upwards, -1 downwards), for non-zero filling.
/// Ends are half-open, as for polygon edges, so shared vertices count once.
fn crossings(seg: &locus_region::Seg, y: f64, out: &mut Vec<(f64, i32)>) {
    use locus_region::Seg;
    use std::f64::consts::TAU;
    match *seg {
        Seg::Line { a, b } => {
            if (a.y <= y) != (b.y <= y) {
                let x = a.x + (y - a.y) / (b.y - a.y) * (b.x - a.x);
                out.push((x, if b.y > a.y { 1 } else { -1 }));
            }
        }
        Seg::Arc {
            center,
            radius,
            start,
            sweep,
        } => {
            let dy = y - center.y;
            if dy.abs() >= radius || sweep == 0.0 {
                return;
            }
            let dx = (radius * radius - dy * dy).sqrt();
            for x in [center.x + dx, center.x - dx] {
                let a = dy.atan2(x - center.x);
                let rel = if sweep > 0.0 {
                    (a - start).rem_euclid(TAU)
                } else {
                    (start - a).rem_euclid(TAU)
                };
                if rel < sweep.abs() {
                    // y grows with the angle where cos > 0; reversed for a
                    // clockwise sweep.
                    let up = (x - center.x) * sweep;
                    if up != 0.0 {
                        out.push((x, if up > 0.0 { 1 } else { -1 }));
                    }
                }
            }
        }
    }
}

pub(crate) fn outline(painter: &Painter, view: &View, rect: Rect, loops: &[Loop], stroke: Stroke) {
    let sag = FLAT_PT / view.pt_per_mm;
    for l in loops {
        let mut pts: Vec<Pos2> = l
            .flatten(sag)
            .into_iter()
            .map(|p| view.to_screen(p, rect))
            .collect();
        if let Some(&first) = pts.first() {
            pts.push(first);
            painter.add(egui::Shape::line(pts, stroke));
        }
    }
}

/// While drawing, the regions may be those from before the latest strokes
/// ([`locus_doc::Sketcher::regions_maybe_stale`]); every other reader gets
/// them as they are, worked out first if need be (#795).
struct PaintsStaleRegions<'a>(&'a std::cell::Cell<bool>);

impl<'a> PaintsStaleRegions<'a> {
    fn start(flag: &'a std::cell::Cell<bool>) -> Self {
        flag.set(true);
        Self(flag)
    }
}

impl Drop for PaintsStaleRegions<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

fn region_loops(r: &Region) -> Vec<Loop> {
    let mut v = vec![r.outer.clone()];
    v.extend(r.holes.iter().cloned());
    v
}

impl AppState {
    pub(crate) fn regions(&self) -> &[Region] {
        if self.doc.paint_accepts_stale_regions.get() {
            self.doc.sketcher.regions_maybe_stale().regions()
        } else {
            self.doc.sketcher.regions()
        }
    }

    /// How many regions can be selected (#1054), as the last picture has
    /// them: for the Browser's heading and the canvas description, which must not make a
    /// stroke's regions be worked out in the frame it is released in (#795).
    /// They follow when the regions are worked out ([`Self::finish_regions`]).
    pub(crate) fn region_count(&self) -> usize {
        // Counted one by one: what is hidden comes from the scene, which may
        // be of another moment than the regions and name ones now gone.
        let all = self.doc.sketcher.regions_maybe_stale().regions();
        let hidden = &self.doc.scene.replaced;
        if hidden.regions.is_empty() {
            all.len()
        } else {
            all.iter().filter(|r| !hidden.hides(&r.key)).count()
        }
    }

    /// The knockouts, as for [`Self::regions`].
    pub(crate) fn knocked_out_regions(&self) -> &[Option<locus_region::Area>] {
        if self.doc.paint_accepts_stale_regions.get() {
            self.doc.sketcher.regions_maybe_stale().knocked_out()
        } else {
            self.doc.sketcher.knocked_out()
        }
    }

    /// The paint order, as for [`Self::regions`].
    fn region_paint_order(&self) -> &[usize] {
        if self.doc.paint_accepts_stale_regions.get() {
            self.doc.sketcher.regions_maybe_stale().paint_order()
        } else {
            self.doc.sketcher.paint_order()
        }
    }

    /// The regions' fills, as for [`Self::regions`].
    pub(crate) fn region_fills_of_regions(&self) -> &[Option<locus_doc::region_fill::RegionFill>] {
        if self.doc.paint_accepts_stale_regions.get() {
            self.doc.sketcher.regions_maybe_stale().region_fills()
        } else {
            self.doc.sketcher.region_fills()
        }
    }

    /// The region under a world point. Regions are per layer (#457), so
    /// layers' regions may overlap: the active layer's wins, then the
    /// innermost. What a joined shape replaces is not there to be found
    /// (#1054), except while a boolean's sources are picked (#602).
    pub(crate) fn region_at(&self, w: Vec2) -> Option<RegionKey> {
        let doc = self.doc.sketcher.document();
        // The layer See the result shows (#597), else the active one.
        let active = self.seen_result().unwrap_or(self.doc.active_layer);
        let picking = self.selection.regions.combine.is_some();
        let replaced = &self.doc.scene.replaced;
        let face = self
            .regions()
            .iter()
            .filter(|r| r.contains(w) && (picking || !replaced.hides(&r.key)))
            .min_by(|a, b| {
                let off = |r: &Region| locus_doc::regions::layer_of(doc, r) != Some(active);
                off(a)
                    .cmp(&off(b))
                    .then(a.area().abs().total_cmp(&b.area().abs()))
            })
            .map(|r| r.key.clone())?;
        // Picking a boolean's sources takes the face itself.
        Some(if picking { face } else { self.piece_key(&face) })
    }

    /// The piece `k` is a face of, where lines a joined shape hides part
    /// faces (#870); not the joined shape's own body.
    fn piece(&self, k: &RegionKey) -> Option<&locus_doc::pieces::Piece> {
        let pieces = &self.doc.scene.replaced.pieces;
        pieces.of(k).filter(|p| p.own())
    }

    /// The whole shape of the piece `k` is a face of.
    pub(crate) fn piece_shape(&self, k: &RegionKey) -> Option<&Region> {
        self.piece(k).and_then(|p| p.shape.as_ref())
    }

    /// The one key a piece goes by, so a click anywhere on it is the same
    /// click.
    pub(crate) fn piece_key(&self, k: &RegionKey) -> RegionKey {
        self.piece(k)
            .map_or_else(|| k.clone(), |p| p.marked[0].clone())
    }

    /// The whole of a joined shape, as its row in Regions selects it: the
    /// result's areas and every part lines split its body into (#870).
    pub(crate) fn body_keys(&self, id: BooleanId) -> BTreeSet<RegionKey> {
        let doc = self.doc.sketcher.document();
        let results = self
            .regions()
            .iter()
            .filter(|r| locus_doc::boolean::result_of(doc, &r.key) == Some(id))
            .map(|r| r.key.clone());
        let parts = &self.doc.scene.replaced.pieces.list;
        results
            .chain(
                parts
                    .iter()
                    .filter(|p| p.part_of == Some(id) && p.own())
                    .map(|p| p.marked[0].clone()),
            )
            .collect()
    }

    /// The outline of the whole of what `k` names: its piece, else itself.
    pub(crate) fn piece_loops(&self, k: &RegionKey) -> Vec<Loop> {
        match self.piece(k) {
            Some(p) if p.faces.len() > 1 => {
                let faces = Area {
                    loops: p
                        .faces
                        .iter()
                        .filter_map(|f| self.region(f))
                        .flat_map(region_loops)
                        .collect(),
                };
                locus_region::boolean(&faces, &Area::default(), BoolOp::Union).loops
            }
            _ => self.region(k).map(region_loops).unwrap_or_default(),
        }
    }

    /// A region's fill as resolved for the canvas, Inspector and export
    /// alike (#457): stored, or kept from a region an edit split.
    pub(crate) fn resolved_fill(
        &self,
        k: &RegionKey,
    ) -> Option<locus_doc::region_fill::RegionFill> {
        let rs = self.regions();
        let i = rs.binary_search_by(|r| r.key.cmp(k)).ok()?;
        self.region_fills_of_regions().get(i).cloned().flatten()
    }

    /// A region's gradient (#436), its frame on the page and the fill's
    /// opacity, when its fill is on and has one.
    pub(crate) fn region_gradient(
        &self,
        r: &Region,
    ) -> Option<(
        locus_doc::gradient::Gradient,
        locus_doc::gradient::Frame,
        f64,
    )> {
        let f = self.resolved_fill(&r.key)?;
        f.painted()?;
        // A piece has one gradient across all of it (#870).
        let key = self.piece_key(&r.key);
        let r = self
            .piece(&r.key)
            .and_then(|p| p.shape.as_ref())
            .unwrap_or(r);
        // While a handle is dragged, the gradient it makes (#436).
        let g = match self.gradient_preview(&key) {
            Some(g) => g.clone(),
            None => *f.gradient?,
        };
        let frame = locus_doc::gradient::region_frame(r, &g)?;
        Some((g, frame, f.opacity))
    }

    /// A region's own fill (#451), at its opacity.
    pub(crate) fn region_fill(&self, r: &Region) -> Option<Color32> {
        let f = self.resolved_fill(&r.key)?;
        let [red, g, b] = f.painted()?;
        let a = (f.opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        Some(Color32::from_rgba_unmultiplied(red, g, b, a))
    }

    /// The colour a region's outline is drawn in: the layer colour of its
    /// first curve, the swatch a new fill starts from.
    pub(crate) fn region_layer_colour(&self, k: &RegionKey) -> [u8; 3] {
        let doc = self.doc.sketcher.document();
        self.region(k)
            .and_then(|r| r.outer.edges.first())
            .and_then(|e| doc.entity(EntityId::new(e.source)))
            .and_then(|e| doc.layer(e.layer))
            .map_or([128, 128, 128], |l| l.colour)
    }

    pub(crate) fn region(&self, k: &RegionKey) -> Option<&Region> {
        let rs = self.regions();
        rs.binary_search_by(|r| r.key.cmp(k)).ok().map(|i| &rs[i])
    }

    /// Drop selected or picked regions that no longer exist, and from the
    /// selection any that a joined shape now hides (#1054).
    pub(crate) fn retain_regions(&mut self) {
        let keys: BTreeSet<RegionKey> = self.regions().iter().map(|r| r.key.clone()).collect();
        let hidden = &self.doc.scene.replaced;
        let ui = &mut self.selection.regions;
        ui.selected.retain(|k| keys.contains(k) && !hidden.hides(k));
        let picking = ui.combine.is_some();
        if ui
            .hover
            .as_ref()
            .is_some_and(|k| !keys.contains(k) || !picking && hidden.hides(k))
        {
            ui.hover = None;
        }
        if let Some(c) = &mut ui.combine {
            c.tools.retain(|k| keys.contains(k));
        }
        if ui
            .focus
            .as_ref()
            .is_some_and(|(id, _)| self.doc.sketcher.document().boolean(*id).is_none())
        {
            ui.focus = None;
        }
    }

    /// The boolean whose row is lit: the one last clicked, while the
    /// selection is still what that click made it (#878). Selecting
    /// anything else puts it out, as for any selection.
    pub(crate) fn lit_boolean(&self) -> Option<BooleanId> {
        let (id, took) = self.selection.regions.focus.as_ref()?;
        (self.selection.items.is_empty() && *took == self.selection.regions.selected).then_some(*id)
    }

    /// A click on boolean `id`'s row: lights it and selects the joined
    /// shape, so it can be coloured where shapes lie over it (#870). A
    /// click on a lit row puts both out.
    pub(crate) fn pick_boolean_row(&mut self, id: BooleanId) {
        let lit = self.lit_boolean() == Some(id);
        self.clear_selection();
        if !lit {
            let body = self.body_keys(id);
            self.selection.regions.selected.clone_from(&body);
            self.selection.regions.focus = Some((id, body));
        }
    }

    /// The document's whole shapes (#706), kept until it changes.
    fn shapes(&self) -> Arc<Shapes> {
        let stamp = self.doc.scene_stamp;
        let mut kept = self.selection.regions.shapes.borrow_mut();
        match &*kept {
            // Regions wait for a drag to end, and so does this.
            Some((s, shapes)) if *s == stamp || self.tools.dragging => shapes.clone(),
            _ => {
                let shapes = Arc::new(self.doc.sketcher.shapes());
                *kept = Some((stamp, shapes.clone()));
                shapes
            }
        }
    }

    /// Whether `op`'s picks take whole shapes (#706), not single regions.
    fn picks_shapes(&self, op: BoolOp) -> bool {
        match op {
            BoolOp::Subtract | BoolOp::Union | BoolOp::Intersect => !self.selection.regions.single,
        }
    }

    /// The regions a click on `k` takes while a boolean is set up (#706):
    /// its whole shape, or only `k`.
    pub(crate) fn combine_pick(&self, k: &RegionKey) -> BTreeSet<RegionKey> {
        match &self.selection.regions.combine {
            Some(c) if self.picks_shapes(c.op) => {
                let taken = c.targets.iter().cloned().collect();
                self.shapes().pick(k, &taken)
            }
            _ => BTreeSet::from([k.clone()]),
        }
    }

    /// What `op` is done to, from the regions selected: their whole shapes,
    /// or only them.
    fn combine_targets(&self, op: BoolOp, from: &BTreeSet<RegionKey>) -> Vec<RegionKey> {
        if self.picks_shapes(op) {
            self.shapes().grow(from).into_iter().collect()
        } else {
            from.iter().cloned().collect()
        }
    }

    /// Whole shapes or single regions for boolean picks (#706). What is kept
    /// follows, while it is still what was selected; clicks made stay.
    pub(crate) fn set_single_areas(&mut self, single: bool) {
        self.selection.regions.single = single;
        if let Some(c) = &self.selection.regions.combine
            && !c.from.is_empty()
        {
            let targets = self.combine_targets(c.op, &c.from);
            if let Some(c) = &mut self.selection.regions.combine {
                c.targets = targets;
            }
        }
    }

    /// The stored booleans that cut nothing away because the sides are apart
    /// (#706). A hole cut again is as meant, and says nothing (#1054).
    fn idle_booleans(&self) -> Arc<BTreeSet<BooleanId>> {
        let stamp = self.doc.scene_stamp;
        let mut kept = self.selection.regions.idle.borrow_mut();
        match &*kept {
            Some((s, ids)) if *s == stamp || self.tools.dragging => ids.clone(),
            _ => {
                let s = &self.doc.sketcher;
                let ids: BTreeSet<BooleanId> = s
                    .document()
                    .booleans()
                    .iter()
                    .filter(|(_, b)| {
                        b.cuts_nothing(self.regions(), s.cut_out()) == Some(Idle::Apart)
                    })
                    .map(|(id, _)| *id)
                    .collect();
                let ids = Arc::new(ids);
                *kept = Some((stamp, ids.clone()));
                ids
            }
        }
    }

    /// The booleans with something Fill over holes could cover, worked out
    /// once per drawing change (#1060).
    fn fillable_booleans(&self) -> Arc<BTreeSet<BooleanId>> {
        let stamp = self.doc.scene_stamp;
        let mut kept = self.selection.regions.fillable.borrow_mut();
        match &*kept {
            Some((s, ids)) if *s == stamp || self.tools.dragging => ids.clone(),
            _ => {
                let ids = Arc::new(locus_doc::holes::fillable(
                    self.doc.sketcher.document(),
                    self.regions(),
                    self.region_fills_of_regions(),
                    &self.doc.sketcher.replaced().met,
                ));
                *kept = Some((stamp, ids.clone()));
                ids
            }
        }
    }

    /// What was picked for each boolean whose picks are stored, worked out
    /// once per drawing change (#1063).
    fn picked_counts(&self) -> Arc<PickedCounts> {
        let stamp = self.doc.scene_stamp;
        let mut kept = self.selection.regions.counts.borrow_mut();
        match &*kept {
            Some((s, counts)) if *s == stamp || self.tools.dragging => counts.clone(),
            _ => {
                let doc = self.doc.sketcher.document();
                let counts: PickedCounts = doc
                    .booleans()
                    .iter()
                    .filter_map(|(id, b)| Some((*id, b.picked_count(doc)?)))
                    .collect();
                let counts = Arc::new(counts);
                *kept = Some((stamp, counts.clone()));
                counts
            }
        }
    }

    /// The stored booleans that can't be set to follow their shapes, and
    /// why (#708).
    fn unfollowable(&self) -> Arc<Unfollowables> {
        let stamp = self.doc.scene_stamp;
        let mut kept = self.selection.regions.unfollowable.borrow_mut();
        match &*kept {
            Some((s, why)) if *s == stamp || self.tools.dragging => why.clone(),
            _ => {
                let doc = self.doc.sketcher.document();
                let mut off = doc.booleans().iter().filter(|(_, b)| b.follow.is_none());
                let mut why = Unfollowables::new();
                if let Some(first) = off.next() {
                    let shapes = self.shapes();
                    for (id, b) in std::iter::once(first).chain(off) {
                        if let Err(e) = locus_doc::follow::of(doc, self.regions(), &shapes, b) {
                            why.insert(*id, e);
                        }
                    }
                }
                let why = Arc::new(why);
                *kept = Some((stamp, why.clone()));
                why
            }
        }
    }

    /// Follow shapes on or off for boolean `id` (#708), one undo step.
    pub(crate) fn follow_shapes(&mut self, id: BooleanId, on: bool) {
        self.apply_reporting(&Command::SetBooleanFollow { id, on });
        self.rebuild();
    }

    /// Fill over holes on or off for boolean `id` (#870), one undo step.
    pub(crate) fn fill_over_holes(&mut self, id: BooleanId, on: bool) {
        let Some(mut result) = self
            .doc
            .sketcher
            .document()
            .boolean(id)
            .and_then(|b| b.result.clone())
        else {
            return;
        };
        result.fill_over = on;
        self.apply_reporting(&Command::SetBooleanResult {
            id,
            result: Some(result),
        });
        self.rebuild();
    }

    /// A click on the canvas in combine mode: add what is there to the
    /// tools, or drop it if all of it is picked.
    pub(crate) fn combine_click(&mut self, hit: Option<RegionKey>) {
        let Some(k) = hit else { return };
        let pick = self.combine_pick(&k);
        let shapes = self.shapes();
        if let Some(c) = &mut self.selection.regions.combine {
            if !pick.is_subset(&c.tools) {
                c.tools.extend(pick);
            } else if self.selection.regions.single {
                c.tools.remove(&k);
            } else {
                c.tools = shapes.unpick(&c.tools, &pick);
            }
        }
    }

    /// Whether a union of `keys` would merge nothing: one shape, or one
    /// region when single regions are picked.
    fn lone_union(&self, keys: &BTreeSet<RegionKey>) -> bool {
        if self.picks_shapes(BoolOp::Union) {
            self.shapes().count(keys) < 2
        } else {
            keys.len() < 2
        }
    }

    /// Start a boolean from the selected regions. A union of two or more
    /// applies straight away; a lone one waits for more, as subtract and
    /// intersect wait for tools.
    pub(crate) fn start_combine(&mut self, op: BoolOp) {
        // All of each selected piece's faces, so a shape is taken whole.
        let from: BTreeSet<RegionKey> = self
            .selection
            .regions
            .selected
            .iter()
            .flat_map(|k| match self.piece(k) {
                Some(p) => p.faces.clone(),
                None => vec![k.clone()],
            })
            .collect();
        if from.is_empty() {
            self.doc.notice = Some("Select one or more regions first".to_owned());
            return;
        }
        let targets = self.combine_targets(op, &from);
        if op == BoolOp::Union && !self.lone_union(&targets.iter().cloned().collect()) {
            self.apply_boolean(
                None,
                Boolean {
                    op,
                    targets,
                    tools: Vec::new(),
                    result: None,
                    follow: None,
                    picked: None,
                    old_search: false,
                },
            );
            return;
        }
        self.selection.regions.combine = Some(Combine {
            op,
            targets,
            tools: BTreeSet::new(),
            editing: None,
            from,
        });
        self.selection.regions.selected.clear();
    }

    /// Re-open a recipe in combine mode (Enter applies the edit).
    pub(crate) fn edit_recipe(&mut self, id: BooleanId) {
        self.selection.regions.focus = None;
        if let Some(b) = self.doc.sketcher.document().boolean(id) {
            // Sources that no longer exist can't be clicked away (#645):
            // they are dropped, to be picked again.
            let live = |k: &&RegionKey| self.region(k).is_some();
            let targets: Vec<RegionKey> = b.targets.iter().filter(live).cloned().collect();
            let tools: BTreeSet<RegionKey> = b.tools.iter().filter(live).cloned().collect();
            let gone = b.targets.len() + b.tools.len() - targets.len() - tools.len();
            self.doc.notice = (gone > 0).then(|| {
                format!(
                    "{gone} source region(s) no longer exist: click the pieces to pick them again"
                )
            });
            self.selection.regions.combine = Some(Combine {
                op: b.op,
                targets,
                tools,
                editing: Some(id),
                from: BTreeSet::new(),
            });
        }
    }

    /// The recipe the current combine would create.
    pub(crate) fn combine_recipe(&self) -> Option<(Option<BooleanId>, Boolean)> {
        let c = self.selection.regions.combine.as_ref()?;
        Some((
            c.editing,
            Boolean {
                op: c.op,
                targets: c.targets.clone(),
                tools: c.tools.iter().cloned().collect(),
                // An edit keeps the recipe's result as it is (#602).
                result: c
                    .editing
                    .and_then(|id| self.doc.sketcher.document().boolean(id))
                    .and_then(|b| b.result.clone()),
                follow: None,
                picked: None,
                old_search: false,
            },
        ))
    }

    /// Exchange the sides of the combine being set up (#592).
    pub(crate) fn swap_combine(&mut self) {
        if let Some(c) = &mut self.selection.regions.combine
            && !c.tools.is_empty()
        {
            let tools: BTreeSet<RegionKey> = c.targets.iter().cloned().collect();
            c.targets = std::mem::replace(&mut c.tools, tools).into_iter().collect();
            c.from.clear();
        }
    }

    /// Exchange the sides of a stored boolean, one undo step (#592).
    pub(crate) fn swap_boolean(&mut self, id: BooleanId) {
        if let Some(b) = self.doc.sketcher.document().boolean(id).cloned() {
            let boolean = Boolean {
                op: b.op,
                targets: b.tools,
                tools: b.targets,
                result: b.result,
                follow: b.follow.as_ref().map(locus_doc::follow::Follow::swapped),
                picked: None,
                old_search: false,
            };
            let cmd = Command::EditBoolean { id, boolean };
            self.apply_boolean_command(&cmd);
        }
    }

    /// Why the boolean being set up can't be applied yet (#602), if so:
    /// nothing picked, a missing source, or nothing left.
    pub(crate) fn combine_blocker(&self) -> Option<String> {
        let (editing, b) = self.combine_recipe()?;
        if b.targets.is_empty() {
            let (keep, _) = sides(b.op);
            return Some(format!(
                "{keep}: nothing is picked. Cancel and select regions first."
            ));
        }
        if b.op != BoolOp::Union && b.tools.is_empty() {
            return Some(format!(
                "{} first.",
                pick_prompt(b.op, 0).trim_end_matches('.')
            ));
        }
        // An edit is only stopped at one region, so a stored union of a
        // shape's own pieces can still be applied.
        let picked: BTreeSet<RegionKey> = b.targets.iter().chain(&b.tools).cloned().collect();
        if b.op == BoolOp::Union
            && (picked.len() < 2 || editing.is_none() && self.lone_union(&picked))
        {
            return Some(NEEDS_A_SECOND.to_owned());
        }
        if let Err(e) = b.validate() {
            return Some(e.to_string());
        }
        match b.evaluate(self.regions(), self.doc.sketcher.cut_out()) {
            Err(e) => Some(e.to_string()),
            Ok(a) if is_empty(&a) => Some(empty_reason(b.op).to_owned()),
            Ok(_) => None,
        }
    }

    /// Why the subtract being set up would cut nothing away (#706), if it
    /// would. It can still be applied: the shapes may be moved together
    /// later.
    pub(crate) fn combine_cuts_nothing(&self) -> Option<Idle> {
        let (_, b) = self.combine_recipe()?;
        b.validate().ok()?;
        b.cuts_nothing(self.regions(), self.doc.sketcher.cut_out())
    }

    pub(crate) fn finish_combine(&mut self) {
        if let Some((editing, b)) = self.combine_recipe() {
            if let Some(why) = self.combine_blocker() {
                self.doc.notice = Some(why);
                return;
            }
            self.selection.regions.combine = None;
            self.apply_boolean(editing, b);
        }
    }

    pub(crate) fn cancel_combine(&mut self) {
        self.selection.regions.combine = None;
    }

    pub(crate) fn apply_boolean(&mut self, editing: Option<BooleanId>, mut boolean: Boolean) {
        let doc = self.doc.sketcher.document();
        // A new boolean of whole shapes follows them, and an edited one
        // keeps following while it still can (#708).
        let wanted = match editing {
            Some(id) => doc.boolean(id).is_some_and(|b| b.follow.is_some()),
            None => !self.selection.regions.single,
        };
        let follows =
            wanted && locus_doc::follow::of(doc, self.regions(), &self.shapes(), &boolean).is_ok();
        let follow = |id| follows.then_some(Command::SetBooleanFollow { id, on: true });
        boolean.follow = None;
        let cmd = match editing {
            Some(id) => {
                let edit = Command::EditBoolean { id, boolean };
                match follow(id) {
                    Some(on) => Command::Compound {
                        label: "Edit boolean".to_owned(),
                        commands: vec![edit, on],
                    },
                    None => edit,
                }
            }
            None => {
                // A new boolean's result is a shape (#602), in its first
                // target's style and fill, one undo step.
                let id = BooleanId::new(self.doc.sketcher.document().next_id());
                let (result, fill) = self.result_setup(id, &boolean);
                boolean.result = Some(result);
                let label = match fill {
                    Some(_) => format!("Add {}", op_name(boolean.op).to_lowercase()),
                    None => "Add boolean".to_owned(),
                };
                let mut commands = vec![Command::AddBoolean { boolean }];
                commands.extend(follow(id));
                commands.extend(fill);
                Command::Compound { label, commands }
            }
        };
        self.apply_boolean_command(&cmd);
    }

    fn apply_boolean_command(&mut self, cmd: &Command) {
        match self.doc.sketcher.apply(cmd) {
            Ok(_) => {
                // Its row isn't lit (#878): lit, it would draw a bright line
                // round the result whatever its outline is set to.
                self.selection.regions.focus = None;
                self.selection.regions.selected.clear();
                self.doc.notice = None;
                self.rebuild();
            }
            Err(e) => self.doc.notice = Some(e.to_string()),
        }
    }

    /// The result a boolean `id` starts with (#602): its first target's
    /// curve style, and the command giving its result regions the first
    /// target's fill, if it has one.
    pub(crate) fn result_setup(
        &self,
        id: BooleanId,
        b: &Boolean,
    ) -> (locus_doc::boolean::BooleanResult, Option<Command>) {
        let doc = self.doc.sketcher.document();
        let first = b.targets.first();
        let style = first
            .and_then(|k| self.region(k))
            .and_then(|r| r.outer.edges.first())
            .and_then(|e| doc.entity(EntityId::new(e.source)))
            .map(|e| locus_doc::style::Style {
                fill: locus_doc::style::Fill::None,
                ..e.style.clone()
            })
            .or_else(|| {
                // A result of another boolean: its style.
                first
                    .and_then(|k| locus_doc::boolean::result_of(doc, k))
                    .and_then(|s| doc.boolean(s)?.result.as_ref())
                    .map(|r| r.style.clone())
            })
            .unwrap_or_default();
        let fill = first.and_then(|k| self.resolved_fill(k)).and_then(|fill| {
            let area = b
                .evaluate(self.regions(), self.doc.sketcher.cut_out())
                .ok()?;
            let regions: Vec<RegionKey> = locus_doc::boolean::result_regions(id, &area)
                .into_iter()
                .map(|r| r.key)
                .collect();
            (!regions.is_empty()).then_some(Command::SetRegionFill {
                regions,
                fill: Some(fill),
            })
        });
        (
            locus_doc::boolean::BooleanResult {
                style,
                keep_sources: false,
                fill_over: false,
            },
            fill,
        )
    }

    /// Make an older boolean's result a shape (#602), one undo step.
    pub(crate) fn make_shape(&mut self, id: BooleanId) {
        let Some(b) = self.doc.sketcher.document().boolean(id).cloned() else {
            return;
        };
        let (result, fill) = self.result_setup(id, &b);
        let mut commands = vec![Command::SetBooleanResult {
            id,
            result: Some(result),
        }];
        commands.extend(fill);
        let cmd = Command::Compound {
            label: "Make the result a shape".to_owned(),
            commands,
        };
        self.apply_reporting(&cmd);
        self.rebuild();
    }

    /// Convert boolean `id`'s result to shapes (#602, owner 2026-12-08):
    /// one undo step, or the reason it can't be.
    pub(crate) fn convert_to_shapes(&mut self, id: BooleanId) {
        match locus_export::boolean_convert::convert_to_shapes(self.doc.sketcher.document(), id) {
            Ok(cmd) => {
                let offset = self
                    .doc
                    .sketcher
                    .document()
                    .recipes()
                    .values()
                    .any(|r| matches!(r.kind, RecipeKind::Offset { of, .. } if of == Some(id)));
                if self.apply_reporting(&cmd) {
                    if offset {
                        self.doc.notice = Some("The offset stays as ordinary lines".to_owned());
                    }
                    self.selection.regions.focus = None;
                    self.selection.regions.selected.clear();
                }
                self.rebuild();
            }
            Err(why) => self.doc.notice = Some(why),
        }
    }

    /// Keep sources on or off for boolean `id` (#602).
    pub(crate) fn keep_sources(&mut self, id: BooleanId, keep: bool) {
        let Some(mut result) = self
            .doc
            .sketcher
            .document()
            .boolean(id)
            .and_then(|b| b.result.clone())
        else {
            return;
        };
        result.keep_sources = keep;
        self.apply_reporting(&Command::SetBooleanResult {
            id,
            result: Some(result),
        });
        self.rebuild();
    }

    /// Is this region's own fill on the canvas?
    fn fill_shown(&self, k: &RegionKey) -> bool {
        self.view.display.fills && self.resolved_fill(k).is_some_and(|f| f.painted().is_some())
    }

    /// Every hatched region's hatch, kept until the document changes: the
    /// canvas and the Inspector share it (#620).
    pub(crate) fn shown_hatch(&self, ctx: &egui::Context) -> Arc<Vec<HatchShown>> {
        let stamp = self.doc.scene_stamp;
        let id = egui::Id::unique("locus.gradient.hatch");
        let kept: Option<Hatch> = ctx.data(|d| d.get_temp(id));
        match kept {
            Some((s, l)) if s == stamp => l,
            _ => {
                let keys: Vec<RegionKey> = self.regions().iter().map(|r| r.key.clone()).collect();
                let l = Arc::new(self.hatch_lines(&keys));
                let kept: Hatch = (stamp, l.clone());
                ctx.data_mut(|d| d.insert_temp(id, kept));
                l
            }
        }
    }

    /// Every hatched region's gradient hatch (#572, #620), faint, selected
    /// or not, so choosing Hatch or its spacing shows at once. Each line is
    /// dark on light parts of the gradient and light on dark ones; lines
    /// closer than about two pixels fade to an even tint. A note says when
    /// the hatch isn't drawn, on a hovered or selected region only, while
    /// View ▸ Hatch notes is on and the region has room for it on screen
    /// (#697): the dimmed lines say it the rest of the time.
    fn draw_hatch(&self, painter: &Painter, rect: Rect) {
        let shown = self.shown_hatch(painter.ctx());
        let view = &self.view.camera;
        let profile = self.view.machine_profile.as_ref();
        // `note`: the "not drawn" note, shown only as #697 asks; the "too
        // dense" warning always shows.
        let label = |what: String, h: &HatchShown, note: bool| {
            if note && !self.hatch_note_wanted(&h.key) {
                return;
            }
            let (a, b) = (
                view.to_screen(h.bbox.min, rect),
                view.to_screen(h.bbox.max, rect),
            );
            // Clear of the rulers' coordinate labels along the top and
            // left edges, which are drawn over the canvas.
            let clear = Rect::from_min_max(rect.min + egui::vec2(44.0, 18.0), rect.max);
            let seen = Rect::from_two_pos(a, b).intersect(clear);
            if !seen.is_positive() {
                return;
            }
            let ink = Color32::from_gray(25);
            // A note stays on one line: wrapped to fit a small region it
            // would cover it (#697). The warning wraps, to stay on screen.
            let wrap = if note {
                f32::INFINITY
            } else {
                (seen.width() - 12.0).max(80.0)
            };
            let galley = painter.layout(what, egui::FontId::proportional(12.0), ink, wrap);
            if note && !note_fits(Rect::from_two_pos(a, b), galley.size()) {
                return;
            }
            let at = seen.min + egui::vec2(6.0, 6.0);
            let frame = Rect::from_min_size(at, galley.size()).expand(3.0);
            painter.rect(
                frame,
                3.0,
                Color32::from_rgb(255, 244, 200),
                Stroke::new(1.0, Color32::from_gray(90)),
                egui::StrokeKind::Outside,
            );
            painter.galley(at, galley, ink);
        };
        for h in shown.iter() {
            if let Some(e) = h.too_dense {
                label(
                    format!(
                        "Hatch: too dense ({} lines), none drawn. Dark spacing {:.2} mm fits.",
                        e.lines, e.fits
                    ),
                    h,
                    false,
                );
                continue;
            }
            // Dimmed and named when the profile doesn't draw it (#599).
            let drawn = crate::views::gradient_ui::hatch_written(&h.op, h.always, profile);
            // Even when the lines merge on screen.
            let px = (h.spacing * view.pt_per_mm) as f32;
            let fade = (px / 2.0).clamp(0.2, 1.0);
            let alpha = (if drawn { 170.0 } else { 70.0 } * fade) as u8;
            let ink = |on_light: bool| {
                let g = if on_light { 20 } else { 245 };
                Stroke::new(0.75, Color32::from_rgba_unmultiplied(g, g, g, alpha))
            };
            for (a, b, on_light) in &h.lines {
                let ends = [view.to_screen(*a, rect), view.to_screen(*b, rect)];
                if rect.intersects(Rect::from_two_pos(ends[0], ends[1])) {
                    painter.line_segment(ends, ink(*on_light));
                }
            }
            if !drawn && !h.lines.is_empty() {
                label(
                    profile.map_or_else(
                        || "Hatch: only in DXF and HPGL".to_owned(),
                        |p| format!("Hatch: not drawn in {}", p.format.to_uppercase()),
                    ),
                    h,
                    true,
                );
            }
        }
    }

    /// Is a hatch note wanted on region `key` (#697): View ▸ Hatch notes is
    /// on, and the region is hovered or selected.
    pub(crate) fn hatch_note_wanted(&self, key: &RegionKey) -> bool {
        let r = &self.selection.regions;
        self.view.display.hatch_notes && (r.hover.as_ref() == Some(key) || r.selected.contains(key))
    }

    /// Where the machine would draw `keys`' hatch, for those whose gradient
    /// asks for one; nothing on layers that leave it out.
    pub(crate) fn hatch_lines(&self, keys: &[RegionKey]) -> Vec<HatchShown> {
        let doc = self.doc.sketcher.document();
        let knocked = self.knocked_out_regions();
        let mut out = Vec::new();
        for k in keys {
            // Regions are sorted by key: a search per key, not a walk of all
            // of them (#795: 18 000 regions made this 130 ms per stroke).
            let regions = self.regions();
            let Ok(i) = regions.binary_search_by(|r| r.key.cmp(k)) else {
                continue;
            };
            let r = &regions[i];
            let layer = locus_doc::regions::layer_of(doc, r)
                .and_then(|l| doc.layer(l))
                .filter(|l| {
                    !super::machine::hatch_ignored(&l.operation) && l.operation.is_exportable()
                });
            let (Some(layer), Some((g, frame, opacity))) = (layer, self.region_gradient(r)) else {
                continue;
            };
            let locus_doc::gradient::GradientMachine::Hatch { min_spacing, .. } = g.machine else {
                continue;
            };
            let Some(bbox) = r.outer.bbox() else {
                continue;
            };
            let area = match knocked.get(i) {
                Some(Some(a)) => a.clone(),
                _ => r.to_area(),
            };
            let hatch = locus_export::gradient_hatch::hatch(area, &g, &frame, opacity);
            // Light under the line's middle: drawn dark.
            let on_light = |a: Vec2, b: Vec2| {
                let (c, al) = locus_doc::gradient::paint_at(&g, &frame, opacity, a.lerp(b, 0.5));
                let on_white = |v: f64| (v / 255.0) * al + (1.0 - al);
                0.2126 * on_white(c[0]) + 0.7152 * on_white(c[1]) + 0.0722 * on_white(c[2]) > 0.45
            };
            out.push(HatchShown {
                key: k.clone(),
                op: layer.operation,
                always: g.hatch_always,
                bbox,
                spacing: min_spacing,
                lines: hatch
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .map(|p| {
                        let (a, b) = (p.start(), p.end());
                        (a, b, on_light(a, b))
                    })
                    .collect(),
                too_dense: hatch.err(),
            });
        }
        out
    }

    /// The regions the canvas paints, in paint order, each with what of it
    /// is painted. No layer or fill is looked up here: this runs every frame.
    pub(crate) fn shown_regions(&self) -> impl Iterator<Item = (&Region, Vec<Loop>)> {
        let knocked = self.knocked_out_regions();
        let pieces = &self.doc.scene.replaced.pieces;
        self.region_paint_order().iter().filter_map(move |&i| {
            // A boolean's sources aren't painted (#602): its result is.
            let replaced = &self.doc.scene.replaced.regions;
            if replaced.contains(&self.regions()[i].key) {
                return None;
            }
            // A piece is painted once, whole (#870).
            let (r, left) = pieces.painted(self.regions(), i, knocked)?;
            // What knockouts leave of it (#459).
            let loops = match left {
                Some(a) => a.loops,
                None => region_loops(r),
            };
            Some((r, loops))
        })
    }

    /// Whether nothing shows through `r`'s fill.
    pub(crate) fn opaque(&self, r: &Region) -> bool {
        // What is below shows through a halftone's gaps (#1043).
        if self
            .resolved_fill(&r.key)
            .is_some_and(|f| f.halftone.is_some())
        {
            return false;
        }
        match self.region_gradient(r) {
            Some((g, _, opacity)) => opacity >= 1.0 && g.stops.iter().all(|s| s.opacity >= 1.0),
            None => self.region_fill(r).is_some_and(|c| c.a() == 255),
        }
    }

    /// The fills, of the layers `keep` picks when there is one.
    fn draw_fills(&self, painter: &Painter, rect: Rect, keep: Option<&dyn Fn(LayerId) -> bool>) {
        let view = &self.view.camera;
        let doc = self.doc.sketcher.document();
        let halftones = self.halftones(painter.ctx());
        for (r, loops) in self.shown_regions() {
            if self.flag_hides_region(r) {
                continue;
            }
            if let Some(keep) = keep
                && locus_doc::regions::layer_of(doc, r).is_some_and(|l| !keep(l))
            {
                continue;
            }
            // A halftone paints its dots, never the whole region (#1043).
            if !halftones.by_key.is_empty()
                && let Some(shown) = halftones.by_key.get(&self.piece_key(&r.key))
            {
                if let Some(colour) = self.region_fill(r)
                    && shown.refused.is_none()
                {
                    shown.dots.draw(painter, view, rect, colour);
                }
                continue;
            }
            // One with no dots to show (no layer, no frame) paints nothing,
            // as in the files.
            if self
                .resolved_fill(&r.key)
                .is_some_and(|f| f.halftone.is_some())
            {
                continue;
            }
            // A gradient (#436), sampled per piece of each span.
            if let Some((g, frame, opacity)) = self.region_gradient(r) {
                let at = |w: Vec2| {
                    let (c, a) = locus_doc::gradient::paint_at(&g, &frame, opacity, w);
                    Color32::from_rgba_unmultiplied(
                        c[0].round() as u8,
                        c[1].round() as u8,
                        c[2].round() as u8,
                        (a * 255.0).round() as u8,
                    )
                };
                fill_with(painter, view, rect, &loops, &at, true);
            } else if let Some(c) = self.region_fill(r) {
                fill(painter, view, rect, &loops, c);
            }
        }
    }

    /// Region shading, the combine preview and recipe results, under the
    /// geometry. Hidden while dragging: regions update when the drag ends.
    pub(crate) fn draw_regions(&self, painter: &Painter, rect: Rect, dark: bool) {
        if self.tools.dragging {
            return;
        }
        // A picture a stroke off beats a pause: the regions as they were
        // before the latest strokes will do for painting (#795).
        let _paints_stale_regions =
            PaintsStaleRegions::start(&self.doc.paint_accepts_stale_regions);
        let t = Tints::themed(painter.ctx(), dark);
        let view = &self.view.camera;
        let shade = |k: &RegionKey, c: Color32| {
            if let Some(r) = self.region(k) {
                fill(painter, view, rect, &region_loops(r), c);
            }
        };
        // Style fills (#338): each region in its objects' fill colour, as it
        // exports, while Show fills is on.
        // Blended layers are one picture (#459), in place of the fills.
        // See the result (#597): without the linked layers' fills, plain.
        let hidden = self.hidden_fills();
        if self.view.display.fills && (!hidden.is_empty() || !self.draw_blend(painter, rect)) {
            // Band by band where a layer covers (#875): its fills go over
            // the fills and wide strokes of the layers below. The top band's
            // strokes are drawn with the rest, after the bed.
            let cover = &self.view.cover;
            for band in 0..=cover.top {
                let keep = |l| !hidden.contains(&l) && cover.band(l) == band;
                let all = hidden.is_empty() && cover.top == 0;
                self.draw_fills(painter, rect, (!all).then_some(&keep));
                if band < cover.top {
                    let frame = crate::render::Frame {
                        painter,
                        view,
                        rect,
                        pal: Palette::themed(painter.ctx(), dark),
                        units: crate::settings::Units::Mm,
                    };
                    self.draw_strokes_where(&frame, |layer| cover.band(layer) == band);
                }
            }
        }
        // Display ▾ Profiles (design §2.4, #328): every closed profile shaded
        // faintly, as Fusion shades sketch profiles.
        if self.view.display.profiles {
            // Not a boolean's sources (#602): a hole cut in its result
            // would still look shaded.
            let replaced = &self.doc.scene.replaced.regions;
            // One mesh for all of them (same colour, order kept), loops
            // borrowed and buffers shared: hundreds of regions a frame
            // would otherwise clone, allocate and grow a mesh each (#795).
            let colour = with_alpha(t.hover, 22);
            let mut mesh = Mesh::default();
            let mut scratch = Scratch::default();
            let mut loops: Vec<&Loop> = Vec::new();
            for r in self.regions().iter().filter(|r| !replaced.contains(&r.key)) {
                if self.flag_hides_region(r) {
                    continue;
                }
                loops.clear();
                loops.push(&r.outer);
                loops.extend(r.holes.iter());
                fill_into(
                    &mut mesh,
                    view,
                    rect,
                    &loops,
                    &mut scratch,
                    &|_| colour,
                    false,
                );
            }
            painter.add(mesh);
        }
        let doc = self.doc.sketcher.document();
        let results = if self.doc.paint_accepts_stale_regions.get() {
            self.doc.sketcher.regions_maybe_stale().boolean_results()
        } else {
            self.doc.sketcher.boolean_results()
        };
        let lit = self.lit_boolean();
        for (id, res) in results {
            let shape = doc.boolean(*id).is_some_and(|b| b.result.is_some());
            if let Ok(area) = res {
                let focused = lit == Some(*id);
                // A result that is a shape (#602) is drawn as one; it is
                // outlined only while its row is picked.
                if shape {
                    if focused {
                        outline(painter, view, rect, &area.loops, Stroke::new(3.0, t.result));
                    }
                    continue;
                }
                fill(
                    painter,
                    view,
                    rect,
                    &area.loops,
                    with_alpha(t.result, if focused { 90 } else { 45 }),
                );
                let w = if focused { 3.5 } else { 2.5 };
                outline(painter, view, rect, &area.loops, Stroke::new(w, t.result));
            }
        }
        if let Some(c) = &self.selection.regions.combine {
            // Outlined and striped over any fill (#602): blue one way, red
            // the other.
            let targets = c.targets.iter().map(|k| (k, t.target, 1.0));
            let tools = c.tools.iter().map(|k| (k, t.tool, -1.0));
            for (k, colour, slope) in targets.chain(tools) {
                if let Some(r) = self.region(k) {
                    let loops = region_loops(r);
                    stripes(painter, view, rect, &loops, colour, slope);
                    outline(
                        painter,
                        view,
                        rect,
                        &loops,
                        Stroke::new(5.0, Color32::WHITE),
                    );
                    outline(painter, view, rect, &loops, Stroke::new(2.5, colour));
                }
            }
            if let Some((_, b)) = self.combine_recipe()
                && b.validate().is_ok()
                && let Ok(area) = b.evaluate(self.regions(), self.doc.sketcher.cut_out())
            {
                draw_preview(painter, view, rect, &area, t.result);
            }
        } else {
            // A filled region keeps its true colours while it is edited
            // (#582): selected, it is outlined instead of shaded.
            // The shaded ones are one mesh with the buffers shared, as the
            // Profiles pass does: "Select all regions" on a trace's
            // thousand regions would otherwise clone, allocate and grow a
            // mesh each, every frame (#817).
            let shaded = with_alpha(t.selected, 80);
            let sig = self.shade_signature(rect, shaded);
            let bits = [view.center.x, view.center.y, view.pt_per_mm].map(f64::to_bits);
            let moving = self
                .selection
                .regions
                .seen
                .replace(Some(bits))
                .is_some_and(|b| b != bits);
            let held = self
                .selection
                .regions
                .shade
                .borrow()
                .as_ref()
                .filter(|h| h.sig == sig)
                .map(|h| (h.view, Arc::clone(&h.mesh)));
            // The same shade, at this view: as built, or carried along with
            // the view while it moves (not far: past 0.6 to 1.7 times the zoom it
            // was built at its rows would show as blocks) and worked out again
            // once it rests.
            let kept = held.and_then(|(at, mesh)| {
                let same = [at.center.x, at.center.y, at.pt_per_mm].map(f64::to_bits) == bits;
                if same {
                    Some(mesh)
                } else if moving && (0.6..=1.7).contains(&(view.pt_per_mm / at.pt_per_mm)) {
                    painter
                        .ctx()
                        .request_repaint_after(std::time::Duration::from_millis(60));
                    Some(Arc::new(carried(&mesh, &at, view, rect)))
                } else {
                    None
                }
            });
            let mut mesh = kept.is_none().then(Mesh::default);
            let mut scratch = Scratch::default();
            let mut loops: Vec<&Loop> = Vec::new();
            // A filled one is ringed instead, over the sketch
            // ([`Self::draw_region_rims`]).
            for k in &self.selection.regions.selected {
                let Some(r) = self.region(k) else { continue };
                let piece = self.piece(k).filter(|p| p.faces.len() > 1);
                if !self.fill_shown(k)
                    && let Some(mesh) = &mut mesh
                {
                    let faces: Vec<&Region> = match piece {
                        Some(p) => p.faces.iter().filter_map(|f| self.region(f)).collect(),
                        None => vec![r],
                    };
                    for r in faces {
                        loops.clear();
                        loops.push(&r.outer);
                        loops.extend(r.holes.iter());
                        fill_into(mesh, view, rect, &loops, &mut scratch, &|_| shaded, false);
                    }
                }
            }
            let shade = match (kept, mesh) {
                (Some(m), _) => m,
                (None, mesh) => {
                    let m = Arc::new(mesh.unwrap_or_default());
                    *self.selection.regions.shade.borrow_mut() = Some(Shade {
                        sig,
                        view: *view,
                        mesh: Arc::clone(&m),
                    });
                    m
                }
            };
            painter.add(egui::Shape::mesh(shade));
            self.draw_hatch(painter, rect);
        }
        self.draw_links(painter, rect, dark);
        if let Some(k) = &self.selection.regions.hover
            && !(self.selection.regions.selected.contains(k) && self.fill_shown(k))
        {
            // All a click would take (#706).
            if self.selection.regions.combine.is_none() && self.piece(k).is_some() {
                // Outlined too, over the sketch: a piece may show the joined
                // shape's colour and still be coloured on its own (#870).
                let loops = self.piece_loops(k);
                fill(painter, view, rect, &loops, with_alpha(t.hover, 50));
            } else {
                for k in &self.combine_pick(k) {
                    shade(k, with_alpha(t.hover, 50));
                }
            }
        }
    }

    /// The hovered and selected pieces' outlines, drawn over the sketch in
    /// the look of a hovered or selected line (#878): under it, the piece's
    /// own curves cover all but a rim that a filled area swallows. A casing
    /// in the canvas colour keeps the line apart from any fill, and a
    /// selected one has a halo too, so hover is the weaker of the two.
    pub(crate) fn draw_region_rims(&self, painter: &Painter, rect: Rect, dark: bool) {
        let combining = self.selection.regions.combine.is_some();
        if self.tools.dragging || combining {
            return;
        }
        let _paints_stale_regions =
            PaintsStaleRegions::start(&self.doc.paint_accepts_stale_regions);
        let t = Tints::themed(painter.ctx(), dark);
        let back = Palette::themed(painter.ctx(), dark).background;
        let view = &self.view.camera;
        let rim = |loops: &[Loop], colour: Color32, width: f32, halo: bool| {
            let line = |w: f32, c: Color32| outline(painter, view, rect, loops, Stroke::new(w, c));
            if halo {
                line(width + HALO_PT, with_alpha(colour, 80));
            }
            line(width + 2.0 * CASING_PT, back);
            line(width, colour);
        };
        let selected = &self.selection.regions.selected;
        if let Some(k) = &self.selection.regions.hover
            && !(selected.contains(k) && self.fill_shown(k))
            && (self.piece(k).is_some() || self.fill_shown(k))
        {
            rim(&self.piece_loops(k), t.hover, HOVER_W, false);
        }
        // Past this many (Select all on a trace) only the line, as for
        // curves: in a mass of them the rest only blurs.
        let full = selected.len() <= FULL_LOOK_MAX;
        for k in selected.iter().filter(|k| self.fill_shown(k)) {
            let loops = self.piece_loops(k);
            if full {
                rim(&loops, t.selected, SELECTED_W, true);
            } else {
                outline(
                    painter,
                    view,
                    rect,
                    &loops,
                    Stroke::new(SELECTED_W, t.selected),
                );
            }
        }
    }

    /// The Regions panel: boolean buttons, the combine in progress, and the
    /// recipe list with edit and delete.
    pub fn regions_ui(&mut self, ui: &mut Ui) {
        // Regions a stroke left to be worked out show as they were: the
        // count of the last picture, and no booleans (a document with one
        // never waits), until the pause is over (#795).
        let n = self.region_count();
        let selected = self.selection.regions.selected.len();
        ui.label(format!("{n} regions · {selected} selected"));
        // The switch under its label: beside it, it has only what is left
        // of the line and breaks its choices apart (#878).
        ui.vertical(|ui| {
            ui.label("Booleans pick:");
            let now = self.selection.regions.single;
            let options = [(false, "Whole shapes"), (true, "Single areas")];
            if let Some(single) = crate::theme::segmented(ui, now, &options) {
                self.set_single_areas(single);
            }
        })
        .response
        .on_hover_text(
            "Whole shapes: a click takes the whole outline you drew, overlaps included. \
             Single areas: a click takes only the area between the lines around it.",
        );
        if self.doc.sketcher.regions_pending() {
            ui.separator();
            ui.strong("Booleans");
            ui.weak("None yet. Select regions, then Union, Subtract or Intersect.");
            return;
        }
        if let Some(c) = &self.selection.regions.combine {
            let shapes = self.shapes();
            let (op, picked) = (c.op, shapes.count(&c.tools));
            let kept = shapes.count(&c.targets.iter().cloned().collect());
            let new = c.editing.is_none();
            let verb = if new { "New" } else { "Editing" };
            ui.separator();
            ui.strong(format!("{verb} {}", op_name(op)));
            let (keep, cut) = sides(op);
            ui.label(format!("{keep} (blue): {kept}"));
            ui.label(format!("{cut} (red): {picked}"));
            ui.strong(pick_prompt(op, picked));
            let blocker = self.combine_blocker();
            // Before the first pick the prompt says it all.
            if let Some(why) = blocker
                .as_ref()
                .filter(|_| picked > 0 || op == BoolOp::Union)
            {
                ui.colored_label(ui.visuals().warn_fg_color, why);
            } else {
                match self.combine_cuts_nothing() {
                    Some(Idle::Apart) => {
                        ui.colored_label(ui.visuals().warn_fg_color, CUTS_NOTHING);
                    }
                    // Editing one, there is nothing to tell.
                    Some(Idle::InHoles) if new => {
                        ui.label(ALREADY_A_HOLE);
                    }
                    _ => {}
                }
            }
            if op == BoolOp::Subtract
                && ui
                    .add_enabled(picked > 0, egui::Button::new("Swap"))
                    .on_hover_text("Exchange what is kept and what is cut away")
                    .clicked()
            {
                self.swap_combine();
            }
            whole_controls(ui, |ui| {
                let apply = ui.add_enabled(blocker.is_none(), egui::Button::new("Apply  ⏎"));
                if let Some(why) = &blocker {
                    apply.on_disabled_hover_text(why);
                } else if apply.clicked() {
                    self.finish_combine();
                }
                if ui.button("Cancel  Esc").clicked() {
                    self.cancel_combine();
                }
            });
        } else {
            whole_controls(ui, |ui| {
                for op in [BoolOp::Union, BoolOp::Subtract, BoolOp::Intersect] {
                    let tip = match op {
                        BoolOp::Union => "Merge the selected regions into one outline",
                        BoolOp::Subtract => "Take tool regions away from the selected regions",
                        BoolOp::Intersect => {
                            "Keep where the selected regions meet the tool regions"
                        }
                    };
                    if ui
                        .add_enabled(selected > 0, egui::Button::new(op_name(op)))
                        .on_hover_text(tip)
                        .clicked()
                    {
                        self.start_combine(op);
                    }
                }
            });
        }
        ui.separator();
        ui.strong("Booleans");
        // Each row: its result, and Keep sources, when it is a shape (#602).
        // With it, whether Fill over holes is on, and why it is greyed.
        type Shaped = (bool, bool, Option<&'static str>);
        type Row = (
            BooleanId,
            String,
            Option<String>,
            bool,
            Option<Shaped>,
            bool,
            bool,
        );
        let idle = self.idle_booleans();
        let fillable = self.fillable_booleans();
        let unfollowable = self.unfollowable();
        let picked = self.picked_counts();
        // A file that doesn't store the picks counts what its areas are now.
        let count = |keys: &[RegionKey]| self.shapes().count(&keys.iter().cloned().collect());
        let rows: Vec<Row> = self
            .doc
            .sketcher
            .document()
            .booleans()
            .iter()
            .map(|(id, b)| {
                let (keep, cut) = sides(b.op);
                let (kept, taken) = picked
                    .get(id)
                    .copied()
                    .unwrap_or_else(|| (count(&b.targets), count(&b.tools)));
                let label = format!(
                    "{} · {} {kept}, {} {taken}",
                    op_name(b.op),
                    keep.to_lowercase(),
                    cut.to_lowercase(),
                );
                let (err, swap) = match self.doc.sketcher.boolean_results().get(id) {
                    Some(Err(e)) => (Some(e.to_string()), false),
                    Some(Ok(a)) if is_empty(a) => {
                        let swap = b.op == BoolOp::Subtract;
                        (Some(empty_reason(b.op).to_owned()), swap)
                    }
                    _ => (None, false),
                };
                let knows = b.follow.is_some() || b.picked.is_some();
                let cuts = b.op == BoolOp::Subtract && !idle.contains(id);
                let shape = b.result.as_ref().map(|r| {
                    let why = fill_over_blocked(knows, r.fill_over, fillable.contains(id), cuts);
                    (r.keep_sources, r.fill_over, why)
                });
                let hidden = err.is_some() && b.waits_for_a_layer(self.doc.sketcher.document());
                (*id, label, err, swap, shape, b.follow.is_some(), hidden)
            })
            .collect();
        if rows.is_empty() {
            ui.weak("None yet. Select regions, then Union, Subtract or Intersect.");
        }
        let mut want: Option<(BooleanId, bool)> = None;
        let mut swapped = None;
        let mut made = None;
        let mut keep = None;
        let mut convert = None;
        let mut follow = None;
        let mut over = None;
        for (id, label, err, swap, shape, follows, hidden) in rows {
            ui.horizontal_wrapped(|ui| {
                let focused = self.lit_boolean() == Some(id);
                let row = ui.selectable_label(focused, label);
                if row.clicked() {
                    self.pick_boolean_row(id);
                } else if focused
                    && row.lost_focus()
                    && ui.input(|i| i.key_pressed(egui::Key::Escape))
                {
                    // Esc from the keyboard on the row: the drawing doesn't
                    // hear this one (#854).
                    self.clear_selection();
                }
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                if ui.small_button("Edit").clicked() {
                    want = Some((id, false));
                }
                if ui.small_button("Delete").clicked() {
                    want = Some((id, true));
                }
            });
            whole_controls(ui, |ui| {
                ui.add_space(12.0);
                // A hidden source reads as a missing one there too (#1063).
                let why = unfollowable.get(&id).map(|why| match hidden {
                    true => LAYER_HIDDEN.to_owned(),
                    false => why.to_string(),
                });
                let mut on = follows;
                // Not add_enabled_ui: a nested ui doesn't wrap with the row.
                let switch = ui.add_enabled(
                    why.is_none(),
                    crate::theme::Checkbox::new(&mut on, "Follow shapes"),
                );
                let switch = match why {
                    Some(why) => switch.on_disabled_hover_text(why),
                    None => switch.on_hover_text(FOLLOW_TIP),
                };
                if switch.changed() {
                    follow = Some((id, on));
                }
                match shape {
                    None => {
                        if ui
                            .small_button("Make it a shape")
                            .on_hover_text(
                                "Fill and export the result in place of its sources. \
                                 Made before this, it is only shown, and its sources export as they are.",
                            )
                            .clicked()
                        {
                            made = Some(id);
                        }
                    }
                    Some((kept, filled, blocked)) => {
                        let mut k = kept;
                        if crate::theme::checkbox(ui, &mut k, "Keep sources")
                            .on_hover_text("Fill and export the sources too, not only the result")
                            .changed()
                        {
                            keep = Some((id, k));
                        }
                        let mut o = filled;
                        // Hidden, there is no telling what it could cover (#1064).
                        let blocked = if hidden { Some(LAYER_HIDDEN) } else { blocked };
                        let holes = ui.add_enabled(
                            blocked.is_none(),
                            crate::theme::Checkbox::new(&mut o, "Fill over holes"),
                        );
                        let holes = match blocked {
                            Some(why) => holes.on_disabled_hover_text(why),
                            None => holes.on_hover_text(FILL_OVER_TIP),
                        };
                        if holes.changed() {
                            over = Some((id, o));
                        }
                        if ui
                            .small_button("Convert to shapes")
                            .on_hover_text(
                                "Make the result plain curves with its fill, in place of the boolean and its sources",
                            )
                            .clicked()
                        {
                            convert = Some(id);
                        }
                    }
                }
            });
            if idle.contains(&id) {
                ui.colored_label(ui.visuals().warn_fg_color, format!("  ⚠ {CUTS_NOTHING}"));
            }
            if hidden {
                ui.weak(format!("  {LAYER_HIDDEN}"));
            } else if let Some(e) = err {
                let e = if shape.is_some() {
                    format!("{e}: its sources are shown and exported as they are")
                } else {
                    e
                };
                ui.colored_label(ui.visuals().error_fg_color, format!("  ⚠ {e}"));
                if swap
                    && ui
                        .small_button("Swap")
                        .on_hover_text("Exchange what is kept and what is cut away")
                        .clicked()
                {
                    swapped = Some(id);
                }
            }
        }
        if let Some(id) = swapped {
            self.swap_boolean(id);
        }
        if let Some(id) = made {
            self.make_shape(id);
        }
        if let Some((id, k)) = keep {
            self.keep_sources(id, k);
        }
        if let Some((id, o)) = over {
            self.fill_over_holes(id, o);
        }
        if let Some(id) = convert {
            self.convert_to_shapes(id);
        }
        if let Some((id, on)) = follow {
            self.follow_shapes(id, on);
        }
        match want {
            Some((id, true)) => {
                if let Err(e) = self.doc.sketcher.apply(&Command::RemoveBoolean { id }) {
                    self.doc.notice = Some(e.to_string());
                }
                self.rebuild();
            }
            Some((id, false)) => self.edit_recipe(id),
            None => {}
        }
    }

    /// What the selected regions' shaded look was drawn for: the document,
    /// the selection, the view and the colour (#817).
    fn shade_signature(&self, rect: Rect, colour: Color32) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.doc.scene_stamp.hash(&mut h);
        self.selection.regions.selected.hash(&mut h);
        [rect.min.x, rect.min.y, rect.max.x, rect.max.y]
            .map(f32::to_bits)
            .hash(&mut h);
        colour.to_array().hash(&mut h);
        self.view.display.fills.hash(&mut h);
        h.finish()
    }

    /// Lines for the Properties panel when regions are selected.
    pub(crate) fn region_summary(&self) -> Option<String> {
        if self.selection.regions.selected.is_empty() {
            return None;
        }
        use std::hash::{Hash as _, Hasher as _};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.doc.scene_stamp.hash(&mut h);
        self.selection.regions.selected.hash(&mut h);
        let sig = h.finish();
        let kept = (*self.selection.regions.area.borrow())
            .filter(|(s, _)| *s == sig)
            .map(|(_, a)| a);
        let area = kept.unwrap_or_else(|| {
            let a: f64 = self
                .selection
                .regions
                .selected
                .iter()
                .flat_map(|k| match self.piece(k) {
                    Some(p) => p.faces.iter().filter_map(|f| self.region(f)).collect(),
                    None => self.region(k).into_iter().collect::<Vec<_>>(),
                })
                .map(Region::area)
                .sum();
            *self.selection.regions.area.borrow_mut() = Some((sig, a));
            a
        });
        Some(format!(
            "{} region(s) · area {area:.3} mm²",
            self.selection.regions.selected.len()
        ))
    }
}

/// The combine result: dashed outline over a light fill.
fn draw_preview(painter: &Painter, view: &View, rect: Rect, area: &Area, colour: Color32) {
    fill(painter, view, rect, &area.loops, with_alpha(colour, 60));
    let sag = FLAT_PT / view.pt_per_mm;
    for l in &area.loops {
        let mut pts: Vec<Pos2> = l
            .flatten(sag)
            .into_iter()
            .map(|p| view.to_screen(p, rect))
            .collect();
        if let Some(&first) = pts.first() {
            pts.push(first);
            painter.extend(egui::Shape::dashed_line(
                &pts,
                Stroke::new(2.5, colour),
                8.0,
                5.0,
            ));
        }
    }
}

/// Does a note of `note`'s size fit inside the region's box on screen,
/// with its margin (#697)? A region smaller than its note shows none, so
/// zooming out never covers the drawing.
fn note_fits(region: Rect, note: egui::Vec2) -> bool {
    // The note sits 6 pt in, with a 3 pt frame.
    region.width() >= note.x + 18.0 && region.height() >= note.y + 18.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;

    fn k(n: u64) -> RegionKey {
        RegionKey {
            bounds: vec![n],
            index: 0,
        }
    }

    /// Two squares on the first layer, one on a second, and the area under
    /// each: what Select all regions works on (#817).
    #[allow(clippy::unwrap_used)]
    fn three_squares() -> (AppState, locus_doc::LayerId, locus_doc::LayerId) {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        let first = c.active_layer();
        c.set_tool(Tool::RectCorner);
        let square = |c: &mut AppState, x: f64| {
            for p in [(x, 0.0), (x + 30.0, 30.0)] {
                let p = Vec2::new(p.0, p.1);
                c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
            }
        };
        square(&mut c, 0.0);
        square(&mut c, 100.0);
        c.apply_reporting(&Command::AddLayer {
            name: "Second".to_owned(),
            colour: [1, 2, 3],
            operation: locus_doc::OperationKind::Draw.default_operation(),
        });
        let second = *c.document().layers().keys().next_back().unwrap();
        c.doc.active_layer = second;
        square(&mut c, 200.0);
        c.set_tool(Tool::Select);
        (c, first, second)
    }

    /// #817: Select all regions picks every area and lets paths and points
    /// go; the layer's picks only the active layer's; locked layers' are
    /// left; setting a fill on all of them is one undo step.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn select_all_regions_picks_the_areas_and_nothing_else() {
        let (mut c, first, second) = three_squares();
        assert_eq!(c.regions().len(), 3);
        c.select_all();
        assert!(!c.selection.items.is_empty());
        assert_eq!(c.select_regions(false), 3);
        assert!(c.selection.items.is_empty(), "no paths or points");
        assert_eq!(c.selection.regions.selected.len(), 3);
        assert_eq!(
            crate::views::objects::selection_text(&c),
            "3 regions selected"
        );
        c.doc.active_layer = second;
        assert_eq!(c.select_regions(true), 1);
        c.doc.active_layer = first;
        assert_eq!(c.select_regions(true), 2);
        c.apply_reporting(&Command::SetLayerLocked {
            id: first,
            locked: true,
        });
        assert_eq!(c.select_regions(false), 1, "the locked layer's are left");
        c.apply_reporting(&Command::SetLayerLocked {
            id: first,
            locked: false,
        });
        // One fill for all of them is one undo step.
        assert_eq!(c.select_regions(false), 3);
        let keys: Vec<_> = c.selection.regions.selected.iter().cloned().collect();
        let before = c.undo_label().map(str::to_owned);
        c.apply_reporting(&Command::SetRegionFill {
            regions: keys.clone(),
            fill: Some(locus_doc::region_fill::RegionFill::colour([200, 30, 30])),
        });
        for k in &keys {
            assert_eq!(c.resolved_fill(k).unwrap().painted(), Some([200, 30, 30]));
        }
        c.undo();
        assert_eq!(c.undo_label().map(str::to_owned), before);
    }

    /// #817: the shaded look of the selection is kept while nothing it was
    /// drawn for changes, and made again when the selection, the view or the
    /// drawing does; the total area likewise follows the selection.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn the_selected_look_is_kept_until_something_changes() {
        let (mut c, _, _) = three_squares();
        c.select_regions(false);
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let col = Color32::RED;
        let sig = c.shade_signature(rect, col);
        assert_eq!(sig, c.shade_signature(rect, col), "same again");
        let rect2 = Rect::from_min_size(Pos2::ZERO, egui::vec2(700.0, 600.0));
        assert_ne!(sig, c.shade_signature(rect2, col), "resized");
        assert_ne!(sig, c.shade_signature(rect, Color32::BLUE), "colour");
        let before = c.region_summary().unwrap();
        c.select_regions(true);
        assert_ne!(sig, c.shade_signature(rect, col), "selection");
        let layer = c.region_summary().unwrap();
        assert_ne!(before, layer, "the area follows the selection");
        c.select_regions(false);
        assert_eq!(before, c.region_summary().unwrap());
    }

    /// #832: a shade carried to another view is where that view would draw it.
    #[test]
    fn a_carried_shade_lands_where_the_new_view_draws_it() {
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let a = View {
            center: Vec2::new(3.0, -2.0),
            pt_per_mm: 4.0,
        };
        let world = [Vec2::new(0.0, 0.0), Vec2::new(10.0, 5.0)];
        let at = |v: &View, w: Vec2| v.to_screen(w, rect);
        let mut mesh = Mesh::default();
        mesh.add_colored_rect(
            Rect::from_two_pos(at(&a, world[0]), at(&a, world[1])),
            Color32::RED,
        );
        for b in [
            View {
                center: Vec2::new(-30.0, 11.0),
                pt_per_mm: 4.0,
            },
            View {
                center: Vec2::new(3.0, -2.0),
                pt_per_mm: 9.5,
            },
            View {
                center: Vec2::new(20.0, 40.0),
                pt_per_mm: 0.7,
            },
        ] {
            let m = carried(&mesh, &a, &b, rect);
            let want = Rect::from_two_pos(at(&b, world[0]), at(&b, world[1]));
            let got = m.calc_bounds();
            assert!((got.min - want.min).length() < 0.01, "{:?} {:?}", got, want);
            assert!((got.max - want.max).length() < 0.01, "{:?} {:?}", got, want);
        }
    }

    /// #817: a boolean's result is picked once and the areas it replaced
    /// are not, as a click would have it.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn select_all_regions_takes_a_boolean_result_once() {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [(0.0, 0.0), (40.0, 30.0), (20.0, 10.0), (60.0, 50.0)] {
            let p = Vec2::new(p.0, p.1);
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        let a = c.region_at(Vec2::new(5.0, 5.0)).unwrap();
        let b = c.region_at(Vec2::new(30.0, 20.0)).unwrap();
        c.set_single_areas(true);
        c.selection.regions.selected.insert(a);
        c.start_combine(BoolOp::Subtract);
        c.combine_click(Some(b));
        c.finish_combine();
        let replaced = c.doc.scene.replaced.regions.clone();
        assert!(!replaced.is_empty());
        let n = c.select_regions(false);
        assert_eq!(n, c.selection.regions.selected.len());
        assert!(n > 0);
        for k in &c.selection.regions.selected {
            assert!(!replaced.contains(k), "a replaced area is not picked");
        }
        // Every pick is what a click on it would choose.
        let rs: Vec<_> = c.regions().to_vec();
        let live: BTreeSet<RegionKey> = rs
            .iter()
            .filter(|r| !replaced.contains(&r.key))
            .map(|r| c.piece_key(&r.key))
            .collect();
        assert_eq!(n, live.len(), "each once");
    }

    /// Headless frames of the Regions panel.
    fn panel(c: &mut AppState, n: usize) {
        let ctx = egui::Context::default();
        for _ in 0..n {
            let _ = ctx
                .run_ui(egui::RawInput::default(), |ui| c.regions_ui(ui))
                .cleared();
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn combine_flow_is_one_undo_step_and_previews() {
        let mut c = AppState::default();
        let rs: Vec<RegionKey> = c.regions().iter().map(|r| r.key.clone()).collect();
        assert!(rs.len() >= 2, "the demo sketch has regions");
        panel(&mut c, 1);
        // Subtract: target = the first region, tool = the second.
        c.selection.regions.click(Some(&rs[0]), Mods::default());
        c.start_combine(BoolOp::Subtract);
        assert!(c.selection.regions.combine.is_some() && c.selection.regions.selected.is_empty());
        c.finish_combine(); // no tools yet: refused with a hint, still open
        assert!(c.selection.regions.combine.is_some() && c.doc.notice.is_some());
        c.combine_click(Some(rs[1].clone()));
        panel(&mut c, 1);
        c.finish_combine();
        assert!(c.selection.regions.combine.is_none());
        let (id, b) = c
            .document()
            .booleans()
            .iter()
            .next()
            .map(|(i, b)| (*i, b.clone()))
            .unwrap();
        assert_eq!(
            (b.op, b.targets.len(), b.tools.len()),
            (BoolOp::Subtract, 1, 1)
        );
        assert_eq!(c.lit_boolean(), None, "not lit after Apply");
        assert!(c.doc.sketcher.boolean_results().get(&id).unwrap().is_ok());
        panel(&mut c, 1);
        assert_eq!(c.undo().as_deref(), Some("Add boolean"));
        assert!(c.document().booleans().is_empty());
        assert_eq!(c.lit_boolean(), None);
        // Union applies straight from the selection.
        c.selection.regions.click(Some(&rs[0]), Mods::default());
        c.selection.regions.click(
            Some(&rs[1]),
            Mods {
                add: true,
                toggle: false,
            },
        );
        c.start_combine(BoolOp::Union);
        assert_eq!(c.document().booleans().len(), 1);
        // Edit re-opens it; cancel leaves it unchanged.
        let id = *c.document().booleans().keys().next().unwrap();
        c.edit_recipe(id);
        c.cancel_combine();
        assert_eq!(c.document().boolean(id).unwrap().op, BoolOp::Union);
    }

    /// Union with one shape picked waits for a second instead of making a
    /// boolean that merges nothing, in both pick modes.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_union_of_one_shape_waits_for_a_second() {
        for single in [false, true] {
            let mut c = two_rectangles();
            c.selection.regions.single = single;
            let at = |c: &AppState, x, y| c.region_at(Vec2::new(x, y)).unwrap();
            let (first, second) = (at(&c, 5.0, 5.0), at(&c, 50.0, 40.0));
            c.selection.regions.click(Some(&first), Mods::default());
            c.start_combine(BoolOp::Union);
            assert!(c.document().booleans().is_empty(), "single {single}");
            assert_eq!(c.combine_blocker().as_deref(), Some(NEEDS_A_SECOND));
            c.finish_combine();
            assert!(c.document().booleans().is_empty(), "single {single}");
            c.combine_click(Some(second));
            assert_eq!(c.combine_blocker(), None, "single {single}");
            c.finish_combine();
            assert_eq!(c.document().booleans().len(), 1, "single {single}");
        }
    }

    #[test]
    fn region_click_semantics_match_entities() {
        let mut ui = RegionUi::default();
        let none = Mods::default();
        let shift = Mods {
            add: true,
            toggle: false,
        };
        let ctrl = Mods {
            add: false,
            toggle: true,
        };
        ui.click(Some(&k(1)), none);
        ui.click(Some(&k(2)), shift);
        assert_eq!(ui.selected.len(), 2);
        ui.click(Some(&k(1)), ctrl);
        assert_eq!(ui.selected.iter().collect::<Vec<_>>(), vec![&k(2)]);
        ui.click(None, shift);
        assert_eq!(ui.selected.len(), 1);
        ui.click(None, none);
        assert!(ui.selected.is_empty());
    }

    /// #338: horizontal crossings are exact for lines and for arcs either
    /// way round, with the direction that makes non-zero filling work.
    #[test]
    fn crossings_are_exact_for_lines_and_arcs() {
        use locus_region::Seg;
        let mut xs = Vec::new();
        let ccw = Seg::Arc {
            center: Vec2::new(0.0, 0.0),
            radius: 2.0,
            start: 0.0,
            sweep: std::f64::consts::TAU,
        };
        crossings(&ccw, 1.0, &mut xs);
        xs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let dx = 3f64.sqrt();
        assert_eq!(xs.len(), 2);
        assert!((xs[0].0 + dx).abs() < 1e-12 && xs[0].1 == -1);
        assert!((xs[1].0 - dx).abs() < 1e-12 && xs[1].1 == 1);
        // The upper half only, clockwise: the right crossing goes down.
        xs.clear();
        let cw = Seg::Arc {
            center: Vec2::new(0.0, 0.0),
            radius: 2.0,
            start: std::f64::consts::PI,
            sweep: -std::f64::consts::PI,
        };
        crossings(&cw, 1.0, &mut xs);
        xs.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(xs.iter().map(|x| x.1).collect::<Vec<_>>(), vec![1, -1]);
        xs.clear();
        crossings(&cw, -1.0, &mut xs);
        assert!(xs.is_empty(), "below the upper half");
        let line = Seg::Line {
            a: Vec2::new(5.0, 0.0),
            b: Vec2::new(5.0, 4.0),
        };
        xs.clear();
        crossings(&line, 2.0, &mut xs);
        assert_eq!(xs, vec![(5.0, 1)]);
    }

    /// #451: a region has its own fill and opacity; without one it has none.
    #[test]
    #[allow(clippy::expect_used)]
    fn a_region_has_its_own_fill() {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::ZERO, Vec2::new(20.0, 10.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        let r = c.regions().first().cloned().expect("a region");
        assert_eq!(c.region_fill(&r), None);
        assert!(c.apply_reporting(&Command::SetRegionFill {
            regions: vec![r.key.clone()],
            fill: Some(locus_doc::region_fill::RegionFill {
                fill: locus_doc::Fill::Colour([10, 200, 30]),
                opacity: 0.5,
                gradient: None,
                halftone: None,
            }),
        }));
        let r = c.regions().first().cloned().expect("a region");
        assert_eq!(
            c.region_fill(&r),
            Some(Color32::from_rgba_unmultiplied(10, 200, 30, 128))
        );
    }

    /// The vertex colours `draw_regions` paints inside the canvas, and how
    /// many plain line segments it draws.
    fn painted(c: &AppState, dark: bool) -> (Vec<Color32>, usize) {
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 200.0));
        let input = egui::RawInput {
            screen_rect: Some(rect),
            ..egui::RawInput::default()
        };
        let out = ctx
            .run_ui(input, |ui| c.draw_regions(ui.painter(), rect, dark))
            .cleared();
        let (mut colours, mut lines) = (Vec::new(), 0);
        for s in &out.shapes {
            match &s.shape {
                egui::Shape::Mesh(m) => colours.extend(m.vertices.iter().map(|v| v.color)),
                egui::Shape::LineSegment { .. } => lines += 1,
                _ => {}
            }
        }
        (colours, lines)
    }

    /// #806: the area the pointer was over under Select keeps its hover tint
    /// when another tool is picked, so it painted wrong while the brush was on.
    /// A tool change drops the hover; so does the pointer leaving the canvas;
    /// a hovered line goes with the tool change too.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_tool_change_drops_what_was_hovered() {
        use crate::settings::Settings;
        use crate::testutil::Cleared as _;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::ZERO, Vec2::new(20.0, 10.0)] {
            c.tool_event(
                ToolEvent::Click(Pick::free(p)),
                None,
                crate::settings::Units::Mm,
            );
        }
        c.set_tool(Tool::Select);
        c.view.auto_fit = false;
        c.view.display.fills = true;
        c.view.camera.center = Vec2::new(10.0, 5.0);
        c.view.camera.pt_per_mm = 4.0;
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 400.0));
        let mut t = 0.0;
        let mut frame = |c: &mut AppState, events: Vec<egui::Event>| {
            t += 0.05;
            let input = egui::RawInput {
                screen_rect: Some(rect),
                time: Some(t),
                events,
                ..egui::RawInput::default()
            };
            let settings = Settings::default();
            let mut status = crate::app::Status::default();
            let _ = ctx
                .run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
                .cleared();
        };
        let over = |p: Pos2| vec![egui::Event::PointerMoved(p)];
        let middle = Pos2::new(200.0, 200.0);
        frame(&mut c, over(middle));
        frame(&mut c, over(middle));
        assert!(
            c.selection.regions.hover.is_some(),
            "Select hovers the area"
        );
        // The pointer leaves the canvas.
        frame(&mut c, vec![egui::Event::PointerGone]);
        assert!(c.selection.regions.hover.is_none(), "pointer left");
        // Back over it, then the brush is picked with the pointer still there.
        frame(&mut c, over(middle));
        frame(&mut c, over(middle));
        assert!(c.selection.regions.hover.is_some());
        let line = c.doc.scene.items.first().map(|i| i.id);
        c.selection.hover = line;
        c.set_tool(Tool::Paint);
        frame(&mut c, vec![]);
        assert!(c.selection.regions.hover.is_none(), "area hover dropped");
        assert!(c.selection.hover.is_none(), "line hover dropped");
        let (hovered, _) = painted(&c, false);
        c.selection.regions.hover = None;
        let (plain, _) = painted(&c, false);
        assert_eq!(hovered, plain, "no tint left on the area");
    }

    /// #582: selecting or hovering a filled region paints it as unselected
    /// does, solid or gradient, in both themes; without a fill it is still
    /// shaded. #572, #620: a hatched gradient shows its hatch.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_selected_region_keeps_its_true_colours() {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        use locus_doc::gradient::{Gradient, GradientMachine};
        use locus_doc::region_fill::RegionFill;
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::ZERO, Vec2::new(20.0, 10.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.view.display.fills = true;
        c.view.camera.center = Vec2::new(10.0, 5.0);
        let key = c.regions()[0].key.clone();
        let mut hatch = Gradient::linear_from([0, 0, 0]);
        hatch.machine = GradientMachine::Hatch {
            min_spacing: 0.5,
            max_spacing: 2.0,
            angle: 45.0,
        };
        let solid = RegionFill::colour([10, 200, 30]);
        let gradient = RegionFill {
            gradient: Some(Box::new(hatch)),
            ..solid.clone()
        };
        for (fill, lines) in [(Some(solid), false), (Some(gradient), true), (None, false)] {
            let filled = fill.is_some();
            c.apply_reporting(&Command::SetRegionFill {
                regions: vec![key.clone()],
                fill,
            });
            for dark in [false, true] {
                c.selection.regions.selected.clear();
                c.selection.regions.hover = None;
                let (plain, none) = painted(&c, dark);
                c.selection.regions.selected.insert(key.clone());
                c.selection.regions.hover = Some(key.clone());
                let (selected, hatch) = painted(&c, dark);
                assert_eq!(plain.is_empty(), !filled);
                assert_eq!(plain == selected, filled);
                // #620: the hatch shows selected or not.
                assert_eq!((none > 5, hatch > 5), (lines, lines));
            }
        }
        // No fill, no hatch.
        assert!(c.hatch_lines(std::slice::from_ref(&key)).is_empty());
    }

    /// #620: the owner's 600 x 600 mm square at 0.3 mm shows its hatch on
    /// the canvas; past the limit a label says so instead of nothing, and
    /// the Inspector's button sets a Dark spacing that fits.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_large_hatch_shows_or_says_why_not() {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        use locus_doc::gradient::{Gradient, GradientMachine};
        use locus_doc::region_fill::RegionFill;
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::new(-300.0, -300.0), Vec2::new(300.0, 300.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.view.display.fills = true;
        let key = c.regions()[0].key.clone();
        let hatched = |min_spacing: f64| {
            let mut g = Gradient::linear_from([0, 0, 0]);
            g.machine = GradientMachine::Hatch {
                min_spacing,
                max_spacing: 2.0,
                angle: 45.0,
            };
            RegionFill {
                gradient: Some(Box::new(g)),
                ..RegionFill::colour([0, 0, 0])
            }
        };
        c.selection.regions.selected.insert(key.clone());
        let texts = |c: &AppState| {
            let ctx = egui::Context::default();
            let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 200.0));
            let input = egui::RawInput {
                screen_rect: Some(rect),
                ..egui::RawInput::default()
            };
            let out = ctx
                .run_ui(input, |ui| c.draw_regions(ui.painter(), rect, false))
                .cleared();
            out.shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        c.apply_reporting(&Command::SetRegionFill {
            regions: vec![key.clone()],
            fill: Some(hatched(0.3)),
        });
        let shown = c.hatch_lines(std::slice::from_ref(&key));
        assert!(shown[0].too_dense.is_none());
        assert!(shown[0].lines.len() > 1000, "{}", shown[0].lines.len());
        let (_, lines) = painted(&c, false);
        assert!(lines > 50, "{lines} on screen");
        assert!(texts(&c).iter().all(|t| !t.contains("too dense")));
        c.apply_reporting(&Command::SetRegionFill {
            regions: vec![key.clone()],
            fill: Some(hatched(0.001)),
        });
        let shown = c.hatch_lines(std::slice::from_ref(&key));
        let e = shown[0].too_dense.unwrap();
        let said = texts(&c);
        assert!(said.iter().any(|t| t.contains("too dense")), "{said:?}");
        // The Inspector's fix keeps the angle and light spacing.
        let patch = crate::views::gradient_ui::GradientPatch::dark_spacing(e.fits);
        let g = hatched(0.001).gradient.unwrap();
        let fixed = patch.apply(Some(&g), [0; 3]).unwrap();
        assert_eq!(
            fixed.machine,
            GradientMachine::Hatch {
                min_spacing: e.fits,
                max_spacing: 2.0_f64.max(e.fits),
                angle: 45.0,
            }
        );
        c.apply_reporting(&Command::SetRegionFill {
            regions: vec![key.clone()],
            fill: Some(RegionFill {
                gradient: Some(Box::new(fixed)),
                ..RegionFill::colour([0, 0, 0])
            }),
        });
        assert!(
            c.hatch_lines(std::slice::from_ref(&key))[0]
                .too_dense
                .is_none()
        );
    }

    /// #620: the hatch reads on any gradient and at any zoom: light lines
    /// on the dark end, dark on the light end, fainter when they merge, and
    /// a label that stays on screen while any of the region does.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn the_hatch_reads_on_any_gradient_and_zoom() {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        use locus_doc::gradient::{Gradient, GradientMachine};
        use locus_doc::region_fill::RegionFill;
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::new(-300.0, -300.0), Vec2::new(300.0, 300.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.view.display.fills = true;
        let key = c.regions()[0].key.clone();
        let mut g = Gradient::linear_from([0, 0, 0]);
        g.machine = GradientMachine::Hatch {
            min_spacing: 0.3,
            max_spacing: 2.0,
            angle: 45.0,
        };
        c.apply_reporting(&Command::SetRegionFill {
            regions: vec![key.clone()],
            fill: Some(RegionFill {
                gradient: Some(Box::new(g)),
                ..RegionFill::colour([0, 0, 0])
            }),
        });
        let h = c.hatch_lines(std::slice::from_ref(&key));
        let light = |x0: f64, x1: f64| {
            let near: Vec<bool> = h[0]
                .lines
                .iter()
                .filter(|(a, b, _)| a.lerp(*b, 0.5).x > x0 && a.lerp(*b, 0.5).x < x1)
                .map(|l| l.2)
                .collect();
            near.iter().filter(|l| **l).count() as f64 / near.len().max(1) as f64
        };
        assert!(light(-300.0, -200.0) < 0.05, "light lines on black");
        assert!(light(150.0, 300.0) > 0.95, "dark lines on white");
        // Lines and their alpha: zoomed out they merge and fade.
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 300.0));
        let shapes = |c: &AppState| {
            let input = egui::RawInput {
                screen_rect: Some(rect),
                ..egui::RawInput::default()
            };
            ctx.run_ui(input, |ui| c.draw_regions(ui.painter(), rect, false))
                .cleared()
                .shapes
        };
        let alpha = |c: &AppState| {
            shapes(c)
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::LineSegment { stroke, .. } => Some(stroke.color.a()),
                    _ => None,
                })
                .max()
                .unwrap()
        };
        c.view.camera.center = Vec2::ZERO;
        c.view.camera.pt_per_mm = 10.0;
        let near = alpha(&c);
        c.view.camera.pt_per_mm = 0.5;
        let far = alpha(&c);
        assert!(far < near / 2, "{far} against {near}");
        // Too dense, panned so the region's corner is far off screen: the
        // label is still inside the canvas.
        let mut g = Gradient::linear_from([0, 0, 0]);
        g.machine = GradientMachine::Hatch {
            min_spacing: 0.001,
            max_spacing: 2.0,
            angle: 45.0,
        };
        c.apply_reporting(&Command::SetRegionFill {
            regions: vec![key.clone()],
            fill: Some(RegionFill {
                gradient: Some(Box::new(g)),
                ..RegionFill::colour([0, 0, 0])
            }),
        });
        c.view.camera.pt_per_mm = 4.0;
        c.view.camera.center = Vec2::new(250.0, -250.0);
        let said: Vec<Rect> = shapes(&c)
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text().contains("too dense") => {
                    Some(Rect::from_min_size(t.pos, t.galley.size()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(said.len(), 1, "one label, unselected too");
        assert!(rect.contains_rect(said[0]), "{:?} in {rect:?}", said[0]);
    }

    /// #697: the "only in DXF and HPGL" note shows on a hovered or selected
    /// region only, while View ▸ Hatch notes is on and the region has room
    /// for it on screen.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn the_hatch_note_shows_only_when_wanted_and_room() {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        use locus_doc::gradient::{Gradient, GradientMachine};
        use locus_doc::region_fill::RegionFill;
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::new(-50.0, -25.0), Vec2::new(50.0, 25.0)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.view.display.fills = true;
        let key = c.regions()[0].key.clone();
        let mut g = Gradient::linear_from([0, 0, 0]);
        g.machine = GradientMachine::Hatch {
            min_spacing: 0.5,
            max_spacing: 2.0,
            angle: 45.0,
        };
        c.apply_reporting(&Command::SetRegionFill {
            regions: vec![key.clone()],
            fill: Some(RegionFill {
                gradient: Some(Box::new(g)),
                ..RegionFill::colour([0, 0, 0])
            }),
        });
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(600.0, 400.0));
        let notes = |c: &AppState| {
            let input = egui::RawInput {
                screen_rect: Some(rect),
                ..egui::RawInput::default()
            };
            ctx.run_ui(input, |ui| c.draw_regions(ui.painter(), rect, false))
                .cleared()
                .shapes
                .iter()
                .filter(|s| {
                    matches!(&s.shape, egui::Shape::Text(t)
                        if t.galley.text().contains("only in DXF and HPGL"))
                })
                .count()
        };
        c.view.camera.center = Vec2::ZERO;
        c.view.camera.pt_per_mm = 4.0;
        assert_eq!(notes(&c), 0, "neither hovered nor selected");
        c.selection.regions.hover = Some(key.clone());
        assert_eq!(notes(&c), 1, "hovered");
        c.selection.regions.hover = None;
        c.selection.regions.selected.insert(key.clone());
        assert_eq!(notes(&c), 1, "selected");
        c.view.display.hatch_notes = false;
        assert_eq!(notes(&c), 0, "View ▸ Hatch notes off");
        c.view.display.hatch_notes = true;
        // Zoomed out, the region is smaller on screen than the note: at
        // 1.2 pt/mm it is 120 pt wide, room for a wrapped note but not for
        // the note on one line.
        for pt_per_mm in [1.2, 0.5] {
            c.view.camera.pt_per_mm = pt_per_mm;
            assert_eq!(notes(&c), 0, "no room at {pt_per_mm}");
        }
        // At any zoom, a note that shows is on one line: never wrapped to
        // squeeze into a small region and cover it.
        let mut shown = 0;
        for step in 10..=40 {
            c.view.camera.pt_per_mm = f64::from(step) / 10.0;
            let input = egui::RawInput {
                screen_rect: Some(rect),
                ..egui::RawInput::default()
            };
            for s in ctx
                .run_ui(input, |ui| c.draw_regions(ui.painter(), rect, false))
                .cleared()
                .shapes
            {
                if let egui::Shape::Text(t) = &s.shape
                    && t.galley.text().contains("only in DXF and HPGL")
                {
                    shown += 1;
                    assert_eq!(t.galley.rows.len(), 1, "wrapped at {step}");
                }
            }
        }
        assert!(shown > 0, "it shows once there is room");
        // The dimmed hatch itself still shows.
        assert!(
            !c.hatch_lines(std::slice::from_ref(&key))[0]
                .lines
                .is_empty()
        );
    }

    /// #878: a joined shape's row is lit only by a click on it, and goes
    /// out like any selection.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_boolean_row_is_lit_like_any_selection() {
        let mut c = AppState::default();
        let rs: Vec<RegionKey> = c.regions().iter().map(|r| r.key.clone()).collect();
        c.selection.regions.click(Some(&rs[0]), Mods::default());
        c.start_combine(BoolOp::Union);
        c.combine_click(Some(rs[1].clone()));
        c.finish_combine();
        let id = *c.document().booleans().keys().next().unwrap();
        assert_eq!(c.lit_boolean(), None, "not lit after Apply");

        c.pick_boolean_row(id);
        assert_eq!(c.lit_boolean(), Some(id));
        assert_eq!(c.selection.regions.selected, c.body_keys(id));
        assert!(!c.selection.regions.selected.is_empty());
        c.pick_boolean_row(id);
        assert_eq!(c.lit_boolean(), None, "a second click");
        assert!(c.selection.regions.selected.is_empty());

        // Esc.
        c.pick_boolean_row(id);
        c.clear_selection();
        assert_eq!(c.lit_boolean(), None);

        // Selecting a curve.
        c.pick_boolean_row(id);
        let curve = c.document().entities().iter().next().unwrap().0;
        c.selection.items.set_all([curve]);
        assert_eq!(c.lit_boolean(), None);

        // Editing it: the two sides are drawn instead.
        c.pick_boolean_row(id);
        c.edit_recipe(id);
        assert_eq!(c.lit_boolean(), None);
    }

    /// #878: a selected filled piece has a selected line's look over the
    /// sketch, a hovered one a weaker one.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_filled_piece_is_ringed_like_a_line() {
        let mut c = AppState::default();
        let key = c.regions()[0].key.clone();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(600.0, 400.0));
        let widths = |c: &AppState| {
            let ctx = egui::Context::default();
            let input = egui::RawInput {
                screen_rect: Some(rect),
                ..egui::RawInput::default()
            };
            let mut w: Vec<f32> = ctx
                .run_ui(input, |ui| c.draw_region_rims(ui.painter(), rect, false))
                .cleared()
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Path(p) => Some(p.stroke.width),
                    _ => None,
                })
                .collect();
            // Each width once, however many loops the piece has.
            w.dedup();
            w
        };
        c.selection.regions.selected.insert(key.clone());
        assert!(widths(&c).is_empty(), "unfilled: its wash shows it");
        c.apply_reporting(&Command::SetRegionFill {
            regions: vec![key.clone()],
            fill: Some(locus_doc::region_fill::RegionFill::colour([255, 0, 0])),
        });
        let selected = vec![
            SELECTED_W + HALO_PT,
            SELECTED_W + 2.0 * CASING_PT,
            SELECTED_W,
        ];
        assert_eq!(widths(&c), selected);
        c.selection.regions.hover = Some(key.clone());
        assert_eq!(widths(&c), selected, "hover adds nothing to it");
        c.selection.regions.selected.clear();
        assert_eq!(widths(&c), [HOVER_W + 2.0 * CASING_PT, HOVER_W]);
    }

    #[test]
    fn a_note_fits_only_with_its_margin() {
        let region = Rect::from_min_size(Pos2::ZERO, egui::vec2(100.0, 40.0));
        assert!(note_fits(region, egui::vec2(82.0, 22.0)));
        assert!(!note_fits(region, egui::vec2(83.0, 10.0)));
        assert!(!note_fits(region, egui::vec2(10.0, 23.0)));
    }

    /// #592: a subtract that leaves nothing says so and swaps, while it is
    /// set up and once it is made; an intersect that does says so too.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn an_empty_boolean_says_so_and_swaps() {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        let rect = |c: &mut AppState, a: Vec2, b: Vec2| {
            for p in [a, b] {
                c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
            }
        };
        rect(&mut c, Vec2::ZERO, Vec2::new(40.0, 40.0));
        rect(&mut c, Vec2::new(10.0, 10.0), Vec2::new(20.0, 20.0));
        c.set_tool(Tool::Select);
        // The inner square, and the ring round it.
        let by_area = |small: bool, c: &AppState| {
            let mut rs: Vec<&Region> = c.regions().iter().collect();
            rs.sort_by(|a, b| a.area().total_cmp(&b.area()));
            rs[usize::from(!small) * (rs.len() - 1)].key.clone()
        };
        let (inner, ring) = (by_area(true, &c), by_area(false, &c));
        let says = |c: &mut AppState, what: &str| {
            let ctx = egui::Context::default();
            let mut texts = String::new();
            for _ in 0..2 {
                let out = ctx
                    .run_ui(egui::RawInput::default(), |ui| c.regions_ui(ui))
                    .cleared();
                texts = out
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("|");
            }
            texts.contains(what)
        };
        // The same region on both sides leaves nothing.
        c.selection.regions.selected.insert(inner.clone());
        c.start_combine(BoolOp::Subtract);
        assert!(says(&mut c, "Keep (blue): 1") && says(&mut c, "Cut away (red): 0"));
        c.combine_click(Some(inner.clone()));
        assert!(says(&mut c, "Nothing left") && says(&mut c, "Swap"));
        c.combine_click(Some(inner.clone()));
        c.combine_click(Some(ring.clone()));
        c.swap_combine();
        let sides = c.combine_recipe().unwrap().1;
        assert_eq!(
            (&sides.targets, &sides.tools),
            (&vec![ring], &vec![inner.clone()])
        );
        c.cancel_combine();
        // Stored: the Browser says it and swaps it.
        c.apply_boolean(
            None,
            Boolean {
                op: BoolOp::Subtract,
                targets: vec![inner.clone()],
                tools: vec![inner.clone(), by_area(false, &c)],
                result: None,
                follow: None,
                picked: None,
                old_search: false,
            },
        );
        let id = *c.document().booleans().keys().next().unwrap();
        let area = |c: &AppState| -> f64 {
            let r = &c.doc.sketcher.boolean_results()[&id];
            r.as_ref().unwrap().loops.iter().map(Loop::area).sum()
        };
        assert!(area(&c).abs() < 1e-9 && says(&mut c, "Nothing left"));
        c.swap_boolean(id);
        assert!(
            (area(&c) - 1500.0).abs() < 1e-6,
            "the cut-out: {}",
            area(&c)
        );
        assert!(!says(&mut c, "Nothing left"));
        c.undo();
        assert!(area(&c).abs() < 1e-9, "one step");
        c.apply_boolean(
            Some(id),
            Boolean {
                op: BoolOp::Intersect,
                targets: vec![inner],
                tools: vec![by_area(false, &c)],
                result: None,
                follow: None,
                picked: None,
                old_search: false,
            },
        );
        assert!(says(&mut c, "don't overlap") && !says(&mut c, "|Swap"));
    }

    /// #602 Convert to shapes from the app: the boolean goes, its result is
    /// plain curves in its place, one undo step; a refusal is a notice.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn convert_to_shapes_from_the_browser() {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [(0.0, 0.0), (40.0, 30.0), (20.0, 10.0), (60.0, 50.0)] {
            let p = Vec2::new(p.0, p.1);
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        let a = c.region_at(Vec2::new(5.0, 5.0)).unwrap();
        let b = c.region_at(Vec2::new(30.0, 20.0)).unwrap();
        // Only the overlap, so some lines are still the second rectangle's.
        c.set_single_areas(true);
        c.selection.regions.selected.insert(a);
        c.start_combine(BoolOp::Subtract);
        c.combine_click(Some(b));
        c.finish_combine();
        let id = *c.document().booleans().keys().next().unwrap();
        // All four of the first rectangle's lines lie beside replaced areas
        // only where they can be cut away (#866): they go, and the outline
        // has what is left of them.
        let first: Vec<_> = c
            .document()
            .entities()
            .iter()
            .filter(|(_, e)| matches!(e.geom, locus_doc::Geom::Line { .. }))
            .map(|(id, _)| id)
            .take(4)
            .collect();
        c.convert_to_shapes(id);
        assert!(c.document().booleans().is_empty(), "{:?}", c.doc.notice);
        assert_eq!(c.undo_label(), Some("Convert to shapes"));
        let gone = first
            .iter()
            .filter(|e| c.document().entity(**e).is_none())
            .count();
        assert_eq!(gone, 4);
        assert!(c.region_at(Vec2::new(5.0, 5.0)).is_some());
        c.undo();
        assert_eq!(c.document().booleans().len(), 1);
        // A boolean without a result says why.
        c.apply_reporting(&Command::SetBooleanResult { id, result: None });
        c.convert_to_shapes(id);
        assert_eq!(c.doc.notice.as_deref(), Some("Make it a shape first"));
    }

    /// #602 set-up flow: the panel says what to click, Apply waits with the
    /// reason until the boolean is valid, both sides are striped and
    /// outlined over a dark fill, and editing a boolean whose source is
    /// gone drops it, to be picked again.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn setting_up_says_what_to_click_and_waits_to_apply() {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [(0.0, 0.0), (40.0, 40.0), (10.0, 10.0), (20.0, 20.0)] {
            let p = Vec2::new(p.0, p.1);
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        let ring = c.region_at(Vec2::new(2.0, 2.0)).unwrap();
        let inner = c.region_at(Vec2::new(15.0, 15.0)).unwrap();
        // The ring black, as the owner's plate.
        c.doc
            .sketcher
            .apply(&Command::SetRegionFill {
                regions: vec![ring.clone()],
                fill: Some(locus_doc::region_fill::RegionFill::colour([0, 0, 0])),
            })
            .unwrap();
        c.rebuild();
        let says = |c: &mut AppState| {
            let ctx = egui::Context::default();
            let mut texts = String::new();
            for _ in 0..2 {
                let out = ctx
                    .run_ui(egui::RawInput::default(), |ui| c.regions_ui(ui))
                    .cleared();
                texts = out
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("|");
            }
            texts
        };
        c.selection.regions.selected.insert(ring.clone());
        c.start_combine(BoolOp::Subtract);
        assert!(says(&mut c).contains("Click what to cut away."));
        assert_eq!(
            c.combine_blocker().as_deref(),
            Some("Click what to cut away first.")
        );
        // Enter waits too, and says why.
        c.finish_combine();
        assert!(c.selection.regions.combine.is_some());
        assert_eq!(
            c.doc.notice.as_deref(),
            Some("Click what to cut away first.")
        );
        c.combine_click(Some(inner.clone()));
        assert!(says(&mut c).contains("Click another to add it"));
        assert_eq!(c.combine_blocker(), None);
        // Both sides read over the black fill: blue and red bands edged in
        // white, and outlines.
        let t = Tints::with(false, false);
        c.view.display.fills = true;
        c.view.camera.center = Vec2::new(20.0, 20.0);
        let (colours, _) = painted(&c, false);
        let white = Color32::from_rgba_unmultiplied(255, 255, 255, 190);
        for want in [t.target, t.tool, white] {
            assert!(colours.contains(&want), "{want:?}");
        }
        // Picking what is kept as well leaves nothing: Apply waits.
        c.combine_click(Some(ring.clone()));
        assert_eq!(
            c.combine_blocker().as_deref(),
            Some(empty_reason(BoolOp::Subtract))
        );
        c.combine_click(Some(ring.clone()));
        c.finish_combine();
        assert!(c.selection.regions.combine.is_none());
        let id = *c.document().booleans().keys().next().unwrap();
        // A source that is gone (#645) is dropped when editing.
        let mut b = c.document().boolean(id).unwrap().clone();
        // Of areas: one that follows its shapes finds them itself (#708).
        b.follow = None;
        b.tools.push(k(999));
        c.doc
            .sketcher
            .apply(&Command::EditBoolean { id, boolean: b })
            .unwrap();
        c.rebuild();
        c.edit_recipe(id);
        let combine = c.selection.regions.combine.as_ref().unwrap();
        assert_eq!(combine.tools.iter().collect::<Vec<_>>(), vec![&inner]);
        assert!(c.doc.notice.as_ref().unwrap().contains("no longer exist"));
        assert_eq!(c.combine_blocker(), None);
    }

    /// #866: inside a border the sources are replaced on the canvas as they
    /// are without it, and the result's outline is all that is left of them.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_border_does_not_bring_a_booleans_sources_back() {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for (a, b) in [
            ((0.0, 0.0), (60.0, 60.0)),
            ((30.0, 30.0), (90.0, 90.0)),
            ((-30.0, -30.0), (150.0, 130.0)),
        ] {
            for p in [a, b] {
                let p = Vec2::new(p.0, p.1);
                c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
            }
        }
        c.set_tool(Tool::Select);
        let at = |c: &AppState, x: f64, y: f64| c.region_at(Vec2::new(x, y)).unwrap();
        c.selection
            .regions
            .click(Some(&at(&c, 10.0, 10.0)), Mods::default());
        c.selection.regions.click(
            Some(&at(&c, 45.0, 45.0)),
            Mods {
                add: true,
                toggle: false,
            },
        );
        c.start_combine(BoolOp::Union);
        c.combine_click(Some(at(&c, 80.0, 80.0)));
        c.finish_combine();
        assert_eq!(c.doc.scene.replaced.curves.len(), 8);
        let drawn: f64 = c
            .doc
            .scene
            .results
            .iter()
            .flat_map(|r| &r.paths)
            .flat_map(|p| &p.segs)
            .map(|s| s.shape.length())
            .sum();
        assert!((drawn - 360.0).abs() < 1e-6, "{drawn}");
    }

    /// #602: two overlapping filled rectangles; a Subtract made in the app
    /// is a shape, filled like its first target, in one undo step. The
    /// sources aren't painted or stroked, the result is; Keep sources and
    /// "Make it a shape" each take one step.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_new_boolean_is_a_shape_that_replaces_its_sources() {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        use locus_doc::region_fill::RegionFill;
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for (a, b) in [((0.0, 0.0), (40.0, 30.0)), ((20.0, 10.0), (60.0, 50.0))] {
            for p in [a, b] {
                let p = Vec2::new(p.0, p.1);
                c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
            }
        }
        c.set_tool(Tool::Select);
        let at = |c: &AppState, x: f64, y: f64| c.region_at(Vec2::new(x, y)).unwrap();
        let all: Vec<RegionKey> = c.regions().iter().map(|r| r.key.clone()).collect();
        assert_eq!(all.len(), 3);
        let red = Color32::from_rgb(200, 0, 0);
        c.apply_reporting(&Command::SetRegionFill {
            regions: all.clone(),
            fill: Some(RegionFill::colour([200, 0, 0])),
        });
        // Keep the lower-left rectangle, cut the upper-right one away.
        c.selection
            .regions
            .click(Some(&at(&c, 5.0, 5.0)), Mods::default());
        c.selection.regions.click(
            Some(&at(&c, 30.0, 20.0)),
            Mods {
                add: true,
                toggle: false,
            },
        );
        c.start_combine(BoolOp::Subtract);
        c.combine_click(Some(at(&c, 50.0, 40.0)));
        c.finish_combine();
        let (id, b) = c
            .document()
            .booleans()
            .iter()
            .next()
            .map(|(i, b)| (*i, b.clone()))
            .unwrap();
        let res = b.result.clone().unwrap();
        assert!(!res.keep_sources);
        // Its result is a region, filled like the first target.
        let key = RegionKey {
            bounds: vec![id.get()],
            index: 0,
        };
        assert_eq!(c.resolved_fill(&key), Some(RegionFill::colour([200, 0, 0])));
        assert_eq!(c.region_at(Vec2::new(5.0, 5.0)), Some(key.clone()));
        // Every curve bounds only sources, so none is stroked; the result is.
        assert_eq!(c.doc.scene.replaced.curves.len(), 8);
        assert_eq!(c.doc.scene.results.len(), 1);
        let mut mesh = crate::views::canvas::strokes::StrokeMesh::default();
        mesh.refresh(c.doc.scene_stamp, c.document(), &c.doc.scene);
        let strokes: Vec<_> = mesh.parts(false, 10.0).collect();
        assert!(!strokes.is_empty(), "the result is stroked");
        // Painted: the result blue, no source red left.
        c.apply_reporting(&Command::SetRegionFill {
            regions: vec![key.clone()],
            fill: Some(RegionFill::colour([0, 0, 200])),
        });
        c.rebuild();
        c.view.display.fills = true;
        c.view.camera.center = Vec2::new(10.0, 10.0);
        let (colours, _) = painted(&c, false);
        assert!(colours.iter().any(|k| k.b() > 150 && k.r() < 50));
        assert!(!colours.contains(&red), "a source is still painted");
        // Display ▸ Profiles shades the result only, not the sources under
        // it (a cut-out hole stays clear).
        c.view.display.profiles = true;
        let (shaded, _) = painted(&c, false);
        let result = colours.iter().filter(|k| k.b() > 150 && k.r() < 50).count();
        assert_eq!(shaded.len() - colours.len(), result);
        c.view.display.profiles = false;
        c.undo();
        // One undo step made it.
        assert_eq!(c.undo().as_deref(), Some("Add subtract"));
        assert!(c.document().booleans().is_empty());
        assert!(c.document().region_fill(&key).is_none());
        c.redo();
        c.rebuild();
        // Keep sources: they are painted again.
        c.keep_sources(id, true);
        assert!(c.doc.scene.replaced.is_empty());
        let (colours, _) = painted(&c, false);
        assert!(colours.contains(&red));
        // An older boolean (no result) is only shown until made a shape.
        c.apply_reporting(&Command::SetBooleanResult { id, result: None });
        c.rebuild();
        assert!(c.doc.scene.results.is_empty() && c.doc.scene.replaced.is_empty());
        c.make_shape(id);
        assert!(c.document().boolean(id).unwrap().result.is_some());
        assert_eq!(c.undo_label(), Some("Make the result a shape"));
        assert_eq!(c.doc.scene.results.len(), 1);
    }

    /// The owner's A13 rectangles: 40 × 30 at the origin, and 40 × 40 at
    /// (20, 10), each area red.
    #[allow(clippy::unwrap_used)]
    fn two_rectangles() -> AppState {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [(0.0, 0.0), (40.0, 30.0), (20.0, 10.0), (60.0, 50.0)] {
            let p = Vec2::new(p.0, p.1);
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        assert_eq!(c.regions().len(), 3);
        c
    }

    /// #942: a shape joined the way the app joins it comes through Insert
    /// joined, filled and still following its circles.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn an_inserted_joined_shape_stays_joined_and_editable() {
        use locus_doc::{Geom, Style, region_fill::RegionFill};
        const RED: [u8; 3] = [200, 30, 30];
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        let layer = c.active_layer();
        let add = |c: &mut AppState, geom| {
            let cmd = Command::AddEntity {
                layer,
                construction: false,
                style: Style::default(),
                geom,
            };
            c.doc.sketcher.apply(&cmd).unwrap().entities[0]
        };
        for x in [24.0, 36.0] {
            let pos = Vec2::new(x, 16.0);
            let center = add(&mut c, Geom::Point { pos });
            add(
                &mut c,
                Geom::Circle {
                    center,
                    radius: 9.0,
                },
            );
        }
        c.rebuild();
        // The two circles are picked and joined, as from the Regions panel.
        let regions = c.regions().iter().map(|r| r.key.clone()).collect();
        c.apply_reporting(&Command::SetRegionFill {
            regions,
            fill: Some(RegionFill::colour(RED)),
        });
        c.rebuild();
        for x in [18.0, 42.0] {
            let area = c.region_at(Vec2::new(x, 16.0)).unwrap();
            c.selection.regions.selected.insert(area);
        }
        c.start_combine(BoolOp::Union);

        // The joined area of two circles of radius 9, `d` apart.
        let union = |d: f64| {
            let r: f64 = 9.0;
            let lens =
                2.0 * r * r * (d / (2.0 * r)).acos() - d / 2.0 * (4.0 * r * r - d * d).sqrt();
            2.0 * std::f64::consts::PI * r * r - lens
        };
        // One outline, filled, its sources not drawn, following them.
        let joined = |c: &AppState, want: f64| {
            let doc = c.document();
            let (&id, b) = doc.booleans().iter().next().unwrap();
            assert!(b.follow.is_some());
            assert!(b.targets.iter().all(|k| c.region(k).is_some()), "{b:?}");
            let results = c.doc.sketcher.boolean_results();
            let area = results[&id].as_ref().unwrap();
            assert!((area.area() - want).abs() < 1e-3, "{}", area.area());
            let keys = locus_doc::boolean::result_regions(id, area);
            assert_eq!(keys.len(), 1, "one outline");
            let fill = c.resolved_fill(&keys[0].key).unwrap();
            assert_eq!(fill, RegionFill::colour(RED));
            assert!(!c.doc.scene.replaced.curves.is_empty());
        };
        joined(&c, union(12.0));
        let text = locus_doc::file::save(c.document()).unwrap();
        // The ID counter is never turned back by Undo.
        let contents = |c: &AppState| {
            let text = locus_doc::file::save(c.document()).unwrap();
            let kept = text
                .lines()
                .filter(|l| !l.trim_start().starts_with("next_id:"));
            kept.collect::<Vec<_>>().join("\n")
        };

        // Into a drawing with something of its own, so every ID moves.
        c.load(locus_doc::Document::new());
        let pos = Vec2::new(-50.0, -50.0);
        add(&mut c, Geom::Point { pos });
        c.rebuild();
        let before = contents(&c);
        assert!(c.apply_reporting(&Command::InsertDrawing {
            text,
            offset: Default::default()
        }));
        c.rebuild();
        joined(&c, union(12.0));
        let inserted = contents(&c);

        // Moving a circle of the copy moves the joined shape with it.
        let entities = c.document().entities();
        let center = entities
            .iter()
            .filter(|(_, e)| matches!(e.geom, Geom::Point { pos } if pos.x > 30.0))
            .map(|(id, _)| id)
            .next()
            .unwrap();
        let pos = Vec2::new(38.0, 16.0);
        assert!(c.apply_reporting(&Command::ModifyEntity {
            id: center,
            geom: Geom::Point { pos },
        }));
        c.rebuild();
        joined(&c, union(14.0));

        c.undo();
        assert_eq!(contents(&c), inserted);
        c.undo();
        assert_eq!(contents(&c), before);
    }

    /// Draws with a two-click tool, then selects again.
    fn draw(c: &mut AppState, tool: crate::tools::Tool, a: (f64, f64), b: (f64, f64)) {
        use crate::tools::{Pick, Tool};
        c.set_tool(tool);
        for p in [a, b] {
            let p = Vec2::new(p.0, p.1);
            let click = crate::tool::ToolEvent::Click(Pick::free(p));
            c.tool_event(click, None, crate::settings::Units::Mm);
        }
        c.set_tool(Tool::Select);
        c.rebuild();
    }

    /// The text the Regions panel shows.
    fn panel_text(c: &mut AppState) -> String {
        let ctx = egui::Context::default();
        let mut texts = String::new();
        for _ in 0..2 {
            let out = ctx
                .run_ui(egui::RawInput::default(), |ui| c.regions_ui(ui))
                .cleared();
            texts = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("|");
        }
        texts
    }

    /// #878: at the narrowest the Browser gets (the dock stops at 175 pt,
    /// less its margins), every control of a boolean's rows is whole: none
    /// runs past the edge or squeezes its text into a column.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn boolean_rows_wrap_whole_controls_in_a_narrow_browser() {
        const WIDTH: f32 = 150.0;
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(crate::tools::Tool::RectCorner);
        for p in [(0.0, 0.0), (20.0, 20.0), (10.0, 10.0), (30.0, 30.0)] {
            let at = crate::tools::Pick::free(Vec2::new(p.0, p.1));
            let click = crate::tool::ToolEvent::Click(at);
            c.tool_event(click, None, crate::settings::Units::Mm);
        }
        c.set_tool(crate::tools::Tool::Select);
        let a = c.region_at(Vec2::new(5.0, 5.0)).unwrap();
        let b = c.region_at(Vec2::new(25.0, 25.0)).unwrap();
        let shown = |c: &mut AppState| {
            let ctx = egui::Context::default();
            let mut texts = Vec::new();
            for _ in 0..2 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(WIDTH, 900.0),
                    )),
                    ..egui::RawInput::default()
                };
                let out = ctx.run_ui(input, |ui| c.regions_ui(ui)).cleared();
                texts = out
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Text(t) => {
                            let right = t.pos.x + t.galley.rect.right();
                            let rows = &t.galley.rows;
                            // A line may only break between words.
                            let broken = rows.windows(2).any(|w| {
                                !w[0].ends_with_newline
                                    && !w[0].text().ends_with(char::is_whitespace)
                                    && !w[1].text().starts_with(char::is_whitespace)
                            });
                            assert!(!broken, "broke a word: {}", t.galley.text());
                            assert!(right <= WIDTH, "{}: {right} pt", t.galley.text());
                            Some((t.galley.text().to_owned(), right, rows.len()))
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>();
            }
            texts
        };
        let whole = |c: &mut AppState, wanted: &[&str]| {
            let texts = shown(c);
            for w in wanted {
                let (_, right, rows) = texts.iter().find(|t| t.0 == *w).unwrap_or_else(|| {
                    panic!("no {w} in {texts:?}");
                });
                assert!(
                    *right <= WIDTH && *rows == 1,
                    "{w}: {right} pt, {rows} rows"
                );
            }
        };
        c.selection.regions.selected.insert(a);
        // The pick switch's two choices too (#878).
        whole(
            &mut c,
            &[
                "Union",
                "Subtract",
                "Intersect",
                "Whole shapes",
                "Single areas",
            ],
        );
        c.start_combine(BoolOp::Subtract);
        c.combine_click(Some(b));
        whole(&mut c, &["Apply  ⏎", "Cancel  Esc"]);
        c.finish_combine();
        c.selection.regions.selected.clear();
        whole(
            &mut c,
            &[
                "Edit",
                "Delete",
                "Follow shapes",
                "Keep sources",
                "Fill over holes",
                "Convert to shapes",
            ],
        );
    }

    /// #706: booleans take whole shapes, for all three operations, wherever
    /// in a shape the clicks are: the right area, no source lines left over,
    /// one undo step.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn booleans_take_whole_shapes() {
        let (first, overlap, second) = ((5.0, 5.0), (30.0, 20.0), (50.0, 40.0));
        for (op, want) in [
            (BoolOp::Subtract, 800.0),
            (BoolOp::Union, 2400.0),
            (BoolOp::Intersect, 400.0),
        ] {
            for click in [second, overlap] {
                let mut c = two_rectangles();
                let at = |c: &AppState, p: (f64, f64)| c.region_at(Vec2::new(p.0, p.1)).unwrap();
                let (a, b) = (at(&c, first), at(&c, click));
                c.selection.regions.selected.insert(a);
                if op == BoolOp::Union {
                    c.selection.regions.selected.insert(at(&c, second));
                    c.start_combine(op);
                } else {
                    c.start_combine(op);
                    // What the pointer shades is what a click takes.
                    let shaded = c.combine_pick(&b);
                    assert_eq!(shaded.len(), 2);
                    c.combine_click(Some(b));
                    assert_eq!(c.selection.regions.combine.as_ref().unwrap().tools, shaded);
                    let text = panel_text(&mut c);
                    assert!(
                        text.contains("(blue): 1") && text.contains("(red): 1"),
                        "{text}"
                    );
                    assert!(!text.contains(CUTS_NOTHING));
                    c.finish_combine();
                }
                let results = c.doc.sketcher.boolean_results();
                let area = results.values().next().unwrap().as_ref().unwrap().area();
                assert!((area - want).abs() < 1e-6, "{op:?}: {area}");
                assert_eq!(c.doc.scene.replaced.curves.len(), 8, "{op:?}: lines left");
                assert_eq!(c.regions().len(), 4);
                c.undo();
                assert!(c.document().booleans().is_empty(), "one step");
            }
        }
    }

    /// #708: a boolean of whole shapes follows them from the start and one
    /// of single areas doesn't; the switch is on each boolean's row.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_new_boolean_follows_its_shapes_unless_made_from_single_areas() {
        for single in [false, true] {
            let mut c = two_rectangles();
            c.set_single_areas(single);
            let at = |c: &AppState, x: f64, y: f64| c.region_at(Vec2::new(x, y)).unwrap();
            let (a, b) = (at(&c, 5.0, 5.0), at(&c, 50.0, 40.0));
            c.selection.regions.selected.insert(a);
            c.start_combine(BoolOp::Subtract);
            c.combine_click(Some(b));
            c.finish_combine();
            let id = *c.document().booleans().keys().next().unwrap();
            let follows = |c: &AppState| c.document().boolean(id).unwrap().follow.is_some();
            assert_eq!(follows(&c), !single);
            assert!(panel_text(&mut c).contains("Follow shapes"));
            let why = c.unfollowable().get(&id).copied();
            assert_eq!(
                why,
                single.then_some(locus_doc::follow::Unfollowable::SingleAreas)
            );
            if single {
                continue;
            }
            c.swap_boolean(id);
            assert!(follows(&c));
            c.follow_shapes(id, false);
            assert!(!follows(&c));
            assert_eq!(c.undo().as_deref(), Some("Follow shapes"));
            assert!(follows(&c));
            // Editing it keeps it following.
            c.edit_recipe(id);
            c.finish_combine();
            assert!(follows(&c));
        }
    }

    /// #870: a new joined shape starts with Fill over holes unticked; the
    /// switch is one undo step and Edit keeps it.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn fill_over_holes_starts_off_and_is_one_step() {
        let mut c = two_rectangles();
        let at = |c: &AppState, x: f64, y: f64| c.region_at(Vec2::new(x, y)).unwrap();
        let (a, b) = (at(&c, 5.0, 5.0), at(&c, 50.0, 40.0));
        c.selection.regions.selected.insert(a);
        c.start_combine(BoolOp::Union);
        c.combine_click(Some(b));
        c.finish_combine();
        let id = *c.document().booleans().keys().next().unwrap();
        let over = |c: &AppState| {
            let b = c.document().boolean(id).unwrap();
            b.result.as_ref().unwrap().fill_over
        };
        assert!(!over(&c));
        assert!(panel_text(&mut c).contains("Fill over holes"));
        c.fill_over_holes(id, true);
        assert!(over(&c));
        c.edit_recipe(id);
        c.finish_combine();
        assert!(over(&c), "Edit keeps it");
        c.keep_sources(id, true);
        assert!(over(&c), "so does Keep sources");
        c.undo();
        c.undo();
        c.undo();
        assert!(!over(&c));
    }

    /// #1060: the box is greyed while there is nothing it could cover, says
    /// why, and is never greyed while ticked.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn fill_over_holes_is_greyed_with_nothing_to_fill() {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        let rect = |c: &mut AppState, a: (f64, f64), b: (f64, f64)| {
            c.set_tool(Tool::RectCorner);
            for p in [a, b] {
                let p = Vec2::new(p.0, p.1);
                c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
            }
            c.set_tool(Tool::Select);
            c.rebuild();
        };
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        rect(&mut c, (0.0, 0.0), (100.0, 100.0));
        rect(&mut c, (40.0, 40.0), (60.0, 60.0));
        let at = |c: &AppState, x: f64, y: f64| c.region_at(Vec2::new(x, y)).unwrap();
        let (ring, inner) = (at(&c, 5.0, 5.0), at(&c, 50.0, 50.0));
        c.selection.regions.selected.insert(ring);
        c.start_combine(BoolOp::Subtract);
        c.combine_click(Some(inner));
        c.finish_combine();
        let id = *c.document().booleans().keys().next().unwrap();
        let why = |c: &AppState| {
            let b = c.document().boolean(id).unwrap();
            let ticked = b.result.as_ref().unwrap().fill_over;
            let cuts = !c.idle_booleans().contains(&id);
            fill_over_blocked(true, ticked, c.fillable_booleans().contains(&id), cuts)
        };
        assert_eq!(why(&c), Some(FILL_OVER_CUT), "only the cut-away hole");
        c.fill_over_holes(id, true);
        assert_eq!(why(&c), None, "a ticked box can be unticked");
        c.fill_over_holes(id, false);
        assert_eq!(why(&c), Some(FILL_OVER_CUT));
        rect(&mut c, (10.0, 10.0), (30.0, 30.0));
        assert_eq!(why(&c), None, "a shape drawn inside afterwards");
        tap_fill(&mut c, (20.0, 20.0), [200, 30, 30]);
        assert_eq!(why(&c), Some(FILL_OVER_CUT), "it shows its own fill anyway");
    }

    #[test]
    fn what_greys_fill_over_holes() {
        assert_eq!(
            fill_over_blocked(true, false, false, false),
            Some(FILL_OVER_NOTHING)
        );
        // An older file's reason comes before the rest.
        for (ticked, fillable) in [(false, false), (true, false), (false, true)] {
            let why = fill_over_blocked(false, ticked, fillable, true);
            assert_eq!(why, Some(FILL_OVER_UNKNOWN));
        }
    }

    /// #1063: the row counts what was picked, whatever is drawn after, with
    /// Follow shapes on and off.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_boolean_row_counts_what_was_picked() {
        for (op, want) in [
            (BoolOp::Subtract, "Subtract · keep 1, cut away 1"),
            (BoolOp::Union, "Union · shapes 1, add 1"),
            (BoolOp::Intersect, "Intersect · keep 1, only inside 1"),
        ] {
            for follows in [true, false] {
                let mut c = two_rectangles();
                let at = |c: &AppState, x: f64, y: f64| c.region_at(Vec2::new(x, y)).unwrap();
                let (a, b) = (at(&c, 5.0, 5.0), at(&c, 50.0, 40.0));
                c.selection.regions.selected.insert(a);
                c.start_combine(op);
                c.combine_click(Some(b));
                c.finish_combine();
                let id = *c.document().booleans().keys().next().unwrap();
                if !follows {
                    c.follow_shapes(id, false);
                }
                assert!(panel_text(&mut c).contains(want), "{}", panel_text(&mut c));
                // A shape inside, then a line across both.
                draw(
                    &mut c,
                    crate::tools::Tool::RectCorner,
                    (2.0, 2.0),
                    (8.0, 8.0),
                );
                assert!(
                    panel_text(&mut c).contains(want),
                    "{follows}: {}",
                    panel_text(&mut c)
                );
                draw(&mut c, crate::tools::Tool::Line, (-5.0, 15.0), (70.0, 15.0));
                assert!(
                    panel_text(&mut c).contains(want),
                    "{follows}: {}",
                    panel_text(&mut c)
                );
            }
        }
    }

    /// #1063: a hidden layer is said to be one; a shape that is gone keeps
    /// its warning.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_hidden_layer_is_not_a_missing_shape() {
        use locus_doc::LayerProps;
        for follows in [true, false] {
            let mut c = two_rectangles();
            let at = |c: &AppState, x: f64, y: f64| c.region_at(Vec2::new(x, y)).unwrap();
            let (a, b) = (at(&c, 5.0, 5.0), at(&c, 50.0, 40.0));
            c.selection.regions.selected.insert(a);
            c.start_combine(BoolOp::Union);
            c.combine_click(Some(b));
            c.finish_combine();
            let id = *c.document().booleans().keys().next().unwrap();
            if !follows {
                c.follow_shapes(id, false);
            }
            let layer = c.active_layer();
            let show = |c: &mut AppState, on: bool| {
                assert!(c.apply_reporting(&Command::SetLayerProps {
                    id: layer,
                    props: LayerProps {
                        visible: Some(on),
                        ..LayerProps::default()
                    },
                }));
                c.rebuild();
            };
            show(&mut c, false);
            let text = panel_text(&mut c);
            assert!(text.contains(LAYER_HIDDEN), "{follows}: {text}");
            assert!(!text.contains('⚠'), "{follows}: {text}");
            assert!(text.contains("shapes 1, add 1"), "{follows}: {text}");
            show(&mut c, true);
            assert!(!panel_text(&mut c).contains(LAYER_HIDDEN));

            // One side of one rectangle goes: that is not the layer's doing.
            let doc = c.doc.sketcher.document();
            let side = doc
                .entities()
                .iter()
                .find(|(_, e)| matches!(e.geom, locus_doc::Geom::Line { .. }))
                .map(|(i, _)| i)
                .unwrap();
            let plan = locus_doc::delete::delete_plan(doc, &[side]).unwrap();
            assert!(c.apply_reporting(&plan.command));
            c.rebuild();
            show(&mut c, false);
            let text = panel_text(&mut c);
            assert!(!text.contains(LAYER_HIDDEN), "{follows}: {text}");
            assert!(text.contains('⚠'), "{follows}: {text}");
        }
    }

    /// Whether Fill over holes is greyed, and whether it is ticked.
    fn fill_over_box(c: &mut AppState) -> (bool, bool) {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let _ = ctx
            .run_ui(egui::RawInput::default(), |ui| c.regions_ui(ui))
            .cleared();
        let out = ctx
            .run_ui(egui::RawInput::default(), |ui| c.regions_ui(ui))
            .cleared();
        let tree = out.platform_output.accesskit_update.unwrap_or_else(|| {
            panic!("no AccessKit tree");
        });
        let (_, node) = tree
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some("Fill over holes"))
            .unwrap_or_else(|| panic!("no Fill over holes box"));
        let ticked = node.toggled() == Some(egui::accesskit::Toggled::True);
        (node.is_disabled(), ticked)
    }

    /// #1064: with its layer hidden the box is greyed, ticked or not, and
    /// keeps its tick.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn fill_over_holes_is_greyed_while_the_layer_is_hidden() {
        use locus_doc::LayerProps;
        for ticked in [false, true] {
            let mut c = two_rectangles();
            let at = |c: &AppState, x: f64, y: f64| c.region_at(Vec2::new(x, y)).unwrap();
            let (a, b) = (at(&c, 5.0, 5.0), at(&c, 50.0, 40.0));
            c.selection.regions.selected.insert(a);
            c.start_combine(BoolOp::Union);
            c.combine_click(Some(b));
            c.finish_combine();
            let id = *c.document().booleans().keys().next().unwrap();
            if ticked {
                c.fill_over_holes(id, true);
            }
            let layer = c.active_layer();
            assert!(c.apply_reporting(&Command::SetLayerProps {
                id: layer,
                props: LayerProps {
                    visible: Some(false),
                    ..LayerProps::default()
                },
            }));
            c.rebuild();
            assert_eq!(fill_over_box(&mut c), (true, ticked));
        }
    }

    /// The clicks and the colour, through the calls the app makes: the
    /// canvas's pick, the selection, and the Properties fill on what is
    /// selected.
    fn tap_fill(c: &mut AppState, p: (f64, f64), colour: [u8; 3]) {
        let hit = c.region_at(Vec2::new(p.0, p.1));
        c.selection.regions.click(hit.as_ref(), Mods::default());
        fill_selected(c, colour);
    }

    fn fill_selected(c: &mut AppState, colour: [u8; 3]) {
        let regions = c.selection.regions.selected.iter().cloned().collect();
        c.apply_reporting(&Command::SetRegionFill {
            regions,
            fill: Some(locus_doc::region_fill::RegionFill::colour(colour)),
        });
        c.rebuild();
    }

    /// What shows at `p`: the face's colour, else the result's under it.
    fn colour_at(c: &AppState, p: (f64, f64)) -> Option<[u8; 3]> {
        let w = Vec2::new(p.0, p.1);
        let painted = |k: &RegionKey| c.resolved_fill(k).and_then(|f| f.painted());
        c.region_at(w).and_then(|k| painted(&k)).or_else(|| {
            let doc = c.doc.sketcher.document();
            let mut under = c
                .regions()
                .iter()
                .filter(|r| locus_doc::boolean::result_of(doc, &r.key).is_some() && r.contains(w));
            under.find_map(|r| painted(&r.key))
        })
    }

    /// The two rectangles joined, with a circle across its left side.
    #[allow(clippy::unwrap_used)]
    fn joined_with_circle() -> (AppState, BooleanId) {
        let mut c = two_rectangles();
        let at = |c: &AppState, x: f64, y: f64| c.region_at(Vec2::new(x, y)).unwrap();
        let (a, b) = (at(&c, 5.0, 5.0), at(&c, 50.0, 40.0));
        c.selection.regions.selected.insert(a);
        c.start_combine(BoolOp::Union);
        c.combine_click(Some(b));
        c.finish_combine();
        let layer = c.doc.active_layer;
        let add = |c: &mut AppState, geom| {
            c.doc
                .sketcher
                .apply(&Command::AddEntity {
                    layer,
                    construction: false,
                    style: Default::default(),
                    geom,
                })
                .unwrap()
                .entities[0]
        };
        let pos = Vec2::new(0.0, 15.0);
        let center = add(&mut c, locus_doc::Geom::Point { pos });
        add(
            &mut c,
            locus_doc::Geom::Circle {
                center,
                radius: 5.0,
            },
        );
        c.rebuild();
        let id = *c.doc.sketcher.document().booleans().keys().next().unwrap();
        (c, id)
    }

    /// #870: a circle across a joined shape is two pieces, each coloured by
    /// its own click, and a click on the body takes the joined shape.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn each_side_of_a_crossing_circle_takes_its_own_colour() {
        const RED: [u8; 3] = [255, 0, 0];
        const BLUE: [u8; 3] = [0, 0, 255];
        const GREEN: [u8; 3] = [0, 200, 0];
        let (left, right, body) = ((-3.0, 15.0), (3.0, 15.0), (30.0, 15.0));
        let (mut c, _) = joined_with_circle();
        tap_fill(&mut c, body, GREEN);
        tap_fill(&mut c, right, RED);
        assert_eq!(colour_at(&c, left), None);
        assert_eq!(colour_at(&c, right), Some(RED));
        tap_fill(&mut c, left, BLUE);
        assert_eq!(colour_at(&c, left), Some(BLUE));
        assert_eq!(colour_at(&c, right), Some(RED));
        assert_eq!(colour_at(&c, body), Some(GREEN));
    }

    /// #870: the joined shape's row in Regions colours every part of its
    /// body, split or not.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn the_row_colours_every_part_of_a_split_body() {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        const RED: [u8; 3] = [255, 0, 0];
        const GREEN: [u8; 3] = [0, 200, 0];
        let (near, far) = ((5.0, 5.0), (30.0, 25.0));
        let (mut c, id) = joined_with_circle();
        // A line that cuts the body's near corner off.
        c.set_tool(Tool::Line);
        for p in [(-10.0, 25.0), (25.0, -10.0)] {
            let p = Vec2::new(p.0, p.1);
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        c.rebuild();
        tap_fill(&mut c, near, RED);
        assert_eq!(colour_at(&c, near), Some(RED));
        assert_eq!(colour_at(&c, far), None);
        c.selection.regions.selected = c.body_keys(id);
        fill_selected(&mut c, GREEN);
        assert_eq!(colour_at(&c, near), Some(GREEN));
        assert_eq!(colour_at(&c, far), Some(GREEN));
    }

    /// #706 Single areas: picks are exactly what is clicked, as before, and
    /// a subtract that takes nothing away says so but can be applied.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn single_areas_and_a_subtract_that_cuts_nothing() {
        let mut c = two_rectangles();
        let at = |c: &AppState, x: f64, y: f64| c.region_at(Vec2::new(x, y)).unwrap();
        let (a, o, b) = (at(&c, 5.0, 5.0), at(&c, 30.0, 20.0), at(&c, 50.0, 40.0));
        c.selection.regions.selected.insert(a.clone());
        c.start_combine(BoolOp::Subtract);
        let kept = |c: &AppState| {
            c.selection
                .regions
                .combine
                .as_ref()
                .unwrap()
                .targets
                .clone()
        };
        assert_eq!(kept(&c).len(), 2);
        // What is kept follows the switch, both ways.
        c.set_single_areas(true);
        assert_eq!(kept(&c), vec![a.clone()]);
        c.set_single_areas(false);
        assert_eq!(kept(&c).len(), 2);
        c.set_single_areas(true);
        c.combine_click(Some(o.clone()));
        c.combine_click(Some(b.clone()));
        c.combine_click(Some(o.clone()));
        let (_, recipe) = c.combine_recipe().unwrap();
        assert_eq!((recipe.targets, recipe.tools), (vec![a], vec![b]));
        assert!(panel_text(&mut c).contains(CUTS_NOTHING));
        assert_eq!(c.combine_blocker(), None);
        c.finish_combine();
        assert_eq!(c.document().booleans().len(), 1);
        assert!(panel_text(&mut c).contains(CUTS_NOTHING), "on its row");
        // Cutting the overlap out of the second does take something.
        c.undo();
        c.selection.regions.selected.insert(o.clone());
        c.set_single_areas(false);
        c.start_combine(BoolOp::Subtract);
        c.combine_click(Some(at(&c, 50.0, 40.0)));
        c.finish_combine();
        assert!(!panel_text(&mut c).contains(CUTS_NOTHING));
    }

    /// A square with a square hole drawn in it, and one more apart.
    #[allow(clippy::unwrap_used)]
    fn a_hole_and_one_apart() -> AppState {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [
            (0.0, 0.0),
            (60.0, 50.0),
            (20.0, 20.0),
            (30.0, 30.0),
            (80.0, 0.0),
            (90.0, 10.0),
        ] {
            let p = Vec2::new(p.0, p.1);
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
        assert_eq!(c.regions().len(), 3);
        c
    }

    /// #1054: a subtract of what is already a hole says so while it is set
    /// up, and nothing afterwards; with something apart as well it warns.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_subtract_of_a_hole_says_it_is_one() {
        let mut c = a_hole_and_one_apart();
        let at = |c: &AppState, x: f64, y: f64| c.region_at(Vec2::new(x, y)).unwrap();
        let (ring, hole, apart) = (at(&c, 5.0, 5.0), at(&c, 25.0, 25.0), at(&c, 85.0, 5.0));
        c.selection.regions.selected.insert(ring);
        c.start_combine(BoolOp::Subtract);
        c.combine_click(Some(hole));
        let text = panel_text(&mut c);
        assert!(text.contains(ALREADY_A_HOLE), "{text}");
        assert!(!text.contains(CUTS_NOTHING), "{text}");
        c.combine_click(Some(apart.clone()));
        let text = panel_text(&mut c);
        assert!(text.contains(CUTS_NOTHING), "{text}");
        assert!(!text.contains(ALREADY_A_HOLE), "{text}");
        c.combine_click(Some(apart));
        assert_eq!(c.combine_blocker(), None);
        c.finish_combine();
        let text = panel_text(&mut c);
        assert!(!text.contains(CUTS_NOTHING), "on its row: {text}");
        assert!(!text.contains(ALREADY_A_HOLE), "on its row: {text}");
        let id = *c.document().booleans().keys().next().unwrap();
        c.edit_recipe(id);
        let text = panel_text(&mut c);
        assert!(!text.contains(CUTS_NOTHING), "editing: {text}");
        assert!(!text.contains(ALREADY_A_HOLE), "editing: {text}");
    }

    /// #1054: the area a joined shape hides is empty canvas: not found, not
    /// counted, and out of the selection when an edit or Redo hides it.
    /// While the boolean is edited, and with Keep sources, it is an area.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn what_a_joined_shape_hides_is_not_there() {
        let mut c = a_hole_and_one_apart();
        let at = |c: &AppState, x: f64, y: f64| c.region_at(Vec2::new(x, y));
        let (ring, hole) = (at(&c, 5.0, 5.0).unwrap(), at(&c, 25.0, 25.0).unwrap());
        c.selection.regions.selected.insert(ring);
        c.start_combine(BoolOp::Subtract);
        c.combine_click(Some(hole.clone()));
        c.finish_combine();
        assert_eq!(at(&c, 25.0, 25.0), None);
        assert!(at(&c, 5.0, 5.0).is_some());
        assert_eq!(c.region_count(), 2);
        assert_eq!(c.select_regions(false), 2);

        let id = *c.document().booleans().keys().next().unwrap();
        c.edit_recipe(id);
        assert_eq!(at(&c, 25.0, 25.0), Some(hole.clone()));
        c.cancel_combine();

        c.clear_selection();
        c.undo();
        assert_eq!(at(&c, 25.0, 25.0), Some(hole.clone()));
        assert_eq!(c.region_count(), 3);
        c.selection.regions.selected.insert(hole.clone());
        c.selection.regions.hover = Some(hole.clone());
        c.redo();
        assert!(c.selection.regions.selected.is_empty());
        assert_eq!(c.selection.regions.hover, None);

        let mut result = c.document().boolean(id).unwrap().result.clone();
        result.as_mut().unwrap().keep_sources = true;
        c.apply_reporting(&Command::SetBooleanResult { id, result });
        assert_eq!(at(&c, 25.0, 25.0), Some(hole));
    }

    /// #706: a stored boolean, or one a command brings (MCP, plugins), keeps
    /// the regions it names: loading, showing and editing it without a click
    /// change nothing in the file.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn stored_booleans_keep_their_regions() {
        for (op, want) in [
            (BoolOp::Subtract, 800.0),
            (BoolOp::Union, 2000.0),
            (BoolOp::Intersect, 0.0),
        ] {
            let mut c = two_rectangles();
            let at = |c: &AppState, x: f64, y: f64| c.region_at(Vec2::new(x, y)).unwrap();
            let boolean = Boolean {
                op,
                targets: vec![at(&c, 5.0, 5.0)],
                tools: vec![at(&c, 50.0, 40.0)],
                result: None,
                follow: None,
                picked: None,
                old_search: false,
            };
            c.apply_reporting(&Command::AddBoolean {
                boolean: boolean.clone(),
            });
            let id = *c.document().booleans().keys().next().unwrap();
            // The command layer adds the picks (#866).
            let stored = c.document().boolean(id).map(|b| Boolean {
                picked: None,
                ..b.clone()
            });
            assert_eq!(stored, Some(boolean.clone()));
            let file = locus_doc::file::save(c.document()).unwrap();
            c.load(locus_doc::file::load(&file).unwrap());
            c.selection.regions.focus = None;
            let _ = panel_text(&mut c);
            c.edit_recipe(id);
            let _ = panel_text(&mut c);
            if op == BoolOp::Intersect {
                c.cancel_combine(); // empty, so it can't be applied
            } else {
                c.finish_combine();
            }
            assert_eq!(locus_doc::file::save(c.document()).unwrap(), file, "{op:?}");
            let area = c.doc.sketcher.boolean_results()[&id]
                .as_ref()
                .unwrap()
                .area();
            assert!((area - want).abs() < 1e-6, "{op:?}: {area}");
        }
    }

    /// A frame of setting a boolean up on two detailed, overlapping shapes
    /// (#706).
    #[test]
    #[ignore = "a timing"]
    #[allow(clippy::unwrap_used)]
    fn setting_up_on_detailed_shapes() {
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        let mut add = |geom| {
            let cmd = Command::AddEntity {
                layer: locus_doc::Document::default_layer(),
                construction: false,
                style: Default::default(),
                geom,
            };
            c.doc.sketcher.apply(&cmd).unwrap().entities[0]
        };
        for x in [0.0, 25.0] {
            let p: Vec<EntityId> = (0..400)
                .map(|k| {
                    let a = f64::from(k) * std::f64::consts::TAU / 400.0;
                    let r = 25.0 + 2.0 * (a * 40.0).sin();
                    let pos = Vec2::new(x + r * a.cos(), r * a.sin());
                    add(locus_doc::Geom::Point { pos })
                })
                .collect();
            for k in 0..400 {
                let (start, end) = (p[k], p[(k + 1) % 400]);
                add(locus_doc::Geom::Line { start, end });
            }
        }
        c.rebuild();
        let at = |c: &AppState, x: f64| c.region_at(Vec2::new(x, 0.0)).unwrap();
        let (a, b) = (at(&c, -15.0), at(&c, 40.0));
        c.selection.regions.selected.insert(a);
        c.start_combine(BoolOp::Subtract);
        c.combine_click(Some(b));
        let time = |what: &str, f: &dyn Fn()| {
            let t = std::time::Instant::now();
            for _ in 0..20 {
                f();
            }
            println!("{what}: {:.2?}", t.elapsed() / 20);
        };
        time("why Apply waits", &|| drop(c.combine_blocker()));
        time("cuts nothing", &|| {
            assert!(c.combine_cuts_nothing().is_none())
        });
        time("hover", &|| drop(c.combine_pick(&at(&c, 12.0))));
    }
}

/// [`spans`] against the plain scanline it replaces (#795).
#[cfg(test)]
mod spans_tests {
    use super::*;
    use locus_region::{Edge, Seg};

    /// A small deterministic generator (no dependency for a test).
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((self.0 >> 11) as f64) / ((1u64 << 53) as f64)
        }

        fn range(&mut self, lo: f64, hi: f64) -> f64 {
            lo + (hi - lo) * self.next()
        }
    }

    fn edge(seg: Seg) -> Edge {
        Edge { seg, source: 0 }
    }

    /// A closed loop of lines and arcs around a random centre; `arcs` is the
    /// chance an edge is an arc.
    fn random_loop(r: &mut Rng, centre: Vec2, size: f64, n: usize, arcs: f64) -> Loop {
        let pts: Vec<Vec2> = (0..n)
            .map(|i| {
                let a = std::f64::consts::TAU * i as f64 / n as f64;
                let rad = size * r.range(0.4, 1.0);
                centre + Vec2::new(rad * a.cos(), rad * a.sin())
            })
            .collect();
        let mut edges = Vec::new();
        for i in 0..n {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            if r.next() < arcs {
                // A bulge through the chord, either way round: the true
                // y range of the arc is not its endpoints'.
                let mid = (a + b) * 0.5;
                let d = b - a;
                let len = d.length().max(1e-6);
                let bulge = r.range(-0.9, 0.9) * len * 0.5;
                let normal = Vec2::new(-d.y, d.x) / len;
                let apex = mid + normal * bulge;
                // Circle through a, apex, b.
                let (ax, ay, bx, by, cx, cy) = (a.x, a.y, apex.x, apex.y, b.x, b.y);
                let den = 2.0 * (ax * (by - cy) + bx * (cy - ay) + cx * (ay - by));
                if den.abs() < 1e-9 {
                    edges.push(edge(Seg::Line { a, b }));
                    continue;
                }
                let ux = ((ax * ax + ay * ay) * (by - cy)
                    + (bx * bx + by * by) * (cy - ay)
                    + (cx * cx + cy * cy) * (ay - by))
                    / den;
                let uy = ((ax * ax + ay * ay) * (cx - bx)
                    + (bx * bx + by * by) * (ax - cx)
                    + (cx * cx + cy * cy) * (bx - ax))
                    / den;
                let c = Vec2::new(ux, uy);
                let radius = (a - c).length();
                let (sa, sb, sm) = (
                    (a.y - uy).atan2(a.x - ux),
                    (b.y - uy).atan2(b.x - ux),
                    (apex.y - uy).atan2(apex.x - ux),
                );
                let tau = std::f64::consts::TAU;
                let ccw = (sm - sa).rem_euclid(tau) < (sb - sa).rem_euclid(tau);
                let sweep = if ccw {
                    (sb - sa).rem_euclid(tau)
                } else {
                    -((sa - sb).rem_euclid(tau))
                };
                edges.push(edge(Seg::Arc {
                    center: c,
                    radius,
                    start: sa,
                    sweep,
                }));
            } else {
                edges.push(edge(Seg::Line { a, b }));
            }
        }
        Loop { edges }
    }

    fn collect(f: impl FnOnce(&mut dyn FnMut(f32, f32, f32))) -> Vec<(u32, u32, u32)> {
        let mut v = Vec::new();
        f(&mut |l, r, y| v.push((l.to_bits(), r.to_bits(), y.to_bits())));
        v
    }

    fn views(r: &mut Rng) -> (View, Rect) {
        let rect = Rect::from_min_size(Pos2::new(10.0, 20.0), egui::vec2(640.0, 400.0));
        // Often partly off the region: the centre wanders around it.
        let view = View {
            pt_per_mm: 10f64.powf(r.range(-1.0, 2.5)),
            center: Vec2::new(r.range(-60.0, 60.0), r.range(-60.0, 60.0)),
        };
        (view, rect)
    }

    #[test]
    fn the_sweep_gives_the_scanline_spans_exactly() {
        let mut r = Rng(7);
        let mut seen = 0;
        for case in 0..400 {
            let n = 3 + (r.next() * 25.0) as usize;
            let size = r.range(2.0, 80.0);
            let centre = Vec2::new(r.range(-30.0, 30.0), r.range(-30.0, 30.0));
            let outer = random_loop(&mut r, centre, size, n, 0.4);
            let mut loops = vec![outer];
            // Holes, clockwise ones as the regions have them, and an extra
            // overlapping loop to meet the non-zero rule.
            for _ in 0..(r.next() * 3.0) as usize {
                let c = Vec2::new(r.range(-20.0, 20.0), r.range(-20.0, 20.0));
                let hn = 3 + (r.next() * 8.0) as usize;
                let mut h = random_loop(&mut r, c, size * 0.3, hn, 0.3);
                if r.next() < 0.7 {
                    h.edges.reverse();
                    for e in &mut h.edges {
                        e.seg = match e.seg {
                            Seg::Line { a, b } => Seg::Line { a: b, b: a },
                            Seg::Arc {
                                center,
                                radius,
                                start,
                                sweep,
                            } => Seg::Arc {
                                center,
                                radius,
                                start: start + sweep,
                                sweep: -sweep,
                            },
                        };
                    }
                }
                loops.push(h);
            }
            for _ in 0..4 {
                let (view, rect) = views(&mut r);
                let want = collect(|o| spans_every_edge(&view, rect, &loops, o));
                let got = collect(|o| spans(&view, rect, &loops, o));
                assert_eq!(got, want, "case {case}, zoom {}", view.pt_per_mm);
                seen += want.len();
            }
        }
        assert!(seen > 10_000, "only {seen} spans compared");
    }

    /// Arcs of every kind (any start angle, either way round, a turn or
    /// more, tiny, half and quarter circles) cross rows as the angle test
    /// of the plain scanline says.
    #[test]
    fn arcs_of_every_kind_cross_as_before() {
        let mut r = Rng(23);
        let mut seen = 0;
        for case in 0..600 {
            let mut edges = Vec::new();
            for _ in 0..(1 + (r.next() * 4.0) as usize) {
                let tau = std::f64::consts::TAU;
                let pick = r.next();
                let sweep = match () {
                    _ if pick < 0.15 => std::f64::consts::PI,
                    _ if pick < 0.3 => std::f64::consts::FRAC_PI_2,
                    _ if pick < 0.4 => tau * r.range(1.0, 2.5),
                    _ if pick < 0.5 => r.range(0.001, 0.05),
                    _ => r.range(0.1, tau),
                };
                let sweep = if r.next() < 0.5 { -sweep } else { sweep };
                edges.push(edge(Seg::Arc {
                    center: Vec2::new(r.range(-20.0, 20.0), r.range(-20.0, 20.0)),
                    radius: r.range(1.0, 40.0),
                    start: r.range(-12.0, 12.0),
                    sweep,
                }));
            }
            let loops = vec![Loop { edges }];
            for _ in 0..3 {
                let (view, rect) = views(&mut r);
                let want = collect(|o| spans_every_edge(&view, rect, &loops, o));
                let got = collect(|o| spans(&view, rect, &loops, o));
                assert_eq!(got, want, "case {case}, zoom {}", view.pt_per_mm);
                seen += want.len();
            }
        }
        assert!(seen > 5_000, "only {seen} spans compared");
    }

    /// The work follows rows and crossings: a many-edged round region shows
    /// a few edges a row, not all of them (#795).
    #[test]
    fn a_row_meets_only_the_edges_that_reach_it() {
        let edges = 600;
        let loops = vec![Loop {
            edges: (0..edges)
                .map(|i| {
                    let t = |k: usize| {
                        let a = std::f64::consts::TAU * k as f64 / edges as f64;
                        Vec2::new(50.0 * a.cos(), 50.0 * a.sin())
                    };
                    edge(Seg::Line {
                        a: t(i),
                        b: t(i + 1),
                    })
                })
                .collect(),
        }];
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 800.0));
        let mut view = View {
            pt_per_mm: 8.0,
            center: Vec2::ZERO,
        };
        let (mut rows, mut visits) = (0usize, 0usize);
        spans_counting(&view, rect, &loops, &mut |_, _, _| rows += 1, &mut visits);
        assert!(rows > 700, "{rows} rows");
        // The plain scanline would be rows x 600 = 420 000.
        assert!(visits < rows * 8, "{visits} edge tests for {rows} rows");
        // A region wholly off to the side costs nothing at all.
        view.center = Vec2::new(500.0, 0.0);
        let mut visits = 0;
        spans_counting(&view, rect, &loops, &mut |_, _, _| {}, &mut visits);
        assert_eq!(visits, 0);
    }

    /// Stripes and gradients take their rows from the same spans.
    #[test]
    fn stripes_and_gradient_pieces_come_from_the_same_spans() {
        let mut r = Rng(11);
        let loops = vec![random_loop(&mut r, Vec2::ZERO, 30.0, 9, 0.5)];
        let (view, rect) = (
            View {
                pt_per_mm: 6.0,
                center: Vec2::ZERO,
            },
            Rect::from_min_size(Pos2::ZERO, egui::vec2(500.0, 500.0)),
        );
        let want = collect(|o| spans_every_edge(&view, rect, &loops, o));
        let got = collect(|o| spans(&view, rect, &loops, o));
        assert!(!want.is_empty());
        assert_eq!(got, want);
    }
}
